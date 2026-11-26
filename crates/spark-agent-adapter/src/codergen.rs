use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use attractor_core::{
    attr_bool, attr_string, attr_text, dot_value_text, node_has_explicit_attr,
    resolve_context_read_contract, resolve_context_write_contract, ContextMap,
    ContextWriteContract, DotAttribute, DotGraph, DotNode, DotValue, FailureKind, Outcome,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use spark_common::debug::{CODEX_JSONRPC_TRACE_FILE_NAME, CODEX_JSONRPC_TRACE_PATH_METADATA_KEY};
use spark_storage::{write_json_atomic, write_text_atomic, JsonWriteOptions};
use thiserror::Error;
use unified_llm_adapter::{
    resolve_effective_llm_model, resolve_effective_llm_profile, resolve_effective_llm_provider,
    resolve_effective_reasoning_effort, LlmResolutionInputs, Usage,
};

use crate::session::SessionSteeringHandle;
use crate::status_envelope::{
    build_contract_repair_prompt, build_decision_envelope_prompt_appendix,
    build_in_session_contract_repair_prompt, coerce_structured_text_outcome,
    contract_failure_outcome, decision_envelope_json_schema, declared_decisions,
    validate_write_contract_violation, StructuredContractViolation, StructuredTextOutcome,
};

pub const DECLARED_CONTEXT_MISSING_SENTINEL: &str = "<missing>";
pub const DECISION_ENVELOPE_RESPONSE_CONTRACT: &str = attractor_core::DECISION_ENVELOPE;
pub const DEFAULT_CONTRACT_REPAIR_ATTEMPTS: u32 = 1;
/// JSON Schema of a decision-envelope node's response, for backends that
/// can enforce it.
pub const DECISION_ENVELOPE_SCHEMA_METADATA_KEY: &str =
    "spark.runtime.codergen.decision_envelope_schema";
/// Names the node's session; a Codex session node keeps a resumable thread.
pub const SESSION_NAME_METADATA_KEY: &str = "spark.runtime.session.name";
/// Where a native provider saves a session node's history after its turn.
pub const SESSION_HISTORY_PATH_METADATA_KEY: &str = "spark.runtime.session.history_path";
/// The saved history a native session node continues (part of its handle).
pub const NATIVE_SESSION_HISTORY_METADATA_KEY: &str = "spark.runtime.native.session_history";

/// A provider session a node continues: the provider and model it began
/// with, and the request metadata that resumes it (Claude Code's session id
/// and usage snapshot, Codex's thread id, a native history file).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionHandle {
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default)]
    pub resume: BTreeMap<String, Value>,
}

/// The named session (`session: <name>`) a node runs in.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CodergenSession {
    pub name: String,
    /// None starts the session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<SessionHandle>,
    /// Where a native provider saves the session's history; None keeps it
    /// for this node only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_path: Option<PathBuf>,
}

#[derive(Debug, Error)]
pub enum CodergenError {
    #[error("codergen backend failed: {0}")]
    Backend(String),
    #[error("codergen artifact write failed: {0}")]
    Artifact(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CodergenRequest {
    pub node_id: String,
    pub node: DotNode,
    pub graph: DotGraph,
    #[serde(default)]
    pub context: ContextMap,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logs_root: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_reasoning_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<CodergenSession>,
    /// The run owner's answered clarifications, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub owner_clarifications: Vec<OwnerClarification>,
}

/// A question an agent asked the run's owner and the owner's answer: an
/// authoritative amendment to the request for every later prompt in the run.
/// `question`, `selected_option_description`, and `form_fields` are the asking
/// agent's text; only `answer` and `note` are the owner's. A form's answer is
/// its structured reply, and `form_fields` gives the labels and descriptions of
/// its answered fields and selected choices.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerClarification {
    pub question: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub selected_option_description: String,
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub form_fields: serde_json::Map<String, Value>,
    pub answer: Value,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodergenExecutionMode {
    #[default]
    #[serde(alias = "text", alias = "completion")]
    TextOnly,
    #[serde(alias = "agent_required", alias = "session")]
    Agent,
}

impl CodergenExecutionMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TextOnly => "text_only",
            Self::Agent => "agent",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodergenRuntimeMode {
    #[serde(default)]
    pub mode: CodergenExecutionMode,
    #[serde(default)]
    pub requires_tools: bool,
    #[serde(default)]
    pub requires_steering: bool,
    #[serde(default)]
    pub requires_child_intervention: bool,
    #[serde(default)]
    pub requires_session_events: bool,
}

impl CodergenRuntimeMode {
    pub fn text_only() -> Self {
        Self::default()
    }

    pub fn agent() -> Self {
        Self {
            mode: CodergenExecutionMode::Agent,
            requires_tools: true,
            requires_steering: true,
            requires_child_intervention: true,
            requires_session_events: true,
        }
    }

    pub fn requires_agent(&self) -> bool {
        self.mode == CodergenExecutionMode::Agent
            || self.requires_tools
            || self.requires_steering
            || self.requires_child_intervention
            || self.requires_session_events
    }

    pub fn is_text_only(&self) -> bool {
        !self.requires_agent()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CodergenBackendRequest {
    pub node_id: String,
    pub prompt: String,
    #[serde(default)]
    pub context: ContextMap,
    #[serde(default)]
    pub response_contract: String,
    #[serde(default)]
    pub contract_repair_attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<f64>,
    #[serde(default)]
    pub write_contract: ContextWriteContract,
    #[serde(default)]
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repair_attempt: Option<u32>,
    #[serde(default, skip_serializing_if = "CodergenRuntimeMode::is_text_only")]
    pub runtime_mode: CodergenRuntimeMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CodergenChildInterventionRequest {
    pub child_run_id: String,
    pub message: String,
    pub parent_run_id: String,
    pub parent_node_id: String,
    pub root_run_id: String,
    #[serde(default)]
    pub reason: String,
    #[serde(default = "default_manager_loop_source")]
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cycle: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_node_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodergenChildInterventionResult {
    pub run_id: String,
    pub status: String,
    #[serde(default)]
    pub delivery_mode: String,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_node_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ActiveCodergenSession {
    pub node_id: String,
    pub child_run_id: Option<String>,
    pub root_run_id: Option<String>,
    pub provider: String,
    pub model: Option<String>,
    pub llm_profile: Option<String>,
    pub reasoning_effort: Option<String>,
    pub project_path: Option<PathBuf>,
    pub metadata: BTreeMap<String, Value>,
    pub steering: SessionSteeringHandle,
    /// `(project_path, conversation_id)` of the node's agent turn, which
    /// takes steering as a live message instead of through `steering`.
    pub live_turn: Option<(String, String)>,
}

#[derive(Debug, Clone, Default)]
pub struct CodergenSessionInterventionBroker {
    inner: Arc<Mutex<CodergenSessionInterventionState>>,
}

#[derive(Debug, Clone)]
struct ActiveCodergenSessionEntry {
    generation: u64,
    session: ActiveCodergenSession,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct ActiveCodergenSessionKey {
    child_run_id: String,
    root_run_id: Option<String>,
    target_node_id: String,
}

impl ActiveCodergenSessionKey {
    fn from_session(session: &ActiveCodergenSession) -> Option<Self> {
        Some(Self {
            child_run_id: normalized_optional(session.child_run_id.as_deref())?,
            root_run_id: normalized_optional(session.root_run_id.as_deref()),
            target_node_id: normalized_optional(Some(session.node_id.as_str()))?,
        })
    }
}

#[derive(Debug, Default)]
struct CodergenSessionInterventionState {
    generation: u64,
    active: BTreeMap<ActiveCodergenSessionKey, ActiveCodergenSessionEntry>,
    unkeyed_active: BTreeMap<u64, ActiveCodergenSessionEntry>,
}

#[derive(Debug)]
pub struct ActiveCodergenSessionGuard {
    broker: CodergenSessionInterventionBroker,
    generation: u64,
    key: Option<ActiveCodergenSessionKey>,
}

impl Drop for ActiveCodergenSessionGuard {
    fn drop(&mut self) {
        let active = {
            let mut state = self
                .broker
                .inner
                .lock()
                .expect("codergen intervention broker lock");
            if let Some(key) = self.key.as_ref() {
                if state
                    .active
                    .get(key)
                    .is_some_and(|entry| entry.generation == self.generation)
                {
                    state.active.remove(key)
                } else {
                    None
                }
            } else {
                state.unkeyed_active.remove(&self.generation)
            }
        };
        if let Some(active) = active {
            active.session.steering.close();
        }
    }
}

impl CodergenSessionInterventionBroker {
    /// The process's broker. Runs register their node sessions here, so
    /// human steering reaches them by run and node.
    pub fn shared() -> Self {
        static SHARED: std::sync::OnceLock<CodergenSessionInterventionBroker> =
            std::sync::OnceLock::new();
        SHARED.get_or_init(Self::default).clone()
    }

    pub fn register(&self, session: ActiveCodergenSession) -> ActiveCodergenSessionGuard {
        let key = ActiveCodergenSessionKey::from_session(&session);
        let mut state = self
            .inner
            .lock()
            .expect("codergen intervention broker lock");
        state.generation = state.generation.saturating_add(1);
        let generation = state.generation;
        let entry = ActiveCodergenSessionEntry {
            generation,
            session,
        };
        let replaced = if let Some(key) = key.clone() {
            state.active.insert(key, entry)
        } else {
            state.unkeyed_active.insert(generation, entry)
        };
        drop(state);
        if let Some(replaced) = replaced {
            replaced.session.steering.close();
        }
        ActiveCodergenSessionGuard {
            broker: self.clone(),
            generation,
            key,
        }
    }

    /// Sessions of running nodes, keyed by run or not. One that has stopped
    /// taking messages rejects a steer itself.
    pub fn active_sessions(&self) -> Vec<ActiveCodergenSession> {
        let state = self
            .inner
            .lock()
            .expect("codergen intervention broker lock");
        state
            .active
            .values()
            .chain(state.unkeyed_active.values())
            .map(|entry| entry.session.clone())
            .collect()
    }

    pub fn request_child_intervention(
        &self,
        request: CodergenChildInterventionRequest,
    ) -> CodergenChildInterventionResult {
        let (active_sessions, has_unkeyed_active) = {
            let state = self
                .inner
                .lock()
                .expect("codergen intervention broker lock");
            (
                state
                    .active
                    .values()
                    .map(|entry| entry.session.clone())
                    .collect::<Vec<_>>(),
                !state.unkeyed_active.is_empty(),
            )
        };
        if active_sessions.is_empty() {
            if has_unkeyed_active {
                return rejected_intervention(
                    &request,
                    "backend_steering_unsupported",
                    "rust_session",
                    "No active Rust codergen session has an intervention child run identity.",
                );
            }
            return rejected_intervention(
                &request,
                "backend_steering_unsupported",
                "rust_session",
                "No active Rust codergen session is available for intervention.",
            );
        }

        let request_child_run_id = request.child_run_id.trim();
        let child_matches = active_sessions
            .into_iter()
            .filter(|active| {
                normalized_optional(active.child_run_id.as_deref()).as_deref()
                    == Some(request_child_run_id)
            })
            .collect::<Vec<_>>();
        if child_matches.is_empty() {
            return rejected_intervention(
                &request,
                "backend_steering_unsupported",
                "rust_session",
                "No active Rust codergen session matches the intervention child run.",
            );
        }

        let request_root_run_id = normalized_optional(Some(request.root_run_id.as_str()));
        let (root_matches, rootless_matches): (Vec<_>, Vec<_>) =
            child_matches.into_iter().partition(|active| {
                normalized_optional(active.root_run_id.as_deref()).as_deref()
                    == request_root_run_id.as_deref()
            });
        let root_matches = if request_root_run_id.is_some() && root_matches.is_empty() {
            rootless_matches
                .into_iter()
                .filter(|active| normalized_optional(active.root_run_id.as_deref()).is_none())
                .collect::<Vec<_>>()
        } else {
            root_matches
        };
        if root_matches.is_empty() {
            return rejected_intervention(
                &request,
                "backend_steering_unsupported",
                "rust_session",
                "No active Rust codergen session matches the intervention root run.",
            );
        }

        let active = if let Some(target_node_id) =
            normalized_optional(request.target_node_id.as_deref())
        {
            let target_matches = root_matches
                .into_iter()
                .filter(|active| active.node_id == target_node_id)
                .collect::<Vec<_>>();
            match target_matches.into_iter().next() {
                Some(active) => active,
                None => {
                    return rejected_intervention(
                        &request,
                        "backend_steering_unsupported",
                        "rust_session",
                        "No active Rust codergen session matches the intervention target node.",
                    );
                }
            }
        } else {
            let mut matches = root_matches.into_iter();
            let Some(active) = matches.next() else {
                return rejected_intervention(
                    &request,
                    "backend_steering_unsupported",
                    "rust_session",
                    "No active Rust codergen session matches the intervention target node.",
                );
            };
            if matches.next().is_some() {
                return rejected_intervention(
                    &request,
                    "backend_steering_unsupported",
                    "rust_session",
                    "Multiple active Rust codergen sessions match the intervention child run and root run; target node is required.",
                );
            }
            active
        };

        if let Some((project_path, conversation_id)) = active.live_turn.as_ref() {
            if let Ok(Some(spark_common::agent_settings::HarnessIdentity::Acp(id))) =
                spark_common::agent_settings::HarnessIdentity::parse(&active.provider)
            {
                return rejected_intervention(
                    &request,
                    "backend_steering_unsupported",
                    "live_turn",
                    format!("ACP harness {id} does not accept messages during a turn."),
                );
            }
            let provider = match active.provider.as_str() {
                "claude-code" => "Claude Code",
                "codex" => "Codex app-server",
                _ => "agent",
            };
            if !crate::llm_backend::RustLlmAgentTurnBackend::send_live_message(
                project_path,
                conversation_id,
                &uuid::Uuid::new_v4().to_string(),
                &request.message,
            ) {
                return rejected_intervention(
                    &request,
                    "no_live_session",
                    "live_turn",
                    format!("The {provider} turn for this node is not running or is stopping."),
                );
            }
            return CodergenChildInterventionResult {
                run_id: request.child_run_id,
                status: "delivered".to_string(),
                delivery_mode: "live_turn".to_string(),
                reason: request.reason,
                message: format!("Sent to the running {provider} turn."),
                target_node_id: request.target_node_id,
            };
        }
        let payload = intervention_steering_payload(&request, &active);
        if !active
            .steering
            .queue_steering_with_metadata(request.message.clone(), payload)
        {
            return rejected_intervention(
                &request,
                "backend_steering_unsupported",
                "rust_session",
                "Active Rust codergen session is no longer accepting steering.",
            );
        }
        CodergenChildInterventionResult {
            run_id: request.child_run_id,
            status: "delivered".to_string(),
            delivery_mode: "rust_boundary_codergen_turn".to_string(),
            reason: request.reason,
            message: "Sent to the running agent session.".to_string(),
            target_node_id: request.target_node_id,
        }
    }
}

fn rejected_intervention(
    request: &CodergenChildInterventionRequest,
    reason: impl Into<String>,
    delivery_mode: impl Into<String>,
    message: impl Into<String>,
) -> CodergenChildInterventionResult {
    CodergenChildInterventionResult {
        run_id: request.child_run_id.clone(),
        status: "rejected".to_string(),
        delivery_mode: delivery_mode.into(),
        reason: reason.into(),
        message: message.into(),
        target_node_id: request.target_node_id.clone(),
    }
}

fn intervention_steering_payload(
    request: &CodergenChildInterventionRequest,
    active: &ActiveCodergenSession,
) -> BTreeMap<String, Value> {
    let provider = request
        .provider
        .clone()
        .or_else(|| normalized_optional(Some(active.provider.as_str())));
    let model = request.model.clone().or_else(|| active.model.clone());
    let llm_profile = request
        .llm_profile
        .clone()
        .or_else(|| active.llm_profile.clone());
    let reasoning_effort = request
        .reasoning_effort
        .clone()
        .or_else(|| active.reasoning_effort.clone());
    BTreeMap::from([
        ("node_id".to_string(), json!(active.node_id.clone())),
        ("message".to_string(), json!(request.message.clone())),
        ("reason".to_string(), json!(request.reason.clone())),
        ("source".to_string(), json!(request.source.clone())),
        ("cycle".to_string(), json!(request.cycle)),
        (
            "child_run_id".to_string(),
            json!(request.child_run_id.clone()),
        ),
        (
            "parent_run_id".to_string(),
            json!(request.parent_run_id.clone()),
        ),
        (
            "parent_node_id".to_string(),
            json!(request.parent_node_id.clone()),
        ),
        (
            "root_run_id".to_string(),
            json!(request.root_run_id.clone()),
        ),
        (
            "target_node_id".to_string(),
            json!(request.target_node_id.clone()),
        ),
        ("provider".to_string(), json!(provider)),
        ("model".to_string(), json!(model)),
        ("llm_profile".to_string(), json!(llm_profile)),
        ("reasoning_effort".to_string(), json!(reasoning_effort)),
        (
            "project_path".to_string(),
            json!(active
                .project_path
                .as_ref()
                .map(|path| path.to_string_lossy().to_string())),
        ),
        ("metadata".to_string(), json!(active.metadata.clone())),
    ])
}

fn default_manager_loop_source() -> String {
    "manager_loop".to_string()
}

fn normalized_optional(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum CodergenBackendResponse {
    Text(String),
    Boolean(bool),
    Outcome(Outcome),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CodergenBackendOutput {
    pub response: CodergenBackendResponse,
    #[serde(default)]
    pub events: Vec<CodergenEvent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    /// Request metadata that continues this attempt's session; a contract
    /// repair carries it to repair in the same session.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub resume_metadata: BTreeMap<String, Value>,
}

impl CodergenBackendOutput {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            response: CodergenBackendResponse::Text(text.into()),
            events: Vec::new(),
            usage: None,
            resume_metadata: BTreeMap::new(),
        }
    }

    pub fn boolean(value: bool) -> Self {
        Self {
            response: CodergenBackendResponse::Boolean(value),
            events: Vec::new(),
            usage: None,
            resume_metadata: BTreeMap::new(),
        }
    }

    pub fn outcome(outcome: Outcome) -> Self {
        Self {
            response: CodergenBackendResponse::Outcome(outcome),
            events: Vec::new(),
            usage: None,
            resume_metadata: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CodergenEvent {
    pub event_type: String,
    #[serde(default)]
    pub payload: BTreeMap<String, Value>,
}

impl CodergenEvent {
    pub fn new(event_type: impl Into<String>, payload: BTreeMap<String, Value>) -> Self {
        Self {
            event_type: event_type.into(),
            payload,
        }
    }

    /// `(active, estimated_tokens)` of a live-only `thinking_progress` turn event.
    pub fn thinking_state(&self) -> Option<(bool, Option<u64>)> {
        let event = self.payload.get("turn_stream_event")?;
        (event["kind"] == "thinking_progress").then(|| {
            (
                event["status"] == "active",
                event["details"]["estimated_tokens"].as_u64(),
            )
        })
    }
}

/// Live consumer for codergen events as they are produced, so journals and
/// transcripts stream while a node is still executing.
pub type CodergenEventSink = std::sync::Arc<dyn Fn(CodergenEvent) + Send + Sync>;

/// A flow clarification's answer: one per question ID, or a form's typed
/// reply as one atomic answer.
#[derive(Debug, Clone, PartialEq)]
pub enum ClarificationReply {
    Answers(BTreeMap<String, String>),
    Form(spark_common::forms::FormReply),
}

impl ClarificationReply {
    /// The answers questions take; a form reply answers none.
    pub fn answers(self) -> Result<BTreeMap<String, String>, String> {
        match self {
            Self::Answers(answers) => Ok(answers),
            Self::Form(_) => Err("A form reply cannot answer questions.".to_string()),
        }
    }

    /// Questions' answers from a poll, once there are any.
    pub fn polled_answers(
        polled: Result<Option<Self>, String>,
    ) -> Result<Option<BTreeMap<String, String>>, String> {
        polled.and_then(|reply| reply.map(Self::answers).transpose())
    }
}

pub type ClarificationPoll = Box<dyn FnMut() -> Result<Option<ClarificationReply>, String> + Send>;
pub type ClarificationHandler =
    std::sync::Arc<dyn Fn(Value) -> Result<ClarificationPoll, String> + Send + Sync>;
/// Reports whether the node's run has been canceled.
pub type CancelCheck = std::sync::Arc<dyn Fn() -> bool + Send + Sync>;

pub trait CodergenBackend {
    fn set_clarification_handler(&mut self, _handler: ClarificationHandler) {}

    fn set_cancel_check(&mut self, _check: CancelCheck) {}

    fn run(
        &mut self,
        request: CodergenBackendRequest,
    ) -> Result<CodergenBackendOutput, CodergenError>;

    /// Streaming-capable variant. Contract for implementors: every event
    /// delivered to the sink must be a prefix (by count and order) of the
    /// returned `CodergenBackendOutput::events`. The default ignores the sink.
    fn run_with_event_sink(
        &mut self,
        request: CodergenBackendRequest,
        event_sink: Option<CodergenEventSink>,
    ) -> Result<CodergenBackendOutput, CodergenError> {
        let _ = event_sink;
        self.run(request)
    }
}

/// Ordered event assembly that mirrors every push to an optional live sink,
/// so the final `CodergenExecution::events` and the streamed sequence are the
/// same list — no post-hoc dedupe needed by callers that consumed the sink.
struct CodergenEventLog {
    events: Vec<CodergenEvent>,
    sink: Option<CodergenEventSink>,
}

impl CodergenEventLog {
    fn new(sink: Option<CodergenEventSink>) -> Self {
        Self {
            events: Vec::new(),
            sink,
        }
    }

    fn push(&mut self, event: CodergenEvent) {
        if let Some(sink) = &self.sink {
            sink(event.clone());
        }
        self.events.push(event);
    }

    /// Backend outputs may already have streamed a prefix of their events
    /// through the per-attempt sink; only the remainder is re-streamed here.
    fn extend_from_backend(&mut self, backend_events: Vec<CodergenEvent>, already_streamed: usize) {
        for (index, event) in backend_events.into_iter().enumerate() {
            if index >= already_streamed {
                if let Some(sink) = &self.sink {
                    sink(event.clone());
                }
            }
            self.events.push(event);
        }
    }
}

#[derive(Default)]
pub struct CodergenHandler {
    backend: Option<Box<dyn CodergenBackend>>,
}

impl CodergenHandler {
    pub fn simulation() -> Self {
        Self { backend: None }
    }

    pub fn with_backend(backend: impl CodergenBackend + 'static) -> Self {
        Self {
            backend: Some(Box::new(backend)),
        }
    }

    pub fn with_boxed_backend(backend: Box<dyn CodergenBackend>) -> Self {
        Self {
            backend: Some(backend),
        }
    }

    pub fn execute(
        &mut self,
        request: CodergenRequest,
    ) -> Result<CodergenExecution, CodergenError> {
        self.execute_with_event_sink(request, None)
    }

    pub fn execute_with_event_sink(
        &mut self,
        request: CodergenRequest,
        event_sink: Option<CodergenEventSink>,
    ) -> Result<CodergenExecution, CodergenError> {
        let stage_dir = if let Some(root) = request
            .metadata
            .get("spark.runtime.execution_root")
            .and_then(Value::as_str)
        {
            let root = PathBuf::from(root);
            fs::create_dir_all(&root)
                .map_err(|source| CodergenError::Artifact(format!("create {root:?}: {source}")))?;
            Some(root)
        } else {
            ensure_stage_dir(request.logs_root.as_deref(), &request.node_id)?
        };
        let read_contract = resolve_context_read_contract(&request.node.attrs);
        if !read_contract.parse_error.is_empty() {
            let failure_reason = format!(
                "context.reads contract parse error: {}",
                read_contract.parse_error
            );
            let outcome =
                Outcome::error(FailureKind::Contract, failure_reason.clone(), Some(false));
            write_stage_file(stage_dir.as_deref(), "response.md", &failure_reason)?;
            write_status_file(stage_dir.as_deref(), &outcome, 0, &[], None)?;
            return Ok(CodergenExecution::from_parts(
                outcome,
                String::new(),
                failure_reason,
                Vec::new(),
                0,
                Vec::new(),
                None,
            ));
        }

        let write_contract = resolve_context_write_contract(&request.node.attrs);
        let mut prompt = authored_prompt_for_node(&request.node);
        prompt = expand_goal(&prompt, &request.context, &request.graph);
        let response_contract = normalized_response_contract_name(&request.node.attrs);
        let contract_repair_attempts =
            contract_repair_attempts(&request.node.attrs, &response_contract);
        let runtime_mode = runtime_mode_for_node(&request.node.attrs);
        let decisions = declared_decisions(&request.graph, &request.node_id)
            .into_iter()
            .map(|decision| decision.decision)
            .collect::<Vec<_>>();
        if response_contract == DECISION_ENVELOPE_RESPONSE_CONTRACT {
            prompt = format!(
                "{prompt}\n\n{}",
                build_decision_envelope_prompt_appendix(
                    Some(&write_contract),
                    &request.graph,
                    &request.node_id,
                    &request.context,
                )
            );
        }
        prompt = compose_prompt(
            &prompt,
            &request.context,
            &read_contract.declared_keys,
            &request.owner_clarifications,
        );
        write_stage_file(stage_dir.as_deref(), "prompt.md", &prompt)?;
        let resolution_inputs = resolution_inputs_for_request(&request);
        let mut metadata = request.metadata.clone();
        let mut reasoning = metadata
            .get("spark.execution.settings")
            .and_then(|v| v.get("model_settings"))
            .cloned()
            .unwrap_or_else(|| json!({}));
        if attr_text(&request.node.attrs, "thinking").is_some_and(|v| v != "budget") {
            reasoning["thinking_budget_tokens"] = Value::Null;
        }
        for key in [
            "thinking",
            "thinking_budget_tokens",
            "reasoning_mode",
            "reasoning_summary",
        ] {
            if let Some(value) = attr_text(&request.node.attrs, key).filter(|v| !v.is_empty()) {
                reasoning[key] = if key == "thinking_budget_tokens" {
                    json!(value.parse::<u64>().map_err(|_| CodergenError::Backend(
                        "thinking_budget_tokens must be an integer".into()
                    ))?)
                } else {
                    json!(value)
                };
            }
        }
        spark_common::settings::validate_reasoning_controls(
            reasoning["thinking"].as_str(),
            reasoning["thinking_budget_tokens"].as_u64(),
            reasoning["reasoning_mode"].as_str(),
            reasoning["reasoning_summary"].as_str(),
        )
        .map_err(CodergenError::Backend)?;
        let provider = resolve_effective_llm_provider(&resolution_inputs, &request.context);
        // Session controls are a harness's own: a node's apply to the harness
        // it resolves, the flow default's only on the flow's default harness.
        let graph_attr = |key| attr_text(&request.graph.graph_attrs, key);
        let session_config = attr_text(&request.node.attrs, "session_config").or_else(|| {
            (graph_attr("ui_default_llm_provider").as_deref() == Some(provider.as_str()))
                .then(|| graph_attr("ui_default_session_config"))
                .flatten()
        });
        if let Some(text) = session_config.filter(|text| !text.trim().is_empty()) {
            let controls =
                serde_json::from_str::<BTreeMap<String, String>>(&text).map_err(|_| {
                    CodergenError::Backend("session_config must map config IDs to value IDs".into())
                })?;
            if !matches!(
                spark_common::agent_settings::HarnessIdentity::parse(&provider),
                Ok(Some(spark_common::agent_settings::HarnessIdentity::Acp(_)))
            ) {
                return Err(CodergenError::Backend(format!(
                    "session_config applies only to an ACP harness, but node '{}' resolves provider '{provider}'",
                    request.node_id
                )));
            }
            reasoning["provider"] = json!(provider);
            reasoning["session_config"] = json!(controls);
        }
        metadata.insert("spark.execution.reasoning".into(), reasoning);
        if response_contract == DECISION_ENVELOPE_RESPONSE_CONTRACT {
            metadata.insert(
                DECISION_ENVELOPE_SCHEMA_METADATA_KEY.to_string(),
                decision_envelope_json_schema(&request.graph, &request.node_id, &write_contract),
            );
        }
        if let Some(stage_dir) = stage_dir.as_ref() {
            metadata.insert(
                crate::initial_context::INITIAL_CONTEXT_PATH_METADATA_KEY.to_string(),
                json!(stage_dir
                    .join("initial-context.txt")
                    .to_string_lossy()
                    .to_string()),
            );
            metadata.insert(
                CODEX_JSONRPC_TRACE_PATH_METADATA_KEY.to_string(),
                json!(stage_dir
                    .join(CODEX_JSONRPC_TRACE_FILE_NAME)
                    .to_string_lossy()
                    .to_string()),
            );
        }
        if let Some(session) = request.session.as_ref() {
            if let Some(handle) = session.handle.as_ref() {
                if handle.provider != provider {
                    let failure_reason = format!(
                        "session '{}' was started with provider '{}', but node '{}' resolves provider '{provider}'",
                        session.name, handle.provider, request.node_id
                    );
                    let outcome =
                        Outcome::error(FailureKind::Runtime, failure_reason.clone(), Some(false));
                    write_stage_file(stage_dir.as_deref(), "response.md", &failure_reason)?;
                    write_status_file(stage_dir.as_deref(), &outcome, 0, &[], None)?;
                    let mut execution = CodergenExecution::from_parts(
                        outcome,
                        prompt,
                        failure_reason,
                        Vec::new(),
                        0,
                        Vec::new(),
                        None,
                    );
                    execution.session = Some(handle.clone());
                    return Ok(execution);
                }
                metadata.extend(handle.resume.clone());
            }
            metadata.insert(SESSION_NAME_METADATA_KEY.to_string(), json!(session.name));
            if let Some(path) = session.history_path.as_ref() {
                metadata.insert(
                    SESSION_HISTORY_PATH_METADATA_KEY.to_string(),
                    json!(path.to_string_lossy()),
                );
            }
        }
        let backend_request = CodergenBackendRequest {
            node_id: request.node_id.clone(),
            prompt: prompt.clone(),
            context: request.context.clone(),
            response_contract: response_contract.clone(),
            contract_repair_attempts,
            timeout_seconds: timeout_seconds(&request.node.attrs),
            write_contract: write_contract.clone(),
            provider,
            model: resolve_effective_llm_model(&resolution_inputs, &request.context),
            llm_profile: resolve_effective_llm_profile(&resolution_inputs, &request.context),
            reasoning_effort: resolve_effective_reasoning_effort(
                &resolution_inputs,
                &request.context,
            ),
            repair_attempt: None,
            runtime_mode,
            project_path: request.project_path.clone(),
            metadata,
        };

        let mut events = CodergenEventLog::new(event_sink);
        events.push(event(
            "codergen_backend_request_started",
            [
                ("node_id", json!(request.node_id.clone())),
                ("response_contract", json!(response_contract.clone())),
                ("provider", json!(backend_request.provider.clone())),
                ("model", json!(backend_request.model.clone())),
                ("llm_profile", json!(backend_request.llm_profile.clone())),
                (
                    "reasoning_effort",
                    json!(backend_request.reasoning_effort.clone()),
                ),
                ("runtime_mode", json!(backend_request.runtime_mode.clone())),
            ],
        ));

        let session_model = backend_request.model.clone();
        let session_provider = backend_request.provider.clone();
        let (outcome, response_text, repair_attempts, violations, usage, resume_metadata) =
            if self.backend.is_none() {
                crate::initial_context::capture_if_configured(&backend_request.metadata, &prompt)
                    .map_err(|source| CodergenError::Artifact(source.to_string()))?;
                let response_text = format!("[Simulated] Response for stage: {}", request.node_id);
                // Simulation never guesses among several decisions.
                let outcome = match decisions.as_slice() {
                    [decision] => Outcome {
                        notes: format!("Stage completed: {}", request.node_id),
                        ..Outcome::completed(decision.clone())
                    },
                    [] if response_contract.is_empty() => Outcome {
                        notes: format!("Stage completed: {}", request.node_id),
                        ..Outcome::completed("")
                    },
                    _ => Outcome::error(
                        FailureKind::Contract,
                        format!(
                            "simulated codergen cannot choose among {} declared decisions",
                            decisions.len()
                        ),
                        Some(false),
                    ),
                };
                events.push(event(
                    "simulated_llm_request_completed",
                    [
                        ("node_id", json!(request.node_id.clone())),
                        ("context_capture_kind", json!("assembled_messages")),
                    ],
                ));
                (outcome, response_text, 0, Vec::new(), None, BTreeMap::new())
            } else {
                self.run_backend_with_contract(
                    backend_request,
                    &write_contract,
                    &decisions,
                    &mut events,
                    &request.node_id,
                )?
            };

        write_stage_file(stage_dir.as_deref(), "response.md", &response_text)?;
        write_status_file(
            stage_dir.as_deref(),
            &outcome,
            repair_attempts,
            &violations,
            usage.as_ref(),
        )?;
        let mut execution = CodergenExecution::from_parts(
            outcome,
            prompt,
            response_text,
            events.events,
            repair_attempts,
            violations,
            usage,
        );
        execution.session = request.session.and_then(|session| {
            if resume_metadata.is_empty() {
                session.handle
            } else {
                Some(SessionHandle {
                    provider: session_provider,
                    model: session_model,
                    resume: resume_metadata,
                })
            }
        });
        Ok(execution)
    }

    fn run_backend_with_contract(
        &mut self,
        request: CodergenBackendRequest,
        write_contract: &ContextWriteContract,
        decisions: &[String],
        events: &mut CodergenEventLog,
        node_id: &str,
    ) -> Result<
        (
            Outcome,
            String,
            u32,
            Vec<StructuredContractViolation>,
            Option<Usage>,
            BTreeMap<String, Value>,
        ),
        CodergenError,
    > {
        let mut current_request = request;
        let mut repair_attempts_used = 0;
        let mut violations = Vec::new();
        let mut usage = None;

        loop {
            let streamed = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let attempt_sink = events.sink.clone().map(|sink| {
                let streamed = std::sync::Arc::clone(&streamed);
                std::sync::Arc::new(move |event: CodergenEvent| {
                    // Live-only events are not in the backend's returned list.
                    if event.thinking_state().is_none() {
                        streamed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                    sink(event);
                }) as CodergenEventSink
            });
            let output = self
                .backend
                .as_mut()
                .expect("backend must exist")
                .run_with_event_sink(current_request.clone(), attempt_sink)?;
            events.extend_from_backend(
                output.events,
                streamed.load(std::sync::atomic::Ordering::SeqCst),
            );
            if output.usage.is_some() {
                usage = output.usage;
            }
            match coerce_backend_response(
                output.response,
                &current_request.response_contract,
                write_contract,
                decisions,
            ) {
                CoercedBackendResponse::Accepted(outcome, response_text) => {
                    events.push(event(
                        "codergen_backend_response_accepted",
                        [
                            ("node_id", json!(node_id)),
                            ("repair_attempts", json!(repair_attempts_used)),
                        ],
                    ));
                    return Ok((
                        outcome,
                        response_text,
                        repair_attempts_used,
                        violations,
                        usage,
                        output.resume_metadata,
                    ));
                }
                CoercedBackendResponse::Violation(violation) => {
                    events.push(event(
                        "codergen_contract_violation",
                        [
                            ("node_id", json!(node_id)),
                            ("reason", json!(violation.reason.clone())),
                            ("repair_attempt", json!(repair_attempts_used)),
                        ],
                    ));
                    violations.push(violation.clone());
                    if repair_attempts_used >= current_request.contract_repair_attempts {
                        let outcome = contract_failure_outcome(&violation);
                        return Ok((
                            outcome,
                            violation.raw_text.clone(),
                            repair_attempts_used,
                            violations,
                            usage,
                            output.resume_metadata,
                        ));
                    }
                    repair_attempts_used += 1;
                    let repair_prompt = if output.resume_metadata.is_empty() {
                        build_contract_repair_prompt(&violation)
                    } else {
                        current_request.metadata.extend(output.resume_metadata);
                        build_in_session_contract_repair_prompt(&violation)
                    };
                    events.push(event(
                        "codergen_contract_repair_attempt",
                        [
                            ("node_id", json!(node_id)),
                            ("attempt", json!(repair_attempts_used)),
                            (
                                "max_attempts",
                                json!(current_request.contract_repair_attempts),
                            ),
                        ],
                    ));
                    current_request.prompt = repair_prompt;
                    current_request.repair_attempt = Some(repair_attempts_used);
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CodergenExecution {
    pub outcome: Outcome,
    pub prompt: String,
    pub response_text: String,
    #[serde(default)]
    pub events: Vec<CodergenEvent>,
    #[serde(default)]
    pub repair_attempts: u32,
    #[serde(default)]
    pub contract_violations: Vec<StructuredContractViolation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    /// The node's session after it ran, for a session node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionHandle>,
}

impl CodergenExecution {
    fn from_parts(
        outcome: Outcome,
        prompt: String,
        response_text: String,
        events: Vec<CodergenEvent>,
        repair_attempts: u32,
        contract_violations: Vec<StructuredContractViolation>,
        usage: Option<Usage>,
    ) -> Self {
        Self {
            outcome,
            prompt,
            response_text,
            events,
            repair_attempts,
            contract_violations,
            usage,
            session: None,
        }
    }
}

enum CoercedBackendResponse {
    Accepted(Outcome, String),
    Violation(StructuredContractViolation),
}

fn coerce_backend_response(
    response: CodergenBackendResponse,
    response_contract: &str,
    write_contract: &ContextWriteContract,
    decisions: &[String],
) -> CoercedBackendResponse {
    let contracted = !response_contract.trim().is_empty();
    let violation = |raw_text: &str, reason: String| {
        CoercedBackendResponse::Violation(StructuredContractViolation {
            response_contract: response_contract.to_string(),
            raw_text: raw_text.trim().to_string(),
            reason,
            write_contract: Some(write_contract.clone()),
            decisions: decisions.to_vec(),
        })
    };
    let accept = |outcome: Outcome, response_text: String| {
        if let Some(violation) = validate_write_contract_violation(
            &outcome,
            Some(write_contract),
            response_contract,
            &response_text,
        ) {
            return CoercedBackendResponse::Violation(StructuredContractViolation {
                decisions: decisions.to_vec(),
                ..violation
            });
        }
        CoercedBackendResponse::Accepted(outcome, response_text)
    };
    match response {
        CodergenBackendResponse::Outcome(outcome) => {
            let response_text = response_text_for_outcome(&outcome);
            if contracted && !outcome.is_error() && !decisions.contains(&outcome.decision) {
                return violation(
                    &response_text,
                    format!(
                        "invalid decision envelope: decision {} is not declared",
                        json!(outcome.decision)
                    ),
                );
            }
            accept(outcome, response_text)
        }
        CodergenBackendResponse::Text(text) => {
            match coerce_structured_text_outcome(&text, response_contract, decisions) {
                StructuredTextOutcome::PlainText(result) => {
                    let response_text = result.raw_text;
                    accept(
                        Outcome {
                            notes: response_text.clone(),
                            ..Outcome::completed("")
                        },
                        response_text,
                    )
                }
                StructuredTextOutcome::ModeledOutcome(result) => {
                    let response_text = result.outcome.raw_response_text.clone();
                    accept(result.outcome, response_text)
                }
                StructuredTextOutcome::ContractViolation(mut violation) => {
                    if violation.write_contract.is_none() {
                        violation.write_contract = Some(write_contract.clone());
                    }
                    CoercedBackendResponse::Violation(violation)
                }
            }
        }
        // A bare boolean carries no decision.
        CodergenBackendResponse::Boolean(true) if contracted => violation(
            "codergen backend success",
            "invalid decision envelope: the backend returned no decision".to_string(),
        ),
        CodergenBackendResponse::Boolean(true) => accept(
            Outcome {
                notes: "codergen backend success".to_string(),
                ..Outcome::completed("")
            },
            "codergen backend success".to_string(),
        ),
        CodergenBackendResponse::Boolean(false) => {
            let response_text = "codergen backend failure".to_string();
            CoercedBackendResponse::Accepted(
                Outcome::error(FailureKind::Runtime, response_text.clone(), None),
                response_text,
            )
        }
    }
}

pub fn authored_prompt_for_node(node: &DotNode) -> String {
    let prompt = attr_string(&node.attrs, "prompt");
    if node_has_explicit_attr(node, "prompt") && !prompt.trim().is_empty() {
        return prompt.trim().to_string();
    }
    let label = attr_string(&node.attrs, "label");
    if node_has_explicit_attr(node, "label") && !label.trim().is_empty() {
        return label.trim().to_string();
    }
    String::new()
}

pub fn expand_goal(prompt: &str, context: &ContextMap, graph: &DotGraph) -> String {
    let goal = context
        .get("graph.goal")
        .map(context_value_to_text)
        .filter(|value| !value.is_empty())
        .or_else(|| attr_text(&graph.graph_attrs, "goal"))
        .unwrap_or_default();
    prompt.replace("$goal", &goal)
}

pub fn compose_prompt(
    prompt: &str,
    context: &ContextMap,
    declared_keys: &[String],
    clarifications: &[OwnerClarification],
) -> String {
    let mut sections = Vec::new();
    if !clarifications.is_empty() {
        sections.push(
            "Owner clarifications (the run's owner answered these during this run; each answer \
             is an authoritative amendment to the request and overrides conflicting request text). \
             Each line is one JSON record: \"question\", \"selected_option_description\", and \
             \"form_fields\" (labels and descriptions of the form fields and choices answered) \
             are the asking agent's text; \"answer\" and \"note\" are the owner's:"
                .to_string(),
        );
        // JSON escaping keeps each field inside its own boundaries, so the
        // agent's question can never pose as the owner's answer or note.
        sections.push(
            clarifications
                .iter()
                .map(|item| serde_json::to_string(item).expect("serializable"))
                .collect::<Vec<_>>()
                .join("\n"),
        );
    }
    let declared_reads = render_declared_context_reads(context, declared_keys);
    if !declared_reads.is_empty() {
        sections.push("Declared context reads:".to_string());
        sections.push(declared_reads);
    }
    if sections.is_empty() {
        return prompt.to_string();
    }
    sections.push("Current stage task:".to_string());
    sections.push(prompt.to_string());
    sections.join("\n\n")
}

pub fn render_declared_context_reads(context: &ContextMap, declared_keys: &[String]) -> String {
    declared_keys
        .iter()
        .map(|key| {
            let value = context
                .get(key)
                .map(context_value_to_text)
                .unwrap_or_else(|| DECLARED_CONTEXT_MISSING_SENTINEL.to_string());
            format!("{key}={value}")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn resolution_inputs_for_request(request: &CodergenRequest) -> LlmResolutionInputs {
    let reasoning_attr = request.node.attrs.get("reasoning_effort");
    LlmResolutionInputs {
        node_model: attr_text(&request.node.attrs, "llm_model"),
        node_provider: attr_text(&request.node.attrs, "llm_provider"),
        node_profile: attr_text(&request.node.attrs, "llm_profile"),
        node_reasoning_effort: attr_text(&request.node.attrs, "reasoning_effort"),
        node_reasoning_is_default_placeholder: reasoning_attr.is_some()
            && !attractor_core::node_has_explicit_attr(&request.node, "reasoning_effort"),
        fallback_model: request.fallback_model.clone(),
        fallback_provider: request.fallback_provider.clone(),
        fallback_profile: request.fallback_profile.clone(),
        fallback_reasoning_effort: request.fallback_reasoning_effort.clone(),
    }
}

fn normalized_response_contract_name(attrs: &BTreeMap<String, DotAttribute>) -> String {
    attr_text(attrs, "codergen.response_contract")
        .unwrap_or_default()
        .trim()
        .to_lowercase()
        .replace('-', "_")
}

fn contract_repair_attempts(
    attrs: &BTreeMap<String, DotAttribute>,
    response_contract: &str,
) -> u32 {
    if response_contract.trim().is_empty() {
        return 0;
    }
    attr_text(attrs, "codergen.contract_repair_attempts")
        .and_then(|value| value.trim().parse::<i64>().ok())
        .map(|value| value.max(0) as u32)
        .unwrap_or(DEFAULT_CONTRACT_REPAIR_ATTEMPTS)
}

fn runtime_mode_for_node(attrs: &BTreeMap<String, DotAttribute>) -> CodergenRuntimeMode {
    let mut runtime_mode = CodergenRuntimeMode {
        mode: attr_text(attrs, "codergen.runtime_mode")
            .or_else(|| attr_text(attrs, "codergen.execution_mode"))
            .map(|value| runtime_mode_kind(&value))
            .unwrap_or_default(),
        requires_tools: any_bool_attr(attrs, &["codergen.requires_tools", "codergen.tools"]),
        requires_steering: any_bool_attr(
            attrs,
            &["codergen.requires_steering", "codergen.steering"],
        ),
        requires_child_intervention: any_bool_attr(
            attrs,
            &[
                "codergen.requires_child_intervention",
                "codergen.child_intervention",
            ],
        ),
        requires_session_events: any_bool_attr(
            attrs,
            &[
                "codergen.requires_session_events",
                "codergen.session_events",
                "codergen.events",
            ],
        ),
    };
    if runtime_mode.requires_agent() {
        runtime_mode.mode = CodergenExecutionMode::Agent;
    }
    runtime_mode
}

fn runtime_mode_kind(value: &str) -> CodergenExecutionMode {
    match value.trim().to_ascii_lowercase().replace('-', "_").as_str() {
        "agent" | "agent_required" | "session" | "session_backed" => CodergenExecutionMode::Agent,
        _ => CodergenExecutionMode::TextOnly,
    }
}

fn any_bool_attr(attrs: &BTreeMap<String, DotAttribute>, keys: &[&str]) -> bool {
    keys.iter().any(|key| attr_bool(attrs, key, false))
}

fn timeout_seconds(attrs: &BTreeMap<String, DotAttribute>) -> Option<f64> {
    let attr = attrs.get("timeout")?;
    match &attr.value {
        DotValue::Duration(duration) => match duration.unit.as_str() {
            "ms" => Some(duration.value as f64 / 1000.0),
            "s" => Some(duration.value as f64),
            "m" => Some(duration.value as f64 * 60.0),
            "h" => Some(duration.value as f64 * 3600.0),
            "d" => Some(duration.value as f64 * 86400.0),
            _ => None,
        },
        DotValue::Integer(value) => Some(*value as f64),
        DotValue::Float(value) => Some(*value),
        DotValue::String(value) => value.trim().parse().ok(),
        DotValue::Boolean(_) | DotValue::Null => None,
    }
}

fn response_text_for_outcome(outcome: &Outcome) -> String {
    if !outcome.raw_response_text.is_empty() {
        return outcome.raw_response_text.clone();
    }
    if !outcome.notes.is_empty() {
        return outcome.notes.clone();
    }
    outcome.failure_reason.clone()
}

fn ensure_stage_dir(
    logs_root: Option<&Path>,
    node_id: &str,
) -> Result<Option<PathBuf>, CodergenError> {
    let Some(logs_root) = logs_root else {
        return Ok(None);
    };
    let stage_dir = logs_root.join(node_id);
    fs::create_dir_all(&stage_dir)
        .map_err(|source| CodergenError::Artifact(format!("create {stage_dir:?}: {source}")))?;
    Ok(Some(stage_dir))
}

fn write_stage_file(
    stage_dir: Option<&Path>,
    filename: &str,
    content: &str,
) -> Result<(), CodergenError> {
    let Some(stage_dir) = stage_dir else {
        return Ok(());
    };
    write_text_atomic(stage_dir.join(filename), format!("{content}\n"))
        .map_err(|source| CodergenError::Artifact(source.to_string()))
}

fn write_status_file(
    stage_dir: Option<&Path>,
    outcome: &Outcome,
    repair_attempts: u32,
    violations: &[StructuredContractViolation],
    usage: Option<&Usage>,
) -> Result<(), CodergenError> {
    let Some(stage_dir) = stage_dir else {
        return Ok(());
    };
    let mut payload = json!({
        "status": outcome.status.as_str(),
        "decision": &outcome.decision,
        "context_updates": &outcome.context_updates,
        "notes": &outcome.notes,
        "contract_repair_attempts": repair_attempts,
        "contract_violations": violations,
    });
    if let Some(failure_kind) = outcome.failure_kind {
        payload["failure_kind"] = json!(failure_kind.as_str());
    }
    if let Some(usage) = usage {
        payload["usage"] = json!(usage);
    }
    write_json_atomic(
        stage_dir.join("status.json"),
        &payload,
        JsonWriteOptions::default(),
    )
    .map_err(|source| CodergenError::Artifact(source.to_string()))
}

fn event<const N: usize>(event_type: &str, entries: [(&'static str, Value); N]) -> CodergenEvent {
    CodergenEvent {
        event_type: event_type.to_string(),
        payload: entries
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect(),
    }
}

fn context_value_to_text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Bool(true) => "true".to_string(),
        Value::Bool(false) => "false".to_string(),
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Array(_) | Value::Object(_) => {
            serde_json::to_string(value).unwrap_or_else(|_| dot_value_text(&DotValue::Null))
        }
    }
}
