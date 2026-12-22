// SPDX-License-Identifier: GPL-3.0-only

use thiserror::Error;

#[derive(Debug, Error)]
pub enum QpError {
    #[error("timer already running: {id} ({project})")]
    AlreadyRunning { id: String, project: String },

    #[error("no timer is currently running")]
    NotRunning,

    #[error("not found: {0}")]
    NotFound(String),

    #[error("invalid input: {0}")]
    InvalidInput(String),

    #[error("rejected by hook `{hook}`: {reason}")]
    RejectedByHook { hook: String, reason: String },

    #[error("database error: {0}")]
    Database(String),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("protocol error: {0}")]
    Protocol(String),

    #[error("daemon unavailable: {0}")]
    DaemonUnavailable(String),

    #[error("rpc error ({code}): {message}")]
    Rpc { code: String, message: String },

    #[error("lua error: {0}")]
    Lua(String),
}

impl QpError {
    pub fn error_code(&self) -> &'static str {
        match self {
            Self::AlreadyRunning { .. } => "already_running",
            Self::NotRunning => "not_running",
            Self::NotFound(_) => "not_found",
            Self::InvalidInput(_) => "invalid_input",
            Self::RejectedByHook { .. } => "rejected_by_hook",
            Self::Database(_) => "database",
            Self::Io(_) => "io",
            Self::Protocol(_) => "protocol",
            Self::DaemonUnavailable(_) => "daemon_unavailable",
            Self::Rpc { .. } => "rpc",
            Self::Lua(_) => "lua",
        }
    }
}
