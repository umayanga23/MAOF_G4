//! Remote agents end to end: a stand-in cloud model and a stand-in A2A agent
//! behave like current real services, and whole runs go through the real
//! scheduler, planner and storage.
use super::*;
use serde_json::{json, Value};
use std::sync::Mutex as StdMutex;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

struct Call {
    head: String,
    body: Value,
}
/// None = drop the connection without an answer.
type Reply = Option<(u16, Value)>;
struct Fake {
    base: String,
    calls: Arc<StdMutex<Vec<Call>>>,
    worker: tokio::task::JoinHandle<()>,
}
impl Drop for Fake {
    fn drop(&mut self) {
        self.worker.abort();
    }
}
impl Fake {
    /// `answer` gets the number of earlier calls, the request head and its JSON.
    async fn new(answer: impl Fn(usize, &str, &Value) -> Reply + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let calls = Arc::new(StdMutex::new(Vec::new()));
        let log = calls.clone();
        let answer = Arc::new(answer);
        let worker = tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let (log, answer) = (log.clone(), answer.clone());
                tokio::spawn(async move {
                    let mut data = Vec::new();
                    let mut chunk = [0u8; 8192];
                    let (head, body) = loop {
                        let n = stream.read(&mut chunk).await.unwrap_or(0);
                        if n == 0 {
                            return; // a reachability check
                        }
                        data.extend_from_slice(&chunk[..n]);
                        let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") else { continue };
                        let head = String::from_utf8_lossy(&data[..end]).to_lowercase();
                        let length = head.lines().find_map(|l| l.strip_prefix("content-length:")?.trim().parse().ok()).unwrap_or(0);
                        if data.len() >= end + 4 + length {
                            break (head, serde_json::from_slice(&data[end + 4..end + 4 + length]).unwrap_or(Value::Null));
                        }
                    };
                    let n = {
                        let mut log = log.lock().unwrap();
                        log.push(Call { head: head.clone(), body: body.clone() });
                        log.len() - 1
                    };
                    let Some((status, value)) = answer(n, &head, &body) else { return };
                    let body = value.to_string();
                    let _ = stream
                        .write_all(format!("HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nRetry-After: 1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes())
                        .await;
                });
            }
        });
        Self { base, calls, worker }
    }
    fn count(&self, method: &str) -> usize {
        self.calls.lock().unwrap().iter().filter(|c| c.body["method"] == method).count()
    }
}

/// An agent that only speaks A2A 1.0, as current SDKs do.
fn a2a_v1(finish_after: usize) -> impl Fn(usize, &str, &Value) -> Reply {
    let polls = StdMutex::new(0usize);
    move |_, head, r| {
        let id = &r["id"];
        let modern = head.contains("a2a-version: 1.0");
        let task = |state: &str| {
            json!({"id": "remote-7", "contextId": "c1", "status": {"state": state},
                "artifacts": if state == "TASK_STATE_COMPLETED" { json!([{"artifactId": "a", "parts": [{"text": "Findings from the remote agent", "mediaType": "text/plain"}]}]) } else { json!([]) }})
        };
        Some((200, match r["method"].as_str().unwrap_or("") {
            "SendMessage" if modern && r["params"]["message"]["role"] == "ROLE_USER" && r["params"]["message"]["parts"][0]["text"].is_string() => {
                json!({"jsonrpc": "2.0", "id": id, "result": {"task": task("TASK_STATE_SUBMITTED")}})
            }
            "GetTask" if modern => {
                let mut n = polls.lock().unwrap();
                *n += 1;
                json!({"jsonrpc": "2.0", "id": id, "result": task(if *n >= finish_after { "TASK_STATE_COMPLETED" } else { "TASK_STATE_WORKING" })})
            }
            "message/send" | "tasks/get" => json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "Method not found"}}),
            _ => json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32009, "message": "Version not supported"}}),
        }))
    }
}

struct Bench {
    service: Arc<Service>,
    driver: tokio::task::JoinHandle<()>,
}
impl Drop for Bench {
    fn drop(&mut self) {
        self.driver.abort();
    }
}
async fn bench(agents: Vec<Agent>, providers: Vec<ModelProvider>) -> Bench {
    static KEYS: std::sync::Once = std::sync::Once::new();
    KEYS.call_once(|| {
        let _ = llm::secrets::install(Box::new(llm::secrets::MemoryStore::default()));
    });
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.cache/remote-team-tests")
        .join(uuid::Uuid::new_v4().to_string());
    let service = Service::open(&path).unwrap();
    let mut settings = service.snapshot().await.workspace.settings;
    settings.mode = Mode::Ollama;
    settings.token_budget = 200_000;
    settings.providers = providers;
    service.command(Command::SaveSettings { settings }).await.unwrap();
    for agent in agents {
        service.command(Command::SaveAgent { agent }).await.unwrap();
    }
    let driver = tokio::spawn(service.clone().drive());
    Bench { service, driver }
}
impl Bench {
    /// Runs one step with this agent as a saved workflow.
    async fn one_step(&self, agent_id: &str) -> Run {
        let mut workflow = self.service.snapshot().await.workspace.workflows[1].clone();
        workflow.tasks.truncate(1);
        workflow.tasks[0].steps = 1;
        workflow.tasks[0].agent_id = agent_id.into();
        workflow.tasks[0].publish_report = false;
        let workflow_id = workflow.id.clone();
        self.service.command(Command::SaveWorkflow { workflow }).await.unwrap();
        self.service.command(Command::Launch { workflow_id, prompt: "Find facts".into() }).await.unwrap();
        self.settled().await
    }
    /// The run once it ended, paused or asked something.
    async fn settled(&self) -> Run {
        let wait = async {
            loop {
                let run = self.service.snapshot().await.workspace.runs.last().unwrap().clone();
                if run.status != RunStatus::Running || run.supervision.as_ref().is_some_and(|s| s.question.is_some()) {
                    return run;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(40), wait).await.expect("the run should settle")
    }
}
fn worker(id: &str, name: &str) -> Agent {
    let mut a = engine::seed().agents.remove(0);
    a.id = id.into();
    a.name = name.into();
    a
}
fn a2a(id: &str, endpoint: &str) -> Agent {
    let mut a = worker(id, "Remote researcher");
    a.model.clear();
    a.external = Some(ExternalAgent {
        protocol: ExternalProtocol::A2aJsonRpc,
        endpoint: endpoint.into(),
        timeout_seconds: 30,
        bearer_token_env: None,
        send_context: true,
    });
    a
}
/// A cloud agent plus its provider; each test has its own provider ID because
/// the key store is shared by all tests.
fn cloud(id: &str, kind: ProviderKind, base: &str) -> (Agent, ModelProvider) {
    llm::secrets::store().set(id, "test-key-123456").ok();
    let mut a = worker(id, "Cloud agent");
    a.model = "newest-model".into();
    a.provider_id = Some(id.into());
    (a, ModelProvider { id: id.into(), name: "Stand-in".into(), kind, base_url: base.into() })
}
fn install_keys() {
    let _ = llm::secrets::install(Box::new(llm::secrets::MemoryStore::default()));
}
fn chat(text: &str) -> Value {
    json!({"choices": [{"message": {"content": text}, "finish_reason": "stop"}], "usage": {"prompt_tokens": 10, "completion_tokens": 5}})
}

#[tokio::test]
async fn an_agent_that_speaks_only_a2a_1_0_does_its_step() {
    let remote = Fake::new(a2a_v1(2)).await;
    let bench = bench(vec![a2a("r", &remote.base)], vec![]).await;
    let run = bench.one_step("r").await;
    assert_eq!(run.status, RunStatus::Completed, "{}", run.tasks[0].wait_reason);
    assert_eq!(run.tasks[0].output, "Findings from the remote agent");
    assert_eq!(remote.count("SendMessage"), 1);
    // Users can follow remote work in the Activity log like any other.
    let page = observability::activity::since(0, 5000);
    assert!(page.entries.iter().any(|e| e.run_id.as_deref() == Some(run.id.as_str()) && e.title.contains("is thinking")), "no activity for the remote call");
}

#[tokio::test]
async fn a_refused_remote_request_fails_clearly_instead_of_freezing_the_run() {
    let remote = Fake::new(|_, _, _| Some((401, json!({"error": "SECRET"})))).await;
    let bench = bench(vec![a2a("r", &remote.base)], vec![]).await;
    let run = bench.one_step("r").await;
    assert_eq!(run.status, RunStatus::Failed, "{}", run.tasks[0].wait_reason);
    assert!(run.tasks[0].wait_reason.contains("401"), "{}", run.tasks[0].wait_reason);
    assert!(!run.tasks[0].wait_reason.contains("SECRET"));
    assert!(!engine::remote::pending(&run.tasks[0]));
}

#[tokio::test]
async fn a_service_that_is_switched_off_fails_the_step_instead_of_freezing_the_run() {
    let bench = bench(vec![a2a("r", "http://127.0.0.1:1/a2a")], vec![]).await;
    let run = bench.one_step("r").await;
    assert_eq!(run.status, RunStatus::Failed, "{}", run.tasks[0].wait_reason);
    assert_eq!(run.uncertain(), 0);
}

#[tokio::test]
async fn a_short_network_problem_while_waiting_does_not_stop_the_run() {
    let inner = a2a_v1(3);
    let remote = Fake::new(move |n, h, r| if r["method"] == "GetTask" && n % 2 == 1 { None } else { inner(n, h, r) }).await;
    let bench = bench(vec![a2a("r", &remote.base)], vec![]).await;
    let run = bench.one_step("r").await;
    assert_eq!(run.status, RunStatus::Completed, "{}", run.tasks[0].wait_reason);
    assert_eq!(remote.count("SendMessage"), 1);
}

#[tokio::test]
async fn newest_claude_models_that_refuse_sampling_settings_work() {
    install_keys();
    let api = Fake::new(|_, _, r| {
        if ["temperature", "top_p", "top_k"].iter().any(|k| r.get(k).is_some()) {
            return Some((400, json!({"type": "error", "error": {"type": "invalid_request_error", "message": "temperature is not supported by this model"}})));
        }
        Some((200, json!({"content": [{"type": "text", "text": "Hello"}], "stop_reason": "end_turn", "usage": {"input_tokens": 9, "output_tokens": 3}})))
    })
    .await;
    let (agent, provider) = cloud("claude-new", ProviderKind::Anthropic, &api.base);
    let bench = bench(vec![agent], vec![provider]).await;
    let run = bench.one_step("claude-new").await;
    assert_eq!(run.status, RunStatus::Completed, "{}", run.tasks[0].wait_reason);
}

#[tokio::test]
async fn newest_openai_models_that_renamed_the_reply_limit_work() {
    install_keys();
    let api = Fake::new(|_, _, r| {
        if r.get("max_tokens").is_some() {
            return Some((400, json!({"error": {"message": "Unsupported parameter: 'max_tokens' is not supported with this model. Use 'max_completion_tokens' instead."}})));
        }
        if r.get("temperature").is_some() {
            return Some((400, json!({"error": {"message": "Unsupported value: 'temperature' does not support 0 with this model. Only the default (1) value is supported."}})));
        }
        Some((200, chat("Hello")))
    })
    .await;
    let (agent, provider) = cloud("openai-new", ProviderKind::OpenAiCompatible, &api.base);
    let bench = bench(vec![agent], vec![provider]).await;
    let run = bench.one_step("openai-new").await;
    assert_eq!(run.status, RunStatus::Completed, "{}", run.tasks[0].wait_reason);
}

#[tokio::test]
async fn a_busy_cloud_model_is_asked_again() {
    install_keys();
    let api = Fake::new(|n, _, _| Some(if n == 0 { (429, json!({"error": {"message": "Rate limit"}})) } else { (200, chat("Hello")) })).await;
    let (agent, provider) = cloud("busy", ProviderKind::OpenAiCompatible, &api.base);
    let bench = bench(vec![agent], vec![provider]).await;
    let run = bench.one_step("busy").await;
    assert_eq!(run.status, RunStatus::Completed, "{}", run.tasks[0].wait_reason);
    assert_eq!(run.uncertain(), 0);
}

#[tokio::test]
async fn a_reply_used_up_by_hidden_thinking_is_asked_again_with_more_room() {
    install_keys();
    let api = Fake::new(|_, _, r| {
        let room = r["max_tokens"].as_u64().unwrap_or(0);
        Some((200, if room < 4000 {
            json!({"choices": [{"message": {"content": ""}, "finish_reason": "length"}], "usage": {"prompt_tokens": 10, "completion_tokens": room}})
        } else {
            chat("Thought about it: hello")
        }))
    })
    .await;
    let (agent, provider) = cloud("thinker", ProviderKind::OpenAiCompatible, &api.base);
    let bench = bench(vec![agent], vec![provider]).await;
    let run = bench.one_step("thinker").await;
    assert_eq!(run.status, RunStatus::Completed, "{}", run.tasks[0].wait_reason);
    // Both calls are paid for, so both are counted.
    assert!(run.tokens() > 200, "{}", run.tokens());
}

/// A cloud planner gives work to a remote A2A agent and reviews what it returns.
async fn planned(remote: &Fake, review: Value, id: &str) -> (Bench, Run, Plan, Fake) {
    install_keys();
    let api = Fake::new(move |_, _, r| {
        let user = r["messages"][1]["content"].as_str().unwrap_or("");
        Some((200, chat(&if user.contains("Write the plan") {
            json!({"summary": "Remote research", "online_services": [], "tasks": [
                {"id": "t1", "name": "Research", "agent_id": "r", "tool": "none", "instructions": "Find facts", "depends_on": []}]})
        } else {
            review.clone()
        }.to_string())))
    })
    .await;
    let (mut planner, provider) = cloud(id, ProviderKind::OpenAiCompatible, &api.base);
    planner.supervisor = true;
    let no_key = ModelProvider { id: format!("{id}-nokey"), ..provider.clone() };
    let mut keyless = worker("keyless", "No key");
    keyless.provider_id = Some(no_key.id.clone());
    let bench = bench(vec![planner, a2a("r", &remote.base), a2a("off", "http://127.0.0.1:1/a2a"), keyless], vec![provider, no_key]).await;
    let plan = bench.service.suggest_plan(id, "Find facts").await.unwrap();
    bench.service.command(Command::LaunchPlan { plan: plan.clone(), prompt: "Find facts".into() }).await.unwrap();
    let run = bench.settled().await;
    (bench, run, plan, api)
}
fn action(action: &str, answer: &str) -> Value {
    json!({"actions": [{"action": action, "task_id": "", "agent_id": "", "name": "", "instructions": "", "depends_on": [], "reason": "done", "answer": answer}]})
}

#[tokio::test]
async fn a_planner_gives_work_to_a_remote_agent_and_finishes_with_its_result() {
    let remote = Fake::new(a2a_v1(1)).await;
    let (_bench, run, _, api) = planned(&remote, action("finish", "All done"), "boss-a").await;
    assert_eq!(run.status, RunStatus::Completed, "{:?}", run.events.last());
    assert_eq!(run.supervision.as_ref().unwrap().final_answer, "All done");
    let calls = api.calls.lock().unwrap();
    let plan_prompt = calls[0].body["messages"][1]["content"].as_str().unwrap();
    assert!(calls[0].head.contains("bearer test-key-123456"));
    // Only agents that can work now are offered to the planner.
    assert!(plan_prompt.contains("id: r |") && plan_prompt.contains("outside service"), "{plan_prompt}");
    assert!(!plan_prompt.contains("id: keyless |"), "an agent without its API key was offered");
    assert!(!plan_prompt.contains("id: off |"), "an unreachable agent was offered");
    assert!(calls.last().unwrap().body["messages"][1]["content"].as_str().unwrap().contains("Findings from the remote agent"));
}

#[tokio::test]
async fn a_remote_agents_question_reaches_the_planner() {
    let remote = Fake::new(|_, _, r| {
        Some((200, json!({"jsonrpc": "2.0", "id": r["id"], "result": {"kind": "task", "id": "q1",
            "status": {"state": if r["method"] == "tasks/cancel" { "canceled" } else { "input-required" },
                "message": {"kind": "message", "role": "agent", "parts": [{"kind": "text", "text": "Which country do you mean?"}]}}}})))
    })
    .await;
    let (_bench, run, _, api) = planned(&remote, action("ask_user", "Which country?"), "boss-b").await;
    assert_eq!(run.status, RunStatus::Running, "{:?}", run.events.last());
    assert_eq!(run.supervision.as_ref().unwrap().question.as_deref(), Some("Which country?"));
    let calls = api.calls.lock().unwrap();
    assert!(calls.last().unwrap().body["messages"][1]["content"].as_str().unwrap().contains("Which country do you mean?"));
}

#[tokio::test]
async fn a_remote_agent_that_may_not_see_earlier_results_is_not_given_a_step_that_needs_them() {
    let mut blind = a2a("blind", "http://127.0.0.1:1/a2a");
    blind.external.as_mut().unwrap().send_context = false;
    let mut agents = vec![blind, worker("w", "Writer")];
    agents[1].supervisor = true;
    let step = |id: &str, agent: &str, deps: &[&str]| PlannedTask {
        id: id.into(),
        name: id.into(),
        agent_id: agent.into(),
        dependencies: deps.iter().map(|d| d.to_string()).collect(),
        ..Default::default()
    };
    let plan = Plan { supervisor_id: "w".into(), tasks: vec![step("a", "w", &[]), step("b", "blind", &["a"])], summary: String::new(), missing_tools: vec![], rule_based: false };
    let mut w = engine::seed();
    w.settings.mode = Mode::Ollama;
    w.agents = agents;
    let error = engine::supervisor::launch_plan(&mut w, &plan, "x", 1).unwrap_err();
    assert!(error.contains("earlier"), "{error}");
}

fn team_plan(planner: &str, steps: Vec<PlannedTask>) -> Plan {
    Plan { supervisor_id: planner.into(), summary: "s".into(), tasks: steps, missing_tools: vec![], rule_based: false }
}
fn step(id: &str, agent: &str, deps: &[&str]) -> PlannedTask {
    PlannedTask { id: id.into(), name: id.into(), agent_id: agent.into(), dependencies: deps.iter().map(|d| d.to_string()).collect(), ..Default::default() }
}

#[tokio::test]
async fn independent_steps_of_different_remote_agents_overlap() {
    let (first, second) = (Fake::new(a2a_v1(3)).await, Fake::new(a2a_v1(3)).await);
    install_keys();
    let done = action("continue", "").to_string();
    let api = Fake::new(move |_, _, _| Some((200, chat(&done)))).await;
    let (mut planner, provider) = cloud("boss-c", ProviderKind::OpenAiCompatible, &api.base);
    planner.supervisor = true;
    let bench = bench(vec![planner, a2a("one", &first.base), a2a("two", &second.base)], vec![provider]).await;
    let plan = team_plan("boss-c", vec![step("a", "one", &[]), step("b", "two", &[])]);
    let started = std::time::Instant::now();
    bench.service.command(Command::LaunchPlan { plan, prompt: "x".into() }).await.unwrap();
    let run = bench.settled().await;
    assert_eq!(run.status, RunStatus::Completed, "{:?}", run.events.last());
    // Each takes about 3 s of polling; one after the other would need over 6 s.
    assert!(started.elapsed() < Duration::from_secs(6), "{:?}", started.elapsed());
}

#[tokio::test]
async fn finished_work_is_kept_when_the_planner_breaks_down() {
    install_keys();
    let seen = Arc::new(StdMutex::new(Vec::<String>::new()));
    let log = seen.clone();
    let long = format!("{}THE-END", "fact ".repeat(1600));
    let api = Fake::new(move |_, _, r| {
        let system = r["messages"][0]["content"].as_str().unwrap_or("").to_owned();
        let user = r["messages"][1]["content"].as_str().unwrap_or("").to_owned();
        if system.contains("You are the planner") {
            return Some((500, json!({"error": {"message": "down"}})));
        }
        log.lock().unwrap().push(user);
        Some((200, chat(&long)))
    })
    .await;
    let (mut planner, provider) = cloud("boss-d", ProviderKind::OpenAiCompatible, &api.base);
    planner.supervisor = true;
    let mut writer = planner.clone();
    writer.id = "w2".into();
    writer.supervisor = false;
    let bench = bench(vec![planner, writer], vec![provider]).await;
    let plan = team_plan("boss-d", vec![step("a", "w2", &[]), step("b", "w2", &["a"])]);
    bench.service.command(Command::LaunchPlan { plan, prompt: "x".into() }).await.unwrap();
    let run = bench.settled().await;
    // Finished work is kept, and the log says that rules decided, not the planner.
    assert_eq!(run.status, RunStatus::Completed);
    assert!(run.supervision.as_ref().unwrap().decisions.iter().all(|d| d.rule_based));
    // Known limit: a step sees only `context_chars` of earlier results.
    assert!(seen.lock().unwrap().last().unwrap().len() < run.settings.context_chars + 1000);
}
