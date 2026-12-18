//! Reading, listing and deleting conversations and their snapshots.

use spark_common::iso_now;

use serde_json::{json, Value};
use spark_common::segments::{non_empty_string, truncate_utf8};
use spark_storage::conversation::EntityRow;
use spark_storage::{StorageError, CONVERSATION_STATE_SCHEMA_VERSION};

use crate::errors::{WorkspaceError, WorkspaceResult};
use crate::projects::normalize_project_path_or_400;

use super::paths::{
    normalize_optional_project_path, normalize_or_raw_project_path, normalize_project_path_string,
};
use super::titles::derive_conversation_title;
use super::types::{
    empty_changes, ConversationDeleteResponse, ConversationSummary, MutationAck,
    StandingRoleSummary,
};
use super::WorkspaceConversationService;

const UI_TOOL_OUTPUT_PREVIEW_BYTES: usize = 8 * 1024;

impl WorkspaceConversationService {
    /// Marks a standing role's conversation and titles it after the role.
    fn with_standing_role(&self, mut summary: ConversationSummary) -> ConversationSummary {
        if let Some(role) =
            crate::roles::WorkspaceRoleService::new(self.settings.clone(), self.store.clone())
                .conversation_role(&summary.project_path, &summary.conversation_id)
        {
            summary.title = role.title.clone();
            summary.standing_role = Some(StandingRoleSummary {
                state: role.state_beside(summary.running),
                name: role.name,
                title: role.title,
            });
        }
        summary
    }

    pub fn list_project_conversations(
        &self,
        project_path: &str,
    ) -> WorkspaceResult<Vec<ConversationSummary>> {
        let project_path = normalize_project_path_or_400(project_path)?;
        let repository = self.repository();
        let project_paths = repository.project_paths(&project_path)?;
        // A mission's conversation belongs to its mission, not the Threads list.
        let mission_ids: std::collections::HashSet<String> =
            spark_storage::workspace_records::RecordRepository::missions(
                &self.settings.data_dir,
                &project_paths.project_id,
            )
            .list()
            .unwrap_or_default()
            .iter()
            .filter_map(|mission| mission["id"].as_str().map(str::to_string))
            .collect();
        let mut summaries = Vec::new();
        for row in repository.conversation_summaries(Some(&project_path))? {
            if mission_ids.contains(&row.id) {
                continue;
            }
            if let Some(summary) = conversation_summary_from_row(&row) {
                summaries.push(self.with_standing_role(summary));
            }
        }
        // Standing roles are pinned first, by name.
        let pin = |summary: &ConversationSummary| match &summary.standing_role {
            Some(role) => (false, role.name.clone()),
            None => (true, String::new()),
        };
        summaries.sort_by(|left, right| {
            pin(left)
                .cmp(&pin(right))
                .then_with(|| right.updated_at.cmp(&left.updated_at))
                .then_with(|| left.conversation_id.cmp(&right.conversation_id))
        });
        Ok(summaries)
    }

    /// Marks a standing role's conversation row with the role and its state
    /// now, titled after the role. Thread lists and an open conversation get
    /// the same row at the same revision, and the browser keeps whichever
    /// arrives first, so both scopes must carry it.
    pub(crate) fn decorate_standing_role(&self, row: &mut EntityRow) {
        let Some(payload) = row.payload.as_mut() else {
            return;
        };
        let Some(project_path) = payload["project_path"].as_str().map(str::to_string) else {
            return;
        };
        if let Some(role) =
            crate::roles::WorkspaceRoleService::new(self.settings.clone(), self.store.clone())
                .conversation_role(&project_path, &row.id)
        {
            payload["title"] = json!(role.title);
            let state = role.state_beside(payload["running"] == true);
            payload["standing_role"] =
                json!({"name": role.name, "title": role.title, "state": state});
        }
    }

    /// Decorate a conversation row for the browser's conversation scope with
    /// its model-settings view and effective selectors, derived from its
    /// metadata at the row's revision, and its standing role.
    pub fn decorate_conversation_row(&self, row: &mut EntityRow) -> WorkspaceResult<()> {
        if row
            .payload
            .as_ref()
            .and_then(|payload| payload["scope"].as_str())
            == Some("run_node")
        {
            return Ok(());
        }
        self.decorate_standing_role(row);
        let Some(payload) = row.payload.as_mut() else {
            return Ok(());
        };
        let mut view = payload["metadata"].clone();
        if !view.is_object() {
            return Ok(());
        }
        view["conversation_id"] = json!(row.id);
        view["project_path"] = payload["project_path"].clone();
        view["revision"] = json!(row.revision);
        self.attach_model_settings(&mut view)?;
        payload["settings"] = view["settings"].take();
        payload["effective"] = json!({
            "provider": view["provider"],
            "model": view["model"],
            "reasoning_effort": view["reasoning_effort"],
        });
        Ok(())
    }

    pub fn get_snapshot(
        &self,
        conversation_id: &str,
        project_path: Option<&str>,
    ) -> WorkspaceResult<Value> {
        let requested_project_path = normalize_optional_project_path(project_path)?;
        let repository = self.repository();
        let mut snapshot =
            match repository.read_snapshot(conversation_id, requested_project_path.as_deref())? {
                Some(snapshot) => snapshot,
                None => {
                    let Some(ref project_path) = requested_project_path else {
                        return Err(WorkspaceError::NotFound(format!(
                            "Unknown conversation: {conversation_id}"
                        )));
                    };
                    if let Some(existing) = repository.read_snapshot(conversation_id, None)? {
                        let actual_project_path = existing
                            .get("project_path")
                            .and_then(Value::as_str)
                            .and_then(normalize_project_path_string)
                            .unwrap_or_default();
                        if !actual_project_path.is_empty()
                            && actual_project_path != project_path.as_str()
                        {
                            return Err(WorkspaceError::Validation(
                                "Conversation is already bound to a different project path."
                                    .to_string(),
                            ));
                        }
                    }
                    shell_snapshot(conversation_id, project_path)
                }
            };

        if let Some(expected_project_path) = requested_project_path.as_deref() {
            let actual_project_path = snapshot
                .get("project_path")
                .and_then(Value::as_str)
                .and_then(normalize_project_path_string)
                .unwrap_or_default();
            if !actual_project_path.is_empty() && actual_project_path != expected_project_path {
                return Err(WorkspaceError::Validation(
                    "Conversation is already bound to a different project path.".to_string(),
                ));
            }
        }
        // Best-effort: a failed cleanup must not block reading the conversation.
        if let Some(project_path) = snapshot_project_path(&snapshot) {
            let _ = self.prune_abandoned_attachments(conversation_id, &project_path);
        }
        // The settings view names the last settings change, as the head does.
        if let Some(head) = repository.read_head(conversation_id, None)? {
            snapshot["settings_revision"] = head["settings_revision"].clone();
        }
        prepare_snapshot_for_ui(&mut snapshot, conversation_id);
        self.attach_model_settings(&mut snapshot)?;
        Ok(snapshot)
    }

    /// The project a chat write belongs to: the requested one, else the
    /// conversation's existing binding, else the Home project for a new chat.
    pub(super) fn chat_project_path(
        &self,
        conversation_id: &str,
        requested: &str,
    ) -> WorkspaceResult<String> {
        if !requested.trim().is_empty() {
            return normalize_project_path_or_400(requested);
        }
        if let Some(path) = self
            .repository()
            .conversation_project_path(conversation_id)?
        {
            return Ok(path);
        }
        Ok(crate::WorkspaceProjectService::new(self.settings.clone())
            .ensure_home_project()?
            .project_path)
    }

    /// `chat_project_path`, rejecting a project the conversation is not bound to.
    pub(crate) fn bound_chat_project_path(
        &self,
        conversation_id: &str,
        requested: &str,
    ) -> WorkspaceResult<String> {
        let project_path = self.chat_project_path(conversation_id, requested)?;
        if let Some(actual) = self
            .repository()
            .conversation_project_path(conversation_id)?
        {
            if actual != project_path {
                return Err(WorkspaceError::Validation(
                    "Conversation is already bound to a different project path.".to_string(),
                ));
            }
        }
        Ok(project_path)
    }

    /// The live database watermark, to collect a multi-commit operation's
    /// changed rows with [`Self::mutation_ack_since`].
    pub fn watermark(&self) -> WorkspaceResult<i64> {
        Ok(self.store.database().read(|read| Ok(read.watermark()))?)
    }

    /// The current rows of one conversation changed after `since`: the
    /// entity result of an operation that started at that watermark. Over
    /// the catch-up limits it carries no rows; live catch-up delivers them.
    pub fn mutation_ack_since(
        &self,
        conversation_id: &str,
        since: i64,
    ) -> WorkspaceResult<MutationAck> {
        let database = self.store.database();
        let catch_up = database.read(|read| {
            read.changes(
                spark_storage::conversation::ChangeScope::Conversation(conversation_id),
                database.generation(),
                since,
            )
            .map(|catch_up| (read.watermark(), catch_up))
        })?;
        let changes = match catch_up {
            (_, spark_storage::conversation::CatchUp::Batch(batch)) => batch,
            (watermark, spark_storage::conversation::CatchUp::Reset(_)) => empty_changes(watermark),
        };
        Ok(MutationAck {
            revision: changes
                .rows
                .iter()
                .map(|row| row.revision)
                .max()
                .unwrap_or(changes.watermark),
            changes,
        })
    }

    /// Appends a system notice to the transcript, creating the conversation if needed.
    pub(crate) fn append_notice(
        &self,
        conversation_id: &str,
        project_path: &str,
        content: &str,
    ) -> WorkspaceResult<()> {
        self.repository().append_system_turn(
            conversation_id,
            project_path,
            "mission_notice",
            content,
        )?;
        Ok(())
    }

    pub fn delete_conversation(
        &self,
        conversation_id: &str,
        project_path: &str,
    ) -> WorkspaceResult<ConversationDeleteResponse> {
        let project_path = normalize_project_path_or_400(project_path)?;
        let repository = self.repository();
        let snapshot = repository
            .read_snapshot(conversation_id, Some(&project_path))?
            .ok_or_else(|| {
                WorkspaceError::NotFound(format!("Unknown conversation: {conversation_id}"))
            })?;
        let actual_project_path = snapshot
            .get("project_path")
            .and_then(Value::as_str)
            .and_then(normalize_project_path_string)
            .unwrap_or_default();
        if actual_project_path != project_path {
            return Err(WorkspaceError::NotFound(format!(
                "Unknown conversation: {conversation_id}"
            )));
        }
        repository.delete_conversation(conversation_id, &project_path)?;
        self.stop_execution(conversation_id, &project_path);
        Ok(ConversationDeleteResponse {
            status: "deleted",
            conversation_id: conversation_id.to_string(),
            project_path,
        })
    }

    pub fn get_segment_tool_output(
        &self,
        conversation_id: &str,
        segment_id: &str,
        project_path: Option<&str>,
    ) -> WorkspaceResult<Value> {
        let requested_project_path = normalize_optional_project_path(project_path)?;
        let stored = self
            .repository()
            .read_segment_tool_output(
                conversation_id,
                requested_project_path.as_deref(),
                segment_id,
            )
            .map_err(|error| match error {
                StorageError::Io { source, .. }
                    if source.kind() == std::io::ErrorKind::NotFound =>
                {
                    WorkspaceError::NotFound(
                        "The full output of this tool call is no longer available.".to_string(),
                    )
                }
                other => other.into(),
            })?;
        if let Some(output) = stored {
            return Ok(json!({
                "output": output,
                "output_size": output.len(),
            }));
        }
        let snapshot = self.get_snapshot_without_ui_truncation(conversation_id, project_path)?;
        let Some(segments) = snapshot.get("segments").and_then(Value::as_array) else {
            return Err(WorkspaceError::NotFound(
                "Unknown conversation segment tool output.".to_string(),
            ));
        };
        for segment in segments {
            let Some(segment_object) = segment.as_object() else {
                continue;
            };
            if segment_object.get("id").and_then(Value::as_str) != Some(segment_id) {
                continue;
            }
            let Some(output) = segment_object
                .get("tool_call")
                .and_then(Value::as_object)
                .and_then(|tool_call| tool_call.get("output"))
                .and_then(Value::as_str)
            else {
                break;
            };
            return Ok(json!({
                "output": output,
                "output_size": output.len(),
            }));
        }
        Err(WorkspaceError::NotFound(
            "Unknown conversation segment tool output.".to_string(),
        ))
    }

    fn get_snapshot_without_ui_truncation(
        &self,
        conversation_id: &str,
        project_path: Option<&str>,
    ) -> WorkspaceResult<Value> {
        let requested_project_path = normalize_optional_project_path(project_path)?;
        let repository = self.repository();
        let Some(mut snapshot) =
            repository.read_snapshot(conversation_id, requested_project_path.as_deref())?
        else {
            return Err(WorkspaceError::NotFound(format!(
                "Unknown conversation: {conversation_id}"
            )));
        };
        prepare_snapshot_core_defaults(
            &mut snapshot,
            conversation_id,
            requested_project_path.as_deref().unwrap_or(""),
        );
        Ok(snapshot)
    }

    /// The conversation exists and belongs to `project_path`.
    pub(super) fn require_conversation_in_project(
        &self,
        conversation_id: &str,
        project_path: &str,
    ) -> WorkspaceResult<()> {
        match self
            .repository()
            .conversation_project_path(conversation_id)?
        {
            None => Err(WorkspaceError::NotFound(format!(
                "Unknown conversation: {conversation_id}"
            ))),
            Some(actual)
                if normalize_or_raw_project_path(&actual)
                    != normalize_or_raw_project_path(project_path) =>
            {
                Err(WorkspaceError::Validation(
                    "Conversation not found for project.".to_string(),
                ))
            }
            Some(_) => Ok(()),
        }
    }
}

pub(super) fn shell_snapshot(conversation_id: &str, project_path: &str) -> Value {
    let now = iso_now();
    json!({
        "schema_version": CONVERSATION_STATE_SCHEMA_VERSION,
        "revision": 0,
        "conversation_id": conversation_id,
        "conversation_handle": "",
        "project_path": project_path,
        "chat_mode": "chat",
        "provider": Value::Null,
        "model": Value::Null,
        "reasoning_effort": Value::Null,
        "title": "New thread",
        "created_at": now,
        "updated_at": now,
        "turns": [],
        "segments": [],
        "event_log": [],
        "flow_run_requests": [],
        "flow_launches": [],
        "run_recoveries": [],
    })
}

fn prepare_snapshot_for_ui(snapshot: &mut Value, conversation_id: &str) {
    let project_path = snapshot
        .get("project_path")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    prepare_snapshot_core_defaults(snapshot, conversation_id, &project_path);
    truncate_tool_call_outputs(snapshot);
}

pub(super) fn prepare_snapshot_core_defaults(
    snapshot: &mut Value,
    conversation_id: &str,
    project_path: &str,
) {
    let Some(object) = snapshot.as_object_mut() else {
        return;
    };
    object
        .entry("schema_version".to_string())
        .or_insert_with(|| json!(CONVERSATION_STATE_SCHEMA_VERSION));
    object
        .entry("revision".to_string())
        .or_insert_with(|| json!(0));
    object
        .entry("conversation_id".to_string())
        .or_insert_with(|| json!(conversation_id));
    object
        .entry("conversation_handle".to_string())
        .or_insert_with(|| json!(""));
    if !project_path.is_empty() {
        object
            .entry("project_path".to_string())
            .or_insert_with(|| json!(project_path));
    }
    object
        .entry("chat_mode".to_string())
        .or_insert_with(|| json!("chat"));
    object.entry("provider".to_string()).or_insert(Value::Null);
    object.entry("model".to_string()).or_insert(Value::Null);
    object
        .entry("reasoning_effort".to_string())
        .or_insert(Value::Null);
    object
        .entry("title".to_string())
        .or_insert_with(|| json!("New thread"));
    let created_at = object
        .get("created_at")
        .and_then(Value::as_str)
        .and_then(non_empty_string);
    if created_at.is_none() {
        object.insert("created_at".to_string(), json!(iso_now()));
    }
    let updated_at = object
        .get("updated_at")
        .and_then(Value::as_str)
        .and_then(non_empty_string);
    if updated_at.is_none() {
        let fallback = object
            .get("created_at")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        object.insert("updated_at".to_string(), json!(fallback));
    }
    for key in [
        "turns",
        "segments",
        "event_log",
        "flow_run_requests",
        "flow_launches",
        "run_recoveries",
    ] {
        object.entry(key.to_string()).or_insert_with(|| json!([]));
    }
    if object
        .get("title")
        .and_then(Value::as_str)
        .and_then(non_empty_string)
        .is_none()
    {
        let title = derive_conversation_title(object.get("turns").and_then(Value::as_array));
        object.insert("title".to_string(), json!(title));
    }
}

pub(super) fn snapshot_project_path(snapshot: &Value) -> Option<String> {
    snapshot
        .get("project_path")
        .and_then(Value::as_str)
        .and_then(normalize_project_path_string)
}

pub(super) fn snapshot_revision(snapshot: &Value) -> i64 {
    snapshot
        .get("revision")
        .and_then(Value::as_i64)
        .unwrap_or(0)
}

/// A Threads-list summary from a conversation's summary row; `None` for a
/// conversation with no committed transcript yet (only uploads).
fn conversation_summary_from_row(
    row: &spark_storage::conversation::EntityRow,
) -> Option<ConversationSummary> {
    let payload = row.payload.as_ref()?;
    let revision = payload["metadata"]["revision"].as_i64().unwrap_or(0);
    if revision == 0 {
        return None;
    }
    let text = |key: &str| payload[key].as_str().unwrap_or_default().to_string();
    Some(ConversationSummary {
        conversation_id: row.id.clone(),
        conversation_handle: text("handle"),
        inbox_paused: payload["metadata"]["inbox_paused"] == true,
        created_by_conversation_id: payload["metadata"]["created_by_conversation_id"]
            .as_str()
            .filter(|_| payload["metadata"]["created_by_environment_id"].is_null())
            .map(str::to_string),
        project_path: text("project_path"),
        title: text("title"),
        created_at: text("created_at"),
        updated_at: text("updated_at"),
        revision,
        last_message_preview: payload["preview"]
            .as_str()
            .filter(|preview| !preview.is_empty())
            .map(str::to_string),
        last_message_role: payload["preview_role"].as_str().map(str::to_string),
        launched_run_ids: payload["launched_run_ids"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        standing_role: None,
        running: payload["running"].as_bool().unwrap_or(false),
    })
}

fn truncate_tool_call_outputs(snapshot: &mut Value) {
    let Some(segments) = snapshot
        .as_object_mut()
        .and_then(|object| object.get_mut("segments"))
        .and_then(Value::as_array_mut)
    else {
        return;
    };
    for segment in segments {
        let Some(tool_call) = segment
            .as_object_mut()
            .and_then(|segment| segment.get_mut("tool_call"))
            .and_then(Value::as_object_mut)
        else {
            continue;
        };
        if tool_call.get("output_truncated").and_then(Value::as_bool) == Some(true) {
            // Already a durable preview of an externalized output; its
            // recorded size and truncation marker are authoritative.
            continue;
        }
        let Some(output) = tool_call
            .get("output")
            .and_then(Value::as_str)
            .map(str::to_string)
        else {
            continue;
        };
        let output_size = output.len();
        let (preview, truncated) = truncate_utf8(&output, UI_TOOL_OUTPUT_PREVIEW_BYTES);
        tool_call.insert("output".to_string(), json!(preview));
        tool_call.insert("output_size".to_string(), json!(output_size));
        tool_call.insert("output_truncated".to_string(), json!(truncated));
    }
}
