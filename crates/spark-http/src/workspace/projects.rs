//! Project registry routes: listing, registration, state, deletion,
//! metadata and directory browsing.

use std::sync::Arc;

use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Query, State};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::Value;
use spark_agent_adapter::AgentTurnBackend;
use spark_common::settings::SparkSettings;
use spark_storage::ConversationStore;
use spark_storage::{DeletedProjectRecord, ProjectRecord};
use spark_workspace::conversations::WorkspaceConversationService;
use spark_workspace::projects::{ProjectRegistrationRequest, ProjectStateUpdate};
use spark_workspace::{BrowseResponse, ProjectMetadata, WorkspaceError, WorkspaceProjectService};

use super::extract::{json_payload, query_payload};
use super::ApiResult;
use crate::live_hub::WorkspaceLiveHub;
use crate::HttpAppState;

pub(super) fn router() -> Router<HttpAppState> {
    Router::new()
        .route("/projects", get(list_projects).delete(delete_project))
        .route("/projects/register", post(register_project))
        .route("/projects/state", patch(update_project_state))
        .route("/projects/metadata", get(project_metadata))
        .route("/projects/browse", get(browse_project_directories))
}

#[derive(Debug, Deserialize)]
struct DeleteProjectQuery {
    project_path: String,
}

#[derive(Debug, Deserialize)]
struct ProjectMetadataQuery {
    directory: String,
}

#[derive(Debug, Deserialize)]
struct BrowseQuery {
    path: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ProjectStateUpdateBody {
    expected_revision: Option<String>,
    project_path: String,
    #[serde(default)]
    is_favorite: Option<Option<bool>>,
    #[serde(default)]
    last_accessed_at: Option<Option<String>>,
    // null clears the open chat, as when it is deleted; absent leaves it.
    #[serde(
        default,
        deserialize_with = "spark_common::settings::deserialize_nullable_patch"
    )]
    active_conversation_id: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "spark_common::settings::deserialize_nullable_patch"
    )]
    execution_profile_id: Option<Option<String>>,
}

async fn list_projects(
    State(settings): State<Arc<SparkSettings>>,
) -> ApiResult<Vec<ProjectRecord>> {
    WorkspaceProjectService::new((*settings).clone())
        .list_projects()
        .map(Json)
        .map_err(Into::into)
}

async fn register_project(
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    State(live_hub): State<Arc<WorkspaceLiveHub>>,
    payload: Result<Json<ProjectRegistrationRequest>, JsonRejection>,
) -> ApiResult<ProjectRecord> {
    let request = json_payload(payload)?;
    let changes_settings = request.execution_profile_id.is_some();
    let record =
        WorkspaceProjectService::new((*settings).clone()).register_project(&store, request)?;
    if changes_settings {
        live_hub.publish_settings_change(
            "project",
            "execution",
            Some(record.project_path.clone()),
            Value::Null,
        );
    }
    Ok(Json(record))
}

async fn update_project_state(
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    State(live_hub): State<Arc<WorkspaceLiveHub>>,
    payload: Result<Json<ProjectStateUpdateBody>, JsonRejection>,
) -> ApiResult<ProjectRecord> {
    let request = json_payload(payload)?;
    let is_favorite = request.is_favorite.map(|value| value.unwrap_or(false));
    let changes_settings = request.execution_profile_id.is_some();
    let record = WorkspaceProjectService::new((*settings).clone()).update_project_state(
        &store,
        ProjectStateUpdate {
            expected_revision: request.expected_revision,
            project_path: request.project_path,
            last_accessed_at: request.last_accessed_at,
            is_favorite,
            active_conversation_id: request.active_conversation_id,
            execution_profile_id: request.execution_profile_id,
        },
    )?;
    if changes_settings {
        live_hub.publish_settings_change(
            "project",
            "execution",
            Some(record.project_path.clone()),
            Value::Null,
        );
    }
    Ok(Json(record))
}

async fn delete_project(
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    State(agent_turn_backend): State<Arc<dyn AgentTurnBackend>>,
    payload: Result<Query<DeleteProjectQuery>, QueryRejection>,
) -> ApiResult<DeletedProjectRecordWithStatus> {
    let query = query_payload(payload)?;
    let conversations = WorkspaceConversationService::new_with_agent_turn_backend(
        (*settings).clone(),
        store,
        agent_turn_backend,
    );
    let deleted = tokio::task::spawn_blocking(move || {
        WorkspaceProjectService::new((*settings).clone())
            .delete_project(&conversations, &query.project_path)
    })
    .await
    .map_err(|error| WorkspaceError::Internal(format!("project deletion failed: {error}")))??;
    Ok(Json(DeletedProjectRecordWithStatus::from(deleted)))
}

async fn project_metadata(
    State(settings): State<Arc<SparkSettings>>,
    payload: Result<Query<ProjectMetadataQuery>, QueryRejection>,
) -> ApiResult<ProjectMetadata> {
    let query = query_payload(payload)?;
    WorkspaceProjectService::new((*settings).clone())
        .project_metadata(&query.directory)
        .map(Json)
        .map_err(Into::into)
}

async fn browse_project_directories(
    State(settings): State<Arc<SparkSettings>>,
    payload: Result<Query<BrowseQuery>, QueryRejection>,
) -> ApiResult<BrowseResponse> {
    let query = query_payload(payload)?;
    WorkspaceProjectService::new((*settings).clone())
        .browse_project_directories(query.path.as_deref())
        .map(Json)
        .map_err(Into::into)
}

#[derive(Debug, serde::Serialize)]
struct DeletedProjectRecordWithStatus {
    status: &'static str,
    project_id: String,
    project_path: String,
    display_name: String,
}

impl From<DeletedProjectRecord> for DeletedProjectRecordWithStatus {
    fn from(value: DeletedProjectRecord) -> Self {
        Self {
            status: "deleted",
            project_id: value.project_id,
            project_path: value.project_path,
            display_name: value.display_name,
        }
    }
}
