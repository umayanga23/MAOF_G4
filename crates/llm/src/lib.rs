//! Model adapters for bounded prototype steps: deterministic demo, local Ollama,
//! cloud providers (OpenAI-compatible, Anthropic, Gemini) and external agents.
pub mod discovery;
pub mod external;
pub mod local;
pub mod providers;
pub mod secrets;
