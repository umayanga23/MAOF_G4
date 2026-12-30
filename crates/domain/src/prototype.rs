use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Policy {
    Fifo,
    RoundRobin,
    StrictPriority,
    PriorityAging,
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Demo,
    Ollama,
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    Deny,
    Ask,
    Allow,
}
impl Default for Permission {
    fn default() -> Self {
        Self::Deny
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryPolicy {
    pub max_entries: usize,
    pub max_chars: usize,
    pub ttl_ms: u64,
    pub share_outputs: bool,
}
impl Default for MemoryPolicy {
    fn default() -> Self {
        Self {
            max_entries: 32,
            max_chars: 8000,
            ttl_ms: 0,
            share_outputs: true,
        }
    }
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Visibility {
    Private,
    Shared,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryEntry {
    pub id: String,
    pub task_id: String,
    pub agent_id: String,
    pub kind: String,
    pub visibility: Visibility,
    pub at_ms: u64,
    pub text: String,
    pub truncated: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Document {
    pub id: String,
    pub name: String,
    pub bytes: u64,
    pub sha256: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DocumentRequest {
    pub id: String,
    pub document: Document,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocumentAccess {
    pub request: DocumentRequest,
    pub approval: Option<bool>,
    pub done: bool,
    pub revoked: bool,
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Running,
    Paused,
    Stopping,
    Interrupted,
    Completed,
    Failed,
    Cancelled,
}
impl RunStatus {
    pub fn terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Ready,
    Running,
    Waiting,
    Approval,
    Completed,
    Failed,
    Cancelled,
}
impl TaskStatus {
    pub fn terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    pub mode: Mode,
    pub endpoint: String,
    pub policy: Policy,
    pub worker_slots: usize,
    pub memory_mb: u64,
    pub token_budget: u64,
    pub api_budget: u64,
    pub step_tokens: u64,
    pub output_tokens: u32,
    pub context_chars: usize,
    pub aging_quanta: u64,
    pub demo_delay_ms: u64,
    pub max_retries: u32,
    #[serde(default)]
    pub memory_policy: MemoryPolicy,
    #[serde(default = "default_tool_budget")]
    pub tool_budget: u64,
    /// Cloud model services agents may use. API keys are never stored here (OS credential store).
    #[serde(default)]
    pub providers: Vec<ModelProvider>,
    /// Ask the user before every desktop action, not only destructive ones.
    #[serde(default)]
    pub confirm_desktop_actions: bool,
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    /// OpenAI, Groq, OpenRouter, Together, LM Studio and other /chat/completions services.
    OpenAiCompatible,
    Anthropic,
    Gemini,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelProvider {
    pub id: String,
    pub name: String,
    pub kind: ProviderKind,
    pub base_url: String,
}
fn default_tool_budget() -> u64 {
    48
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            mode: Mode::Demo,
            endpoint: "http://127.0.0.1:11434".into(),
            policy: Policy::PriorityAging,
            worker_slots: 2,
            memory_mb: 1024,
            token_budget: 24000,
            api_budget: 60,
            step_tokens: 2048,
            output_tokens: 256,
            context_chars: 3000,
            aging_quanta: 3,
            demo_delay_ms: 900,
            max_retries: 1,
            memory_policy: MemoryPolicy::default(),
            tool_budget: default_tool_budget(),
            providers: vec![],
            confirm_desktop_actions: false,
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Agent {
    pub id: String,
    pub version: u32,
    pub name: String,
    pub role: String,
    pub instructions: String,
    pub model: String,
    pub priority: u8,
    pub memory_mb: u64,
    pub token_budget: u64,
    pub report_permission: Permission,
    #[serde(default)]
    pub read_permission: Permission,
    /// None preserves existing Ollama agent definitions and checkpoints.
    #[serde(default)]
    pub external: Option<ExternalAgent>,
    /// A cloud provider from `Settings.providers`; None uses local Ollama at `Settings.endpoint`.
    #[serde(default)]
    pub provider_id: Option<String>,
    /// Reviewed service claims only; never instructions, credentials or authority.
    #[serde(default)]
    pub discovery: Option<AgentDiscovery>,
    /// User-reviewed routing labels; not tool permissions or verified abilities.
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// Planner (supervisor) agent: plans and delegates rather than doing worker steps.
    /// Allowed for local and cloud model agents, not for external services.
    #[serde(default)]
    pub supervisor: bool,
    /// A model imported into the built-in engine's library. When set, the agent runs
    /// in-process on that model file instead of Ollama.
    #[serde(default)]
    pub local_model_id: Option<String>,
    /// Tool groups (or single tool names) this agent may call, e.g. ["desktop"]
    /// for every desktop tool, or ["apps", "windows", "ui", "keyboard"].
    #[serde(default)]
    pub tools: Vec<String>,
    /// The agent's model accepts images (vision), so it may look at screenshots.
    #[serde(default)]
    pub vision: bool,
    /// How often a task given to this agent may be redone (engine retries after
    /// an error, and supervisor retry/reassign). None = the run's default.
    #[serde(default)]
    pub retry_limit: Option<u32>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveryRequest {
    pub card_url: String,
    #[serde(default)]
    pub bearer_token_env: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentDiscovery {
    pub card_url: String,
    pub name: String,
    pub description: String,
    pub agent_version: String,
    pub protocol_version: String,
    pub endpoint: String,
    pub streaming: bool,
    pub authentication_required: bool,
    pub skills: Vec<DiscoveredSkill>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredSkill {
    pub id: String,
    pub name: String,
    pub description: String,
    pub tags: Vec<String>,
    pub input_modes: Vec<String>,
    pub output_modes: Vec<String>,
    pub authentication_required: bool,
}
impl AgentDiscovery {
    pub fn validate(&self) -> Result<(), String> {
        for endpoint in [&self.card_url, &self.endpoint] {
            ExternalAgent {
                protocol: ExternalProtocol::A2aJsonRpc,
                endpoint: endpoint.clone(),
                timeout_seconds: 15,
                bearer_token_env: None,
                send_context: false,
            }
            .validate()?;
        }
        let valid = |s: &str, max| {
            !s.trim().is_empty()
                && s.len() <= max
                && !s.chars().any(|c| c.is_control() && c != '\n' && c != '\t')
        };
        if !matches!(self.protocol_version.as_str(), "0.3.0" | "1.0")
            || !valid(&self.name, 80)
            || !valid(&self.description, 2000)
            || !valid(&self.agent_version, 80)
            || self.skills.is_empty()
            || self.skills.len() > 32
        {
            return Err("Agent Card metadata exceeds supported limits or protocol version.".into());
        }
        let mut ids = std::collections::HashSet::new();
        for skill in &self.skills {
            if !valid(&skill.id, 80)
                || !valid(&skill.name, 120)
                || !valid(&skill.description, 1000)
                || !ids.insert(&skill.id)
                || skill.tags.len() > 16
                || skill.tags.iter().any(|t| !valid(t, 64))
                || [&skill.input_modes, &skill.output_modes]
                    .iter()
                    .any(|m| m.is_empty() || m.len() > 16 || m.iter().any(|s| !valid(s, 100)))
            {
                return Err("Invalid or oversized Agent Card skills.".into());
            }
        }
        if !self.skills.iter().any(|s| {
            s.input_modes.iter().any(|m| m == "text/plain")
                && s.output_modes.iter().any(|m| m == "text/plain")
        }) {
            return Err("Agent Card has no supported text/plain skill.".into());
        }
        Ok(())
    }
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExternalProtocol {
    HttpJson,
    A2aJsonRpc,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalAgent {
    pub protocol: ExternalProtocol,
    /// Full execution URL, not a chat link, model API or agent-card URL.
    pub endpoint: String,
    pub timeout_seconds: u64,
    /// Credential reference only; never serialize the credential itself.
    #[serde(default)]
    pub bearer_token_env: Option<String>,
    /// Explicit consent to send the bounded task context to this service.
    #[serde(default)]
    pub send_context: bool,
}
impl ExternalAgent {
    pub fn validate(&self) -> Result<(), String> {
        let url = url::Url::parse(&self.endpoint)
            .map_err(|_| "External agent needs a valid execution URL.")?;
        let loopback = match url.host() {
            Some(url::Host::Domain(name)) => name == "localhost",
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            None => false,
        };
        if self.endpoint.len() > 2048
            || url.host().is_none()
            || !(url.scheme() == "https" || url.scheme() == "http" && loopback)
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || !(1..=3600).contains(&self.timeout_seconds)
        {
            return Err("Use HTTPS (or HTTP on loopback), no URL credentials/query/fragment, and a timeout of 1–3600 seconds.".into());
        }
        if let Some(name) = &self.bearer_token_env {
            if !name.starts_with("ORCHESTRATION_AGENT_")
                || name.len() <= "ORCHESTRATION_AGENT_".len()
                || name.len() > 100
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
            {
                return Err("Token variable must use ORCHESTRATION_AGENT_ followed by uppercase letters, digits or underscores.".into());
            }
        }
        Ok(())
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskDefinition {
    pub id: String,
    pub name: String,
    pub agent_id: String,
    #[serde(default)]
    pub assignment: TaskAssignment,
    #[serde(default)]
    pub required_capabilities: Vec<String>,
    pub dependencies: Vec<String>,
    pub steps: u32,
    pub publish_report: bool,
    pub fail_once: bool,
    /// Earliest eligibility relative to run start. Zero preserves older templates.
    #[serde(default)]
    pub release_after_ms: u64,
    /// Demo-only exclusive logical resources, acquired one per step and retained
    /// until model work ends. These are not OS locks or tool permissions.
    #[serde(default)]
    pub resource_plan: Vec<String>,
    #[serde(default)]
    pub document_id: Option<String>,
    /// What this task must do, written by the planner (supervisor) agent or the user.
    /// Empty for older templates, which use only the task name.
    #[serde(default)]
    pub instructions: String,
    /// Retry limit for this task; overrides the agent's and the run's default.
    #[serde(default)]
    pub retry_limit: Option<u32>,
    /// The planner said this task only produces text: its agent gets no PC
    /// tools for it, even if it has them. Older tasks keep their tools.
    #[serde(default)]
    pub text_only: bool,
    /// The one tool group this step works with: "desktop" or a third-party
    /// server ("mcp:<id>"). None lets the agent use every tool it has.
    #[serde(default)]
    pub tool_group: Option<String>,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskAssignment {
    #[default]
    Manual,
    Capabilities,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssignmentDecision {
    pub eligible_agent_ids: Vec<String>,
    pub reason: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Workflow {
    pub id: String,
    pub name: String,
    pub tasks: Vec<TaskDefinition>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    pub sequence: u64,
    pub at_ms: u64,
    pub kind: String,
    pub task_id: Option<String>,
    pub message: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskRun {
    pub definition: TaskDefinition,
    pub agent: Agent,
    #[serde(default)]
    pub assignment_decision: Option<AssignmentDecision>,
    pub status: TaskStatus,
    pub completed_steps: u32,
    pub attempts: u32,
    #[serde(default)]
    pub model_attempts: u32,
    pub retries: u32,
    pub ready_since: u64,
    pub last_served: u64,
    pub tokens: u64,
    pub reserved_tokens: u64,
    pub uncertain_tokens: u64,
    pub attempt_id: Option<String>,
    pub approval: Option<bool>,
    pub output: String,
    pub wait_reason: String,
    #[serde(default)]
    pub wait: Option<WaitKind>,
    #[serde(default)]
    pub document: Option<DocumentAccess>,
    #[serde(default)]
    pub remote: Option<RemoteTask>,
    /// Tool calls made by this task's agent (model → tool → model loop).
    #[serde(default)]
    pub tool_loop: Option<ToolLoop>,
    /// Usage (known and uncertain) spent by agents this task had before it was
    /// reassigned: it counts against the run, not against the current agent.
    #[serde(default)]
    pub earlier_agents_tokens: u64,
}
/// The latest A2A step, pinned to the task's saved agent endpoint/version.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteTask {
    pub submission_id: String,
    pub task_id: Option<String>,
    pub step: u32,
    pub state: String,
    pub pending: bool,
    pub updated_at: u64,
    /// Portion of task.uncertain_tokens belonging to this unresolved step.
    pub uncertain_tokens: u64,
    pub cancellation: RemoteCancellation,
    pub detail: String,
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RemoteCancellation {
    None,
    Requested,
    Sent,
    Confirmed,
    Unconfirmed,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WaitKind {
    Arrival,
    Dependency,
    Worker,
    Agent,
    Memory,
    HostMemory,
    Tokens,
    Resource { resource: String, owner: String },
    Approval,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ResourceEdge {
    pub waiter: String,
    pub resource: String,
    pub owner: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeadlockWitness {
    pub resource_version: u64,
    pub edges: Vec<ResourceEdge>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeadlockRecovery {
    pub at_ms: u64,
    pub witness: DeadlockWitness,
    pub victim: String,
    pub released: Vec<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Artifact {
    pub id: String,
    pub task_id: String,
    pub name: String,
    pub text: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Run {
    pub id: String,
    pub name: String,
    pub prompt: String,
    pub status: RunStatus,
    pub settings: Settings,
    pub started_at: u64,
    pub finished_at: Option<u64>,
    pub tasks: Vec<TaskRun>,
    pub events: Vec<Event>,
    pub artifacts: Vec<Artifact>,
    pub clock: u64,
    pub event_sequence: u64,
    pub api_calls: u64,
    #[serde(default)]
    pub resource_owners: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    pub resource_version: u64,
    #[serde(default)]
    pub deadlock_recoveries: Vec<DeadlockRecovery>,
    #[serde(default)]
    pub memory: Vec<MemoryEntry>,
    #[serde(default)]
    pub memory_version: u32,
    #[serde(default)]
    pub tool_calls: u64,
    /// Present when a planner (supervisor) agent planned this run and reviews
    /// every task result before more work starts.
    #[serde(default)]
    pub supervision: Option<Supervision>,
    /// Tools available to this run's agents, pinned when the run starts.
    #[serde(default)]
    pub tools: Vec<ToolSpec>,
}

/// A task proposed by the planner (supervisor) agent.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct PlannedTask {
    pub id: String,
    pub name: String,
    pub agent_id: String,
    #[serde(default)]
    pub instructions: String,
    #[serde(default)]
    pub dependencies: Vec<String>,
    /// The planner says this task must act with tools: on the PC, or with `tool`.
    #[serde(default)]
    pub uses_pc: bool,
    /// The third-party tool server this task works with ("mcp:<id>").
    #[serde(default)]
    pub tool: Option<String>,
    #[serde(default)]
    pub retry_limit: Option<u32>,
}
/// A workflow suggested for one prompt; reviewed by the user before it runs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Plan {
    pub supervisor_id: String,
    pub summary: String,
    pub tasks: Vec<PlannedTask>,
    /// Search terms for tools the goal needs that no team member has.
    #[serde(default)]
    pub missing_tools: Vec<String>,
    /// True when made by fixed rules (Demo mode) instead of the supervisor's model.
    #[serde(default)]
    pub rule_based: bool,
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SupervisorAction {
    /// Pause and ask the user a question; the answer goes back to the supervisor.
    AskUser,
    Continue,
    Retry,
    Reassign,
    AddTask,
    Finish,
    Abort,
}
/// One decision by the supervisor after receiving task status reports.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SupervisorDecision {
    pub at_ms: u64,
    /// The reports it answered, e.g. "research: completed", "write: failed — timeout".
    pub reports: Vec<String>,
    pub action: SupervisorAction,
    #[serde(default)]
    pub task_id: Option<String>,
    #[serde(default)]
    pub agent_id: Option<String>,
    pub reason: String,
    #[serde(default)]
    pub rule_based: bool,
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SupervisionOutcome {
    Finished,
    Aborted,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Supervision {
    /// Pinned at launch, like task agents.
    pub supervisor: Agent,
    /// Agents the supervisor may assign, pinned at launch.
    pub team: Vec<Agent>,
    pub summary: String,
    /// Task results already reported, as "task_id#round".
    pub reviewed: Vec<String>,
    /// Reports carried by the review call in flight.
    pub in_review: Vec<String>,
    pub attempt_id: Option<String>,
    pub decisions: Vec<SupervisorDecision>,
    pub reviews: u32,
    /// Times the supervisor restarted each task (retry or reassign).
    pub rounds: std::collections::BTreeMap<String, u32>,
    pub outcome: Option<SupervisionOutcome>,
    pub final_answer: String,
    pub tokens: u64,
    pub uncertain_tokens: u64,
    pub invalid_replies: u32,
    pub last_error: String,
    /// A question the supervisor asked the user; the run waits for the answer.
    #[serde(default)]
    pub question: Option<String>,
    /// The user's answer, not yet reviewed by the supervisor.
    #[serde(default)]
    pub answer: Option<String>,
    /// Why the supervisor's last decision could not be carried out; it must
    /// decide again with this in mind.
    #[serde(default)]
    pub notice: Option<String>,
    /// Decisions in a row that were refused or made no progress.
    #[serde(default)]
    pub stuck: u32,
    /// Each task's output before its latest restart, to spot repeated results.
    #[serde(default)]
    pub previous_outputs: std::collections::BTreeMap<String, String>,
    /// What the supervisor is told about each agent's model (by agent ID),
    /// measured from the model itself so it can judge which agent is stronger.
    #[serde(default)]
    pub model_notes: std::collections::BTreeMap<String, String>,
    /// Measured size of each agent's model in millions of parameters (by agent
    /// ID), where known.
    #[serde(default)]
    pub model_sizes: std::collections::BTreeMap<String, u32>,
}
impl Run {
    pub fn tokens(&self) -> u64 {
        self.tasks.iter().map(|t| t.tokens).sum()
    }
    pub fn reserved(&self) -> u64 {
        self.tasks.iter().map(|t| t.reserved_tokens).sum()
    }
    pub fn uncertain(&self) -> u64 {
        self.tasks.iter().map(|t| t.uncertain_tokens).sum()
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Workspace {
    pub schema_version: u32,
    pub settings: Settings,
    pub agents: Vec<Agent>,
    pub workflows: Vec<Workflow>,
    pub runs: Vec<Run>,
    #[serde(default)]
    pub documents: Vec<Document>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobKind {
    Model,
    ReadDocument(DocumentRequest),
    /// Execute one approved tool call (no model is called).
    Tool(ToolCall),
}
#[derive(Debug, Clone)]
pub struct Job {
    pub kind: JobKind,
    pub run_id: String,
    pub task_id: String,
    pub attempt_id: String,
    pub agent: Agent,
    pub prompt: String,
    pub context: String,
    pub step: u32,
    pub settings: Settings,
    pub fail_demo: bool,
    /// JSON Schema the reply must follow (structured replies such as plans and
    /// supervisor decisions). Each model adapter enforces it as far as its API allows.
    pub response_schema: Option<String>,
    /// Image files (PNG) shown to a vision model with this turn.
    pub images: Vec<String>,
}
#[derive(Debug, Clone)]
pub struct StepResult {
    pub text: String,
    pub tokens: Option<u64>,
    pub error: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostMetrics {
    pub cpu_percent: f32,
    pub used_memory_mb: u64,
    pub total_memory_mb: u64,
    pub available_memory_mb: u64,
    pub gpu: Option<f32>,
}

// ---------------------------------------------------------------- tools

/// How much harm a tool call can do; decides whether a person must approve it.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum ToolRisk {
    /// Reads state only (list, read, capture).
    Observe,
    /// Changes state in a recoverable way (launch, focus, type, click).
    Act,
    /// May lose data or close/kill something (terminate, close window, delete keys).
    Destructive,
}
/// A tool an agent may call. `input_schema` is a JSON Schema (as text).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolSpec {
    pub name: String,
    /// Capability group, e.g. "apps", "windows", "ui", "keyboard", "mouse", "screen".
    #[serde(default)]
    pub group: String,
    pub description: String,
    pub input_schema: String,
    pub risk: ToolRisk,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ToolCallStatus {
    /// Waiting for the user to allow or reject it.
    AwaitingApproval,
    /// Allowed (by policy or by the user) and queued to run.
    Approved,
    Rejected,
    Succeeded,
    Failed,
}
/// One tool call an agent asked for, with its result.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolCall {
    pub id: String,
    pub tool: String,
    /// JSON object, as text.
    pub arguments: String,
    pub risk: ToolRisk,
    /// The agent's stated reason for this action.
    pub thought: String,
    pub status: ToolCallStatus,
    /// Tool reply (JSON text, truncated) or the reason it did not run.
    pub result: String,
    pub at_ms: u64,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolLoop {
    pub calls: Vec<ToolCall>,
    pub pending: Option<ToolCall>,
    /// Model replies in a row that were not a usable action.
    #[serde(default)]
    pub invalid_replies: u32,
    /// Calls made before the current attempt: kept as history, but limits on
    /// failures, repeats and the number of calls start fresh with each attempt.
    #[serde(default)]
    pub earlier_calls: usize,
}
