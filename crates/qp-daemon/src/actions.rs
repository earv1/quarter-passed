// SPDX-License-Identifier: GPL-3.0-only

use std::future::Future;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use qp_lua::LuaCommand;
use tokio::process::Command;

/// Executes outbound side-effect commands emitted by Lua hooks (`exec`, `http`, `notify`, `log`).
pub trait ActionExecutor: Send + Sync {
    fn execute(&self, cmd: LuaCommand) -> Pin<Box<dyn Future<Output = ()> + Send + '_>>;
}

/// Production action executor backed by `tokio::process::Command`, `reqwest::Client`,
/// OS notification commands, and `tracing`.
pub struct RealActionExecutor {
    http: reqwest::Client,
}

impl RealActionExecutor {
    pub fn new() -> Self {
        Self {
            http: reqwest::Client::new(),
        }
    }

    async fn run_exec(
        argv: Vec<String>,
        cwd: Option<std::path::PathBuf>,
        env: std::collections::BTreeMap<String, String>,
        timeout_ms: u64,
    ) {
        let Some(program) = argv.first() else {
            tracing::warn!("qp.exec called with empty argv");
            return;
        };

        let mut cmd = Command::new(program);
        cmd.args(&argv[1..])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        for (k, v) in env {
            cmd.env(k, v);
        }

        let timeout = Duration::from_millis(timeout_ms.max(1));
        match tokio::time::timeout(timeout, cmd.output()).await {
            Ok(Ok(output)) => {
                if !output.status.success() {
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    tracing::warn!(
                        program = %program,
                        code = ?output.status.code(),
                        stderr = %stderr.trim(),
                        "qp.exec exited with non-zero status"
                    );
                }
            }
            Ok(Err(err)) => {
                tracing::warn!(program = %program, error = %err, "qp.exec failed to run");
            }
            Err(_) => {
                tracing::warn!(
                    program = %program,
                    timeout_ms = timeout_ms,
                    "qp.exec timed out"
                );
            }
        }
    }

    async fn run_http(
        &self,
        method: String,
        url: String,
        headers: std::collections::BTreeMap<String, String>,
        body: Option<String>,
        timeout_ms: u64,
    ) {
        let Ok(parsed_method) = reqwest::Method::from_bytes(method.as_bytes()) else {
            tracing::warn!(method = %method, url = %url, "qp.http invalid HTTP method");
            return;
        };

        let mut req = self
            .http
            .request(parsed_method, &url)
            .timeout(Duration::from_millis(timeout_ms.max(1)));
        for (k, v) in headers {
            req = req.header(&k, &v);
        }
        if let Some(b) = body {
            req = req.body(b);
        }

        match req.send().await {
            Ok(resp) => {
                if !resp.status().is_success() {
                    tracing::warn!(
                        method = %method,
                        url = %url,
                        status = %resp.status(),
                        "qp.http received non-success response"
                    );
                }
            }
            Err(err) => {
                tracing::warn!(method = %method, url = %url, error = %err, "qp.http request failed");
            }
        }
    }

    async fn run_notify(title: String, body: String, subtitle: Option<String>) {
        #[cfg(target_os = "macos")]
        {
            const SCRIPT: &str = r#"on run argv
    set msg to item 1 of argv
    set ttl to item 2 of argv
    if (count of argv) >= 3 then
        set sub to item 3 of argv
        display notification msg with title ttl subtitle sub
    else
        display notification msg with title ttl
    end if
end run"#;
            let mut cmd = Command::new("osascript");
            cmd.arg("-e")
                .arg(SCRIPT)
                .arg(&body)
                .arg(&title)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            if let Some(ref sub) = subtitle {
                cmd.arg(sub);
            }
            match tokio::time::timeout(Duration::from_secs(5), cmd.output()).await {
                Ok(Ok(out)) if !out.status.success() => {
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    tracing::warn!(stderr = %stderr.trim(), "osascript notification failed");
                }
                Ok(Err(err)) => {
                    tracing::warn!(error = %err, "failed to invoke osascript for notification");
                }
                Err(_) => {
                    tracing::warn!("osascript notification timed out");
                }
                Ok(Ok(_)) => {}
            }
        }

        #[cfg(target_os = "linux")]
        {
            let full_body = match subtitle {
                Some(sub) if !sub.is_empty() => format!("{sub}\n{body}"),
                _ => body,
            };
            let mut cmd = Command::new("notify-send");
            cmd.arg(&title)
                .arg(&full_body)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            match tokio::time::timeout(Duration::from_secs(5), cmd.output()).await {
                Ok(Ok(out)) if !out.status.success() => {
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    tracing::warn!(stderr = %stderr.trim(), "notify-send failed");
                }
                Ok(Err(err)) => {
                    tracing::warn!(error = %err, "notify-send unavailable or failed");
                }
                Err(_) => {
                    tracing::warn!("notify-send timed out");
                }
                Ok(Ok(_)) => {}
            }
        }

        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            tracing::info!(
                title = %title,
                subtitle = ?subtitle,
                body = %body,
                "notification"
            );
        }
    }

    fn run_log(level: &str, message: &str) {
        match level.to_ascii_lowercase().as_str() {
            "debug" => tracing::debug!(target: "qp::lua", "{message}"),
            "info" => tracing::info!(target: "qp::lua", "{message}"),
            "warn" | "warning" => tracing::warn!(target: "qp::lua", "{message}"),
            "error" => tracing::error!(target: "qp::lua", "{message}"),
            _ => tracing::info!(target: "qp::lua", level = %level, "{message}"),
        }
    }
}

impl Default for RealActionExecutor {
    fn default() -> Self {
        Self::new()
    }
}

impl ActionExecutor for RealActionExecutor {
    fn execute(&self, cmd: LuaCommand) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            match cmd {
                LuaCommand::Exec {
                    argv,
                    cwd,
                    env,
                    timeout_ms,
                } => Self::run_exec(argv, cwd, env, timeout_ms).await,
                LuaCommand::HttpRequest {
                    method,
                    url,
                    headers,
                    body,
                    timeout_ms,
                } => {
                    self.run_http(method, url, headers, body, timeout_ms).await;
                }
                LuaCommand::Notify {
                    title,
                    body,
                    subtitle,
                } => Self::run_notify(title, body, subtitle).await,
                LuaCommand::Log { level, message } => Self::run_log(&level, &message),
                other => {
                    tracing::debug!(?other, "ignoring non-action LuaCommand in ActionExecutor");
                }
            }
        })
    }
}

/// Test double that records every outbound `LuaCommand` executed by the daemon.
#[derive(Debug, Default, Clone)]
pub struct RecordingActionExecutor {
    commands: Arc<Mutex<Vec<LuaCommand>>>,
}

impl RecordingActionExecutor {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn commands(&self) -> Vec<LuaCommand> {
        self.commands
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn take_commands(&self) -> Vec<LuaCommand> {
        self.commands
            .lock()
            .map(|mut g| std::mem::take(&mut *g))
            .unwrap_or_default()
    }
}

impl ActionExecutor for RecordingActionExecutor {
    fn execute(&self, cmd: LuaCommand) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        if let Ok(mut guard) = self.commands.lock() {
            guard.push(cmd);
        }
        Box::pin(async {})
    }
}
