//! Generic Windows desktop controller.
//!
//! Every capability is a *tool*: a name, a JSON Schema for its input, a risk
//! level and a handler. Nothing here knows about any particular application:
//! apps, processes, windows and controls are discovered at runtime through
//! Windows APIs (Shell AppsFolder, registry, process table, window manager,
//! UI Automation, OCR).
//!
//! The same tools are served three ways: in-process to the orchestrator's
//! agents ([`Controller::call`]), over the Model Context Protocol by the
//! `desktop-mcp` binary ([`mcp`]), and to the Tauri UI through commands.
//!
//! Every call returns a structured [`Reply`]; handlers never panic across this
//! boundary (panics are caught and reported as `Internal`). Actions report
//! whether their effect was *verified* by observing the result afterwards.
pub mod audit;
pub mod mcp;
pub mod policy;
mod registry;
#[cfg(windows)]
mod win;

use domain::prototype::{ToolRisk, ToolSpec};
use serde::Serialize;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Instant;

pub use policy::{Confirm, Policy};

/// A typed failure. `code` is stable for programs; `message` is for people and models.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ToolError {
    pub code: String,
    pub message: String,
}
impl ToolError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self { code: code.into(), message: message.into() }
    }
}
pub type Outcome = Result<Value, ToolError>;

/// The structured response of every tool call.
#[derive(Debug, Clone, Serialize)]
pub struct Reply {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ToolError>,
}
impl Reply {
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or_else(|_| json!({"success": false}))
    }
}
impl From<Outcome> for Reply {
    fn from(o: Outcome) -> Self {
        match o {
            Ok(data) => Reply { success: true, data: Some(data), error: None },
            Err(error) => Reply { success: false, data: None, error: Some(error) },
        }
    }
}

/// Shared state for tool calls: policy, audit log, rate limit, capture folder.
pub struct Controller {
    dir: PathBuf,
    policy: Mutex<Policy>,
    recent: Mutex<std::collections::VecDeque<Instant>>,
    audit: audit::Audit,
}

impl Controller {
    /// `dir` holds `policy.json`, `audit.jsonl` and `captures/`.
    pub fn open(dir: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(dir.join("captures"))
            .map_err(|e| format!("Could not create the desktop folder: {e}"))?;
        let policy = Policy::load_or_create(&dir.join("policy.json"))?;
        Ok(Self {
            dir: dir.to_path_buf(),
            policy: Mutex::new(policy),
            recent: Mutex::new(Default::default()),
            audit: audit::Audit::new(dir.join("audit.jsonl")),
        })
    }
    pub fn policy(&self) -> Policy {
        self.policy.lock().unwrap().clone()
    }
    pub fn set_policy(&self, policy: Policy) -> Result<(), String> {
        policy.save(&self.dir.join("policy.json"))?;
        *self.policy.lock().unwrap() = policy;
        Ok(())
    }
    pub fn captures_dir(&self) -> PathBuf {
        self.dir.join("captures")
    }
    pub fn audit_path(&self) -> PathBuf {
        self.audit.path().to_path_buf()
    }

    /// Every tool this controller offers.
    pub fn catalog(&self) -> Vec<ToolSpec> {
        registry::tools()
            .iter()
            .map(|t| ToolSpec {
                name: t.name.into(),
                group: registry::group(t.name).into(),
                description: t.description.into(),
                input_schema: (t.schema)().to_string(),
                risk: t.risk,
            })
            .collect()
    }
    pub fn risk(&self, name: &str) -> Option<ToolRisk> {
        registry::tools().iter().find(|t| t.name == name).map(|t| t.risk)
    }

    /// Runs one tool call. `confirmed` says a person approved it (needed when
    /// the policy requires confirmation for this tool's risk level).
    /// Blocking: call from a worker thread (e.g. `spawn_blocking`).
    pub fn call(&self, caller: &str, name: &str, args: &Value, confirmed: bool) -> Reply {
        let started = Instant::now();
        let tool = registry::tools().iter().find(|t| t.name == name);
        let outcome = match tool {
            None => Err(ToolError::new("UnknownTool", format!("There is no tool named '{name}'."))),
            Some(tool) => self.guarded(tool, args, confirmed),
        };
        let reply = Reply::from(outcome);
        self.audit.record(caller, name, tool.map(|t| t.risk), args, &reply, started.elapsed());
        reply
    }

    fn guarded(&self, tool: &registry::Tool, args: &Value, confirmed: bool) -> Outcome {
        if !args.is_object() && !args.is_null() {
            return Err(ToolError::new("InvalidArguments", "Arguments must be a JSON object."));
        }
        let policy = self.policy();
        if !policy.enabled {
            return Err(ToolError::new(
                "DesktopControlDisabled",
                "Desktop control is turned off in the desktop policy.",
            ));
        }
        if policy.needs_confirmation(tool.risk) && !confirmed {
            return Err(ToolError::new(
                "ConfirmationRequired",
                format!(
                    "'{}' is a {:?} action and the policy requires a person to approve it first.",
                    tool.name, tool.risk
                ),
            ));
        }
        {
            let mut recent = self.recent.lock().unwrap();
            let now = Instant::now();
            while recent.front().is_some_and(|t| now.duration_since(*t).as_secs() >= 60) {
                recent.pop_front();
            }
            if recent.len() as u32 >= policy.max_calls_per_minute {
                return Err(ToolError::new(
                    "RateLimited",
                    format!("More than {} desktop tool calls in a minute.", policy.max_calls_per_minute),
                ));
            }
            recent.push_back(now);
        }
        let ctx = registry::Ctx { policy: &policy, captures: self.captures_dir() };
        // A bug in one handler must not take the host process down.
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (tool.handler)(args, &ctx)))
            .unwrap_or_else(|_| Err(ToolError::new("Internal", "The tool failed unexpectedly (caught panic).")))
    }
}
