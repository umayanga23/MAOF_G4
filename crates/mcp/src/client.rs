//! Runs one MCP server on this PC and speaks JSON-RPC with it over stdio.
//!
//! The server gets a small set of ordinary environment variables and the values
//! the user entered for it, nothing else from this app. It is started together
//! with everything it launches in a Windows job, so closing the session (or the
//! app, even after a crash) ends all of it.
use crate::store::{tool, Field, Tool, MAX_TOOLS};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::oneshot;

const PROTOCOL: &str = "2025-06-18";
/// The first start may download the package.
const START: Duration = Duration::from_secs(240);
const LIST: Duration = Duration::from_secs(30);
const CALL: Duration = Duration::from_secs(120);

/// Ordinary variables programs need to run; everything else stays private.
const PASSED_ON: &[&str] = &[
    "APPDATA", "COMSPEC", "HOME", "HOMEDRIVE", "HOMEPATH", "HTTPS_PROXY", "HTTP_PROXY", "LANG", "LOCALAPPDATA", "NO_PROXY", "NUMBER_OF_PROCESSORS",
    "OS", "PATH", "PATHEXT", "PROCESSOR_ARCHITECTURE", "PROGRAMDATA", "PROGRAMFILES", "PROGRAMFILES(X86)", "PROGRAMW6432", "SYSTEMDRIVE", "SYSTEMROOT",
    "TEMP", "TMP", "USERNAME", "USERPROFILE", "WINDIR",
];

/// Variables that would change how the program itself is loaded.
pub fn field_name_ok(name: &str) -> bool {
    let mut c = name.chars();
    c.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && c.all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !["NODE_OPTIONS", "PYTHONSTARTUP", "PYTHONPATH", "LD_PRELOAD"].iter().chain(PASSED_ON).any(|p| p.eq_ignore_ascii_case(name))
}

/// Finds a program the way a terminal would ("npx" → C:\…\npx.cmd).
pub fn find_program(name: &str) -> Option<PathBuf> {
    let given = Path::new(name);
    let endings: &[&str] = if cfg!(windows) && given.extension().is_none() { &["exe", "cmd", "bat"] } else { &[""] };
    let with = |base: PathBuf| endings.iter().map(move |e| if e.is_empty() { base.clone() } else { base.with_extension(e) }).find(|p| p.is_file());
    if given.is_absolute() {
        return with(given.into());
    }
    if given.components().count() != 1 {
        return None; // a relative path would depend on the current folder
    }
    std::env::split_paths(&std::env::var_os("PATH")?).filter(|d| d.is_absolute()).find_map(|d| with(d.join(name)))
}

type Waiting = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;

pub struct Session {
    stdin: tokio::sync::Mutex<ChildStdin>,
    waiting: Waiting,
    next: AtomicU64,
    closed: Arc<AtomicBool>,
    errors: Arc<Mutex<VecDeque<String>>>,
    secrets: Vec<String>,
    _child: Child,
    _job: Option<job::Job>,
}

impl Session {
    /// Starts the server and agrees on the protocol.
    pub async fn start(command: &str, args: &[String], fields: &[Field], folder: &Path) -> Result<Self, String> {
        let program = find_program(command).ok_or_else(|| format!("“{command}” is not installed on this PC."))?;
        std::fs::create_dir_all(folder).map_err(|e| format!("Could not create its folder: {e}"))?;
        if let Some(f) = fields.iter().find(|f| f.required && f.value.trim().is_empty()) {
            return Err(format!("{} needs a value.", f.name));
        }
        let fill = |arg: &String| fields.iter().filter(|f| f.argument).fold(arg.clone(), |a, f| a.replace(&format!("${{{}}}", f.name), &f.value));
        let mut cmd = Command::new(&program);
        cmd.args(args.iter().map(fill))
            .current_dir(folder)
            .env_clear()
            .envs(PASSED_ON.iter().filter_map(|n| std::env::var_os(n).map(|v| (*n, v))))
            .envs(fields.iter().filter(|f| !f.argument && !f.value.is_empty()).map(|f| (&f.name, &f.value)))
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000); // no console window
        let mut child = cmd.spawn().map_err(|e| format!("Could not start {}: {e}", program.display()))?;
        let job = job::Job::holding(&child);
        let (stdin, stdout, stderr) = (child.stdin.take().unwrap(), child.stdout.take().unwrap(), child.stderr.take().unwrap());
        let waiting: Waiting = Default::default();
        let closed = Arc::new(AtomicBool::new(false));
        let errors: Arc<Mutex<VecDeque<String>>> = Default::default();
        let log = errors.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).split(b'\n');
            while let Ok(Some(line)) = lines.next_segment().await {
                let line: String = String::from_utf8_lossy(&line).trim().chars().take(300).collect();
                if !line.is_empty() {
                    let mut log = log.lock().unwrap();
                    log.push_back(line);
                    if log.len() > 12 {
                        log.pop_front();
                    }
                }
            }
        });
        let session = Self {
            stdin: tokio::sync::Mutex::new(stdin),
            waiting: waiting.clone(),
            next: AtomicU64::new(1),
            closed: closed.clone(),
            errors,
            secrets: fields.iter().filter(|f| f.secret && f.value.len() > 3).map(|f| f.value.clone()).collect(),
            _child: child,
            _job: job,
        };
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).split(b'\n');
            while let Ok(Some(line)) = lines.next_segment().await {
                // Some servers print a banner on stdout; it is not a message.
                let Ok(v) = serde_json::from_slice::<Value>(&line) else { continue };
                // Requests from the server are not answered: this app offered it nothing.
                if v.get("method").is_some() {
                    continue;
                }
                let Some(reply) = v["id"].as_u64().and_then(|id| waiting.lock().unwrap().remove(&id)) else { continue };
                let _ = reply.send(match v.get("error") {
                    Some(e) => Err(e["message"].as_str().unwrap_or("unknown error").to_owned()),
                    None => Ok(v["result"].clone()),
                });
            }
            closed.store(true, Ordering::Release);
            waiting.lock().unwrap().clear(); // callers see that it stopped
        });
        let hello = json!({"protocolVersion": PROTOCOL, "capabilities": {}, "clientInfo": {"name": "maof", "version": env!("CARGO_PKG_VERSION")}});
        session.request("initialize", hello, START).await?;
        session.write(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).await?;
        Ok(session)
    }

    pub fn closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Text safe to show: without the secrets the user entered.
    fn clean(&self, text: String) -> String {
        self.secrets.iter().fold(text, |t, s| t.replace(s, "•••"))
    }

    async fn write(&self, message: &Value) -> Result<(), String> {
        let mut line = message.to_string();
        line.push('\n');
        let mut stdin = self.stdin.lock().await;
        let sent = async { stdin.write_all(line.as_bytes()).await?; stdin.flush().await }.await;
        sent.map_err(|_| self.stopped())
    }

    fn stopped(&self) -> String {
        let log: Vec<String> = self.errors.lock().unwrap().iter().cloned().collect();
        self.clean(format!("The tool's program stopped.{}", if log.is_empty() { String::new() } else { format!(" It said: {}", log.join(" / ")) }))
    }

    async fn request(&self, method: &str, params: Value, limit: Duration) -> Result<Value, String> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.waiting.lock().unwrap().insert(id, tx);
        if self.closed() {
            self.waiting.lock().unwrap().remove(&id);
            return Err(self.stopped());
        }
        self.write(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})).await?;
        match tokio::time::timeout(limit, rx).await {
            Ok(Ok(reply)) => reply.map_err(|e| self.clean(e)),
            Ok(Err(_)) => {
                // Its last words may still be on the way.
                tokio::time::sleep(Duration::from_millis(150)).await;
                Err(self.stopped())
            }
            Err(_) => {
                self.waiting.lock().unwrap().remove(&id);
                let _ = self.write(&json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": id, "reason": "timeout"}})).await;
                Err(format!("The tool did not answer within {} seconds.", limit.as_secs()))
            }
        }
    }

    pub async fn tools(&self) -> Result<Vec<Tool>, String> {
        let mut out: Vec<Tool> = Vec::new();
        let mut cursor = Value::Null;
        for _ in 0..20 {
            let params = if cursor.is_null() { json!({}) } else { json!({ "cursor": cursor }) };
            let page = self.request("tools/list", params, LIST).await?;
            for t in page["tools"].as_array().into_iter().flatten().filter_map(tool) {
                if !out.iter().any(|o| o.name == t.name) {
                    out.push(t);
                }
            }
            cursor = page["nextCursor"].clone();
            if cursor.is_null() || out.len() >= MAX_TOOLS {
                break;
            }
        }
        out.truncate(MAX_TOOLS);
        Ok(out)
    }

    /// Calls a tool. `Ok((worked, text))`; `Err` when the call itself failed.
    pub async fn call(&self, tool: &str, args: &Value) -> Result<(bool, String), String> {
        let reply = self.request("tools/call", json!({"name": tool, "arguments": args}), CALL).await?;
        let mut parts: Vec<String> = reply["content"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|c| match c["type"].as_str() {
                Some("text") => c["text"].as_str().unwrap_or("").to_owned(),
                Some("resource") => c["resource"]["text"].as_str().map_or_else(|| format!("[file {}]", c["resource"]["uri"].as_str().unwrap_or("")), str::to_owned),
                Some("resource_link") => format!("[link {}]", c["uri"].as_str().unwrap_or("")),
                Some(kind) => format!("[{kind} not shown]"),
                None => String::new(),
            })
            .filter(|s| !s.trim().is_empty())
            .collect();
        if parts.is_empty() && !reply["structuredContent"].is_null() {
            parts.push(reply["structuredContent"].to_string());
        }
        Ok((reply["isError"] != true, self.clean(parts.join("\n"))))
    }
}

#[cfg(windows)]
mod job {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::JobObjects::*;

    /// Ends every process in it when dropped or when this app ends.
    pub struct Job(HANDLE);
    // The handle is only closed, once, on drop.
    unsafe impl Send for Job {}
    unsafe impl Sync for Job {}
    impl Job {
        pub fn holding(child: &tokio::process::Child) -> Option<Self> {
            let process = HANDLE(child.raw_handle()?);
            // SAFETY: plain Win32 calls with a live process handle and a correctly sized struct.
            unsafe {
                let job = Self(CreateJobObjectW(None, None).ok()?);
                let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                SetInformationJobObject(job.0, JobObjectExtendedLimitInformation, &info as *const _ as *const _, std::mem::size_of_val(&info) as u32).ok()?;
                AssignProcessToJobObject(job.0, process).ok()?;
                Some(job)
            }
        }
    }
    impl Drop for Job {
        fn drop(&mut self) {
            // SAFETY: this type owns the handle.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}
#[cfg(not(windows))]
mod job {
    pub struct Job;
    impl Job {
        pub fn holding(_: &tokio::process::Child) -> Option<Self> {
            None
        }
    }
}
