//! In-process llama.cpp engine.
//!
//! Speed and memory choices:
//! * **Memory-mapped weights.** The model file is mapped, not read into a heap
//!   copy: the OS pages weights into RAM on demand and keeps them in its file
//!   cache, so a second load of the same model is near-instant.
//! * **One copy per model.** Every agent that uses a model shares a single
//!   `Arc<LlamaModel>`; each call only adds its own KV cache.
//! * **RAM-aware residency.** Before loading, the engine checks free RAM and
//!   unloads idle models (least recently used first) instead of pushing the PC
//!   into swap, which would make generation hundreds of times slower.
//! * **Optional RAM lock** (`keep_in_ram`): weights are locked so Windows never
//!   pages them out between agent calls.
//! * **Physical-core threads** and a one-generation-at-a-time gate on CPU:
//!   llama.cpp is memory-bandwidth bound, and two generations fighting over the
//!   same cores are slower in total than running them back to back.
//! * Generation runs on its own large-stack thread, never on the async scheduler.
use crate::library::{self, LocalModel};
use crate::system;
use llama_cpp_2::context::params::LlamaContextParams;
use llama_cpp_2::llama_backend::LlamaBackend;
use llama_cpp_2::llama_batch::LlamaBatch;
use llama_cpp_2::model::params::LlamaModelParams;
use llama_cpp_2::model::{LlamaChatMessage, LlamaModel};
use llama_cpp_2::sampling::LlamaSampler;
use serde::Serialize;
use std::collections::HashMap;
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;

/// RAM always left for Windows and other programs.
const RESERVE: u64 = 1536 * 1024 * 1024;
const BATCH: usize = 512;
/// llama.cpp's tokenizer and grammar code can recurse deeply; only pages that
/// are used take memory.
const GENERATION_STACK: usize = 64 * 1024 * 1024;

struct Loaded {
    model: Arc<LlamaModel>,
    bytes: u64,
    locked: bool,
    context_size: u32,
    last_used: Instant,
    load_ms: u64,
}

pub struct Engine {
    backend: LlamaBackend,
    loaded: Mutex<HashMap<String, Loaded>>,
    /// Serialises loads so two agents never map the same file twice.
    loading: Mutex<()>,
    /// llama.cpp context creation is not thread-safe for one model.
    context_lock: Mutex<()>,
    gate: Semaphore,
    threads: i32,
}

static ENGINE: OnceLock<Result<Engine, String>> = OnceLock::new();

pub fn engine() -> Result<&'static Engine, String> {
    ENGINE
        .get_or_init(|| {
            let mut backend = LlamaBackend::init().map_err(|e| format!("Could not start the local engine: {e}"))?;
            backend.void_logs();
            Ok(Engine {
                backend,
                loaded: Mutex::new(HashMap::new()),
                loading: Mutex::new(()),
                context_lock: Mutex::new(()),
                gate: Semaphore::new(1),
                threads: system::physical_cores().clamp(1, 64) as i32,
            })
        })
        .as_ref()
        .map_err(Clone::clone)
}

#[derive(Debug, Clone)]
pub struct Request {
    pub model_id: String,
    pub system: String,
    pub user: String,
    pub max_tokens: u32,
    /// GBNF grammar (see `grammar::from_schema`): output is constrained to it.
    pub grammar: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Generation {
    pub text: String,
    /// False when the reply was cut off at the token limit.
    pub complete: bool,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    /// Time spent loading the model for this call (0 when it was already in RAM).
    pub load_ms: u64,
    pub prompt_ms: u64,
    pub generate_ms: u64,
    pub tokens_per_second: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct LoadedStatus {
    pub model_id: String,
    pub bytes: u64,
    pub locked: bool,
    pub idle_seconds: u64,
    pub in_use: bool,
    pub load_ms: u64,
}

impl Engine {
    pub fn status(&self) -> Vec<LoadedStatus> {
        self.loaded
            .lock()
            .unwrap()
            .iter()
            .map(|(id, l)| LoadedStatus {
                model_id: id.clone(),
                bytes: l.bytes,
                locked: l.locked,
                idle_seconds: l.last_used.elapsed().as_secs(),
                in_use: Arc::strong_count(&l.model) > 1,
                load_ms: l.load_ms,
            })
            .collect()
    }

    /// Unloads a model now. A generation in progress keeps its own reference
    /// and finishes; the memory is released when it ends.
    pub fn unload(&self, model_id: &str) -> bool {
        self.loaded.lock().unwrap().remove(model_id).is_some()
    }

    /// Loads (or reuses) a model; blocking.
    pub fn load(&self, model_id: &str) -> Result<(Arc<LlamaModel>, u64), String> {
        let spec = library::try_get()
            .and_then(|l| l.find(model_id))
            .ok_or("This local model is no longer in the model library.")?;
        let _one_loader = self.loading.lock().unwrap();
        {
            let mut loaded = self.loaded.lock().unwrap();
            if let Some(l) = loaded.get_mut(model_id) {
                // Reload only if the RAM lock setting changed.
                if l.locked == spec.keep_in_ram {
                    l.last_used = Instant::now();
                    l.context_size = spec.context_size;
                    return Ok((l.model.clone(), 0));
                }
                loaded.remove(model_id);
            }
        }
        if !spec.parts.iter().all(|p| p.is_file()) {
            return Err(format!(
                "The file for '{}' is missing: {}. If it is on an external drive, plug it in.",
                spec.name,
                spec.path.display()
            ));
        }
        self.make_room(&spec)?;
        let started = Instant::now();
        let params = LlamaModelParams::default()
            .with_use_mmap(true)
            .with_use_mlock(spec.keep_in_ram)
            .with_n_gpu_layers(0);
        let model = LlamaModel::load_from_file(&self.backend, &spec.path, &params)
            .map_err(|e| format!("Could not load '{}': {e}. The file may be damaged or use an architecture this engine does not support.", spec.name))?;
        let load_ms = started.elapsed().as_millis() as u64;
        let model = Arc::new(model);
        self.loaded.lock().unwrap().insert(
            spec.id.clone(),
            Loaded {
                model: model.clone(),
                bytes: spec.size_bytes,
                locked: spec.keep_in_ram,
                context_size: spec.context_size,
                last_used: Instant::now(),
                load_ms,
            },
        );
        Ok((model, load_ms))
    }

    /// Unloads idle models, least recently used first, until `spec` fits in RAM.
    fn make_room(&self, spec: &LocalModel) -> Result<(), String> {
        let need = spec.ram_estimate();
        let total = system::memory().total_bytes;
        if total > 0 && need + RESERVE > total {
            return Err(format!(
                "'{}' needs about {:.1} GB of RAM but this PC has {:.1} GB. Choose a smaller or more compressed (e.g. Q4_K_M) version of the model.",
                spec.name,
                need as f64 / 1e9,
                total as f64 / 1e9
            ));
        }
        loop {
            let available = system::memory().available_bytes;
            if total == 0 || available >= need + RESERVE {
                return Ok(());
            }
            let mut loaded = self.loaded.lock().unwrap();
            let victim = loaded
                .iter()
                .filter(|(_, l)| Arc::strong_count(&l.model) == 1)
                .min_by_key(|(_, l)| l.last_used)
                .map(|(id, _)| id.clone());
            match victim {
                Some(id) => {
                    loaded.remove(&id);
                }
                // Nothing idle to unload: load anyway only if the OS can still back the
                // weights from the file cache (mmap pages are reclaimable, unlike swap).
                None => {
                    drop(loaded);
                    if available + spec.size_bytes / 2 >= need {
                        return Ok(());
                    }
                    return Err(format!(
                        "Not enough free RAM to load '{}' ({:.1} GB needed, {:.1} GB free) while other models are busy. Close other programs or wait for running agents to finish.",
                        spec.name,
                        need as f64 / 1e9,
                        available as f64 / 1e9
                    ));
                }
            }
        }
    }

    /// One chat turn. Waits its turn at the CPU gate, then runs on its own thread.
    /// If the caller gives up (timeout, stop), generation is cancelled, and the
    /// gate stays closed until it has really ended.
    pub async fn generate(&'static self, request: Request, cancel: Arc<AtomicBool>) -> Result<Generation, String> {
        struct CancelOnDrop(Arc<AtomicBool>);
        impl Drop for CancelOnDrop {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Relaxed);
            }
        }
        let permit = self.gate.acquire().await.map_err(|_| "The local engine is shutting down.")?;
        let _guard = CancelOnDrop(cancel.clone());
        let (done, result) = tokio::sync::oneshot::channel();
        std::thread::Builder::new()
            .name("local-model".into())
            .stack_size(GENERATION_STACK)
            .spawn(move || {
                let _permit = permit;
                let _awake = system::KeepAwake::new();
                let _ = done.send(self.generate_blocking(&request, &cancel));
            })
            .map_err(|e| format!("Could not start the local engine thread: {e}"))?;
        result.await.map_err(|_| "The local engine stopped unexpectedly during generation.".to_string())?
    }

    fn generate_blocking(&self, request: &Request, cancel: &AtomicBool) -> Result<Generation, String> {
        let spec = library::try_get()
            .and_then(|l| l.find(&request.model_id))
            .ok_or("This local model is no longer in the model library.")?;
        let (model, load_ms) = self.load(&request.model_id)?;
        let prompt = chat_prompt(&model, &request.system, &request.user);
        let vocab = model.vocab();
        // The chat template already includes BOS where the model wants it.
        let tokens = vocab.tokenize(prompt.as_bytes(), false, true);
        if tokens.is_empty() {
            return Err("The prompt produced no tokens.".into());
        }
        let n_ctx = spec.context_size.max(512);
        // A reply may use whatever context the prompt leaves, keeping a small floor.
        let room = n_ctx.saturating_sub(tokens.len() as u32);
        let max_new = request.max_tokens.max(1).min(if room >= 256 { room } else { u32::MAX });
        if tokens.len() as u32 + max_new > n_ctx {
            return Err(format!(
                "The prompt is {} tokens and up to {max_new} more are requested, but '{}' is set to {n_ctx} tokens of context. Raise its context size on the Models page or shorten the task context.",
                tokens.len(),
                spec.name
            ));
        }
        let ctx_params = LlamaContextParams::default()
            .with_n_ctx(NonZeroU32::new(n_ctx))
            .with_n_batch(BATCH as u32)
            .with_n_threads(self.threads)
            .with_n_threads_batch(self.threads);
        let mut ctx = {
            let _guard = self.context_lock.lock().unwrap();
            model
                .new_context(&self.backend, ctx_params)
                .map_err(|e| format!("Could not allocate the model context ({n_ctx} tokens): {e}"))?
        };

        // Prompt evaluation in batches.
        let prompt_started = Instant::now();
        let mut batch = LlamaBatch::new(BATCH, 1);
        let last = tokens.len() - 1;
        for (chunk_index, chunk) in tokens.chunks(BATCH).enumerate() {
            batch.clear();
            for (i, token) in chunk.iter().enumerate() {
                let pos = chunk_index * BATCH + i;
                batch
                    .add(*token, pos as i32, &[0], pos == last)
                    .map_err(|e| format!("Prompt batch error: {e}"))?;
            }
            ctx.decode(&mut batch).map_err(|e| format!("Prompt evaluation failed: {e}"))?;
            if cancel.load(Ordering::Relaxed) {
                return Err("Generation cancelled.".into());
            }
        }
        let prompt_ms = prompt_started.elapsed().as_millis() as u64;

        // Greedy decoding (temperature 0), matching the cloud adapters, so runs are repeatable.
        let generate_started = Instant::now();
        // If llama.cpp rejects the grammar, generate unconstrained: the caller still
        // validates the reply (and the planner gets one repair round).
        let constrained = request
            .grammar
            .as_deref()
            .and_then(|g| LlamaSampler::grammar(&model, g, "root").ok());
        let enforce = constrained.is_some();
        let mut sampler = match constrained {
            Some(grammar) => LlamaSampler::chain_simple([grammar, LlamaSampler::greedy()]),
            None => LlamaSampler::greedy(),
        };
        let mut out = Vec::<u8>::with_capacity(max_new as usize * 4);
        let mut pos = tokens.len() as i32;
        let mut generated = 0u64;
        let mut ended = false;
        let mut logits_index = batch.n_tokens() - 1;
        while generated < max_new as u64 {
            // `sample` also accepts the token into the sampler state (grammar);
            // accepting it again would feed the grammar every token twice.
            let token = sampler.sample(&ctx, logits_index);
            if vocab.is_eog(token) {
                ended = true;
                break;
            }
            vocab.token_to_piece_into(token, &mut out, false, None);
            generated += 1;
            if cancel.load(Ordering::Relaxed) {
                return Err("Generation cancelled.".into());
            }
            batch.clear();
            batch.add(token, pos, &[0], true).map_err(|e| format!("Batch error: {e}"))?;
            pos += 1;
            logits_index = 0;
            ctx.decode(&mut batch).map_err(|e| format!("Generation failed: {e}"))?;
        }
        let generate_ms = generate_started.elapsed().as_millis() as u64;
        if let Some(l) = self.loaded.lock().unwrap().get_mut(&request.model_id) {
            l.last_used = Instant::now();
        }
        let raw = String::from_utf8_lossy(&out);
        // A constrained reply has no thinking section (and may quote the tag).
        let text = if enforce { Some(raw.trim()) } else { answer_only(&raw) }
            .ok_or_else(|| format!("'{}' used its whole {max_new}-token reply thinking and gave no answer.", spec.name))?
            .to_owned();
        if enforce && !ended {
            return Err(format!(
                "The structured reply reached the {max_new}-token limit before it was complete. Raise the context size of '{}' on the Models page, or ask for a shorter result.",
                spec.name
            ));
        }
        if text.is_empty() {
            return Err("The local model returned no text.".into());
        }
        Ok(Generation {
            complete: ended,
            text,
            prompt_tokens: tokens.len() as u64,
            completion_tokens: generated,
            load_ms,
            prompt_ms,
            generate_ms,
            tokens_per_second: if generate_ms > 0 { generated as f64 * 1000.0 / generate_ms as f64 } else { 0.0 },
        })
    }
}

/// Uses the model's own chat template; falls back to a plain format for base models.
fn chat_prompt(model: &LlamaModel, system: &str, user: &str) -> String {
    let template = model.chat_template(None).ok();
    let thinks = template.as_ref().and_then(|t| t.to_string().ok()).is_some_and(|t| t.contains("</think>"));
    let templated = template.and_then(|template| {
        let messages = [
            LlamaChatMessage::new("system".into(), system.into()).ok()?,
            LlamaChatMessage::new("user".into(), user.into()).ok()?,
        ];
        model.apply_chat_template(&template, &messages, true).ok()
    });
    let prompt = templated.unwrap_or_else(|| format!("{system}\n\nUser: {user}\nAssistant:"));
    if thinks { skip_thinking(prompt) } else { prompt }
}

/// Reasoning models write a long hidden "thinking" section first, which uses up
/// the reply on a CPU. Their templates turn it off with an empty section.
fn skip_thinking(prompt: String) -> String {
    let p = prompt.trim_end();
    if p.ends_with("</think>") {
        prompt
    } else if p.ends_with("<think>") {
        format!("{p}\n\n</think>\n\n")
    } else {
        format!("{prompt}<think>\n\n</think>\n\n")
    }
}

/// The answer without any thinking section. None = the reply ended while the
/// model was still thinking, so there is no answer.
pub fn answer_only(text: &str) -> Option<&str> {
    match text.rsplit_once("</think>") {
        Some((_, answer)) => Some(answer.trim()),
        None if text.trim_start().starts_with("<think>") => None,
        None => Some(text.trim()),
    }
}

#[cfg(test)]
mod thinking_tests {
    use super::*;
    #[test]
    fn thinking_is_turned_off_and_never_returned() {
        assert!(skip_thinking("<|im_start|>assistant\n".into()).ends_with("assistant\n<think>\n\n</think>\n\n"));
        assert_eq!(skip_thinking("a<think>\n".into()), "a<think>\n\n</think>\n\n");
        assert_eq!(answer_only("<think>plan</think>\n\nTrees grow."), Some("Trees grow."));
        assert_eq!(answer_only("Trees grow."), Some("Trees grow."));
        assert_eq!(answer_only("<think> still going"), None);
    }
}

/// Pre-reads a model file sequentially in large blocks so its pages are in the
/// OS file cache before the first agent call (useful right after a reboot).
pub fn warm(model_id: &str) -> Result<Duration, String> {
    let spec = library::try_get().and_then(|l| l.find(model_id)).ok_or("Model not found.")?;
    let started = Instant::now();
    let mut buf = vec![0u8; 8 * 1024 * 1024];
    for part in &spec.parts {
        let mut f = std::fs::File::open(part).map_err(|e| format!("Could not read {}: {e}", part.display()))?;
        while std::io::Read::read(&mut f, &mut buf).map_err(|e| e.to_string())? > 0 {}
    }
    Ok(started.elapsed())
}
