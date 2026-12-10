//! Running processes: list, inspect, terminate, restart, watch for changes.
use crate::ToolError;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::Duration;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

/// Process names by ID, loaded once per call that needs many lookups.
pub struct Names(HashMap<u32, String>);
impl Names {
    pub fn load() -> Self {
        let mut sys = System::new();
        sys.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
        Names(sys.processes().iter().map(|(pid, p)| (pid.as_u32(), p.name().to_string_lossy().into_owned())).collect())
    }
    pub fn name(&self, pid: u32) -> String {
        self.0.get(&pid).cloned().unwrap_or_default()
    }
}

fn system(details: bool) -> System {
    let mut sys = System::new();
    let kind = if details {
        ProcessRefreshKind::nothing()
            .with_exe(UpdateKind::OnlyIfNotSet)
            .with_cmd(UpdateKind::OnlyIfNotSet)
            .with_memory()
            .with_cpu()
    } else {
        ProcessRefreshKind::nothing().with_memory()
    };
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, kind);
    sys
}

pub fn exe_path(pid: u32) -> Option<String> {
    let mut sys = System::new();
    sys.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[Pid::from_u32(pid)]),
        true,
        ProcessRefreshKind::nothing().with_exe(UpdateKind::OnlyIfNotSet),
    );
    sys.process(Pid::from_u32(pid)).and_then(|p| p.exe()).map(|e| e.to_string_lossy().into_owned())
}

fn describe(pid: Pid, p: &sysinfo::Process) -> Value {
    json!({
        "process_id": pid.as_u32(),
        "name": p.name().to_string_lossy(),
        "exe": p.exe().map(|e| e.to_string_lossy().into_owned()),
        "memory_mb": p.memory() / (1024 * 1024),
        "cpu_percent": p.cpu_usage(),
        "parent_id": p.parent().map(|x| x.as_u32()),
        "started_at_s": p.start_time(),
        "status": p.status().to_string(),
    })
}

pub fn list(filter: Option<&str>, limit: usize) -> Value {
    let sys = system(true);
    let needle = filter.map(str::to_lowercase);
    let mut items: Vec<(&Pid, &sysinfo::Process)> = sys
        .processes()
        .iter()
        .filter(|(_, p)| {
            needle.as_ref().is_none_or(|n| {
                p.name().to_string_lossy().to_lowercase().contains(n)
                    || p.exe().is_some_and(|e| e.to_string_lossy().to_lowercase().contains(n))
            })
        })
        .collect();
    items.sort_by(|a, b| b.1.memory().cmp(&a.1.memory()));
    let total = items.len();
    let shown: Vec<Value> = items.into_iter().take(limit).map(|(pid, p)| describe(*pid, p)).collect();
    json!({"total": total, "processes": shown})
}

/// Resolves a process by ID, or by (part of) its name; the largest match wins.
pub fn resolve(target: &str) -> Result<(u32, String, Option<String>, Vec<String>), ToolError> {
    let sys = system(true);
    let found = if let Ok(id) = target.trim().parse::<u32>() {
        sys.process(Pid::from_u32(id)).map(|p| (Pid::from_u32(id), p))
    } else {
        let n = target.trim().to_lowercase();
        let mut hits: Vec<_> = sys
            .processes()
            .iter()
            .filter(|(_, p)| p.name().to_string_lossy().to_lowercase().trim_end_matches(".exe") == n.trim_end_matches(".exe"))
            .collect();
        if hits.is_empty() {
            hits = sys.processes().iter().filter(|(_, p)| p.name().to_string_lossy().to_lowercase().contains(&n)).collect();
        }
        hits.sort_by(|a, b| b.1.memory().cmp(&a.1.memory()));
        hits.first().map(|(pid, p)| (**pid, *p))
    };
    let (pid, p) = found.ok_or_else(|| ToolError::new("ProcessNotFound", format!("No running process matches '{target}'.")))?;
    Ok((
        pid.as_u32(),
        p.name().to_string_lossy().into_owned(),
        p.exe().map(|e| e.to_string_lossy().into_owned()),
        p.cmd().iter().skip(1).map(|a| a.to_string_lossy().into_owned()).collect(),
    ))
}

pub fn info(target: &str) -> Result<Value, ToolError> {
    let (pid, ..) = resolve(target)?;
    let sys = system(true);
    let p = sys.process(Pid::from_u32(pid)).ok_or_else(|| ToolError::new("ProcessNotFound", "The process exited."))?;
    let mut v = describe(Pid::from_u32(pid), p);
    v["arguments"] = json!(p.cmd().iter().skip(1).map(|a| a.to_string_lossy()).collect::<Vec<_>>());
    v["windows"] = json!(super::window::list().iter().filter(|w| w.pid == pid).map(|w| w.json()).collect::<Vec<_>>());
    Ok(v)
}

pub fn alive(pid: u32) -> bool {
    let mut sys = System::new();
    sys.refresh_processes_specifics(ProcessesToUpdate::Some(&[Pid::from_u32(pid)]), true, ProcessRefreshKind::nothing());
    sys.process(Pid::from_u32(pid)).is_some()
}

/// Terminates and verifies the process is gone.
pub fn kill(pid: u32) -> Result<Value, ToolError> {
    if pid == std::process::id() {
        return Err(ToolError::new("PolicyDenied", "Refusing to terminate the controller's own process."));
    }
    let sys = system(false);
    let p = sys.process(Pid::from_u32(pid)).ok_or_else(|| ToolError::new("ProcessNotFound", format!("Process {pid} is not running.")))?;
    if !p.kill() {
        return Err(ToolError::new("AccessDenied", format!("Windows refused to terminate process {pid} (it may run as administrator or be protected).")));
    }
    let gone = super::window::wait_until(Duration::from_secs(5), || !alive(pid));
    Ok(json!({"verified": gone, "process_id": pid, "terminated": gone}))
}

/// Terminates, then starts the same executable with the same arguments.
pub fn restart(target: &str) -> Result<Value, ToolError> {
    let (pid, name, exe, args) = resolve(target)?;
    let exe = exe.ok_or_else(|| ToolError::new("AccessDenied", format!("The executable path of {name} is not readable, so it cannot be restarted.")))?;
    let killed = kill(pid)?;
    if killed["verified"] != json!(true) {
        return Err(ToolError::new("RestartFailed", format!("{name} did not exit, so it was not restarted.")));
    }
    let child = std::process::Command::new(&exe)
        .args(&args)
        .spawn()
        .map_err(|e| ToolError::new("LaunchFailed", format!("Could not start {exe}: {e}")))?;
    let new_pid = child.id();
    let up = super::window::wait_until(Duration::from_secs(3), || alive(new_pid));
    Ok(json!({"verified": up, "old_process_id": pid, "process_id": new_pid, "exe": exe}))
}

pub fn snapshot() -> HashMap<u32, String> {
    Names::load().0
}
