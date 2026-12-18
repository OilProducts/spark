// Only where the platform offers no safe call, each allowed where it is used.
#![deny(unsafe_code)]

//! Spark's chat backends for Codex app-server, Claude Code and registered
//! ACP agents, including the attachments and process environment they get.

pub mod acp;
mod acp_antigravity;
pub mod agent;
pub mod attachments;
pub mod claude_code;
pub mod codex_app_server;
pub mod config;
pub mod events;
mod file_changes;
pub mod llm_backend;
pub mod process_env;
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

pub use agent::{
    AgentError, AgentRawLogLine, AgentRequestUserInputAnswerRequest, AgentThreadResumeFailure,
    AgentTurnBackend, AgentTurnEventSink, AgentTurnOutput, AgentTurnRequest, AssistantTurn,
    HistoryTurn, LazyHistoryLoader, UserTurn, AGENT_INSTRUCTIONS_METADATA_KEY,
    CONVERSATION_HANDLE_METADATA_KEY, PROJECT_PATH_METADATA_KEY, PROJECT_WORK_DIR_METADATA_KEY,
};
pub use attachments::{AgentAttachment, AGENT_ATTACHMENTS_METADATA_KEY};
pub use claude_code::{
    claude_code_models_from_list_result, list_available_claude_code_models, ClaudeCodeBackend,
    ClaudeCodeError, ClaudeCodeModelMetadata, CLAUDE_CODE_BACKEND,
    MODEL_USAGE_SNAPSHOT_METADATA_KEY,
};
pub use codex_app_server::{
    build_codex_runtime_environment, codex_models_from_list_result, list_available_codex_models,
    parse_jsonrpc_line, process_codex_app_server_message, CodexAppServerBackend,
    CodexAppServerClient, CodexAppServerError, CodexAppServerTurnState, CodexModelMetadata,
};
pub use config::SessionConfig;
pub use llm_backend::{
    provider_identity, run_utility_call, utility_cli_command, RustLlmAgentTurnBackend, UtilityCall,
};
pub use process_env::{
    configure_agent_api, configure_codex_spark_home, AgentApi, AgentSession, AgentTokens,
    MANAGED_AGENT_API_KEYS,
};
