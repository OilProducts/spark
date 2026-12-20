use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use spark_common::events::TurnStreamEvent;
use spark_common::forms::FormReply;
use time::OffsetDateTime;

use crate::attachments::AgentAttachment;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UserTurn {
    pub content: String,
    /// A fork or checkpoint needs text context when starting a new native session.
    #[serde(skip)]
    pub replay: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<AgentAttachment>,
    #[serde(with = "time::serde::rfc3339")]
    pub timestamp: OffsetDateTime,
}

impl UserTurn {
    pub fn new(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            replay: false,
            attachments: Vec::new(),
            timestamp: OffsetDateTime::now_utc(),
        }
    }

    pub fn text(&self) -> String {
        self.content.clone()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AssistantTurn {
    pub content: String,
    /// A fork or checkpoint needs text context when starting a new native session.
    #[serde(skip)]
    pub replay: bool,
    #[serde(with = "time::serde::rfc3339")]
    pub timestamp: OffsetDateTime,
}

impl AssistantTurn {
    pub fn new(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            replay: false,
            timestamp: OffsetDateTime::now_utc(),
        }
    }

    pub fn text(&self) -> String {
        self.content.clone()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "snake_case")]
pub enum HistoryTurn {
    User(UserTurn),
    Assistant(AssistantTurn),
}

impl HistoryTurn {
    pub fn requires_replay(&self) -> bool {
        match self {
            Self::User(turn) => turn.replay,
            Self::Assistant(turn) => turn.replay,
        }
    }
}

/// Metadata key for system instructions pinned to every turn of a
/// conversation. Backends pass them as system instructions, never as prompt
/// text, so compaction cannot drop them.
pub const AGENT_INSTRUCTIONS_METADATA_KEY: &str = "spark.agent.instructions";

/// Metadata key for the active project path; every agent process and
/// shell a turn starts sees it as `SPARK_PROJECT_PATH`.
pub const PROJECT_PATH_METADATA_KEY: &str = "spark.runtime.project_path";

/// Metadata key for the project work area; every agent process and
/// shell a turn starts sees it as `SPARK_PROJECT_WORK_DIR`.
pub const PROJECT_WORK_DIR_METADATA_KEY: &str = "spark.runtime.project_work_dir";

/// Metadata key for the active conversation's handle; every agent process and
/// shell a turn starts sees it as `SPARK_CONVERSATION_HANDLE`.
pub const CONVERSATION_HANDLE_METADATA_KEY: &str = "spark.runtime.conversation_handle";

/// The environment a turn binds for its agent processes: this Spark's home
/// and API, so `spark` reaches it from every backend, and the metadata's
/// ambient session bindings.
pub(crate) fn agent_turn_env(request: Option<&AgentTurnRequest>) -> BTreeMap<String, OsString> {
    let binding = |key: &str| {
        request?
            .metadata
            .get(key)?
            .as_str()
            .map(str::trim)
            .filter(|value| !value.is_empty())
    };
    let identity =
        request.map(|turn| crate::AgentSession::Conversation(turn.conversation_id.clone()));
    let session = [
        (
            PROJECT_PATH_METADATA_KEY,
            spark_common::project::PROJECT_PATH_ENV,
        ),
        (
            PROJECT_WORK_DIR_METADATA_KEY,
            spark_common::project::PROJECT_WORK_DIR_ENV,
        ),
        (
            CONVERSATION_HANDLE_METADATA_KEY,
            spark_common::project::CONVERSATION_HANDLE_ENV,
        ),
    ];
    crate::process_env::session_environment(None, identity)
        .into_iter()
        .filter(|(key, _)| key != "PATH")
        .chain(session.into_iter().map(|(meta_key, env_key)| {
            // A missing binding must not expose a parent agent's identity.
            (
                env_key.to_string(),
                OsString::from(binding(meta_key).unwrap_or_default()),
            )
        }))
        .collect()
}

pub type AgentTurnEventSink = Arc<dyn Fn(TurnStreamEvent) + Send + Sync + 'static>;

/// Deferred conversation-history builder invoked by adapters only when a
/// resumed provider session cannot continue and falls back to a fresh session
/// within the same turn.
pub type LazyHistoryLoader =
    Arc<dyn Fn() -> Result<Vec<HistoryTurn>, AgentError> + Send + Sync + 'static>;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentTurnRequest {
    pub conversation_id: String,
    pub project_path: String,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<HistoryTurn>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_mode: Option<String>,
    #[serde(default)]
    pub metadata: BTreeMap<String, Value>,
}

impl AgentTurnRequest {
    pub(crate) fn is_compaction(&self) -> bool {
        self.metadata
            .get("spark.execution.settings")
            .is_some_and(|settings| settings["compact"] == true)
    }

    /// Codex and Claude normally rely on their native threads. Fresh sessions
    /// need the actual text to summarize, or to continue a checkpoint or fork.
    pub(crate) fn native_prompt(&self, fresh: bool) -> std::borrow::Cow<'_, str> {
        let replay = self
            .history
            .first()
            .is_some_and(HistoryTurn::requires_replay);
        if fresh && (self.is_compaction() || replay) {
            if let Some(context) = crate::acp::fresh_context(&self.history, &[], usize::MAX) {
                return format!("{context}\n\n---\n\n{}", self.prompt).into();
            }
        }
        self.prompt.as_str().into()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentRequestUserInputAnswerRequest {
    pub conversation_id: String,
    pub project_path: String,
    pub request_id: String,
    pub assistant_turn_id: String,
    #[serde(default)]
    pub answers: BTreeMap<String, String>,
    /// A form question's typed reply, in place of `answers`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub form: Option<FormReply>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_user_input: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<HistoryTurn>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_mode: Option<String>,
    #[serde(default)]
    pub metadata: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentRawLogLine {
    pub direction: String,
    pub line: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentThreadResumeFailure {
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentTurnOutput {
    #[serde(default)]
    pub events: Vec<TurnStreamEvent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_assistant_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_usage: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_usage_breakdown: Option<Value>,
    #[serde(default)]
    pub raw_log_lines: Vec<AgentRawLogLine>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_resume_failure: Option<AgentThreadResumeFailure>,
}

pub trait AgentTurnBackend: Send + Sync {
    fn interrupt_turn(&self, _project_path: &str, _conversation_id: &str) -> bool {
        false
    }

    /// Closes any idle persistent session kept for this conversation.
    fn close_session(&self, _project_path: &str, _conversation_id: &str) {}

    /// Whether a parked ACP session for this conversation has buffered
    /// unsolicited post-`end_turn` activity waiting for a continuation turn.
    fn has_pending_acp_continuation(&self, _project_path: &str, _conversation_id: &str) -> bool {
        false
    }

    /// Streams an unsolicited post-`end_turn` continuation from a parked ACP
    /// session through `event_sink`. Returns `Ok(None)` when no session waits.
    fn run_acp_continuation(
        &self,
        _project_path: &str,
        _conversation_id: &str,
        _event_sink: Option<AgentTurnEventSink>,
    ) -> Result<Option<AgentTurnOutput>, AgentError> {
        Ok(None)
    }

    /// Delivers a user message into the conversation's running turn. Returns
    /// whether the live turn accepted it; false when no turn is live or the
    /// backend cannot take messages mid-turn. The running turn reports an
    /// accepted message through its event sink as a `user_message_delivered`
    /// event, ordered before any output that follows it, and one the turn
    /// ends without using as `user_message_not_delivered`; both carry
    /// `message_id` as `source.item_id`.
    fn send_message(
        &self,
        _project_path: &str,
        _conversation_id: &str,
        _message_id: &str,
        _message: &str,
    ) -> bool {
        false
    }

    fn run_turn(&self, request: AgentTurnRequest) -> Result<AgentTurnOutput, AgentError>;

    /// Runs the turn, passing each event through the sink as it happens. The
    /// caller stores the turn from the sink, so every event in the returned
    /// output must have gone through it.
    fn run_turn_with_event_sink(
        &self,
        request: AgentTurnRequest,
        event_sink: Option<AgentTurnEventSink>,
    ) -> Result<AgentTurnOutput, AgentError> {
        let output = self.run_turn(request)?;
        if let Some(sink) = event_sink {
            for event in &output.events {
                sink(event.clone());
            }
        }
        Ok(output)
    }

    /// Runs the turn with an optional lazy history loader invoked only when a
    /// resumed provider session falls back to a fresh session within the same
    /// call.
    fn run_turn_with_event_sink_and_history_loader(
        &self,
        request: AgentTurnRequest,
        event_sink: Option<AgentTurnEventSink>,
        history_loader: Option<LazyHistoryLoader>,
    ) -> Result<AgentTurnOutput, AgentError> {
        let _ = history_loader;
        self.run_turn_with_event_sink(request, event_sink)
    }

    fn answer_request_user_input(
        &self,
        request: AgentRequestUserInputAnswerRequest,
    ) -> Result<AgentTurnOutput, AgentError> {
        Err(AgentError {
            message: "request-user-input answer is not supported by this agent backend."
                .to_string(),
            retryable: false,
            raw: Some(json!({
                "kind": "unsupported_operation",
                "operation": "request_user_input_answer",
                "conversation_id": request.conversation_id,
                "request_id": request.request_id,
                "assistant_turn_id": request.assistant_turn_id,
            })),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentRunRequest {
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<PathBuf>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub metadata: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentEvent {
    pub event_type: String,
    #[serde(default)]
    pub payload: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentArtifact {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
    #[serde(default)]
    pub metadata: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentCancellation {
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentError {
    pub message: String,
    #[serde(default)]
    pub retryable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<Value>,
}
