#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
use api::desktop::{Command, Service, Snapshot};
use std::sync::Arc;
use tauri::{Manager, State};
mod local_models;

#[tauri::command]
async fn discover_agent(
    request: api::desktop::DiscoveryRequest,
) -> Result<api::desktop::AgentDiscovery, String> {
    api::desktop::discover_agent(request).await
}

#[tauri::command]
async fn suggest_plan(
    service: State<'_, Arc<Service>>,
    supervisor_id: String,
    prompt: String,
) -> Result<api::desktop::Plan, String> {
    service.suggest_plan(&supervisor_id, &prompt).await
}
#[tauri::command]
async fn snapshot(service: State<'_, Arc<Service>>) -> Result<Snapshot, String> {
    Ok(service.snapshot().await)
}
#[tauri::command]
async fn command(service: State<'_, Arc<Service>>, command: Command) -> Result<(), String> {
    service.command(command).await
}
#[tauri::command]
async fn export_run(service: State<'_, Arc<Service>>, run_id: String) -> Result<String, String> {
    service.export_run(&run_id).await
}
#[tauri::command]
fn compare_schedulers() -> Vec<orchestrator::prototype::evaluation::Evaluation> {
    orchestrator::prototype::evaluation::compare()
}
#[tauri::command]
async fn export_evaluation(service: State<'_, Arc<Service>>) -> Result<String, String> {
    service.export_evaluation().await
}
#[tauri::command]
async fn compare_experiment(
    config: orchestrator::prototype::experiments::Config,
) -> Result<orchestrator::prototype::experiments::Report, String> {
    api::desktop::compare_experiment(config).await
}
#[tauri::command]
async fn export_experiment(
    service: State<'_, Arc<Service>>,
    config: orchestrator::prototype::experiments::Config,
) -> Result<String, String> {
    service.export_experiment(config).await
}

// API keys go straight to the OS credential store; see api::providers.
#[tauri::command]
async fn provider_keys(
    service: State<'_, Arc<Service>>,
) -> Result<Vec<api::providers::ProviderStatus>, String> {
    service.provider_keys().await
}
#[tauri::command]
async fn set_provider_key(
    service: State<'_, Arc<Service>>,
    provider_id: String,
    key: String,
) -> Result<(), String> {
    service.set_provider_key(&provider_id, &key).await
}
#[tauri::command]
async fn delete_provider_key(
    service: State<'_, Arc<Service>>,
    provider_id: String,
) -> Result<(), String> {
    service.delete_provider_key(&provider_id).await
}
#[tauri::command]
async fn test_provider(
    service: State<'_, Arc<Service>>,
    provider_id: String,
) -> Result<Vec<String>, String> {
    service.test_provider(&provider_id).await
}

// Third-party tool servers; see api::tool_servers.
#[tauri::command]
async fn search_tools(query: String) -> Result<Vec<mcp::registry::Found>, String> {
    api::tool_servers::search(&query).await
}
#[tauri::command]
async fn tool_servers(service: State<'_, Arc<Service>>) -> Result<Vec<api::tool_servers::View>, String> {
    service.tool_servers().await
}
#[tauri::command]
async fn add_tool_server(service: State<'_, Arc<Service>>, server: api::tool_servers::NewServer) -> Result<String, String> {
    service.add_tool_server(server).await
}
#[tauri::command]
async fn refresh_tool_server(
    service: State<'_, Arc<Service>>,
    id: String,
    values: std::collections::BTreeMap<String, String>,
) -> Result<usize, String> {
    service.refresh_tool_server(&id, values).await
}
#[tauri::command]
async fn set_tool_server_enabled(service: State<'_, Arc<Service>>, id: String, on: bool) -> Result<(), String> {
    service.set_tool_server_enabled(&id, on).await
}
#[tauri::command]
async fn set_tool_ask(service: State<'_, Arc<Service>>, id: String, tool: String, ask: bool) -> Result<(), String> {
    service.set_tool_ask(&id, &tool, ask).await
}
#[tauri::command]
async fn give_tool_server(service: State<'_, Arc<Service>>, id: String, agent_id: String, give: bool) -> Result<(), String> {
    service.give_tool_server(&id, &agent_id, give).await
}
#[tauri::command]
async fn remove_tool_server(service: State<'_, Arc<Service>>, id: String) -> Result<(), String> {
    service.remove_tool_server(&id).await
}

// Finding information in the user's files and on the web; see api::knowledge.
#[tauri::command]
async fn knowledge(service: State<'_, Arc<Service>>) -> Result<api::knowledge::View, String> {
    service.knowledge().await
}
#[tauri::command]
async fn add_knowledge(paths: Vec<std::path::PathBuf>) -> Result<(), String> {
    api::knowledge::add(paths)
}
#[tauri::command]
async fn remove_knowledge(id: i64) -> Result<(), String> {
    api::knowledge::remove(id)
}
#[tauri::command]
async fn refresh_knowledge() -> Result<(), String> {
    api::knowledge::refresh()
}
#[tauri::command]
async fn search_knowledge(query: String) -> Result<Vec<knowledge::library::Hit>, String> {
    api::knowledge::try_search(query).await
}
#[tauri::command]
async fn set_web_search(provider: knowledge::web::Provider, key: Option<String>) -> Result<(), String> {
    api::knowledge::set_web(provider, key).await
}

/// Desktop tools the agents can be given, with their risk and group.
/// Activity log entries newer than `after` (at most `limit`, newest kept).
#[tauri::command]
fn activity_log(after: u64, limit: usize) -> api::activity::Page {
    api::activity::since(after, limit.clamp(1, 5000))
}
/// Empties the live view; the daily log files are kept.
#[tauri::command]
fn clear_activity_view() {
    api::activity::clear_view();
}
#[tauri::command]
fn desktop_tools() -> Result<Vec<domain::prototype::ToolSpec>, String> {
    Ok(api::agent_tools::controller()?.catalog())
}
#[tauri::command]
fn desktop_policy() -> Result<desktop::Policy, String> {
    Ok(api::agent_tools::controller()?.policy())
}
#[tauri::command]
fn set_desktop_policy(policy: desktop::Policy) -> Result<(), String> {
    api::agent_tools::controller()?.set_policy(policy)
}
/// Runs one tool directly (used by the policy page to test the setup).
/// Risky tools are refused here unless the user confirmed in the dialog.
#[tauri::command]
async fn call_desktop_tool(name: String, arguments: serde_json::Value, confirmed: bool) -> Result<serde_json::Value, String> {
    let ctl = api::agent_tools::controller()?;
    tauri::async_runtime::spawn_blocking(move || ctl.call("user", &name, &arguments, confirmed).to_value())
        .await
        .map_err(|e| e.to_string())
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(local_models::ImportJobs::default())
        .setup(|app| {
            let directory = std::env::var_os("ORCHESTRATION_LAB_DATA_DIR")
                .map(std::path::PathBuf::from)
                .unwrap_or(app.path().app_data_dir()?);
            if let Err(e) = api::activity::init(&directory.join("logs")) {
                eprintln!("Activity log disabled: {e}");
            }
            api::activity::system(
                api::activity::Level::Info,
                "MAOF started",
                format!("Workspace folder: {}", directory.display()),
            );
            let service = Service::open(&directory).map_err(std::io::Error::other)?;
            models::library::open(&directory).map_err(std::io::Error::other)?;
            api::agent_tools::init(directory.join("desktop"));
            api::tool_servers::init(directory.join("tools"));
            api::knowledge::init(directory.join("knowledge"));
            app.manage(service.clone());
            tauri::async_runtime::spawn(service.drive());
            if std::env::var_os("ORCHESTRATION_LAB_TEST_HIDDEN").is_none() {
                app.get_webview_window("main")
                    .ok_or("Missing main window")?
                    .show()?;
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            snapshot,
            suggest_plan,
            activity_log,
            clear_activity_view,
            desktop_tools,
            desktop_policy,
            set_desktop_policy,
            call_desktop_tool,
            search_tools,
            tool_servers,
            add_tool_server,
            refresh_tool_server,
            set_tool_server_enabled,
            set_tool_ask,
            give_tool_server,
            remove_tool_server,
            knowledge,
            add_knowledge,
            remove_knowledge,
            refresh_knowledge,
            search_knowledge,
            set_web_search,
            discover_agent,
            command,
            export_run,
            compare_schedulers,
            export_evaluation,
            compare_experiment,
            export_experiment,
            provider_keys,
            set_provider_key,
            delete_provider_key,
            test_provider,
            local_models::system_resources,
            local_models::inspect_local_model,
            local_models::import_local_model,
            local_models::cancel_model_import,
            local_models::list_local_models,
            local_models::update_local_model,
            local_models::remove_local_model,
            local_models::load_local_model,
            local_models::unload_local_model,
            local_models::test_local_model
        ])
        .build(tauri::generate_context!())
        .expect("The desktop app could not start. Check WebView2 and the workspace checkpoint.")
        .run(|_, event| {
            if let tauri::RunEvent::Exit = event {
                api::tool_servers::shutdown();
            }
        });
}
