// SPDX-License-Identifier: GPL-3.0-only

use std::path::Path;
use std::sync::Arc;

use qp_core::glob::matches_any;
use qp_core::protocol::{ClientFrame, RpcErrorPayload, ServerFrame, MAX_FRAME_BYTES};
use qp_core::QpError;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::broadcast::error::RecvError;

use crate::engine::DaemonEngine;

/// Checks for an already-running daemon via `pid_file`, cleans up any stale
/// socket/PID files, binds the Unix domain socket with `0o600` permissions,
/// and writes the current PID to `pid_file`.
pub fn bind_unix_socket(socket_path: &Path, pid_file: &Path) -> Result<UnixListener, QpError> {
    if pid_file.exists() {
        if let Ok(contents) = std::fs::read_to_string(pid_file) {
            if let Ok(pid) = contents.trim().parse::<i32>() {
                if pid > 0 && is_process_alive(pid) {
                    return Err(QpError::DaemonUnavailable(format!(
                        "daemon already running (pid {pid})"
                    )));
                }
            }
        }
        let _ = std::fs::remove_file(pid_file);
    }

    if socket_path.exists() {
        std::fs::remove_file(socket_path)?;
    }

    let listener = UnixListener::bind(socket_path)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(socket_path, std::fs::Permissions::from_mode(0o600))?;
    }

    std::fs::write(pid_file, format!("{}\n", std::process::id()))?;
    Ok(listener)
}

/// Removes `socket_path` and `pid_file` on daemon shutdown (ignoring `NotFound`).
pub fn cleanup_socket_files(socket_path: &Path, pid_file: &Path) {
    let _ = std::fs::remove_file(socket_path);
    let _ = std::fs::remove_file(pid_file);
}

#[cfg(unix)]
fn is_process_alive(pid: i32) -> bool {
    // SAFETY: `kill(pid, 0)` only checks process existence/permission without sending a signal.
    let rc = unsafe { libc::kill(pid, 0) };
    if rc == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(not(unix))]
fn is_process_alive(_pid: i32) -> bool {
    false
}

/// Runs the Unix socket accept loop until the engine signals shutdown.
pub async fn serve_unix_listener(listener: UnixListener, engine: Arc<DaemonEngine>) {
    let mut shutdown_rx = engine.subscribe_shutdown();
    loop {
        tokio::select! {
            _ = shutdown_rx.recv() => break,
            accept_res = listener.accept() => {
                match accept_res {
                    Ok((stream, _addr)) => {
                        let eng = Arc::clone(&engine);
                        tokio::spawn(async move {
                            handle_connection(stream, eng).await;
                        });
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "unix socket accept error");
                    }
                }
            }
        }
    }
}

async fn handle_connection(stream: UnixStream, engine: Arc<DaemonEngine>) {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);

    loop {
        let frame = match read_client_frame(&mut reader).await {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(err) => {
                let resp = ServerFrame::Response {
                    id: None,
                    ok: false,
                    result: None,
                    error: Some(RpcErrorPayload {
                        code: err.error_code().to_string(),
                        message: err.to_string(),
                    }),
                };
                let _ = write_server_frame(&mut write_half, &resp).await;
                break;
            }
        };

        match frame {
            ClientFrame::Ping { id } => {
                let pong = ServerFrame::Pong {
                    id,
                    version: env!("CARGO_PKG_VERSION").to_string(),
                };
                if write_server_frame(&mut write_half, &pong).await.is_err() {
                    break;
                }
            }
            ClientFrame::Rpc { id, method, params } => {
                let resp = match engine.handle_rpc(&method, params).await {
                    Ok(result) => ServerFrame::Response {
                        id,
                        ok: true,
                        result: Some(result),
                        error: None,
                    },
                    Err(err) => ServerFrame::Response {
                        id,
                        ok: false,
                        result: None,
                        error: Some(RpcErrorPayload {
                            code: err.error_code().to_string(),
                            message: err.to_string(),
                        }),
                    },
                };
                if write_server_frame(&mut write_half, &resp).await.is_err() {
                    break;
                }
            }
            ClientFrame::Emit {
                id,
                event_type,
                source,
                payload,
            } => {
                let resp = match engine.emit_event(event_type, source, payload) {
                    Ok(event) => match serde_json::to_value(&event) {
                        Ok(val) => ServerFrame::Response {
                            id,
                            ok: true,
                            result: Some(val),
                            error: None,
                        },
                        Err(err) => ServerFrame::Response {
                            id,
                            ok: false,
                            result: None,
                            error: Some(RpcErrorPayload {
                                code: "protocol".to_string(),
                                message: err.to_string(),
                            }),
                        },
                    },
                    Err(err) => ServerFrame::Response {
                        id,
                        ok: false,
                        result: None,
                        error: Some(RpcErrorPayload {
                            code: err.error_code().to_string(),
                            message: err.to_string(),
                        }),
                    },
                };
                if write_server_frame(&mut write_half, &resp).await.is_err() {
                    break;
                }
            }
            ClientFrame::Subscribe { id, patterns } => {
                // Subscribe before writing Subscribed ack so no events are missed in the gap.
                let mut bus_rx = engine.bus().subscribe();
                let mut shutdown_rx = engine.subscribe_shutdown();
                let ack = ServerFrame::Subscribed {
                    id,
                    patterns: patterns.clone(),
                };
                if write_server_frame(&mut write_half, &ack).await.is_err() {
                    break;
                }

                let mut eof_buf = [0u8; 16];
                loop {
                    tokio::select! {
                        _ = shutdown_rx.recv() => break,
                        read_res = reader.read(&mut eof_buf) => {
                            match read_res {
                                Ok(0) | Err(_) => break,
                                Ok(_) => {}
                            }
                        }
                        ev_res = bus_rx.recv() => {
                            match ev_res {
                                Ok(event) => {
                                    if matches_any(&patterns, &event.event_type) {
                                        let frame = ServerFrame::Event { event };
                                        if write_server_frame(&mut write_half, &frame).await.is_err() {
                                            break;
                                        }
                                    }
                                }
                                Err(RecvError::Lagged(skipped)) => {
                                    tracing::debug!(skipped = skipped, "subscriber lagged behind event bus");
                                }
                                Err(RecvError::Closed) => break,
                            }
                        }
                    }
                }
                break;
            }
        }
    }
}

async fn read_client_frame<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
) -> Result<Option<ClientFrame>, QpError> {
    loop {
        let mut buf = Vec::new();
        let n = reader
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
        if buf.last() == Some(&b'\n') {
            buf.pop();
        }
        if buf.last() == Some(&b'\r') {
            buf.pop();
        }
        if buf.is_empty() {
            continue;
        }
        let frame = serde_json::from_slice(&buf)
            .map_err(|e| QpError::Protocol(format!("invalid client frame: {e}")))?;
        return Ok(Some(frame));
    }
}

async fn write_server_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    frame: &ServerFrame,
) -> Result<(), QpError> {
    let encoded = serde_json::to_vec(frame)
        .map_err(|e| QpError::Protocol(format!("failed to serialize server frame: {e}")))?;
    if encoded.len() > MAX_FRAME_BYTES {
        return Err(QpError::Protocol(format!(
            "server frame exceeds max size of {MAX_FRAME_BYTES} bytes"
        )));
    }
    writer.write_all(&encoded).await?;
    writer.write_all(b"\n").await?;
    writer.flush().await?;
    Ok(())
}
