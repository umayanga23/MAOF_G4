//! Local desktop service. Tauri commands and the integration harness share it.
//! No network REST server or multi-user authentication is enabled.
pub mod agent_tools;
pub mod availability;
pub mod desktop;
pub mod providers;
