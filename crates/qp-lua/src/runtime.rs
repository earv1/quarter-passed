// SPDX-License-Identifier: GPL-3.0-only

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use mlua::{Function, Lua, LuaSerdeExt, MultiValue, Value};
use qp_core::glob::glob_matches;
use qp_core::paths::QpPaths;
use qp_core::protocol::{events, EventEnvelope};
use qp_core::types::{LuaStatus, SystemSummary};

use crate::api::{register_qp_module, ApiState};
use crate::config::{LuaBridge, LuaConfig, NoopLuaBridge, TimerSpec, DEFAULT_LOAD_TIMEOUT_MS};
use crate::sandbox::{configure_sandbox, run_with_timeout};
use crate::systems::{
    register_systems_preload, resolve_phase_for_def, run_hook_for_def, PhaseTransitionInput,
    ResolvedPhase, SystemBehavior, SystemHookKind,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BeforeOutcome {
    Proceed(serde_json::Value),
    Reject { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReloadOutcome {
    pub config: LuaConfig,
    pub timers: Vec<TimerSpec>,
    pub status: LuaStatus,
    pub systems: Vec<SystemSummary>,
    pub default_system: Option<String>,
}

struct ErrorDispatchGuard<'a>(&'a Cell<bool>);

impl Drop for ErrorDispatchGuard<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

pub struct LuaRuntime {
    lua: Lua,
    paths: QpPaths,
    bridge: Arc<dyn LuaBridge>,
    state: Rc<RefCell<ApiState>>,
    status: LuaStatus,
    in_lua_error_dispatch: Cell<bool>,
}

impl LuaRuntime {
    pub fn empty(paths: QpPaths, bridge: Arc<dyn LuaBridge>) -> Self {
        let (lua, state) = build_fresh_vm(&paths, Arc::clone(&bridge))
            .expect("creating default empty Lua VM should never fail");
        let status = LuaStatus {
            loaded: false,
            config_path: paths.config_file.to_string_lossy().into_owned(),
            last_reload_at: None,
            last_error: None,
            hook_count: 0,
            timer_count: 0,
        };
        Self {
            lua,
            paths,
            bridge,
            state,
            status,
            in_lua_error_dispatch: Cell::new(false),
        }
    }

    pub fn validate_file(path: &Path, paths: &QpPaths) -> Result<LuaConfig, String> {
        if !path.exists() {
            return Err(format!("config file not found: {}", path.display()));
        }
        let mut rt = Self::empty(paths.clone(), Arc::new(NoopLuaBridge));
        let outcome = rt.reload_file(path)?;
        Ok(outcome.config)
    }

    pub fn config(&self) -> LuaConfig {
        self.state.borrow().config.clone()
    }

    pub fn timers(&self) -> Vec<TimerSpec> {
        self.state.borrow().timer_specs.clone()
    }

    pub fn status(&self) -> LuaStatus {
        self.status.clone()
    }

    pub fn list_systems(&self) -> Vec<SystemSummary> {
        let st = self.state.borrow();
        let default_name = st.default_system.as_deref();
        st.systems
            .values()
            .map(|def| def.summary(default_name == Some(def.name.as_str())))
            .collect()
    }

    pub fn default_system(&self) -> Option<String> {
        self.state.borrow().default_system.clone()
    }

    pub fn system_behavior(&self, name: &str) -> Option<SystemBehavior> {
        self.state
            .borrow()
            .systems
            .get(name)
            .map(|def| def.behavior.clone())
    }

    pub fn resolve_system_phase(
        &self,
        system_name: &str,
        prev: Option<&PhaseTransitionInput>,
    ) -> Result<ResolvedPhase, String> {
        let (timeout, phases, next_phase_fn) = {
            let st = self.state.borrow();
            let def = st
                .systems
                .get(system_name)
                .ok_or_else(|| format!("unknown time system '{system_name}'"))?;
            (
                Duration::from_millis(st.config.handler_timeout_ms),
                def.phases.clone(),
                def.next_phase_fn.clone(),
            )
        };
        resolve_phase_for_def(
            &self.lua,
            system_name,
            &phases,
            next_phase_fn,
            prev,
            timeout,
        )
    }

    pub fn run_system_hook(
        &self,
        system_name: &str,
        hook: SystemHookKind,
        payload: &serde_json::Value,
    ) -> Option<String> {
        let (key_opt, timeout) = {
            let st = self.state.borrow();
            let key = st
                .systems
                .get(system_name)
                .and_then(|def| def.hook_key(hook));
            (key, Duration::from_millis(st.config.handler_timeout_ms))
        };
        let key = key_opt?;
        run_hook_for_def(&self.lua, system_name, hook, key, payload, timeout)
    }

    pub fn reload_file(&mut self, path: &Path) -> Result<ReloadOutcome, String> {
        let path_str = path.to_string_lossy().into_owned();

        if !path.exists() {
            let (new_lua, new_state) = build_fresh_vm(&self.paths, Arc::clone(&self.bridge))?;
            self.lua = new_lua;
            self.state = new_state;
            self.status = LuaStatus {
                loaded: false,
                config_path: path_str,
                last_reload_at: Some(Utc::now()),
                last_error: None,
                hook_count: 0,
                timer_count: 0,
            };
            return Ok(ReloadOutcome {
                config: self.config(),
                timers: self.timers(),
                status: self.status(),
                systems: self.list_systems(),
                default_system: self.default_system(),
            });
        }

        let source = match std::fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) => {
                let msg = format!("failed to read {}: {e}", path.display());
                self.status.last_error = Some(msg.clone());
                return Err(msg);
            }
        };

        let (new_lua, new_state) = match build_fresh_vm(&self.paths, Arc::clone(&self.bridge)) {
            Ok(pair) => pair,
            Err(e) => {
                self.status.last_error = Some(e.clone());
                return Err(e);
            }
        };

        let load_timeout = Duration::from_millis(self.state.borrow().config.load_timeout_ms);
        let chunk_name = format!("@{}", path.display());
        let exec_res = run_with_timeout(&new_lua, load_timeout, || {
            new_lua.load(&source).set_name(&chunk_name).exec()
        });

        if let Err(err) = exec_res {
            self.status.last_error = Some(err.clone());
            return Err(err);
        }

        let (config, timers, hook_count, timer_count) = {
            let st = new_state.borrow();
            (
                st.config.clone(),
                st.timer_specs.clone(),
                st.before_hooks.len() + st.on_hooks.len(),
                st.timer_specs.len(),
            )
        };

        self.lua = new_lua;
        self.state = new_state;
        self.status = LuaStatus {
            loaded: true,
            config_path: path_str,
            last_reload_at: Some(Utc::now()),
            last_error: None,
            hook_count,
            timer_count,
        };

        Ok(ReloadOutcome {
            config,
            timers,
            status: self.status(),
            systems: self.list_systems(),
            default_system: self.default_system(),
        })
    }

    pub fn run_before(
        &self,
        hook: &str,
        mut ctx: serde_json::Value,
    ) -> (BeforeOutcome, Vec<String>) {
        let (matching_keys, timeout) = {
            let st = self.state.borrow();
            let keys: Vec<_> = st
                .before_hooks
                .iter()
                .filter(|(name, _)| name == hook)
                .map(|(_, key)| Rc::clone(key))
                .collect();
            (keys, Duration::from_millis(st.config.before_timeout_ms))
        };

        let mut errors = Vec::new();

        for key in matching_keys {
            let res = run_with_timeout(&self.lua, timeout, || {
                let func: Function = self.lua.registry_value(&key)?;
                let arg = self.lua.to_value(&ctx)?;
                let ret: MultiValue = func.call(arg)?;
                parse_before_return(&self.lua, ret)
            });

            match res {
                Ok(BeforeStep::Keep) => {}
                Ok(BeforeStep::Replace(new_ctx)) => {
                    ctx = normalize_ctx_shape(&ctx, new_ctx);
                }
                Ok(BeforeStep::Reject(reason)) => {
                    return (BeforeOutcome::Reject { reason }, errors);
                }
                Err(err) => {
                    errors.push(format!("before hook '{hook}' error: {err}"));
                }
            }
        }

        (BeforeOutcome::Proceed(ctx), errors)
    }

    pub fn dispatch_event(&self, event: &EventEnvelope) -> Vec<String> {
        let is_lua_error = event.event_type == events::LUA_ERROR;
        if is_lua_error && self.in_lua_error_dispatch.get() {
            return Vec::new();
        }
        let _guard = if is_lua_error {
            self.in_lua_error_dispatch.set(true);
            Some(ErrorDispatchGuard(&self.in_lua_error_dispatch))
        } else {
            None
        };

        let (matching_keys, timeout) = {
            let st = self.state.borrow();
            let keys: Vec<_> = st
                .on_hooks
                .iter()
                .filter(|(pat, _)| glob_matches(pat, &event.event_type))
                .map(|(_, key)| Rc::clone(key))
                .collect();
            (keys, Duration::from_millis(st.config.handler_timeout_ms))
        };

        let mut errors = Vec::new();

        for key in matching_keys {
            let res = run_with_timeout(&self.lua, timeout, || {
                let func: Function = self.lua.registry_value(&key)?;
                let ev_tbl = build_event_table(&self.lua, event)?;
                func.call::<()>(ev_tbl)
            });

            if let Err(err) = res {
                let msg = format!("event handler '{}' error: {err}", event.event_type);
                if is_lua_error {
                    tracing::warn!("{msg}");
                } else {
                    errors.push(msg);
                }
            }
        }

        errors
    }

    pub fn run_timer(&self, timer_id: u64) -> Option<String> {
        let (key_opt, timeout) = {
            let st = self.state.borrow();
            (
                st.timer_callbacks.get(&timer_id).cloned(),
                Duration::from_millis(st.config.handler_timeout_ms),
            )
        };

        let key = key_opt?;
        run_with_timeout(&self.lua, timeout, || {
            let func: Function = self.lua.registry_value(&key)?;
            func.call::<()>(())
        })
        .err()
        .map(|err| format!("timer {timer_id} error: {err}"))
    }
}

enum BeforeStep {
    Keep,
    Replace(serde_json::Value),
    Reject(String),
}

fn parse_before_return(lua: &Lua, mut ret: MultiValue) -> mlua::Result<BeforeStep> {
    let Some(first) = ret.pop_front() else {
        return Ok(BeforeStep::Keep);
    };

    match first {
        Value::Nil | Value::Boolean(true) => Ok(BeforeStep::Keep),
        Value::Boolean(false) => {
            let reason = match ret.pop_front() {
                Some(Value::String(s)) => s.to_str()?.to_string(),
                _ => "rejected by lua hook".to_string(),
            };
            Ok(BeforeStep::Reject(reason))
        }
        Value::Table(tbl) => {
            if tbl.get::<Option<bool>>("cancel")?.unwrap_or(false) {
                let reason = tbl
                    .get::<Option<String>>("reason")?
                    .unwrap_or_else(|| "cancelled by lua hook".to_string());
                return Ok(BeforeStep::Reject(reason));
            }
            let val: serde_json::Value = lua.from_value(Value::Table(tbl))?;
            Ok(BeforeStep::Replace(val))
        }
        other => Err(mlua::Error::RuntimeError(format!(
            "before hook returned unsupported type '{}': expected nil, table, or false",
            other.type_name()
        ))),
    }
}

/// Lua cannot distinguish an empty array `{}` from an empty map `{}`.
/// When a `before` hook returns a modified `ctx` table, preserve empty JSON object
/// shapes from the original `ctx` (e.g. `meta = {}` becoming `[]` in mlua).
fn normalize_ctx_shape(prev: &serde_json::Value, mut next: serde_json::Value) -> serde_json::Value {
    if let (serde_json::Value::Object(prev_map), serde_json::Value::Object(next_map)) =
        (prev, &mut next)
    {
        for (k, prev_v) in prev_map {
            if let Some(next_v) = next_map.get_mut(k) {
                if prev_v.is_object() {
                    if let serde_json::Value::Array(arr) = next_v {
                        if arr.is_empty() {
                            *next_v = serde_json::Value::Object(serde_json::Map::new());
                        }
                    }
                }
            }
        }
    }
    next
}

fn build_event_table(lua: &Lua, event: &EventEnvelope) -> mlua::Result<mlua::Table> {
    let tbl = lua.create_table()?;

    if let serde_json::Value::Object(map) = &event.payload {
        for (k, v) in map {
            tbl.set(k.as_str(), lua.to_value(v)?)?;
        }
    }

    tbl.set("id", event.id.as_str())?;
    tbl.set("type", event.event_type.as_str())?;
    tbl.set("ts", event.ts.to_rfc3339())?;
    tbl.set("source", event.source.as_str())?;
    tbl.set("payload", lua.to_value(&event.payload)?)?;

    Ok(tbl)
}

fn build_fresh_vm(
    paths: &QpPaths,
    bridge: Arc<dyn LuaBridge>,
) -> Result<(Lua, Rc<RefCell<ApiState>>), String> {
    let lua = Lua::new();
    configure_sandbox(&lua)?;
    let state = Rc::new(RefCell::new(ApiState::new()));
    register_qp_module(&lua, paths, bridge, Rc::clone(&state))
        .map_err(|e| format!("failed to register qp lua module: {e}"))?;
    register_systems_preload(&lua)
        .map_err(|e| format!("failed to register qp.systems preload: {e}"))?;
    let load_timeout = Duration::from_millis(DEFAULT_LOAD_TIMEOUT_MS);
    run_with_timeout(&lua, load_timeout, || {
        lua.load(r#"require("qp.systems").register_defaults()"#)
            .set_name("@qp/register_defaults.lua")
            .exec()
    })
    .map_err(|e| format!("failed to register default time systems: {e}"))?;
    Ok((lua, state))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::sync::Mutex;

    use chrono::TimeZone;
    use qp_core::types::{
        EntryFilter, NewEntry, RoundingMode, SummaryBucket, SummaryGroupBy, SummaryReport,
        TimeEntry,
    };
    use serde_json::json;

    use crate::config::{HttpConfig, LuaCommand};

    #[derive(Default)]
    struct MockBridge {
        current_entry: Mutex<Option<TimeEntry>>,
        query_entries: Mutex<Vec<TimeEntry>>,
        commands: Mutex<Vec<LuaCommand>>,
    }

    impl MockBridge {
        fn take_commands(&self) -> Vec<LuaCommand> {
            std::mem::take(&mut *self.commands.lock().unwrap())
        }
    }

    impl LuaBridge for MockBridge {
        fn current(&self) -> Result<Option<TimeEntry>, String> {
            Ok(self.current_entry.lock().unwrap().clone())
        }

        fn query(&self, filter: EntryFilter) -> Result<Vec<TimeEntry>, String> {
            let entries = self.query_entries.lock().unwrap();
            let filtered: Vec<TimeEntry> = entries
                .iter()
                .filter(|e| filter.project.as_ref().is_none_or(|p| &e.project == p))
                .cloned()
                .collect();
            Ok(filtered)
        }

        fn summary(
            &self,
            filter: EntryFilter,
            group_by: SummaryGroupBy,
            rounding: Option<RoundingMode>,
        ) -> Result<SummaryReport, String> {
            let rounding = rounding.unwrap_or(RoundingMode::None);
            Ok(SummaryReport {
                from: filter.from,
                to: filter.to,
                group_by,
                rounding,
                total_secs: 900,
                rounded_total_secs: rounding.apply(900),
                buckets: vec![SummaryBucket {
                    key: "acme/api".to_string(),
                    total_secs: 900,
                    rounded_secs: rounding.apply(900),
                    entry_count: 1,
                }],
            })
        }

        fn enqueue_command(&self, cmd: LuaCommand) {
            self.commands.lock().unwrap().push(cmd);
        }
    }

    fn temp_paths(dir: &Path) -> QpPaths {
        QpPaths {
            config_dir: dir.join("cfg"),
            config_file: dir.join("cfg/init.lua"),
            data_dir: dir.join("data"),
            db_file: dir.join("data/quarter-passed.db"),
            state_dir: dir.join("state"),
            socket_file: dir.join("state/qp.sock"),
            pid_file: dir.join("state/qp.pid"),
            log_file: dir.join("state/daemon.log"),
        }
    }

    fn write_script(dir: &Path, name: &str, content: &str) -> PathBuf {
        let p = dir.join(name);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&p, content).unwrap();
        p
    }

    #[test]
    fn setup_parses_all_fields_and_rejects_invalid_values() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = temp_paths(tmp.path());
        let bridge = Arc::new(MockBridge::default());
        let mut rt = LuaRuntime::empty(paths.clone(), bridge);

        let script = write_script(
            tmp.path(),
            "cfg/init.lua",
            r#"
local qp = require("qp")
assert(qp == _G.qp, "require('qp') must return global qp table")
qp.setup({
    tick_interval = "5m",
    idle_timeout = "10m",
    rounding = "15m",
    http = {
        enabled = true,
        bind = "127.0.0.1:4800",
        token = "secret-tok",
        allow_remote = false,
    },
    before_timeout_ms = 250,
    handler_timeout_ms = 3000,
    load_timeout_ms = 1500,
})
"#,
        );

        let outcome = rt.reload_file(&script).unwrap();
        assert_eq!(outcome.config.tick_interval, Duration::from_secs(300));
        assert_eq!(outcome.config.idle_timeout, Some(Duration::from_secs(600)));
        assert_eq!(outcome.config.rounding, RoundingMode::Minutes(15));
        assert_eq!(
            outcome.config.http,
            HttpConfig {
                enabled: true,
                bind: "127.0.0.1:4800".to_string(),
                token: Some("secret-tok".to_string()),
                allow_remote: false,
            }
        );
        assert_eq!(outcome.config.before_timeout_ms, 250);
        assert_eq!(outcome.config.handler_timeout_ms, 3000);
        assert_eq!(outcome.config.load_timeout_ms, 1500);
        assert!(outcome.status.loaded);
        assert!(outcome.status.last_error.is_none());

        // Disable idle_timeout with false and "none"
        let disable_false = write_script(
            tmp.path(),
            "cfg/disable_false.lua",
            r#"qp.setup({ idle_timeout = false })"#,
        );
        let cfg = LuaRuntime::validate_file(&disable_false, &paths).unwrap();
        assert_eq!(cfg.idle_timeout, None);

        let disable_none = write_script(
            tmp.path(),
            "cfg/disable_none.lua",
            r#"qp.setup({ idle_timeout = "none" })"#,
        );
        let cfg = LuaRuntime::validate_file(&disable_none, &paths).unwrap();
        assert_eq!(cfg.idle_timeout, None);

        // Reject invalid duration
        let bad_dur = write_script(
            tmp.path(),
            "cfg/bad_dur.lua",
            r#"qp.setup({ tick_interval = "not-a-duration" })"#,
        );
        let err = LuaRuntime::validate_file(&bad_dur, &paths).unwrap_err();
        assert!(err.contains("invalid duration"), "unexpected err: {err}");

        // Reject missing file in validate_file
        assert!(LuaRuntime::validate_file(&tmp.path().join("nope.lua"), &paths).is_err());
    }

    #[test]
    fn before_hooks_enrich_reject_and_fail_open() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = temp_paths(tmp.path());
        let bridge = Arc::new(MockBridge::default());
        let mut rt = LuaRuntime::empty(paths, bridge);

        // Enrichment + fail-open error
        let script = write_script(
            tmp.path(),
            "cfg/enrich.lua",
            r#"
local qp = require("qp")
qp.before("entry.start", function(ctx)
    ctx.tags = ctx.tags or {}
    table.insert(ctx.tags, "auto")
    ctx.meta = ctx.meta or {}
    ctx.meta.host = qp.env.hostname
    return ctx
end)
qp.before("entry.start", function(_ctx)
    error("boom in second hook")
end)
qp.before("entry.start", function(ctx)
    ctx.note = "enriched"
    return ctx
end)
"#,
        );
        rt.reload_file(&script).unwrap();

        let initial = serde_json::to_value(NewEntry {
            project: "acme/api".to_string(),
            tags: vec!["dev".to_string()],
            note: None,
            started_at: None,
            meta: serde_json::Map::new(),
        })
        .unwrap();

        let (outcome, errors) = rt.run_before("entry.start", initial);
        assert_eq!(errors.len(), 1);
        assert!(errors[0].contains("boom in second hook"));

        match outcome {
            BeforeOutcome::Proceed(val) => {
                let entry: NewEntry = serde_json::from_value(val).unwrap();
                assert_eq!(entry.project, "acme/api");
                assert_eq!(entry.tags, vec!["dev".to_string(), "auto".to_string()]);
                assert_eq!(entry.note.as_deref(), Some("enriched"));
                assert!(entry.meta.contains_key("host"));
            }
            BeforeOutcome::Reject { reason } => panic!("expected proceed, got reject: {reason}"),
        }

        // Rejection via { cancel = true, reason = ... }
        let cancel_tbl = write_script(
            tmp.path(),
            "cfg/cancel_tbl.lua",
            r#"
qp.before("entry.start", function(ctx)
    if ctx.project == "blocked" then
        return { cancel = true, reason = "project is archived" }
    end
end)
"#,
        );
        rt.reload_file(&cancel_tbl).unwrap();
        let (outcome, errors) = rt.run_before("entry.start", json!({ "project": "blocked" }));
        assert!(errors.is_empty());
        assert_eq!(
            outcome,
            BeforeOutcome::Reject {
                reason: "project is archived".to_string()
            }
        );

        // Rejection via `return false, reason`
        let cancel_bool = write_script(
            tmp.path(),
            "cfg/cancel_bool.lua",
            r#"
qp.before("entry.stop", function(_ctx)
    return false, "cannot stop yet"
end)
"#,
        );
        rt.reload_file(&cancel_bool).unwrap();
        let (outcome, errors) = rt.run_before("entry.stop", json!({}));
        assert!(errors.is_empty());
        assert_eq!(
            outcome,
            BeforeOutcome::Reject {
                reason: "cannot stop yet".to_string()
            }
        );

        // Invalid before hook name fails on load
        let invalid_hook = write_script(
            tmp.path(),
            "cfg/bad_hook.lua",
            r#"qp.before("entry.unknown", function() end)"#,
        );
        assert!(rt.reload_file(&invalid_hook).is_err());
    }

    #[test]
    fn on_hooks_match_globs_and_expose_flattened_and_nested_payload() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = temp_paths(tmp.path());
        let bridge = Arc::new(MockBridge::default());
        let mut rt = LuaRuntime::empty(paths, bridge.clone());

        let script = write_script(
            tmp.path(),
            "cfg/hooks.lua",
            r#"
local qp = require("qp")
qp.on("entry.*", function(ev)
    qp.log.info("entry event " .. ev.type .. " mins=" .. tostring(ev.elapsed_mins) .. " nested=" .. tostring(ev.payload.elapsed_mins))
end)
qp.on("ext.git.checkout", function(ev)
    qp.switch({ project = "work/" .. ev.repo, tags = { "git" }, note = ev.branch })
end)
"#,
        );
        rt.reload_file(&script).unwrap();

        let ev1 = EventEnvelope::new(
            "entry.started",
            "daemon",
            json!({ "elapsed_mins": 42, "entry": { "project": "acme" } }),
        );
        let errs = rt.dispatch_event(&ev1);
        assert!(errs.is_empty(), "unexpected errors: {errs:?}");

        let ev2 = EventEnvelope::new(
            "ext.git.checkout",
            "git",
            json!({ "repo": "quarter-passed", "branch": "step-4" }),
        );
        let errs = rt.dispatch_event(&ev2);
        assert!(errs.is_empty(), "unexpected errors: {errs:?}");

        let cmds = bridge.take_commands();
        assert_eq!(cmds.len(), 2);
        assert_eq!(
            cmds[0],
            LuaCommand::Log {
                level: "info".to_string(),
                message: "entry event entry.started mins=42 nested=42".to_string(),
            }
        );
        match &cmds[1] {
            LuaCommand::Switch { entry } => {
                assert_eq!(entry.project, "work/quarter-passed");
                assert_eq!(entry.tags, vec!["git".to_string()]);
                assert_eq!(entry.note.as_deref(), Some("step-4"));
            }
            other => panic!("expected Switch, got {other:?}"),
        }
    }

    #[test]
    fn infinite_loop_times_out_in_load_and_handler() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = temp_paths(tmp.path());
        let bridge = Arc::new(MockBridge::default());
        let mut rt = LuaRuntime::empty(paths, bridge);

        // Configure short timeouts first
        let fast_cfg = write_script(
            tmp.path(),
            "cfg/fast.lua",
            r#"
qp.setup({ load_timeout_ms = 50, handler_timeout_ms = 50, before_timeout_ms = 50 })
qp.on("timer.tick", function(_ev)
    while true do end
end)
"#,
        );
        rt.reload_file(&fast_cfg).unwrap();

        // Handler infinite loop times out cleanly
        let ev = EventEnvelope::new("timer.tick", "daemon", json!({}));
        let errs = rt.dispatch_event(&ev);
        assert_eq!(errs.len(), 1);
        assert!(
            errs[0].contains("lua execution timed out"),
            "unexpected err: {}",
            errs[0]
        );

        // Load infinite loop times out cleanly and keeps previous VM
        let bad_load = write_script(tmp.path(), "cfg/loop.lua", "while true do end");
        let err = rt.reload_file(&bad_load).unwrap_err();
        assert!(
            err.contains("lua execution timed out"),
            "unexpected err: {err}"
        );
        assert!(rt.status().last_error.is_some());
        assert_eq!(rt.status().hook_count, 1);
    }

    #[test]
    fn syntax_error_on_reload_preserves_previous_vm_and_hooks() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = temp_paths(tmp.path());
        let bridge = Arc::new(MockBridge::default());
        let mut rt = LuaRuntime::empty(paths, bridge.clone());

        let good = write_script(
            tmp.path(),
            "cfg/init.lua",
            r#"
qp.setup({ tick_interval = "3m" })
qp.on("entry.started", function(_ev)
    qp.log.info("still alive")
end)
"#,
        );
        rt.reload_file(&good).unwrap();
        assert_eq!(rt.config().tick_interval, Duration::from_secs(180));

        // Overwrite with syntax error
        std::fs::write(&good, "this is not valid lua (((").unwrap();
        let err = rt.reload_file(&good).unwrap_err();
        assert!(!err.is_empty());
        assert_eq!(rt.status().last_error.as_deref(), Some(err.as_str()));

        // Previous VM config & hooks are still intact
        assert_eq!(rt.config().tick_interval, Duration::from_secs(180));
        let ev = EventEnvelope::new("entry.started", "daemon", json!({}));
        let errs = rt.dispatch_event(&ev);
        assert!(errs.is_empty());
        assert_eq!(
            bridge.take_commands(),
            vec![LuaCommand::Log {
                level: "info".to_string(),
                message: "still alive".to_string(),
            }]
        );

        // Removing the file resets cleanly to empty defaults
        std::fs::remove_file(&good).unwrap();
        let outcome = rt.reload_file(&good).unwrap();
        assert!(!outcome.status.loaded);
        assert_eq!(outcome.status.hook_count, 0);
        assert_eq!(outcome.config, LuaConfig::default());
    }

    #[test]
    fn lua_error_handler_errors_do_not_recurse() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = temp_paths(tmp.path());
        let bridge = Arc::new(MockBridge::default());
        let mut rt = LuaRuntime::empty(paths, bridge);

        let script = write_script(
            tmp.path(),
            "cfg/err_hook.lua",
            r#"
qp.on("lua.error", function(_ev)
    error("handler for lua.error failed")
end)
"#,
        );
        rt.reload_file(&script).unwrap();

        let ev = EventEnvelope::new("lua.error", "daemon", json!({ "message": "oops" }));
        // Must not return errors back to daemon (which would re-emit lua.error)
        let errs = rt.dispatch_event(&ev);
        assert!(errs.is_empty());
    }

    #[test]
    fn commands_timers_queries_and_env_work_end_to_end() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = temp_paths(tmp.path());
        let bridge = Arc::new(MockBridge::default());

        let sample_entry = TimeEntry {
            id: "01TEST".to_string(),
            project: "acme/api".to_string(),
            tags: vec!["dev".to_string()],
            note: Some("working".to_string()),
            started_at: Utc.with_ymd_and_hms(2026, 12, 22, 10, 0, 0).unwrap(),
            ended_at: None,
            meta: serde_json::Map::new(),
        };
        *bridge.current_entry.lock().unwrap() = Some(sample_entry.clone());
        bridge.query_entries.lock().unwrap().push(sample_entry);

        let mut rt = LuaRuntime::empty(paths.clone(), bridge.clone());

        let script = write_script(
            tmp.path(),
            "cfg/all_apis.lua",
            r#"
local qp = require("qp")

local cur = qp.current()
assert(cur ~= nil and cur.project == "acme/api")

local rows = qp.query({ project = "acme/api" })
assert(#rows == 1 and rows[1].id == "01TEST")

local sum = qp.summary({ by = "project", rounding = "15m" })
assert(sum.total_secs == 900 and sum.rounded_total_secs == 900)

assert(type(qp.env.hostname) == "string" and #qp.env.hostname > 0)
assert(type(qp.env.os) == "string" and #qp.env.os > 0)
assert(type(qp.env.config_dir) == "string")
assert(type(qp.env.data_dir) == "string")
assert(qp.env.get("QP_NONEXISTENT_VAR_XYZ_123") == nil)

qp.start({ project = "acme/web", tags = { "fe" }, note = "ui", auto_stop = true, meta = { ticket = "QP-1" } })
qp.stop({ note = "done", reason = "manual" })
qp.emit("ext.custom.ping", { ok = true })
qp.exec({ "echo", "hello" }, { cwd = "/tmp", env = { FOO = "bar" }, timeout_ms = 2500 })
qp.http.post("http://127.0.0.1:9999/hook", { event = "started" }, { headers = { ["X-Test"] = "1" }, timeout_ms = 1234 })
qp.http.get("http://127.0.0.1:9999/health")
qp.notify("Quarter Passed", "1h elapsed", { subtitle = "acme/api" })

local t1 = qp.timer.every("5m", function()
    qp.log.debug("periodic tick")
end)
local t2 = qp.timer.after("10s", function()
    qp.log.warn("one-shot")
end)
assert(t1 == 1 and t2 == 2)
"#,
        );

        let outcome = rt.reload_file(&script).unwrap();
        assert_eq!(outcome.timers.len(), 2);
        assert_eq!(
            outcome.timers[0],
            TimerSpec {
                id: 1,
                interval: Duration::from_secs(300),
                repeat: true,
            }
        );
        assert_eq!(
            outcome.timers[1],
            TimerSpec {
                id: 2,
                interval: Duration::from_secs(10),
                repeat: false,
            }
        );

        let cmds = bridge.take_commands();
        assert_eq!(cmds.len(), 7);

        match &cmds[0] {
            LuaCommand::Start { entry, auto_stop } => {
                assert_eq!(entry.project, "acme/web");
                assert_eq!(entry.tags, vec!["fe".to_string()]);
                assert_eq!(entry.note.as_deref(), Some("ui"));
                assert_eq!(entry.meta.get("ticket"), Some(&json!("QP-1")));
                assert!(*auto_stop);
            }
            other => panic!("expected Start, got {other:?}"),
        }
        assert_eq!(
            cmds[1],
            LuaCommand::Stop {
                note: Some("done".to_string()),
                reason: Some("manual".to_string()),
            }
        );
        assert_eq!(
            cmds[2],
            LuaCommand::Emit {
                event_type: "ext.custom.ping".to_string(),
                payload: json!({ "ok": true }),
            }
        );
        assert_eq!(
            cmds[3],
            LuaCommand::Exec {
                argv: vec!["echo".to_string(), "hello".to_string()],
                cwd: Some(PathBuf::from("/tmp")),
                env: BTreeMap::from([("FOO".to_string(), "bar".to_string())]),
                timeout_ms: 2500,
            }
        );
        assert_eq!(
            cmds[4],
            LuaCommand::HttpRequest {
                method: "POST".to_string(),
                url: "http://127.0.0.1:9999/hook".to_string(),
                headers: BTreeMap::from([
                    ("Content-Type".to_string(), "application/json".to_string()),
                    ("X-Test".to_string(), "1".to_string()),
                ]),
                body: Some(r#"{"event":"started"}"#.to_string()),
                timeout_ms: 1234,
            }
        );
        assert_eq!(
            cmds[5],
            LuaCommand::HttpRequest {
                method: "GET".to_string(),
                url: "http://127.0.0.1:9999/health".to_string(),
                headers: BTreeMap::new(),
                body: None,
                timeout_ms: 10_000,
            }
        );
        assert_eq!(
            cmds[6],
            LuaCommand::Notify {
                title: "Quarter Passed".to_string(),
                body: "1h elapsed".to_string(),
                subtitle: Some("acme/api".to_string()),
            }
        );

        // Execute timers
        assert!(rt.run_timer(1).is_none());
        assert!(rt.run_timer(2).is_none());
        assert_eq!(
            bridge.take_commands(),
            vec![
                LuaCommand::Log {
                    level: "debug".to_string(),
                    message: "periodic tick".to_string(),
                },
                LuaCommand::Log {
                    level: "warn".to_string(),
                    message: "one-shot".to_string(),
                },
            ]
        );
    }

    #[test]
    fn memory_limit_prevents_unbounded_allocation() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = temp_paths(tmp.path());
        let bridge = Arc::new(MockBridge::default());
        let mut rt = LuaRuntime::empty(paths, bridge);

        let oom_script = write_script(
            tmp.path(),
            "cfg/oom.lua",
            r#"
local t = {}
local chunk = string.rep("x", 1024 * 1024)
for i = 1, 200 do
    t[i] = chunk .. tostring(i)
end
"#,
        );

        let err = rt.reload_file(&oom_script).unwrap_err();
        assert!(
            err.to_lowercase().contains("memory"),
            "expected memory error, got: {err}"
        );
    }
}
