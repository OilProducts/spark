//! A conversation's model settings: their view, validation and updates.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{json, Value};
use spark_common::segments::non_empty_string;
use spark_common::settings::ModelSettings;
use spark_storage::conversation::{ChangeBatch, ConversationCommit, ConversationMetadataPatch};

use crate::errors::{WorkspaceError, WorkspaceResult};
use crate::projects::normalize_project_path_or_400;

use super::paths::normalize_project_path_string;
use super::snapshot::{prepare_snapshot_core_defaults, shell_snapshot, snapshot_project_path};
use super::types::{
    ConversationCreateResponse, ConversationSettingsUpdate, CreateConversationRequest, MutationAck,
};
use super::WorkspaceConversationService;

impl WorkspaceConversationService {
    pub(super) fn explicit_model_group(
        &self,
        snapshot: &Value,
        project_path: &str,
        provider: Option<&str>,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> WorkspaceResult<Option<ModelSettings>> {
        if provider.is_none() && model.is_none() && effort.is_none() {
            return Ok(None);
        }
        let current = snapshot_model_group(snapshot)?;
        let inherited = crate::settings::resolve_conversation_model(
            &self.settings,
            project_path,
            current.as_ref(),
        )
        .map_err(|(_, error)| error);
        let mut group = if provider.is_some_and(|value| {
            inherited
                .as_ref()
                .ok()
                .and_then(|resolved| resolved.as_ref())
                .and_then(|(group, _)| group.provider.as_deref())
                != Some(value)
        }) {
            ModelSettings {
                provider: provider.map(str::to_owned),
                model: None,
                reasoning_effort: None,
                ..ModelSettings::default()
            }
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

    pub fn set_conversation_instructions(
        &self,
        conversation_id: &str,
        instructions: &str,
    ) -> WorkspaceResult<()> {
        let repository = self.repository();
        let project = repository
            .conversation_project_path(conversation_id)?
            .ok_or_else(|| {
                WorkspaceError::NotFound(format!("Unknown conversation: {conversation_id}"))
            })?;
        repository.set_conversation_instructions(conversation_id, &project, instructions)?;
        Ok(())
    }

    pub(super) fn attach_conversation_session_metadata(
        &self,
        metadata: &mut BTreeMap<String, Value>,
        project_path: &str,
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
    }

    pub(super) fn attach_model_settings(&self, snapshot: &mut Value) -> WorkspaceResult<()> {
        let project_path = snapshot_project_path(snapshot).unwrap_or_default();
        let group = snapshot_model_group(snapshot)?;
        let (effective, source) = match crate::settings::resolve_conversation_model(
            &self.settings,
            &project_path,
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
        snapshot["provider"] = json!(effective.provider);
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

    /// Create a new idle conversation with optional settings, and optionally
    /// deliver an opening `thread.message` from `from_conversation_handle`.
    pub fn create_conversation(
        &self,
        mut request: CreateConversationRequest,
    ) -> WorkspaceResult<ConversationCreateResponse> {
        if request
            .message
            .as_deref()
            .is_some_and(|m| m.trim().is_empty())
        {
            return Err(WorkspaceError::Validation("Message is required.".into()));
        }
        let sender = match (
            request.from_conversation_handle.take(),
            request.message.is_some(),
            request.detached,
        ) {
            (None, false, false) | (None, true, true) => None,
            (Some(handle), true, false) if !handle.trim().is_empty() => {
                Some(crate::inbox::resolve_sender(
                    &self.store,
                    &handle,
                    request.created_by_conversation_id.as_deref(),
                )?)
            }
            _ => {
                return Err(WorkspaceError::Validation(
                    "An opening message requires either from_conversation_handle or detached."
                        .into(),
                ))
            }
        };
        if let Some(env) = request.environment.take() {
            if let Some(link) =
                crate::environments::resolve_environment(&self.settings, &self.store, &env)?
            {
                return crate::inbox::post_remote(
                    &self.settings,
                    &self.store,
                    &link,
                    json!(request),
                    sender.as_ref(),
                    None,
                );
            }
        }
        self.create_local(request, None, sender)
    }

    pub(crate) fn create_local(
        &self,
        request: CreateConversationRequest,
        event: Option<spark_storage::conversation::NewInboxEvent>,
        sender: Option<spark_storage::ConversationHandleMatch>,
    ) -> WorkspaceResult<ConversationCreateResponse> {
        let peer_opening = event.is_some();
        let mut created = {
            let project_path = match request
                .project_path
                .as_deref()
                .map(str::trim)
                .filter(|path| !path.is_empty())
            {
                Some(path) => normalize_project_path_or_400(path)?,
                None => {
                    crate::WorkspaceProjectService::new(self.settings.clone())
                        .ensure_home_project()?
                        .project_path
                }
            };
            let conversation_id = new_conversation_id(&project_path);
            let commit = if request.detached {
                let runtime = crate::inbox::runtime(&self.settings).ok_or_else(|| {
                    WorkspaceError::ServiceUnavailable("No conversation runtime.".into())
                })?;
                let service = crate::inbox::conversations(&self.settings, &self.store, &runtime);
                let (prepared, accepted) = service.start_turn(
                    &conversation_id,
                    super::ConversationTurnRequest {
                        project_path: project_path.clone(),
                        message: request.message.clone().unwrap_or_default(),
                        provider: request.provider,
                        model: request.model,
                        reasoning_effort: request.reasoning_effort,
                        chat_mode: request.chat_mode,
                        ..Default::default()
                    },
                )?;
                crate::inbox::complete_in_background(runtime.publish, service, prepared);
                spark_storage::conversation::ConversationCommit {
                    revision: accepted.revision,
                    changes: accepted.changes,
                }
            } else {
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
                let snapshot = shell_snapshot(&conversation_id, &project_path);
                let group_patch = self
                    .explicit_model_group(
                        &snapshot,
                        &project_path,
                        provider.as_deref(),
                        request.model.as_deref(),
                        request.reasoning_effort.as_deref(),
                    )?
                    .map(Some);
                let mut patch = ConversationMetadataPatch {
                    created_by_conversation_id: request.created_by_conversation_id,
                    created_by_environment_id: request.created_by_environment_id,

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
                if request.reasoning_effort.is_some() {
                    patch.reasoning_effort = Some(
                        patch
                            .model_settings
                            .clone()
                            .flatten()
                            .and_then(|group| group.reasoning_effort),
                    );
                }
                self.repository().create_with_opening_event(
                    &conversation_id,
                    &project_path,
                    patch,
                    event,
                )?
            };
            self.creation_response(
                conversation_id,
                &project_path,
                commit,
                peer_opening || request.detached,
            )?
        };

        if peer_opening {
            let _ = crate::inbox::process_conversation(
                &self.settings,
                &self.store,
                &created.conversation_id,
            );
        }
        if let (Some(sender), Some(message)) = (sender, request.message) {
            crate::inbox::send_message_from(
                &self.settings,
                &self.store,
                &created.conversation_handle,
                sender,
                &message,
                None,
            )?;
            created.message_accepted = Some(true);
        }

        Ok(created)
    }

    fn creation_response(
        &self,
        conversation_id: String,
        project_path: &str,
        commit: ConversationCommit,
        accepted: bool,
    ) -> WorkspaceResult<ConversationCreateResponse> {
        let mut row = commit
            .changes
            .rows
            .into_iter()
            .find(|row| {
                row.kind == spark_storage::conversation::EntityKind::Conversation
                    && row.id == conversation_id
            })
            .ok_or_else(|| {
                WorkspaceError::Internal(
                    "Conversation creation commit contained no conversation row.".to_string(),
                )
            })?;
        self.decorate_conversation_row(&mut row)?;
        let payload = row.payload.unwrap_or(Value::Null);
        Ok(ConversationCreateResponse {
            conversation_id,
            conversation_handle: payload["handle"].as_str().unwrap_or_default().to_string(),
            project_path: payload["project_path"]
                .as_str()
                .unwrap_or(project_path)
                .to_string(),
            chat_mode: payload["metadata"]["chat_mode"]
                .as_str()
                .unwrap_or("chat")
                .to_string(),
            settings: payload["settings"].clone(),
            effective: payload["effective"].clone(),
            revision: commit.revision,
            message_accepted: accepted.then_some(true),
            environment_id: None,
            environment_label: None,
            can_reply: None,
            recipient: None,
        })
    }

    pub fn fork_conversation(
        &self,
        source_id: &str,
        project_path: &str,
    ) -> WorkspaceResult<ConversationCreateResponse> {
        let project = normalize_project_path_or_400(project_path)?;
        let repository = self.repository();
        let mut snapshot = repository
            .read_snapshot(source_id, Some(&project))?
            .ok_or_else(|| {
                WorkspaceError::NotFound(format!("Unknown conversation: {source_id}"))
            })?;
        let revision = snapshot["revision"]
            .as_i64()
            .ok_or_else(|| WorkspaceError::Internal("Missing conversation revision.".into()))?;

        // Files belong to their original chat. Make omissions explicit for both
        // the reader and the next agent, including attachment-only messages.
        for key in ["turns", "segments"] {
            for item in snapshot[key].as_array_mut().into_iter().flatten() {
                if let Some(files) = item["attachments"].as_array().filter(|a| !a.is_empty()) {
                    let mut content = item["content"].as_str().unwrap_or_default().to_owned();
                    for file in files {
                        let name = file["filename"].as_str().unwrap_or("file");
                        content.push_str(&format!("\n[Attachment omitted from fork: {name}]"));
                    }
                    item["content"] = json!(content.trim());
                    item["attachments"] = Value::Null;
                }
            }
        }
        // Delivered mid-turn messages are reconstructed from segments, so
        // exclude unfinished turns before expanding their segments.
        if let Some(turns) = snapshot["turns"].as_array_mut() {
            turns.retain(|turn| turn["status"] == "complete");
        }
        let history = super::history::agent_history_from_snapshot(&repository, &snapshot, &[])?;
        drop(snapshot);
        let id = new_conversation_id(&project);
        let commit = repository.fork_conversation(
            source_id,
            revision,
            &project,
            &id,
            history.into_iter().map(|message| json!(message)).collect(),
        )?;
        self.creation_response(id, &project, commit, false)
    }

    pub fn set_conversation_title(
        &self,
        conversation_id: &str,
        project_path: &str,
        title: &str,
    ) -> WorkspaceResult<MutationAck> {
        let project = normalize_project_path_or_400(project_path)?;
        let repository = self.repository();
        if repository
            .conversation_project_path(conversation_id)?
            .is_none()
        {
            return Err(WorkspaceError::NotFound(format!(
                "Unknown conversation: {conversation_id}"
            )));
        }
        let (commit, revision) =
            repository.set_conversation_title(conversation_id, &project, title)?;
        self.metadata_ack(conversation_id, commit, revision)
    }

    pub fn update_conversation_settings(
        &self,
        conversation_id: &str,
        request: ConversationSettingsUpdate,
    ) -> WorkspaceResult<MutationAck> {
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
        self.metadata_ack(conversation_id, commit, revision)
    }

    fn metadata_ack(
        &self,
        conversation_id: &str,
        commit: Option<ConversationCommit>,
        revision: i64,
    ) -> WorkspaceResult<MutationAck> {
        if let Some(commit) = commit {
            return Ok(MutationAck {
                revision: commit.revision,
                changes: commit.changes,
            });
        }
        // No change: the current row at its existing revision.
        let (watermark, row) = self
            .repository()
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

fn new_conversation_id(project_path: &str) -> String {
    let slug = project_path
        .to_lowercase()
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    let slug = if slug.is_empty() { "project" } else { &slug };
    format!("conversation-{slug}-{}", uuid::Uuid::new_v4().simple())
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
