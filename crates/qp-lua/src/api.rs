// SPDX-License-Identifier: GPL-3.0-only

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use mlua::{Function, Lua, LuaSerdeExt, RegistryKey, Table, Value};
use qp_core::duration::parse_duration;
use qp_core::paths::QpPaths;
use qp_core::protocol::hooks;
use qp_core::types::{EntryFilter, NewEntry, RoundingMode, SummaryGroupBy};

use crate::config::{LuaBridge, LuaCommand, LuaConfig, TimerSpec, DEFAULT_ACTION_TIMEOUT_MS};
use crate::systems::{register_systems_api, SystemDef};

pub(crate) struct ApiState {
    pub config: LuaConfig,
    pub before_hooks: Vec<(String, Rc<RegistryKey>)>,
    pub on_hooks: Vec<(String, Rc<RegistryKey>)>,
    pub timer_specs: Vec<TimerSpec>,
    pub timer_callbacks: HashMap<u64, Rc<RegistryKey>>,
    pub systems: BTreeMap<String, SystemDef>,
    pub default_system: Option<String>,
    next_timer_id: u64,
}

impl ApiState {
    pub fn new() -> Self {
        Self {
            config: LuaConfig::default(),
            before_hooks: Vec::new(),
            on_hooks: Vec::new(),
            timer_specs: Vec::new(),
            timer_callbacks: HashMap::new(),
            systems: BTreeMap::new(),
            default_system: None,
            next_timer_id: 1,
        }
    }

    fn alloc_timer_id(&mut self) -> u64 {
        let id = self.next_timer_id;
        self.next_timer_id += 1;
        id
    }
}

pub(crate) fn register_qp_module(
    lua: &Lua,
    paths: &QpPaths,
    bridge: Arc<dyn LuaBridge>,
    state: Rc<RefCell<ApiState>>,
) -> mlua::Result<()> {
    let qp = lua.create_table()?;

    register_setup(lua, &qp, Rc::clone(&state))?;
    register_hooks(lua, &qp, Rc::clone(&state))?;
    register_commands(lua, &qp, Arc::clone(&bridge))?;
    register_queries(lua, &qp, Arc::clone(&bridge))?;
    register_http(lua, &qp, Arc::clone(&bridge))?;
    register_log(lua, &qp, Arc::clone(&bridge))?;
    register_timers(lua, &qp, Rc::clone(&state))?;
    register_systems_api(lua, &qp, Arc::clone(&bridge), Rc::clone(&state))?;
    register_env(lua, &qp, paths)?;

    // Bind global `qp`
    lua.globals().set("qp", qp.clone())?;

    // Register in `package.preload["qp"]` returning the exact same table
    let qp_key = Rc::new(lua.create_registry_value(qp)?);
    let preload_fn = lua.create_function(move |lua, ()| {
        let tbl: Table = lua.registry_value(&qp_key)?;
        Ok(tbl)
    })?;
    let package: Table = lua.globals().get("package")?;
    let preload: Table = package.get("preload")?;
    preload.set("qp", preload_fn)?;

    Ok(())
}

fn register_setup(lua: &Lua, qp: &Table, state: Rc<RefCell<ApiState>>) -> mlua::Result<()> {
    let setup_fn = lua.create_function(move |_lua, tbl: Table| {
        let mut st = state.borrow_mut();

        if let Some(tick_str) = tbl.get::<Option<String>>("tick_interval")? {
            let dur =
                parse_duration(&tick_str).map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;
            if dur.is_zero() {
                return Err(mlua::Error::RuntimeError(
                    "tick_interval must be greater than 0".to_string(),
                ));
            }
            st.config.tick_interval = dur;
        }

        let idle_val: Value = tbl.get("idle_timeout")?;
        match idle_val {
            Value::Nil => {}
            Value::Boolean(false) => {
                st.config.idle_timeout = None;
            }
            Value::Boolean(true) => {
                return Err(mlua::Error::RuntimeError(
                    "idle_timeout must be a duration string, false, or 'none'".to_string(),
                ));
            }
            Value::String(s) => {
                let raw = s.to_str()?;
                if raw.trim().eq_ignore_ascii_case("none") {
                    st.config.idle_timeout = None;
                } else {
                    let dur = parse_duration(&raw)
                        .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;
                    if dur.is_zero() {
                        return Err(mlua::Error::RuntimeError(
                            "idle_timeout must be greater than 0, false, or 'none'".to_string(),
                        ));
                    }
                    st.config.idle_timeout = Some(dur);
                }
            }
            _ => {
                return Err(mlua::Error::RuntimeError(
                    "idle_timeout must be a duration string, false, or 'none'".to_string(),
                ));
            }
        }

        if let Some(rounding_str) = tbl.get::<Option<String>>("rounding")? {
            let mode: RoundingMode = rounding_str
                .parse()
                .map_err(|e: qp_core::QpError| mlua::Error::RuntimeError(e.to_string()))?;
            st.config.rounding = mode;
        }

        if let Some(http_tbl) = tbl.get::<Option<Table>>("http")? {
            if let Some(enabled) = http_tbl.get::<Option<bool>>("enabled")? {
                st.config.http.enabled = enabled;
            }
            if let Some(bind) = http_tbl.get::<Option<String>>("bind")? {
                if bind.trim().is_empty() {
                    return Err(mlua::Error::RuntimeError(
                        "http.bind must not be empty".to_string(),
                    ));
                }
                st.config.http.bind = bind;
            }
            let token_val: Value = http_tbl.get("token")?;
            match token_val {
                Value::Nil => {}
                Value::Boolean(false) => {
                    st.config.http.token = None;
                }
                Value::String(s) => {
                    let t = s.to_str()?.to_string();
                    st.config.http.token = if t.is_empty() { None } else { Some(t) };
                }
                _ => {
                    return Err(mlua::Error::RuntimeError(
                        "http.token must be a string or false".to_string(),
                    ));
                }
            }
            if let Some(allow_remote) = http_tbl.get::<Option<bool>>("allow_remote")? {
                st.config.http.allow_remote = allow_remote;
            }
        }

        if let Some(ms) = tbl.get::<Option<u64>>("before_timeout_ms")? {
            if ms == 0 {
                return Err(mlua::Error::RuntimeError(
                    "before_timeout_ms must be greater than 0".to_string(),
                ));
            }
            st.config.before_timeout_ms = ms;
        }

        if let Some(ms) = tbl.get::<Option<u64>>("handler_timeout_ms")? {
            if ms == 0 {
                return Err(mlua::Error::RuntimeError(
                    "handler_timeout_ms must be greater than 0".to_string(),
                ));
            }
            st.config.handler_timeout_ms = ms;
        }

        if let Some(ms) = tbl.get::<Option<u64>>("load_timeout_ms")? {
            if ms == 0 {
                return Err(mlua::Error::RuntimeError(
                    "load_timeout_ms must be greater than 0".to_string(),
                ));
            }
            st.config.load_timeout_ms = ms;
        }

        Ok(())
    })?;
    qp.set("setup", setup_fn)?;
    Ok(())
}

fn register_hooks(lua: &Lua, qp: &Table, state: Rc<RefCell<ApiState>>) -> mlua::Result<()> {
    let state_before = Rc::clone(&state);
    let before_fn = lua.create_function(move |lua, (hook_name, func): (String, Function)| {
        if !matches!(
            hook_name.as_str(),
            hooks::ENTRY_START | hooks::ENTRY_STOP | hooks::ENTRY_UPDATE
        ) {
            return Err(mlua::Error::RuntimeError(format!(
                "invalid before hook '{hook_name}': expected 'entry.start', 'entry.stop', or 'entry.update'"
            )));
        }
        let key = Rc::new(lua.create_registry_value(func)?);
        state_before.borrow_mut().before_hooks.push((hook_name, key));
        Ok(())
    })?;
    qp.set("before", before_fn)?;

    let on_fn = lua.create_function(move |lua, (pattern, func): (String, Function)| {
        if pattern.trim().is_empty() {
            return Err(mlua::Error::RuntimeError(
                "qp.on pattern must not be empty".to_string(),
            ));
        }
        let key = Rc::new(lua.create_registry_value(func)?);
        state.borrow_mut().on_hooks.push((pattern, key));
        Ok(())
    })?;
    qp.set("on", on_fn)?;

    Ok(())
}

fn register_commands(lua: &Lua, qp: &Table, bridge: Arc<dyn LuaBridge>) -> mlua::Result<()> {
    let b = Arc::clone(&bridge);
    let start_fn = lua.create_function(move |lua, opts: Table| {
        let entry = parse_new_entry(lua, &opts)?;
        let auto_stop = opts.get::<Option<bool>>("auto_stop")?.unwrap_or(false);
        b.enqueue_command(LuaCommand::Start { entry, auto_stop });
        Ok(())
    })?;
    qp.set("start", start_fn)?;

    let b = Arc::clone(&bridge);
    let stop_fn = lua.create_function(move |_lua, opts: Option<Table>| {
        let (note, reason) = match opts {
            Some(tbl) => (
                tbl.get::<Option<String>>("note")?,
                tbl.get::<Option<String>>("reason")?,
            ),
            None => (None, None),
        };
        b.enqueue_command(LuaCommand::Stop { note, reason });
        Ok(())
    })?;
    qp.set("stop", stop_fn)?;

    let b = Arc::clone(&bridge);
    let switch_fn = lua.create_function(move |lua, opts: Table| {
        let entry = parse_new_entry(lua, &opts)?;
        b.enqueue_command(LuaCommand::Switch { entry });
        Ok(())
    })?;
    qp.set("switch", switch_fn)?;

    let b = Arc::clone(&bridge);
    let emit_fn =
        lua.create_function(move |lua, (event_type, payload): (String, Option<Value>)| {
            if event_type.trim().is_empty() {
                return Err(mlua::Error::RuntimeError(
                    "qp.emit event_type must not be empty".to_string(),
                ));
            }
            let payload_json = match payload {
                None | Some(Value::Nil) => serde_json::json!({}),
                Some(v) => lua.from_value(v)?,
            };
            b.enqueue_command(LuaCommand::Emit {
                event_type,
                payload: payload_json,
            });
            Ok(())
        })?;
    qp.set("emit", emit_fn)?;

    let b = Arc::clone(&bridge);
    let exec_fn = lua.create_function(move |_lua, (argv_tbl, opts): (Table, Option<Table>)| {
        let mut argv = Vec::new();
        for item in argv_tbl.sequence_values::<String>() {
            argv.push(item?);
        }
        if argv.is_empty() {
            return Err(mlua::Error::RuntimeError(
                "qp.exec requires a non-empty argv array".to_string(),
            ));
        }

        let mut cwd: Option<PathBuf> = None;
        let mut env: BTreeMap<String, String> = BTreeMap::new();
        let mut timeout_ms = DEFAULT_ACTION_TIMEOUT_MS;

        if let Some(opts_tbl) = opts {
            if let Some(cwd_str) = opts_tbl.get::<Option<String>>("cwd")? {
                cwd = Some(PathBuf::from(cwd_str));
            }
            if let Some(env_tbl) = opts_tbl.get::<Option<Table>>("env")? {
                for pair in env_tbl.pairs::<String, String>() {
                    let (k, v) = pair?;
                    env.insert(k, v);
                }
            }
            if let Some(ms) = opts_tbl.get::<Option<u64>>("timeout_ms")? {
                timeout_ms = ms;
            }
        }

        b.enqueue_command(LuaCommand::Exec {
            argv,
            cwd,
            env,
            timeout_ms,
        });
        Ok(())
    })?;
    qp.set("exec", exec_fn)?;

    let b = Arc::clone(&bridge);
    let notify_fn = lua.create_function(
        move |_lua, (title, body, opts): (String, String, Option<Table>)| {
            let subtitle = match opts {
                Some(tbl) => tbl.get::<Option<String>>("subtitle")?,
                None => None,
            };
            b.enqueue_command(LuaCommand::Notify {
                title,
                body,
                subtitle,
            });
            Ok(())
        },
    )?;
    qp.set("notify", notify_fn)?;

    Ok(())
}

fn register_queries(lua: &Lua, qp: &Table, bridge: Arc<dyn LuaBridge>) -> mlua::Result<()> {
    let b = Arc::clone(&bridge);
    let current_fn = lua.create_function(move |lua, ()| {
        let entry = b.current().map_err(mlua::Error::RuntimeError)?;
        match entry {
            Some(e) => lua.to_value(&e),
            None => Ok(Value::Nil),
        }
    })?;
    qp.set("current", current_fn)?;

    let b = Arc::clone(&bridge);
    let query_fn = lua.create_function(move |lua, filter_tbl: Option<Table>| {
        let filter = parse_entry_filter(filter_tbl.as_ref())?;
        let entries = b.query(filter).map_err(mlua::Error::RuntimeError)?;
        lua.to_value(&entries)
    })?;
    qp.set("query", query_fn)?;

    let b = Arc::clone(&bridge);
    let summary_fn = lua.create_function(move |lua, opts_tbl: Option<Table>| {
        let filter = parse_entry_filter(opts_tbl.as_ref())?;
        let group_by = match opts_tbl
            .as_ref()
            .and_then(|t| t.get::<Option<String>>("by").transpose())
            .transpose()?
        {
            Some(s) => s
                .parse::<SummaryGroupBy>()
                .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?,
            None => SummaryGroupBy::Project,
        };
        let rounding = match opts_tbl
            .as_ref()
            .and_then(|t| t.get::<Option<String>>("rounding").transpose())
            .transpose()?
        {
            Some(s) => Some(
                s.parse::<RoundingMode>()
                    .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?,
            ),
            None => None,
        };
        let report = b
            .summary(filter, group_by, rounding)
            .map_err(mlua::Error::RuntimeError)?;
        lua.to_value(&report)
    })?;
    qp.set("summary", summary_fn)?;

    Ok(())
}

fn register_http(lua: &Lua, qp: &Table, bridge: Arc<dyn LuaBridge>) -> mlua::Result<()> {
    let http = lua.create_table()?;

    let b = Arc::clone(&bridge);
    let request_fn = lua.create_function(move |lua, opts: Table| {
        let method = opts
            .get::<Option<String>>("method")?
            .unwrap_or_else(|| "GET".to_string())
            .to_ascii_uppercase();
        let url: String = opts.get("url")?;
        if url.trim().is_empty() {
            return Err(mlua::Error::RuntimeError(
                "qp.http.request requires a non-empty url".to_string(),
            ));
        }

        let mut headers = parse_headers(opts.get::<Option<Table>>("headers")?.as_ref())?;
        let timeout_ms = opts
            .get::<Option<u64>>("timeout_ms")?
            .unwrap_or(DEFAULT_ACTION_TIMEOUT_MS);

        let json_val: Value = opts.get("json")?;
        let body = if !matches!(json_val, Value::Nil) {
            let v: serde_json::Value = lua.from_value(json_val)?;
            ensure_json_content_type(&mut headers);
            Some(serde_json::to_string(&v).map_err(|e| mlua::Error::RuntimeError(e.to_string()))?)
        } else {
            opts.get::<Option<String>>("body")?
        };

        b.enqueue_command(LuaCommand::HttpRequest {
            method,
            url,
            headers,
            body,
            timeout_ms,
        });
        Ok(())
    })?;
    http.set("request", request_fn)?;

    let b = Arc::clone(&bridge);
    let post_fn = lua.create_function(
        move |lua, (url, body_val, opts): (String, Option<Value>, Option<Table>)| {
            if url.trim().is_empty() {
                return Err(mlua::Error::RuntimeError(
                    "qp.http.post requires a non-empty url".to_string(),
                ));
            }
            let mut headers = match opts.as_ref() {
                Some(t) => parse_headers(t.get::<Option<Table>>("headers")?.as_ref())?,
                None => BTreeMap::new(),
            };
            let timeout_ms = match opts.as_ref() {
                Some(t) => t
                    .get::<Option<u64>>("timeout_ms")?
                    .unwrap_or(DEFAULT_ACTION_TIMEOUT_MS),
                None => DEFAULT_ACTION_TIMEOUT_MS,
            };

            let body = match body_val {
                None | Some(Value::Nil) => None,
                Some(Value::String(s)) => Some(s.to_str()?.to_string()),
                Some(other) => {
                    let v: serde_json::Value = lua.from_value(other)?;
                    ensure_json_content_type(&mut headers);
                    Some(
                        serde_json::to_string(&v)
                            .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?,
                    )
                }
            };

            b.enqueue_command(LuaCommand::HttpRequest {
                method: "POST".to_string(),
                url,
                headers,
                body,
                timeout_ms,
            });
            Ok(())
        },
    )?;
    http.set("post", post_fn)?;

    let b = Arc::clone(&bridge);
    let get_fn = lua.create_function(move |_lua, (url, opts): (String, Option<Table>)| {
        if url.trim().is_empty() {
            return Err(mlua::Error::RuntimeError(
                "qp.http.get requires a non-empty url".to_string(),
            ));
        }
        let headers = match opts.as_ref() {
            Some(t) => parse_headers(t.get::<Option<Table>>("headers")?.as_ref())?,
            None => BTreeMap::new(),
        };
        let timeout_ms = match opts.as_ref() {
            Some(t) => t
                .get::<Option<u64>>("timeout_ms")?
                .unwrap_or(DEFAULT_ACTION_TIMEOUT_MS),
            None => DEFAULT_ACTION_TIMEOUT_MS,
        };
        b.enqueue_command(LuaCommand::HttpRequest {
            method: "GET".to_string(),
            url,
            headers,
            body: None,
            timeout_ms,
        });
        Ok(())
    })?;
    http.set("get", get_fn)?;

    qp.set("http", http)?;
    Ok(())
}

fn register_log(lua: &Lua, qp: &Table, bridge: Arc<dyn LuaBridge>) -> mlua::Result<()> {
    let log = lua.create_table()?;
    for level in ["debug", "info", "warn", "error"] {
        let b = Arc::clone(&bridge);
        let lvl = level.to_string();
        let f = lua.create_function(move |_lua, message: String| {
            b.enqueue_command(LuaCommand::Log {
                level: lvl.clone(),
                message,
            });
            Ok(())
        })?;
        log.set(level, f)?;
    }
    qp.set("log", log)?;
    Ok(())
}

fn register_timers(lua: &Lua, qp: &Table, state: Rc<RefCell<ApiState>>) -> mlua::Result<()> {
    let timer = lua.create_table()?;

    let st_every = Rc::clone(&state);
    let every_fn = lua.create_function(move |lua, (dur_str, func): (String, Function)| {
        let interval =
            parse_duration(&dur_str).map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;
        if interval.is_zero() {
            return Err(mlua::Error::RuntimeError(
                "qp.timer.every duration must be greater than 0".to_string(),
            ));
        }
        let key = Rc::new(lua.create_registry_value(func)?);
        let mut st = st_every.borrow_mut();
        let id = st.alloc_timer_id();
        st.timer_specs.push(TimerSpec {
            id,
            interval,
            repeat: true,
        });
        st.timer_callbacks.insert(id, key);
        Ok(id)
    })?;
    timer.set("every", every_fn)?;

    let st_after = Rc::clone(&state);
    let after_fn = lua.create_function(move |lua, (dur_str, func): (String, Function)| {
        let interval =
            parse_duration(&dur_str).map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;
        let key = Rc::new(lua.create_registry_value(func)?);
        let mut st = st_after.borrow_mut();
        let id = st.alloc_timer_id();
        st.timer_specs.push(TimerSpec {
            id,
            interval,
            repeat: false,
        });
        st.timer_callbacks.insert(id, key);
        Ok(id)
    })?;
    timer.set("after", after_fn)?;

    qp.set("timer", timer)?;
    Ok(())
}

fn register_env(lua: &Lua, qp: &Table, paths: &QpPaths) -> mlua::Result<()> {
    let env = lua.create_table()?;
    env.set("hostname", get_hostname())?;
    env.set("os", std::env::consts::OS)?;
    env.set(
        "config_dir",
        paths.config_dir.to_string_lossy().into_owned(),
    )?;
    env.set("data_dir", paths.data_dir.to_string_lossy().into_owned())?;

    let get_fn = lua.create_function(|_lua, name: String| Ok(std::env::var(name).ok()))?;
    env.set("get", get_fn)?;

    qp.set("env", env)?;
    Ok(())
}

fn parse_new_entry(lua: &Lua, opts: &Table) -> mlua::Result<NewEntry> {
    let project: String = opts.get("project")?;
    if project.trim().is_empty() {
        return Err(mlua::Error::RuntimeError(
            "project must not be empty".to_string(),
        ));
    }

    let mut tags = Vec::new();
    if let Some(tags_tbl) = opts.get::<Option<Table>>("tags")? {
        for tag in tags_tbl.sequence_values::<String>() {
            tags.push(tag?);
        }
    }

    let note = opts.get::<Option<String>>("note")?;
    let started_at = parse_opt_datetime(opts, "started_at")?;

    let meta = match opts.get::<Value>("meta")? {
        Value::Nil => serde_json::Map::new(),
        Value::Table(t) => {
            let val: serde_json::Value = lua.from_value(Value::Table(t))?;
            match val {
                serde_json::Value::Object(map) => map,
                // Empty Lua table `{}` deserializes as empty JSON array in mlua
                serde_json::Value::Array(arr) if arr.is_empty() => serde_json::Map::new(),
                _ => {
                    return Err(mlua::Error::RuntimeError(
                        "meta must be a key-value table".to_string(),
                    ));
                }
            }
        }
        _ => {
            return Err(mlua::Error::RuntimeError(
                "meta must be a table".to_string(),
            ));
        }
    };

    Ok(NewEntry {
        project,
        tags,
        note,
        started_at,
        meta,
    })
}

fn parse_entry_filter(tbl: Option<&Table>) -> mlua::Result<EntryFilter> {
    let Some(t) = tbl else {
        return Ok(EntryFilter::default());
    };
    Ok(EntryFilter {
        from: parse_opt_datetime(t, "from")?,
        to: parse_opt_datetime(t, "to")?,
        project: t.get::<Option<String>>("project")?,
        project_prefix: t.get::<Option<String>>("project_prefix")?,
        tag: t.get::<Option<String>>("tag")?,
        running_only: t.get::<Option<bool>>("running_only")?,
        limit: t.get::<Option<usize>>("limit")?,
    })
}

fn parse_opt_datetime(tbl: &Table, key: &str) -> mlua::Result<Option<DateTime<Utc>>> {
    match tbl.get::<Option<String>>(key)? {
        Some(s) => {
            let dt = DateTime::parse_from_rfc3339(&s)
                .map_err(|e| mlua::Error::RuntimeError(format!("invalid RFC3339 '{key}': {e}")))?
                .with_timezone(&Utc);
            Ok(Some(dt))
        }
        None => Ok(None),
    }
}

fn parse_headers(tbl: Option<&Table>) -> mlua::Result<BTreeMap<String, String>> {
    let mut headers = BTreeMap::new();
    if let Some(t) = tbl {
        for pair in t.pairs::<String, String>() {
            let (k, v) = pair?;
            headers.insert(k, v);
        }
    }
    Ok(headers)
}

fn ensure_json_content_type(headers: &mut BTreeMap<String, String>) {
    let has_ct = headers
        .keys()
        .any(|k| k.eq_ignore_ascii_case("content-type"));
    if !has_ct {
        headers.insert("Content-Type".to_string(), "application/json".to_string());
    }
}

fn get_hostname() -> String {
    #[cfg(unix)]
    {
        let mut buf = [0u8; 256];
        // SAFETY: gethostname writes at most buf.len() bytes into buf.
        let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast::<libc::c_char>(), buf.len()) };
        if rc == 0 {
            let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            if let Ok(s) = std::str::from_utf8(&buf[..len]) {
                if !s.is_empty() {
                    return s.to_string();
                }
            }
        }
    }
    std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_string())
}
