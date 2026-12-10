//! Append-only JSON Lines log of every tool call. Typed text is recorded by
//! length only, so the log never holds what a user or agent typed.
use domain::prototype::ToolRisk;
use serde_json::{json, Map, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const ROTATE_BYTES: u64 = 10 * 1024 * 1024;
const SECRET_KEYS: [&str; 3] = ["text", "value", "keys"];

pub struct Audit {
    path: PathBuf,
    lock: Mutex<()>,
}
impl Audit {
    pub fn new(path: PathBuf) -> Self {
        Self { path, lock: Mutex::new(()) }
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn record(&self, caller: &str, tool: &str, risk: Option<ToolRisk>, args: &Value, reply: &super::Reply, took: Duration) {
        let entry = json!({
            "at_ms": SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64,
            "caller": caller,
            "tool": tool,
            "risk": risk,
            "args": redact(args),
            "success": reply.success,
            "error": reply.error.as_ref().map(|e| &e.code),
            "verified": reply.data.as_ref().and_then(|d| d.get("verified")).cloned(),
            "ms": took.as_millis() as u64,
        });
        let _guard = self.lock.lock().unwrap();
        if std::fs::metadata(&self.path).is_ok_and(|m| m.len() > ROTATE_BYTES) {
            let _ = std::fs::rename(&self.path, self.path.with_extension("jsonl.1"));
        }
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&self.path) {
            let _ = writeln!(f, "{entry}");
        }
    }
}
/// Replaces typed text with its length.
pub fn redact(args: &Value) -> Value {
    match args {
        Value::Object(m) => Value::Object(
            m.iter()
                .map(|(k, v)| {
                    let v = match v {
                        Value::String(s) if SECRET_KEYS.contains(&k.as_str()) => json!(format!("<{} chars>", s.chars().count())),
                        other => redact(other),
                    };
                    (k.clone(), v)
                })
                .collect::<Map<_, _>>(),
        ),
        Value::Array(a) => Value::Array(a.iter().map(redact).collect()),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn typed_text_is_not_logged() {
        let v = super::redact(&serde_json::json!({"text": "secret", "window": "w1", "nested": {"value": "pw"}}));
        assert_eq!(v["text"], "<6 chars>");
        assert_eq!(v["window"], "w1");
        assert_eq!(v["nested"]["value"], "<2 chars>");
    }
}
