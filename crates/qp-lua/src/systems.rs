// SPDX-License-Identifier: GPL-3.0-only

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use mlua::{Function, Lua, LuaSerdeExt, RegistryKey, Table, Value};
use qp_core::duration::parse_duration;
use qp_core::types::{SystemPhaseKind, SystemStartParams, SystemSummary};

use crate::api::ApiState;
use crate::config::{LuaBridge, LuaCommand};
use crate::sandbox::run_with_timeout;

const SYSTEMS_LUA_SOURCE: &str = include_str!("systems.lua");

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemPhaseDef {
    pub name: String,
    pub kind: SystemPhaseKind,
    pub duration: Option<Duration>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemBehavior {
    pub auto_stop_entry_on_break: bool,
    pub auto_resume_entry_on_work: bool,
    pub auto_advance: bool,
    pub warn_before: Option<Duration>,
}

impl Default for SystemBehavior {
    fn default() -> Self {
        Self {
            auto_stop_entry_on_break: true,
            auto_resume_entry_on_work: true,
            auto_advance: true,
            warn_before: Some(Duration::from_secs(60)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhaseTransitionInput {
    pub phase: String,
    pub kind: SystemPhaseKind,
    pub round: u32,
    pub worked_secs: i64,
    pub elapsed_secs: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedPhase {
    pub name: String,
    pub kind: SystemPhaseKind,
    pub duration: Option<Duration>,
    pub round: u32,
    pub next_phase: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemHookKind {
    PhaseStart,
    PhaseEnding,
    PhaseComplete,
}

impl SystemHookKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::PhaseStart => "on_phase_start",
            Self::PhaseEnding => "on_phase_ending",
            Self::PhaseComplete => "on_phase_complete",
        }
    }
}

pub(crate) struct SystemDef {
    pub name: String,
    pub description: Option<String>,
    pub behavior: SystemBehavior,
    pub phases: Vec<SystemPhaseDef>,
    pub next_phase_fn: Option<Rc<RegistryKey>>,
    pub on_phase_start: Option<Rc<RegistryKey>>,
    pub on_phase_ending: Option<Rc<RegistryKey>>,
    pub on_phase_complete: Option<Rc<RegistryKey>>,
}

impl SystemDef {
    pub fn summary(&self, is_default: bool) -> SystemSummary {
        SystemSummary {
            name: self.name.clone(),
            description: self.description.clone(),
            is_default,
            phases: self.phases.iter().map(|p| p.name.clone()).collect(),
        }
    }

    pub fn hook_key(&self, kind: SystemHookKind) -> Option<Rc<RegistryKey>> {
        match kind {
            SystemHookKind::PhaseStart => self.on_phase_start.clone(),
            SystemHookKind::PhaseEnding => self.on_phase_ending.clone(),
            SystemHookKind::PhaseComplete => self.on_phase_complete.clone(),
        }
    }
}

/// Parses a Lua duration value (`nil`/`false` -> `None`, duration string, or positive seconds).
pub fn parse_lua_duration_value(val: Value) -> mlua::Result<Option<Duration>> {
    match val {
        Value::Nil | Value::Boolean(false) => Ok(None),
        Value::String(s) => {
            let text = s.to_str()?;
            let dur =
                parse_duration(&text).map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;
            if dur.is_zero() {
                return Err(mlua::Error::RuntimeError(
                    "duration must be greater than 0".to_string(),
                ));
            }
            Ok(Some(dur))
        }
        Value::Integer(n) if n > 0 => Ok(Some(Duration::from_secs(n as u64))),
        Value::Number(f) if f.is_finite() && f > 0.0 && f < (u64::MAX as f64) => {
            Ok(Some(Duration::from_secs_f64(f)))
        }
        other => Err(mlua::Error::RuntimeError(format!(
            "invalid duration value ({}): expected duration string, positive number, nil, or false",
            other.type_name()
        ))),
    }
}

fn parse_phase_kind(raw: &str) -> mlua::Result<SystemPhaseKind> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "work" => Ok(SystemPhaseKind::Work),
        "break" => Ok(SystemPhaseKind::Break),
        other => Err(mlua::Error::RuntimeError(format!(
            "invalid phase kind '{other}': expected 'work' or 'break'"
        ))),
    }
}

fn parse_opt_hook(lua: &Lua, spec: &Table, key: &str) -> mlua::Result<Option<Rc<RegistryKey>>> {
    match spec.get::<Value>(key)? {
        Value::Nil => Ok(None),
        Value::Function(func) => Ok(Some(Rc::new(lua.create_registry_value(func)?))),
        other => Err(mlua::Error::RuntimeError(format!(
            "'{key}' must be a function, got {}",
            other.type_name()
        ))),
    }
}

pub(crate) fn parse_system_def(lua: &Lua, name: String, spec: &Table) -> mlua::Result<SystemDef> {
    let trimmed_name = name.trim().to_string();
    if trimmed_name.is_empty() {
        return Err(mlua::Error::RuntimeError(
            "system name must not be empty".to_string(),
        ));
    }

    let description = spec.get::<Option<String>>("description")?;

    let mut behavior = SystemBehavior::default();
    if let Some(v) = spec
        .get::<Option<bool>>("auto_stop_entry_on_break")?
        .or(spec.get::<Option<bool>>("auto_stop")?)
    {
        behavior.auto_stop_entry_on_break = v;
    }
    if let Some(v) = spec
        .get::<Option<bool>>("auto_resume_entry_on_work")?
        .or(spec.get::<Option<bool>>("auto_resume")?)
    {
        behavior.auto_resume_entry_on_work = v;
    }
    if let Some(v) = spec.get::<Option<bool>>("auto_advance")? {
        behavior.auto_advance = v;
    }
    match spec.get::<Value>("warn_before")? {
        Value::Nil => {}
        other => {
            behavior.warn_before = parse_lua_duration_value(other)?;
        }
    }

    let mut phases = Vec::new();
    match spec.get::<Value>("phases")? {
        Value::Nil => {}
        Value::Table(tbl) => {
            for item in tbl.sequence_values::<Table>() {
                let p = item?;
                let p_name: String = p.get("name")?;
                if p_name.trim().is_empty() {
                    return Err(mlua::Error::RuntimeError(
                        "phase name must not be empty".to_string(),
                    ));
                }
                let kind_str: String = p.get("kind")?;
                let kind = parse_phase_kind(&kind_str)?;
                let duration = parse_lua_duration_value(p.get::<Value>("duration")?)?;
                phases.push(SystemPhaseDef {
                    name: p_name,
                    kind,
                    duration,
                });
            }
        }
        other => {
            return Err(mlua::Error::RuntimeError(format!(
                "'phases' must be a table, got {}",
                other.type_name()
            )));
        }
    }

    let next_phase_fn = parse_opt_hook(lua, spec, "next_phase")?;
    if phases.is_empty() && next_phase_fn.is_none() {
        return Err(mlua::Error::RuntimeError(format!(
            "system '{trimmed_name}' must define either non-empty 'phases' or a 'next_phase' function"
        )));
    }

    let on_phase_start = parse_opt_hook(lua, spec, "on_phase_start")?;
    let on_phase_ending = parse_opt_hook(lua, spec, "on_phase_ending")?;
    let on_phase_complete = parse_opt_hook(lua, spec, "on_phase_complete")?;

    Ok(SystemDef {
        name: trimmed_name,
        description,
        behavior,
        phases,
        next_phase_fn,
        on_phase_start,
        on_phase_ending,
        on_phase_complete,
    })
}

pub(crate) fn register_systems_preload(lua: &Lua) -> mlua::Result<()> {
    let preload_fn = lua.create_function(|lua, ()| {
        let val: Value = lua
            .load(SYSTEMS_LUA_SOURCE)
            .set_name("@qp/systems.lua")
            .eval()?;
        Ok(val)
    })?;
    let package: Table = lua.globals().get("package")?;
    let preload: Table = package.get("preload")?;
    preload.set("qp.systems", preload_fn)?;
    Ok(())
}

pub(crate) fn register_systems_api(
    lua: &Lua,
    qp: &Table,
    bridge: Arc<dyn LuaBridge>,
    state: Rc<RefCell<ApiState>>,
) -> mlua::Result<()> {
    let sys = lua.create_table()?;

    let st_define = Rc::clone(&state);
    let define_fn = lua.create_function(move |lua, (name, spec): (String, Table)| {
        let def = parse_system_def(lua, name, &spec)?;
        let key = def.name.clone();
        st_define.borrow_mut().systems.insert(key, def);
        Ok(())
    })?;
    sys.set("define", define_fn)?;

    let st_use = Rc::clone(&state);
    let use_fn = lua.create_function(move |lua, arg: Value| match arg {
        Value::String(s) => {
            let name = s.to_str()?.to_string();
            let mut st = st_use.borrow_mut();
            if !st.systems.contains_key(&name) {
                return Err(mlua::Error::RuntimeError(format!(
                    "unknown time system '{name}'"
                )));
            }
            st.default_system = Some(name);
            Ok(())
        }
        Value::Table(tbl) => {
            let name: String = tbl.get("name").map_err(|_| {
                mlua::Error::RuntimeError(
                    "qp.system.use(spec) requires a string 'name' field".to_string(),
                )
            })?;
            let def = parse_system_def(lua, name, &tbl)?;
            let key = def.name.clone();
            let mut st = st_use.borrow_mut();
            st.systems.insert(key.clone(), def);
            st.default_system = Some(key);
            Ok(())
        }
        other => Err(mlua::Error::RuntimeError(format!(
            "qp.system.use expects a system name string or spec table, got {}",
            other.type_name()
        ))),
    })?;
    sys.set("use", use_fn)?;

    let st_list = Rc::clone(&state);
    let list_fn = lua.create_function(move |lua, ()| {
        let summaries = {
            let st = st_list.borrow();
            let default_name = st.default_system.as_deref();
            st.systems
                .values()
                .map(|def| def.summary(default_name == Some(def.name.as_str())))
                .collect::<Vec<_>>()
        };
        lua.to_value(&summaries)
    })?;
    sys.set("list", list_fn)?;

    let b_current = Arc::clone(&bridge);
    let current_fn = lua.create_function(move |lua, ()| {
        let active = b_current
            .active_system()
            .map_err(mlua::Error::RuntimeError)?;
        match active {
            Some(state) => lua.to_value(&state),
            None => Ok(Value::Nil),
        }
    })?;
    sys.set("current", current_fn)?;

    let b_start = Arc::clone(&bridge);
    let start_fn = lua.create_function(move |_lua, arg: Value| {
        let params = match arg {
            Value::Nil => SystemStartParams::default(),
            Value::String(s) => SystemStartParams {
                system: Some(s.to_str()?.to_string()),
                ..Default::default()
            },
            Value::Table(tbl) => {
                let mut tags = Vec::new();
                if let Some(tags_tbl) = tbl.get::<Option<Table>>("tags")? {
                    for t in tags_tbl.sequence_values::<String>() {
                        tags.push(t?);
                    }
                }
                SystemStartParams {
                    system: tbl.get::<Option<String>>("system")?,
                    project: tbl.get::<Option<String>>("project")?,
                    tags,
                    note: tbl.get::<Option<String>>("note")?,
                }
            }
            other => {
                return Err(mlua::Error::RuntimeError(format!(
                    "qp.system.start expects nil, system name, or options table, got {}",
                    other.type_name()
                )));
            }
        };
        b_start.enqueue_command(LuaCommand::SystemStart(params));
        Ok(())
    })?;
    sys.set("start", start_fn)?;

    let b_skip = Arc::clone(&bridge);
    sys.set(
        "skip",
        lua.create_function(move |_lua, ()| {
            b_skip.enqueue_command(LuaCommand::SystemSkip);
            Ok(())
        })?,
    )?;

    let b_pause = Arc::clone(&bridge);
    sys.set(
        "pause",
        lua.create_function(move |_lua, ()| {
            b_pause.enqueue_command(LuaCommand::SystemPause);
            Ok(())
        })?,
    )?;

    let b_resume = Arc::clone(&bridge);
    sys.set(
        "resume",
        lua.create_function(move |_lua, ()| {
            b_resume.enqueue_command(LuaCommand::SystemResume);
            Ok(())
        })?,
    )?;

    let b_stop = Arc::clone(&bridge);
    sys.set(
        "stop",
        lua.create_function(move |_lua, ()| {
            b_stop.enqueue_command(LuaCommand::SystemStop);
            Ok(())
        })?,
    )?;

    qp.set("system", sys)?;
    Ok(())
}

pub(crate) fn resolve_phase_for_def(
    lua: &Lua,
    system_name: &str,
    phases: &[SystemPhaseDef],
    next_phase_fn: Option<Rc<RegistryKey>>,
    prev: Option<&PhaseTransitionInput>,
    timeout: Duration,
) -> Result<ResolvedPhase, String> {
    if let Some(key) = next_phase_fn {
        let prev_owned = prev.cloned();
        return run_with_timeout(lua, timeout, || {
            let func: Function = lua.registry_value(&key)?;
            let arg = match prev_owned {
                None => Value::Nil,
                Some(p) => {
                    let tbl = lua.create_table()?;
                    tbl.set("phase", p.phase)?;
                    tbl.set("kind", p.kind.to_string())?;
                    tbl.set("round", p.round)?;
                    tbl.set("worked_secs", p.worked_secs)?;
                    tbl.set("elapsed_secs", p.elapsed_secs)?;
                    Value::Table(tbl)
                }
            };
            let ret: Table = func.call(arg)?;
            let name: String = ret.get("name")?;
            if name.trim().is_empty() {
                return Err(mlua::Error::RuntimeError(
                    "next_phase returned empty phase name".to_string(),
                ));
            }
            let kind_str: String = ret.get("kind")?;
            let kind = parse_phase_kind(&kind_str)?;
            let duration = parse_lua_duration_value(ret.get::<Value>("duration")?)?;
            let round = ret
                .get::<Option<u32>>("round")?
                .unwrap_or_else(|| prev.map(|p| p.round).unwrap_or(1));
            let next_phase = ret.get::<Option<String>>("next_phase")?;
            Ok(ResolvedPhase {
                name,
                kind,
                duration,
                round: round.max(1),
                next_phase,
            })
        });
    }

    if phases.is_empty() {
        return Err(format!("system '{system_name}' has no phases defined"));
    }

    let (next_idx, round) = match prev {
        None => (0usize, 1u32),
        Some(p) => {
            let cur_idx = phases.iter().position(|ph| ph.name == p.phase).unwrap_or(0);
            let idx = (cur_idx + 1) % phases.len();
            let round = if idx == 0 {
                p.round.saturating_add(1)
            } else {
                p.round.max(1)
            };
            (idx, round)
        }
    };

    let chosen = &phases[next_idx];
    let after_idx = (next_idx + 1) % phases.len();
    let next_phase = Some(phases[after_idx].name.clone());

    Ok(ResolvedPhase {
        name: chosen.name.clone(),
        kind: chosen.kind,
        duration: chosen.duration,
        round,
        next_phase,
    })
}

pub(crate) fn run_hook_for_def(
    lua: &Lua,
    system_name: &str,
    hook: SystemHookKind,
    key: Rc<RegistryKey>,
    payload: &serde_json::Value,
    timeout: Duration,
) -> Option<String> {
    run_with_timeout(lua, timeout, || {
        let func: Function = lua.registry_value(&key)?;
        let arg = lua.to_value(payload)?;
        func.call::<()>(arg)
    })
    .err()
    .map(|err| {
        format!(
            "system '{}' {} hook error: {err}",
            system_name,
            hook.as_str()
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::path::Path;

    use qp_core::paths::QpPaths;
    use serde_json::json;

    use crate::config::NoopLuaBridge;
    use crate::runtime::LuaRuntime;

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
        QpPaths::resolve_with_env(move |k| map.get(k).cloned()).unwrap()
    }

    fn write_script(root: &Path, name: &str, content: &str) -> std::path::PathBuf {
        let p = root.join(name);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&p, content).unwrap();
        p
    }

    #[test]
    fn default_presets_are_registered_and_resolvable() {
        let tmp = tempfile::tempdir().unwrap();
        let rt = LuaRuntime::empty(temp_paths(tmp.path()), Arc::new(NoopLuaBridge));

        let list = rt.list_systems();
        let names: Vec<_> = list.iter().map(|s| s.name.as_str()).collect();
        for expected in [
            "30-30",
            "52-17",
            "90-20",
            "flowtime",
            "pomodoro",
            "ultradian",
        ] {
            assert!(
                names.contains(&expected),
                "missing preset {expected} in {names:?}"
            );
        }

        // 30-30
        let p1 = rt.resolve_system_phase("30-30", None).unwrap();
        assert_eq!(p1.name, "work");
        assert_eq!(p1.kind, SystemPhaseKind::Work);
        assert_eq!(p1.duration, Some(Duration::from_secs(30 * 60)));
        assert_eq!(p1.round, 1);
        assert_eq!(p1.next_phase.as_deref(), Some("break"));

        let p2 = rt
            .resolve_system_phase(
                "30-30",
                Some(&PhaseTransitionInput {
                    phase: p1.name,
                    kind: p1.kind,
                    round: p1.round,
                    worked_secs: 1800,
                    elapsed_secs: 1800,
                }),
            )
            .unwrap();
        assert_eq!(p2.name, "break");
        assert_eq!(p2.kind, SystemPhaseKind::Break);
        assert_eq!(p2.duration, Some(Duration::from_secs(30 * 60)));
        assert_eq!(p2.round, 1);
        assert_eq!(p2.next_phase.as_deref(), Some("work"));

        let p3 = rt
            .resolve_system_phase(
                "30-30",
                Some(&PhaseTransitionInput {
                    phase: p2.name,
                    kind: p2.kind,
                    round: p2.round,
                    worked_secs: 0,
                    elapsed_secs: 1800,
                }),
            )
            .unwrap();
        assert_eq!(p3.name, "work");
        assert_eq!(p3.round, 2);

        // 52-17
        let d1 = rt.resolve_system_phase("52-17", None).unwrap();
        assert_eq!(d1.duration, Some(Duration::from_secs(52 * 60)));
        let d2 = rt
            .resolve_system_phase(
                "52-17",
                Some(&PhaseTransitionInput {
                    phase: d1.name,
                    kind: d1.kind,
                    round: 1,
                    worked_secs: 52 * 60,
                    elapsed_secs: 52 * 60,
                }),
            )
            .unwrap();
        assert_eq!(d2.duration, Some(Duration::from_secs(17 * 60)));

        // ultradian / 90-20
        let u1 = rt.resolve_system_phase("ultradian", None).unwrap();
        assert_eq!(u1.duration, Some(Duration::from_secs(90 * 60)));
        let u_beh = rt.system_behavior("ultradian").unwrap();
        assert_eq!(u_beh.warn_before, Some(Duration::from_secs(120)));
        let u90 = rt.resolve_system_phase("90-20", None).unwrap();
        assert_eq!(u90.duration, Some(Duration::from_secs(90 * 60)));
    }

    #[test]
    fn pomodoro_four_round_long_break_cycle() {
        let tmp = tempfile::tempdir().unwrap();
        let rt = LuaRuntime::empty(temp_paths(tmp.path()), Arc::new(NoopLuaBridge));

        let mut phase = rt.resolve_system_phase("pomodoro", None).unwrap();
        let mut trace = Vec::new();
        for _ in 0..9 {
            trace.push((phase.name.clone(), phase.round, phase.duration));
            phase = rt
                .resolve_system_phase(
                    "pomodoro",
                    Some(&PhaseTransitionInput {
                        phase: phase.name,
                        kind: phase.kind,
                        round: phase.round,
                        worked_secs: 1500,
                        elapsed_secs: 1500,
                    }),
                )
                .unwrap();
        }

        assert_eq!(
            trace,
            vec![
                ("work".into(), 1, Some(Duration::from_secs(25 * 60))),
                ("short_break".into(), 1, Some(Duration::from_secs(5 * 60))),
                ("work".into(), 2, Some(Duration::from_secs(25 * 60))),
                ("short_break".into(), 2, Some(Duration::from_secs(5 * 60))),
                ("work".into(), 3, Some(Duration::from_secs(25 * 60))),
                ("short_break".into(), 3, Some(Duration::from_secs(5 * 60))),
                ("work".into(), 4, Some(Duration::from_secs(25 * 60))),
                ("long_break".into(), 4, Some(Duration::from_secs(15 * 60))),
                ("work".into(), 5, Some(Duration::from_secs(25 * 60))),
            ]
        );
    }

    #[test]
    fn flowtime_earned_break_and_custom_compute_break() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = temp_paths(tmp.path());
        let mut rt = LuaRuntime::empty(paths, Arc::new(NoopLuaBridge));

        // Default flowtime: open-ended work -> proportional break clamped [5m, 30m]
        let w = rt.resolve_system_phase("flowtime", None).unwrap();
        assert_eq!(w.name, "work");
        assert_eq!(w.duration, None);
        assert_eq!(w.round, 1);

        // 10m worked -> 2m earned, clamped to min_break 5m (300s)
        let b_min = rt
            .resolve_system_phase(
                "flowtime",
                Some(&PhaseTransitionInput {
                    phase: "work".into(),
                    kind: SystemPhaseKind::Work,
                    round: 1,
                    worked_secs: 600,
                    elapsed_secs: 600,
                }),
            )
            .unwrap();
        assert_eq!(b_min.duration, Some(Duration::from_secs(300)));

        // 50m worked (3000s) * 0.2 = 600s (10m)
        let b_mid = rt
            .resolve_system_phase(
                "flowtime",
                Some(&PhaseTransitionInput {
                    phase: "work".into(),
                    kind: SystemPhaseKind::Work,
                    round: 1,
                    worked_secs: 3000,
                    elapsed_secs: 3000,
                }),
            )
            .unwrap();
        assert_eq!(b_mid.duration, Some(Duration::from_secs(600)));

        // 5h worked -> clamped to max_break 30m (1800s)
        let b_max = rt
            .resolve_system_phase(
                "flowtime",
                Some(&PhaseTransitionInput {
                    phase: "work".into(),
                    kind: SystemPhaseKind::Work,
                    round: 1,
                    worked_secs: 18000,
                    elapsed_secs: 18000,
                }),
            )
            .unwrap();
        assert_eq!(b_max.duration, Some(Duration::from_secs(1800)));

        // Custom compute_break + systems.interval + qp.system.use
        let script = write_script(
            tmp.path(),
            "init.lua",
            r#"
local systems = require("qp.systems")
qp.system.use(systems.flowtime({
    name = "my-flow",
    compute_break = function(worked_secs)
        return math.max(10, math.floor(worked_secs / 4))
    end,
}))
qp.system.define("sprint", systems.interval({
    name = "sprint",
    work = "15m",
    rest = "3m",
    warn_before = false,
    auto_advance = false,
}))
"#,
        );
        let outcome = rt.reload_file(&script).unwrap();
        assert_eq!(outcome.default_system.as_deref(), Some("my-flow"));
        assert!(outcome
            .systems
            .iter()
            .any(|s| s.name == "my-flow" && s.is_default));

        let custom_b = rt
            .resolve_system_phase(
                "my-flow",
                Some(&PhaseTransitionInput {
                    phase: "work".into(),
                    kind: SystemPhaseKind::Work,
                    round: 1,
                    worked_secs: 400,
                    elapsed_secs: 400,
                }),
            )
            .unwrap();
        assert_eq!(custom_b.duration, Some(Duration::from_secs(100)));

        let sprint_beh = rt.system_behavior("sprint").unwrap();
        assert_eq!(sprint_beh.warn_before, None);
        assert!(!sprint_beh.auto_advance);
    }

    #[test]
    fn custom_next_phase_timeout_and_invalid_spec_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = temp_paths(tmp.path());
        let mut rt = LuaRuntime::empty(paths, Arc::new(NoopLuaBridge));

        let timeout_script = write_script(
            tmp.path(),
            "timeout.lua",
            r#"
qp.setup({ handler_timeout_ms = 50 })
qp.system.define("hang", {
    next_phase = function(_state)
        while true do end
    end,
    on_phase_start = function(_ev)
        while true do end
    end,
})
"#,
        );
        rt.reload_file(&timeout_script).unwrap();

        let err = rt.resolve_system_phase("hang", None).unwrap_err();
        assert!(
            err.contains("timed out"),
            "expected timeout error, got: {err}"
        );

        let hook_err = rt
            .run_system_hook("hang", SystemHookKind::PhaseStart, &json!({}))
            .unwrap();
        assert!(
            hook_err.contains("timed out"),
            "expected hook timeout error, got: {hook_err}"
        );

        let bad_script = write_script(
            tmp.path(),
            "bad.lua",
            r#"
qp.system.define("empty", {})
"#,
        );
        let bad_err = rt.reload_file(&bad_script).unwrap_err();
        assert!(bad_err.contains("phases") || bad_err.contains("next_phase"));
    }
}
