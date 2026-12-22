// SPDX-License-Identifier: GPL-3.0-only

use std::path::PathBuf;

use chrono::{DateTime, Duration, Local, NaiveDate, NaiveTime, TimeZone, Utc};
use clap::{Args, Parser, Subcommand, ValueEnum};
use qp_core::types::{ExportFormat, RoundingMode, SummaryGroupBy};
use qp_core::QpError;

#[derive(Debug, Parser)]
#[command(
    name = "qp",
    version,
    about = "Quarter Passed — local-first, Lua-configurable time tracker"
)]
pub struct Cli {
    /// Path to the daemon Unix socket
    #[arg(long, global = true, value_name = "PATH")]
    pub socket: Option<PathBuf>,

    /// Path to init.lua configuration file
    #[arg(long, global = true, value_name = "PATH")]
    pub config: Option<PathBuf>,

    /// Path to data directory (containing quarter-passed.db)
    #[arg(long, global = true, value_name = "PATH")]
    pub data_dir: Option<PathBuf>,

    /// Do not automatically start the daemon if it is not running
    #[arg(long, global = true)]
    pub no_autostart: bool,

    /// Output machine-readable JSON
    #[arg(long, global = true)]
    pub json: bool,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Start a new time entry
    Start(StartArgs),
    /// Stop the currently running time entry
    Stop(StopArgs),
    /// Stop any running entry and start a new one
    Switch(SwitchArgs),
    /// Show current timer status
    Status(StatusArgs),
    /// List recorded time entries
    Log(LogArgs),
    /// Edit an existing time entry
    Edit(EditArgs),
    /// Delete a time entry
    Delete(DeleteArgs),
    /// Summarize recorded time entries
    Report(ReportArgs),
    /// Export time entries to JSON or CSV
    Export(ExportArgs),
    /// Emit a custom event to the daemon event bus
    Emit(EmitArgs),
    /// Stream live events from the daemon
    Watch(WatchArgs),
    /// Hot-reload init.lua in the running daemon
    Reload,
    /// Manage time systems (30-30, pomodoro, flowtime, etc.)
    System(SystemArgs),
    /// Launch the interactive terminal UI
    Tui,
    /// Run or start the background daemon
    Daemon(DaemonArgs),
    /// Manage the OS user service (launchd / systemd)
    Service {
        #[command(subcommand)]
        action: ServiceAction,
    },
    /// Inspect, initialize, or validate init.lua
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
}

#[derive(Debug, Args)]
pub struct StartArgs {
    /// Project name (e.g. acme/api)
    pub project: String,

    /// Tag(s) to attach (repeatable)
    #[arg(short = 't', long = "tag", value_name = "TAG")]
    pub tags: Vec<String>,

    /// Optional note
    #[arg(short = 'm', long = "note", value_name = "NOTE")]
    pub note: Option<String>,

    /// Metadata key=value pair (repeatable)
    #[arg(long = "meta", value_name = "K=V")]
    pub meta: Vec<String>,

    /// Override start timestamp (RFC3339)
    #[arg(long = "at", value_name = "RFC3339")]
    pub at: Option<String>,

    /// Auto-stop any currently running entry before starting
    #[arg(long)]
    pub force: bool,
}

#[derive(Debug, Args)]
pub struct StopArgs {
    /// Optional note to set on the stopped entry
    #[arg(short = 'm', long = "note", value_name = "NOTE")]
    pub note: Option<String>,

    /// Override stop timestamp (RFC3339)
    #[arg(long = "at", value_name = "RFC3339")]
    pub at: Option<String>,

    /// Optional stop reason
    #[arg(long = "reason", value_name = "REASON")]
    pub reason: Option<String>,
}

#[derive(Debug, Args)]
pub struct SwitchArgs {
    /// Project name (e.g. acme/web)
    pub project: String,

    /// Tag(s) to attach (repeatable)
    #[arg(short = 't', long = "tag", value_name = "TAG")]
    pub tags: Vec<String>,

    /// Optional note
    #[arg(short = 'm', long = "note", value_name = "NOTE")]
    pub note: Option<String>,

    /// Metadata key=value pair (repeatable)
    #[arg(long = "meta", value_name = "K=V")]
    pub meta: Vec<String>,

    /// Override switch timestamp (RFC3339)
    #[arg(long = "at", value_name = "RFC3339")]
    pub at: Option<String>,
}

#[derive(Debug, Args)]
pub struct StatusArgs {
    /// Custom format template ({project}, {elapsed}, {elapsed_secs}, {tags}, {note}, {state})
    #[arg(long, value_name = "TEMPLATE")]
    pub format: Option<String>,
}

#[derive(Debug, Args)]
pub struct LogArgs {
    /// Start of date range (today, yesterday, <N>d, YYYY-MM-DD, or RFC3339)
    #[arg(long, value_name = "DATE_OR_REL")]
    pub from: Option<String>,

    /// End of date range (today, yesterday, <N>d, YYYY-MM-DD, or RFC3339)
    #[arg(long, value_name = "DATE_OR_REL")]
    pub to: Option<String>,

    /// Filter by exact project name
    #[arg(long, value_name = "PROJ")]
    pub project: Option<String>,

    /// Filter by tag
    #[arg(long, value_name = "TAG")]
    pub tag: Option<String>,

    /// Maximum number of entries to return
    #[arg(long, value_name = "N")]
    pub limit: Option<usize>,
}

#[derive(Debug, Args)]
pub struct EditArgs {
    /// Entry ID (ULID)
    pub id: String,

    /// Update project name
    #[arg(long, value_name = "PROJ")]
    pub project: Option<String>,

    /// Replace tags (repeatable)
    #[arg(short = 't', long = "tag", value_name = "TAG")]
    pub tags: Vec<String>,

    /// Clear all tags
    #[arg(long)]
    pub clear_tags: bool,

    /// Update note
    #[arg(short = 'm', long = "note", value_name = "NOTE")]
    pub note: Option<String>,

    /// Clear note
    #[arg(long)]
    pub clear_note: bool,

    /// Update start timestamp (RFC3339)
    #[arg(long, value_name = "RFC3339")]
    pub started: Option<String>,

    /// Update end timestamp (RFC3339)
    #[arg(long, value_name = "RFC3339")]
    pub ended: Option<String>,

    /// Merge metadata key=value pair (repeatable)
    #[arg(long = "meta", value_name = "K=V")]
    pub meta: Vec<String>,
}

#[derive(Debug, Args)]
pub struct DeleteArgs {
    /// Entry ID (ULID)
    pub id: String,

    /// Skip confirmation prompt
    #[arg(long)]
    pub yes: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum PeriodArg {
    Today,
    Week,
    Month,
    All,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum GroupByArg {
    Project,
    Tag,
    Day,
}

impl From<GroupByArg> for SummaryGroupBy {
    fn from(value: GroupByArg) -> Self {
        match value {
            GroupByArg::Project => SummaryGroupBy::Project,
            GroupByArg::Tag => SummaryGroupBy::Tag,
            GroupByArg::Day => SummaryGroupBy::Day,
        }
    }
}

#[derive(Debug, Args)]
pub struct ReportArgs {
    /// Predefined time period
    #[arg(long, value_enum)]
    pub period: Option<PeriodArg>,

    /// Start of date range (today, yesterday, <N>d, YYYY-MM-DD, or RFC3339)
    #[arg(long, value_name = "DATE")]
    pub from: Option<String>,

    /// End of date range (today, yesterday, <N>d, YYYY-MM-DD, or RFC3339)
    #[arg(long, value_name = "DATE")]
    pub to: Option<String>,

    /// Filter by exact project name
    #[arg(long, value_name = "PROJ")]
    pub project: Option<String>,

    /// Filter by tag
    #[arg(long, value_name = "TAG")]
    pub tag: Option<String>,

    /// Grouping dimension
    #[arg(long = "by", value_enum, default_value_t = GroupByArg::Project)]
    pub by: GroupByArg,

    /// Duration rounding mode (none, 6m, 15m, ...)
    #[arg(long, value_name = "MODE")]
    pub rounding: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ExportFormatArg {
    Json,
    Csv,
}

impl From<ExportFormatArg> for ExportFormat {
    fn from(value: ExportFormatArg) -> Self {
        match value {
            ExportFormatArg::Json => ExportFormat::Json,
            ExportFormatArg::Csv => ExportFormat::Csv,
        }
    }
}

#[derive(Debug, Args)]
pub struct ExportArgs {
    /// Output format
    #[arg(long, value_enum)]
    pub format: ExportFormatArg,

    /// Start of date range (today, yesterday, <N>d, YYYY-MM-DD, or RFC3339)
    #[arg(long, value_name = "DATE")]
    pub from: Option<String>,

    /// End of date range (today, yesterday, <N>d, YYYY-MM-DD, or RFC3339)
    #[arg(long, value_name = "DATE")]
    pub to: Option<String>,

    /// Filter by exact project name
    #[arg(long, value_name = "PROJ")]
    pub project: Option<String>,

    /// Filter by tag
    #[arg(long, value_name = "TAG")]
    pub tag: Option<String>,

    /// Write output to file instead of stdout
    #[arg(long, value_name = "PATH")]
    pub out: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct EmitArgs {
    /// Event type (e.g. ext.git.checkout)
    pub event_type: String,

    /// JSON payload (defaults to {})
    pub payload_json: Option<String>,

    /// Event source identifier
    #[arg(long, default_value = "cli")]
    pub source: String,
}

#[derive(Debug, Args)]
pub struct WatchArgs {
    /// Comma-separated event glob patterns (default: *)
    #[arg(long, value_name = "GLOB_LIST", default_value = "*")]
    pub events: String,
}

#[derive(Debug, Args)]
pub struct DaemonArgs {
    /// Run in the foreground instead of detaching
    #[arg(long)]
    pub foreground: bool,
}
#[derive(Debug, Args)]
pub struct SystemArgs {
    #[command(subcommand)]
    pub command: SystemCommand,
}

#[derive(Debug, Subcommand)]
pub enum SystemCommand {
    /// List available time systems
    List,
    /// Start a time system
    Start {
        /// Time system name (defaults to configured default or 30-30)
        name: Option<String>,
        /// Optional project name (can also be passed via -p/--project)
        project: Option<String>,
        /// Project name to track during work phases
        #[arg(short = 'p', long = "project", value_name = "PROJECT")]
        project_flag: Option<String>,
        /// Tag(s) to attach to work phase entries (repeatable)
        #[arg(short = 't', long = "tag", value_name = "TAG")]
        tags: Vec<String>,
        /// Optional note for work phase entries
        #[arg(short = 'm', long = "note", value_name = "NOTE")]
        note: Option<String>,
    },
    /// Show active time system status
    Status,
    /// Skip or advance to the next phase
    Skip,
    /// Pause the active time system
    Pause,
    /// Resume the paused time system
    Resume,
    /// Stop the active time system
    Stop,
}

#[derive(Debug, Subcommand)]
pub enum ServiceAction {
    /// Install and enable the user service
    Install,
    /// Disable and remove the user service
    Uninstall,
    /// Show user service and daemon status
    Status,
}

#[derive(Debug, Subcommand)]
pub enum ConfigAction {
    /// Print the resolved config file path
    Path,
    /// Write a starter init.lua if missing
    Init {
        /// Overwrite existing init.lua
        #[arg(long)]
        force: bool,
    },
    /// Validate init.lua syntax and setup without starting the daemon
    Check,
}

pub fn parse_meta_kv(
    items: &[String],
) -> Result<serde_json::Map<String, serde_json::Value>, QpError> {
    let mut map = serde_json::Map::new();
    for item in items {
        let Some((k, v)) = item.split_once('=') else {
            return Err(QpError::InvalidInput(format!(
                "invalid --meta '{item}': expected KEY=VALUE"
            )));
        };
        if k.trim().is_empty() {
            return Err(QpError::InvalidInput(format!(
                "invalid --meta '{item}': key cannot be empty"
            )));
        }
        map.insert(
            k.trim().to_string(),
            serde_json::Value::String(v.to_string()),
        );
    }
    Ok(map)
}

pub fn parse_rfc3339(s: &str) -> Result<DateTime<Utc>, QpError> {
    DateTime::parse_from_rfc3339(s.trim())
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|e| QpError::InvalidInput(format!("invalid RFC3339 timestamp '{s}': {e}")))
}

pub fn parse_rounding_opt(s: Option<&str>) -> Result<Option<RoundingMode>, QpError> {
    s.map(|raw| raw.parse::<RoundingMode>()).transpose()
}

pub fn parse_date_or_rel(
    s: &str,
    now: DateTime<Local>,
    is_end: bool,
) -> Result<DateTime<Utc>, QpError> {
    let trimmed = s.trim();
    if trimmed.eq_ignore_ascii_case("today") {
        let date = now.date_naive();
        return local_day_boundary(date, is_end);
    }
    if trimmed.eq_ignore_ascii_case("yesterday") {
        let date = now.date_naive() - Duration::days(1);
        return local_day_boundary(date, is_end);
    }
    if let Some(days_str) = trimmed.strip_suffix('d') {
        if !days_str.is_empty() && days_str.bytes().all(|b| b.is_ascii_digit()) {
            let days: i64 = days_str.parse().map_err(|_| {
                QpError::InvalidInput(format!("invalid relative day count '{trimmed}'"))
            })?;
            return Ok((now - Duration::days(days)).with_timezone(&Utc));
        }
    }
    if let Ok(date) = NaiveDate::parse_from_str(trimmed, "%Y-%m-%d") {
        return local_day_boundary(date, is_end);
    }
    parse_rfc3339(trimmed).map_err(|_| {
        QpError::InvalidInput(format!(
            "invalid date '{trimmed}': expected today, yesterday, <N>d, YYYY-MM-DD, or RFC3339"
        ))
    })
}

pub type DateRange = (Option<DateTime<Utc>>, Option<DateTime<Utc>>);

pub fn resolve_period_range(
    period: Option<PeriodArg>,
    from_raw: Option<&str>,
    to_raw: Option<&str>,
    now: DateTime<Local>,
) -> Result<DateRange, QpError> {
    let (default_from, default_to) = match period {
        Some(PeriodArg::Today) => (
            Some(local_day_boundary(now.date_naive(), false)?),
            Some(local_day_boundary(now.date_naive(), true)?),
        ),
        Some(PeriodArg::Week) => {
            use chrono::Datelike;
            let days_from_mon = i64::from(now.date_naive().weekday().num_days_from_monday());
            let monday = now.date_naive() - Duration::days(days_from_mon);
            (
                Some(local_day_boundary(monday, false)?),
                Some(local_day_boundary(now.date_naive(), true)?),
            )
        }
        Some(PeriodArg::Month) => {
            use chrono::Datelike;
            let first = now
                .date_naive()
                .with_day(1)
                .ok_or_else(|| QpError::InvalidInput("invalid current month".to_string()))?;
            (
                Some(local_day_boundary(first, false)?),
                Some(local_day_boundary(now.date_naive(), true)?),
            )
        }
        Some(PeriodArg::All) | None => (None, None),
    };

    let from = match from_raw {
        Some(raw) => Some(parse_date_or_rel(raw, now, false)?),
        None => default_from,
    };
    let to = match to_raw {
        Some(raw) => Some(parse_date_or_rel(raw, now, true)?),
        None => default_to,
    };
    Ok((from, to))
}

fn local_day_boundary(date: NaiveDate, is_end: bool) -> Result<DateTime<Utc>, QpError> {
    let time = if is_end {
        NaiveTime::from_hms_opt(23, 59, 59).expect("valid time")
    } else {
        NaiveTime::from_hms_opt(0, 0, 0).expect("valid time")
    };
    let naive = date.and_time(time);
    let local_dt = Local
        .from_local_datetime(&naive)
        .earliest()
        .or_else(|| Local.from_local_datetime(&naive).latest())
        .ok_or_else(|| QpError::InvalidInput(format!("ambiguous or invalid local date {date}")))?;
    Ok(local_dt.with_timezone(&Utc))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_date_or_rel_variants() {
        let now = Local::now();
        let today_start = parse_date_or_rel("today", now, false).unwrap();
        let today_end = parse_date_or_rel("today", now, true).unwrap();
        assert!(today_start < today_end);

        let yest_start = parse_date_or_rel("yesterday", now, false).unwrap();
        assert!(yest_start < today_start);

        let seven_days = parse_date_or_rel("7d", now, false).unwrap();
        assert!(seven_days < now.with_timezone(&Utc));

        let exact = parse_date_or_rel("2026-12-22", now, false).unwrap();
        let exact_end = parse_date_or_rel("2026-12-22", now, true).unwrap();
        assert!(exact < exact_end);

        let rfc = parse_date_or_rel("2026-12-22T10:00:00Z", now, false).unwrap();
        assert_eq!(rfc.to_rfc3339(), "2026-12-22T10:00:00+00:00");

        assert!(parse_date_or_rel("not-a-date", now, false).is_err());
    }

    #[test]
    fn parses_meta_kv_pairs() {
        let map = parse_meta_kv(&["issue=QP-1".to_string(), "env=prod=1".to_string()]).unwrap();
        assert_eq!(map.get("issue").unwrap(), "QP-1");
        assert_eq!(map.get("env").unwrap(), "prod=1");
        assert!(parse_meta_kv(&["broken".to_string()]).is_err());
        assert!(parse_meta_kv(&["=val".to_string()]).is_err());
    }
}
