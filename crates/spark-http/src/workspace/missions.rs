//! Mission routes: the board, mission records, events and controls.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::Value;
use spark_common::settings::SparkSettings;
use spark_storage::ConversationStore;
use spark_workspace::missions::{MissionMutation, MissionRecord};
use spark_workspace::WorkspaceError;

use super::extract::{
    json_payload, optional_query_payload, query_payload, ConversationQuery,
    ProjectConversationsQuery,
};
use super::ApiResult;
use crate::{HttpAppState, WorkspaceApiError};

pub(super) fn router() -> Router<HttpAppState> {
    Router::new()
        .route("/missions", get(list_missions).post(create_mission))
        .route(
            "/missions/{mission_id}",
            get(get_mission).patch(update_mission),
        )
        .route("/missions/{mission_id}/events", post(post_mission_event))
        .route("/missions/{mission_id}/{control}", post(control_mission))
}

fn mission_service(
    settings: &SparkSettings,
    store: &Arc<ConversationStore>,
) -> spark_workspace::missions::WorkspaceMissionService {
    spark_workspace::missions::WorkspaceMissionService::new(settings.clone(), store.clone())
}

/// Runs a blocking mission operation; the service publishes the result.
async fn mission_call(
    work: impl FnOnce() -> spark_workspace::WorkspaceResult<MissionRecord> + Send + 'static,
) -> ApiResult<MissionRecord> {
    let mission = tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| WorkspaceError::Internal(format!("mission task failed: {error}")))??;
    Ok(Json(mission))
}

async fn list_missions(
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    payload: Result<Query<ConversationQuery>, QueryRejection>,
) -> ApiResult<Value> {
    let query = optional_query_payload(payload)?;
    Ok(Json(
        mission_service(&settings, &store).board(query.project_path.as_deref())?,
    ))
}
async fn get_mission(
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    AxumPath(id): AxumPath<String>,
    payload: Result<Query<ProjectConversationsQuery>, QueryRejection>,
) -> ApiResult<MissionRecord> {
    let query = query_payload(payload)?;
    Ok(Json(
        mission_service(&settings, &store).get(&query.project_path, &id)?,
    ))
}
#[derive(Debug, Default, Deserialize)]
struct MissionCreateQuery {
    project_path: Option<String>,
    conversation_handle: Option<String>,
}

async fn create_mission(
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    query: Result<Query<MissionCreateQuery>, QueryRejection>,
    payload: Result<Json<MissionMutation>, JsonRejection>,
) -> ApiResult<MissionRecord> {
    let query = optional_query_payload(query)?;
    let mutation = json_payload(payload)?;
    mission_call(move || {
        let service = mission_service(&settings, &store);
        match query.conversation_handle.as_deref() {
            Some(handle) => {
                service.create_from_conversation(handle, query.project_path.as_deref(), mutation)
            }
            None => service.create(query.project_path.as_deref().unwrap_or_default(), mutation),
        }
    })
    .await
}
async fn update_mission(
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    AxumPath(id): AxumPath<String>,
    query: Result<Query<ProjectConversationsQuery>, QueryRejection>,
    payload: Result<Json<MissionMutation>, JsonRejection>,
) -> ApiResult<MissionRecord> {
    let query = query_payload(query)?;
    let mutation = json_payload(payload)?;
    mission_call(move || {
        mission_service(&settings, &store).update(&query.project_path, &id, mutation)
    })
    .await
}
async fn post_mission_event(
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    AxumPath(id): AxumPath<String>,
    query: Result<Query<ProjectConversationsQuery>, QueryRejection>,
    payload: Result<Json<spark_workspace::inbox::InboxPost>, JsonRejection>,
) -> ApiResult<MissionRecord> {
    let query = query_payload(query)?;
    let post = json_payload(payload)?;
    mission_call(move || {
        mission_service(&settings, &store).post_event(&query.project_path, &id, post)
    })
    .await
}
async fn control_mission(
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    AxumPath((id, control)): AxumPath<(String, String)>,
    query: Result<Query<ProjectConversationsQuery>, QueryRejection>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, WorkspaceApiError> {
    let query = query_payload(query)?;
    if !body.is_empty() && !crate::is_json_content_type(&headers) {
        return Ok(crate::unsupported_media_type());
    }
    let body: &[u8] = if body.is_empty() { b"{}" } else { &body };
    let close: spark_workspace::missions::MissionCloseRequest = serde_json::from_slice(body)
        .map_err(|error| WorkspaceError::Validation(format!("Invalid close request: {error}")))?;
    mission_call(move || {
        let service = mission_service(&settings, &store);
        let project = query.project_path.as_str();
        match control.as_str() {
            "start" => service.start(project, &id),
            "cancel" => service.cancel(project, &id),
            "close" => service.close(project, &id, close),
            "wait" => service.wait(project, &id, &close.reason),
            _ => Err(WorkspaceError::NotFound("Unknown mission control".into())),
        }
    })
    .await
    .map(IntoResponse::into_response)
}
