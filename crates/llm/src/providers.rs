//! Cloud model providers behind one call: OpenAI-compatible /chat/completions,
//! Anthropic /v1/messages and Gemini generateContent. Each returns text plus the
//! provider's own token usage; unknown usage stays `None`, never zero.
use domain::prototype::{ModelProvider, ProviderKind};
use serde_json::{json, Value};
use std::time::Duration;

const MAX_RESPONSE_BYTES: usize = 512 * 1024;
const ANTHROPIC_VERSION: &str = "2023-06-01";

/// Longest wait for one cloud reply (long answers with hidden thinking are slow).
pub const CHAT_TIMEOUT: Duration = Duration::from_secs(240);
/// Longest time for a whole step, with repeated requests.
pub const CALL_LIMIT: Duration = Duration::from_secs(540);
/// Requests per step when the provider is busy.
const MAX_TRIES: u32 = 4;
/// Longest pause a provider may ask for before the step fails instead.
const MAX_PAUSE: Duration = Duration::from_secs(60);
/// Reply limit for the second try when hidden thinking used up the first.
const ROOMY_REPLY: u32 = 8192;

pub struct ChatRequest<'a> {
    pub model: &'a str,
    pub system: &'a str,
    pub user: &'a str,
    pub max_tokens: u32,
    /// JSON Schema for a structured reply. Sent as `response_format` (OpenAI-compatible)
    /// or JSON mode (Gemini); Anthropic has no JSON mode, so it relies on the prompt.
    pub schema: Option<Value>,
    /// PNG images, base64-encoded, shown with the user turn (vision models).
    pub images: &'a [String],
}
#[derive(Debug, PartialEq, Eq)]
pub struct ChatReply {
    pub text: String,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    /// The reply stopped at its length limit, so it may be incomplete.
    pub cut_off: bool,
}
/// A cloud call that did not give a usable reply.
#[derive(Debug, Clone, Default)]
pub struct ChatError {
    pub message: String,
    /// Tokens the provider is known to have charged (0 when it did not run the
    /// request); `None` when that cannot be known.
    pub tokens: Option<u64>,
    status: u16,
    /// Worth asking again: the provider did not run the request.
    busy: bool,
    retry_after: Option<Duration>,
    /// All of the reply's length went to hidden thinking.
    out_of_room: bool,
}
impl std::ops::Deref for ChatError {
    type Target = str;
    fn deref(&self) -> &str {
        &self.message
    }
}
impl From<String> for ChatError {
    fn from(message: String) -> Self {
        Self { message, ..Self::default() }
    }
}
impl From<&str> for ChatError {
    fn from(message: &str) -> Self {
        message.to_owned().into()
    }
}
impl ChatReply {
    pub fn total_tokens(&self) -> Option<u64> {
        self.input_tokens
            .zip(self.output_tokens)
            .and_then(|(a, b)| a.checked_add(b))
    }
}

fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(15))
        .timeout(CHAT_TIMEOUT)
        .build()
        .map_err(|e| e.to_string())
}
fn base(p: &ModelProvider) -> &str {
    p.base_url.trim_end_matches('/')
}
fn authorize(
    p: &ModelProvider,
    key: &str,
    request: reqwest::RequestBuilder,
) -> reqwest::RequestBuilder {
    match p.kind {
        ProviderKind::OpenAiCompatible => request.bearer_auth(key),
        ProviderKind::Anthropic => request
            .header("x-api-key", key)
            .header("anthropic-version", ANTHROPIC_VERSION),
        ProviderKind::Gemini => request.header("x-goog-api-key", key),
    }
}

/// What a model accepts. Models differ, and new ones drop or rename settings, so
/// this is learned from the provider's own refusals instead of model names.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Shape {
    structured: bool,
    temperature: bool,
    /// The reply limit is called `max_completion_tokens`.
    renamed_limit: bool,
}
impl Shape {
    /// The next thing to try after a "bad request" answer, if there is one.
    fn after(self, error: &str) -> Option<Self> {
        let e = error.to_lowercase();
        let next = if e.contains("max_completion_tokens") && !self.renamed_limit {
            Self { renamed_limit: true, ..self }
        } else if e.contains("temperature") {
            Self { temperature: false, ..self }
        } else {
            Self { structured: false, ..self }
        };
        (next != self).then_some(next)
    }
}

/// Sends one non-streaming chat turn. Asks again only when the provider refused
/// the request without running it, or when hidden thinking left no room for a reply.
pub async fn chat(p: &ModelProvider, key: &str, r: &ChatRequest<'_>) -> Result<ChatReply, ChatError> {
    match tokio::time::timeout(CALL_LIMIT, chat_patiently(p, key, r)).await {
        Ok(result) => result,
        Err(_) => Err(format!("{} took too long to answer (timed out).", p.name).into()),
    }
}
async fn chat_patiently(p: &ModelProvider, key: &str, r: &ChatRequest<'_>) -> Result<ChatReply, ChatError> {
    let mut shape = Shape {
        structured: r.schema.is_some() && p.kind != ProviderKind::Anthropic,
        // Current Claude models refuse sampling settings; none needs them.
        temperature: p.kind != ProviderKind::Anthropic,
        renamed_limit: false,
    };
    let (mut tries, mut max_tokens, mut spent) = (1, r.max_tokens, 0);
    loop {
        let error = match chat_once(p, key, r, shape, max_tokens).await {
            // Structured replies are useless when they end in the middle.
            Ok(reply) if reply.cut_off && r.schema.is_some() && max_tokens < ROOMY_REPLY => ChatError {
                tokens: reply.total_tokens(),
                out_of_room: true,
                ..Default::default()
            },
            Ok(mut reply) => {
                reply.input_tokens = reply.input_tokens.map(|n| n + spent);
                return Ok(reply);
            }
            Err(error) => error,
        };
        if error.out_of_room && max_tokens < ROOMY_REPLY {
            let Some(used) = error.tokens else { return Err(error) };
            spent += used;
            max_tokens = ROOMY_REPLY;
            continue;
        }
        if matches!(error.status, 400 | 422) {
            if let Some(next) = shape.after(&error.message) {
                shape = next;
                continue;
            }
        }
        let pause = error.retry_after.unwrap_or(Duration::from_secs(1 << tries));
        if !error.busy || tries >= MAX_TRIES || pause > MAX_PAUSE {
            return Err(ChatError { tokens: error.tokens.map(|n| n + spent), ..error });
        }
        tries += 1;
        tokio::time::sleep(pause).await;
    }
}
async fn chat_once(p: &ModelProvider, key: &str, r: &ChatRequest<'_>, shape: Shape, max_tokens: u32) -> Result<ChatReply, ChatError> {
    let schema = r.schema.as_ref().filter(|_| shape.structured);
    // Plain text stays a string; with images each API takes a list of parts.
    let (url, mut body) = match p.kind {
        ProviderKind::OpenAiCompatible => {
            let user = if r.images.is_empty() {
                json!(r.user)
            } else {
                let mut parts = vec![json!({"type": "text", "text": r.user})];
                parts.extend(r.images.iter().map(|b| json!({"type": "image_url", "image_url": {"url": format!("data:image/png;base64,{b}")}})));
                json!(parts)
            };
            (
                format!("{}/chat/completions", base(p)),
                json!({"model": r.model, if shape.renamed_limit { "max_completion_tokens" } else { "max_tokens" }: max_tokens, "stream": false,
                       "messages": [{"role": "system", "content": r.system}, {"role": "user", "content": user}]}),
            )
        }
        ProviderKind::Anthropic => {
            let user = if r.images.is_empty() {
                json!(r.user)
            } else {
                let mut parts: Vec<Value> = r.images.iter().map(|b| json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": b}})).collect();
                parts.push(json!({"type": "text", "text": r.user}));
                json!(parts)
            };
            (
                format!("{}/v1/messages", base(p)),
                json!({"model": r.model, "max_tokens": max_tokens, "system": r.system,
                       "messages": [{"role": "user", "content": user}]}),
            )
        }
        ProviderKind::Gemini => {
            let mut parts = vec![json!({"text": r.user})];
            parts.extend(r.images.iter().map(|b| json!({"inline_data": {"mime_type": "image/png", "data": b}})));
            (
                format!("{}/v1beta/models/{}:generateContent", base(p), r.model),
                json!({"systemInstruction": {"parts": [{"text": r.system}]},
                       "contents": [{"role": "user", "parts": parts}],
                       "generationConfig": {"maxOutputTokens": max_tokens}}),
            )
        }
    };
    if shape.temperature {
        match p.kind {
            ProviderKind::OpenAiCompatible => body["temperature"] = json!(0),
            ProviderKind::Gemini => body["generationConfig"]["temperature"] = json!(0),
            ProviderKind::Anthropic => {}
        }
    }
    if let Some(schema) = schema {
        match p.kind {
            ProviderKind::OpenAiCompatible => {
                body["response_format"] = json!({"type": "json_schema", "json_schema": {"name": "reply", "schema": schema}});
            }
            ProviderKind::Gemini => body["generationConfig"]["responseMimeType"] = json!("application/json"),
            ProviderKind::Anthropic => {}
        }
    }
    let value = send(p, key, authorize(p, key, client()?.post(url)).json(&body)).await?;
    parse_chat(p.kind, &value)
}

/// Lists model names for "Test connection"; proves the address and key work without spending tokens.
pub async fn list_models(p: &ModelProvider, key: &str) -> Result<Vec<String>, String> {
    let url = match p.kind {
        ProviderKind::OpenAiCompatible => format!("{}/models", base(p)),
        ProviderKind::Anthropic => format!("{}/v1/models", base(p)),
        ProviderKind::Gemini => format!("{}/v1beta/models", base(p)),
    };
    let value = send(p, key, authorize(p, key, client()?.get(url))).await.map_err(|e| e.message)?;
    let items = value["data"]
        .as_array()
        .or_else(|| value["models"].as_array())
        .ok_or("The provider returned no model list.")?;
    let mut names: Vec<String> = items
        .iter()
        .filter_map(|m| m["id"].as_str().or_else(|| m["name"].as_str()))
        .map(|n| n.trim_start_matches("models/").to_string())
        .take(200)
        .collect();
    names.sort();
    Ok(names)
}

async fn send(
    p: &ModelProvider,
    key: &str,
    request: reqwest::RequestBuilder,
) -> Result<Value, ChatError> {
    let mut response = request.send().await.map_err(|e| ChatError {
        message: if e.is_timeout() && !e.is_connect() {
            format!("{} did not answer in time (timed out).", p.name)
        } else {
            format!("Could not reach {}: {}", p.name, scrub(&e.to_string(), key))
        },
        // No connection: nothing was sent.
        tokens: e.is_connect().then_some(0),
        busy: e.is_connect(),
        ..Default::default()
    })?;
    let status = response.status();
    let retry_after = response
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok()?.trim().parse().ok())
        .map(Duration::from_secs);
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| scrub(&e.to_string(), key))?
    {
        if bytes.len() + chunk.len() > MAX_RESPONSE_BYTES {
            return Err(format!("{} response exceeded the 512 KiB limit.", p.name).into());
        }
        bytes.extend_from_slice(&chunk);
    }
    let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    if !status.is_success() {
        let detail = value["error"]["message"]
            .as_str()
            .or_else(|| value["error"].as_str())
            .unwrap_or("");
        let detail: String = scrub(detail, key).chars().take(200).collect();
        let hint = match status.as_u16() {
            401 | 403 => "The API key was rejected. Check it in Settings → Model providers.",
            404 => "Address or model not found. Check the base URL and the model name.",
            429 => "Rate limit or quota reached at the provider. Wait, or check your plan.",
            300..=399 => "The provider redirected the request; redirects are not followed.",
            500..=599 => "The provider is busy or has a problem. Try again later.",
            _ => "The provider returned an error.",
        };
        let code = status.as_u16();
        let message = format!(
            "{} HTTP {}: {hint}{}",
            p.name,
            status.as_u16(),
            if detail.is_empty() {
                String::new()
            } else {
                format!(" ({detail})")
            }
        );
        return Err(ChatError {
            message,
            // Refused requests are not run. After other server errors and
            // timeouts, that is not certain.
            tokens: (code < 500 && code != 408 || matches!(code, 503 | 529)).then_some(0),
            status: code,
            busy: matches!(code, 429 | 503 | 529),
            retry_after,
            out_of_room: false,
        });
    }
    if value.is_null() {
        return Err(format!("{} returned a response that is not JSON.", p.name).into());
    }
    Ok(value)
}

fn parse_chat(kind: ProviderKind, v: &Value) -> Result<ChatReply, ChatError> {
    let (text, input, output) = match kind {
        ProviderKind::OpenAiCompatible => (
            v["choices"][0]["message"]["content"]
                .as_str()
                .map(str::to_owned),
            v["usage"]["prompt_tokens"].as_u64(),
            v["usage"]["completion_tokens"].as_u64(),
        ),
        ProviderKind::Anthropic => (
            v["content"].as_array().map(|parts| {
                parts
                    .iter()
                    .filter(|c| c["type"] == "text")
                    .filter_map(|c| c["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("")
            }),
            v["usage"]["input_tokens"].as_u64(),
            v["usage"]["output_tokens"].as_u64(),
        ),
        ProviderKind::Gemini => (
            v["candidates"][0]["content"]["parts"]
                .as_array()
                .map(|parts| {
                    parts
                        .iter()
                        .filter_map(|c| c["text"].as_str())
                        .collect::<Vec<_>>()
                        .join("")
                }),
            v["usageMetadata"]["promptTokenCount"].as_u64(),
            // Hidden thinking is charged like the reply.
            v["usageMetadata"]["candidatesTokenCount"]
                .as_u64()
                .or(v["usageMetadata"]["thoughtsTokenCount"].as_u64().map(|_| 0))
                .map(|n| n + v["usageMetadata"]["thoughtsTokenCount"].as_u64().unwrap_or(0)),
        ),
    };
    let ended = match kind {
        ProviderKind::OpenAiCompatible => &v["choices"][0]["finish_reason"],
        ProviderKind::Anthropic => &v["stop_reason"],
        ProviderKind::Gemini => &v["candidates"][0]["finishReason"],
    }
    .as_str()
    .unwrap_or("");
    let cut_off = matches!(ended, "length" | "max_tokens" | "MAX_TOKENS" | "model_context_window_exceeded");
    let declined = matches!(ended, "refusal" | "content_filter" | "SAFETY" | "PROHIBITED_CONTENT");
    let text = text
        .filter(|t| !t.trim().is_empty())
        .filter(|_| !declined)
        .ok_or_else(|| ChatError {
            message: if declined {
                "The model declined this request for safety reasons. Reword the task or use another model.".into()
            } else if cut_off {
                "The model used its whole reply limit without writing an answer. Raise the reply limit in Settings.".into()
            } else {
                "The model returned no text.".into()
            },
            tokens: input.zip(output).and_then(|(a, b)| a.checked_add(b)),
            out_of_room: cut_off,
            ..Default::default()
        })?;
    Ok(ChatReply {
        text,
        input_tokens: input,
        output_tokens: output,
        cut_off,
    })
}

/// Belt and braces: never let a key appear in an error that reaches the UI or event log.
fn scrub(message: &str, key: &str) -> String {
    if key.len() >= 8 {
        message.replace(key, "[key]")
    } else {
        message.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// One-shot local HTTP server; returns its base URL and the raw request it received.
    fn server(response: String) -> (String, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut bytes = vec![];
            let mut buf = [0; 4096];
            loop {
                let n = stream.read(&mut buf).unwrap();
                bytes.extend_from_slice(&buf[..n]);
                if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&bytes[..end]).to_lowercase();
                    let size: usize = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:").map(str::trim))
                        .map_or(0, |s| s.parse().unwrap());
                    if bytes.len() >= end + 4 + size {
                        break;
                    }
                }
                if n == 0 {
                    break;
                }
            }
            stream.write_all(response.as_bytes()).unwrap();
            String::from_utf8(bytes).unwrap()
        });
        (url, handle)
    }
    fn http(status: &str, body: &str) -> String {
        format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
    }
    fn provider(kind: ProviderKind, base_url: String) -> ModelProvider {
        ModelProvider {
            id: "p".into(),
            name: "Fixture".into(),
            kind,
            base_url,
        }
    }
    const REQUEST: ChatRequest = ChatRequest {
        images: &[],
        model: "m-1",
        system: "Be brief.",
        user: "Hello",
        max_tokens: 64,
        schema: None,
    };
    const KEY: &str = "sk-fixture-secret-123";

    #[tokio::test]
    async fn openai_compatible_sends_bearer_and_reads_usage() {
        let (url, req) = server(http(
            "200 OK",
            r#"{"choices":[{"message":{"content":"Hi"}}],"usage":{"prompt_tokens":12,"completion_tokens":3}}"#,
        ));
        let reply = chat(
            &provider(ProviderKind::OpenAiCompatible, url),
            KEY,
            &REQUEST,
        )
        .await
        .unwrap();
        assert_eq!(
            reply,
            ChatReply {
                text: "Hi".into(),
                input_tokens: Some(12),
                output_tokens: Some(3),
                cut_off: false,
            }
        );
        let raw = req.join().unwrap();
        assert!(raw.starts_with("POST /chat/completions"));
        assert!(raw
            .to_lowercase()
            .contains(&format!("authorization: bearer {}", KEY.to_lowercase())));
        let body: Value = serde_json::from_str(raw.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        assert_eq!(body["messages"][0]["content"], "Be brief.");
        assert_eq!(body["max_tokens"], 64);
    }
    #[tokio::test]
    async fn anthropic_uses_its_headers_and_joins_text_blocks() {
        let (url, req) = server(http(
            "200 OK",
            r#"{"content":[{"type":"text","text":"A"},{"type":"text","text":"B"}],"usage":{"input_tokens":20,"output_tokens":5}}"#,
        ));
        let reply = chat(&provider(ProviderKind::Anthropic, url), KEY, &REQUEST)
            .await
            .unwrap();
        assert_eq!(reply.text, "AB");
        assert_eq!(reply.total_tokens(), Some(25));
        let raw = req.join().unwrap().to_lowercase();
        assert!(raw.starts_with("post /v1/messages"));
        assert!(raw.contains(&format!("x-api-key: {}", KEY.to_lowercase())));
        assert!(raw.contains("anthropic-version: 2023-06-01"));
    }
    #[tokio::test]
    async fn gemini_targets_the_model_and_reads_usage_metadata() {
        let (url, req) = server(http(
            "200 OK",
            r#"{"candidates":[{"content":{"parts":[{"text":"G"}]}}],"usageMetadata":{"promptTokenCount":7,"candidatesTokenCount":2}}"#,
        ));
        let reply = chat(&provider(ProviderKind::Gemini, url), KEY, &REQUEST)
            .await
            .unwrap();
        assert_eq!(reply.total_tokens(), Some(9));
        let raw = req.join().unwrap();
        assert!(raw.starts_with("POST /v1beta/models/m-1:generateContent"));
        assert!(raw.to_lowercase().contains("x-goog-api-key"));
    }
    #[tokio::test]
    async fn missing_usage_is_unknown_not_zero() {
        let (url, req) = server(http(
            "200 OK",
            r#"{"choices":[{"message":{"content":"Hi"}}]}"#,
        ));
        let reply = chat(
            &provider(ProviderKind::OpenAiCompatible, url),
            KEY,
            &REQUEST,
        )
        .await
        .unwrap();
        assert_eq!(reply.total_tokens(), None);
        req.join().unwrap();
    }
    #[tokio::test]
    async fn rejected_key_gives_a_hint_and_never_echoes_the_key() {
        let body = format!(r#"{{"error":{{"message":"Incorrect API key provided: {KEY}"}}}}"#);
        let (url, req) = server(http("401 Unauthorized", &body));
        let error = chat(
            &provider(ProviderKind::OpenAiCompatible, url),
            KEY,
            &REQUEST,
        )
        .await
        .unwrap_err();
        assert!(error.contains("401") && error.contains("rejected"));
        assert!(!error.contains(KEY));
        req.join().unwrap();
    }
    #[tokio::test]
    async fn redirects_are_not_followed() {
        let (url, req) = server("HTTP/1.1 302 Found\r\nLocation: https://example.com\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into());
        let error = chat(&provider(ProviderKind::Anthropic, url), KEY, &REQUEST)
            .await
            .unwrap_err();
        assert!(error.contains("302"));
        req.join().unwrap();
    }
    #[tokio::test]
    async fn model_list_supports_data_and_models_shapes() {
        let (url, req) = server(http(
            "200 OK",
            r#"{"models":[{"name":"models/gemini-b"},{"name":"models/gemini-a"}]}"#,
        ));
        let names = list_models(&provider(ProviderKind::Gemini, url), KEY)
            .await
            .unwrap();
        assert_eq!(names, vec!["gemini-a", "gemini-b"]);
        assert!(req.join().unwrap().starts_with("GET /v1beta/models"));
    }
}
