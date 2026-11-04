//! One local writer over a SQLite workspace database (`workspace.db`).
//! Each `save` is one transaction: only rows whose JSON changed are written, and run
//! events are appended, so the full event history outlives the in-memory window.
use domain::prototype::{Event, Run, Workspace};
use fs2::FileExt;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, Transaction};
use std::{
    collections::{hash_map::DefaultHasher, HashMap},
    fs::{self, File, OpenOptions},
    hash::{Hash, Hasher},
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
};
const MAX_CHECKPOINT_BYTES: usize = 100 * 1024 * 1024;
const DB_FILE: &str = "workspace.db";
/// Checkpoint format before SQLite; imported once, then kept as `workspace.json.imported`.
const LEGACY_JSON: &str = "workspace.json";
/// Matches the per-run event window kept by `orchestrator::prototype::event`.
const EVENTS_IN_MEMORY: i64 = 2000;
/// Applied in order; `PRAGMA user_version` records how many have run.
const MIGRATIONS: &[&str] = &[r#"
CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE agents(id TEXT PRIMARY KEY, position INTEGER NOT NULL, name TEXT NOT NULL, data TEXT NOT NULL);
CREATE TABLE workflows(id TEXT PRIMARY KEY, position INTEGER NOT NULL, name TEXT NOT NULL, data TEXT NOT NULL);
CREATE TABLE documents(id TEXT PRIMARY KEY, position INTEGER NOT NULL, name TEXT NOT NULL, data TEXT NOT NULL);
CREATE TABLE runs(id TEXT PRIMARY KEY, position INTEGER NOT NULL, name TEXT NOT NULL, status TEXT NOT NULL,
  started_at INTEGER NOT NULL, finished_at INTEGER, data TEXT NOT NULL);
CREATE TABLE events(run_id TEXT NOT NULL REFERENCES runs(id) ON DELETE CASCADE, sequence INTEGER NOT NULL,
  at_ms INTEGER NOT NULL, kind TEXT NOT NULL, task_id TEXT, message TEXT NOT NULL, PRIMARY KEY(run_id, sequence));
CREATE INDEX events_by_kind ON events(kind);
"#];
const TABLES: [&str; 4] = ["agents", "workflows", "documents", "runs"];

/// One serialized row; runs carry extra indexed columns.
struct Row {
    table: &'static str,
    id: String,
    position: i64,
    name: String,
    run: Option<(String, i64, Option<i64>)>,
    data: String,
}
impl Row {
    fn fingerprint(&self) -> u64 {
        let mut h = DefaultHasher::new();
        (self.position, &self.name, &self.run, &self.data).hash(&mut h);
        h.finish()
    }
}
/// What is already on disk, so a save only touches changed rows and new events.
#[derive(Default)]
struct Saved {
    meta: HashMap<String, String>,
    rows: HashMap<(&'static str, String), u64>,
    last_event: HashMap<String, u64>,
}

pub struct Store {
    directory: PathBuf,
    db: Mutex<Connection>,
    saved: Mutex<Saved>,
    _lock: File,
}
fn sql(e: rusqlite::Error) -> String {
    format!("Workspace database error: {e}")
}
fn json(e: serde_json::Error) -> String {
    format!("Workspace data could not be encoded: {e}")
}
impl Store {
    pub fn open(directory: &Path) -> Result<Self, String> {
        fs::create_dir_all(directory).map_err(|e| e.to_string())?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(directory.join("workspace.lock"))
            .map_err(|e| e.to_string())?;
        lock.try_lock_exclusive()
            .map_err(|_| "This workspace is already open in another app process.".to_string())?;
        let mut db = Connection::open(directory.join(DB_FILE)).map_err(sql)?;
        // WAL keeps readers (exports, tests) off the writer; FULL syncs every commit to disk.
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON; PRAGMA busy_timeout=5000;")
            .map_err(sql)?;
        migrate(&mut db)?;
        let saved = prime(&db)?;
        Ok(Self {
            directory: directory.to_owned(),
            db: Mutex::new(db),
            saved: Mutex::new(saved),
            _lock: lock,
        })
    }
    pub fn directory(&self) -> &Path {
        &self.directory
    }
    pub fn load(&self) -> Result<Option<Workspace>, String> {
        if let Some(w) = read(&self.db.lock().unwrap())? {
            return Ok(Some(w));
        }
        let legacy = self.directory.join(LEGACY_JSON);
        if !legacy.exists() {
            return Ok(None);
        }
        let w = read_legacy(&legacy)?;
        self.save(&w)?;
        fs::rename(&legacy, self.directory.join("workspace.json.imported"))
            .map_err(|e| e.to_string())?;
        Ok(Some(w))
    }
    /// Reads the committed workspace without taking the lock (tests and diagnostics).
    pub fn read_saved(directory: &Path) -> Result<Option<Workspace>, String> {
        let db =
            Connection::open_with_flags(directory.join(DB_FILE), OpenFlags::SQLITE_OPEN_READ_ONLY)
                .map_err(sql)?;
        read(&db)
    }
    pub fn save(&self, workspace: &Workspace) -> Result<(), String> {
        self.save_with_limit(workspace, MAX_CHECKPOINT_BYTES)
    }
    fn save_with_limit(&self, workspace: &Workspace, limit: usize) -> Result<(), String> {
        #[cfg(feature = "test-hooks")]
        if self.directory.join("fail-writes").exists() {
            return Err("Checkpoint write failed (test hook).".into());
        }
        // Encode and bound everything before touching the database.
        let meta = vec![
            (
                "schema_version".to_string(),
                workspace.schema_version.to_string(),
            ),
            (
                "settings".to_string(),
                serde_json::to_string(&workspace.settings).map_err(json)?,
            ),
        ];
        let rows = rows(workspace)?;
        let bytes: usize = meta.iter().map(|(_, v)| v.len()).sum::<usize>()
            + rows.iter().map(|r| r.data.len()).sum::<usize>();
        if bytes > limit {
            return Err("Checkpoint exceeds the supported byte limit.".into());
        }
        let mut db = self.db.lock().unwrap();
        let mut saved = self.saved.lock().unwrap();
        let tx = db.transaction().map_err(sql)?;
        let next = write(&tx, &saved, &meta, &rows, &workspace.runs)?;
        tx.commit().map_err(sql)?;
        *saved = next;
        Ok(())
    }
    pub fn export(&self, name: &str, bytes: &[u8]) -> Result<String, String> {
        if name.is_empty()
            || !name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
            || name.contains("..")
        {
            return Err("Invalid export name.".into());
        }
        let dir = self.directory.join("exports");
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let path = dir.join(name);
        let mut f = File::create(&path).map_err(|e| e.to_string())?;
        f.write_all(bytes)
            .and_then(|_| f.sync_all())
            .map_err(|e| e.to_string())?;
        Ok(path.to_string_lossy().into_owned())
    }
}

fn migrate(db: &mut Connection) -> Result<(), String> {
    let version = db
        .query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
        .map_err(sql)? as usize;
    if version > MIGRATIONS.len() {
        return Err(
            "This workspace was saved by a newer version of the app; it was left unchanged.".into(),
        );
    }
    for (i, step) in MIGRATIONS.iter().enumerate().skip(version) {
        let tx = db.transaction().map_err(sql)?;
        tx.execute_batch(step).map_err(sql)?;
        tx.execute_batch(&format!("PRAGMA user_version={}", i + 1))
            .map_err(sql)?;
        tx.commit().map_err(sql)?;
    }
    Ok(())
}

fn rows(w: &Workspace) -> Result<Vec<Row>, String> {
    let mut out = Vec::new();
    let mut add = |table, id: &str, position: usize, name: &str, run, data: String| {
        out.push(Row {
            table,
            id: id.into(),
            position: position as i64,
            name: name.into(),
            run,
            data,
        });
    };
    for (i, a) in w.agents.iter().enumerate() {
        add(
            "agents",
            &a.id,
            i,
            &a.name,
            None,
            serde_json::to_string(a).map_err(json)?,
        );
    }
    for (i, f) in w.workflows.iter().enumerate() {
        add(
            "workflows",
            &f.id,
            i,
            &f.name,
            None,
            serde_json::to_string(f).map_err(json)?,
        );
    }
    for (i, d) in w.documents.iter().enumerate() {
        add(
            "documents",
            &d.id,
            i,
            &d.name,
            None,
            serde_json::to_string(d).map_err(json)?,
        );
    }
    for (i, r) in w.runs.iter().enumerate() {
        // Events live in their own append-only table, not in the run row.
        let mut value = serde_json::to_value(r).map_err(json)?;
        value["events"] = serde_json::Value::Array(vec![]);
        let status = serde_json::to_value(r.status)
            .map_err(json)?
            .as_str()
            .unwrap_or_default()
            .to_string();
        add(
            "runs",
            &r.id,
            i,
            &r.name,
            Some((status, r.started_at as i64, r.finished_at.map(|f| f as i64))),
            value.to_string(),
        );
    }
    Ok(out)
}

fn write(
    tx: &Transaction,
    saved: &Saved,
    meta: &[(String, String)],
    rows: &[Row],
    runs: &[Run],
) -> Result<Saved, String> {
    let mut next = Saved::default();
    for (key, value) in meta {
        if saved.meta.get(key) != Some(value) {
            tx.execute("INSERT INTO meta(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value", params![key, value]).map_err(sql)?;
        }
        next.meta.insert(key.clone(), value.clone());
    }
    for row in rows {
        let key = (row.table, row.id.clone());
        let fingerprint = row.fingerprint();
        if saved.rows.get(&key) != Some(&fingerprint) {
            match &row.run {
                Some((status, started, finished)) => tx.execute(
                    "INSERT INTO runs(id,position,name,status,started_at,finished_at,data) VALUES(?1,?2,?3,?4,?5,?6,?7)
                     ON CONFLICT(id) DO UPDATE SET position=excluded.position,name=excluded.name,status=excluded.status,
                     started_at=excluded.started_at,finished_at=excluded.finished_at,data=excluded.data",
                    params![row.id, row.position, row.name, status, started, finished, row.data],
                ),
                None => tx.execute(
                    &format!("INSERT INTO {0}(id,position,name,data) VALUES(?1,?2,?3,?4)
                              ON CONFLICT(id) DO UPDATE SET position=excluded.position,name=excluded.name,data=excluded.data", row.table),
                    params![row.id, row.position, row.name, row.data],
                ),
            }
            .map_err(sql)?;
        }
        next.rows.insert(key, fingerprint);
    }
    for key in saved.rows.keys().filter(|k| !next.rows.contains_key(*k)) {
        tx.execute(
            &format!("DELETE FROM {} WHERE id=?1", key.0),
            params![key.1],
        )
        .map_err(sql)?;
    }
    for run in runs {
        let last = saved.last_event.get(&run.id).copied().unwrap_or(0);
        let mut insert = tx
            .prepare_cached("INSERT OR IGNORE INTO events(run_id,sequence,at_ms,kind,task_id,message) VALUES(?1,?2,?3,?4,?5,?6)")
            .map_err(sql)?;
        for e in run.events.iter().filter(|e| e.sequence > last) {
            insert
                .execute(params![
                    run.id,
                    e.sequence as i64,
                    e.at_ms as i64,
                    e.kind,
                    e.task_id,
                    e.message
                ])
                .map_err(sql)?;
        }
        next.last_event.insert(
            run.id.clone(),
            run.events.last().map_or(last, |e| e.sequence.max(last)),
        );
    }
    Ok(next)
}

/// Fingerprints of what is on disk, so the first save after opening writes only changes.
fn prime(db: &Connection) -> Result<Saved, String> {
    let mut saved = Saved::default();
    let mut meta = db.prepare("SELECT key,value FROM meta").map_err(sql)?;
    for kv in meta
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(sql)?
    {
        let (k, v): (String, String) = kv.map_err(sql)?;
        saved.meta.insert(k, v);
    }
    for table in TABLES {
        let columns = if table == "runs" {
            "id,position,name,data,status,started_at,finished_at"
        } else {
            "id,position,name,data"
        };
        let mut q = db
            .prepare(&format!("SELECT {columns} FROM {table}"))
            .map_err(sql)?;
        let found = q
            .query_map([], |r| {
                let run = if table == "runs" {
                    Some((r.get(4)?, r.get(5)?, r.get(6)?))
                } else {
                    None
                };
                Ok(Row {
                    table,
                    id: r.get(0)?,
                    position: r.get(1)?,
                    name: r.get(2)?,
                    run,
                    data: r.get(3)?,
                })
            })
            .map_err(sql)?;
        for row in found {
            let row = row.map_err(sql)?;
            saved
                .rows
                .insert((table, row.id.clone()), row.fingerprint());
        }
    }
    let mut last = db
        .prepare("SELECT run_id, MAX(sequence) FROM events GROUP BY run_id")
        .map_err(sql)?;
    for kv in last
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
        .map_err(sql)?
    {
        let (run, seq) = kv.map_err(sql)?;
        saved.last_event.insert(run, seq as u64);
    }
    Ok(saved)
}

fn read(db: &Connection) -> Result<Option<Workspace>, String> {
    let meta = |key: &str| {
        db.query_row("SELECT value FROM meta WHERE key=?1", [key], |r| {
            r.get::<_, String>(0)
        })
        .optional()
        .map_err(sql)
    };
    let Some(version) = meta("schema_version")? else {
        return Ok(None);
    };
    if version != "1" {
        return Err("Unsupported checkpoint version; original preserved.".into());
    }
    let settings = meta("settings")?.ok_or("Workspace database is missing its settings.")?;
    fn list<T: serde::de::DeserializeOwned>(
        db: &Connection,
        table: &str,
    ) -> Result<Vec<T>, String> {
        let mut q = db
            .prepare(&format!("SELECT data FROM {table} ORDER BY position"))
            .map_err(sql)?;
        let rows = q.query_map([], |r| r.get::<_, String>(0)).map_err(sql)?;
        rows.map(|d| {
            serde_json::from_str(&d.map_err(sql)?).map_err(|e| {
                format!("Workspace database could not be read; original preserved: {e}")
            })
        })
        .collect()
    }
    let mut runs: Vec<Run> = list(db, "runs")?;
    let mut events = db
        .prepare("SELECT sequence,at_ms,kind,task_id,message FROM (SELECT * FROM events WHERE run_id=?1 ORDER BY sequence DESC LIMIT ?2) ORDER BY sequence")
        .map_err(sql)?;
    for run in &mut runs {
        run.events = events
            .query_map(params![run.id, EVENTS_IN_MEMORY], |r| {
                Ok(Event {
                    sequence: r.get::<_, i64>(0)? as u64,
                    at_ms: r.get::<_, i64>(1)? as u64,
                    kind: r.get(2)?,
                    task_id: r.get(3)?,
                    message: r.get(4)?,
                })
            })
            .map_err(sql)?
            .collect::<Result<_, _>>()
            .map_err(sql)?;
    }
    Ok(Some(Workspace {
        schema_version: 1,
        settings: serde_json::from_str(&settings)
            .map_err(|e| format!("Workspace settings could not be read: {e}"))?,
        agents: list(db, "agents")?,
        workflows: list(db, "workflows")?,
        runs,
        documents: list(db, "documents")?,
    }))
}

fn read_legacy(path: &Path) -> Result<Workspace, String> {
    if fs::metadata(path).map_err(|e| e.to_string())?.len() > MAX_CHECKPOINT_BYTES as u64 {
        return Err("Checkpoint is too large.".into());
    }
    let bytes = fs::read(path).map_err(|e| e.to_string())?;
    let w: Workspace = serde_json::from_slice(&bytes)
        .map_err(|e| format!("Checkpoint could not be read; original preserved: {e}"))?;
    if w.schema_version != 1 {
        return Err("Unsupported checkpoint version; original preserved.".into());
    }
    Ok(w)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn path() -> PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.cache/storage-tests");
        root.join(format!(
            "{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ))
    }
    fn empty() -> Workspace {
        Workspace {
            schema_version: 1,
            settings: Default::default(),
            agents: vec![],
            workflows: vec![],
            runs: vec![],
            documents: vec![],
        }
    }
    /// A workspace with one run, built from serde so this crate needs no orchestrator dependency.
    fn seeded() -> Workspace {
        let mut w = empty();
        w.runs.push(
            serde_json::from_value(serde_json::json!({
                "id": "run-1", "name": "Research brief", "prompt": "p", "status": "running",
                "settings": serde_json::to_value(domain::prototype::Settings::default()).unwrap(),
                "started_at": 1000, "finished_at": null, "tasks": [], "events": [], "artifacts": [],
                "clock": 0, "event_sequence": 0, "api_calls": 0, "tool_calls": 0
            }))
            .unwrap(),
        );
        w
    }
    fn push_event(run: &mut Run, n: u64) {
        run.event_sequence += 1;
        run.events.push(Event {
            sequence: run.event_sequence,
            at_ms: 1000 + n,
            kind: "dispatch".into(),
            task_id: None,
            message: format!("event {n}"),
        });
    }
    #[test]
    fn exclusive_lock_and_replacement_survive_reopening() {
        let directory = path();
        let store = Store::open(&directory).unwrap();
        assert!(Store::open(&directory).is_err());
        let mut w = empty();
        store.save(&w).unwrap();
        w.settings.worker_slots = 4;
        store.save(&w).unwrap();
        drop(store);
        let reopened = Store::open(&directory).unwrap();
        assert_eq!(reopened.load().unwrap().unwrap().settings.worker_slots, 4);
        assert!(reopened.export("../escape.json", b"test").is_err());
    }
    #[test]
    fn malformed_legacy_checkpoint_is_not_silently_reset() {
        let directory = path();
        let store = Store::open(&directory).unwrap();
        let file = directory.join(LEGACY_JSON);
        fs::write(&file, "incomplete-json").unwrap();
        assert!(store.load().is_err());
        assert_eq!(fs::read_to_string(file).unwrap(), "incomplete-json");
        assert!(Store::read_saved(&directory).unwrap().is_none());
    }
    #[test]
    fn legacy_json_is_imported_once_and_kept_as_backup() {
        let directory = path();
        fs::create_dir_all(&directory).unwrap();
        let mut legacy = seeded();
        legacy.settings.worker_slots = 3;
        fs::write(
            directory.join(LEGACY_JSON),
            serde_json::to_vec(&legacy).unwrap(),
        )
        .unwrap();
        let store = Store::open(&directory).unwrap();
        let loaded = store.load().unwrap().unwrap();
        assert_eq!(loaded.settings.worker_slots, 3);
        assert_eq!(loaded.runs[0].id, "run-1");
        assert!(!directory.join(LEGACY_JSON).exists());
        assert!(directory.join("workspace.json.imported").exists());
        assert_eq!(
            Store::read_saved(&directory)
                .unwrap()
                .unwrap()
                .settings
                .worker_slots,
            3
        );
    }
    #[test]
    fn oversized_encoding_preserves_previous_checkpoint() {
        let directory = path();
        let store = Store::open(&directory).unwrap();
        let mut workspace = empty();
        store.save(&workspace).unwrap();
        workspace.settings.worker_slots = 7;
        assert!(store
            .save_with_limit(&workspace, 16)
            .unwrap_err()
            .contains("byte limit"));
        assert_ne!(
            Store::read_saved(&directory)
                .unwrap()
                .unwrap()
                .settings
                .worker_slots,
            7
        );
    }
    #[test]
    fn events_are_appended_and_survive_the_in_memory_window() {
        let directory = path();
        let store = Store::open(&directory).unwrap();
        let mut w = seeded();
        for n in 0..3 {
            push_event(&mut w.runs[0], n);
        }
        store.save(&w).unwrap();
        // Simulate the engine trimming old events from memory: history on disk is kept.
        w.runs[0].events.remove(0);
        push_event(&mut w.runs[0], 3);
        store.save(&w).unwrap();
        let db = store.db.lock().unwrap();
        let count: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM events WHERE run_id='run-1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 4);
        drop(db);
        assert_eq!(store.load().unwrap().unwrap().runs[0].events.len(), 4);
    }
    #[test]
    fn removed_rows_and_their_events_are_deleted() {
        let directory = path();
        let store = Store::open(&directory).unwrap();
        let mut w = seeded();
        push_event(&mut w.runs[0], 0);
        store.save(&w).unwrap();
        w.runs.clear();
        store.save(&w).unwrap();
        drop(store);
        let reopened = Store::open(&directory).unwrap();
        assert!(reopened.load().unwrap().unwrap().runs.is_empty());
        let count: i64 = reopened
            .db
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0);
    }
    #[test]
    fn newer_database_versions_are_refused() {
        let directory = path();
        drop(Store::open(&directory).unwrap());
        Connection::open(directory.join(DB_FILE))
            .unwrap()
            .execute_batch("PRAGMA user_version=99")
            .unwrap();
        assert!(Store::open(&directory)
            .err()
            .unwrap()
            .contains("newer version"));
    }
}
