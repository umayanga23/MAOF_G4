//! Bridges the engine's tool calls to the desktop controller.
//! The engine has already applied risk approvals before a call reaches here;
//! the controller still enforces the user's policy (allow/block lists, rate
//! limit, password fields) and writes the audit log.
use desktop::{Confirm, Controller};
use domain::prototype::{Job, Run, StepResult, ToolCall};
use std::path::PathBuf;
use std::sync::OnceLock;

static DIR: OnceLock<PathBuf> = OnceLock::new();
static CONTROLLER: OnceLock<Result<Controller, String>> = OnceLock::new();

/// Sets the folder for the policy, audit log and captures (call once at start-up).
pub fn init(dir: PathBuf) {
    let _ = DIR.set(dir);
}

pub fn controller() -> Result<&'static Controller, String> {
    CONTROLLER
        .get_or_init(|| {
            let dir = DIR.get().cloned().unwrap_or_else(|| {
                std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("maof-desktop")
            });
            Controller::open(&dir)
        })
        .as_ref()
        .map_err(Clone::clone)
}

/// Pins the tool catalog to a new run (only when some agent may use tools).
/// A policy that asks before every action makes the run ask too.
pub fn pin(run: &mut Run) {
    if run.tasks.iter().all(|t| t.agent.tools.is_empty()) {
        return;
    }
    let Ok(ctl) = controller() else { return };
    let policy = ctl.policy();
    if !policy.enabled {
        return;
    }
    run.tools = ctl.catalog();
    if policy.confirm == Confirm::Act {
        run.settings.confirm_desktop_actions = true;
    }
}

/// Executes one approved call; the reply JSON is the step's text.
pub async fn execute(job: &Job, call: &ToolCall) -> StepResult {
    let fail = |e: String| StepResult { text: String::new(), tokens: Some(0), error: Some(e) };
    let ctl = match controller() {
        Ok(c) => c,
        Err(e) => return fail(format!("DesktopUnavailable: {e}")),
    };
    let args: serde_json::Value = match serde_json::from_str(&call.arguments) {
        Ok(v) => v,
        Err(e) => return fail(format!("InvalidArguments: {e}")),
    };
    let caller = format!("agent:{} task:{}", job.agent.name, job.task_id);
    let tool = call.tool.clone();
    // Approval was given in the engine, so the controller's confirmation hook is satisfied.
    let reply = tokio::task::spawn_blocking(move || ctl.call(&caller, &tool, &args, true)).await;
    match reply {
        Ok(r) => StepResult { text: r.to_value().to_string(), tokens: Some(0), error: None },
        Err(e) => fail(format!("ToolCrashed: {e}")),
    }
}
