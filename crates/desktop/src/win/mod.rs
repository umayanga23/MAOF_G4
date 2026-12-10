//! Windows implementation. All `unsafe` FFI lives under this module.
pub mod apps;
pub mod capture;
pub mod input;
pub mod process;
pub mod uia;
pub mod window;

use crate::ToolError;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

/// COM for this thread (UI Automation, Shell, WinRT). Safe to call repeatedly.
pub fn com() {
    thread_local!(static INIT: () = unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    });
    INIT.with(|_| {});
}

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}
pub fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}
pub fn win_err(code: &str, e: windows::core::Error) -> ToolError {
    let message = e.message();
    ToolError::new(code, if message.is_empty() { format!("{e}") } else { message.to_string() })
}
