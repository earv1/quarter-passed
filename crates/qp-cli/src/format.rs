// SPDX-License-Identifier: GPL-3.0-only

use chrono::{DateTime, Local, Utc};
use qp_core::duration::{format_hms, format_human};
use qp_core::protocol::EventEnvelope;
use qp_core::types::{
    ActiveSystemState, LuaStatus, StatusResponse, SummaryReport, SystemSummary, TimeEntry,
};

pub fn format_status(
    status: &StatusResponse,
    template: Option<&str>,
    now: DateTime<Utc>,
) -> String {
    if let Some(tpl) = template {
        return format_status_template(status, tpl, now);
    }

    let mut out = match &status.running {
        Some(entry) => {
            let elapsed = entry.duration_secs(now);
            let mut line = format!(
                "Running: {} ({}) — today {}",
                entry.project,
                format_hms(elapsed),
                format_human(status.today_total_secs)
            );
            if !entry.tags.is_empty() {
                line.push_str(&format!(" [{}]", entry.tags.join(", ")));
            }
            if let Some(ref note) = entry.note {
                line.push_str(&format!(" — {note}"));
            }
            line
        }
        None => format!("Idle — today {}", format_human(status.today_total_secs)),
    };

    if let Some(ref sys) = status.active_system {
        out.push_str(&format!("\nSystem: {}", format_active_system(sys, now)));
    }
    out
}

pub fn format_countdown(secs: i64) -> String {
    let clamped = secs.max(0);
    let h = clamped / 3600;
    let m = (clamped % 3600) / 60;
    let s = clamped % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

pub fn format_active_system(sys: &ActiveSystemState, now: DateTime<Utc>) -> String {
    let timing = if sys.awaiting_advance {
        "awaiting advance".to_string()
    } else if sys.paused {
        match sys.remaining_secs(now) {
            Some(rem) => format!("paused ({} left)", format_countdown(rem)),
            None => "paused".to_string(),
        }
    } else if let Some(rem) = sys.remaining_secs(now) {
        format!("{} left", format_countdown(rem))
    } else {
        format!("{} elapsed (open)", format_countdown(sys.elapsed_secs(now)))
    };

    let next = sys
        .next_phase
        .as_deref()
        .map(|n| format!(" → {n}"))
        .unwrap_or_default();

    format!(
        "{} • {} (round {}) — {timing}{next}",
        sys.system, sys.phase, sys.round
    )
}

pub fn format_system_list(systems: &[SystemSummary]) -> String {
    if systems.is_empty() {
        return "No time systems configured.".to_string();
    }

    let name_width = systems
        .iter()
        .map(|s| s.name.len())
        .max()
        .unwrap_or(4)
        .max(4);
    let phases_strs: Vec<String> = systems.iter().map(|s| s.phases.join(", ")).collect();
    let phases_width = phases_strs
        .iter()
        .map(String::len)
        .max()
        .unwrap_or(6)
        .max(6);

    let mut lines = Vec::with_capacity(systems.len() + 1);
    lines.push(format!(
        "{:<name_w$}  {:^7}  {:<phases_w$}  {}",
        "NAME",
        "DEFAULT",
        "PHASES",
        "DESCRIPTION",
        name_w = name_width,
        phases_w = phases_width,
    ));
    for (sys, phases) in systems.iter().zip(phases_strs.iter()) {
        let default_mark = if sys.is_default { "*" } else { "" };
        let desc = sys.description.as_deref().unwrap_or("");
        lines.push(format!(
            "{:<name_w$}  {:^7}  {:<phases_w$}  {}",
            sys.name,
            default_mark,
            phases,
            desc,
            name_w = name_width,
            phases_w = phases_width,
        ));
    }
    lines.join("\n")
}

pub fn format_status_template(
    status: &StatusResponse,
    template: &str,
    now: DateTime<Utc>,
) -> String {
    let (project, elapsed_secs, tags, note, state) = match &status.running {
        Some(entry) => (
            entry.project.as_str(),
            entry.duration_secs(now),
            entry.tags.join(","),
            entry.note.as_deref().unwrap_or(""),
            "running",
        ),
        None => ("", 0, String::new(), "", "idle"),
    };

    let (sys_name, phase, phase_kind, phase_remaining) = match &status.active_system {
        Some(sys) => (
            sys.system.as_str(),
            sys.phase.as_str(),
            sys.kind.to_string(),
            sys.remaining_secs(now)
                .map(format_countdown)
                .unwrap_or_default(),
        ),
        None => ("", "", String::new(), String::new()),
    };

    template
        .replace("{project}", project)
        .replace("{elapsed}", &format_hms(elapsed_secs))
        .replace("{elapsed_secs}", &elapsed_secs.to_string())
        .replace("{tags}", &tags)
        .replace("{note}", note)
        .replace("{state}", state)
        .replace("{system}", sys_name)
        .replace("{phase}", phase)
        .replace("{phase_kind}", &phase_kind)
        .replace("{phase_remaining}", &phase_remaining)
}

pub fn format_entry_action(verb: &str, entry: &TimeEntry, now: DateTime<Utc>) -> String {
    let mut parts = vec![format!("{verb} {} ({})", entry.project, entry.id)];
    if !entry.tags.is_empty() {
        parts.push(format!("[{}]", entry.tags.join(", ")));
    }
    if entry.ended_at.is_some() {
        parts.push(format_human(entry.duration_secs(now)));
    }
    if let Some(ref note) = entry.note {
        parts.push(format!("- {note}"));
    }
    parts.join(" ")
}

pub fn format_log(entries: &[TimeEntry], now: DateTime<Utc>) -> String {
    if entries.is_empty() {
        return "No time entries found.".to_string();
    }

    let mut lines = Vec::with_capacity(entries.len());
    for entry in entries {
        let started = entry
            .started_at
            .with_timezone(&Local)
            .format("%Y-%m-%d %H:%M");
        let ended = match entry.ended_at {
            Some(dt) => dt.with_timezone(&Local).format("%H:%M").to_string(),
            None => "running".to_string(),
        };
        let dur = format_human(entry.duration_secs(now));
        let tags = if entry.tags.is_empty() {
            String::new()
        } else {
            format!(" [{}]", entry.tags.join(", "))
        };
        let note = entry
            .note
            .as_deref()
            .map(|n| format!(" — {n}"))
            .unwrap_or_default();
        lines.push(format!(
            "{}  {} -> {:<7}  {:>9}  {}{}{}",
            entry.id, started, ended, dur, entry.project, tags, note
        ));
    }
    lines.join("\n")
}

pub fn format_report(report: &SummaryReport) -> String {
    if report.buckets.is_empty() {
        return "No matching entries for report.".to_string();
    }

    let key_width = report
        .buckets
        .iter()
        .map(|b| b.key.len())
        .max()
        .unwrap_or(10)
        .max(7);

    let mut lines = Vec::with_capacity(report.buckets.len() + 3);
    lines.push(format!(
        "{:<width$}  {:>10}  {:>10}  {:>7}",
        report.group_by.to_string().to_uppercase(),
        "RAW",
        "ROUNDED",
        "ENTRIES",
        width = key_width
    ));
    for b in &report.buckets {
        lines.push(format!(
            "{:<width$}  {:>10}  {:>10}  {:>7}",
            b.key,
            format_human(b.total_secs),
            format_human(b.rounded_secs),
            b.entry_count,
            width = key_width
        ));
    }
    lines.push(format!(
        "{:<width$}  {:>10}  {:>10}",
        "TOTAL",
        format_human(report.total_secs),
        format_human(report.rounded_total_secs),
        width = key_width
    ));
    lines.join("\n")
}

pub fn format_watch_line(event: &EventEnvelope) -> String {
    let ts = event.ts.with_timezone(&Local).format("%H:%M:%S");
    format!(
        "[{ts}] {} ({}) {}",
        event.event_type, event.source, event.payload
    )
}

pub fn format_lua_status(status: &LuaStatus) -> String {
    if let Some(ref err) = status.last_error {
        format!("Reloaded {} with error: {err}", status.config_path)
    } else {
        format!(
            "Reloaded {} ({} hooks, {} timers)",
            status.config_path, status.hook_count, status.timer_count
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use qp_core::types::DaemonInfo;

    #[test]
    fn status_template_substitutes_all_fields() {
        let start = Utc.with_ymd_and_hms(2026, 12, 22, 10, 0, 0).unwrap();
        let now = Utc.with_ymd_and_hms(2026, 12, 22, 10, 1, 5).unwrap();
        let status = StatusResponse {
            running: Some(TimeEntry {
                id: "01TEST".to_string(),
                project: "acme/api".to_string(),
                tags: vec!["backend".to_string(), "rust".to_string()],
                note: Some("auth".to_string()),
                started_at: start,
                ended_at: None,
                meta: serde_json::Map::new(),
            }),
            elapsed_secs: Some(65),
            today_total_secs: 65,
            daemon: DaemonInfo {
                version: "0.1.0".to_string(),
                pid: 1,
                uptime_secs: 10,
                socket_path: "/tmp/qp.sock".to_string(),
                config_path: "/tmp/init.lua".to_string(),
                http_bind: None,
            },
            active_system: None,
        };

        let out = format_status_template(
            &status,
            "{state}:{project}:{elapsed}:{elapsed_secs}:{tags}:{note}",
            now,
        );
        assert_eq!(out, "running:acme/api:00:01:05:65:backend,rust:auth");
    }
    #[test]
    fn status_and_template_include_active_system() {
        use qp_core::types::SystemPhaseKind;

        let start = Utc.with_ymd_and_hms(2026, 12, 22, 10, 0, 0).unwrap();
        let now = Utc.with_ymd_and_hms(2026, 12, 22, 10, 5, 45).unwrap();
        let end = Utc.with_ymd_and_hms(2026, 12, 22, 10, 30, 0).unwrap();

        let status = StatusResponse {
            running: None,
            elapsed_secs: None,
            today_total_secs: 345,
            daemon: DaemonInfo {
                version: "0.1.0".to_string(),
                pid: 1,
                uptime_secs: 10,
                socket_path: "/tmp/qp.sock".to_string(),
                config_path: "/tmp/init.lua".to_string(),
                http_bind: None,
            },
            active_system: Some(ActiveSystemState {
                system: "30-30".to_string(),
                phase: "work".to_string(),
                kind: SystemPhaseKind::Work,
                round: 1,
                started_at: start,
                ends_at: Some(end),
                paused: false,
                paused_remaining_secs: None,
                next_phase: Some("break".to_string()),
                awaiting_advance: false,
                project: Some("acme/focus".to_string()),
            }),
        };

        let human = format_status(&status, None, now);
        assert!(human.contains("System: 30-30 • work (round 1) — 24:15 left → break"));

        let tpl = format_status_template(
            &status,
            "{system}|{phase}|{phase_kind}|{phase_remaining}",
            now,
        );
        assert_eq!(tpl, "30-30|work|work|24:15");
    }

    #[test]
    fn formats_system_list_table() {
        let out = format_system_list(&[
            SystemSummary {
                name: "30-30".to_string(),
                description: Some("30m focus / 30m break".to_string()),
                is_default: true,
                phases: vec!["work".to_string(), "break".to_string()],
            },
            SystemSummary {
                name: "flowtime".to_string(),
                description: Some("Open-ended focus".to_string()),
                is_default: false,
                phases: vec!["work".to_string(), "break".to_string()],
            },
        ]);
        assert!(out.contains("NAME"));
        assert!(out.contains("30-30"));
        assert!(out.contains("*"));
        assert!(out.contains("flowtime"));
    }
}
