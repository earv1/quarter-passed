// SPDX-License-Identifier: GPL-3.0-only

use chrono::{DateTime, Local, Utc};
use qp_core::duration::{format_hms, format_human};
use qp_core::protocol::EventEnvelope;
use qp_core::types::{LuaStatus, StatusResponse, SummaryReport, TimeEntry};

pub fn format_status(
    status: &StatusResponse,
    template: Option<&str>,
    now: DateTime<Utc>,
) -> String {
    if let Some(tpl) = template {
        return format_status_template(status, tpl, now);
    }

    match &status.running {
        Some(entry) => {
            let elapsed = entry.duration_secs(now);
            let mut out = format!(
                "Running: {} ({}) — today {}",
                entry.project,
                format_hms(elapsed),
                format_human(status.today_total_secs)
            );
            if !entry.tags.is_empty() {
                out.push_str(&format!(" [{}]", entry.tags.join(", ")));
            }
            if let Some(ref note) = entry.note {
                out.push_str(&format!(" — {note}"));
            }
            out
        }
        None => format!("Idle — today {}", format_human(status.today_total_secs)),
    }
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

    template
        .replace("{project}", project)
        .replace("{elapsed}", &format_hms(elapsed_secs))
        .replace("{elapsed_secs}", &elapsed_secs.to_string())
        .replace("{tags}", &tags)
        .replace("{note}", note)
        .replace("{state}", state)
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
}
