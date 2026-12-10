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

/// Desktop tools the agents can be given, with their risk and group.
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
            let service = Service::open(&directory).map_err(std::io::Error::other)?;
            models::library::open(&directory).map_err(std::io::Error::other)?;
            api::agent_tools::init(directory.join("desktop"));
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
            desktop_tools,
            desktop_policy,
            set_desktop_policy,
            call_desktop_tool,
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
        .run(tauri::generate_context!())
        .expect("The desktop app could not start. Check WebView2 and the workspace checkpoint.");
}
