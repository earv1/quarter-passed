// SPDX-License-Identifier: GPL-3.0-only

use std::convert::Infallible;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::extract::{Query, Request, State};
use axum::http::{header, StatusCode};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_core::Stream;
use qp_core::glob::matches_any;
use qp_core::QpError;
use qp_lua::HttpConfig;
use serde::Deserialize;
use serde_json::json;
use tokio::net::TcpListener;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::engine::DaemonEngine;

const SSE_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);
const SSE_CHANNEL_CAPACITY: usize = 128;

#[derive(Clone)]
struct HttpState {
    engine: Arc<DaemonEngine>,
    token: Option<String>,
}

/// Validates that `cfg.bind` parses as a `SocketAddr` and is loopback unless `allow_remote` is true.
pub fn validate_http_bind(cfg: &HttpConfig) -> Result<SocketAddr, String> {
    let addr: SocketAddr = cfg
        .bind
        .parse()
        .map_err(|e| format!("invalid http.bind address '{}': {e}", cfg.bind))?;
    if !cfg.allow_remote && !addr.ip().is_loopback() {
        return Err(format!(
            "refusing non-loopback http.bind '{}' without http.allow_remote = true",
            cfg.bind
        ));
    }
    Ok(addr)
}

/// Constant-time byte slice equality check for bearer token comparison.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

async fn bearer_auth_middleware(
    State(state): State<HttpState>,
    req: Request,
    next: Next,
) -> Response {
    if let Some(expected) = state.token.as_deref() {
        let provided = req
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.strip_prefix("Bearer "));

        let authorized = matches!(
            provided,
            Some(tok) if constant_time_eq(tok.as_bytes(), expected.as_bytes())
        );

        if !authorized {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({
                    "ok": false,
                    "error": {
                        "code": "unauthorized",
                        "message": "missing or invalid bearer token",
                    }
                })),
            )
                .into_response();
        }
    }

    next.run(req).await
}

async fn health_handler() -> impl IntoResponse {
    Json(json!({
        "ok": true,
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

#[derive(Debug, Default, Deserialize)]
struct EventsQuery {
    #[serde(default)]
    patterns: Option<String>,
}

struct ChannelStream {
    rx: mpsc::Receiver<Result<Event, Infallible>>,
}

impl Stream for ChannelStream {
    type Item = Result<Event, Infallible>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.rx.poll_recv(cx)
    }
}

async fn sse_events_handler(
    State(state): State<HttpState>,
    Query(query): Query<EventsQuery>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let patterns: Vec<String> = query
        .patterns
        .as_deref()
        .map(|raw| {
            raw.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    // Subscribe before returning the SSE response so events emitted immediately
    // after headers arrive are never missed.
    let mut bus_rx = state.engine.bus().subscribe();
    let mut shutdown_rx = state.engine.subscribe_shutdown();
    let (tx, rx) = mpsc::channel::<Result<Event, Infallible>>(SSE_CHANNEL_CAPACITY);

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = shutdown_rx.recv() => break,
                _ = tx.closed() => break,
                ev_res = bus_rx.recv() => {
                    match ev_res {
                        Ok(ev) => {
                            if !matches_any(&patterns, &ev.event_type) {
                                continue;
                            }
                            let sse_event = match Event::default()
                                .event(ev.event_type.clone())
                                .id(ev.id.clone())
                                .json_data(&ev)
                            {
                                Ok(event) => event,
                                Err(err) => {
                                    tracing::warn!(error = %err, "failed to serialize SSE event");
                                    continue;
                                }
                            };
                            if tx.send(Ok(sse_event)).await.is_err() {
                                break;
                            }
                        }
                        Err(RecvError::Lagged(skipped)) => {
                            tracing::debug!(skipped = skipped, "SSE subscriber lagged behind event bus");
                        }
                        Err(RecvError::Closed) => break,
                    }
                }
            }
        }
    });

    Sse::new(ChannelStream { rx }).keep_alive(
        KeepAlive::new()
            .interval(SSE_KEEPALIVE_INTERVAL)
            .text("keep-alive"),
    )
}

#[derive(Debug, Deserialize)]
struct PostEventBody {
    #[serde(rename = "type")]
    event_type: String,
    #[serde(default)]
    payload: serde_json::Value,
    #[serde(default)]
    source: Option<String>,
}

async fn post_event_handler(
    State(state): State<HttpState>,
    Json(body): Json<PostEventBody>,
) -> Response {
    let trimmed = body.event_type.trim();
    if !trimmed.starts_with("ext.") {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "error": {
                    "code": "invalid_input",
                    "message": "HTTP event type must start with 'ext.'",
                }
            })),
        )
            .into_response();
    }

    let source = body.source.unwrap_or_else(|| "http".to_string());
    match state
        .engine
        .emit_event(trimmed.to_string(), Some(source), body.payload)
    {
        Ok(event) => (StatusCode::OK, Json(json!({ "ok": true, "event": event }))).into_response(),
        Err(err) => qp_error_response(err),
    }
}

#[derive(Debug, Deserialize)]
struct RpcBody {
    method: String,
    #[serde(default)]
    params: serde_json::Value,
}

async fn post_rpc_handler(State(state): State<HttpState>, Json(body): Json<RpcBody>) -> Response {
    match state.engine.handle_rpc(&body.method, body.params).await {
        Ok(result) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "result": result })),
        )
            .into_response(),
        Err(err) => qp_error_response(err),
    }
}

fn qp_error_response(err: QpError) -> Response {
    let status = match &err {
        QpError::NotFound(_) => StatusCode::NOT_FOUND,
        QpError::AlreadyRunning { .. } | QpError::NotRunning | QpError::RejectedByHook { .. } => {
            StatusCode::CONFLICT
        }
        QpError::InvalidInput(_) | QpError::Protocol(_) | QpError::Lua(_) => {
            StatusCode::BAD_REQUEST
        }
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };

    (
        status,
        Json(json!({
            "ok": false,
            "error": {
                "code": err.error_code(),
                "message": err.to_string(),
            }
        })),
    )
        .into_response()
}

/// Builds the `axum` router for the opt-in HTTP/SSE bridge.
pub fn build_router(engine: Arc<DaemonEngine>, token: Option<String>) -> Router {
    let state = HttpState { engine, token };

    let protected = Router::new()
        .route("/events", get(sse_events_handler).post(post_event_handler))
        .route("/rpc", post(post_rpc_handler))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            bearer_auth_middleware,
        ))
        .with_state(state);

    Router::new()
        .route("/health", get(health_handler))
        .merge(protected)
}

struct RunningHttpServer {
    stop_tx: Option<oneshot::Sender<()>>,
    task: JoinHandle<()>,
}

impl RunningHttpServer {
    async fn stop(mut self) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
        let _ = tokio::time::timeout(Duration::from_secs(2), &mut self.task).await;
        self.task.abort();
    }
}

async fn try_start_http(engine: &Arc<DaemonEngine>, cfg: &HttpConfig) -> Option<RunningHttpServer> {
    if !cfg.enabled {
        engine.set_http_bind(None);
        return None;
    }

    let addr = match validate_http_bind(cfg) {
        Ok(addr) => addr,
        Err(msg) => {
            tracing::error!(error = %msg, "HTTP bridge refused bind");
            engine.set_http_bind(None);
            engine.publish_lua_error("http", msg, 0);
            return None;
        }
    };

    let listener = match TcpListener::bind(addr).await {
        Ok(listener) => listener,
        Err(err) => {
            let msg = format!("failed to bind HTTP bridge on {addr}: {err}");
            tracing::error!(error = %msg, "HTTP bridge bind failed");
            engine.set_http_bind(None);
            engine.publish_lua_error("http", msg, 0);
            return None;
        }
    };

    let bound_addr = listener.local_addr().unwrap_or(addr);
    engine.set_http_bind(Some(bound_addr.to_string()));
    tracing::info!(addr = %bound_addr, "HTTP/SSE bridge listening");

    let router = build_router(Arc::clone(engine), cfg.token.clone());
    let (stop_tx, stop_rx) = oneshot::channel::<()>();

    let task = tokio::spawn(async move {
        let server = axum::serve(listener, router).with_graceful_shutdown(async move {
            let _ = stop_rx.await;
        });
        if let Err(err) = server.await {
            tracing::warn!(error = %err, "HTTP bridge exited with error");
        }
    });

    Some(RunningHttpServer {
        stop_tx: Some(stop_tx),
        task,
    })
}

/// Supervises the opt-in localhost HTTP/SSE bridge, starting, stopping, or rebinding
/// whenever `init.lua` reloads with a changed `HttpConfig`.
pub fn spawn_http_supervisor(engine: Arc<DaemonEngine>) -> JoinHandle<()> {
    let mut reload_rx = engine.subscribe_reload();
    let mut shutdown_rx = engine.subscribe_shutdown();

    tokio::spawn(async move {
        let mut current_cfg = engine.active_config().http;
        let mut running = try_start_http(&engine, &current_cfg).await;

        loop {
            tokio::select! {
                _ = shutdown_rx.recv() => {
                    if let Some(srv) = running.take() {
                        srv.stop().await;
                    }
                    engine.set_http_bind(None);
                    break;
                }
                res = reload_rx.recv() => {
                    let next_cfg = match res {
                        Ok(update) => update.config.http,
                        Err(RecvError::Lagged(_)) => engine.active_config().http,
                        Err(RecvError::Closed) => {
                            if let Some(srv) = running.take() {
                                srv.stop().await;
                            }
                            engine.set_http_bind(None);
                            break;
                        }
                    };

                    if next_cfg != current_cfg {
                        if let Some(srv) = running.take() {
                            srv.stop().await;
                        }
                        engine.set_http_bind(None);
                        current_cfg = next_cfg;
                        running = try_start_http(&engine, &current_cfg).await;
                    }
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_http_bind_enforces_loopback_unless_allow_remote() {
        let loopback = HttpConfig {
            enabled: true,
            bind: "127.0.0.1:4715".to_string(),
            token: None,
            allow_remote: false,
        };
        assert!(validate_http_bind(&loopback).is_ok());

        let ipv6_loopback = HttpConfig {
            enabled: true,
            bind: "[::1]:4715".to_string(),
            token: None,
            allow_remote: false,
        };
        assert!(validate_http_bind(&ipv6_loopback).is_ok());

        let non_loopback = HttpConfig {
            enabled: true,
            bind: "0.0.0.0:4715".to_string(),
            token: None,
            allow_remote: false,
        };
        assert!(validate_http_bind(&non_loopback).is_err());

        let remote_allowed = HttpConfig {
            enabled: true,
            bind: "0.0.0.0:4715".to_string(),
            token: Some("secret".to_string()),
            allow_remote: true,
        };
        assert!(validate_http_bind(&remote_allowed).is_ok());
    }

    #[test]
    fn constant_time_eq_compares_correctly() {
        assert!(constant_time_eq(b"secret", b"secret"));
        assert!(!constant_time_eq(b"secret", b"secreT"));
        assert!(!constant_time_eq(b"secret", b"secret2"));
        assert!(!constant_time_eq(b"", b"a"));
        assert!(constant_time_eq(b"", b""));
    }
}
