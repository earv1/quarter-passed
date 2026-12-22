// SPDX-License-Identifier: GPL-3.0-only

use std::fmt;
use std::str::FromStr;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::QpError;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeEntry {
    pub id: String,
    pub project: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub note: Option<String>,
    pub started_at: DateTime<Utc>,
    #[serde(default)]
    pub ended_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub meta: serde_json::Map<String, serde_json::Value>,
}

impl TimeEntry {
    pub fn duration_secs(&self, now: DateTime<Utc>) -> i64 {
        let end = self.ended_at.unwrap_or(now);
        (end - self.started_at).num_seconds().max(0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewEntry {
    pub project: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub started_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub meta: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntryPatch {
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    #[serde(default)]
    pub note: Option<Option<String>>,
    #[serde(default)]
    pub started_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub ended_at: Option<Option<DateTime<Utc>>>,
    #[serde(default)]
    pub meta_merge: Option<serde_json::Map<String, serde_json::Value>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntryFilter {
    #[serde(default)]
    pub from: Option<DateTime<Utc>>,
    #[serde(default)]
    pub to: Option<DateTime<Utc>>,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub project_prefix: Option<String>,
    #[serde(default)]
    pub tag: Option<String>,
    #[serde(default)]
    pub running_only: Option<bool>,
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RoundingMode {
    #[default]
    None,
    Minutes(u32),
}

impl RoundingMode {
    pub fn apply(&self, secs: i64) -> i64 {
        match *self {
            Self::None => secs.max(0),
            Self::Minutes(0) => secs.max(0),
            Self::Minutes(m) => {
                if secs <= 0 {
                    return 0;
                }
                let step = i64::from(m) * 60;
                ((secs + step / 2) / step).max(1) * step
            }
        }
    }
}

impl fmt::Display for RoundingMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::None => f.write_str("none"),
            Self::Minutes(m) => write!(f, "{m}m"),
        }
    }
}

impl FromStr for RoundingMode {
    type Err = QpError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let trimmed = s.trim();
        if trimmed.eq_ignore_ascii_case("none") {
            return Ok(Self::None);
        }
        if let Some(num) = trimmed.strip_suffix('m') {
            let mins: u32 = num.parse().map_err(|_| {
                QpError::InvalidInput(format!("invalid rounding mode '{trimmed}'"))
            })?;
            if mins == 0 {
                return Err(QpError::InvalidInput(
                    "rounding minutes must be greater than 0".to_string(),
                ));
            }
            return Ok(Self::Minutes(mins));
        }
        Err(QpError::InvalidInput(format!(
            "invalid rounding mode '{trimmed}': expected 'none' or '<n>m'"
        )))
    }
}

impl Serialize for RoundingMode {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for RoundingMode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SummaryGroupBy {
    #[default]
    Project,
    Tag,
    Day,
}

impl fmt::Display for SummaryGroupBy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Project => f.write_str("project"),
            Self::Tag => f.write_str("tag"),
            Self::Day => f.write_str("day"),
        }
    }
}

impl FromStr for SummaryGroupBy {
    type Err = QpError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "project" => Ok(Self::Project),
            "tag" => Ok(Self::Tag),
            "day" => Ok(Self::Day),
            other => Err(QpError::InvalidInput(format!(
                "invalid group_by '{other}': expected project, tag, or day"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SummaryBucket {
    pub key: String,
    pub total_secs: i64,
    pub rounded_secs: i64,
    pub entry_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SummaryReport {
    pub from: Option<DateTime<Utc>>,
    pub to: Option<DateTime<Utc>>,
    pub group_by: SummaryGroupBy,
    pub rounding: RoundingMode,
    pub total_secs: i64,
    pub rounded_total_secs: i64,
    pub buckets: Vec<SummaryBucket>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportFormat {
    #[default]
    Json,
    Csv,
}

impl fmt::Display for ExportFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Json => f.write_str("json"),
            Self::Csv => f.write_str("csv"),
        }
    }
}

impl FromStr for ExportFormat {
    type Err = QpError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "json" => Ok(Self::Json),
            "csv" => Ok(Self::Csv),
            other => Err(QpError::InvalidInput(format!(
                "invalid export format '{other}': expected json or csv"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonInfo {
    pub version: String,
    pub pid: u32,
    pub uptime_secs: u64,
    pub socket_path: String,
    pub config_path: String,
    pub http_bind: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LuaStatus {
    pub loaded: bool,
    pub config_path: String,
    pub last_reload_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    pub hook_count: usize,
    pub timer_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusResponse {
    pub running: Option<TimeEntry>,
    pub elapsed_secs: Option<i64>,
    pub today_total_secs: i64,
    pub daemon: DaemonInfo,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiSnapshot {
    pub status: StatusResponse,
    pub today_entries: Vec<TimeEntry>,
    pub recent_projects: Vec<String>,
    pub lua: LuaStatus,
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn rounding_mode_parses_serializes_and_applies() {
        assert_eq!("none".parse::<RoundingMode>().unwrap(), RoundingMode::None);
        assert_eq!(
            "6m".parse::<RoundingMode>().unwrap(),
            RoundingMode::Minutes(6)
        );
        assert_eq!(
            "15m".parse::<RoundingMode>().unwrap(),
            RoundingMode::Minutes(15)
        );
        assert!("0m".parse::<RoundingMode>().is_err());
        assert!("15s".parse::<RoundingMode>().is_err());

        let json = serde_json::to_string(&RoundingMode::Minutes(15)).unwrap();
        assert_eq!(json, "\"15m\"");
        let back: RoundingMode = serde_json::from_str(&json).unwrap();
        assert_eq!(back, RoundingMode::Minutes(15));

        let m6 = RoundingMode::Minutes(6);
        assert_eq!(m6.apply(-10), 0);
        assert_eq!(m6.apply(0), 0);
        assert_eq!(m6.apply(1), 360);
        assert_eq!(m6.apply(179), 360);
        assert_eq!(m6.apply(180), 360);
        assert_eq!(m6.apply(539), 360);
        assert_eq!(m6.apply(540), 720);
        assert_eq!(RoundingMode::None.apply(123), 123);
    }

    #[test]
    fn time_entry_duration_secs() {
        let start = Utc.with_ymd_and_hms(2026, 12, 22, 10, 0, 0).unwrap();
        let now = Utc.with_ymd_and_hms(2026, 12, 22, 10, 15, 0).unwrap();
        let entry = TimeEntry {
            id: "01TEST".to_string(),
            project: "acme/api".to_string(),
            tags: vec!["dev".to_string()],
            note: None,
            started_at: start,
            ended_at: None,
            meta: serde_json::Map::new(),
        };
        assert_eq!(entry.duration_secs(now), 900);
    }
}
