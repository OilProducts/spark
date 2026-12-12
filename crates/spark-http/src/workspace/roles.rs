//! Role routes: roles, their definition files and memory, and role controls.

use std::sync::Arc;

use axum::extract::rejection::QueryRejection;
use axum::extract::{Path as AxumPath, Query, State};
use axum::routing::{get, post};
use axum::{Extension, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use spark_common::settings::SparkSettings;
use spark_storage::ConversationStore;
use spark_workspace::WorkspaceError;

use super::extract::{query_payload, ProjectConversationsQuery};
use super::{blocking_json, ApiResult};
use crate::{HttpAppState, Principal};

pub(super) fn router() -> Router<HttpAppState> {
    Router::new()
        .route("/roles", get(list_roles))
        .route("/roles/{name}/{control}", post(control_role))
        .route("/roles/{name}/file", get(get_role_file))
        .route("/roles/{name}/memory", get(get_role_memory))
        .route("/definitions", get(list_definitions))
}

async fn list_roles(
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    payload: Result<Query<ProjectConversationsQuery>, QueryRejection>,
) -> ApiResult<Value> {
    let query = query_payload(payload)?;
    blocking_json(move || {
        let roles =
            spark_workspace::roles::WorkspaceRoleService::new((*settings).clone(), store.clone())
                .list(&query.project_path)?;
        Ok(json!({ "roles": roles }))
    })
    .await
}

#[derive(Debug, Deserialize)]
struct DefinitionsQuery {
    project_path: String,
    file: Option<String>,
}

fn definition_service(
    settings: &SparkSettings,
    store: &Arc<ConversationStore>,
) -> spark_workspace::definitions::WorkspaceDefinitionService {
    spark_workspace::definitions::WorkspaceDefinitionService::new(settings.clone(), store.clone())
}

async fn list_definitions(
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    payload: Result<Query<DefinitionsQuery>, QueryRejection>,
) -> ApiResult<Value> {
    let query = query_payload(payload)?;
    blocking_json(move || definition_service(&settings, &store).list(&query.project_path)).await
}

async fn get_role_file(
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    AxumPath(name): AxumPath<String>,
    payload: Result<Query<DefinitionsQuery>, QueryRejection>,
) -> ApiResult<spark_workspace::definitions::RoleFileDetail> {
    let query = query_payload(payload)?;
    blocking_json(move || {
        definition_service(&settings, &store).role_file(&query.project_path, &name)
    })
    .await
}

async fn get_role_memory(
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    AxumPath(name): AxumPath<String>,
    payload: Result<Query<DefinitionsQuery>, QueryRejection>,
) -> ApiResult<Value> {
    let query = query_payload(payload)?;
    blocking_json(move || {
        definition_service(&settings, &store).memory(
            &query.project_path,
            &name,
            query.file.as_deref(),
        )
    })
    .await
}

async fn control_role(
    Extension(principal): Extension<Principal>,
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    AxumPath((name, control)): AxumPath<(String, String)>,
    query: Result<Query<ProjectConversationsQuery>, QueryRejection>,
) -> ApiResult<spark_workspace::roles::RoleRecord> {
    let query = query_payload(query)?;
    blocking_json(move || {
        let service =
            spark_workspace::roles::WorkspaceRoleService::new((*settings).clone(), store.clone())
                .with_agent(principal.agent_id());
        let project = query.project_path.as_str();
        match control.as_str() {
            "start" => service.start(project, &name),
            "stop" => service.stop(project, &name),
            _ => Err(WorkspaceError::NotFound("Unknown role control".into())),
        }
    })
    .await
}
