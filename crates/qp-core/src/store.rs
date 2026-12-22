// SPDX-License-Identifier: GPL-3.0-only

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use chrono::{DateTime, Duration, FixedOffset, NaiveDate, TimeZone, Utc};
use rusqlite::{
    params, params_from_iter, types::Value as SqlValue, Connection, OpenFlags, OptionalExtension,
    TransactionBehavior,
};
use ulid::Ulid;

use crate::types::{
    EntryFilter, EntryPatch, NewEntry, RoundingMode, SummaryBucket, SummaryGroupBy, SummaryReport,
    TimeEntry,
};
use crate::QpError;

const SCHEMA_VERSION: u32 = 1;

const MIGRATION_V1: &str = r#"
CREATE TABLE IF NOT EXISTS entries (
    id TEXT PRIMARY KEY NOT NULL,
    project TEXT NOT NULL,
    note TEXT,
    started_at INTEGER NOT NULL,
    ended_at INTEGER,
    meta TEXT NOT NULL DEFAULT '{}',
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    CHECK (ended_at IS NULL OR ended_at >= started_at)
);
CREATE TABLE IF NOT EXISTS entry_tags (
    entry_id TEXT NOT NULL REFERENCES entries(id) ON DELETE CASCADE,
    tag TEXT NOT NULL,
    PRIMARY KEY (entry_id, tag)
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_entries_single_running
    ON entries((1)) WHERE ended_at IS NULL;
CREATE INDEX IF NOT EXISTS idx_entries_started_at ON entries(started_at DESC);
CREATE INDEX IF NOT EXISTS idx_entries_project ON entries(project);
CREATE INDEX IF NOT EXISTS idx_entry_tags_tag ON entry_tags(tag);
PRAGMA user_version = 1;
"#;

pub struct Store {
    conn: Connection,
}

impl Store {
    /// Opens (or creates) a SQLite database at `path` in WAL mode and runs migrations.
    pub fn open(path: &Path) -> Result<Self, QpError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let conn = Connection::open(path).map_err(db_err)?;
        let mut store = Self { conn };
        store.configure_rw_pragmas()?;
        store.migrate()?;
        Ok(store)
    }

    /// Opens an existing SQLite database in read-only mode for concurrent WAL readers.
    pub fn open_read_only(path: &Path) -> Result<Self, QpError> {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(path, flags).map_err(db_err)?;
        conn.execute_batch("PRAGMA busy_timeout = 5000;")
            .map_err(db_err)?;
        Ok(Self { conn })
    }

    /// Opens an isolated in-memory SQLite database for tests.
    pub fn open_in_memory() -> Result<Self, QpError> {
        let conn = Connection::open_in_memory().map_err(db_err)?;
        let mut store = Self { conn };
        store
            .conn
            .execute_batch(
                "PRAGMA foreign_keys = ON;\n\
                 PRAGMA busy_timeout = 5000;",
            )
            .map_err(db_err)?;
        store.migrate()?;
        Ok(store)
    }

    /// Returns a reference to the underlying `rusqlite::Connection`.
    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    fn configure_rw_pragmas(&self) -> Result<(), QpError> {
        self.conn
            .execute_batch(
                "PRAGMA journal_mode = WAL;\n\
                 PRAGMA synchronous = NORMAL;\n\
                 PRAGMA foreign_keys = ON;\n\
                 PRAGMA busy_timeout = 5000;",
            )
            .map_err(db_err)
    }

    fn migrate(&mut self) -> Result<(), QpError> {
        let version: u32 = self
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .map_err(db_err)?;
        if version < SCHEMA_VERSION {
            self.conn.execute_batch(MIGRATION_V1).map_err(db_err)?;
        }
        Ok(())
    }

    /// Starts a new time entry. If `auto_stop` is true and an entry is already running,
    /// stops the running entry at `max(running.started_at, now)` before starting the new one.
    pub fn start_entry(
        &mut self,
        new: NewEntry,
        auto_stop: bool,
        now: DateTime<Utc>,
    ) -> Result<(Option<TimeEntry>, TimeEntry), QpError> {
        let project = normalize_project(&new.project)?;
        let tags = normalize_tags(new.tags);
        let started_at = new.started_at.unwrap_or(now);
        let now_ts = now.timestamp();
        let started_ts = started_at.timestamp();
        let meta_json = serde_json::Value::Object(new.meta.clone()).to_string();

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_err)?;

        let mut stopped: Option<TimeEntry> = None;
        if let Some(mut running) = fetch_running_entry(&tx)? {
            if !auto_stop {
                return Err(QpError::AlreadyRunning {
                    id: running.id,
                    project: running.project,
                });
            }
            let stop_at = if now > running.started_at {
                now
            } else {
                running.started_at
            };
            let stop_ts = stop_at.timestamp();
            tx.execute(
                "UPDATE entries SET ended_at = ?1, updated_at = ?2 WHERE id = ?3",
                params![stop_ts, now_ts, running.id],
            )
            .map_err(db_err)?;
            running.ended_at = Some(stop_at);
            stopped = Some(running);
        }

        let id = Ulid::new().to_string();
        tx.execute(
            "INSERT INTO entries (id, project, note, started_at, ended_at, meta, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, NULL, ?5, ?6, ?7)",
            params![id, project, new.note, started_ts, meta_json, now_ts, now_ts],
        )
        .map_err(db_err)?;

        replace_entry_tags(&tx, &id, &tags)?;
        tx.commit().map_err(db_err)?;

        let started = TimeEntry {
            id,
            project,
            tags,
            note: new.note,
            started_at: timestamp_to_utc(started_ts)?,
            ended_at: None,
            meta: new.meta,
        };
        Ok((stopped, started))
    }

    /// Atomically stops any running entry and starts a new one.
    pub fn switch_entry(
        &mut self,
        new: NewEntry,
        now: DateTime<Utc>,
    ) -> Result<(Option<TimeEntry>, TimeEntry), QpError> {
        self.start_entry(new, true, now)
    }

    /// Stops the currently running entry, optionally overriding its note and end timestamp.
    pub fn stop_active(
        &mut self,
        note_override: Option<String>,
        ended_at: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) -> Result<TimeEntry, QpError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_err)?;

        let mut running = fetch_running_entry(&tx)?.ok_or(QpError::NotRunning)?;
        let end = ended_at.unwrap_or(now);
        if end < running.started_at {
            return Err(QpError::InvalidInput(
                "ended_at cannot be earlier than started_at".to_string(),
            ));
        }

        let new_note = match note_override {
            Some(note) => Some(note),
            None => running.note.clone(),
        };
        let end_ts = end.timestamp();
        let now_ts = now.timestamp();

        tx.execute(
            "UPDATE entries SET ended_at = ?1, note = ?2, updated_at = ?3 WHERE id = ?4",
            params![end_ts, new_note, now_ts, running.id],
        )
        .map_err(db_err)?;
        tx.commit().map_err(db_err)?;

        running.ended_at = Some(timestamp_to_utc(end_ts)?);
        running.note = new_note;
        Ok(running)
    }

    /// Returns the currently running entry, if any.
    pub fn current_entry(&self) -> Result<Option<TimeEntry>, QpError> {
        fetch_running_entry(&self.conn)
    }

    /// Fetches an entry by exact ID, falling back to unambiguous prefix match when `id.len() >= 6`.
    pub fn get_entry(&self, id: &str) -> Result<Option<TimeEntry>, QpError> {
        if let Some(entry) = fetch_entry_exact(&self.conn, id)? {
            return Ok(Some(entry));
        }
        if id.len() >= 6 {
            return self.get_entry_by_prefix(id);
        }
        Ok(None)
    }

    /// Fetches an entry by unambiguous ID prefix.
    pub fn get_entry_by_prefix(&self, prefix: &str) -> Result<Option<TimeEntry>, QpError> {
        if prefix.is_empty() {
            return Ok(None);
        }
        let pattern = format!("{}%", escape_like(prefix));
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, project, note, started_at, ended_at, meta
                 FROM entries
                 WHERE id LIKE ?1 ESCAPE '\\'
                 LIMIT 2",
            )
            .map_err(db_err)?;
        let mut rows = stmt.query(params![pattern]).map_err(db_err)?;
        let first = rows
            .next()
            .map_err(db_err)?
            .map(row_to_entry)
            .transpose()
            .map_err(db_err)?;
        if rows.next().map_err(db_err)?.is_some() {
            return Err(QpError::InvalidInput(format!(
                "ambiguous entry id prefix '{prefix}'"
            )));
        }
        match first {
            Some(mut entry) => {
                entry.tags = fetch_entry_tags(&self.conn, &entry.id)?;
                Ok(Some(entry))
            }
            None => Ok(None),
        }
    }

    /// Updates an existing entry (by exact ID or unambiguous >= 6 char prefix).
    pub fn update_entry(
        &mut self,
        id: &str,
        patch: EntryPatch,
        now: DateTime<Utc>,
    ) -> Result<TimeEntry, QpError> {
        let existing = self
            .get_entry(id)?
            .ok_or_else(|| QpError::NotFound(format!("entry '{id}' not found")))?;

        let project = match patch.project {
            Some(p) => normalize_project(&p)?,
            None => existing.project.clone(),
        };
        let note = match patch.note {
            Some(n) => n,
            None => existing.note.clone(),
        };
        let started_at = patch.started_at.unwrap_or(existing.started_at);
        let ended_at = match patch.ended_at {
            Some(e) => e,
            None => existing.ended_at,
        };
        if let Some(end) = ended_at {
            if end < started_at {
                return Err(QpError::InvalidInput(
                    "ended_at cannot be earlier than started_at".to_string(),
                ));
            }
        }

        let mut meta = existing.meta.clone();
        if let Some(merge) = patch.meta_merge {
            for (k, v) in merge {
                meta.insert(k, v);
            }
        }
        let meta_json = serde_json::Value::Object(meta.clone()).to_string();

        let tags = patch.tags.map(normalize_tags);

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_err)?;

        let started_ts = started_at.timestamp();
        let ended_ts = ended_at.map(|e| e.timestamp());
        let now_ts = now.timestamp();

        tx.execute(
            "UPDATE entries
             SET project = ?1, note = ?2, started_at = ?3, ended_at = ?4, meta = ?5, updated_at = ?6
             WHERE id = ?7",
            params![
                project,
                note,
                started_ts,
                ended_ts,
                meta_json,
                now_ts,
                existing.id
            ],
        )
        .map_err(db_err)?;

        let final_tags = match tags {
            Some(t) => {
                replace_entry_tags(&tx, &existing.id, &t)?;
                t
            }
            None => existing.tags,
        };

        tx.commit().map_err(db_err)?;

        Ok(TimeEntry {
            id: existing.id,
            project,
            tags: final_tags,
            note,
            started_at: timestamp_to_utc(started_ts)?,
            ended_at: ended_ts.map(timestamp_to_utc).transpose()?,
            meta,
        })
    }

    /// Deletes an entry and returns the deleted record.
    pub fn delete_entry(&mut self, id: &str) -> Result<TimeEntry, QpError> {
        let existing = self
            .get_entry(id)?
            .ok_or_else(|| QpError::NotFound(format!("entry '{id}' not found")))?;

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_err)?;
        let affected = tx
            .execute("DELETE FROM entries WHERE id = ?1", params![existing.id])
            .map_err(db_err)?;
        if affected == 0 {
            return Err(QpError::NotFound(format!("entry '{id}' not found")));
        }
        tx.commit().map_err(db_err)?;
        Ok(existing)
    }

    /// Queries entries matching `filter`, ordered by `started_at DESC`.
    pub fn query_entries(&self, filter: &EntryFilter) -> Result<Vec<TimeEntry>, QpError> {
        let mut sql = String::from(
            "SELECT id, project, note, started_at, ended_at, meta FROM entries WHERE 1=1",
        );
        let mut values: Vec<SqlValue> = Vec::new();

        if let Some(from) = filter.from {
            sql.push_str(" AND COALESCE(ended_at, 9223372036854775807) >= ?");
            values.push(SqlValue::Integer(from.timestamp()));
        }
        if let Some(to) = filter.to {
            sql.push_str(" AND started_at <= ?");
            values.push(SqlValue::Integer(to.timestamp()));
        }
        if let Some(ref project) = filter.project {
            sql.push_str(" AND project = ?");
            values.push(SqlValue::Text(project.clone()));
        }
        if let Some(ref prefix) = filter.project_prefix {
            sql.push_str(" AND (project = ? OR project LIKE ? ESCAPE '\\')");
            values.push(SqlValue::Text(prefix.clone()));
            values.push(SqlValue::Text(format!("{}/%", escape_like(prefix))));
        }
        if let Some(ref tag) = filter.tag {
            sql.push_str(
                " AND EXISTS (SELECT 1 FROM entry_tags t WHERE t.entry_id = entries.id AND t.tag = ?)",
            );
            values.push(SqlValue::Text(tag.clone()));
        }
        if let Some(running_only) = filter.running_only {
            if running_only {
                sql.push_str(" AND ended_at IS NULL");
            } else {
                sql.push_str(" AND ended_at IS NOT NULL");
            }
        }

        sql.push_str(" ORDER BY started_at DESC, id DESC");

        if let Some(limit) = filter.limit {
            sql.push_str(" LIMIT ?");
            values.push(SqlValue::Integer(limit as i64));
        }

        let mut stmt = self.conn.prepare(&sql).map_err(db_err)?;
        let rows = stmt
            .query_map(params_from_iter(values), row_to_entry)
            .map_err(db_err)?;

        let mut entries = Vec::new();
        for row in rows {
            entries.push(row.map_err(db_err)?);
        }

        if !entries.is_empty() {
            let mut tags_map = fetch_tags_for_entries(
                &self.conn,
                &entries.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            )?;
            for entry in &mut entries {
                if let Some(tags) = tags_map.remove(&entry.id) {
                    entry.tags = tags;
                }
            }
        }

        Ok(entries)
    }

    /// Returns up to `limit` most recently started projects.
    pub fn recent_projects(&self, limit: usize) -> Result<Vec<String>, QpError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let mut stmt = self
            .conn
            .prepare(
                "SELECT project FROM entries
                 GROUP BY project
                 ORDER BY MAX(started_at) DESC
                 LIMIT ?1",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![limit as i64], |row| row.get::<_, String>(0))
            .map_err(db_err)?;
        let mut projects = Vec::new();
        for row in rows {
            projects.push(row.map_err(db_err)?);
        }
        Ok(projects)
    }

    /// Returns all entries that overlap the local calendar day containing `now`.
    pub fn today_entries(
        &self,
        tz_offset_secs: i32,
        now: DateTime<Utc>,
    ) -> Result<Vec<TimeEntry>, QpError> {
        let (day_start, day_end) = local_day_bounds(tz_offset_secs, now)?;
        self.query_entries(&EntryFilter {
            from: Some(day_start),
            to: Some(day_end - Duration::seconds(1)),
            ..Default::default()
        })
    }

    /// Returns total tracked seconds during the local calendar day containing `now`,
    /// clamping entries that started before local midnight to midnight.
    pub fn today_total_secs(
        &self,
        tz_offset_secs: i32,
        now: DateTime<Utc>,
    ) -> Result<i64, QpError> {
        let (day_start, day_end) = local_day_bounds(tz_offset_secs, now)?;
        let entries = self.today_entries(tz_offset_secs, now)?;
        let total = entries
            .iter()
            .map(|entry| {
                let start = entry.started_at.max(day_start);
                let end = entry.ended_at.unwrap_or(now).min(day_end);
                (end - start).num_seconds().max(0)
            })
            .sum();
        Ok(total)
    }

    /// Aggregates entries matching `filter`, clipping durations to `[filter.from, filter.to]`,
    /// grouping by `group_by`, applying `rounding` per bucket, and sorting by `total_secs DESC, key ASC`.
    pub fn summarize(
        &self,
        filter: &EntryFilter,
        group_by: SummaryGroupBy,
        rounding: RoundingMode,
        tz_offset_secs: i32,
        now: DateTime<Utc>,
    ) -> Result<SummaryReport, QpError> {
        let offset = fixed_offset(tz_offset_secs)?;
        let entries = self.query_entries(filter)?;

        let mut acc: BTreeMap<String, (i64, usize)> = BTreeMap::new();

        for entry in &entries {
            let raw_end = entry.ended_at.unwrap_or(now);
            let start = filter
                .from
                .map_or(entry.started_at, |f| entry.started_at.max(f));
            let end = filter.to.map_or(raw_end, |t| raw_end.min(t));
            let clipped_secs = (end - start).num_seconds().max(0);

            match group_by {
                SummaryGroupBy::Project => {
                    let slot = acc.entry(entry.project.clone()).or_insert((0, 0));
                    slot.0 += clipped_secs;
                    slot.1 += 1;
                }
                SummaryGroupBy::Tag => {
                    if entry.tags.is_empty() {
                        let slot = acc.entry("(untagged)".to_string()).or_insert((0, 0));
                        slot.0 += clipped_secs;
                        slot.1 += 1;
                    } else {
                        for tag in &entry.tags {
                            let slot = acc.entry(tag.clone()).or_insert((0, 0));
                            slot.0 += clipped_secs;
                            slot.1 += 1;
                        }
                    }
                }
                SummaryGroupBy::Day => {
                    if clipped_secs == 0 {
                        let day_key = start.with_timezone(&offset).format("%Y-%m-%d").to_string();
                        let slot = acc.entry(day_key).or_insert((0, 0));
                        slot.1 += 1;
                    } else {
                        let mut cursor = start;
                        while cursor < end {
                            let local_date = cursor.with_timezone(&offset).date_naive();
                            let next_day =
                                local_midnight_utc(offset, local_date + Duration::days(1));
                            let slice_end = end.min(next_day);
                            let slice_secs = (slice_end - cursor).num_seconds().max(0);
                            let day_key = local_date.format("%Y-%m-%d").to_string();
                            let slot = acc.entry(day_key).or_insert((0, 0));
                            slot.0 += slice_secs;
                            slot.1 += 1;
                            cursor = slice_end;
                        }
                    }
                }
            }
        }

        let mut buckets: Vec<SummaryBucket> = acc
            .into_iter()
            .map(|(key, (total_secs, entry_count))| SummaryBucket {
                key,
                total_secs,
                rounded_secs: rounding.apply(total_secs),
                entry_count,
            })
            .collect();

        buckets.sort_by(|a, b| {
            b.total_secs
                .cmp(&a.total_secs)
                .then_with(|| a.key.cmp(&b.key))
        });

        let total_secs = buckets.iter().map(|b| b.total_secs).sum();
        let rounded_total_secs = buckets.iter().map(|b| b.rounded_secs).sum();

        Ok(SummaryReport {
            from: filter.from,
            to: filter.to,
            group_by,
            rounding,
            total_secs,
            rounded_total_secs,
            buckets,
        })
    }
}

/// Validates and trims a project name, rejecting empty values.
pub fn normalize_project(project: &str) -> Result<String, QpError> {
    let trimmed = project.trim();
    if trimmed.is_empty() {
        return Err(QpError::InvalidInput("project cannot be empty".to_string()));
    }
    Ok(trimmed.to_string())
}

/// Trims, drops empty entries, deduplicates, and sorts tags.
pub fn normalize_tags(tags: Vec<String>) -> Vec<String> {
    let mut cleaned: Vec<String> = tags
        .into_iter()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .collect();
    cleaned.sort();
    cleaned.dedup();
    cleaned
}

fn db_err(err: rusqlite::Error) -> QpError {
    QpError::Database(err.to_string())
}

fn timestamp_to_utc(ts: i64) -> Result<DateTime<Utc>, QpError> {
    DateTime::from_timestamp(ts, 0)
        .ok_or_else(|| QpError::Database(format!("invalid unix timestamp: {ts}")))
}

fn escape_like(input: &str) -> String {
    input
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

fn fixed_offset(tz_offset_secs: i32) -> Result<FixedOffset, QpError> {
    FixedOffset::east_opt(tz_offset_secs).ok_or_else(|| {
        QpError::InvalidInput(format!("invalid timezone offset seconds: {tz_offset_secs}"))
    })
}

fn local_midnight_utc(offset: FixedOffset, date: NaiveDate) -> DateTime<Utc> {
    let naive = date.and_hms_opt(0, 0, 0).expect("midnight is valid");
    offset
        .from_local_datetime(&naive)
        .single()
        .expect("fixed offset is unambiguous")
        .with_timezone(&Utc)
}

fn local_day_bounds(
    tz_offset_secs: i32,
    now: DateTime<Utc>,
) -> Result<(DateTime<Utc>, DateTime<Utc>), QpError> {
    let offset = fixed_offset(tz_offset_secs)?;
    let local_date = now.with_timezone(&offset).date_naive();
    let day_start = local_midnight_utc(offset, local_date);
    let day_end = local_midnight_utc(offset, local_date + Duration::days(1));
    Ok((day_start, day_end))
}

fn row_to_entry(row: &rusqlite::Row<'_>) -> rusqlite::Result<TimeEntry> {
    let id: String = row.get(0)?;
    let project: String = row.get(1)?;
    let note: Option<String> = row.get(2)?;
    let started_ts: i64 = row.get(3)?;
    let ended_ts: Option<i64> = row.get(4)?;
    let meta_str: String = row.get(5)?;

    let started_at = DateTime::from_timestamp(started_ts, 0).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            3,
            rusqlite::types::Type::Integer,
            format!("invalid started_at timestamp: {started_ts}").into(),
        )
    })?;
    let ended_at = match ended_ts {
        Some(ts) => Some(DateTime::from_timestamp(ts, 0).ok_or_else(|| {
            rusqlite::Error::FromSqlConversionFailure(
                4,
                rusqlite::types::Type::Integer,
                format!("invalid ended_at timestamp: {ts}").into(),
            )
        })?),
        None => None,
    };

    let meta = match serde_json::from_str::<serde_json::Value>(&meta_str) {
        Ok(serde_json::Value::Object(map)) => map,
        Ok(_) => serde_json::Map::new(),
        Err(err) => {
            return Err(rusqlite::Error::FromSqlConversionFailure(
                5,
                rusqlite::types::Type::Text,
                Box::new(err),
            ));
        }
    };

    Ok(TimeEntry {
        id,
        project,
        tags: Vec::new(),
        note,
        started_at,
        ended_at,
        meta,
    })
}

fn fetch_entry_tags(conn: &Connection, entry_id: &str) -> Result<Vec<String>, QpError> {
    let mut stmt = conn
        .prepare("SELECT tag FROM entry_tags WHERE entry_id = ?1 ORDER BY tag ASC")
        .map_err(db_err)?;
    let rows = stmt
        .query_map(params![entry_id], |row| row.get::<_, String>(0))
        .map_err(db_err)?;
    let mut tags = Vec::new();
    for row in rows {
        tags.push(row.map_err(db_err)?);
    }
    Ok(tags)
}

fn fetch_tags_for_entries(
    conn: &Connection,
    entry_ids: &[&str],
) -> Result<HashMap<String, Vec<String>>, QpError> {
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    if entry_ids.is_empty() {
        return Ok(map);
    }
    let placeholders = vec!["?"; entry_ids.len()].join(", ");
    let sql = format!(
        "SELECT entry_id, tag FROM entry_tags WHERE entry_id IN ({placeholders}) ORDER BY tag ASC"
    );
    let values: Vec<SqlValue> = entry_ids
        .iter()
        .map(|id| SqlValue::Text((*id).to_string()))
        .collect();
    let mut stmt = conn.prepare(&sql).map_err(db_err)?;
    let rows = stmt
        .query_map(params_from_iter(values), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(db_err)?;
    for row in rows {
        let (entry_id, tag) = row.map_err(db_err)?;
        map.entry(entry_id).or_default().push(tag);
    }
    Ok(map)
}

fn replace_entry_tags(conn: &Connection, entry_id: &str, tags: &[String]) -> Result<(), QpError> {
    conn.execute(
        "DELETE FROM entry_tags WHERE entry_id = ?1",
        params![entry_id],
    )
    .map_err(db_err)?;
    if tags.is_empty() {
        return Ok(());
    }
    let mut stmt = conn
        .prepare("INSERT INTO entry_tags (entry_id, tag) VALUES (?1, ?2)")
        .map_err(db_err)?;
    for tag in tags {
        stmt.execute(params![entry_id, tag]).map_err(db_err)?;
    }
    Ok(())
}

fn fetch_running_entry(conn: &Connection) -> Result<Option<TimeEntry>, QpError> {
    let mut entry = conn
        .query_row(
            "SELECT id, project, note, started_at, ended_at, meta
             FROM entries WHERE ended_at IS NULL LIMIT 1",
            [],
            row_to_entry,
        )
        .optional()
        .map_err(db_err)?;
    if let Some(ref mut e) = entry {
        e.tags = fetch_entry_tags(conn, &e.id)?;
    }
    Ok(entry)
}

fn fetch_entry_exact(conn: &Connection, id: &str) -> Result<Option<TimeEntry>, QpError> {
    let mut entry = conn
        .query_row(
            "SELECT id, project, note, started_at, ended_at, meta
             FROM entries WHERE id = ?1",
            params![id],
            row_to_entry,
        )
        .optional()
        .map_err(db_err)?;
    if let Some(ref mut e) = entry {
        e.tags = fetch_entry_tags(conn, &e.id)?;
    }
    Ok(entry)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    fn ts(y: i32, m: u32, d: u32, h: u32, min: u32, s: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, m, d, h, min, s).unwrap()
    }

    fn new_entry(project: &str, tags: &[&str], note: Option<&str>) -> NewEntry {
        NewEntry {
            project: project.to_string(),
            tags: tags.iter().map(|t| (*t).to_string()).collect(),
            note: note.map(ToString::to_string),
            started_at: None,
            meta: serde_json::Map::new(),
        }
    }

    #[test]
    fn wal_mode_enabled_on_file_db_and_concurrent_read_only_works() {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("nested/quarter-passed.db");

        let mut writer = Store::open(&db_path).unwrap();
        let journal_mode: String = writer
            .conn()
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap();
        assert_eq!(journal_mode.to_ascii_lowercase(), "wal");

        let t0 = ts(2026, 12, 22, 9, 0, 0);
        let (_, started) = writer
            .start_entry(new_entry("client-a/api", &["dev"], Some("init")), false, t0)
            .unwrap();

        let reader = Store::open_read_only(&db_path).unwrap();
        let current = reader.current_entry().unwrap().unwrap();
        assert_eq!(current.id, started.id);
        assert_eq!(current.project, "client-a/api");
        assert_eq!(current.tags, vec!["dev"]);
    }

    #[test]
    fn single_running_entry_constraint_and_already_running_error() {
        let mut store = Store::open_in_memory().unwrap();
        let t0 = ts(2026, 12, 22, 9, 0, 0);
        let (_, first) = store
            .start_entry(new_entry("proj-a", &[], None), false, t0)
            .unwrap();

        let err = store
            .start_entry(
                new_entry("proj-b", &[], None),
                false,
                t0 + Duration::minutes(10),
            )
            .unwrap_err();

        match err {
            QpError::AlreadyRunning { id, project } => {
                assert_eq!(id, first.id);
                assert_eq!(project, "proj-a");
            }
            other => panic!("expected AlreadyRunning, got {other:?}"),
        }

        // Database-level unique partial index also rejects a second NULL ended_at row.
        let raw_insert = store.conn().execute(
            "INSERT INTO entries (id, project, started_at, ended_at, meta, created_at, updated_at)
             VALUES ('01SECOND', 'proj-b', 1000, NULL, '{}', 1000, 1000)",
            [],
        );
        assert!(raw_insert.is_err());
    }

    #[test]
    fn atomic_switch_stops_previous_and_starts_new_with_matching_boundary() {
        let mut store = Store::open_in_memory().unwrap();
        let t0 = ts(2026, 12, 22, 9, 0, 0);
        let t1 = ts(2026, 12, 22, 9, 30, 0);

        let (stopped0, first) = store
            .start_entry(new_entry("proj-a", &["backend"], None), false, t0)
            .unwrap();
        assert!(stopped0.is_none());

        let (stopped1, second) = store
            .switch_entry(new_entry("proj-b", &["frontend"], Some("ui")), t1)
            .unwrap();
        let stopped1 = stopped1.expect("previous entry should be stopped");
        assert_eq!(stopped1.id, first.id);
        assert_eq!(stopped1.ended_at, Some(t1));
        assert_eq!(second.started_at, t1);
        assert_eq!(second.ended_at, None);

        let current = store.current_entry().unwrap().unwrap();
        assert_eq!(current.id, second.id);
    }

    #[test]
    fn edit_replaces_tags_merges_meta_and_rejects_invalid_end() {
        let mut store = Store::open_in_memory().unwrap();
        let t0 = ts(2026, 12, 22, 10, 0, 0);
        let t1 = ts(2026, 12, 22, 11, 0, 0);

        let mut initial = new_entry("acme", &["old", "keep"], Some("first note"));
        initial.meta.insert("billable".to_string(), json!(true));
        initial.meta.insert("rate".to_string(), json!(100));

        let (_, entry) = store.start_entry(initial, false, t0).unwrap();
        store.stop_active(None, Some(t1), t1).unwrap();

        let mut merge = serde_json::Map::new();
        merge.insert("rate".to_string(), json!(125));
        merge.insert("ticket".to_string(), json!("QP-42"));

        let updated = store
            .update_entry(
                &entry.id[..8], // prefix match
                EntryPatch {
                    project: Some("  acme/core  ".to_string()),
                    tags: Some(vec!["new".to_string(), "new".to_string(), "  ".to_string()]),
                    note: Some(Some("updated note".to_string())),
                    started_at: None,
                    ended_at: None,
                    meta_merge: Some(merge),
                },
                t1,
            )
            .unwrap();

        assert_eq!(updated.id, entry.id);
        assert_eq!(updated.project, "acme/core");
        assert_eq!(updated.tags, vec!["new"]);
        assert_eq!(updated.note.as_deref(), Some("updated note"));
        assert_eq!(updated.meta.get("billable"), Some(&json!(true)));
        assert_eq!(updated.meta.get("rate"), Some(&json!(125)));
        assert_eq!(updated.meta.get("ticket"), Some(&json!("QP-42")));

        let invalid = store.update_entry(
            &entry.id,
            EntryPatch {
                ended_at: Some(Some(t0 - Duration::minutes(1))),
                ..Default::default()
            },
            t1,
        );
        assert!(matches!(invalid, Err(QpError::InvalidInput(_))));
    }

    #[test]
    fn query_filters_by_date_range_hierarchical_project_prefix_and_tag() {
        let mut store = Store::open_in_memory().unwrap();
        let t0 = ts(2026, 12, 20, 9, 0, 0);
        let t1 = ts(2026, 12, 20, 10, 0, 0);
        let t2 = ts(2026, 12, 21, 9, 0, 0);
        let t3 = ts(2026, 12, 21, 11, 0, 0);
        let t4 = ts(2026, 12, 22, 12, 0, 0);

        store
            .start_entry(new_entry("client-a", &["api"], None), false, t0)
            .unwrap();
        store.stop_active(None, Some(t1), t1).unwrap();

        store
            .start_entry(
                new_entry("client-a/backend", &["db", "api"], None),
                false,
                t2,
            )
            .unwrap();
        store.stop_active(None, Some(t3), t3).unwrap();

        store
            .start_entry(new_entry("client-ab", &["api"], None), false, t4)
            .unwrap();

        let prefix_matches = store
            .query_entries(&EntryFilter {
                project_prefix: Some("client-a".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(prefix_matches.len(), 2);
        assert_eq!(prefix_matches[0].project, "client-a/backend");
        assert_eq!(prefix_matches[1].project, "client-a");

        let tag_matches = store
            .query_entries(&EntryFilter {
                tag: Some("db".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(tag_matches.len(), 1);
        assert_eq!(tag_matches[0].project, "client-a/backend");

        let range_matches = store
            .query_entries(&EntryFilter {
                from: Some(ts(2026, 12, 21, 0, 0, 0)),
                to: Some(ts(2026, 12, 21, 23, 59, 59)),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(range_matches.len(), 1);
        assert_eq!(range_matches[0].project, "client-a/backend");
    }

    #[test]
    fn summarize_groups_by_project_tag_day_with_rounding() {
        let mut store = Store::open_in_memory().unwrap();
        // Day 1: 2026-12-21, 10:00 -> 10:05 (300s), untagged, proj-a
        let d1_start = ts(2026, 12, 21, 10, 0, 0);
        let d1_end = ts(2026, 12, 21, 10, 5, 0);
        store
            .start_entry(new_entry("proj-a", &[], None), false, d1_start)
            .unwrap();
        store.stop_active(None, Some(d1_end), d1_end).unwrap();

        // Day 2: 2026-12-22, 10:00 -> 10:16 (960s), tags ["dev", "ops"], proj-b
        let d2_start = ts(2026, 12, 22, 10, 0, 0);
        let d2_end = ts(2026, 12, 22, 10, 16, 0);
        store
            .start_entry(new_entry("proj-b", &["dev", "ops"], None), false, d2_start)
            .unwrap();
        store.stop_active(None, Some(d2_end), d2_end).unwrap();

        let filter = EntryFilter::default();

        // Project with None rounding
        let by_proj = store
            .summarize(
                &filter,
                SummaryGroupBy::Project,
                RoundingMode::None,
                0,
                d2_end,
            )
            .unwrap();
        assert_eq!(by_proj.total_secs, 1260);
        assert_eq!(by_proj.rounded_total_secs, 1260);
        assert_eq!(by_proj.buckets[0].key, "proj-b");
        assert_eq!(by_proj.buckets[0].total_secs, 960);
        assert_eq!(by_proj.buckets[1].key, "proj-a");
        assert_eq!(by_proj.buckets[1].total_secs, 300);

        // Tag with 6m rounding: 960s -> 1080s (18m), 300s -> 360s (6m)
        let by_tag = store
            .summarize(
                &filter,
                SummaryGroupBy::Tag,
                RoundingMode::Minutes(6),
                0,
                d2_end,
            )
            .unwrap();
        assert_eq!(by_tag.buckets.len(), 3);
        let untagged = by_tag
            .buckets
            .iter()
            .find(|b| b.key == "(untagged)")
            .unwrap();
        assert_eq!(untagged.total_secs, 300);
        assert_eq!(untagged.rounded_secs, 360);

        // Day with 15m rounding: 960s -> 900s (15m), 300s -> 900s (15m minimum non-zero)
        let by_day = store
            .summarize(
                &filter,
                SummaryGroupBy::Day,
                RoundingMode::Minutes(15),
                0,
                d2_end,
            )
            .unwrap();
        assert_eq!(by_day.buckets.len(), 2);
        assert_eq!(by_day.buckets[0].key, "2026-12-22");
        assert_eq!(by_day.buckets[0].rounded_secs, 900);
        assert_eq!(by_day.buckets[1].key, "2026-12-21");
        assert_eq!(by_day.buckets[1].rounded_secs, 900);
    }

    #[test]
    fn today_total_clamps_entries_crossing_local_midnight() {
        let mut store = Store::open_in_memory().unwrap();
        // UTC+2: local midnight on 2026-12-22 is 2026-12-21T22:00:00Z
        let tz = 2 * 3600;
        let start = ts(2026, 12, 21, 21, 30, 0); // 23:30 local on Dec 21
        let now = ts(2026, 12, 21, 22, 45, 0); // 00:45 local on Dec 22

        store
            .start_entry(new_entry("late-night", &[], None), false, start)
            .unwrap();

        let total = store.today_total_secs(tz, now).unwrap();
        assert_eq!(total, 45 * 60);
    }

    #[test]
    fn delete_and_recent_projects() {
        let mut store = Store::open_in_memory().unwrap();
        let t0 = ts(2026, 12, 22, 8, 0, 0);
        let t1 = ts(2026, 12, 22, 9, 0, 0);
        let t2 = ts(2026, 12, 22, 10, 0, 0);

        let (_, e1) = store
            .start_entry(new_entry("alpha", &[], None), false, t0)
            .unwrap();
        store
            .switch_entry(new_entry("beta", &[], None), t1)
            .unwrap();
        store
            .switch_entry(new_entry("alpha", &[], None), t2)
            .unwrap();

        let recent = store.recent_projects(5).unwrap();
        assert_eq!(recent, vec!["alpha", "beta"]);

        let deleted = store.delete_entry(&e1.id).unwrap();
        assert_eq!(deleted.id, e1.id);
        assert!(store.get_entry(&e1.id).unwrap().is_none());
    }
}
