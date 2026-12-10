//! The list of imported local models, saved as `models.json` in the app data
//! folder. Model files are either linked where they are or copied into
//! `<data>/models/files/<id>/`.
use crate::gguf::GgufInfo;
use crate::system::{self, Volume};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};

pub const DEFAULT_CONTEXT: u32 = 4096;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Storage {
    /// Used from where it was found; nothing copied.
    Linked,
    /// Copied into the app's model library (on the app-data drive).
    Copied,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalModel {
    pub id: String,
    pub name: String,
    /// First (or only) file; llama.cpp finds the other split parts next to it.
    pub path: PathBuf,
    pub parts: Vec<PathBuf>,
    pub size_bytes: u64,
    pub storage: Storage,
    /// Where it came from, as seen at import time.
    pub source: PathBuf,
    pub source_volume: Volume,
    pub info: GgufInfo,
    /// Lock the weights in RAM (no paging) while loaded.
    pub keep_in_ram: bool,
    /// Tokens of context per agent call.
    pub context_size: u32,
    /// BLAKE3 of the copied bytes; None for linked files (hashing would read them all).
    pub blake3: Option<String>,
    pub imported_at: u64,
}

impl LocalModel {
    /// RAM for one agent using this model: weights (shared) + its own KV cache.
    pub fn ram_estimate(&self) -> u64 {
        self.size_bytes + self.kv_bytes() + COMPUTE_OVERHEAD
    }
    pub fn kv_bytes(&self) -> u64 {
        self.info.kv_cache_bytes(self.context_size as u64)
    }
}
/// Scratch buffers llama.cpp allocates per context on CPU.
pub const COMPUTE_OVERHEAD: u64 = 300 * 1024 * 1024;

#[derive(Debug, Clone, Serialize)]
pub struct ModelView {
    #[serde(flatten)]
    pub model: LocalModel,
    /// False when the file is gone, e.g. the external drive is unplugged.
    pub available: bool,
    pub volume: Option<Volume>,
}

pub struct Library {
    dir: PathBuf,
    models: RwLock<Vec<LocalModel>>,
}

static LIBRARY: OnceLock<Library> = OnceLock::new();

/// Opens the library under `<data_dir>/models`. Called once at app start.
pub fn open(data_dir: &Path) -> Result<&'static Library, String> {
    let dir = data_dir.join("models");
    std::fs::create_dir_all(dir.join("files"))
        .map_err(|e| format!("Could not create the model library folder: {e}"))?;
    let models = match std::fs::read(dir.join("models.json")) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|e| format!("The model library file is damaged: {e}"))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(format!("Could not read the model library: {e}")),
    };
    let _ = LIBRARY.set(Library { dir, models: RwLock::new(models) });
    Ok(get())
}
pub fn get() -> &'static Library {
    LIBRARY.get().expect("model library not opened")
}
pub fn try_get() -> Option<&'static Library> {
    LIBRARY.get()
}

impl Library {
    pub fn files_dir(&self) -> PathBuf {
        self.dir.join("files")
    }
    pub fn list(&self) -> Vec<ModelView> {
        self.models
            .read()
            .unwrap()
            .iter()
            .map(|m| ModelView {
                available: m.parts.iter().all(|p| p.is_file()),
                volume: system::volume(&m.path).ok(),
                model: m.clone(),
            })
            .collect()
    }
    pub fn find(&self, id: &str) -> Option<LocalModel> {
        self.models.read().unwrap().iter().find(|m| m.id == id).cloned()
    }
    pub fn find_by_source(&self, source: &Path) -> Option<LocalModel> {
        self.models.read().unwrap().iter().find(|m| m.source == source).cloned()
    }
    pub fn add(&self, model: LocalModel) -> Result<(), String> {
        let mut models = self.models.write().unwrap();
        if models.len() >= 256 {
            return Err("The model library holds at most 256 models.".into());
        }
        models.push(model);
        self.save(&models)
    }
    pub fn update(&self, id: &str, keep_in_ram: bool, context_size: u32) -> Result<LocalModel, String> {
        if !(512..=262_144).contains(&context_size) {
            return Err("Context size must be between 512 and 262144 tokens.".into());
        }
        let mut models = self.models.write().unwrap();
        let m = models.iter_mut().find(|m| m.id == id).ok_or("Model not found.")?;
        if let Some(trained) = m.info.context_length {
            if context_size as u64 > trained {
                return Err(format!("This model was trained for at most {trained} tokens of context."));
            }
        }
        m.keep_in_ram = keep_in_ram;
        m.context_size = context_size;
        let updated = m.clone();
        self.save(&models)?;
        Ok(updated)
    }
    /// Forgets the model. Copied files are deleted; linked files are never touched.
    pub fn remove(&self, id: &str) -> Result<(), String> {
        let mut models = self.models.write().unwrap();
        let index = models.iter().position(|m| m.id == id).ok_or("Model not found.")?;
        let m = models.remove(index);
        self.save(&models)?;
        if m.storage == Storage::Copied {
            let folder = self.files_dir().join(&m.id);
            if folder.starts_with(self.files_dir()) {
                let _ = std::fs::remove_dir_all(folder);
            }
        }
        Ok(())
    }
    /// Atomic save: write a temp file, then rename over the old one.
    fn save(&self, models: &[LocalModel]) -> Result<(), String> {
        let tmp = self.dir.join("models.json.tmp");
        let bytes = serde_json::to_vec_pretty(models).map_err(|e| e.to_string())?;
        std::fs::write(&tmp, bytes).map_err(|e| format!("Could not save the model library: {e}"))?;
        std::fs::rename(&tmp, self.dir.join("models.json"))
            .map_err(|e| format!("Could not save the model library: {e}"))
    }
}
