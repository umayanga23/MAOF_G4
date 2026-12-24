//! Runs one prompt end to end with the real local models and the real desktop
//! controller (it WILL operate this PC), and prints the activity log.
//! Use a copy of the app data folder, never the live one.
//! PLAN_ONLY=1 stops after planning. BROWSER_FOR=<agent id> first gives that
//! agent the Playwright browser tool; its (web only) actions are then approved.
//! KNOWLEDGE=<folder> adds a folder to the library. GIVE=<agent id>=<tool id>[,…]
//! gives built-in tools (my-files, web-search).
//! Usage: cargo run -p api --example live_run -- <copied-data-dir> <prompt> [planner name]
use api::desktop::{Command, Service};
use domain::prototype::RunStatus;
use std::{path::PathBuf, time::Duration};

#[tokio::main]
async fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().collect();
    let (Some(dir), Some(prompt)) = (args.get(1).map(PathBuf::from), args.get(2)) else {
        return Err("Usage: live_run <copied-data-dir> <prompt> [planner name]".into());
    };
    llm::secrets::install(Box::new(llm::secrets::MemoryStore::default()))?;
    api::activity::init(&dir.join("live-logs"))?;
    let service = Service::open(&dir)?;
    models::library::open(&dir)?;
    api::agent_tools::init(dir.join("desktop"));
    api::tool_servers::init(dir.join("tools"));
    let w = service.snapshot().await.workspace;
    for r in w.runs.iter().filter(|r| !r.status.terminal()) {
        service.command(Command::Control { run_id: r.id.clone(), action: "stop".into() }).await?;
    }
    let planner = w
        .agents
        .iter()
        .find(|a| a.supervisor && args.get(3).is_none_or(|n| &a.name == n))
        .ok_or("No planner agent.")?;
    println!("run budget {}, reply limit {}", w.settings.token_budget, w.settings.output_tokens);
    tokio::spawn(service.clone().drive());
    let browser_for = std::env::var("BROWSER_FOR").ok();
    if let Some(agent) = &browser_for {
        if service.tool_servers().await?.iter().all(|s| s.built_in) {
            let f = api::tool_servers::search("playwright").await?.into_iter().find(|f| f.name == "io.github.microsoft/playwright-mcp").ok_or("Not found")?;
            let mut args = f.args;
            args.extend(["--headless".into(), "--isolated".into()]);
            service.add_tool_server(api::tool_servers::NewServer { name: "Playwright browser".into(), description: "Opens web pages, reads them and clicks in them".into(), registry_name: f.name, link: f.link, command: f.command, args, fields: vec![] }).await?;
        }
        service.give_tool_server("playwright-browser", agent, true).await?;
    }
    api::knowledge::init(dir.join("knowledge"));
    if let Some(folder) = std::env::var_os("KNOWLEDGE") {
        api::knowledge::add(vec![folder.into()])?;
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
    for (agent, tool) in std::env::var("GIVE").unwrap_or_default().split(',').filter_map(|p| p.split_once('=')) {
        service.give_tool_server(tool, agent, true).await?;
    }
    let plan = service.suggest_plan(&planner.id, prompt).await?;
    println!("{}", serde_json::to_string_pretty(&plan).unwrap());
    if std::env::var_os("PLAN_ONLY").is_some() {
        return Ok(());
    }
    service.command(Command::LaunchPlan { plan, prompt: prompt.clone() }).await?;
    for _ in 0..1800 {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let w = service.snapshot().await.workspace;
        let Some(run) = w.runs.iter().max_by_key(|r| r.started_at) else { continue };
        if browser_for.is_some() {
            for t in &run.tasks {
                if t.tool_loop.as_ref().and_then(|l| l.pending.as_ref()).is_some_and(|c| c.status == domain::prototype::ToolCallStatus::AwaitingApproval && c.tool.starts_with("playwright-browser__")) {
                    let _ = service.command(Command::Approve { run_id: run.id.clone(), task_id: t.definition.id.clone(), allow: true }).await;
                }
            }
        }
        let asking = run.supervision.as_ref().is_some_and(|s| s.question.is_some());
        if run.status.terminal() || run.status == RunStatus::Paused || asking {
            println!("\n=== {:?}, {} tokens", run.status, run.tokens());
            for t in &run.tasks {
                println!("--- {} [{:?}] {}\n{}", t.definition.name, t.status, t.wait_reason, t.output);
            }
            api::tool_servers::shutdown();
            return Ok(());
        }
    }
    Err("Not finished after 30 minutes.".into())
}
