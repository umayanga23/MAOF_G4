//! Turns what the engine records into the activity log shown to users: who
//! asked whom to do what, what each agent answered, which PC actions ran, what
//! the supervisor decided and why work is waiting.
//!
//! Engine events are translated after each checkpoint is saved, so the log only
//! shows what really happened. Model calls are logged where they are made.
use domain::prototype::*;
pub use observability::activity::{Entry, Kind, Level};
use orchestrator::prototype::supervisor::SUPERVISOR_TASK;

pub use observability::activity::{clear_view, init, since, Page};

/// The name shown for the app itself.
const APP: &str = "MAOF";
const YOU: &str = "You";
/// Characters of an agent's result shown in a message bubble.
const RESULT_CHARS: usize = 4000;
/// Characters of a shared result shown to the agent that receives it.
const SHARED_CHARS: usize = 1500;

/// Logs every engine event that `next` has and `before` did not.
pub fn after_commit(before: &Workspace, next: &Workspace) {
    for run in &next.runs {
        let seen = before
            .runs
            .iter()
            .find(|r| r.id == run.id)
            .map_or(0, |r| r.event_sequence);
        if run.event_sequence <= seen {
            continue;
        }
        let fresh: Vec<&Event> = run.events.iter().filter(|e| e.sequence > seen).collect();
        let decisions = fresh
            .iter()
            .filter(|e| e.kind == "supervisor_decision" || e.kind == "supervisor_rule")
            .count();
        let mut decision = run
            .supervision
            .as_ref()
            .map(|s| s.decisions.len().saturating_sub(decisions))
            .unwrap_or(0);
        if fresh.iter().any(|e| e.kind == "run_started") {
            if let Some(other) = next.runs.iter().find(|r| {
                r.id != run.id && matches!(r.status, RunStatus::Running | RunStatus::Stopping)
            }) {
                Entry::new(Level::Warning, Kind::Waiting, "This work will start when the other running work finishes")
                    .run(&run.id, &run.name)
                    .from(APP)
                    .body(format!("“{}” is still running. Only one run works at a time; stop it if this one is more urgent.", other.name))
                    .record();
            }
        }
        for e in fresh {
            let d = if e.kind == "supervisor_decision" || e.kind == "supervisor_rule" {
                decision += 1;
                run.supervision.as_ref().and_then(|s| s.decisions.get(decision - 1))
            } else {
                None
            };
            for entry in translate(run, e, d) {
                entry.record();
            }
        }
    }
}

fn task<'a>(run: &'a Run, id: &str) -> Option<&'a TaskRun> {
    run.tasks.iter().find(|t| t.definition.id == id)
}

fn task_name(run: &Run, id: &str) -> String {
    task(run, id).map_or_else(|| id.to_owned(), |t| t.definition.name.clone())
}

fn supervisor(run: &Run) -> Option<&str> {
    run.supervision.as_ref().map(|s| s.supervisor.name.as_str())
}

/// Who hands out the work and receives the results.
fn boss(run: &Run) -> String {
    supervisor(run).unwrap_or("Workflow").to_owned()
}

fn agent_name(run: &Run, id: &str) -> String {
    run.tasks
        .iter()
        .map(|t| &t.agent)
        .chain(run.supervision.iter().flat_map(|s| s.team.iter()))
        .find(|a| a.id == id)
        .map_or_else(|| id.to_owned(), |a| a.name.clone())
}

/// Replaces task ids in engine text ("Waiting for: t1") with task names.
fn readable(run: &Run, text: &str) -> String {
    let mut out = text.to_owned();
    let mut ids: Vec<&TaskRun> = run.tasks.iter().collect();
    // Longer ids first, so "t10" is not rewritten through "t1".
    ids.sort_by_key(|t| std::cmp::Reverse(t.definition.id.len()));
    for t in ids {
        let id = &t.definition.id;
        if id.len() < 2 || t.definition.name.is_empty() {
            continue;
        }
        let mut rebuilt = String::with_capacity(out.len());
        let mut rest = out.as_str();
        while let Some(at) = rest.find(id.as_str()) {
            let before_ok = rest[..at].chars().last().is_none_or(|c| !c.is_alphanumeric() && c != '_' && c != '\'' && c != '"');
            let after = &rest[at + id.len()..];
            let after_ok = after.chars().next().is_none_or(|c| !c.is_alphanumeric() && c != '_');
            rebuilt.push_str(&rest[..at]);
            if before_ok && after_ok {
                rebuilt.push('“');
                rebuilt.push_str(&t.definition.name);
                rebuilt.push('”');
            } else {
                rebuilt.push_str(id);
            }
            rest = after;
        }
        rebuilt.push_str(rest);
        out = rebuilt;
    }
    out
}

fn clip(text: &str, max: usize) -> String {
    let mut out: String = text.chars().take(max).collect();
    if text.chars().count() > max {
        out.push_str(" …");
    }
    out
}

fn base(run: &Run, e: &Event, level: Level, kind: Kind, title: impl Into<String>) -> Entry {
    let entry = Entry::new(level, kind, title).at(e.at_ms).run(&run.id, &run.name);
    match e.task_id.as_deref() {
        Some(id) if id != SUPERVISOR_TASK => entry.task(task_name(run, id)),
        _ => entry,
    }
}

fn translate(run: &Run, e: &Event, decision: Option<&SupervisorDecision>) -> Vec<Entry> {
    let t = e.task_id.as_deref().and_then(|id| task(run, id));
    let agent = t.map(|t| t.agent.name.clone()).unwrap_or_default();
    let name = t.map(|t| t.definition.name.clone()).unwrap_or_default();
    let msg = readable(run, &e.message);
    let tech = format!("{}: {}", e.kind, e.message);
    let one = |entry: Entry| vec![entry];
    match e.kind.as_str() {
        "run_started" => one(
            base(run, e, Level::Info, Kind::Run, "Started the work")
                .from(YOU)
                .body(run.prompt.clone())
                .details(tech),
        ),
        "plan_started" => {
            let steps: Vec<String> = run
                .tasks
                .iter()
                .enumerate()
                .map(|(i, t)| format!("{}. {} — {}", i + 1, t.definition.name, t.agent.name))
                .collect();
            let summary = run.supervision.as_ref().map(|s| s.summary.clone()).unwrap_or_default();
            one(
                base(run, e, Level::Info, Kind::Message, "Shared the plan with the team")
                    .from(boss(run))
                    .to("Team")
                    .body(format!("{summary}\n\n{}", steps.join("\n")).trim().to_owned()),
            )
        }
        "agent_assigned" => one(
            base(run, e, Level::Debug, Kind::Decision, format!("Chose {agent} for this step"))
                .from(APP)
                .details(msg),
        ),
        "dispatch" if e.task_id.as_deref() == Some(SUPERVISOR_TASK) => vec![],
        // Running an approved PC action: its own entries say what happened.
        "dispatch" if e.message.contains("\"tool_call\"") => vec![],
        "dispatch" => dispatch(run, e, t, tech),
        "tool_repeat_blocked" => one(
            base(run, e, Level::Warning, Kind::Tool, format!("{agent} tried to repeat an action that already worked; it was not run again"))
                .from(APP)
                .to(agent)
                .body("It was asked to finish if the step is done, or to choose a different next step.")
                .details(tech),
        ),
        "step_completed" => one(
            base(run, e, Level::Debug, Kind::Thinking, format!("{agent} finished a step"))
                .from(agent)
                .details(msg),
        ),
        "task_completed" | "agent_finished" => {
            let output = t.map(|t| clip(&t.output, RESULT_CHARS)).unwrap_or_default();
            one(
                base(run, e, Level::Success, Kind::Message, format!("Finished “{name}”"))
                    .from(agent)
                    .to(boss(run))
                    .body(output)
                    .details(tech),
            )
        }
        "task_failed" => one(
            base(run, e, Level::Error, Kind::Message, format!("Could not finish “{name}”"))
                .from(agent)
                .to(boss(run))
                .body(msg)
                .details(tech),
        ),
        "retry" => one(
            base(run, e, Level::Warning, Kind::Thinking, format!("{agent} ran into a problem and will try again"))
                .from(agent)
                .body(msg)
                .details(tech),
        ),
        "worker_failed" => one(
            base(run, e, Level::Error, Kind::Thinking, format!("{agent} stopped without an answer"))
                .from(agent)
                .body(msg)
                .details(tech),
        ),
        "waiting" => one(
            base(run, e, Level::Info, Kind::Waiting, format!("{agent} is waiting"))
                .from(agent)
                .body(msg)
                .details(tech),
        ),
        "supervisor_review" => {
            let reports = e.message.split_once(": ").map_or(e.message.as_str(), |(_, r)| r);
            let lines: Vec<String> = reports.split("; ").map(|l| format!("• {}", readable(run, l))).collect();
            one(
                base(run, e, Level::Info, Kind::Message, "Sent the latest progress for review")
                    .from(APP)
                    .to(boss(run))
                    .body(lines.join("\n")),
            )
        }
        "supervisor_decision" | "supervisor_rule" => decided(run, e, decision, tech),
        "supervisor_failed" => one(
            base(run, e, Level::Error, Kind::Thinking, "Could not review the progress")
                .from(boss(run))
                .body(msg)
                .details(tech),
        ),
        "supervisor_limit" => one(
            base(run, e, Level::Warning, Kind::Decision, "Stopped reviewing to avoid an endless loop")
                .from(APP)
                .body(msg),
        ),
        "supervisor_auto_finish" => one(
            base(run, e, Level::Success, Kind::Decision, "Everything is reviewed; the work is done")
                .from(APP)
                .body(msg),
        ),
        "user_answered" => {
            let answer = e.message.split_once(" A: ").map_or(e.message.as_str(), |(_, a)| a);
            one(
                base(run, e, Level::Info, Kind::Message, "Answered the question")
                    .from(YOU)
                    .to(boss(run))
                    .body(answer.to_owned())
                    .details(tech),
            )
        }
        "tool_requested" | "approval_requested" => tool_request(run, e, t, tech),
        "tool_completed" => tool_done(run, e, t, tech),
        "approved" | "rejected" => {
            let ok = e.kind == "approved";
            one(
                base(run, e, if ok { Level::Info } else { Level::Warning }, Kind::Question, if ok { format!("Allowed {agent} to go ahead") } else { format!("Refused {agent}'s request") })
                    .from(YOU)
                    .to(agent)
                    .details(msg),
            )
        }
        "run_finished" => finished(run, e),
        "restart" => one(
            base(run, e, Level::Warning, Kind::Run, "The app was closed while this work was running")
                .from(APP)
                .body("Nothing is repeated automatically. Open the run and choose Recover to continue, or Discard to close it.")
                .details(tech),
        ),
        "pause" => one(base(run, e, Level::Info, Kind::Run, "Paused the work").from(YOU).details(tech)),
        "resume" => one(base(run, e, Level::Info, Kind::Run, "Resumed the work").from(YOU).details(tech)),
        "stop" | "emergency_stop" => one(base(run, e, Level::Warning, Kind::Run, "Stopped the work").from(YOU).body("Steps already running may finish first.").details(tech)),
        "recover" => one(base(run, e, Level::Info, Kind::Run, "Recovered the work; press Resume to continue").from(YOU).details(tech)),
        "usage_overrun" => one(base(run, e, Level::Warning, Kind::Run, "The token budget is used up; new steps are paused").from(APP).body(format!("{msg} Raise “Shared tokens per run” in Settings, or the agent's token budget, then press Resume.")).details(tech)),
        "usage_above_estimate" => one(base(run, e, Level::Debug, Kind::Thinking, format!("{agent} used more tokens than estimated")).from(agent).body(msg)),
        "deadlock_confirmed" | "deadlock_recovered" => one(base(run, e, Level::Warning, Kind::Waiting, "Agents were blocking each other; it was resolved").from(APP).body(msg)),
        _ => one(
            base(run, e, Level::Debug, Kind::System, e.kind.replace('_', " "))
                .from(APP)
                .body(msg),
        ),
    }
}

/// A task was handed to its agent. The first time, this is the assignment
/// (with results shared from earlier steps); later turns are the agent working.
fn dispatch(run: &Run, e: &Event, t: Option<&TaskRun>, tech: String) -> Vec<Entry> {
    let Some(t) = t else { return vec![] };
    let agent = t.agent.name.clone();
    let tool_turns = t.tool_loop.as_ref().map_or(0, |l| l.calls.len());
    let first = t.completed_steps == 0 && tool_turns == 0;
    if !first {
        let what = if tool_turns > 0 { "is deciding its next action" } else { "is working on the next step" };
        return vec![base(run, e, Level::Debug, Kind::Thinking, format!("{agent} {what}")).from(agent).details(tech)];
    }
    let mut out = vec![];
    for dep in &t.definition.dependencies {
        if let Some(d) = task(run, dep) {
            if !d.output.trim().is_empty() {
                out.push(
                    base(run, e, Level::Info, Kind::Message, format!("Shared the result of “{}”", d.definition.name))
                        .from(d.agent.name.clone())
                        .to(agent.clone())
                        .body(clip(&d.output, SHARED_CHARS)),
                );
            }
        }
    }
    // `attempts` already counts this dispatch.
    let title = if t.retries > 0 || t.attempts > 1 {
        format!("Asked {agent} to try “{}” again", t.definition.name)
    } else {
        format!("Asked {agent} to do “{}”", t.definition.name)
    };
    let instructions = if t.definition.instructions.trim().is_empty() { t.definition.name.clone() } else { t.definition.instructions.clone() };
    out.push(base(run, e, Level::Info, Kind::Message, title).from(boss(run)).to(agent).body(instructions).details(tech));
    out
}

fn decided(run: &Run, e: &Event, d: Option<&SupervisorDecision>, tech: String) -> Vec<Entry> {
    let rule = e.kind == "supervisor_rule";
    let who = if rule { format!("{APP} (fixed rules)") } else { boss(run) };
    let Some(d) = d else {
        return vec![base(run, e, Level::Info, Kind::Decision, "Decided what happens next").from(who).body(readable(run, &e.message))];
    };
    let step = d.task_id.as_deref().map(|id| task_name(run, id)).unwrap_or_default();
    let to = d.agent_id.as_deref().map(|id| agent_name(run, id));
    // A decision the engine refused is recorded as "continue" with the reason.
    if d.reason.starts_with("Rejected (") {
        let why = d.reason.trim_start_matches("Rejected (").split(')').next().unwrap_or_default();
        return vec![base(run, e, Level::Warning, Kind::Decision, "Its decision could not be carried out; it must decide again")
            .from(who)
            .body(readable(run, why))
            .details(tech)];
    }
    let (level, kind, title) = match d.action {
        SupervisorAction::Continue => (Level::Info, Kind::Decision, "Decided to carry on".to_owned()),
        SupervisorAction::Retry => (Level::Warning, Kind::Decision, format!("Asked for “{step}” to be done again")),
        SupervisorAction::Reassign => (Level::Warning, Kind::Decision, format!("Gave “{step}” to {}", to.clone().unwrap_or_else(|| "another agent".into()))),
        SupervisorAction::AddTask => (Level::Info, Kind::Decision, format!("Added a new step “{step}”")),
        SupervisorAction::Finish => (Level::Success, Kind::Decision, "Decided the work is done".to_owned()),
        SupervisorAction::Abort => (Level::Error, Kind::Decision, "Decided to stop the work".to_owned()),
        SupervisorAction::AskUser => (Level::Warning, Kind::Question, "Has a question for you".to_owned()),
    };
    let body = if d.action == SupervisorAction::AskUser {
        run.supervision.as_ref().and_then(|s| s.question.clone()).unwrap_or_else(|| d.reason.clone())
    } else {
        readable(run, &d.reason)
    };
    let mut entry = base(run, e, if rule && level == Level::Info { Level::Warning } else { level }, kind, title).from(who).body(body).details(tech);
    if d.action == SupervisorAction::AskUser {
        entry = entry.to(YOU);
    } else if let Some(to) = to {
        entry = entry.to(to);
    }
    vec![entry]
}

fn tool_request(run: &Run, e: &Event, t: Option<&TaskRun>, tech: String) -> Vec<Entry> {
    let agent = t.map(|t| t.agent.name.clone()).unwrap_or_default();
    let call = t.and_then(|t| t.tool_loop.as_ref()).and_then(|l| l.pending.as_ref());
    let tool = call.map_or_else(|| e.message.split('(').next().unwrap_or("a tool").to_owned(), |c| c.tool.clone());
    let thought = call.map(|c| c.thought.clone()).unwrap_or_default();
    let args = call.map_or_else(|| e.message.clone(), |c| c.arguments.clone());
    let needs_ok = e.kind == "approval_requested";
    let (level, kind, title) = if needs_ok {
        (Level::Warning, Kind::Question, format!("{agent} needs your OK to use “{}”", words(&tool)))
    } else {
        (Level::Info, Kind::Tool, format!("{agent} is using “{}”", words(&tool)))
    };
    let mut entry = base(run, e, level, kind, title).from(agent).body(thought).details(format!("{tool} {args}\n\n{tech}"));
    if needs_ok {
        entry = entry.to(YOU);
    }
    vec![entry]
}

fn tool_done(run: &Run, e: &Event, t: Option<&TaskRun>, tech: String) -> Vec<Entry> {
    let agent = t.map(|t| t.agent.name.clone()).unwrap_or_default();
    let Some(call) = t.and_then(|t| t.tool_loop.as_ref()).and_then(|l| l.calls.last()) else {
        return vec![base(run, e, Level::Info, Kind::Tool, readable(run, &e.message)).from(agent).details(tech)];
    };
    let ok = call.status == ToolCallStatus::Succeeded;
    let title = if ok { format!("“{}” worked", words(&call.tool)) } else { format!("“{}” did not work", words(&call.tool)) };
    let result = tool_summary(&call.result);
    vec![base(run, e, if ok { Level::Success } else { Level::Error }, Kind::Tool, title)
        .from(agent)
        .body(result)
        .details(format!("{} {}\n\n{}", call.tool, call.arguments, call.result))]
}

/// "launch_app" → "launch app"; "gmail__send_email" → "gmail: send email".
fn words(tool: &str) -> String {
    tool.replace("__", ": ").replace('_', " ")
}

/// The readable part of a tool reply (its message or error), not the whole JSON.
fn tool_summary(result: &str) -> String {
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(result) {
        // A lookup: what it found, in place of the passages themselves.
        if let (true, Some(sources)) = (v["success"] == true, v["sources"].as_array()) {
            let list: Vec<&str> = sources.iter().filter_map(serde_json::Value::as_str).collect();
            return if list.is_empty() { "Nothing found.".into() } else { format!("{}\n- {}", if v["opened"] == true { "Read:" } else { "Found:" }, list.join("\n- ")) };
        }
        for key in ["message", "error", "summary"] {
            if let Some(s) = v[key].as_str().filter(|s| !s.is_empty()) {
                return clip(s, 600);
            }
        }
        return String::new();
    }
    clip(result, 600)
}

fn finished(run: &Run, e: &Event) -> Vec<Entry> {
    let (level, title) = match run.status {
        RunStatus::Completed => (Level::Success, "The work is complete"),
        RunStatus::Failed => (Level::Error, "The work failed"),
        RunStatus::Cancelled => (Level::Warning, "The work was cancelled"),
        _ => (Level::Info, "The work ended"),
    };
    let answer = run.supervision.as_ref().map(|s| s.final_answer.clone()).unwrap_or_default();
    let mut out = vec![];
    if !answer.trim().is_empty() {
        out.push(
            base(run, e, Level::Success, Kind::Message, "Sent you the final result")
                .from(boss(run))
                .to(YOU)
                .body(clip(&answer, RESULT_CHARS)),
        );
    }
    out.push(base(run, e, level, Kind::Run, title).from(APP).details(format!("{}: {}", e.kind, e.message)));
    out
}

/// Logs one model call made for `job`: who is thinking, and later the reply.
pub struct ModelCall {
    started: std::time::Instant,
    entry: Entry,
    agent: String,
    model: String,
}

/// What the model is (for people): "Qwen 1.5B on this PC", "gpt-4o (OpenAI)".
fn model_label(job: &Job) -> String {
    let agent = &job.agent;
    if job.settings.mode == Mode::Demo {
        return "demo mode (no AI model)".into();
    }
    if let Some(external) = &agent.external {
        return format!("external agent at {}", external.endpoint);
    }
    if let Some(provider) = agent.provider_id.as_ref().and_then(|id| job.settings.providers.iter().find(|p| &p.id == id)) {
        return format!("{} ({})", agent.model, provider.name);
    }
    if agent.local_model_id.is_some() {
        return format!("{} on this PC", agent.model);
    }
    format!("{} via Ollama", agent.model)
}

impl ModelCall {
    pub fn start(job: &Job, run_name: &str, task_name: &str) -> Self {
        let supervising = job.task_id == SUPERVISOR_TASK;
        let model = model_label(job);
        let title = if job.run_id.is_empty() {
            format!("{} is writing a plan", job.agent.name)
        } else if supervising {
            format!("{} is reviewing the progress", job.agent.name)
        } else {
            format!("{} is thinking", job.agent.name)
        };
        let mut entry = Entry::new(Level::Info, Kind::Thinking, title)
            .run(&job.run_id, run_name)
            .from(job.agent.name.clone());
        if !supervising {
            entry = entry.task(task_name.to_owned());
        }
        entry.clone().body(format!("Using {model}.")).details(format!("Prompt sent to the model:\n\n{}\n\nContext:\n{}", job.prompt, job.context)).record();
        Self { started: std::time::Instant::now(), entry, agent: job.agent.name.clone(), model }
    }

    pub fn finish(self, result: &StepResult) {
        let secs = self.started.elapsed().as_secs_f64();
        let tokens = result.tokens.map(|t| format!(", {t} tokens")).unwrap_or_default();
        let entry = match &result.error {
            None => self
                .entry
                .clone()
                .title_level(Level::Debug, format!("{} answered in {secs:.1} s", self.agent))
                .body(format!("{}{tokens}.", self.model))
                .details(format!("Model reply:\n\n{}", result.text)),
            Some(error) => self
                .entry
                .clone()
                .title_level(Level::Error, format!("{}'s model failed after {secs:.1} s", self.agent))
                .body(explain(error))
                .details(error.clone()),
        };
        entry.record();
    }
}

trait Retitle {
    fn title_level(self, level: Level, title: String) -> Self;
}
impl Retitle for Entry {
    fn title_level(mut self, level: Level, title: String) -> Self {
        self.level = level;
        self.title = title;
        self.at_ms = 0;
        self.body = None;
        self.details = None;
        self
    }
}

/// A short, plain explanation of a model error, with what to do about it.
pub fn explain(error: &str) -> String {
    let e = error.to_lowercase();
    if e.contains("external agent") || e.contains("remote") || e.contains("a2a") {
        clip(error, 500)
    } else if e.contains("ollama") && (e.contains("connection") || e.contains("error sending request")) {
        "Could not reach Ollama on this PC. Start Ollama, or give this agent another model.".into()
    } else if e.contains("api key") || e.contains("401") || e.contains("unauthorized") {
        "The model provider refused the API key. Check it in Settings → Model providers.".into()
    } else if e.contains("timed out") || e.contains("timeout") || e.contains("deadline") {
        format!("The model took too long to answer. {}", clip(error, 300))
    } else if e.contains("ram") || e.contains("memory") {
        format!("Not enough memory for the model. {}", clip(error, 300))
    } else {
        clip(error, 500)
    }
}

/// One plain entry about the app itself.
pub fn system(level: Level, title: impl Into<String>, body: impl Into<String>) {
    Entry::new(level, Kind::System, title).from(APP).body(body).record();
}

/// One entry tied to a run.
pub fn about_run(run: &Run, level: Level, kind: Kind, title: impl Into<String>, body: impl Into<String>) {
    Entry::new(level, kind, title).run(&run.id, &run.name).from(APP).body(body).record();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_ids_become_names() {
        let mut w = orchestrator::prototype::seed();
        let workflow = w.workflows[0].clone();
        let id = orchestrator::prototype::launch(&mut w, &workflow.id, "x", 1).unwrap();
        let run = w.runs.iter().find(|r| r.id == id).unwrap();
        let t = &run.tasks[0];
        let text = readable(run, &format!("Waiting for: {}", t.definition.id));
        assert_eq!(text, format!("Waiting for: “{}”", t.definition.name));
    }

    #[test]
    fn errors_are_explained() {
        assert!(explain("Ollama connection/timeout error: error sending request for url").contains("Start Ollama"));
        assert_eq!(explain("odd"), "odd");
    }

    #[test]
    fn new_events_become_conversation_entries() {
        observability::activity::set_console(false);
        let mut w = orchestrator::prototype::seed();
        let workflow = w.workflows[0].clone();
        let before = w.clone();
        let id = orchestrator::prototype::launch(&mut w, &workflow.id, "Write about nature", 1).unwrap();
        let start = since(0, 1).last_id;
        after_commit(&before, &w);
        let page = since(start, 100);
        let mine: Vec<_> = page.entries.iter().filter(|e| e.run_id.as_deref() == Some(id.as_str())).collect();
        assert!(mine.iter().any(|e| e.title == "Started the work" && e.from.as_deref() == Some("You")));
        // Nothing new: nothing logged twice.
        let count = |p: &Page| p.entries.iter().filter(|e| e.run_id.as_deref() == Some(id.as_str())).count();
        let before_again = count(&since(start, 5000));
        after_commit(&w, &w);
        assert_eq!(count(&since(start, 5000)), before_again);
    }
}
