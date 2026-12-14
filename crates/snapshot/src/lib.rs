//! Snapshot store for MudFish: every crawl run, one snapshot per page per
//! run, and each distinct page body once, addressed by its SHA-256.
//!
//! The on-disk format is specified in `docs/SNAPSHOT_FORMAT.md`; that
//! document, not these types, is the contract for other readers.

#![forbid(unsafe_code)]

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

mod diff;

pub use diff::{Change, DiffOptions, LinkChanges, PageDiff, RunDiff};

/// The format version this crate reads and writes.
pub const FORMAT_VERSION: u32 = 1;

const DB_FILE: &str = "snapshots.sqlite";
const BLOB_DIR: &str = "blobs";

/// Errors from the snapshot store.
#[derive(Debug, Error)]
pub enum SnapshotError {
    #[error("snapshot database error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("snapshot I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("snapshot store format: {0}")]
    Format(String),
}

pub type Result<T, E = SnapshotError> = std::result::Result<T, E>;

/// Lowercase hex SHA-256 of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// How far a run got.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Running,
    Complete,
    Truncated,
    Failed,
}

impl RunStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Complete => "complete",
            Self::Truncated => "truncated",
            Self::Failed => "failed",
        }
    }

    fn parse(value: &str) -> Result<Self> {
        Ok(match value {
            "running" => Self::Running,
            "complete" => Self::Complete,
            "truncated" => Self::Truncated,
            "failed" => Self::Failed,
            other => {
                return Err(SnapshotError::Format(format!(
                    "unknown run status `{other}`"
                )))
            }
        })
    }
}

/// What happened when a run reached a page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// A response arrived (any status).
    Fetched,
    /// The server answered 304 to a revalidation.
    NotModified,
    /// Transport failure, timeout, size limit or SSRF block.
    FetchError,
    /// robots.txt forbids the URL; it was not requested.
    RobotsDisallowed,
    /// The host's circuit breaker was open; it was not requested.
    HostUnavailable,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fetched => "fetched",
            Self::NotModified => "not_modified",
            Self::FetchError => "fetch_error",
            Self::RobotsDisallowed => "robots_disallowed",
            Self::HostUnavailable => "host_unavailable",
        }
    }

    fn parse(value: &str) -> Result<Self> {
        Ok(match value {
            "fetched" => Self::Fetched,
            "not_modified" => Self::NotModified,
            "fetch_error" => Self::FetchError,
            "robots_disallowed" => Self::RobotsDisallowed,
            "host_unavailable" => Self::HostUnavailable,
            other => return Err(SnapshotError::Format(format!("unknown outcome `{other}`"))),
        })
    }
}

/// One crawl run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunRecord {
    pub run_id: String,
    pub seed_url: String,
    pub started_at_ms: u64,
    pub finished_at_ms: Option<u64>,
    pub status: RunStatus,
    pub truncated_by: Option<String>,
    pub crawler: String,
    pub config_json: String,
}

/// One page observed in one run. Field meanings are in `SNAPSHOT_FORMAT.md`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotRecord {
    pub run_id: String,
    pub url: String,
    pub observed_at_ms: u64,
    pub outcome: Outcome,
    pub depth: u32,
    pub discovered_from: Option<String>,
    pub final_url: Option<String>,
    pub status_code: Option<u16>,
    pub content_type: Option<String>,
    pub fetched_via: Option<String>,
    pub body_sha256: Option<String>,
    pub rendered_sha256: Option<String>,
    pub text_sha256: Option<String>,
    pub metadata_sha256: Option<String>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub revalidated_from_run: Option<String>,
    pub error: Option<String>,
}

impl SnapshotRecord {
    /// A record with only the identifying fields set.
    pub fn new(run_id: &str, url: &str, observed_at_ms: u64, outcome: Outcome, depth: u32) -> Self {
        Self {
            run_id: run_id.to_owned(),
            url: url.to_owned(),
            observed_at_ms,
            outcome,
            depth,
            discovered_from: None,
            final_url: None,
            status_code: None,
            content_type: None,
            fetched_via: None,
            body_sha256: None,
            rendered_sha256: None,
            text_sha256: None,
            metadata_sha256: None,
            etag: None,
            last_modified: None,
            revalidated_from_run: None,
            error: None,
        }
    }
}

/// What a revalidation request can send, and the stored body it confirms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Validators {
    pub run_id: String,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub body_sha256: String,
    pub content_type: Option<String>,
}

/// What a purge removed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PurgeReport {
    pub url: String,
    /// Snapshot rows kept as a tombstone.
    pub snapshots: u64,
    /// Blob files deleted.
    pub blobs_deleted: u64,
    /// Blobs kept because another unpurged page has identical content.
    pub blobs_shared: u64,
}

/// A snapshot store directory. Safe to share across threads; writes are
/// serialized on one SQLite connection.
pub struct SnapshotStore {
    dir: PathBuf,
    conn: Mutex<Connection>,
    tmp_counter: AtomicU64,
}

impl SnapshotStore {
    /// Opens (creating if needed) the store in `dir`.
    pub fn open(dir: impl AsRef<Path>) -> Result<Self> {
        let dir = dir.as_ref().to_path_buf();
        fs::create_dir_all(dir.join(BLOB_DIR))?;
        let conn = Connection::open(dir.join(DB_FILE))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.busy_timeout(std::time::Duration::from_secs(10))?;
        conn.execute_batch(SCHEMA)?;
        let version: Option<String> = conn
            .query_row(
                "SELECT value FROM meta WHERE key = 'format_version'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        match version {
            None => {
                conn.execute(
                    "INSERT INTO meta (key, value) VALUES ('format_version', ?1)",
                    params![FORMAT_VERSION.to_string()],
                )?;
            }
            Some(version) if version == FORMAT_VERSION.to_string() => {}
            Some(version) => {
                return Err(SnapshotError::Format(format!(
                    "store format version {version} is not supported (expected {FORMAT_VERSION})"
                )))
            }
        }
        Ok(Self {
            dir,
            conn: Mutex::new(conn),
            tmp_counter: AtomicU64::new(0),
        })
    }

    /// The store directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        // A panic while holding the lock cannot leave SQLite half-written:
        // each statement is atomic. Keep using the connection.
        self.conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Records the start of a run.
    pub fn begin_run(
        &self,
        run_id: &str,
        seed_url: &str,
        started_at_ms: u64,
        crawler: &str,
        config_json: &str,
    ) -> Result<()> {
        self.conn().execute(
            "INSERT INTO runs (run_id, seed_url, started_at_ms, status, crawler, config_json) \
             VALUES (?1, ?2, ?3, 'running', ?4, ?5)",
            params![run_id, seed_url, started_at_ms as i64, crawler, config_json],
        )?;
        Ok(())
    }

    /// Records how a run ended.
    pub fn finish_run(
        &self,
        run_id: &str,
        status: RunStatus,
        truncated_by: Option<&str>,
        finished_at_ms: u64,
    ) -> Result<()> {
        self.conn().execute(
            "UPDATE runs SET status = ?2, truncated_by = ?3, finished_at_ms = ?4 WHERE run_id = ?1",
            params![run_id, status.as_str(), truncated_by, finished_at_ms as i64],
        )?;
        Ok(())
    }

    fn blob_path(&self, sha: &str) -> PathBuf {
        self.dir.join(BLOB_DIR).join(&sha[..2]).join(sha)
    }

    /// Stores `bytes` once under their SHA-256 and returns the hash.
    pub fn put_blob(&self, bytes: &[u8], now_ms: u64) -> Result<String> {
        let sha = sha256_hex(bytes);
        let path = self.blob_path(&sha);
        if !path.exists() {
            let parent = path.parent().expect("blob path has a parent");
            fs::create_dir_all(parent)?;
            // Write to a unique temporary name, then rename: a reader never
            // sees a partial blob, and concurrent writers of the same bytes
            // both succeed.
            let tmp = parent.join(format!(
                ".{sha}.{}.{}.tmp",
                std::process::id(),
                self.tmp_counter.fetch_add(1, Ordering::Relaxed)
            ));
            let mut file = fs::File::create(&tmp)?;
            file.write_all(bytes)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp, &path)?;
        }
        self.conn().execute(
            "INSERT INTO blobs (sha256, size, stored_at_ms) VALUES (?1, ?2, ?3) \
             ON CONFLICT(sha256) DO UPDATE SET purged_at_ms = NULL",
            params![sha, bytes.len() as i64, now_ms as i64],
        )?;
        Ok(sha)
    }

    /// Reads a stored body. `None` if it was never stored or was purged.
    pub fn read_blob(&self, sha256: &str) -> Result<Option<Vec<u8>>> {
        if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(None);
        }
        match fs::read(self.blob_path(sha256)) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    /// Whether `url` has been purged.
    pub fn is_purged(&self, url: &str) -> Result<bool> {
        let purged: Option<Option<i64>> = self
            .conn()
            .query_row(
                "SELECT purged_at_ms FROM pages WHERE url = ?1",
                params![url],
                |row| row.get(0),
            )
            .optional()?;
        Ok(matches!(purged, Some(Some(_))))
    }

    /// Records one snapshot, registering the page on first sight.
    pub fn record(&self, snapshot: &SnapshotRecord) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT OR IGNORE INTO pages (url, first_seen_run, first_seen_ms) VALUES (?1, ?2, ?3)",
            params![
                snapshot.url,
                snapshot.run_id,
                snapshot.observed_at_ms as i64
            ],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO snapshots (run_id, url, observed_at_ms, outcome, depth, \
             discovered_from, final_url, status_code, content_type, fetched_via, body_sha256, \
             rendered_sha256, text_sha256, metadata_sha256, etag, last_modified, \
             revalidated_from_run, error) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
            params![
                snapshot.run_id,
                snapshot.url,
                snapshot.observed_at_ms as i64,
                snapshot.outcome.as_str(),
                i64::from(snapshot.depth),
                snapshot.discovered_from,
                snapshot.final_url,
                snapshot.status_code.map(i64::from),
                snapshot.content_type,
                snapshot.fetched_via,
                snapshot.body_sha256,
                snapshot.rendered_sha256,
                snapshot.text_sha256,
                snapshot.metadata_sha256,
                snapshot.etag,
                snapshot.last_modified,
                snapshot.revalidated_from_run,
                snapshot.error,
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// The validators of `url`'s latest 200 (or confirmed 304) snapshot whose
    /// body is still stored, if it has any. `None` for purged pages.
    pub fn validators(&self, url: &str) -> Result<Option<Validators>> {
        let found = self
            .conn()
            .query_row(
                "SELECT s.run_id, s.etag, s.last_modified, s.body_sha256, s.content_type \
                 FROM snapshots s \
                 JOIN pages p ON p.url = s.url \
                 JOIN blobs b ON b.sha256 = s.body_sha256 \
                 WHERE s.url = ?1 AND p.purged_at_ms IS NULL AND b.purged_at_ms IS NULL \
                   AND s.outcome IN ('fetched', 'not_modified') \
                   AND s.status_code IN (200, 304) \
                   AND (s.etag IS NOT NULL OR s.last_modified IS NOT NULL) \
                 ORDER BY s.observed_at_ms DESC LIMIT 1",
                params![url],
                |row| {
                    Ok(Validators {
                        run_id: row.get(0)?,
                        etag: row.get(1)?,
                        last_modified: row.get(2)?,
                        body_sha256: row.get(3)?,
                        content_type: row.get(4)?,
                    })
                },
            )
            .optional()?;
        Ok(found)
    }

    /// All runs, oldest first.
    pub fn runs(&self) -> Result<Vec<RunRecord>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT run_id, seed_url, started_at_ms, finished_at_ms, status, truncated_by, \
             crawler, config_json FROM runs ORDER BY started_at_ms, run_id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, Option<i64>>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, String>(7)?,
            ))
        })?;
        let mut runs = Vec::new();
        for row in rows {
            let (run_id, seed_url, started, finished, status, truncated_by, crawler, config_json) =
                row?;
            runs.push(RunRecord {
                run_id,
                seed_url,
                started_at_ms: started as u64,
                finished_at_ms: finished.map(|ms| ms as u64),
                status: RunStatus::parse(&status)?,
                truncated_by,
                crawler,
                config_json,
            });
        }
        Ok(runs)
    }

    /// Every snapshot in `run_id`, ordered by URL.
    pub fn snapshots(&self, run_id: &str) -> Result<Vec<SnapshotRecord>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {SNAPSHOT_COLUMNS} FROM snapshots WHERE run_id = ?1 ORDER BY url"
        ))?;
        let rows = stmt.query_map(params![run_id], read_snapshot_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?.into_record()?);
        }
        Ok(out)
    }

    /// Every snapshot of `url`, oldest first.
    pub fn history(&self, url: &str) -> Result<Vec<SnapshotRecord>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {SNAPSHOT_COLUMNS} FROM snapshots WHERE url = ?1 ORDER BY observed_at_ms"
        ))?;
        let rows = stmt.query_map(params![url], read_snapshot_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?.into_record()?);
        }
        Ok(out)
    }

    /// Deletes the stored content of `url`, keeping its snapshot rows and
    /// hashes as a tombstone. Blobs that another unpurged page references
    /// (identical content) are kept.
    pub fn purge_page(&self, url: &str, now_ms: u64) -> Result<PurgeReport> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let updated = tx.execute(
            "UPDATE pages SET purged_at_ms = COALESCE(purged_at_ms, ?2) WHERE url = ?1",
            params![url, now_ms as i64],
        )?;
        if updated == 0 {
            return Err(SnapshotError::Format(format!(
                "no page `{url}` in this store"
            )));
        }
        let snapshots: i64 = tx.query_row(
            "SELECT COUNT(*) FROM snapshots WHERE url = ?1",
            params![url],
            |row| row.get(0),
        )?;
        let mut shas: Vec<String> = Vec::new();
        {
            let mut stmt = tx.prepare(
                "SELECT body_sha256 FROM snapshots WHERE url = ?1 AND body_sha256 IS NOT NULL \
                 UNION SELECT rendered_sha256 FROM snapshots WHERE url = ?1 \
                 AND rendered_sha256 IS NOT NULL",
            )?;
            let rows = stmt.query_map(params![url], |row| row.get::<_, String>(0))?;
            for row in rows {
                shas.push(row?);
            }
        }
        let mut report = PurgeReport {
            url: url.to_owned(),
            snapshots: snapshots as u64,
            ..PurgeReport::default()
        };
        let mut to_delete = Vec::new();
        for sha in shas {
            let shared: i64 = tx.query_row(
                "SELECT COUNT(*) FROM snapshots s JOIN pages p ON p.url = s.url \
                 WHERE p.purged_at_ms IS NULL AND (s.body_sha256 = ?1 OR s.rendered_sha256 = ?1)",
                params![sha],
                |row| row.get(0),
            )?;
            if shared > 0 {
                report.blobs_shared += 1;
            } else {
                tx.execute(
                    "UPDATE blobs SET purged_at_ms = COALESCE(purged_at_ms, ?2) WHERE sha256 = ?1",
                    params![sha, now_ms as i64],
                )?;
                to_delete.push(sha);
            }
        }
        tx.commit()?;
        drop(conn);
        for sha in to_delete {
            match fs::remove_file(self.blob_path(&sha)) {
                Ok(()) => report.blobs_deleted += 1,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(err.into()),
            }
        }
        Ok(report)
    }
}

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS runs (
    run_id TEXT PRIMARY KEY,
    seed_url TEXT NOT NULL,
    started_at_ms INTEGER NOT NULL,
    finished_at_ms INTEGER,
    status TEXT NOT NULL,
    truncated_by TEXT,
    crawler TEXT NOT NULL,
    config_json TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS pages (
    url TEXT PRIMARY KEY,
    first_seen_run TEXT NOT NULL,
    first_seen_ms INTEGER NOT NULL,
    purged_at_ms INTEGER
);
CREATE TABLE IF NOT EXISTS snapshots (
    run_id TEXT NOT NULL,
    url TEXT NOT NULL,
    observed_at_ms INTEGER NOT NULL,
    outcome TEXT NOT NULL,
    depth INTEGER NOT NULL,
    discovered_from TEXT,
    final_url TEXT,
    status_code INTEGER,
    content_type TEXT,
    fetched_via TEXT,
    body_sha256 TEXT,
    rendered_sha256 TEXT,
    text_sha256 TEXT,
    metadata_sha256 TEXT,
    etag TEXT,
    last_modified TEXT,
    revalidated_from_run TEXT,
    error TEXT,
    PRIMARY KEY (run_id, url)
);
CREATE INDEX IF NOT EXISTS idx_snapshots_url ON snapshots(url, observed_at_ms);
CREATE TABLE IF NOT EXISTS blobs (
    sha256 TEXT PRIMARY KEY,
    size INTEGER NOT NULL,
    stored_at_ms INTEGER NOT NULL,
    purged_at_ms INTEGER
);
"#;

const SNAPSHOT_COLUMNS: &str = "run_id, url, observed_at_ms, outcome, depth, discovered_from, \
     final_url, status_code, content_type, fetched_via, body_sha256, rendered_sha256, \
     text_sha256, metadata_sha256, etag, last_modified, revalidated_from_run, error";

/// A snapshot row before its `outcome` text is validated.
struct RawSnapshot {
    record: SnapshotRecord,
    outcome: String,
}

impl RawSnapshot {
    fn into_record(self) -> Result<SnapshotRecord> {
        let mut record = self.record;
        record.outcome = Outcome::parse(&self.outcome)?;
        Ok(record)
    }
}

fn read_snapshot_row(row: &Row<'_>) -> rusqlite::Result<RawSnapshot> {
    let mut record = SnapshotRecord::new(
        &row.get::<_, String>(0)?,
        &row.get::<_, String>(1)?,
        row.get::<_, i64>(2)? as u64,
        Outcome::Fetched,
        row.get::<_, i64>(4)? as u32,
    );
    record.discovered_from = row.get(5)?;
    record.final_url = row.get(6)?;
    record.status_code = row.get::<_, Option<i64>>(7)?.map(|code| code as u16);
    record.content_type = row.get(8)?;
    record.fetched_via = row.get(9)?;
    record.body_sha256 = row.get(10)?;
    record.rendered_sha256 = row.get(11)?;
    record.text_sha256 = row.get(12)?;
    record.metadata_sha256 = row.get(13)?;
    record.etag = row.get(14)?;
    record.last_modified = row.get(15)?;
    record.revalidated_from_run = row.get(16)?;
    record.error = row.get(17)?;
    Ok(RawSnapshot {
        record,
        outcome: row.get(3)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store() -> (PathBuf, SnapshotStore) {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "mudfish-snapshot-test-{}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let store = SnapshotStore::open(&dir).unwrap();
        (dir, store)
    }

    fn fetched(run: &str, url: &str, at: u64, body: &str) -> SnapshotRecord {
        let mut record = SnapshotRecord::new(run, url, at, Outcome::Fetched, 0);
        record.status_code = Some(200);
        record.body_sha256 = Some(sha256_hex(body.as_bytes()));
        record.etag = Some(format!("\"{at}\""));
        record
    }

    #[test]
    fn blobs_are_stored_once_and_read_back() {
        let (dir, store) = temp_store();
        let a = store.put_blob(b"hello", 1).unwrap();
        let b = store.put_blob(b"hello", 2).unwrap();
        assert_eq!(a, b);
        assert_eq!(a, sha256_hex(b"hello"));
        assert_eq!(store.read_blob(&a).unwrap().as_deref(), Some(&b"hello"[..]));
        assert_eq!(store.read_blob(&"0".repeat(64)).unwrap(), None);
        assert_eq!(store.read_blob("../../etc/passwd").unwrap(), None);
        let files: Vec<_> = fs::read_dir(dir.join(BLOB_DIR).join(&a[..2]))
            .unwrap()
            .collect();
        assert_eq!(files.len(), 1, "no temporary files left behind");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn runs_and_snapshots_round_trip() {
        let (dir, store) = temp_store();
        store
            .begin_run("r1", "https://e.com/", 10, "mudfish/test", "{}")
            .unwrap();
        let mut record = fetched("r1", "https://e.com/", 11, "<p>a</p>");
        record.text_sha256 = Some(sha256_hex(b"a"));
        store.record(&record).unwrap();
        store
            .finish_run("r1", RunStatus::Truncated, Some("max_urls"), 12)
            .unwrap();

        let runs = store.runs().unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].status, RunStatus::Truncated);
        assert_eq!(runs[0].truncated_by.as_deref(), Some("max_urls"));
        assert_eq!(runs[0].finished_at_ms, Some(12));
        assert_eq!(store.snapshots("r1").unwrap(), vec![record.clone()]);
        assert_eq!(store.history("https://e.com/").unwrap(), vec![record]);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn validators_come_from_the_latest_stored_200() {
        let (dir, store) = temp_store();
        let url = "https://e.com/p";
        assert_eq!(store.validators(url).unwrap(), None);

        store.put_blob(b"v1", 1).unwrap();
        store.record(&fetched("r1", url, 1, "v1")).unwrap();
        store.put_blob(b"v2", 2).unwrap();
        store.record(&fetched("r2", url, 2, "v2")).unwrap();
        let mut error = SnapshotRecord::new("r3", url, 3, Outcome::FetchError, 0);
        error.error = Some("timeout".into());
        store.record(&error).unwrap();

        let v = store.validators(url).unwrap().unwrap();
        assert_eq!(v.run_id, "r2");
        assert_eq!(v.etag.as_deref(), Some("\"2\""));
        assert_eq!(v.body_sha256, sha256_hex(b"v2"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn purge_deletes_unshared_content_and_keeps_tombstones() {
        let (dir, store) = temp_store();
        let private = "https://e.com/person";
        let other = "https://e.com/mirror";
        for (run, at, body) in [("r1", 1, "secret v1"), ("r2", 2, "shared")] {
            let sha = store.put_blob(body.as_bytes(), at).unwrap();
            store.record(&fetched(run, private, at, body)).unwrap();
            assert_eq!(sha, sha256_hex(body.as_bytes()));
        }
        store.record(&fetched("r2", other, 2, "shared")).unwrap();

        let report = store.purge_page(private, 5).unwrap();
        assert_eq!(report.snapshots, 2);
        assert_eq!(report.blobs_deleted, 1);
        assert_eq!(report.blobs_shared, 1);
        assert_eq!(store.read_blob(&sha256_hex(b"secret v1")).unwrap(), None);
        assert!(store.read_blob(&sha256_hex(b"shared")).unwrap().is_some());
        assert!(store.is_purged(private).unwrap());
        assert!(!store.is_purged(other).unwrap());
        assert_eq!(store.validators(private).unwrap(), None);
        assert_eq!(
            store.history(private).unwrap().len(),
            2,
            "tombstone rows kept"
        );
        assert!(store.purge_page("https://e.com/never", 6).is_err());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn reopening_keeps_data_and_rejects_other_versions() {
        let (dir, store) = temp_store();
        store
            .begin_run("r1", "https://e.com/", 1, "c", "{}")
            .unwrap();
        drop(store);
        let store = SnapshotStore::open(&dir).unwrap();
        assert_eq!(store.runs().unwrap().len(), 1);
        store
            .conn()
            .execute(
                "UPDATE meta SET value = '99' WHERE key = 'format_version'",
                [],
            )
            .unwrap();
        drop(store);
        assert!(matches!(
            SnapshotStore::open(&dir),
            Err(SnapshotError::Format(_))
        ));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn records_serialize_with_snake_case_enums() {
        let record = SnapshotRecord::new("r", "u", 1, Outcome::NotModified, 0);
        let json = serde_json::to_value(&record).unwrap();
        assert_eq!(json["outcome"], "not_modified");
    }
}
