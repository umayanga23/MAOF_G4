//! Tauri commands for the local model library and the built-in engine.
//! Heavy work (header reads on slow disks, copies, model loads, generation)
//! always runs on blocking threads so the window never freezes.
use api::desktop::Service;
use models::{engine, import, library, system};
use serde::Serialize;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, State};

#[derive(Default)]
pub struct ImportJobs(Mutex<HashMap<String, Arc<AtomicBool>>>);

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|_| "The background task stopped unexpectedly.".to_string())?
}

#[tauri::command]
pub fn system_resources() -> system::Resources {
    system::resources()
}

#[tauri::command]
pub async fn inspect_local_model(path: String) -> Result<import::Preview, String> {
    blocking(move || import::inspect(&PathBuf::from(path))).await
}

#[derive(Clone, Serialize)]
struct ImportEvent {
    job_id: String,
    progress: Option<import::Progress>,
    model: Option<library::LocalModel>,
    error: Option<String>,
}

/// Starts an import and returns its job ID at once; progress arrives as
/// `model-import` events.
#[tauri::command]
pub async fn import_local_model(
    app: AppHandle,
    jobs: State<'_, ImportJobs>,
    path: String,
    mode: import::Mode,
    name: String,
) -> Result<String, String> {
    let job_id = uuid_like();
    let cancel = Arc::new(AtomicBool::new(false));
    jobs.0.lock().unwrap().insert(job_id.clone(), cancel.clone());
    let id = job_id.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let emit = |e: ImportEvent| {
            let _ = app.emit("model-import", e);
        };
        let result = import::import(&PathBuf::from(path), mode, &name, cancel, |p| {
            emit(ImportEvent { job_id: id.clone(), progress: Some(p), model: None, error: None })
        });
        let (model, error) = match result {
            Ok(m) => (Some(m), None),
            Err(e) => (None, Some(e)),
        };
        emit(ImportEvent { job_id: id.clone(), progress: None, model, error });
        use tauri::Manager;
        app.state::<ImportJobs>().0.lock().unwrap().remove(&id);
    });
    Ok(job_id)
}

#[tauri::command]
pub fn cancel_model_import(jobs: State<'_, ImportJobs>, job_id: String) {
    if let Some(flag) = jobs.0.lock().unwrap().get(&job_id) {
        flag.store(true, Ordering::Relaxed);
    }
}

#[derive(Serialize)]
pub struct ModelRow {
    #[serde(flatten)]
    view: library::ModelView,
    ram_estimate_bytes: u64,
    kv_bytes: u64,
    loaded: Option<engine::LoadedStatus>,
}

#[tauri::command]
pub async fn list_local_models() -> Result<Vec<ModelRow>, String> {
    blocking(|| {
        let loaded = engine::engine().map(|e| e.status()).unwrap_or_default();
        Ok(library::get()
            .list()
            .into_iter()
            .map(|view| ModelRow {
                ram_estimate_bytes: view.model.ram_estimate(),
                kv_bytes: view.model.kv_bytes(),
                loaded: loaded.iter().find(|l| l.model_id == view.model.id).cloned(),
                view,
            })
            .collect())
    })
    .await
}

#[tauri::command]
pub async fn update_local_model(id: String, keep_in_ram: bool, context_size: u32) -> Result<library::LocalModel, String> {
    blocking(move || library::get().update(&id, keep_in_ram, context_size)).await
}

#[tauri::command]
pub async fn remove_local_model(service: State<'_, Arc<Service>>, id: String) -> Result<(), String> {
    let users: Vec<String> = service
        .snapshot()
        .await
        .workspace
        .agents
        .into_iter()
        .filter(|a| a.local_model_id.as_deref() == Some(id.as_str()))
        .map(|a| a.name)
        .collect();
    if !users.is_empty() {
        return Err(format!("Change these agents to another model first: {}", users.join(", ")));
    }
    blocking(move || {
        if let Ok(e) = engine::engine() {
            e.unload(&id);
        }
        library::get().remove(&id)
    })
    .await
}

/// Loads the model into RAM now (so the first agent call is fast). Returns load ms.
#[tauri::command]
pub async fn load_local_model(id: String) -> Result<u64, String> {
    blocking(move || engine::engine()?.load(&id).map(|(_, ms)| ms)).await
}

#[tauri::command]
pub async fn unload_local_model(id: String) -> Result<bool, String> {
    blocking(move || Ok(engine::engine()?.unload(&id))).await
}

/// A short real generation, to prove the model works and measure its speed.
#[tauri::command]
pub async fn test_local_model(id: String) -> Result<engine::Generation, String> {
    let engine = engine::engine()?;
    engine
        .generate(
            engine::Request {
                model_id: id,
                system: "You are a helpful assistant. Answer in one short sentence.".into(),
                user: "Introduce yourself.".into(),
                max_tokens: 48,
                grammar: None,
            },
            Arc::default(),
        )
        .await
}

fn uuid_like() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let t = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    format!("import-{t:x}-{}", N.fetch_add(1, Ordering::Relaxed))
}
