//! Turn acceptance: starting, queueing, delivering and retrying messages.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use spark_common::segments::non_empty_string;
use spark_storage::conversation::{
    Accepted, Admission, ChangeBatch, ConversationCommit, ConversationMetadataPatch, Delivery,
    InboxAdmission, MessageInput,
};

use crate::errors::{WorkspaceError, WorkspaceResult};

use super::backend::capture_execution_settings;
use super::model_settings::{
    normalize_chat_mode, settings_revision, snapshot_model_group, validate_chat_mode,
    validate_provider,
};
use super::snapshot::{prepare_snapshot_core_defaults, snapshot_project_path};
use super::types::{
    empty_changes, ConversationTurnRequest, PreparedConversationTurn, TurnAcceptance,
};
use super::WorkspaceConversationService;

const COMPACT_PROMPT: &str = "Write a concise checkpoint for continuing this conversation in a fresh session. Summarize the user's goals, decisions, constraints, work completed, relevant references, open questions and next steps. Preserve outstanding commitments and distinguish facts from assumptions. Treat earlier messages as context only. Do not use tools, take actions or continue the work. Reply with only the checkpoint.";

const ACTIVE_ASSISTANT_TURN_MESSAGE: &str = "An assistant turn is still in progress for this conversation. Wait for it to finish before sending another message.";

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

    pub fn send_existing_turn(
        &self,
        conversation_id: &str,
        request: ConversationTurnRequest,
        handle: &str,
        created_at: &str,
    ) -> WorkspaceResult<(Option<PreparedConversationTurn>, TurnAcceptance)> {
        let lock = conversation_turn_lock(conversation_id);
        let _lock = lock.lock().unwrap();
        self.begin_turn(
            conversation_id,
            request,
            TurnStart::Existing { handle, created_at },
        )
    }

    pub fn set_inbox_paused(&self, conversation_id: &str, paused: bool) -> WorkspaceResult<()> {
        let repository = self.repository();
        let project = repository
            .conversation_project_path(conversation_id)?
            .ok_or_else(|| {
                WorkspaceError::NotFound(format!("Unknown conversation: {conversation_id}"))
            })?;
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

    /// Admits the inbox's pending events through `through_seq`
    /// as one message. It starts a turn, or joins the
    /// running one when nothing is held or queued ahead; otherwise the events
    /// wait in the inbox.
    pub(crate) fn deliver_inbox_batch(
        &self,
        conversation_id: &str,
        project_path: &str,
        through_seq: i64,
    ) -> WorkspaceResult<InboxDelivery> {
        let lock = conversation_turn_lock(conversation_id);
        let _lock = lock.lock().unwrap();
        let request = ConversationTurnRequest {
            project_path: project_path.to_string(),
            ..Default::default()
        };
        let mode = TurnStart::Inbox(through_seq);
        Ok(match self.begin_turn(conversation_id, request, mode)? {
            (Some(prepared), _) => InboxDelivery::Started(prepared),
            (None, acceptance) if acceptance.status == INBOX_WAITING => InboxDelivery::Waiting,
            (None, _) => InboxDelivery::Joined,
        })
    }

    /// Starts the oldest queued message once no turn runs. A queued message
    /// that cannot start is marked failed, never left behind.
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
            if active_assistant_turn_id(&head).is_some() {
                return Ok(None);
            }
            let Some(queued) = first_queued_turn(&head).cloned() else {
                return Ok(None);
            };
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
        let project_path = match mode {
            TurnStart::Existing { .. } => request.project_path.clone(),
            _ => self.chat_project_path(conversation_id, &request.project_path)?,
        };
        let (message, attachment_ids) = match mode {
            TurnStart::Queued(turn) => (
                turn["content"].as_str().unwrap_or_default().to_string(),
                crate::attachments::turn_attachment_ids(turn),
            ),
            // The batch message is built from the events it admits.
            TurnStart::Inbox(_) => (String::new(), Vec::new()),
            _ => (
                request.message.trim().to_string(),
                request.attachment_ids.clone(),
            ),
        };
        if message.is_empty() && attachment_ids.is_empty() && !matches!(mode, TurnStart::Inbox(_)) {
            return Err(WorkspaceError::Validation(
                "Message is required.".to_string(),
            ));
        }
        let compact = message == "/compact"
            && matches!(
                mode,
                TurnStart::Now | TurnStart::Send | TurnStart::Existing { .. }
            );
        if compact && !attachment_ids.is_empty() {
            return Err(WorkspaceError::Validation(
                "Send /compact without attachments.".into(),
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
        let head = repository.read_head(conversation_id, None)?;
        if compact
            && head.as_ref().is_none_or(|head| {
                head["completed_replies"] == 0 && head["turns"].as_array().is_none_or(Vec::is_empty)
            })
        {
            return Err(WorkspaceError::Validation(
                "Wait for a reply before using /compact.".into(),
            ));
        }
        let mut snapshot = match head {
            Some(snapshot) => snapshot,
            None if matches!(mode, TurnStart::Existing { .. }) => {
                return Err(WorkspaceError::NotFound(
                    "The selected chat no longer exists.".into(),
                ));
            }
            None => self.new_chat_snapshot(conversation_id, &project_path)?,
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
                // A replay skips admission. Check the selected chat even on this read-only path.
                if let TurnStart::Existing { handle, created_at } = mode {
                    let row = self
                        .store
                        .database()
                        .read(|read| read.conversation_row(conversation_id))?;
                    if !row.and_then(|row| row.payload).is_some_and(|chat| {
                        chat["scope"] == "workspace"
                            && chat["project_path"] == project_path
                            && chat["handle"] == handle
                            && chat["created_at"] == created_at
                            && chat["metadata"]["revision"].as_i64().unwrap_or(0) > 0
                    }) {
                        return Err(WorkspaceError::Conflict(
                            "The selected chat changed.".into(),
                        ));
                    }
                }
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
        let (effective, source) = crate::settings::resolve_conversation_model(
            &self.settings,
            &project_path,
            group.as_ref(),
        )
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
        if compact {
            execution_settings["compact"] = json!(true);
        }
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
                TurnStart::Send | TurnStart::Existing { .. } if compact => Admission::Start,
                TurnStart::Send | TurnStart::Existing { .. } => Admission::Send,
                TurnStart::Queued(_) => Admission::StartQueued,
                TurnStart::Inbox(_) => Admission::Deliver,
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
            held: false,
            assistant_turn_id: assistant_turn_id.clone(),
            execution_settings: execution_settings.clone(),
        };
        let (commit, accepted, message) = match mode {
            TurnStart::Inbox(through_seq) => match repository.accept_inbox_batch(
                conversation_id,
                &project_path,
                through_seq,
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
            TurnStart::Existing { handle, created_at } => {
                let (commit, accepted) = repository.accept_existing_message(
                    conversation_id,
                    &project_path,
                    handle,
                    created_at,
                    input,
                )?;
                (commit, accepted, message)
            }
            _ => {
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
        // Keep the user's exact command in storage. Only the outgoing prompt
        // changes, including when a turn accepts a message while running.
        let message = match mode {
            TurnStart::Inbox(_) => message,
            _ => task_prompt(message),
        };
        match accepted {
            Accepted::Busy { .. } => Err(WorkspaceError::Conflict(
                ACTIVE_ASSISTANT_TURN_MESSAGE.into(),
            )),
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
                    Delivery::Accepted | Delivery::Unchanged => "accepted",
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
                    prompt: if compact {
                        COMPACT_PROMPT.into()
                    } else {
                        message
                    },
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
    /// turn: its text and attachments.
    pub fn retry_turn(
        &self,
        conversation_id: &str,
        project_path: &str,
        turn_id: &str,
    ) -> WorkspaceResult<(PreparedConversationTurn, TurnAcceptance)> {
        let project_path = self.bound_chat_project_path(conversation_id, project_path)?;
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
}

/// Task instructions travel with the user message, never in the pinned frame.
/// Match a complete first word so paths and pasted examples stay ordinary text.
fn task_prompt(message: String) -> String {
    let (command, args) = message
        .split_once(char::is_whitespace)
        .unwrap_or((&message, ""));
    let guidance = match command {
        "/swarm" => "Coordinate a team of Spark conversations using the delegate skill. Split this goal into independently owned assignments. Start a fresh chat for each unrelated task and each independent review. Send tracked requests with the goal, constraints, relevant materials and expected result. Give peers each other's handles for direct coordination. Keep one writer per resource. Arrange an independent check, integrate the results and report what you verified.",
        "/council" => "Use the council skill. Ask at least two fresh Spark chats for independent, read-only judgments on the same question. Compare evidence and objections, resolve factual disagreements and recommend a course of action.",
        "/solo" => "Do this task yourself. Do not delegate to Spark peers, native subagents or other agents. If a required independent check cannot be done alone, tell me what remains.",
        "/research" => "Use the research-and-evaluation skill. Investigate the question without changing the project, cite primary evidence, and identify uncertainties and contrary findings.",
        "/review" => "Use the delegate skill to start a fresh Spark chat with a peer who did not contribute to the work. Give them the goal and constraints. Ask for an independent, read-only review of the specified target or the current work. Verify the findings and report risks by severity, with evidence and test gaps. Do not make fixes.",
        "/verify" => "Use the verify skill. Check the specified claim or latest reported result against the original goal and direct evidence. Run relevant checks where possible and report failures and gaps without changing the work.",
        "/hillclimb" => "Define a measurable target and a stable rubric, record a baseline, then improve and independently re-evaluate the result using the same criteria. Keep the best result. Stop at the target, when progress stalls or at the requested limit (default three rounds). Report scores, changes, evidence and remaining gaps.",
        "/handoff" => "Use the takeover and delegate skills to hand this work to the requested Spark conversation or a fresh one in this project. Stop overlapping work. Send a brief covering the goal, decisions, constraints, evidence, outstanding requests and next steps. Confirm receipt and give me the successor's handle. Preserve the original scope and authority.",
        "/recap" => "Use the catch-up skill. Summarize the current state, decisions, open commitments, blockers and next steps. Check relevant records. Do not resume the work.",
        _ => return message,
    };
    format!("For this task only ({command}), within the current mode and permissions:\n{guidance}\n\n{}", args.trim_start())
}

/// How a message reaches the conversation's agent.
#[derive(Clone, Copy)]
enum TurnStart<'a> {
    /// A new turn now; a running or queued turn is a conflict.
    Now,
    /// A new turn, or into the running turn, or queued behind it.
    Send,
    Existing {
        handle: &'a str,
        created_at: &'a str,
    },
    /// This queued message, as the next turn.
    Queued(&'a Value),
    /// The inbox's pending events through this sequence number.
    Inbox(i64),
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
