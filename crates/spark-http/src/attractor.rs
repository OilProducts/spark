//! The `/attractor` surface: requests forwarded to the Attractor runtime,
//! with live updates for the runs a mutation touched.

use std::collections::BTreeSet;

use axum::body::Bytes;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use spark_common::settings::SparkSettings;
use spark_workspace::live::{
    empty_page_wire, latest_run_sequence, read_conversation_page, ConversationReadOutcome,
    DEFAULT_PAGE_LIMIT, MAX_PAGE_LIMIT,
};
use spark_workspace::WorkspaceError;

use crate::app::product_fallback;
use crate::is_json_content_type;
use crate::live_hub::WorkspaceLiveHub;
use crate::run_events::{collect_run_ids_from_value, publish_live_run_after};
use crate::state::HttpAppState;

/// Matches the retired `/attractor/pipelines/{id}/events` SSE endpoint and
/// repeated-prefix/slash aliases that `attractor_api` would collapse onto it.
fn is_retired_attractor_events_path(path: &str) -> bool {
    let mut segments = path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .peekable();
    while segments.next_if_eq(&"attractor").is_some() {}
    let mut saw_pipelines = false;
    while segments.next_if_eq(&"pipelines").is_some() {
        saw_pipelines = true;
    }
    saw_pipelines
        && segments.next().is_some()
        && segments.next() == Some("events")
        && segments.next().is_none()
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct ExecutionTranscriptQuery {
    pub limit: Option<String>,
    pub before: Option<String>,
}

fn parse_execution_identity(identity: &str) -> Option<(u64, u64)> {
    let (stage, attempt) = identity.split_once('-')?;
    if stage.is_empty()
        || attempt.is_empty()
        || !stage.bytes().all(|byte| byte.is_ascii_digit())
        || !attempt.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    Some((stage.parse().ok()?, attempt.parse().ok()?))
}

fn parse_page_limit(limit: Option<&str>) -> Result<usize, String> {
    let Some(raw) = limit.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(DEFAULT_PAGE_LIMIT);
    };
    let parsed = raw
        .parse::<usize>()
        .map_err(|_| "limit must be a positive integer.".to_string())?;
    if parsed == 0 || parsed > MAX_PAGE_LIMIT {
        return Err(format!("limit must be between 1 and {MAX_PAGE_LIMIT}."));
    }
    Ok(parsed)
}

pub(crate) async fn get_pipeline_execution_transcript(
    State(state): State<HttpAppState>,
    AxumPath((pipeline_id, node_id, identity)): AxumPath<(String, String, String)>,
    query: Result<Query<ExecutionTranscriptQuery>, QueryRejection>,
) -> Response {
    let Some((stage_index, attempt)) = parse_execution_identity(&identity) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "detail": "Not Found" })),
        )
            .into_response();
    };
    if pipeline_id.trim().is_empty() || node_id.trim().is_empty() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "detail": "Not Found" })),
        )
            .into_response();
    }
    let query = match query {
        Ok(Query(query)) => query,
        Err(error) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "detail": error.body_text() })),
            )
                .into_response();
        }
    };
    let limit = match parse_page_limit(query.limit.as_deref()) {
        Ok(limit) => limit,
        Err(detail) => {
            return (StatusCode::BAD_REQUEST, Json(json!({ "detail": detail }))).into_response();
        }
    };
    let before = query
        .before
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let settings = state.settings.clone();
    let conversation_store = state.conversation_store.clone();
    let result = tokio::task::spawn_blocking(move || {
        let run_store = attractor_api::RunStore::for_settings(&settings);
        let meta = match run_store.read_run_meta(&pipeline_id) {
            Ok(Some(meta)) => meta,
            Ok(None) => return Err((StatusCode::NOT_FOUND, "Unknown pipeline".to_string())),
            Err(error) => return Err((StatusCode::INTERNAL_SERVER_ERROR, error.to_string())),
        };
        let Some(record) = meta.record else {
            return Err((StatusCode::NOT_FOUND, "Unknown pipeline".to_string()));
        };
        let raw_project_path = if record.project_path.trim().is_empty() {
            record.working_directory.as_str()
        } else {
            record.project_path.as_str()
        };
        let project_path = spark_storage::ConversationRepository::new(conversation_store.clone())
            .project_paths(raw_project_path)
            .map(|paths| paths.project_path)
            .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?;
        let conversation_id =
            attractor_api::execution_conversation_id(&pipeline_id, &node_id, stage_index, attempt);
        let outcome = match read_conversation_page(
            &settings,
            &conversation_store,
            &conversation_id,
            &project_path,
            limit,
            before.as_deref(),
        ) {
            Ok(outcome) => outcome,
            Err(WorkspaceError::NotFound(_)) => {
                let database = conversation_store.database();
                let watermark = database
                    .read(|read| Ok(read.watermark()))
                    .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?;
                ConversationReadOutcome::Rows(empty_page_wire(
                    database.generation(),
                    &conversation_id,
                    watermark,
                ))
            }
            Err(WorkspaceError::Validation(detail)) => {
                return Err((StatusCode::BAD_REQUEST, detail));
            }
            Err(error) => {
                return Err((StatusCode::INTERNAL_SERVER_ERROR, error.to_string()));
            }
        };
        match outcome {
            ConversationReadOutcome::Rows(mut page) => {
                if let Some(object) = page.as_object_mut() {
                    object.insert("run_id".to_string(), json!(pipeline_id));
                    object.insert("node_id".to_string(), json!(node_id));
                    object.insert("stage_index".to_string(), json!(stage_index));
                    object.insert("attempt".to_string(), json!(attempt));
                    object.insert("project_path".to_string(), json!(project_path));
                }
                Ok((StatusCode::OK, page))
            }
            ConversationReadOutcome::Reset(reset) => Ok((StatusCode::CONFLICT, reset)),
        }
    })
    .await;
    match result {
        Ok(Ok((status, body))) => (status, Json(body)).into_response(),
        Ok(Err((status, detail))) => (status, Json(json!({ "detail": detail }))).into_response(),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "detail": format!("execution transcript read task failed: {error}") })),
        )
            .into_response(),
    }
}

pub(crate) async fn attractor_dispatch(
    State(state): State<HttpAppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if is_retired_attractor_events_path(uri.path()) {
        return product_fallback().await.into_response();
    }
    let settings = state.settings.clone();
    let live_hub = state.live_hub.clone();
    let path = uri
        .path_and_query()
        .map(|value| value.as_str())
        .unwrap_or_else(|| uri.path());
    let path_run_id = is_mutating_method(&method)
        .then(|| pipeline_id_from_attractor_path(path))
        .flatten();
    let path_run_sequence = path_run_id
        .as_deref()
        .and_then(|run_id| latest_run_sequence(&settings, run_id).ok().flatten());
    let body = String::from_utf8_lossy(&body);
    let response = attractor_api::handle_attractor_request_with_options(
        method.as_str(),
        path,
        &body,
        is_json_content_type(&headers),
        (*settings).clone(),
        state.runtime_handler_runner_factory.clone(),
        state.run_event_observer.0.clone(),
    );
    if is_mutating_method(&method) && response.status_code < 400 {
        publish_attractor_live_updates(
            &settings,
            &live_hub,
            path_run_id.as_deref(),
            path_run_sequence,
            &response.body,
        );
    }
    if let Some((disposition, content)) = response.download {
        return (
            [
                (header::CONTENT_TYPE, response.content_type),
                (header::CONTENT_DISPOSITION, disposition),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
            ],
            content,
        )
            .into_response();
    }
    let content_type = response.content_type.clone();
    let status =
        StatusCode::from_u16(response.status_code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut response = if content_type.starts_with("application/json") {
        (status, Json(response.body)).into_response()
    } else {
        let body = response
            .body
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| response.body.to_string());
        (status, body).into_response()
    };
    if let Ok(content_type) = HeaderValue::from_str(&content_type) {
        response
            .headers_mut()
            .insert(header::CONTENT_TYPE, content_type);
    }
    response
}

fn publish_attractor_live_updates(
    settings: &SparkSettings,
    live_hub: &WorkspaceLiveHub,
    path_run_id: Option<&str>,
    path_run_sequence: Option<u64>,
    body: &Value,
) {
    let mut run_ids = BTreeSet::new();
    if let Some(run_id) = path_run_id {
        run_ids.insert(run_id.to_string());
    }
    collect_run_ids_from_value(body, &mut run_ids);
    for run_id in run_ids {
        let before_sequence = if Some(run_id.as_str()) == path_run_id {
            path_run_sequence
        } else {
            None
        };
        publish_live_run_after(settings, live_hub, &run_id, before_sequence);
    }
}

fn pipeline_id_from_attractor_path(path: &str) -> Option<String> {
    let path = path.split('?').next().unwrap_or(path);
    let rest = path.strip_prefix("/attractor/pipelines/")?;
    let pipeline_id = rest.split('/').next().unwrap_or_default().trim();
    (!pipeline_id.is_empty()).then(|| pipeline_id.to_string())
}

fn is_mutating_method(method: &Method) -> bool {
    matches!(
        *method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    )
}
