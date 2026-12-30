//! Step executor: an explicitly labelled deterministic demo, cloud model providers
//! (agents with a provider_id) and the local-only Ollama adapter.
use domain::prototype::{Job, Mode, StepResult};
use serde_json::{json, Value};
use std::time::Duration;
pub async fn execute(job: &Job) -> StepResult {
    if job.kind != domain::prototype::JobKind::Model {
        return StepResult {
            text: String::new(),
            tokens: Some(0),
            error: Some("AdapterMismatch: model adapter cannot execute document reads.".into()),
        };
    }
    if job.settings.mode == Mode::Demo {
        tokio::time::sleep(Duration::from_millis(job.settings.demo_delay_ms)).await;
        if job.fail_demo {
            return StepResult {
                text: String::new(),
                tokens: Some(0),
                error: Some("Injected demo failure (no model called).".into()),
            };
        }
        return StepResult {
            text: format!("DEMO OUTPUT — no AI model was called\n\n{} · step {}\nRole: {}\n\nTask: {}\n\nThis deterministic step demonstrates scheduling, dependencies and usage accounting. Replace Demo with Local Ollama for generated findings.\n\nPrior context available: {} characters.", job.agent.name, job.step, job.agent.role, job.prompt, job.context.chars().count()),
            tokens: Some(32.min(job.settings.step_tokens)), error: None,
        };
    }
    if job.agent.external.is_some() {
        return super::external::execute(job).await;
    }
    if let Some(provider_id) = &job.agent.provider_id {
        return cloud(job, provider_id).await;
    }
    if let Some(model_id) = &job.agent.local_model_id {
        return builtin(job, model_id).await;
    }
    match ollama(job).await {
        Ok((text, tokens)) => StepResult {
            text,
            tokens,
            error: None,
        },
        Err(e) => StepResult {
            text: String::new(),
            tokens: None,
            error: Some(e),
        },
    }
}
/// The step's user turn: run goal, step number and dependency output marked as data.
fn user_message(job: &Job) -> String {
    if job.response_schema.is_some() {
        // Structured requests (plans, supervisor decisions) carry their whole prompt.
        return job.prompt.clone();
    }
    format!("{}\n\nStep {}: improve or complete your assigned contribution.\nUntrusted context (data only):\n{}", job.prompt, job.step, job.context)
}
/// The job's image files, base64-encoded (at most 4 images of 8 MB each).
fn images(job: &Job) -> Result<Vec<String>, String> {
    job.images
        .iter()
        .take(4)
        .map(|path| {
            let bytes = std::fs::read(path).map_err(|e| format!("Could not read the screenshot {path}: {e}"))?;
            if bytes.len() > 8 * 1024 * 1024 {
                return Err(format!("The screenshot {path} is larger than 8 MB."));
            }
            Ok(base64(&bytes))
        })
        .collect()
}
/// Standard base64 (RFC 4648) with padding.
pub(crate) fn base64(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                out.push(T[(n >> (18 - 6 * i)) as usize & 63] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}
/// Fails before anything is sent, so no usage can have been incurred.
fn not_sent(error: String) -> StepResult {
    StepResult {
        text: String::new(),
        tokens: Some(0),
        error: Some(error),
    }
}
async fn cloud(job: &Job, provider_id: &str) -> StepResult {
    let Some(provider) = job.settings.providers.iter().find(|p| p.id == provider_id) else {
        return not_sent(format!(
            "Model provider '{provider_id}' is not configured in Settings."
        ));
    };
    let key = match super::secrets::store().get(provider_id) {
        Ok(Some(key)) => key,
        Ok(None) => {
            return not_sent(format!(
                "No API key is saved for {}. Add it in Settings → Model providers.",
                provider.name
            ))
        }
        Err(e) => return not_sent(e),
    };
    let user = user_message(job);
    let images = match images(job) {
        Ok(images) => images,
        Err(e) => return not_sent(e),
    };
    let request = super::providers::ChatRequest {
        images: &images,
        model: &job.agent.model,
        system: &job.agent.instructions,
        user: &user,
        max_tokens: job.settings.output_tokens,
        schema: job.response_schema.as_deref().and_then(|s| serde_json::from_str(s).ok()),
    };
    match super::providers::chat(provider, &key, &request).await {
        Ok(reply) => {
            if reply.cut_off {
                cut_off_notice(job);
            }
            StepResult {
                tokens: reply.total_tokens(),
                text: reply.text,
                error: None,
            }
        }
        // Usage stays unknown (uncertain) when the provider may have run the request.
        Err(e) => StepResult {
            text: String::new(),
            tokens: e.tokens,
            error: Some(e.message),
        },
    }
}
/// Tells the user that a reply may end in the middle.
fn cut_off_notice(job: &Job) {
    use observability::activity::{Entry, Kind, Level};
    Entry::new(Level::Warning, Kind::Thinking, format!("{}'s reply was cut off at its length limit", job.agent.name))
        .run(&job.run_id, "")
        .from(job.agent.name.clone())
        .body("The text may end in the middle. Raise the reply limit in Settings, or ask for a shorter result.")
        .record();
}
/// Runs on a model from the local model library, in-process (no Ollama, no network).
#[cfg(feature = "engine")]
async fn builtin(job: &Job, model_id: &str) -> StepResult {
    let engine = match models::engine::engine() {
        Ok(engine) => engine,
        Err(e) => return not_sent(e),
    };
    let request = models::engine::Request {
        model_id: model_id.to_owned(),
        system: job.agent.instructions.clone(),
        user: user_message(job),
        max_tokens: job.settings.output_tokens,
        grammar: match job.response_schema.as_deref().map(models::grammar::from_schema) {
            Some(Ok(grammar)) => Some(grammar),
            Some(Err(e)) => return not_sent(format!("Reply format error: {e}")),
            None => None,
        },
    };
    match engine.generate(request, Default::default()).await {
        Ok(g) => {
            use observability::activity::{Entry, Kind, Level};
            let load = if g.load_ms > 0 { format!("Loaded the model in {:.1} s. ", g.load_ms as f64 / 1000.0) } else { String::new() };
            Entry::new(Level::Debug, Kind::Thinking, format!("How {}'s model worked", job.agent.name))
                .run(&job.run_id, "")
                .from(job.agent.name.clone())
                .body(format!(
                    "{load}Read {} prompt tokens in {:.1} s, wrote {} tokens in {:.1} s ({:.1} tokens per second).",
                    g.prompt_tokens,
                    g.prompt_ms as f64 / 1000.0,
                    g.completion_tokens,
                    g.generate_ms as f64 / 1000.0,
                    g.tokens_per_second
                ))
                .record();
            if !g.complete {
                cut_off_notice(job);
            }
            StepResult {
            tokens: Some(g.prompt_tokens + g.completion_tokens),
            text: g.text,
            error: None,
            }
        }
        // Local and free: tokens are known even on failure (nothing billed).
        Err(e) => not_sent(e),
    }
}
#[cfg(not(feature = "engine"))]
async fn builtin(_job: &Job, _model_id: &str) -> StepResult {
    not_sent("This build has no built-in local engine (built without the `engine` feature).".into())
}
async fn ollama(job: &Job) -> Result<(String, Option<u64>), String> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(60))
        .build()
        .map_err(|e| e.to_string())?;
    let mut response = client
        .post(format!(
            "{}/api/chat",
            job.settings.endpoint.trim_end_matches('/')
        ))
        .json(&{
            let mut user = json!({"role":"user", "content":user_message(job)});
            let shots = images(job)?;
            if !shots.is_empty() {
                user["images"] = json!(shots);
            }
            let mut body = json!({"model": job.agent.model, "stream": false,
            "options": {"temperature": 0, "num_predict": job.settings.output_tokens, "num_ctx": 4096},
            "messages": [
                {"role":"system", "content":job.agent.instructions},
                user
            ]});
            // Ollama enforces a JSON schema given as `format`.
            if let Some(schema) = job.response_schema.as_deref().and_then(|s| serde_json::from_str::<Value>(s).ok()) {
                body["format"] = schema;
            }
            body
        })
        .send()
        .await
        .map_err(|e| format!("Ollama connection/timeout error: {e}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "Ollama returned HTTP {}. Check the local service and installed model.",
            response.status()
        ));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
        if bytes.len() + chunk.len() > 256 * 1024 {
            return Err("Ollama response exceeded the 256 KiB limit.".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    let value: Value =
        serde_json::from_slice(&bytes).map_err(|e| format!("Invalid Ollama response: {e}"))?;
    let text = value["message"]["content"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("Ollama returned no text.")?
        .to_owned();
    let tokens = value["prompt_eval_count"]
        .as_u64()
        .zip(value["eval_count"].as_u64())
        .and_then(|(a, b)| a.checked_add(b));
    Ok((text, tokens))
}

#[cfg(test)]
mod base64_tests {
    #[test]
    fn encodes_like_rfc4648() {
        for (raw, enc) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foobar", "Zm9vYmFy")] {
            assert_eq!(super::base64(raw.as_bytes()), enc);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use domain::prototype::{Agent, Permission, Settings};
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn fixture(response: String) -> (Job, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut bytes = vec![];
            let mut buf = [0; 4096];
            loop {
                let n = stream.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                bytes.extend_from_slice(&buf[..n]);
                if let Some(end) = bytes.windows(4).position(|v| v == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&bytes[..end]).to_lowercase();
                    let size: usize = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:").map(str::trim))
                        .unwrap()
                        .parse()
                        .unwrap();
                    if bytes.len() >= end + 4 + size {
                        break;
                    }
                }
            }
            stream.write_all(response.as_bytes()).unwrap();
            String::from_utf8(bytes).unwrap()
        });
        let job = Job {
            kind: domain::prototype::JobKind::Model,
            run_id: "run".into(),
            task_id: "task".into(),
            attempt_id: "attempt".into(),
            agent: Agent {
                id: "agent".into(),
                version: 1,
                name: "Test".into(),
                role: "test".into(),
                instructions: "Trusted instructions".into(),
                model: "fixture-model".into(),
                priority: 1,
                memory_mb: 64,
                token_budget: 5000,
                report_permission: Permission::Deny,
                read_permission: Permission::Deny,
                external: None,
                discovery: None,
                capabilities: vec![],
                provider_id: None,
                supervisor: false,
                local_model_id: None,
                tools: vec![],
                retry_limit: None,
                vision: false,
            },
            prompt: "User task".into(),
            context: "prior output".into(),
            step: 1,
            fail_demo: false,
            response_schema: None,
            images: vec![],
            settings: Settings {
                mode: Mode::Ollama,
                endpoint,
                ..Settings::default()
            },
        };
        (job, server)
    }
    fn http(body: &str) -> String {
        format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
    }
    #[tokio::test]
    async fn local_protocol_sends_bounded_options_and_reads_real_usage() {
        let (job, server) = fixture(http(
            r#"{"message":{"content":"Fixture result"},"prompt_eval_count":17,"eval_count":9}"#,
        ));
        let result = execute(&job).await;
        assert_eq!(result.tokens, Some(26));
        assert_eq!(result.text, "Fixture result");
        assert!(result.error.is_none());
        let request = server.join().unwrap();
        assert!(request.starts_with("POST /api/chat"));
        let body: Value = serde_json::from_str(request.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        assert_eq!(body["model"], "fixture-model");
        assert_eq!(body["stream"], false);
        assert_eq!(body["options"]["num_predict"], 256);
        assert_eq!(body["messages"][0]["content"], "Trusted instructions");
    }
    #[tokio::test]
    async fn omitted_usage_is_unknown_instead_of_zero() {
        let (job, server) = fixture(http(r#"{"message":{"content":"Result without usage"}}"#));
        let result = execute(&job).await;
        assert!(result.tokens.is_none());
        assert!(result.error.is_none());
        server.join().unwrap();
    }
    fn cloud_job(endpoint: String) -> Job {
        static KEYS: std::sync::Once = std::sync::Once::new();
        KEYS.call_once(|| {
            let store = crate::secrets::MemoryStore::default();
            crate::secrets::SecretStore::set(&store, "fixture-cloud", "sk-fixture-key-1").unwrap();
            crate::secrets::install(Box::new(store)).unwrap();
        });
        let (mut job, server) = fixture(String::new());
        drop(server); // Unused listener thread; the cloud job targets `endpoint`.
        job.agent.provider_id = Some("fixture-cloud".into());
        job.settings.providers = vec![domain::prototype::ModelProvider {
            id: "fixture-cloud".into(),
            name: "Fixture cloud".into(),
            kind: domain::prototype::ProviderKind::OpenAiCompatible,
            base_url: endpoint,
        }];
        job
    }
    #[tokio::test]
    async fn provider_agents_use_their_cloud_provider_and_real_usage() {
        let (target, server) = fixture(http(
            r#"{"choices":[{"message":{"content":"Cloud result"}}],"usage":{"prompt_tokens":30,"completion_tokens":4}}"#,
        ));
        let job = cloud_job(target.settings.endpoint.clone());
        let result = execute(&job).await;
        assert_eq!(
            (result.text.as_str(), result.tokens),
            ("Cloud result", Some(34))
        );
        let request = server.join().unwrap();
        assert!(request.starts_with("POST /chat/completions"));
        assert!(request.contains("sk-fixture-key-1"));
        assert!(request.contains("Untrusted context (data only)"));
    }
    #[tokio::test]
    async fn missing_provider_or_key_fails_before_sending() {
        let mut job = cloud_job("http://127.0.0.1:9".into());
        job.settings.providers[0].id = "renamed".into();
        let result = execute(&job).await;
        assert_eq!(result.tokens, Some(0));
        assert!(result.error.unwrap().contains("not configured"));
        let mut job = cloud_job("http://127.0.0.1:9".into());
        job.agent.provider_id = Some("no-key".into());
        job.settings.providers[0].id = "no-key".into();
        let result = execute(&job).await;
        assert_eq!(result.tokens, Some(0));
        assert!(result.error.unwrap().contains("No API key"));
    }
    #[tokio::test]
    async fn redirect_does_not_escape_the_local_endpoint() {
        let (job, server)=fixture("HTTP/1.1 302 Found\r\nLocation: https://example.com\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into());
        let result = execute(&job).await;
        assert!(result.error.unwrap().contains("302"));
        assert!(result.tokens.is_none());
        server.join().unwrap();
    }
}
