// SPDX-License-Identifier: GPL-3.0-only

use std::ffi::{c_char, c_void, CStr, CString};
use std::panic::{self, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use chrono::{TimeZone, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use qp_core::client::{ensure_daemon_running, AsyncQpClient, AutoStartConfig, QpClient};
use qp_core::protocol::EventEnvelope;
use qp_core::types::{
    ActiveSystemState, DaemonInfo, LuaStatus, StatusResponse, SystemPhaseKind, SystemSummary,
    TimeEntry, UiSnapshot,
};
use qp_core::{QpError, QpPaths};

pub type QpEventCallbackFn =
    Option<unsafe extern "C" fn(user_data: *mut c_void, event_json_utf8: *const c_char)>;

static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();

fn runtime() -> &'static tokio::runtime::Runtime {
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("qp-ffi-worker")
            .enable_all()
            .build()
            .expect("failed to build qp-ffi tokio runtime")
    })
}

#[derive(Serialize)]
struct OkEnvelope<T: Serialize> {
    ok: T,
}

#[derive(Serialize)]
struct ErrEnvelope {
    err: ErrDetail,
}

#[derive(Serialize)]
struct ErrDetail {
    kind: String,
    message: String,
}

#[derive(Serialize)]
struct DefaultPathsDto {
    config_dir: String,
    config_file: String,
    data_dir: String,
    db_file: String,
    state_dir: String,
    socket_file: String,
    pid_file: String,
    log_file: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InitConfig {
    #[serde(alias = "socket_path")]
    socket_path: Option<String>,
    #[serde(alias = "daemon_bin")]
    daemon_bin: Option<String>,
    #[serde(alias = "config_path")]
    config_path: Option<String>,
    #[serde(alias = "data_dir")]
    data_dir: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct EnsureDaemonResult {
    started: bool,
    socket_path: String,
}

#[derive(Deserialize)]
struct RpcRequest {
    method: String,
    #[serde(default)]
    params: serde_json::Value,
}

#[derive(Deserialize)]
struct EmitRequest {
    #[serde(rename = "type", alias = "event_type")]
    event_type: String,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    payload: serde_json::Value,
}

#[derive(Clone, Copy)]
struct CallbackTarget {
    cb: unsafe extern "C" fn(user_data: *mut c_void, event_json_utf8: *const c_char),
    user_data: usize,
}

struct SubscriberState {
    stop_tx: watch::Sender<bool>,
    join_handle: tokio::task::JoinHandle<()>,
}

pub struct QpClientHandle {
    socket_path: PathBuf,
    daemon_bin: PathBuf,
    config_path: Option<PathBuf>,
    data_dir: Option<PathBuf>,
    state_dir: Option<PathBuf>,
    client: QpClient,
    sub: Mutex<Option<SubscriberState>>,
}

impl QpClientHandle {
    fn stop_subscriber(&self) {
        let state = {
            let mut guard = self.sub.lock().unwrap_or_else(|e| e.into_inner());
            guard.take()
        };

        if let Some(SubscriberState {
            stop_tx,
            mut join_handle,
        }) = state
        {
            let _ = stop_tx.send(true);
            runtime().block_on(async {
                if tokio::time::timeout(Duration::from_secs(1), &mut join_handle)
                    .await
                    .is_err()
                {
                    join_handle.abort();
                    let _ = join_handle.await;
                }
            });
        }
    }
}

fn to_c_string(s: String) -> CString {
    match CString::new(s) {
        Ok(cs) => cs,
        Err(e) => {
            let sanitized = String::from_utf8_lossy(&e.into_vec()).replace('\0', "");
            CString::new(sanitized).expect("sanitized string has no NUL bytes")
        }
    }
}

fn into_c_string(s: String) -> *mut c_char {
    to_c_string(s).into_raw()
}

fn ok_json<T: Serialize>(value: T) -> *mut c_char {
    match serde_json::to_string(&OkEnvelope { ok: value }) {
        Ok(json) => into_c_string(json),
        Err(e) => err_json("serialize", format!("failed to serialize response: {e}")),
    }
}

fn err_json(kind: &str, message: impl Into<String>) -> *mut c_char {
    let payload = ErrEnvelope {
        err: ErrDetail {
            kind: kind.to_string(),
            message: message.into(),
        },
    };
    let json = serde_json::to_string(&payload).unwrap_or_else(|_| {
        r#"{"err":{"kind":"serialize","message":"failed to serialize error"}}"#.to_string()
    });
    into_c_string(json)
}

fn qp_err_to_json(err: &QpError) -> *mut c_char {
    err_json(err.error_code(), err.to_string())
}

fn ffi_catch<F>(f: F) -> *mut c_char
where
    F: FnOnce() -> *mut c_char + panic::UnwindSafe,
{
    match panic::catch_unwind(f) {
        Ok(ptr) => ptr,
        Err(payload) => {
            let msg = if let Some(s) = payload.downcast_ref::<&str>() {
                (*s).to_string()
            } else if let Some(s) = payload.downcast_ref::<String>() {
                s.clone()
            } else {
                "unknown panic in qp-ffi".to_string()
            };
            err_json("panic", msg)
        }
    }
}

unsafe fn read_c_str<'a>(ptr: *const c_char, field: &str) -> Result<&'a str, QpError> {
    if ptr.is_null() {
        return Err(QpError::InvalidInput(format!("null pointer for {field}")));
    }
    unsafe { CStr::from_ptr(ptr) }
        .to_str()
        .map_err(|e| QpError::InvalidInput(format!("invalid UTF-8 for {field}: {e}")))
}

unsafe fn read_optional_c_str<'a>(
    ptr: *const c_char,
    field: &str,
) -> Result<Option<&'a str>, QpError> {
    if ptr.is_null() {
        return Ok(None);
    }
    let s = unsafe { CStr::from_ptr(ptr) }
        .to_str()
        .map_err(|e| QpError::InvalidInput(format!("invalid UTF-8 for {field}: {e}")))?;
    if s.trim().is_empty() {
        Ok(None)
    } else {
        Ok(Some(s))
    }
}

unsafe fn with_handle<F>(handle: *mut QpClientHandle, f: F) -> *mut c_char
where
    F: FnOnce(&QpClientHandle) -> *mut c_char + panic::UnwindSafe,
{
    ffi_catch(AssertUnwindSafe(|| {
        if handle.is_null() {
            return err_json("null_handle", "QpClientHandle is null");
        }
        let h = unsafe { &*handle };
        f(h)
    }))
}

/// Frees a C string previously returned by a `qp_*` function.
///
/// # Safety
/// `ptr` must be either null or a pointer returned by a `qp_*` FFI function in this library that has not yet been freed.
#[no_mangle]
pub unsafe extern "C" fn qp_string_free(ptr: *mut c_char) {
    if !ptr.is_null() {
        drop(unsafe { CString::from_raw(ptr) });
    }
}

#[no_mangle]
pub extern "C" fn qp_default_paths() -> *mut c_char {
    ffi_catch(|| match QpPaths::resolve() {
        Ok(paths) => ok_json(DefaultPathsDto {
            config_dir: paths.config_dir.to_string_lossy().into_owned(),
            config_file: paths.config_file.to_string_lossy().into_owned(),
            data_dir: paths.data_dir.to_string_lossy().into_owned(),
            db_file: paths.db_file.to_string_lossy().into_owned(),
            state_dir: paths.state_dir.to_string_lossy().into_owned(),
            socket_file: paths.socket_file.to_string_lossy().into_owned(),
            pid_file: paths.pid_file.to_string_lossy().into_owned(),
            log_file: paths.log_file.to_string_lossy().into_owned(),
        }),
        Err(e) => qp_err_to_json(&e),
    })
}

#[no_mangle]
pub extern "C" fn qp_demo_preview_snapshot() -> *mut c_char {
    ffi_catch(|| {
        let mut demo_meta = serde_json::Map::new();
        demo_meta.insert(
            "source".to_string(),
            serde_json::Value::String("demo".to_string()),
        );

        let running = TimeEntry {
            id: "01DEMO00000000000000000004".to_string(),
            project: "quarter-passed".to_string(),
            tags: vec!["rust".to_string(), "macos".to_string()],
            note: Some("Building native menu bar UI".to_string()),
            started_at: Utc.with_ymd_and_hms(2026, 12, 22, 13, 30, 0).unwrap(),
            ended_at: None,
            meta: demo_meta,
        };

        let completed_1 = TimeEntry {
            id: "01DEMO00000000000000000003".to_string(),
            project: "docs/handbook".to_string(),
            tags: vec!["writing".to_string()],
            note: None,
            started_at: Utc.with_ymd_and_hms(2026, 12, 22, 12, 45, 0).unwrap(),
            ended_at: Some(Utc.with_ymd_and_hms(2026, 12, 22, 13, 20, 0).unwrap()),
            meta: serde_json::Map::new(),
        };

        let completed_2 = TimeEntry {
            id: "01DEMO00000000000000000002".to_string(),
            project: "acme/api".to_string(),
            tags: vec!["review".to_string()],
            note: Some("PR #142 auth refactor".to_string()),
            started_at: Utc.with_ymd_and_hms(2026, 12, 22, 11, 0, 0).unwrap(),
            ended_at: Some(Utc.with_ymd_and_hms(2026, 12, 22, 12, 15, 0).unwrap()),
            meta: serde_json::Map::new(),
        };

        let completed_3 = TimeEntry {
            id: "01DEMO00000000000000000001".to_string(),
            project: "quarter-passed".to_string(),
            tags: vec!["core".to_string(), "sqlite".to_string()],
            note: Some("WAL store & migrations".to_string()),
            started_at: Utc.with_ymd_and_hms(2026, 12, 22, 9, 0, 0).unwrap(),
            ended_at: Some(Utc.with_ymd_and_hms(2026, 12, 22, 10, 45, 0).unwrap()),
            meta: serde_json::Map::new(),
        };

        let demo_system = ActiveSystemState {
            system: "30-30".to_string(),
            phase: "focus".to_string(),
            kind: SystemPhaseKind::Work,
            round: 2,
            started_at: Utc.with_ymd_and_hms(2026, 12, 22, 13, 55, 0).unwrap(),
            ends_at: Some(Utc.with_ymd_and_hms(2026, 12, 22, 14, 25, 0).unwrap()),
            paused: false,
            paused_remaining_secs: None,
            next_phase: Some("rest".to_string()),
            awaiting_advance: false,
            project: Some("quarter-passed".to_string()),
        };

        let demo_systems = vec![
            SystemSummary {
                name: "30-30".to_string(),
                description: Some("30m focus / 30m rest alternating blocks".to_string()),
                is_default: true,
                phases: vec!["focus".to_string(), "rest".to_string()],
            },
            SystemSummary {
                name: "52-17".to_string(),
                description: Some("52m focus / 17m rest rhythm".to_string()),
                is_default: false,
                phases: vec!["focus".to_string(), "rest".to_string()],
            },
            SystemSummary {
                name: "90-20".to_string(),
                description: Some("90m ultradian focus / 20m recovery".to_string()),
                is_default: false,
                phases: vec!["focus".to_string(), "rest".to_string()],
            },
            SystemSummary {
                name: "flowtime".to_string(),
                description: Some("Open-ended focus with earned breaks".to_string()),
                is_default: false,
                phases: vec!["focus".to_string(), "break".to_string()],
            },
            SystemSummary {
                name: "pomodoro".to_string(),
                description: Some(
                    "25m focus / 5m break, 15m long break every 4 rounds".to_string(),
                ),
                is_default: false,
                phases: vec![
                    "focus".to_string(),
                    "short_break".to_string(),
                    "long_break".to_string(),
                ],
            },
        ];

        let snapshot = UiSnapshot {
            status: StatusResponse {
                running: Some(running.clone()),
                elapsed_secs: Some(1800),
                today_total_secs: 14700,
                daemon: DaemonInfo {
                    version: env!("CARGO_PKG_VERSION").to_string(),
                    pid: 4242,
                    uptime_secs: 18420,
                    socket_path: "/tmp/quarter-passed-preview/qp.sock".to_string(),
                    config_path: "~/.config/quarter-passed/init.lua".to_string(),
                    http_bind: Some("127.0.0.1:4715".to_string()),
                },
                active_system: Some(demo_system.clone()),
            },
            today_entries: vec![running, completed_1, completed_2, completed_3],
            recent_projects: vec![
                "quarter-passed".to_string(),
                "acme/api".to_string(),
                "docs/handbook".to_string(),
                "ops/infra".to_string(),
            ],
            lua: LuaStatus {
                loaded: true,
                config_path: "~/.config/quarter-passed/init.lua".to_string(),
                last_reload_at: Some(Utc.with_ymd_and_hms(2026, 12, 22, 9, 0, 0).unwrap()),
                last_error: None,
                hook_count: 3,
                timer_count: 1,
            },
            active_system: Some(demo_system),
            available_systems: demo_systems,
        };

        ok_json(snapshot)
    })
}

/// Creates a new `QpClientHandle` from an optional JSON configuration string.
///
/// # Safety
/// `init_json` must be either null or a valid, NUL-terminated UTF-8 C string.
#[no_mangle]
pub unsafe extern "C" fn qp_client_new(init_json: *const c_char) -> *mut QpClientHandle {
    let result = panic::catch_unwind(AssertUnwindSafe(|| {
        let cfg: InitConfig = match unsafe { read_optional_c_str(init_json, "init_json") } {
            Ok(Some(raw)) => match serde_json::from_str(raw) {
                Ok(parsed) => parsed,
                Err(_) => return std::ptr::null_mut(),
            },
            Ok(None) => InitConfig::default(),
            Err(_) => return std::ptr::null_mut(),
        };

        let resolved = QpPaths::resolve().ok();

        let socket_path = match cfg.socket_path.filter(|s| !s.trim().is_empty()) {
            Some(p) => PathBuf::from(p),
            None => match resolved.as_ref() {
                Some(p) => p.socket_file.clone(),
                None => return std::ptr::null_mut(),
            },
        };

        let daemon_bin = cfg
            .daemon_bin
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("qp"));

        let config_path = cfg
            .config_path
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .or_else(|| resolved.as_ref().map(|p| p.config_file.clone()));

        let data_dir = cfg
            .data_dir
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .or_else(|| resolved.as_ref().map(|p| p.data_dir.clone()));

        let state_dir = resolved.map(|p| p.state_dir);
        let client = QpClient::new(socket_path.clone());

        Box::into_raw(Box::new(QpClientHandle {
            socket_path,
            daemon_bin,
            config_path,
            data_dir,
            state_dir,
            client,
            sub: Mutex::new(None),
        }))
    }));

    result.unwrap_or(std::ptr::null_mut())
}

/// Stops any active subscriber and frees the `QpClientHandle`.
///
/// # Safety
/// `handle` must be either null or a pointer returned by `qp_client_new` that has not yet been freed.
#[no_mangle]
pub unsafe extern "C" fn qp_client_free(handle: *mut QpClientHandle) {
    if handle.is_null() {
        return;
    }
    let _ = panic::catch_unwind(AssertUnwindSafe(|| {
        let boxed = unsafe { Box::from_raw(handle) };
        boxed.stop_subscriber();
    }));
}

/// Ensures the daemon is running, spawning it detached if necessary.
///
/// # Safety
/// `handle` must be either null or a valid `QpClientHandle` pointer returned by `qp_client_new`.
#[no_mangle]
pub unsafe extern "C" fn qp_client_ensure_daemon(handle: *mut QpClientHandle) -> *mut c_char {
    unsafe {
        with_handle(handle, |h| {
            let cfg = AutoStartConfig {
                socket_path: h.socket_path.clone(),
                daemon_bin: h.daemon_bin.clone(),
                config_path: h.config_path.clone(),
                data_dir: h.data_dir.clone(),
                state_dir: h.state_dir.clone(),
                timeout: Duration::from_secs(3),
            };
            match ensure_daemon_running(&cfg) {
                Ok(started) => ok_json(EnsureDaemonResult {
                    started,
                    socket_path: h.socket_path.to_string_lossy().into_owned(),
                }),
                Err(e) => qp_err_to_json(&e),
            }
        })
    }
}

/// Fetches the current `UiSnapshot` from the daemon.
///
/// # Safety
/// `handle` must be either null or a valid `QpClientHandle` pointer returned by `qp_client_new`.
#[no_mangle]
pub unsafe extern "C" fn qp_client_snapshot(handle: *mut QpClientHandle) -> *mut c_char {
    unsafe {
        with_handle(handle, |h| match h.client.snapshot() {
            Ok(snapshot) => ok_json(snapshot),
            Err(e) => qp_err_to_json(&e),
        })
    }
}

/// Sends a raw JSON-RPC request to the daemon.
///
/// # Safety
/// `handle` must be either null or a valid `QpClientHandle` pointer; `req_json` must be a valid NUL-terminated UTF-8 C string.
#[no_mangle]
pub unsafe extern "C" fn qp_client_rpc(
    handle: *mut QpClientHandle,
    req_json: *const c_char,
) -> *mut c_char {
    unsafe {
        with_handle(handle, |h| {
            let raw = match read_c_str(req_json, "req_json") {
                Ok(s) => s,
                Err(e) => return qp_err_to_json(&e),
            };
            let req: RpcRequest = match serde_json::from_str(raw) {
                Ok(r) => r,
                Err(e) => {
                    return err_json("invalid_input", format!("invalid rpc request JSON: {e}"))
                }
            };
            match h.client.rpc(&req.method, req.params) {
                Ok(val) => ok_json(val),
                Err(e) => qp_err_to_json(&e),
            }
        })
    }
}

/// Emits a custom event to the daemon event bus.
///
/// # Safety
/// `handle` must be either null or a valid `QpClientHandle` pointer; `req_json` must be a valid NUL-terminated UTF-8 C string.
#[no_mangle]
pub unsafe extern "C" fn qp_client_emit(
    handle: *mut QpClientHandle,
    req_json: *const c_char,
) -> *mut c_char {
    unsafe {
        with_handle(handle, |h| {
            let raw = match read_c_str(req_json, "req_json") {
                Ok(s) => s,
                Err(e) => return qp_err_to_json(&e),
            };
            let req: EmitRequest = match serde_json::from_str(raw) {
                Ok(r) => r,
                Err(e) => {
                    return err_json("invalid_input", format!("invalid emit request JSON: {e}"))
                }
            };
            match h
                .client
                .emit(&req.event_type, req.source.as_deref(), req.payload)
            {
                Ok(envelope) => ok_json(envelope),
                Err(e) => qp_err_to_json(&e),
            }
        })
    }
}

/// Starts a background auto-reconnecting event subscription that invokes `event_cb` for each event.
///
/// # Safety
/// `handle` must be either null or a valid `QpClientHandle` pointer; `patterns_json` must be null or a valid NUL-terminated UTF-8 C string; `user_data` must remain valid until `qp_client_unsubscribe` or `qp_client_free` returns.
#[no_mangle]
pub unsafe extern "C" fn qp_client_subscribe(
    handle: *mut QpClientHandle,
    patterns_json: *const c_char,
    event_cb: QpEventCallbackFn,
    user_data: *mut c_void,
) -> *mut c_char {
    unsafe {
        with_handle(handle, |h| {
            let Some(cb) = event_cb else {
                return err_json("invalid_input", "event_cb must not be null");
            };

            let patterns: Vec<String> = match read_optional_c_str(patterns_json, "patterns_json") {
                Ok(Some(raw)) => match serde_json::from_str(raw) {
                    Ok(p) => p,
                    Err(e) => {
                        return err_json(
                            "invalid_input",
                            format!("invalid patterns_json array: {e}"),
                        )
                    }
                },
                Ok(None) => vec!["*".to_string()],
                Err(e) => return qp_err_to_json(&e),
            };

            h.stop_subscriber();

            let (stop_tx, stop_rx) = watch::channel(false);
            let target = CallbackTarget {
                cb,
                user_data: user_data as usize,
            };
            let socket_path = h.socket_path.clone();

            let join_handle =
                runtime().spawn(run_subscriber(socket_path, patterns, target, stop_rx));

            {
                let mut guard = h.sub.lock().unwrap_or_else(|e| e.into_inner());
                *guard = Some(SubscriberState {
                    stop_tx,
                    join_handle,
                });
            }

            ok_json(serde_json::json!({ "subscribed": true }))
        })
    }
}

/// Stops any active event subscription on `handle` and waits for the background task to exit.
///
/// # Safety
/// `handle` must be either null or a valid `QpClientHandle` pointer returned by `qp_client_new`.
#[no_mangle]
pub unsafe extern "C" fn qp_client_unsubscribe(handle: *mut QpClientHandle) -> *mut c_char {
    unsafe {
        with_handle(handle, |h| {
            h.stop_subscriber();
            ok_json(serde_json::json!({ "unsubscribed": true }))
        })
    }
}

fn synthetic_connection_event(connected: bool) -> EventEnvelope {
    EventEnvelope::new(
        "connection.changed",
        "qp-ffi",
        serde_json::json!({ "connected": connected }),
    )
}

fn invoke_callback(target: CallbackTarget, event: &EventEnvelope) {
    if let Ok(json) = serde_json::to_string(event) {
        let cstr = to_c_string(json);
        unsafe {
            (target.cb)(target.user_data as *mut c_void, cstr.as_ptr());
        }
    }
}

async fn wait_stop(stop_rx: &mut watch::Receiver<bool>) {
    while !*stop_rx.borrow() {
        if stop_rx.changed().await.is_err() {
            break;
        }
    }
}

async fn run_subscriber(
    socket_path: PathBuf,
    patterns: Vec<String>,
    target: CallbackTarget,
    mut stop_rx: watch::Receiver<bool>,
) {
    let client = AsyncQpClient::new(socket_path);
    let mut backoff = Duration::from_millis(250);
    let max_backoff = Duration::from_secs(5);

    loop {
        if *stop_rx.borrow() {
            break;
        }

        let connect_res = tokio::select! {
            biased;
            _ = wait_stop(&mut stop_rx) => break,
            res = client.subscribe(patterns.clone()) => res,
        };

        if let Ok(mut stream) = connect_res {
            backoff = Duration::from_millis(250);
            invoke_callback(target, &synthetic_connection_event(true));

            loop {
                let next = tokio::select! {
                    biased;
                    _ = wait_stop(&mut stop_rx) => return,
                    ev = stream.next_event() => ev,
                };

                match next {
                    Ok(Some(event)) => {
                        invoke_callback(target, &event);
                    }
                    Ok(None) | Err(_) => {
                        invoke_callback(target, &synthetic_connection_event(false));
                        break;
                    }
                }
            }
        }

        tokio::select! {
            biased;
            _ = wait_stop(&mut stop_rx) => break,
            _ = tokio::time::sleep(backoff) => {}
        }
        backoff = (backoff * 2).min(max_backoff);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qp_core::protocol::{ClientFrame, ServerFrame};
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::sync::{Arc, Condvar};

    unsafe fn take_json(ptr: *mut c_char) -> serde_json::Value {
        assert!(!ptr.is_null());
        let s = unsafe { CStr::from_ptr(ptr) }
            .to_str()
            .expect("valid UTF-8")
            .to_string();
        unsafe { qp_string_free(ptr) };
        serde_json::from_str(&s).expect("valid JSON envelope")
    }

    #[test]
    fn default_paths_and_demo_preview_return_valid_ok_json() {
        let paths_val = unsafe { take_json(qp_default_paths()) };
        let ok = paths_val.get("ok").expect("ok envelope for default_paths");
        assert!(ok.get("config_file").and_then(|v| v.as_str()).is_some());
        assert!(ok.get("socket_file").and_then(|v| v.as_str()).is_some());

        let preview_val = unsafe { take_json(qp_demo_preview_snapshot()) };
        let snap: UiSnapshot =
            serde_json::from_value(preview_val.get("ok").cloned().expect("ok envelope"))
                .expect("decode UiSnapshot");
        assert_eq!(
            snap.status.running.as_ref().map(|e| e.project.as_str()),
            Some("quarter-passed")
        );
        assert_eq!(snap.today_entries.len(), 4);
        assert!(snap.lua.loaded);
        assert!(!snap.recent_projects.is_empty());
    }

    #[test]
    fn null_handle_returns_null_handle_error() {
        let res = unsafe { take_json(qp_client_snapshot(std::ptr::null_mut())) };
        assert_eq!(
            res.pointer("/err/kind").and_then(|v| v.as_str()),
            Some("null_handle")
        );

        let rpc_req = CString::new(r#"{"method":"status","params":{}}"#).unwrap();
        let rpc_res = unsafe { take_json(qp_client_rpc(std::ptr::null_mut(), rpc_req.as_ptr())) };
        assert_eq!(
            rpc_res.pointer("/err/kind").and_then(|v| v.as_str()),
            Some("null_handle")
        );

        let unsub_res = unsafe { take_json(qp_client_unsubscribe(std::ptr::null_mut())) };
        assert_eq!(
            unsub_res.pointer("/err/kind").and_then(|v| v.as_str()),
            Some("null_handle")
        );
    }

    #[test]
    fn mock_unix_listener_exercises_rpc_subscribe_and_unsubscribe() {
        struct TestDir(PathBuf);
        impl Drop for TestDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let dir = PathBuf::from("/tmp").join(format!("qp-ffi-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let _tmp = TestDir(dir.clone());
        let sock_path = dir.join("qp.sock");
        let listener = UnixListener::bind(&sock_path).unwrap();

        let server = std::thread::spawn(move || {
            // Connection 1: RPC call
            {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let frame: ClientFrame = serde_json::from_str(line.trim()).unwrap();
                match frame {
                    ClientFrame::Rpc { id, method, .. } => {
                        assert_eq!(method, "status");
                        let resp = ServerFrame::Response {
                            id,
                            ok: true,
                            result: Some(serde_json::json!({ "healthy": true })),
                            error: None,
                        };
                        writeln!(stream, "{}", serde_json::to_string(&resp).unwrap()).unwrap();
                    }
                    other => panic!("unexpected frame on conn 1: {other:?}"),
                }
            }

            // Connection 2: Subscribe + push event
            {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let frame: ClientFrame = serde_json::from_str(line.trim()).unwrap();
                match frame {
                    ClientFrame::Subscribe { id, patterns } => {
                        assert_eq!(patterns, vec!["entry.*".to_string()]);
                        let sub = ServerFrame::Subscribed { id, patterns };
                        writeln!(stream, "{}", serde_json::to_string(&sub).unwrap()).unwrap();

                        let pushed = EventEnvelope::new(
                            "entry.started",
                            "daemon",
                            serde_json::json!({ "project": "quarter-passed" }),
                        );
                        let ev_frame = ServerFrame::Event { event: pushed };
                        writeln!(stream, "{}", serde_json::to_string(&ev_frame).unwrap()).unwrap();
                        stream.flush().unwrap();

                        // Keep connection open until client drops/unsubscribes.
                        let mut buf = [0u8; 16];
                        let _ = std::io::Read::read(&mut reader, &mut buf);
                    }
                    other => panic!("unexpected frame on conn 2: {other:?}"),
                }
            }
        });

        let init_json = CString::new(
            serde_json::json!({
                "socketPath": sock_path.to_string_lossy(),
            })
            .to_string(),
        )
        .unwrap();
        let handle = unsafe { qp_client_new(init_json.as_ptr()) };
        assert!(!handle.is_null());

        let rpc_req = CString::new(r#"{"method":"status","params":{}}"#).unwrap();
        let rpc_res = unsafe { take_json(qp_client_rpc(handle, rpc_req.as_ptr())) };
        assert_eq!(
            rpc_res.pointer("/ok/healthy").and_then(|v| v.as_bool()),
            Some(true)
        );

        struct CallbackCollector {
            events: Mutex<Vec<EventEnvelope>>,
            cv: Condvar,
        }

        unsafe extern "C" fn on_event(user_data: *mut c_void, event_json_utf8: *const c_char) {
            let collector = unsafe { &*(user_data as *const CallbackCollector) };
            let raw = unsafe { CStr::from_ptr(event_json_utf8) }
                .to_str()
                .expect("valid UTF-8");
            let ev: EventEnvelope = serde_json::from_str(raw).expect("valid EventEnvelope");
            let mut guard = collector.events.lock().unwrap();
            guard.push(ev);
            collector.cv.notify_all();
        }

        let collector = Arc::new(CallbackCollector {
            events: Mutex::new(Vec::new()),
            cv: Condvar::new(),
        });

        let patterns = CString::new(r#"["entry.*"]"#).unwrap();
        let sub_res = unsafe {
            take_json(qp_client_subscribe(
                handle,
                patterns.as_ptr(),
                Some(on_event),
                Arc::as_ptr(&collector) as *mut c_void,
            ))
        };
        assert_eq!(
            sub_res.pointer("/ok/subscribed").and_then(|v| v.as_bool()),
            Some(true)
        );

        let guard = collector
            .cv
            .wait_timeout_while(
                collector.events.lock().unwrap(),
                Duration::from_secs(3),
                |evs| {
                    !evs.iter().any(|e| e.event_type == "connection.changed")
                        || !evs.iter().any(|e| e.event_type == "entry.started")
                },
            )
            .unwrap()
            .0;

        assert!(guard.iter().any(|e| {
            e.event_type == "connection.changed"
                && e.payload.get("connected").and_then(|v| v.as_bool()) == Some(true)
        }));
        assert!(guard.iter().any(|e| {
            e.event_type == "entry.started"
                && e.payload.get("project").and_then(|v| v.as_str()) == Some("quarter-passed")
        }));
        drop(guard);

        let unsub_res = unsafe { take_json(qp_client_unsubscribe(handle)) };
        assert_eq!(
            unsub_res
                .pointer("/ok/unsubscribed")
                .and_then(|v| v.as_bool()),
            Some(true)
        );

        unsafe { qp_client_free(handle) };
        server.join().unwrap();
    }
}
