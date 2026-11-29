//! Codex agent turns through a `codex app-server` child speaking JSON-RPC.

pub mod auth;
mod backend;
mod client;
mod controls;
mod environment;
mod error;
mod events;
mod executable;
mod json;
mod models;
mod tool_calls;
mod trace;
mod user_input;
mod worker;

pub use backend::CodexAppServerBackend;
pub use client::{CodexAppServerClient, CodexAppServerTurnResult};
pub use environment::build_codex_runtime_environment;
pub(crate) use environment::build_codex_runtime_environment_with_settings;
pub use error::CodexAppServerError;
pub use events::{parse_jsonrpc_line, process_codex_app_server_message, CodexAppServerTurnState};
pub(crate) use executable::{codex_executable, codex_program};
pub(crate) use json::json_len;
pub use models::{
    codex_models_from_list_result, list_available_codex_models,
    list_available_codex_models_with_settings, CodexModelMetadata,
};

// attractor-runtime binds flow tool commands through this path.
pub use crate::process_env::spark_agent_environment;

pub const CODEX_APP_SERVER_BACKEND: &str = "codex_app_server";

/// Logs keep the target they had before this module was split.
const LOG_TARGET: &str = module_path!();
