// SPDX-License-Identifier: GPL-3.0-only

use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde_json::json;
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt,
    BufReader as TokioBufReader,
};
use tokio::net::UnixStream as TokioUnixStream;
use ulid::Ulid;

use crate::paths::QpPaths;
use crate::protocol::{ClientFrame, EventEnvelope, RpcErrorPayload, ServerFrame, MAX_FRAME_BYTES};
use crate::types::{
    ActiveSystemState, EntryFilter, EntryPatch, ExportFormat, LuaStatus, NewEntry, RoundingMode,
    StatusResponse, SummaryGroupBy, SummaryReport, SystemStartParams, SystemSummary, TimeEntry,
    UiSnapshot,
};
use crate::QpError;

const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_PING_TIMEOUT: Duration = Duration::from_millis(300);
const DEFAULT_AUTO_START_TIMEOUT: Duration = Duration::from_secs(3);

/// Writes a single NDJSON `ClientFrame` to `w`, enforcing `MAX_FRAME_BYTES`.
pub fn write_frame<W: Write>(w: &mut W, frame: &ClientFrame) -> Result<(), QpError> {
    let encoded = serialize_frame(frame)?;
    w.write_all(&encoded)?;
    w.write_all(b"\n")?;
    w.flush()?;
    Ok(())
}

/// Reads a single NDJSON `ServerFrame` from `r`, enforcing `MAX_FRAME_BYTES`.
/// Returns `Ok(None)` on clean EOF.
pub fn read_frame<R: BufRead>(r: &mut R) -> Result<Option<ServerFrame>, QpError> {
    loop {
        let mut buf = Vec::new();
        let n = r
            .take((MAX_FRAME_BYTES + 1) as u64)
            .read_until(b'\n', &mut buf)?;
        if n == 0 {
            return Ok(None);
        }
        if buf.len() > MAX_FRAME_BYTES {
            return Err(QpError::Protocol(format!(
                "frame exceeds max size of {MAX_FRAME_BYTES} bytes"
            )));
        }
        strip_line_ending(&mut buf);
        if buf.is_empty() {
            continue;
        }
        let frame = serde_json::from_slice(&buf)
            .map_err(|e| QpError::Protocol(format!("invalid server frame: {e}")))?;
        return Ok(Some(frame));
    }
}

/// Asynchronously writes a single NDJSON `ClientFrame` to `w`, enforcing `MAX_FRAME_BYTES`.
pub async fn write_frame_async<W: AsyncWrite + Unpin>(
    w: &mut W,
    frame: &ClientFrame,
) -> Result<(), QpError> {
    let encoded = serialize_frame(frame)?;
    w.write_all(&encoded).await?;
    w.write_all(b"\n").await?;
    w.flush().await?;
    Ok(())
}

/// Asynchronously reads a single NDJSON `ServerFrame` from `r`, enforcing `MAX_FRAME_BYTES`.
/// Returns `Ok(None)` on clean EOF.
pub async fn read_frame_async<R: AsyncBufRead + Unpin>(
    r: &mut R,
) -> Result<Option<ServerFrame>, QpError> {
    loop {
        let mut buf = Vec::new();
        let n = r
            .take((MAX_FRAME_BYTES + 1) as u64)
            .read_until(b'\n', &mut buf)
            .await?;
        if n == 0 {
            return Ok(None);
        }
        if buf.len() > MAX_FRAME_BYTES {
            return Err(QpError::Protocol(format!(
                "frame exceeds max size of {MAX_FRAME_BYTES} bytes"
            )));
        }
        strip_line_ending(&mut buf);
        if buf.is_empty() {
            continue;
        }
        let frame = serde_json::from_slice(&buf)
            .map_err(|e| QpError::Protocol(format!("invalid server frame: {e}")))?;
        return Ok(Some(frame));
    }
}

fn serialize_frame(frame: &ClientFrame) -> Result<Vec<u8>, QpError> {
    let encoded = serde_json::to_vec(frame)
        .map_err(|e| QpError::Protocol(format!("failed to serialize client frame: {e}")))?;
    if encoded.len() > MAX_FRAME_BYTES {
        return Err(QpError::Protocol(format!(
            "frame exceeds max size of {MAX_FRAME_BYTES} bytes"
        )));
    }
    Ok(encoded)
}

fn strip_line_ending(buf: &mut Vec<u8>) {
    while buf.last().is_some_and(|b| *b == b'\n' || *b == b'\r') {
        buf.pop();
    }
}

fn next_request_id() -> String {
    Ulid::new().to_string()
}

fn parse_pong(frame: Option<ServerFrame>) -> Result<String, QpError> {
    match frame {
        Some(ServerFrame::Pong { version, .. }) => Ok(version),
        Some(other) => Err(QpError::Protocol(format!(
            "expected pong frame, got {other:?}"
        ))),
        None => Err(QpError::Protocol(
            "unexpected EOF waiting for pong".to_string(),
        )),
    }
}

fn parse_rpc_response(frame: Option<ServerFrame>) -> Result<serde_json::Value, QpError> {
    match frame {
        Some(ServerFrame::Response {
            ok: true, result, ..
        }) => Ok(result.unwrap_or(serde_json::Value::Null)),
        Some(ServerFrame::Response {
            ok: false, error, ..
        }) => {
            let RpcErrorPayload { code, message } = error.unwrap_or(RpcErrorPayload {
                code: "unknown".to_string(),
                message: "rpc failed without error details".to_string(),
            });
            Err(QpError::Rpc { code, message })
        }
        Some(other) => Err(QpError::Protocol(format!(
            "expected response frame, got {other:?}"
        ))),
        None => Err(QpError::Protocol(
            "unexpected EOF waiting for response".to_string(),
        )),
    }
}

fn parse_subscribed(frame: Option<ServerFrame>) -> Result<(), QpError> {
    match frame {
        Some(ServerFrame::Subscribed { .. }) => Ok(()),
        Some(ServerFrame::Response {
            ok: false, error, ..
        }) => {
            let RpcErrorPayload { code, message } = error.unwrap_or(RpcErrorPayload {
                code: "subscribe_failed".to_string(),
                message: "subscribe rejected".to_string(),
            });
            Err(QpError::Rpc { code, message })
        }
        Some(other) => Err(QpError::Protocol(format!(
            "expected subscribed frame, got {other:?}"
        ))),
        None => Err(QpError::Protocol(
            "unexpected EOF waiting for subscribed confirmation".to_string(),
        )),
    }
}

fn decode_value<T: DeserializeOwned>(value: serde_json::Value) -> Result<T, QpError> {
    serde_json::from_value(value)
        .map_err(|e| QpError::Protocol(format!("failed to decode response payload: {e}")))
}

fn encode_value<T: serde::Serialize>(value: &T) -> Result<serde_json::Value, QpError> {
    serde_json::to_value(value)
        .map_err(|e| QpError::InvalidInput(format!("failed to encode request params: {e}")))
}

/// Synchronous NDJSON client for `qp daemon` over a Unix domain socket.
#[derive(Debug, Clone)]
pub struct QpClient {
    socket_path: PathBuf,
    timeout: Duration,
}

impl QpClient {
    pub fn new(socket_path: PathBuf) -> Self {
        Self {
            socket_path,
            timeout: DEFAULT_RPC_TIMEOUT,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    fn connect(&self) -> Result<UnixStream, QpError> {
        self.connect_with_read_timeout(Some(self.timeout))
    }

    fn connect_with_read_timeout(
        &self,
        read_timeout: Option<Duration>,
    ) -> Result<UnixStream, QpError> {
        let stream = UnixStream::connect(&self.socket_path).map_err(|e| {
            QpError::DaemonUnavailable(format!(
                "cannot connect to daemon socket {}: {e}",
                self.socket_path.display()
            ))
        })?;
        stream.set_read_timeout(read_timeout)?;
        stream.set_write_timeout(Some(self.timeout))?;
        Ok(stream)
    }

    pub fn ping(&self) -> Result<String, QpError> {
        let mut stream = self.connect()?;
        let frame = ClientFrame::Ping {
            id: Some(next_request_id()),
        };
        write_frame(&mut stream, &frame)?;
        let mut reader = BufReader::new(stream);
        parse_pong(read_frame(&mut reader)?)
    }

    pub fn rpc(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, QpError> {
        let mut stream = self.connect()?;
        let frame = ClientFrame::Rpc {
            id: Some(next_request_id()),
            method: method.to_string(),
            params,
        };
        write_frame(&mut stream, &frame)?;
        let mut reader = BufReader::new(stream);
        parse_rpc_response(read_frame(&mut reader)?)
    }

    pub fn emit(
        &self,
        event_type: &str,
        source: Option<&str>,
        payload: serde_json::Value,
    ) -> Result<EventEnvelope, QpError> {
        let mut stream = self.connect()?;
        let frame = ClientFrame::Emit {
            id: Some(next_request_id()),
            event_type: event_type.to_string(),
            source: source.map(str::to_string),
            payload,
        };
        write_frame(&mut stream, &frame)?;
        let mut reader = BufReader::new(stream);
        let value = parse_rpc_response(read_frame(&mut reader)?)?;
        decode_value(value)
    }

    pub fn status(&self) -> Result<StatusResponse, QpError> {
        decode_value(self.rpc("status", json!({}))?)
    }

    pub fn snapshot(&self) -> Result<UiSnapshot, QpError> {
        decode_value(self.rpc("snapshot", json!({}))?)
    }

    pub fn start(&self, entry: &NewEntry, auto_stop: bool) -> Result<TimeEntry, QpError> {
        let val = self.rpc(
            "start",
            json!({
                "entry": encode_value(entry)?,
                "auto_stop": auto_stop,
            }),
        )?;
        decode_value(val)
    }

    pub fn stop(&self, note: Option<&str>) -> Result<TimeEntry, QpError> {
        decode_value(self.rpc("stop", json!({ "note": note }))?)
    }

    pub fn switch(&self, entry: &NewEntry) -> Result<TimeEntry, QpError> {
        let val = self.rpc("switch", json!({ "entry": encode_value(entry)? }))?;
        decode_value(val)
    }

    pub fn edit(&self, id: &str, patch: &EntryPatch) -> Result<TimeEntry, QpError> {
        let val = self.rpc(
            "edit",
            json!({
                "id": id,
                "patch": encode_value(patch)?,
            }),
        )?;
        decode_value(val)
    }

    pub fn delete(&self, id: &str) -> Result<TimeEntry, QpError> {
        decode_value(self.rpc("delete", json!({ "id": id }))?)
    }

    pub fn log(&self, filter: &EntryFilter) -> Result<Vec<TimeEntry>, QpError> {
        decode_value(self.rpc("log", encode_value(filter)?)?)
    }

    pub fn report(
        &self,
        filter: &EntryFilter,
        group_by: SummaryGroupBy,
        rounding: Option<RoundingMode>,
    ) -> Result<SummaryReport, QpError> {
        let val = self.rpc(
            "report",
            json!({
                "filter": encode_value(filter)?,
                "group_by": encode_value(&group_by)?,
                "rounding": rounding.map(|r| encode_value(&r)).transpose()?,
            }),
        )?;
        decode_value(val)
    }

    pub fn export(&self, filter: &EntryFilter, format: ExportFormat) -> Result<String, QpError> {
        let val = self.rpc(
            "export",
            json!({
                "filter": encode_value(filter)?,
                "format": encode_value(&format)?,
            }),
        )?;
        decode_value(val)
    }

    pub fn recent_projects(&self, limit: usize) -> Result<Vec<String>, QpError> {
        decode_value(self.rpc("recent_projects", json!({ "limit": limit }))?)
    }

    pub fn reload(&self) -> Result<LuaStatus, QpError> {
        decode_value(self.rpc("reload", json!({}))?)
    }

    pub fn system_list(&self) -> Result<Vec<SystemSummary>, QpError> {
        decode_value(self.rpc("system.list", json!({}))?)
    }

    pub fn system_status(&self) -> Result<Option<ActiveSystemState>, QpError> {
        decode_value(self.rpc("system.status", json!({}))?)
    }

    pub fn system_start(&self, params: &SystemStartParams) -> Result<ActiveSystemState, QpError> {
        decode_value(self.rpc("system.start", encode_value(params)?)?)
    }

    pub fn system_skip(&self) -> Result<ActiveSystemState, QpError> {
        decode_value(self.rpc("system.skip", json!({}))?)
    }

    pub fn system_pause(&self) -> Result<ActiveSystemState, QpError> {
        decode_value(self.rpc("system.pause", json!({}))?)
    }

    pub fn system_resume(&self) -> Result<ActiveSystemState, QpError> {
        decode_value(self.rpc("system.resume", json!({}))?)
    }

    pub fn system_stop(&self) -> Result<Option<ActiveSystemState>, QpError> {
        decode_value(self.rpc("system.stop", json!({}))?)
    }

    pub fn shutdown(&self) -> Result<(), QpError> {
        self.rpc("shutdown", json!({}))?;
        Ok(())
    }

    /// Opens a persistent subscription stream for events matching `patterns`.
    /// The returned stream has no read timeout.
    pub fn subscribe(&self, patterns: Vec<String>) -> Result<SyncEventStream, QpError> {
        let mut stream = self.connect_with_read_timeout(None)?;
        let frame = ClientFrame::Subscribe {
            id: Some(next_request_id()),
            patterns,
        };
        write_frame(&mut stream, &frame)?;
        let mut reader = BufReader::new(stream);
        parse_subscribed(read_frame(&mut reader)?)?;
        Ok(SyncEventStream { reader })
    }
}

/// Blocking iterator over subscribed `EventEnvelope`s from `qp daemon`.
pub struct SyncEventStream {
    reader: BufReader<UnixStream>,
}

impl Iterator for SyncEventStream {
    type Item = Result<EventEnvelope, QpError>;

    fn next(&mut self) -> Option<Self::Item> {
        match read_frame(&mut self.reader) {
            Ok(None) => None,
            Ok(Some(ServerFrame::Event { event })) => Some(Ok(event)),
            Ok(Some(other)) => Some(Err(QpError::Protocol(format!(
                "expected event frame, got {other:?}"
            )))),
            Err(e) => Some(Err(e)),
        }
    }
}

/// Asynchronous NDJSON client for `qp daemon` over a Unix domain socket.
#[derive(Debug, Clone)]
pub struct AsyncQpClient {
    socket_path: PathBuf,
    timeout: Duration,
}

impl AsyncQpClient {
    pub fn new(socket_path: PathBuf) -> Self {
        Self {
            socket_path,
            timeout: DEFAULT_RPC_TIMEOUT,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    async fn connect(&self) -> Result<TokioUnixStream, QpError> {
        TokioUnixStream::connect(&self.socket_path)
            .await
            .map_err(|e| {
                QpError::DaemonUnavailable(format!(
                    "cannot connect to daemon socket {}: {e}",
                    self.socket_path.display()
                ))
            })
    }

    async fn with_io_timeout<F, T>(&self, fut: F) -> Result<T, QpError>
    where
        F: std::future::Future<Output = Result<T, QpError>>,
    {
        tokio::time::timeout(self.timeout, fut).await.map_err(|_| {
            QpError::DaemonUnavailable(format!("request timed out after {:?}", self.timeout))
        })?
    }

    pub async fn ping(&self) -> Result<String, QpError> {
        self.with_io_timeout(async {
            let mut stream = self.connect().await?;
            let frame = ClientFrame::Ping {
                id: Some(next_request_id()),
            };
            write_frame_async(&mut stream, &frame).await?;
            let mut reader = TokioBufReader::new(stream);
            parse_pong(read_frame_async(&mut reader).await?)
        })
        .await
    }

    pub async fn rpc(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, QpError> {
        self.with_io_timeout(async {
            let mut stream = self.connect().await?;
            let frame = ClientFrame::Rpc {
                id: Some(next_request_id()),
                method: method.to_string(),
                params,
            };
            write_frame_async(&mut stream, &frame).await?;
            let mut reader = TokioBufReader::new(stream);
            parse_rpc_response(read_frame_async(&mut reader).await?)
        })
        .await
    }

    pub async fn emit(
        &self,
        event_type: &str,
        source: Option<&str>,
        payload: serde_json::Value,
    ) -> Result<EventEnvelope, QpError> {
        let value = self
            .with_io_timeout(async {
                let mut stream = self.connect().await?;
                let frame = ClientFrame::Emit {
                    id: Some(next_request_id()),
                    event_type: event_type.to_string(),
                    source: source.map(str::to_string),
                    payload,
                };
                write_frame_async(&mut stream, &frame).await?;
                let mut reader = TokioBufReader::new(stream);
                parse_rpc_response(read_frame_async(&mut reader).await?)
            })
            .await?;
        decode_value(value)
    }

    pub async fn status(&self) -> Result<StatusResponse, QpError> {
        decode_value(self.rpc("status", json!({})).await?)
    }

    pub async fn snapshot(&self) -> Result<UiSnapshot, QpError> {
        decode_value(self.rpc("snapshot", json!({})).await?)
    }

    pub async fn start(&self, entry: &NewEntry, auto_stop: bool) -> Result<TimeEntry, QpError> {
        let val = self
            .rpc(
                "start",
                json!({
                    "entry": encode_value(entry)?,
                    "auto_stop": auto_stop,
                }),
            )
            .await?;
        decode_value(val)
    }

    pub async fn stop(&self, note: Option<&str>) -> Result<TimeEntry, QpError> {
        decode_value(self.rpc("stop", json!({ "note": note })).await?)
    }

    pub async fn switch(&self, entry: &NewEntry) -> Result<TimeEntry, QpError> {
        let val = self
            .rpc("switch", json!({ "entry": encode_value(entry)? }))
            .await?;
        decode_value(val)
    }

    pub async fn edit(&self, id: &str, patch: &EntryPatch) -> Result<TimeEntry, QpError> {
        let val = self
            .rpc(
                "edit",
                json!({
                    "id": id,
                    "patch": encode_value(patch)?,
                }),
            )
            .await?;
        decode_value(val)
    }

    pub async fn delete(&self, id: &str) -> Result<TimeEntry, QpError> {
        decode_value(self.rpc("delete", json!({ "id": id })).await?)
    }

    pub async fn log(&self, filter: &EntryFilter) -> Result<Vec<TimeEntry>, QpError> {
        decode_value(self.rpc("log", encode_value(filter)?).await?)
    }

    pub async fn report(
        &self,
        filter: &EntryFilter,
        group_by: SummaryGroupBy,
        rounding: Option<RoundingMode>,
    ) -> Result<SummaryReport, QpError> {
        let val = self
            .rpc(
                "report",
                json!({
                    "filter": encode_value(filter)?,
                    "group_by": encode_value(&group_by)?,
                    "rounding": rounding.map(|r| encode_value(&r)).transpose()?,
                }),
            )
            .await?;
        decode_value(val)
    }

    pub async fn export(
        &self,
        filter: &EntryFilter,
        format: ExportFormat,
    ) -> Result<String, QpError> {
        let val = self
            .rpc(
                "export",
                json!({
                    "filter": encode_value(filter)?,
                    "format": encode_value(&format)?,
                }),
            )
            .await?;
        decode_value(val)
    }

    pub async fn recent_projects(&self, limit: usize) -> Result<Vec<String>, QpError> {
        decode_value(
            self.rpc("recent_projects", json!({ "limit": limit }))
                .await?,
        )
    }

    pub async fn reload(&self) -> Result<LuaStatus, QpError> {
        decode_value(self.rpc("reload", json!({})).await?)
    }

    pub async fn system_list(&self) -> Result<Vec<SystemSummary>, QpError> {
        decode_value(self.rpc("system.list", json!({})).await?)
    }

    pub async fn system_status(&self) -> Result<Option<ActiveSystemState>, QpError> {
        decode_value(self.rpc("system.status", json!({})).await?)
    }

    pub async fn system_start(
        &self,
        params: &SystemStartParams,
    ) -> Result<ActiveSystemState, QpError> {
        decode_value(self.rpc("system.start", encode_value(params)?).await?)
    }

    pub async fn system_skip(&self) -> Result<ActiveSystemState, QpError> {
        decode_value(self.rpc("system.skip", json!({})).await?)
    }

    pub async fn system_pause(&self) -> Result<ActiveSystemState, QpError> {
        decode_value(self.rpc("system.pause", json!({})).await?)
    }

    pub async fn system_resume(&self) -> Result<ActiveSystemState, QpError> {
        decode_value(self.rpc("system.resume", json!({})).await?)
    }

    pub async fn system_stop(&self) -> Result<Option<ActiveSystemState>, QpError> {
        decode_value(self.rpc("system.stop", json!({})).await?)
    }

    pub async fn shutdown(&self) -> Result<(), QpError> {
        self.rpc("shutdown", json!({})).await?;
        Ok(())
    }

    pub async fn subscribe(&self, patterns: Vec<String>) -> Result<AsyncEventStream, QpError> {
        let mut reader = self
            .with_io_timeout(async {
                let mut stream = self.connect().await?;
                let frame = ClientFrame::Subscribe {
                    id: Some(next_request_id()),
                    patterns,
                };
                write_frame_async(&mut stream, &frame).await?;
                let mut reader = TokioBufReader::new(stream);
                parse_subscribed(read_frame_async(&mut reader).await?)?;
                Ok(reader)
            })
            .await?;
        let _ = &mut reader;
        Ok(AsyncEventStream { reader })
    }
}

/// Asynchronous stream of subscribed `EventEnvelope`s from `qp daemon`.
pub struct AsyncEventStream {
    reader: TokioBufReader<TokioUnixStream>,
}

impl AsyncEventStream {
    pub async fn next_event(&mut self) -> Result<Option<EventEnvelope>, QpError> {
        match read_frame_async(&mut self.reader).await? {
            None => Ok(None),
            Some(ServerFrame::Event { event }) => Ok(Some(event)),
            Some(other) => Err(QpError::Protocol(format!(
                "expected event frame, got {other:?}"
            ))),
        }
    }
}

/// Configuration for `ensure_daemon_running`.
#[derive(Debug, Clone)]
pub struct AutoStartConfig {
    pub socket_path: PathBuf,
    pub daemon_bin: PathBuf,
    pub config_path: Option<PathBuf>,
    pub data_dir: Option<PathBuf>,
    pub state_dir: Option<PathBuf>,
    pub timeout: Duration,
}

impl AutoStartConfig {
    pub fn from_paths(paths: &QpPaths, daemon_bin: PathBuf) -> Self {
        Self {
            socket_path: paths.socket_file.clone(),
            daemon_bin,
            config_path: Some(paths.config_file.clone()),
            data_dir: Some(paths.data_dir.clone()),
            state_dir: Some(paths.state_dir.clone()),
            timeout: DEFAULT_AUTO_START_TIMEOUT,
        }
    }
}

/// Ensures `qp daemon` is listening on `cfg.socket_path`, spawning it detached if needed.
/// Returns `Ok(false)` if already running, `Ok(true)` if freshly spawned.
pub fn ensure_daemon_running(cfg: &AutoStartConfig) -> Result<bool, QpError> {
    let probe = QpClient::new(cfg.socket_path.clone()).with_timeout(DEFAULT_PING_TIMEOUT);
    if probe.ping().is_ok() {
        return Ok(false);
    }

    let (stdout_cfg, stderr_cfg) = open_daemon_log(cfg.state_dir.as_deref());

    let mut cmd = Command::new(&cfg.daemon_bin);
    cmd.arg("daemon")
        .arg("--foreground")
        .arg("--socket")
        .arg(&cfg.socket_path);
    if let Some(ref config_path) = cfg.config_path {
        cmd.arg("--config").arg(config_path);
    }
    if let Some(ref data_dir) = cfg.data_dir {
        cmd.arg("--data-dir").arg(data_dir);
    }
    cmd.stdin(Stdio::null())
        .stdout(stdout_cfg)
        .stderr(stderr_cfg);

    #[cfg(unix)]
    // SAFETY: `setsid()` is async-signal-safe and detaches the child into a new session.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }

    let mut child = cmd.spawn().map_err(|e| {
        QpError::DaemonUnavailable(format!(
            "failed to spawn daemon {}: {e}",
            cfg.daemon_bin.display()
        ))
    })?;

    let deadline = Instant::now() + cfg.timeout;
    let mut backoff = Duration::from_millis(25);
    loop {
        if probe.ping().is_ok() {
            return Ok(true);
        }
        if let Ok(Some(status)) = child.try_wait() {
            if !status.success() {
                return Err(QpError::DaemonUnavailable(format!(
                    "daemon exited prematurely with status {status}"
                )));
            }
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(QpError::DaemonUnavailable(format!(
                "daemon did not become ready at {} within {:?}",
                cfg.socket_path.display(),
                cfg.timeout
            )));
        }
        let remaining = deadline.saturating_duration_since(now);
        std::thread::sleep(backoff.min(remaining));
        backoff = (backoff * 2).min(Duration::from_millis(200));
    }
}

fn open_daemon_log(state_dir: Option<&Path>) -> (Stdio, Stdio) {
    if let Some(dir) = state_dir {
        if std::fs::create_dir_all(dir).is_ok() {
            let log_path = dir.join("daemon.log");
            if let Ok(file) = OpenOptions::new().create(true).append(true).open(log_path) {
                if let Ok(err_file) = file.try_clone() {
                    return (Stdio::from(file), Stdio::from(err_file));
                }
            }
        }
    }
    (Stdio::null(), Stdio::null())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::os::unix::net::UnixListener;
    use std::thread;

    fn read_client_frame_sync(reader: &mut BufReader<UnixStream>) -> ClientFrame {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }

    fn write_server_frame_sync(stream: &mut UnixStream, frame: &ServerFrame) {
        let json = serde_json::to_string(frame).unwrap();
        stream.write_all(json.as_bytes()).unwrap();
        stream.write_all(b"\n").unwrap();
        stream.flush().unwrap();
    }

    #[test]
    fn sync_ping_rpc_and_emit_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("qp.sock");
        let listener = UnixListener::bind(&sock).unwrap();

        let server = thread::spawn(move || {
            for stream in listener.incoming().take(4) {
                let mut stream = stream.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                match read_client_frame_sync(&mut reader) {
                    ClientFrame::Ping { id } => {
                        write_server_frame_sync(
                            &mut stream,
                            &ServerFrame::Pong {
                                id,
                                version: "0.1.0-test".to_string(),
                            },
                        );
                    }
                    ClientFrame::Rpc { id, method, params } => {
                        if method == "status" {
                            write_server_frame_sync(
                                &mut stream,
                                &ServerFrame::Response {
                                    id,
                                    ok: true,
                                    result: Some(
                                        json!({ "echo_method": method, "params": params }),
                                    ),
                                    error: None,
                                },
                            );
                        } else {
                            write_server_frame_sync(
                                &mut stream,
                                &ServerFrame::Response {
                                    id,
                                    ok: false,
                                    result: None,
                                    error: Some(RpcErrorPayload {
                                        code: "not_running".to_string(),
                                        message: "no timer running".to_string(),
                                    }),
                                },
                            );
                        }
                    }
                    ClientFrame::Emit {
                        id,
                        event_type,
                        source,
                        payload,
                    } => {
                        let ev = EventEnvelope::new(
                            event_type,
                            source.unwrap_or_else(|| "external".to_string()),
                            payload,
                        );
                        write_server_frame_sync(
                            &mut stream,
                            &ServerFrame::Response {
                                id,
                                ok: true,
                                result: Some(serde_json::to_value(ev).unwrap()),
                                error: None,
                            },
                        );
                    }
                    ClientFrame::Subscribe { .. } => unreachable!(),
                }
            }
        });

        let client = QpClient::new(sock);
        assert_eq!(client.ping().unwrap(), "0.1.0-test");

        let ok_res = client.rpc("status", json!({ "a": 1 })).unwrap();
        assert_eq!(ok_res["echo_method"], "status");
        assert_eq!(ok_res["params"]["a"], 1);

        let err = client.rpc("stop", json!({})).unwrap_err();
        match err {
            QpError::Rpc { code, message } => {
                assert_eq!(code, "not_running");
                assert_eq!(message, "no timer running");
            }
            other => panic!("expected Rpc error, got {other:?}"),
        }

        let ev = client
            .emit("ext.git.commit", Some("git"), json!({ "sha": "abc" }))
            .unwrap();
        assert_eq!(ev.event_type, "ext.git.commit");
        assert_eq!(ev.source, "git");
        assert_eq!(ev.payload["sha"], "abc");

        server.join().unwrap();
    }

    #[test]
    fn sync_subscribe_streams_multiple_events() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("sub.sock");
        let listener = UnixListener::bind(&sock).unwrap();

        let server = thread::spawn(move || {
            let mut stream = listener.incoming().next().unwrap().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            match read_client_frame_sync(&mut reader) {
                ClientFrame::Subscribe { id, patterns } => {
                    write_server_frame_sync(&mut stream, &ServerFrame::Subscribed { id, patterns });
                    write_server_frame_sync(
                        &mut stream,
                        &ServerFrame::Event {
                            event: EventEnvelope::new("entry.started", "daemon", json!({ "n": 1 })),
                        },
                    );
                    write_server_frame_sync(
                        &mut stream,
                        &ServerFrame::Event {
                            event: EventEnvelope::new("entry.stopped", "daemon", json!({ "n": 2 })),
                        },
                    );
                }
                other => panic!("expected Subscribe, got {other:?}"),
            }
        });

        let client = QpClient::new(sock);
        let events: Vec<EventEnvelope> = client
            .subscribe(vec!["entry.*".to_string()])
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();

        assert_eq!(events.len(), 2);
        assert_eq!(events[0].event_type, "entry.started");
        assert_eq!(events[1].event_type, "entry.stopped");

        server.join().unwrap();
    }

    #[tokio::test]
    async fn async_ping_rpc_emit_and_subscribe() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("async.sock");
        let listener = tokio::net::UnixListener::bind(&sock).unwrap();

        let server = tokio::spawn(async move {
            for _ in 0..5 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let (read_half, mut write_half) = stream.split();
                let mut reader = TokioBufReader::new(read_half);
                let mut line = String::new();
                tokio::io::AsyncBufReadExt::read_line(&mut reader, &mut line)
                    .await
                    .unwrap();
                let frame: ClientFrame = serde_json::from_str(&line).unwrap();
                match frame {
                    ClientFrame::Ping { id } => {
                        let out = serde_json::to_string(&ServerFrame::Pong {
                            id,
                            version: "0.1.0-async".to_string(),
                        })
                        .unwrap();
                        write_half.write_all(out.as_bytes()).await.unwrap();
                        write_half.write_all(b"\n").await.unwrap();
                    }
                    ClientFrame::Rpc { id, method, .. } => {
                        let resp = if method == "ok" {
                            ServerFrame::Response {
                                id,
                                ok: true,
                                result: Some(json!({ "good": true })),
                                error: None,
                            }
                        } else {
                            ServerFrame::Response {
                                id,
                                ok: false,
                                result: None,
                                error: Some(RpcErrorPayload {
                                    code: "invalid_input".to_string(),
                                    message: "bad arg".to_string(),
                                }),
                            }
                        };
                        let out = serde_json::to_string(&resp).unwrap();
                        write_half.write_all(out.as_bytes()).await.unwrap();
                        write_half.write_all(b"\n").await.unwrap();
                    }
                    ClientFrame::Emit {
                        id,
                        event_type,
                        source,
                        payload,
                    } => {
                        let ev = EventEnvelope::new(
                            event_type,
                            source.unwrap_or_else(|| "external".to_string()),
                            payload,
                        );
                        let out = serde_json::to_string(&ServerFrame::Response {
                            id,
                            ok: true,
                            result: Some(serde_json::to_value(ev).unwrap()),
                            error: None,
                        })
                        .unwrap();
                        write_half.write_all(out.as_bytes()).await.unwrap();
                        write_half.write_all(b"\n").await.unwrap();
                    }
                    ClientFrame::Subscribe { id, patterns } => {
                        let sub = serde_json::to_string(&ServerFrame::Subscribed { id, patterns })
                            .unwrap();
                        write_half.write_all(sub.as_bytes()).await.unwrap();
                        write_half.write_all(b"\n").await.unwrap();

                        for ev_type in ["entry.started", "timer.tick"] {
                            let ev = serde_json::to_string(&ServerFrame::Event {
                                event: EventEnvelope::new(ev_type, "daemon", json!({})),
                            })
                            .unwrap();
                            write_half.write_all(ev.as_bytes()).await.unwrap();
                            write_half.write_all(b"\n").await.unwrap();
                        }
                    }
                }
            }
        });

        let client = AsyncQpClient::new(sock);
        assert_eq!(client.ping().await.unwrap(), "0.1.0-async");
        assert_eq!(client.rpc("ok", json!({})).await.unwrap()["good"], true);

        let err = client.rpc("bad", json!({})).await.unwrap_err();
        assert!(matches!(err, QpError::Rpc { code, .. } if code == "invalid_input"));

        let ev = client
            .emit("ext.test", None, json!({ "k": "v" }))
            .await
            .unwrap();
        assert_eq!(ev.event_type, "ext.test");
        assert_eq!(ev.source, "external");

        let mut stream = client.subscribe(vec!["*".to_string()]).await.unwrap();
        assert_eq!(
            stream.next_event().await.unwrap().unwrap().event_type,
            "entry.started"
        );
        assert_eq!(
            stream.next_event().await.unwrap().unwrap().event_type,
            "timer.tick"
        );
        assert!(stream.next_event().await.unwrap().is_none());

        server.await.unwrap();
    }

    #[test]
    fn rejects_oversized_frames() {
        let huge = vec![b'a'; MAX_FRAME_BYTES + 16];
        let mut cursor = Cursor::new(huge);
        let err = read_frame(&mut cursor).unwrap_err();
        assert!(matches!(err, QpError::Protocol(_)));

        let oversized_frame = ClientFrame::Emit {
            id: None,
            event_type: "ext.huge".to_string(),
            source: None,
            payload: json!({ "blob": "x".repeat(MAX_FRAME_BYTES + 1) }),
        };
        let mut sink = Vec::new();
        let err = write_frame(&mut sink, &oversized_frame).unwrap_err();
        assert!(matches!(err, QpError::Protocol(_)));
    }

    #[tokio::test]
    async fn returns_daemon_unavailable_when_socket_missing() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("does-not-exist.sock");

        let sync_client = QpClient::new(missing.clone());
        let err = sync_client.ping().unwrap_err();
        assert!(matches!(err, QpError::DaemonUnavailable(_)));

        let async_client = AsyncQpClient::new(missing.clone());
        let err = async_client.ping().await.unwrap_err();
        assert!(matches!(err, QpError::DaemonUnavailable(_)));

        let cfg = AutoStartConfig {
            socket_path: missing,
            daemon_bin: dir.path().join("nonexistent-qp-bin"),
            config_path: None,
            data_dir: None,
            state_dir: Some(dir.path().to_path_buf()),
            timeout: Duration::from_millis(200),
        };
        let err = ensure_daemon_running(&cfg).unwrap_err();
        assert!(matches!(err, QpError::DaemonUnavailable(_)));
    }
}
