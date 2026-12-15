//! The `/workspace/api` surface, one module per route domain.

use std::sync::Arc;

use axum::{Json, Router};
use spark_agent_adapter::AgentTurnBackend;
use spark_common::settings::SparkSettings;
use spark_storage::ConversationStore;
use spark_workspace::conversations::WorkspaceConversationService;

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

type ApiResult<T> = std::result::Result<Json<T>, WorkspaceApiError>;

pub(super) async fn blocking_json<T: serde::Serialize + Send + 'static>(
    work: impl FnOnce() -> spark_workspace::WorkspaceResult<T> + Send + 'static,
) -> ApiResult<T> {
    crate::run_blocking_result(work).await.map(Json)
}

pub(crate) fn conversation_service(
    settings: &SparkSettings,
    store: &Arc<ConversationStore>,
    runtime_handler_runner_factory: &attractor_api::RuntimeHandlerRunnerFactory,
    agent_turn_backend: &Arc<dyn AgentTurnBackend>,
) -> WorkspaceConversationService {
    WorkspaceConversationService::new_with_runtime_handler_runner_factory_and_agent_turn_backend(
        settings.clone(),
        store.clone(),
        runtime_handler_runner_factory.clone(),
        agent_turn_backend.clone(),
    )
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
        .merge(crate::environments::router())
}

pub(crate) fn forbidden_caller() -> spark_workspace::WorkspaceError {
    spark_workspace::WorkspaceError::Forbidden(
        "This action is not allowed for the authenticated caller.".into(),
    )
}

impl crate::Principal {
    pub(crate) fn agent_id(&self) -> Option<String> {
        match self {
            Self::Conversation { conversation_id } => {
                Some(format!("conversation:{conversation_id}"))
            }
            Self::Run { run_id } => Some(format!("run:{run_id}")),
            Self::LocalOwner | Self::Peer { .. } => None,
        }
    }

    pub(crate) fn reject_agent(&self) -> spark_workspace::WorkspaceResult<()> {
        if matches!(self, Self::Conversation { .. } | Self::Run { .. }) {
            return Err(forbidden_caller());
        }
        Ok(())
    }

    pub(crate) fn require_run_owner(
        &self,
        settings: &SparkSettings,
        run_id: &str,
    ) -> spark_workspace::WorkspaceResult<()> {
        match self {
            Self::LocalOwner | Self::Peer { .. } => Ok(()),
            Self::Conversation { conversation_id }
                if spark_workspace::inbox::run_owner_conversation_id(settings, run_id)?
                    .as_ref()
                    == Some(conversation_id) =>
            {
                Ok(())
            }
            _ => Err(forbidden_caller()),
        }
    }

    /// Resolve the session live. A supplied handle is an assertion, never authority.
    pub(crate) fn caller_handle(
        &self,
        store: &Arc<ConversationStore>,
        claimed: Option<&str>,
    ) -> spark_workspace::WorkspaceResult<Option<String>> {
        match self {
            Self::LocalOwner | Self::Peer { .. } => Ok(claimed.map(str::to_owned)),
            Self::Run { .. } => Err(forbidden_caller()),
            Self::Conversation { conversation_id } => {
                let handle = spark_storage::ConversationRepository::new(store.clone())
                    .find_conversation_handle(conversation_id)?
                    .ok_or_else(forbidden_caller)?;
                if claimed.is_some_and(|value| {
                    spark_storage::normalize_conversation_handle(value) != handle
                }) {
                    return Err(forbidden_caller());
                }
                Ok(Some(handle))
            }
        }
    }
}
