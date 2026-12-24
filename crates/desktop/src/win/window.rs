//! Top-level windows: enumerate, resolve a target, and change window state.
//! A target is given as a window handle ("0x1A2B" or decimal), or as text that
//! matches part of a window title or process name. Nothing is app-specific.
use super::{from_wide, process};
use crate::ToolError;
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Debug, Clone)]
pub struct Win {
    pub hwnd: HWND,
    pub title: String,
    pub class: String,
    pub pid: u32,
    pub process: String,
    pub rect: RECT,
    pub minimized: bool,
    pub maximized: bool,
    pub foreground: bool,
}
impl Win {
    pub fn id(&self) -> String {
        handle_id(self.hwnd)
    }
    pub fn json(&self) -> Value {
        json!({
            "window": self.id(),
            "title": self.title,
            "class_name": self.class,
            "process_id": self.pid,
            "process": self.process,
            "rect": rect_json(&self.rect),
            "minimized": self.minimized,
            "maximized": self.maximized,
            "foreground": self.foreground,
        })
    }
}
pub fn handle_id(hwnd: HWND) -> String {
    format!("0x{:X}", hwnd.0 as usize)
}
pub fn rect_json(r: &RECT) -> Value {
    json!({"x": r.left, "y": r.top, "width": r.right - r.left, "height": r.bottom - r.top})
}

fn text(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let n = GetWindowTextW(hwnd, &mut buf);
        from_wide(&buf[..n.max(0) as usize])
    }
}
fn class(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    from_wide(&buf[..n.max(0) as usize])
}
fn cloaked(hwnd: HWND) -> bool {
    let mut value = 0u32;
    unsafe {
        DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut value as *mut u32 as *mut _, 4).is_ok() && value != 0
    }
}

pub fn info(hwnd: HWND, names: &process::Names) -> Option<Win> {
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let mut rect = RECT::default();
        let _ = GetWindowRect(hwnd, &mut rect);
        Some(Win {
            hwnd,
            title: text(hwnd),
            class: class(hwnd),
            pid,
            process: names.name(pid),
            rect,
            minimized: IsIconic(hwnd).as_bool(),
            maximized: IsZoomed(hwnd).as_bool(),
            foreground: GetForegroundWindow() == hwnd,
        })
    }
}

/// Visible, titled, un-owned top-level windows in Z order (front first): what
/// a person would call "the open windows".
pub fn list() -> Vec<Win> {
    unsafe extern "system" fn collect(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let out = &mut *(lparam.0 as *mut Vec<HWND>);
        out.push(hwnd);
        BOOL(1)
    }
    let mut all: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM(&mut all as *mut _ as isize));
    }
    let names = process::Names::load();
    all.into_iter()
        .filter(|&h| unsafe {
            IsWindowVisible(h).as_bool()
                && GetWindow(h, GW_OWNER).map_or(true, |o| o.0.is_null())
                && (GetWindowLongW(h, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0) == 0
                && GetWindowTextLengthW(h) > 0
                && !cloaked(h)
        })
        .filter_map(|h| info(h, &names))
        .collect()
}

pub fn parse_handle(s: &str) -> Option<HWND> {
    let s = s.trim();
    let n = if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        usize::from_str_radix(hex, 16).ok()?
    } else {
        s.parse::<usize>().ok()?
    };
    Some(HWND(n as *mut _))
}

/// Resolves a window target. Exact handle first; otherwise the front-most
/// window whose title or process name contains the text (case-insensitive).
pub fn resolve(target: &str) -> Result<Win, ToolError> {
    if target.trim().is_empty() {
        return Err(ToolError::new("InvalidArguments", "Give a window handle, or part of its title or process name."));
    }
    if let Some(hwnd) = parse_handle(target) {
        return info(hwnd, &process::Names::load())
            .ok_or_else(|| ToolError::new("WindowNotFound", format!("Window {target} no longer exists.")));
    }
    let needle = target.to_lowercase();
    let windows = list();
    windows
        .iter()
        .find(|w| w.title.to_lowercase() == needle)
        // An app's own name comes before titles that merely contain it.
        .or_else(|| windows.iter().find(|w| w.process.to_lowercase().trim_end_matches(".exe") == needle.trim_end_matches(".exe")))
        .or_else(|| windows.iter().find(|w| w.title.to_lowercase().contains(&needle)))
        .or_else(|| windows.iter().find(|w| w.process.to_lowercase().contains(&needle)))
        .cloned()
        .ok_or_else(|| ToolError::new("WindowNotFound", format!("No open window matches '{target}'. Use list_windows to see what is open.")))
}

/// Checks the target app against the policy.
pub fn allowed(w: &Win, policy: &crate::Policy) -> Result<(), ToolError> {
    let exe = process::exe_path(w.pid).unwrap_or_default();
    policy
        .allows(&[&w.process, &exe, &w.title])
        .map_err(|m| ToolError::new("PolicyDenied", m))
}

/// Brings a window to the front. Windows restricts focus stealing, so this
/// attaches to the foreground thread's input queue and taps a key first. The
/// key is one no app reacts to: tapping Alt would put the focus in a menu bar.
/// If Windows still refuses, minimizing and restoring the window activates it.
pub fn focus(hwnd: HWND) -> bool {
    if unsafe { GetForegroundWindow() } == hwnd {
        return true;
    }
    if try_focus(hwnd) || try_focus(hwnd) {
        return true;
    }
    unsafe {
        let maximized = IsZoomed(hwnd).as_bool();
        let _ = ShowWindow(hwnd, SW_MINIMIZE);
        std::thread::sleep(Duration::from_millis(250));
        let _ = ShowWindow(hwnd, if maximized { SW_SHOWMAXIMIZED } else { SW_RESTORE });
    }
    try_focus(hwnd)
}

fn try_focus(hwnd: HWND) -> bool {
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let fg = GetForegroundWindow();
        let fg_thread = GetWindowThreadProcessId(fg, None);
        let me = GetCurrentThreadId();
        let attached = fg_thread != 0 && fg_thread != me && AttachThreadInput(me, fg_thread, true).as_bool();
        const UNASSIGNED: VIRTUAL_KEY = VIRTUAL_KEY(0xE8);
        let tap = |flags| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: UNASSIGNED, dwFlags: flags, ..Default::default() } },
        };
        SendInput(&[tap(Default::default()), tap(KEYEVENTF_KEYUP)], std::mem::size_of::<INPUT>() as i32);
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        if attached {
            let _ = AttachThreadInput(me, fg_thread, false);
        }
        wait_until(Duration::from_millis(1500), || GetForegroundWindow() == hwnd)
    }
}

pub fn wait_until(limit: Duration, mut ok: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    loop {
        if ok() {
            return true;
        }
        if start.elapsed() >= limit {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

pub enum Change {
    Minimize,
    Maximize,
    Restore,
    Close,
    Move { x: i32, y: i32 },
    Resize { width: i32, height: i32 },
}

/// Applies a change and verifies it by reading the window state back.
pub fn change(w: &Win, what: Change) -> Result<Value, ToolError> {
    let hwnd = w.hwnd;
    let verified = unsafe {
        match what {
            Change::Minimize => {
                let _ = ShowWindow(hwnd, SW_MINIMIZE);
                wait_until(Duration::from_secs(2), || IsIconic(hwnd).as_bool())
            }
            Change::Maximize => {
                let _ = ShowWindow(hwnd, SW_MAXIMIZE);
                wait_until(Duration::from_secs(2), || IsZoomed(hwnd).as_bool())
            }
            Change::Restore => {
                let _ = ShowWindow(hwnd, SW_RESTORE);
                wait_until(Duration::from_secs(2), || !IsIconic(hwnd).as_bool() && !IsZoomed(hwnd).as_bool())
            }
            Change::Close => {
                PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0))
                    .map_err(|e| super::win_err("AccessDenied", e))?;
                // An app may ask to save first; then the window stays and a dialog appears.
                wait_until(Duration::from_secs(3), || !IsWindow(Some(hwnd)).as_bool() || !IsWindowVisible(hwnd).as_bool())
            }
            Change::Move { x, y } => {
                SetWindowPos(hwnd, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE)
                    .map_err(|e| super::win_err("AccessDenied", e))?;
                wait_until(Duration::from_secs(1), || {
                    let mut r = RECT::default();
                    GetWindowRect(hwnd, &mut r).is_ok() && r.left == x && r.top == y
                })
            }
            Change::Resize { width, height } => {
                SetWindowPos(hwnd, None, 0, 0, width, height, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE)
                    .map_err(|e| super::win_err("AccessDenied", e))?;
                wait_until(Duration::from_secs(1), || {
                    let mut r = RECT::default();
                    GetWindowRect(hwnd, &mut r).is_ok() && r.right - r.left == width && r.bottom - r.top == height
                })
            }
        }
    };
    let after = info(hwnd, &process::Names::load());
    let mut out = json!({"verified": verified, "window": w.id()});
    match after {
        Some(a) => out["state"] = a.json(),
        None => out["state"] = json!({"closed": true}),
    }
    if !verified {
        out["hint"] = json!("The window did not reach the requested state. Some apps refuse (e.g. fixed-size windows), ask a question first (e.g. save changes), or run as administrator.");
    }
    Ok(out)
}
