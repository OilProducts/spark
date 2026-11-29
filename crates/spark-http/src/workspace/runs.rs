//! Run routes: flow run requests from conversations, and launching,
//! retrying and continuing workspace runs, each followed live.

use std::collections::BTreeSet;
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
use spark_workspace::live::{latest_run_sequence, mutation_ack_wire};
use spark_workspace::WorkspaceError;

use super::extract::{json_payload, raw_json_object, raw_json_payload, typed_json_object};
use super::{conversation_service, ApiResult};
use crate::live_hub::WorkspaceLiveHub;
use crate::run_events::{collect_run_ids_from_value, publish_live_run_after};
use crate::state::RunEventObserverHandle;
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
    State(run_event_observer): State<RunEventObserverHandle>,
    State(live_hub): State<Arc<WorkspaceLiveHub>>,
    AxumPath(conversation_handle): AxumPath<String>,
    payload: Result<Json<FlowRunRequestCreateByHandleRequest>, JsonRejection>,
) -> ApiResult<Value> {
    let request = json_payload(payload)?;
    let payload = conversation_service(
        &settings,
        &store,
        &runtime_handler_runner_factory,
        &agent_turn_backend,
        &run_event_observer,
    )
    .create_flow_run_request_by_handle(&conversation_handle, request)?;
    publish_run_ids_from_value(&settings, &live_hub, &payload);
    Ok(Json(payload))
}

async fn review_flow_run_request(
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    State(runtime_handler_runner_factory): State<attractor_api::RuntimeHandlerRunnerFactory>,
    State(agent_turn_backend): State<Arc<dyn AgentTurnBackend>>,
    State(run_event_observer): State<RunEventObserverHandle>,
    State(live_hub): State<Arc<WorkspaceLiveHub>>,
    AxumPath((conversation_id, request_id)): AxumPath<(String, String)>,
    payload: Result<Json<FlowRunRequestReviewRequest>, JsonRejection>,
) -> ApiResult<Value> {
    let request = json_payload(payload)?;
    let service = conversation_service(
        &settings,
        &store,
        &runtime_handler_runner_factory,
        &agent_turn_backend,
        &run_event_observer,
    );
    let ack = service.review_flow_run_request(&conversation_id, &request_id, request)?;
    let ack = mutation_ack_wire(&service, ack)?;
    // Runs the review launched follow from its changed artifact rows.
    publish_run_ids_from_value(&settings, &live_hub, &ack["changes"]);
    Ok(Json(ack))
}

async fn launch_workspace_run(
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    State(runtime_handler_runner_factory): State<attractor_api::RuntimeHandlerRunnerFactory>,
    State(agent_turn_backend): State<Arc<dyn AgentTurnBackend>>,
    State(run_event_observer): State<RunEventObserverHandle>,
    State(live_hub): State<Arc<WorkspaceLiveHub>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, WorkspaceApiError> {
    let object = raw_json_object(&headers, &body)?;
    // Only an admitted delegation fixes a run's ID; even a null one is refused.
    if object.contains_key("run_id") {
        return Err(WorkspaceError::Validation("run_id is not accepted here.".into()).into());
    }
    let request: RunLaunchRequest = typed_json_object(object)?;
    let payload = conversation_service(
        &settings,
        &store,
        &runtime_handler_runner_factory,
        &agent_turn_backend,
        &run_event_observer,
    )
    .launch_workspace_run(request)?;
    publish_run_ids_from_value(&settings, &live_hub, &payload);
    Ok(Json(payload).into_response())
}

async fn retry_workspace_run(
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    State(runtime_handler_runner_factory): State<attractor_api::RuntimeHandlerRunnerFactory>,
    State(agent_turn_backend): State<Arc<dyn AgentTurnBackend>>,
    State(run_event_observer): State<RunEventObserverHandle>,
    State(live_hub): State<Arc<WorkspaceLiveHub>>,
    AxumPath(run_id): AxumPath<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, WorkspaceApiError> {
    let request: RunRetryRequest = raw_json_payload(&headers, &body)?;
    let before_sequence = latest_run_sequence(&settings, &run_id).ok().flatten();
    let payload = conversation_service(
        &settings,
        &store,
        &runtime_handler_runner_factory,
        &agent_turn_backend,
        &run_event_observer,
    )
    .retry_workspace_run(&run_id, request)?;
    publish_live_run_after(&settings, &live_hub, &run_id, before_sequence);
    publish_run_ids_from_value_except(&settings, &live_hub, &payload, Some(&run_id));
    Ok(Json(payload).into_response())
}

async fn continue_workspace_run(
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    State(runtime_handler_runner_factory): State<attractor_api::RuntimeHandlerRunnerFactory>,
    State(agent_turn_backend): State<Arc<dyn AgentTurnBackend>>,
    State(run_event_observer): State<RunEventObserverHandle>,
    State(live_hub): State<Arc<WorkspaceLiveHub>>,
    AxumPath(run_id): AxumPath<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, WorkspaceApiError> {
    let request: RunContinueRequest = raw_json_payload(&headers, &body)?;
    let before_sequence = latest_run_sequence(&settings, &run_id).ok().flatten();
    let payload = conversation_service(
        &settings,
        &store,
        &runtime_handler_runner_factory,
        &agent_turn_backend,
        &run_event_observer,
    )
    .continue_workspace_run(&run_id, request)?;
    publish_live_run_after(&settings, &live_hub, &run_id, before_sequence);
    publish_run_ids_from_value_except(&settings, &live_hub, &payload, Some(&run_id));
    Ok(Json(payload).into_response())
}

fn publish_run_ids_from_value(
    settings: &SparkSettings,
    live_hub: &WorkspaceLiveHub,
    value: &Value,
) {
    publish_run_ids_from_value_except(settings, live_hub, value, None);
}

fn publish_run_ids_from_value_except(
    settings: &SparkSettings,
    live_hub: &WorkspaceLiveHub,
    value: &Value,
    skip_run_id: Option<&str>,
) {
    let mut run_ids = BTreeSet::new();
    collect_run_ids_from_value(value, &mut run_ids);
    for run_id in run_ids {
        if Some(run_id.as_str()) == skip_run_id {
            continue;
        }
        publish_live_run_after(settings, live_hub, &run_id, None);
    }
}
