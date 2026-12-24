//! Keyboard and mouse through `SendInput`. Key names are the standard
//! keyboard vocabulary (Ctrl, Alt, Shift, Win, F1–F24, arrows, …), not app knowledge.
//! Coordinates are physical screen pixels (the process is per-monitor DPI aware).
use crate::ToolError;
use std::time::Duration;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, SetCursorPos};

fn send(inputs: &[INPUT]) -> Result<(), ToolError> {
    let sent = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
    if sent as usize != inputs.len() {
        return Err(ToolError::new(
            "InputBlocked",
            "Windows blocked the input. The target may run as administrator (input from a normal app is not allowed there) or a secure screen is active.",
        ));
    }
    Ok(())
}
fn key(vk: VIRTUAL_KEY, up: bool) -> INPUT {
    let extended = matches!(
        vk,
        VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_HOME | VK_END | VK_PRIOR | VK_NEXT | VK_INSERT | VK_DELETE | VK_LWIN | VK_RWIN | VK_APPS
    );
    let mut flags = if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) };
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, dwFlags: flags, ..Default::default() } } }
}
fn unicode(unit: u16, up: bool) -> INPUT {
    let flags = KEYEVENTF_UNICODE | if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) };
    INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wScan: unit, dwFlags: flags, ..Default::default() } } }
}

/// Maps a key name to a virtual key.
pub fn vk(name: &str) -> Option<VIRTUAL_KEY> {
    let n = name.trim().to_lowercase();
    let named = match n.as_str() {
        "ctrl" | "control" => VK_CONTROL,
        "alt" | "menu" => VK_MENU,
        "shift" => VK_SHIFT,
        "win" | "windows" | "meta" | "super" | "cmd" => VK_LWIN,
        "enter" | "return" => VK_RETURN,
        "tab" => VK_TAB,
        "esc" | "escape" => VK_ESCAPE,
        "space" | "spacebar" => VK_SPACE,
        "backspace" | "back" => VK_BACK,
        "delete" | "del" => VK_DELETE,
        "insert" | "ins" => VK_INSERT,
        "home" => VK_HOME,
        "end" => VK_END,
        "pageup" | "pgup" => VK_PRIOR,
        "pagedown" | "pgdn" => VK_NEXT,
        "up" | "arrowup" => VK_UP,
        "down" | "arrowdown" => VK_DOWN,
        "left" | "arrowleft" => VK_LEFT,
        "right" | "arrowright" => VK_RIGHT,
        "capslock" => VK_CAPITAL,
        "printscreen" | "prtsc" => VK_SNAPSHOT,
        "apps" | "contextmenu" => VK_APPS,
        "plus" => VK_OEM_PLUS,
        "minus" => VK_OEM_MINUS,
        "comma" => VK_OEM_COMMA,
        "period" => VK_OEM_PERIOD,
        _ => VIRTUAL_KEY(0),
    };
    if named.0 != 0 {
        return Some(named);
    }
    if let Some(f) = n.strip_prefix('f').and_then(|d| d.parse::<u16>().ok()).filter(|d| (1..=24).contains(d)) {
        return Some(VIRTUAL_KEY(VK_F1.0 + f - 1));
    }
    let mut chars = n.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii_alphanumeric() => Some(VIRTUAL_KEY(c.to_ascii_uppercase() as u16)),
        (Some(c), None) => {
            // Punctuation: ask the current keyboard layout.
            let scan = unsafe { VkKeyScanW(c as u16) };
            (scan != -1).then_some(VIRTUAL_KEY((scan & 0xFF) as u16))
        }
        _ => None,
    }
}

/// Presses one chord ("Ctrl+Shift+S") or a sequence of chords separated by
/// spaces or commas ("Ctrl+K Ctrl+C").
pub fn shortcut(spec: &str) -> Result<(), ToolError> {
    let chords: Vec<&str> = spec.split([' ', ',']).filter(|s| !s.trim().is_empty()).collect();
    if chords.is_empty() {
        return Err(ToolError::new("InvalidArguments", "Give a shortcut such as Ctrl+S or Alt+Tab."));
    }
    // Every key is checked before the first one is pressed.
    let mut parsed = Vec::new();
    for chord in chords {
        let keys: Vec<VIRTUAL_KEY> = chord
            .split('+')
            .map(|k| vk(k).ok_or_else(|| ToolError::new("InvalidArguments", format!("'{k}' is not a key name, so nothing was pressed. This tool only presses keys and shortcuts; to write text use type_text."))))
            .collect::<Result<_, _>>()?;
        parsed.push(keys);
    }
    for keys in parsed {
        let mut inputs: Vec<INPUT> = keys.iter().map(|&k| key(k, false)).collect();
        inputs.extend(keys.iter().rev().map(|&k| key(k, true)));
        send(&inputs)?;
        std::thread::sleep(Duration::from_millis(60));
    }
    Ok(())
}

/// Types text as Unicode keystrokes into the focused control. Line breaks are
/// sent as Enter and tabs as Tab, so editors receive real key presses. Keys go
/// out one at a time: some editors read a Unicode key press only when they get
/// round to it, and in a burst they see the last character over and over.
pub fn type_text(text: &str) -> Result<(), ToolError> {
    for c in text.chars() {
        let mut inputs = Vec::new();
        match c {
            '\r' => continue,
            '\n' => inputs.extend([key(VK_RETURN, false), key(VK_RETURN, true)]),
            '\t' => inputs.extend([key(VK_TAB, false), key(VK_TAB, true)]),
            c => {
                let mut buf = [0u16; 2];
                for &unit in c.encode_utf16(&mut buf).iter() {
                    inputs.extend([unicode(unit, false), unicode(unit, true)]);
                }
            }
        }
        send(&inputs)?;
        std::thread::sleep(Duration::from_millis(12));
    }
    Ok(())
}

/// Deletes `count` characters before the caret.
pub fn backspace(count: usize) -> Result<(), ToolError> {
    for _ in 0..count {
        send(&[key(VK_BACK, false), key(VK_BACK, true)])?;
        std::thread::sleep(Duration::from_millis(4));
    }
    Ok(())
}

#[derive(Clone, Copy)]
#[allow(dead_code)]
pub enum Button {
    Left,
    Right,
    Middle,
}
fn mouse(flags: MOUSE_EVENT_FLAGS, data: i32) -> INPUT {
    INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi: MOUSEINPUT { mouseData: data as u32, dwFlags: flags, ..Default::default() } } }
}
pub fn move_to(x: i32, y: i32) -> Result<(), ToolError> {
    unsafe { SetCursorPos(x, y) }.map_err(|e| super::win_err("InputBlocked", e))?;
    let mut p = Default::default();
    let ok = unsafe { GetCursorPos(&mut p) }.is_ok() && p.x == x && p.y == y;
    if !ok {
        return Err(ToolError::new("InputBlocked", format!("The cursor could not be moved to ({x}, {y}); it may be outside every screen.")));
    }
    Ok(())
}
pub fn click(x: i32, y: i32, button: Button, count: u32) -> Result<(), ToolError> {
    move_to(x, y)?;
    let (down, up) = match button {
        Button::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
        Button::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
        Button::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
    };
    for _ in 0..count.clamp(1, 3) {
        send(&[mouse(down, 0), mouse(up, 0)])?;
        std::thread::sleep(Duration::from_millis(40));
    }
    Ok(())
}
/// Positive `down` scrolls content down; positive `right` scrolls right.
pub fn scroll(x: i32, y: i32, down: i32, right: i32) -> Result<(), ToolError> {
    move_to(x, y)?;
    if down != 0 {
        send(&[mouse(MOUSEEVENTF_WHEEL, -down * 120)])?;
    }
    if right != 0 {
        send(&[mouse(MOUSEEVENTF_HWHEEL, right * 120)])?;
    }
    Ok(())
}
pub fn drag(from: (i32, i32), to: (i32, i32)) -> Result<(), ToolError> {
    move_to(from.0, from.1)?;
    send(&[mouse(MOUSEEVENTF_LEFTDOWN, 0)])?;
    for i in 1..=12 {
        let x = from.0 + (to.0 - from.0) * i / 12;
        let y = from.1 + (to.1 - from.1) * i / 12;
        let _ = unsafe { SetCursorPos(x, y) };
        std::thread::sleep(Duration::from_millis(15));
    }
    send(&[mouse(MOUSEEVENTF_LEFTUP, 0)])
}
pub fn cursor() -> (i32, i32) {
    let mut p = Default::default();
    let _ = unsafe { GetCursorPos(&mut p) };
    (p.x, p.y)
}

/// Puts Unicode text on the clipboard (for paste_text).
pub fn set_clipboard(text: &str) -> Result<(), ToolError> {
    use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
    use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    use windows::Win32::System::Ole::CF_UNICODETEXT;
    let units: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let mut opened = false;
        for _ in 0..10 {
            if OpenClipboard(None).is_ok() {
                opened = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if !opened {
            return Err(ToolError::new("ClipboardBusy", "Another program is using the clipboard."));
        }
        let result = (|| -> Result<(), ToolError> {
            EmptyClipboard().map_err(|e| super::win_err("ClipboardBusy", e))?;
            let mem: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, units.len() * 2).map_err(|e| super::win_err("ClipboardBusy", e))?;
            let ptr = GlobalLock(mem) as *mut u16;
            if ptr.is_null() {
                let _ = GlobalFree(Some(mem));
                return Err(ToolError::new("ClipboardBusy", "Could not lock clipboard memory."));
            }
            std::ptr::copy_nonoverlapping(units.as_ptr(), ptr, units.len());
            let _ = GlobalUnlock(mem);
            if SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(mem.0))).is_err() {
                let _ = GlobalFree(Some(mem));
                return Err(ToolError::new("ClipboardBusy", "The clipboard did not accept the text."));
            }
            Ok(())
        })();
        let _ = CloseClipboard();
        result
    }
}

pub enum Clipboard {
    Empty,
    Text(String),
    /// Something other than text (a picture, files), or it could not be read.
    Other,
}
/// What the clipboard holds now.
pub fn clipboard_text() -> Clipboard {
    use windows::Win32::Foundation::HGLOBAL;
    use windows::Win32::System::DataExchange::{CloseClipboard, CountClipboardFormats, GetClipboardData, OpenClipboard};
    use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    use windows::Win32::System::Ole::CF_UNICODETEXT;
    unsafe {
        if CountClipboardFormats() == 0 {
            return Clipboard::Empty;
        }
        if OpenClipboard(None).is_err() {
            return Clipboard::Other;
        }
        let text = GetClipboardData(CF_UNICODETEXT.0 as u32).ok().and_then(|h| {
            let mem = HGLOBAL(h.0);
            let ptr = GlobalLock(mem) as *const u16;
            if ptr.is_null() {
                return None;
            }
            let units = std::slice::from_raw_parts(ptr, GlobalSize(mem) / 2);
            let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
            let s = String::from_utf16_lossy(&units[..end]);
            let _ = GlobalUnlock(mem);
            Some(s)
        });
        let _ = CloseClipboard();
        text.map_or(Clipboard::Other, Clipboard::Text)
    }
}
