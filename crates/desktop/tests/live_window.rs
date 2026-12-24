//! End-to-end test against a real window this test creates (no other app is
//! touched and no keyboard input is sent, so it cannot type into your apps).
#![cfg(windows)]
use desktop::Controller;
use serde_json::{json, Value};
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetStockObject, HBRUSH, WHITE_BRUSH};
use windows::Win32::UI::WindowsAndMessaging::*;

unsafe extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if m == WM_DESTROY {
        PostQuitMessage(0);
        return LRESULT(0);
    }
    DefWindowProcW(h, m, w, l)
}

fn open_window(title: &'static str) {
    std::thread::spawn(move || unsafe {
        let class = w!("MaofDesktopTestWindow");
        let wc = WNDCLASSW { lpfnWndProc: Some(proc), lpszClassName: class, hbrBackground: HBRUSH(GetStockObject(WHITE_BRUSH).0), ..Default::default() };
        RegisterClassW(&wc);
        let (menu, file) = (CreateMenu().unwrap(), CreatePopupMenu().unwrap());
        AppendMenuW(file, MF_STRING, 1, w!("Nothing")).unwrap();
        AppendMenuW(menu, MF_POPUP, file.0 as usize, w!("&File")).unwrap();
        let title_w: Vec<u16> = title.encode_utf16().chain([0]).collect();
        let hwnd = CreateWindowExW(Default::default(), class, windows::core::PCWSTR(title_w.as_ptr()), WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            100, 100, 700, 400, None, Some(menu), None, None).unwrap();
        CreateWindowExW(Default::default(), w!("EDIT"), w!("MAOF OCR CHECK 4821"), WS_CHILD | WS_VISIBLE | WS_BORDER | WINDOW_STYLE(ES_MULTILINE as u32),
            20, 20, 640, 300, Some(hwnd), None, None, None).unwrap();
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    });
}

/// Types with real keystrokes, so it takes the keyboard for a few seconds.
/// Run it on purpose: cargo test -p desktop --test live_window -- --ignored
#[test]
#[ignore = "takes over the keyboard"]
fn typed_text_reaches_the_text_area_not_the_menu() {
    let title: &'static str = Box::leak(format!("MAOF typing test {}", std::process::id()).into_boxed_str());
    open_window(title);
    let dir = std::env::temp_dir().join(format!("maof-desktop-typing-{}", std::process::id()));
    let c = Controller::open(&dir).unwrap();
    let found = ok(c.call("test", "wait_for_window", &json!({"title": title, "timeout_ms": 5000}), false));
    let win = found["window"]["window"].as_str().unwrap().to_owned();
    // From the background, as an agent finds it; no field has focus yet.
    ok(c.call("test", "minimize_window", &json!({"window": win}), false));
    let typed = ok(c.call("test", "type_text", &json!({"window": win, "text": "first 5000 "}), false));
    assert_eq!(typed["verified"], true, "{typed}");
    // An active menu bar must not swallow the text.
    ok(c.call("test", "send_shortcut", &json!({"window": win, "shortcut": "Alt"}), false));
    let typed = ok(c.call("test", "type_text", &json!({"window": win, "text": "then 6000"}), false));
    assert_eq!(typed["verified"], true, "{typed}");
    ok(c.call("test", "close_window", &json!({"window": win}), true));
}

fn ok(r: desktop::Reply) -> Value {
    assert!(r.success, "{:?}", r.error);
    r.data.unwrap()
}

#[test]
fn drives_a_real_window_end_to_end() {
    let title: &'static str = Box::leak(format!("MAOF desktop test {}", std::process::id()).into_boxed_str());
    open_window(title);
    let dir = std::env::temp_dir().join(format!("maof-desktop-live-{}", std::process::id()));
    let c = Controller::open(&dir).unwrap();

    let found = ok(c.call("test", "wait_for_window", &json!({"title": title, "timeout_ms": 5000}), false));
    let win = found["window"]["window"].as_str().unwrap().to_owned();
    assert_eq!(found["window"]["title"], title);

    // UI Automation: find the edit control, replace its text, read it back.
    let edits = ok(c.call("test", "find_element", &json!({"window": win, "control_type": "Edit"}), false));
    let edit = edits["elements"][0]["element"].as_str().expect("edit control").to_owned();
    let replaced = ok(c.call("test", "replace_text", &json!({"element": edit, "text": "Written by UI Automation 77"}), false));
    assert_eq!(replaced["verified"], true, "{replaced}");
    let read = ok(c.call("test", "read_element_text", &json!({"element": edit}), false));
    assert_eq!(read["text"], "Written by UI Automation 77");
    let tree = ok(c.call("test", "get_ui_tree", &json!({"window": win, "max_depth": 3}), false));
    assert!(tree["nodes"].as_u64().unwrap() >= 2);

    // Window state changes are verified by reading the state back.
    assert_eq!(ok(c.call("test", "minimize_window", &json!({"window": win}), false))["verified"], true);
    assert_eq!(ok(c.call("test", "restore_window", &json!({"window": win}), false))["verified"], true);
    assert_eq!(ok(c.call("test", "move_window", &json!({"window": win, "x": 120, "y": 140}), false))["verified"], true);

    // Capture + built-in OCR read the text drawn in the window.
    let shot = ok(c.call("test", "capture_window", &json!({"window": win}), false));
    assert!(std::path::Path::new(shot["path"].as_str().unwrap()).exists());
    let ocr = c.call("test", "read_screen_text", &json!({"window": win}), false);
    if ocr.success {
        let text = ocr.data.unwrap()["text"].as_str().unwrap_or_default().to_lowercase();
        assert!(text.contains("automation"), "OCR read: {text}");
    } else {
        // No OCR language pack installed is an environment limit, reported as such.
        assert_eq!(ocr.error.unwrap().code, "OcrUnavailable");
    }

    // Vision: a view maps image pixels back onto the window's screen area.
    let view = ok(c.call("test", "look_at_screen", &json!({"window": win}), false));
    assert!(std::path::Path::new(view["image"].as_str().unwrap()).exists());
    assert!(view["image_width"].as_i64().unwrap() <= 1280);
    let area = &view["screen_area"];
    let clicked = ok(c.call("test", "click_in_view", &json!({"view_id": view["view_id"], "x": 0, "y": 0}), false));
    let p = &clicked["clicked_screen_point"];
    assert!((p["x"].as_i64().unwrap() - area["x"].as_i64().unwrap()).abs() <= 2, "{clicked} vs {area}");
    let outside = c.call("test", "click_in_view", &json!({"view_id": view["view_id"], "x": 99999, "y": 0}), false);
    assert_eq!(outside.error.unwrap().code, "InvalidArgument");
    let bogus = c.call("test", "click_in_view", &json!({"view_id": "../policy", "x": 1, "y": 1}), false);
    assert_eq!(bogus.error.unwrap().code, "InvalidArgument");

    // Destructive: refused without confirmation, then done and verified.
    let refused = c.call("test", "close_window", &json!({"window": win}), false);
    assert_eq!(refused.error.unwrap().code, "ConfirmationRequired");
    assert_eq!(ok(c.call("test", "close_window", &json!({"window": win}), true))["verified"], true);
    assert_eq!(c.call("test", "find_window", &json!({"query": title}), false).error.unwrap().code, "WindowNotFound");

    // Policy and audit.
    let mut p = c.policy();
    p.blocked_apps = vec!["desktop".into(), "live_window".into()];
    c.set_policy(p).unwrap();
    let audit = std::fs::read_to_string(c.audit_path()).unwrap();
    assert!(audit.lines().count() >= 10);
    assert!(!audit.contains("Written by UI Automation"), "typed text must not be logged");
}
