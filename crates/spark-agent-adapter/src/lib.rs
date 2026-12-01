// Only where the platform offers no safe call, each allowed where it is used.
#![deny(unsafe_code)]

//! Spark's agent backends. Runs agent turns and codergen stages either in-process
//! (a [`session::Session`] over a provider profile and the unified LLM client) or
//! through an external harness: Codex app-server, Claude Code, or an ACP agent.
//! It also owns the tools, prompt context and process environment those agents get.

pub mod acp;
mod acp_antigravity;
pub mod agent;
pub mod apply_patch;
pub mod attachments;
pub mod claude_code;
pub mod codergen;
pub mod codex_app_server;
pub mod config;
pub mod context;
pub mod environment;
pub mod events;
mod file_changes;
pub mod history;
mod initial_context;
mod interaction;
pub mod llm_backend;
pub mod local_environment;
pub mod process_env;
pub mod profiles;
pub mod project_docs;
pub mod session;
pub mod status_envelope;
mod stdio_transport;
pub mod subagents;
pub mod tools;
pub mod truncation;

/// One plan limit window of an agent account, as the account's own CLI reports it.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct UsageWindow {
    pub label: String,
    /// 0 to 100.
    pub used_percent: f64,
    /// RFC 3339; absent when the window has not started.
    pub resets_at: Option<String>,
}

pub use agent::{
    AgentError, AgentRawLogLine, AgentRequestUserInputAnswerRequest, AgentThreadResumeFailure,
    AgentTurnBackend, AgentTurnEventSink, AgentTurnOutput, AgentTurnRequest,
    AGENT_INSTRUCTIONS_METADATA_KEY, CONVERSATION_HANDLE_METADATA_KEY, MISSION_ID_METADATA_KEY,
    PROJECT_PATH_METADATA_KEY, PROJECT_WORK_DIR_METADATA_KEY, RUN_ID_METADATA_KEY,
};
pub use attachments::{AgentAttachment, AGENT_ATTACHMENTS_METADATA_KEY};
pub use claude_code::{
    claude_code_models_from_list_result, list_available_claude_code_models,
    usage_from_claude_code_usage_payload, ClaudeCodeBackend, ClaudeCodeError,
    ClaudeCodeModelMetadata, CLAUDE_CODE_BACKEND, MODEL_USAGE_SNAPSHOT_METADATA_KEY,
};
pub use codergen::{
    ActiveCodergenSession, ActiveCodergenSessionGuard, CodergenBackend, CodergenBackendOutput,
    CodergenBackendRequest, CodergenBackendResponse, CodergenChildInterventionRequest,
    CodergenChildInterventionResult, CodergenError, CodergenEvent, CodergenEventSink,
    CodergenExecution, CodergenExecutionMode, CodergenHandler, CodergenRequest,
    CodergenRuntimeMode, CodergenSession, CodergenSessionInterventionBroker, OwnerClarification,
    SessionHandle, NATIVE_SESSION_HISTORY_METADATA_KEY, SESSION_HISTORY_PATH_METADATA_KEY,
    SESSION_NAME_METADATA_KEY,
};
pub use codex_app_server::{
    build_codex_runtime_environment, codex_models_from_list_result, list_available_codex_models,
    parse_jsonrpc_line, process_codex_app_server_message, CodexAppServerBackend,
    CodexAppServerClient, CodexAppServerError, CodexAppServerTurnState, CodexModelMetadata,
};
pub use config::SessionConfig;
pub use context::{
    build_environment_context_block, build_provider_base_instructions, build_system_prompt,
    build_system_prompt_from_snapshot, build_system_prompt_with_user_overrides,
    build_tool_descriptions, context_usage_warning_payload, estimate_context_usage,
    snapshot_environment_context, ContextUsageEstimate, EnvironmentContext,
    CONTEXT_WARNING_THRESHOLD_RATIO,
};
pub use environment::{
    CommandOptions, DirEntry, EnvironmentError, EnvironmentInheritancePolicy, EnvironmentResult,
    ExecResult, ExecutionEnvironment, ExecutionEnvironmentBackend, GrepOptions,
};
pub use events::{EventKind, SessionEvent};
pub use history::{
    history_to_messages, AssistantTurn, HistoryTurn, SteeringTurn, SystemTurn, ToolResultsTurn,
    TurnContent, UserTurn,
};
pub use llm_backend::{
    provider_identity, run_utility_call, utility_cli_command, utility_llm_request,
    RustLlmAgentTurnBackend, RustLlmCodergenBackend, UtilityCall,
};
pub use local_environment::LocalExecutionEnvironment;
pub use process_env::{
    configure_agent_api, configure_codex_spark_home, AgentApi, MANAGED_AGENT_API_KEYS,
};
pub use profiles::{
    create_anthropic_profile, create_gemini_profile, create_openai_compatible_profile,
    create_openai_profile, create_provider_profile, normalize_provider_selector,
    NormalizedProviderSelector, ProviderFamily, ProviderProfile,
};
pub use project_docs::{
    discover_project_documents, discover_project_documents_with_budget, load_project_documents,
    render_project_documents, ProjectDocument, ProjectDocuments, PROJECT_INSTRUCTION_BYTE_BUDGET,
    PROJECT_INSTRUCTION_TRUNCATION_MARKER,
};
pub use session::{
    detect_loop, tool_call_signature, LlmClientHandle, Session, SessionAbortHandle, SessionState,
    ToolCallSignature, LOOP_DETECTION_WARNING,
};
pub use status_envelope::{
    build_contract_repair_prompt, build_decision_envelope_context_updates_contract_text,
    build_decision_envelope_prompt_appendix, coerce_structured_text_outcome,
    contract_failure_outcome, decision_envelope_allowed_keys, decision_envelope_json_schema,
    declared_decisions, extract_decision_envelope, validate_write_contract_violation,
    DeclaredDecision, ModeledOutcomeParseResult, PlainTextParseResult, StructuredContractViolation,
    StructuredTextOutcome,
};
pub use subagents::{
    create_child_session, ChildSessionOptions, SubAgentError, SubAgentHandle, SubAgentLimitError,
    SubAgentLookupError, SubAgentResult, SubAgentRuntimeResult, SubAgentStateError, SubAgentStatus,
    SubAgentWorkingDirectoryError,
};
pub use tools::{
    RegisteredTool, ToolDefinition, ToolDispatchContext, ToolDispatchEvent, ToolExecution,
    ToolExecutionOutput, ToolHostControls, ToolRegistry, ToolTruncation,
};
pub use truncation::{truncate_lines, truncate_output, truncate_tool_output};
