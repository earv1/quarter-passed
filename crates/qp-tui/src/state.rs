// SPDX-License-Identifier: GPL-3.0-only

use std::collections::VecDeque;

use chrono::{DateTime, Datelike, Local, TimeZone, Utc};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use qp_core::protocol::{events, EventEnvelope};
use qp_core::types::{
    ActiveSystemState, EntryFilter, EntryPatch, NewEntry, SummaryReport, SystemStartParams,
    SystemSummary, TimeEntry, UiSnapshot,
};

pub const MAX_EVENTS: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tab {
    #[default]
    Today,
    Summary,
    Events,
}

impl Tab {
    pub fn title(self) -> &'static str {
        match self {
            Self::Today => "Today",
            Self::Summary => "Summary",
            Self::Events => "Events",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Today => Self::Summary,
            Self::Summary => Self::Events,
            Self::Events => Self::Today,
        }
    }

    pub fn prev(self) -> Self {
        match self {
            Self::Today => Self::Events,
            Self::Summary => Self::Today,
            Self::Events => Self::Summary,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SummaryPeriod {
    #[default]
    Today,
    Week,
    Month,
}

impl SummaryPeriod {
    pub fn label(self) -> &'static str {
        match self {
            Self::Today => "Today",
            Self::Week => "Week",
            Self::Month => "Month",
        }
    }

    pub fn to_filter(self, now: DateTime<Utc>) -> EntryFilter {
        let local_now = now.with_timezone(&Local);
        let start_naive = match self {
            Self::Today => local_now.date_naive().and_hms_opt(0, 0, 0),
            Self::Week => {
                let days_from_mon = i64::from(local_now.weekday().num_days_from_monday());
                let mon = local_now.date_naive() - chrono::Duration::days(days_from_mon);
                mon.and_hms_opt(0, 0, 0)
            }
            Self::Month => local_now
                .date_naive()
                .with_day(1)
                .and_then(|d| d.and_hms_opt(0, 0, 0)),
        };

        let from = start_naive
            .and_then(|naive| Local.from_local_datetime(&naive).earliest())
            .map(|dt| dt.with_timezone(&Utc));

        EntryFilter {
            from,
            to: Some(now),
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartMode {
    Start,
    Switch,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Modal {
    #[default]
    None,
    StartOrSwitch {
        mode: StartMode,
        project: String,
        tags: String,
        note: String,
        active_field: u8,
    },
    EditEntry {
        id: String,
        project: String,
        tags: String,
        note: String,
        active_field: u8,
    },
    ConfirmDelete {
        id: String,
        project: String,
    },
    Filter {
        query: String,
    },
    SystemPicker {
        selected_idx: usize,
        project: String,
        editing_project: bool,
    },
    Help,
}

#[derive(Debug, Clone, Default)]
pub struct AppState {
    pub snapshot: Option<UiSnapshot>,
    pub summary: Option<SummaryReport>,
    pub events: VecDeque<EventEnvelope>,
    pub tab: Tab,
    pub period: SummaryPeriod,
    pub selected_idx: usize,
    pub filter_query: String,
    pub modal: Modal,
    pub connected: bool,
    pub banner: Option<(String, bool)>,
    pub should_quit: bool,
}

impl AppState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_running(&self) -> bool {
        self.snapshot
            .as_ref()
            .and_then(|s| s.status.running.as_ref())
            .is_some()
    }

    pub fn active_system(&self) -> Option<&ActiveSystemState> {
        self.snapshot
            .as_ref()
            .and_then(|s| s.active_system.as_ref())
    }

    pub fn available_systems(&self) -> &[SystemSummary] {
        self.snapshot
            .as_ref()
            .map_or(&[], |s| s.available_systems.as_slice())
    }

    pub fn filtered_today_entries(&self) -> Vec<&TimeEntry> {
        let Some(snap) = self.snapshot.as_ref() else {
            return Vec::new();
        };
        let q = self.filter_query.trim().to_ascii_lowercase();
        snap.today_entries
            .iter()
            .filter(|entry| {
                if q.is_empty() {
                    return true;
                }
                entry.project.to_ascii_lowercase().contains(&q)
                    || entry
                        .tags
                        .iter()
                        .any(|t| t.to_ascii_lowercase().contains(&q))
                    || entry
                        .note
                        .as_deref()
                        .is_some_and(|n| n.to_ascii_lowercase().contains(&q))
            })
            .collect()
    }

    pub fn selected_today_entry(&self) -> Option<&TimeEntry> {
        let entries = self.filtered_today_entries();
        entries.get(self.selected_idx).copied()
    }

    pub fn current_list_len(&self) -> usize {
        match self.tab {
            Tab::Today => self.filtered_today_entries().len(),
            Tab::Summary => self
                .summary
                .as_ref()
                .map_or(0, |report| report.buckets.len()),
            Tab::Events => self.events.len(),
        }
    }

    pub fn clamp_selection(&mut self) {
        let len = self.current_list_len();
        if len == 0 {
            self.selected_idx = 0;
        } else if self.selected_idx >= len {
            self.selected_idx = len - 1;
        }
    }
}

#[derive(Debug, Clone)]
pub enum TuiAction {
    Key(KeyEvent),
    DaemonEvent(EventEnvelope),
    SnapshotLoaded(Box<UiSnapshot>),
    SummaryLoaded(SummaryReport),
    ConnectionChanged(bool),
    RpcError(String),
    Tick1s,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TuiEffect {
    RefreshSnapshot,
    RefreshSummary(SummaryPeriod),
    StartEntry(NewEntry),
    SwitchEntry(NewEntry),
    StopActive,
    EditEntry(String, EntryPatch),
    DeleteEntry(String),
    ReloadConfig,
    StartSystem(SystemStartParams),
    SkipSystemPhase,
    PauseSystem,
    ResumeSystem,
    StopSystem,
}

pub fn reduce(state: &mut AppState, action: TuiAction) -> Vec<TuiEffect> {
    match action {
        TuiAction::Key(key) => handle_key(state, key),
        TuiAction::DaemonEvent(ev) => handle_daemon_event(state, ev),
        TuiAction::SnapshotLoaded(snap) => {
            state.snapshot = Some(*snap);
            state.connected = true;
            state.clamp_selection();
            Vec::new()
        }
        TuiAction::SummaryLoaded(report) => {
            state.summary = Some(report);
            state.clamp_selection();
            Vec::new()
        }
        TuiAction::ConnectionChanged(connected) => {
            state.connected = connected;
            if connected {
                let mut effects = vec![TuiEffect::RefreshSnapshot];
                if state.tab == Tab::Summary {
                    effects.push(TuiEffect::RefreshSummary(state.period));
                }
                effects
            } else {
                Vec::new()
            }
        }
        TuiAction::RpcError(err) => {
            state.banner = Some((err, true));
            Vec::new()
        }
        TuiAction::Tick1s => Vec::new(),
    }
}

fn handle_daemon_event(state: &mut AppState, ev: EventEnvelope) -> Vec<TuiEffect> {
    let event_type = ev.event_type.clone();
    let payload = ev.payload.clone();

    state.events.push_front(ev);
    if state.events.len() > MAX_EVENTS {
        state.events.truncate(MAX_EVENTS);
    }

    if event_type == events::LUA_ERROR {
        let msg = payload
            .get("error")
            .and_then(|v| v.as_str())
            .or_else(|| payload.get("message").and_then(|v| v.as_str()))
            .unwrap_or("Lua error");
        state.banner = Some((format!("Lua error: {msg}"), true));
        return Vec::new();
    }

    if event_type == events::CONFIG_RELOADED {
        state.banner = Some(("Config reloaded".to_string(), false));
        return vec![TuiEffect::RefreshSnapshot];
    }

    if event_type.starts_with("system.") {
        if event_type == events::SYSTEM_PHASE_ENDING || event_type == events::SYSTEM_PHASE_COMPLETED
        {
            let phase = payload
                .get("phase")
                .and_then(|v| v.as_str())
                .unwrap_or("phase");
            let next = payload
                .get("next_phase")
                .and_then(|v| v.as_str())
                .or_else(|| payload.get("to_phase").and_then(|v| v.as_str()));
            let prefix = if event_type == events::SYSTEM_PHASE_ENDING {
                "Phase ending"
            } else {
                "Phase completed"
            };
            let msg = match next {
                Some(n) => format!("{prefix}: {phase} → {n}"),
                None => format!("{prefix}: {phase}"),
            };
            state.banner = Some((msg, false));
        }
        let mut effects = vec![TuiEffect::RefreshSnapshot];
        if state.tab == Tab::Summary {
            effects.push(TuiEffect::RefreshSummary(state.period));
        }
        return effects;
    }

    if event_type.starts_with("entry.")
        || event_type == events::TIMER_TICK
        || event_type.starts_with("idle.")
        || event_type == events::DAY_CHANGED
    {
        let mut effects = vec![TuiEffect::RefreshSnapshot];
        if state.tab == Tab::Summary {
            effects.push(TuiEffect::RefreshSummary(state.period));
        }
        return effects;
    }

    Vec::new()
}

fn handle_key(state: &mut AppState, key: KeyEvent) -> Vec<TuiEffect> {
    if key.kind == KeyEventKind::Release {
        return Vec::new();
    }

    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        state.should_quit = true;
        return Vec::new();
    }

    match &state.modal {
        Modal::None => handle_main_key(state, key),
        Modal::StartOrSwitch { .. } | Modal::EditEntry { .. } => handle_form_modal_key(state, key),
        Modal::ConfirmDelete { .. } => handle_confirm_delete_key(state, key),
        Modal::Filter { .. } => handle_filter_key(state, key),
        Modal::SystemPicker { .. } => handle_system_picker_key(state, key),
        Modal::Help => handle_help_key(state, key),
    }
}

fn handle_main_key(state: &mut AppState, key: KeyEvent) -> Vec<TuiEffect> {
    match key.code {
        KeyCode::Char('q') => {
            state.should_quit = true;
            Vec::new()
        }
        KeyCode::Char('1') => switch_tab(state, Tab::Today),
        KeyCode::Char('2') => switch_tab(state, Tab::Summary),
        KeyCode::Char('3') => switch_tab(state, Tab::Events),
        KeyCode::Tab => switch_tab(state, state.tab.next()),
        KeyCode::BackTab => switch_tab(state, state.tab.prev()),
        KeyCode::Char('j') | KeyCode::Down => {
            let len = state.current_list_len();
            if len > 0 && state.selected_idx + 1 < len {
                state.selected_idx += 1;
            }
            Vec::new()
        }
        KeyCode::Char('k') | KeyCode::Up => {
            state.selected_idx = state.selected_idx.saturating_sub(1);
            Vec::new()
        }
        KeyCode::Char('n') => {
            state.modal = Modal::StartOrSwitch {
                mode: StartMode::Start,
                project: String::new(),
                tags: String::new(),
                note: String::new(),
                active_field: 0,
            };
            Vec::new()
        }
        KeyCode::Char('s') => {
            state.modal = Modal::StartOrSwitch {
                mode: StartMode::Switch,
                project: String::new(),
                tags: String::new(),
                note: String::new(),
                active_field: 0,
            };
            Vec::new()
        }
        KeyCode::Enter if state.tab == Tab::Today => {
            if let Some(entry) = state.selected_today_entry().cloned() {
                let mode = if state.is_running() {
                    StartMode::Switch
                } else {
                    StartMode::Start
                };
                state.modal = Modal::StartOrSwitch {
                    mode,
                    project: entry.project,
                    tags: entry.tags.join(", "),
                    note: entry.note.unwrap_or_default(),
                    active_field: 0,
                };
            }
            Vec::new()
        }
        KeyCode::Char(' ') => {
            if state.is_running() {
                vec![TuiEffect::StopActive]
            } else {
                state.modal = Modal::StartOrSwitch {
                    mode: StartMode::Start,
                    project: String::new(),
                    tags: String::new(),
                    note: String::new(),
                    active_field: 0,
                };
                Vec::new()
            }
        }
        KeyCode::Char('e') if state.tab == Tab::Today => {
            if let Some(entry) = state.selected_today_entry().cloned() {
                state.modal = Modal::EditEntry {
                    id: entry.id,
                    project: entry.project,
                    tags: entry.tags.join(", "),
                    note: entry.note.unwrap_or_default(),
                    active_field: 0,
                };
            }
            Vec::new()
        }
        KeyCode::Char('x') if state.tab == Tab::Today => {
            if let Some(entry) = state.selected_today_entry().cloned() {
                state.modal = Modal::ConfirmDelete {
                    id: entry.id,
                    project: entry.project,
                };
            }
            Vec::new()
        }
        KeyCode::Char('/') => {
            state.modal = Modal::Filter {
                query: state.filter_query.clone(),
            };
            Vec::new()
        }
        KeyCode::Esc => {
            if state.tab == Tab::Today && !state.filter_query.is_empty() {
                state.filter_query.clear();
                state.selected_idx = 0;
            } else {
                state.banner = None;
            }
            Vec::new()
        }
        KeyCode::Char('d') if state.tab == Tab::Summary => {
            state.period = SummaryPeriod::Today;
            state.selected_idx = 0;
            vec![TuiEffect::RefreshSummary(state.period)]
        }
        KeyCode::Char('w') if state.tab == Tab::Summary => {
            state.period = SummaryPeriod::Week;
            state.selected_idx = 0;
            vec![TuiEffect::RefreshSummary(state.period)]
        }
        KeyCode::Char('m') if state.tab == Tab::Summary => {
            state.period = SummaryPeriod::Month;
            state.selected_idx = 0;
            vec![TuiEffect::RefreshSummary(state.period)]
        }
        KeyCode::Char('p') => {
            let default_idx = state
                .available_systems()
                .iter()
                .position(|s| s.is_default)
                .unwrap_or(0);
            let project = state
                .snapshot
                .as_ref()
                .and_then(|s| s.status.running.as_ref())
                .map(|e| e.project.clone())
                .unwrap_or_default();
            state.modal = Modal::SystemPicker {
                selected_idx: default_idx,
                project,
                editing_project: false,
            };
            Vec::new()
        }
        KeyCode::Char('P') => {
            if let Some(sys) = state.active_system() {
                if sys.paused {
                    vec![TuiEffect::ResumeSystem]
                } else {
                    vec![TuiEffect::PauseSystem]
                }
            } else {
                Vec::new()
            }
        }
        KeyCode::Char(']') | KeyCode::Char('>') => {
            if state.active_system().is_some() {
                vec![TuiEffect::SkipSystemPhase]
            } else {
                Vec::new()
            }
        }
        KeyCode::Char('S') => {
            if state.active_system().is_some() {
                vec![TuiEffect::StopSystem]
            } else {
                Vec::new()
            }
        }
        KeyCode::Char('r') => vec![TuiEffect::ReloadConfig],
        KeyCode::Char('?') => {
            state.modal = Modal::Help;
            Vec::new()
        }
        _ => Vec::new(),
    }
}

fn switch_tab(state: &mut AppState, tab: Tab) -> Vec<TuiEffect> {
    state.tab = tab;
    state.selected_idx = 0;
    if tab == Tab::Summary {
        vec![TuiEffect::RefreshSummary(state.period)]
    } else {
        Vec::new()
    }
}

fn handle_form_modal_key(state: &mut AppState, key: KeyEvent) -> Vec<TuiEffect> {
    match key.code {
        KeyCode::Esc => {
            state.modal = Modal::None;
            Vec::new()
        }
        KeyCode::Tab | KeyCode::Down => {
            match &mut state.modal {
                Modal::StartOrSwitch { active_field, .. }
                | Modal::EditEntry { active_field, .. } => {
                    *active_field = (*active_field + 1) % 3;
                }
                _ => {}
            }
            Vec::new()
        }
        KeyCode::BackTab | KeyCode::Up => {
            match &mut state.modal {
                Modal::StartOrSwitch { active_field, .. }
                | Modal::EditEntry { active_field, .. } => {
                    *active_field = (*active_field + 2) % 3;
                }
                _ => {}
            }
            Vec::new()
        }
        KeyCode::Enter => submit_form_modal(state),
        KeyCode::Backspace => {
            if let Some(field) = active_form_field_mut(&mut state.modal) {
                field.pop();
            }
            Vec::new()
        }
        KeyCode::Char(c)
            if !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
        {
            if let Some(field) = active_form_field_mut(&mut state.modal) {
                field.push(c);
            }
            Vec::new()
        }
        _ => Vec::new(),
    }
}

fn active_form_field_mut(modal: &mut Modal) -> Option<&mut String> {
    match modal {
        Modal::StartOrSwitch {
            project,
            tags,
            note,
            active_field,
            ..
        }
        | Modal::EditEntry {
            project,
            tags,
            note,
            active_field,
            ..
        } => match *active_field {
            0 => Some(project),
            1 => Some(tags),
            _ => Some(note),
        },
        _ => None,
    }
}

fn submit_form_modal(state: &mut AppState) -> Vec<TuiEffect> {
    match std::mem::take(&mut state.modal) {
        Modal::StartOrSwitch {
            mode,
            project,
            tags,
            note,
            active_field,
        } => {
            let trimmed = project.trim().to_string();
            if trimmed.is_empty() {
                state.banner = Some(("Project name is required".to_string(), true));
                state.modal = Modal::StartOrSwitch {
                    mode,
                    project,
                    tags,
                    note,
                    active_field,
                };
                return Vec::new();
            }
            let entry = NewEntry {
                project: trimmed,
                tags: parse_tags(&tags),
                note: non_empty(&note),
                started_at: None,
                meta: serde_json::Map::new(),
            };
            match mode {
                StartMode::Start => vec![TuiEffect::StartEntry(entry)],
                StartMode::Switch => vec![TuiEffect::SwitchEntry(entry)],
            }
        }
        Modal::EditEntry {
            id,
            project,
            tags,
            note,
            active_field,
        } => {
            let trimmed = project.trim().to_string();
            if trimmed.is_empty() {
                state.banner = Some(("Project name is required".to_string(), true));
                state.modal = Modal::EditEntry {
                    id,
                    project,
                    tags,
                    note,
                    active_field,
                };
                return Vec::new();
            }
            let patch = EntryPatch {
                project: Some(trimmed),
                tags: Some(parse_tags(&tags)),
                note: Some(non_empty(&note)),
                ..Default::default()
            };
            vec![TuiEffect::EditEntry(id, patch)]
        }
        other => {
            state.modal = other;
            Vec::new()
        }
    }
}

fn handle_confirm_delete_key(state: &mut AppState, key: KeyEvent) -> Vec<TuiEffect> {
    match key.code {
        KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
            if let Modal::ConfirmDelete { id, .. } = std::mem::take(&mut state.modal) {
                vec![TuiEffect::DeleteEntry(id)]
            } else {
                Vec::new()
            }
        }
        KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
            state.modal = Modal::None;
            Vec::new()
        }
        _ => Vec::new(),
    }
}

fn handle_filter_key(state: &mut AppState, key: KeyEvent) -> Vec<TuiEffect> {
    match key.code {
        KeyCode::Esc => {
            state.modal = Modal::None;
            Vec::new()
        }
        KeyCode::Enter => {
            if let Modal::Filter { query } = std::mem::take(&mut state.modal) {
                state.filter_query = query;
                state.selected_idx = 0;
            }
            Vec::new()
        }
        KeyCode::Backspace => {
            if let Modal::Filter { query } = &mut state.modal {
                query.pop();
            }
            Vec::new()
        }
        KeyCode::Char(c)
            if !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
        {
            if let Modal::Filter { query } = &mut state.modal {
                query.push(c);
            }
            Vec::new()
        }
        _ => Vec::new(),
    }
}

fn handle_system_picker_key(state: &mut AppState, key: KeyEvent) -> Vec<TuiEffect> {
    let sys_count = state.available_systems().len();
    match key.code {
        KeyCode::Esc => {
            state.modal = Modal::None;
            Vec::new()
        }
        KeyCode::Tab | KeyCode::BackTab => {
            if let Modal::SystemPicker {
                editing_project, ..
            } = &mut state.modal
            {
                *editing_project = !*editing_project;
            }
            Vec::new()
        }
        KeyCode::Enter => {
            if let Modal::SystemPicker {
                selected_idx,
                project,
                ..
            } = std::mem::take(&mut state.modal)
            {
                let system = state
                    .available_systems()
                    .get(selected_idx)
                    .map(|s| s.name.clone());
                vec![TuiEffect::StartSystem(SystemStartParams {
                    system,
                    project: non_empty(&project),
                    tags: Vec::new(),
                    note: None,
                })]
            } else {
                Vec::new()
            }
        }
        KeyCode::Down => {
            if let Modal::SystemPicker { selected_idx, .. } = &mut state.modal {
                if sys_count > 0 && *selected_idx + 1 < sys_count {
                    *selected_idx += 1;
                }
            }
            Vec::new()
        }
        KeyCode::Up => {
            if let Modal::SystemPicker { selected_idx, .. } = &mut state.modal {
                *selected_idx = selected_idx.saturating_sub(1);
            }
            Vec::new()
        }
        KeyCode::Backspace => {
            if let Modal::SystemPicker {
                project,
                editing_project: true,
                ..
            } = &mut state.modal
            {
                project.pop();
            }
            Vec::new()
        }
        KeyCode::Char(c)
            if !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
        {
            if let Modal::SystemPicker {
                selected_idx,
                project,
                editing_project,
            } = &mut state.modal
            {
                if *editing_project {
                    project.push(c);
                } else if c == 'j' {
                    if sys_count > 0 && *selected_idx + 1 < sys_count {
                        *selected_idx += 1;
                    }
                } else if c == 'k' {
                    *selected_idx = selected_idx.saturating_sub(1);
                }
            }
            Vec::new()
        }
        _ => Vec::new(),
    }
}

fn handle_help_key(state: &mut AppState, key: KeyEvent) -> Vec<TuiEffect> {
    match key.code {
        KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('?') | KeyCode::Enter => {
            state.modal = Modal::None;
            Vec::new()
        }
        _ => Vec::new(),
    }
}

fn parse_tags(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn non_empty(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use qp_core::types::{DaemonInfo, LuaStatus, StatusResponse};
    use serde_json::json;

    fn key(code: KeyCode) -> TuiAction {
        TuiAction::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn ctrl_key(code: KeyCode) -> TuiAction {
        TuiAction::Key(KeyEvent::new(code, KeyModifiers::CONTROL))
    }

    fn sample_entry(id: &str, project: &str, running: bool) -> TimeEntry {
        let started_at = Utc.with_ymd_and_hms(2026, 12, 22, 9, 0, 0).unwrap();
        TimeEntry {
            id: id.to_string(),
            project: project.to_string(),
            tags: vec!["dev".to_string()],
            note: Some("implementing".to_string()),
            started_at,
            ended_at: if running {
                None
            } else {
                Some(Utc.with_ymd_and_hms(2026, 12, 22, 10, 0, 0).unwrap())
            },
            meta: serde_json::Map::new(),
        }
    }

    fn sample_snapshot(running: Option<TimeEntry>, entries: Vec<TimeEntry>) -> UiSnapshot {
        UiSnapshot {
            status: StatusResponse {
                running,
                elapsed_secs: Some(600),
                today_total_secs: 3600,
                daemon: DaemonInfo {
                    version: "0.1.0".to_string(),
                    pid: 1234,
                    uptime_secs: 100,
                    socket_path: "/tmp/qp.sock".to_string(),
                    config_path: "/tmp/init.lua".to_string(),
                    http_bind: None,
                },
                active_system: None,
            },
            today_entries: entries,
            recent_projects: vec!["acme/api".to_string()],
            lua: LuaStatus {
                loaded: true,
                config_path: "/tmp/init.lua".to_string(),
                last_reload_at: None,
                last_error: None,
                hook_count: 1,
                timer_count: 0,
            },
            active_system: None,
            available_systems: Vec::new(),
        }
    }

    #[test]
    fn quit_keybindings_set_should_quit() {
        let mut state = AppState::new();
        reduce(&mut state, key(KeyCode::Char('q')));
        assert!(state.should_quit);

        let mut state2 = AppState::new();
        reduce(&mut state2, ctrl_key(KeyCode::Char('c')));
        assert!(state2.should_quit);
    }

    #[test]
    fn tab_switching_and_summary_refresh() {
        let mut state = AppState::new();
        assert_eq!(state.tab, Tab::Today);

        let effects = reduce(&mut state, key(KeyCode::Tab));
        assert_eq!(state.tab, Tab::Summary);
        assert_eq!(
            effects,
            vec![TuiEffect::RefreshSummary(SummaryPeriod::Today)]
        );

        let effects = reduce(&mut state, key(KeyCode::Char('w')));
        assert_eq!(state.period, SummaryPeriod::Week);
        assert_eq!(
            effects,
            vec![TuiEffect::RefreshSummary(SummaryPeriod::Week)]
        );

        let effects = reduce(&mut state, key(KeyCode::Char('3')));
        assert_eq!(state.tab, Tab::Events);
        assert!(effects.is_empty());

        reduce(&mut state, key(KeyCode::Char('1')));
        assert_eq!(state.tab, Tab::Today);
    }

    #[test]
    fn start_modal_typing_and_submit() {
        let mut state = AppState::new();
        reduce(&mut state, key(KeyCode::Char('n')));
        assert!(matches!(
            state.modal,
            Modal::StartOrSwitch {
                mode: StartMode::Start,
                ..
            }
        ));

        for c in "acme/api".chars() {
            reduce(&mut state, key(KeyCode::Char(c)));
        }
        reduce(&mut state, key(KeyCode::Tab));
        for c in "rust, tui".chars() {
            reduce(&mut state, key(KeyCode::Char(c)));
        }
        reduce(&mut state, key(KeyCode::Tab));
        for c in "work".chars() {
            reduce(&mut state, key(KeyCode::Char(c)));
        }

        let effects = reduce(&mut state, key(KeyCode::Enter));
        assert_eq!(state.modal, Modal::None);
        assert_eq!(
            effects,
            vec![TuiEffect::StartEntry(NewEntry {
                project: "acme/api".to_string(),
                tags: vec!["rust".to_string(), "tui".to_string()],
                note: Some("work".to_string()),
                started_at: None,
                meta: serde_json::Map::new(),
            })]
        );
    }

    #[test]
    fn space_stops_when_running_or_opens_start_when_idle() {
        let mut state = AppState::new();
        reduce(&mut state, key(KeyCode::Char(' ')));
        assert!(matches!(
            state.modal,
            Modal::StartOrSwitch {
                mode: StartMode::Start,
                ..
            }
        ));

        state.modal = Modal::None;
        let running = sample_entry("e1", "acme/api", true);
        reduce(
            &mut state,
            TuiAction::SnapshotLoaded(Box::new(sample_snapshot(
                Some(running.clone()),
                vec![running],
            ))),
        );
        let effects = reduce(&mut state, key(KeyCode::Char(' ')));
        assert_eq!(effects, vec![TuiEffect::StopActive]);
    }

    #[test]
    fn delete_confirmation_flow() {
        let mut state = AppState::new();
        let entry = sample_entry("e-del", "acme/web", false);
        reduce(
            &mut state,
            TuiAction::SnapshotLoaded(Box::new(sample_snapshot(None, vec![entry]))),
        );

        reduce(&mut state, key(KeyCode::Char('x')));
        assert_eq!(
            state.modal,
            Modal::ConfirmDelete {
                id: "e-del".to_string(),
                project: "acme/web".to_string(),
            }
        );

        let effects = reduce(&mut state, key(KeyCode::Char('n')));
        assert_eq!(state.modal, Modal::None);
        assert!(effects.is_empty());

        reduce(&mut state, key(KeyCode::Char('x')));
        let effects = reduce(&mut state, key(KeyCode::Char('y')));
        assert_eq!(state.modal, Modal::None);
        assert_eq!(effects, vec![TuiEffect::DeleteEntry("e-del".to_string())]);
    }

    #[test]
    fn daemon_events_update_ring_buffer_banner_and_trigger_refresh() {
        let mut state = AppState::new();
        let started = EventEnvelope::new("entry.started", "cli", json!({ "project": "acme" }));
        let effects = reduce(&mut state, TuiAction::DaemonEvent(started));
        assert_eq!(state.events.len(), 1);
        assert_eq!(effects, vec![TuiEffect::RefreshSnapshot]);

        let lua_err = EventEnvelope::new(
            "lua.error",
            "lua",
            json!({ "error": "attempt to call nil value" }),
        );
        let effects = reduce(&mut state, TuiAction::DaemonEvent(lua_err));
        assert!(effects.is_empty());
        assert_eq!(
            state.banner,
            Some(("Lua error: attempt to call nil value".to_string(), true))
        );
    }

    #[test]
    fn enter_on_entry_prepopulates_switch_modal() {
        let mut state = AppState::new();
        let running = sample_entry("e1", "acme/api", true);
        let past = sample_entry("e2", "acme/docs", false);
        reduce(
            &mut state,
            TuiAction::SnapshotLoaded(Box::new(sample_snapshot(
                Some(running.clone()),
                vec![running, past],
            ))),
        );
        reduce(&mut state, key(KeyCode::Char('j')));
        assert_eq!(state.selected_idx, 1);

        reduce(&mut state, key(KeyCode::Enter));
        assert_eq!(
            state.modal,
            Modal::StartOrSwitch {
                mode: StartMode::Switch,
                project: "acme/docs".to_string(),
                tags: "dev".to_string(),
                note: "implementing".to_string(),
                active_field: 0,
            }
        );
    }
    #[test]
    fn system_picker_and_system_keybindings_emit_expected_effects() {
        use qp_core::types::SystemPhaseKind;

        let mut state = AppState::new();
        let running = sample_entry("e1", "acme/focus", true);
        let mut snap = sample_snapshot(Some(running.clone()), vec![running]);
        snap.available_systems = vec![
            SystemSummary {
                name: "30-30".to_string(),
                description: Some("30m work / 30m break".to_string()),
                is_default: false,
                phases: vec!["work".to_string(), "break".to_string()],
            },
            SystemSummary {
                name: "pomodoro".to_string(),
                description: Some("25m work / 5m break".to_string()),
                is_default: true,
                phases: vec!["work".to_string(), "short_break".to_string()],
            },
        ];
        reduce(&mut state, TuiAction::SnapshotLoaded(Box::new(snap)));

        // 'p' opens SystemPicker defaulting to is_default (index 1) and pre-filled project
        reduce(&mut state, key(KeyCode::Char('p')));
        assert_eq!(
            state.modal,
            Modal::SystemPicker {
                selected_idx: 1,
                project: "acme/focus".to_string(),
                editing_project: false,
            }
        );

        // 'k' moves selection up to 30-30
        reduce(&mut state, key(KeyCode::Char('k')));
        // Tab toggles project editing, type "/v2"
        reduce(&mut state, key(KeyCode::Tab));
        for ch in "/v2".chars() {
            reduce(&mut state, key(KeyCode::Char(ch)));
        }
        let effects = reduce(&mut state, key(KeyCode::Enter));
        assert_eq!(state.modal, Modal::None);
        assert_eq!(
            effects,
            vec![TuiEffect::StartSystem(SystemStartParams {
                system: Some("30-30".to_string()),
                project: Some("acme/focus/v2".to_string()),
                tags: Vec::new(),
                note: None,
            })]
        );

        // With no active system, P / ] / S are no-ops
        assert!(reduce(&mut state, key(KeyCode::Char('P'))).is_empty());
        assert!(reduce(&mut state, key(KeyCode::Char(']'))).is_empty());
        assert!(reduce(&mut state, key(KeyCode::Char('S'))).is_empty());

        // Set active running system -> P pauses, ] skips, S stops
        let now = Utc::now();
        state.snapshot.as_mut().unwrap().active_system = Some(ActiveSystemState {
            system: "30-30".to_string(),
            phase: "work".to_string(),
            kind: SystemPhaseKind::Work,
            round: 1,
            started_at: now,
            ends_at: Some(now + chrono::Duration::minutes(30)),
            paused: false,
            paused_remaining_secs: None,
            next_phase: Some("break".to_string()),
            awaiting_advance: false,
            project: Some("acme/focus".to_string()),
        });
        assert_eq!(
            reduce(&mut state, key(KeyCode::Char('P'))),
            vec![TuiEffect::PauseSystem]
        );
        assert_eq!(
            reduce(&mut state, key(KeyCode::Char(']'))),
            vec![TuiEffect::SkipSystemPhase]
        );
        assert_eq!(
            reduce(&mut state, key(KeyCode::Char('>'))),
            vec![TuiEffect::SkipSystemPhase]
        );
        assert_eq!(
            reduce(&mut state, key(KeyCode::Char('S'))),
            vec![TuiEffect::StopSystem]
        );

        // When paused, P resumes
        state
            .snapshot
            .as_mut()
            .unwrap()
            .active_system
            .as_mut()
            .unwrap()
            .paused = true;
        assert_eq!(
            reduce(&mut state, key(KeyCode::Char('P'))),
            vec![TuiEffect::ResumeSystem]
        );
    }

    #[test]
    fn system_events_trigger_refresh_and_phase_banner() {
        let mut state = AppState::new();
        let ending = EventEnvelope::new(
            events::SYSTEM_PHASE_ENDING,
            "system",
            json!({ "system": "30-30", "phase": "work", "next_phase": "break" }),
        );
        let effects = reduce(&mut state, TuiAction::DaemonEvent(ending));
        assert_eq!(effects, vec![TuiEffect::RefreshSnapshot]);
        assert_eq!(
            state.banner,
            Some(("Phase ending: work → break".to_string(), false))
        );

        let completed = EventEnvelope::new(
            events::SYSTEM_PHASE_COMPLETED,
            "system",
            json!({ "system": "30-30", "phase": "work", "next_phase": "break" }),
        );
        let effects = reduce(&mut state, TuiAction::DaemonEvent(completed));
        assert_eq!(effects, vec![TuiEffect::RefreshSnapshot]);
        assert_eq!(
            state.banner,
            Some(("Phase completed: work → break".to_string(), false))
        );
    }
}
