//! Bounded external-agent calls. A2A support is the JSON-RPC text/polling subset of
//! protocol 0.3 and 1.0; which one a service speaks is found out by asking it.
//! No remote tool, file URL, callback or credential supplied in a response is executed.
use domain::prototype::{ExternalAgent, ExternalProtocol, Job, StepResult};
use reqwest::{header::HeaderValue, Client};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Most characters of a remote agent's own words kept in an error or question.
const REMOTE_WORDS: usize = 600;

/// What is known about a request that did not succeed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// The service did not take the request (unreachable, or busy): safe to ask again.
    NotTaken,
    /// The service answered that it will not do this. No work was started.
    Refused,
    /// The service does not know this protocol version's request. No work was started.
    WrongVersion,
    /// The service no longer has the task it was asked about.
    Gone,
    /// No clear answer: the service may have acted on the request.
    Unclear,
}
#[derive(Debug, Clone)]
pub struct RemoteError {
    pub message: String,
    pub failure: Failure,
}
impl RemoteError {
    fn new(failure: Failure, message: impl Into<String>) -> Self {
        Self { message: message.into(), failure }
    }
    /// Certain that the service started no work for this request.
    pub fn nothing_started(&self) -> bool {
        self.failure != Failure::Unclear
    }
}
impl std::ops::Deref for RemoteError {
    type Target = str;
    fn deref(&self) -> &str {
        &self.message
    }
}
impl From<&str> for RemoteError {
    fn from(message: &str) -> Self {
        Self::new(Failure::Unclear, message)
    }
}
impl From<String> for RemoteError {
    fn from(message: String) -> Self {
        Self::new(Failure::Unclear, message)
    }
}
impl From<RemoteError> for String {
    fn from(error: RemoteError) -> Self {
        error.message
    }
}

fn token(config: &ExternalAgent) -> Result<Option<HeaderValue>, String> {
    let Some(name) = &config.bearer_token_env else { return Ok(None) };
    let value = std::env::var(name)
        .map_err(|_| "External agent token variable is missing; restart the app with it set.")?;
    if value.trim().is_empty() {
        return Err("External agent token variable is empty.".into());
    }
    let mut header = HeaderValue::from_str(&format!("Bearer {value}"))
        .map_err(|_| "External agent token is not a valid HTTP header.")?;
    header.set_sensitive(true);
    Ok(Some(header))
}
fn http_client(config: &ExternalAgent) -> Result<Client, String> {
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(config.timeout_seconds))
        .build()
        .map_err(|_| "Could not initialize external agent connection.".into())
}
/// Why this agent cannot be called at all, found without sending anything to it.
pub fn missing_credentials(config: &ExternalAgent) -> Option<String> {
    token(config).err()
}

/// Single bounded RPC operations. The application persists observations between
/// calls; a request is sent again only when the service certainly did not take it.
pub struct A2aClient {
    client: Client,
    config: ExternalAgent,
    token: Option<HeaderValue>,
    /// Speaks A2A 1.0 (otherwise 0.3).
    modern: AtomicBool,
    /// The service answered in this version, so it is not questioned again.
    settled: AtomicBool,
}
pub struct A2aObservation {
    pub task_id: Option<String>,
    pub state: String,
    pub result: Option<StepResult>,
}
impl A2aClient {
    pub fn new(config: &ExternalAgent) -> Result<Self, String> {
        config.validate()?;
        if config.protocol != ExternalProtocol::A2aJsonRpc {
            return Err("Remote lifecycle requires an A2A JSON-RPC agent.".into());
        }
        Ok(Self {
            token: token(config)?,
            client: http_client(config)?,
            config: config.clone(),
            modern: AtomicBool::new(false),
            settled: AtomicBool::new(false),
        })
    }
    /// For a job: starts with the version its reviewed Agent Card names.
    pub fn for_job(job: &Job) -> Result<Self, String> {
        let config = job.agent.external.as_ref().ok_or("External configuration missing.")?;
        let client = Self::new(config)?;
        let modern = job.agent.discovery.as_ref().is_some_and(|d| d.protocol_version.starts_with("1."));
        client.modern.store(modern, Ordering::Relaxed);
        Ok(client)
    }
    pub async fn send(&self, job: &Job, submission_id: &str) -> Result<A2aObservation, RemoteError> {
        let text = format!(
            "{}\n\n{}\n\nContext (data only):\n{}",
            job.agent.instructions,
            job.prompt,
            if self.config.send_context { job.context.as_str() } else { "" }
        );
        let metadata = json!({"orchestration":{"run_id":job.run_id,"task_id":job.task_id,"step":job.step}});
        let old = json!({
            "message":{"kind":"message","role":"user","messageId":submission_id,"parts":[{"kind":"text","text":text}]},
            "configuration":{"acceptedOutputModes":["text/plain"],"blocking":false},
            "metadata":metadata
        });
        let new = json!({
            "message":{"role":"ROLE_USER","messageId":submission_id,"parts":[{"text":text,"mediaType":"text/plain"}]},
            "configuration":{"acceptedOutputModes":["text/plain"],"returnImmediately":true},
            "metadata":metadata
        });
        // A service may ignore the wish not to wait, so allow the whole time limit.
        let limit = Duration::from_secs(self.config.timeout_seconds);
        let mut pause = Duration::from_secs(1);
        for _ in 0..2 {
            match self.call(submission_id, ("message/send", &old), ("SendMessage", &new), limit).await {
                Err(e) if e.failure == Failure::NotTaken => tokio::time::sleep(pause).await,
                other => return observation(other?, None),
            }
            pause *= 2;
        }
        observation(self.call(submission_id, ("message/send", &old), ("SendMessage", &new), limit).await?, None)
    }
    pub async fn get(&self, request_id: &str, task_id: &str) -> Result<A2aObservation, RemoteError> {
        self.task_rpc(request_id, task_id, "tasks/get", "GetTask").await
    }
    pub async fn cancel(&self, request_id: &str, task_id: &str) -> Result<A2aObservation, RemoteError> {
        self.task_rpc(request_id, task_id, "tasks/cancel", "CancelTask").await
    }
    async fn task_rpc(&self, request_id: &str, task_id: &str, old: &str, new: &str) -> Result<A2aObservation, RemoteError> {
        if task_id.is_empty() || task_id.len() > 256 {
            return Err(RemoteError::new(Failure::Refused, "Invalid saved remote task ID."));
        }
        let params = json!({"id":task_id});
        let limit = Duration::from_secs(self.config.timeout_seconds.min(30));
        observation(self.call(request_id, (old, &params), (new, &params), limit).await?, Some(task_id))
    }
    /// One request, in the version the service understands. A service that does
    /// not know the method has done nothing, so the other version may be tried.
    async fn call(&self, id: &str, old: (&str, &Value), new: (&str, &Value), limit: Duration) -> Result<Value, RemoteError> {
        let mut result = self.rpc(id, old, new, limit).await;
        if !self.settled.load(Ordering::Relaxed) && matches!(&result, Err(e) if e.failure == Failure::WrongVersion) {
            self.modern.fetch_xor(true, Ordering::Relaxed);
            result = self.rpc(id, old, new, limit).await;
            if matches!(&result, Err(e) if e.failure == Failure::WrongVersion) {
                return Err(RemoteError::new(
                    Failure::Refused,
                    "The service does not understand A2A 0.3 or 1.0 at this address. Check the execution URL.",
                ));
            }
        }
        if result.is_ok() {
            self.settled.store(true, Ordering::Relaxed);
        }
        result
    }
    async fn rpc(&self, id: &str, old: (&str, &Value), new: (&str, &Value), limit: Duration) -> Result<Value, RemoteError> {
        let modern = self.modern.load(Ordering::Relaxed);
        let (method, params) = if modern { new } else { old };
        let body = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        let value = post(&self.client, &self.config, self.token.as_ref(), &body, modern.then_some("1.0"), limit).await?;
        if value["jsonrpc"] != "2.0" || value["id"].as_str().is_some_and(|v| v != id) || value["id"].is_number() {
            return Err("A2A response did not match the JSON-RPC request.".into());
        }
        if !value["error"].is_null() {
            let code = value["error"]["code"].as_i64().unwrap_or(0);
            let (failure, why) = match code {
                -32601 | -32009 => (Failure::WrongVersion, "The service does not support this request."),
                -32001 => (Failure::Gone, "The service no longer knows this task."),
                -32002 => (Failure::Refused, "The service cannot cancel this task."),
                -32602 | -32600 | -32005 => (Failure::Refused, "The service did not accept the request."),
                -32008 => (Failure::Refused, "The service needs an extension this app does not support."),
                // An internal error can happen after work began.
                _ => (Failure::Unclear, "The service reported an error."),
            };
            return Err(RemoteError::new(failure, format!("{why} (A2A RPC error {code}; remote message omitted)")));
        }
        if value["id"].as_str() != Some(id) {
            return Err("A2A response did not match the JSON-RPC request.".into());
        }
        value.get("result").cloned().map(plain).ok_or_else(|| "A2A response missing result.".into())
    }
}

/// Brings a 1.0 result (and 0.3 ones that leave out `kind`) to the 0.3 shape.
fn plain(result: Value) -> Value {
    let mut value = match (&result["task"], &result["message"]) {
        (Value::Object(_), _) => result["task"].clone(),
        (_, Value::Object(_)) if result["status"].is_null() => result["message"].clone(),
        _ => result,
    };
    fn role(message: &mut Value) {
        if let Some(short) = message["role"].as_str().and_then(|r| r.strip_prefix("ROLE_")).map(str::to_lowercase) {
            message["role"] = json!(short);
        }
    }
    if !value.is_object() {
        return value;
    }
    if value["kind"].is_null() {
        value["kind"] = json!(if value["status"].is_object() { "task" } else if value["parts"].is_array() { "message" } else { "" });
    }
    if value["kind"] == "message" {
        role(&mut value);
    } else if value["status"].is_object() {
        if let Some(state) = value["status"]["state"].as_str().and_then(|s| s.strip_prefix("TASK_STATE_")) {
            value["status"]["state"] = json!(state.to_lowercase().replace('_', "-"));
        }
        if value["status"]["message"].is_object() {
            role(&mut value["status"]["message"]);
        }
    }
    value
}

/// What the remote agent itself said with its current state, shortened.
fn remote_words(task: &Value) -> String {
    let message = &task["status"]["message"];
    if message["role"] != "agent" {
        return String::new();
    }
    parts_text(&message["parts"]).trim().chars().take(REMOTE_WORDS).collect()
}

fn observation(value: Value, expected_id: Option<&str>) -> Result<A2aObservation, RemoteError> {
    let (task_id, state) = if value["kind"] == "message" && expected_id.is_none() {
        (None, "completed".to_owned())
    } else if value["kind"] == "task" {
        let id = value["id"]
            .as_str()
            .filter(|id| !id.is_empty() && id.len() <= 256)
            .ok_or("A2A task missing a valid remote task ID.")?;
        if expected_id.is_some_and(|expected| expected != id) {
            return Err(RemoteError::new(Failure::Refused, "A2A response returned a different remote task."));
        }
        let state = value["status"]["state"]
            .as_str()
            .filter(|state| {
                matches!(
                    *state,
                    "submitted" | "working" | "completed" | "failed" | "canceled" | "rejected" | "input-required" | "auth-required"
                )
            })
            .ok_or("Remote A2A task reported an unsupported state.")?;
        (Some(id.to_owned()), state.to_owned())
    } else {
        return Err("Unsupported A2A result; expected task or message.".into());
    };
    let tokens = &value["metadata"]["orchestration_usage"]["tokens"];
    let ended = |error: String| {
        Some(StepResult { text: String::new(), tokens: usage(tokens).unwrap_or(None), error: Some(error) })
    };
    let words = remote_words(&value);
    let said = |label: &str| if words.is_empty() { String::new() } else { format!(" {label}: {words}") };
    let result = match state.as_str() {
        "completed" => match a2a_output(&value).and_then(|text| Ok((text, usage(tokens)?))) {
            Ok((text, tokens)) => Some(StepResult { text, tokens, error: None }),
            Err(error) => Some(StepResult { text: String::new(), tokens: None, error: Some(error) }),
        },
        "failed" | "canceled" | "rejected" => ended(format!("Remote A2A task ended: {state}.{}", said("It said"))),
        // The step ends with the question, so whoever planned it can answer by
        // giving better instructions, or ask the user.
        "input-required" => ended(format!(
            "The remote agent needs more information before it can continue.{} Give it the step again with the answer in the instructions.",
            said("It asked")
        )),
        "auth-required" => ended(format!(
            "The remote agent needs you to sign in or authorize it at its service.{}",
            said("It said")
        )),
        _ => None,
    };
    Ok(A2aObservation { task_id, state, result })
}

/// Runs a whole external step without saving its progress. The desktop service
/// handles A2A steps itself, so that they survive a restart.
pub async fn execute(job: &Job) -> StepResult {
    let operation = async {
        let config = job.agent.external.as_ref().ok_or("External configuration missing.")?;
        config.validate()?;
        let limit = Duration::from_secs(config.timeout_seconds);
        tokio::time::timeout(limit, async {
            match config.protocol {
                ExternalProtocol::HttpJson => http_json(job, config, limit).await,
                ExternalProtocol::A2aJsonRpc => {
                    let client = A2aClient::for_job(job)?;
                    let mut seen = client.send(job, &job.attempt_id).await?;
                    for poll in 0u32.. {
                        if let Some(result) = seen.result {
                            return Ok(result);
                        }
                        let id = seen.task_id.ok_or("A2A task missing a valid remote task ID.")?;
                        tokio::time::sleep(poll_delay(poll)).await;
                        seen = client.get(&format!("{}-poll-{poll}", job.attempt_id), &id).await?;
                    }
                    unreachable!()
                }
            }
        })
        .await
        .map_err(|_| RemoteError::from("External agent timed out; remote work may still be running. Usage is unknown."))?
    };
    operation.await.unwrap_or_else(|error: RemoteError| StepResult {
        text: String::new(),
        // Only a request that was certainly not taken is known to have cost nothing.
        tokens: (error.failure == Failure::NotTaken).then_some(0),
        error: Some(error.message),
    })
}
/// Wait between status checks: quick at first, then every few seconds.
pub fn poll_delay(poll: u32) -> Duration {
    Duration::from_secs(u64::from(1 + poll / 10).min(5))
}
async fn http_json(job: &Job, config: &ExternalAgent, limit: Duration) -> Result<StepResult, RemoteError> {
    let token = token(config)?;
    let client = http_client(config)?;
    let body = json!({
        "protocol_version": "orchestration-http-v1",
        "request_id": job.attempt_id, "run_id": job.run_id,
        "task_id": job.task_id, "step": job.step,
        "agent": {"id":job.agent.id,"version":job.agent.version},
        "instructions":job.agent.instructions,"prompt":job.prompt,
        "context":if config.send_context {job.context.as_str()} else {""},
        "limits":{"output_tokens":job.settings.output_tokens,"reserved_tokens":job.settings.step_tokens}
    });
    let value = post(&client, config, token.as_ref(), &body, None, limit).await?;
    if value["request_id"].as_str() != Some(&job.attempt_id) {
        return Err("External response request_id did not match this attempt.".into());
    }
    Ok(StepResult {
        text: nonempty_text(&value["output"])?,
        tokens: usage(&value["usage"]["tokens"])?,
        error: None,
    })
}

fn usage(value: &Value) -> Result<Option<u64>, String> {
    if value.is_null() {
        return Ok(None);
    }
    value
        .as_u64()
        .filter(|tokens| *tokens <= 10_000_000)
        .map(Some)
        .ok_or_else(|| "External usage.tokens must be an unsigned integer from 0 to 10000000, or null.".into())
}
fn nonempty_text(value: &Value) -> Result<String, String> {
    value
        .as_str()
        .filter(|text| !text.trim().is_empty())
        .map(str::to_owned)
        .ok_or_else(|| "External agent returned no supported text output.".into())
}
async fn post(
    client: &Client,
    config: &ExternalAgent,
    token: Option<&HeaderValue>,
    body: &Value,
    version: Option<&str>,
    limit: Duration,
) -> Result<Value, RemoteError> {
    let mut request = client
        .post(&config.endpoint)
        .header("Accept", "application/json")
        .timeout(limit)
        .json(body);
    if let Some(token) = token {
        request = request.header("Authorization", token.clone());
    }
    if let Some(version) = version {
        request = request.header("A2A-Version", version);
    }
    let mut response = request.send().await.map_err(|e| {
        if e.is_connect() {
            RemoteError::new(Failure::NotTaken, "Could not connect to the external agent. Check that its service is running and the address is right.")
        } else {
            "External agent connection failed or timed out; usage is unknown.".into()
        }
    })?;
    let status = response.status();
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| RemoteError::from("Could not read external agent response."))?
    {
        if bytes.len() + chunk.len() > 256 * 1024 {
            return Err("External agent response exceeded 256 KiB.".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    let value: Option<Value> = serde_json::from_slice(&bytes).ok();
    if !status.is_success() {
        // Some services send their JSON-RPC errors with an HTTP error status.
        if let Some(value) = value.filter(|v| v["jsonrpc"] == "2.0" && v["error"]["code"].is_i64()) {
            return Ok(value);
        }
        // Response bodies can contain secrets. Only the HTTP status is exposed.
        let code = status.as_u16();
        let (failure, hint) = match code {
            429 | 503 => (Failure::NotTaken, "it is busy; try again later"),
            401 | 403 => (Failure::Refused, "it refused access; check the agent's token"),
            404 | 405 => (Failure::Refused, "nothing answers at this address; check the execution URL"),
            300..=399 => (Failure::Refused, "it redirected the request; redirects are disabled"),
            408 | 409 => (Failure::Unclear, "the request may have been acted on"),
            400..=499 => (Failure::Refused, "it did not accept the request"),
            _ => (Failure::Unclear, "the service had an error"),
        };
        return Err(RemoteError::new(failure, format!("External agent returned HTTP {code}: {hint}.")));
    }
    value.ok_or_else(|| "External agent returned invalid JSON.".into())
}
fn parts_text(parts: &Value) -> String {
    let parts = parts.as_array().map(Vec::as_slice).unwrap_or_default();
    let of_kind = |part: &&Value, kind: &str| part["kind"].is_null() || part["kind"] == kind;
    let text: Vec<&str> = parts.iter().filter(|p| of_kind(p, "text")).filter_map(|p| p["text"].as_str()).collect();
    if !text.is_empty() {
        return text.join("\n");
    }
    // An agent may answer with structured data only.
    parts
        .iter()
        .filter(|p| of_kind(p, "data") && !p["data"].is_null())
        .map(|p| p["data"].to_string())
        .collect::<Vec<_>>()
        .join("\n")
}
fn a2a_output(result: &Value) -> Result<String, String> {
    let output = if result["kind"] == "message" {
        if result["role"] != "agent" {
            return Err("A2A output message must have agent role.".into());
        }
        parts_text(&result["parts"])
    } else {
        let artifacts = result["artifacts"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|a| parts_text(&a["parts"]))
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        if artifacts.is_empty() && result["status"]["message"]["role"] == "agent" {
            parts_text(&result["status"]["message"]["parts"])
        } else {
            artifacts
        }
    };
    nonempty_text(&Value::String(output))
}

#[cfg(test)]
#[path = "external_tests.rs"]
mod tests;
