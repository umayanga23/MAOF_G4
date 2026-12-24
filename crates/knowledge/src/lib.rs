//! Finding information for agents: the user's own files and the live web.
//! Files are read and indexed on this PC; nothing about them is sent anywhere.
pub mod cache;
pub mod extract;
pub mod library;
pub mod passages;
pub mod web;

pub use library::Library;

pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}
