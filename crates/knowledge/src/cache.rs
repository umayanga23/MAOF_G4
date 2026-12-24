//! Web results kept for a while, so the same question is not asked twice, with
//! the time they were fetched so old ones are fetched again.
use crate::now_ms;
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

/// Nothing is kept longer than this.
const KEEP: Duration = Duration::from_secs(30 * 24 * 60 * 60);

pub struct Cache(Mutex<Connection>);

impl Cache {
    pub fn open(file: &Path) -> Result<Self, String> {
        let db = Connection::open(file).map_err(|e| e.to_string())?;
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA busy_timeout=5000; CREATE TABLE IF NOT EXISTS saved(key TEXT PRIMARY KEY, value TEXT NOT NULL, at INTEGER NOT NULL);").map_err(|e| e.to_string())?;
        db.execute("DELETE FROM saved WHERE at<?1", [now_ms() as i64 - KEEP.as_millis() as i64]).map_err(|e| e.to_string())?;
        Ok(Self(Mutex::new(db)))
    }
    /// The value and when it was saved, if it is not older than `age`.
    pub fn get(&self, key: &str, age: Duration) -> Option<(String, u64)> {
        let db = self.0.lock().unwrap_or_else(|p| p.into_inner());
        let after = now_ms().saturating_sub(age.as_millis() as u64) as i64;
        db.query_row("SELECT value, at FROM saved WHERE key=?1 AND at>=?2", params![key, after], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64))).optional().ok().flatten()
    }
    /// Best effort: a result that cannot be saved is still used.
    pub fn put(&self, key: &str, value: &str) {
        let db = self.0.lock().unwrap_or_else(|p| p.into_inner());
        let _ = db.execute("INSERT OR REPLACE INTO saved(key, value, at) VALUES(?1,?2,?3)", params![key, value, now_ms() as i64]);
    }
    pub fn has(&self, key: &str) -> bool {
        self.get(key, KEEP).is_some()
    }
}
