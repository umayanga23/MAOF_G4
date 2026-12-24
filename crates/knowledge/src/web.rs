//! Live web search and page reading.
//!
//! Only the search words go to the search service. Pages are read directly, but
//! never from this PC or the local network, and only when their address came
//! from a search or from the user (the caller checks that).
use crate::{extract, passages};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::{redirect, Client, StatusCode, Url};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

const MAX_PAGE: usize = 8 * 1024 * 1024;
const RESULTS: usize = 5;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    /// Needs no key, but it is an encyclopedia, not the whole web.
    #[default]
    Wikipedia,
    /// Works without a key for a few searches; a free key allows more.
    Tavily,
    Brave,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Found {
    pub title: String,
    pub url: String,
    pub text: String,
    /// When it was published or last changed, if the service says so.
    #[serde(default)]
    pub date: String,
}

/// Is this an address on the public internet?
pub fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, c, _] = v4.octets();
            !(v4.is_private() || v4.is_loopback() || v4.is_link_local() || v4.is_multicast() || v4.is_broadcast() || v4.is_documentation()
                || a == 0 || a >= 240 || (a == 100 && (64..128).contains(&b)) || (a == 198 && (b == 18 || b == 19)) || (a == 192 && b == 0 && c == 0))
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4() {
                return public(IpAddr::V4(v4));
            }
            let s = v6.segments();
            // Only the global range; not the ones that wrap an IPv4 address.
            (s[0] & 0xe000) == 0x2000 && s[0] != 0x2002 && !(s[0] == 0x2001 && (s[1] == 0 || s[1] == 0xdb8))
        }
    }
}

/// Resolves names to public addresses only, at the moment of connecting, so a
/// name cannot point to a home router or a program on this PC.
struct PublicOnly;
impl Resolve for PublicOnly {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let found: Vec<SocketAddr> = tokio::net::lookup_host((name.as_str(), 0)).await?.filter(|a| public(a.ip())).collect();
            if found.is_empty() {
                return Err("this address is not on the public internet".into());
            }
            Ok(Box::new(found.into_iter()) as Addrs)
        })
    }
}

/// A web address an agent may open.
pub fn allowed(url: &str) -> Result<Url, String> {
    let u = Url::parse(url.trim()).map_err(|_| "This is not a web address. Use one from the search results.".to_owned())?;
    if !matches!(u.scheme(), "http" | "https") || !u.username().is_empty() || u.password().is_some() {
        return Err("Only ordinary web pages (http or https) can be read.".into());
    }
    let host = u.host_str().unwrap_or("").trim_matches(['[', ']']).to_owned();
    // A numeric address is not looked up, so it is checked here.
    if host.parse::<IpAddr>().is_ok_and(|ip| !public(ip)) || host.is_empty() {
        return Err("Pages on this PC or the local network are not read.".into());
    }
    Ok(u)
}

fn client() -> Result<&'static Client, String> {
    static CLIENT: OnceLock<Result<Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            Client::builder()
                .user_agent(concat!("MAOF/", env!("CARGO_PKG_VERSION"), " (desktop assistant)"))
                .timeout(Duration::from_secs(25))
                .connect_timeout(Duration::from_secs(10))
                .no_proxy()
                .dns_resolver(Arc::new(PublicOnly))
                .redirect(redirect::Policy::custom(|a| {
                    if a.previous().len() > 5 {
                        a.error("too many redirects")
                    } else if allowed(a.url().as_str()).is_err() {
                        a.error("it redirects to an address that may not be opened")
                    } else {
                        a.follow()
                    }
                }))
                .build()
                .map_err(|e| e.to_string())
        })
        .as_ref()
        .map_err(Clone::clone)
}

fn offline(e: reqwest::Error) -> String {
    // The address is left out: it can hold the search words.
    let e = e.without_url();
    if e.is_timeout() {
        "It took too long to answer.".into()
    } else if e.is_connect() {
        "Could not connect. Check the internet connection.".into()
    } else {
        format!("The request failed: {e}")
    }
}

fn refused(status: StatusCode, who: &str, key: bool) -> String {
    match status.as_u16() {
        401 | 403 => format!("{who} did not accept the key. Check it on the Knowledge page."),
        402 | 429 | 432 | 433 if !key => format!("{who}'s limit for searching without a key is reached. Add a free key on the Knowledge page."),
        402 | 429 | 432 | 433 => format!("{who}'s search limit for this key is reached."),
        s => format!("{who} answered with error {s}."),
    }
}

/// How new results must be. Anything else means any age.
fn range(recent: &str) -> Option<(&'static str, &'static str)> {
    match recent {
        "day" => Some(("day", "pd")),
        "week" => Some(("week", "pw")),
        "month" => Some(("month", "pm")),
        "year" => Some(("year", "py")),
        _ => None,
    }
}

/// Words that say how new or what kind a fact is, not what it is about.
const ABOUT_TIME: &[&str] = &["latest", "newest", "current", "currently", "recent", "recently", "new", "now", "today", "stable", "version", "versions", "release", "released", "releases", "date", "update", "updates", "news"];

/// The subject of a question. Wikipedia wants every word in the article, so
/// "Blender latest stable version" finds everything but the page on Blender.
fn subject(query: &str) -> String {
    passages::words(query).into_iter().filter(|w| !ABOUT_TIME.contains(&w.as_str())).collect::<Vec<_>>().join(" ")
}

pub async fn search(provider: Provider, key: &str, query: &str, recent: &str) -> Result<Vec<Found>, String> {
    let subject = subject(query);
    if provider != Provider::Wikipedia || subject.is_empty() || subject.eq_ignore_ascii_case(query.trim()) {
        return ask(provider, key, query, recent).await;
    }
    let (first, second) = (ask(provider, key, &subject, recent).await?, ask(provider, key, query, recent).await.unwrap_or_default());
    // The subject's own pages first, then what the whole question finds.
    let mut out: Vec<Found> = first.iter().take(3).cloned().collect();
    for f in second.into_iter().chain(first.into_iter().skip(3)) {
        if out.len() < RESULTS && !out.iter().any(|o| o.url == f.url) {
            out.push(f);
        }
    }
    Ok(out)
}

/// A plain Wikipedia article: always fine to read, and its address can carry
/// nothing to anyone else.
pub fn is_article(url: &Url) -> bool {
    url.scheme() == "https" && url.query().is_none() && url.host_str().is_some_and(|h| h.ends_with(".wikipedia.org")) && url.path().starts_with("/wiki/") && url.path().len() < 200
}

async fn ask(provider: Provider, key: &str, query: &str, recent: &str) -> Result<Vec<Found>, String> {
    let query: String = query.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(300).collect();
    if query.is_empty() {
        return Err("Say what to search for.".into());
    }
    let http = client()?;
    let (request, who) = match provider {
        Provider::Tavily => {
            let mut body = json!({"query": query, "max_results": RESULTS, "search_depth": "basic"});
            if let Some((r, _)) = range(recent) {
                body["time_range"] = json!(r);
            }
            let r = http.post("https://api.tavily.com/search").json(&body);
            (if key.is_empty() { r.header("X-Tavily-Access-Mode", "keyless") } else { r.bearer_auth(key) }, "Tavily")
        }
        Provider::Brave => {
            if key.is_empty() {
                return Err("Brave Search needs a key. Add it on the Knowledge page.".into());
            }
            let count = RESULTS.to_string();
            let mut q = vec![("q", query.as_str()), ("count", count.as_str()), ("text_decorations", "false")];
            if let Some((_, r)) = range(recent) {
                q.push(("freshness", r));
            }
            (http.get("https://api.search.brave.com/res/v1/web/search").query(&q).header("X-Subscription-Token", key).header("Accept", "application/json"), "Brave Search")
        }
        Provider::Wikipedia => (
            http.get("https://en.wikipedia.org/w/api.php").query(&[
                ("action", "query"), ("generator", "search"), ("gsrsearch", &query), ("gsrlimit", "5"), ("prop", "extracts|info|revisions"), ("exintro", "1"),
                ("explaintext", "1"), ("exchars", "600"), ("exlimit", "5"), ("inprop", "url"), ("rvprop", "timestamp"), ("format", "json"), ("formatversion", "2"),
            ]),
            "Wikipedia",
        ),
    };
    let response = request.send().await.map_err(offline)?;
    if !response.status().is_success() {
        return Err(refused(response.status(), who, !key.is_empty()));
    }
    let v: Value = serde_json::from_slice(&body(response).await?).map_err(|_| format!("{who} gave an unusable answer."))?;
    Ok(results(provider, &v))
}

fn results(provider: Provider, v: &Value) -> Vec<Found> {
    let (list, title, url, text, date) = match provider {
        Provider::Tavily => (&v["results"], "title", "url", "content", "published_date"),
        Provider::Brave => (&v["web"]["results"], "title", "url", "description", "page_age"),
        Provider::Wikipedia => (&v["query"]["pages"], "title", "fullurl", "extract", ""),
    };
    let mut list: Vec<&Value> = list.as_array().into_iter().flatten().collect();
    // Wikipedia lists pages by ID; "index" is their rank.
    list.sort_by_key(|r| r["index"].as_i64().unwrap_or(0));
    let clean = |s: &str, max: usize| s.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(max).collect::<String>();
    list.into_iter()
        .filter_map(|r| {
            let url = r[url].as_str().filter(|u| allowed(u).is_ok())?;
            let date = r[date].as_str().or(r["revisions"][0]["timestamp"].as_str()).unwrap_or("");
            // "2026-03-04T…" is shortened; another form is kept as it is.
            let date = if date.as_bytes().get(10) == Some(&b'T') { &date[..10] } else { date };
            Some(Found { title: clean(r[title].as_str().unwrap_or(url), 160), url: url.into(), text: clean(r[text].as_str().unwrap_or(""), 700), date: clean(date, 40) })
        })
        .take(RESULTS)
        .collect()
}

async fn body(mut response: reqwest::Response) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(offline)? {
        out.extend_from_slice(&chunk);
        if out.len() > MAX_PAGE {
            return Err("The page is too large to read.".into());
        }
    }
    Ok(out)
}

/// The readable text of a page (or PDF) on the public web.
pub async fn page(url: &str) -> Result<extract::Page, String> {
    let response = client()?.get(allowed(url)?).header("Accept", "text/html,application/xhtml+xml,text/plain,application/pdf").send().await.map_err(offline)?;
    match response.status() {
        s if s.is_success() => {}
        s if [401, 402, 403, 429, 451].contains(&s.as_u16()) => return Err("This site does not let programs read the page. Use another source.".into()),
        s => return Err(format!("The site answered with error {}. Use another source.", s.as_u16())),
    }
    let kind = response.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("text/html").to_lowercase();
    let last = response.url().clone();
    let bytes = body(response).await?;
    let read = tokio::task::spawn_blocking(move || {
        if kind.contains("pdf") || bytes.starts_with(b"%PDF") {
            extract::pdf(bytes).map(|text| extract::Page { title: last.path().rsplit('/').next().unwrap_or("").into(), text, date: String::new() })
        } else if kind.contains("html") || kind.contains("xml") {
            Ok(extract::html(&extract::plain(&bytes)))
        } else if kind.starts_with("text/") || kind.contains("json") {
            Ok(extract::Page { title: last.path().rsplit('/').next().unwrap_or("").into(), text: extract::plain(&bytes), date: String::new() })
        } else {
            Err("This is not a page with text.".into())
        }
    });
    let page = read.await.map_err(|_| "The page could not be read.".to_owned())??;
    if page.text.trim().is_empty() {
        return Err("The page shows its text only in a real browser. Use another source.".into());
    }
    Ok(page)
}

/// The parts of a long text that fit a question, in their own order, within
/// `budget` characters, always with its opening. Also says how many parts there are.
pub fn best_parts(text: &str, question: &str, budget: usize) -> (Vec<String>, usize) {
    let all = passages::split(text);
    let words = passages::words(question);
    // A word that few parts have says more than one that is everywhere.
    let mut scores = vec![0f64; all.len()];
    for w in &words {
        let has: Vec<usize> = (0..all.len()).filter(|&i| passages::matches(&all[i], std::slice::from_ref(w)) > 0).collect();
        has.iter().for_each(|&i| scores[i] += (1.0 + all.len() as f64 / has.len() as f64).ln());
    }
    // Words that stand together ("stable release") are likely the fact itself.
    let lower: Vec<String> = all.iter().map(|p| p.to_lowercase()).collect();
    for pair in words.windows(2).map(|w| w.join(" ")) {
        let has: Vec<usize> = (0..all.len()).filter(|&i| lower[i].contains(&pair)).collect();
        has.iter().for_each(|&i| scores[i] += (1.0 + all.len() as f64 / has.len() as f64).ln());
    }
    // The opening says what the page is about, so it is always kept.
    if let Some(first) = scores.first_mut() {
        *first += 1000.0;
    }
    let mut order: Vec<(usize, f64)> = scores.into_iter().enumerate().collect();
    order.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    let (mut used, mut picked) = (0, Vec::new());
    for (i, _) in order {
        let n = all[i].chars().count();
        if used + n > budget {
            break;
        }
        used += n;
        picked.push(i);
    }
    picked.sort_unstable();
    (picked.into_iter().map(|i| all[i].clone()).collect(), all.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_pc_and_the_home_network_are_never_opened() {
        for bad in ["http://localhost.:80/", "http://127.0.0.1/", "http://192.168.1.1/admin", "http://[::1]/", "http://169.254.169.254/latest", "http://2130706433/", "http://[::ffff:10.0.0.1]/", "http://100.64.0.1/", "file:///C:/Windows/win.ini", "https://user:pw@example.com/", "nonsense"] {
            let by_name = bad.contains("localhost"); // refused when it is looked up
            assert!(by_name || allowed(bad).is_err(), "{bad}");
        }
        assert!(allowed("https://example.com/a?b=c").is_ok() && allowed("http://93.184.216.34/").is_ok());
        assert!(public("2606:4700::1111".parse().unwrap()) && !public("fd00::1".parse().unwrap()) && !public("fe80::1".parse().unwrap()));
    }

    #[tokio::test]
    async fn a_name_that_points_to_this_pc_is_refused() {
        assert!(page("http://localhost:9/").await.is_err());
    }

    #[test]
    fn each_service_gives_the_same_kind_of_result() {
        let t = results(Provider::Tavily, &json!({"results": [{"title": "A", "url": "https://a.example/x", "content": "one\n two"}, {"title": "bad", "url": "http://127.0.0.1/"}]}));
        assert_eq!(t, [Found { title: "A".into(), url: "https://a.example/x".into(), text: "one two".into(), date: "".into() }]);
        let b = results(Provider::Brave, &json!({"web": {"results": [{"title": "B", "url": "https://b.example/", "description": "d", "page_age": "2026-12-01T09:00:00"}]}}));
        assert_eq!(b[0].date, "2026-12-01");
        let w = results(Provider::Wikipedia, &json!({"query": {"pages": [{"title": "Second", "index": 2, "fullurl": "https://en.wikipedia.org/wiki/2"}, {"title": "First", "index": 1, "fullurl": "https://en.wikipedia.org/wiki/1", "extract": "x", "revisions": [{"timestamp": "2026-11-02T00:00:00Z"}]}]}}));
        assert_eq!((w[0].title.as_str(), w[0].date.as_str(), w.len()), ("First", "2026-11-02", 2));
        assert!(results(Provider::Tavily, &json!({"error": "x"})).is_empty());
    }

    #[test]
    fn wikipedia_is_asked_for_the_subject() {
        assert_eq!(subject("Blender latest stable version release date"), "blender");
        assert_eq!(subject("latest news"), "");
        let article = |u: &str| is_article(&allowed(u).unwrap());
        assert!(article("https://en.wikipedia.org/wiki/Blender_(software)"));
        assert!(!article("https://en.wikipedia.org/w/index.php?title=x&data=y") && !article("https://en.wikipedia.org.evil.example/wiki/x") && !article("https://evilwikipedia.org/wiki/x"));
    }

    #[test]
    fn long_pages_give_the_parts_that_answer_the_question() {
        let mut text: String = (0..200).map(|i| format!("Filler line {i} about nothing in particular.\n\n")).collect();
        text.insert_str(text.len() / 2 - text.len() / 2 % 45, "\n\nThe opening hours are nine to five.\n\n");
        let (parts, total) = best_parts(&text, "filler line about opening hours", 1700);
        assert!(total > 5 && parts.len() <= 3 && parts.iter().any(|p| p.contains("nine to five")), "{parts:?}");
    }
}
