//! The activity log: what agents say to each other, what each model is doing,
//! which tools run, what the supervisor decides, and why work waits.
//!
//! Entries are written in plain words for the people using the app. Each one is
//! kept in memory (for the live view), appended to a daily JSON-lines file under
//! the log folder (so history survives a restart), and printed as one text line
//! on the console the app was started from.
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Entries kept in memory for the live view.
pub const KEEP: usize = 5000;
/// Daily log files older than this are deleted at start-up.
pub const KEEP_DAYS: u64 = 14;
const BODY_CHARS: usize = 6000;
const DETAILS_CHARS: usize = 12000;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    /// Technical detail: prompts, timings, internal checks.
    Debug,
    Info,
    Success,
    Warning,
    Error,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// One agent (or you) tells another something: an assignment, a result, a report.
    Message,
    /// A model is working on a reply.
    Thinking,
    /// An agent uses a PC tool.
    Tool,
    /// The supervisor decides what happens next.
    Decision,
    /// A question that needs your answer or approval.
    Question,
    /// Work is waiting for something.
    Waiting,
    /// A run started, paused, finished, ...
    Run,
    /// The app itself: start-up, settings, storage.
    System,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry {
    pub id: u64,
    pub at_ms: u64,
    pub level: Level,
    pub kind: Kind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// Who acts or speaks: an agent's name, "You" or "MAOF".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// Who it is addressed to, for messages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    /// One plain sentence.
    pub title: String,
    /// What was said, shown as a message bubble.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// Technical detail, shown only when expanded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<String>,
}

impl Entry {
    pub fn new(level: Level, kind: Kind, title: impl Into<String>) -> Self {
        Self {
            id: 0,
            at_ms: 0,
            level,
            kind,
            run_id: None,
            run_name: None,
            task: None,
            from: None,
            to: None,
            title: title.into(),
            body: None,
            details: None,
        }
    }
    pub fn at(mut self, at_ms: u64) -> Self {
        self.at_ms = at_ms;
        self
    }
    pub fn run(mut self, id: &str, name: &str) -> Self {
        if id.is_empty() {
            return self;
        }
        self.run_id = Some(id.to_owned());
        self.run_name = (!name.is_empty()).then(|| name.to_owned());
        self
    }
    pub fn task(mut self, name: impl Into<String>) -> Self {
        self.task = Some(name.into()).filter(|s: &String| !s.is_empty());
        self
    }
    pub fn from(mut self, who: impl Into<String>) -> Self {
        self.from = Some(who.into()).filter(|s: &String| !s.is_empty());
        self
    }
    pub fn to(mut self, who: impl Into<String>) -> Self {
        self.to = Some(who.into()).filter(|s: &String| !s.is_empty());
        self
    }
    pub fn body(mut self, text: impl Into<String>) -> Self {
        self.body = Some(text.into()).filter(|s: &String| !s.trim().is_empty());
        self
    }
    pub fn details(mut self, text: impl Into<String>) -> Self {
        self.details = Some(text.into()).filter(|s: &String| !s.trim().is_empty());
        self
    }
    /// Records this entry (see [`record`]).
    pub fn record(self) {
        record(self);
    }
}

/// A page of entries for the viewer.
#[derive(Debug, Clone, Serialize)]
pub struct Page {
    pub entries: Vec<Entry>,
    /// Pass back as `after` to receive only newer entries.
    pub last_id: u64,
    /// Folder holding the daily log files ("" before `init`).
    pub folder: String,
}

struct Log {
    entries: VecDeque<Entry>,
    next_id: u64,
    folder: Option<PathBuf>,
    file: Option<(String, File)>,
    console: bool,
}

fn log() -> &'static Mutex<Log> {
    static LOG: OnceLock<Mutex<Log>> = OnceLock::new();
    LOG.get_or_init(|| {
        Mutex::new(Log {
            entries: VecDeque::new(),
            next_id: 1,
            folder: None,
            file: None,
            console: true,
        })
    })
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// Opens the log folder: removes daily files older than [`KEEP_DAYS`] and
/// reloads the most recent entries so the history survives a restart.
pub fn init(folder: &Path) -> Result<(), String> {
    fs::create_dir_all(folder).map_err(|e| format!("Could not create the log folder {}: {e}", folder.display()))?;
    let mut files: Vec<PathBuf> = fs::read_dir(folder)
        .map_err(|e| e.to_string())?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| is_log_file(p))
        .collect();
    files.sort();
    let cutoff = SystemTime::now() - Duration::from_secs(KEEP_DAYS * 24 * 3600);
    files.retain(|p| {
        let old = fs::metadata(p).and_then(|m| m.modified()).is_ok_and(|t| t < cutoff);
        if old {
            let _ = fs::remove_file(p);
        }
        !old
    });
    let mut loaded = VecDeque::new();
    for path in files.iter().rev().take(2).rev() {
        if let Ok(file) = File::open(path) {
            for line in BufReader::new(file).lines().map_while(Result::ok) {
                if let Ok(entry) = serde_json::from_str::<Entry>(&line) {
                    loaded.push_back(entry);
                    if loaded.len() > KEEP {
                        loaded.pop_front();
                    }
                }
            }
        }
    }
    let mut l = log().lock().unwrap();
    let next = loaded.iter().map(|e| e.id).max().unwrap_or(0) + 1;
    // Anything recorded before init keeps its place after the reloaded history.
    let early: Vec<Entry> = l.entries.drain(..).collect();
    l.entries = loaded;
    l.next_id = next;
    l.folder = Some(folder.to_owned());
    l.file = None;
    drop(l);
    for mut e in early {
        e.id = 0;
        record(e);
    }
    Ok(())
}

fn is_log_file(p: &Path) -> bool {
    p.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with("activity-") && n.ends_with(".jsonl"))
}

/// Turns console printing off (tests) or on.
pub fn set_console(on: bool) {
    log().lock().unwrap().console = on;
}

/// Adds one entry: stamps its id and time, keeps it for the viewer, appends
/// it to today's file and prints it on the console.
pub fn record(mut e: Entry) {
    if e.at_ms == 0 {
        e.at_ms = now_ms();
    }
    e.title = clip(&e.title, 400);
    e.body = e.body.map(|b| clip(&b, BODY_CHARS));
    e.details = e.details.map(|d| clip(&d, DETAILS_CHARS));
    let mut l = log().lock().unwrap();
    e.id = l.next_id;
    l.next_id += 1;
    if l.console {
        eprintln!("{}", console_line(&e));
    }
    if let Some(folder) = l.folder.clone() {
        let day = date(e.at_ms);
        if l.file.as_ref().map(|(d, _)| d != &day).unwrap_or(true) {
            l.file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(folder.join(format!("activity-{day}.jsonl")))
                .ok()
                .map(|f| (day, f));
        }
        if let Some((_, file)) = l.file.as_mut() {
            if let Ok(line) = serde_json::to_string(&e) {
                let _ = writeln!(file, "{line}");
            }
        }
    }
    l.entries.push_back(e);
    while l.entries.len() > KEEP {
        l.entries.pop_front();
    }
}

/// Entries newer than `after`, oldest first, at most `limit` (the newest ones
/// when there are more).
pub fn since(after: u64, limit: usize) -> Page {
    let l = log().lock().unwrap();
    let newer: Vec<&Entry> = l.entries.iter().filter(|e| e.id > after).collect();
    let skip = newer.len().saturating_sub(limit.max(1));
    Page {
        entries: newer.into_iter().skip(skip).cloned().collect(),
        last_id: l.next_id - 1,
        folder: l.folder.as_ref().map(|f| f.display().to_string()).unwrap_or_default(),
    }
}

/// Empties the live view. Log files on disk are kept.
pub fn clear_view() {
    log().lock().unwrap().entries.clear();
}

fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push_str(" …");
    out
}

fn local(at_ms: u64) -> chrono::DateTime<chrono::Local> {
    use chrono::TimeZone;
    chrono::Local
        .timestamp_millis_opt(at_ms as i64)
        .single()
        .unwrap_or_else(chrono::Local::now)
}

/// Local calendar date (YYYY-MM-DD) of a Unix time in milliseconds.
pub fn date(at_ms: u64) -> String {
    local(at_ms).format("%Y-%m-%d").to_string()
}

fn console_line(e: &Entry) -> String {
    let time = local(e.at_ms).format("%H:%M:%S");
    let level = match e.level {
        Level::Debug => "DEBUG",
        Level::Info => "INFO ",
        Level::Success => "DONE ",
        Level::Warning => "WARN ",
        Level::Error => "ERROR",
    };
    let who = match (&e.from, &e.to) {
        (Some(f), Some(t)) => format!("{f} → {t}: "),
        (Some(f), None) => format!("{f}: "),
        _ => String::new(),
    };
    let task = e.task.as_ref().map(|t| format!(" [{t}]")).unwrap_or_default();
    let body = e
        .body
        .as_ref()
        .map(|b| format!(" « {} »", clip(&b.replace(['\n', '\r'], " "), 160)))
        .unwrap_or_default();
    format!("{time} {level} {who}{}{task}{body}", e.title)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_are_calendar_days() {
        let d = date(1_796_921_368_835);
        assert!(d.starts_with("2026-12-"), "{d}");
        assert_eq!(d.len(), 10);
    }

    #[test]
    fn records_pages_and_reloads_from_disk() {
        set_console(false);
        let dir = std::env::temp_dir().join(format!("maof-activity-{}", now_ms()));
        init(&dir).unwrap();
        let start = since(0, KEEP).last_id;
        Entry::new(Level::Info, Kind::Message, "Asked to write")
            .run("r1", "Essay")
            .from("Planner")
            .to("Writer")
            .body("Write an essay on nature.")
            .record();
        Entry::new(Level::Error, Kind::Thinking, "Model failed").from("Writer").record();
        let page = since(start, 10);
        assert_eq!(page.entries.len(), 2);
        assert_eq!(page.entries[0].to.as_deref(), Some("Writer"));
        assert!(since(page.last_id, 10).entries.is_empty());
        // Only the newest `limit` entries are returned.
        assert_eq!(since(start, 1).entries[0].title, "Model failed");
        // A fresh start reloads today's file.
        clear_view();
        init(&dir).unwrap();
        let again = since(0, KEEP);
        assert!(again.entries.iter().any(|e| e.title == "Asked to write"));
        assert!(again.last_id >= page.last_id);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn long_text_is_clipped() {
        let long = "x".repeat(BODY_CHARS + 50);
        assert!(clip(&long, BODY_CHARS).ends_with(" …"));
        assert_eq!(clip("short", 10), "short");
    }
}
