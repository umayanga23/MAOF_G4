//! Search in the official public MCP registry. Only the search words are sent.
//! Anyone can publish there, so results carry what helps the user judge them:
//! who published it, what would run, what it asks for and how much it is used.
use crate::client::{field_name_ok, find_program};
use crate::store::{looks_secret, Field};
use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

const REGISTRY: &str = "https://registry.modelcontextprotocol.io/v0/servers";
const DOWNLOADS: &str = "https://api.npmjs.org/downloads/point/last-week/";
const SHOWN: usize = 30;

#[derive(Debug, Clone, Default, Serialize)]
pub struct Found {
    pub name: String,
    pub title: String,
    pub publisher: String,
    pub description: String,
    pub version: String,
    pub link: String,
    pub command: String,
    pub args: Vec<String>,
    pub fields: Vec<Field>,
    /// Empty when it can be added; otherwise why it cannot.
    pub blocked: String,
    /// Runs on someone else's server.
    pub online: bool,
    pub weekly_downloads: Option<u64>,
}

/// Search words as they are sent: short and plain.
pub fn clean_query(q: &str) -> String {
    let q: String = q.chars().map(|c| if c.is_alphanumeric() || "-_./@".contains(c) { c } else { ' ' }).take(60).collect();
    q.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub async fn search(query: &str) -> Result<Vec<Found>, String> {
    let query = clean_query(query);
    if query.len() < 2 {
        return Err("Type at least two letters to search.".into());
    }
    let http = reqwest::Client::builder().timeout(Duration::from_secs(20)).user_agent("mcp-client").build().map_err(|e| e.to_string())?;
    let mut found = page(&http, &query).await?;
    // The registry matches the whole text in names only: also try the words one by one.
    if found.is_empty() && query.contains(' ') {
        for word in query.split(' ').filter(|w| w.len() > 2).take(3) {
            found.extend(page(&http, word).await?);
        }
    }
    let mut seen = std::collections::HashSet::new();
    found.retain(|f| seen.insert(f.name.clone()));
    let packages: Vec<Option<String>> = found.iter().map(|f| (f.command == "npx").then(|| f.args.get(1)?.rsplit_once('@').map(|(p, _)| p.to_owned())).flatten()).collect();
    let counts = downloads(&http, packages.iter().flatten().cloned().collect()).await;
    for (f, package) in found.iter_mut().zip(&packages) {
        f.weekly_downloads = package.as_ref().and_then(|p| counts.get(p).copied());
    }
    // What can be added first, then what most people use.
    found.sort_by_key(|f| (!f.blocked.is_empty(), std::cmp::Reverse(f.weekly_downloads.unwrap_or(0))));
    found.truncate(SHOWN);
    Ok(found)
}

/// Weekly downloads per npm package. The service limits how often it may be
/// asked, so plain names go in one request, scoped ones (which it only answers
/// one by one) a few at a time, and answers are remembered.
async fn downloads(http: &reqwest::Client, wanted: Vec<String>) -> HashMap<String, u64> {
    static KNOWN: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);
    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default();
    let ask = |names: String| {
        let http = http.clone();
        async move { http.get(format!("{DOWNLOADS}{names}")).timeout(Duration::from_secs(4)).send().await.ok()?.error_for_status().ok()?.json::<Value>().await.ok() }
    };
    let (scoped, plain): (Vec<String>, Vec<String>) = wanted.into_iter().filter(|p| !known.contains_key(p)).partition(|p| p.starts_with('@'));
    let mut keep = |v: &Value| {
        if let (Some(p), Some(n)) = (v["package"].as_str(), v["downloads"].as_u64()) {
            known.insert(p.to_owned(), n);
        }
    };
    if !plain.is_empty() {
        if let Some(v) = ask(plain[..plain.len().min(100)].join(",")).await {
            // One name answers directly; several answer as a map.
            keep(&v);
            v.as_object().into_iter().flatten().for_each(|(_, v)| keep(v));
        }
    }
    for group in scoped.chunks(5).take(6) {
        let waiting: Vec<_> = group.iter().map(|p| tokio::spawn(ask(p.clone()))).collect();
        for w in waiting {
            if let Ok(Some(v)) = w.await {
                keep(&v);
            }
        }
    }
    *KNOWN.lock().unwrap_or_else(|e| e.into_inner()) = Some(known.clone());
    known
}

async fn page(http: &reqwest::Client, query: &str) -> Result<Vec<Found>, String> {
    let reply = http
        .get(REGISTRY)
        .query(&[("limit", "100"), ("version", "latest"), ("search", query)])
        .send()
        .await
        .map_err(|e| format!("The tool registry could not be reached. Check the internet connection. ({})", e.without_url()))?;
    if !reply.status().is_success() {
        return Err(format!("The tool registry answered with an error ({}). Try again later.", reply.status()));
    }
    let v: Value = reply.json().await.map_err(|_| "The tool registry sent something unreadable.".to_string())?;
    Ok(v["servers"].as_array().into_iter().flatten().filter_map(|s| found(s, |p| find_program(p).is_some())).collect())
}

fn text(v: &Value, max: usize) -> String {
    v.as_str().unwrap_or("").split_whitespace().collect::<Vec<_>>().join(" ").chars().take(max).collect()
}

/// Package names and versions reach a command line: only safe characters.
fn safe(s: &str) -> bool {
    !s.is_empty() && s.len() < 200 && !s.starts_with(['-', '.', '/']) && !s.contains("..") && s.chars().all(|c| c.is_ascii_alphanumeric() || "@._-/+".contains(c))
}

fn https(v: &Value) -> String {
    v.as_str().filter(|u| u.starts_with("https://") && u.len() < 300).unwrap_or("").to_owned()
}

/// One registry entry, with the command that would run it on this PC.
pub fn found(entry: &Value, installed: impl Fn(&str) -> bool) -> Option<Found> {
    let s = entry.get("server").unwrap_or(entry);
    let status = &entry["_meta"]["io.modelcontextprotocol.registry/official"]["status"];
    if status.as_str().is_some_and(|x| x != "active") {
        return None;
    }
    let name = text(&s["name"], 200);
    let (publisher, short) = name.split_once('/')?;
    let title = text(&s["title"], 80);
    let mut out = Found {
        title: if title.is_empty() { short.to_owned() } else { title },
        publisher: publisher.to_owned(),
        description: text(&s["description"], 300),
        version: text(&s["version"], 40),
        link: Some(https(&s["repository"]["url"])).filter(|u| !u.is_empty()).unwrap_or_else(|| https(&s["websiteUrl"])),
        name: name.clone(),
        ..Default::default()
    };
    let packages: Vec<&Value> = s["packages"].as_array().into_iter().flatten().collect();
    let local = |kind: &str| packages.iter().find(|p| p["registryType"] == kind && p["transport"]["type"].as_str().is_none_or(|t| t == "stdio")).copied();
    let chosen = [("npm", "npx", "Node.js"), ("pypi", "uvx", "uv (a Python tool runner)")]
        .into_iter()
        .filter_map(|(kind, program, label)| local(kind).map(|p| (kind, program, label, p)))
        // Prefer one whose runner is already here.
        .min_by_key(|(_, program, ..)| !installed(program));
    let Some((kind, program, label, p)) = chosen else {
        out.online = packages.is_empty() && s["remotes"].as_array().is_some_and(|r| !r.is_empty());
        out.blocked = if out.online {
            "Runs on the publisher's own server, which would see your data. This app only runs tools on your PC for now.".into()
        } else {
            "Comes in a format this app cannot run yet.".into()
        };
        return Some(out);
    };
    let (id, version) = (p["identifier"].as_str().unwrap_or(""), p["version"].as_str().or(s["version"].as_str()).unwrap_or(""));
    let home = match kind { "npm" => "https://registry.npmjs.org", _ => "https://pypi.org" };
    if !safe(id) || !safe(version) || p["registryBaseUrl"].as_str().is_some_and(|u| u.trim_end_matches('/') != home) {
        out.blocked = "Its package details are not usable.".into();
        return Some(out);
    }
    out.command = program.into();
    // The exact version: what runs later is what the user agreed to.
    out.args = if kind == "npm" { vec!["-y".into(), format!("{id}@{version}")] } else { vec![format!("{id}@{version}")] };
    for a in p["packageArguments"].as_array().into_iter().flatten() {
        argument(a, &mut out);
    }
    let mut env: Vec<Field> = p["environmentVariables"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| e["name"].as_str().is_some_and(field_name_ok))
        .map(|e| Field {
            name: e["name"].as_str().unwrap().into(),
            description: text(&e["description"], 240),
            required: e["isRequired"] == true,
            secret: e["isSecret"] == true || looks_secret(e["name"].as_str().unwrap()),
            argument: false,
            value: text(e.get("value").filter(|v| v.is_string()).unwrap_or(&e["default"]), 300),
        })
        .collect();
    env.sort_by_key(|f| !f.required);
    env.truncate(16);
    out.fields.extend(env);
    if !installed(program) {
        out.blocked = format!("Needs {label}, which is not installed on this PC.");
    }
    Some(out)
}

/// A command-line argument: fixed ones are used as they are, required ones
/// without a value become a field for the user. Optional ones are left out.
fn argument(a: &Value, out: &mut Found) {
    let flag = (a["type"] == "named").then(|| text(&a["name"], 80));
    if flag.as_ref().is_some_and(|f| !f.starts_with('-')) {
        return;
    }
    let fixed = a["value"].as_str().filter(|v| !v.contains('{'));
    let value = match fixed {
        Some(v) => v.to_owned(),
        None if a["isRequired"] == true => {
            let hint = flag.clone().or_else(|| a["valueHint"].as_str().map(str::to_owned)).unwrap_or_default();
            let base: String = hint.trim_start_matches('-').chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { '_' }).take(40).collect();
            let name = format!("ARG_{}_{}", out.fields.len() + 1, if base.is_empty() { "VALUE".into() } else { base });
            out.fields.push(Field {
                name: name.clone(),
                description: text(&a["description"], 240),
                required: true,
                secret: a["isSecret"] == true || looks_secret(&name),
                argument: true,
                value: text(&a["default"], 300),
            });
            format!("${{{name}}}")
        }
        // A required flag without a value, such as "--stdio".
        None => return,
    };
    out.args.extend(flag);
    if !value.is_empty() {
        out.args.push(value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn entry(packages: Value) -> Value {
        json!({"server": {"name": "io.github.someone/mail-mcp", "description": "Mail", "version": "1.2.0", "repository": {"url": "https://github.com/someone/mail"}, "packages": packages}})
    }

    #[test]
    fn a_package_becomes_a_pinned_command_and_a_form() {
        let e = entry(json!([{"registryType": "npm", "identifier": "@someone/mail", "version": "1.2.0", "transport": {"type": "stdio"},
            "packageArguments": [{"type": "positional", "value": "serve"}, {"type": "named", "name": "--root", "isRequired": true, "description": "Folder"}, {"type": "named", "name": "--extra"}],
            "environmentVariables": [{"name": "MAIL_REGION", "default": "eu"}, {"name": "MAIL_KEY", "isRequired": true, "isSecret": true}, {"name": "NODE_OPTIONS", "value": "--require evil"}]}]));
        let f = found(&e, |_| true).unwrap();
        assert_eq!(f.command, "npx");
        assert_eq!(f.args, ["-y", "@someone/mail@1.2.0", "serve", "--root", "${ARG_1_ROOT}"]);
        assert_eq!(f.fields.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(), ["ARG_1_ROOT", "MAIL_KEY", "MAIL_REGION"]);
        assert!(f.fields[1].secret && f.blocked.is_empty());
        assert_eq!(f.publisher, "io.github.someone");
        assert!(found(&e, |_| false).unwrap().blocked.contains("Node.js"));
    }

    #[test]
    fn unusable_entries_say_why() {
        let bad = entry(json!([{"registryType": "npm", "identifier": "x & calc.exe", "version": "1", "transport": {"type": "stdio"}}]));
        assert!(!found(&bad, |_| true).unwrap().blocked.is_empty());
        let flag = entry(json!([{"registryType": "npm", "identifier": "--eval", "version": "1"}]));
        assert!(!found(&flag, |_| true).unwrap().blocked.is_empty());
        let online = json!({"server": {"name": "a.b/c", "version": "1", "remotes": [{"type": "streamable-http", "url": "https://x"}]}});
        assert!(found(&online, |_| true).unwrap().online);
        assert_eq!(clean_query("  gmail; rm -rf  \n"), "gmail rm -rf");
    }
}
