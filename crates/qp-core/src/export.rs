// SPDX-License-Identifier: GPL-3.0-only

use chrono::{DateTime, Utc};

use crate::types::{ExportFormat, TimeEntry};
use crate::QpError;

/// Serializes time entries into JSON (pretty array) or CSV.
pub fn export_entries(
    entries: &[TimeEntry],
    format: ExportFormat,
    now: DateTime<Utc>,
) -> Result<String, QpError> {
    match format {
        ExportFormat::Json => {
            serde_json::to_string_pretty(entries).map_err(|e| QpError::Protocol(e.to_string()))
        }
        ExportFormat::Csv => {
            let mut writer = csv::Writer::from_writer(Vec::new());
            writer
                .write_record([
                    "id",
                    "project",
                    "tags",
                    "note",
                    "started_at",
                    "ended_at",
                    "duration_secs",
                    "meta",
                ])
                .map_err(|e| QpError::InvalidInput(e.to_string()))?;

            for entry in entries {
                let tags = entry.tags.join(";");
                let note = entry.note.as_deref().unwrap_or("");
                let started_at = entry.started_at.to_rfc3339();
                let ended_at = entry
                    .ended_at
                    .map(|end| end.to_rfc3339())
                    .unwrap_or_default();
                let duration_secs = entry.duration_secs(now).to_string();
                let meta = serde_json::Value::Object(entry.meta.clone()).to_string();

                writer
                    .write_record([
                        entry.id.as_str(),
                        entry.project.as_str(),
                        tags.as_str(),
                        note,
                        started_at.as_str(),
                        ended_at.as_str(),
                        duration_secs.as_str(),
                        meta.as_str(),
                    ])
                    .map_err(|e| QpError::InvalidInput(e.to_string()))?;
            }

            let bytes = writer
                .into_inner()
                .map_err(|e| QpError::Io(e.into_error()))?;
            String::from_utf8(bytes).map_err(|e| QpError::InvalidInput(e.to_string()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use serde_json::json;

    #[test]
    fn export_entries_json_and_csv_round_trip() {
        let t0 = Utc.with_ymd_and_hms(2026, 12, 22, 10, 0, 0).unwrap();
        let t1 = Utc.with_ymd_and_hms(2026, 12, 22, 10, 30, 0).unwrap();

        let mut meta = serde_json::Map::new();
        meta.insert("ticket".to_string(), json!("QP-1"));

        let entries = vec![TimeEntry {
            id: "01TESTENTRY000000000000001".to_string(),
            project: "acme/api".to_string(),
            tags: vec!["dev".to_string(), "rust".to_string()],
            note: Some("fixed \"bug\", added tests".to_string()),
            started_at: t0,
            ended_at: Some(t1),
            meta,
        }];

        let json_out = export_entries(&entries, ExportFormat::Json, t1).unwrap();
        let parsed: Vec<TimeEntry> = serde_json::from_str(&json_out).unwrap();
        assert_eq!(parsed, entries);

        let csv_out = export_entries(&entries, ExportFormat::Csv, t1).unwrap();
        let mut rdr = csv::Reader::from_reader(csv_out.as_bytes());
        let headers = rdr.headers().unwrap().clone();
        assert_eq!(
            headers,
            vec![
                "id",
                "project",
                "tags",
                "note",
                "started_at",
                "ended_at",
                "duration_secs",
                "meta"
            ]
        );
        let records: Vec<csv::StringRecord> = rdr.records().map(|r| r.unwrap()).collect();
        assert_eq!(records.len(), 1);
        assert_eq!(&records[0][0], "01TESTENTRY000000000000001");
        assert_eq!(&records[0][1], "acme/api");
        assert_eq!(&records[0][2], "dev;rust");
        assert_eq!(&records[0][3], "fixed \"bug\", added tests");
        assert_eq!(&records[0][6], "1800");
        assert_eq!(&records[0][7], "{\"ticket\":\"QP-1\"}");
    }
}
