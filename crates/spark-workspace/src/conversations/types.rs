//! Request, response and acknowledgement types of the conversation service.

use std::collections::BTreeMap;

use attractor_api::NodeOverride;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use spark_common::forms::FormReply;
use spark_common::settings::ModelSettings;
use spark_storage::conversation::{ChangeBatch, ConversationCommit, EntityRow};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationSummary {
    pub conversation_id: String,
    pub conversation_handle: String,
    #[serde(default)]
    pub inbox_paused: bool,
    /// Only creators in this environment can be identified by conversation ID alone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_by_conversation_id: Option<String>,
    pub project_path: String,
    pub title: String,
    pub created_at: String,
    pub updated_at: String,
    pub revision: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_message_preview: Option<String>,
    /// Whose message the preview is: `user` for one typed into the chat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_message_role: Option<String>,
    /// The runs this chat launched, oldest first, from its flow launches.
    pub launched_run_ids: Vec<String>,
    /// Set on a standing role's conversation, which the Threads list pins first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standing_role: Option<StandingRoleSummary>,
    /// An assistant turn is pending or streaming.
    #[serde(default)]
    pub running: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StandingRoleSummary {
    pub name: String,
    pub title: String,
    pub state: crate::roles::RoleState,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateConversationRequest {
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub created_by_conversation_id: Option<String>,
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub created_by_run_id: Option<String>,
    #[serde(skip)]
    pub created_by_environment_id: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
    #[serde(default)]
    pub detached: bool,
    /// Empty or omitted means the Home project.
    #[serde(default)]
    pub project_path: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    #[serde(default)]
    pub chat_mode: Option<String>,
    /// Optional opening message delivered as a `thread.message` from
    /// `from_conversation_handle`.
    #[serde(default)]
    pub message: Option<String>,
    /// Sender conversation handle for the opening `thread.message`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_conversation_handle: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConversationCreateResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub environment_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub environment_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub can_reply: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recipient: Option<Value>,
    pub conversation_id: String,
    pub conversation_handle: String,
    pub project_path: String,
    pub chat_mode: String,
    pub settings: Value,
    pub effective: Value,
    pub revision: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_accepted: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct ConversationSettingsUpdate {
    #[serde(default)]
    pub expected_revision: Option<String>,
    #[serde(
        default,
        deserialize_with = "spark_common::settings::deserialize_nullable_patch"
    )]
    pub model_settings: Option<Option<ModelSettings>>,
    /// Empty means the conversation's own project, or Home for a new chat.
    #[serde(default)]
    pub project_path: String,
    #[serde(default)]
    pub chat_mode: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct ConversationTurnRequest {
    /// Empty means the conversation's own project, or Home for a new chat.
    #[serde(default)]
    pub project_path: String,
    /// May be empty when the turn carries attachments.
    #[serde(default)]
    pub message: String,
    /// Ids of this conversation's uploads to send with the message.
    #[serde(default)]
    pub attachment_ids: Vec<String>,
    /// Browser-chosen id for the user turn, so the browser can render the
    /// message before the response and a resent request adds no second turn.
    #[serde(default)]
    pub client_turn_id: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    #[serde(default)]
    pub chat_mode: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct ConversationRequestUserInputAnswerRequest {
    pub project_path: String,
    #[serde(default)]
    pub answers: BTreeMap<String, String>,
    /// A form question's typed reply, in place of `answers`.
    #[serde(default)]
    pub form: Option<FormReply>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FlowRunRequestCreateByHandleRequest {
    pub flow_name: String,
    pub summary: String,
    #[serde(default)]
    pub goal: Option<String>,
    #[serde(default)]
    pub launch_context: Option<Value>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub llm_provider: Option<String>,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    #[serde(default)]
    pub node_overrides: Option<BTreeMap<String, NodeOverride>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct FlowRunRequestReviewRequest {
    pub project_path: String,
    pub disposition: String,
    pub message: String,
    #[serde(default)]
    pub flow_name: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub llm_provider: Option<String>,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct RunLaunchRequest {
    pub flow_name: String,
    pub summary: String,
    #[serde(default)]
    pub conversation_handle: Option<String>,
    #[serde(default)]
    pub project_path: Option<String>,
    #[serde(default)]
    pub goal: Option<String>,
    #[serde(default)]
    pub launch_context: Option<Value>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub llm_provider: Option<String>,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    #[serde(default)]
    pub node_overrides: Option<BTreeMap<String, NodeOverride>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunRetryRequest {
    #[serde(default)]
    pub conversation_handle: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunContinueRequest {
    pub start_node: String,
    pub flow_source_mode: String,
    #[serde(default)]
    pub flow_name: Option<String>,
    #[serde(default)]
    pub project_path: Option<String>,
    #[serde(default)]
    pub conversation_handle: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub llm_provider: Option<String>,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PreparedConversationTurn {
    pub conversation_id: String,
    pub project_path: String,
    pub chat_mode: String,
    pub prompt: String,
    pub provider: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    pub user_turn_id: String,
    pub assistant_turn_id: String,
    pub conversation_handle: String,
    /// What the turn runs with, captured at acceptance.
    pub execution_settings: Value,
    pub attachments: Vec<spark_agent_adapter::AgentAttachment>,
}

/// A message's committed acceptance: the ids it recorded and the rows its
/// commits changed. Never the conversation's full state.
#[derive(Debug, Clone, PartialEq)]
pub struct TurnAcceptance {
    pub revision: i64,
    pub user_turn_id: String,
    /// The started turn, or the running turn the message was delivered into.
    pub assistant_turn_id: Option<String>,
    /// `accepted`, `queued`, or `delivery_pending` while a live delivery's
    /// outcome is unrecorded.
    pub status: &'static str,
    pub changes: ChangeBatch,
}

impl TurnAcceptance {
    pub(super) fn from_commit(
        commit: ConversationCommit,
        user_turn_id: String,
        assistant_turn_id: Option<String>,
        status: &'static str,
    ) -> Self {
        Self {
            revision: commit.revision,
            user_turn_id,
            assistant_turn_id,
            status,
            changes: commit.changes,
        }
    }

    pub(super) fn merge(&mut self, commit: ConversationCommit) {
        self.revision = commit.revision;
        self.changes = merge_changes(
            std::mem::replace(&mut self.changes, empty_changes(0)),
            commit.changes,
        );
    }
}

/// A committed mutation's entity result: its revision and changed rows.
#[derive(Debug, Clone, PartialEq)]
pub struct MutationAck {
    pub revision: i64,
    pub changes: ChangeBatch,
}

pub(super) fn empty_changes(watermark: i64) -> ChangeBatch {
    ChangeBatch {
        from_revision: watermark,
        watermark,
        rows: Vec::new(),
    }
}

/// Two entity results as one: each row at its newest revision.
fn merge_changes(first: ChangeBatch, second: ChangeBatch) -> ChangeBatch {
    let mut rows = first.rows;
    for row in second.rows {
        let identity = |candidate: &EntityRow| {
            candidate.kind == row.kind
                && candidate.id == row.id
                && candidate.collection == row.collection
                && candidate.conversation_id == row.conversation_id
        };
        match rows.iter_mut().find(|candidate| identity(candidate)) {
            Some(existing) if existing.revision <= row.revision => *existing = row,
            Some(_) => {}
            None => rows.push(row),
        }
    }
    ChangeBatch {
        from_revision: first.from_revision.min(second.from_revision),
        watermark: first.watermark.max(second.watermark),
        rows,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConversationDeleteResponse {
    pub status: &'static str,
    pub conversation_id: String,
    pub project_path: String,
}
