// SPDX-License-Identifier: GPL-3.0-only

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use qp_core::client::AsyncQpClient;
use qp_core::paths::QpPaths;
use qp_core::protocol::events;
use qp_core::types::NewEntry;
use qp_core::QpError;
use qp_daemon::{
    run_daemon_with_integrations, DaemonEngine, DaemonOptions, MockIdleDetector,
    RecordingActionExecutor,
};
use qp_lua::LuaCommand;
use reqwest::StatusCode;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

struct TestDaemon {
    _tmp: TempDir,
    paths: QpPaths,
    client: AsyncQpClient,
    actions: Arc<RecordingActionExecutor>,
    idle: Arc<MockIdleDetector>,
    engine: Arc<DaemonEngine>,
    task: JoinHandle<Result<(), QpError>>,
}

impl TestDaemon {
    async fn start(init_lua: Option<&str>, idle_poll_interval: Duration) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let paths = temp_paths(tmp.path());
        paths.ensure_dirs().unwrap();
        if let Some(script) = init_lua {
            std::fs::write(&paths.config_file, script).unwrap();
        }

        let actions = Arc::new(RecordingActionExecutor::new());
        let idle = Arc::new(MockIdleDetector::new(0));
        let (ready_tx, ready_rx) = oneshot::channel();
        let opts = DaemonOptions {
            paths: paths.clone(),
            foreground: true,
        };
        let actions_trait: Arc<dyn qp_daemon::ActionExecutor> = actions.clone();
        let idle_trait: Arc<dyn qp_daemon::IdleDetector> = idle.clone();
        let task = tokio::spawn(async move {
            run_daemon_with_integrations(
                opts,
                actions_trait,
                idle_trait,
                idle_poll_interval,
                false,
                Some(ready_tx),
            )
            .await
        });

        let engine = tokio::time::timeout(Duration::from_secs(5), ready_rx)
            .await
            .expect("daemon ready timed out")
            .expect("daemon failed before becoming ready");

        let client = AsyncQpClient::new(paths.socket_file.clone());
        Self {
            _tmp: tmp,
            paths,
            client,
            actions,
            idle,
            engine,
            task,
        }
    }

    async fn wait_for_http_bind(&self) -> String {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(bind) = self.engine.http_bind() {
                return bind;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for HTTP server to bind"
            );
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    }

    async fn shutdown(self) {
        self.engine.request_shutdown();
        let res = tokio::time::timeout(Duration::from_secs(5), self.task)
            .await
            .expect("daemon shutdown timed out")
            .expect("daemon task panicked");
        res.expect("daemon exited with error");
    }
}

fn temp_paths(root: &Path) -> QpPaths {
    let mut map = HashMap::new();
    map.insert(
        "QP_CONFIG_DIR".to_string(),
        root.join("cfg").to_string_lossy().into_owned(),
    );
    map.insert(
        "QP_DATA_DIR".to_string(),
        root.join("data").to_string_lossy().into_owned(),
    );
    map.insert(
        "QP_STATE_DIR".to_string(),
        root.join("state").to_string_lossy().into_owned(),
    );
    map.insert(
        "QP_SOCKET".to_string(),
        root.join("qp.sock").to_string_lossy().into_owned(),
    );
    QpPaths::resolve_with_env(move |k| map.get(k).cloned()).unwrap()
}

fn new_entry(project: &str) -> NewEntry {
    NewEntry {
        project: project.to_string(),
        tags: vec!["dev".to_string()],
        note: None,
        started_at: None,
        meta: serde_json::Map::new(),
    }
}

#[tokio::test]
async fn idle_state_machine_emits_detected_once_and_resumed_on_activity() {
    let init_lua = r#"
        qp.setup({
            idle_timeout = "50ms",
        })
    "#;
    let daemon = TestDaemon::start(Some(init_lua), Duration::from_millis(20)).await;
    let mut rx = daemon.engine.bus().subscribe();

    let started = daemon
        .client
        .start(&new_entry("acme/idle"), false)
        .await
        .unwrap();

    // Cross the 50ms threshold
    daemon.idle.set_idle_ms(120);

    let detected = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let ev = rx.recv().await.unwrap();
            if ev.event_type == events::IDLE_DETECTED {
                return ev;
            }
        }
    })
    .await
    .expect("timed out waiting for idle.detected");
    assert_eq!(detected.payload["entry"]["id"], started.id);

    // Stay idle across several poll cycles; must NOT spam idle.detected again.
    daemon.idle.set_idle_ms(2_000);
    let extra_detected = tokio::time::timeout(Duration::from_millis(120), async {
        loop {
            let ev = rx.recv().await.unwrap();
            if ev.event_type == events::IDLE_DETECTED {
                return ev;
            }
        }
    })
    .await;
    assert!(
        extra_detected.is_err(),
        "idle.detected should not be emitted repeatedly while still idle"
    );

    // Activity returns
    daemon.idle.set_idle_ms(0);
    let resumed = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let ev = rx.recv().await.unwrap();
            if ev.event_type == events::IDLE_RESUMED {
                return ev;
            }
        }
    })
    .await
    .expect("timed out waiting for idle.resumed");
    assert_eq!(resumed.payload["entry"]["id"], started.id);
    assert_eq!(resumed.payload["idle_secs"], 2);

    daemon.shutdown().await;
}

#[tokio::test]
async fn http_sse_bridge_auth_rpc_events_and_lua_dispatch() {
    let init_lua = r#"
        qp.setup({
            http = {
                enabled = true,
                bind = "127.0.0.1:0",
                token = "super-secret-token",
            },
        })

        qp.on("ext.webhook.deploy", function(ev)
            qp.exec({ "echo", ev.payload.env })
        end)
    "#;
    let daemon = TestDaemon::start(Some(init_lua), Duration::from_secs(60)).await;
    let bind = daemon.wait_for_http_bind().await;
    let base = format!("http://{bind}");
    let http = reqwest::Client::new();

    // GET /health requires no auth
    let health = http.get(format!("{base}/health")).send().await.unwrap();
    assert_eq!(health.status(), StatusCode::OK);
    let health_json: Value = health.json().await.unwrap();
    assert_eq!(health_json["ok"], true);
    assert_eq!(health_json["version"], env!("CARGO_PKG_VERSION"));

    // Unauthenticated POST /rpc -> 401
    let unauth = http
        .post(format!("{base}/rpc"))
        .json(&json!({ "method": "status", "params": {} }))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    // Wrong bearer token -> 401
    let wrong_tok = http
        .post(format!("{base}/rpc"))
        .bearer_auth("wrong-token")
        .json(&json!({ "method": "status", "params": {} }))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_tok.status(), StatusCode::UNAUTHORIZED);

    // Authenticated POST /rpc: start -> status -> stop
    let start_resp = http
        .post(format!("{base}/rpc"))
        .bearer_auth("super-secret-token")
        .json(&json!({
            "method": "start",
            "params": {
                "entry": { "project": "acme/http", "tags": ["api"] },
                "auto_stop": false
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(start_resp.status(), StatusCode::OK);
    let start_body: Value = start_resp.json().await.unwrap();
    assert_eq!(start_body["ok"], true);
    assert_eq!(start_body["result"]["project"], "acme/http");

    let status_resp = http
        .post(format!("{base}/rpc"))
        .bearer_auth("super-secret-token")
        .json(&json!({ "method": "status" }))
        .send()
        .await
        .unwrap();
    assert_eq!(status_resp.status(), StatusCode::OK);
    let status_body: Value = status_resp.json().await.unwrap();
    assert_eq!(status_body["result"]["running"]["project"], "acme/http");
    assert_eq!(status_body["result"]["daemon"]["http_bind"], bind);

    let stop_resp = http
        .post(format!("{base}/rpc"))
        .bearer_auth("super-secret-token")
        .json(&json!({ "method": "stop", "params": { "note": "done" } }))
        .send()
        .await
        .unwrap();
    assert_eq!(stop_resp.status(), StatusCode::OK);

    // Stopping again when not running returns 409 Conflict
    let stop_again = http
        .post(format!("{base}/rpc"))
        .bearer_auth("super-secret-token")
        .json(&json!({ "method": "stop" }))
        .send()
        .await
        .unwrap();
    assert_eq!(stop_again.status(), StatusCode::CONFLICT);
    let err_body: Value = stop_again.json().await.unwrap();
    assert_eq!(err_body["ok"], false);
    assert_eq!(err_body["error"]["code"], "not_running");

    // POST /events with non-ext. event type returns 400
    let bad_event = http
        .post(format!("{base}/events"))
        .bearer_auth("super-secret-token")
        .json(&json!({
            "type": "entry.started",
            "payload": {}
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_event.status(), StatusCode::BAD_REQUEST);

    // Connect an SSE subscriber filtering on ext.*
    let mut sse_resp = http
        .get(format!("{base}/events?patterns=ext.*"))
        .bearer_auth("super-secret-token")
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);

    // Emit an ext.webhook.deploy event via POST /events
    let emit_resp = http
        .post(format!("{base}/events"))
        .bearer_auth("super-secret-token")
        .json(&json!({
            "type": "ext.webhook.deploy",
            "payload": { "env": "production" },
            "source": "github"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(emit_resp.status(), StatusCode::OK);
    let emit_body: Value = emit_resp.json().await.unwrap();
    assert_eq!(emit_body["ok"], true);
    assert_eq!(emit_body["event"]["type"], "ext.webhook.deploy");

    // Read SSE chunks until we see the ext.webhook.deploy event
    let sse_text = tokio::time::timeout(Duration::from_secs(3), async {
        let mut buf = String::new();
        while let Some(chunk) = sse_resp.chunk().await.unwrap() {
            buf.push_str(&String::from_utf8_lossy(&chunk));
            if buf.contains("ext.webhook.deploy") && buf.contains("\"production\"") {
                return buf;
            }
        }
        buf
    })
    .await
    .expect("timed out waiting for SSE event");
    assert!(sse_text.contains("event: ext.webhook.deploy"));
    assert!(sse_text.contains("\"production\""));

    // Verify the Lua handler ran and recorded qp.exec({ "echo", "production" })
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let cmds = daemon.actions.commands();
        let matched = cmds.iter().any(|cmd| {
            matches!(
                cmd,
                LuaCommand::Exec { argv, .. } if argv == &["echo", "production"]
            )
        });
        if matched {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "expected Lua qp.on('ext.webhook.deploy') to invoke qp.exec, recorded: {cmds:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    drop(sse_resp);
    daemon.shutdown().await;
}

#[tokio::test]
async fn non_loopback_http_bind_without_allow_remote_is_rejected() {
    let init_lua = r#"
        qp.setup({
            http = {
                enabled = true,
                bind = "0.0.0.0:4715",
                allow_remote = false,
            },
        })
    "#;
    let daemon = TestDaemon::start(Some(init_lua), Duration::from_secs(60)).await;

    // Wait for lua.error from the http supervisor
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let recent = daemon.engine.bus().recent(50);
        if recent.iter().any(|ev| {
            ev.event_type == events::LUA_ERROR
                && ev.payload["phase"] == "http"
                && ev.payload["message"]
                    .as_str()
                    .is_some_and(|m| m.contains("non-loopback"))
        }) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "expected lua.error for rejected non-loopback bind, recent: {recent:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    assert!(daemon.engine.http_bind().is_none());
    daemon.shutdown().await;
}

#[tokio::test]
async fn http_supervisor_reloads_dynamically_on_config_change() {
    let daemon = TestDaemon::start(None, Duration::from_secs(60)).await;
    assert!(daemon.engine.http_bind().is_none());

    // Enable HTTP bridge via reload
    std::fs::write(
        &daemon.paths.config_file,
        r#"
            qp.setup({
                http = {
                    enabled = true,
                    bind = "127.0.0.1:0",
                },
            })
        "#,
    )
    .unwrap();
    daemon.client.reload().await.unwrap();

    let bind = daemon.wait_for_http_bind().await;
    let resp = reqwest::get(format!("http://{bind}/health")).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // Disable HTTP bridge via reload
    std::fs::write(
        &daemon.paths.config_file,
        r#"
            qp.setup({
                http = {
                    enabled = false,
                },
            })
        "#,
    )
    .unwrap();
    daemon.client.reload().await.unwrap();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        if daemon.engine.http_bind().is_none() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "expected HTTP bridge to stop after reload"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    daemon.shutdown().await;
}
