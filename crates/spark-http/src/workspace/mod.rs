//! The `/workspace/api` surface, one module per route domain.

use std::sync::Arc;

use axum::{Json, Router};
use spark_agent_adapter::AgentTurnBackend;
use spark_common::settings::SparkSettings;
use spark_storage::ConversationStore;
use spark_workspace::conversations::WorkspaceConversationService;

use crate::{HttpAppState, WorkspaceApiError};

mod attachments;
mod board;
mod conversations;
mod extract;
mod live;
mod models;
mod projects;
mod settings;
mod triggers;
mod turns;

pub(crate) use extract::json_payload;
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
    agent_turn_backend: &Arc<dyn AgentTurnBackend>,
) -> WorkspaceConversationService {
    WorkspaceConversationService::new_with_agent_turn_backend(
        settings.clone(),
        store.clone(),
        agent_turn_backend.clone(),
    )
}

pub fn router() -> Router<HttpAppState> {
    Router::new()
        .nest("/claude", crate::claude_auth::router())
        .nest("/codex", crate::codex_auth::router())
        .merge(models::router())
        .merge(projects::router())
        .merge(conversations::router())
        .merge(attachments::router())
        .merge(board::router())
        .merge(turns::router())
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
    pub(crate) fn reject_agent(&self) -> spark_workspace::WorkspaceResult<()> {
        if matches!(self, Self::Conversation { .. }) {
            return Err(forbidden_caller());
        }
        Ok(())
    }

    /// Resolve the session live. A supplied handle is an assertion, never authority.
    pub(crate) fn caller_handle(
        &self,
        store: &Arc<ConversationStore>,
        claimed: Option<&str>,
    ) -> spark_workspace::WorkspaceResult<Option<String>> {
        match self {
            Self::LocalOwner | Self::Peer { .. } => Ok(claimed.map(str::to_owned)),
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
