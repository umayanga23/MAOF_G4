//! Planner (supervisor) agent: plans a workflow from the user's prompt, then
//! receives every task's status report (completed with output, or failed with
//! its error) and decides what happens next: continue, retry, reassign to
//! another agent, add a task, finish with a final answer, or abort.
//!
//! Engine rules:
//! * While a review is due or the supervisor is deciding, no new worker step
//!   starts, so every decision is made before more work depends on it.
//!   Calls already in flight are allowed to finish and are reported next.
//! * A run with a supervisor does not end until every task result has been
//!   reviewed (or the supervisor has finished/aborted).
//! * The supervisor's reply is untrusted data: it is parsed as JSON and every
//!   action is validated (known task, known team agent, limits). An invalid
//!   reply or a failed supervisor call falls back to fixed, visible rules so a
//!   run can never hang waiting for a decision.
//! * In Demo mode no model is called; the same fixed rules decide, labelled as such.
use super::*;
use serde_json::Value;

pub const SUPERVISOR_TASK: &str = "__supervisor__";
pub const MAX_PLAN_TASKS: usize = 12;
const MAX_RUN_TASKS: usize = 24;
/// Restarts (retry or reassign) the supervisor may order per task.
const MAX_ROUNDS: u32 = 2;
const REPORT_OUTPUT_CHARS: usize = 1200;
/// Supervisor replies need room for a whole plan, or decisions plus a final
/// answer. The local engine lowers this to what the model's context leaves.
const SUPERVISOR_OUTPUT_TOKENS: u32 = 2048;
const MAX_REVIEW_ACTIONS: u64 = 4;

/// The team's IDs, as the only values an `agent_id` may take.
fn agent_ids(team: &[Agent]) -> Vec<Value> {
    team.iter().map(|a| Value::String(a.id.clone())).collect()
}

/// JSON Schema for a plan. Agent IDs are limited to the current team, so a
/// model cannot invent an agent; lengths are bounded so a plan always fits.
pub fn plan_schema(team: &[Agent]) -> String {
    serde_json::json!({
        "type": "object",
        "properties": {
            "summary": {"type": "string", "maxLength": 400},
            "tasks": {"type": "array", "minItems": 1, "maxItems": 8, "items": {
                "type": "object",
                "properties": {
                    "id": {"type": "string", "maxLength": 40},
                    "name": {"type": "string", "maxLength": 120},
                    "agent_id": {"type": "string", "enum": agent_ids(team)},
                    "uses_pc": {"type": "boolean"},
                    "instructions": {"type": "string", "maxLength": 700},
                    "depends_on": {"type": "array", "maxItems": 8, "items": {"type": "string", "maxLength": 40}}
                },
                "required": ["id", "name", "agent_id", "uses_pc", "instructions", "depends_on"]
            }}
        },
        "required": ["summary", "tasks"]
    })
    .to_string()
}

/// JSON Schema for a review decision (one flat shape for every action).
pub fn review_schema(team: &[Agent]) -> String {
    let mut ids = agent_ids(team);
    ids.push(Value::String(String::new()));
    serde_json::json!({
        "type": "object",
        "properties": {
            "actions": {"type": "array", "minItems": 1, "maxItems": MAX_REVIEW_ACTIONS, "items": {
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["continue", "retry", "reassign", "add_task", "finish", "abort", "ask_user"]},
                    "task_id": {"type": "string", "maxLength": 40},
                    "agent_id": {"type": "string", "enum": ids},
                    "name": {"type": "string", "maxLength": 120},
                    "instructions": {"type": "string", "maxLength": 700},
                    "depends_on": {"type": "array", "maxItems": 8, "items": {"type": "string", "maxLength": 40}},
                    "reason": {"type": "string", "maxLength": 400},
                    "answer": {"type": "string"}
                },
                "required": ["action", "task_id", "agent_id", "name", "instructions", "depends_on", "reason", "answer"]
            }}
        },
        "required": ["actions"]
    })
    .to_string()
}

// ---------------------------------------------------------------- planning

const PLAN_CONTRACT: &str = r#"You are the planner (supervisor) of a team of AI agents.
Break the user's goal into a small workflow of tasks and assign each task to the best team member.
Rules:
- Use only agent IDs from the team list. You may assign tasks to yourself.
- If the team has only one agent, still write the plan, with all tasks assigned to it.
- 1 to 8 tasks. Each task must be concrete and doable by its agent in one reply.
- Keep it short: summary under 300 characters, instructions under 500 characters each.
- "depends_on" lists task IDs whose results this task needs. Independent tasks run in parallel.
- "uses_pc": true when the task must act on this computer (open an app, type into it, click, read the screen); false when it only produces text.
- Tasks with "uses_pc": true can only be done by agents that "can use tools". Other agents only write text. Do not split typing into an app from writing the text it needs: a tool agent can write and type in one task.
- Reply with JSON only, no other text, in exactly this shape:
{"summary":"one or two sentences describing the approach","tasks":[{"id":"t1","name":"short task name","agent_id":"<team agent id>","uses_pc":false,"instructions":"what exactly to do and what to return","depends_on":[]}]}"#;

fn team_list(team: &[Agent], supervisor_id: &str) -> String {
    team.iter()
        .map(|a| {
            format!(
                "- id: {} | name: {} | role: {}{}{}",
                a.id,
                a.name,
                a.role,
                if a.capabilities.is_empty() {
                    String::new()
                } else {
                    format!(" | skills: {}", a.capabilities.join(", "))
                } + &if a.tools.is_empty() {
                    String::new()
                } else {
                    format!(" | can use tools: {} (operates this PC: opens apps, reads screens, types, clicks){}", a.tools.join(", "), if a.vision { "; can see screenshots" } else { "" })
                },
                if a.id == supervisor_id { " | (you)" } else { "" }
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The model call that drafts a plan. It is not part of any run.
pub fn planning_job(supervisor: &Agent, team: &[Agent], prompt: &str, settings: &Settings) -> Job {
    let mut agent = supervisor.clone();
    agent.instructions = format!("{}\n\n{}", PLAN_CONTRACT, supervisor.instructions);
    let mut settings = settings.clone();
    settings.output_tokens = settings.output_tokens.max(SUPERVISOR_OUTPUT_TOKENS);
    Job {
        kind: JobKind::Model,
        run_id: "planning".into(),
        task_id: SUPERVISOR_TASK.into(),
        attempt_id: Uuid::new_v4().to_string(),
        agent,
        prompt: format!(
            "User goal:\n{prompt}\n\nTeam:\n{}\n\nWrite the plan as JSON now.",
            team_list(team, &supervisor.id)
        ),
        context: String::new(),
        step: 1,
        settings,
        fail_demo: false,
        response_schema: Some(plan_schema(team)),
        images: vec![],
    }
}

/// A second planning attempt after an unusable reply: the planner sees the error.
pub fn repair_job(job: &Job, reply: &str, error: &str) -> Job {
    let mut job = job.clone();
    job.attempt_id = Uuid::new_v4().to_string();
    job.prompt = format!(
        "{}

Your previous reply could not be used: {error}
It began: {}
Reply again with only the JSON plan. Keep it shorter.",
        job.prompt,
        reply.chars().take(300).collect::<String>()
    );
    job
}

/// Finds the JSON object in a model reply (code fences and chatter tolerated).
fn json_object(text: &str) -> Option<Value> {
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    if end <= start {
        return None;
    }
    let candidate = &text[start..=end];
    serde_json::from_str(candidate).ok().or_else(|| {
        // Some small models emit trailing commas; drop them and retry.
        let cleaned = candidate.replace(",}", "}").replace(",]", "]").replace(", }", "}").replace(", ]", "]");
        serde_json::from_str(&cleaned).ok()
    })
}
fn text(v: &Value, key: &str, max: usize) -> String {
    v[key].as_str().unwrap_or("").trim().chars().take(max).collect()
}
fn ids(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect())
        .unwrap_or_default()
}
fn slug(raw: &str, fallback: usize) -> String {
    let s: String = raw
        .trim()
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
        .take(40)
        .collect();
    let s = s.trim_matches('-').to_owned();
    if s.is_empty() || s == SUPERVISOR_TASK {
        format!("task-{fallback}")
    } else {
        s
    }
}
/// Resolves a team member by ID, or by name for models that use names.
fn member<'a>(team: &'a [Agent], key: &str) -> Option<&'a Agent> {
    let key = key.trim();
    team.iter()
        .find(|a| a.id == key)
        .or_else(|| team.iter().find(|a| a.name.eq_ignore_ascii_case(key)))
}

/// Parses and repairs the supervisor's plan reply.
pub fn parse_plan(reply: &str, supervisor: &Agent, team: &[Agent]) -> Result<Plan, String> {
    let v = json_object(reply).ok_or_else(|| {
        format!(
            "The planner's reply was not a JSON plan. Reply started with: {}",
            reply.chars().take(240).collect::<String>()
        )
    })?;
    let raw = v["tasks"].as_array().ok_or("The planner's reply has no task list.")?;
    if raw.is_empty() {
        return Err("The planner proposed no tasks.".into());
    }
    let mut tasks: Vec<PlannedTask> = Vec::new();
    let mut renamed: Vec<(String, String)> = Vec::new();
    for (n, t) in raw.iter().take(MAX_PLAN_TASKS).enumerate() {
        let original = t["id"].as_str().map(str::to_owned).unwrap_or_else(|| format!("{}", n + 1));
        let mut id = slug(&original, n + 1);
        while tasks.iter().any(|x| x.id == id) {
            id = format!("{id}-{}", n + 1);
        }
        renamed.push((original, id.clone()));
        let requested = t["agent_id"].as_str().or(t["agent"].as_str()).unwrap_or("");
        // Unknown agent: give it to the supervisor rather than reject the whole plan.
        let agent = member(team, requested).unwrap_or(supervisor);
        let name = text(t, "name", 200);
        tasks.push(PlannedTask {
            id,
            name: if name.is_empty() { format!("Task {}", n + 1) } else { name },
            agent_id: agent.id.clone(),
            instructions: text(t, "instructions", 4000),
            uses_pc: t["uses_pc"].as_bool().unwrap_or(false),
            retry_limit: None,
            dependencies: {
                let mut d = ids(&t["depends_on"]);
                d.extend(ids(&t["dependencies"]));
                d
            },
        });
    }
    // Map dependency names onto repaired IDs; drop unknown or self references.
    let known: Vec<String> = tasks.iter().map(|t| t.id.clone()).collect();
    for t in &mut tasks {
        let own = t.id.clone();
        let mut deps: Vec<String> = t
            .dependencies
            .iter()
            .filter_map(|d| {
                renamed
                    .iter()
                    .find(|(o, _)| o == d)
                    .map(|(_, n)| n.clone())
                    .or_else(|| known.iter().find(|k| *k == d).cloned())
            })
            .filter(|d| *d != own)
            .collect();
        deps.sort();
        deps.dedup();
        t.dependencies = deps;
    }
    let plan = Plan {
        supervisor_id: supervisor.id.clone(),
        summary: text(&v, "summary", 1000),
        tasks,
        rule_based: false,
    };
    validate_plan(&plan, team)?;
    Ok(plan)
}

/// A fixed-rule plan (Demo mode): one task per team member, run in parallel;
/// with a single agent, one task for it.
pub fn rule_plan(supervisor: &Agent, team: &[Agent], prompt: &str) -> Plan {
    let mut workers: Vec<&Agent> = team.iter().filter(|a| a.id != supervisor.id).collect();
    workers.sort_by_key(|a| a.priority);
    workers.truncate(6);
    let tasks = if workers.is_empty() {
        vec![PlannedTask {
            id: "task-1".into(),
            name: "Complete the request".into(),
            agent_id: supervisor.id.clone(),
            instructions: format!("Do the whole request: {prompt}"),
            dependencies: vec![],
            ..Default::default()
        }]
    } else {
        workers
            .iter()
            .enumerate()
            .map(|(i, a)| PlannedTask {
                id: format!("task-{}", i + 1),
                name: format!("{} contribution", a.name),
                agent_id: a.id.clone(),
                instructions: format!("As {} ({}), contribute to: {prompt}", a.name, a.role),
                dependencies: vec![],
                ..Default::default()
            })
            .collect()
    };
    Plan {
        supervisor_id: supervisor.id.clone(),
        summary: "Demo plan made by fixed rules (no model was called): each team member contributes in parallel and the supervisor reviews every result.".into(),
        tasks,
        rule_based: true,
    }
}

pub fn validate_plan(plan: &Plan, agents: &[Agent]) -> Result<(), String> {
    if plan.tasks.is_empty() || plan.tasks.len() > MAX_PLAN_TASKS {
        return Err(format!("A plan needs 1–{MAX_PLAN_TASKS} tasks."));
    }
    let supervisor = agents
        .iter()
        .find(|a| a.id == plan.supervisor_id)
        .ok_or("The planner (supervisor) agent no longer exists.")?;
    if !supervisor.supervisor {
        return Err(format!("{} is not marked as a planner (supervisor) agent.", supervisor.name));
    }
    if supervisor.external.is_some() {
        return Err("A planner (supervisor) agent must use a local or cloud model.".into());
    }
    if plan.summary.len() > 1000 {
        return Err("The plan summary is too long.".into());
    }
    for t in &plan.tasks {
        if t.instructions.len() > 4000 || t.id == SUPERVISOR_TASK {
            return Err(format!("Task '{}' is invalid.", t.name));
        }
    }
    validate_workflow(&plan_workflow(plan), agents)
}

fn definition(t: &PlannedTask) -> TaskDefinition {
    TaskDefinition {
        id: t.id.clone(),
        name: t.name.clone(),
        agent_id: t.agent_id.clone(),
        assignment: TaskAssignment::Manual,
        required_capabilities: vec![],
        dependencies: t.dependencies.clone(),
        steps: 1,
        publish_report: false,
        fail_once: false,
        release_after_ms: 0,
        resource_plan: vec![],
        document_id: None,
        instructions: t.instructions.clone(),
        retry_limit: t.retry_limit,
    }
}

/// Steps the planner marked as acting on the PC whose agent cannot use tools.
pub fn missing_pc_access<'a>(plan: &'a Plan, agents: &[Agent]) -> Vec<&'a PlannedTask> {
    plan.tasks
        .iter()
        .filter(|t| t.uses_pc && agents.iter().find(|a| a.id == t.agent_id).is_none_or(|a| a.tools.is_empty()))
        .collect()
}

/// How often the supervisor may restart this task (task, then agent, then default).
pub fn restart_limit(t: &TaskRun) -> u32 {
    t.definition.retry_limit.or(t.agent.retry_limit).unwrap_or(MAX_ROUNDS)
}

/// What a finished attempt produced: its output, or its error.
fn result_of(t: &TaskRun) -> &str {
    if t.status == TaskStatus::Completed { &t.output } else { &t.wait_reason }
}

fn same_text(a: &str, b: &str) -> bool {
    let norm = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    !a.trim().is_empty() && norm(a) == norm(b)
}
fn plan_workflow(plan: &Plan) -> Workflow {
    Workflow {
        id: format!("plan-{}", plan.supervisor_id),
        name: "Supervisor plan".into(),
        tasks: plan.tasks.iter().map(definition).collect(),
    }
}

/// Starts a supervised run from a reviewed plan.
pub fn launch_plan(w: &mut Workspace, plan: &Plan, prompt: &str, now: u64) -> Result<String, String> {
    validate_plan(plan, &w.agents)?;
    if w.settings.mode != Mode::Demo && plan.rule_based {
        return Err("This plan was made by Demo-mode rules. Suggest a new plan in Live mode.".into());
    }
    if w.settings.mode != Mode::Demo {
        if let Some(t) = missing_pc_access(plan, &w.agents).first() {
            let agent = w.agents.iter().find(|a| a.id == t.agent_id).map_or("its agent", |a| a.name.as_str());
            return Err(format!(
                "Step '{}' must act on this PC, but {agent} cannot use desktop tools. Allow {agent} to operate the PC, or give the step to an agent that can.",
                t.name
            ));
        }
    }
    let supervisor = w.agents.iter().find(|a| a.id == plan.supervisor_id).cloned().unwrap();
    let mut wf = plan_workflow(plan);
    wf.name = format!("Planned by {}", supervisor.name);
    let id = start_run(w, &wf, prompt, now)?;
    let team = w.agents.clone();
    let run = w.runs.iter_mut().find(|r| r.id == id).unwrap();
    run.supervision = Some(Supervision {
        supervisor: supervisor.clone(),
        team,
        summary: plan.summary.clone(),
        reviewed: vec![],
        in_review: vec![],
        attempt_id: None,
        decisions: vec![],
        reviews: 0,
        rounds: Default::default(),
        outcome: None,
        final_answer: String::new(),
        tokens: 0,
        uncertain_tokens: 0,
        invalid_replies: 0,
        last_error: String::new(),
        question: None,
        answer: None,
        notice: None,
        stuck: 0,
        previous_outputs: Default::default(),
    });
    event(
        run,
        now,
        "plan_started",
        None,
        format!(
            "{} planned {} task(s){}: {}",
            supervisor.name,
            plan.tasks.len(),
            if plan.rule_based { " by Demo rules" } else { "" },
            plan.summary
        ),
    );
    Ok(id)
}

// ---------------------------------------------------------------- reviewing

fn key(run: &Run, t: &TaskRun) -> String {
    let round = run
        .supervision
        .as_ref()
        .and_then(|s| s.rounds.get(&t.definition.id).copied())
        .unwrap_or(0);
    format!("{}#{round}", t.definition.id)
}
/// Finished task results the supervisor has not seen yet.
fn unreported(run: &Run) -> Vec<usize> {
    let Some(s) = &run.supervision else { return vec![] };
    (0..run.tasks.len())
        .filter(|&i| {
            let t = &run.tasks[i];
            let k = key(run, t);
            t.status.terminal() && !s.reviewed.contains(&k) && !s.in_review.contains(&k)
        })
        .collect()
}
fn report_line(t: &TaskRun) -> String {
    match t.status {
        TaskStatus::Completed => format!("{}: completed", t.definition.id),
        TaskStatus::Cancelled => format!("{}: cancelled", t.definition.id),
        _ => format!("{}: failed — {}", t.definition.id, t.wait_reason.chars().take(160).collect::<String>()),
    }
}

/// True while new worker steps must wait for the supervisor.
pub fn holds_dispatch(run: &Run) -> bool {
    let Some(s) = &run.supervision else { return false };
    s.outcome.is_none()
        && (s.attempt_id.is_some() || s.question.is_some() || s.answer.is_some() || s.notice.is_some() || !unreported(run).is_empty())
}

/// May the run end now? Also auto-finishes when everything is reviewed but the
/// supervisor never said "finish".
pub fn may_settle(run: &mut Run, now: u64) -> bool {
    let Some(s) = &run.supervision else { return true };
    if s.attempt_id.is_some() {
        return false;
    }
    if run.status == RunStatus::Stopping || s.outcome.is_some() {
        return true;
    }
    if s.question.is_some() || s.answer.is_some() || s.notice.is_some() {
        return false;
    }
    if !unreported(run).is_empty() {
        return false;
    }
    if run.tasks.iter().all(|t| t.status.terminal()) {
        let all_done = run.tasks.iter().all(|t| t.status == TaskStatus::Completed);
        let answer = run
            .tasks
            .iter()
            .filter(|t| t.status == TaskStatus::Completed && !t.output.is_empty())
            .map(|t| format!("## {}\n{}", t.definition.name, t.output))
            .collect::<Vec<_>>()
            .join("\n\n");
        conclude(
            run,
            if all_done { SupervisionOutcome::Finished } else { SupervisionOutcome::Aborted },
            answer,
            now,
        );
        event(
            run,
            now,
            "supervisor_auto_finish",
            None,
            "Every task result was reviewed and nothing is left to do; the run ends with the task outputs as its result.".into(),
        );
    }
    true
}

const REVIEW_CONTRACT: &str = r#"You are the planner (supervisor) of this run. Worker agents report back to you when a task completes or fails.
Decide what to do next. Possible actions:
- "continue": the plan is on track; let the remaining tasks run.
- "retry": run a failed (or poor) task again, optionally with better "instructions".
- "reassign": give a task to a different team agent ("agent_id"), optionally with new "instructions".
- "add_task": add a new task: its new id in "task_id", plus "name", "agent_id", "instructions" and "depends_on".
- "finish": the goal is achieved. Put the complete final result for the user in "answer".
- "abort": the goal cannot be achieved; explain in "reason".
- "ask_user": the next step is risky or unclear (could lose data, spend money, contact people, or the goal is ambiguous). Put your question for the user in "answer"; the run pauses until they reply, then you decide again.
Leave fields that do not apply to an action as "" or [].
Reply with JSON only, in exactly this shape:
{"actions":[{"action":"continue","task_id":"","agent_id":"","name":"","instructions":"","depends_on":[],"reason":"why","answer":""}]}"#;

fn review_prompt(run: &Run, reports: &[usize]) -> String {
    let s = run.supervision.as_ref().unwrap();
    let board = run
        .tasks
        .iter()
        .map(|t| {
            format!(
                "- {} | {} | agent {} | {:?} | restarts used {} of {}",
                t.definition.id,
                t.definition.name,
                t.agent.id,
                t.status,
                s.rounds.get(&t.definition.id).copied().unwrap_or(0),
                restart_limit(t)
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let reports = reports
        .iter()
        .map(|&i| {
            let t = &run.tasks[i];
            let tools = super::agent_tools::report(t);
            let repeated = if s.previous_outputs.get(&t.definition.id).is_some_and(|p| same_text(p, result_of(t))) {
                " NOTE: this is the same result as the previous attempt; repeating the same request will not change it. Reassign it to another agent or try another way."
            } else {
                ""
            };
            match t.status {
                TaskStatus::Completed => format!(
                    "- {} ({}) by {}: COMPLETED.{tools}{repeated} Output:\n{}",
                    t.definition.id,
                    t.definition.name,
                    t.agent.name,
                    t.output.chars().take(REPORT_OUTPUT_CHARS).collect::<String>()
                ),
                TaskStatus::Cancelled => format!("- {} ({}): CANCELLED.", t.definition.id, t.definition.name),
                _ => format!(
                    "- {} ({}) by {}: FAILED.{repeated} Error: {}{tools}",
                    t.definition.id,
                    t.definition.name,
                    t.agent.name,
                    t.wait_reason.chars().take(600).collect::<String>()
                ),
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "User goal:\n{}\n\nYour plan: {}\n\nTeam:\n{}\n\nTask board:\n{board}\n\nNew status reports:\n{reports}\n\nEach task's restart limit is on the board. Task limit: {MAX_RUN_TASKS}. Decide now (JSON only).",
        run.prompt,
        s.summary,
        team_list(&s.team, &s.supervisor.id),
    )
}

/// Called by dispatch: starts a supervisor review when results are waiting.
/// In Demo mode the fixed rules decide at once and no job is returned.
pub fn review(run: &mut Run, now: u64) -> Option<Job> {
    let s = run.supervision.as_ref()?;
    if s.outcome.is_some() || s.attempt_id.is_some() {
        return None;
    }
    let pending = unreported(run);
    if pending.is_empty() && s.answer.is_none() && s.notice.is_none() {
        return None;
    }
    let keys: Vec<String> = pending.iter().map(|&i| key(run, &run.tasks[i])).collect();
    let lines: Vec<String> = pending.iter().map(|&i| report_line(&run.tasks[i])).collect();
    if run.settings.mode == Mode::Demo {
        let s = run.supervision.as_mut().unwrap();
        s.answer = None;
        s.notice = None;
        s.reviewed.extend(keys);
        s.reviews += 1;
        rule_decision(run, lines, "Demo mode: fixed rules decide; no model was called.", now);
        return None;
    }
    let mut prompt = review_prompt(run, &pending);
    let s = run.supervision.as_mut().unwrap();
    if let Some(notice) = s.notice.take() {
        prompt.push_str(&format!(
            "\n\nYour previous decision could not be carried out: {notice}\nDo not repeat it. Choose a different way: reassign the task to another agent, add a task that uses a different method, ask_user, finish with what you have, or abort."
        ));
    }
    if let Some(answer) = s.answer.take() {
        prompt.push_str(&format!("

The user answered your question: {answer}
Decide now, taking the answer into account."));
    }
    let attempt_id = Uuid::new_v4().to_string();
    s.attempt_id = Some(attempt_id.clone());
    s.in_review = keys;
    s.reviews += 1;
    let mut agent = s.supervisor.clone();
    agent.instructions = format!("{}\n\n{}", REVIEW_CONTRACT, agent.instructions);
    let step = s.reviews;
    let schema = review_schema(&s.team);
    run.api_calls += 1;
    let mut settings = run.settings.clone();
    settings.output_tokens = settings.output_tokens.max(SUPERVISOR_OUTPUT_TOKENS);
    event(
        run,
        now,
        "supervisor_review",
        None,
        format!("Status reports sent to {}: {}", agent.name, lines.join("; ")),
    );
    Some(Job {
        kind: JobKind::Model,
        run_id: run.id.clone(),
        task_id: SUPERVISOR_TASK.into(),
        attempt_id,
        agent,
        prompt,
        context: String::new(),
        step,
        settings,
        fail_demo: false,
        response_schema: Some(schema),
        images: vec![],
    })
}

/// Applies the supervisor's reply (or failure). Returns false for stale jobs.
pub fn apply(run: &mut Run, job: &Job, result: StepResult, now: u64) -> bool {
    if run.id != job.run_id || run.status.terminal() || run.status == RunStatus::Interrupted {
        return false;
    }
    let reserve = run.settings.step_tokens;
    let Some(s) = run.supervision.as_mut() else { return false };
    if s.attempt_id.as_deref() != Some(&job.attempt_id) {
        return false;
    }
    s.attempt_id = None;
    match result.tokens {
        Some(n) => s.tokens += n,
        None => s.uncertain_tokens += reserve,
    }
    let keys = std::mem::take(&mut s.in_review);
    let lines: Vec<String> = keys
        .iter()
        .filter_map(|k| {
            let id = k.rsplit_once('#').map_or(k.as_str(), |(id, _)| id);
            run.tasks.iter().find(|t| t.definition.id == id).map(report_line)
        })
        .collect();
    let s = run.supervision.as_mut().unwrap();
    s.reviewed.extend(keys);
    if run.status == RunStatus::Stopping {
        settle(run, now);
        return true;
    }
    if let Some(error) = result.error {
        let s = run.supervision.as_mut().unwrap();
        s.last_error = error.clone();
        event(run, now, "supervisor_failed", None, error.clone());
        rule_decision(run, lines, &format!("The supervisor call failed ({error}); fixed rules decided instead."), now);
        settle(run, now);
        return true;
    }
    let actions = json_object(&result.text)
        .and_then(|v| v["actions"].as_array().cloned().or_else(|| v.get("action").map(|_| vec![v.clone()])));
    match actions {
        Some(actions) if !actions.is_empty() => {
            run.supervision.as_mut().unwrap().invalid_replies = 0;
            for a in actions.iter().take(6) {
                apply_action(run, a, &lines, now);
            }
        }
        _ => {
            let s = run.supervision.as_mut().unwrap();
            s.invalid_replies += 1;
            let snippet: String = result.text.chars().take(200).collect();
            rule_decision(
                run,
                lines,
                &format!("The supervisor's reply was not valid decision JSON; fixed rules decided instead. Reply began: {snippet}"),
                now,
            );
        }
    }
    let limit = 3 * run.tasks.len() as u32 + 8;
    let s = run.supervision.as_ref().unwrap();
    if s.outcome.is_none() && s.reviews >= limit {
        conclude(run, SupervisionOutcome::Aborted, String::new(), now);
        event(run, now, "supervisor_limit", None, format!("Stopped after {limit} supervisor reviews to prevent an endless loop."));
    }
    settle(run, now);
    true
}

fn record(run: &mut Run, d: SupervisorDecision, now: u64) {
    let message = format!(
        "{:?}{}{}: {}",
        d.action,
        d.task_id.as_ref().map(|t| format!(" {t}")).unwrap_or_default(),
        d.agent_id.as_ref().map(|a| format!(" → {a}")).unwrap_or_default(),
        d.reason
    );
    let kind = if d.rule_based { "supervisor_rule" } else { "supervisor_decision" };
    let s = run.supervision.as_mut().unwrap();
    s.decisions.push(d);
    if s.decisions.len() > 200 {
        s.decisions.remove(0);
    }
    event(run, now, kind, None, message);
}

fn apply_action(run: &mut Run, a: &Value, reports: &[String], now: u64) {
    let action = a["action"].as_str().unwrap_or("").trim().to_lowercase();
    let reason = text(a, "reason", 1000);
    let task_id = a["task_id"].as_str().map(|t| t.trim().to_owned()).filter(|t| !t.is_empty());
    let mut decision = SupervisorDecision {
        at_ms: now,
        reports: reports.to_vec(),
        action: SupervisorAction::Continue,
        task_id: task_id.clone(),
        agent_id: None,
        reason: if reason.is_empty() { "No reason given.".into() } else { reason },
        rule_based: false,
    };
    let outcome: Result<(), String> = match action.as_str() {
        "continue" | "" => Ok(()),
        "retry" | "reassign" => {
            decision.action = if action == "retry" { SupervisorAction::Retry } else { SupervisorAction::Reassign };
            let agent = if action == "reassign" {
                let wanted = a["agent_id"].as_str().unwrap_or("");
                let found = member(&run.supervision.as_ref().unwrap().team, wanted).cloned();
                match found {
                    Some(agent) => {
                        decision.agent_id = Some(agent.id.clone());
                        Some(agent)
                    }
                    None => {
                        decision.action = SupervisorAction::Continue;
                        record_rejected(run, decision, format!("unknown agent '{wanted}'"), now);
                        return;
                    }
                }
            } else {
                None
            };
            let instructions = text(a, "instructions", 4000);
            restart(run, task_id.as_deref().unwrap_or(""), agent, instructions)
        }
        "add_task" | "add" => {
            decision.action = SupervisorAction::AddTask;
            let t = if a["task"].is_object() { &a["task"] } else { a };
            add_task(run, t).map(|id| decision.task_id = Some(id))
        }
        "finish" | "done" | "complete" => {
            decision.action = SupervisorAction::Finish;
            let mut answer = text(a, "answer", 16000);
            if answer.is_empty() {
                answer = run
                    .tasks
                    .iter()
                    .filter(|t| t.status == TaskStatus::Completed)
                    .map(|t| format!("## {}\n{}", t.definition.name, t.output))
                    .collect::<Vec<_>>()
                    .join("\n\n");
            }
            conclude(run, SupervisionOutcome::Finished, answer, now);
            Ok(())
        }
        "ask_user" | "ask" => {
            decision.action = SupervisorAction::AskUser;
            let question = text(a, "answer", 2000);
            let question = if question.is_empty() { decision.reason.clone() } else { question };
            run.supervision.as_mut().unwrap().question = Some(question);
            Ok(())
        }
        "abort" | "stop" => {
            decision.action = SupervisorAction::Abort;
            conclude(run, SupervisionOutcome::Aborted, String::new(), now);
            Ok(())
        }
        other => Err(format!("unknown action '{other}'")),
    };
    match outcome {
        Ok(()) => {
            run.supervision.as_mut().unwrap().stuck = 0;
            record(run, decision, now)
        }
        Err(e) => {
            decision.action = SupervisorAction::Continue;
            record_rejected(run, decision, e, now)
        }
    }
}

/// Decisions in a row that could not be carried out before the user is asked.
const STUCK_LIMIT: u32 = 2;

/// A refused decision. Waiting for a running task is harmless; anything else
/// (limit reached, same result again, unknown agent) makes the supervisor
/// decide again with the reason. If it stays stuck, the user is asked.
fn record_rejected(run: &mut Run, mut d: SupervisorDecision, why: String, now: u64) {
    let harmless = why.contains("still running");
    d.reason = format!(
        "Rejected ({why}); {}. Supervisor said: {}",
        if harmless { "continuing instead" } else { "the supervisor must choose another way" },
        d.reason
    );
    record(run, d, now);
    if harmless {
        return;
    }
    let s = run.supervision.as_mut().unwrap();
    s.stuck += 1;
    if s.stuck < STUCK_LIMIT {
        s.notice = Some(why);
        return;
    }
    s.stuck = 0;
    s.notice = None;
    let question = format!(
        "{} is stuck: its decisions keep failing (last: {why}). How should it continue? For example: give the task to another agent, change the task, accept the current results, or stop.",
        s.supervisor.name
    );
    s.question = Some(question.clone());
    record(
        run,
        SupervisorDecision {
            at_ms: now,
            reports: vec![],
            action: SupervisorAction::AskUser,
            task_id: None,
            agent_id: None,
            reason: format!("Stuck after {STUCK_LIMIT} decisions that could not be carried out; asking you. {question}"),
            rule_based: true,
        },
        now,
    );
}

/// Puts a finished task back in the queue (retry or reassign), plus any tasks
/// that failed only because this one failed.
fn restart(run: &mut Run, task_id: &str, agent: Option<Agent>, instructions: String) -> Result<(), String> {
    let i = run
        .tasks
        .iter()
        .position(|t| t.definition.id == task_id)
        .ok_or_else(|| format!("unknown task '{task_id}'"))?;
    if !run.tasks[i].status.terminal() {
        return Err(format!("task '{task_id}' is still running"));
    }
    let limit = restart_limit(&run.tasks[i]);
    let s = run.supervision.as_ref().unwrap();
    let rounds = s.rounds.get(task_id).copied().unwrap_or(0);
    if rounds >= limit {
        return Err(format!("task '{task_id}' already used its {limit} restart(s)"));
    }
    let t = &run.tasks[i];
    let same_again = s.previous_outputs.get(task_id).is_some_and(|p| same_text(p, result_of(t)));
    if same_again && agent.as_ref().is_none_or(|a| a.id == t.agent.id) {
        return Err(format!(
            "task '{task_id}' gave the same result on its last attempt; retrying {} again will not help",
            t.agent.name
        ));
    }
    let output = result_of(t).to_owned();
    let s = run.supervision.as_mut().unwrap();
    s.rounds.insert(task_id.to_owned(), rounds + 1);
    if !output.trim().is_empty() {
        s.previous_outputs.insert(task_id.to_owned(), output);
    }
    let clock = run.clock;
    let t = &mut run.tasks[i];
    if let Some(agent) = agent {
        t.definition.agent_id = agent.id.clone();
        t.agent = agent;
    }
    if !instructions.is_empty() {
        t.definition.instructions = instructions;
    }
    reset(t, clock);
    // Dependants that failed only because of this task wait for it again.
    let mut changed = true;
    while changed {
        changed = false;
        let live: Vec<String> = run
            .tasks
            .iter()
            .filter(|t| !t.status.terminal())
            .map(|t| t.definition.id.clone())
            .collect();
        for t in &mut run.tasks {
            if t.status == TaskStatus::Failed
                && t.wait_reason.starts_with("A required dependency failed")
                && t.definition.dependencies.iter().any(|d| live.contains(d))
            {
                reset(t, clock);
                changed = true;
            }
        }
    }
    Ok(())
}
fn reset(t: &mut TaskRun, clock: u64) {
    t.status = TaskStatus::Ready;
    t.completed_steps = 0;
    t.retries = 0;
    t.ready_since = clock;
    t.approval = None;
    t.wait = None;
    t.wait_reason.clear();
}

fn add_task(run: &mut Run, t: &Value) -> Result<String, String> {
    if run.tasks.len() >= MAX_RUN_TASKS {
        return Err(format!("the run already has {MAX_RUN_TASKS} tasks"));
    }
    let raw_id = t["id"].as_str().or(t["task_id"].as_str()).unwrap_or("");
    let mut id = slug(raw_id, run.tasks.len() + 1);
    while run.tasks.iter().any(|x| x.definition.id == id) {
        id = format!("{id}-{}", run.tasks.len() + 1);
    }
    let s = run.supervision.as_ref().unwrap();
    let wanted = t["agent_id"].as_str().unwrap_or("");
    let agent = member(&s.team, wanted)
        .cloned()
        .ok_or_else(|| format!("unknown agent '{wanted}' for the new task"))?;
    let mut deps = ids(&t["depends_on"]);
    deps.extend(ids(&t["dependencies"]));
    if let Some(d) = deps.iter().find(|d| !run.tasks.iter().any(|x| &x.definition.id == *d)) {
        return Err(format!("the new task depends on unknown task '{d}'"));
    }
    let name = text(t, "name", 200);
    let planned = PlannedTask {
        id: id.clone(),
        name: if name.is_empty() { "Additional task".into() } else { name },
        agent_id: agent.id.clone(),
        instructions: text(t, "instructions", 4000),
        dependencies: deps,
        ..Default::default()
    };
    let clock = run.clock;
    run.tasks.push(TaskRun {
        definition: definition(&planned),
        agent,
        assignment_decision: None,
        status: TaskStatus::Ready,
        completed_steps: 0,
        attempts: 0,
        model_attempts: 0,
        retries: 0,
        ready_since: clock,
        last_served: 0,
        tokens: 0,
        reserved_tokens: 0,
        uncertain_tokens: 0,
        attempt_id: None,
        approval: None,
        output: String::new(),
        wait_reason: String::new(),
        wait: None,
        document: None,
        remote: None,
        tool_loop: None,
    });
    Ok(id)
}

/// Finish or abort: queued work is cancelled; calls in flight finish but are not reviewed.
fn conclude(run: &mut Run, outcome: SupervisionOutcome, answer: String, now: u64) {
    for t in &mut run.tasks {
        if !t.status.terminal() && t.attempt_id.is_none() && !remote::pending(t) {
            t.status = TaskStatus::Cancelled;
            t.wait = None;
            t.wait_reason = "Not needed: the supervisor ended the run.".into();
        }
    }
    let s = run.supervision.as_mut().unwrap();
    s.outcome = Some(outcome);
    s.final_answer = answer.clone();
    // Results already finished are now settled; nothing more to review.
    let keys: Vec<String> = run.tasks.iter().map(|t| key(run, t)).collect();
    let s = run.supervision.as_mut().unwrap();
    for k in keys {
        if !s.reviewed.contains(&k) {
            s.reviewed.push(k);
        }
    }
    if outcome == SupervisionOutcome::Finished && !answer.is_empty() {
        let id = format!("{}:final-answer", run.id);
        if !run.artifacts.iter().any(|a| a.id == id) {
            run.artifacts.push(Artifact {
                id,
                task_id: SUPERVISOR_TASK.into(),
                name: "final-answer.txt".into(),
                text: answer,
            });
        }
    }
    let _ = now;
}

/// Fixed rules used in Demo mode, and when the supervisor fails or replies badly:
/// retry a failed task once; finish when everything is done; otherwise continue.
fn rule_decision(run: &mut Run, reports: Vec<String>, why: &str, now: u64) {
    let failed: Vec<String> = run
        .tasks
        .iter()
        .filter(|t| {
            t.status == TaskStatus::Failed
                && !t.wait_reason.starts_with("A required dependency failed")
                && run.supervision.as_ref().unwrap().rounds.get(&t.definition.id).copied().unwrap_or(0) == 0
        })
        .map(|t| t.definition.id.clone())
        .collect();
    let mut made = false;
    for id in failed {
        if restart(run, &id, None, String::new()).is_ok() {
            record(
                run,
                SupervisorDecision {
                    at_ms: now,
                    reports: reports.clone(),
                    action: SupervisorAction::Retry,
                    task_id: Some(id),
                    agent_id: None,
                    reason: format!("{why} Rule: retry a failed task once."),
                    rule_based: true,
                },
                now,
            );
            made = true;
        }
    }
    if made {
        return;
    }
    if run.tasks.iter().all(|t| t.status.terminal()) {
        let all_done = run.tasks.iter().all(|t| t.status == TaskStatus::Completed);
        let answer = run
            .tasks
            .iter()
            .filter(|t| t.status == TaskStatus::Completed)
            .map(|t| format!("## {}\n{}", t.definition.name, t.output))
            .collect::<Vec<_>>()
            .join("\n\n");
        let action = if all_done { SupervisorAction::Finish } else { SupervisorAction::Abort };
        conclude(
            run,
            if all_done { SupervisionOutcome::Finished } else { SupervisionOutcome::Aborted },
            answer,
            now,
        );
        record(
            run,
            SupervisorDecision {
                at_ms: now,
                reports,
                action,
                task_id: None,
                agent_id: None,
                reason: format!(
                    "{why} Rule: {}",
                    if all_done { "all tasks completed, so finish." } else { "a task failed after its retry, so stop." }
                ),
                rule_based: true,
            },
            now,
        );
        return;
    }
    record(
        run,
        SupervisorDecision {
            at_ms: now,
            reports,
            action: SupervisorAction::Continue,
            task_id: None,
            agent_id: None,
            reason: format!("{why} Rule: work is still in progress, so continue."),
            rule_based: true,
        },
        now,
    );
}

/// After an app restart an in-flight supervisor call is gone: report again later.
pub fn interrupted(run: &mut Run) {
    let reserve = run.settings.step_tokens;
    if let Some(s) = run.supervision.as_mut() {
        if s.attempt_id.take().is_some() {
            s.uncertain_tokens += reserve;
            s.in_review.clear();
        }
    }
}

/// The user's answer to the supervisor's question; triggers a new review.
pub fn answer(run: &mut Run, text: &str, now: u64) -> Result<(), String> {
    let text = text.trim();
    if text.is_empty() || text.len() > 4000 {
        return Err("Write an answer of 1–4000 bytes.".into());
    }
    if !matches!(run.status, RunStatus::Running | RunStatus::Paused) {
        return Err("This run is not waiting for an answer.".into());
    }
    let s = run.supervision.as_mut().ok_or("This run has no supervisor.")?;
    let question = s.question.take().ok_or("The supervisor has no open question.")?;
    s.stuck = 0;
    s.answer = Some(text.to_owned());
    event(run, now, "user_answered", None, format!("Q: {question} A: {text}"));
    Ok(())
}
