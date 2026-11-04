//! Local SQLite workspace store (`workspace.db`) with a workspace lock, change-only
//! transactions and an append-only event log. Older `workspace.json` checkpoints are imported once.
pub mod checkpoint;
