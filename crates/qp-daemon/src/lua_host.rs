// SPDX-License-Identifier: GPL-3.0-only

use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{mpsc, Arc, Mutex, RwLock};
use std::thread;

use chrono::Utc;
use qp_core::paths::QpPaths;
use qp_core::protocol::EventEnvelope;
use qp_core::store::Store;
use qp_core::types::{
    ActiveSystemState, EntryFilter, LuaStatus, RoundingMode, SummaryGroupBy, SummaryReport,
    SystemSummary, TimeEntry,
};
use qp_core::QpError;
use qp_lua::{
    BeforeOutcome, LuaBridge, LuaCommand, LuaConfig, LuaRuntime, PhaseTransitionInput,
    ReloadOutcome, ResolvedPhase, SystemBehavior, SystemHookKind,
};
use tokio::sync::{mpsc as tokio_mpsc, oneshot};

/// A command emitted from Lua together with the recursion depth of the handler that produced it.
#[derive(Debug, Clone)]
pub struct QueuedLuaCommand {
    pub command: LuaCommand,
    pub depth: u8,
}

enum LuaReq {
    Reload {
        path: PathBuf,
        reply: oneshot::Sender<Result<ReloadOutcome, String>>,
    },
    RunBefore {
        hook: String,
        ctx: serde_json::Value,
        reply: oneshot::Sender<(BeforeOutcome, Vec<String>)>,
    },
    DispatchEvent {
        event: EventEnvelope,
        depth: u8,
        reply: oneshot::Sender<Vec<String>>,
    },
    RunTimer {
        id: u64,
        reply: oneshot::Sender<Option<String>>,
    },
    Status {
        reply: oneshot::Sender<LuaStatus>,
    },
    Config {
        reply: oneshot::Sender<LuaConfig>,
    },
    ListSystems {
        reply: oneshot::Sender<Vec<SystemSummary>>,
    },
    DefaultSystem {
        reply: oneshot::Sender<Option<String>>,
    },
    SystemBehavior {
        system_name: String,
        reply: oneshot::Sender<Option<SystemBehavior>>,
    },
    ResolveSystemPhase {
        system_name: String,
        prev: Option<PhaseTransitionInput>,
        reply: oneshot::Sender<Result<ResolvedPhase, String>>,
    },
    RunSystemHook {
        system_name: String,
        hook: SystemHookKind,
        ctx: serde_json::Value,
        reply: oneshot::Sender<Option<String>>,
    },
    Shutdown {
        reply: oneshot::Sender<()>,
    },
}

struct DaemonLuaBridge {
    db_path: PathBuf,
    tz_offset_secs: i32,
    ro_store: Mutex<Option<Store>>,
    cmd_tx: tokio_mpsc::UnboundedSender<QueuedLuaCommand>,
    current_depth: Arc<AtomicU8>,
    system_mirror: Arc<RwLock<Option<ActiveSystemState>>>,
}

impl DaemonLuaBridge {
    fn new(
        db_path: PathBuf,
        tz_offset_secs: i32,
        cmd_tx: tokio_mpsc::UnboundedSender<QueuedLuaCommand>,
        current_depth: Arc<AtomicU8>,
        system_mirror: Arc<RwLock<Option<ActiveSystemState>>>,
    ) -> Self {
        Self {
            db_path,
            tz_offset_secs,
            ro_store: Mutex::new(None),
            cmd_tx,
            current_depth,
            system_mirror,
        }
    }

    fn with_ro_store<T, F>(&self, f: F) -> Result<T, String>
    where
        F: FnOnce(&Store) -> Result<T, QpError>,
    {
        let mut guard = self
            .ro_store
            .lock()
            .map_err(|_| "read-only store mutex poisoned".to_string())?;
        if guard.is_none() {
            let store = Store::open_read_only(&self.db_path).map_err(|e| e.to_string())?;
            *guard = Some(store);
        }
        let store = guard.as_ref().expect("just initialized");
        match f(store) {
            Ok(v) => Ok(v),
            Err(e) => {
                // Re-open on next call in case the database handle became stale.
                *guard = None;
                Err(e.to_string())
            }
        }
    }
}

impl LuaBridge for DaemonLuaBridge {
    fn current(&self) -> Result<Option<TimeEntry>, String> {
        self.with_ro_store(|s| s.current_entry())
    }

    fn query(&self, filter: EntryFilter) -> Result<Vec<TimeEntry>, String> {
        self.with_ro_store(|s| s.query_entries(&filter))
    }

    fn summary(
        &self,
        filter: EntryFilter,
        group_by: SummaryGroupBy,
        rounding: Option<RoundingMode>,
    ) -> Result<SummaryReport, String> {
        self.with_ro_store(|s| {
            s.summarize(
                &filter,
                group_by,
                rounding.unwrap_or_default(),
                self.tz_offset_secs,
                Utc::now(),
            )
        })
    }

    fn enqueue_command(&self, cmd: LuaCommand) {
        let depth = self.current_depth.load(Ordering::SeqCst);
        let _ = self.cmd_tx.send(QueuedLuaCommand {
            command: cmd,
            depth,
        });
    }

    fn active_system(&self) -> Result<Option<ActiveSystemState>, String> {
        self.system_mirror
            .read()
            .map(|g| g.clone())
            .map_err(|_| "active system lock poisoned".to_string())
    }
}

/// Async-friendly handle communicating with the dedicated `"qp-lua-vm"` OS thread.
#[derive(Clone)]
pub struct LuaHostHandle {
    tx: mpsc::Sender<LuaReq>,
    thread: Arc<Mutex<Option<thread::JoinHandle<()>>>>,
}

impl LuaHostHandle {
    pub fn spawn(
        paths: QpPaths,
        tz_offset_secs: i32,
        system_mirror: Arc<RwLock<Option<ActiveSystemState>>>,
    ) -> Result<(Self, tokio_mpsc::UnboundedReceiver<QueuedLuaCommand>), QpError> {
        let (req_tx, req_rx) = mpsc::channel::<LuaReq>();
        let (cmd_tx, cmd_rx) = tokio_mpsc::unbounded_channel::<QueuedLuaCommand>();
        let current_depth = Arc::new(AtomicU8::new(0));
        let depth_for_thread = Arc::clone(&current_depth);

        let handle = thread::Builder::new()
            .name("qp-lua-vm".to_string())
            .spawn(move || {
                let bridge = Arc::new(DaemonLuaBridge::new(
                    paths.db_file.clone(),
                    tz_offset_secs,
                    cmd_tx,
                    depth_for_thread.clone(),
                    system_mirror,
                ));
                let mut runtime = LuaRuntime::empty(paths, bridge);

                while let Ok(req) = req_rx.recv() {
                    match req {
                        LuaReq::Reload { path, reply } => {
                            depth_for_thread.store(0, Ordering::SeqCst);
                            let res = runtime.reload_file(&path);
                            let _ = reply.send(res);
                        }
                        LuaReq::RunBefore { hook, ctx, reply } => {
                            depth_for_thread.store(0, Ordering::SeqCst);
                            let res = runtime.run_before(&hook, ctx);
                            let _ = reply.send(res);
                        }
                        LuaReq::DispatchEvent {
                            event,
                            depth,
                            reply,
                        } => {
                            depth_for_thread.store(depth, Ordering::SeqCst);
                            let errs = runtime.dispatch_event(&event);
                            depth_for_thread.store(0, Ordering::SeqCst);
                            let _ = reply.send(errs);
                        }
                        LuaReq::RunTimer { id, reply } => {
                            depth_for_thread.store(0, Ordering::SeqCst);
                            let err = runtime.run_timer(id);
                            let _ = reply.send(err);
                        }
                        LuaReq::Status { reply } => {
                            let _ = reply.send(runtime.status());
                        }
                        LuaReq::Config { reply } => {
                            let _ = reply.send(runtime.config());
                        }
                        LuaReq::ListSystems { reply } => {
                            let _ = reply.send(runtime.list_systems());
                        }
                        LuaReq::DefaultSystem { reply } => {
                            let _ = reply.send(runtime.default_system());
                        }
                        LuaReq::SystemBehavior { system_name, reply } => {
                            let _ = reply.send(runtime.system_behavior(&system_name));
                        }
                        LuaReq::ResolveSystemPhase {
                            system_name,
                            prev,
                            reply,
                        } => {
                            depth_for_thread.store(0, Ordering::SeqCst);
                            let res = runtime.resolve_system_phase(&system_name, prev.as_ref());
                            let _ = reply.send(res);
                        }
                        LuaReq::RunSystemHook {
                            system_name,
                            hook,
                            ctx,
                            reply,
                        } => {
                            depth_for_thread.store(0, Ordering::SeqCst);
                            let err = runtime.run_system_hook(&system_name, hook, &ctx);
                            let _ = reply.send(err);
                        }
                        LuaReq::Shutdown { reply } => {
                            let _ = reply.send(());
                            break;
                        }
                    }
                }
            })
            .map_err(|e| QpError::Lua(format!("failed to spawn qp-lua-vm thread: {e}")))?;

        Ok((
            Self {
                tx: req_tx,
                thread: Arc::new(Mutex::new(Some(handle))),
            },
            cmd_rx,
        ))
    }

    pub async fn reload(&self, path: PathBuf) -> Result<ReloadOutcome, String> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(LuaReq::Reload { path, reply })
            .map_err(|_| "lua host thread has stopped".to_string())?;
        rx.await
            .map_err(|_| "lua host dropped reload reply".to_string())?
    }

    pub async fn run_before(
        &self,
        hook: &str,
        ctx: serde_json::Value,
    ) -> (BeforeOutcome, Vec<String>) {
        let (reply, rx) = oneshot::channel();
        if self
            .tx
            .send(LuaReq::RunBefore {
                hook: hook.to_string(),
                ctx: ctx.clone(),
                reply,
            })
            .is_err()
        {
            return (
                BeforeOutcome::Proceed(ctx),
                vec!["lua host thread has stopped".to_string()],
            );
        }
        rx.await.unwrap_or_else(|_| {
            (
                BeforeOutcome::Proceed(ctx),
                vec!["lua host dropped before-hook reply".to_string()],
            )
        })
    }

    pub async fn dispatch_event(&self, event: EventEnvelope, depth: u8) -> Vec<String> {
        let (reply, rx) = oneshot::channel();
        if self
            .tx
            .send(LuaReq::DispatchEvent {
                event,
                depth,
                reply,
            })
            .is_err()
        {
            return Vec::new();
        }
        rx.await.unwrap_or_default()
    }

    pub async fn run_timer(&self, id: u64) -> Option<String> {
        let (reply, rx) = oneshot::channel();
        if self.tx.send(LuaReq::RunTimer { id, reply }).is_err() {
            return None;
        }
        rx.await.unwrap_or(None)
    }

    pub async fn status(&self) -> LuaStatus {
        let (reply, rx) = oneshot::channel();
        if self.tx.send(LuaReq::Status { reply }).is_err() {
            return LuaStatus {
                loaded: false,
                config_path: String::new(),
                last_reload_at: None,
                last_error: Some("lua host thread has stopped".to_string()),
                hook_count: 0,
                timer_count: 0,
            };
        }
        rx.await.unwrap_or_else(|_| LuaStatus {
            loaded: false,
            config_path: String::new(),
            last_reload_at: None,
            last_error: Some("lua host dropped status reply".to_string()),
            hook_count: 0,
            timer_count: 0,
        })
    }

    pub async fn config(&self) -> LuaConfig {
        let (reply, rx) = oneshot::channel();
        if self.tx.send(LuaReq::Config { reply }).is_err() {
            return LuaConfig::default();
        }
        rx.await.unwrap_or_default()
    }

    pub async fn list_systems(&self) -> Vec<SystemSummary> {
        let (reply, rx) = oneshot::channel();
        if self.tx.send(LuaReq::ListSystems { reply }).is_err() {
            return Vec::new();
        }
        rx.await.unwrap_or_default()
    }

    pub async fn default_system(&self) -> Option<String> {
        let (reply, rx) = oneshot::channel();
        if self.tx.send(LuaReq::DefaultSystem { reply }).is_err() {
            return None;
        }
        rx.await.unwrap_or(None)
    }

    pub async fn system_behavior(&self, system_name: &str) -> Option<SystemBehavior> {
        let (reply, rx) = oneshot::channel();
        if self
            .tx
            .send(LuaReq::SystemBehavior {
                system_name: system_name.to_string(),
                reply,
            })
            .is_err()
        {
            return None;
        }
        rx.await.unwrap_or(None)
    }

    pub async fn resolve_system_phase(
        &self,
        system_name: &str,
        prev: Option<PhaseTransitionInput>,
    ) -> Result<ResolvedPhase, String> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(LuaReq::ResolveSystemPhase {
                system_name: system_name.to_string(),
                prev,
                reply,
            })
            .map_err(|_| "lua host thread has stopped".to_string())?;
        rx.await
            .map_err(|_| "lua host dropped resolve_system_phase reply".to_string())?
    }

    pub async fn run_system_hook(
        &self,
        system_name: &str,
        hook: SystemHookKind,
        ctx: serde_json::Value,
    ) -> Option<String> {
        let (reply, rx) = oneshot::channel();
        if self
            .tx
            .send(LuaReq::RunSystemHook {
                system_name: system_name.to_string(),
                hook,
                ctx,
                reply,
            })
            .is_err()
        {
            return Some("lua host thread has stopped".to_string());
        }
        rx.await.unwrap_or(None)
    }

    pub async fn shutdown(&self) {
        let (reply, rx) = oneshot::channel();
        if self.tx.send(LuaReq::Shutdown { reply }).is_ok() {
            let _ = rx.await;
        }
        let handle = self.thread.lock().ok().and_then(|mut g| g.take());
        if let Some(h) = handle {
            let _ = tokio::task::spawn_blocking(move || {
                let _ = h.join();
            })
            .await;
        }
    }
}
