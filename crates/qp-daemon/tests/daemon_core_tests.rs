// SPDX-License-Identifier: GPL-3.0-only

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use qp_core::client::AsyncQpClient;
use qp_core::paths::QpPaths;
use qp_core::protocol::events;
use qp_core::types::{EntryFilter, EntryPatch, ExportFormat, NewEntry, SummaryGroupBy};
use qp_core::QpError;
use qp_daemon::{run_daemon_with_executor, DaemonEngine, DaemonOptions, RecordingActionExecutor};
use qp_lua::LuaCommand;
use serde_json::json;
use tempfile::TempDir;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

struct TestDaemon {
    _tmp: TempDir,
    paths: QpPaths,
    client: AsyncQpClient,
    actions: Arc<RecordingActionExecutor>,
    engine: Arc<DaemonEngine>,
    task: JoinHandle<Result<(), QpError>>,
}

impl TestDaemon {
    async fn start(init_lua: Option<&str>) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let paths = temp_paths(tmp.path());
        paths.ensure_dirs().unwrap();
        if let Some(script) = init_lua {
            std::fs::write(&paths.config_file, script).unwrap();
        }

        let actions = Arc::new(RecordingActionExecutor::new());
        let (ready_tx, ready_rx) = oneshot::channel();
        let opts = DaemonOptions {
            paths: paths.clone(),
            foreground: true,
        };
        let actions_trait: Arc<dyn qp_daemon::ActionExecutor> = actions.clone();
        let task = tokio::spawn(async move {
            run_daemon_with_executor(opts, actions_trait, false, Some(ready_tx)).await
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
            engine,
            task,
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

fn new_entry(project: &str, tags: &[&str], note: Option<&str>) -> NewEntry {
    NewEntry {
        project: project.to_string(),
        tags: tags.iter().map(|s| (*s).to_string()).collect(),
        note: note.map(str::to_string),
        started_at: None,
        meta: serde_json::Map::new(),
    }
}

#[tokio::test]
async fn rpc_round_trip_over_unix_socket() {
    let daemon = TestDaemon::start(None).await;

    let version = daemon.client.ping().await.unwrap();
    assert_eq!(version, env!("CARGO_PKG_VERSION"));

    // Start first entry
    let started = daemon
        .client
        .start(&new_entry("acme/api", &["dev"], Some("initial")), false)
        .await
        .unwrap();
    assert_eq!(started.project, "acme/api");
    assert_eq!(started.tags, vec!["dev"]);
    assert!(started.ended_at.is_none());

    // Starting again without auto_stop returns already_running
    let dup_err = daemon
        .client
        .start(&new_entry("acme/web", &[], None), false)
        .await
        .unwrap_err();
    assert!(matches!(dup_err, QpError::Rpc { ref code, .. } if code == "already_running"));

    // Status shows running entry
    let status = daemon.client.status().await.unwrap();
    assert_eq!(status.running.as_ref().unwrap().id, started.id);
    assert!(status.elapsed_secs.is_some());

    // Switch to another project
    let switched = daemon
        .client
        .switch(&new_entry("acme/web", &["ui"], Some("dashboard")))
        .await
        .unwrap();
    assert_eq!(switched.project, "acme/web");
    assert_ne!(switched.id, started.id);

    // Edit note on switched entry
    let edited = daemon
        .client
        .edit(
            &switched.id,
            &EntryPatch {
                note: Some(Some("dashboard v2".to_string())),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(edited.note.as_deref(), Some("dashboard v2"));

    // Stop active entry
    let stopped = daemon.client.stop(Some("wrapped up")).await.unwrap();
    assert_eq!(stopped.id, switched.id);
    assert!(stopped.ended_at.is_some());
    assert_eq!(stopped.note.as_deref(), Some("wrapped up"));

    // Log returns both entries
    let entries = daemon.client.log(&EntryFilter::default()).await.unwrap();
    assert_eq!(entries.len(), 2);

    // Report groups by project
    let report = daemon
        .client
        .report(&EntryFilter::default(), SummaryGroupBy::Project, None)
        .await
        .unwrap();
    assert_eq!(report.buckets.len(), 2);

    // Export JSON and CSV
    let json_export = daemon
        .client
        .export(&EntryFilter::default(), ExportFormat::Json)
        .await
        .unwrap();
    let parsed_entries: Vec<qp_core::types::TimeEntry> =
        serde_json::from_str(&json_export).unwrap();
    assert_eq!(parsed_entries.len(), 2);

    let csv_export = daemon
        .client
        .export(&EntryFilter::default(), ExportFormat::Csv)
        .await
        .unwrap();
    assert!(csv_export.starts_with("id,project,tags,note,started_at,ended_at,duration_secs,meta"));
    assert!(csv_export.contains("acme/api"));
    assert!(csv_export.contains("acme/web"));

    // Recent projects & snapshot
    let recent = daemon.client.recent_projects(5).await.unwrap();
    assert_eq!(recent.len(), 2);

    let snapshot = daemon.client.snapshot().await.unwrap();
    assert!(snapshot.status.running.is_none());
    assert_eq!(snapshot.recent_projects.len(), 2);

    // Delete first entry
    let deleted = daemon.client.delete(&started.id).await.unwrap();
    assert_eq!(deleted.id, started.id);
    assert_eq!(
        daemon
            .client
            .log(&EntryFilter::default())
            .await
            .unwrap()
            .len(),
        1
    );

    // Shutdown via RPC cleans up socket and pid files
    let sock = daemon.paths.socket_file.clone();
    let pid = daemon.paths.pid_file.clone();
    daemon.client.shutdown().await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), daemon.task)
        .await
        .expect("daemon shutdown timed out")
        .expect("daemon task panicked")
        .expect("daemon exited with error");
    assert!(!sock.exists());
    assert!(!pid.exists());
}

#[tokio::test]
async fn subscribe_receives_matching_entry_events_in_real_time() {
    let daemon = TestDaemon::start(None).await;
    let mut stream = daemon
        .client
        .subscribe(vec!["entry.*".to_string()])
        .await
        .unwrap();

    // Emit an unrelated event that should be filtered out
    daemon
        .client
        .emit("ext.noise", Some("test"), json!({ "ignore": true }))
        .await
        .unwrap();

    daemon
        .client
        .start(&new_entry("proj/a", &[], None), false)
        .await
        .unwrap();
    daemon
        .client
        .switch(&new_entry("proj/b", &[], None))
        .await
        .unwrap();
    daemon.client.stop(None).await.unwrap();

    let mut received = Vec::new();
    for _ in 0..5 {
        let ev = tokio::time::timeout(Duration::from_secs(3), stream.next_event())
            .await
            .expect("timed out waiting for subscribed event")
            .unwrap()
            .expect("stream closed unexpectedly");
        received.push(ev.event_type);
    }

    assert_eq!(
        received,
        vec![
            events::ENTRY_STARTED,
            events::ENTRY_STOPPED,
            events::ENTRY_STARTED,
            events::ENTRY_SWITCHED,
            events::ENTRY_STOPPED,
        ]
    );

    drop(stream);
    daemon.shutdown().await;
}

#[tokio::test]
async fn lua_before_enriches_meta_and_on_hook_triggers_switch_and_exec() {
    let script = r#"
qp.before("entry.start", function(ctx)
    ctx.meta = ctx.meta or {}
    ctx.meta.host = "test-host"
    return ctx
end)

qp.on("ext.git.checkout", function(ev)
    qp.switch({
        project = "git/" .. ev.payload.branch,
        tags = { "git" },
        note = "auto-switched",
    })
    qp.exec({ "echo", "switched", ev.payload.branch })
end)
"#;

    let daemon = TestDaemon::start(Some(script)).await;

    let first = daemon
        .client
        .start(&new_entry("initial/proj", &[], None), false)
        .await
        .unwrap();
    assert_eq!(first.meta.get("host"), Some(&json!("test-host")));

    let mut sub = daemon
        .client
        .subscribe(vec!["entry.switched".to_string()])
        .await
        .unwrap();

    daemon
        .client
        .emit(
            "ext.git.checkout",
            Some("git-hook"),
            json!({ "branch": "feat-daemon" }),
        )
        .await
        .unwrap();

    let switched_ev = tokio::time::timeout(Duration::from_secs(3), sub.next_event())
        .await
        .expect("timed out waiting for entry.switched from lua hook")
        .unwrap()
        .unwrap();
    assert_eq!(switched_ev.event_type, events::ENTRY_SWITCHED);
    assert_eq!(switched_ev.source, "lua");

    // Verify SQLite entry was updated AND enriched by before("entry.start")
    let status = daemon.client.status().await.unwrap();
    let running = status
        .running
        .expect("expected running entry after lua switch");
    assert_eq!(running.project, "git/feat-daemon");
    assert_eq!(running.tags, vec!["git"]);
    assert_eq!(running.meta.get("host"), Some(&json!("test-host")));

    // Verify RecordingActionExecutor captured qp.exec
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let cmds = daemon.actions.commands();
        if cmds.iter().any(|c| {
            matches!(
                c,
                LuaCommand::Exec { argv, .. }
                    if argv == &vec!["echo".to_string(), "switched".to_string(), "feat-daemon".to_string()]
            )
        }) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "expected RecordingActionExecutor to capture Exec, got: {cmds:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    drop(sub);
    daemon.shutdown().await;
}

#[tokio::test]
async fn tick_scheduler_emits_while_running_and_stops_when_stopped() {
    let script = r#"
qp.setup({
    tick_interval = "100ms",
})
"#;
    let daemon = TestDaemon::start(Some(script)).await;
    let mut sub = daemon
        .client
        .subscribe(vec!["timer.tick".to_string()])
        .await
        .unwrap();

    let entry = daemon
        .client
        .start(&new_entry("tick/test", &[], None), false)
        .await
        .unwrap();

    let tick1 = tokio::time::timeout(Duration::from_secs(2), sub.next_event())
        .await
        .expect("timed out waiting for first timer.tick")
        .unwrap()
        .unwrap();
    assert_eq!(tick1.event_type, events::TIMER_TICK);
    assert_eq!(tick1.payload["entry"]["id"], entry.id);
    assert_eq!(tick1.payload["tick_index"], 1);

    let tick2 = tokio::time::timeout(Duration::from_secs(2), sub.next_event())
        .await
        .expect("timed out waiting for second timer.tick")
        .unwrap()
        .unwrap();
    assert_eq!(tick2.payload["tick_index"], 2);

    // Stop timer and drain any in-flight tick, then verify no further ticks arrive.
    daemon.client.stop(None).await.unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    while tokio::time::timeout(Duration::from_millis(20), sub.next_event())
        .await
        .is_ok()
    {}

    let after_stop = tokio::time::timeout(Duration::from_millis(300), sub.next_event()).await;
    assert!(
        after_stop.is_err(),
        "expected no timer.tick after stopping entry"
    );

    drop(sub);
    daemon.shutdown().await;
}

#[tokio::test]
async fn hot_reload_activates_new_hooks_and_preserves_old_on_broken_script() {
    let v1 = r#"
qp.before("entry.start", function(ctx)
    ctx.meta = ctx.meta or {}
    ctx.meta.version = "v1"
    return ctx
end)
"#;
    let daemon = TestDaemon::start(Some(v1)).await;

    let e1 = daemon
        .client
        .start(&new_entry("reload/a", &[], None), true)
        .await
        .unwrap();
    assert_eq!(e1.meta.get("version"), Some(&json!("v1")));

    // Update init.lua to v2 and reload
    let v2 = r#"
qp.before("entry.start", function(ctx)
    ctx.meta = ctx.meta or {}
    ctx.meta.version = "v2"
    return ctx
end)
"#;
    std::fs::write(&daemon.paths.config_file, v2).unwrap();
    let reload_status = daemon.client.reload().await.unwrap();
    assert!(reload_status.loaded);
    assert!(reload_status.last_error.is_none());

    let e2 = daemon
        .client
        .start(&new_entry("reload/b", &[], None), true)
        .await
        .unwrap();
    assert_eq!(e2.meta.get("version"), Some(&json!("v2")));

    // Write broken init.lua, subscribe to lua.error, and reload
    let mut err_sub = daemon
        .client
        .subscribe(vec!["lua.error".to_string()])
        .await
        .unwrap();
    std::fs::write(&daemon.paths.config_file, "this is not valid lua (((").unwrap();

    let reload_err = daemon.client.reload().await.unwrap_err();
    assert!(matches!(reload_err, QpError::Rpc { ref code, .. } if code == "lua"));

    let lua_err_ev = tokio::time::timeout(Duration::from_secs(2), err_sub.next_event())
        .await
        .expect("timed out waiting for lua.error")
        .unwrap()
        .unwrap();
    assert_eq!(lua_err_ev.event_type, events::LUA_ERROR);
    assert_eq!(lua_err_ev.payload["phase"], "reload");

    // Previous v2 hook must still be active!
    let e3 = daemon
        .client
        .start(&new_entry("reload/c", &[], None), true)
        .await
        .unwrap();
    assert_eq!(e3.meta.get("version"), Some(&json!("v2")));

    drop(err_sub);
    daemon.shutdown().await;
}

#[tokio::test]
async fn recursion_depth_cap_stops_self_triggering_lua_hooks() {
    let script = r#"
qp.on("ext.loop", function(_ev)
    qp.emit("ext.loop", { again = true })
end)
"#;
    let daemon = TestDaemon::start(Some(script)).await;
    let mut err_sub = daemon
        .client
        .subscribe(vec!["lua.error".to_string()])
        .await
        .unwrap();

    daemon
        .client
        .emit("ext.loop", Some("test"), json!({}))
        .await
        .unwrap();

    let ev = tokio::time::timeout(Duration::from_secs(3), err_sub.next_event())
        .await
        .expect("expected recursion limit lua.error")
        .unwrap()
        .unwrap();
    assert_eq!(ev.event_type, events::LUA_ERROR);
    assert_eq!(ev.payload["phase"], "recursion");

    drop(err_sub);
    daemon.shutdown().await;
}

#[tokio::test]
async fn duplicate_daemon_rejected_and_stale_socket_recovered() {
    let daemon = TestDaemon::start(None).await;

    // Attempting to bind another daemon on the same paths fails with "daemon already running"
    let dup_err = run_daemon_with_executor(
        DaemonOptions {
            paths: daemon.paths.clone(),
            foreground: true,
        },
        Arc::new(RecordingActionExecutor::new()),
        false,
        None,
    )
    .await
    .unwrap_err();
    assert!(
        dup_err.to_string().contains("daemon already running"),
        "unexpected error: {dup_err}"
    );

    daemon.shutdown().await;

    // Stale pid + stale socket file should be recovered cleanly
    let tmp = tempfile::tempdir().unwrap();
    let paths = temp_paths(tmp.path());
    paths.ensure_dirs().unwrap();
    std::fs::write(&paths.pid_file, "999999\n").unwrap();
    std::fs::write(&paths.socket_file, "stale").unwrap();

    let (ready_tx, ready_rx) = oneshot::channel();
    let opts = DaemonOptions {
        paths: paths.clone(),
        foreground: true,
    };
    let task = tokio::spawn(async move {
        run_daemon_with_executor(
            opts,
            Arc::new(RecordingActionExecutor::new()),
            false,
            Some(ready_tx),
        )
        .await
    });

    let engine = tokio::time::timeout(Duration::from_secs(5), ready_rx)
        .await
        .expect("daemon recovery timed out")
        .expect("daemon failed to recover stale socket");
    let client = AsyncQpClient::new(paths.socket_file.clone());
    assert_eq!(client.ping().await.unwrap(), env!("CARGO_PKG_VERSION"));

    engine.request_shutdown();
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn before_hook_can_reject_start_without_writing_to_store() {
    let script = r#"
qp.before("entry.start", function(ctx)
    if ctx.project == "forbidden" then
        return false, "project not allowed"
    end
    return ctx
end)
"#;
    let daemon = TestDaemon::start(Some(script)).await;

    let err = daemon
        .client
        .start(&new_entry("forbidden", &[], None), false)
        .await
        .unwrap_err();
    assert!(
        matches!(err, QpError::Rpc { ref code, ref message } if code == "rejected_by_hook" && message.contains("project not allowed")),
        "unexpected error: {err:?}"
    );
    assert!(daemon.client.status().await.unwrap().running.is_none());

    daemon.shutdown().await;
}

#[tokio::test]
async fn custom_lua_timers_fire_and_respawn_atomically_on_reload() {
    let v1 = r#"
qp.timer.every("60ms", function()
    qp.log.info("timer-v1")
end)
"#;
    let daemon = TestDaemon::start(Some(v1)).await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        if daemon
            .actions
            .commands()
            .iter()
            .any(|c| matches!(c, LuaCommand::Log { message, .. } if message == "timer-v1"))
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timer-v1 never fired"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Reload with v2 timer
    let v2 = r#"
qp.timer.after("50ms", function()
    qp.log.info("timer-v2")
end)
"#;
    std::fs::write(&daemon.paths.config_file, v2).unwrap();
    daemon.client.reload().await.unwrap();
    daemon.actions.take_commands();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        if daemon
            .actions
            .commands()
            .iter()
            .any(|c| matches!(c, LuaCommand::Log { message, .. } if message == "timer-v2"))
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timer-v2 never fired"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Ensure old v1 timer is gone after reload
    daemon.actions.take_commands();
    tokio::time::sleep(Duration::from_millis(160)).await;
    let lingering = daemon.actions.commands();
    assert!(
        !lingering
            .iter()
            .any(|c| matches!(c, LuaCommand::Log { message, .. } if message == "timer-v1")),
        "old timer-v1 still fired after reload: {lingering:?}"
    );

    daemon.shutdown().await;
}
