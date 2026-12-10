//! `desktop-mcp`: the desktop controller as an MCP server on stdio.
//!
//! Usage: `desktop-mcp [--data <folder>]`
//! The folder holds `policy.json` (allow/block lists, confirmation level, rate
//! limit) and `audit.jsonl`. Default: `%LOCALAPPDATA%\maof-desktop`.
fn main() {
    #[cfg(windows)]
    unsafe {
        // Physical-pixel coordinates on every monitor.
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
    }
    let args: Vec<String> = std::env::args().collect();
    let dir = args
        .iter()
        .position(|a| a == "--data")
        .and_then(|i| args.get(i + 1))
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("LOCALAPPDATA").map(|d| std::path::PathBuf::from(d).join("maof-desktop")))
        .unwrap_or_else(|| std::path::PathBuf::from("maof-desktop"));
    match desktop::Controller::open(&dir) {
        Ok(ctl) => {
            eprintln!("maof-desktop MCP server ready (data: {})", dir.display());
            desktop::mcp::serve(&ctl);
        }
        Err(e) => {
            eprintln!("Could not start: {e}");
            std::process::exit(1);
        }
    }
}
