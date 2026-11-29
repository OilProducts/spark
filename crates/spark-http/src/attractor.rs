//! The `/attractor` surface: requests forwarded to the Attractor runtime,
//! with live updates for the runs a mutation touched.

use std::collections::BTreeSet;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::Value;
use spark_common::settings::SparkSettings;
use spark_workspace::live::latest_run_sequence;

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
