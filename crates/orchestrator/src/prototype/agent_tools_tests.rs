use super::supervisor::*;
use super::*;

fn spec(name: &str, risk: ToolRisk, required: &[&str]) -> ToolSpec {
    let props: serde_json::Map<String, serde_json::Value> =
        required.iter().map(|r| (r.to_string(), serde_json::json!({"type": "string"}))).collect();
    ToolSpec {
        name: name.into(),
        group: "windows".into(),
        description: format!("{name} tool. More detail."),
        input_schema: serde_json::json!({"type": "object", "properties": props, "required": required}).to_string(),
        risk,
    }
}
fn ok(text: &str) -> StepResult {
    StepResult { text: text.into(), tokens: Some(10), error: None }
}

/// A supervised one-task plan whose worker can use desktop tools.
fn setup() -> Workspace {
    let mut w = seed();
    w.settings.mode = Mode::Ollama;
    w.settings.max_retries = 0;
    w.agents[0].supervisor = true;
    w.agents[1].tools = vec!["desktop".into()];
    let plan = Plan {
        supervisor_id: w.agents[0].id.clone(),
        summary: "Use the PC.".into(),
        tasks: vec![PlannedTask { id: "act".into(), name: "Act on the PC".into(), agent_id: w.agents[1].id.clone(), instructions: "Tidy the windows".into(), dependencies: vec![], uses_pc: true, ..Default::default() }],
        rule_based: false,
        missing_tools: vec![],
    };
    launch_plan(&mut w, &plan, "Tidy my desktop", 0).unwrap();
    w.runs[0].tools = vec![
        spec("list_windows", ToolRisk::Observe, &[]),
        spec("close_window", ToolRisk::Destructive, &["window"]),
        spec("focus_window", ToolRisk::Act, &["window"]),
    ];
    w
}

#[test]
fn model_tool_model_loop_with_approval_and_supervisor_report() {
    let mut w = setup();
    let run = &mut w.runs[0];

    // 1. Model turn: constrained to the agent's tools, finish or fail.
    let jobs = dispatch(run, None, 1);
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].kind, JobKind::Model);
    let schema = jobs[0].response_schema.as_ref().expect("tool turns use a reply schema");
    assert!(schema.contains("list_windows") && schema.contains("\"finish\"") && schema.contains("\"fail\""));
    assert!(jobs[0].prompt.contains("close_window(window)") && jobs[0].prompt.contains("[needs user approval]"));
    assert!(complete(run, &jobs[0], ok(r#"{"thought":"look first","action":"list_windows","arguments":{}}"#), 2));

    // 2. Observe tools run without approval as a tool job (no model call).
    let calls_before = run.api_calls;
    let jobs = dispatch(run, None, 3);
    let JobKind::Tool(call) = &jobs[0].kind else { panic!("expected a tool job") };
    assert_eq!(call.tool, "list_windows");
    assert_eq!(run.api_calls, calls_before, "tool jobs are not model calls");
    complete(run, &jobs[0], ok(r#"{"success":true,"data":{"windows":[{"window":"0x10","title":"Notes"}]}}"#), 4);

    // 3. The result is shown to the agent; a destructive call waits for the user.
    let jobs = dispatch(run, None, 5);
    assert!(jobs[0].prompt.contains("list_windows({}) -> Succeeded") && jobs[0].prompt.contains("Notes"));
    complete(run, &jobs[0], ok(r#"{"thought":"close it","action":"close_window","arguments":{"window":"0x10"}}"#), 6);
    assert_eq!(run.tasks[0].status, TaskStatus::Approval);
    assert!(dispatch(run, None, 7).is_empty(), "nothing runs while the user decides");
    approve(run, "act", false, 8).unwrap();

    // 4. The rejection is reported back; the agent finishes.
    let jobs = dispatch(run, None, 9);
    assert!(jobs[0].prompt.contains("Rejected") && jobs[0].prompt.contains("user rejected"));
    complete(run, &jobs[0], ok(r#"{"thought":"done","action":"finish","result":"Listed windows; closing was rejected."}"#), 10);

    // 5. The supervisor's review carries the tool history.
    let review = dispatch(run, None, 11);
    assert_eq!(review[0].task_id, SUPERVISOR_TASK);
    assert!(review[0].prompt.contains("Tool calls: 2 (1 not successful)"), "{}", review[0].prompt);
    complete(run, &review[0], ok(r#"{"actions":[{"action":"finish","answer":"Done.","reason":"ok"}]}"#), 12);
    assert_eq!(run.status, RunStatus::Completed);
    assert_eq!(run.tasks[0].output, "Listed windows; closing was rejected.");
}

#[test]
fn bad_replies_tool_errors_and_giving_up_reach_the_supervisor() {
    let mut w = setup();
    let run = &mut w.runs[0];
    for n in 0..3 {
        let jobs = dispatch(run, None, 1 + n);
        complete(run, &jobs[0], ok("I will now open the app!"), 1 + n);
    }
    assert_eq!(run.tasks[0].status, TaskStatus::Failed);
    let review = dispatch(run, None, 10);
    assert!(review[0].prompt.contains("FAILED") && review[0].prompt.contains("unusable replies"));

    // Tool errors: the agent sees them; it can give up with a reason.
    let mut w = setup();
    let run = &mut w.runs[0];
    let jobs = dispatch(run, None, 1);
    complete(run, &jobs[0], ok(r#"{"thought":"","action":"focus_window","arguments":{"window":"x"}}"#), 2);
    let jobs = dispatch(run, None, 3);
    complete(run, &jobs[0], ok(r#"{"success":false,"error":{"code":"WindowNotFound","message":"No open window matches 'x'."}}"#), 4);
    let jobs = dispatch(run, None, 5);
    assert!(jobs[0].prompt.contains("Failed") && jobs[0].prompt.contains("WindowNotFound"));
    complete(run, &jobs[0], ok(r#"{"thought":"","action":"fail","reason":"The window does not exist."}"#), 6);
    assert!(run.tasks[0].wait_reason.contains("The agent gave up: The window does not exist."));
}

#[test]
fn confirm_every_action_and_demo_mode() {
    let mut w = setup();
    w.runs[0].settings.confirm_desktop_actions = true;
    let run = &mut w.runs[0];
    let jobs = dispatch(run, None, 1);
    complete(run, &jobs[0], ok(r#"{"thought":"","action":"focus_window","arguments":{"window":"0x1"}}"#), 2);
    assert_eq!(run.tasks[0].status, TaskStatus::Approval, "Act tools also need approval when asked");
    approve(run, "act", true, 3).unwrap();
    assert!(matches!(dispatch(run, None, 4)[0].kind, JobKind::Tool(_)));

    let mut w = setup();
    w.runs[0].settings.mode = Mode::Demo;
    let jobs = dispatch(&mut w.runs[0], None, 1);
    assert!(jobs[0].response_schema.is_none(), "Demo mode never runs tools");
}

#[test]
fn supervisor_can_ask_the_user_and_decide_again() {
    let mut w = setup();
    let run = &mut w.runs[0];
    let jobs = dispatch(run, None, 1);
    complete(run, &jobs[0], ok(r#"{"thought":"","action":"finish","result":"Found 3 windows with unsaved work."}"#), 2);
    let review = dispatch(run, None, 3);
    complete(run, &review[0], ok(r#"{"actions":[{"action":"ask_user","answer":"Close windows with unsaved work?","reason":"could lose data"}]}"#), 4);
    assert_eq!(run.supervision.as_ref().unwrap().question.as_deref(), Some("Close windows with unsaved work?"));
    assert!(dispatch(run, None, 5).is_empty());
    assert_ne!(run.status, RunStatus::Completed, "the run waits for the user's answer");
    supervisor::answer(run, "No, keep them open.", 6).unwrap();
    let review = dispatch(run, None, 7);
    assert_eq!(review[0].task_id, SUPERVISOR_TASK);
    assert!(review[0].prompt.contains("The user answered your question: No, keep them open."));
    complete(run, &review[0], ok(r#"{"actions":[{"action":"finish","answer":"Left them open.","reason":"user said no"}]}"#), 8);
    assert_eq!(run.status, RunStatus::Completed);
}

#[test]
fn a_pending_approval_survives_a_restart() {
    let mut w = setup();
    let jobs = dispatch(&mut w.runs[0], None, 1);
    complete(&mut w.runs[0], &jobs[0], ok(r#"{"thought":"","action":"close_window","arguments":{"window":"0x2"}}"#), 2);
    interrupt_on_restart(&mut w, 3);
    control(&mut w.runs[0], "recover", 4).unwrap();
    control(&mut w.runs[0], "resume", 5).unwrap();
    assert!(dispatch(&mut w.runs[0], None, 6).is_empty());
    assert_eq!(w.runs[0].tasks[0].status, TaskStatus::Approval);
    approve(&mut w.runs[0], "act", true, 7).unwrap();
    assert!(matches!(dispatch(&mut w.runs[0], None, 8)[0].kind, JobKind::Tool(_)));
}

#[test]
fn only_vision_agents_get_vision_tools_and_see_their_screenshot() {
    let mut w = setup();
    w.runs[0].tools.push(ToolSpec { group: "vision".into(), ..spec("look_at_screen", ToolRisk::Observe, &[]) });
    let run = &mut w.runs[0];
    let jobs = dispatch(run, None, 1);
    assert!(!jobs[0].response_schema.as_ref().unwrap().contains("look_at_screen"), "text-only models cannot use it");
    worker_failed(run, &jobs[0], false, "x", 2);

    let mut w = setup();
    w.runs[0].tools.push(ToolSpec { group: "vision".into(), ..spec("look_at_screen", ToolRisk::Observe, &[]) });
    w.runs[0].tasks[0].agent.vision = true;
    let run = &mut w.runs[0];
    let jobs = dispatch(run, None, 1);
    assert!(jobs[0].response_schema.as_ref().unwrap().contains("look_at_screen"));
    assert!(jobs[0].agent.instructions.contains("You can see images"));
    assert!(jobs[0].images.is_empty());
    complete(run, &jobs[0], ok(r#"{"thought":"look","action":"look_at_screen","arguments":{}}"#), 2);
    let jobs = dispatch(run, None, 3);
    complete(run, &jobs[0], ok(r#"{"success":true,"data":{"view_id":"view-1","image":"C:/shots/view.png"}}"#), 4);
    let jobs = dispatch(run, None, 5);
    assert_eq!(jobs[0].images, vec!["C:/shots/view.png".to_string()], "the screenshot goes with the next turn");
}

#[test]
fn an_action_that_already_worked_is_not_repeated_and_the_agent_is_told_to_finish() {
    let mut w = setup();
    let run = &mut w.runs[0];
    let focus = r#"{"thought":"","action":"focus_window","arguments":{"window":"0x10"}}"#;
    let jobs = dispatch(run, None, 1);
    complete(run, &jobs[0], ok(focus), 2);
    let jobs = dispatch(run, None, 3);
    assert!(matches!(jobs[0].kind, JobKind::Tool(_)));
    complete(run, &jobs[0], ok(r#"{"success":true,"verified":true}"#), 4);
    // The next turn is nudged to finish.
    let jobs = dispatch(run, None, 5);
    assert!(jobs[0].prompt.contains("Your last action succeeded"), "{}", jobs[0].prompt);
    // The same action again is not run; the agent sees why.
    complete(run, &jobs[0], ok(focus), 6);
    let jobs = dispatch(run, None, 7);
    assert_eq!(jobs[0].kind, JobKind::Model, "the repeat must not reach the PC");
    assert!(jobs[0].prompt.contains("Not run: this repeats action 1"), "{}", jobs[0].prompt);
    // A different next step is still allowed.
    complete(run, &jobs[0], ok(r#"{"thought":"","action":"finish","result":"Focused."}"#), 8);
    assert_eq!(run.tasks[0].output, "Focused.");
}

#[test]
fn reassigned_work_is_charged_to_the_agent_that_did_it() {
    let mut w = setup();
    let run = &mut w.runs[0];
    let worker = run.tasks[0].agent.clone();
    let other = run.supervision.as_ref().unwrap().team.iter().find(|a| a.id != worker.id && !a.supervisor).cloned().unwrap();
    // Only an agent with the step's tools can take it over.
    run.supervision.as_mut().unwrap().team.iter_mut().find(|a| a.id == other.id).unwrap().tools = vec!["desktop".into()];
    let jobs = dispatch(run, None, 1);
    complete(run, &jobs[0], StepResult { text: r#"{"thought":"","action":"fail","reason":"cannot"}"#.into(), tokens: Some(worker.token_budget - 10), error: None }, 2);
    assert_eq!(agent_spend(run, &worker.id), worker.token_budget - 10);
    // A retry by the same agent cannot even start: refused with the reason.
    let review = dispatch(run, None, 3);
    complete(run, &review[0], ok(r#"{"actions":[{"action":"retry","task_id":"act","reason":"again"}]}"#), 4);
    let last = run.supervision.as_ref().unwrap().decisions.last().unwrap().reason.clone();
    assert!(last.contains("used up its token budget"), "{last}");
    // Reassigned: the new agent starts with its own budget.
    let review = dispatch(run, None, 5);
    let reassign = format!(r#"{{"actions":[{{"action":"reassign","task_id":"act","agent_id":"{}","reason":"other agent"}}]}}"#, other.id);
    complete(run, &review[0], ok(&reassign), 6);
    assert_eq!(run.tasks[0].agent.id, other.id);
    assert_eq!(agent_spend(run, &other.id), 0);
    assert!(run.tokens() >= worker.token_budget - 10, "the run still counts it");
}

#[test]
fn a_retry_starts_with_a_fresh_error_count_and_failed_pc_steps_do_not_go_to_weaker_models() {
    let mut w = setup();
    let run = &mut w.runs[0];
    let worker = run.tasks[0].agent.clone();
    let mut other = run.supervision.as_ref().unwrap().team.iter().find(|a| a.id != worker.id && !a.supervisor).cloned().unwrap();
    other.tools = vec!["desktop".into()];
    let s = run.supervision.as_mut().unwrap();
    s.team.iter_mut().filter(|a| a.id == other.id).for_each(|a| a.tools = other.tools.clone());
    s.model_sizes = [(worker.id.clone(), 4500), (other.id.clone(), 1500)].into();
    let mut now = 1;
    let mut turn = |run: &mut Run, reply: &str| {
        let jobs = dispatch(run, None, now);
        now += 1;
        complete(run, &jobs[0], ok(reply), now);
        now += 1;
    };
    let mut fail_once = |run: &mut Run, n: usize| {
        turn(run, &format!(r#"{{"thought":"","action":"focus_window","arguments":{{"window":"{n}"}}}}"#));
        turn(run, r#"{"success":false,"error":{"code":"WindowNotFound","message":"none"}}"#);
    };
    let mut n = 0;
    while run.tasks[0].status != TaskStatus::Failed {
        fail_once(run, n);
        n += 1;
    }
    // Handing it to the weaker model is refused, with the reason.
    let review = dispatch(run, None, 100);
    complete(run, &review[0], ok(&format!(r#"{{"actions":[{{"action":"reassign","task_id":"act","agent_id":"{}","reason":"try"}}]}}"#, other.id)), 101);
    assert_eq!(run.tasks[0].agent.id, worker.id);
    assert!(run.supervision.as_ref().unwrap().decisions.last().unwrap().reason.contains("weaker model"));
    // A retry survives its first error: earlier failures no longer count.
    let review = dispatch(run, None, 102);
    complete(run, &review[0], ok(r#"{"actions":[{"action":"retry","task_id":"act","instructions":"Look first","reason":"again"}]}"#), 103);
    fail_once(run, 99);
    assert_eq!(run.tasks[0].status, TaskStatus::Ready, "{}", run.tasks[0].wait_reason);
}

#[test]
fn looking_again_and_again_with_nothing_done_in_between_is_stopped() {
    let mut w = setup();
    let run = &mut w.runs[0];
    let look = r#"{"thought":"","action":"list_windows","arguments":{}}"#;
    let mut now = 1;
    let mut turn = |run: &mut Run, reply: &str| {
        let jobs = dispatch(run, None, now);
        now += 1;
        complete(run, &jobs[0], ok(reply), now);
        now += 1;
        jobs
    };
    // Two looks run; the third identical look is refused (a refusal does not reset it).
    for _ in 0..2 {
        turn(run, look);
        let jobs = turn(run, r#"{"success":true,"data":{"windows":[]}}"#);
        assert!(matches!(jobs[0].kind, JobKind::Tool(_)));
    }
    turn(run, look);
    assert!(run.tasks[0].tool_loop.as_ref().unwrap().calls.last().unwrap().result.starts_with("Not run: this repeats action 1"));
    // A second refusal stops the task and tells the supervisor why.
    turn(run, look);
    assert_eq!(run.tasks[0].status, TaskStatus::Failed);
    assert!(run.tasks[0].wait_reason.contains("kept repeating"), "{}", run.tasks[0].wait_reason);
}

#[test]
fn looking_again_after_acting_is_allowed() {
    let mut w = setup();
    let run = &mut w.runs[0];
    let mut now = 1;
    let mut turn = |run: &mut Run, reply: &str| {
        let jobs = dispatch(run, None, now);
        now += 1;
        complete(run, &jobs[0], ok(reply), now);
        now += 1;
        jobs
    };
    let look = r#"{"thought":"","action":"list_windows","arguments":{}}"#;
    for _ in 0..2 {
        turn(run, look);
        turn(run, r#"{"success":true,"data":{"windows":[]}}"#);
    }
    turn(run, r#"{"thought":"","action":"focus_window","arguments":{"window":"0x1"}}"#);
    turn(run, r#"{"success":true,"verified":true}"#);
    turn(run, look);
    let jobs = dispatch(run, None, 100);
    assert!(matches!(jobs[0].kind, JobKind::Tool(_)), "a look after an action runs");
}

#[test]
fn a_step_planned_as_text_only_gets_no_pc_tools() {
    let mut w = setup();
    let run = &mut w.runs[0];
    run.tasks[0].definition.text_only = true;
    let jobs = dispatch(run, None, 1);
    assert_eq!(jobs[0].kind, JobKind::Model);
    assert!(jobs[0].response_schema.is_none(), "a plain text step, no tool reply schema");
    assert!(!jobs[0].prompt.contains("Tools you can use"));
}
