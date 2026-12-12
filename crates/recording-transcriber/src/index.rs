//! The index: one row per handled recording, keyed by content hash (spec 6.1),
//! plus a cache of file hashes so that a restart does not re-hash the mirrors.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::{DateTime, Local};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};

pub struct Index(Connection);

/// What the watcher needs to know about an existing row.
pub struct Row {
    pub status: String,
    pub attempts: u32,
    pub next_attempt_at: Option<DateTime<Local>>,
    /// Identity as first seen: the outputs of a later attempt keep it.
    pub kind: String,
    pub source_name: String,
    pub recorded_at: Option<DateTime<Local>>,
}

/// A recording in `error`.
pub struct ErrorRow {
    /// `<kind>:<first 12 hex of the hash>`: the only way a recording is
    /// named in a log or a printed report.
    pub id: String,
    /// The recording's file name. Never printed by the `status` command.
    pub source_name: String,
    pub error_code: Option<String>,
}

/// A row to write. Identity fields are kept as first seen on update.
pub struct Entry<'a> {
    pub sha256: &'a str,
    pub kind: &'a str,
    pub source_name: &'a str,
    pub bytes: u64,
    pub recorded_at: DateTime<Local>,
    pub duration_secs: Option<f64>,
    pub status: &'static str,
    pub attempts: u32,
    pub next_attempt_at: Option<DateTime<Local>>,
    pub error_code: Option<&'a str>,
    pub note_path: Option<String>,
    pub archive_path: Option<String>,
}

impl Index {
    pub fn open(path: &Path) -> Result<Index> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).context("creating index folder")?;
        }
        let conn = Connection::open(path).context("opening index")?;
        conn.busy_timeout(Duration::from_secs(30))?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS recordings (
                sha256 TEXT PRIMARY KEY,
                kind TEXT NOT NULL,
                source_name TEXT NOT NULL,
                bytes INTEGER NOT NULL,
                recorded_at TEXT NOT NULL,
                duration_secs REAL,
                status TEXT NOT NULL CHECK (status IN ('done','no-speech','retrying','error')),
                attempts INTEGER NOT NULL,
                next_attempt_at TEXT,
                error_code TEXT,
                note_path TEXT,
                archive_path TEXT,
                processed_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS hashed_files (
                path TEXT PRIMARY KEY,
                bytes INTEGER NOT NULL,
                mtime_ns INTEGER NOT NULL,
                sha256 TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS seen_files (
                kind TEXT NOT NULL,
                path_sha256 TEXT NOT NULL,
                first_seen INTEGER NOT NULL,
                PRIMARY KEY (kind, path_sha256)
            );",
        )
        .context("creating index tables")?;
        Ok(Index(conn))
    }

    /// Opens an existing index for reading only (the `status` command): it
    /// creates nothing and changes nothing. `None` when there is no index yet.
    pub fn open_read_only(path: &Path) -> Result<Option<Index>> {
        if !path.is_file() {
            return Ok(None);
        }
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .context("opening index read-only")?;
        conn.busy_timeout(Duration::from_secs(30))?;
        Ok(Some(Index(conn)))
    }

    /// Number of rows per status.
    pub fn status_counts(&self) -> Result<Vec<(String, u64)>> {
        let mut stmt = self.0.prepare("SELECT status, COUNT(*) FROM recordings GROUP BY status")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The recordings in `error`, oldest first, each with its id `<kind>:<first
    /// 12 hex of the hash>`: the only way a recording is named outside the index.
    pub fn errors(&self) -> Result<Vec<ErrorRow>> {
        let mut stmt = self.0.prepare(
            "SELECT kind || ':' || substr(sha256, 1, 12), source_name, error_code FROM recordings
             WHERE status = 'error' ORDER BY processed_at, sha256",
        )?;
        let rows = stmt.query_map([], |r| Ok(ErrorRow { id: r.get(0)?, source_name: r.get(1)?, error_code: r.get(2)? }))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Number of `done` rows without a note: recordings recorded as handled
    /// without being transcribed.
    pub fn done_without_note(&self) -> Result<u64> {
        let n: i64 =
            self.0.query_row("SELECT COUNT(*) FROM recordings WHERE status = 'done' AND note_path IS NULL", [], |r| r.get(0))?;
        Ok(n as u64)
    }

    /// When a row with a note was last written.
    pub fn last_note_at(&self) -> Result<Option<DateTime<Local>>> {
        let mut stmt = self.0.prepare("SELECT processed_at FROM recordings WHERE note_path IS NOT NULL")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut last = None;
        for at in rows {
            let at = DateTime::parse_from_rfc3339(&at?).ok().map(|t| t.with_timezone(&Local));
            last = last.max(at);
        }
        Ok(last)
    }

    /// Records since when a mirror entry is known to be in its mirror (Unix
    /// seconds), once: a later call for the same entry changes nothing. The
    /// entry is stored only as a hash of its mirror's location and its file
    /// name. Monitoring reads it (`status`); no processing decision depends
    /// on it. Rows written by versions before 0.4.0 were keyed by the file
    /// name alone; they are never read again and are left as they are.
    pub fn note_seen(&self, kind: &str, path_sha256: &str, now: i64) -> Result<()> {
        self.0.execute(
            "INSERT OR IGNORE INTO seen_files (kind, path_sha256, first_seen) VALUES (?1, ?2, ?3)",
            params![kind, path_sha256, now],
        )?;
        Ok(())
    }

    /// Since when this mirror entry is known to be there, if the watcher has
    /// recorded it. An index written before this table existed has no answer.
    pub fn first_seen(&self, kind: &str, path_sha256: &str) -> Result<Option<i64>> {
        let has_table: Option<i64> = self
            .0
            .query_row("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'seen_files'", [], |r| r.get(0))
            .optional()?;
        if has_table.is_none() {
            return Ok(None);
        }
        let seen = self
            .0
            .query_row(
                "SELECT first_seen FROM seen_files WHERE kind = ?1 AND path_sha256 = ?2",
                params![kind, path_sha256],
                |r| r.get(0),
            )
            .optional()?;
        Ok(seen)
    }

    pub fn get(&self, sha256: &str) -> Result<Option<Row>> {
        let row = self
            .0
            .query_row(
                "SELECT status, attempts, next_attempt_at, kind, source_name, recorded_at
                 FROM recordings WHERE sha256 = ?1",
                [sha256],
                |r| {
                    let time = |s: Option<String>| {
                        s.and_then(|s| DateTime::parse_from_rfc3339(&s).ok()).map(|t| t.with_timezone(&Local))
                    };
                    Ok(Row {
                        status: r.get(0)?,
                        attempts: r.get(1)?,
                        next_attempt_at: time(r.get(2)?),
                        kind: r.get(3)?,
                        source_name: r.get(4)?,
                        recorded_at: time(r.get(5)?),
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    /// Insert or update a row. `done` and `no-speech` rows never change (spec 6.1).
    pub fn put(&self, e: &Entry) -> Result<()> {
        self.0.execute(
            "INSERT INTO recordings (sha256, kind, source_name, bytes, recorded_at, duration_secs,
                 status, attempts, next_attempt_at, error_code, note_path, archive_path, processed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
             ON CONFLICT(sha256) DO UPDATE SET
                 duration_secs = excluded.duration_secs, status = excluded.status,
                 attempts = excluded.attempts, next_attempt_at = excluded.next_attempt_at,
                 error_code = excluded.error_code, note_path = excluded.note_path,
                 archive_path = excluded.archive_path, processed_at = excluded.processed_at
             WHERE recordings.status NOT IN ('done', 'no-speech')",
            params![
                e.sha256,
                e.kind,
                e.source_name,
                e.bytes as i64,
                e.recorded_at.to_rfc3339(),
                e.duration_secs,
                e.status,
                e.attempts,
                e.next_attempt_at.map(|t| t.to_rfc3339()),
                e.error_code,
                e.note_path,
                e.archive_path,
                Local::now().to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    pub fn cached_hash(&self, path: &str, bytes: u64, mtime_ns: i64) -> Result<Option<String>> {
        let sha = self
            .0
            .query_row(
                "SELECT sha256 FROM hashed_files WHERE path = ?1 AND bytes = ?2 AND mtime_ns = ?3",
                params![path, bytes as i64, mtime_ns],
                |r| r.get(0),
            )
            .optional()?;
        Ok(sha)
    }

    pub fn store_hash(&self, path: &str, bytes: u64, mtime_ns: i64, sha256: &str) -> Result<()> {
        self.0.execute(
            "INSERT OR REPLACE INTO hashed_files (path, bytes, mtime_ns, sha256) VALUES (?1, ?2, ?3, ?4)",
            params![path, bytes as i64, mtime_ns, sha256],
        )?;
        Ok(())
    }
}
