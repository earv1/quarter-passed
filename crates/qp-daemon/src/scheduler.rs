// SPDX-License-Identifier: GPL-3.0-only

use std::sync::Arc;
use std::time::Duration;

use chrono::{Local, Utc};
use qp_core::protocol::{events, EventEnvelope};
use qp_lua::TimerSpec;
use serde_json::json;
use tokio::task::JoinHandle;

use crate::engine::DaemonEngine;

const DAY_ROLLOVER_CHECK_INTERVAL: Duration = Duration::from_secs(30);

/// Spawns the `timer.tick` scheduler, dynamically re-arming its interval on config reload.
pub fn spawn_tick_scheduler(engine: Arc<DaemonEngine>) -> JoinHandle<()> {
    let mut reload_rx = engine.subscribe_reload();
    let mut shutdown_rx = engine.subscribe_shutdown();

    tokio::spawn(async move {
        let mut interval = engine.active_config().tick_interval;
        let mut last_entry_id: Option<String> = None;
        let mut tick_index: u64 = 0;

        loop {
            let sleep = tokio::time::sleep(interval);
            tokio::pin!(sleep);

            tokio::select! {
                _ = shutdown_rx.recv() => break,
                res = reload_rx.recv() => {
                    match res {
                        Ok(update) => {
                            interval = update.config.tick_interval;
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            interval = engine.active_config().tick_interval;
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
                () = &mut sleep => {
                    match engine.current_entry() {
                        Ok(Some(entry)) => {
                            if last_entry_id.as_deref() != Some(entry.id.as_str()) {
                                last_entry_id = Some(entry.id.clone());
                                tick_index = 0;
                            }
                            tick_index += 1;
                            let elapsed_secs = entry.duration_secs(Utc::now());
                            let elapsed_mins = elapsed_secs / 60;
                            let ev = EventEnvelope::new(
                                events::TIMER_TICK,
                                "daemon",
                                json!({
                                    "entry": entry,
                                    "elapsed_secs": elapsed_secs,
                                    "elapsed_mins": elapsed_mins,
                                    "tick_index": tick_index,
                                }),
                            );
                            engine.publish_and_dispatch(ev, 0);
                        }
                        Ok(None) => {
                            last_entry_id = None;
                            tick_index = 0;
                        }
                        Err(err) => {
                            tracing::warn!(error = %err, "tick scheduler failed to read current entry");
                        }
                    }
                }
            }
        }
    })
}

/// Spawns the local calendar day rollover monitor (checks every 30s).
pub fn spawn_day_rollover_scheduler(engine: Arc<DaemonEngine>) -> JoinHandle<()> {
    spawn_day_rollover_with_interval(engine, DAY_ROLLOVER_CHECK_INTERVAL)
}

pub fn spawn_day_rollover_with_interval(
    engine: Arc<DaemonEngine>,
    check_interval: Duration,
) -> JoinHandle<()> {
    let mut shutdown_rx = engine.subscribe_shutdown();
    tokio::spawn(async move {
        let mut previous_date = Local::now().format("%Y-%m-%d").to_string();
        loop {
            tokio::select! {
                _ = shutdown_rx.recv() => break,
                () = tokio::time::sleep(check_interval) => {
                    let current_date = Local::now().format("%Y-%m-%d").to_string();
                    if current_date != previous_date {
                        let ev = EventEnvelope::new(
                            events::DAY_CHANGED,
                            "daemon",
                            json!({
                                "previous_date": previous_date,
                                "current_date": current_date,
                            }),
                        );
                        engine.publish_and_dispatch(ev, 0);
                        previous_date = current_date;
                    }
                }
            }
        }
    })
}

/// Supervises custom Lua timers registered via `qp.timer.every` / `qp.timer.after`,
/// atomically aborting and respawning all timer tasks whenever `init.lua` reloads.
pub fn spawn_lua_timer_supervisor(
    engine: Arc<DaemonEngine>,
    initial_timers: Vec<TimerSpec>,
) -> JoinHandle<()> {
    let mut reload_rx = engine.subscribe_reload();
    let mut shutdown_rx = engine.subscribe_shutdown();

    tokio::spawn(async move {
        let mut handles = spawn_timer_tasks(&engine, &initial_timers);

        loop {
            tokio::select! {
                _ = shutdown_rx.recv() => {
                    abort_all(&mut handles);
                    break;
                }
                res = reload_rx.recv() => {
                    match res {
                        Ok(update) => {
                            abort_all(&mut handles);
                            handles = spawn_timer_tasks(&engine, &update.timers);
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            // Next reload update or shutdown will reconcile; nothing to drop.
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                            abort_all(&mut handles);
                            break;
                        }
                    }
                }
            }
        }
    })
}

fn spawn_timer_tasks(engine: &Arc<DaemonEngine>, specs: &[TimerSpec]) -> Vec<JoinHandle<()>> {
    specs
        .iter()
        .map(|spec| {
            let engine = Arc::clone(engine);
            let id = spec.id;
            let interval = spec.interval;
            let repeat = spec.repeat;
            tokio::spawn(async move {
                if repeat {
                    loop {
                        tokio::time::sleep(interval).await;
                        engine.run_lua_timer(id).await;
                    }
                } else {
                    tokio::time::sleep(interval).await;
                    engine.run_lua_timer(id).await;
                }
            })
        })
        .collect()
}

fn abort_all(handles: &mut Vec<JoinHandle<()>>) {
    for h in handles.drain(..) {
        h.abort();
    }
}
