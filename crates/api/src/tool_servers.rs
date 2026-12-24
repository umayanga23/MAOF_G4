//! Third-party tool servers: added by the user, given to agents one by one, and
//! run on this PC only while they are needed.
//!
//! Nothing is started or downloaded unless the user adds it. Keys go to the OS
//! credential store. An agent sees a server's tools only if the user gave it to
//! that agent, and sending, deleting or paying always waits for the user.
use crate::desktop::{Command, Service};
use domain::prototype::{Agent, ToolCall, ToolRisk, ToolSpec};
use llm::secrets;
use mcp::{client, registry::Found, store::PREFIX, Field, Server, Session, Store};
use observability::activity::Level;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// A server nobody used for this long is stopped; the next call starts it again.
const IDLE: Duration = Duration::from_secs(15 * 60);

#[derive(Default)]
struct Slot {
    /// Held while starting, so one server is never started twice.
    session: tokio::sync::Mutex<Option<Arc<Session>>>,
    used: Mutex<Option<Instant>>,
}

struct Hub {
    store: Store,
    slots: Mutex<HashMap<String, Arc<Slot>>>,
}

static HUB: OnceLock<Result<Hub, String>> = OnceLock::new();

/// Opens the saved servers (call once at start-up). Nothing is started.
pub fn init(dir: PathBuf) {
    let hub = HUB.get_or_init(|| Ok(Hub { store: Store::open(&dir)?, slots: Default::default() }));
    if let Err(e) = hub {
        crate::activity::system(Level::Error, "Your added tools could not be loaded", e.clone());
    }
}

fn hub() -> Result<&'static Hub, String> {
    match HUB.get() {
        Some(Ok(h)) => Ok(h),
        Some(Err(e)) => Err(e.clone()),
        None => Err("Added tools are not ready.".into()),
    }
}

/// A saved server as the app shows it. `saved` names the secrets that are
/// stored; their values never leave the credential store.
#[derive(Debug, Serialize)]
pub struct View {
    #[serde(flatten)]
    pub server: Server,
    /// Part of the app: it cannot be removed or edited.
    pub built_in: bool,
    pub saved: Vec<String>,
    pub agents: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct NewServer {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub registry_name: String,
    #[serde(default)]
    pub link: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub fields: Vec<Field>,
}

fn secret_id(server: &str, field: &str) -> String {
    format!("mcp.{server}.{field}")
}

/// Every usable tool: the built-in ones and those the user added.
fn enabled() -> Vec<Server> {
    let added = hub().map(|h| h.store.list()).unwrap_or_default();
    crate::knowledge::built_in().into_iter().chain(added).filter(|s| s.enabled).collect()
}

/// Tools of the servers these agents were given.
pub fn specs_for<'a>(agents: impl Iterator<Item = &'a Agent> + Clone) -> Vec<ToolSpec> {
    enabled().iter().filter(|s| agents.clone().any(|a| a.tools.contains(&s.group()))).flat_map(Server::specs).collect()
}

/// What the planner is told about each usable server, by group.
pub fn notes() -> BTreeMap<String, String> {
    enabled().iter().map(|s| (s.group(), s.summary())).collect()
}

/// Agents without the servers that are turned off or removed.
pub fn usable(mut agents: Vec<Agent>) -> Vec<Agent> {
    let groups: Vec<String> = enabled().iter().map(Server::group).collect();
    for a in &mut agents {
        a.tools.retain(|t| !t.starts_with(PREFIX) || groups.contains(t));
    }
    agents
}

/// The server's fields with their secret values, for starting it.
fn filled(server: &Server) -> Result<Vec<Field>, String> {
    server
        .fields
        .iter()
        .cloned()
        .map(|mut f| {
            if f.secret {
                f.value = secrets::store().get(&secret_id(&server.id, &f.name))?.unwrap_or_default();
            }
            Ok(f)
        })
        .collect()
}

fn slot(hub: &Hub, id: &str) -> Arc<Slot> {
    hub.slots.lock().unwrap_or_else(|e| e.into_inner()).entry(id.to_owned()).or_default().clone()
}

/// Ends every running server (call when the program closes). Without it, a
/// runtime that waits for its threads would wait for servers that wait for us.
pub fn shutdown() {
    let Ok(hub) = hub() else { return };
    let slots: Vec<Arc<Slot>> = hub.slots.lock().unwrap_or_else(|e| e.into_inner()).values().cloned().collect();
    for slot in slots {
        // One that is still starting ends with the process (its Windows job).
        if let Ok(mut session) = slot.session.try_lock() {
            session.take();
        }
    }
}

async fn stop(hub: &Hub, id: &str) {
    let slot = slot(hub, id);
    slot.session.lock().await.take();
}

async fn session(server: &Server) -> Result<Arc<Session>, String> {
    let hub = hub()?;
    let slot = slot(hub, &server.id);
    *slot.used.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
    let mut current = slot.session.lock().await;
    if let Some(s) = current.as_ref().filter(|s| !s.closed()) {
        return Ok(s.clone());
    }
    current.take();
    let started = Arc::new(Session::start(&server.command, &server.args, &filled(server)?, &hub.store.folder(&server.id)).await?);
    *current = Some(started.clone());
    drop(current);
    let (watched, mine) = (slot.clone(), Arc::downgrade(&started));
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            let mut current = watched.session.lock().await;
            // Stopped or replaced meanwhile: that one has its own watcher.
            if !current.as_ref().is_some_and(|s| std::ptr::eq(Arc::as_ptr(s), mine.as_ptr())) {
                return;
            }
            let idle = watched.used.lock().unwrap_or_else(|e| e.into_inner()).is_none_or(|t| t.elapsed() > IDLE);
            // A call in progress holds its own reference.
            if idle && current.as_ref().is_some_and(|s| Arc::strong_count(s) == 1) {
                current.take();
                return;
            }
        }
    });
    Ok(started)
}

fn check(new: &NewServer) -> Result<(), String> {
    if new.name.trim().is_empty() || new.name.len() > 80 {
        return Err("Give the tool a name (up to 80 characters).".into());
    }
    if new.command.trim().is_empty() || new.args.len() > 40 || new.args.iter().any(|a| a.len() > 1000) {
        return Err("Enter the command that starts the tool.".into());
    }
    for f in &new.fields {
        if !client::field_name_ok(&f.name) {
            return Err(format!("“{}” cannot be used as a setting name.", f.name));
        }
        if f.required && f.value.trim().is_empty() {
            return Err(format!("Fill in {}.", f.name));
        }
        if f.value.len() > 4000 || f.value.contains(['\0', '\n', '\r']) {
            return Err(format!("The value of {} is not usable.", f.name));
        }
    }
    Ok(())
}

pub async fn search(query: &str) -> Result<Vec<Found>, String> {
    mcp::registry::search(query).await
}

/// Runs an approved call of a third-party tool; the reply is JSON text.
pub async fn call(call: &ToolCall) -> Result<String, String> {
    let (server, tool) = enabled()
        .into_iter()
        .find_map(|s| {
            let tool = s.tools.iter().find(|t| s.agent_name(&t.name) == call.tool)?.clone();
            Some((s, tool))
        })
        .ok_or("This tool was turned off or removed.")?;
    let args: Value = serde_json::from_str(&call.arguments).map_err(|e| format!("InvalidArguments: {e}"))?;
    let s = session(&server).await.map_err(|e| format!("{} could not start: {e}", server.name))?;
    Ok(match s.call(&tool.name, &mcp::schema::restore(&args, &tool.schema)).await {
        Ok((worked, text)) => reply(worked, &text, orchestrator::prototype::agent_tools::RESULT_KEPT),
        Err(e) => reply(false, &e, orchestrator::prototype::agent_tools::RESULT_KEPT),
    })
}

/// The reply an agent sees, at most `budget` characters of valid JSON.
fn reply(worked: bool, text: &str, budget: usize) -> String {
    let total = text.chars().count();
    let mut keep = total.min(budget);
    loop {
        let shown: String = text.chars().take(keep).collect();
        let shown = if keep < total { format!("{shown} … (first {keep} of {total} characters)") } else if total == 0 { "Done; it returned nothing.".into() } else { shown };
        let out = json!({"success": worked, if worked { "message" } else { "error" }: shown}).to_string();
        if out.chars().count() <= budget || keep == 0 {
            return out;
        }
        keep = keep * 4 / 5;
    }
}

impl Service {
    pub async fn tool_servers(&self) -> Result<Vec<View>, String> {
        let agents = self.snapshot().await.workspace.agents;
        let added = hub()?.store.list().into_iter().map(|s| (s, false));
        crate::knowledge::built_in()
            .into_iter()
            .map(|s| (s, true))
            .chain(added)
            .map(|(server, built_in)| {
                let mut saved = Vec::new();
                for f in server.fields.iter().filter(|f| f.secret) {
                    if secrets::store().get(&secret_id(&server.id, &f.name))?.is_some() {
                        saved.push(f.name.clone());
                    }
                }
                let group = server.group();
                Ok(View { built_in, saved, agents: agents.iter().filter(|a| a.tools.contains(&group)).map(|a| a.id.clone()).collect(), server })
            })
            .collect()
    }

    /// Starts a server the user chose, reads its tools, and saves it if that worked.
    pub async fn add_tool_server(&self, new: NewServer) -> Result<String, String> {
        check(&new)?;
        let hub = hub()?;
        let mut server = Server {
            id: hub.store.new_id(&new.name),
            name: new.name.trim().into(),
            description: new.description.chars().take(300).collect(),
            registry_name: new.registry_name,
            link: new.link,
            command: new.command.trim().into(),
            args: new.args,
            fields: new.fields,
            enabled: true,
            tools: vec![],
        };
        let trial = Session::start(&server.command, &server.args, &server.fields, &hub.store.folder(&server.id)).await?;
        server.tools = trial.tools().await?;
        drop(trial);
        if server.tools.is_empty() {
            return Err("It started, but it offers no tools an agent could use.".into());
        }
        let secrets_of: Vec<(String, String)> =
            server.fields.iter().filter(|f| f.secret && !f.value.is_empty()).map(|f| (secret_id(&server.id, &f.name), f.value.clone())).collect();
        let (id, name, count) = (server.id.clone(), server.name.clone(), server.tools.len());
        let saved = secrets_of.iter().try_for_each(|(k, v)| secrets::store().set(k, v)).and_then(|_| {
            hub.store.change(|all| {
                if all.iter().any(|s| s.id == server.id) {
                    return Err("Another tool with this name was just added. Try again.".into());
                }
                all.push(server);
                Ok(())
            })
        });
        if let Err(e) = saved {
            for (k, _) in &secrets_of {
                let _ = secrets::store().delete(k);
            }
            return Err(e);
        }
        crate::activity::system(Level::Success, format!("Added the tool {name}"), format!("It offers {count} action(s). Agents can use it once you give it to them."));
        Ok(id)
    }

    /// Starts it again, optionally with new settings, and reads its tools anew.
    /// The user's "ask me first" choices are kept. An empty secret keeps the saved one.
    pub async fn refresh_tool_server(&self, id: &str, values: BTreeMap<String, String>) -> Result<usize, String> {
        let hub = hub()?;
        let mut server = hub.store.get(id).ok_or("This tool was removed.")?;
        let mut fields = filled(&server)?;
        for f in &mut fields {
            if let Some(v) = values.get(&f.name).filter(|v| !f.secret || !v.is_empty()) {
                f.value = v.clone();
            }
        }
        check(&NewServer { name: server.name.clone(), description: String::new(), registry_name: String::new(), link: String::new(), command: server.command.clone(), args: server.args.clone(), fields: fields.clone() })?;
        // Two copies could fight over the same files (a browser profile, for example).
        stop(hub, id).await;
        let trial = Session::start(&server.command, &server.args, &fields, &hub.store.folder(id)).await?;
        let mut tools = trial.tools().await?;
        drop(trial);
        for t in &mut tools {
            if let Some(old) = server.tools.iter().find(|o| o.name == t.name).filter(|_| !t.always_ask) {
                t.risk = old.risk;
            }
        }
        for f in fields.iter().filter(|f| f.secret && values.get(&f.name).is_some_and(|v| !v.is_empty())) {
            secrets::store().set(&secret_id(id, &f.name), &f.value)?;
        }
        server.tools = tools;
        server.fields = fields;
        let count = server.tools.len();
        hub.store.change(|all| {
            *all.iter_mut().find(|s| s.id == id).ok_or("This tool was removed.")? = server;
            Ok(())
        })?;
        Ok(count)
    }

    pub async fn set_tool_server_enabled(&self, id: &str, on: bool) -> Result<(), String> {
        let hub = hub()?;
        hub.store.change(|all| {
            all.iter_mut().find(|s| s.id == id).ok_or("This tool was removed.")?.enabled = on;
            Ok(())
        })?;
        if !on {
            stop(hub, id).await;
        }
        Ok(())
    }

    /// Whether the user is asked before an agent uses this tool.
    pub async fn set_tool_ask(&self, id: &str, tool: &str, ask: bool) -> Result<(), String> {
        hub()?.store.change(|all| {
            let t = all.iter_mut().find(|s| s.id == id).and_then(|s| s.tools.iter_mut().find(|t| t.name == tool)).ok_or("This tool was removed.")?;
            if t.always_ask && !ask {
                return Err("This action sends, deletes or pays, so you are always asked.".into());
            }
            t.risk = if ask { ToolRisk::Destructive } else { ToolRisk::Act };
            Ok(())
        })
    }

    /// Gives a server to an agent, or takes it back.
    pub async fn give_tool_server(&self, id: &str, agent_id: &str, give: bool) -> Result<(), String> {
        let own = crate::knowledge::built_in().into_iter().find(|s| s.id == id);
        let server = own.or(hub()?.store.get(id)).ok_or("This tool was removed.")?;
        let mut agent = self.snapshot().await.workspace.agents.into_iter().find(|a| a.id == agent_id).ok_or("This agent no longer exists.")?;
        if give && agent.external.is_some() {
            return Err("External agents use their own tools.".into());
        }
        agent.tools.retain(|t| *t != server.group());
        if give {
            agent.tools.push(server.group());
        }
        self.command(Command::SaveAgent { agent }).await
    }

    /// Removes it everywhere: agents, saved keys and the list. Files it made stay.
    pub async fn remove_tool_server(&self, id: &str) -> Result<(), String> {
        let hub = hub()?;
        let server = hub.store.get(id).ok_or("This tool was already removed.")?;
        stop(hub, id).await;
        for agent in self.snapshot().await.workspace.agents.iter().filter(|a| a.tools.contains(&server.group())) {
            self.give_tool_server(id, &agent.id, false).await?;
        }
        for f in server.fields.iter().filter(|f| f.secret) {
            secrets::store().delete(&secret_id(id, &f.name))?;
        }
        hub.store.change(|all| {
            all.retain(|s| s.id != id);
            Ok(())
        })?;
        crate::activity::system(Level::Info, format!("Removed the tool {}", server.name), "Its saved keys were deleted and no agent can use it any more.".to_string());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_replies_stay_valid_and_within_the_limit() {
        let long = "line \"quoted\"\n".repeat(2000);
        let r = reply(true, &long, 4000);
        assert!(r.chars().count() <= 4000);
        let v: Value = serde_json::from_str(&r).unwrap();
        assert!(v["success"] == true && v["message"].as_str().unwrap().contains("characters)"));
        assert_eq!(serde_json::from_str::<Value>(&reply(false, "no", 4000)).unwrap(), json!({"success": false, "error": "no"}));
    }
}
