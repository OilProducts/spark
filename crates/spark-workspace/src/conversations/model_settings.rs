//! A conversation's model settings: their view, validation and updates.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{json, Value};
use spark_common::segments::non_empty_string;
use spark_common::settings::ModelSettings;
use spark_storage::conversation::{ChangeBatch, ConversationMetadataPatch};

use crate::errors::{WorkspaceError, WorkspaceResult};
use crate::projects::normalize_project_path_or_400;

use super::paths::normalize_project_path_string;
use super::snapshot::{prepare_snapshot_core_defaults, shell_snapshot, snapshot_project_path};
use super::types::{ConversationSettingsUpdate, MutationAck};
use super::WorkspaceConversationService;

impl WorkspaceConversationService {
    pub(super) fn explicit_model_group(
        &self,
        snapshot: &Value,
        project_path: &str,
        provider: Option<&str>,
        profile: Option<&str>,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> WorkspaceResult<Option<ModelSettings>> {
        if provider.is_none() && profile.is_none() && model.is_none() && effort.is_none() {
            return Ok(None);
        }
        let current = snapshot_model_group(snapshot)?;
        let inherited = crate::settings::conversation_model_settings(
            &self.settings,
            project_path,
            self.role_model_settings(snapshot).as_ref(),
            current.as_ref(),
        )
        .map_err(|(_, error)| error);
        let mut group = if profile.is_some()
            || provider.is_some_and(|value| {
                inherited
                    .as_ref()
                    .ok()
                    .and_then(|resolved| resolved.as_ref())
                    .and_then(|(group, _)| group.provider.as_deref())
                    != Some(value)
            }) {
            let mut next = ModelSettings {
                provider: provider.map(str::to_owned),
                llm_profile: profile.map(str::to_owned),
                model: None,
                reasoning_effort: None,
                ..ModelSettings::default()
            };
            if profile.is_some() {
                next.provider = None;
            }
            next
        } else {
            let requested = ModelSettings {
                model: model.and_then(non_empty_string),
                reasoning_effort: effort.and_then(non_empty_string),
                ..ModelSettings::default()
            };
            inherited?
                .ok_or_else(|| {
                    WorkspaceError::Validation(requested.missing_harness_or_model_error().into())
                })?
                .0
        };
        if let Some(value) = model {
            let next_model = non_empty_string(value);
            // A tier is chosen with its model; a new model starts at Standard.
            if next_model != group.model {
                group.service_tier = None;
            }
            group.model = next_model;
        }
        if let Some(value) = effort {
            group.reasoning_effort = non_empty_string(&validate_reasoning_effort(
                value,
                group.provider.as_deref(),
            )?);
        }
        crate::settings::validate_model_settings_in_work_area(
            &self.settings,
            Some(Path::new(project_path)),
            &group,
        )?;
        Ok(Some(group))
    }

    /// The `execution` settings of the role file behind a standing role's conversation.
    pub(super) fn role_model_settings(&self, snapshot: &Value) -> Option<ModelSettings> {
        let conversation_id = snapshot["conversation_id"].as_str()?;
        let project_path = snapshot_project_path(snapshot)?;
        let role =
            crate::roles::WorkspaceRoleService::new(self.settings.clone(), self.store.clone())
                .conversation_role(&project_path, conversation_id)?;
        crate::roles::role_model_settings(
            &crate::roles::role_file(&self.settings, &project_path, &role.name).ok()?,
        )
    }

    pub(super) fn attach_conversation_session_metadata(
        &self,
        metadata: &mut BTreeMap<String, Value>,
        project_path: &str,
        conversation_id: &str,
        conversation_handle: &str,
    ) {
        let handle = conversation_handle.trim();
        if !handle.is_empty() {
            metadata.insert(
                spark_agent_adapter::CONVERSATION_HANDLE_METADATA_KEY.to_string(),
                json!(handle),
            );
        }
        let project = project_path.trim();
        if !project.is_empty() {
            metadata.insert(
                spark_agent_adapter::PROJECT_PATH_METADATA_KEY.to_string(),
                json!(project),
            );
            if let Ok(work_dir) =
                spark_common::project::project_work_dir(&self.settings.data_dir, project)
            {
                metadata.insert(
                    spark_agent_adapter::PROJECT_WORK_DIR_METADATA_KEY.to_string(),
                    json!(work_dir.to_string_lossy().to_string()),
                );
            }
        }
        if let Some(mission) =
            crate::missions::WorkspaceMissionService::new(self.settings.clone(), self.store.clone())
                .conversation_mission(project_path, conversation_id)
        {
            metadata.insert(
                spark_agent_adapter::MISSION_ID_METADATA_KEY.to_string(),
                json!(mission.id),
            );
        }
    }

    pub(super) fn attach_model_settings(&self, snapshot: &mut Value) -> WorkspaceResult<()> {
        let project_path = snapshot_project_path(snapshot).unwrap_or_default();
        let group = snapshot_model_group(snapshot)?;
        let role = self.role_model_settings(snapshot);
        let (effective, source) = match crate::settings::conversation_model_settings(
            &self.settings,
            &project_path,
            role.as_ref(),
            group.as_ref(),
        ) {
            Ok(Some(resolved)) => resolved,
            Ok(None) => {
                snapshot["settings"] = json!({"models":{"scope":"conversation", "revision":settings_revision(snapshot).to_string(),
                    "stored":group, "effective":null, "source":"workspace", "restart_fields":[], "validation_errors":[]}});
                project_selectors(snapshot, &ModelSettings::default());
                return Ok(());
            }
            Err((source, error)) => {
                snapshot["settings"] = json!({"models":{"scope":"conversation", "revision":settings_revision(snapshot).to_string(),
                    "stored":group, "effective":null, "source":source, "restart_fields":[], "validation_errors":[error.to_string()]}});
                // Unresolved: show only the conversation's own stored selection, never a prior turn's.
                project_selectors(snapshot, &group.unwrap_or_default());
                return Ok(());
            }
        };
        snapshot["settings"] = json!({"models": {"scope": "conversation", "revision": settings_revision(snapshot).to_string(),
            "stored": group, "effective": effective, "source": source, "restart_fields": []}});
        snapshot["provider"] = json!(if let Some(id) = effective.llm_profile.as_deref() {
            Some(
                unified_llm_adapter::get_llm_profile(&self.settings.config_dir, id)
                    .map_err(|_| {
                        WorkspaceError::Validation("Unable to load selected LLM profile.".into())
                    })?
                    .provider,
            )
        } else {
            effective.provider
        });
        snapshot["llm_profile"] = json!(effective.llm_profile);
        snapshot["model"] = json!(effective.model);
        snapshot["reasoning_effort"] = json!(effective.reasoning_effort);
        Ok(())
    }

    /// A conversation's model-settings view, from its metadata and the
    /// settings files only, never its transcript.
    pub fn conversation_settings_view(
        &self,
        conversation_id: &str,
        project_path: &str,
    ) -> WorkspaceResult<Value> {
        let project_path = normalize_project_path_or_400(project_path)?;
        let mut head = self
            .repository()
            .read_head(conversation_id, Some(&project_path))?
            .unwrap_or_else(|| shell_snapshot(conversation_id, &project_path));
        prepare_snapshot_core_defaults(&mut head, conversation_id, &project_path);
        self.attach_model_settings(&mut head)?;
        Ok(head["settings"].clone())
    }

    pub fn update_conversation_settings(
        &self,
        conversation_id: &str,
        request: ConversationSettingsUpdate,
    ) -> WorkspaceResult<MutationAck> {
        let _references =
            spark_storage::settings::lock_profile_references(&self.settings.config_dir)?;
        let project_path = self.chat_project_path(conversation_id, &request.project_path)?;
        let chat_mode = request
            .chat_mode
            .as_deref()
            .map(validate_chat_mode)
            .transpose()?;
        let provider = request
            .provider
            .as_deref()
            .and_then(non_empty_string)
            .map(|value| validate_provider(&value))
            .transpose()?;
        let normalized_model = request.model.as_deref().and_then(non_empty_string);
        let normalized_profile = request.llm_profile.as_deref().and_then(non_empty_string);

        let repository = self.repository();
        let existing_snapshot = repository.read_head(conversation_id, None)?;
        let snapshot =
            existing_snapshot.unwrap_or_else(|| shell_snapshot(conversation_id, &project_path));
        let actual_project_path = snapshot
            .get("project_path")
            .and_then(Value::as_str)
            .and_then(normalize_project_path_string)
            .unwrap_or_else(|| project_path.clone());
        if actual_project_path != project_path {
            return Err(WorkspaceError::Validation(
                "Conversation is already bound to a different project path.".to_string(),
            ));
        }

        let changes_models = request.model_settings.is_some()
            || request.provider.is_some()
            || request.llm_profile.is_some()
            || request.model.is_some()
            || request.reasoning_effort.is_some();
        if (changes_models || chat_mode.is_some()) && request.expected_revision.is_none() {
            return Err(WorkspaceError::Validation(
                "expected_revision is required for conversation settings updates.".into(),
            ));
        }
        // A stale revision conflicts before the selectors are validated; the
        // update checks it again under the write.
        if request
            .expected_revision
            .as_ref()
            .is_some_and(|value| value != &settings_revision(&snapshot).to_string())
        {
            return Err(WorkspaceError::Conflict(
                "Conversation settings changed; reload before saving.".into(),
            ));
        }
        let group_patch = if let Some(group) = request.model_settings {
            if request.provider.is_some()
                || request.llm_profile.is_some()
                || request.model.is_some()
                || request.reasoning_effort.is_some()
            {
                return Err(WorkspaceError::Validation(
                    "Send a model_settings group or individual selectors, not both.".into(),
                ));
            }
            if let Some(value) = group.as_ref() {
                crate::settings::validate_model_settings_in_work_area(
                    &self.settings,
                    Some(Path::new(&project_path)),
                    value,
                )?;
            }
            Some(group)
        } else {
            self.explicit_model_group(
                &snapshot,
                &project_path,
                provider.as_deref(),
                normalized_profile.as_deref(),
                request.model.as_deref(),
                request.reasoning_effort.as_deref(),
            )?
            .map(Some)
        };
        let mut patch = ConversationMetadataPatch {
            model_settings: group_patch,
            chat_mode,
            ..Default::default()
        };
        if let Some(provider) = provider {
            patch.provider = Some(provider);
        }
        if request.model.is_some() {
            patch.model = Some(normalized_model);
        }
        if request.llm_profile.is_some() {
            patch.llm_profile = Some(normalized_profile);
        }
        if request.reasoning_effort.is_some() {
            // The group's effort, canonical for its provider.
            patch.reasoning_effort = Some(
                patch
                    .model_settings
                    .clone()
                    .flatten()
                    .and_then(|group| group.reasoning_effort),
            );
        }
        // A revision that does not parse names no revision, so it conflicts.
        let expected = request
            .expected_revision
            .as_deref()
            .map(|value| value.trim().parse::<i64>().unwrap_or(-1));
        let (commit, revision) =
            repository.update_settings(conversation_id, &project_path, expected, patch)?;
        if let Some(commit) = commit {
            return Ok(MutationAck {
                revision: commit.revision,
                changes: commit.changes,
            });
        }
        // No change: the current row at its existing revision.
        let (watermark, row) = repository
            .store()
            .database()
            .read(|read| Ok((read.watermark(), read.conversation_row(conversation_id)?)))?;
        Ok(MutationAck {
            revision,
            changes: ChangeBatch {
                from_revision: watermark,
                watermark,
                rows: row.into_iter().collect(),
            },
        })
    }
}

/// The revision a settings update must name: the conversation's last
/// settings change. A conversation not yet stored has none, so 0.
pub(super) fn settings_revision(snapshot: &Value) -> i64 {
    snapshot["settings_revision"].as_i64().unwrap_or(0)
}

pub(super) fn validate_chat_mode(value: &str) -> WorkspaceResult<String> {
    let normalized = value.trim().to_lowercase();
    if normalized == "chat" || normalized == "plan" {
        Ok(normalized)
    } else {
        Err(WorkspaceError::Validation(
            "Chat mode must be 'chat' or 'plan'.".to_string(),
        ))
    }
}

pub(super) fn normalize_chat_mode(value: &str) -> String {
    let normalized = value.trim().to_lowercase();
    if normalized == "plan" {
        "plan".to_string()
    } else {
        "chat".to_string()
    }
}

pub(crate) fn validate_provider(value: &str) -> WorkspaceResult<String> {
    spark_agent_adapter::config::validate_provider(value).map_err(WorkspaceError::Validation)
}

pub(crate) fn validate_reasoning_effort(
    value: &str,
    provider: Option<&str>,
) -> WorkspaceResult<String> {
    spark_agent_adapter::config::validate_reasoning_effort(value, provider)
        .map_err(WorkspaceError::Validation)
}

/// A snapshot's top-level selectors from `group`, null where it sets none.
fn project_selectors(snapshot: &mut Value, group: &ModelSettings) {
    snapshot["provider"] = json!(group.provider);
    snapshot["llm_profile"] = json!(group.llm_profile);
    snapshot["model"] = json!(group.model);
    snapshot["reasoning_effort"] = json!(group.reasoning_effort);
}

pub(super) fn snapshot_model_group(snapshot: &Value) -> WorkspaceResult<Option<ModelSettings>> {
    serde_json::from_value(
        snapshot
            .get("model_settings")
            .cloned()
            .unwrap_or(Value::Null),
    )
    .map_err(|_| WorkspaceError::Validation("Invalid conversation model_settings group.".into()))
}
