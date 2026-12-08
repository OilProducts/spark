//! Run routes: flow run requests from conversations, and launching,
//! retrying and continuing workspace runs.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path as AxumPath, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::Value;
use spark_agent_adapter::AgentTurnBackend;
use spark_common::settings::SparkSettings;
use spark_storage::ConversationStore;
use spark_workspace::conversations::{
    FlowRunRequestCreateByHandleRequest, FlowRunRequestReviewRequest, RunContinueRequest,
    RunLaunchRequest, RunRetryRequest,
};
use spark_workspace::live::mutation_ack_wire;
use spark_workspace::WorkspaceError;

use super::extract::{json_payload, raw_json_object, raw_json_payload, typed_json_object};
use super::{blocking_json, conversation_service, ApiResult};
use crate::{HttpAppState, WorkspaceApiError};

pub(super) fn router() -> Router<HttpAppState> {
    Router::new()
        .route(
            "/conversations/by-handle/{conversation_handle}/flow-run-requests",
            post(create_flow_run_request_by_handle),
        )
        .route(
            "/conversations/{conversation_id}/flow-run-requests/{request_id}/review",
            post(review_flow_run_request),
        )
        .route("/runs/launch", post(launch_workspace_run))
        .route("/runs/{run_id}/retry", post(retry_workspace_run))
        .route("/runs/{run_id}/continue", post(continue_workspace_run))
}

async fn create_flow_run_request_by_handle(
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    State(runtime_handler_runner_factory): State<attractor_api::RuntimeHandlerRunnerFactory>,
    State(agent_turn_backend): State<Arc<dyn AgentTurnBackend>>,
    AxumPath(conversation_handle): AxumPath<String>,
    payload: Result<Json<FlowRunRequestCreateByHandleRequest>, JsonRejection>,
) -> ApiResult<Value> {
    let request = json_payload(payload)?;
    blocking_json(move || {
        conversation_service(
            &settings,
            &store,
            &runtime_handler_runner_factory,
            &agent_turn_backend,
        )
        .create_flow_run_request_by_handle(&conversation_handle, request)
    })
    .await
}

async fn review_flow_run_request(
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    State(runtime_handler_runner_factory): State<attractor_api::RuntimeHandlerRunnerFactory>,
    State(agent_turn_backend): State<Arc<dyn AgentTurnBackend>>,
    AxumPath((conversation_id, request_id)): AxumPath<(String, String)>,
    payload: Result<Json<FlowRunRequestReviewRequest>, JsonRejection>,
) -> ApiResult<Value> {
    let request = json_payload(payload)?;
    blocking_json(move || {
        let service = conversation_service(
            &settings,
            &store,
            &runtime_handler_runner_factory,
            &agent_turn_backend,
        );
        let ack = service.review_flow_run_request(&conversation_id, &request_id, request)?;
        mutation_ack_wire(&service, ack)
    })
    .await
}

async fn launch_workspace_run(
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    State(runtime_handler_runner_factory): State<attractor_api::RuntimeHandlerRunnerFactory>,
    State(agent_turn_backend): State<Arc<dyn AgentTurnBackend>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, WorkspaceApiError> {
    let object = raw_json_object(&headers, &body)?;
    // Only an admitted delegation fixes a run's ID; even a null one is refused.
    if object.contains_key("run_id") {
        return Err(WorkspaceError::Validation("run_id is not accepted here.".into()).into());
    }
    let request: RunLaunchRequest = typed_json_object(object)?;
    let payload = crate::run_blocking_result(move || {
        conversation_service(
            &settings,
            &store,
            &runtime_handler_runner_factory,
            &agent_turn_backend,
        )
        .launch_workspace_run(request)
    })
    .await?;
    Ok(Json(payload).into_response())
}

async fn retry_workspace_run(
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    State(runtime_handler_runner_factory): State<attractor_api::RuntimeHandlerRunnerFactory>,
    State(agent_turn_backend): State<Arc<dyn AgentTurnBackend>>,
    AxumPath(run_id): AxumPath<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, WorkspaceApiError> {
    let request: RunRetryRequest = raw_json_payload(&headers, &body)?;
    let payload = crate::run_blocking_result(move || {
        conversation_service(
            &settings,
            &store,
            &runtime_handler_runner_factory,
            &agent_turn_backend,
        )
        .retry_workspace_run(&run_id, request)
    })
    .await?;
    Ok(Json(payload).into_response())
}

async fn continue_workspace_run(
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    State(runtime_handler_runner_factory): State<attractor_api::RuntimeHandlerRunnerFactory>,
    State(agent_turn_backend): State<Arc<dyn AgentTurnBackend>>,
    AxumPath(run_id): AxumPath<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, WorkspaceApiError> {
    let request: RunContinueRequest = raw_json_payload(&headers, &body)?;
    let payload = crate::run_blocking_result(move || {
        conversation_service(
            &settings,
            &store,
            &runtime_handler_runner_factory,
            &agent_turn_backend,
        )
        .continue_workspace_run(&run_id, request)
    })
    .await?;
    Ok(Json(payload).into_response())
}
