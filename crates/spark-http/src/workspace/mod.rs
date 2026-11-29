//! The `/workspace/api` surface, one module per route domain.

use std::sync::Arc;

use axum::{Json, Router};
use spark_agent_adapter::AgentTurnBackend;
use spark_common::settings::SparkSettings;
use spark_storage::ConversationStore;
use spark_workspace::conversations::WorkspaceConversationService;

use crate::state::RunEventObserverHandle;
use crate::{HttpAppState, WorkspaceApiError};

mod attachments;
mod conversations;
mod extract;
mod flows;
mod live;
mod missions;
mod models;
mod projects;
mod roles;
mod runs;
mod settings;
mod triggers;
mod turns;

pub(crate) use extract::{json_payload, optional_query_payload};
#[cfg(test)]
pub(crate) use live::workspace_live_events;
pub(crate) use settings::{patch_execution_profiles, patch_llm_profiles};

type ApiResult<T> = std::result::Result<Json<T>, WorkspaceApiError>;

pub(crate) fn conversation_service(
    settings: &SparkSettings,
    store: &Arc<ConversationStore>,
    runtime_handler_runner_factory: &attractor_api::RuntimeHandlerRunnerFactory,
    agent_turn_backend: &Arc<dyn AgentTurnBackend>,
    run_event_observer: &RunEventObserverHandle,
) -> WorkspaceConversationService {
    let service =
        WorkspaceConversationService::new_with_runtime_handler_runner_factory_and_agent_turn_backend(
            settings.clone(),
            store.clone(),
            runtime_handler_runner_factory.clone(),
            agent_turn_backend.clone(),
        );
    match &run_event_observer.0 {
        Some(observer) => service.with_run_event_observer(observer.clone()),
        None => service,
    }
}

pub fn router() -> Router<HttpAppState> {
    Router::new()
        .nest("/claude", crate::claude_auth::router())
        .nest("/codex", crate::codex_auth::router())
        .merge(models::router())
        .merge(missions::router())
        .merge(roles::router())
        .merge(flows::router())
        .merge(projects::router())
        .merge(conversations::router())
        .merge(attachments::router())
        .merge(turns::router())
        .merge(runs::router())
        .merge(triggers::router())
        .merge(live::router())
        .merge(settings::router())
        .merge(crate::environment_auth::workspace_router())
        .merge(crate::delegations::router())
}
