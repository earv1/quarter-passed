// SPDX-License-Identifier: GPL-3.0-only

use std::path::{Path, PathBuf};

use crate::QpError;

const APP_DIR: &str = "quarter-passed";
const MAX_RUNTIME_SOCKET_LEN: usize = 96;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QpPaths {
    pub config_dir: PathBuf,
    pub config_file: PathBuf,
    pub data_dir: PathBuf,
    pub db_file: PathBuf,
    pub state_dir: PathBuf,
    pub socket_file: PathBuf,
    pub pid_file: PathBuf,
    pub log_file: PathBuf,
}

impl QpPaths {
    pub fn resolve() -> Result<Self, QpError> {
        Self::resolve_with_env(|key| std::env::var(key).ok())
    }

    pub fn resolve_with_env<F: Fn(&str) -> Option<String>>(getenv: F) -> Result<Self, QpError> {
        let non_empty = |key: &str| getenv(key).filter(|v| !v.is_empty());

        let home = non_empty("HOME");

        let config_dir = if let Some(dir) = non_empty("QP_CONFIG_DIR") {
            PathBuf::from(dir)
        } else if let Some(xdg) = non_empty("XDG_CONFIG_HOME") {
            PathBuf::from(xdg).join(APP_DIR)
        } else if let Some(ref h) = home {
            PathBuf::from(h).join(".config").join(APP_DIR)
        } else {
            return Err(QpError::InvalidInput(
                "cannot resolve config_dir: neither QP_CONFIG_DIR, XDG_CONFIG_HOME, nor HOME is set"
                    .to_string(),
            ));
        };

        let data_dir = if let Some(dir) = non_empty("QP_DATA_DIR") {
            PathBuf::from(dir)
        } else if let Some(xdg) = non_empty("XDG_DATA_HOME") {
            PathBuf::from(xdg).join(APP_DIR)
        } else if let Some(ref h) = home {
            PathBuf::from(h).join(".local").join("share").join(APP_DIR)
        } else {
            return Err(QpError::InvalidInput(
                "cannot resolve data_dir: neither QP_DATA_DIR, XDG_DATA_HOME, nor HOME is set"
                    .to_string(),
            ));
        };

        let state_dir = if let Some(dir) = non_empty("QP_STATE_DIR") {
            PathBuf::from(dir)
        } else if let Some(xdg) = non_empty("XDG_STATE_HOME") {
            PathBuf::from(xdg).join(APP_DIR)
        } else if let Some(ref h) = home {
            PathBuf::from(h).join(".local").join("state").join(APP_DIR)
        } else {
            return Err(QpError::InvalidInput(
                "cannot resolve state_dir: neither QP_STATE_DIR, XDG_STATE_HOME, nor HOME is set"
                    .to_string(),
            ));
        };

        let socket_file = if let Some(sock) = non_empty("QP_SOCKET") {
            PathBuf::from(sock)
        } else if let Some(runtime_dir) = non_empty("XDG_RUNTIME_DIR") {
            let candidate = format!(
                "{}/quarter-passed/qp.sock",
                runtime_dir.trim_end_matches('/')
            );
            if candidate.len() <= MAX_RUNTIME_SOCKET_LEN {
                PathBuf::from(candidate)
            } else {
                state_dir.join("qp.sock")
            }
        } else {
            state_dir.join("qp.sock")
        };

        let socket_parent = socket_file
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(&state_dir);

        let pid_file = socket_parent.join("qp.pid");
        let config_file = config_dir.join("init.lua");
        let db_file = data_dir.join("quarter-passed.db");
        let log_file = state_dir.join("daemon.log");

        Ok(Self {
            config_dir,
            config_file,
            data_dir,
            db_file,
            state_dir,
            socket_file,
            pid_file,
            log_file,
        })
    }

    pub fn ensure_dirs(&self) -> Result<(), QpError> {
        std::fs::create_dir_all(&self.config_dir)?;
        std::fs::create_dir_all(&self.data_dir)?;
        create_dir_0700(&self.state_dir)?;
        if let Some(parent) = self
            .socket_file
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
        {
            create_dir_0700(parent)?;
        }
        Ok(())
    }
}

fn create_dir_0700(path: &Path) -> Result<(), QpError> {
    std::fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env_from(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        move |k: &str| map.get(k).cloned()
    }

    #[test]
    fn resolves_home_defaults() {
        let paths = QpPaths::resolve_with_env(env_from(&[("HOME", "/Users/earv1")])).unwrap();
        assert_eq!(
            paths.config_dir,
            PathBuf::from("/Users/earv1/.config/quarter-passed")
        );
        assert_eq!(
            paths.config_file,
            PathBuf::from("/Users/earv1/.config/quarter-passed/init.lua")
        );
        assert_eq!(
            paths.data_dir,
            PathBuf::from("/Users/earv1/.local/share/quarter-passed")
        );
        assert_eq!(
            paths.db_file,
            PathBuf::from("/Users/earv1/.local/share/quarter-passed/quarter-passed.db")
        );
        assert_eq!(
            paths.state_dir,
            PathBuf::from("/Users/earv1/.local/state/quarter-passed")
        );
        assert_eq!(
            paths.socket_file,
            PathBuf::from("/Users/earv1/.local/state/quarter-passed/qp.sock")
        );
        assert_eq!(
            paths.pid_file,
            PathBuf::from("/Users/earv1/.local/state/quarter-passed/qp.pid")
        );
        assert_eq!(
            paths.log_file,
            PathBuf::from("/Users/earv1/.local/state/quarter-passed/daemon.log")
        );
    }

    #[test]
    fn resolves_xdg_and_qp_overrides() {
        let paths = QpPaths::resolve_with_env(env_from(&[
            ("HOME", "/Users/earv1"),
            ("XDG_CONFIG_HOME", "/xdg/cfg"),
            ("QP_CONFIG_DIR", "/custom/cfg"),
            ("XDG_DATA_HOME", "/xdg/data"),
            ("XDG_STATE_HOME", "/xdg/state"),
            ("XDG_RUNTIME_DIR", "/run/user/1000"),
        ]))
        .unwrap();

        assert_eq!(paths.config_dir, PathBuf::from("/custom/cfg"));
        assert_eq!(paths.data_dir, PathBuf::from("/xdg/data/quarter-passed"));
        assert_eq!(paths.state_dir, PathBuf::from("/xdg/state/quarter-passed"));
        assert_eq!(
            paths.socket_file,
            PathBuf::from("/run/user/1000/quarter-passed/qp.sock")
        );
        assert_eq!(
            paths.pid_file,
            PathBuf::from("/run/user/1000/quarter-passed/qp.pid")
        );
    }

    #[test]
    fn falls_back_to_state_dir_when_runtime_socket_exceeds_limit() {
        let long_runtime = format!("/var/folders/{}", "a".repeat(80));
        let paths = QpPaths::resolve_with_env(env_from(&[
            ("HOME", "/Users/earv1"),
            ("XDG_RUNTIME_DIR", &long_runtime),
        ]))
        .unwrap();

        assert_eq!(
            paths.socket_file,
            PathBuf::from("/Users/earv1/.local/state/quarter-passed/qp.sock")
        );
    }

    #[test]
    fn qp_socket_overrides_runtime_dir() {
        let paths = QpPaths::resolve_with_env(env_from(&[
            ("HOME", "/Users/earv1"),
            ("XDG_RUNTIME_DIR", "/run/user/1000"),
            ("QP_SOCKET", "/tmp/qp-test/custom.sock"),
        ]))
        .unwrap();

        assert_eq!(paths.socket_file, PathBuf::from("/tmp/qp-test/custom.sock"));
        assert_eq!(paths.pid_file, PathBuf::from("/tmp/qp-test/qp.pid"));
    }

    #[test]
    fn ensure_dirs_creates_all_directories() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let paths = QpPaths::resolve_with_env(env_from(&[
            ("QP_CONFIG_DIR", root.join("cfg").to_str().unwrap()),
            ("QP_DATA_DIR", root.join("data").to_str().unwrap()),
            ("QP_STATE_DIR", root.join("state").to_str().unwrap()),
            ("QP_SOCKET", root.join("run/qp.sock").to_str().unwrap()),
        ]))
        .unwrap();

        paths.ensure_dirs().unwrap();
        assert!(paths.config_dir.is_dir());
        assert!(paths.data_dir.is_dir());
        assert!(paths.state_dir.is_dir());
        assert!(paths.socket_file.parent().unwrap().is_dir());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&paths.state_dir)
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o700);
        }
    }
}
