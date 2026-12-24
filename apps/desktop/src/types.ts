export type Policy = 'fifo'|'round_robin'|'strict_priority'|'priority_aging';
export interface Settings {mode:'demo'|'ollama';endpoint:string;policy:Policy;worker_slots:number;memory_mb:number;token_budget:number;api_budget:number;step_tokens:number;output_tokens:number;context_chars:number;aging_quanta:number;demo_delay_ms:number;max_retries:number;tool_budget:number;confirm_desktop_actions?:boolean;memory_policy:{max_entries:number;max_chars:number;ttl_ms:number;share_outputs:boolean};providers:ModelProvider[]}
export type ProviderKind = 'open_ai_compatible'|'anthropic'|'gemini';
/** A cloud model service. Its API key lives only in the OS credential store. */
export interface ModelProvider {id:string;name:string;kind:ProviderKind;base_url:string}
export interface ExternalAgent {protocol:'http_json'|'a2a_json_rpc';endpoint:string;timeout_seconds:number;bearer_token_env:string|null;send_context:boolean}
export interface Agent {id:string;version:number;name:string;role:string;instructions:string;model:string;priority:number;memory_mb:number;token_budget:number;report_permission:'deny'|'ask'|'allow';read_permission:'deny'|'ask'|'allow';external:ExternalAgent|null;provider_id?:string|null;supervisor?:boolean;local_model_id?:string|null;tools?:string[];vision?:boolean;retry_limit?:number|null;discovery:AgentDiscovery|null;capabilities:string[]}
export interface DiscoveredSkill {id:string;name:string;description:string;tags:string[];input_modes:string[];output_modes:string[];authentication_required:boolean}
export interface AgentDiscovery {card_url:string;name:string;description:string;agent_version:string;protocol_version:string;endpoint:string;streaming:boolean;authentication_required:boolean;skills:DiscoveredSkill[]}
export interface Task {id:string;name:string;agent_id:string;assignment:'manual'|'capabilities';required_capabilities:string[];dependencies:string[];steps:number;publish_report:boolean;fail_once:boolean;release_after_ms:number;resource_plan:string[];document_id:string|null;instructions?:string;retry_limit?:number|null;text_only?:boolean;tool_group?:string|null}
export interface DocumentInput {id:string;name:string;bytes:number;sha256:string}
export interface DocumentAccess {request:{id:string;document:DocumentInput};approval:boolean|null;done:boolean;revoked:boolean}
export interface MemoryEntry {id:string;task_id:string;agent_id:string;kind:string;visibility:'private'|'shared';at_ms:number;text:string;truncated:boolean}
export interface Workflow {id:string;name:string;tasks:Task[]}
export interface TaskRun {definition:Task;agent:Agent;assignment_decision:{eligible_agent_ids:string[];reason:string}|null;status:string;completed_steps:number;attempts:number;model_attempts:number;retries:number;ready_since:number;last_served:number;tokens:number;reserved_tokens:number;uncertain_tokens:number;attempt_id:string|null;approval:boolean|null;output:string;wait_reason:string;wait:{kind:string;resource?:string;owner?:string}|null;document:DocumentAccess|null;remote:RemoteTask|null;tool_loop?:ToolLoop|null}
export interface ResourceEdge {waiter:string;resource:string;owner:string}
export interface Run {id:string;name:string;prompt:string;status:string;settings:Settings;started_at:number;finished_at:number|null;tasks:TaskRun[];events:{sequence:number;at_ms:number;kind:string;task_id:string|null;message:string}[];artifacts:{id:string;task_id:string;name:string;text:string}[];clock:number;event_sequence:number;api_calls:number;tool_calls:number;memory:MemoryEntry[];memory_version:number;resource_owners:Record<string,string>;resource_version:number;deadlock_recoveries:{at_ms:number;witness:{resource_version:number;edges:ResourceEdge[]};victim:string;released:string[]}[];supervision?:Supervision|null;tools?:ToolSpec[]}
export interface RuntimeHealth {command_capacity:number;control_capacity:number;commands_pending:number;controls_pending:number;command_bytes_in_flight:number;command_byte_capacity:number;result_capacity:number;results_pending:number;active_workers:number;driver_running:boolean;rejected_commands:number;worker_failures:number;transport_waits:number}
export interface WriterHealth {exports_in_flight:number;export_in_flight_limit:number;commit_capacity:number;export_capacity:number;commits_pending:number;exports_pending:number;busy:boolean;committed_checkpoints:number;failures:number;rejected_exports:number;last_commit_ms:number}
export interface Snapshot {writer:WriterHealth;runtime:RuntimeHealth;workspace:{schema_version:number;settings:Settings;agents:Agent[];workflows:Workflow[];runs:Run[];documents:DocumentInput[]};host:{cpu_percent:number;used_memory_mb:number;total_memory_mb:number;available_memory_mb:number;gpu:number|null};storage_path:string;fault:string|null}
export interface Evaluation {policy:Policy;trace:string[];completion_quanta:number[];first_service_quanta:number[];mean_completion_quanta:number;max_first_service_quanta:number;model:string}
export interface ExperimentConfig {seed:number;trials:number;tasks:number;worker_slots:number;memory_mb:number;arrival_spread_ms:number;max_step_ms:number;aging_quanta:number;workload:'balanced'|'mixed'|'memory_pressure'}
export interface ExperimentSummary {policy:Policy;completed:number;rejected:number;total:number;mean_turnaround_ms:number|null;p95_turnaround_ms:number|null;mean_response_ms:number|null;mean_ready_wait_ms:number;mean_resource_wait_ms:number;mean_dependency_wait_ms:number}
export interface ExperimentReport {format_version:number;engine:string;config:ExperimentConfig;notes:string;summaries:ExperimentSummary[];trials:{trial:number;policy:Policy;makespan_ms:number;trace:{at_ms:number;task_id:string;step:number;duration_ms:number}[];tasks:{task_id:string;status:string;release_at_ms:number;first_service_at_ms:number|null;finished_at_ms:number|null;service_ms:number;ready_wait_ms:number;resource_wait_ms:number;dependency_wait_ms:number;response_ms:number|null;turnaround_ms:number|null;reason:string}[]}[]}

export interface RemoteTask {submission_id:string;task_id:string|null;step:number;state:string;pending:boolean;updated_at:number;uncertain_tokens:number;cancellation:"none"|"requested"|"sent"|"confirmed"|"unconfirmed";detail:string}

export interface PlannedTask {id:string;name:string;agent_id:string;instructions:string;dependencies:string[];uses_pc?:boolean;/** "mcp:<server id>" */tool?:string|null;retry_limit?:number|null}
export interface Plan {supervisor_id:string;summary:string;missing_tools?:string[];tasks:PlannedTask[];rule_based:boolean}
export type SupervisorAction='continue'|'retry'|'reassign'|'add_task'|'finish'|'abort';
export interface SupervisorDecision {at_ms:number;reports:string[];action:SupervisorAction;task_id:string|null;agent_id:string|null;reason:string;rule_based:boolean}
export interface Supervision {supervisor:Agent;team:Agent[];summary:string;reviewed:string[];in_review:string[];attempt_id:string|null;decisions:SupervisorDecision[];reviews:number;rounds:Record<string,number>;outcome:'finished'|'aborted'|null;final_answer:string;tokens:number;uncertain_tokens:number;invalid_replies:number;last_error:string;question?:string|null;answer?:string|null;notice?:string|null;stuck?:number}
export type ToolRisk='observe'|'act'|'destructive';
/** A value a third-party tool needs; secret values are never sent back to the UI. */
export interface ToolField {name:string;description:string;required:boolean;secret:boolean;argument:boolean;value:string}
export interface ToolServer {id:string;name:string;description:string;registry_name:string;link:string;command:string;args:string[];fields:ToolField[];enabled:boolean;tools:{name:string;description:string;risk:ToolRisk;always_ask:boolean}[];/** Part of the app: my-files and web-search. */built_in?:boolean;saved:string[];agents:string[]}
export type WebProvider='wikipedia'|'tavily'|'brave';
export interface KnowledgeSource {id:number;path:string;folder:boolean;files:number;problems:[string,string][];missing:boolean}
export interface Knowledge {sources:KnowledgeSource[];files:number;progress:{done:number;total:number;file:string}|null;provider:WebProvider;keys:WebProvider[];files_agents:string[];web_agents:string[]}
export interface KnowledgeHit {file:string;path:string;part:number;parts:number;modified_ms:number;text:string}
export interface FoundTool {name:string;title:string;publisher:string;description:string;version:string;link:string;command:string;args:string[];fields:ToolField[];blocked:string;online:boolean;weekly_downloads:number|null}
export interface ToolSpec {name:string;group:string;description:string;input_schema:string;risk:ToolRisk}
export type ToolCallStatus='awaiting_approval'|'approved'|'rejected'|'succeeded'|'failed';
export interface ToolCall {id:string;tool:string;arguments:string;risk:ToolRisk;thought:string;status:ToolCallStatus;result:string;at_ms:number}
export interface ToolLoop {calls:ToolCall[];pending:ToolCall|null;invalid_replies:number}
