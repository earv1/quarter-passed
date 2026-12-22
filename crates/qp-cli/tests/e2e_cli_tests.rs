// SPDX-License-Identifier: GPL-3.0-only

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use qp_core::client::QpClient;
use qp_core::protocol::EventEnvelope;
use qp_core::types::{
    ActiveSystemState, StatusResponse, SummaryReport, SystemPhaseKind, SystemSummary, TimeEntry,
};
use tempfile::TempDir;

struct IsolatedEnv {
    _dir: TempDir,
    config_dir: PathBuf,
    data_dir: PathBuf,
    state_dir: PathBuf,
    socket_path: PathBuf,
    pid_path: PathBuf,
}

impl IsolatedEnv {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let config_dir = dir.path().join("cfg");
        let data_dir = dir.path().join("data");
        let state_dir = dir.path().join("state");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&state_dir).unwrap();
        let socket_path = state_dir.join("qp.sock");
        let pid_path = state_dir.join("qp.pid");
        Self {
            _dir: dir,
            config_dir,
            data_dir,
            state_dir,
            socket_path,
            pid_path,
        }
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_qp"));
        cmd.args(args)
            .env("QP_CONFIG_DIR", &self.config_dir)
            .env("QP_DATA_DIR", &self.data_dir)
            .env("QP_STATE_DIR", &self.state_dir)
            .env("QP_SOCKET", &self.socket_path);
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        self.cmd(args).output().expect("run qp binary")
    }

    fn run_ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "qp {:?} failed (status={}):\nstdout: {}\nstderr: {}",
            args,
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).expect("utf8 stdout")
    }
}

impl Drop for IsolatedEnv {
    fn drop(&mut self) {
        let client = QpClient::new(self.socket_path.clone()).with_timeout(Duration::from_secs(2));
        let _ = client.shutdown();

        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if client.ping().is_err() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }

        if let Ok(pid_str) = std::fs::read_to_string(&self.pid_path) {
            if let Ok(pid) = pid_str.trim().parse::<i32>() {
                #[cfg(unix)]
                // SAFETY: sending SIGTERM to the isolated test daemon PID read from its pidfile.
                unsafe {
                    libc::kill(pid, libc::SIGTERM);
                }
            }
        }
    }
}

#[test]
fn e2e_cli_lifecycle_watch_and_reload() {
    let env = IsolatedEnv::new();

    // 1. config init && config check
    env.run_ok(&["config", "init"]);
    env.run_ok(&["config", "check"]);

    // 2. start auto-starts daemon and returns JSON entry
    let started_json = env.run_ok(&["start", "acme/api", "-t", "backend", "-m", "auth", "--json"]);
    let started: TimeEntry = serde_json::from_str(&started_json).unwrap();
    assert_eq!(started.project, "acme/api");
    assert_eq!(started.tags, vec!["backend".to_string()]);
    assert_eq!(started.note.as_deref(), Some("auth"));
    assert!(started.ended_at.is_none());

    // 3. status --json & status --format
    let status_json = env.run_ok(&["status", "--json"]);
    let status: StatusResponse = serde_json::from_str(&status_json).unwrap();
    assert_eq!(
        status.running.as_ref().map(|e| e.project.as_str()),
        Some("acme/api")
    );

    let formatted = env.run_ok(&["status", "--format", "{project}"]);
    assert_eq!(formatted.trim(), "acme/api");

    // 4. switch stops acme/api and starts acme/web
    let switched_json = env.run_ok(&["switch", "acme/web", "-t", "ui", "--json"]);
    let switched: TimeEntry = serde_json::from_str(&switched_json).unwrap();
    assert_eq!(switched.project, "acme/web");
    assert_eq!(switched.tags, vec!["ui".to_string()]);

    // 5. stop, log, report, export
    let stopped_json = env.run_ok(&["stop", "--json"]);
    let stopped: TimeEntry = serde_json::from_str(&stopped_json).unwrap();
    assert_eq!(stopped.project, "acme/web");
    assert!(stopped.ended_at.is_some());

    let log_json = env.run_ok(&["log", "--json"]);
    let entries: Vec<TimeEntry> = serde_json::from_str(&log_json).unwrap();
    assert_eq!(entries.len(), 2);

    let report_json = env.run_ok(&["report", "--by", "project", "--rounding", "15m", "--json"]);
    let report: SummaryReport = serde_json::from_str(&report_json).unwrap();
    assert_eq!(report.buckets.len(), 2);

    let csv_out = env.run_ok(&["export", "--format", "csv"]);
    assert!(csv_out.contains("acme/api"));
    assert!(csv_out.contains("acme/web"));

    // 6. watch --events "ext.*" --json receives event emitted via qp emit
    let mut watch_child: Child = env
        .cmd(&["watch", "--events", "ext.*", "--json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn qp watch");

    // Give watch a brief moment to establish subscription before emitting.
    std::thread::sleep(Duration::from_millis(200));

    env.run_ok(&["emit", "ext.test.ping", r#"{"n":42}"#]);

    let stdout = watch_child.stdout.take().expect("watch stdout");
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        if reader.read_line(&mut line).is_ok() {
            let _ = tx.send(line);
        }
    });

    let line = rx
        .recv_timeout(Duration::from_secs(3))
        .expect("timed out waiting for watch event");
    let _ = watch_child.kill();
    let _ = watch_child.wait();

    let ev: EventEnvelope = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(ev.event_type, "ext.test.ping");
    assert_eq!(ev.payload["n"], 42);

    // 7. reload succeeds on valid init.lua
    env.run_ok(&["reload"]);

    // 8. reload fails non-zero on broken init.lua while daemon stays responsive
    let init_path = env.config_dir.join("init.lua");
    std::fs::write(&init_path, "this is not valid lua (((").unwrap();
    let bad_reload = env.run(&["reload"]);
    assert!(!bad_reload.status.success(), "broken reload must fail");
    let stderr = String::from_utf8_lossy(&bad_reload.stderr);
    assert!(!stderr.trim().is_empty(), "expected clear error on stderr");

    // Daemon must still respond to status
    let still_alive = env.run_ok(&["status", "--json"]);
    let _: StatusResponse = serde_json::from_str(&still_alive).unwrap();
}

#[test]
fn e2e_cli_time_systems_lifecycle() {
    let env = IsolatedEnv::new();

    // 1. system list --json returns built-in presets including 30-30 and pomodoro
    let list_json = env.run_ok(&["system", "list", "--json"]);
    let systems: Vec<SystemSummary> = serde_json::from_str(&list_json).unwrap();
    assert!(systems.iter().any(|s| s.name == "30-30"));
    assert!(systems.iter().any(|s| s.name == "pomodoro"));

    // 2. system start 30-30 acme/focus -t deep starts work phase and tracks entry
    let start_json = env.run_ok(&[
        "system",
        "start",
        "30-30",
        "acme/focus",
        "-t",
        "deep",
        "--json",
    ]);
    let started: ActiveSystemState = serde_json::from_str(&start_json).unwrap();
    assert_eq!(started.system, "30-30");
    assert_eq!(started.phase, "work");
    assert_eq!(started.kind, SystemPhaseKind::Work);
    assert_eq!(started.round, 1);
    assert!(!started.paused);

    // 3. qp status displays 30-30 and template tokens work
    let status_human = env.run_ok(&["status"]);
    assert!(
        status_human.contains("30-30"),
        "expected 30-30 in status output, got:\n{status_human}"
    );
    let status_tpl = env.run_ok(&["status", "--format", "{system}:{phase}:{phase_kind}"]);
    assert_eq!(status_tpl.trim(), "30-30:work:work");

    // 4. pause and resume
    let paused_json = env.run_ok(&["system", "pause", "--json"]);
    let paused: ActiveSystemState = serde_json::from_str(&paused_json).unwrap();
    assert!(paused.paused);

    let resumed_json = env.run_ok(&["system", "resume", "--json"]);
    let resumed: ActiveSystemState = serde_json::from_str(&resumed_json).unwrap();
    assert!(!resumed.paused);

    // 5. skip transitions to break and auto-stops the running work entry
    let skipped_json = env.run_ok(&["system", "skip", "--json"]);
    let skipped: ActiveSystemState = serde_json::from_str(&skipped_json).unwrap();
    assert_eq!(skipped.phase, "break");
    assert_eq!(skipped.kind, SystemPhaseKind::Break);

    let after_skip_status: StatusResponse =
        serde_json::from_str(&env.run_ok(&["status", "--json"])).unwrap();
    assert!(
        after_skip_status.running.is_none(),
        "expected work entry to be auto-stopped on break phase"
    );

    // 6. stop clears active system
    let stopped_json = env.run_ok(&["system", "stop", "--json"]);
    let stopped: Option<ActiveSystemState> = serde_json::from_str(&stopped_json).unwrap();
    assert!(stopped.is_some());

    let final_status_json = env.run_ok(&["system", "status", "--json"]);
    let final_status: Option<ActiveSystemState> = serde_json::from_str(&final_status_json).unwrap();
    assert!(final_status.is_none());
}
