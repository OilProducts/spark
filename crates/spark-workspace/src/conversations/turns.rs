//! Turn acceptance: starting, queueing, delivering and retrying messages.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use spark_common::segments::non_empty_string;
use spark_storage::conversation::{
    Accepted, Admission, ChangeBatch, ConversationCommit, ConversationMetadataPatch, Delivery,
    InboxAdmission, MessageInput,
};
use spark_storage::workspace_records::RecordRepository;

use crate::errors::{WorkspaceError, WorkspaceResult};

use super::backend::capture_execution_settings;
use super::model_settings::{
    normalize_chat_mode, settings_revision, snapshot_model_group, validate_chat_mode,
    validate_provider,
};
use super::snapshot::{prepare_snapshot_core_defaults, shell_snapshot, snapshot_project_path};
use super::types::{
    empty_changes, ConversationTurnRequest, PreparedConversationTurn, TurnAcceptance,
};
use super::WorkspaceConversationService;

const ACTIVE_ASSISTANT_TURN_MESSAGE: &str = "An assistant turn is still in progress for this conversation. Wait for it to finish before sending another message.";

const ROLE_STOPPED_MESSAGE: &str = "This role is stopped. Start it to run a turn.";

impl WorkspaceConversationService {
    /// Starts a turn now. A running or queued turn is a conflict.
    pub fn start_turn(
        &self,
        conversation_id: &str,
        request: ConversationTurnRequest,
    ) -> WorkspaceResult<(PreparedConversationTurn, TurnAcceptance)> {
        let lock = conversation_turn_lock(conversation_id);
        let _lock = lock.lock().unwrap();
        match self.begin_turn(conversation_id, request, TurnStart::Now)? {
            (Some(prepared), acceptance) => Ok((prepared, acceptance)),
            (None, _) => Err(WorkspaceError::Internal(
                "a turn start produced no turn".to_string(),
            )),
        }
    }

    /// Sends a message: it starts a turn, or while a turn runs it is
    /// delivered into that turn or queued to start after it. Returns the
    /// started turn, if any, to complete.
    pub fn send_turn(
        &self,
        conversation_id: &str,
        request: ConversationTurnRequest,
    ) -> WorkspaceResult<(Option<PreparedConversationTurn>, TurnAcceptance)> {
        let lock = conversation_turn_lock(conversation_id);
        let _lock = lock.lock().unwrap();
        self.begin_turn(conversation_id, request, TurnStart::Send)
    }

    pub fn set_inbox_paused(&self, conversation_id: &str, paused: bool) -> WorkspaceResult<()> {
        let repository = self.repository();
        let project = repository
            .conversation_project_path(conversation_id)?
            .ok_or_else(|| {
                WorkspaceError::NotFound(format!("Unknown conversation: {conversation_id}"))
            })?;
        let home = self.store.home_dir();
        let project_id = repository.project_paths(&project)?.project_id;
        if (conversation_id.starts_with("mission-")
            && RecordRepository::missions(home, &project_id)
                .read(conversation_id)?
                .is_some())
            || (conversation_id.starts_with("role-")
                && crate::roles::WorkspaceRoleService::load_for_conversation(
                    &RecordRepository::roles(home, &project_id),
                    conversation_id,
                )?
                .is_some())
        {
            return Err(WorkspaceError::Conflict(
                "Only ordinary chats support pausing inbox delivery.".into(),
            ));
        }
        {
            let lock = conversation_turn_lock(conversation_id);
            let _lock = lock.lock().unwrap();
            repository.set_inbox_paused(conversation_id, &project, paused)?;
        }
        // Delivery takes the same turn lock and rechecks the pause at admission.
        if !paused {
            crate::inbox::process_conversation(&self.settings, &self.store, conversation_id)?;
        }
        Ok(())
    }

    /// Admits the inbox's pending events through `through_seq`, after
    /// `begin` when given, as one message: it starts a turn, or joins the
    /// running one when nothing is held or queued ahead; otherwise the events
    /// wait in the inbox.
    pub(crate) fn deliver_inbox_batch(
        &self,
        conversation_id: &str,
        project_path: &str,
        through_seq: i64,
        begin: Option<&str>,
    ) -> WorkspaceResult<InboxDelivery> {
        let lock = conversation_turn_lock(conversation_id);
        let _lock = lock.lock().unwrap();
        let request = ConversationTurnRequest {
            project_path: project_path.to_string(),
            ..Default::default()
        };
        let mode = TurnStart::Inbox { through_seq, begin };
        Ok(match self.begin_turn(conversation_id, request, mode)? {
            (Some(prepared), _) => InboxDelivery::Started(prepared),
            (None, acceptance) if acceptance.status == INBOX_WAITING => InboxDelivery::Waiting,
            (None, _) => InboxDelivery::Joined,
        })
    }

    /// Starts the oldest queued message once no turn runs. A queued message
    /// that cannot start is marked failed, never left behind. A stopped
    /// role keeps its queued messages without a turn; a closed mission's
    /// fail, since it never takes another turn.
    pub(crate) fn start_queued_turn(
        &self,
        conversation_id: &str,
        project_path: &str,
    ) -> WorkspaceResult<Option<(PreparedConversationTurn, TurnAcceptance)>> {
        let lock = conversation_turn_lock(conversation_id);
        let _lock = lock.lock().unwrap();
        let repository = self.repository();
        loop {
            let Some(head) = repository.read_head(conversation_id, Some(project_path))? else {
                return Ok(None);
            };
            if active_assistant_turn_id(&head).is_some()
                || self.role_stopped(project_path, conversation_id)
            {
                return Ok(None);
            }
            let Some(queued) = first_queued_turn(&head).cloned() else {
                return Ok(None);
            };
            if self.mission_closed(project_path, conversation_id) {
                repository.fail_queued_message(
                    conversation_id,
                    project_path,
                    queued["id"].as_str().unwrap_or_default(),
                    "Not sent: the mission closed.",
                )?;
                continue;
            }
            let request = ConversationTurnRequest {
                project_path: project_path.to_string(),
                ..Default::default()
            };
            match self.begin_turn(conversation_id, request, TurnStart::Queued(&queued)) {
                Ok((Some(prepared), acceptance)) => return Ok(Some((prepared, acceptance))),
                Ok((None, _)) => return Ok(None),
                // A failed turn's execution has yet to settle; its run starts
                // the message once it does.
                Err(WorkspaceError::Conflict(message))
                    if message == ACTIVE_ASSISTANT_TURN_MESSAGE =>
                {
                    return Ok(None)
                }
                Err(error) => {
                    repository.fail_queued_message(
                        conversation_id,
                        project_path,
                        queued["id"].as_str().unwrap_or_default(),
                        &format!("Not sent: {error}"),
                    )?;
                }
            }
        }
    }

    /// Writes the message into the running turn. The turn reports an
    /// accepted message through its own event stream, so the transcript
    /// shows it before any output that follows it.
    fn deliver_live(
        &self,
        conversation_id: &str,
        project_path: &str,
        message_id: &str,
        message: &str,
    ) -> bool {
        self.agent_turn_backend
            .send_message(project_path, conversation_id, message_id, message)
    }

    /// Accepts a message: validates it against the conversation's head
    /// (metadata and in-flight turns, never history) and commits the user
    /// turn with its pending assistant turn, queue position or live
    /// delivery in one transaction. History, frame and prompt are built
    /// after acceptance, when the turn executes.
    ///
    /// Caller holds the conversation's turn lock from here through the commit.
    fn begin_turn(
        &self,
        conversation_id: &str,
        request: ConversationTurnRequest,
        mode: TurnStart,
    ) -> WorkspaceResult<(Option<PreparedConversationTurn>, TurnAcceptance)> {
        let project_path = self.chat_project_path(conversation_id, &request.project_path)?;
        let (message, attachment_ids) = match mode {
            TurnStart::Queued(turn) => (
                turn["content"].as_str().unwrap_or_default().to_string(),
                crate::attachments::turn_attachment_ids(turn),
            ),
            // The batch message is built from the events it admits.
            TurnStart::Inbox { .. } => (String::new(), Vec::new()),
            _ => (
                request.message.trim().to_string(),
                request.attachment_ids.clone(),
            ),
        };
        let inbox = match mode {
            TurnStart::Inbox { through_seq, begin } => Some((through_seq, begin)),
            _ => None,
        };
        if message.is_empty() && attachment_ids.is_empty() && inbox.is_none() {
            return Err(WorkspaceError::Validation(
                "Message is required.".to_string(),
            ));
        }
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

        let repository = self.repository();
        let mut snapshot = match repository.read_head(conversation_id, None)? {
            Some(head) => head,
            None => shell_snapshot(conversation_id, &project_path),
        };
        let actual_project_path =
            snapshot_project_path(&snapshot).unwrap_or_else(|| project_path.clone());
        if actual_project_path != project_path {
            return Err(WorkspaceError::Validation(
                "Conversation is already bound to a different project path.".to_string(),
            ));
        }

        // What the browser submitted under its turn id, so a resend can be
        // told apart from a different message reusing the id.
        let request_sha256 = spark_common::project::sha256_hex(
            json!([
                message,
                attachment_ids,
                request.provider,
                request.model,
                request.reasoning_effort,
                request.chat_mode,
            ])
            .to_string()
            .as_bytes(),
        );
        if let Some(client_turn_id) = request.client_turn_id.as_deref() {
            // The id becomes a stored turn id, so it gets the same rules as other client ids.
            spark_common::settings::validate_client_id(client_turn_id).map_err(|_| {
                WorkspaceError::Validation(
                    "client_turn_id must contain 1–80 ASCII letters, digits, underscores or hyphens."
                        .to_string(),
                )
            })?;
            // An accepted message is durable as its user turn or, accepted
            // into a running turn, as that turn's user-message segment. A
            // resend of the same request answers with its original acceptance.
            if let Some(acceptance) =
                self.existing_acceptance(conversation_id, client_turn_id, &request_sha256)?
            {
                return Ok((None, acceptance));
            }
        }
        prepare_snapshot_core_defaults(&mut snapshot, conversation_id, &project_path);
        let current_chat_mode = normalize_chat_mode(
            snapshot
                .get("chat_mode")
                .and_then(Value::as_str)
                .unwrap_or("chat"),
        );
        let effective_chat_mode = chat_mode.unwrap_or(current_chat_mode.clone());
        let mut settings_patch = ConversationMetadataPatch::default();
        if effective_chat_mode != current_chat_mode {
            settings_patch.chat_mode = Some(effective_chat_mode.clone());
        }
        set_string(&mut snapshot, "chat_mode", &effective_chat_mode);
        let explicit = self.explicit_model_group(
            &snapshot,
            &project_path,
            provider.as_deref(),
            request.model.as_deref(),
            request.reasoning_effort.as_deref(),
        )?;
        if let Some(group) = explicit.as_ref() {
            settings_patch.model_settings = Some(Some(group.clone()));
            snapshot["model_settings"] = json!(group);
        }
        let group = snapshot_model_group(&snapshot)?;
        let (effective, source) = self
            .resolve_model_settings(&snapshot, &project_path, group.as_ref())
            .map_err(|(_, error)| error)?
            .ok_or_else(|| {
                WorkspaceError::Validation(spark_common::settings::NO_MODEL_SELECTED_ERROR.into())
            })?;
        let mut execution_settings = capture_execution_settings(&self.settings, &effective)?;
        let effective_provider = effective.provider.clone().ok_or_else(|| {
            WorkspaceError::Validation(spark_common::settings::NO_MODEL_SELECTED_ERROR.into())
        })?;
        let effective_model = effective.model.clone();
        let effective_reasoning_effort = effective.reasoning_effort.clone();
        execution_settings["source"] = json!(source);
        execution_settings["chat_mode"] = json!(effective_chat_mode);
        // The provider that runs it, which files the thread it reports.
        execution_settings["provider"] = json!(effective_provider);
        // Compatibility projection only; new turns resolve the authored group above.
        if snapshot["provider"] != json!(effective_provider) {
            settings_patch.provider = Some(effective_provider.clone());
        }
        if snapshot["model"] != json!(effective_model) {
            settings_patch.model = Some(effective_model.clone());
        }
        if snapshot["reasoning_effort"] != json!(effective_reasoning_effort) {
            settings_patch.reasoning_effort = Some(effective_reasoning_effort.clone());
        }
        // A stopped standing role holds messages until it is started again.
        let held = self.role_stopped(&project_path, conversation_id);
        let attachments =
            self.resolve_turn_attachments(conversation_id, &project_path, &attachment_ids)?;
        validate_provider_attachments(&effective_provider, &attachments)?;
        let user_turn_id = match mode {
            TurnStart::Queued(turn) => turn["id"].as_str().unwrap_or_default().to_string(),
            _ => request
                .client_turn_id
                .clone()
                .unwrap_or_else(|| format!("turn-{}", uuid::Uuid::new_v4().simple())),
        };
        let assistant_turn_id = format!("turn-{}", uuid::Uuid::new_v4().simple());
        let input = MessageInput {
            admission: match mode {
                TurnStart::Now => Admission::Start,
                TurnStart::Send => Admission::Send,
                TurnStart::Queued(_) => Admission::StartQueued,
                TurnStart::Inbox { .. } => Admission::Deliver,
            },
            user_turn_id: user_turn_id.clone(),
            content: message.clone(),
            // The accepted message owns its uploads from this commit on.
            attachments: (!attachments.is_empty()).then(|| {
                attachments
                    .iter()
                    .map(crate::attachments::turn_attachment_reference)
                    .collect()
            }),
            client_request_sha256: request
                .client_turn_id
                .is_some()
                .then(|| request_sha256.clone()),
            expected_settings_revision: settings_revision(&snapshot),
            settings: settings_patch,
            held,
            assistant_turn_id: assistant_turn_id.clone(),
            execution_settings: execution_settings.clone(),
        };
        let (commit, accepted, message) = match inbox {
            Some((through_seq, begin)) => match repository.accept_inbox_batch(
                conversation_id,
                &project_path,
                through_seq,
                begin,
                input,
            )? {
                (commit, Some(InboxAdmission { accepted, message }))
                    if !matches!(accepted, Accepted::Busy { .. }) =>
                {
                    (commit, accepted, message)
                }
                // Nothing pending, or held or queued behind other messages:
                // the events wait in the inbox.
                _ => {
                    return Ok((
                        None,
                        TurnAcceptance {
                            revision: 0,
                            user_turn_id,
                            assistant_turn_id: None,
                            status: INBOX_WAITING,
                            changes: empty_changes(0),
                        },
                    ))
                }
            },
            None => {
                let (commit, accepted) =
                    repository.accept_message(conversation_id, &project_path, input)?;
                (commit, accepted, message)
            }
        };
        let committed = |commit: Option<ConversationCommit>| {
            commit.ok_or_else(|| {
                WorkspaceError::Internal("an accepted message committed nothing".to_string())
            })
        };
        match accepted {
            Accepted::Busy { held } => Err(WorkspaceError::Conflict(if held {
                ROLE_STOPPED_MESSAGE.to_string()
            } else {
                ACTIVE_ASSISTANT_TURN_MESSAGE.to_string()
            })),
            // The execution settings came from older settings: read them again.
            Accepted::SettingsChanged => self.begin_turn(conversation_id, request, mode),
            Accepted::NotQueued => Err(WorkspaceError::Conflict(
                "The queued message is no longer queued.".to_string(),
            )),
            Accepted::Queued => Ok((
                None,
                TurnAcceptance::from_commit(committed(commit)?, user_turn_id, None, "queued"),
            )),
            Accepted::DeliveryPending { running_turn_id } => {
                // Accepted durably before delivery: the message is the running
                // turn's user-message segment, pending until delivery resolves.
                // Live paths take text, so attachments go as file references.
                let live_message =
                    spark_agent_adapter::attachments::message_with_attachment_references(
                        &message,
                        &attachments,
                    );
                let delivered =
                    self.deliver_live(conversation_id, &project_path, &user_turn_id, &live_message);
                let mut acceptance = TurnAcceptance::from_commit(
                    committed(commit)?,
                    user_turn_id.clone(),
                    delivered.then_some(running_turn_id),
                    "delivery_pending",
                );
                // The outcome may fail to record; the message then stays
                // visibly pending delivery rather than being resent.
                let (outcome, delivery) = repository.record_message_delivery(
                    conversation_id,
                    &project_path,
                    &user_turn_id,
                    delivered,
                )?;
                if let Some(outcome) = outcome {
                    acceptance.merge(outcome);
                }
                acceptance.status = match delivery {
                    Delivery::Queued => "queued",
                    Delivery::Accepted | Delivery::Unchanged | Delivery::Rejected => "accepted",
                };
                Ok((None, acceptance))
            }
            Accepted::Started {
                conversation_handle,
            } => {
                let prepared = PreparedConversationTurn {
                    conversation_id: conversation_id.to_string(),
                    project_path: project_path.clone(),
                    chat_mode: effective_chat_mode,
                    prompt: message,
                    provider: effective_provider,
                    model: effective_model,
                    reasoning_effort: effective_reasoning_effort,
                    user_turn_id: user_turn_id.clone(),
                    assistant_turn_id: assistant_turn_id.clone(),
                    conversation_handle,
                    execution_settings,
                    attachments,
                };
                Ok((
                    Some(prepared),
                    TurnAcceptance::from_commit(
                        committed(commit)?,
                        user_turn_id,
                        Some(assistant_turn_id),
                        "accepted",
                    ),
                ))
            }
        }
    }

    /// The acceptance a message under `client_turn_id` already has, if any.
    /// The same request gets it again; a different one reusing the id is a
    /// conflict.
    fn existing_acceptance(
        &self,
        conversation_id: &str,
        client_turn_id: &str,
        request_sha256: &str,
    ) -> WorkspaceResult<Option<TurnAcceptance>> {
        let repository = self.repository();
        let segment_id = format!("segment-user-message-{client_turn_id}");
        let (accepted, assistant_turn_id, status) =
            if let Some(turn) = repository.read_turn(conversation_id, client_turn_id)? {
                let status = if turn["status"] == "queued" {
                    "queued"
                } else {
                    "accepted"
                };
                let assistant = turn["assistant_turn_id"].as_str().map(str::to_string);
                (turn, assistant, status)
            } else if let Some(segment) = repository.read_segment(conversation_id, &segment_id)? {
                let status = if segment["status"] == "delivery_pending" {
                    "delivery_pending"
                } else {
                    "accepted"
                };
                let running = segment["turn_id"].as_str().map(str::to_string);
                (segment, running, status)
            } else {
                return Ok(None);
            };
        if accepted["client_request_sha256"] != json!(request_sha256) {
            return Err(WorkspaceError::TurnIdConflict(
                "turn_id_conflict: client_turn_id was already used for a different message."
                    .to_string(),
            ));
        }
        let rows = repository.store().database().read(|read| {
            let mut rows = Vec::new();
            rows.extend(read.turn_row(conversation_id, client_turn_id)?);
            rows.extend(read.segment_row(conversation_id, &segment_id)?);
            if let Some(assistant) = assistant_turn_id.as_deref() {
                rows.extend(read.turn_row(conversation_id, assistant)?);
            }
            Ok((read.watermark(), rows))
        })?;
        let (watermark, rows) = rows;
        let revision = rows
            .iter()
            .map(|row| row.revision)
            .min()
            .unwrap_or(watermark);
        Ok(Some(TurnAcceptance {
            revision,
            user_turn_id: client_turn_id.to_string(),
            assistant_turn_id,
            status,
            changes: ChangeBatch {
                from_revision: watermark,
                watermark,
                rows,
            },
        }))
    }

    /// Starts a new turn that resends the user input of a failed assistant
    /// turn: its text, including a mission's delivered prompt, and attachments.
    pub fn retry_turn(
        &self,
        conversation_id: &str,
        project_path: &str,
        turn_id: &str,
    ) -> WorkspaceResult<(PreparedConversationTurn, TurnAcceptance)> {
        let project_path = self.bound_chat_project_path(conversation_id, project_path)?;
        // A closed mission's agent stays stopped.
        if self.mission_closed(&project_path, conversation_id) {
            return Err(WorkspaceError::Conflict(
                "The mission is closed, so its agent can't be restarted.".to_string(),
            ));
        }
        let repository = self.repository();
        let failed = repository
            .read_turn(conversation_id, turn_id)?
            .filter(|turn| turn["role"] == "assistant")
            .ok_or_else(|| WorkspaceError::NotFound(format!("Unknown turn: {turn_id}")))?;
        if failed["status"] != "failed" {
            return Err(WorkspaceError::Conflict(
                "Only a failed turn can be retried.".to_string(),
            ));
        }
        let user = match failed["parent_turn_id"].as_str() {
            Some(id) => repository.read_turn(conversation_id, id)?,
            None => None,
        }
        .ok_or_else(|| {
            WorkspaceError::Validation("The failed turn has no message to retry.".to_string())
        })?;
        self.start_turn(
            conversation_id,
            ConversationTurnRequest {
                project_path,
                message: user["content"].as_str().unwrap_or_default().to_string(),
                attachment_ids: crate::attachments::turn_attachment_ids(&user),
                ..Default::default()
            },
        )
    }

    /// Whether the conversation has an assistant turn pending or streaming.
    pub(crate) fn turn_in_flight(&self, conversation_id: &str, project_path: &str) -> bool {
        matches!(
            self.repository().read_head(conversation_id, Some(project_path)),
            Ok(Some(head)) if active_assistant_turn_id(&head).is_some()
        )
    }

    /// Whether this is a stopped standing role's conversation.
    pub(super) fn role_stopped(&self, project_path: &str, conversation_id: &str) -> bool {
        crate::roles::WorkspaceRoleService::new(self.settings.clone(), self.store.clone())
            .conversation_role(project_path, conversation_id)
            .is_some_and(|role| role.stopped_at.is_some())
    }

    /// Whether this is a closed mission's conversation. Reads the record
    /// without its lock, so it is safe under the turn lock.
    fn mission_closed(&self, project_path: &str, conversation_id: &str) -> bool {
        crate::missions::WorkspaceMissionService::new(self.settings.clone(), self.store.clone())
            .conversation_mission(project_path, conversation_id)
            .is_some_and(|mission| mission.closed.is_some())
    }
}

/// How a message reaches the conversation's agent.
#[derive(Clone, Copy)]
enum TurnStart<'a> {
    /// A new turn now; a running or queued turn is a conflict.
    Now,
    /// A new turn, or into the running turn, or queued behind it.
    Send,
    /// This queued message, as the next turn.
    Queued(&'a Value),
    /// The inbox's pending events through `through_seq`, after `begin`.
    Inbox {
        through_seq: i64,
        begin: Option<&'a str>,
    },
}

/// The acceptance status of an inbox batch left waiting in the inbox.
const INBOX_WAITING: &str = "waiting";

/// What delivering an inbox batch did.
pub(crate) enum InboxDelivery {
    /// It started this turn.
    Started(PreparedConversationTurn),
    /// It was accepted into the running turn.
    Joined,
    /// Nothing was pending, or it waits in the inbox for the next turn.
    Waiting,
}

/// Held from deciding whether a message starts, joins or queues behind a
/// turn through the commit that records it.
pub(super) fn conversation_turn_lock(conversation_id: &str) -> Arc<Mutex<()>> {
    static LOCKS: std::sync::OnceLock<Mutex<BTreeMap<String, Arc<Mutex<()>>>>> =
        std::sync::OnceLock::new();
    // ponytail: one small entry per conversation for the process's lifetime.
    LOCKS
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .entry(conversation_id.to_string())
        .or_default()
        .clone()
}

fn queued_turns(snapshot: &Value) -> impl Iterator<Item = &Value> {
    snapshot["turns"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|turn| turn["status"] == "queued")
}

fn first_queued_turn(snapshot: &Value) -> Option<&Value> {
    // An inbox batch declined by a running agent is queued as a user turn.
    queued_turns(snapshot)
        .find(|turn| snapshot["inbox_paused"] != true || turn.get("inbox_events").is_none())
}

fn active_assistant_turn_id(snapshot: &Value) -> Option<String> {
    snapshot
        .get("turns")
        .and_then(Value::as_array)?
        .iter()
        .find_map(|turn| {
            let object = turn.as_object()?;
            if object.get("role").and_then(Value::as_str) != Some("assistant") {
                return None;
            }
            match object.get("status").and_then(Value::as_str) {
                Some("pending" | "streaming") => {
                    object.get("id").and_then(Value::as_str).map(str::to_string)
                }
                _ => None,
            }
        })
}

/// Codex and Claude Code take images only in the formats both accept
/// natively; anything else is rejected, never dropped. Native providers
/// read every attachment as a file, so they take any.
fn validate_provider_attachments(
    provider: &str,
    attachments: &[spark_agent_adapter::AgentAttachment],
) -> WorkspaceResult<()> {
    let provider_label = match provider.trim().to_ascii_lowercase().as_str() {
        "codex" => "Codex",
        "claude-code" | "claude_code" => "Claude Code",
        _ => return Ok(()),
    };
    if let Some(image) = attachments.iter().find(|attachment| {
        attachment.media_type.starts_with("image/") && !attachment.is_native_image()
    }) {
        return Err(WorkspaceError::Validation(format!(
            "{provider_label} cannot take {} images ({}). Use PNG, JPEG, GIF or WebP.",
            image.media_type, image.filename
        )));
    }
    Ok(())
}

fn set_string(snapshot: &mut Value, key: &str, value: &str) {
    if let Some(object) = snapshot.as_object_mut() {
        object.insert(key.to_string(), json!(value));
    }
}
