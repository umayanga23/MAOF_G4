//! Installed-application discovery, all at runtime:
//! * the Shell "AppsFolder" (every Start-menu app: Win32, Store/UWP, PWA),
//! * the Uninstall registry keys (machine, 32-bit and per-user),
//! * on search only: a bounded scan of Program Files for matching executables.
//! Launching goes through the Shell, so any discovered app starts the way the
//! Start menu would start it. Nothing is hardcoded.
use super::{com, from_wide, wide, window};
use crate::ToolError;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Registry::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

#[derive(Debug, Clone)]
pub struct App {
    /// "shell:<AppsFolder id>" or "exe:<path>".
    pub id: String,
    pub name: String,
    pub source: &'static str,
    pub publisher: Option<String>,
    pub location: Option<String>,
}
impl App {
    fn json(&self) -> Value {
        json!({"application": self.id, "name": self.name, "source": self.source, "publisher": self.publisher, "location": self.location})
    }
}

fn take(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    unsafe {
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

fn apps_folder() -> Vec<App> {
    com();
    let mut out = Vec::new();
    unsafe {
        let Ok(folder) = SHCreateItemFromParsingName::<_, _, IShellItem>(windows::core::w!("shell:AppsFolder"), None) else {
            return out;
        };
        let Ok(items) = folder.BindToHandler::<_, IEnumShellItems>(None, &BHID_EnumItems) else {
            return out;
        };
        loop {
            let mut batch = [None];
            let mut fetched = 0u32;
            if items.Next(&mut batch, Some(&mut fetched)).is_err() || fetched == 0 {
                break;
            }
            let Some(item) = batch[0].take() else { break };
            let name = item.GetDisplayName(SIGDN_NORMALDISPLAY).map(take).unwrap_or_default();
            let id = item.GetDisplayName(SIGDN_PARENTRELATIVEPARSING).map(take).unwrap_or_default();
            if !name.is_empty() && !id.is_empty() {
                out.push(App {
                    id: format!("shell:{id}"),
                    name,
                    source: "start_menu",
                    publisher: None,
                    location: None,
                });
            }
        }
    }
    out
}

fn reg_string(key: HKEY, sub: &str, value: &str) -> Option<String> {
    let sub = wide(sub);
    let value = wide(value);
    let mut buf = vec![0u16; 1024];
    let mut len = (buf.len() * 2) as u32;
    let status = unsafe {
        RegGetValueW(
            key,
            PCWSTR(sub.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut len),
        )
    };
    if status.is_ok() {
        let s = from_wide(&buf);
        (!s.trim().is_empty()).then_some(s)
    } else {
        None
    }
}

fn uninstall_entries() -> Vec<App> {
    let roots = [
        (HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall"),
        (HKEY_LOCAL_MACHINE, r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall"),
        (HKEY_CURRENT_USER, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall"),
    ];
    let mut out = Vec::new();
    for (root, path) in roots {
        let mut key = HKEY::default();
        let p = wide(path);
        if unsafe { RegOpenKeyExW(root, PCWSTR(p.as_ptr()), Some(0), KEY_READ, &mut key) }.is_err() {
            continue;
        }
        for i in 0.. {
            let mut name = [0u16; 512];
            let mut len = name.len() as u32;
            let status = unsafe { RegEnumKeyExW(key, i, Some(PWSTR(name.as_mut_ptr())), &mut len, None, None, None, None) };
            if status.is_err() {
                break;
            }
            let sub = from_wide(&name);
            let Some(display) = reg_string(key, &sub, "DisplayName") else { continue };
            if reg_string(key, &sub, "SystemComponent").is_some() {
                continue;
            }
            let icon = reg_string(key, &sub, "DisplayIcon").map(|s| s.split(',').next().unwrap_or("").trim_matches('"').to_owned());
            let exe = icon.filter(|i| i.to_lowercase().ends_with(".exe") && Path::new(i).exists());
            out.push(App {
                id: exe.as_ref().map(|e| format!("exe:{e}")).unwrap_or_default(),
                name: display,
                source: "installed_programs",
                publisher: reg_string(key, &sub, "Publisher"),
                location: reg_string(key, &sub, "InstallLocation"),
            });
        }
        unsafe {
            let _ = RegCloseKey(key);
        }
    }
    out
}

/// Every discoverable app, de-duplicated by name (Start-menu entries win,
/// enriched with publisher/location from the registry).
pub fn all() -> Vec<App> {
    let mut apps = apps_folder();
    let mut by_name: HashMap<String, usize> = apps.iter().enumerate().map(|(i, a)| (a.name.to_lowercase(), i)).collect();
    for e in uninstall_entries() {
        match by_name.get(&e.name.to_lowercase()) {
            Some(&i) => {
                apps[i].publisher = apps[i].publisher.take().or(e.publisher);
                apps[i].location = apps[i].location.take().or(e.location);
            }
            None if !e.id.is_empty() => {
                by_name.insert(e.name.to_lowercase(), apps.len());
                apps.push(e);
            }
            None => {}
        }
    }
    apps.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    apps
}

pub fn list(limit: usize) -> Value {
    let apps = all();
    json!({"total": apps.len(), "applications": apps.iter().take(limit).map(App::json).collect::<Vec<_>>()})
}

fn score(name: &str, query: &str) -> Option<u32> {
    let (n, q) = (name.to_lowercase(), query.to_lowercase());
    if n == q {
        Some(0)
    } else if n.starts_with(&q) {
        Some(1)
    } else if n.split(|c: char| !c.is_alphanumeric()).any(|w| w.starts_with(&q)) {
        Some(2)
    } else if n.contains(&q) {
        Some(3)
    } else {
        None
    }
}

/// Bounded scan of the Program Files folders for executables matching `query`.
fn scan_program_files(query: &str, limit: usize) -> Vec<App> {
    let roots: Vec<PathBuf> = ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"]
        .iter()
        .filter_map(|v| std::env::var_os(v).map(PathBuf::from))
        .map(|p| if p.ends_with("Local") { p.join("Programs") } else { p })
        .collect();
    let q = query.to_lowercase();
    let mut out = Vec::new();
    let mut seen = 0usize;
    let mut stack: Vec<(PathBuf, u32)> = roots.into_iter().map(|r| (r, 0)).collect();
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            seen += 1;
            if seen > 40_000 || out.len() >= limit {
                return out;
            }
            let path = e.path();
            let Ok(kind) = e.file_type() else { continue };
            if kind.is_dir() && depth < 3 {
                stack.push((path, depth + 1));
            } else if kind.is_file() && path.extension().is_some_and(|x| x.eq_ignore_ascii_case("exe")) {
                let stem = path.file_stem().unwrap_or_default().to_string_lossy().to_lowercase();
                if stem.contains(&q) && !stem.contains("unins") && !stem.contains("setup") && !stem.contains("update") {
                    out.push(App {
                        id: format!("exe:{}", path.display()),
                        name: path.file_stem().unwrap_or_default().to_string_lossy().into_owned(),
                        source: "program_files",
                        publisher: None,
                        location: path.parent().map(|p| p.display().to_string()),
                    });
                }
            }
        }
    }
    out
}

/// What a model typed as an app, reduced to a name to search for:
/// "shell:Notepad.exe", "exe:C:\\x\\notepad.exe" or "notepad.exe" become "notepad".
fn plain_name(query: &str) -> String {
    let q = query.trim();
    let q = q.strip_prefix("shell:").or_else(|| q.strip_prefix("exe:")).unwrap_or(q);
    let q = q.rsplit(['\\', '/']).next().unwrap_or(q).trim();
    let lower = q.to_ascii_lowercase();
    if lower.ends_with(".exe") { q[..q.len() - 4].to_owned() } else { q.to_owned() }
}

/// A program on the system PATH (Notepad, Calculator, cmd…), by exact file name.
fn on_path(name: &str) -> Option<App> {
    if name.is_empty() || name.contains(['\\', '/', ':']) {
        return None;
    }
    let file = format!("{name}.exe");
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(&file))
        .find(|p| p.is_file())
        .map(|path| App {
            id: format!("exe:{}", path.display()),
            name: name.to_owned(),
            source: "system_path",
            publisher: None,
            location: path.parent().map(|p| p.display().to_string()),
        })
}

pub fn search(query: &str, limit: usize) -> Result<Value, ToolError> {
    let query = &plain_name(query);
    if query.trim().is_empty() {
        return Err(ToolError::new("InvalidArguments", "Give a search query."));
    }
    let mut hits: Vec<(u32, App)> = all().into_iter().filter_map(|a| score(&a.name, query).map(|s| (s, a))).collect();
    hits.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.name.len().cmp(&b.1.name.len())));
    let mut apps: Vec<App> = hits.into_iter().map(|(_, a)| a).take(limit).collect();
    if apps.is_empty() {
        apps = scan_program_files(query.trim(), limit);
    }
    if apps.is_empty() {
        apps.extend(on_path(query.trim()));
    }
    let running: Vec<Value> = window::list()
        .into_iter()
        .filter(|w| score(&w.title, query).is_some() || score(&w.process, query).is_some())
        .map(|w| w.json())
        .collect();
    Ok(json!({"applications": apps.iter().map(App::json).collect::<Vec<_>>(), "open_windows": running}))
}

/// Starts an app (an `application` id from list/search, or a name to search
/// for) and verifies it by waiting for a new window or a newly focused one.
pub fn launch(target: &str, timeout: Duration, policy: &crate::Policy) -> Result<Value, ToolError> {
    // An ID is used as given only if it is real: a listed app, or an existing
    // program file. Anything else (a guessed "shell:Notepad.exe") is a name.
    let known = match target.split_once(':') {
        Some(("shell", _)) => all().into_iter().any(|a| a.id == target),
        Some(("exe", path)) => std::path::Path::new(path).is_file(),
        _ => false,
    };
    let app = if known {
        App { id: target.to_owned(), name: target.split_once(':').unwrap().1.to_owned(), source: "given", publisher: None, location: None }
    } else {
        let found = search(target, 1)?;
        let first = found["applications"].get(0).cloned().ok_or_else(|| {
            ToolError::new("ApplicationNotFound", format!("No installed application matches '{target}'. Use search_applications."))
        })?;
        App {
            id: first["application"].as_str().unwrap_or_default().to_owned(),
            name: first["name"].as_str().unwrap_or_default().to_owned(),
            source: "search",
            publisher: None,
            location: None,
        }
    };
    policy.allows(&[&app.name, &app.id]).map_err(|m| ToolError::new("PolicyDenied", m))?;
    let before: HashSet<usize> = window::list().iter().map(|w| w.hwnd.0 as usize).collect();
    let fg_before = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
    let file = if let Some(id) = app.id.strip_prefix("shell:") {
        format!("shell:AppsFolder\\{id}")
    } else {
        app.id.trim_start_matches("exe:").to_owned()
    };
    com();
    let (verb, f) = (wide("open"), wide(&file));
    let result = unsafe { ShellExecuteW(None, PCWSTR(verb.as_ptr()), PCWSTR(f.as_ptr()), None, None, SW_SHOWNORMAL) };
    if (result.0 as isize) <= 32 {
        return Err(ToolError::new("LaunchFailed", format!("Windows could not start '{}' (code {}).", app.name, result.0 as isize)));
    }
    let mut opened = Vec::new();
    let found = window::wait_until(timeout, || {
        opened = window::list().into_iter().filter(|w| !before.contains(&(w.hwnd.0 as usize))).collect();
        !opened.is_empty()
            || unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() } != fg_before
    });
    if opened.is_empty() {
        // Single-instance apps focus their existing window instead.
        let fg = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
        if let Some(w) = window::info(fg, &super::process::Names::load()) {
            if fg != fg_before {
                opened.push(w);
            }
        }
    }
    // Leave the app ready to use: its window in front, reported as it is now.
    if let Some(w) = opened.first_mut() {
        window::focus(w.hwnd);
        if let Some(now) = window::info(w.hwnd, &super::process::Names::load()) {
            *w = now;
        }
    }
    Ok(json!({
        "verified": found && !opened.is_empty(),
        "application": app.id,
        "name": app.name,
        "windows": opened.iter().map(|w| w.json()).collect::<Vec<_>>(),
        "hint": if opened.is_empty() { Some("No window appeared yet. The app may still be starting, may run in the background or tray, or may need a moment; use wait_for_window.") } else { Some("The app is open and in front. Do not launch it again; use this window handle for the next step.") },
    }))
}

#[cfg(test)]
mod name_tests {
    #[test]
    fn guessed_ids_and_file_names_become_plain_names() {
        assert_eq!(super::plain_name("shell:Notepad.exe"), "Notepad");
        assert_eq!(super::plain_name(r"exe:C:\\Windows\\notepad.EXE"), "notepad");
        assert_eq!(super::plain_name(" Paint "), "Paint");
    }
    #[test]
    fn programs_on_the_path_are_found_and_guessed_ids_still_launchable() {
        // cmd.exe is on the PATH of every Windows install.
        let app = super::on_path("cmd").expect("cmd on PATH");
        assert!(app.id.to_ascii_lowercase().ends_with("cmd.exe"));
        let found = super::search("shell:cmd.exe", 3).unwrap();
        assert!(!found["applications"].as_array().unwrap().is_empty(), "{found}");
    }
}
