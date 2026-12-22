// SPDX-License-Identifier: GPL-3.0-only

use std::sync::{Arc, RwLock};
use std::time::Duration;

use chrono::{DateTime, Utc};
use qp_core::protocol::{events, EventEnvelope};
use qp_core::types::{
    ActiveSystemState, NewEntry, SystemPhaseKind, SystemStartParams, SystemSummary,
};
use qp_core::QpError;
use qp_lua::{PhaseTransitionInput, SystemBehavior, SystemHookKind};
use serde_json::json;
use tokio::sync::Mutex as TokioMutex;
use tokio::task::JoinHandle;

use crate::engine::DaemonEngine;

#[derive(Default)]
struct SystemRuntimeState {
    active: Option<ActiveSystemState>,
    behavior: Option<SystemBehavior>,
    last_work_entry: Option<NewEntry>,
    paused_at: Option<DateTime<Utc>>,
    paused_remaining_duration: Option<Duration>,
    warn_handle: Option<JoinHandle<()>>,
    end_handle: Option<JoinHandle<()>>,
    generation: u64,
}

impl SystemRuntimeState {
    fn cancel_timers(&mut self) {
        if let Some(h) = self.warn_handle.take() {
            h.abort();
        }
        if let Some(h) = self.end_handle.take() {
            h.abort();
        }
    }

    fn bump_generation(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.generation
    }
}

/// Manages active time system state, phase timers, and entry synchronization.
pub struct SystemController {
    state: TokioMutex<SystemRuntimeState>,
    mirror: Arc<RwLock<Option<ActiveSystemState>>>,
    available_systems: RwLock<Vec<SystemSummary>>,
    default_system: RwLock<Option<String>>,
}

impl SystemController {
    pub fn new(
        mirror: Arc<RwLock<Option<ActiveSystemState>>>,
        initial_systems: Vec<SystemSummary>,
        initial_default: Option<String>,
    ) -> Self {
        Self {
            state: TokioMutex::new(SystemRuntimeState::default()),
            mirror,
            available_systems: RwLock::new(initial_systems),
            default_system: RwLock::new(initial_default),
        }
    }

    pub fn active_snapshot(&self) -> Option<ActiveSystemState> {
        self.mirror.read().ok().and_then(|g| g.clone())
    }

    pub fn available_systems(&self) -> Vec<SystemSummary> {
        self.available_systems
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn default_system(&self) -> Option<String> {
        self.default_system.read().ok().and_then(|g| g.clone())
    }

    fn set_mirror(&self, active: Option<ActiveSystemState>) {
        if let Ok(mut guard) = self.mirror.write() {
            *guard = active;
        }
    }

    fn set_catalog(&self, systems: Vec<SystemSummary>, default_system: Option<String>) {
        if let Ok(mut guard) = self.available_systems.write() {
            *guard = systems;
        }
        if let Ok(mut guard) = self.default_system.write() {
            *guard = default_system;
        }
    }
}

impl DaemonEngine {
    pub fn system_list(&self) -> Vec<SystemSummary> {
        self.system.available_systems()
    }

    pub fn system_status(&self) -> Option<ActiveSystemState> {
        self.system.active_snapshot()
    }

    pub async fn system_start(
        self: &Arc<Self>,
        params: SystemStartParams,
        source: &str,
        depth: u8,
    ) -> Result<ActiveSystemState, QpError> {
        let system_name = params
            .system
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| self.system.default_system())
            .ok_or_else(|| {
                QpError::InvalidInput(
                    "no time system specified and no default system configured".to_string(),
                )
            })?;

        let behavior = self
            .lua_host
            .system_behavior(&system_name)
            .await
            .ok_or_else(|| QpError::NotFound(format!("unknown time system '{system_name}'")))?;

        let initial_phase = self
            .lua_host
            .resolve_system_phase(&system_name, None)
            .await
            .map_err(QpError::Lua)?;

        // Cancel any previously running system before starting the new one.
        let replaced_prev = {
            let mut st = self.system.state.lock().await;
            st.cancel_timers();
            st.bump_generation();
            st.behavior = None;
            st.paused_at = None;
            st.paused_remaining_duration = None;
            let prev = st.active.take();
            self.system.set_mirror(None);
            prev
        };

        if let Some(prev) = replaced_prev {
            self.publish_and_dispatch(
                EventEnvelope::new(
                    events::SYSTEM_STOPPED,
                    source,
                    json!({ "state": prev, "reason": "replaced" }),
                ),
                depth,
            );
        }

        let current_entry = self.current_entry()?;
        let explicit_project = params
            .project
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let last_work_entry = if let Some(project) = explicit_project {
            Some(NewEntry {
                project,
                tags: params.tags,
                note: params.note,
                started_at: None,
                meta: serde_json::Map::new(),
            })
        } else {
            current_entry.as_ref().map(|cur| NewEntry {
                project: cur.project.clone(),
                tags: cur.tags.clone(),
                note: cur.note.clone(),
                started_at: None,
                meta: cur.meta.clone(),
            })
        };

        // Synchronize tracked TimeEntry with the initial phase.
        match initial_phase.kind {
            SystemPhaseKind::Work => {
                if let Some(ref entry) = last_work_entry {
                    let already_same_project = current_entry
                        .as_ref()
                        .map(|c| c.project.as_str() == entry.project.as_str())
                        .unwrap_or(false);
                    if !already_same_project {
                        self.start_entry_inner(entry.clone(), true, source, depth)
                            .await?;
                    }
                }
            }
            SystemPhaseKind::Break => {
                if behavior.auto_stop_entry_on_break && current_entry.is_some() {
                    if let Err(err) = self
                        .stop_entry_inner(
                            None,
                            None,
                            Some("system_break".to_string()),
                            source,
                            depth,
                        )
                        .await
                    {
                        if !matches!(err, QpError::NotRunning) {
                            tracing::warn!(error = %err, "failed to auto-stop entry on initial break");
                        }
                    }
                }
            }
        }

        let started_at = Utc::now();
        let ends_at = initial_phase
            .duration
            .and_then(|d| chrono::Duration::from_std(d).ok().map(|cd| started_at + cd));
        let active = ActiveSystemState {
            system: system_name.clone(),
            phase: initial_phase.name,
            kind: initial_phase.kind,
            round: initial_phase.round,
            started_at,
            ends_at,
            paused: false,
            paused_remaining_secs: None,
            next_phase: initial_phase.next_phase,
            awaiting_advance: false,
            project: last_work_entry.as_ref().map(|e| e.project.clone()),
        };

        {
            let mut st = self.system.state.lock().await;
            st.cancel_timers();
            let gen = st.bump_generation();
            st.active = Some(active.clone());
            st.behavior = Some(behavior.clone());
            st.last_work_entry = last_work_entry;
            st.paused_at = None;
            st.paused_remaining_duration = None;
            self.system.set_mirror(Some(active.clone()));
            self.arm_phase_timers(&mut st, gen, initial_phase.duration, behavior.warn_before);
        }

        self.publish_and_dispatch(
            EventEnvelope::new(events::SYSTEM_STARTED, source, json!({ "state": active })),
            depth,
        );
        let phase_payload = json!({
            "state": active,
            "previous_phase": serde_json::Value::Null,
            "skipped": false,
        });
        self.publish_and_dispatch(
            EventEnvelope::new(events::SYSTEM_PHASE_CHANGED, source, phase_payload.clone()),
            depth,
        );
        self.run_system_hook_and_report(
            &system_name,
            SystemHookKind::PhaseStart,
            phase_payload,
            depth,
        )
        .await;

        Ok(active)
    }

    pub async fn system_skip(
        self: &Arc<Self>,
        source: &str,
        depth: u8,
    ) -> Result<ActiveSystemState, QpError> {
        let (prev, behavior, paused_at) = {
            let st = self.system.state.lock().await;
            let active = st.active.clone().ok_or(QpError::NotRunning)?;
            let behavior = st.behavior.clone().unwrap_or_default();
            (active, behavior, st.paused_at)
        };

        let now = Utc::now();
        let elapsed_secs = if prev.paused {
            paused_at
                .map(|p| (p - prev.started_at).num_seconds().max(0))
                .unwrap_or_else(|| prev.elapsed_secs(now))
        } else {
            prev.elapsed_secs(now)
        };
        let worked_secs = if prev.kind == SystemPhaseKind::Work {
            elapsed_secs
        } else {
            0
        };

        self.advance_phase_inner(
            prev,
            behavior,
            elapsed_secs,
            worked_secs,
            true,
            source,
            depth,
        )
        .await
    }

    pub async fn system_pause(
        self: &Arc<Self>,
        source: &str,
        depth: u8,
    ) -> Result<ActiveSystemState, QpError> {
        let (updated, changed) = {
            let mut st = self.system.state.lock().await;
            let Some(mut active) = st.active.clone() else {
                return Err(QpError::NotRunning);
            };
            if active.paused {
                return Ok(active);
            }
            st.cancel_timers();
            st.bump_generation();

            let now = Utc::now();
            let remaining_dur = active
                .ends_at
                .map(|ends_at| (ends_at - now).to_std().unwrap_or(Duration::ZERO));
            let remaining_secs = active
                .ends_at
                .map(|ends_at| (ends_at - now).num_seconds().max(0));

            active.paused = true;
            active.ends_at = None;
            active.paused_remaining_secs = remaining_secs;

            st.active = Some(active.clone());
            st.paused_at = Some(now);
            st.paused_remaining_duration = remaining_dur;
            self.system.set_mirror(Some(active.clone()));
            (active, true)
        };

        if changed {
            self.publish_and_dispatch(
                EventEnvelope::new(events::SYSTEM_PAUSED, source, json!({ "state": updated })),
                depth,
            );
        }
        Ok(updated)
    }

    pub async fn system_resume(
        self: &Arc<Self>,
        source: &str,
        depth: u8,
    ) -> Result<ActiveSystemState, QpError> {
        let (updated, changed) = {
            let mut st = self.system.state.lock().await;
            let Some(mut active) = st.active.clone() else {
                return Err(QpError::NotRunning);
            };
            if !active.paused {
                return Ok(active);
            }
            let gen = st.bump_generation();
            let behavior = st.behavior.clone().unwrap_or_default();
            let rem_dur = st.paused_remaining_duration.take().or_else(|| {
                active
                    .paused_remaining_secs
                    .map(|s| Duration::from_secs(s.max(0) as u64))
            });

            let now = Utc::now();
            active.paused = false;
            active.paused_remaining_secs = None;
            active.ends_at =
                rem_dur.and_then(|d| chrono::Duration::from_std(d).ok().map(|cd| now + cd));

            st.active = Some(active.clone());
            st.paused_at = None;
            self.system.set_mirror(Some(active.clone()));
            self.arm_phase_timers(&mut st, gen, rem_dur, behavior.warn_before);
            (active, true)
        };

        if changed {
            self.publish_and_dispatch(
                EventEnvelope::new(events::SYSTEM_RESUMED, source, json!({ "state": updated })),
                depth,
            );
        }
        Ok(updated)
    }

    pub async fn system_stop(
        self: &Arc<Self>,
        reason: Option<&str>,
        source: &str,
        depth: u8,
    ) -> Result<Option<ActiveSystemState>, QpError> {
        let prev = {
            let mut st = self.system.state.lock().await;
            st.cancel_timers();
            st.bump_generation();
            st.behavior = None;
            st.last_work_entry = None;
            st.paused_at = None;
            st.paused_remaining_duration = None;
            let prev = st.active.take();
            self.system.set_mirror(None);
            prev
        };

        if let Some(ref prev_state) = prev {
            self.publish_and_dispatch(
                EventEnvelope::new(
                    events::SYSTEM_STOPPED,
                    source,
                    json!({
                        "state": prev_state,
                        "reason": reason.unwrap_or("manual"),
                    }),
                ),
                depth,
            );
        }
        Ok(prev)
    }

    pub async fn on_systems_reloaded(
        self: &Arc<Self>,
        systems: Vec<SystemSummary>,
        default_system: Option<String>,
    ) {
        self.system.set_catalog(systems.clone(), default_system);

        let active_name = self.system.active_snapshot().map(|a| a.system);
        if let Some(name) = active_name {
            if systems.iter().any(|s| s.name == name) {
                if let Some(new_behavior) = self.lua_host.system_behavior(&name).await {
                    let mut st = self.system.state.lock().await;
                    if st.active.as_ref().map(|a| a.system.as_str()) == Some(name.as_str()) {
                        st.behavior = Some(new_behavior);
                    }
                }
            } else {
                let _ = self.system_stop(Some("config_reloaded"), "daemon", 0).await;
            }
        }
    }

    pub async fn shutdown_system(&self) {
        let mut st = self.system.state.lock().await;
        st.cancel_timers();
        st.bump_generation();
    }

    #[allow(clippy::too_many_arguments)]
    async fn advance_phase_inner(
        self: &Arc<Self>,
        prev: ActiveSystemState,
        behavior: SystemBehavior,
        elapsed_secs: i64,
        worked_secs: i64,
        skipped: bool,
        source: &str,
        depth: u8,
    ) -> Result<ActiveSystemState, QpError> {
        let input = PhaseTransitionInput {
            phase: prev.phase.clone(),
            kind: prev.kind,
            round: prev.round,
            worked_secs,
            elapsed_secs,
        };
        let next_phase = self
            .lua_host
            .resolve_system_phase(&prev.system, Some(input))
            .await
            .map_err(QpError::Lua)?;

        // Synchronize tracked TimeEntry across work/break transition.
        match next_phase.kind {
            SystemPhaseKind::Break => {
                if behavior.auto_stop_entry_on_break {
                    if let Ok(Some(cur)) = self.current_entry() {
                        {
                            let mut st = self.system.state.lock().await;
                            st.last_work_entry = Some(NewEntry {
                                project: cur.project.clone(),
                                tags: cur.tags.clone(),
                                note: cur.note.clone(),
                                started_at: None,
                                meta: cur.meta.clone(),
                            });
                        }
                        if let Err(err) = self
                            .stop_entry_inner(
                                None,
                                None,
                                Some("system_break".to_string()),
                                source,
                                depth,
                            )
                            .await
                        {
                            if !matches!(err, QpError::NotRunning) {
                                tracing::warn!(error = %err, "failed to auto-stop entry on break");
                            }
                        }
                    }
                }
            }
            SystemPhaseKind::Work => {
                if behavior.auto_resume_entry_on_work {
                    let resume_entry = {
                        let st = self.system.state.lock().await;
                        st.last_work_entry.clone()
                    };
                    if let Some(entry) = resume_entry {
                        if self.current_entry().ok().flatten().is_none() {
                            if let Err(err) =
                                self.start_entry_inner(entry, true, source, depth).await
                            {
                                tracing::warn!(error = %err, "failed to auto-resume entry on work");
                            }
                        }
                    }
                }
            }
        }

        let started_at = Utc::now();
        let ends_at = next_phase
            .duration
            .and_then(|d| chrono::Duration::from_std(d).ok().map(|cd| started_at + cd));

        let active = {
            let mut st = self.system.state.lock().await;
            let project = st
                .last_work_entry
                .as_ref()
                .map(|e| e.project.clone())
                .or(prev.project.clone());
            let new_state = ActiveSystemState {
                system: prev.system.clone(),
                phase: next_phase.name,
                kind: next_phase.kind,
                round: next_phase.round,
                started_at,
                ends_at,
                paused: false,
                paused_remaining_secs: None,
                next_phase: next_phase.next_phase,
                awaiting_advance: false,
                project,
            };

            st.cancel_timers();
            let gen = st.bump_generation();
            st.active = Some(new_state.clone());
            st.behavior = Some(behavior.clone());
            st.paused_at = None;
            st.paused_remaining_duration = None;
            self.system.set_mirror(Some(new_state.clone()));
            self.arm_phase_timers(&mut st, gen, next_phase.duration, behavior.warn_before);
            new_state
        };

        let phase_payload = json!({
            "state": active,
            "previous_phase": prev.phase,
            "skipped": skipped,
        });
        self.publish_and_dispatch(
            EventEnvelope::new(events::SYSTEM_PHASE_CHANGED, source, phase_payload.clone()),
            depth,
        );
        self.run_system_hook_and_report(
            &active.system,
            SystemHookKind::PhaseStart,
            phase_payload,
            depth,
        )
        .await;

        Ok(active)
    }

    fn arm_phase_timers(
        self: &Arc<Self>,
        st: &mut SystemRuntimeState,
        expected_gen: u64,
        duration: Option<Duration>,
        warn_before: Option<Duration>,
    ) {
        let Some(dur) = duration else {
            return;
        };

        if let Some(wb) = warn_before {
            if !wb.is_zero() && wb < dur {
                let wait = dur - wb;
                let engine = Arc::clone(self);
                let remaining_fallback = wb.as_secs() as i64;
                st.warn_handle = Some(tokio::spawn(async move {
                    tokio::time::sleep(wait).await;
                    let active = {
                        let guard = engine.system.state.lock().await;
                        if guard.generation != expected_gen {
                            return;
                        }
                        match guard.active.as_ref() {
                            Some(a) if !a.paused => a.clone(),
                            _ => return,
                        }
                    };
                    let remaining_secs = active
                        .remaining_secs(Utc::now())
                        .unwrap_or(remaining_fallback);
                    let payload = json!({
                        "state": active,
                        "remaining_secs": remaining_secs,
                    });
                    engine.publish_and_dispatch(
                        EventEnvelope::new(events::SYSTEM_PHASE_ENDING, "daemon", payload.clone()),
                        0,
                    );
                    engine
                        .run_system_hook_and_report(
                            &active.system,
                            SystemHookKind::PhaseEnding,
                            payload,
                            0,
                        )
                        .await;
                }));
            }
        }

        let engine = Arc::clone(self);
        st.end_handle = Some(tokio::spawn(async move {
            tokio::time::sleep(dur).await;
            let (mut active, behavior) = {
                let mut guard = engine.system.state.lock().await;
                if guard.generation != expected_gen {
                    return;
                }
                let Some(a) = guard.active.clone() else {
                    return;
                };
                if a.paused {
                    return;
                }
                let beh = guard.behavior.clone().unwrap_or_default();
                if !beh.auto_advance {
                    let mut awaiting = a;
                    awaiting.awaiting_advance = true;
                    guard.active = Some(awaiting.clone());
                    engine.system.set_mirror(Some(awaiting.clone()));
                    (awaiting, beh)
                } else {
                    (a, beh)
                }
            };

            let payload = json!({ "state": active });
            engine.publish_and_dispatch(
                EventEnvelope::new(events::SYSTEM_PHASE_COMPLETED, "daemon", payload.clone()),
                0,
            );
            engine
                .run_system_hook_and_report(
                    &active.system,
                    SystemHookKind::PhaseComplete,
                    payload,
                    0,
                )
                .await;

            if !behavior.auto_advance {
                return;
            }

            // Re-check generation in case on_phase_complete stopped or skipped the system.
            let still_current = {
                let guard = engine.system.state.lock().await;
                guard.generation == expected_gen
            };
            if !still_current {
                return;
            }

            active.awaiting_advance = false;
            let elapsed_secs = active.elapsed_secs(Utc::now());
            let worked_secs = if active.kind == SystemPhaseKind::Work {
                elapsed_secs
            } else {
                0
            };

            if let Err(err) = engine
                .advance_phase_inner(
                    active,
                    behavior,
                    elapsed_secs,
                    worked_secs,
                    false,
                    "daemon",
                    0,
                )
                .await
            {
                tracing::warn!(error = %err, "failed to auto-advance time system phase");
                engine.publish_lua_error("system", err.to_string(), 0);
            }
        }));
    }

    async fn run_system_hook_and_report(
        self: &Arc<Self>,
        system_name: &str,
        hook: SystemHookKind,
        payload: serde_json::Value,
        depth: u8,
    ) {
        if let Some(err) = self
            .lua_host
            .run_system_hook(system_name, hook, payload)
            .await
        {
            self.publish_lua_error("system_hook", err, depth);
        }
    }
}
