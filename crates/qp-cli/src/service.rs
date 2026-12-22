// SPDX-License-Identifier: GPL-3.0-only

use std::path::{Path, PathBuf};
use std::process::Command;

use qp_core::client::QpClient;
use qp_core::paths::QpPaths;
use qp_core::QpError;
use serde_json::json;

use crate::args::ServiceAction;

pub const LAUNCHD_LABEL: &str = "com.earv1.quarter-passed.daemon";
pub const SYSTEMD_UNIT_NAME: &str = "quarter-passed.service";

pub fn render_launchd_plist(exe: &Path, log_path: &Path) -> String {
    let exe_esc = xml_escape(&exe.display().to_string());
    let log_esc = xml_escape(&log_path.display().to_string());

    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{LAUNCHD_LABEL}</string>
    <key>ProgramArguments</key>
    <array>
        <string>{exe_esc}</string>
        <string>daemon</string>
        <string>--foreground</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <true/>
    <key>StandardOutPath</key>
    <string>{log_esc}</string>
    <key>StandardErrorPath</key>
    <string>{log_esc}</string>
</dict>
</plist>
"#
    )
}

pub fn render_systemd_unit(exe: &Path) -> String {
    let exe_str = exe.display();
    format!(
        r#"[Unit]
Description=Quarter Passed Daemon
After=default.target

[Service]
Type=simple
ExecStart={exe_str} daemon --foreground
ExecReload=/bin/kill -HUP $MAINPID
Restart=on-failure
RestartSec=2

[Install]
WantedBy=default.target
"#
    )
}

fn xml_escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

pub fn run_service_action(
    action: ServiceAction,
    paths: &QpPaths,
    client: &QpClient,
    json_mode: bool,
) -> Result<(), QpError> {
    if cfg!(target_os = "macos") {
        run_launchd_action(action, paths, client, json_mode)
    } else if cfg!(target_os = "linux") {
        run_systemd_action(action, client, json_mode)
    } else {
        Err(QpError::InvalidInput(
            "service management is only supported on macOS (launchd) and Linux (systemd)"
                .to_string(),
        ))
    }
}

fn home_dir() -> Result<PathBuf, QpError> {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| QpError::InvalidInput("HOME is not set".to_string()))
}

fn launchd_plist_path() -> Result<PathBuf, QpError> {
    Ok(home_dir()?
        .join("Library")
        .join("LaunchAgents")
        .join(format!("{LAUNCHD_LABEL}.plist")))
}

fn systemd_unit_path() -> Result<PathBuf, QpError> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().unwrap_or_default().join(".config"));
    Ok(base.join("systemd").join("user").join(SYSTEMD_UNIT_NAME))
}

#[cfg(unix)]
fn current_uid() -> u32 {
    // SAFETY: `geteuid` has no preconditions and always succeeds.
    unsafe { libc::geteuid() }
}

#[cfg(not(unix))]
fn current_uid() -> u32 {
    0
}

fn run_launchd_action(
    action: ServiceAction,
    paths: &QpPaths,
    client: &QpClient,
    json_mode: bool,
) -> Result<(), QpError> {
    let plist_path = launchd_plist_path()?;
    let uid = current_uid();
    let domain = format!("gui/{uid}");
    let service_target = format!("{domain}/{LAUNCHD_LABEL}");

    match action {
        ServiceAction::Install => {
            if let Some(parent) = plist_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            paths.ensure_dirs()?;
            let exe = std::env::current_exe()?;
            let content = render_launchd_plist(&exe, &paths.log_file);
            std::fs::write(&plist_path, content)?;

            // Bootout first if already loaded so bootstrap is idempotent.
            let _ = Command::new("launchctl")
                .args(["bootout", &service_target])
                .output();

            let out = Command::new("launchctl")
                .args(["bootstrap", &domain])
                .arg(&plist_path)
                .output()?;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr);
                return Err(QpError::Io(std::io::Error::other(format!(
                    "launchctl bootstrap failed: {}",
                    stderr.trim()
                ))));
            }

            if json_mode {
                println!(
                    "{}",
                    json!({
                        "installed": true,
                        "platform": "macos",
                        "label": LAUNCHD_LABEL,
                        "plist": plist_path,
                    })
                );
            } else {
                println!("Installed launchd service at {}", plist_path.display());
            }
            Ok(())
        }
        ServiceAction::Uninstall => {
            let _ = Command::new("launchctl")
                .args(["bootout", &service_target])
                .output();
            if plist_path.exists() {
                std::fs::remove_file(&plist_path)?;
            }
            if json_mode {
                println!(
                    "{}",
                    json!({
                        "uninstalled": true,
                        "platform": "macos",
                        "label": LAUNCHD_LABEL,
                        "plist": plist_path,
                    })
                );
            } else {
                println!("Uninstalled launchd service ({})", plist_path.display());
            }
            Ok(())
        }
        ServiceAction::Status => {
            let launchctl_out = Command::new("launchctl")
                .args(["print", &service_target])
                .output()?;
            let loaded = launchctl_out.status.success();
            let daemon_running = client.ping().is_ok();

            if json_mode {
                println!(
                    "{}",
                    json!({
                        "platform": "macos",
                        "label": LAUNCHD_LABEL,
                        "plist": plist_path,
                        "plist_exists": plist_path.exists(),
                        "loaded": loaded,
                        "daemon_running": daemon_running,
                    })
                );
            } else {
                println!("Service: {LAUNCHD_LABEL} (launchd)");
                println!(
                    "Plist:   {} (exists: {})",
                    plist_path.display(),
                    plist_path.exists()
                );
                println!("Loaded:  {loaded}");
                println!(
                    "Daemon:  {}",
                    if daemon_running { "running" } else { "stopped" }
                );
            }
            Ok(())
        }
    }
}

fn run_systemd_action(
    action: ServiceAction,
    client: &QpClient,
    json_mode: bool,
) -> Result<(), QpError> {
    let unit_path = systemd_unit_path()?;

    match action {
        ServiceAction::Install => {
            if let Some(parent) = unit_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let exe = std::env::current_exe()?;
            let content = render_systemd_unit(&exe);
            std::fs::write(&unit_path, content)?;

            run_systemctl(&["--user", "daemon-reload"])?;
            run_systemctl(&["--user", "enable", "--now", SYSTEMD_UNIT_NAME])?;

            if json_mode {
                println!(
                    "{}",
                    json!({
                        "installed": true,
                        "platform": "linux",
                        "unit": SYSTEMD_UNIT_NAME,
                        "path": unit_path,
                    })
                );
            } else {
                println!("Installed systemd user service at {}", unit_path.display());
            }
            Ok(())
        }
        ServiceAction::Uninstall => {
            let _ = Command::new("systemctl")
                .args(["--user", "disable", "--now", SYSTEMD_UNIT_NAME])
                .output();
            if unit_path.exists() {
                std::fs::remove_file(&unit_path)?;
            }
            let _ = Command::new("systemctl")
                .args(["--user", "daemon-reload"])
                .output();

            if json_mode {
                println!(
                    "{}",
                    json!({
                        "uninstalled": true,
                        "platform": "linux",
                        "unit": SYSTEMD_UNIT_NAME,
                        "path": unit_path,
                    })
                );
            } else {
                println!("Uninstalled systemd user service ({})", unit_path.display());
            }
            Ok(())
        }
        ServiceAction::Status => {
            let out = Command::new("systemctl")
                .args(["--user", "is-active", SYSTEMD_UNIT_NAME])
                .output()?;
            let active = out.status.success();
            let daemon_running = client.ping().is_ok();

            if json_mode {
                println!(
                    "{}",
                    json!({
                        "platform": "linux",
                        "unit": SYSTEMD_UNIT_NAME,
                        "path": unit_path,
                        "unit_exists": unit_path.exists(),
                        "active": active,
                        "daemon_running": daemon_running,
                    })
                );
            } else {
                println!("Service: {SYSTEMD_UNIT_NAME} (systemd --user)");
                println!(
                    "Unit:    {} (exists: {})",
                    unit_path.display(),
                    unit_path.exists()
                );
                println!("Active:  {active}");
                println!(
                    "Daemon:  {}",
                    if daemon_running { "running" } else { "stopped" }
                );
            }
            Ok(())
        }
    }
}

fn run_systemctl(args: &[&str]) -> Result<(), QpError> {
    let out = Command::new("systemctl").args(args).output()?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(QpError::Io(std::io::Error::other(format!(
            "systemctl {} failed: {}",
            args.join(" "),
            stderr.trim()
        ))));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_valid_launchd_plist() {
        let plist = render_launchd_plist(
            Path::new("/usr/local/bin/qp"),
            Path::new("/Users/earv1/.local/state/quarter-passed/daemon.log"),
        );
        assert!(plist.contains("<string>com.earv1.quarter-passed.daemon</string>"));
        assert!(plist.contains("<string>/usr/local/bin/qp</string>"));
        assert!(plist.contains("<string>daemon</string>"));
        assert!(plist.contains("<string>--foreground</string>"));
        assert!(plist.contains("<key>KeepAlive</key>\n    <true/>"));
        assert!(plist.contains("<key>RunAtLoad</key>\n    <true/>"));
        assert!(plist.contains("/Users/earv1/.local/state/quarter-passed/daemon.log"));
    }

    #[test]
    fn renders_valid_systemd_unit() {
        let unit = render_systemd_unit(Path::new("/usr/local/bin/qp"));
        assert!(unit.contains("ExecStart=/usr/local/bin/qp daemon --foreground"));
        assert!(unit.contains("Restart=on-failure"));
        assert!(unit.contains("ExecReload=/bin/kill -HUP $MAINPID"));
        assert!(unit.contains("WantedBy=default.target"));
    }
}
