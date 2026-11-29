//! Flow and playbook routes: the definitions a project can run.

use std::sync::Arc;

use axum::extract::rejection::QueryRejection;
use axum::extract::{Path as AxumPath, Query, State};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use spark_common::settings::SparkSettings;
use spark_workspace::{WorkspaceError, WorkspaceFlowService, WorkspaceFlowSummary};

use super::extract::optional_query_payload;
use super::ApiResult;
use crate::{HttpAppState, WorkspaceApiError};

pub(super) fn router() -> Router<HttpAppState> {
    Router::new()
        .route("/playbooks", get(list_playbooks))
        .route("/playbooks/{name}", get(get_playbook))
        .route("/flows", get(list_workspace_flows))
        .route("/flows/{*flow_path}", get(get_workspace_flow_dispatch))
}

#[derive(Debug, Default, Deserialize)]
struct FlowSurfaceQuery {
    project_path: Option<String>,
}

async fn list_workspace_flows(
    State(settings): State<Arc<SparkSettings>>,
    payload: Result<Query<FlowSurfaceQuery>, QueryRejection>,
) -> ApiResult<Vec<WorkspaceFlowSummary>> {
    let query = optional_query_payload(payload)?;
    WorkspaceFlowService::new((*settings).clone())
        .list_flows(query.project_path.as_deref())
        .map(Json)
        .map_err(Into::into)
}

async fn get_workspace_flow_dispatch(
    State(settings): State<Arc<SparkSettings>>,
    AxumPath(flow_path): AxumPath<String>,
    payload: Result<Query<FlowSurfaceQuery>, QueryRejection>,
) -> Result<Response, WorkspaceApiError> {
    let query = optional_query_payload(payload)?;
    let flow_path = flow_path.trim_start_matches('/');
    let service = WorkspaceFlowService::new((*settings).clone());
    if let Some(flow_name) = flow_path.strip_suffix("/files") {
        let files = service.flow_files(flow_name, query.project_path.as_deref())?;
        return Ok(Json(files).into_response());
    }
    if let Some(flow_name) = flow_path.strip_suffix("/validate") {
        let payload = service.validate_flow(flow_name, query.project_path.as_deref())?;
        return Ok(Json(payload).into_response());
    }
    if flow_path.is_empty() {
        return Err(WorkspaceError::NotFound("Not Found".to_string()).into());
    }
    let flow = service.describe_flow(flow_path, query.project_path.as_deref())?;
    Ok(Json(flow).into_response())
}

async fn list_playbooks(
    State(settings): State<Arc<SparkSettings>>,
    payload: Result<Query<FlowSurfaceQuery>, QueryRejection>,
) -> ApiResult<Vec<spark_workspace::playbooks::Playbook>> {
    let query = optional_query_payload(payload)?;
    Ok(Json(spark_workspace::playbooks::list(
        &settings,
        query.project_path.as_deref(),
    )?))
}
async fn get_playbook(
    State(settings): State<Arc<SparkSettings>>,
    AxumPath(name): AxumPath<String>,
    payload: Result<Query<FlowSurfaceQuery>, QueryRejection>,
) -> ApiResult<spark_workspace::playbooks::Playbook> {
    let query = optional_query_payload(payload)?;
    Ok(Json(spark_workspace::playbooks::get(
        &settings,
        query.project_path.as_deref(),
        &name,
    )?))
}
