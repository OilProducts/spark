#![forbid(unsafe_code)]

//! Axum HTTP composition for the Spark Workspace and Attractor routes.

mod app;
mod attractor;
mod background;
mod claude_auth;
mod codex_auth;
mod environment_auth;
mod environments;
mod json;
mod lan_share;
mod live_hub;
mod run_side_effects;
mod state;
mod ui;
mod workspace;

pub use app::{
    build_app, build_app_with_agent_turn_backend, build_app_with_conversation_store,
    build_app_with_lan_share, build_app_with_runtime_handler_runner_factory,
    build_app_with_runtime_handler_runner_factory_and_agent_turn_backend, build_served_app,
    listener_url, serve,
};
pub use environment_auth::{ListenerAddr, Principal, RequirePeerToken};
pub use environments::ProxyTimeouts;
pub use json::WorkspaceApiError;
pub use lan_share::{collect_lan_origins, LanShareController, LanShareRuntime, LanShareStatus};

pub(crate) use app::ENVIRONMENT_ID_HEADER;
pub(crate) use json::{is_json_content_type, unsupported_media_type};
pub(crate) use state::HttpAppState;

/// Runs blocking work on Tokio's blocking pool, mapping a join failure to a 500
/// [`WorkspaceApiError`].
pub(crate) async fn run_blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, WorkspaceApiError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| spark_workspace::WorkspaceError::Internal(error.to_string()).into())
}

/// Runs fallible workspace work on Tokio's blocking pool, flattening join and
/// workspace errors into [`WorkspaceApiError`].
pub(crate) async fn run_blocking_result<T: Send + 'static>(
    work: impl FnOnce() -> spark_workspace::WorkspaceResult<T> + Send + 'static,
) -> Result<T, WorkspaceApiError> {
    run_blocking(work).await?.map_err(Into::into)
}
