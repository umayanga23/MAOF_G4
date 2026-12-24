//! The user's tool servers, kept in one JSON file. Secret values are not in it:
//! a secret field only says that a value is expected (see `api::tool_servers`).
use crate::schema;
use domain::prototype::{ToolRisk, ToolSpec};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Group (and agent entry) prefix of third-party tools.
pub const PREFIX: &str = "mcp:";
const MAX_SERVERS: usize = 24;
pub const MAX_TOOLS: usize = 80;

/// A value a server needs: an environment variable, or a part of its command
/// line written as `${NAME}`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Field {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub secret: bool,
    /// Fills `${NAME}` in the arguments instead of being an environment variable.
    #[serde(default)]
    pub argument: bool,
    /// Always empty for a saved secret.
    #[serde(default)]
    pub value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Tool {
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// The server's own input schema.
    pub schema: Value,
    pub risk: ToolRisk,
    /// Sends, deletes, shares or pays: the user is always asked.
    #[serde(default)]
    pub always_ask: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Server {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// The registry name it was added from; empty when added by hand.
    #[serde(default)]
    pub registry_name: String,
    #[serde(default)]
    pub link: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub fields: Vec<Field>,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub tools: Vec<Tool>,
}

impl Server {
    pub fn group(&self) -> String {
        format!("{PREFIX}{}", self.id)
    }
    /// The name agents call a tool by: unique across servers.
    pub fn agent_name(&self, tool: &str) -> String {
        format!("{}__{tool}", self.id)
    }
    /// This server's tools as agents see them.
    pub fn specs(&self) -> Vec<ToolSpec> {
        self.tools
            .iter()
            .map(|t| ToolSpec {
                name: self.agent_name(&t.name),
                group: self.group(),
                description: t.description.clone(),
                input_schema: schema::for_agent(&t.schema).to_string(),
                risk: t.risk,
            })
            .collect()
    }
    /// One line for the planner.
    pub fn summary(&self) -> String {
        let names: Vec<&str> = self.tools.iter().map(|t| t.name.as_str()).take(12).collect();
        let about: String = self.description.chars().take(120).collect();
        let more = self.tools.len().saturating_sub(names.len());
        format!("{}: {about}; can: {}{}", self.name, names.join(", "), if more > 0 { format!(" and {more} more") } else { String::new() })
    }
}

/// Words in a tool's name that mean something leaves the PC or cannot be undone.
const ALWAYS_ASK: &[&str] = &[
    "send", "reply", "forward", "post", "publish", "share", "invite", "delete", "remove", "trash", "purge", "erase",
    "pay", "payment", "purchase", "buy", "checkout", "transfer", "withdraw", "refund", "unsafe",
];

/// Publishers sometimes forget to mark a password as secret: its name says so.
pub fn looks_secret(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    ["SECRET", "PASSWORD", "PASSWD", "PASSPHRASE", "TOKEN", "APIKEY", "CREDENTIAL"].iter().any(|w| name.contains(w)) || name.split('_').any(|w| ["KEY", "PASS", "PWD", "PIN"].contains(&w))
}

/// The words of a tool name: "sendMessage" and "send_message" → send, message.
fn words(name: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut last_lower = false;
    for c in name.chars() {
        if !c.is_alphanumeric() || (c.is_uppercase() && last_lower) {
            out.push(String::new());
        }
        if c.is_alphanumeric() {
            out.last_mut().unwrap().extend(c.to_lowercase());
        }
        last_lower = c.is_lowercase() || c.is_numeric();
    }
    out.retain(|w| !w.is_empty());
    out
}

/// A tool as its server describes it. The server's own hints are not proof, so
/// only a clear "read only" skips asking, and never for a sending or deleting name.
pub fn tool(v: &Value) -> Option<Tool> {
    let name = v["name"].as_str()?.trim();
    // Names are used in model replies; the MCP rules allow only these characters.
    if name.is_empty() || name.len() > 100 || !name.chars().all(|c| c.is_ascii_alphanumeric() || "_-./".contains(c)) {
        return None;
    }
    let always_ask = words(name).iter().any(|w| ALWAYS_ASK.contains(&w.as_str()));
    let reads = v["annotations"]["readOnlyHint"] == true;
    let description: String = v["description"].as_str().unwrap_or("").split_whitespace().collect::<Vec<_>>().join(" ").chars().take(600).collect();
    Some(Tool {
        name: name.into(),
        description,
        schema: v["inputSchema"].clone(),
        risk: if reads && !always_ask { ToolRisk::Observe } else { ToolRisk::Destructive },
        always_ask,
    })
}

pub struct Store {
    dir: PathBuf,
    servers: Mutex<Vec<Server>>,
}

impl Store {
    pub fn open(dir: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
        let file = dir.join("servers.json");
        let servers = match std::fs::read(&file) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| format!("{} is damaged: {e}", file.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => vec![],
            Err(e) => return Err(format!("Could not read {}: {e}", file.display())),
        };
        Ok(Self { dir: dir.into(), servers: Mutex::new(servers) })
    }
    /// A private working folder for a server.
    pub fn folder(&self, id: &str) -> PathBuf {
        self.dir.join("servers").join(id)
    }
    pub fn list(&self) -> Vec<Server> {
        self.servers.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    pub fn get(&self, id: &str) -> Option<Server> {
        self.list().into_iter().find(|s| s.id == id)
    }
    /// Changes the list and saves it; nothing changes if it cannot be saved.
    pub fn change<T>(&self, edit: impl FnOnce(&mut Vec<Server>) -> Result<T, String>) -> Result<T, String> {
        let mut now = self.servers.lock().unwrap_or_else(|e| e.into_inner());
        let mut next = now.clone();
        let out = edit(&mut next)?;
        if next.len() > MAX_SERVERS {
            return Err(format!("At most {MAX_SERVERS} tools can be added."));
        }
        for f in next.iter_mut().flat_map(|s| &mut s.fields).filter(|f| f.secret) {
            f.value.clear();
        }
        let text = serde_json::to_vec_pretty(&next).map_err(|e| e.to_string())?;
        let (file, temp) = (self.dir.join("servers.json"), self.dir.join("servers.json.tmp"));
        std::fs::write(&temp, text).and_then(|_| std::fs::rename(&temp, &file)).map_err(|e| format!("Could not save the tools: {e}"))?;
        *now = next;
        Ok(out)
    }
    /// A short, unused ID from a display name.
    pub fn new_id(&self, name: &str) -> String {
        let base: String = words(name).into_iter().filter(|w| w.is_ascii() && !["mcp", "server"].contains(&w.as_str())).collect::<Vec<_>>().join("-").chars().take(24).collect();
        let base = base.trim_matches('-');
        // These already mean something in plans.
        let base = if base.is_empty() || ["none", "pc", "desktop", "my-files", "web-search"].contains(&base) { "tool" } else { base };
        let used = self.list();
        (1..).map(|n| if n == 1 { base.to_owned() } else { format!("{base}-{n}") }).find(|id| !used.iter().any(|s| s.id == *id)).unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sending_and_deleting_always_ask_whatever_the_server_claims() {
        let t = |name: &str, reads: bool| tool(&json!({"name": name, "inputSchema": {}, "annotations": {"readOnlyHint": reads}})).unwrap();
        assert_eq!(t("search_mail", true).risk, ToolRisk::Observe);
        assert_eq!(t("browser_click", false).risk, ToolRisk::Destructive);
        assert!(!t("browser_click", false).always_ask);
        for name in ["send_email", "sendMessage", "messages.delete", "PAY-invoice"] {
            assert!(t(name, true).always_ask && t(name, true).risk == ToolRisk::Destructive, "{name}");
        }
        assert!(!t("list_senders", true).always_ask);
        assert!(["MAIL_PASSWORD", "OPENAI_API_KEY", "gh_token"].iter().all(|n| looks_secret(n)));
        assert!(!["MAIL_USER", "KEYBOARD", "REGION"].iter().any(|n| looks_secret(n)));
        assert!(tool(&json!({"name": "bad name\n"})).is_none());
    }

    #[test]
    fn secrets_are_never_written_and_ids_are_unique() {
        let dir = std::env::temp_dir().join(format!("maof-mcp-store-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Store::open(&dir).unwrap();
        assert_eq!(store.new_id("Gmail MCP Server"), "gmail");
        assert_eq!(store.new_id("pc"), "tool");
        let field = Field { name: "KEY".into(), secret: true, value: "top-secret".into(), ..Default::default() };
        store.change(|s| { s.push(Server { id: "gmail".into(), name: "Gmail".into(), command: "x".into(), fields: vec![field], ..Default::default() }); Ok(()) }).unwrap();
        assert!(!std::fs::read_to_string(dir.join("servers.json")).unwrap().contains("top-secret"));
        assert_eq!(store.new_id("Gmail"), "gmail-2");
        assert_eq!(Store::open(&dir).unwrap().list().len(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
