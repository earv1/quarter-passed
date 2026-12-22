// SPDX-License-Identifier: GPL-3.0-only

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use qp_core::client::AsyncQpClient;
use qp_core::paths::QpPaths;
use qp_core::protocol::events;
use qp_core::types::{SystemPhaseKind, SystemStartParams};
use qp_core::QpError;
use qp_daemon::{run_daemon_with_executor, DaemonEngine, DaemonOptions, RecordingActionExecutor};
use qp_lua::LuaCommand;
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

async fn wait_for_event(
    rx: &mut tokio::sync::broadcast::Receiver<qp_core::protocol::EventEnvelope>,
    event_name: &str,
    timeout: Duration,
) -> qp_core::protocol::EventEnvelope {
    tokio::time::timeout(timeout, async {
        loop {
            let env = rx.recv().await.expect("event bus closed");
            if env.event_type == event_name {
                return env;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for event '{event_name}'"))
}

#[tokio::test]
async fn builtin_presets_available_without_init_lua() {
    let daemon = TestDaemon::start(None).await;

    let systems = daemon.client.system_list().await.unwrap();
    let names: Vec<&str> = systems.iter().map(|s| s.name.as_str()).collect();
    for expected in ["30-30", "52-17", "90-20", "flowtime", "pomodoro"] {
        assert!(
            names.contains(&expected),
            "expected built-in preset '{expected}' in {names:?}"
        );
    }

    assert!(daemon.client.system_status().await.unwrap().is_none());

    let snapshot = daemon.client.snapshot().await.unwrap();
    assert!(snapshot.active_system.is_none());
    assert!(snapshot.status.active_system.is_none());
    assert_eq!(snapshot.available_systems.len(), systems.len());

    daemon.shutdown().await;
}

#[tokio::test]
async fn timed_system_lifecycle_warn_auto_stop_and_auto_resume() {
    let init_lua = r#"
qp.system.define("fast-cycle", {
    description = "Fast test cycle",
    phases = {
        { name = "focus", kind = "work", duration = 0.25 },
        { name = "rest",  kind = "break", duration = 0.2 },
    },
    warn_before = 0.1,
    auto_stop_entry_on_break = true,
    auto_resume_entry_on_work = true,
    on_phase_start = function(ctx)
        qp.notify("start:" .. ctx.state.phase, "round " .. tostring(ctx.state.round))
    end,
    on_phase_ending = function(ctx)
        qp.notify("ending:" .. ctx.state.phase, "soon")
    end,
    on_phase_complete = function(ctx)
        qp.notify("complete:" .. ctx.state.phase, "done")
    end,
})
qp.system.use("fast-cycle")
"#;

    let daemon = TestDaemon::start(Some(init_lua)).await;
    let mut events_rx = daemon.engine.bus().subscribe();

    // Start using default system (system = None -> "fast-cycle") with a project.
    let started = daemon
        .client
        .system_start(&SystemStartParams {
            system: None,
            project: Some("acme/api".to_string()),
            tags: vec!["deep".to_string()],
            note: Some("sprint".to_string()),
        })
        .await
        .unwrap();

    assert_eq!(started.system, "fast-cycle");
    assert_eq!(started.phase, "focus");
    assert_eq!(started.kind, SystemPhaseKind::Work);
    assert_eq!(started.round, 1);
    assert!(started.ends_at.is_some());

    // Entry should be running immediately.
    let status = daemon.client.status().await.unwrap();
    assert_eq!(
        status.running.as_ref().map(|e| e.project.as_str()),
        Some("acme/api")
    );
    assert_eq!(
        status.active_system.as_ref().map(|s| s.phase.as_str()),
        Some("focus")
    );

    // Wait for warning, completion, and transition into break.
    let ending_ev = wait_for_event(
        &mut events_rx,
        events::SYSTEM_PHASE_ENDING,
        Duration::from_secs(3),
    )
    .await;
    assert_eq!(ending_ev.payload["state"]["phase"], "focus");

    let completed_ev = wait_for_event(
        &mut events_rx,
        events::SYSTEM_PHASE_COMPLETED,
        Duration::from_secs(3),
    )
    .await;
    assert_eq!(completed_ev.payload["state"]["phase"], "focus");

    let break_changed = wait_for_event(
        &mut events_rx,
        events::SYSTEM_PHASE_CHANGED,
        Duration::from_secs(3),
    )
    .await;
    assert_eq!(break_changed.payload["state"]["phase"], "rest");
    assert_eq!(break_changed.payload["state"]["kind"], "break");

    // During break, tracked entry should have been auto-stopped.
    let break_status = daemon.client.status().await.unwrap();
    assert!(
        break_status.running.is_none(),
        "expected entry to be auto-stopped during break"
    );

    // Wait for break to complete and transition back to focus (round 2).
    let work_changed = wait_for_event(
        &mut events_rx,
        events::SYSTEM_PHASE_CHANGED,
        Duration::from_secs(3),
    )
    .await;
    assert_eq!(work_changed.payload["state"]["phase"], "focus");
    assert_eq!(work_changed.payload["state"]["round"], 2);

    // Entry should have been auto-resumed with the same project/tags/note.
    let resumed_status = daemon.client.status().await.unwrap();
    let resumed_entry = resumed_status
        .running
        .expect("expected entry to auto-resume on work phase");
    assert_eq!(resumed_entry.project, "acme/api");
    assert_eq!(resumed_entry.tags, vec!["deep".to_string()]);
    assert_eq!(resumed_entry.note.as_deref(), Some("sprint"));

    // Verify lifecycle hooks ran and triggered notifications.
    let _ = daemon.client.system_stop().await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    let notif_titles: Vec<String> = daemon
        .actions
        .commands()
        .into_iter()
        .filter_map(|cmd| match cmd {
            LuaCommand::Notify { title, .. } => Some(title),
            _ => None,
        })
        .collect();
    assert!(
        notif_titles.iter().any(|t| t == "start:focus"),
        "missing start:focus notification in {notif_titles:?}"
    );
    assert!(
        notif_titles.iter().any(|t| t == "ending:focus"),
        "missing ending:focus notification in {notif_titles:?}"
    );
    assert!(
        notif_titles.iter().any(|t| t == "complete:focus"),
        "missing complete:focus notification in {notif_titles:?}"
    );

    daemon.shutdown().await;
}

#[tokio::test]
async fn pause_resume_skip_and_stop_control_flow() {
    let init_lua = r#"
qp.system.define("ctrl-test", {
    phases = {
        { name = "focus", kind = "work", duration = 0.4 },
        { name = "rest",  kind = "break", duration = 0.4 },
    },
})
"#;

    let daemon = TestDaemon::start(Some(init_lua)).await;

    let started = daemon
        .client
        .system_start(&SystemStartParams {
            system: Some("ctrl-test".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(started.phase, "focus");
    assert!(!started.paused);

    // Pause immediately; remaining time should be frozen and phase must not advance while paused.
    let paused = daemon.client.system_pause().await.unwrap();
    assert!(paused.paused);
    assert!(paused.ends_at.is_none());

    tokio::time::sleep(Duration::from_millis(500)).await;
    let still_paused = daemon.client.system_status().await.unwrap().unwrap();
    assert!(still_paused.paused);
    assert_eq!(still_paused.phase, "focus");

    // Resume and verify it's active again.
    let resumed = daemon.client.system_resume().await.unwrap();
    assert!(!resumed.paused);
    assert!(resumed.ends_at.is_some());

    // Skip immediately transitions to rest.
    let skipped = daemon.client.system_skip().await.unwrap();
    assert_eq!(skipped.phase, "rest");
    assert_eq!(skipped.kind, SystemPhaseKind::Break);

    // Stop clears active system.
    let stopped = daemon.client.system_stop().await.unwrap();
    assert_eq!(stopped.unwrap().phase, "rest");
    assert!(daemon.client.system_status().await.unwrap().is_none());

    daemon.shutdown().await;
}

#[tokio::test]
async fn flowtime_open_ended_focus_and_earned_break_on_skip() {
    let daemon = TestDaemon::start(None).await;

    let started = daemon
        .client
        .system_start(&SystemStartParams {
            system: Some("flowtime".to_string()),
            project: Some("quarter-passed".to_string()),
            tags: vec!["flow".to_string()],
            note: None,
        })
        .await
        .unwrap();

    assert_eq!(started.system, "flowtime");
    assert_eq!(started.phase, "work");
    assert_eq!(started.kind, SystemPhaseKind::Work);
    assert_eq!(started.ends_at, None);

    // Skip transitions into an earned break with a finite duration and stops the running entry.
    let brk = daemon.client.system_skip().await.unwrap();
    assert_eq!(brk.phase, "break");
    assert_eq!(brk.kind, SystemPhaseKind::Break);
    let ends_at = brk
        .ends_at
        .expect("expected flowtime earned break to have finite ends_at");
    let break_secs = (ends_at - brk.started_at).num_seconds();
    assert!(
        break_secs >= 300,
        "expected flowtime minimum 5m earned break, got {break_secs}s"
    );

    let status = daemon.client.status().await.unwrap();
    assert!(status.running.is_none());

    daemon.shutdown().await;
}

#[tokio::test]
async fn reload_updates_catalog_and_stops_removed_custom_system() {
    let initial_lua = r#"
qp.system.define("ephemeral", {
    description = "Will be removed on reload",
    phases = {
        { name = "focus", kind = "work", duration = "10m" },
        { name = "rest",  kind = "break", duration = "5m" },
    },
})
qp.system.use("ephemeral")
"#;

    let daemon = TestDaemon::start(Some(initial_lua)).await;

    let started = daemon
        .client
        .system_start(&SystemStartParams::default())
        .await
        .unwrap();
    assert_eq!(started.system, "ephemeral");

    // Rewrite init.lua without "ephemeral" and reload.
    std::fs::write(&daemon.paths.config_file, "-- no custom systems\n").unwrap();
    let reload_status = daemon.client.reload().await.unwrap();
    assert!(reload_status.loaded);
    assert!(reload_status.last_error.is_none());

    // Active removed system should have been stopped and removed from available_systems.
    assert!(daemon.client.system_status().await.unwrap().is_none());
    let systems = daemon.client.system_list().await.unwrap();
    assert!(!systems.iter().any(|s| s.name == "ephemeral"));

    daemon.shutdown().await;
}
