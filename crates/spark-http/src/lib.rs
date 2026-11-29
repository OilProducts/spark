#![forbid(unsafe_code)]

//! Axum HTTP composition for the Spark Workspace and Attractor routes.

mod app;
mod attractor;
mod background;
mod claude_auth;
mod codex_auth;
mod delegations;
mod environment_auth;
mod json;
mod live_hub;
mod run_events;
mod state;
mod ui;
mod workspace;

pub use app::{
    build_app, build_app_with_agent_turn_backend, build_app_with_conversation_store,
    build_app_with_runtime_handler_runner_factory,
    build_app_with_runtime_handler_runner_factory_and_agent_turn_backend,
    build_app_with_rust_llm_client, build_served_app, listener_url, serve,
};
pub use delegations::ProxyTimeouts;
pub use environment_auth::ListenerAddr;
pub use json::WorkspaceApiError;

pub(crate) use app::ENVIRONMENT_ID_HEADER;
pub(crate) use json::{is_json_content_type, unsupported_media_type};
pub(crate) use state::HttpAppState;
