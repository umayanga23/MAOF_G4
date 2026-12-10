//! Local model library and in-process inference.
//!
//! * [`gguf`]: reads a model's header without touching its weights.
//! * [`system`]: drive type (SSD/HDD/removable), free space, RAM and cores.
//! * [`library`]: the saved list of imported models.
//! * [`import`]: File Explorer import, linked in place or copied with a pipelined copier.
//! * [`engine`]: llama.cpp in-process, memory-mapped, RAM-aware (feature `engine`).
pub mod gguf;
pub mod grammar;
pub mod import;
pub mod library;
pub mod system;
#[cfg(feature = "engine")]
pub mod engine;

/// `\?\C:\x` → `C:\x` so paths shown to people look normal. UNC paths are kept.
pub(crate) fn plain_path(p: std::path::PathBuf) -> std::path::PathBuf {
    match p.to_str().and_then(|s| s.strip_prefix(r"\?\")) {
        Some(rest) if !rest.starts_with("UNC\\") => std::path::PathBuf::from(rest),
        _ => p,
    }
}
