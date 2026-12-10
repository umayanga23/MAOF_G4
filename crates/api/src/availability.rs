//! Which agents can actually run right now. The planner only gets agents that
//! can, so it never plans (or reassigns) work for one whose model is missing.
use domain::prototype::{Agent, Settings};
use std::time::Duration;

/// Agents that cannot run now, with the reason.
pub async fn unavailable(agents: &[Agent], settings: &Settings) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut ollama: Option<bool> = None;
    for a in agents {
        if a.external.is_some() || a.provider_id.is_some() {
            continue; // remote services are checked when called
        }
        if let Some(id) = &a.local_model_id {
            if let Some(lib) = models::library::try_get() {
                match lib.find(id) {
                    None => out.push((a.id.clone(), "its local model was removed".into())),
                    Some(m) if !m.parts.iter().all(|p| p.is_file()) => {
                        out.push((a.id.clone(), format!("its model file is missing ({})", m.path.display())))
                    }
                    _ => {}
                }
            }
            continue;
        }
        let up = match ollama {
            Some(up) => up,
            None => *ollama.insert(reachable(&settings.endpoint).await),
        };
        if !up {
            out.push((a.id.clone(), format!("Ollama is not running at {}", settings.endpoint)));
        }
    }
    out
}

/// Can a TCP connection be opened to the endpoint's host and port?
async fn reachable(endpoint: &str) -> bool {
    let rest = endpoint.split("://").nth(1).unwrap_or(endpoint);
    let host = rest.split('/').next().unwrap_or("");
    let default = if endpoint.starts_with("https") { 443 } else { 80 };
    let addr = if host.rsplit_once(':').is_some_and(|(_, p)| p.parse::<u16>().is_ok()) {
        host.to_owned()
    } else {
        format!("{host}:{default}")
    };
    matches!(
        tokio::time::timeout(Duration::from_millis(1500), tokio::net::TcpStream::connect(addr)).await,
        Ok(Ok(_))
    )
}

/// The team without unavailable agents (the supervisor always stays).
pub fn team(agents: &[Agent], down: &[(String, String)], supervisor_id: &str) -> Vec<Agent> {
    agents
        .iter()
        .filter(|a| a.id == supervisor_id || !down.iter().any(|(id, _)| *id == a.id))
        .cloned()
        .collect()
}

/// A note for the planner naming who is left out and why.
pub fn note(agents: &[Agent], down: &[(String, String)]) -> String {
    if down.is_empty() {
        return String::new();
    }
    let names: Vec<String> = down
        .iter()
        .filter_map(|(id, why)| agents.iter().find(|a| &a.id == id).map(|a| format!("{} ({why})", a.name)))
        .collect();
    format!("\n\n(Not available now, so not in your team: {}.)", names.join("; "))
}
