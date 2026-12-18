//! Trigger routes: definitions, issues, and webhook dispatch.

use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use spark_common::settings::SparkSettings;
use spark_storage::{normalize_trigger_action_payload, ConversationStore, TriggerAction};
use spark_workspace::live::{trigger_delete_envelope, trigger_upsert_envelope};
use spark_workspace::{
    SerializedTrigger, TriggerCreateRequest, TriggerDeleteResponse, TriggerUpdateRequest,
    WebhookHandleRequest, WorkspaceError, WorkspaceTriggerService,
};

use super::extract::{json_payload, query_payload};
use super::{blocking_json, ApiResult};
use crate::live_hub::WorkspaceLiveHub;
use crate::run_side_effects::publish_trigger_upserts;
use crate::{HttpAppState, Principal, WorkspaceApiError};

// Private target changes do not change the file revision. Keep authorization
// and the edit together across PATCH and DELETE, including owner edits.
// ponytail: one lock for infrequent edits. Split by trigger if contention grows.
static TRIGGER_EDITS: Mutex<()> = Mutex::new(());

fn check_target(principal: &Principal, action: &TriggerAction) -> Result<(), WorkspaceError> {
    if action.mode == "static" {
        return Ok(());
    }
    match principal {
        Principal::LocalOwner => Ok(()),
        Principal::Conversation { conversation_id }
            if action.mode == "conversation"
                && action.conversation_id.as_ref() == Some(conversation_id) =>
        {
            Ok(())
        }
        _ => Err(super::forbidden_caller()),
    }
}

pub(super) fn router() -> Router<HttpAppState> {
    Router::new()
        .route("/triggers", get(list_triggers).post(create_trigger))
        .route("/trigger-issues", get(list_trigger_issues))
        .route("/webhooks", post(post_trigger_webhook))
        .route(
            "/triggers/{trigger_id}",
            get(get_trigger)
                .patch(update_trigger)
                .delete(delete_trigger),
        )
}

#[derive(Deserialize)]
struct TriggerListQuery {
    project_path: Option<String>,
}

async fn list_triggers(
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    payload: Result<Query<TriggerListQuery>, QueryRejection>,
) -> ApiResult<Vec<SerializedTrigger>> {
    let query = query_payload(payload)?;
    blocking_json(move || {
        WorkspaceTriggerService::new((*settings).clone(), store.clone()).list_triggers(
            query
                .project_path
                .as_deref()
                .filter(|path| !path.trim().is_empty()),
        )
    })
    .await
}

/// Definitions that cannot run (unreadable or invalid), which the trigger
/// list cannot show.
async fn list_trigger_issues(
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    payload: Result<Query<TriggerListQuery>, QueryRejection>,
) -> ApiResult<Vec<spark_storage::TriggerIssue>> {
    let query = query_payload(payload)?;
    blocking_json(move || {
        WorkspaceTriggerService::new((*settings).clone(), store.clone()).trigger_issues(
            query
                .project_path
                .as_deref()
                .filter(|path| !path.trim().is_empty()),
        )
    })
    .await
}

async fn create_trigger(
    Extension(principal): Extension<Principal>,
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    State(live_hub): State<Arc<WorkspaceLiveHub>>,
    payload: Result<Json<TriggerCreateRequest>, JsonRejection>,
) -> ApiResult<SerializedTrigger> {
    if matches!(principal, Principal::Run { .. }) {
        return Err(super::forbidden_caller().into());
    }
    let request = json_payload(payload)?;
    let trigger = crate::run_blocking_result(move || {
        if !matches!(principal, Principal::LocalOwner) {
            check_target(
                &principal,
                &normalize_trigger_action_payload(&request.action)?,
            )?;
        }
        WorkspaceTriggerService::new((*settings).clone(), store.clone()).create_trigger(request)
    })
    .await?;
    if let Ok(value) = serde_json::to_value(&trigger) {
        live_hub.publish(trigger_upsert_envelope(&value));
    }
    live_hub.publish_settings_change("workspace", "triggers", None, Value::Null);
    Ok(Json(trigger))
}

/// A trigger is identified by its project plus its id.
#[derive(Deserialize)]
struct TriggerQuery {
    project_path: String,
}

async fn get_trigger(
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    AxumPath(trigger_id): AxumPath<String>,
    payload: Result<Query<TriggerQuery>, QueryRejection>,
) -> ApiResult<SerializedTrigger> {
    let query = query_payload(payload)?;
    blocking_json(move || {
        WorkspaceTriggerService::new((*settings).clone(), store.clone())
            .get_trigger(&query.project_path, &trigger_id)
    })
    .await
}

async fn update_trigger(
    Extension(principal): Extension<Principal>,
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    State(live_hub): State<Arc<WorkspaceLiveHub>>,
    AxumPath(trigger_id): AxumPath<String>,
    query: Result<Query<TriggerQuery>, QueryRejection>,
    payload: Result<Json<TriggerUpdateRequest>, JsonRejection>,
) -> ApiResult<SerializedTrigger> {
    if matches!(principal, Principal::Run { .. }) {
        return Err(super::forbidden_caller().into());
    }
    let query = query_payload(query)?;
    let request = json_payload(payload)?;
    let trigger = crate::run_blocking_result(move || {
        let _edit = TRIGGER_EDITS
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let service = WorkspaceTriggerService::new((*settings).clone(), store.clone());
        if !matches!(principal, Principal::LocalOwner) {
            let current = service
                .get_trigger(&query.project_path, &trigger_id)?
                .action;
            check_target(&principal, &current)?;
            if let Some(patch) = &request.action {
                let action = current.merged_payload(Some(patch));
                check_target(&principal, &normalize_trigger_action_payload(&action)?)?;
            }
        }
        service.update_trigger(&query.project_path, &trigger_id, request)
    })
    .await?;
    if let Ok(value) = serde_json::to_value(&trigger) {
        live_hub.publish(trigger_upsert_envelope(&value));
    }
    live_hub.publish_settings_change("workspace", "triggers", None, Value::Null);
    Ok(Json(trigger))
}

#[derive(Deserialize)]
struct TriggerDeleteQuery {
    project_path: String,
    expected_revision: String,
}

async fn delete_trigger(
    Extension(principal): Extension<Principal>,
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    State(live_hub): State<Arc<WorkspaceLiveHub>>,
    AxumPath(trigger_id): AxumPath<String>,
    payload: Result<Query<TriggerDeleteQuery>, QueryRejection>,
) -> ApiResult<TriggerDeleteResponse> {
    if matches!(principal, Principal::Run { .. }) {
        return Err(super::forbidden_caller().into());
    }
    let query = query_payload(payload)?;
    let deleted = crate::run_blocking_result(move || {
        let _edit = TRIGGER_EDITS
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let service = WorkspaceTriggerService::new((*settings).clone(), store.clone());
        if !matches!(principal, Principal::LocalOwner) {
            check_target(
                &principal,
                &service
                    .get_trigger(&query.project_path, &trigger_id)?
                    .action,
            )?;
        }
        service.delete_trigger(&query.project_path, &trigger_id, &query.expected_revision)
    })
    .await?;
    if let Ok(value) = serde_json::to_value(&deleted) {
        live_hub.publish(trigger_delete_envelope(
            &value,
            Some(deleted.project_path.clone()),
        ));
    }
    live_hub.publish_settings_change("workspace", "triggers", None, Value::Null);
    Ok(Json(deleted))
}

async fn post_trigger_webhook(
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    State(live_hub): State<Arc<WorkspaceLiveHub>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, WorkspaceApiError> {
    let webhook_key = header_value(&headers, "X-Spark-Webhook-Key");
    let webhook_secret = header_value(&headers, "X-Spark-Webhook-Secret");
    let request_id = header_value(&headers, "X-Spark-Webhook-Request-Id");
    if webhook_key.is_empty() || webhook_secret.is_empty() {
        return Ok(webhook_error_response(
            StatusCode::UNAUTHORIZED,
            "Webhook key and secret headers are required.",
        ));
    }
    if !crate::is_json_content_type(&headers) {
        return Ok(crate::unsupported_media_type());
    }
    let value = serde_json::from_slice::<Value>(&body).map_err(|_| {
        WorkspaceError::Validation("Webhook payload must be valid JSON.".to_string())
    })?;
    let payload = value.as_object().cloned().ok_or_else(|| {
        WorkspaceError::Validation("Webhook payload must be a JSON object.".to_string())
    })?;
    let dispatch = crate::run_blocking_result(move || {
        let service = WorkspaceTriggerService::new((*settings).clone(), store.clone());
        service.dispatch_webhook(WebhookHandleRequest {
            webhook_key,
            webhook_secret,
            request_id: (!request_id.is_empty()).then_some(request_id),
            payload,
        })
    })
    .await?;
    publish_trigger_upserts(&live_hub, vec![dispatch.activation]);
    Ok(Json(dispatch.response).into_response())
}

fn header_value(headers: &HeaderMap, name: &'static str) -> String {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .trim()
        .to_string()
}

fn webhook_error_response(status: StatusCode, detail: &str) -> Response {
    (status, Json(json!({ "detail": detail }))).into_response()
}
