//! Conversation routes: summaries, paged reads and changes, settings,
//! messages, deletion, tool output and pending attention.

use std::sync::Arc;

use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Extension, Json, Router};
use serde::Deserialize;
use serde_json::Value;
use spark_agent_adapter::AgentTurnBackend;
use spark_common::settings::SparkSettings;
use spark_storage::ConversationStore;
use spark_workspace::conversations::{
    ConversationCreateResponse, ConversationDeleteResponse, ConversationSettingsUpdate,
    CreateConversationRequest, WorkspaceConversationService,
};
use spark_workspace::inbox::{RemoteCreate, RemoteMessage, RemotePeer};
use spark_workspace::live::{
    mutation_ack_wire, read_conversation_changes, read_conversation_page,
    read_conversation_summaries, ConversationReadOutcome,
};
use spark_workspace::WorkspaceError;

use super::extract::{json_payload, optional_query_payload, query_payload, ConversationQuery};
use super::{blocking_json, conversation_service, ApiResult};
use crate::live_hub::WorkspaceLiveHub;
use crate::{HttpAppState, Principal, WorkspaceApiError};

pub(super) fn router() -> Router<HttpAppState> {
    Router::new()
        .route("/projects/conversations", get(list_project_conversations))
        .route("/attention", get(pending_attention))
        .route("/conversations", post(create_conversation))
        .route("/conversation-peer-links", get(peer_links))
        .route(
            "/conversation-requests",
            get(peer_requests).post(post_peer_request),
        )
        .route("/conversation-requests/{id}", post(post_peer_request))
        .route("/conversations/remote", post(remote_create))
        .route(
            "/conversations/by-handle/{conversation_handle}/messages/remote",
            post(remote_message),
        )
        .route(
            "/conversations/{conversation_id}/tool-output/{segment_id}",
            get(get_conversation_segment_tool_output),
        )
        .route(
            "/conversations/by-handle/{conversation_handle}",
            get(get_conversation_by_handle),
        )
        .route(
            "/conversations/by-handle/{conversation_handle}/messages",
            post(send_conversation_message),
        )
        .route(
            "/conversations/{conversation_id}/settings",
            put(update_conversation_settings),
        )
        .route(
            "/conversations/{conversation_id}/fork",
            post(fork_conversation),
        )
        .route("/conversations/{conversation_id}/title", put(update_title))
        .route("/conversations/{conversation_id}/inbox", put(update_inbox))
        .route(
            "/conversations/{conversation_id}/instructions",
            put(update_instructions),
        )
        .route(
            "/conversations/{conversation_id}",
            get(get_conversation).delete(delete_conversation),
        )
        .route(
            "/conversations/{conversation_id}/changes",
            get(get_conversation_changes),
        )
}

#[derive(Debug, Default, Deserialize)]
struct ConversationPageQuery {
    project_path: Option<String>,
    limit: Option<String>,
    before: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct ConversationByHandlePageQuery {
    limit: Option<String>,
    before: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct ConversationChangesQuery {
    project_path: Option<String>,
    generation: Option<String>,
    since: Option<String>,
}

#[derive(Debug, Deserialize)]
struct DeleteConversationQuery {
    project_path: String,
}

async fn list_project_conversations(
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    payload: Result<Query<ConversationQuery>, QueryRejection>,
) -> ApiResult<Value> {
    let query = optional_query_payload(payload)?;
    tokio::task::spawn_blocking(move || {
        read_conversation_summaries(&settings, &store, query.project_path.as_deref())
    })
    .await
    .map_err(|error| WorkspaceError::Internal(format!("conversation list task failed: {error}")))?
    .map(Json)
    .map_err(Into::into)
}

#[derive(Deserialize)]
struct PeerLinksQuery {
    #[serde(default)]
    include_chats: bool,
}

async fn peer_links(
    State(store): State<Arc<ConversationStore>>,
    payload: Result<Query<PeerLinksQuery>, QueryRejection>,
) -> ApiResult<Value> {
    let query = query_payload(payload)?;
    blocking_json(move || {
        let repo = spark_storage::ConversationRepository::new(store.clone());
        // Older clients treat every ID in links as local.
        let (links, remote_links): (Vec<_>, Vec<_>) = repo
            .peer_links()?
            .into_iter()
            .partition(|link| link.source_environment_id.is_none());
        let mut result = serde_json::json!({ "links": links, "remote_links": remote_links });
        // The active workspace already has live chats and requests. Other machines
        // supply a single, identity-checked snapshot through the existing UI proxy.
        if query.include_chats {
            let requests = repo.peer_requests(None, false)?;
            result["environment_id"] = store.environment_id().into();
            result["protocol_version"] = spark_storage::environment::PROTOCOL_VERSION.into();
            result["ui_api_version"] = spark_storage::environment::UI_API_VERSION.into();
            result["rows"] = spark_workspace::live::agent_graph_rows(&store, &requests)?.into();
            let preview = |text: &str| {
                let (mut snippet, truncated) =
                    spark_storage::conversation::truncate_utf8(text, 512);
                if truncated {
                    snippet.push('…');
                }
                snippet
            };
            result["requests"] = requests
                .iter()
                .filter(|r| r.assignee.is_some())
                .map(|r| {
                    serde_json::json!({
                        "id": r.id, "requester": r.requester, "assignee": r.assignee,
                        "message": preview(&r.message), "update": r.update.as_deref().map(preview),
                        "status": r.status, "version": r.version, "updated_at": r.updated_at
                    })
                })
                .collect();
        }
        Ok(result)
    })
    .await
}

async fn peer_requests(
    State(store): State<Arc<ConversationStore>>,
    payload: Result<Query<spark_workspace::inbox::RequestQuery>, QueryRejection>,
) -> ApiResult<Value> {
    let query = query_payload(payload)?;
    blocking_json(move || spark_workspace::inbox::list_requests(&store, query)).await
}

async fn post_peer_request(
    Extension(principal): Extension<Principal>,
    State(state): State<HttpAppState>,
    id: Option<AxumPath<String>>,
    payload: Result<Json<spark_workspace::inbox::RequestPost>, JsonRejection>,
) -> ApiResult<Value> {
    let post = json_payload(payload)?;
    blocking_json(move || {
        let actor = match &principal {
            Principal::Conversation { conversation_id } => Some(conversation_id.as_str()),
            Principal::LocalOwner => None,
            Principal::Peer { .. } => return Err(super::forbidden_caller()),
        };
        spark_workspace::inbox::post_request(
            &state.settings,
            &state.conversation_store,
            actor,
            id.map(|AxumPath(id)| id),
            post,
        )
    })
    .await
}

/// A conversation read's rows, or the 409 `Reset` that invalidates the
/// browser's window or cursor.
fn conversation_read_response(outcome: ConversationReadOutcome) -> Response {
    match outcome {
        ConversationReadOutcome::Rows(rows) => Json(rows).into_response(),
        ConversationReadOutcome::Reset(reset) => {
            (StatusCode::CONFLICT, Json(reset)).into_response()
        }
    }
}

fn required_project_path(project_path: Option<String>) -> Result<String, WorkspaceError> {
    project_path
        .filter(|path| !path.trim().is_empty())
        .ok_or_else(|| WorkspaceError::Validation("project_path is required.".to_string()))
}

/// A decimal revision query parameter.
fn decimal_param(value: Option<&str>, field: &str) -> Result<i64, WorkspaceError> {
    value
        .filter(|value| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|value| value.parse::<i64>().ok())
        .ok_or_else(|| WorkspaceError::Validation(format!("{field} must be a decimal revision.")))
}

fn parse_conversation_page_limit(limit: Option<&str>) -> Result<usize, WorkspaceError> {
    match limit {
        None => Ok(spark_workspace::live::DEFAULT_PAGE_LIMIT),
        Some(limit) => limit
            .parse::<usize>()
            .ok()
            .filter(|limit| (1..=spark_workspace::live::MAX_PAGE_LIMIT).contains(limit))
            .ok_or_else(|| {
                WorkspaceError::Validation(format!(
                    "limit must be an integer from 1 to {}.",
                    spark_workspace::live::MAX_PAGE_LIMIT
                ))
            }),
    }
}

pub(super) fn resolve_conversation_handle(
    store: &Arc<ConversationStore>,
    conversation_handle: &str,
) -> Result<spark_storage::ConversationHandleMatch, WorkspaceError> {
    spark_storage::ConversationRepository::new(store.clone())
        .find_conversation_by_handle(conversation_handle)?
        .ok_or_else(|| {
            WorkspaceError::NotFound(format!(
                "Unknown conversation handle: {conversation_handle}"
            ))
        })
}

async fn get_conversation(
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    AxumPath(conversation_id): AxumPath<String>,
    payload: Result<Query<ConversationPageQuery>, QueryRejection>,
) -> Result<Response, WorkspaceApiError> {
    let query = optional_query_payload(payload)?;
    let project_path = required_project_path(query.project_path)?;
    let limit = parse_conversation_page_limit(query.limit.as_deref())?;
    let outcome = tokio::task::spawn_blocking(move || {
        read_conversation_page(
            &settings,
            &store,
            &conversation_id,
            &project_path,
            limit,
            query.before.as_deref(),
        )
    })
    .await
    .map_err(|error| {
        WorkspaceError::Internal(format!("conversation read task failed: {error}"))
    })??;
    Ok(conversation_read_response(outcome))
}

async fn get_conversation_by_handle(
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    AxumPath(conversation_handle): AxumPath<String>,
    payload: Result<Query<ConversationByHandlePageQuery>, QueryRejection>,
) -> Result<Response, WorkspaceApiError> {
    let query = optional_query_payload(payload)?;
    let limit = parse_conversation_page_limit(query.limit.as_deref())?;
    let outcome = tokio::task::spawn_blocking(move || {
        let matched = resolve_conversation_handle(&store, &conversation_handle)?;
        read_conversation_page(
            &settings,
            &store,
            &matched.conversation_id,
            &matched.project_path,
            limit,
            query.before.as_deref(),
        )
    })
    .await
    .map_err(|error| {
        WorkspaceError::Internal(format!("conversation read task failed: {error}"))
    })??;
    Ok(conversation_read_response(outcome))
}

async fn get_conversation_changes(
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    AxumPath(conversation_id): AxumPath<String>,
    payload: Result<Query<ConversationChangesQuery>, QueryRejection>,
) -> Result<Response, WorkspaceApiError> {
    let query = optional_query_payload(payload)?;
    let project_path = required_project_path(query.project_path)?;
    let generation = query
        .generation
        .filter(|generation| !generation.is_empty())
        .ok_or_else(|| WorkspaceError::Validation("generation is required.".to_string()))?;
    let since = decimal_param(query.since.as_deref(), "since")?;
    let outcome = tokio::task::spawn_blocking(move || {
        read_conversation_changes(
            &settings,
            &store,
            &conversation_id,
            &project_path,
            &generation,
            since,
        )
    })
    .await
    .map_err(|error| {
        WorkspaceError::Internal(format!("conversation read task failed: {error}"))
    })??;
    Ok(conversation_read_response(outcome))
}

fn check_chat_mode(
    store: &Arc<ConversationStore>,
    id: &str,
    mode: &str,
) -> spark_workspace::WorkspaceResult<()> {
    if mode.trim().eq_ignore_ascii_case("chat") {
        let head = spark_storage::ConversationRepository::new(store.clone())
            .read_head(id, None)?
            .ok_or_else(super::forbidden_caller)?;
        if head["chat_mode"] == "plan" {
            return Err(super::forbidden_caller());
        }
    }
    Ok(())
}

async fn create_conversation(
    Extension(principal): Extension<Principal>,
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    State(live_hub): State<Arc<WorkspaceLiveHub>>,
    payload: Result<Json<CreateConversationRequest>, JsonRejection>,
) -> ApiResult<ConversationCreateResponse> {
    let request = json_payload(payload)?;
    let changes_models =
        request.provider.is_some() || request.model.is_some() || request.reasoning_effort.is_some();
    let service = WorkspaceConversationService::new((*settings).clone(), store.clone());
    let created = tokio::task::spawn_blocking(move || {
        let mut request = request;
        if let Principal::Conversation { conversation_id } = &principal {
            check_chat_mode(
                &store,
                conversation_id,
                request.chat_mode.as_deref().unwrap_or("chat"),
            )?;
            if request.detached {
                return Err(super::forbidden_caller());
            }
            let sender =
                principal.caller_handle(&store, request.from_conversation_handle.as_deref())?;
            if request.message.is_some() {
                request.from_conversation_handle = sender;
            }
            request.created_by_conversation_id = Some(conversation_id.clone());
        }
        service.create_conversation(request)
    })
    .await
    .map_err(|error| {
        WorkspaceError::Internal(format!("conversation create task failed: {error}"))
    })??;
    if changes_models && created.environment_id.is_none() {
        live_hub.publish_settings_change(
            "conversation",
            "models",
            Some(created.project_path.clone()),
            created.settings["models"]["revision"].clone(),
        );
    }
    Ok(Json(created))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ForkConversation {
    project_path: String,
}

async fn fork_conversation(
    Extension(principal): Extension<Principal>,
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    AxumPath(conversation_id): AxumPath<String>,
    payload: Result<Json<ForkConversation>, JsonRejection>,
) -> ApiResult<ConversationCreateResponse> {
    if !matches!(principal, Principal::LocalOwner) {
        return Err(super::forbidden_caller().into());
    }
    let request = json_payload(payload)?;
    blocking_json(move || {
        WorkspaceConversationService::new((*settings).clone(), store)
            .fork_conversation(&conversation_id, &request.project_path)
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConversationTitle {
    project_path: String,
    title: String,
}

async fn update_title(
    Extension(principal): Extension<Principal>,
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    AxumPath(conversation_id): AxumPath<String>,
    payload: Result<Json<ConversationTitle>, JsonRejection>,
) -> ApiResult<Value> {
    if !matches!(principal, Principal::LocalOwner) {
        return Err(super::forbidden_caller().into());
    }
    let request = json_payload(payload)?;
    blocking_json(move || {
        let service = WorkspaceConversationService::new((*settings).clone(), store);
        let ack = service.set_conversation_title(
            &conversation_id,
            &request.project_path,
            &request.title,
        )?;
        mutation_ack_wire(&service, ack)
    })
    .await
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct InboxState {
    paused: bool,
}

async fn update_inbox(
    Extension(principal): Extension<Principal>,
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    AxumPath(conversation_id): AxumPath<String>,
    payload: Result<Json<InboxState>, JsonRejection>,
) -> ApiResult<InboxState> {
    if !matches!(principal, Principal::LocalOwner) {
        return Err(super::forbidden_caller().into());
    }
    let state = json_payload(payload)?;
    blocking_json(move || {
        WorkspaceConversationService::new((*settings).clone(), store)
            .set_inbox_paused(&conversation_id, state.paused)?;
        Ok(state)
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConversationInstructions {
    instructions: String,
}

async fn update_instructions(
    Extension(principal): Extension<Principal>,
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    AxumPath(conversation_id): AxumPath<String>,
    payload: Result<Json<ConversationInstructions>, JsonRejection>,
) -> ApiResult<Value> {
    if !matches!(principal, Principal::LocalOwner) {
        return Err(super::forbidden_caller().into());
    }
    let request = json_payload(payload)?;
    blocking_json(move || {
        WorkspaceConversationService::new((*settings).clone(), store)
            .set_conversation_instructions(&conversation_id, &request.instructions)?;
        Ok(serde_json::json!({"ok": true}))
    })
    .await
}

async fn update_conversation_settings(
    Extension(principal): Extension<Principal>,
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    State(live_hub): State<Arc<WorkspaceLiveHub>>,
    AxumPath(conversation_id): AxumPath<String>,
    payload: Result<Json<ConversationSettingsUpdate>, JsonRejection>,
) -> ApiResult<Value> {
    match &principal {
        Principal::Conversation {
            conversation_id: id,
        } if id != &conversation_id => return Err(super::forbidden_caller().into()),
        _ => {}
    }
    let request = json_payload(payload)?;
    let changes_models = request.model_settings.is_some()
        || request.provider.is_some()
        || request.model.is_some()
        || request.reasoning_effort.is_some();
    let service = WorkspaceConversationService::new((*settings).clone(), store.clone());
    let ack = tokio::task::spawn_blocking(move || {
        if let (Principal::Conversation { .. }, Some(mode)) =
            (&principal, request.chat_mode.as_deref())
        {
            check_chat_mode(&store, &conversation_id, mode)?;
        }
        let ack = service.update_conversation_settings(&conversation_id, request)?;
        mutation_ack_wire(&service, ack)
    })
    .await
    .map_err(|error| WorkspaceError::Internal(format!("settings update task failed: {error}")))??;
    if changes_models {
        if let Some(conversation) = ack["changes"]["rows"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|row| row["kind"] == "conversation" && !row["payload"].is_null())
        {
            live_hub.publish_settings_change(
                "conversation",
                "models",
                conversation["payload"]["project_path"]
                    .as_str()
                    .map(str::to_string),
                conversation["payload"]["settings"]["models"]["revision"].clone(),
            );
        }
    }
    Ok(Json(ack))
}

/// 202 once the message is stored in the recipient's inbox.
async fn remote_create(
    State(state): State<HttpAppState>,
    Extension(peer): Extension<RemotePeer>,
    payload: Result<Json<RemoteCreate>, JsonRejection>,
) -> ApiResult<ConversationCreateResponse> {
    let request = json_payload(payload)?;
    blocking_json(move || peer.create(&state.settings, &state.conversation_store, request)).await
}

async fn remote_message(
    State(state): State<HttpAppState>,
    Extension(peer): Extension<RemotePeer>,
    AxumPath(handle): AxumPath<String>,
    payload: Result<Json<RemoteMessage>, JsonRejection>,
) -> Result<(StatusCode, Json<Value>), WorkspaceApiError> {
    let request = json_payload(payload)?;
    let result = blocking_json(move || {
        peer.receive(&state.settings, &state.conversation_store, &handle, request)
    })
    .await?;
    Ok((StatusCode::ACCEPTED, result))
}

async fn send_conversation_message(
    Extension(principal): Extension<Principal>,
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    AxumPath(conversation_handle): AxumPath<String>,
    payload: Result<Json<spark_workspace::inbox::ThreadMessageRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<Value>), WorkspaceApiError> {
    let request = json_payload(payload)?;
    let accepted = tokio::task::spawn_blocking(move || {
        use spark_workspace::inbox;
        match principal {
            Principal::Conversation { conversation_id } => {
                let sender = inbox::resolve_sender(
                    &store,
                    &request.conversation_handle,
                    Some(&conversation_id),
                )?;
                inbox::send_message_from(
                    &settings,
                    &store,
                    &conversation_handle,
                    sender,
                    &request.message,
                    request.request_id.as_deref(),
                )
            }
            Principal::Peer { .. } if request.request_id.is_some() => {
                Err(super::forbidden_caller())
            }
            _ => inbox::send_message(&settings, &store, &conversation_handle, request),
        }
    })
    .await
    .map_err(|error| WorkspaceError::Internal(format!("send task failed: {error}")))??;
    Ok((StatusCode::ACCEPTED, Json(accepted)))
}

async fn delete_conversation(
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    AxumPath(conversation_id): AxumPath<String>,
    payload: Result<Query<DeleteConversationQuery>, QueryRejection>,
) -> ApiResult<ConversationDeleteResponse> {
    let query = query_payload(payload)?;
    blocking_json(move || {
        WorkspaceConversationService::new((*settings).clone(), store.clone())
            .delete_conversation(&conversation_id, &query.project_path)
    })
    .await
}

async fn get_conversation_segment_tool_output(
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    AxumPath((conversation_id, segment_id)): AxumPath<(String, String)>,
    payload: Result<Query<ConversationQuery>, QueryRejection>,
) -> ApiResult<Value> {
    let query = optional_query_payload(payload)?;
    blocking_json(move || {
        WorkspaceConversationService::new((*settings).clone(), store.clone())
            .get_segment_tool_output(&conversation_id, &segment_id, query.project_path.as_deref())
    })
    .await
}

async fn pending_attention(
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    State(agent_turn_backend): State<Arc<dyn AgentTurnBackend>>,
) -> ApiResult<Value> {
    blocking_json(move || {
        conversation_service(&settings, &store, &agent_turn_backend)
            .pending_attention()
            .map(|items| serde_json::json!({ "items": items }))
    })
    .await
}
