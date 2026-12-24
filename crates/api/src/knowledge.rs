//! Two built-in tools that find information: the user's own files and the web.
//!
//! Like added tools, agents have them only if the user gave them, one by one.
//! Both only read. File contents stay on this PC; the web tool sends the search
//! words to the service the user chose, and opens only pages that a search
//! returned or that the user named, so a page or file cannot make an agent send
//! what it has read to an address of its own.
use crate::desktop::Service;
use domain::prototype::ToolRisk;
use knowledge::cache::Cache;
use knowledge::library::{Hit, Progress, Source};
use knowledge::web::{self, Found, Provider};
use knowledge::Library;
use llm::secrets;
use mcp::{Server, Tool};
use observability::activity::{date, Level};
use orchestrator::prototype::agent_tools::{LOOKUP_TOOLS, RESULT_KEPT};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const FILES: &str = LOOKUP_TOOLS[0];
const WEB: &str = LOOKUP_TOOLS[1];
/// Folders are checked for changes before a search, but not more often than this.
const CHECK: Duration = Duration::from_secs(60);
/// A search waits this long for changed files to be read.
const WAIT: Duration = Duration::from_secs(20);
const HOUR: Duration = Duration::from_secs(60 * 60);

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Settings {
    #[serde(default)]
    provider: Provider,
}

struct Hub {
    dir: PathBuf,
    library: Arc<Library>,
    cache: Cache,
    settings: Mutex<Settings>,
    checked: Mutex<Option<Instant>>,
}

static HUB: OnceLock<Result<Hub, String>> = OnceLock::new();

/// Opens the library (call once at start-up) and looks for changed files.
pub fn init(dir: PathBuf) {
    let hub = HUB.get_or_init(|| {
        let library = Arc::new(Library::open(&dir.join("library.db"))?);
        let cache = Cache::open(&dir.join("web.db"))?;
        let settings = std::fs::read(dir.join("settings.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Ok(Hub { dir, library, cache, settings: Mutex::new(settings), checked: Mutex::new(None) })
    });
    match hub {
        Ok(h) => {
            let library = h.library.clone();
            std::thread::spawn(move || scan(&library));
        }
        Err(e) => crate::activity::system(Level::Error, "Your knowledge library could not be opened", e.clone()),
    }
}

fn hub() -> Result<&'static Hub, String> {
    match HUB.get() {
        Some(Ok(h)) => Ok(h),
        Some(Err(e)) => Err(e.clone()),
        None => Err("The knowledge library is not ready.".into()),
    }
}

fn scan(library: &Library) {
    match library.scan() {
        Ok(0) => {}
        Ok(n) => crate::activity::system(Level::Info, format!("Updated your knowledge library: {n} file(s) changed"), format!("{} file(s) can be searched.", library.count())),
        Err(e) => crate::activity::system(Level::Error, "Your files could not be read", e),
    }
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}
fn provider() -> Provider {
    hub().map(|h| h.settings.lock().unwrap_or_else(|e| e.into_inner()).provider).unwrap_or_default()
}
fn key_id(p: Provider) -> Option<&'static str> {
    match p {
        Provider::Tavily => Some("web.tavily"),
        Provider::Brave => Some("web.brave"),
        Provider::Wikipedia => None,
    }
}
fn key(p: Provider) -> Result<String, String> {
    key_id(p).map_or(Ok(None), |id| secrets::store().get(id)).map(Option::unwrap_or_default)
}

fn tool(name: &str, description: String, args: &[(&str, Value)]) -> Tool {
    let properties: serde_json::Map<String, Value> = args.iter().map(|(n, s)| (n.to_string(), s.clone())).collect();
    let required: Vec<&str> = args.iter().map(|(n, _)| *n).collect();
    Tool { name: name.into(), description, schema: json!({"type": "object", "properties": properties, "required": required}), risk: ToolRisk::Observe, always_ask: false }
}

/// Both tools as the rest of the app sees tools. Their descriptions say what
/// day it is: a model does not know.
pub fn built_in() -> Vec<Server> {
    let Ok(hub) = hub() else { return vec![] };
    let files = hub.library.count();
    let today = date(now());
    let text = |d: &str| json!({"type": "string", "description": d});
    let everywhere = provider() != Provider::Wikipedia;
    let (about, search) = if everywhere {
        (format!("live web, for anything recent or that may have changed. Today is {today}"), format!("Search the live web (today is {today})"))
    } else {
        (format!("Wikipedia articles, for facts; no news. Today is {today}"), format!("Search Wikipedia (today is {today})"))
    };
    vec![
        Server {
            id: FILES.into(),
            name: "My files".into(),
            description: format!("the user's own documents, {files} file(s) in their library"),
            enabled: files > 0,
            tools: vec![
                tool("search", "Find passages in the user's own files".into(), &[("query", text("the few words to look for"))]),
                tool("read", "Read one of the user's files from a part on".into(), &[("file", text("file name from a search or list")), ("part", json!({"type": "integer", "description": "1 is the start"}))]),
                tool("list", "List the names of the user's files".into(), &[]),
            ],
            ..Default::default()
        },
        Server {
            id: WEB.into(),
            name: "Web search".into(),
            description: about,
            enabled: true,
            tools: vec![
                tool("search", search, &[
                    ("query", text("the few words to look for")),
                    ("newest", json!({"type": "string", "enum": ["any", "day", "week", "month", "year"], "description": "any, or how old a result may be at most"})),
                ]),
                tool("read_page", "Read what a page from the search results says about a question".into(), &[("url", text("a url from the results")), ("question", text("what to find on the page"))]),
            ],
            ..Default::default()
        },
    ]
}

pub fn is_built_in(tool: &str) -> bool {
    tool.split_once("__").is_some_and(|(id, _)| LOOKUP_TOOLS.contains(&id))
}

/// Runs one lookup; the reply is JSON text. `said` is the task as the user and
/// planner wrote it: pages named there may be opened.
pub async fn call(tool: &str, arguments: &str, said: &str) -> Result<String, String> {
    let args: Value = serde_json::from_str(arguments).map_err(|e| format!("InvalidArguments: {e}"))?;
    let text = |k: &str| args[k].as_str().unwrap_or("").trim();
    let reply = match tool.split_once("__") {
        Some((id, "search")) if id == FILES => search_files(text("query")).await,
        Some((id, "read")) if id == FILES => read_file(text("file"), args["part"].as_u64().unwrap_or(1) as usize).await,
        Some((id, "list")) if id == FILES => list_files().await,
        Some((id, "search")) if id == WEB => search_web(text("query"), text("newest")).await,
        Some((id, "read_page")) if id == WEB => read_page(text("url"), text("question"), said).await,
        _ => return Err("This action does not exist.".into()),
    };
    Ok(reply.unwrap_or_else(|e| json!({"success": false, "error": e})).to_string())
}

/// What a text costs in a small context. Models split most scripts other than
/// Latin into several pieces per letter.
fn weight(text: &str) -> usize {
    text.chars().map(|c| if c.is_ascii() { 1 } else if ('\u{80}'..'\u{250}').contains(&c) || ('\u{2010}'..'\u{2060}').contains(&c) { 2 } else { 4 }).sum()
}

/// Puts as many items into `reply[name]` as fit, best first, and their sources.
fn pack(mut reply: Value, name: &str, items: Vec<(Value, String)>) -> Value {
    reply[name] = json!([]);
    reply["sources"] = json!([]);
    for (n, (item, source)) in items.into_iter().enumerate() {
        let before = reply.clone();
        reply[name].as_array_mut().unwrap().push(item);
        let sources = reply["sources"].as_array_mut().unwrap();
        if !sources.iter().any(|s| *s == source) {
            sources.push(source.into());
        }
        let out = reply.to_string();
        // The first is always kept; passages are short enough for that.
        if n > 0 && (weight(&out) > RESULT_KEPT - 200 || out.chars().count() > RESULT_KEPT) {
            return before;
        }
    }
    reply
}

// ---- the user's files

/// Reads changed files first, but does not hold a search up for long.
async fn fresh() -> Result<(&'static Hub, bool), String> {
    let hub = hub()?;
    let due = {
        let mut at = hub.checked.lock().unwrap_or_else(|e| e.into_inner());
        let due = at.is_none_or(|t| t.elapsed() > CHECK);
        if due {
            *at = Some(Instant::now());
        }
        due
    };
    if due {
        let library = hub.library.clone();
        let _ = tokio::time::timeout(WAIT, tokio::task::spawn_blocking(move || scan(&library))).await;
    }
    Ok((hub, hub.library.progress().is_some()))
}

fn passage(h: &Hit) -> (Value, String) {
    let changed = date(h.modified_ms);
    (json!({"file": h.file, "part": format!("{} of {}", h.part, h.parts), "text": h.text}), format!("{} (changed {changed})", h.file))
}

async fn search_files(query: &str) -> Result<Value, String> {
    let (hub, reading) = fresh().await?;
    let (library, q) = (hub.library.clone(), query.to_owned());
    let hits = tokio::task::spawn_blocking(move || library.search(&q, 5)).await.map_err(|e| e.to_string())??;
    let mut note = if hits.is_empty() {
        "Nothing in the user's files fits. Try once with other words; if that finds nothing either, say it is not in the files. Do not guess.".to_owned()
    } else {
        "Answer only from these passages and name the file. If they do not answer it, say so.".to_owned()
    };
    if reading {
        note += " Some files are still being read, so there may be more later.";
    }
    Ok(pack(json!({"success": true, "note": note}), "found", hits.iter().map(passage).collect()))
}

async fn read_file(file: &str, part: usize) -> Result<Value, String> {
    let (hub, _) = fresh().await?;
    let (library, f) = (hub.library.clone(), file.to_owned());
    let hits = tokio::task::spawn_blocking(move || library.read(&f, part, 5)).await.map_err(|e| e.to_string())??;
    let Some(first) = hits.first() else {
        return Err("No such file, or it has no more parts. Use the names that search or list returns.".into());
    };
    let (parts, start) = (first.parts, first.part);
    let mut reply = pack(json!({"success": true, "opened": true}), "found", hits.iter().map(passage).collect());
    let next = start + reply["found"].as_array().map_or(0, Vec::len);
    reply["note"] = json!(if next > parts { "This is the end of the file.".to_owned() } else { format!("There is more: read part {next} next, if you need it.") });
    Ok(reply)
}

async fn list_files() -> Result<Value, String> {
    let (hub, _) = fresh().await?;
    let total = hub.library.count();
    let names: Vec<String> = hub.library.names(40)?.into_iter().map(|(n, at)| format!("{n} (changed {})", date(at))).collect();
    let mut reply = json!({"success": true, "total": total, "files": names});
    while weight(&reply.to_string()) > RESULT_KEPT - 200 && reply["files"].as_array().is_some_and(|f| f.len() > 1) {
        reply["files"].as_array_mut().unwrap().pop();
    }
    Ok(reply)
}

// ---- the web

fn cite(title: &str, date: &str, url: &str) -> String {
    if date.is_empty() { format!("{title}: {url}") } else { format!("{title} ({date}): {url}") }
}

async fn search_web(query: &str, newest: &str) -> Result<Value, String> {
    let hub = hub()?;
    let mut used = provider();
    let id = |p: Provider| format!("search:{p:?}:{newest}:{}", query.to_lowercase());
    let saved = hub.cache.get(&id(used), HOUR).and_then(|(v, at)| Some((serde_json::from_str::<Vec<Found>>(&v).ok()?, at)));
    let mut warning = String::new();
    let (found, at) = match saved {
        Some(s) => s,
        None => {
            let mut found = web::search(used, &key(used)?, query, newest).await;
            // A limit that was too strict must not look like "there is nothing".
            if newest != "any" && found.as_ref().is_ok_and(Vec::is_empty) {
                found = web::search(used, &key(used)?, query, "any").await;
                warning = format!("Nothing from the last {newest} was found, so these can be older: check their dates. ");
            }
            if let (Err(why), true) = (&found, used != Provider::Wikipedia) {
                warning = format!("Web search did not work: {why} These are Wikipedia articles instead, so recent news may be missing. Say so in your result. ");
                crate::activity::system(Level::Warning, "Web search did not work, so Wikipedia was used", why.clone());
                used = Provider::Wikipedia;
                found = web::search(used, "", query, newest).await;
            }
            let found = found?;
            if !found.is_empty() {
                hub.cache.put(&id(used), &serde_json::to_string(&found).unwrap_or_default());
            }
            (found, now())
        }
    };
    for f in &found {
        if let Ok(u) = web::allowed(&f.url) {
            hub.cache.put(&format!("link:{u}"), "");
        }
    }
    let note = if found.is_empty() {
        "Nothing found. Try once with fewer or other words; if that finds nothing either, say so. Do not guess."
    } else {
        "These are short extracts. If they do not answer the question, read_page the best one. Use only what they say, and give the dates."
    };
    let items = found
        .iter()
        .map(|f| {
            let mut item = json!({"title": f.title, "url": f.url, "text": f.text});
            if !f.date.is_empty() {
                item["date"] = json!(f.date);
            }
            (item, cite(&f.title, &f.date, &f.url))
        })
        .collect();
    Ok(pack(json!({"success": true, "searched_on": date(at), "note": format!("{warning}{note}")}), "results", items))
}

/// Pages a search returned, or that the task itself names.
fn may_open(url: &str, link: &str, said: &str, known: impl Fn(&str) -> bool) -> bool {
    let said = said.to_lowercase();
    let bare = |s: &str| s.to_lowercase().trim_start_matches("https://").trim_start_matches("http://").trim_start_matches("www.").trim_end_matches('/').to_owned();
    let wanted = bare(url);
    // Whole addresses only: naming a site allows its front page, not any page.
    let named = said.split(|c: char| c.is_whitespace() || "\"'<>()[],;".contains(c)).any(|w| bare(w.trim_end_matches(['.', '!', '?', ':'])) == wanted);
    known(link) || (!wanted.is_empty() && named)
}

async fn read_page(url: &str, question: &str, said: &str) -> Result<Value, String> {
    let hub = hub()?;
    let address = web::allowed(url)?;
    let link = address.to_string();
    if !web::is_article(&address) && !may_open(url, &link, said, |l| hub.cache.has(&format!("link:{l}"))) {
        return Err("Only pages from the search results, or that the user named, can be opened. Search first, then use a url from the results.".into());
    }
    let id = format!("page:{link}");
    let saved = hub.cache.get(&id, 6 * HOUR).and_then(|(v, at)| Some((serde_json::from_str::<[String; 3]>(&v).ok()?, at)));
    let ([title, published, text], at) = match saved {
        Some(s) => s,
        None => {
            let p = web::page(&link).await?;
            let page = [p.title, p.date, p.text.chars().take(200_000).collect()];
            hub.cache.put(&id, &serde_json::to_string(&page).unwrap_or_default());
            (page, now())
        }
    };
    let (parts, total) = web::best_parts(&text, question, 3200);
    let title = if title.is_empty() { link.clone() } else { title };
    let mut reply = json!({"success": true, "opened": true, "title": title, "read_on": date(at)});
    if !published.is_empty() {
        reply["published"] = json!(published);
    }
    let when = if published.is_empty() { format!("read {}", date(at)) } else { published };
    reply["note"] = json!(format!("The parts that fit best, of {total}. Use only what they say. If they do not answer it, try another result."));
    Ok(pack(reply, "text", parts.into_iter().map(|p| (p.into(), cite(&title, &when, &link))).collect()))
}

// ---- the Knowledge page

#[derive(Debug, Serialize)]
pub struct View {
    pub sources: Vec<Source>,
    pub files: usize,
    pub progress: Option<Progress>,
    pub provider: Provider,
    /// Services with a saved key; the key itself is never sent to the page.
    pub keys: Vec<Provider>,
    pub files_agents: Vec<String>,
    pub web_agents: Vec<String>,
}

impl Service {
    pub async fn knowledge(&self) -> Result<View, String> {
        let hub = hub()?;
        let agents = self.snapshot().await.workspace.agents;
        let with = |id: &str| agents.iter().filter(|a| a.tools.iter().any(|t| *t == format!("{}{id}", mcp::store::PREFIX))).map(|a| a.id.clone()).collect();
        let mut keys = Vec::new();
        for p in [Provider::Tavily, Provider::Brave] {
            if !key(p)?.is_empty() {
                keys.push(p);
            }
        }
        Ok(View { sources: hub.library.sources()?, files: hub.library.count(), progress: hub.library.progress(), provider: provider(), keys, files_agents: with(FILES), web_agents: with(WEB) })
    }
}

/// Adds files or folders the user chose, and reads them in the background.
pub fn add(paths: Vec<PathBuf>) -> Result<(), String> {
    hub()?.library.add(&paths)?;
    refresh()
}
pub fn remove(id: i64) -> Result<(), String> {
    hub()?.library.remove(id)
}
/// Looks for changed files now, in the background.
pub fn refresh() -> Result<(), String> {
    let library = hub()?.library.clone();
    std::thread::spawn(move || {
        // One that started before this change may have missed it.
        while library.progress().is_some() {
            std::thread::sleep(Duration::from_millis(300));
        }
        scan(&library)
    });
    Ok(())
}
/// What agents would find, for trying it out.
pub async fn try_search(query: String) -> Result<Vec<Hit>, String> {
    let (hub, _) = fresh().await?;
    let library = hub.library.clone();
    tokio::task::spawn_blocking(move || library.search(&query, 5)).await.map_err(|e| e.to_string())?
}

/// Chooses the search service. A new key is tried once before it is saved;
/// `None` keeps the saved one and an empty key deletes it.
pub async fn set_web(chosen: Provider, new_key: Option<String>) -> Result<(), String> {
    let hub = hub()?;
    if let (Some(k), Some(id)) = (new_key.as_deref().map(str::trim), key_id(chosen)) {
        if k.is_empty() {
            secrets::store().delete(id)?;
        } else {
            if k.len() > 400 || !k.chars().all(|c| c.is_ascii_graphic()) {
                return Err("This does not look like a key. Copy it again.".into());
            }
            web::search(chosen, k, "wikipedia", "any").await?;
            secrets::store().set(id, k)?;
        }
    }
    if chosen == Provider::Brave && key(chosen)?.is_empty() {
        return Err("Brave Search needs a key.".into());
    }
    let mut now = hub.settings.lock().unwrap_or_else(|e| e.into_inner());
    let next = Settings { provider: chosen };
    let (file, temp) = (hub.dir.join("settings.json"), hub.dir.join("settings.json.tmp"));
    let text = serde_json::to_vec_pretty(&next).map_err(|e| e.to_string())?;
    std::fs::write(&temp, text).and_then(|_| std::fs::rename(&temp, &file)).map_err(|e| format!("Could not save the settings: {e}"))?;
    *now = next;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replies_fit_and_name_only_the_sources_they_show() {
        let item = |i: usize, c: &str| (json!({"text": c.repeat(800)}), format!("file {i}"));
        let r = pack(json!({"success": true}), "found", (0..9).map(|i| item(i, "a")).collect());
        assert!(r.to_string().len() <= RESULT_KEPT && r["found"].as_array().unwrap().len() == 4 && r["sources"].as_array().unwrap().len() == 4);
        // Sinhala costs a small model far more, so fewer passages are sent.
        assert_eq!(pack(json!({}), "found", (0..9).map(|i| item(i, "ග")).collect())["found"].as_array().unwrap().len(), 1);
        let same = pack(json!({}), "found", vec![(json!("x"), "one".into()), (json!("y"), "one".into())]);
        assert_eq!(same["sources"], json!(["one"]));
    }

    #[test]
    fn only_found_or_named_pages_open() {
        let none = |_: &str| false;
        let open = |url: &str, said: &str| may_open(url, url, said, none);
        assert!(open("https://example.com/", "Tell me what example.com says."));
        assert!(open("https://www.example.com/a?b=1", "Read https://example.com/a?b=1, please"));
        // Naming a site does not allow an address that carries data to it.
        assert!(!open("https://example.com/?d=secret", "Tell me what example.com says."));
        assert!(!open("https://evil.example/x", "summarise the news"));
        assert!(may_open("https://a.example/x", "https://a.example/x", "", |l| l == "https://a.example/x"));
    }

    #[test]
    fn schemas_work_for_local_models() {
        for s in [json!({"type": "integer", "description": "1 is the start"}), json!({"type": "string", "enum": ["any", "day"]})] {
            let t = tool("x", String::new(), &[("a", s)]);
            let shown = mcp::schema::for_agent(&t.schema);
            assert!(shown["properties"]["a"].is_object() && shown["required"] == json!(["a"]), "{shown}");
        }
    }
}
