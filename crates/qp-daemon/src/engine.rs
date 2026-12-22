// SPDX-License-Identifier: GPL-3.0-only

use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;

use chrono::{DateTime, Utc};
use qp_core::export::export_entries;
use qp_core::paths::QpPaths;
use qp_core::protocol::{events, hooks, EventEnvelope};
use qp_core::store::Store;
use qp_core::types::{
    ActiveSystemState, DaemonInfo, EntryFilter, EntryPatch, ExportFormat, LuaStatus, NewEntry,
    RoundingMode, StatusResponse, SummaryGroupBy, SystemStartParams, SystemSummary, TimeEntry,
    UiSnapshot,
};
use qp_core::QpError;
use qp_lua::{BeforeOutcome, LuaCommand, LuaConfig, TimerSpec};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::{broadcast, mpsc as tokio_mpsc};

use crate::actions::ActionExecutor;
use crate::bus::EventBus;
use crate::lua_host::{LuaHostHandle, QueuedLuaCommand};
use crate::system::SystemController;

pub const MAX_LUA_RECURSION_DEPTH: u8 = 8;

/// Broadcast notification sent whenever `init.lua` reloads successfully.
#[derive(Debug, Clone)]
pub struct ReloadUpdate {
    pub config: LuaConfig,
    pub timers: Vec<TimerSpec>,
    pub status: LuaStatus,
}

/// Core state machine and RPC dispatcher for `qp daemon`.
pub struct DaemonEngine {
    store: Arc<Mutex<Store>>,
    bus: Arc<EventBus>,
    pub(crate) lua_host: LuaHostHandle,
    actions: Arc<dyn ActionExecutor>,
    paths: QpPaths,
    started_at: Instant,
    active_config: RwLock<LuaConfig>,
    active_http_bind: RwLock<Option<String>>,
    tz_offset_secs: i32,
    shutdown_tx: broadcast::Sender<()>,
    reload_tx: broadcast::Sender<ReloadUpdate>,
    pub(crate) system: SystemController,
}

impl DaemonEngine {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        store: Arc<Mutex<Store>>,
        bus: Arc<EventBus>,
        lua_host: LuaHostHandle,
        actions: Arc<dyn ActionExecutor>,
        paths: QpPaths,
        initial_config: LuaConfig,
        tz_offset_secs: i32,
        active_system_mirror: Arc<RwLock<Option<ActiveSystemState>>>,
        initial_systems: Vec<SystemSummary>,
        initial_default_system: Option<String>,
    ) -> Self {
        let (shutdown_tx, _) = broadcast::channel(16);
        let (reload_tx, _) = broadcast::channel(32);
        Self {
            store,
            bus,
            lua_host,
            actions,
            paths,
            started_at: Instant::now(),
            active_config: RwLock::new(initial_config),
            active_http_bind: RwLock::new(None),
            tz_offset_secs,
            shutdown_tx,
            reload_tx,
            system: SystemController::new(
                active_system_mirror,
                initial_systems,
                initial_default_system,
            ),
        }
    }

    pub fn bus(&self) -> &Arc<EventBus> {
        &self.bus
    }

    pub fn paths(&self) -> &QpPaths {
        &self.paths
    }

    pub fn lua_host(&self) -> &LuaHostHandle {
        &self.lua_host
    }

    pub fn active_config(&self) -> LuaConfig {
        self.active_config
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn http_bind(&self) -> Option<String> {
        self.active_http_bind.read().ok().and_then(|g| g.clone())
    }

    pub fn set_http_bind(&self, bind: Option<String>) {
        if let Ok(mut guard) = self.active_http_bind.write() {
            *guard = bind;
        }
    }

    pub fn subscribe_shutdown(&self) -> broadcast::Receiver<()> {
        self.shutdown_tx.subscribe()
    }

    pub fn subscribe_reload(&self) -> broadcast::Receiver<ReloadUpdate> {
        self.reload_tx.subscribe()
    }

    pub fn request_shutdown(&self) {
        let _ = self.shutdown_tx.send(());
    }

    pub fn current_entry(&self) -> Result<Option<TimeEntry>, QpError> {
        let store = self.lock_store()?;
        store.current_entry()
    }

    fn lock_store(&self) -> Result<std::sync::MutexGuard<'_, Store>, QpError> {
        self.store
            .lock()
            .map_err(|_| QpError::Database("store mutex poisoned".to_string()))
    }

    fn daemon_info(&self) -> DaemonInfo {
        let http_bind = self.active_http_bind.read().ok().and_then(|g| g.clone());
        DaemonInfo {
            version: env!("CARGO_PKG_VERSION").to_string(),
            pid: std::process::id(),
            uptime_secs: self.started_at.elapsed().as_secs(),
            socket_path: self.paths.socket_file.to_string_lossy().into_owned(),
            config_path: self.paths.config_file.to_string_lossy().into_owned(),
            http_bind,
        }
    }

    /// Publishes an event to the bus and asynchronously dispatches it to Lua handlers.
    pub fn publish_and_dispatch(self: &Arc<Self>, event: EventEnvelope, depth: u8) {
        self.bus.publish(event.clone());
        let engine = Arc::clone(self);
        tokio::spawn(async move {
            let is_lua_error = event.event_type == events::LUA_ERROR;
            let errs = engine.lua_host.dispatch_event(event, depth).await;
            if !is_lua_error {
                for err in errs {
                    engine.publish_lua_error("event", err, depth);
                }
            }
        });
    }

    pub fn publish_lua_error(self: &Arc<Self>, phase: &str, message: String, depth: u8) {
        tracing::warn!(phase = %phase, error = %message, "lua error");
        let ev = EventEnvelope::new(
            events::LUA_ERROR,
            "lua",
            json!({
                "phase": phase,
                "message": message,
            }),
        );
        self.publish_and_dispatch(ev, depth);
    }

    /// Executes a registered Lua timer callback and emits `lua.error` if it fails.
    pub async fn run_lua_timer(self: &Arc<Self>, timer_id: u64) {
        if let Some(err) = self.lua_host.run_timer(timer_id).await {
            self.publish_lua_error("timer", err, 0);
        }
    }

    /// Spawns the background task draining `LuaCommand`s emitted by Lua hooks and timers.
    pub fn spawn_command_consumer(
        self: &Arc<Self>,
        mut cmd_rx: tokio_mpsc::UnboundedReceiver<QueuedLuaCommand>,
    ) -> tokio::task::JoinHandle<()> {
        let engine = Arc::clone(self);
        let mut shutdown_rx = self.subscribe_shutdown();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = shutdown_rx.recv() => break,
                    maybe_cmd = cmd_rx.recv() => {
                        let Some(queued) = maybe_cmd else { break; };
                        engine.handle_lua_command(queued);
                    }
                }
            }
        })
    }

    fn handle_lua_command(self: &Arc<Self>, queued: QueuedLuaCommand) {
        let QueuedLuaCommand { command, depth } = queued;
        match command {
            LuaCommand::Exec { .. }
            | LuaCommand::HttpRequest { .. }
            | LuaCommand::Notify { .. }
            | LuaCommand::Log { .. } => {
                let actions = Arc::clone(&self.actions);
                tokio::spawn(async move {
                    actions.execute(command).await;
                });
            }
            LuaCommand::Start { entry, auto_stop } => {
                if depth >= MAX_LUA_RECURSION_DEPTH {
                    self.publish_lua_error(
                        "recursion",
                        format!("lua recursion depth limit ({MAX_LUA_RECURSION_DEPTH}) exceeded on qp.start"),
                        depth,
                    );
                    return;
                }
                let engine = Arc::clone(self);
                tokio::spawn(async move {
                    if let Err(err) = engine
                        .start_entry_inner(entry, auto_stop, "lua", depth + 1)
                        .await
                    {
                        tracing::warn!(error = %err, "lua qp.start failed");
                    }
                });
            }
            LuaCommand::Stop { note, reason } => {
                if depth >= MAX_LUA_RECURSION_DEPTH {
                    self.publish_lua_error(
                        "recursion",
                        format!("lua recursion depth limit ({MAX_LUA_RECURSION_DEPTH}) exceeded on qp.stop"),
                        depth,
                    );
                    return;
                }
                let engine = Arc::clone(self);
                tokio::spawn(async move {
                    if let Err(err) = engine
                        .stop_entry_inner(note, None, reason, "lua", depth + 1)
                        .await
                    {
                        tracing::warn!(error = %err, "lua qp.stop failed");
                    }
                });
            }
            LuaCommand::Switch { entry } => {
                if depth >= MAX_LUA_RECURSION_DEPTH {
                    self.publish_lua_error(
                        "recursion",
                        format!("lua recursion depth limit ({MAX_LUA_RECURSION_DEPTH}) exceeded on qp.switch"),
                        depth,
                    );
                    return;
                }
                let engine = Arc::clone(self);
                tokio::spawn(async move {
                    if let Err(err) = engine.switch_entry_inner(entry, "lua", depth + 1).await {
                        tracing::warn!(error = %err, "lua qp.switch failed");
                    }
                });
            }
            LuaCommand::Emit {
                event_type,
                payload,
            } => {
                if depth >= MAX_LUA_RECURSION_DEPTH {
                    self.publish_lua_error(
                        "recursion",
                        format!("lua recursion depth limit ({MAX_LUA_RECURSION_DEPTH}) exceeded on qp.emit"),
                        depth,
                    );
                    return;
                }
                if let Err(err) =
                    self.emit_event_inner(event_type, "lua".to_string(), payload, depth + 1)
                {
                    tracing::warn!(error = %err, "lua qp.emit failed");
                }
            }
            LuaCommand::SystemStart(params) => {
                if depth >= MAX_LUA_RECURSION_DEPTH {
                    self.publish_lua_error(
                        "recursion",
                        format!(
                            "lua recursion depth limit ({MAX_LUA_RECURSION_DEPTH}) exceeded on qp.system.start"
                        ),
                        depth,
                    );
                    return;
                }
                let engine = Arc::clone(self);
                tokio::spawn(async move {
                    if let Err(err) = engine.system_start(params, "lua", depth + 1).await {
                        tracing::warn!(error = %err, "lua qp.system.start failed");
                    }
                });
            }
            LuaCommand::SystemSkip => {
                if depth >= MAX_LUA_RECURSION_DEPTH {
                    self.publish_lua_error(
                        "recursion",
                        format!(
                            "lua recursion depth limit ({MAX_LUA_RECURSION_DEPTH}) exceeded on qp.system.skip"
                        ),
                        depth,
                    );
                    return;
                }
                let engine = Arc::clone(self);
                tokio::spawn(async move {
                    if let Err(err) = engine.system_skip("lua", depth + 1).await {
                        tracing::warn!(error = %err, "lua qp.system.skip failed");
                    }
                });
            }
            LuaCommand::SystemPause => {
                if depth >= MAX_LUA_RECURSION_DEPTH {
                    self.publish_lua_error(
                        "recursion",
                        format!(
                            "lua recursion depth limit ({MAX_LUA_RECURSION_DEPTH}) exceeded on qp.system.pause"
                        ),
                        depth,
                    );
                    return;
                }
                let engine = Arc::clone(self);
                tokio::spawn(async move {
                    if let Err(err) = engine.system_pause("lua", depth + 1).await {
                        tracing::warn!(error = %err, "lua qp.system.pause failed");
                    }
                });
            }
            LuaCommand::SystemResume => {
                if depth >= MAX_LUA_RECURSION_DEPTH {
                    self.publish_lua_error(
                        "recursion",
                        format!(
                            "lua recursion depth limit ({MAX_LUA_RECURSION_DEPTH}) exceeded on qp.system.resume"
                        ),
                        depth,
                    );
                    return;
                }
                let engine = Arc::clone(self);
                tokio::spawn(async move {
                    if let Err(err) = engine.system_resume("lua", depth + 1).await {
                        tracing::warn!(error = %err, "lua qp.system.resume failed");
                    }
                });
            }
            LuaCommand::SystemStop => {
                if depth >= MAX_LUA_RECURSION_DEPTH {
                    self.publish_lua_error(
                        "recursion",
                        format!(
                            "lua recursion depth limit ({MAX_LUA_RECURSION_DEPTH}) exceeded on qp.system.stop"
                        ),
                        depth,
                    );
                    return;
                }
                let engine = Arc::clone(self);
                tokio::spawn(async move {
                    if let Err(err) = engine.system_stop(None, "lua", depth + 1).await {
                        tracing::warn!(error = %err, "lua qp.system.stop failed");
                    }
                });
            }
        }
    }

    /// Emits a custom or external event onto the bus and dispatches it to Lua handlers.
    pub fn emit_event(
        self: &Arc<Self>,
        event_type: String,
        source: Option<String>,
        payload: serde_json::Value,
    ) -> Result<EventEnvelope, QpError> {
        self.emit_event_inner(
            event_type,
            source.unwrap_or_else(|| "external".to_string()),
            payload,
            0,
        )
    }

    fn emit_event_inner(
        self: &Arc<Self>,
        event_type: String,
        source: String,
        payload: serde_json::Value,
        depth: u8,
    ) -> Result<EventEnvelope, QpError> {
        let trimmed = event_type.trim();
        if trimmed.is_empty() {
            return Err(QpError::InvalidInput(
                "event type must not be empty".to_string(),
            ));
        }
        let ev = EventEnvelope::new(trimmed.to_string(), source, payload);
        self.publish_and_dispatch(ev.clone(), depth);
        Ok(ev)
    }

    /// Dispatches a JSON-RPC method call.
    pub async fn handle_rpc(
        self: &Arc<Self>,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, QpError> {
        match method {
            "ping" => Ok(json!({ "version": env!("CARGO_PKG_VERSION") })),
            "status" => {
                let status = self.build_status()?;
                to_json(&status)
            }
            "start" => {
                let (entry, auto_stop) = parse_start_params(params)?;
                let started = self
                    .start_entry_inner(entry, auto_stop, "daemon", 0)
                    .await?;
                to_json(&started)
            }
            "stop" => {
                let req: StopParams = decode_params_or_default(params)?;
                let stopped = self
                    .stop_entry_inner(req.note, req.ended_at, req.reason, "daemon", 0)
                    .await?;
                to_json(&stopped)
            }
            "switch" => {
                let entry = parse_switch_params(params)?;
                let started = self.switch_entry_inner(entry, "daemon", 0).await?;
                to_json(&started)
            }
            "edit" => {
                let req: EditParams = decode_params(params)?;
                let updated = self
                    .edit_entry_inner(req.id, req.patch, "daemon", 0)
                    .await?;
                to_json(&updated)
            }
            "delete" => {
                let req: DeleteParams = decode_params(params)?;
                let deleted = self.delete_entry_inner(req.id, "daemon", 0)?;
                to_json(&deleted)
            }
            "log" => {
                let filter: EntryFilter = decode_params_or_default(params)?;
                let entries = {
                    let store = self.lock_store()?;
                    store.query_entries(&filter)?
                };
                to_json(&entries)
            }
            "report" => {
                let req: ReportParams = decode_params_or_default(params)?;
                let rounding = req
                    .rounding
                    .unwrap_or_else(|| self.active_config().rounding);
                let report = {
                    let store = self.lock_store()?;
                    store.summarize(
                        &req.filter,
                        req.group_by,
                        rounding,
                        self.tz_offset_secs,
                        Utc::now(),
                    )?
                };
                to_json(&report)
            }
            "export" => {
                let req: ExportParams = decode_params_or_default(params)?;
                let entries = {
                    let store = self.lock_store()?;
                    store.query_entries(&req.filter)?
                };
                let exported = export_entries(&entries, req.format, Utc::now())?;
                to_json(&exported)
            }
            "recent_projects" => {
                let req: LimitParams = decode_params_or_default(params)?;
                let limit = req.limit.unwrap_or(10);
                let projects = {
                    let store = self.lock_store()?;
                    store.recent_projects(limit)?
                };
                to_json(&projects)
            }
            "recent_events" => {
                let req: LimitParams = decode_params_or_default(params)?;
                let limit = req.limit.unwrap_or(50);
                let recent = self.bus.recent(limit);
                to_json(&recent)
            }
            "snapshot" => {
                let snapshot = self.build_snapshot().await?;
                to_json(&snapshot)
            }
            "reload" => {
                let status = self.reload_config().await?;
                to_json(&status)
            }
            "system.list" => {
                let systems = self.system_list();
                to_json(&systems)
            }
            "system.status" => {
                let active = self.system_status();
                to_json(&active)
            }
            "system.start" => {
                let req: SystemStartParams = decode_params_or_default(params)?;
                let active = self.system_start(req, "daemon", 0).await?;
                to_json(&active)
            }
            "system.skip" => {
                let active = self.system_skip("daemon", 0).await?;
                to_json(&active)
            }
            "system.pause" => {
                let active = self.system_pause("daemon", 0).await?;
                to_json(&active)
            }
            "system.resume" => {
                let active = self.system_resume("daemon", 0).await?;
                to_json(&active)
            }
            "system.stop" => {
                let stopped = self.system_stop(None, "daemon", 0).await?;
                to_json(&stopped)
            }
            "shutdown" => {
                self.request_shutdown();
                Ok(json!({ "ok": true }))
            }
            other => Err(QpError::InvalidInput(format!(
                "unknown RPC method '{other}'"
            ))),
        }
    }

    pub fn build_status(&self) -> Result<StatusResponse, QpError> {
        let now = Utc::now();
        let (running, today_total_secs) = {
            let store = self.lock_store()?;
            let running = store.current_entry()?;
            let today_total_secs = store.today_total_secs(self.tz_offset_secs, now)?;
            (running, today_total_secs)
        };
        let elapsed_secs = running.as_ref().map(|e| e.duration_secs(now));
        Ok(StatusResponse {
            running,
            elapsed_secs,
            today_total_secs,
            daemon: self.daemon_info(),
            active_system: self.system_status(),
        })
    }

    pub async fn build_snapshot(&self) -> Result<UiSnapshot, QpError> {
        let now = Utc::now();
        let (running, today_total_secs, today_entries, recent_projects) = {
            let store = self.lock_store()?;
            let running = store.current_entry()?;
            let today_total_secs = store.today_total_secs(self.tz_offset_secs, now)?;
            let today_entries = store.today_entries(self.tz_offset_secs, now)?;
            let recent_projects = store.recent_projects(10)?;
            (running, today_total_secs, today_entries, recent_projects)
        };
        let elapsed_secs = running.as_ref().map(|e| e.duration_secs(now));
        let active_system = self.system_status();
        let available_systems = self.system_list();
        let status = StatusResponse {
            running,
            elapsed_secs,
            today_total_secs,
            daemon: self.daemon_info(),
            active_system: active_system.clone(),
        };
        let lua = self.lua_host.status().await;
        Ok(UiSnapshot {
            status,
            today_entries,
            recent_projects,
            lua,
            active_system,
            available_systems,
        })
    }

    pub async fn reload_config(self: &Arc<Self>) -> Result<LuaStatus, QpError> {
        match self.lua_host.reload(self.paths.config_file.clone()).await {
            Ok(outcome) => {
                if let Ok(mut guard) = self.active_config.write() {
                    *guard = outcome.config.clone();
                }
                self.on_systems_reloaded(outcome.systems, outcome.default_system)
                    .await;
                let _ = self.reload_tx.send(ReloadUpdate {
                    config: outcome.config,
                    timers: outcome.timers,
                    status: outcome.status.clone(),
                });
                let ev = EventEnvelope::new(
                    events::CONFIG_RELOADED,
                    "daemon",
                    json!({ "status": outcome.status }),
                );
                self.publish_and_dispatch(ev, 0);
                Ok(outcome.status)
            }
            Err(err) => {
                self.publish_lua_error("reload", err.clone(), 0);
                Err(QpError::Lua(err))
            }
        }
    }

    pub(crate) async fn start_entry_inner(
        self: &Arc<Self>,
        entry: NewEntry,
        auto_stop: bool,
        source: &str,
        depth: u8,
    ) -> Result<TimeEntry, QpError> {
        let ctx = serde_json::to_value(&entry)
            .map_err(|e| QpError::Protocol(format!("failed to serialize start ctx: {e}")))?;
        let (outcome, errs) = self.lua_host.run_before(hooks::ENTRY_START, ctx).await;
        for err in errs {
            self.publish_lua_error("before", err, depth);
        }
        let modified_ctx = match outcome {
            BeforeOutcome::Proceed(v) => v,
            BeforeOutcome::Reject { reason } => {
                return Err(QpError::RejectedByHook {
                    hook: hooks::ENTRY_START.to_string(),
                    reason,
                });
            }
        };
        let modified_entry: NewEntry = serde_json::from_value(modified_ctx)
            .map_err(|e| QpError::Lua(format!("entry.start hook returned invalid entry: {e}")))?;

        let (stopped, started) = {
            let mut store = self.lock_store()?;
            store.start_entry(modified_entry, auto_stop, Utc::now())?
        };

        if let Some(prev) = stopped {
            self.publish_and_dispatch(
                EventEnvelope::new(events::ENTRY_STOPPED, source, json!({ "entry": prev })),
                depth,
            );
        }
        self.publish_and_dispatch(
            EventEnvelope::new(events::ENTRY_STARTED, source, json!({ "entry": started })),
            depth,
        );
        Ok(started)
    }

    pub(crate) async fn stop_entry_inner(
        self: &Arc<Self>,
        note: Option<String>,
        ended_at: Option<DateTime<Utc>>,
        reason: Option<String>,
        source: &str,
        depth: u8,
    ) -> Result<TimeEntry, QpError> {
        let running = {
            let store = self.lock_store()?;
            store.current_entry()?
        }
        .ok_or(QpError::NotRunning)?;

        let ctx = json!({
            "entry": running,
            "note": note,
            "ended_at": ended_at,
            "reason": reason,
        });
        let (outcome, errs) = self.lua_host.run_before(hooks::ENTRY_STOP, ctx).await;
        for err in errs {
            self.publish_lua_error("before", err, depth);
        }
        let modified_ctx = match outcome {
            BeforeOutcome::Proceed(v) => v,
            BeforeOutcome::Reject { reason } => {
                return Err(QpError::RejectedByHook {
                    hook: hooks::ENTRY_STOP.to_string(),
                    reason,
                });
            }
        };

        let final_note: Option<String> = modified_ctx
            .get("note")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or(None);
        let final_ended_at: Option<DateTime<Utc>> = modified_ctx
            .get("ended_at")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or(None);

        let stopped = {
            let mut store = self.lock_store()?;
            store.stop_active(final_note, final_ended_at, Utc::now())?
        };

        self.publish_and_dispatch(
            EventEnvelope::new(events::ENTRY_STOPPED, source, json!({ "entry": stopped })),
            depth,
        );
        Ok(stopped)
    }

    async fn switch_entry_inner(
        self: &Arc<Self>,
        entry: NewEntry,
        source: &str,
        depth: u8,
    ) -> Result<TimeEntry, QpError> {
        let running = {
            let store = self.lock_store()?;
            store.current_entry()?
        };

        if let Some(ref current) = running {
            let stop_ctx = json!({
                "entry": current,
                "note": serde_json::Value::Null,
                "reason": "switch",
            });
            let (outcome, errs) = self.lua_host.run_before(hooks::ENTRY_STOP, stop_ctx).await;
            for err in errs {
                self.publish_lua_error("before", err, depth);
            }
            if let BeforeOutcome::Reject { reason } = outcome {
                return Err(QpError::RejectedByHook {
                    hook: hooks::ENTRY_STOP.to_string(),
                    reason,
                });
            }
        }

        let start_ctx = serde_json::to_value(&entry)
            .map_err(|e| QpError::Protocol(format!("failed to serialize switch ctx: {e}")))?;
        let (outcome, errs) = self
            .lua_host
            .run_before(hooks::ENTRY_START, start_ctx)
            .await;
        for err in errs {
            self.publish_lua_error("before", err, depth);
        }
        let modified_ctx = match outcome {
            BeforeOutcome::Proceed(v) => v,
            BeforeOutcome::Reject { reason } => {
                return Err(QpError::RejectedByHook {
                    hook: hooks::ENTRY_START.to_string(),
                    reason,
                });
            }
        };
        let modified_entry: NewEntry = serde_json::from_value(modified_ctx)
            .map_err(|e| QpError::Lua(format!("entry.start hook returned invalid entry: {e}")))?;

        let (stopped, started) = {
            let mut store = self.lock_store()?;
            store.switch_entry(modified_entry, Utc::now())?
        };

        if let Some(ref prev) = stopped {
            self.publish_and_dispatch(
                EventEnvelope::new(events::ENTRY_STOPPED, source, json!({ "entry": prev })),
                depth,
            );
        }
        self.publish_and_dispatch(
            EventEnvelope::new(events::ENTRY_STARTED, source, json!({ "entry": started })),
            depth,
        );
        self.publish_and_dispatch(
            EventEnvelope::new(
                events::ENTRY_SWITCHED,
                source,
                json!({ "from": stopped, "to": started }),
            ),
            depth,
        );
        Ok(started)
    }

    async fn edit_entry_inner(
        self: &Arc<Self>,
        id: String,
        patch: EntryPatch,
        source: &str,
        depth: u8,
    ) -> Result<TimeEntry, QpError> {
        let existing = {
            let store = self.lock_store()?;
            store
                .get_entry(&id)?
                .ok_or_else(|| QpError::NotFound(format!("entry '{id}' not found")))?
        };

        let ctx = json!({
            "id": existing.id,
            "entry": existing,
            "patch": patch,
        });
        let (outcome, errs) = self.lua_host.run_before(hooks::ENTRY_UPDATE, ctx).await;
        for err in errs {
            self.publish_lua_error("before", err, depth);
        }
        let modified_ctx = match outcome {
            BeforeOutcome::Proceed(v) => v,
            BeforeOutcome::Reject { reason } => {
                return Err(QpError::RejectedByHook {
                    hook: hooks::ENTRY_UPDATE.to_string(),
                    reason,
                });
            }
        };
        let modified_patch: EntryPatch = match modified_ctx.get("patch") {
            Some(v) => serde_json::from_value(v.clone()).map_err(|e| {
                QpError::Lua(format!("entry.update hook returned invalid patch: {e}"))
            })?,
            None => EntryPatch::default(),
        };

        let updated = {
            let mut store = self.lock_store()?;
            store.update_entry(&existing.id, modified_patch, Utc::now())?
        };

        self.publish_and_dispatch(
            EventEnvelope::new(
                events::ENTRY_UPDATED,
                source,
                json!({ "previous": existing, "entry": updated }),
            ),
            depth,
        );
        Ok(updated)
    }

    fn delete_entry_inner(
        self: &Arc<Self>,
        id: String,
        source: &str,
        depth: u8,
    ) -> Result<TimeEntry, QpError> {
        let deleted = {
            let mut store = self.lock_store()?;
            store.delete_entry(&id)?
        };
        self.publish_and_dispatch(
            EventEnvelope::new(events::ENTRY_DELETED, source, json!({ "entry": deleted })),
            depth,
        );
        Ok(deleted)
    }
}

#[derive(Debug, Default, Deserialize)]
struct StopParams {
    #[serde(default)]
    note: Option<String>,
    #[serde(default)]
    ended_at: Option<DateTime<Utc>>,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Debug, Deserialize)]
struct EditParams {
    id: String,
    #[serde(default)]
    patch: EntryPatch,
}

#[derive(Debug, Deserialize)]
struct DeleteParams {
    id: String,
}

#[derive(Debug, Default, Deserialize)]
struct ReportParams {
    #[serde(default)]
    filter: EntryFilter,
    #[serde(default)]
    group_by: SummaryGroupBy,
    #[serde(default)]
    rounding: Option<RoundingMode>,
}

#[derive(Debug, Default, Deserialize)]
struct ExportParams {
    #[serde(default)]
    filter: EntryFilter,
    #[serde(default)]
    format: ExportFormat,
}

#[derive(Debug, Default, Deserialize)]
struct LimitParams {
    #[serde(default)]
    limit: Option<usize>,
}

fn parse_start_params(params: serde_json::Value) -> Result<(NewEntry, bool), QpError> {
    if let Some(entry_val) = params.get("entry") {
        let entry: NewEntry = serde_json::from_value(entry_val.clone())
            .map_err(|e| QpError::InvalidInput(format!("invalid start entry: {e}")))?;
        let auto_stop = params
            .get("auto_stop")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        Ok((entry, auto_stop))
    } else {
        let auto_stop = params
            .get("auto_stop")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let entry: NewEntry = serde_json::from_value(params)
            .map_err(|e| QpError::InvalidInput(format!("invalid start params: {e}")))?;
        Ok((entry, auto_stop))
    }
}

fn parse_switch_params(params: serde_json::Value) -> Result<NewEntry, QpError> {
    if let Some(entry_val) = params.get("entry") {
        serde_json::from_value(entry_val.clone())
            .map_err(|e| QpError::InvalidInput(format!("invalid switch entry: {e}")))
    } else {
        serde_json::from_value(params)
            .map_err(|e| QpError::InvalidInput(format!("invalid switch params: {e}")))
    }
}

fn decode_params<T: serde::de::DeserializeOwned>(params: serde_json::Value) -> Result<T, QpError> {
    serde_json::from_value(params)
        .map_err(|e| QpError::InvalidInput(format!("invalid RPC params: {e}")))
}

fn decode_params_or_default<T: Default + serde::de::DeserializeOwned>(
    params: serde_json::Value,
) -> Result<T, QpError> {
    if params.is_null() {
        return Ok(T::default());
    }
    decode_params(params)
}

fn to_json<T: serde::Serialize>(val: &T) -> Result<serde_json::Value, QpError> {
    serde_json::to_value(val).map_err(|e| QpError::Protocol(format!("serialization error: {e}")))
}
