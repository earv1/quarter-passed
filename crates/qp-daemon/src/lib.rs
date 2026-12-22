// SPDX-License-Identifier: GPL-3.0-only

pub mod actions;
pub mod bus;
pub mod engine;
pub mod http;
pub mod idle;
pub mod lua_host;
pub mod runtime;
pub mod scheduler;
pub mod server;
pub mod system;

pub use actions::{ActionExecutor, RealActionExecutor, RecordingActionExecutor};
pub use bus::EventBus;
pub use engine::{DaemonEngine, ReloadUpdate, MAX_LUA_RECURSION_DEPTH};
pub use http::{build_router, spawn_http_supervisor, validate_http_bind};
pub use idle::{
    default_idle_detector, detect_sleep_gap, spawn_idle_monitor, IdleDetector, MockIdleDetector,
    DEFAULT_IDLE_POLL_INTERVAL, EXT_SYSTEM_WAKE, SLEEP_GAP_THRESHOLD,
};
pub use lua_host::{LuaHostHandle, QueuedLuaCommand};
pub use runtime::{
    run_daemon, run_daemon_with_executor, run_daemon_with_integrations, DaemonOptions,
};
pub use system::SystemController;
