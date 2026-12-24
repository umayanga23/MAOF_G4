//! Adds a real browser tool from the public registry to a throwaway workspace
//! and uses it. Downloads the package the first time.
//! Usage: cargo run -p api --example tool_check -- <empty-folder>
use api::desktop::Service;
use api::tool_servers::{self, NewServer};
use domain::prototype::{ToolCall, ToolCallStatus, ToolRisk};
use std::time::Instant;

#[tokio::main]
async fn main() -> Result<(), String> {
    let dir = std::path::PathBuf::from(std::env::args().nth(1).ok_or("Give an empty folder.")?);
    llm::secrets::install(Box::new(llm::secrets::MemoryStore::default()))?;
    let service = Service::open(&dir)?;
    tokio::spawn(service.clone().drive());
    tool_servers::init(dir.join("tools"));
    for q in ["gmail", "whatsapp", "playwright"] {
        let t = Instant::now();
        let found = tool_servers::search(q).await?;
        println!("== {q}: {} results in {:.1}s, {} can be added", found.len(), t.elapsed().as_secs_f32(), found.iter().filter(|f| f.blocked.is_empty()).count());
        for f in found.iter().take(4) {
            println!("   {} by {} | {:?}/week | {} | asks for {:?} | {}", f.title, f.publisher, f.weekly_downloads, f.args.join(" "), f.fields.iter().map(|x| &x.name).collect::<Vec<_>>(), f.blocked);
        }
    }
    let f = tool_servers::search("playwright").await?.into_iter().find(|f| f.name == "io.github.microsoft/playwright-mcp").ok_or("Not found")?;
    let mut args = f.args.clone();
    args.extend(["--headless".into(), "--isolated".into()]); // only so the check shows no window
    let t = Instant::now();
    let id = service.add_tool_server(NewServer { name: f.title, description: f.description, registry_name: f.name, link: f.link, command: f.command, args, fields: f.fields }).await?;
    let agent = service.snapshot().await.workspace.agents[0].id.clone();
    service.give_tool_server(&id, &agent, true).await?;
    let view = service.tool_servers().await?.into_iter().find(|s| !s.built_in).unwrap();
    println!("added {id} in {:.1}s, given to {:?}", t.elapsed().as_secs_f32(), view.agents);
    for (raw, s) in view.server.tools.iter().zip(view.server.specs()) {
        models::grammar::from_schema(&s.input_schema).map_err(|e| format!("{}: {e}", s.name))?;
        println!("   {:?} always_ask={} {} {}", s.risk, raw.always_ask, s.name, s.input_schema.chars().take(260).collect::<String>());
    }
    for (tool, arguments) in [("browser_navigate", r#"{"url":"https://example.com"}"#), ("browser_snapshot", "{}"), ("browser_click", r#"{"target":"nope"}"#)] {
        let call = ToolCall { id: "1".into(), tool: format!("{id}__{tool}"), arguments: arguments.into(), risk: ToolRisk::Act, thought: String::new(), status: ToolCallStatus::Approved, result: String::new(), at_ms: 0 };
        let t = Instant::now();
        let reply = tool_servers::call(&call).await?;
        println!("-- {tool} ({:.1}s): {reply}", t.elapsed().as_secs_f32());
    }
    // A program must be able to close while a tool is open.
    if std::env::var_os("KEEP_OPEN").is_some() {
        tool_servers::shutdown();
        return Ok(());
    }
    service.remove_tool_server(&id).await?;
    println!("removed: {} left, agent tools {:?}", service.tool_servers().await?.len(), service.snapshot().await.workspace.agents[0].tools);
    Ok(())
}
