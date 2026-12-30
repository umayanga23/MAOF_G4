//! Which agents can actually run right now. The planner only gets agents that
//! can, so it never plans (or reassigns) work for one whose model is missing.
use domain::prototype::{Agent, Settings};
use std::time::Duration;

/// Agents that cannot run now, with the reason.
pub async fn unavailable(agents: &[Agent], settings: &Settings) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut ollama: Option<bool> = None;
    for a in agents {
        if let Some(e) = &a.external {
            if let Some(why) = llm::external::missing_credentials(e) {
                out.push((a.id.clone(), why));
            } else if !reachable(&e.endpoint).await {
                out.push((a.id.clone(), format!("its service does not answer at {}", e.endpoint)));
            }
            continue;
        }
        if let Some(id) = &a.provider_id {
            // A cloud agent cannot work without its key; the provider itself is
            // checked when called.
            if matches!(llm::secrets::store().get(id), Ok(None)) {
                let name = settings.providers.iter().find(|p| &p.id == id).map_or(id.as_str(), |p| p.name.as_str());
                out.push((a.id.clone(), format!("no API key is saved for {name}")));
            }
            continue;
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
        tokio::time::timeout(Duration::from_millis(3000), tokio::net::TcpStream::connect(addr)).await,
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

/// What the supervisor is told about each agent's model, measured from the
/// model file (size, quantization, layers) rather than its display name, so it
/// can tell a stronger model from a weaker one whatever the user called them.
pub fn model_notes(team: &[Agent]) -> std::collections::BTreeMap<String, String> {
    let Some(lib) = models::library::try_get() else { return Default::default() };
    let measured = |a: &Agent| {
        let m = lib.find(a.local_model_id.as_deref()?)?;
        parameters(m.size_bytes, &m.info.quantization)
    };
    let largest = team.iter().filter_map(measured).fold(0.0, f64::max);
    team.iter()
        .filter_map(|a| {
            let m = lib.find(a.local_model_id.as_deref()?)?;
            let file = m.path.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
            let size = match parameters(m.size_bytes, &m.info.quantization) {
                Some(b) => format!("about {b:.1}B parameters"),
                None => format!("{:.1} GB file", m.size_bytes as f64 / 1e9),
            };
            Some((
                a.id.clone(),
                format!(
                    "{} (runs on this PC; {size}, {} quantization{}; file {file}){}",
                    m.name, m.info.quantization, m.info.block_count.map(|n| format!(", {n} layers")).unwrap_or_default(),
                    if measured(a).is_some_and(|b| b >= largest * 0.95) { " [MOST CAPABLE local model: prefer for PC and difficult tasks]" } else { "" }
                ),
            ))
        })
        .collect()
}

/// Measured model size per agent, in millions of parameters, where known.
pub fn model_sizes(team: &[Agent]) -> std::collections::BTreeMap<String, u32> {
    let Some(lib) = models::library::try_get() else { return Default::default() };
    team.iter()
        .filter_map(|a| {
            let m = lib.find(a.local_model_id.as_deref()?)?;
            Some((a.id.clone(), (parameters(m.size_bytes, &m.info.quantization)? * 1000.0) as u32))
        })
        .collect()
}

/// Approximate parameter count, in billions, from the file size and the
/// average bits per weight of its GGUF quantization type.
fn parameters(size_bytes: u64, quantization: &str) -> Option<f64> {
    let q = quantization.to_ascii_uppercase();
    let bits = [
        ("IQ1", 1.8), ("IQ2", 2.5), ("IQ3", 3.4), ("IQ4", 4.4), ("Q2_K", 3.35), ("Q3_K_S", 3.5),
        ("Q3_K_M", 3.9), ("Q3_K_L", 4.3), ("Q3_K", 3.9), ("Q4_0", 4.55), ("Q4_1", 5.0), ("Q4_K_S", 4.6),
        ("Q4_K_M", 4.85), ("Q4_K", 4.85), ("Q5_0", 5.5), ("Q5_1", 6.0), ("Q5_K_S", 5.55), ("Q5_K_M", 5.7),
        ("Q5_K", 5.7), ("Q6_K", 6.56), ("Q8_0", 8.5), ("BF16", 16.0), ("F16", 16.0), ("F32", 32.0),
    ]
    .iter()
    .find(|(name, _)| q.starts_with(name))
    .map(|(_, b)| *b)?;
    Some(size_bytes as f64 * 8.0 / bits / 1e9)
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_note_never_names_an_agent_as_unavailable() {
        assert_eq!(super::note(&[]), "");
        let note = super::note(&[("old-researcher".into(), "Ollama is not running".into())]);
        assert!(note.contains("1 other saved agent") && note.contains("ready to work") && !note.contains("esearcher"), "{note}");
    }

    #[test]
    fn parameter_counts_come_from_file_size_and_quantization() {
        let p = |size: u64, q: &str| super::parameters(size, q).map(|b| (b * 10.0).round() / 10.0);
        assert_eq!(p(2_708_800_320, "Q4_K_M"), Some(4.5));
        assert_eq!(p(1_272_739_360, "Q6_K"), Some(1.6));
        assert_eq!(p(1_000, "SOMETHING_NEW"), None);
    }
}

/// A note for the planner that some agents are left out. Their names are not
/// given: a working agent may have the same name, and the planner would then
/// wrongly treat that one as unavailable too.
pub fn note(down: &[(String, String)]) -> String {
    if down.is_empty() {
        return String::new();
    }
    format!("\n\n({} other saved agent(s) cannot run now and were already removed. Every member in the team list below is ready to work.)", down.len())
}
