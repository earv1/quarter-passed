// SPDX-License-Identifier: GPL-3.0-only

use chrono::{DateTime, Local, Utc};
use qp_core::duration::{format_hms, format_human};
use qp_core::types::{ActiveSystemState, SystemPhaseKind};
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Cell, Clear, Paragraph, Row, Table, TableState, Tabs, Wrap,
};
use ratatui::Frame;

use crate::state::{AppState, Modal, StartMode, SummaryPeriod, Tab};

pub fn render(frame: &mut Frame, state: &AppState, now: DateTime<Utc>) {
    let area = frame.area();
    let banner = active_banner(state);

    let header_height = if state.active_system().is_some() {
        4
    } else {
        3
    };
    let mut constraints = vec![Constraint::Length(header_height)];
    if banner.is_some() {
        constraints.push(Constraint::Length(1));
    }
    constraints.push(Constraint::Min(5));
    constraints.push(Constraint::Length(1));

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints(constraints)
        .split(area);

    let mut idx = 0;
    render_header(frame, chunks[idx], state, now);
    idx += 1;

    if let Some((msg, is_err)) = banner {
        render_banner(frame, chunks[idx], &msg, is_err);
        idx += 1;
    }

    match state.tab {
        Tab::Today => render_today(frame, chunks[idx], state, now),
        Tab::Summary => render_summary(frame, chunks[idx], state),
        Tab::Events => render_events(frame, chunks[idx], state),
    }
    idx += 1;

    render_footer(frame, chunks[idx], state);

    if state.modal != Modal::None {
        render_modal(frame, area, state);
    }
}

fn active_banner(state: &AppState) -> Option<(String, bool)> {
    if let Some((msg, is_err)) = &state.banner {
        return Some((msg.clone(), *is_err));
    }
    if let Some(snap) = &state.snapshot {
        if let Some(err) = &snap.lua.last_error {
            return Some((format!("Lua: {err}"), true));
        }
    }
    None
}

fn render_header(frame: &mut Frame, area: Rect, state: &AppState, now: DateTime<Utc>) {
    let block = Block::default()
        .borders(Borders::ALL)
        .title(" Quarter Passed ");
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let (top_area, system_area) = if state.active_system().is_some() && inner.height >= 2 {
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(1), Constraint::Length(1)])
            .split(inner);
        (rows[0], Some(rows[1]))
    } else {
        (inner, None)
    };

    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Min(28),
            Constraint::Length(28),
            Constraint::Length(33),
        ])
        .split(top_area);

    let running_line = match state
        .snapshot
        .as_ref()
        .and_then(|s| s.status.running.as_ref())
    {
        Some(entry) => {
            let elapsed = format_hms(entry.duration_secs(now));
            let tags = if entry.tags.is_empty() {
                String::new()
            } else {
                format!(" [{}]", entry.tags.join(", "))
            };
            Line::from(vec![
                Span::styled("● ", Style::default().fg(Color::Green)),
                Span::styled(
                    entry.project.clone(),
                    Style::default()
                        .fg(Color::White)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(tags, Style::default().fg(Color::Cyan)),
                Span::raw(" — "),
                Span::styled(
                    elapsed,
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD),
                ),
            ])
        }
        None => Line::from(vec![
            Span::styled("○ ", Style::default().fg(Color::DarkGray)),
            Span::styled(
                "Idle — press 'n' to start",
                Style::default().fg(Color::Gray),
            ),
        ]),
    };
    frame.render_widget(Paragraph::new(running_line), cols[0]);

    let today_secs = state.snapshot.as_ref().map_or(0, |snap| {
        let live_sum: i64 = snap
            .today_entries
            .iter()
            .map(|e| e.duration_secs(now))
            .sum();
        live_sum.max(snap.status.today_total_secs)
    });
    let conn_span = if state.connected {
        Span::styled("● daemon", Style::default().fg(Color::Green))
    } else {
        Span::styled("○ reconnecting", Style::default().fg(Color::Yellow))
    };
    let status_line = Line::from(vec![
        Span::raw("Today "),
        Span::styled(
            format_human(today_secs),
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("  "),
        conn_span,
    ]);
    frame.render_widget(Paragraph::new(status_line), cols[1]);

    let tab_titles = [Tab::Today, Tab::Summary, Tab::Events]
        .iter()
        .enumerate()
        .map(|(i, t)| Line::from(format!("{}:{}", i + 1, t.title())))
        .collect::<Vec<_>>();
    let selected = match state.tab {
        Tab::Today => 0,
        Tab::Summary => 1,
        Tab::Events => 2,
    };
    let tabs = Tabs::new(tab_titles)
        .select(selected)
        .divider("|")
        .highlight_style(
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        );
    frame.render_widget(tabs, cols[2]);

    if let (Some(sys), Some(sys_area)) = (state.active_system(), system_area) {
        render_active_system_row(frame, sys_area, sys, now);
    }
}

fn format_countdown(secs: i64) -> String {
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

fn render_active_system_row(
    frame: &mut Frame,
    area: Rect,
    sys: &ActiveSystemState,
    now: DateTime<Utc>,
) {
    let (pill_label, pill_style) = match sys.kind {
        SystemPhaseKind::Work => (
            format!("[{} • WORK #{}]", sys.system, sys.round),
            Style::default()
                .fg(Color::Black)
                .bg(Color::Green)
                .add_modifier(Modifier::BOLD),
        ),
        SystemPhaseKind::Break => (
            format!("[{} • BREAK #{}]", sys.system, sys.round),
            Style::default()
                .fg(Color::Black)
                .bg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ),
    };

    let mut spans = vec![Span::styled(pill_label, pill_style), Span::raw(" ")];

    if sys.awaiting_advance {
        spans.push(Span::styled(
            "[DONE — press ] to advance]",
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ));
    } else if sys.paused {
        let timer = sys
            .remaining_secs(now)
            .map(format_countdown)
            .unwrap_or_else(|| format_hms(sys.elapsed_secs(now)));
        spans.push(Span::styled(
            format!("[PAUSED {timer}]"),
            Style::default()
                .fg(Color::Magenta)
                .add_modifier(Modifier::BOLD),
        ));
    } else if let Some(rem) = sys.remaining_secs(now) {
        spans.push(Span::styled(
            format!("{} left", format_countdown(rem)),
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ));
    } else {
        spans.push(Span::styled(
            format!("{} elapsed", format_hms(sys.elapsed_secs(now))),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ));
    }

    if let Some(ref next) = sys.next_phase {
        spans.push(Span::styled(
            format!("  → {next}"),
            Style::default().fg(Color::Gray),
        ));
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_banner(frame: &mut Frame, area: Rect, msg: &str, is_err: bool) {
    let style = if is_err {
        Style::default().fg(Color::White).bg(Color::Red)
    } else {
        Style::default().fg(Color::Black).bg(Color::Green)
    };
    frame.render_widget(Paragraph::new(format!(" {msg}")).style(style), area);
}

fn render_today(frame: &mut Frame, area: Rect, state: &AppState, now: DateTime<Utc>) {
    let title = if state.filter_query.is_empty() {
        " Today's Entries ".to_string()
    } else {
        format!(" Today's Entries (filter: {}) ", state.filter_query)
    };
    let block = Block::default().borders(Borders::ALL).title(title);

    let entries = state.filtered_today_entries();
    if entries.is_empty() {
        let msg = if state.snapshot.is_none() {
            "Connecting to daemon..."
        } else if !state.filter_query.is_empty() {
            "No entries match current filter (press Esc to clear)"
        } else {
            "No entries recorded today. Press 'n' to start tracking."
        };
        let empty = Paragraph::new(msg)
            .block(block)
            .style(Style::default().fg(Color::DarkGray));
        frame.render_widget(empty, area);
        return;
    }

    let header = Row::new(["Start", "End", "Duration", "Project", "Tags", "Note"])
        .style(
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )
        .bottom_margin(1);

    let rows = entries.iter().map(|entry| {
        let start = entry
            .started_at
            .with_timezone(&Local)
            .format("%H:%M:%S")
            .to_string();
        let end = entry.ended_at.map_or_else(
            || "running".to_string(),
            |t| t.with_timezone(&Local).format("%H:%M:%S").to_string(),
        );
        let dur = format_hms(entry.duration_secs(now));
        let tags = entry.tags.join(", ");
        let note = entry.note.as_deref().unwrap_or("").to_string();
        let row_style = if entry.ended_at.is_none() {
            Style::default().fg(Color::Green)
        } else {
            Style::default()
        };
        Row::new(vec![
            Cell::from(start),
            Cell::from(end),
            Cell::from(dur),
            Cell::from(entry.project.clone()),
            Cell::from(tags),
            Cell::from(note),
        ])
        .style(row_style)
    });

    let widths = [
        Constraint::Length(9),
        Constraint::Length(9),
        Constraint::Length(9),
        Constraint::Percentage(24),
        Constraint::Percentage(20),
        Constraint::Min(12),
    ];

    let table = Table::new(rows, widths)
        .header(header)
        .block(block)
        .row_highlight_style(
            Style::default()
                .bg(Color::DarkGray)
                .add_modifier(Modifier::BOLD),
        );

    let mut table_state = TableState::default();
    table_state.select(Some(state.selected_idx.min(entries.len() - 1)));
    frame.render_stateful_widget(table, area, &mut table_state);
}

fn render_summary(frame: &mut Frame, area: Rect, state: &AppState) {
    let block = Block::default().borders(Borders::ALL).title(" Summary ");
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(2), Constraint::Min(3)])
        .split(inner);

    let period_line = Line::from(vec![
        Span::raw("Period: "),
        period_span(SummaryPeriod::Today, state.period, "[d] Today"),
        Span::raw("  "),
        period_span(SummaryPeriod::Week, state.period, "[w] Week"),
        Span::raw("  "),
        period_span(SummaryPeriod::Month, state.period, "[m] Month"),
        Span::raw("   Total: "),
        Span::styled(
            state
                .summary
                .as_ref()
                .map_or_else(|| "0s".to_string(), |r| format_human(r.total_secs)),
            Style::default().add_modifier(Modifier::BOLD),
        ),
    ]);
    frame.render_widget(Paragraph::new(period_line), chunks[0]);

    let Some(report) = &state.summary else {
        frame.render_widget(
            Paragraph::new("Loading summary...").style(Style::default().fg(Color::DarkGray)),
            chunks[1],
        );
        return;
    };

    if report.buckets.is_empty() {
        frame.render_widget(
            Paragraph::new("No entries in this period.")
                .style(Style::default().fg(Color::DarkGray)),
            chunks[1],
        );
        return;
    }

    let header = Row::new(["Project", "Time", "Rounded", "%", "Count", "Bar"])
        .style(
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )
        .bottom_margin(1);

    let total = report.total_secs.max(1) as f64;
    let rows = report.buckets.iter().map(|b| {
        let pct = (b.total_secs as f64 / total) * 100.0;
        let bar_len = ((pct / 100.0) * 16.0).round() as usize;
        let bar = "█".repeat(bar_len.min(16));
        Row::new(vec![
            Cell::from(b.key.clone()),
            Cell::from(format_human(b.total_secs)),
            Cell::from(format_human(b.rounded_secs)),
            Cell::from(format!("{pct:5.1}%")),
            Cell::from(b.entry_count.to_string()),
            Cell::from(bar).style(Style::default().fg(Color::Cyan)),
        ])
    });

    let widths = [
        Constraint::Percentage(28),
        Constraint::Length(12),
        Constraint::Length(12),
        Constraint::Length(7),
        Constraint::Length(6),
        Constraint::Min(16),
    ];

    let table = Table::new(rows, widths).header(header).row_highlight_style(
        Style::default()
            .bg(Color::DarkGray)
            .add_modifier(Modifier::BOLD),
    );
    let mut table_state = TableState::default();
    table_state.select(Some(state.selected_idx.min(report.buckets.len() - 1)));
    frame.render_stateful_widget(table, chunks[1], &mut table_state);
}

fn period_span(target: SummaryPeriod, active: SummaryPeriod, label: &'static str) -> Span<'static> {
    if target == active {
        Span::styled(
            label,
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        Span::styled(label, Style::default().fg(Color::Gray))
    }
}

fn render_events(frame: &mut Frame, area: Rect, state: &AppState) {
    let block = Block::default()
        .borders(Borders::ALL)
        .title(" Live Events (newest first) ");

    if state.events.is_empty() {
        frame.render_widget(
            Paragraph::new("Waiting for daemon events...")
                .block(block)
                .style(Style::default().fg(Color::DarkGray)),
            area,
        );
        return;
    }

    let header = Row::new(["Time", "Type", "Source", "Payload"])
        .style(
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )
        .bottom_margin(1);

    let rows = state.events.iter().map(|ev| {
        let ts = ev.ts.with_timezone(&Local).format("%H:%M:%S").to_string();
        let preview = compact_payload(&ev.payload, 72);
        Row::new(vec![
            Cell::from(ts),
            Cell::from(ev.event_type.clone()),
            Cell::from(ev.source.clone()),
            Cell::from(preview),
        ])
    });

    let widths = [
        Constraint::Length(9),
        Constraint::Length(18),
        Constraint::Length(12),
        Constraint::Min(20),
    ];

    let table = Table::new(rows, widths)
        .header(header)
        .block(block)
        .row_highlight_style(
            Style::default()
                .bg(Color::DarkGray)
                .add_modifier(Modifier::BOLD),
        );
    let mut table_state = TableState::default();
    table_state.select(Some(state.selected_idx.min(state.events.len() - 1)));
    frame.render_stateful_widget(table, area, &mut table_state);
}

fn compact_payload(value: &serde_json::Value, max_chars: usize) -> String {
    let raw = if value.is_null() {
        String::new()
    } else {
        value.to_string()
    };
    if raw.chars().count() <= max_chars {
        raw
    } else {
        let truncated: String = raw.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{truncated}…")
    }
}

fn render_footer(frame: &mut Frame, area: Rect, state: &AppState) {
    let hints = match state.tab {
        Tab::Today => {
            " q:quit  1-3/Tab:tabs  j/k:move  n:start  s:switch  Space:stop  e:edit  x:del  p:system  P:pause  ]:skip  S:stop-sys  /:filter  ?:help"
        }
        Tab::Summary => {
            " q:quit  1-3/Tab:tabs  d/w/m:period  p:system  P:pause  ]:skip  S:stop-sys  r:reload  ?:help"
        }
        Tab::Events => {
            " q:quit  1-3/Tab:tabs  j/k:move  p:system  P:pause  ]:skip  S:stop-sys  r:reload  ?:help"
        }
    };
    frame.render_widget(
        Paragraph::new(hints).style(Style::default().fg(Color::DarkGray)),
        area,
    );
}

fn render_modal(frame: &mut Frame, area: Rect, state: &AppState) {
    let popup = centered_rect(64, 14, area);
    frame.render_widget(Clear, popup);

    match &state.modal {
        Modal::None => {}
        Modal::StartOrSwitch {
            mode,
            project,
            tags,
            note,
            active_field,
        } => {
            let title = match mode {
                StartMode::Start => " Start Timer ",
                StartMode::Switch => " Switch Timer ",
            };
            render_form_popup(frame, popup, title, project, tags, note, *active_field);
        }
        Modal::EditEntry {
            project,
            tags,
            note,
            active_field,
            ..
        } => {
            render_form_popup(
                frame,
                popup,
                " Edit Entry ",
                project,
                tags,
                note,
                *active_field,
            );
        }
        Modal::ConfirmDelete { project, .. } => {
            let small = centered_rect(52, 7, area);
            frame.render_widget(Clear, small);
            let block = Block::default()
                .borders(Borders::ALL)
                .title(" Confirm Delete ")
                .border_style(Style::default().fg(Color::Red));
            let text = vec![
                Line::from(""),
                Line::from(format!("Delete entry for '{project}'?")),
                Line::from(""),
                Line::from(Span::styled(
                    "[y] Yes   [n / Esc] Cancel",
                    Style::default().fg(Color::Yellow),
                )),
            ];
            frame.render_widget(
                Paragraph::new(text).block(block).wrap(Wrap { trim: true }),
                small,
            );
        }
        Modal::Filter { query } => {
            let small = centered_rect(54, 7, area);
            frame.render_widget(Clear, small);
            let block = Block::default()
                .borders(Borders::ALL)
                .title(" Filter Entries ")
                .border_style(Style::default().fg(Color::Cyan));
            let text = vec![
                Line::from("Match project, tag, or note:"),
                Line::from(Span::styled(
                    format!("> {query}_"),
                    Style::default()
                        .fg(Color::White)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from(""),
                Line::from(Span::styled(
                    "Enter: apply   Esc: cancel",
                    Style::default().fg(Color::DarkGray),
                )),
            ];
            frame.render_widget(Paragraph::new(text).block(block), small);
        }
        Modal::SystemPicker {
            selected_idx,
            project,
            editing_project,
        } => {
            render_system_picker_modal(
                frame,
                area,
                state,
                *selected_idx,
                project,
                *editing_project,
            );
        }
        Modal::Help => {
            let help_rect = centered_rect(68, 22, area);
            frame.render_widget(Clear, help_rect);
            let block = Block::default()
                .borders(Borders::ALL)
                .title(" Help — Keybindings ")
                .border_style(Style::default().fg(Color::Cyan));
            let lines = vec![
                Line::from("1 / 2 / 3 / Tab     Switch tabs (Today / Summary / Events)"),
                Line::from("j / k / Up / Down   Move selection"),
                Line::from("n / s               Start new timer / Switch active timer"),
                Line::from("Space               Stop running timer (or Start if idle)"),
                Line::from("Enter               Resume/Switch selected entry"),
                Line::from("e / x               Edit / Delete selected entry"),
                Line::from("p                   Open time system picker"),
                Line::from("P                   Pause / Resume active time system"),
                Line::from("] / >               Skip / Advance time system phase"),
                Line::from("S                   Stop active time system"),
                Line::from("/ / Esc             Filter entries / Clear filter or banner"),
                Line::from("d / w / m           Today / Week / Month (Summary tab)"),
                Line::from("r                   Reload init.lua"),
                Line::from("? / q / Ctrl-C      Toggle help / Quit"),
                Line::from(""),
                Line::from(Span::styled(
                    "Press Esc, Enter, q, or ? to close",
                    Style::default().fg(Color::DarkGray),
                )),
            ];
            frame.render_widget(Paragraph::new(lines).block(block), help_rect);
        }
    }
}

fn render_system_picker_modal(
    frame: &mut Frame,
    area: Rect,
    state: &AppState,
    selected_idx: usize,
    project: &str,
    editing_project: bool,
) {
    let picker_rect = centered_rect(72, 16, area);
    frame.render_widget(Clear, picker_rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .title(" Time Systems ")
        .border_style(Style::default().fg(Color::Cyan));
    let inner = block.inner(picker_rect);
    frame.render_widget(block, picker_rect);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(3),
            Constraint::Length(2),
            Constraint::Length(1),
        ])
        .split(inner);

    let systems = state.available_systems();
    if systems.is_empty() {
        frame.render_widget(
            Paragraph::new("No time systems available.")
                .style(Style::default().fg(Color::DarkGray)),
            chunks[0],
        );
    } else {
        let lines: Vec<Line> = systems
            .iter()
            .enumerate()
            .map(|(i, sys)| {
                let is_sel = i == selected_idx;
                let prefix = if is_sel { "▸ " } else { "  " };
                let def_mark = if sys.is_default { "*" } else { " " };
                let phases = sys.phases.join("/");
                let desc = sys.description.as_deref().unwrap_or("");
                let row_style = if is_sel && !editing_project {
                    Style::default()
                        .fg(Color::Black)
                        .bg(Color::Cyan)
                        .add_modifier(Modifier::BOLD)
                } else if is_sel {
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(Color::White)
                };
                Line::from(Span::styled(
                    format!("{prefix}{def_mark} {:<12} [{phases}]  {desc}", sys.name),
                    row_style,
                ))
            })
            .collect();
        frame.render_widget(Paragraph::new(lines), chunks[0]);
    }

    let proj_label_style = if editing_project {
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::Gray)
    };
    let cursor = if editing_project { "_" } else { "" };
    let proj_line = Line::from(vec![
        Span::styled("Project: ", proj_label_style),
        Span::raw(format!("{project}{cursor}")),
    ]);
    frame.render_widget(Paragraph::new(vec![Line::from(""), proj_line]), chunks[1]);

    frame.render_widget(
        Paragraph::new("j/k:select  Tab:edit project  Enter:start  Esc:cancel")
            .style(Style::default().fg(Color::DarkGray)),
        chunks[2],
    );
}

fn render_form_popup(
    frame: &mut Frame,
    area: Rect,
    title: &str,
    project: &str,
    tags: &str,
    note: &str,
    active_field: u8,
) {
    let block = Block::default()
        .borders(Borders::ALL)
        .title(title)
        .border_style(Style::default().fg(Color::Cyan));

    let field_line = |label: &str, value: &str, idx: u8| {
        let active = active_field == idx;
        let label_style = if active {
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::Gray)
        };
        let cursor = if active { "_" } else { "" };
        Line::from(vec![
            Span::styled(format!("{label:<10}"), label_style),
            Span::raw(format!("{value}{cursor}")),
        ])
    };

    let lines = vec![
        Line::from(""),
        field_line("Project:", project, 0),
        Line::from(""),
        field_line("Tags:", tags, 1),
        Line::from(""),
        field_line("Note:", note, 2),
        Line::from(""),
        Line::from(Span::styled(
            "Tab/Up/Down: next field   Enter: submit   Esc: cancel",
            Style::default().fg(Color::DarkGray),
        )),
    ];

    frame.render_widget(Paragraph::new(lines).block(block), area);
}

fn centered_rect(width: u16, height: u16, area: Rect) -> Rect {
    let w = width.min(area.width);
    let h = height.min(area.height);
    let x = area.x + (area.width.saturating_sub(w)) / 2;
    let y = area.y + (area.height.saturating_sub(h)) / 2;
    Rect::new(x, y, w, h)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use qp_core::protocol::EventEnvelope;
    use qp_core::types::{
        DaemonInfo, LuaStatus, RoundingMode, StatusResponse, SummaryBucket, SummaryGroupBy,
        SummaryReport, TimeEntry, UiSnapshot,
    };
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;
    use serde_json::json;

    use crate::state::{reduce, TuiAction};

    fn buffer_text(terminal: &Terminal<TestBackend>) -> String {
        let buf = terminal.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    fn populated_state() -> (AppState, DateTime<Utc>) {
        let started_at = Utc.with_ymd_and_hms(2026, 12, 22, 10, 0, 0).unwrap();
        let now = Utc.with_ymd_and_hms(2026, 12, 22, 11, 2, 3).unwrap();
        let running = TimeEntry {
            id: "e1".to_string(),
            project: "acme/api".to_string(),
            tags: vec!["rust".to_string()],
            note: Some("tui work".to_string()),
            started_at,
            ended_at: None,
            meta: serde_json::Map::new(),
        };
        let snap = UiSnapshot {
            status: StatusResponse {
                running: Some(running.clone()),
                elapsed_secs: Some(3723),
                today_total_secs: 3723,
                daemon: DaemonInfo {
                    version: "0.1.0".to_string(),
                    pid: 42,
                    uptime_secs: 10,
                    socket_path: "/tmp/qp.sock".to_string(),
                    config_path: "/tmp/init.lua".to_string(),
                    http_bind: None,
                },
                active_system: None,
            },
            today_entries: vec![running],
            recent_projects: vec!["acme/api".to_string()],
            lua: LuaStatus {
                loaded: true,
                config_path: "/tmp/init.lua".to_string(),
                last_reload_at: None,
                last_error: None,
                hook_count: 0,
                timer_count: 0,
            },
            active_system: None,
            available_systems: Vec::new(),
        };
        let mut state = AppState::new();
        reduce(&mut state, TuiAction::SnapshotLoaded(Box::new(snap)));
        reduce(
            &mut state,
            TuiAction::SummaryLoaded(SummaryReport {
                from: None,
                to: Some(now),
                group_by: SummaryGroupBy::Project,
                rounding: RoundingMode::None,
                total_secs: 3723,
                rounded_total_secs: 3723,
                buckets: vec![SummaryBucket {
                    key: "acme/api".to_string(),
                    total_secs: 3723,
                    rounded_secs: 3723,
                    entry_count: 1,
                }],
            }),
        );
        reduce(
            &mut state,
            TuiAction::DaemonEvent(EventEnvelope::new(
                "entry.started",
                "cli",
                json!({ "project": "acme/api" }),
            )),
        );
        (state, now)
    }

    #[test]
    fn renders_today_tab_and_active_banner() {
        let (state, now) = populated_state();
        let backend = TestBackend::new(110, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| render(f, &state, now)).unwrap();

        let text = buffer_text(&terminal);
        assert!(text.contains("acme/api"));
        assert!(text.contains("01:02:03"));
        assert!(text.contains("1:Today"));
        assert!(text.contains("2:Summary"));
        assert!(text.contains("3:Events"));
    }

    #[test]
    fn renders_summary_and_events_tabs() {
        let (mut state, now) = populated_state();
        let backend = TestBackend::new(110, 24);
        let mut terminal = Terminal::new(backend).unwrap();

        state.tab = Tab::Summary;
        terminal.draw(|f| render(f, &state, now)).unwrap();
        let summary_text = buffer_text(&terminal);
        assert!(summary_text.contains("[d] Today"));
        assert!(summary_text.contains("100.0%"));

        state.tab = Tab::Events;
        terminal.draw(|f| render(f, &state, now)).unwrap();
        let events_text = buffer_text(&terminal);
        assert!(events_text.contains("entry.started"));
        assert!(events_text.contains("Live Events"));
    }

    #[test]
    fn renders_start_and_help_modals() {
        let (mut state, now) = populated_state();
        let backend = TestBackend::new(110, 24);
        let mut terminal = Terminal::new(backend).unwrap();

        reduce(
            &mut state,
            TuiAction::Key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE)),
        );
        terminal.draw(|f| render(f, &state, now)).unwrap();
        let start_text = buffer_text(&terminal);
        assert!(start_text.contains("Start Timer"));
        assert!(start_text.contains("Project:"));

        state.modal = Modal::Help;
        terminal.draw(|f| render(f, &state, now)).unwrap();
        let help_text = buffer_text(&terminal);
        assert!(help_text.contains("Help — Keybindings"));
    }
    #[test]
    fn renders_active_system_work_break_and_picker_modal() {
        use qp_core::types::{ActiveSystemState, SystemSummary};

        let (mut state, now) = populated_state();
        let backend = TestBackend::new(110, 24);
        let mut terminal = Terminal::new(backend).unwrap();

        // Active 30-30 Work phase
        let sys_work = ActiveSystemState {
            system: "30-30".to_string(),
            phase: "work".to_string(),
            kind: SystemPhaseKind::Work,
            round: 1,
            started_at: now - chrono::Duration::minutes(5),
            ends_at: Some(now + chrono::Duration::minutes(25)),
            paused: false,
            paused_remaining_secs: None,
            next_phase: Some("break".to_string()),
            awaiting_advance: false,
            project: Some("acme/api".to_string()),
        };
        state.snapshot.as_mut().unwrap().active_system = Some(sys_work);
        state.snapshot.as_mut().unwrap().available_systems = vec![
            SystemSummary {
                name: "30-30".to_string(),
                description: Some("30m focus / 30m break".to_string()),
                is_default: true,
                phases: vec!["work".to_string(), "break".to_string()],
            },
            SystemSummary {
                name: "pomodoro".to_string(),
                description: Some("25m focus / 5m break".to_string()),
                is_default: false,
                phases: vec!["work".to_string(), "short_break".to_string()],
            },
        ];

        terminal.draw(|f| render(f, &state, now)).unwrap();
        let work_text = buffer_text(&terminal);
        assert!(work_text.contains("[30-30 • WORK #1]"));
        assert!(work_text.contains("25:00 left"));
        assert!(work_text.contains("→ break"));

        // Switch to Break phase
        let sys_break = ActiveSystemState {
            system: "30-30".to_string(),
            phase: "break".to_string(),
            kind: SystemPhaseKind::Break,
            round: 1,
            started_at: now,
            ends_at: Some(now + chrono::Duration::minutes(30)),
            paused: false,
            paused_remaining_secs: None,
            next_phase: Some("work".to_string()),
            awaiting_advance: false,
            project: Some("acme/api".to_string()),
        };
        state.snapshot.as_mut().unwrap().active_system = Some(sys_break);
        terminal.draw(|f| render(f, &state, now)).unwrap();
        let break_text = buffer_text(&terminal);
        assert!(break_text.contains("[30-30 • BREAK #1]"));
        assert!(break_text.contains("30:00 left"));

        // Render SystemPicker modal
        state.modal = Modal::SystemPicker {
            selected_idx: 0,
            project: "acme/api".to_string(),
            editing_project: false,
        };
        terminal.draw(|f| render(f, &state, now)).unwrap();
        let picker_text = buffer_text(&terminal);
        assert!(picker_text.contains("Time Systems"));
        assert!(picker_text.contains("30-30"));
        assert!(picker_text.contains("pomodoro"));
        assert!(picker_text.contains("Project: acme/api"));
    }
}
