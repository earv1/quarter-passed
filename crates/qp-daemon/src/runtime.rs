// SPDX-License-Identifier: GPL-3.0-only

use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use qp_core::paths::QpPaths;
use qp_core::protocol::{events, EventEnvelope};
use qp_core::store::Store;
use qp_core::QpError;
use qp_lua::LuaConfig;
use serde_json::json;
use tokio::sync::oneshot;

use crate::actions::{ActionExecutor, RealActionExecutor};
use crate::bus::EventBus;
use crate::engine::DaemonEngine;
use crate::http::spawn_http_supervisor;
use crate::idle::{
    default_idle_detector, spawn_idle_monitor, IdleDetector, DEFAULT_IDLE_POLL_INTERVAL,
};
use crate::lua_host::LuaHostHandle;
use crate::scheduler::{
    spawn_day_rollover_scheduler, spawn_lua_timer_supervisor, spawn_tick_scheduler,
};
use crate::server::{bind_unix_socket, cleanup_socket_files, serve_unix_listener};

/// Configuration options for launching `qp daemon`.
#[derive(Debug, Clone)]
pub struct DaemonOptions {
    pub paths: QpPaths,
    pub foreground: bool,
}

/// Runs the Quarter Passed daemon until a shutdown signal or `shutdown` RPC is received.
pub async fn run_daemon(opts: DaemonOptions) -> Result<(), QpError> {
    run_daemon_with_executor(opts, Arc::new(RealActionExecutor::new()), true, None).await
}

/// Runs the daemon with an injectable `ActionExecutor`, optional OS signal handlers,
/// and an optional readiness channel (used by integration tests).
pub async fn run_daemon_with_executor(
    opts: DaemonOptions,
    actions: Arc<dyn ActionExecutor>,
    install_signals: bool,
    ready_tx: Option<oneshot::Sender<Arc<DaemonEngine>>>,
) -> Result<(), QpError> {
    run_daemon_with_integrations(
        opts,
        actions,
        default_idle_detector(),
        DEFAULT_IDLE_POLL_INTERVAL,
        install_signals,
        ready_tx,
    )
    .await
}

/// Runs the daemon with injectable action executor and idle detector (used by integration tests).
pub async fn run_daemon_with_integrations(
    opts: DaemonOptions,
    actions: Arc<dyn ActionExecutor>,
    idle_detector: Arc<dyn IdleDetector>,
    idle_poll_interval: Duration,
    install_signals: bool,
    ready_tx: Option<oneshot::Sender<Arc<DaemonEngine>>>,
) -> Result<(), QpError> {
    opts.paths.ensure_dirs()?;

    let store = Arc::new(Mutex::new(Store::open(&opts.paths.db_file)?));
    let bus = Arc::new(EventBus::new());
    let tz_offset_secs = chrono::Local::now().offset().local_minus_utc();

    // Bind the Unix socket before spawning background tasks so an already-running daemon
    // fails fast without disturbing existing state.
    let listener = bind_unix_socket(&opts.paths.socket_file, &opts.paths.pid_file)?;

    let system_mirror = Arc::new(RwLock::new(None));
    let (lua_host, cmd_rx) = match LuaHostHandle::spawn(
        opts.paths.clone(),
        tz_offset_secs,
        Arc::clone(&system_mirror),
    ) {
        Ok(pair) => pair,
        Err(err) => {
            cleanup_socket_files(&opts.paths.socket_file, &opts.paths.pid_file);
            return Err(err);
        }
    };

    let mut initial_config = LuaConfig::default();
    let mut initial_timers = Vec::new();
    let mut initial_lua_error: Option<String> = None;

    if opts.paths.config_file.exists() {
        match lua_host.reload(opts.paths.config_file.clone()).await {
            Ok(outcome) => {
                initial_config = outcome.config;
                initial_timers = outcome.timers;
            }
            Err(err) => {
                tracing::error!(
                    path = %opts.paths.config_file.display(),
                    error = %err,
                    "failed to load initial init.lua; continuing with defaults"
                );
                initial_lua_error = Some(err);
            }
        }
    }

    let initial_systems = lua_host.list_systems().await;
    let initial_default_system = lua_host.default_system().await;

    let engine = Arc::new(DaemonEngine::new(
        store,
        bus,
        lua_host.clone(),
        actions,
        opts.paths.clone(),
        initial_config,
        tz_offset_secs,
        system_mirror,
        initial_systems,
        initial_default_system,
    ));

    let mut shutdown_rx = engine.subscribe_shutdown();

    let cmd_task = engine.spawn_command_consumer(cmd_rx);
    let tick_task = spawn_tick_scheduler(Arc::clone(&engine));
    let day_task = spawn_day_rollover_scheduler(Arc::clone(&engine));
    let timer_task = spawn_lua_timer_supervisor(Arc::clone(&engine), initial_timers);
    let idle_task = spawn_idle_monitor(Arc::clone(&engine), idle_detector, idle_poll_interval);
    let http_task = spawn_http_supervisor(Arc::clone(&engine));

    let server_engine = Arc::clone(&engine);
    let server_task = tokio::spawn(async move {
        serve_unix_listener(listener, server_engine).await;
    });

    let signal_task = if install_signals {
        Some(spawn_signal_handler(Arc::clone(&engine)))
    } else {
        None
    };

    engine.publish_and_dispatch(
        EventEnvelope::new(
            events::DAEMON_STARTED,
            "daemon",
            json!({
                "pid": std::process::id(),
                "version": env!("CARGO_PKG_VERSION"),
                "socket_path": opts.paths.socket_file.to_string_lossy(),
            }),
        ),
        0,
    );

    if let Some(err) = initial_lua_error {
        engine.publish_lua_error("startup", err, 0);
    }

    if let Some(tx) = ready_tx {
        let _ = tx.send(Arc::clone(&engine));
    }

    let _ = shutdown_rx.recv().await;

    engine.bus().publish(EventEnvelope::new(
        events::DAEMON_STOPPING,
        "daemon",
        json!({ "pid": std::process::id() }),
    ));

    engine.shutdown_system().await;

    if let Some(sig) = signal_task {
        sig.abort();
    }
    tick_task.abort();
    day_task.abort();
    timer_task.abort();
    idle_task.abort();
    cmd_task.abort();
    let _ = server_task.await;
    let _ = http_task.await;

    lua_host.shutdown().await;
    cleanup_socket_files(&opts.paths.socket_file, &opts.paths.pid_file);

    Ok(())
}

#[cfg(unix)]
fn spawn_signal_handler(engine: Arc<DaemonEngine>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        use tokio::signal::unix::{signal, SignalKind};

        let mut sighup = match signal(SignalKind::hangup()) {
            Ok(s) => Some(s),
            Err(err) => {
                tracing::warn!(error = %err, "failed to install SIGHUP handler");
                None
            }
        };
        let mut sigterm = match signal(SignalKind::terminate()) {
            Ok(s) => Some(s),
            Err(err) => {
                tracing::warn!(error = %err, "failed to install SIGTERM handler");
                None
            }
        };

        let mut shutdown_rx = engine.subscribe_shutdown();

        loop {
            tokio::select! {
                _ = shutdown_rx.recv() => break,
                _ = tokio::signal::ctrl_c() => {
                    tracing::info!("received SIGINT; shutting down");
                    engine.request_shutdown();
                    break;
                }
                _ = async {
                    match sigterm.as_mut() {
                        Some(s) => { s.recv().await; }
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    tracing::info!("received SIGTERM; shutting down");
                    engine.request_shutdown();
                    break;
                }
                _ = async {
                    match sighup.as_mut() {
                        Some(s) => { s.recv().await; }
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    tracing::info!("received SIGHUP; reloading init.lua");
                    let _ = engine.reload_config().await;
                }
            }
        }
    })
}

#[cfg(not(unix))]
fn spawn_signal_handler(engine: Arc<DaemonEngine>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut shutdown_rx = engine.subscribe_shutdown();
        tokio::select! {
            _ = shutdown_rx.recv() => {}
            _ = tokio::signal::ctrl_c() => {
                engine.request_shutdown();
            }
        }
    })
}
