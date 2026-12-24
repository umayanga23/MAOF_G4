use super::supervisor::*;
use super::*;

fn workspace(mode: Mode) -> Workspace {
    let mut w = seed();
    w.settings.mode = mode;
    w.settings.max_retries = 0;
    w.agents[0].supervisor = true;
    w
}
fn ok(text: &str) -> StepResult {
    StepResult { text: text.into(), tokens: Some(10), error: None }
}
fn err(text: &str) -> StepResult {
    StepResult { text: String::new(), tokens: Some(0), error: Some(text.into()) }
}
fn plan_two(w: &Workspace) -> Plan {
    let a = &w.agents;
    Plan {
        supervisor_id: a[0].id.clone(),
        summary: "Research then write.".into(),
        tasks: vec![
            PlannedTask { id: "research".into(), name: "Research".into(), agent_id: a[1].id.clone(), instructions: "Find facts".into(), dependencies: vec![], ..Default::default() },
            PlannedTask { id: "write".into(), name: "Write".into(), agent_id: a[2].id.clone(), instructions: "Write it up".into(), dependencies: vec!["research".into()], ..Default::default() },
        ],
        rule_based: false,
        missing_tools: vec![],
    }
}

#[test]
fn parses_and_repairs_a_model_plan() {
    let w = workspace(Mode::Ollama);
    let reply = format!(
        "Sure! Here is the plan:\n```json\n{{\"summary\":\"Split it\",\"tasks\":[{{\"id\":\"Step One\",\"name\":\"Gather\",\"agent_id\":\"{}\",\"instructions\":\"collect\",\"depends_on\":[]}},{{\"id\":\"2\",\"name\":\"Report\",\"agent_id\":\"nobody\",\"instructions\":\"write\",\"depends_on\":[\"Step One\",\"2\",\"ghost\"],}}]}}\n```",
        w.agents[1].id
    );
    let plan = parse_plan(&reply, &w.agents[0], &w.agents, &[]).unwrap();
    assert_eq!(plan.tasks.len(), 2);
    assert_eq!(plan.tasks[0].id, "step-one");
    assert_eq!(plan.tasks[1].agent_id, w.agents[0].id, "unknown agent goes to the supervisor");
    assert_eq!(plan.tasks[1].dependencies, vec!["step-one".to_string()], "names mapped, self/unknown dropped");
    assert!(parse_plan("I cannot help", &w.agents[0], &w.agents, &[]).unwrap_err().contains("not a JSON plan"));
}

#[test]
fn single_agent_still_gets_a_plan() {
    let mut w = workspace(Mode::Demo);
    w.agents.truncate(1);
    let plan = rule_plan(&w.agents[0], &w.agents, "Summarise this");
    assert_eq!(plan.tasks.len(), 1);
    assert_eq!(plan.tasks[0].agent_id, w.agents[0].id);
    validate_plan(&plan, &w.agents).unwrap();
}

#[test]
fn only_planner_agents_may_plan() {
    let mut w = workspace(Mode::Ollama);
    let plan = plan_two(&w);
    w.agents[0].supervisor = false;
    assert!(launch_plan(&mut w, &plan, "goal", 0).unwrap_err().contains("not marked"));
}

#[test]
fn supervisor_reviews_each_result_and_decides() {
    let mut w = workspace(Mode::Ollama);
    let plan = plan_two(&w);
    launch_plan(&mut w, &plan, "Write a brief", 0).unwrap();
    let run = &mut w.runs[0];

    // research runs first; its prompt carries the planner's instructions.
    let jobs = dispatch(run, None, 1);
    assert_eq!(jobs.len(), 1);
    assert!(jobs[0].prompt.contains("Find facts"));
    assert!(complete(run, &jobs[0], ok("Facts: A, B"), 2));

    // Next dispatch is the supervisor's review, not the write task.
    let review = dispatch(run, None, 3);
    assert_eq!(review.len(), 1);
    assert_eq!(review[0].task_id, SUPERVISOR_TASK);
    assert!(review[0].prompt.contains("COMPLETED") && review[0].prompt.contains("Facts: A, B"));
    assert!(dispatch(run, None, 4).is_empty(), "no worker starts while the supervisor decides");
    assert!(complete(run, &review[0], ok(r#"{"actions":[{"action":"continue","reason":"good research"}]}"#), 5));

    // write fails; the error is reported to the supervisor, who reassigns it.
    let jobs = dispatch(run, None, 6);
    assert_eq!(jobs[0].task_id, "write");
    complete(run, &jobs[0], err("model timed out"), 7);
    let review = dispatch(run, None, 8);
    assert!(review[0].prompt.contains("FAILED. Error: model timed out"));
    let other = run.supervision.as_ref().unwrap().team[0].id.clone();
    let reply = format!(r#"{{"actions":[{{"action":"reassign","task_id":"write","agent_id":"{other}","instructions":"Write briefly","reason":"writer is down"}}]}}"#);
    complete(run, &review[0], ok(&reply), 9);
    let t = run.tasks.iter().find(|t| t.definition.id == "write").unwrap();
    assert_eq!((t.status, t.agent.id.as_str()), (TaskStatus::Ready, other.as_str()));

    let jobs = dispatch(run, None, 10);
    assert!(jobs[0].prompt.contains("Write briefly"));
    complete(run, &jobs[0], ok("The brief."), 11);
    let review = dispatch(run, None, 12);
    complete(run, &review[0], ok(r#"{"actions":[{"action":"finish","answer":"Final brief for the user","reason":"done"}]}"#), 13);

    assert_eq!(run.status, RunStatus::Completed);
    assert!(run.artifacts.iter().any(|a| a.name == "final-answer.txt" && a.text == "Final brief for the user"));
    let s = run.supervision.as_ref().unwrap();
    assert_eq!(s.tokens, 30);
    assert!(s.decisions.iter().any(|d| d.action == SupervisorAction::Reassign));
}

#[test]
fn bad_replies_and_failed_calls_fall_back_to_rules() {
    let mut w = workspace(Mode::Ollama);
    let mut plan = plan_two(&w);
    plan.tasks.truncate(1);
    launch_plan(&mut w, &plan, "goal", 0).unwrap();
    let run = &mut w.runs[0];
    let jobs = dispatch(run, None, 1);
    complete(run, &jobs[0], err("boom"), 2);
    // Garbage reply: rule retries the failed task once.
    let review = dispatch(run, None, 3);
    complete(run, &review[0], ok("I think we should try again!"), 4);
    assert_eq!(run.tasks[0].status, TaskStatus::Ready);
    assert!(run.supervision.as_ref().unwrap().decisions.last().unwrap().rule_based);
    // Fails again, and the supervisor call itself fails: rule stops the run.
    let jobs = dispatch(run, None, 5);
    complete(run, &jobs[0], err("boom again"), 6);
    let review = dispatch(run, None, 7);
    assert!(worker_failed(run, &review[0], true, "supervisor timed out", 8));
    assert_eq!(run.status, RunStatus::Failed);
    assert!(run.supervision.as_ref().unwrap().uncertain_tokens > 0);
}

#[test]
fn supervisor_can_add_tasks_and_limits_are_enforced() {
    let mut w = workspace(Mode::Ollama);
    let mut plan = plan_two(&w);
    plan.tasks.truncate(1);
    launch_plan(&mut w, &plan, "goal", 0).unwrap();
    let run = &mut w.runs[0];
    let jobs = dispatch(run, None, 1);
    complete(run, &jobs[0], ok("draft"), 2);
    let review = dispatch(run, None, 3);
    let agent = run.tasks[0].agent.id.clone();
    let reply = format!(r#"{{"actions":[{{"action":"add_task","task":{{"id":"check","name":"Check","agent_id":"{agent}","instructions":"verify","depends_on":["research"]}},"reason":"verify"}},{{"action":"retry","task_id":"missing","reason":"x"}}]}}"#);
    complete(run, &review[0], ok(&reply), 4);
    assert!(run.tasks.iter().any(|t| t.definition.id == "check" && t.status == TaskStatus::Ready));
    let last = run.supervision.as_ref().unwrap().decisions.last().unwrap();
    assert!(last.reason.starts_with("Rejected"), "unknown task is rejected, not applied");
    // A refused decision is sent back: the supervisor decides again first.
    let again = dispatch(run, None, 4);
    assert_eq!(again[0].task_id, SUPERVISOR_TASK);
    assert!(again[0].prompt.contains("unknown task 'missing'"));
    complete(run, &again[0], ok(r#"{"action":"continue","reason":"fine"}"#), 4);
    // When everything is reviewed and done without "finish", the run still ends.
    let jobs = dispatch(run, None, 5);
    complete(run, &jobs[0], ok("verified"), 6);
    let review = dispatch(run, None, 7);
    complete(run, &review[0], ok(r#"{"action":"continue","reason":"ok"}"#), 8);
    dispatch(run, None, 9);
    assert_eq!(run.status, RunStatus::Completed);
}

#[test]
fn demo_mode_runs_the_plan_with_rules_and_no_model() {
    let mut w = workspace(Mode::Demo);
    let plan = rule_plan(&w.agents[0], &w.agents, "goal");
    launch_plan(&mut w, &plan, "goal", 0).unwrap();
    let run = &mut w.runs[0];
    for now in 1..50 {
        let jobs = dispatch(run, None, now);
        assert!(jobs.iter().all(|j| j.task_id != SUPERVISOR_TASK), "demo rules never call a model");
        for j in jobs {
            complete(run, &j, ok("demo output"), now);
        }
        if run.status.terminal() {
            break;
        }
    }
    assert_eq!(run.status, RunStatus::Completed);
    assert!(run.supervision.as_ref().unwrap().decisions.iter().all(|d| d.rule_based));
}

#[test]
fn restart_drops_an_in_flight_review_without_losing_reports() {
    let mut w = workspace(Mode::Ollama);
    let plan = plan_two(&w);
    launch_plan(&mut w, &plan, "goal", 0).unwrap();
    let jobs = dispatch(&mut w.runs[0], None, 1);
    complete(&mut w.runs[0], &jobs[0], ok("facts"), 2);
    let review = dispatch(&mut w.runs[0], None, 3);
    assert_eq!(review[0].task_id, SUPERVISOR_TASK);
    interrupt_on_restart(&mut w, 4);
    control(&mut w.runs[0], "recover", 5).unwrap();
    control(&mut w.runs[0], "resume", 6).unwrap();
    let again = dispatch(&mut w.runs[0], None, 7);
    assert_eq!(again[0].task_id, SUPERVISOR_TASK, "the report is sent again after restart");
    assert!(!complete(&mut w.runs[0], &review[0], ok("{}"), 8), "the old call is stale");
}


fn one_task(w: &Workspace, retry_limit: Option<u32>) -> Plan {
    Plan {
        supervisor_id: w.agents[0].id.clone(),
        summary: "One step.".into(),
        tasks: vec![PlannedTask { id: "t1".into(), name: "Do it".into(), agent_id: w.agents[1].id.clone(), instructions: "x".into(), retry_limit, ..Default::default() }],
        rule_based: false,
        missing_tools: vec![],
    }
}
fn review(run: &mut Run, at: u64, reply: &str) -> Job {
    let job = dispatch(run, None, at).into_iter().next().expect("a review");
    assert_eq!(job.task_id, SUPERVISOR_TASK);
    complete(run, &job, ok(reply), at + 1);
    job
}
const RETRY: &str = r#"{"actions":[{"action":"retry","task_id":"t1","reason":"try again"}]}"#;

#[test]
fn a_pc_step_needs_an_agent_with_desktop_tools() {
    let mut w = workspace(Mode::Ollama);
    let mut plan = one_task(&w, None);
    plan.tasks[0].uses_pc = true;
    let e = launch_plan(&mut w, &plan, "open an app", 0).unwrap_err();
    assert!(e.contains("must act on this PC") && e.contains("cannot use desktop tools"), "{e}");
    w.agents[1].tools = vec!["desktop".into()];
    launch_plan(&mut w, &plan, "open an app", 0).unwrap();
    assert!(plan_schema(&w.agents, &[]).contains(r#"["none","pc"]"#));
}

#[test]
fn per_task_and_per_agent_retry_limits() {
    let mut w = workspace(Mode::Ollama);
    w.agents[1].retry_limit = Some(0);
    let plan = one_task(&w, None);
    launch_plan(&mut w, &plan, "goal", 0).unwrap();
    let run = &mut w.runs[0];
    let jobs = dispatch(run, None, 1);
    complete(run, &jobs[0], ok("first"), 2);
    let job = review(run, 3, RETRY);
    assert!(job.prompt.contains("restarts used 0 of 0"), "{}", job.prompt);
    assert!(run.supervision.as_ref().unwrap().decisions.last().unwrap().reason.contains("already used its 0 restart"));

    // The task's own limit wins over the agent's.
    let mut w = workspace(Mode::Ollama);
    w.agents[1].retry_limit = Some(0);
    let plan = one_task(&w, Some(3));
    launch_plan(&mut w, &plan, "goal", 0).unwrap();
    let run = &mut w.runs[0];
    let jobs = dispatch(run, None, 1);
    complete(run, &jobs[0], ok("first"), 2);
    review(run, 3, RETRY);
    assert_eq!(run.supervision.as_ref().unwrap().rounds["t1"], 1);
    assert!(validate_agent(&Agent { retry_limit: Some(11), ..w.agents[1].clone() }).is_err());
}

#[test]
fn repeated_results_force_another_way_then_ask_the_user() {
    let mut w = workspace(Mode::Ollama);
    let plan = one_task(&w, Some(5));
    launch_plan(&mut w, &plan, "goal", 0).unwrap();
    let run = &mut w.runs[0];
    let jobs = dispatch(run, None, 1);
    complete(run, &jobs[0], ok("I can't assist with that."), 2);
    review(run, 3, RETRY);
    let jobs = dispatch(run, None, 5);
    complete(run, &jobs[0], ok("I  can't assist with that. "), 6);

    // The supervisor is told the result repeated; a plain retry is refused.
    let job = review(run, 7, RETRY);
    assert!(job.prompt.contains("same result as the previous attempt"), "{}", job.prompt);
    let s = run.supervision.as_ref().unwrap();
    assert!(s.notice.as_deref().unwrap().contains("same result"));
    assert!(s.decisions.last().unwrap().reason.contains("must choose another way"));

    // It must decide again, with the reason; refusing twice asks the user.
    let job = review(run, 9, RETRY);
    assert!(job.prompt.contains("could not be carried out") && job.prompt.contains("Do not repeat it"));
    let s = run.supervision.as_ref().unwrap();
    assert!(s.question.as_deref().unwrap().contains("is stuck"));
    assert!(dispatch(run, None, 11).is_empty(), "the run waits for the user");
    supervisor::answer(run, "Give it to the writer.", 12).unwrap();
    let writer = w.agents[2].id.clone();
    let run = &mut w.runs[0];
    review(run, 13, &format!(r#"{{"actions":[{{"action":"reassign","task_id":"t1","agent_id":"{writer}","reason":"user said so"}}]}}"#));
    assert_eq!(run.tasks[0].agent.id, writer, "reassigning to another agent is allowed after a repeat");
    assert_eq!(run.supervision.as_ref().unwrap().stuck, 0);
}

#[test]
fn the_same_error_twice_is_not_retried_again() {
    let mut w = workspace(Mode::Ollama);
    let plan = one_task(&w, None);
    launch_plan(&mut w, &plan, "goal", 0).unwrap();
    let run = &mut w.runs[0];
    let jobs = dispatch(run, None, 1);
    complete(run, &jobs[0], err("connection refused"), 2);
    review(run, 3, RETRY);
    let jobs = dispatch(run, None, 5);
    complete(run, &jobs[0], err("connection refused"), 6);
    let job = review(run, 7, RETRY);
    assert!(job.prompt.contains("same result as the previous attempt"), "{}", job.prompt);
    assert!(run.supervision.as_ref().unwrap().notice.as_deref().unwrap().contains("same result"));
}

fn mail_team() -> Workspace {
    let mut w = workspace(Mode::Ollama);
    w.agents[1].tools = vec!["desktop".into()];
    w.agents[2].tools = vec!["mcp:gmail".into()];
    w
}

#[test]
fn the_planner_sees_tools_and_steps_go_to_an_agent_that_has_them() {
    let w = mail_team();
    let notes = std::collections::BTreeMap::from([
        ("mcp:gmail".to_string(), "Gmail: read and send mail".to_string()),
        ("mcp:browser".to_string(), "Browser: open pages".to_string()),
    ]);
    let job = planning_job(&w.agents[0], &w.agents, &notes, "mail my notes", &w.settings);
    assert!(job.prompt.contains(r#"has tool "gmail" (Gmail: read and send mail)"#), "{}", job.prompt);
    assert!(job.prompt.contains("no member has yet") && job.prompt.contains("tool \"browser\" (Browser: open pages)"), "{}", job.prompt);
    assert_eq!(job.prompt.matches("can operate this PC").count(), 1, "{}", job.prompt);
    assert!(job.response_schema.as_ref().unwrap().contains(r#"["none","pc","gmail","browser"]"#));

    // The planner picked an agent without the tool; the step moves to the one that has it.
    let reply = format!(
        r#"{{"summary":"s","online_services":["WhatsApp","gmail tool","none","whatsapp"],"tasks":[
        {{"id":"w","name":"Write","agent_id":"{0}","tool":"none","instructions":"x","depends_on":[]}},
        {{"id":"m","name":"Mail it","agent_id":"{0}","tool":"gmail","instructions":"y","depends_on":["w"]}},
        {{"id":"p","name":"Open an app","agent_id":"{0}","tool":"pc","instructions":"z","depends_on":[]}}]}}"#,
        w.agents[1].id
    );
    let plan = parse_plan(&reply, &w.agents[0], &w.agents, &[]).unwrap();
    assert_eq!(plan.missing_tools, ["whatsapp"]);
    assert_eq!((plan.tasks[0].uses_pc, plan.tasks[0].tool.clone()), (false, None));
    assert_eq!((plan.tasks[1].agent_id.as_str(), plan.tasks[1].tool.as_deref()), (w.agents[2].id.as_str(), Some("mcp:gmail")));
    assert_eq!((plan.tasks[2].uses_pc, plan.tasks[2].tool.clone()), (true, None));
}

#[test]
fn a_step_never_runs_with_an_agent_that_lacks_its_tool() {
    let mut w = mail_team();
    let mut plan = one_task(&w, None);
    plan.tasks[0].uses_pc = true;
    plan.tasks[0].tool = Some("mcp:gmail".into());
    let e = launch_plan(&mut w, &plan, "send mail", 0).unwrap_err();
    assert!(e.contains("\"gmail\"") && e.contains("has not been given it"), "{e}");
    // A third-party tool is not permission to operate the PC.
    let mut plan = one_task(&w, None);
    plan.tasks[0].uses_pc = true;
    plan.tasks[0].agent_id = w.agents[2].id.clone();
    assert!(launch_plan(&mut w, &plan, "open an app", 0).unwrap_err().contains("must act on this PC"));
}

#[test]
fn a_tool_step_shows_only_its_tools_and_is_not_moved_to_an_agent_without_them() {
    let mut w = mail_team();
    w.agents[2].tools.push("desktop".into());
    let spec = |name: &str, group: &str| ToolSpec { name: name.into(), group: group.into(), description: "Does it.".into(), input_schema: r#"{"type":"object","properties":{}}"#.into(), risk: ToolRisk::Observe };
    let mut plan = one_task(&w, None);
    plan.tasks[0].uses_pc = true;
    plan.tasks[0].tool = Some("mcp:gmail".into());
    plan.tasks[0].agent_id = w.agents[2].id.clone();
    launch_plan(&mut w, &plan, "read mail", 0).unwrap();
    let run = &mut w.runs[0];
    run.tools = vec![spec("launch_app", "apps"), spec("gmail__search", "mcp:gmail"), spec("other__x", "mcp:other")];
    let names = |v: Vec<&ToolSpec>| v.iter().map(|t| t.name.clone()).collect::<Vec<_>>();
    assert_eq!(names(super::agent_tools::allowed(run, &run.tasks[0].agent)), ["launch_app", "gmail__search"]);
    assert_eq!(names(super::agent_tools::for_task(run, &run.tasks[0].definition, &run.tasks[0].agent)), ["gmail__search"]);
    let job = dispatch(run, None, 1).into_iter().next().unwrap();
    assert!(job.prompt.contains("gmail__search") && !job.prompt.contains("launch_app"), "{}", job.prompt);
    complete(run, &job, ok(r#"{"thought":"t","action":"fail","reason":"signed out"}"#), 2);
    let mut at = 3;
    while run.tasks[0].status != TaskStatus::Failed && at < 20 {
        for j in dispatch(run, None, at) {
            complete(run, &j, ok(r#"{"thought":"t","action":"fail","reason":"signed out"}"#), at + 1);
        }
        at += 2;
    }
    let other = run.supervision.as_ref().unwrap().team[1].id.clone();
    review(run, at, &format!(r#"{{"actions":[{{"action":"reassign","task_id":"t1","agent_id":"{other}","reason":"try"}}]}}"#));
    let last = run.supervision.as_ref().unwrap().decisions.last().unwrap().reason.clone();
    assert!(last.contains("does not have the tools this step needs"), "{last}");
}

#[test]
fn a_long_list_of_outside_tools_is_shortened_but_none_is_dropped() {
    let props: serde_json::Map<String, serde_json::Value> = ["target", "a", "b"].iter().map(|n| (n.to_string(), if *n == "target" { serde_json::json!({"type": "string", "description": "words ".repeat(30)}) } else { serde_json::json!({"anyOf": [{"type": "string"}, {"type": "null"}], "description": "words ".repeat(30)}) })).collect();
    let schema = serde_json::json!({"type": "object", "properties": props, "required": ["target"], "x-agent-required": ["target", "a", "b"]}).to_string();
    let make = |n: usize| (0..n).map(|i| ToolSpec { name: format!("web__do_{i}"), group: "mcp:web".into(), description: "Does something useful on the page. More.".into(), input_schema: schema.clone(), risk: ToolRisk::Act }).collect::<Vec<_>>();
    let few = make(3);
    assert!(super::agent_tools::tool_list(&few.iter().collect::<Vec<_>>()).contains("a or null: words"));
    let many = make(25);
    let list = super::agent_tools::tool_list(&many.iter().collect::<Vec<_>>());
    assert!(list.len() <= 3200, "{}", list.len());
    assert!((0..25).all(|i| list.contains(&format!("web__do_{i}(target"))), "{list}");
}

#[test]
fn a_step_can_be_planned_with_an_installed_tool_nobody_has_yet() {
    let mut w = mail_team();
    let reply = format!(
        r#"{{"summary":"s","online_services":["web search"],"tasks":[{{"id":"n","name":"Find news","agent_id":"{}","tool":"web-search","instructions":"x","depends_on":[]}}]}}"#,
        w.agents[1].id
    );
    let plan = parse_plan(&reply, &w.agents[0], &w.agents, &["mcp:web-search".into()]).unwrap();
    assert_eq!((plan.tasks[0].agent_id.as_str(), plan.tasks[0].tool.as_deref()), (w.agents[1].id.as_str(), Some("mcp:web-search")));
    assert!(plan.missing_tools.is_empty(), "{:?}", plan.missing_tools);
    // It does not run until the user gives the agent the tool.
    assert!(launch_plan(&mut w, &plan, "news", 0).unwrap_err().contains("has not been given it"));
    w.agents[1].tools.push("mcp:web-search".into());
    assert!(launch_plan(&mut w, &plan, "news", 0).is_ok());
}

#[test]
fn the_final_answer_names_what_was_looked_at() {
    let mut w = workspace(Mode::Ollama);
    w.agents[1].tools = vec!["mcp:web-search".into(), "mcp:other".into()];
    let mut plan = one_task(&w, None);
    plan.tasks[0].uses_pc = true;
    plan.tasks[0].tool = Some("mcp:web-search".into());
    plan.tasks[0].agent_id = w.agents[1].id.clone();
    launch_plan(&mut w, &plan, "news", 0).unwrap();
    let run = &mut w.runs[0];
    let spec = |name: &str| ToolSpec { name: name.into(), group: "mcp:web-search".into(), description: "Looks.".into(), input_schema: r#"{"type":"object","properties":{}}"#.into(), risk: ToolRisk::Observe };
    run.tools = vec![spec("web-search__search"), spec("web-search__read_page")];
    let mut at = 1;
    let mut step = |run: &mut Run, reply: &str| {
        let job = dispatch(run, None, at).into_iter().next().unwrap();
        complete(run, &job, ok(reply), at + 1);
        at += 2;
    };
    step(run, r#"{"thought":"t","action":"web-search__search","arguments":{}}"#);
    step(run, r#"{"success":true,"sources":["A: https://a.example/","B: https://b.example/"]}"#);
    assert_eq!(super::agent_tools::sources(run.tasks.iter()).len(), 0, "the step is not finished");
    step(run, r#"{"thought":"t","action":"web-search__read_page","arguments":{}}"#);
    step(run, r#"{"success":true,"opened":true,"sources":["A (2026-12-01): https://a.example/"]}"#);
    step(run, r#"{"thought":"t","action":"finish","result":"It rained."}"#);
    assert_eq!(run.tasks[0].output, "It rained.", "the next step gets only the result");
    review(run, 40, r#"{"actions":[{"action":"finish","answer":"It rained.","reason":"done"}]}"#);
    assert_eq!(run.supervision.as_ref().unwrap().final_answer, "It rained.\n\nSources looked at:\n- A (2026-12-01): https://a.example/");
}
