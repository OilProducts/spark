//! Settings routes: scoped reads, section updates and validation, and the
//! Attractor profile resources that write through them.

use std::sync::Arc;

use axum::extract::rejection::JsonRejection;
use axum::extract::{Query, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use spark_common::settings::SparkSettings;
use spark_storage::ConversationStore;
use spark_workspace::conversations::WorkspaceConversationService;
use spark_workspace::{workspace_settings, WorkspaceError};

use super::conversations::resolve_conversation_handle;
use super::extract::json_body;
use super::ApiResult;
use crate::live_hub::WorkspaceLiveHub;
use crate::HttpAppState;

pub(super) fn router() -> Router<HttpAppState> {
    Router::new()
        .route("/settings", get(settings).patch(patch_settings))
        .route("/settings/validate", post(validate_settings_update))
}

#[derive(Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SettingsQuery {
    client_id: Option<String>,
    project_path: Option<String>,
    conversation_id: Option<String>,
    conversation_handle: Option<String>,
}

async fn settings(
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    Query(query): Query<SettingsQuery>,
) -> ApiResult<Value> {
    if let Some(id) = query.client_id {
        if query.project_path.is_some()
            || query.conversation_id.is_some()
            || query.conversation_handle.is_some()
        {
            return Err(WorkspaceError::Validation(
                "Client scope cannot be combined with project or conversation scope.".into(),
            )
            .into());
        }
        return spark_workspace::settings::client_settings(&settings, &id)
            .map(Json)
            .map_err(Into::into);
    }
    // A handle names one conversation in one project on its own.
    if query.conversation_handle.is_some()
        && (query.conversation_id.is_some() || query.project_path.is_some())
    {
        return Err(WorkspaceError::Validation(
            "conversation_handle cannot be combined with conversation_id or project_path.".into(),
        )
        .into());
    }
    if let Some(handle) = query.conversation_handle {
        let view = tokio::task::spawn_blocking(move || {
            let matched = resolve_conversation_handle(&store, &handle)?;
            WorkspaceConversationService::new((*settings).clone(), store)
                .conversation_settings_view(&matched.conversation_id, &matched.project_path)
        })
        .await
        .map_err(|error| {
            WorkspaceError::Internal(format!("conversation settings task failed: {error}"))
        })??;
        return Ok(Json(view));
    }
    match (query.project_path, query.conversation_id) {
        (project_path, Some(id)) => {
            WorkspaceConversationService::new((*settings).clone(), store.clone())
                .conversation_settings_view(&id, project_path.as_deref().unwrap_or_default())
        }
        (Some(path), None) => {
            spark_workspace::settings::project_model_settings_view(&settings, &path)
        }
        (None, None) => workspace_settings(&settings),
    }
    .map(Json)
    .map_err(Into::into)
}

async fn patch_settings(
    State(settings): State<Arc<SparkSettings>>,
    State(live_hub): State<Arc<WorkspaceLiveHub>>,
    payload: Result<Json<spark_workspace::settings::WorkspaceSettingsUpdate>, JsonRejection>,
) -> ApiResult<Value> {
    let request = json_body(payload, settings_update_detail)?;
    let (scope, section, project_path) = match &request.section {
        spark_workspace::settings::WorkspaceSettingsSection::Providers(_) => {
            ("workspace", "providers", None)
        }
        spark_workspace::settings::WorkspaceSettingsSection::Agents(_)
        | spark_workspace::settings::WorkspaceSettingsSection::AcpHarness { .. } => {
            ("workspace", "agents", None)
        }
        spark_workspace::settings::WorkspaceSettingsSection::Connections(_) => {
            ("workspace", "connections", None)
        }
        spark_workspace::settings::WorkspaceSettingsSection::LlmProfiles(_) => {
            ("workspace", "llm_profiles", None)
        }
        spark_workspace::settings::WorkspaceSettingsSection::ExecutionProfiles(_) => {
            ("workspace", "execution_profiles", None)
        }
        spark_workspace::settings::WorkspaceSettingsSection::ClientPreferences { .. } => {
            ("client", "preferences", None)
        }
        spark_workspace::settings::WorkspaceSettingsSection::ProjectExecution {
            project_path,
            ..
        } => ("project", "execution", Some(project_path.clone())),
        spark_workspace::settings::WorkspaceSettingsSection::Runtime(_) => {
            ("workspace", "runtime", None)
        }
        spark_workspace::settings::WorkspaceSettingsSection::Models(_) => {
            ("workspace", "models", None)
        }
        spark_workspace::settings::WorkspaceSettingsSection::UtilityModels(_) => {
            ("workspace", "utility_models", None)
        }
        spark_workspace::settings::WorkspaceSettingsSection::ProjectModels {
            project_path, ..
        } => ("project", "models", Some(project_path.clone())),
        spark_workspace::settings::WorkspaceSettingsSection::ConversationModels {
            project_path,
            ..
        } => ("conversation", "models", Some(project_path.clone())),
    };
    let store = live_hub
        .conversation_store()
        .ok_or_else(|| WorkspaceError::ServiceUnavailable("Spark is shutting down.".to_string()))?;
    // A conversation's settings commit reaches its live clients as a revision.
    let response =
        spark_workspace::settings::update_workspace_settings(&settings, &store, request)?;
    live_hub.publish_settings_change(
        scope,
        section,
        project_path,
        response[section]["revision"].clone(),
    );
    Ok(Json(response))
}

async fn validate_settings_update(
    State(settings): State<Arc<SparkSettings>>,
    payload: Result<Json<spark_workspace::settings::WorkspaceSettingsUpdate>, JsonRejection>,
) -> ApiResult<Value> {
    let request = json_body(payload, settings_update_detail)?;
    spark_workspace::settings::validate_workspace_settings_update(&settings, &request)?;
    Ok(Json(json!({"valid": true})))
}

fn settings_update_detail(rejection: &JsonRejection) -> String {
    let detail = rejection.body_text();
    let field = [
        "thinking_budget_tokens",
        "thinking",
        "reasoning_mode",
        "reasoning_summary",
        "service_tier",
    ]
    .into_iter()
    .find(|field| detail.contains(field));
    match field {
        Some(field) => format!("Invalid {field}; check its value and type."),
        None => "Invalid settings update; check section, revision, and field types.".into(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProfileResourceUpdate {
    expected_revision: String,
    value: Value,
}

pub(crate) async fn patch_llm_profiles(
    settings: State<Arc<SparkSettings>>,
    live_hub: State<Arc<WorkspaceLiveHub>>,
    payload: Result<Json<ProfileResourceUpdate>, JsonRejection>,
) -> ApiResult<Value> {
    patch_profile_resource(settings, live_hub, payload, "llm_profiles").await
}

pub(crate) async fn patch_execution_profiles(
    settings: State<Arc<SparkSettings>>,
    live_hub: State<Arc<WorkspaceLiveHub>>,
    payload: Result<Json<ProfileResourceUpdate>, JsonRejection>,
) -> ApiResult<Value> {
    patch_profile_resource(settings, live_hub, payload, "execution_profiles").await
}

async fn patch_profile_resource(
    settings: State<Arc<SparkSettings>>,
    live_hub: State<Arc<WorkspaceLiveHub>>,
    payload: Result<Json<ProfileResourceUpdate>, JsonRejection>,
    section: &str,
) -> ApiResult<Value> {
    let payload = json_body(payload, |_| {
        "Invalid profile update; supply expected_revision and a typed value.".into()
    })?;
    let request = serde_json::from_value(json!({"expected_revision": payload.expected_revision, "section": section, "value": payload.value}))
        .map_err(|_| WorkspaceError::Validation("Invalid profile fields.".into()))?;
    patch_settings(settings, live_hub, Ok(Json(request))).await
}
