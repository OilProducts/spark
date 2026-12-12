// Only where the platform offers no safe call, each allowed where it is used.
#![deny(unsafe_code)]

//! Spark's agent backends. Runs agent turns and codergen stages through
//! external harnesses: Codex app-server, Claude Code, or a registered ACP
//! agent. Also owns the prompt context, attachments, status-envelope parsing,
//! and process environment those agents get.

pub mod acp;
mod acp_antigravity;
pub mod agent;
pub mod attachments;
pub mod claude_code;
pub mod codergen;
pub mod codex_app_server;
pub mod config;
pub mod events;
mod file_changes;
mod initial_context;
pub mod llm_backend;
pub mod process_env;
pub mod status_envelope;
mod stdio_transport;

/// One plan limit window of an agent account, as the account's own CLI reports it.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct UsageWindow {
    pub label: String,
    /// 0 to 100.
    pub used_percent: f64,
    /// RFC 3339; absent when the window has not started.
    pub resets_at: Option<String>,
}

/// Token usage reported by an agent harness for a codergen turn.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Usage {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub total_tokens: u64,
    #[serde(default)]
    pub reasoning_tokens: Option<u64>,
    #[serde(default)]
    pub cache_read_tokens: Option<u64>,
    #[serde(default)]
    pub cache_write_tokens: Option<u64>,
    #[serde(default)]
    pub raw: Option<serde_json::Value>,
}

impl Usage {
    pub fn normalized(mut self) -> Self {
        if self.total_tokens == 0 {
            self.total_tokens = self.input_tokens + self.output_tokens;
        }
        self
    }
}

impl std::ops::Add for Usage {
    type Output = Usage;

    fn add(self, rhs: Self) -> Self::Output {
        Usage {
            input_tokens: self.input_tokens + rhs.input_tokens,
            output_tokens: self.output_tokens + rhs.output_tokens,
            total_tokens: self.total_tokens + rhs.total_tokens,
            reasoning_tokens: sum_optional_tokens(self.reasoning_tokens, rhs.reasoning_tokens),
            cache_read_tokens: sum_optional_tokens(self.cache_read_tokens, rhs.cache_read_tokens),
            cache_write_tokens: sum_optional_tokens(
                self.cache_write_tokens,
                rhs.cache_write_tokens,
            ),
            raw: self.raw.or(rhs.raw),
        }
        .normalized()
    }
}

fn sum_optional_tokens(left: Option<u64>, right: Option<u64>) -> Option<u64> {
    match (left, right) {
        (None, None) => None,
        (left, right) => Some(left.unwrap_or(0) + right.unwrap_or(0)),
    }
}

pub use agent::{
    AgentError, AgentRawLogLine, AgentRequestUserInputAnswerRequest, AgentThreadResumeFailure,
    AgentTurnBackend, AgentTurnEventSink, AgentTurnOutput, AgentTurnRequest, AssistantTurn,
    HistoryTurn, LazyHistoryLoader, UserTurn, AGENT_INSTRUCTIONS_METADATA_KEY,
    CONVERSATION_HANDLE_METADATA_KEY, MISSION_ID_METADATA_KEY, PROJECT_PATH_METADATA_KEY,
    PROJECT_WORK_DIR_METADATA_KEY, RUN_ID_METADATA_KEY,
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
    CodergenChildInterventionResult, CodergenError, CodergenEventSink, CodergenExecution,
    CodergenExecutionMode, CodergenHandler, CodergenRequest, CodergenRuntimeMode, CodergenSession,
    CodergenSessionInterventionBroker, CodergenStreamEvent, ConversationStoreRef, HumanWait,
    HumanWaitClock, OwnerClarification, SessionHandle, ALLOW_QUESTIONS_METADATA_KEY,
    NATIVE_SESSION_HISTORY_METADATA_KEY, SESSION_HISTORY_PATH_METADATA_KEY,
    SESSION_NAME_METADATA_KEY,
};
pub use codex_app_server::{
    build_codex_runtime_environment, codex_models_from_list_result, list_available_codex_models,
    parse_jsonrpc_line, process_codex_app_server_message, CodexAppServerBackend,
    CodexAppServerClient, CodexAppServerError, CodexAppServerTurnState, CodexModelMetadata,
};
pub use config::SessionConfig;
pub use llm_backend::{
    provider_identity, run_utility_call, utility_cli_command, RustLlmAgentTurnBackend,
    RustLlmCodergenBackend, UtilityCall,
};
pub use process_env::{
    configure_agent_api, configure_codex_spark_home, AgentApi, AgentSession, AgentTokens,
    MANAGED_AGENT_API_KEYS,
};
pub use status_envelope::{
    build_contract_repair_prompt, build_decision_envelope_context_updates_contract_text,
    build_decision_envelope_prompt_appendix, coerce_structured_text_outcome,
    contract_failure_outcome, decision_envelope_allowed_keys, decision_envelope_json_schema,
    declared_decisions, extract_decision_envelope, validate_write_contract_violation,
    DeclaredDecision, ModeledOutcomeParseResult, PlainTextParseResult, StructuredContractViolation,
    StructuredTextOutcome,
};
