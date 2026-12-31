//! Harness and model routes: chat model discovery, ACP sign-in and
//! Antigravity usage.

use std::sync::Arc;

use crate::Principal;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Query, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use spark_common::settings::SparkSettings;
use spark_workspace::live::LiveEnvelope;
use spark_workspace::{WorkspaceError, WorkspaceProjectService};

use super::extract::{json_payload, query_payload};
use super::ApiResult;
use crate::live_hub::WorkspaceLiveHub;
use crate::{HttpAppState, WorkspaceApiError};

pub(super) fn router() -> Router<HttpAppState> {
    Router::new()
        .route("/antigravity/usage", get(antigravity_usage))
        .route("/projects/chat-models", get(project_chat_models))
        .route(
            "/projects/acp-sign-in",
            post(project_acp_sign_in).delete(cancel_project_acp_sign_in),
        )
}

#[derive(Debug, Deserialize)]
struct ChatModelsQuery {
    project_path: Option<String>,
    /// Checks every harness again instead of reusing earlier checks.
    #[serde(default)]
    refresh: bool,
}

async fn project_chat_models(
    State(settings): State<Arc<SparkSettings>>,
    State(live_hub): State<Arc<WorkspaceLiveHub>>,
    payload: Result<Query<ChatModelsQuery>, QueryRejection>,
) -> ApiResult<Value> {
    let query = query_payload(payload)?;
    // Each background harness check that ends tells clients to list again.
    let finished: spark_workspace::models::CheckFinished = Arc::new(move |provider: &str| {
        live_hub.publish(LiveEnvelope {
            event_type: "harness.checked".into(),
            project_path: None,
            resource: spark_workspace::LiveResource {
                kind: "settings".into(),
                id: Some("harnesses".into()),
            },
            cursor: None,
            reason: None,
            payload: serde_json::json!({"provider": provider}),
        });
    });
    let models = tokio::task::spawn_blocking(move || {
        WorkspaceProjectService::new((*settings).clone()).chat_models(
            query.project_path.as_deref(),
            query.refresh,
            &finished,
        )
    })
    .await
    .map_err(|error| {
        WorkspaceApiError(WorkspaceError::Internal(format!(
            "model discovery task failed: {error}"
        )))
    })??;
    Ok(Json(models))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AcpSignInRequest {
    project_path: Option<String>,
    harness_id: String,
    method_id: String,
}

/// Waits while the user finishes the harness's sign-in.
async fn project_acp_sign_in(
    Extension(principal): Extension<Principal>,
    State(settings): State<Arc<SparkSettings>>,
    payload: Result<Json<AcpSignInRequest>, JsonRejection>,
) -> ApiResult<Value> {
    principal.reject_agent()?;
    let request = json_payload(payload)?;
    let result = tokio::task::spawn_blocking(move || {
        WorkspaceProjectService::new((*settings).clone()).acp_sign_in(
            request.project_path.as_deref(),
            &request.harness_id,
            &request.method_id,
        )
    })
    .await
    .map_err(|error| {
        WorkspaceApiError(WorkspaceError::Internal(format!(
            "ACP sign-in task failed: {error}"
        )))
    })??;
    Ok(Json(result))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AcpSignInCancelQuery {
    harness_id: String,
}

/// Stops the harness's sign-in in progress, if any.
async fn cancel_project_acp_sign_in(
    Extension(principal): Extension<Principal>,
    payload: Result<Query<AcpSignInCancelQuery>, QueryRejection>,
) -> ApiResult<Value> {
    principal.reject_agent()?;
    let request = query_payload(payload)?;
    let cancelled = spark_agent_adapter::acp::cancel_sign_in(&request.harness_id);
    Ok(Json(json!({ "cancelled": cancelled })))
}

async fn antigravity_usage(
    State(state): State<HttpAppState>,
) -> Result<Response, WorkspaceApiError> {
    let result = tokio::task::spawn_blocking(move || {
        spark_workspace::models::antigravity_usage(&state.settings)
    })
    .await
    .map_err(|_| WorkspaceError::Internal("Antigravity usage task failed.".into()))??;
    let body = match result {
        Some((name, windows)) => json!({ "registered": true, "name": name, "windows": windows }),
        None => json!({ "registered": false, "windows": [] }),
    };
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(body)).into_response())
}
