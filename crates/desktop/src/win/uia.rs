//! Microsoft UI Automation: the primary way to read and operate any app's
//! controls (Win32, WPF, WinForms, WinUI/UWP, Electron/Chromium, Tauri/WebView2
//! expose UIA trees). Elements are addressed by an ID of the form
//! `0x1A2B/0/3/1`: the window handle, then child indexes in the control view.
//! IDs are resolved again on every call, so no stale COM pointers are kept.
use super::{com, input, window};
use crate::ToolError;
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use windows::core::{Interface, BSTR};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::Accessibility::*;

thread_local!(static UIA: std::cell::RefCell<Option<IUIAutomation>> = const { std::cell::RefCell::new(None) });

fn automation() -> Result<IUIAutomation, ToolError> {
    com();
    UIA.with(|cell| {
        if let Some(a) = cell.borrow().as_ref() {
            return Ok(a.clone());
        }
        let a: IUIAutomation = unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }
            .map_err(|e| super::win_err("UIAutomationUnavailable", e))?;
        *cell.borrow_mut() = Some(a.clone());
        Ok(a)
    })
}

/// UIA control type names (the UIA vocabulary, not app knowledge).
fn control_type(id: UIA_CONTROLTYPE_ID) -> &'static str {
    const NAMES: [&str; 41] = [
        "Button", "Calendar", "CheckBox", "ComboBox", "Edit", "Hyperlink", "Image", "ListItem", "List", "Menu",
        "MenuBar", "MenuItem", "ProgressBar", "RadioButton", "ScrollBar", "Slider", "Spinner", "StatusBar", "Tab",
        "TabItem", "Text", "ToolBar", "ToolTip", "Tree", "TreeItem", "Custom", "Group", "Thumb", "DataGrid",
        "DataItem", "Document", "SplitButton", "Window", "Pane", "Header", "HeaderItem", "Table", "TitleBar",
        "Separator", "SemanticZoom", "AppBar",
    ];
    NAMES.get((id.0 - 50000) as usize).copied().unwrap_or("Unknown")
}

struct Node {
    el: IUIAutomationElement,
    id: String,
}

fn walker() -> Result<IUIAutomationTreeWalker, ToolError> {
    unsafe { automation()?.ControlViewWalker() }.map_err(|e| super::win_err("UIAutomationUnavailable", e))
}
fn children(w: &IUIAutomationTreeWalker, el: &IUIAutomationElement) -> Vec<IUIAutomationElement> {
    let mut out = Vec::new();
    let mut next = unsafe { w.GetFirstChildElement(el) }.ok();
    while let Some(c) = next {
        if out.len() >= 2000 {
            break;
        }
        next = unsafe { w.GetNextSiblingElement(&c) }.ok();
        out.push(c);
    }
    out
}

fn root(hwnd: HWND) -> Result<IUIAutomationElement, ToolError> {
    unsafe { automation()?.ElementFromHandle(hwnd) }
        .map_err(|e| super::win_err("ElementNotFound", e))
}

/// Finds the element for an ID produced by this module.
pub fn resolve(id: &str) -> Result<(window::Win, IUIAutomationElement), ToolError> {
    let mut parts = id.split('/');
    let handle = parts.next().unwrap_or_default();
    let win = window::resolve(handle)?;
    let w = walker()?;
    let mut el = root(win.hwnd)?;
    for p in parts {
        let i: usize = p.parse().map_err(|_| ToolError::new("InvalidArguments", format!("'{id}' is not an element ID.")))?;
        el = children(&w, &el).into_iter().nth(i).ok_or_else(|| {
            ToolError::new("ElementNotFound", format!("Element {id} is gone (the window changed). Find it again with find_element or get_ui_tree."))
        })?;
    }
    Ok((win, el))
}

fn bstr(r: windows::core::Result<BSTR>) -> String {
    r.map(|b| b.to_string()).unwrap_or_default()
}

fn rect(el: &IUIAutomationElement) -> RECT {
    unsafe { el.CurrentBoundingRectangle() }.unwrap_or_default()
}

fn pattern<T: Interface>(el: &IUIAutomationElement, id: UIA_PATTERN_ID) -> Option<T> {
    unsafe { el.GetCurrentPatternAs::<T>(id) }.ok()
}

fn is_password(el: &IUIAutomationElement) -> bool {
    unsafe { el.CurrentIsPassword() }.is_ok_and(|b| b.as_bool())
}

/// Text of an element: value, then document text, then name.
fn read_text(el: &IUIAutomationElement, max: i32) -> String {
    if let Some(v) = pattern::<IUIAutomationValuePattern>(el, UIA_ValuePatternId) {
        let s = bstr(unsafe { v.CurrentValue() });
        if !s.is_empty() {
            return s;
        }
    }
    if let Some(t) = pattern::<IUIAutomationTextPattern>(el, UIA_TextPatternId) {
        if let Ok(range) = unsafe { t.DocumentRange() } {
            let s = bstr(unsafe { range.GetText(max) });
            if !s.is_empty() {
                return s;
            }
        }
    }
    bstr(unsafe { el.CurrentName() })
}

fn describe(el: &IUIAutomationElement, id: &str, with_value: bool, protect: bool) -> Value {
    let r = rect(el);
    let mut patterns = Vec::new();
    for (pid, name) in [
        (UIA_InvokePatternId, "invoke"),
        (UIA_ValuePatternId, "value"),
        (UIA_TogglePatternId, "toggle"),
        (UIA_ExpandCollapsePatternId, "expand_collapse"),
        (UIA_SelectionItemPatternId, "select"),
        (UIA_ScrollPatternId, "scroll"),
        (UIA_TextPatternId, "text"),
    ] {
        if unsafe { el.GetCurrentPattern(pid) }.is_ok_and(|p| !p.as_raw().is_null()) {
            patterns.push(name);
        }
    }
    let mut v = json!({
        "element": id,
        "type": control_type(unsafe { el.CurrentControlType() }.unwrap_or(UIA_CustomControlTypeId)),
        "name": bstr(unsafe { el.CurrentName() }),
        "automation_id": bstr(unsafe { el.CurrentAutomationId() }),
        "class_name": bstr(unsafe { el.CurrentClassName() }),
        "rect": window::rect_json(&r),
        "enabled": unsafe { el.CurrentIsEnabled() }.is_ok_and(|b| b.as_bool()),
        "focused": unsafe { el.CurrentHasKeyboardFocus() }.is_ok_and(|b| b.as_bool()),
        "patterns": patterns,
    });
    if is_password(el) {
        v["password"] = json!(true);
    } else if with_value && (patterns.contains(&"value") || patterns.contains(&"text")) {
        let text = read_text(el, 400);
        v["value"] = json!(text.chars().take(200).collect::<String>());
    }
    let _ = protect;
    v
}

/// Control-view tree of a window, depth- and size-limited.
pub fn tree(target: &str, max_depth: usize, max_nodes: usize, policy: &crate::Policy) -> Result<Value, ToolError> {
    let win = window::resolve(target)?;
    window::allowed(&win, policy)?;
    let w = walker()?;
    let mut count = 0usize;
    fn visit(w: &IUIAutomationTreeWalker, node: Node, depth: usize, max_depth: usize, count: &mut usize, max: usize, protect: bool) -> Value {
        *count += 1;
        let mut v = describe(&node.el, &node.id, true, protect);
        if depth < max_depth {
            let mut kids = Vec::new();
            for (i, c) in children(w, &node.el).into_iter().enumerate() {
                if *count >= max {
                    v["truncated"] = json!(true);
                    break;
                }
                kids.push(visit(w, Node { el: c, id: format!("{}/{i}", node.id) }, depth + 1, max_depth, count, max, protect));
            }
            if !kids.is_empty() {
                v["children"] = json!(kids);
            }
        }
        v
    }
    let tree = visit(&w, Node { el: root(win.hwnd)?, id: win.id() }, 0, max_depth, &mut count, max_nodes, policy.protect_passwords);
    Ok(json!({"window": win.json(), "nodes": count, "tree": tree}))
}

#[derive(Default)]
pub struct Criteria {
    pub name: Option<String>,
    pub name_contains: Option<String>,
    pub automation_id: Option<String>,
    pub control_type: Option<String>,
    pub class_name: Option<String>,
}
impl Criteria {
    fn matches(&self, el: &IUIAutomationElement) -> bool {
        let eq = |want: &Option<String>, got: &dyn Fn() -> String| want.as_ref().is_none_or(|w| got().eq_ignore_ascii_case(w));
        eq(&self.name, &|| bstr(unsafe { el.CurrentName() }))
            && self.name_contains.as_ref().is_none_or(|w| bstr(unsafe { el.CurrentName() }).to_lowercase().contains(&w.to_lowercase()))
            && eq(&self.automation_id, &|| bstr(unsafe { el.CurrentAutomationId() }))
            && eq(&self.class_name, &|| bstr(unsafe { el.CurrentClassName() }))
            && eq(&self.control_type, &|| control_type(unsafe { el.CurrentControlType() }.unwrap_or(UIA_CustomControlTypeId)).into())
    }
    fn is_empty(&self) -> bool {
        self.name.is_none() && self.name_contains.is_none() && self.automation_id.is_none() && self.control_type.is_none() && self.class_name.is_none()
    }
}

/// Breadth-first search of a window's controls.
pub fn find(target: &str, c: &Criteria, limit: usize, policy: &crate::Policy) -> Result<Value, ToolError> {
    if c.is_empty() {
        return Err(ToolError::new("InvalidArguments", "Give at least one of name, name_contains, automation_id, control_type, class_name."));
    }
    let win = window::resolve(target)?;
    window::allowed(&win, policy)?;
    let w = walker()?;
    let mut queue = std::collections::VecDeque::from([Node { el: root(win.hwnd)?, id: win.id() }]);
    let (mut found, mut visited) = (Vec::new(), 0usize);
    while let Some(node) = queue.pop_front() {
        visited += 1;
        if visited > 6000 || found.len() >= limit {
            break;
        }
        if c.matches(&node.el) {
            found.push(describe(&node.el, &node.id, true, policy.protect_passwords));
        }
        if node.id.matches('/').count() < 25 {
            for (i, ch) in children(&w, &node.el).into_iter().enumerate() {
                queue.push_back(Node { el: ch, id: format!("{}/{i}", node.id) });
            }
        }
    }
    Ok(json!({"window": win.id(), "elements": found, "searched": visited}))
}

pub fn wait_for(target: &str, c: &Criteria, timeout: Duration, policy: &crate::Policy) -> Result<Value, ToolError> {
    let start = Instant::now();
    loop {
        if let Ok(v) = find(target, c, 1, policy) {
            if v["elements"].as_array().is_some_and(|a| !a.is_empty()) {
                return Ok(json!({"verified": true, "element": v["elements"][0], "waited_ms": start.elapsed().as_millis() as u64}));
            }
        }
        if start.elapsed() >= timeout {
            return Err(ToolError::new("Timeout", "The element did not appear in time."));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn target(id: &str, policy: &crate::Policy) -> Result<(window::Win, IUIAutomationElement), ToolError> {
    let (win, el) = resolve(id)?;
    window::allowed(&win, policy)?;
    Ok((win, el))
}

pub fn properties(id: &str, policy: &crate::Policy) -> Result<Value, ToolError> {
    let (_, el) = target(id, policy)?;
    Ok(describe(&el, id, true, policy.protect_passwords))
}

pub fn read(id: &str, max: usize, policy: &crate::Policy) -> Result<Value, ToolError> {
    let (_, el) = target(id, policy)?;
    if policy.protect_passwords && is_password(&el) {
        return Err(ToolError::new("PasswordFieldRefused", "Reading password fields is not allowed."));
    }
    let text = read_text(&el, max as i32);
    Ok(json!({"element": id, "text": text.chars().take(max).collect::<String>(), "length": text.chars().count()}))
}

fn center(el: &IUIAutomationElement) -> Option<(i32, i32)> {
    let mut p = POINT::default();
    if unsafe { el.GetClickablePoint(&mut p) }.is_ok_and(|got| got.as_bool()) {
        return Some((p.x, p.y));
    }
    let r = rect(el);
    (r.right > r.left && r.bottom > r.top).then_some(((r.left + r.right) / 2, (r.top + r.bottom) / 2))
}

fn state(win: &window::Win, el: &IUIAutomationElement, id: &str, protect: bool) -> Value {
    let focused = unsafe { automation().ok().and_then(|a| a.GetFocusedElement().ok()) };
    json!({
        "element": describe(el, id, true, protect),
        "window_title": window::info(win.hwnd, &super::process::Names::load()).map(|w| w.title),
        "focused": focused.map(|f| json!({"name": bstr(unsafe { f.CurrentName() }), "type": control_type(unsafe { f.CurrentControlType() }.unwrap_or(UIA_CustomControlTypeId))})),
    })
}

pub enum Act {
    Click,
    DoubleClick,
    RightClick,
    Invoke,
    Select,
    Expand,
    Collapse,
    Focus,
    Scroll { down: i32, right: i32 },
}

/// Operates a control and reports what could be verified afterwards.
pub fn act(id: &str, what: Act, policy: &crate::Policy) -> Result<Value, ToolError> {
    let (win, el) = target(id, policy)?;
    if !unsafe { el.CurrentIsEnabled() }.is_ok_and(|b| b.as_bool()) && !matches!(what, Act::Focus | Act::Scroll { .. }) {
        return Err(ToolError::new("ElementDisabled", format!("Element {id} is disabled.")));
    }
    let before_title = win.title.clone();
    let mut how = "pattern";
    let mut verified: Option<bool> = None;
    unsafe {
        match what {
            Act::Invoke | Act::Click => {
                if let Some(p) = pattern::<IUIAutomationInvokePattern>(&el, UIA_InvokePatternId) {
                    p.Invoke().map_err(|e| super::win_err("ActionFailed", e))?;
                } else if let Some(p) = pattern::<IUIAutomationTogglePattern>(&el, UIA_TogglePatternId) {
                    let before = p.CurrentToggleState().ok();
                    p.Toggle().map_err(|e| super::win_err("ActionFailed", e))?;
                    verified = Some(p.CurrentToggleState().ok() != before);
                } else if let Some(p) = pattern::<IUIAutomationSelectionItemPattern>(&el, UIA_SelectionItemPatternId) {
                    p.Select().map_err(|e| super::win_err("ActionFailed", e))?;
                    verified = Some(p.CurrentIsSelected().is_ok_and(|b| b.as_bool()));
                } else if matches!(what, Act::Invoke) {
                    return Err(ToolError::new("PatternUnavailable", "This element cannot be invoked; use click_element (mouse) instead."));
                } else {
                    let (x, y) = center(&el).ok_or_else(|| ToolError::new("ElementOffscreen", "The element has no visible area to click."))?;
                    window::focus(win.hwnd);
                    input::click(x, y, input::Button::Left, 1)?;
                    how = "mouse";
                }
            }
            Act::DoubleClick | Act::RightClick => {
                let (x, y) = center(&el).ok_or_else(|| ToolError::new("ElementOffscreen", "The element has no visible area to click."))?;
                window::focus(win.hwnd);
                if matches!(what, Act::DoubleClick) {
                    input::click(x, y, input::Button::Left, 2)?;
                } else {
                    input::click(x, y, input::Button::Right, 1)?;
                }
                how = "mouse";
            }
            Act::Select => {
                let p = pattern::<IUIAutomationSelectionItemPattern>(&el, UIA_SelectionItemPatternId)
                    .ok_or_else(|| ToolError::new("PatternUnavailable", "This element cannot be selected."))?;
                p.Select().map_err(|e| super::win_err("ActionFailed", e))?;
                verified = Some(window::wait_until(Duration::from_millis(800), || p.CurrentIsSelected().is_ok_and(|b| b.as_bool())));
            }
            Act::Expand | Act::Collapse => {
                let p = pattern::<IUIAutomationExpandCollapsePattern>(&el, UIA_ExpandCollapsePatternId)
                    .ok_or_else(|| ToolError::new("PatternUnavailable", "This element cannot expand or collapse."))?;
                let want = if matches!(what, Act::Expand) { ExpandCollapseState_Expanded } else { ExpandCollapseState_Collapsed };
                if matches!(what, Act::Expand) { p.Expand() } else { p.Collapse() }.map_err(|e| super::win_err("ActionFailed", e))?;
                verified = Some(window::wait_until(Duration::from_millis(800), || p.CurrentExpandCollapseState().is_ok_and(|s| s == want)));
            }
            Act::Focus => {
                window::focus(win.hwnd);
                el.SetFocus().map_err(|e| super::win_err("ActionFailed", e))?;
                verified = Some(window::wait_until(Duration::from_millis(800), || el.CurrentHasKeyboardFocus().is_ok_and(|b| b.as_bool())));
            }
            Act::Scroll { down, right } => {
                if let Some(p) = pattern::<IUIAutomationScrollPattern>(&el, UIA_ScrollPatternId) {
                    let amount = |n: i32| match n.signum() {
                        1 => ScrollAmount_SmallIncrement,
                        -1 => ScrollAmount_SmallDecrement,
                        _ => ScrollAmount_NoAmount,
                    };
                    let before = (p.CurrentVerticalScrollPercent().unwrap_or(-1.0), p.CurrentHorizontalScrollPercent().unwrap_or(-1.0));
                    for _ in 0..down.abs().max(right.abs()).clamp(1, 50) {
                        let _ = p.Scroll(amount(right), amount(down));
                    }
                    let after = (p.CurrentVerticalScrollPercent().unwrap_or(-1.0), p.CurrentHorizontalScrollPercent().unwrap_or(-1.0));
                    verified = Some(before != after);
                } else {
                    let (x, y) = center(&el).ok_or_else(|| ToolError::new("ElementOffscreen", "The element is not visible."))?;
                    input::scroll(x, y, -down, right)?;
                    how = "mouse";
                }
            }
        }
    }
    std::thread::sleep(Duration::from_millis(150));
    let mut out = json!({"verified": verified, "method": how, "after": state(&win, &el, id, policy.protect_passwords)});
    if verified.is_none() {
        // No direct read-back exists for this action; report the observable change.
        let after_title = out["after"]["window_title"].as_str().unwrap_or_default().to_owned();
        out["observed_change"] = json!(if after_title != before_title { format!("window title changed to '{after_title}'") } else { "no window-level change observed".into() });
        out["note"] = json!("This action has no direct read-back. Check the result with observe_window, read_element_text or get_ui_tree.");
    }
    Ok(out)
}

pub enum Write {
    Type,
    Replace,
    Clear,
}

/// Enters text into a control and verifies by reading the value back.
pub fn write(id: &str, text: &str, how: Write, policy: &crate::Policy) -> Result<Value, ToolError> {
    let (win, el) = target(id, policy)?;
    if policy.protect_passwords && is_password(&el) {
        return Err(ToolError::new("PasswordFieldRefused", "Typing into password fields is not allowed; ask the user to type it."));
    }
    let before = read_text(&el, 100_000);
    let value = pattern::<IUIAutomationValuePattern>(&el, UIA_ValuePatternId)
        .filter(|v| unsafe { v.CurrentIsReadOnly() }.is_ok_and(|r| !r.as_bool()));
    let expected = match how {
        Write::Type => format!("{before}{text}"),
        Write::Replace => text.to_owned(),
        Write::Clear => String::new(),
    };
    let mut method = "keyboard";
    match (&how, &value) {
        (Write::Replace | Write::Clear, Some(v)) => {
            unsafe { v.SetValue(&BSTR::from(expected.as_str())) }.map_err(|e| super::win_err("ActionFailed", e))?;
            method = "value_pattern";
        }
        _ => {
            window::focus(win.hwnd);
            let _ = unsafe { el.SetFocus() };
            std::thread::sleep(Duration::from_millis(100));
            if !matches!(how, Write::Type) {
                input::shortcut("Ctrl+A")?;
                input::shortcut("Delete")?;
            } else {
                input::shortcut("Ctrl+End")?;
            }
            if !text.is_empty() && !matches!(how, Write::Clear) {
                input::type_text(text)?;
            }
        }
    }
    let norm = |s: &str| s.replace("\r\n", "\n").replace('\r', "\n").trim_end().to_owned();
    let mut after = String::new();
    let verified = window::wait_until(Duration::from_millis(1500), || {
        after = read_text(&el, 100_000);
        norm(&after) == norm(&expected) || (matches!(how, Write::Type) && norm(&after).ends_with(&norm(text)))
    });
    Ok(json!({
        "verified": verified,
        "method": method,
        "element": id,
        "length_after": after.chars().count(),
        "hint": if verified { None } else { Some("The control's text does not show the expected result. The app may format input, auto-complete, or not expose its text; check with read_element_text or OCR.") },
    }))
}

/// The element that has keyboard focus, anywhere on the desktop.
pub fn focused(policy: &crate::Policy) -> Option<Value> {
    let el = unsafe { automation().ok()?.GetFocusedElement().ok()? };
    let hwnd = unsafe { el.CurrentNativeWindowHandle() }.ok();
    let _ = hwnd;
    Some(json!({
        "name": bstr(unsafe { el.CurrentName() }),
        "type": control_type(unsafe { el.CurrentControlType() }.unwrap_or(UIA_CustomControlTypeId)),
        "automation_id": bstr(unsafe { el.CurrentAutomationId() }),
        "process_id": unsafe { el.CurrentProcessId() }.unwrap_or(0),
        "password": policy.protect_passwords && is_password(&el),
    }))
}

/// Names of a window's elements (bounded), for change detection.
pub fn names(target: &str) -> Result<Vec<String>, ToolError> {
    let win = window::resolve(target)?;
    let w = walker()?;
    let mut out = Vec::new();
    let mut queue = std::collections::VecDeque::from([(root(win.hwnd)?, 0usize)]);
    while let Some((el, depth)) = queue.pop_front() {
        if out.len() > 3000 {
            break;
        }
        let n = bstr(unsafe { el.CurrentName() });
        out.push(format!("{}:{}", control_type(unsafe { el.CurrentControlType() }.unwrap_or(UIA_CustomControlTypeId)), n));
        if depth < 12 {
            for c in children(&w, &el) {
                queue.push_back((c, depth + 1));
            }
        }
    }
    Ok(out)
}

/// Types (or pastes) into whatever control has keyboard focus, then reads the
/// focused control back to verify. Refuses password fields.
pub fn type_into_focused(text: &str, paste: bool, policy: &crate::Policy) -> Result<Value, ToolError> {
    let a = automation()?;
    let el = unsafe { a.GetFocusedElement() }.map_err(|e| super::win_err("NoFocus", e))?;
    if policy.protect_passwords && is_password(&el) {
        return Err(ToolError::new("PasswordFieldRefused", "The focused field is a password field; ask the user to type it."));
    }
    let pid = unsafe { el.CurrentProcessId() }.unwrap_or(0) as u32;
    if let Some(w) = window::list().into_iter().find(|w| w.pid == pid) {
        window::allowed(&w, policy)?;
    }
    if paste {
        input::set_clipboard(text)?;
        input::shortcut("Ctrl+V")?;
    } else {
        input::type_text(text)?;
    }
    let norm = |s: &str| s.replace("\r\n", "\n").replace('\r', "\n").trim_end().to_owned();
    let tail: String = norm(text).chars().rev().take(40).collect::<Vec<_>>().into_iter().rev().collect();
    let verified = window::wait_until(Duration::from_millis(1500), || norm(&read_text(&el, 1_000_000)).contains(&tail));
    Ok(json!({
        "verified": verified,
        "method": if paste { "clipboard" } else { "keyboard" },
        "focused": {"name": bstr(unsafe { el.CurrentName() }), "type": control_type(unsafe { el.CurrentControlType() }.unwrap_or(UIA_CustomControlTypeId))},
        "hint": if verified { None } else { Some("The focused control does not show the text. Focus the right control first (set_focus or click_element), or check with OCR.") },
    }))
}
