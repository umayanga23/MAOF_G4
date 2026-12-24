//! The tool catalog: name, description, risk, JSON Schema and handler for
//! every desktop capability. Descriptions are written for models: they say
//! what the tool does, what it returns and how to verify.
use crate::{Outcome, Policy, ToolError};
use domain::prototype::ToolRisk;
use serde_json::{json, Value};
use std::path::PathBuf;

pub struct Ctx<'a> {
    pub policy: &'a Policy,
    pub captures: PathBuf,
}
pub struct Tool {
    pub name: &'static str,
    pub description: &'static str,
    pub risk: ToolRisk,
    pub schema: fn() -> Value,
    pub handler: fn(&Value, &Ctx) -> Outcome,
}

// ---- argument helpers

fn s<'a>(a: &'a Value, k: &str) -> Option<&'a str> {
    a.get(k).and_then(Value::as_str).map(str::trim).filter(|v| !v.is_empty())
}
fn need<'a>(a: &'a Value, k: &str) -> Result<&'a str, ToolError> {
    s(a, k).ok_or_else(|| ToolError::new("InvalidArguments", format!("'{k}' is required.")))
}
fn text<'a>(a: &'a Value, k: &str) -> Result<&'a str, ToolError> {
    a.get(k).and_then(Value::as_str).ok_or_else(|| ToolError::new("InvalidArguments", format!("'{k}' is required.")))
}
fn int(a: &Value, k: &str) -> Option<i64> {
    a.get(k).and_then(Value::as_i64)
}
fn need_int(a: &Value, k: &str) -> Result<i32, ToolError> {
    int(a, k).map(|v| v as i32).ok_or_else(|| ToolError::new("InvalidArguments", format!("'{k}' (integer) is required.")))
}
fn limit(a: &Value, default: usize, max: usize) -> usize {
    int(a, "limit").map_or(default, |v| v.clamp(1, max as i64) as usize)
}
fn ms(a: &Value, k: &str, default: u64, max: u64) -> std::time::Duration {
    std::time::Duration::from_millis(int(a, k).map_or(default, |v| v.clamp(0, max as i64) as u64))
}

// ---- schema helpers (kept to the subset the local grammar converter supports)

fn str_p(d: &str) -> Value {
    json!({"type": "string", "description": d})
}
fn int_p(d: &str) -> Value {
    json!({"type": "integer", "description": d})
}
fn obj(props: &[(&str, Value)], required: &[&str]) -> Value {
    let mut p = serde_json::Map::new();
    for (k, v) in props {
        p.insert((*k).into(), v.clone());
    }
    json!({"type": "object", "properties": p, "required": required})
}
fn none() -> Value {
    json!({"type": "object", "properties": {}, "required": []})
}
fn window_p() -> Value {
    str_p("Window handle from list_windows (e.g. \"0x1A2B\"), or part of the window title or process name.")
}
fn element_p() -> Value {
    str_p("Element ID from find_element or get_ui_tree (e.g. \"0x1A2B/0/3\").")
}
fn w_only() -> Value {
    obj(&[("window", window_p())], &["window"])
}
fn e_only() -> Value {
    obj(&[("element", element_p())], &["element"])
}
fn xy() -> Value {
    obj(&[("x", int_p("Screen X in pixels.")), ("y", int_p("Screen Y in pixels."))], &["x", "y"])
}
fn criteria_schema(extra: &[(&str, Value)]) -> Value {
    let mut props = vec![
        ("window", window_p()),
        ("name", str_p("Exact accessible name (case-insensitive).")),
        ("name_contains", str_p("Part of the accessible name, or empty for any.")),
        ("automation_id", str_p("Exact UI Automation AutomationId.")),
        ("control_type", str_p("UIA control type, e.g. Button, Edit, Document, MenuItem, ListItem, CheckBox; or empty for any.")),
        ("class_name", str_p("Exact class name.")),
    ];
    props.extend(extra.iter().cloned());
    let mut schema = obj(&props, &["window"]);
    // Agents only fill the arguments they are asked for: without these two a
    // search could never say what it is looking for.
    schema["x-agent-required"] = json!(["window", "control_type", "name_contains"]);
    schema
}

/// Capability group of a tool, so agents can be given a subset
/// ("apps", "processes", "windows", "ui", "keyboard", "mouse", "screen", "observe").
pub fn group(name: &str) -> &'static str {
    const SCREEN: [&str; 4] = ["read_screen_text", "find_text_on_screen", "click_text", "list_monitors"];
    const MOUSE: [&str; 7] = ["move_mouse", "hover", "left_click", "right_click", "double_click", "drag_and_drop", "scroll"];
    const KEYBOARD: [&str; 6] = ["type_text", "paste_text", "replace_text", "clear_text", "send_shortcut", "send_keystrokes"];
    if name == "look_at_screen" || name == "click_in_view" {
        "vision"
    } else if SCREEN.contains(&name) || name.starts_with("capture_") {
        "screen"
    } else if MOUSE.contains(&name) {
        "mouse"
    } else if KEYBOARD.contains(&name) {
        "keyboard"
    } else if name.starts_with("observe_") {
        "observe"
    } else if name.contains("application") {
        "apps"
    } else if name.contains("process") {
        "processes"
    } else if name.contains("window") {
        "windows"
    } else {
        "ui"
    }
}

#[cfg(not(windows))]
pub fn tools() -> &'static [Tool] {
    &[]
}

#[cfg(windows)]
pub fn tools() -> &'static [Tool] {
    use crate::win::{apps, capture, input, process, uia, window};
    use domain::prototype::ToolRisk::{Act, Destructive, Observe};

    fn win(a: &Value, c: &Ctx) -> Result<window::Win, ToolError> {
        let w = window::resolve(need(a, "window")?)?;
        window::allowed(&w, c.policy)?;
        Ok(w)
    }
    fn criteria(a: &Value) -> uia::Criteria {
        uia::Criteria {
            name: s(a, "name").map(Into::into),
            name_contains: s(a, "name_contains").map(Into::into),
            automation_id: s(a, "automation_id").map(Into::into),
            control_type: s(a, "control_type").map(Into::into),
            class_name: s(a, "class_name").map(Into::into),
        }
    }
    fn proc_allowed(target: &str, c: &Ctx) -> Result<u32, ToolError> {
        let (pid, name, exe, _) = process::resolve(target)?;
        c.policy.allows(&[&name, exe.as_deref().unwrap_or("")]).map_err(|m| ToolError::new("PolicyDenied", m))?;
        Ok(pid)
    }
    fn focus_if(a: &Value, c: &Ctx) -> Result<Option<bool>, ToolError> {
        match s(a, "window") {
            Some(_) => {
                let w = win(a, c)?;
                Ok(Some(window::focus(w.hwnd)))
            }
            None => Ok(None),
        }
    }
    /// Focuses the window text is meant for. Typing never goes ahead when that
    /// window could not be brought to the front: it would land somewhere else.
    fn typing_window(a: &Value, c: &Ctx) -> Result<(), ToolError> {
        match focus_if(a, c)? {
            Some(false) => Err(ToolError::new("FocusFailed", "The window could not be brought to the front, so nothing was typed. Try focus_window, then try again.")),
            Some(true) => uia::ready_to_type(&win(a, c)?),
            None => Ok(()),
        }
    }
    /// Marks arguments that agents must always give (see the agent tool loop).
    fn for_agents(mut schema: Value, names: &[&str]) -> Value {
        schema["x-agent-required"] = json!(names);
        schema
    }
    fn shot(a: &Value, c: &Ctx) -> Result<capture::Shot, ToolError> {
        if s(a, "window").is_some() {
            capture::window(&win(a, c)?)
        } else if int(a, "width").is_some() {
            capture::region(need_int(a, "x")?, need_int(a, "y")?, need_int(a, "width")?, need_int(a, "height")?)
        } else {
            capture::screen()
        }
    }
    fn mouse_after(x: i32, y: i32) -> Value {
        let (cx, cy) = input::cursor();
        json!({"verified": cx == x && cy == y, "cursor": {"x": cx, "y": cy}, "note": "Pointer input was delivered; check the effect with observe_window or OCR."})
    }
    fn wait_window(a: &Value) -> Outcome {
        let q = need(a, "title")?.to_lowercase();
        let timeout = ms(a, "timeout_ms", 10_000, 120_000);
        let mut hit = None;
        let ok = window::wait_until(timeout, || {
            hit = window::list().into_iter().find(|w| w.title.to_lowercase().contains(&q) || w.process.to_lowercase().contains(&q));
            hit.is_some()
        });
        match hit {
            Some(w) if ok => Ok(json!({"verified": true, "window": w.json()})),
            _ => Err(ToolError::new("Timeout", format!("No window matching '{q}' appeared in time."))),
        }
    }

    static TOOLS: std::sync::OnceLock<Vec<Tool>> = std::sync::OnceLock::new();
    TOOLS.get_or_init(|| vec![
        // ---------------- applications
        Tool { name: "list_installed_applications", risk: Observe,
            description: "List installed applications found on this PC (Start menu apps including Store apps, and installed programs). Returns application IDs usable with launch_application. The list is long and may be shortened; to find one app by name, use search_applications instead.",
            schema: || obj(&[("limit", int_p("Maximum results (default 200)."))], &[]),
            handler: |a, _| Ok(apps::list(limit(a, 200, 2000))) },
        Tool { name: "search_applications", risk: Observe,
            description: "Find installed applications by name (best matches first) and any open windows that match. Use before launch_application.",
            schema: || obj(&[("query", str_p("Part of the application name.")), ("limit", int_p("Maximum results (default 10)."))], &["query"]),
            handler: |a, _| apps::search(need(a, "query")?, limit(a, 10, 100)) },
        Tool { name: "launch_application", risk: Act,
            description: "Start an application by its application ID (from search) or by name. Waits for its window and returns it; verified=true when a new or newly focused window appeared.",
            schema: || obj(&[("application", str_p("Application ID or name.")), ("timeout_ms", int_p("How long to wait for a window (default 15000)."))], &["application"]),
            handler: |a, c| apps::launch(need(a, "application")?, ms(a, "timeout_ms", 15_000, 120_000), c.policy) },
        Tool { name: "terminate_application", risk: Destructive,
            description: "Force-quit an application's main process (unsaved work is lost). Prefer close_window, which lets the app ask to save.",
            schema: || obj(&[("application", str_p("Process name or process ID."))], &["application"]),
            handler: |a, c| process::kill(proc_allowed(need(a, "application")?, c)?) },
        Tool { name: "restart_application", risk: Destructive,
            description: "Force-quit an application and start it again with the same command line.",
            schema: || obj(&[("application", str_p("Process name or process ID."))], &["application"]),
            handler: |a, c| { proc_allowed(need(a, "application")?, c)?; process::restart(need(a, "application")?) } },
        // ---------------- processes
        Tool { name: "list_processes", risk: Observe,
            description: "List running processes (largest memory first) with ID, name, executable, memory and CPU.",
            schema: || obj(&[("filter", str_p("Only processes whose name or path contains this.")), ("limit", int_p("Maximum results (default 50)."))], &[]),
            handler: |a, _| Ok(process::list(s(a, "filter"), limit(a, 50, 1000))) },
        Tool { name: "get_process_info", risk: Observe,
            description: "Details of one process (by ID or name), including its command line and its open windows.",
            schema: || obj(&[("process", str_p("Process ID or name."))], &["process"]),
            handler: |a, _| process::info(need(a, "process")?) },
        Tool { name: "kill_process", risk: Destructive,
            description: "Terminate a process immediately (unsaved work is lost). Verified when the process is gone.",
            schema: || obj(&[("process", str_p("Process ID or name."))], &["process"]),
            handler: |a, c| process::kill(proc_allowed(need(a, "process")?, c)?) },
        Tool { name: "restart_process", risk: Destructive,
            description: "Terminate a process and start it again with the same executable and arguments.",
            schema: || obj(&[("process", str_p("Process ID or name."))], &["process"]),
            handler: |a, c| { proc_allowed(need(a, "process")?, c)?; process::restart(need(a, "process")?) } },
        Tool { name: "monitor_process", risk: Observe,
            description: "Sample a process's CPU and memory several times over a short period, and report whether it is still running.",
            schema: || obj(&[("process", str_p("Process ID or name.")), ("duration_ms", int_p("Sampling time (default 3000, max 30000)."))], &["process"]),
            handler: |a, _| {
                let target = need(a, "process")?;
                let total = ms(a, "duration_ms", 3000, 30_000);
                let mut samples = Vec::new();
                let start = std::time::Instant::now();
                while start.elapsed() < total {
                    match process::info(target) {
                        Ok(v) => samples.push(json!({"t_ms": start.elapsed().as_millis() as u64, "cpu_percent": v["cpu_percent"], "memory_mb": v["memory_mb"]})),
                        Err(_) => return Ok(json!({"running": false, "samples": samples})),
                    }
                    std::thread::sleep(total / 5);
                }
                Ok(json!({"running": true, "samples": samples}))
            } },
        // ---------------- windows
        Tool { name: "list_windows", risk: Observe,
            description: "List open application windows, front-most first: handle, title, process, position, state.",
            schema: none, handler: |_, _| Ok(json!({"windows": window::list().iter().map(|w| w.json()).collect::<Vec<_>>()})) },
        Tool { name: "find_window", risk: Observe,
            description: "Find the open window that best matches a title or process name.",
            schema: || obj(&[("query", str_p("Part of the title or process name, or a window handle."))], &["query"]),
            handler: |a, _| Ok(window::resolve(need(a, "query")?)?.json()) },
        Tool { name: "wait_for_window", risk: Observe,
            description: "Wait until a window whose title or process name contains the text is open.",
            schema: || obj(&[("title", str_p("Text to look for.")), ("timeout_ms", int_p("Default 10000."))], &["title"]),
            handler: |a, _| wait_window(a) },
        Tool { name: "focus_window", risk: Act,
            description: "Bring a window to the front and give it keyboard focus. Verified when it is the foreground window.",
            schema: w_only, handler: |a, c| { let w = win(a, c)?; let ok = window::focus(w.hwnd); Ok(json!({"verified": ok, "window": w.id()})) } },
        Tool { name: "activate_window", risk: Act,
            description: "Same as focus_window (restore if minimized, bring to front, focus).",
            schema: w_only, handler: |a, c| { let w = win(a, c)?; let ok = window::focus(w.hwnd); Ok(json!({"verified": ok, "window": w.id()})) } },
        Tool { name: "minimize_window", risk: Act, description: "Minimize a window.", schema: w_only,
            handler: |a, c| window::change(&win(a, c)?, window::Change::Minimize) },
        Tool { name: "maximize_window", risk: Act, description: "Maximize a window.", schema: w_only,
            handler: |a, c| window::change(&win(a, c)?, window::Change::Maximize) },
        Tool { name: "restore_window", risk: Act, description: "Restore a minimized or maximized window.", schema: w_only,
            handler: |a, c| window::change(&win(a, c)?, window::Change::Restore) },
        Tool { name: "move_window", risk: Act, description: "Move a window's top-left corner to screen coordinates.",
            schema: || obj(&[("window", window_p()), ("x", int_p("Left.")), ("y", int_p("Top."))], &["window", "x", "y"]),
            handler: |a, c| window::change(&win(a, c)?, window::Change::Move { x: need_int(a, "x")?, y: need_int(a, "y")? }) },
        Tool { name: "resize_window", risk: Act, description: "Resize a window.",
            schema: || obj(&[("window", window_p()), ("width", int_p("Width in pixels.")), ("height", int_p("Height in pixels."))], &["window", "width", "height"]),
            handler: |a, c| window::change(&win(a, c)?, window::Change::Resize { width: need_int(a, "width")?, height: need_int(a, "height")? }) },
        Tool { name: "close_window", risk: Destructive,
            description: "Ask a window to close (like clicking X). The app may show a save dialog instead; check the result.",
            schema: w_only, handler: |a, c| window::change(&win(a, c)?, window::Change::Close) },
        // ---------------- UI Automation
        Tool { name: "get_ui_tree", risk: Observe,
            description: "The window's controls as a tree: element ID, type, name, automation_id, position, available actions (patterns) and current value. Use element IDs with the element tools.",
            schema: || obj(&[("window", window_p()), ("max_depth", int_p("Default 6, max 25.")), ("max_nodes", int_p("Default 300, max 3000."))], &["window"]),
            handler: |a, c| uia::tree(need(a, "window")?, int(a, "max_depth").map_or(6, |v| v.clamp(1, 25) as usize), int(a, "max_nodes").map_or(300, |v| v.clamp(10, 3000) as usize), c.policy) },
        Tool { name: "find_ui_elements", risk: Observe,
            description: "Flat list of the window's actionable controls (buttons, fields, menu items, list items…) with their IDs and actions.",
            schema: || obj(&[("window", window_p()), ("limit", int_p("Default 100."))], &["window"]),
            handler: |a, c| {
                let t = uia::tree(need(a, "window")?, 25, 3000, c.policy)?;
                let mut out = Vec::new();
                fn walk(v: &Value, out: &mut Vec<Value>, max: usize) {
                    if out.len() >= max { return; }
                    if v["patterns"].as_array().is_some_and(|p| !p.is_empty()) {
                        let mut e = v.clone();
                        e.as_object_mut().map(|o| o.remove("children"));
                        out.push(e);
                    }
                    for ch in v["children"].as_array().into_iter().flatten() { walk(ch, out, max); }
                }
                walk(&t["tree"], &mut out, limit(a, 100, 1000));
                Ok(json!({"window": t["window"], "elements": out}))
            } },
        Tool { name: "find_element", risk: Observe,
            description: "Search a window for controls matching the criteria, leaving unused ones empty, e.g. control_type Edit or Document for text fields (name, name_contains, automation_id, control_type, class_name). Returns matching element IDs.",
            schema: || criteria_schema(&[("limit", int_p("Default 10."))]),
            handler: |a, c| uia::find(need(a, "window")?, &criteria(a), limit(a, 10, 200), c.policy) },
        Tool { name: "wait_for_element", risk: Observe,
            description: "Wait until a control matching the criteria appears in the window.",
            schema: || criteria_schema(&[("timeout_ms", int_p("Default 10000."))]),
            handler: |a, c| uia::wait_for(need(a, "window")?, &criteria(a), ms(a, "timeout_ms", 10_000, 120_000), c.policy) },
        Tool { name: "click_element", risk: Act,
            description: "Click a control: uses its Invoke/Toggle/Select action when available, else a real mouse click at its center.",
            schema: e_only, handler: |a, c| uia::act(need(a, "element")?, uia::Act::Click, c.policy) },
        Tool { name: "double_click_element", risk: Act, description: "Double-click a control with the mouse.",
            schema: e_only, handler: |a, c| uia::act(need(a, "element")?, uia::Act::DoubleClick, c.policy) },
        Tool { name: "right_click_element", risk: Act, description: "Right-click a control (opens its context menu).",
            schema: e_only, handler: |a, c| uia::act(need(a, "element")?, uia::Act::RightClick, c.policy) },
        Tool { name: "invoke_element", risk: Act, description: "Invoke a control's default action without the mouse (buttons, menu items, links).",
            schema: e_only, handler: |a, c| uia::act(need(a, "element")?, uia::Act::Invoke, c.policy) },
        Tool { name: "select_element", risk: Act, description: "Select an item (list item, tab, radio button). Verified when selected.",
            schema: e_only, handler: |a, c| uia::act(need(a, "element")?, uia::Act::Select, c.policy) },
        Tool { name: "expand_element", risk: Act, description: "Expand a tree item, combo box or menu. Verified by its state.",
            schema: e_only, handler: |a, c| uia::act(need(a, "element")?, uia::Act::Expand, c.policy) },
        Tool { name: "collapse_element", risk: Act, description: "Collapse a tree item, combo box or menu.",
            schema: e_only, handler: |a, c| uia::act(need(a, "element")?, uia::Act::Collapse, c.policy) },
        Tool { name: "set_focus", risk: Act, description: "Give a control keyboard focus (its window is brought to the front).",
            schema: e_only, handler: |a, c| uia::act(need(a, "element")?, uia::Act::Focus, c.policy) },
        Tool { name: "scroll_element", risk: Act, description: "Scroll a control. Positive 'down' scrolls down, positive 'right' scrolls right.",
            schema: || obj(&[("element", element_p()), ("down", int_p("Steps down (negative = up).")), ("right", int_p("Steps right (negative = left)."))], &["element"]),
            handler: |a, c| uia::act(need(a, "element")?, uia::Act::Scroll { down: int(a, "down").unwrap_or(0) as i32, right: int(a, "right").unwrap_or(0) as i32 }, c.policy) },
        Tool { name: "read_element_text", risk: Observe, description: "Read a control's text (value, document text or name).",
            schema: || obj(&[("element", element_p()), ("max_chars", int_p("Default 4000."))], &["element"]),
            handler: |a, c| uia::read(need(a, "element")?, int(a, "max_chars").map_or(4000, |v| v.clamp(1, 200_000) as usize), c.policy) },
        Tool { name: "get_element_properties", risk: Observe, description: "All properties of a control.",
            schema: e_only, handler: |a, c| uia::properties(need(a, "element")?, c.policy) },
        // ---------------- text input
        Tool { name: "type_text", risk: Act,
            description: "Type text into a window (its focused field, or its main text area when no field has focus). With 'element', types at the end of that control instead. Newlines press Enter. Verified by reading the text back.",
            schema: || for_agents(obj(&[("text", str_p("Text to type.")), ("window", window_p()), ("element", element_p())], &["text"]), &["window"]),
            handler: |a, c| match s(a, "element") {
                Some(e) => uia::write(e, text(a, "text")?, uia::Write::Type, c.policy),
                None => { typing_window(a, c)?; uia::type_into_focused(text(a, "text")?, false, c.policy) }
            } },
        Tool { name: "paste_text", risk: Act,
            description: "Put text into a window by pasting it (best for long text; replaces the clipboard). With 'element', pastes into that control instead.",
            schema: || for_agents(obj(&[("text", str_p("Text to paste.")), ("window", window_p()), ("element", element_p())], &["text"]), &["window"]),
            handler: |a, c| {
                if let Some(e) = s(a, "element") { uia::act(e, uia::Act::Focus, c.policy)?; } else { typing_window(a, c)?; }
                uia::type_into_focused(text(a, "text")?, true, c.policy)
            } },
        Tool { name: "replace_text", risk: Act, description: "Replace all text in a field. Verified by reading it back.",
            schema: || obj(&[("element", element_p()), ("text", str_p("New text."))], &["element", "text"]),
            handler: |a, c| uia::write(need(a, "element")?, text(a, "text")?, uia::Write::Replace, c.policy) },
        Tool { name: "clear_text", risk: Act, description: "Clear a text field. Verified by reading it back.",
            schema: e_only, handler: |a, c| uia::write(need(a, "element")?, "", uia::Write::Clear, c.policy) },
        Tool { name: "send_shortcut", risk: Act,
            description: "Press a key combination such as Ctrl+S, Alt+Tab, Win+R, Ctrl+Shift+Esc, F5. With 'window', focuses it first.",
            schema: || obj(&[("shortcut", str_p("Keys joined by '+'.")), ("window", window_p())], &["shortcut"]),
            handler: |a, c| { let focused = focus_if(a, c)?; input::shortcut(need(a, "shortcut")?)?; Ok(json!({"verified": null, "window_focused": focused, "note": "Keys were delivered; check the effect with observe_window."})) } },
        Tool { name: "send_keystrokes", risk: Act,
            description: "Press a sequence of keys or chords separated by spaces, e.g. \"Ctrl+K Ctrl+C\" or \"Down Down Enter\". Key names only; to write text use type_text. With 'window', focuses it first.",
            schema: || obj(&[("keys", str_p("Keys or chords separated by spaces.")), ("window", window_p())], &["keys"]),
            handler: |a, c| { let focused = focus_if(a, c)?; input::shortcut(text(a, "keys")?)?; Ok(json!({"verified": null, "window_focused": focused, "note": "Keys were delivered; check the effect with observe_window."})) } },
        // ---------------- mouse
        Tool { name: "move_mouse", risk: Act, description: "Move the pointer to screen coordinates.", schema: xy,
            handler: |a, _| { let (x, y) = (need_int(a, "x")?, need_int(a, "y")?); input::move_to(x, y)?; Ok(mouse_after(x, y)) } },
        Tool { name: "hover", risk: Act, description: "Move the pointer to a point and rest there (shows tooltips, hover menus).",
            schema: || obj(&[("x", int_p("Screen X.")), ("y", int_p("Screen Y.")), ("duration_ms", int_p("Default 800."))], &["x", "y"]),
            handler: |a, _| { let (x, y) = (need_int(a, "x")?, need_int(a, "y")?); input::move_to(x, y)?; std::thread::sleep(ms(a, "duration_ms", 800, 10_000)); Ok(mouse_after(x, y)) } },
        Tool { name: "left_click", risk: Act, description: "Left-click at screen coordinates.", schema: xy,
            handler: |a, _| { let (x, y) = (need_int(a, "x")?, need_int(a, "y")?); input::click(x, y, input::Button::Left, 1)?; Ok(mouse_after(x, y)) } },
        Tool { name: "right_click", risk: Act, description: "Right-click at screen coordinates.", schema: xy,
            handler: |a, _| { let (x, y) = (need_int(a, "x")?, need_int(a, "y")?); input::click(x, y, input::Button::Right, 1)?; Ok(mouse_after(x, y)) } },
        Tool { name: "double_click", risk: Act, description: "Double-click at screen coordinates.", schema: xy,
            handler: |a, _| { let (x, y) = (need_int(a, "x")?, need_int(a, "y")?); input::click(x, y, input::Button::Left, 2)?; Ok(mouse_after(x, y)) } },
        Tool { name: "drag_and_drop", risk: Act, description: "Press at one point, move, and release at another.",
            schema: || obj(&[("from_x", int_p("")), ("from_y", int_p("")), ("to_x", int_p("")), ("to_y", int_p(""))], &["from_x", "from_y", "to_x", "to_y"]),
            handler: |a, _| { let to = (need_int(a, "to_x")?, need_int(a, "to_y")?); input::drag((need_int(a, "from_x")?, need_int(a, "from_y")?), to)?; Ok(mouse_after(to.0, to.1)) } },
        Tool { name: "scroll", risk: Act, description: "Turn the mouse wheel at a point. Positive 'down' scrolls down.",
            schema: || obj(&[("x", int_p("")), ("y", int_p("")), ("down", int_p("Wheel steps down (negative = up).")), ("right", int_p("Steps right."))], &["x", "y"]),
            handler: |a, _| { let (x, y) = (need_int(a, "x")?, need_int(a, "y")?); input::scroll(x, y, int(a, "down").unwrap_or(3) as i32, int(a, "right").unwrap_or(0) as i32)?; Ok(mouse_after(x, y)) } },
        // ---------------- capture and OCR
        Tool { name: "list_monitors", risk: Observe, description: "Monitors with their screen rectangles (index 0 first).",
            schema: none, handler: |_, _| Ok(json!({"monitors": capture::monitors().iter().enumerate().map(|(i, (r, primary))| json!({"index": i, "primary": primary, "rect": window::rect_json(r)})).collect::<Vec<_>>()})) },
        Tool { name: "capture_screen", risk: Observe, description: "Screenshot of all monitors, saved as a PNG file; returns its path and screen origin.",
            schema: none, handler: |_, c| capture::save(&capture::screen()?, &c.captures, "screen") },
        Tool { name: "capture_monitor", risk: Observe, description: "Screenshot of one monitor (see list_monitors).",
            schema: || obj(&[("index", int_p("Monitor index (default 0)."))], &[]),
            handler: |a, c| capture::save(&capture::monitor(int(a, "index").unwrap_or(0).max(0) as usize)?, &c.captures, "monitor") },
        Tool { name: "capture_window", risk: Observe, description: "Screenshot of one window (works even when covered by other windows).",
            schema: w_only, handler: |a, c| capture::save(&capture::window(&win(a, c)?)?, &c.captures, "window") },
        Tool { name: "capture_region", risk: Observe, description: "Screenshot of a screen rectangle.",
            schema: || obj(&[("x", int_p("")), ("y", int_p("")), ("width", int_p("")), ("height", int_p(""))], &["x", "y", "width", "height"]),
            handler: |a, c| capture::save(&capture::region(need_int(a, "x")?, need_int(a, "y")?, need_int(a, "width")?, need_int(a, "height")?)?, &c.captures, "region") },
        // ---------------- vision (for agents whose model can see images)
        Tool { name: "look_at_screen", risk: Observe,
            description: "Vision: take a screenshot of a window, a region (x,y,width,height) or the whole screen and show it to you as an image. Use it when UI Automation and OCR cannot find what you need, and to check results visually.",
            schema: || obj(&[("window", window_p()), ("x", int_p("")), ("y", int_p("")), ("width", int_p("")), ("height", int_p(""))], &[]),
            handler: |a, c| capture::save_view(&shot(a, c)?, &c.captures) },
        Tool { name: "click_in_view", risk: Act,
            description: "Vision: click a point you saw in a look_at_screen image, given in that image's pixels. Look again afterwards to check the result.",
            schema: || obj(&[("view_id", str_p("The view_id from look_at_screen.")), ("x", int_p("Pixel X in the image.")), ("y", int_p("Pixel Y in the image.")),
                             ("button", str_p("left (default), right or double."))], &["view_id", "x", "y"]),
            handler: |a, c| {
                let (x, y) = capture::view_point(&c.captures, need(a, "view_id")?, need_int(a, "x")? as i64, need_int(a, "y")? as i64)?;
                match s(a, "button").unwrap_or("left") {
                    "right" => input::click(x, y, input::Button::Right, 1)?,
                    "double" => input::click(x, y, input::Button::Left, 2)?,
                    _ => input::click(x, y, input::Button::Left, 1)?,
                }
                let mut r = mouse_after(x, y);
                r["clicked_screen_point"] = json!({"x": x, "y": y});
                Ok(r)
            } },
        Tool { name: "read_screen_text", risk: Observe,
            description: "OCR fallback: read the text visible in a window, a region (x,y,width,height) or the whole screen, with screen coordinates per line and word. Use when UI Automation cannot read a control.",
            schema: || obj(&[("window", window_p()), ("x", int_p("")), ("y", int_p("")), ("width", int_p("")), ("height", int_p(""))], &[]),
            handler: |a, c| capture::ocr(&shot(a, c)?) },
        Tool { name: "find_text_on_screen", risk: Observe, description: "OCR: find where a piece of text is visible; returns center points to click.",
            schema: || obj(&[("text", str_p("Text to find.")), ("window", window_p())], &["text"]),
            handler: |a, c| Ok(json!({"matches": capture::find_text(&shot(a, c)?, need(a, "text")?)?.into_iter().map(|(t, x, y)| json!({"text": t, "x": x, "y": y})).collect::<Vec<_>>()})) },
        Tool { name: "click_text", risk: Act,
            description: "OCR fallback click: find visible text (in a window or on screen) and click its center. Verified by OCR no longer/still finding it is not implied; observe afterwards.",
            schema: || obj(&[("text", str_p("Visible text to click.")), ("window", window_p())], &["text"]),
            handler: |a, c| {
                let hits = capture::find_text(&shot(a, c)?, need(a, "text")?)?;
                let (t, x, y) = hits.into_iter().next().ok_or_else(|| ToolError::new("TextNotFound", "That text is not visible."))?;
                input::click(x, y, input::Button::Left, 1)?;
                Ok(json!({"verified": null, "clicked": {"text": t, "x": x, "y": y}, "note": "Clicked by OCR position; observe the window to confirm the effect."}))
            } },
        // ---------------- observation
        Tool { name: "observe_desktop", risk: Observe,
            description: "Current desktop state: foreground window, focused control, open windows, pointer position, monitors.",
            schema: none,
            handler: |_, c| {
                let windows = window::list();
                let (x, y) = input::cursor();
                Ok(json!({
                    "foreground": windows.iter().find(|w| w.foreground).map(|w| w.json()),
                    "focused_control": uia::focused(c.policy),
                    "windows": windows.iter().map(|w| json!({"window": w.id(), "title": w.title, "process": w.process})).collect::<Vec<_>>(),
                    "cursor": {"x": x, "y": y},
                    "monitors": capture::monitors().len(),
                }))
            } },
        Tool { name: "observe_window", risk: Observe, description: "A window's state plus a shallow view of its controls.",
            schema: w_only,
            handler: |a, c| { let w = win(a, c)?; let t = uia::tree(&w.id(), 3, 120, c.policy)?; Ok(json!({"window": w.json(), "controls": t["tree"]})) } },
        Tool { name: "observe_application", risk: Observe, description: "An application's processes and windows (by name or process ID).",
            schema: || obj(&[("application", str_p("Process name or ID."))], &["application"]),
            handler: |a, _| process::info(need(a, "application")?) },
        Tool { name: "observe_ui_changes", risk: Observe,
            description: "Watch a window for a while and report which controls appeared or disappeared.",
            schema: || obj(&[("window", window_p()), ("wait_ms", int_p("Default 2000."))], &["window"]),
            handler: |a, c| {
                let w = win(a, c)?;
                let before = uia::names(&w.id())?;
                std::thread::sleep(ms(a, "wait_ms", 2000, 30_000));
                let after = uia::names(&w.id()).unwrap_or_default();
                let added: Vec<_> = after.iter().filter(|n| !before.contains(n)).take(100).collect();
                let removed: Vec<_> = before.iter().filter(|n| !after.contains(n)).take(100).collect();
                Ok(json!({"changed": !added.is_empty() || !removed.is_empty(), "added": added, "removed": removed}))
            } },
        Tool { name: "observe_process_changes", risk: Observe, description: "Watch for processes starting or exiting for a while.",
            schema: || obj(&[("wait_ms", int_p("Default 3000."))], &[]),
            handler: |a, _| {
                let before = process::snapshot();
                std::thread::sleep(ms(a, "wait_ms", 3000, 60_000));
                let after = process::snapshot();
                let started: Vec<_> = after.iter().filter(|(p, _)| !before.contains_key(p)).map(|(p, n)| json!({"process_id": p, "name": n})).collect();
                let exited: Vec<_> = before.iter().filter(|(p, _)| !after.contains_key(p)).map(|(p, n)| json!({"process_id": p, "name": n})).collect();
                Ok(json!({"started": started, "exited": exited}))
            } },
    ])
}
