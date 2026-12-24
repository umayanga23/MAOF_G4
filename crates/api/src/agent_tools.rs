//! Bridges the engine's tool calls to the desktop controller.
//! The engine has already applied risk approvals before a call reaches here;
//! the controller still enforces the user's policy (allow/block lists, rate
//! limit, password fields) and writes the audit log.
use desktop::{Confirm, Controller};
use domain::prototype::{Job, Run, StepResult, ToolCall};
use orchestrator::prototype::supervisor::{has_pc_tools, SERVER_PREFIX};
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

/// Pins the tool catalog to a new run (only tools some agent may use): the
/// PC's own tools, and the third-party servers these agents were given.
/// A policy that asks before every action makes the run ask too.
pub fn pin(run: &mut Run) {
    pin_desktop(run);
    let team = run.supervision.as_ref().map(|s| s.team.as_slice()).unwrap_or_default();
    let more = crate::tool_servers::specs_for(run.tasks.iter().map(|t| &t.agent).chain(team));
    run.tools.extend(more);
}

fn pin_desktop(run: &mut Run) {
    if !run.tasks.iter().any(|t| has_pc_tools(&t.agent)) {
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
    if job_is_third_party(call) {
        let done = if crate::knowledge::is_built_in(&call.tool) {
            crate::knowledge::call(&call.tool, &call.arguments, &job.prompt).await
        } else {
            crate::tool_servers::call(call).await
        };
        return match done {
            Ok(text) => StepResult { text, tokens: Some(0), error: None },
            Err(e) => fail(e),
        };
    }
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
        Ok(r) => StepResult { text: fit(r.to_value(), orchestrator::prototype::agent_tools::RESULT_KEPT).to_string(), tokens: Some(0), error: None },
        Err(e) => fail(format!("ToolCrashed: {e}")),
    }
}

/// Desktop tool names never contain "__"; third-party ones always do.
fn job_is_third_party(call: &ToolCall) -> bool {
    call.tool.contains("__")
}

/// Whether the run has the PC's own tools, or one server's ("mcp:<id>").
pub fn has_group(run: &Run, group: Option<&str>) -> bool {
    run.tools.iter().any(|t| group.map_or(!t.group.starts_with(SERVER_PREFIX), |g| t.group == g))
}

/// Longest text kept in one string of a tool reply.
const STRING_CHARS: usize = 600;

/// Shrinks a tool reply to at most `budget` characters of JSON while keeping it
/// valid: long strings are clipped and the longest lists keep their first
/// items. A `truncated` note tells the agent what was left out and how to see it.
pub fn fit(mut value: serde_json::Value, budget: usize) -> serde_json::Value {
    use serde_json::Value;
    if value.to_string().len() <= budget {
        return value;
    }
    fn clip(v: &mut Value) {
        match v {
            Value::String(s) if s.chars().count() > STRING_CHARS => {
                *s = format!("{} …", s.chars().take(STRING_CHARS).collect::<String>());
            }
            Value::Array(a) => a.iter_mut().for_each(clip),
            Value::Object(o) => o.values_mut().for_each(clip),
            _ => {}
        }
    }
    /// Path and serialized size of the largest list with more than one item.
    fn largest(v: &Value, path: &mut Vec<String>, best: &mut Option<(Vec<String>, usize)>) {
        match v {
            Value::Array(a) => {
                let size = v.to_string().len();
                if a.len() > 1 && best.as_ref().is_none_or(|(_, b)| size > *b) {
                    *best = Some((path.clone(), size));
                }
                for (i, item) in a.iter().enumerate() {
                    path.push(i.to_string());
                    largest(item, path, best);
                    path.pop();
                }
            }
            Value::Object(o) => {
                for (k, item) in o {
                    path.push(k.clone());
                    largest(item, path, best);
                    path.pop();
                }
            }
            _ => {}
        }
    }
    fn at<'a>(v: &'a mut Value, path: &[String]) -> Option<&'a mut Value> {
        path.iter().try_fold(v, |v, k| match v {
            Value::Array(a) => k.parse::<usize>().ok().and_then(|i| a.get_mut(i)),
            Value::Object(o) => o.get_mut(k),
            _ => None,
        })
    }
    clip(&mut value);
    // Original lengths of the lists that were shortened, by path.
    let mut cut: Vec<(String, usize, usize)> = Vec::new();
    for _ in 0..64 {
        if value.to_string().len() + 300 <= budget {
            break;
        }
        let mut best = None;
        largest(&value, &mut Vec::new(), &mut best);
        let Some((path, _)) = best else { break };
        let Some(Value::Array(list)) = at(&mut value, &path) else { break };
        let name = if path.is_empty() { "the reply".to_owned() } else { path.join(".") };
        let total = cut.iter().find(|(p, _, _)| *p == name).map_or(list.len(), |(_, t, _)| *t);
        list.truncate(list.len() / 2);
        let kept = list.len();
        match cut.iter_mut().find(|(p, _, _)| *p == name) {
            Some(entry) => entry.2 = kept,
            None => cut.push((name, total, kept)),
        }
    }
    let note = cut
        .iter()
        .map(|(path, total, kept)| format!("{path}: showing the first {kept} of {total} items"))
        .collect::<Vec<_>>()
        .join("; ");
    let note = format!("{note}. The rest were left out to keep the reply short; ask again with a narrower query or a more specific tool to find a particular item.");
    match &mut value {
        Value::Object(o) => {
            o.insert("truncated".into(), Value::String(note));
            value
        }
        _ => serde_json::json!({ "result": value, "truncated": note }),
    }
}

#[cfg(test)]
mod tests {
    use super::fit;
    use serde_json::json;

    #[test]
    fn large_replies_stay_valid_json_and_keep_success() {
        let apps: Vec<_> = (0..500).map(|i| json!({"name": format!("App {i}"), "application": format!("shell:app-{i}"), "publisher": "Someone"})).collect();
        let reply = json!({"success": true, "data": {"applications": apps, "count": 500}});
        let small = fit(reply, 4000);
        let text = small.to_string();
        assert!(text.len() <= 4000, "{}", text.len());
        let back: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(back["success"], json!(true));
        assert_eq!(back["data"]["count"], json!(500));
        let kept = back["data"]["applications"].as_array().unwrap().len();
        assert!(kept > 5 && kept < 500);
        assert!(back["truncated"].as_str().unwrap().contains(&format!("showing the first {kept} of 500")));
    }

    #[test]
    fn small_replies_are_unchanged() {
        let reply = json!({"success": true, "data": {"pid": 42}});
        assert_eq!(fit(reply.clone(), 4000), reply);
    }

    #[test]
    fn long_strings_are_clipped() {
        let reply = json!({"success": true, "data": {"text": "x".repeat(10_000)}});
        let small = fit(reply, 2000);
        assert!(small.to_string().len() <= 2000);
        assert_eq!(small["success"], json!(true));
    }
}
