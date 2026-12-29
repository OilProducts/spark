//! Conversation turn routes: sending, retrying and interrupting turns, and
//! answering a turn's request for user input.

use std::sync::Arc;

use axum::extract::rejection::JsonRejection;
use axum::extract::{Path as AxumPath, State};
use axum::http::HeaderMap;
use axum::routing::post;
use axum::{Extension, Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use spark_agent_adapter::AgentTurnBackend;
use spark_common::settings::SparkSettings;
use spark_storage::ConversationStore;
use spark_workspace::conversations::{
    ConversationRequestUserInputAnswerRequest, ConversationTurnRequest, PreparedConversationTurn,
    TurnAcceptance, WorkspaceConversationService,
};
use spark_workspace::live::{acceptance_wire, conversation_event_envelope, mutation_ack_wire};
use spark_workspace::WorkspaceError;

use super::extract::json_payload;
use super::{conversation_service, ApiResult};
use crate::live_hub::WorkspaceLiveHub;
use crate::{HttpAppState, Principal, WorkspaceApiError};

pub(super) fn router() -> Router<HttpAppState> {
    Router::new()
        .route(
            "/conversations/{conversation_id}/interrupt",
            post(interrupt_conversation_turn),
        )
        .route(
            "/conversations/{conversation_id}/turns",
            post(send_conversation_turn),
        )
        .route(
            "/conversations/{conversation_id}/turns/existing",
            post(send_existing_turn),
        )
        .route(
            "/conversations/{conversation_id}/turns/{turn_id}/retry",
            post(retry_conversation_turn),
        )
        .route(
            "/conversations/{conversation_id}/request-user-input/{request_id}/answer",
            post(answer_conversation_request_user_input),
        )
}

fn live_publisher(
    live_hub: &Arc<WorkspaceLiveHub>,
) -> Arc<dyn Fn(spark_workspace::LiveEnvelope) + Send + Sync> {
    let live_hub = live_hub.clone();
    Arc::new(move |envelope| live_hub.publish(envelope))
}

async fn send_conversation_turn(
    Extension(principal): Extension<Principal>,
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    State(agent_turn_backend): State<Arc<dyn AgentTurnBackend>>,
    State(live_hub): State<Arc<WorkspaceLiveHub>>,
    AxumPath(conversation_id): AxumPath<String>,
    payload: Result<Json<ConversationTurnRequest>, JsonRejection>,
) -> ApiResult<Value> {
    principal.reject_agent()?;
    let request = json_payload(payload)?;
    let service = conversation_service(&settings, &store, &agent_turn_backend);
    run_conversation_turn(
        live_hub,
        service,
        conversation_id,
        move |service, conversation_id| service.send_turn(conversation_id, request),
    )
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExistingTurnRequest {
    environment_id: String,
    generation: String,
    project_path: String,
    handle: String,
    created_at: String,
    message: String,
    client_turn_id: String,
    #[serde(default)]
    workspace: bool,
    #[serde(default, deserialize_with = "present")]
    attachment_ids: Option<Vec<String>>,
    #[serde(default, deserialize_with = "present")]
    chat_mode: Option<String>,
}

// Only omission counts as absent. Even null must not bypass the workspace opt-in.
fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

async fn send_existing_turn(
    Extension(principal): Extension<Principal>,
    State(state): State<HttpAppState>,
    AxumPath(conversation_id): AxumPath<String>,
    headers: HeaderMap,
    payload: Result<Json<ExistingTurnRequest>, JsonRejection>,
) -> ApiResult<Value> {
    if !matches!(principal, Principal::Peer { .. }) {
        return Err(super::forbidden_caller().into());
    }
    let request = json_payload(payload)?;
    let store = &state.conversation_store;
    if request.environment_id != store.environment_id()
        || headers
            .get("x-spark-link-target")
            .is_none_or(|target| target != store.environment_id())
        || request.generation != store.database().generation()
    {
        return Err(
            WorkspaceError::Conflict("The target machine changed. Check the link.".into()).into(),
        );
    }
    if request.project_path.trim().is_empty()
        || request.handle.trim().is_empty()
        || request.created_at.trim().is_empty()
    {
        return Err(WorkspaceError::Validation(
            "An existing project and chat are required.".into(),
        )
        .into());
    }
    if !request.workspace && (request.attachment_ids.is_some() || request.chat_mode.is_some()) {
        return Err(WorkspaceError::Validation(
            "Attachments and chat mode require a linked workspace.".into(),
        )
        .into());
    }
    if !request.workspace && request.message.trim_start().starts_with('/') {
        return Err(
            WorkspaceError::Validation("Send plain text without a slash command.".into()).into(),
        );
    }
    let service = conversation_service(&state.settings, store, &state.agent_turn_backend);
    let turn = ConversationTurnRequest {
        project_path: request.project_path,
        message: request.message,
        client_turn_id: Some(request.client_turn_id),
        attachment_ids: request.attachment_ids.unwrap_or_default(),
        chat_mode: request.chat_mode,
        ..Default::default()
    };
    run_conversation_turn(
        state.live_hub,
        service,
        conversation_id,
        move |service, id| {
            service.send_existing_turn(id, turn, &request.handle, &request.created_at)
        },
    )
    .await
}

async fn retry_conversation_turn(
    Extension(principal): Extension<Principal>,
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    State(agent_turn_backend): State<Arc<dyn AgentTurnBackend>>,
    State(live_hub): State<Arc<WorkspaceLiveHub>>,
    AxumPath((conversation_id, turn_id)): AxumPath<(String, String)>,
    payload: Result<Json<ConversationProjectPathRequest>, JsonRejection>,
) -> ApiResult<Value> {
    principal.reject_agent()?;
    let project_path = json_payload(payload)?.project_path;
    let service = conversation_service(&settings, &store, &agent_turn_backend);
    run_conversation_turn(
        live_hub,
        service,
        conversation_id,
        move |service, conversation_id| {
            service
                .retry_turn(conversation_id, &project_path, &turn_id)
                .map(|(prepared, acceptance)| (Some(prepared), acceptance))
        },
    )
    .await
}

/// Accepts a message, answers with its acceptance once committed, and
/// completes a started turn in the background. History, frame and provider
/// startup follow the acceptance. Committed progress reaches live clients as
/// revisions through the store's commit notices; only transient stream deltas
/// are published here. A message delivered into or queued behind a running
/// turn starts nothing.
async fn run_conversation_turn(
    live_hub: Arc<WorkspaceLiveHub>,
    service: WorkspaceConversationService,
    conversation_id: String,
    start: impl FnOnce(
            &WorkspaceConversationService,
            &str,
        )
            -> Result<(Option<PreparedConversationTurn>, TurnAcceptance), WorkspaceError>
        + Send
        + 'static,
) -> ApiResult<Value> {
    let service = service.with_live_publisher(live_publisher(&live_hub));
    let service_for_start = service.clone();
    let (prepared, acceptance) = tokio::task::spawn_blocking(move || {
        let (prepared, acceptance) = start(&service_for_start, &conversation_id)?;
        Ok::<_, WorkspaceError>((prepared, acceptance_wire(&service_for_start, acceptance)?))
    })
    .await
    .map_err(|error| {
        WorkspaceApiError(WorkspaceError::Internal(format!(
            "conversation turn start task failed: {error}"
        )))
    })??;
    let Some(prepared) = prepared else {
        return Ok(Json(acceptance));
    };
    let completion_conversation_id = prepared.conversation_id.clone();
    let completion_project_path = prepared.project_path.clone();
    tokio::spawn(async move {
        // The running turn keeps the app's store open through its final
        // commit, even if the app itself is dropped meanwhile.
        let store = service.store().clone();
        let _ = tokio::task::spawn_blocking(move || {
            // Completion then processes the conversation's inbox.
            service.complete_started_turn_with_progress_payloads(prepared, move |payload| {
                live_hub.publish(conversation_event_envelope(
                    &completion_conversation_id,
                    &completion_project_path,
                    payload,
                ));
            })
        })
        .await;
        drop(store);
    });
    Ok(Json(acceptance))
}

#[derive(Deserialize)]
struct ConversationProjectPathRequest {
    project_path: String,
}

async fn interrupt_conversation_turn(
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    State(agent_turn_backend): State<Arc<dyn AgentTurnBackend>>,
    AxumPath(conversation_id): AxumPath<String>,
    payload: Result<Json<ConversationProjectPathRequest>, JsonRejection>,
) -> ApiResult<Value> {
    let request = json_payload(payload)?;
    let service = conversation_service(&settings, &store, &agent_turn_backend);
    let interrupted = tokio::task::spawn_blocking(move || {
        service.interrupt_turn(&conversation_id, &request.project_path)
    })
    .await
    .map_err(|error| {
        WorkspaceApiError(WorkspaceError::Internal(format!(
            "interrupt task failed: {error}"
        )))
    })??;
    Ok(Json(json!({"interrupted": interrupted})))
}

async fn answer_conversation_request_user_input(
    Extension(principal): Extension<Principal>,
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    State(agent_turn_backend): State<Arc<dyn AgentTurnBackend>>,
    State(live_hub): State<Arc<WorkspaceLiveHub>>,
    AxumPath((conversation_id, request_id)): AxumPath<(String, String)>,
    payload: Result<Json<ConversationRequestUserInputAnswerRequest>, JsonRejection>,
) -> ApiResult<Value> {
    if matches!(&principal, Principal::Conversation { conversation_id: id } if id == &conversation_id)
    {
        return Err(super::forbidden_caller().into());
    }
    let request = json_payload(payload)?;
    let service = conversation_service(&settings, &store, &agent_turn_backend)
        .with_live_publisher(live_publisher(&live_hub));
    let ack = tokio::task::spawn_blocking(move || {
        let ack =
            service.submit_request_user_input_answer(&conversation_id, &request_id, request)?;
        mutation_ack_wire(&service, ack)
    })
    .await
    .map_err(|error| {
        WorkspaceApiError(WorkspaceError::Internal(format!(
            "request-user-input answer task failed: {error}"
        )))
    })??;
    Ok(Json(ack))
}
