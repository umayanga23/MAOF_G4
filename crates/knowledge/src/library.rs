//! The user's files as searchable passages, in one SQLite database.
//! The files themselves are never changed or copied, only read.
use crate::{extract, now_ms, passages};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};

/// Most files read from everything the user added.
pub const MAX_FILES: usize = 5000;
/// Folders that hold programs' own files, not the user's.
const SKIP: &[&str] = &["node_modules", "target", "__pycache__", "venv", "appdata", "$recycle.bin", "system volume information"];

pub struct Library {
    db: Mutex<Connection>,
    scanning: AtomicBool,
    progress: Mutex<Option<Progress>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Progress {
    pub done: usize,
    pub total: usize,
    pub file: String,
}
#[derive(Debug, Clone, Serialize)]
pub struct Source {
    pub id: i64,
    pub path: String,
    pub folder: bool,
    pub files: usize,
    /// Files that could not be read, with the reason.
    pub problems: Vec<(String, String)>,
    /// The folder or file is not there now (an unplugged drive, for example).
    pub missing: bool,
}
#[derive(Debug, Clone, Serialize)]
pub struct Hit {
    pub file: String,
    pub path: String,
    pub part: usize,
    pub parts: usize,
    pub modified_ms: u64,
    pub text: String,
}

fn e(e: rusqlite::Error) -> String {
    format!("The file library has a problem: {e}")
}

struct Seen {
    source: i64,
    size: i64,
    modified: i64,
}

impl Library {
    pub fn open(file: &Path) -> Result<Self, String> {
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
        }
        let db = Connection::open(file).map_err(e)?;
        // Marks (Mn, Mc) belong to words in Sinhala, Tamil, Hindi and others.
        db.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON; PRAGMA busy_timeout=5000;
             CREATE TABLE IF NOT EXISTS sources(id INTEGER PRIMARY KEY, path TEXT NOT NULL UNIQUE, folder INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS files(id INTEGER PRIMARY KEY, source INTEGER NOT NULL, path TEXT NOT NULL UNIQUE, name TEXT NOT NULL,
               size INTEGER NOT NULL, modified INTEGER NOT NULL, parts INTEGER NOT NULL, problem TEXT NOT NULL);
             CREATE VIRTUAL TABLE IF NOT EXISTS passages USING fts5(text, name, file UNINDEXED, part UNINDEXED,
               tokenize=\"porter unicode61 remove_diacritics 2 categories 'L* N* Co Mn Mc'\");",
        )
        .map_err(e)?;
        Ok(Self { db: Mutex::new(db), scanning: AtomicBool::new(false), progress: Mutex::new(None) })
    }

    fn db(&self) -> MutexGuard<'_, Connection> {
        self.db.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn progress(&self) -> Option<Progress> {
        self.progress.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Adds files or folders. They are read by the next [`Library::scan`].
    pub fn add(&self, paths: &[PathBuf]) -> Result<(), String> {
        for p in paths {
            let meta = std::fs::metadata(p).map_err(|e| format!("Could not open {}: {e}", p.display()))?;
            if meta.is_file() && !extract::supported(p) {
                return Err(format!("{} cannot be read. Use PDF, Word (.docx), text, Markdown or web page files.", p.display()));
            }
            if meta.is_dir() && p.parent().is_none() {
                return Err("Choose a folder, not a whole drive.".into());
            }
            self.db().execute("INSERT OR IGNORE INTO sources(path, folder) VALUES(?1, ?2)", params![p.to_string_lossy(), meta.is_dir()]).map_err(e)?;
        }
        Ok(())
    }

    /// Forgets a folder or file. The user's own files stay where they are.
    pub fn remove(&self, id: i64) -> Result<(), String> {
        let mut db = self.db();
        let tx = db.transaction().map_err(e)?;
        tx.execute("DELETE FROM passages WHERE file IN (SELECT id FROM files WHERE source=?1)", [id]).map_err(e)?;
        tx.execute("DELETE FROM files WHERE source=?1", [id]).map_err(e)?;
        tx.execute("DELETE FROM sources WHERE id=?1", [id]).map_err(e)?;
        tx.commit().map_err(e)
    }

    fn roots(&self) -> Result<Vec<(i64, PathBuf)>, String> {
        let db = self.db();
        let mut q = db.prepare("SELECT id, path FROM sources ORDER BY id").map_err(e)?;
        let rows = q.query_map([], |r| Ok((r.get(0)?, PathBuf::from(r.get::<_, String>(1)?)))).map_err(e)?;
        rows.collect::<Result<_, _>>().map_err(e)
    }

    pub fn sources(&self) -> Result<Vec<Source>, String> {
        let db = self.db();
        let mut q = db.prepare("SELECT id, path, folder, (SELECT count(*) FROM files WHERE source=sources.id AND problem='') FROM sources ORDER BY id").map_err(e)?;
        let rows = q
            .query_map([], |r| {
                let path: String = r.get(1)?;
                Ok(Source { id: r.get(0)?, folder: r.get(2)?, files: r.get::<_, i64>(3)? as usize, missing: !Path::new(&path).exists(), path, problems: vec![] })
            })
            .map_err(e)?;
        let mut out: Vec<Source> = rows.collect::<Result<_, _>>().map_err(e)?;
        let mut q = db.prepare("SELECT name, problem FROM files WHERE source=?1 AND problem<>'' ORDER BY name LIMIT 50").map_err(e)?;
        for s in &mut out {
            s.problems = q.query_map([s.id], |r| Ok((r.get(0)?, r.get(1)?))).map_err(e)?.collect::<Result<_, _>>().map_err(e)?;
        }
        Ok(out)
    }

    /// Files that can be searched.
    pub fn count(&self) -> usize {
        self.db().query_row("SELECT count(*) FROM files WHERE problem=''", [], |r| r.get::<_, i64>(0)).unwrap_or(0) as usize
    }

    /// Reads new and changed files and forgets deleted ones. Returns how many
    /// files changed. A second scan while one is running does nothing.
    pub fn scan(&self) -> Result<usize, String> {
        if self.scanning.swap(true, Ordering::SeqCst) {
            return Ok(0);
        }
        struct Done<'a>(&'a Library);
        impl Drop for Done<'_> {
            fn drop(&mut self) {
                *self.0.progress.lock().unwrap_or_else(|p| p.into_inner()) = None;
                self.0.scanning.store(false, Ordering::SeqCst);
            }
        }
        let _done = Done(self);
        let mut found: HashMap<PathBuf, Seen> = HashMap::new();
        let mut away: Vec<i64> = Vec::new();
        for (id, root) in self.roots()? {
            // An unplugged drive must not empty the library.
            if !root.exists() || !walk(&root, id, 0, &mut found) {
                away.push(id);
            }
        }
        let known: HashMap<PathBuf, (i64, i64, i64, i64)> = {
            let db = self.db();
            let mut q = db.prepare("SELECT path, id, source, size, modified FROM files").map_err(e)?;
            let rows = q.query_map([], |r| Ok((PathBuf::from(r.get::<_, String>(0)?), (r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))).map_err(e)?;
            rows.collect::<Result<_, _>>().map_err(e)?
        };
        let mut changed = 0;
        for (path, (id, source, _, _)) in &known {
            if !found.contains_key(path) && !away.contains(source) {
                self.forget(*id)?;
                changed += 1;
            }
        }
        let mut work: Vec<(PathBuf, Seen)> =
            found.into_iter().filter(|(p, s)| known.get(p).is_none_or(|k| (k.2, k.3) != (s.size, s.modified))).collect();
        work.sort_by(|a, b| a.0.cmp(&b.0));
        let total = work.len();
        for (n, (path, seen)) in work.into_iter().enumerate() {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            *self.progress.lock().unwrap_or_else(|p| p.into_inner()) = Some(Progress { done: n, total, file: name.clone() });
            // Reading can take long: the library stays searchable meanwhile.
            let read = if seen.size as u64 > extract::MAX_BYTES { Err(format!("Too large (more than {} MB).", extract::MAX_BYTES / 1024 / 1024)) } else { extract::file(&path) };
            let (parts, problem) = match read {
                Ok(text) => (passages::split(&text), String::new()),
                Err(why) => (vec![], why),
            };
            self.keep(&path, &name, &seen, &parts, &problem)?;
            changed += 1;
        }
        Ok(changed)
    }

    fn forget(&self, id: i64) -> Result<(), String> {
        let mut db = self.db();
        let tx = db.transaction().map_err(e)?;
        tx.execute("DELETE FROM passages WHERE file=?1", [id]).map_err(e)?;
        tx.execute("DELETE FROM files WHERE id=?1", [id]).map_err(e)?;
        tx.commit().map_err(e)
    }

    fn keep(&self, path: &Path, name: &str, seen: &Seen, parts: &[String], problem: &str) -> Result<(), String> {
        let mut db = self.db();
        let tx = db.transaction().map_err(e)?;
        let path = path.to_string_lossy();
        // Removed by the user while it was being read.
        if tx.query_row("SELECT 1 FROM sources WHERE id=?1", [seen.source], |_| Ok(())).optional().map_err(e)?.is_none() {
            return Ok(());
        }
        tx.execute("DELETE FROM passages WHERE file IN (SELECT id FROM files WHERE path=?1)", [&path]).map_err(e)?;
        tx.execute("DELETE FROM files WHERE path=?1", [&path]).map_err(e)?;
        tx.execute(
            "INSERT INTO files(source, path, name, size, modified, parts, problem) VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![seen.source, path, name, seen.size, seen.modified, parts.len() as i64, problem],
        )
        .map_err(e)?;
        let id = tx.last_insert_rowid();
        {
            let mut add = tx.prepare("INSERT INTO passages(text, name, file, part) VALUES(?1,?2,?3,?4)").map_err(e)?;
            for (n, text) in parts.iter().enumerate() {
                add.execute(params![text, name, id, n as i64 + 1]).map_err(e)?;
            }
        }
        tx.commit().map_err(e)
    }

    /// The passages that fit a question best, at most `limit`.
    pub fn search(&self, question: &str, limit: usize) -> Result<Vec<Hit>, String> {
        let words = passages::words(question);
        if words.is_empty() {
            return Ok(vec![]);
        }
        let any = words.iter().map(|w| format!("\"{w}\"")).collect::<Vec<_>>().join(" OR ");
        let db = self.db();
        // The file's name counts more than one mention in its text.
        let mut q = db
            .prepare(
                "SELECT f.name, f.path, p.part, f.parts, f.modified, p.text FROM passages p JOIN files f ON f.id=p.file
                 WHERE passages MATCH ?1 ORDER BY bm25(passages, 1.0, 3.0) LIMIT 60",
            )
            .map_err(e)?;
        let hits: Vec<Hit> = q.query_map([any], hit).map_err(e)?.collect::<Result<_, _>>().map_err(e)?;
        let need = passages::enough(&words);
        let mut out: Vec<Hit> = Vec::new();
        for h in hits {
            // One long file should not hide every other one.
            if passages::matches(&format!("{} {}", h.file, h.text), &words) >= need && out.iter().filter(|o| o.path == h.path).count() < 3 {
                out.push(h);
                if out.len() == limit {
                    break;
                }
            }
        }
        Ok(out)
    }

    /// Consecutive passages of one file, from `part` on. `file` is its name or path.
    pub fn read(&self, file: &str, part: usize, count: usize) -> Result<Vec<Hit>, String> {
        let db = self.db();
        let id: Option<i64> = db
            .query_row(
                "SELECT id FROM files WHERE problem='' AND (path=?1 OR name=?1 COLLATE NOCASE OR instr(lower(name), lower(?1))>0)
                 ORDER BY (path=?1) DESC, (name=?1 COLLATE NOCASE) DESC, modified DESC LIMIT 1",
                [file.trim()],
                |r| r.get(0),
            )
            .optional()
            .map_err(e)?;
        let Some(id) = id.filter(|_| !file.trim().is_empty()) else { return Ok(vec![]) };
        let mut q = db
            .prepare("SELECT f.name, f.path, p.part, f.parts, f.modified, p.text FROM passages p JOIN files f ON f.id=p.file WHERE p.file=?1 AND p.part>=?2 ORDER BY p.part LIMIT ?3")
            .map_err(e)?;
        let rows = q.query_map(params![id, part.max(1) as i64, count as i64], hit).map_err(e)?;
        rows.collect::<Result<_, _>>().map_err(e)
    }

    /// Names of the newest files, with when each was changed.
    pub fn names(&self, limit: usize) -> Result<Vec<(String, u64)>, String> {
        let db = self.db();
        let mut q = db.prepare("SELECT name, modified FROM files WHERE problem='' ORDER BY modified DESC LIMIT ?1").map_err(e)?;
        let rows = q.query_map([limit as i64], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64))).map_err(e)?;
        rows.collect::<Result<_, _>>().map_err(e)
    }
}

fn hit(r: &rusqlite::Row) -> rusqlite::Result<Hit> {
    Ok(Hit { file: r.get(0)?, path: r.get(1)?, part: r.get::<_, i64>(2)? as usize, parts: r.get::<_, i64>(3)? as usize, modified_ms: r.get::<_, i64>(4)? as u64, text: r.get(5)? })
}

/// Collects readable files. False if a folder could not be listed, so what is
/// known from it is kept rather than forgotten.
fn walk(path: &Path, source: i64, depth: usize, out: &mut HashMap<PathBuf, Seen>) -> bool {
    // Links are not followed: they can point outside the folder the user chose.
    let Ok(meta) = std::fs::symlink_metadata(path) else { return false };
    if meta.is_file() {
        if extract::supported(path) && out.len() < MAX_FILES {
            let modified = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(now_ms(), |d| d.as_millis() as u64);
            out.entry(path.into()).or_insert(Seen { source, size: meta.len() as i64, modified: modified as i64 });
        }
        return true;
    }
    if !meta.is_dir() || depth > 20 {
        return true;
    }
    let Ok(list) = std::fs::read_dir(path) else { return false };
    let mut whole = true;
    for entry in list {
        let Ok(entry) = entry else { whole = false; continue };
        let name = entry.file_name().to_string_lossy().to_lowercase();
        // "~$" files are locks that Word leaves while a document is open.
        if name.starts_with('.') || name.starts_with("~$") || SKIP.contains(&name.as_str()) {
            continue;
        }
        whole &= walk(&entry.path(), source, depth + 1, out);
    }
    whole
}
