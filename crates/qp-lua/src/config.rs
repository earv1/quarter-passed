// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use qp_core::types::{
    ActiveSystemState, EntryFilter, NewEntry, RoundingMode, SummaryGroupBy, SummaryReport,
    SystemStartParams, TimeEntry,
};
use serde::{Deserialize, Serialize};

pub const DEFAULT_HTTP_BIND: &str = "127.0.0.1:4715";
pub const DEFAULT_TICK_INTERVAL_SECS: u64 = 15 * 60;
pub const DEFAULT_IDLE_TIMEOUT_SECS: u64 = 5 * 60;
pub const DEFAULT_BEFORE_TIMEOUT_MS: u64 = 500;
pub const DEFAULT_HANDLER_TIMEOUT_MS: u64 = 5_000;
pub const DEFAULT_LOAD_TIMEOUT_MS: u64 = 2_000;
pub const DEFAULT_ACTION_TIMEOUT_MS: u64 = 10_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpConfig {
    pub enabled: bool,
    pub bind: String,
    pub token: Option<String>,
    pub allow_remote: bool,
}

impl Default for HttpConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            bind: DEFAULT_HTTP_BIND.to_string(),
            token: None,
            allow_remote: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LuaConfig {
    pub tick_interval: Duration,
    pub idle_timeout: Option<Duration>,
    pub rounding: RoundingMode,
    pub http: HttpConfig,
    pub before_timeout_ms: u64,
    pub handler_timeout_ms: u64,
    pub load_timeout_ms: u64,
}

impl Default for LuaConfig {
    fn default() -> Self {
        Self {
            tick_interval: Duration::from_secs(DEFAULT_TICK_INTERVAL_SECS),
            idle_timeout: Some(Duration::from_secs(DEFAULT_IDLE_TIMEOUT_SECS)),
            rounding: RoundingMode::None,
            http: HttpConfig::default(),
            before_timeout_ms: DEFAULT_BEFORE_TIMEOUT_MS,
            handler_timeout_ms: DEFAULT_HANDLER_TIMEOUT_MS,
            load_timeout_ms: DEFAULT_LOAD_TIMEOUT_MS,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimerSpec {
    pub id: u64,
    pub interval: Duration,
    pub repeat: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LuaCommand {
    Start {
        entry: NewEntry,
        auto_stop: bool,
    },
    Stop {
        note: Option<String>,
        reason: Option<String>,
    },
    Switch {
        entry: NewEntry,
    },
    Emit {
        event_type: String,
        payload: serde_json::Value,
    },
    Exec {
        argv: Vec<String>,
        cwd: Option<PathBuf>,
        env: BTreeMap<String, String>,
        timeout_ms: u64,
    },
    HttpRequest {
        method: String,
        url: String,
        headers: BTreeMap<String, String>,
        body: Option<String>,
        timeout_ms: u64,
    },
    Notify {
        title: String,
        body: String,
        subtitle: Option<String>,
    },
    Log {
        level: String,
        message: String,
    },
    SystemStart(SystemStartParams),
    SystemSkip,
    SystemPause,
    SystemResume,
    SystemStop,
}

pub trait LuaBridge: Send + Sync {
    fn current(&self) -> Result<Option<TimeEntry>, String>;
    fn query(&self, filter: EntryFilter) -> Result<Vec<TimeEntry>, String>;
    fn summary(
        &self,
        filter: EntryFilter,
        group_by: SummaryGroupBy,
        rounding: Option<RoundingMode>,
    ) -> Result<SummaryReport, String>;
    fn active_system(&self) -> Result<Option<ActiveSystemState>, String> {
        Ok(None)
    }
    fn enqueue_command(&self, cmd: LuaCommand);
}

#[derive(Debug, Default, Clone, Copy)]
pub struct NoopLuaBridge;

impl LuaBridge for NoopLuaBridge {
    fn current(&self) -> Result<Option<TimeEntry>, String> {
        Ok(None)
    }

    fn query(&self, _filter: EntryFilter) -> Result<Vec<TimeEntry>, String> {
        Ok(Vec::new())
    }

    fn summary(
        &self,
        filter: EntryFilter,
        group_by: SummaryGroupBy,
        rounding: Option<RoundingMode>,
    ) -> Result<SummaryReport, String> {
        Ok(SummaryReport {
            from: filter.from,
            to: filter.to,
            group_by,
            rounding: rounding.unwrap_or_default(),
            total_secs: 0,
            rounded_total_secs: 0,
            buckets: Vec::new(),
        })
    }

    fn enqueue_command(&self, _cmd: LuaCommand) {}
}
