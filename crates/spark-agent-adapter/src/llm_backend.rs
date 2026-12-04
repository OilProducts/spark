use std::collections::BTreeMap;

use agent_client_protocol::v1::schema::StopReason;
use attractor_core::{FailureKind, Outcome, OutcomeStatus};
use serde_json::{json, Value};
use spark_common::agent_settings::HarnessIdentity;
use spark_common::events::{TurnStreamEvent, TurnStreamEventKind, TurnStreamSource};

use crate::agent::{
    AgentError, AgentRequestUserInputAnswerRequest, AgentThreadResumeFailure, AgentTurnBackend,
    AgentTurnEventSink, AgentTurnOutput, AgentTurnRequest, AssistantTurn, HistoryTurn, UserTurn,
};
use crate::claude_code::{
    usage_from_claude_code_usage_payload, ClaudeCodeBackend, CLAUDE_CODE_BACKEND,
    MODEL_USAGE_SNAPSHOT_METADATA_KEY, STRUCTURED_OUTPUT_RETRIES_EXHAUSTED_SUBTYPE,
};
use crate::codergen::{
    ActiveCodergenSession, CodergenBackend, CodergenBackendOutput, CodergenBackendRequest,
    CodergenBackendResponse, CodergenError, CodergenEvent, CodergenEventSink,
    CodergenSessionInterventionBroker, NATIVE_SESSION_HISTORY_METADATA_KEY,
    SESSION_HISTORY_PATH_METADATA_KEY, SESSION_NAME_METADATA_KEY,
};
use crate::codex_app_server::{
    CodexAppServerBackend, CodexAppServerError, CODEX_APP_SERVER_BACKEND,
};
use crate::Usage;

/// Request metadata naming the in-memory exchange history a contract repair continues.
const REPAIR_RESUME_METADATA_KEY: &str = "spark.runtime.native.session_id";

/// Grace period after interrupting a running node before terminating its process.
const STOP_GRACE: std::time::Duration = std::time::Duration::from_secs(10);

#[derive(Clone, Default)]
pub struct RustLlmCodergenBackend {
    clarification_handler: Option<crate::codergen::ClarificationHandler>,
    cancel_check: Option<crate::codergen::CancelCheck>,
    intervention_broker: Option<CodergenSessionInterventionBroker>,
    /// The last ACP attempt's exchange history, by session id, which its
    /// contract repair continues if the harness cannot resume its own session.
    resume: Option<(String, Vec<HistoryTurn>)>,
}

impl RustLlmCodergenBackend {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_intervention_broker(
        intervention_broker: CodergenSessionInterventionBroker,
    ) -> Self {
        Self {
            clarification_handler: None,
            cancel_check: None,
            intervention_broker: Some(intervention_broker),
            resume: None,
        }
    }
}

impl CodergenBackend for RustLlmCodergenBackend {
    fn set_clarification_handler(&mut self, handler: crate::codergen::ClarificationHandler) {
        self.clarification_handler = Some(handler);
    }

    fn set_cancel_check(&mut self, check: crate::codergen::CancelCheck) {
        self.cancel_check = Some(check);
    }

    fn run(
        &mut self,
        request: CodergenBackendRequest,
    ) -> Result<CodergenBackendOutput, CodergenError> {
        self.run_with_event_sink(request, None)
    }

    fn run_with_event_sink(
        &mut self,
        request: CodergenBackendRequest,
        event_sink: Option<CodergenEventSink>,
    ) -> Result<CodergenBackendOutput, CodergenError> {
        let owner = Owner::of(Some(&request.provider)).map_err(CodergenError::Backend)?;
        let _owned = owner
            .reserve(
                &codergen_project_path(&request),
                &codergen_conversation_id(&request),
            )
            .map_err(CodergenError::Backend)?;
        match owner {
            Owner::Codex => self.run_codex_app_server_codergen(request, event_sink),
            Owner::ClaudeCode => self.run_claude_code_codergen(request, event_sink),
            Owner::Acp(harness) => self.run_acp_codergen(request, &harness, event_sink),
        }
    }
}

impl RustLlmCodergenBackend {
    /// The conversation a request continues: a repair attempt's own, else
    /// the saved history of the session it names.
    fn resumed_history(
        &mut self,
        request: &CodergenBackendRequest,
    ) -> Result<Vec<HistoryTurn>, CodergenError> {
        let id = metadata_string(&request.metadata, REPAIR_RESUME_METADATA_KEY);
        if let Some((_, history)) = self
            .resume
            .take()
            .filter(|(resume_id, _)| Some(resume_id) == id.as_ref())
        {
            return Ok(history);
        }
        let Some(path) = metadata_string(&request.metadata, NATIVE_SESSION_HISTORY_METADATA_KEY)
        else {
            return Ok(Vec::new());
        };
        std::fs::read_to_string(&path)
            .map_err(|error| error.to_string())
            .and_then(|text| serde_json::from_str(&text).map_err(|error| error.to_string()))
            .map_err(|error| {
                CodergenError::Artifact(format!("read session history {path}: {error}"))
            })
    }

    /// Keeps the conversation for a contract repair and, for a session
    /// node, saves it as the session's fallback history.
    fn keep_for_repair(
        &mut self,
        metadata: &BTreeMap<String, Value>,
        history: Vec<HistoryTurn>,
    ) -> Result<BTreeMap<String, Value>, CodergenError> {
        let id = uuid::Uuid::new_v4().to_string();
        let mut resume = BTreeMap::from([(REPAIR_RESUME_METADATA_KEY.to_string(), json!(id))]);
        if let Some(path) = metadata_string(metadata, SESSION_HISTORY_PATH_METADATA_KEY) {
            spark_storage::write_json_atomic(
                &path,
                &history,
                spark_storage::JsonWriteOptions::default(),
            )
            .map_err(|error| {
                CodergenError::Artifact(format!("write session history {path}: {error}"))
            })?;
            resume.insert(NATIVE_SESSION_HISTORY_METADATA_KEY.to_string(), json!(path));
        }
        self.resume = Some((id, history));
        Ok(resume)
    }

    /// Lets run steering reach this node's agent turn as a live message,
    /// keyed like the turn itself.
    fn register_live_turn(
        &self,
        request: &CodergenBackendRequest,
        agent_request: &AgentTurnRequest,
        provider: &str,
        model: Option<String>,
    ) -> Option<crate::codergen::ActiveCodergenSessionGuard> {
        self.intervention_broker.as_ref().map(|broker| {
            broker.register(ActiveCodergenSession {
                node_id: request.node_id.clone(),
                child_run_id: metadata_string(&request.metadata, "spark.runtime.run_id"),
                root_run_id: metadata_string(&request.metadata, "spark.runtime.root_run_id"),
                provider: provider.to_string(),
                model,
                reasoning_effort: request.reasoning_effort.clone(),
                project_path: request.project_path.clone(),
                metadata: request.metadata.clone(),
                live_turn: Some((
                    agent_request.project_path.clone(),
                    agent_request.conversation_id.clone(),
                )),
            })
        })
    }

    fn run_codex_app_server_codergen(
        &mut self,
        request: CodergenBackendRequest,
        event_sink: Option<CodergenEventSink>,
    ) -> Result<CodergenBackendOutput, CodergenError> {
        let mut agent_request = codergen_agent_turn_request(&request);
        if self.clarification_handler.is_some() {
            agent_request.prompt.push_str("\n\nInspect available evidence before asking for clarification. Use request_user_input for unresolved questions about the user’s intent that affect the outcome, then continue the same task after the answer.");
        }
        // Live prefix contract: the stream sink receives exactly the events
        // the output batch starts with (same mapping, same order).
        let sink_request = request.clone();
        let stream_sink = event_sink;
        let capture_event =
            crate::initial_context::path_from_metadata(&request.metadata).map(|_| {
                CodergenEvent::new(
                    "initial_context_captured",
                    BTreeMap::from([
                        ("node_id".to_string(), json!(request.node_id.clone())),
                        (
                            "context_capture_kind".to_string(),
                            json!("codex_turn_input"),
                        ),
                    ]),
                )
            });
        let capture_sink =
            stream_sink
                .clone()
                .zip(capture_event.clone())
                .map(|(sink, capture_event)| {
                    std::sync::Arc::new(move || sink(capture_event.clone()))
                        as std::sync::Arc<dyn Fn() + Send + Sync>
                });
        let turn_event_sink: Option<AgentTurnEventSink> =
            Some(std::sync::Arc::new(move |turn_event: TurnStreamEvent| {
                if let Some(sink) = &stream_sink {
                    sink(harness_codergen_event(
                        &sink_request,
                        &turn_event,
                        CODEX_EVENTS,
                    ));
                }
            }) as AgentTurnEventSink);
        let _active_session =
            self.register_live_turn(&request, &agent_request, "codex", request.model.clone());
        let stop = NodeStop::watch(&request, &agent_request, self.cancel_check.clone())?;
        let session_node = request.metadata.contains_key(SESSION_NAME_METADATA_KEY);
        let run_turn = |agent_request: AgentTurnRequest| {
            CodexAppServerBackend::new().run_agent_turn_with_capture_observer(
                agent_request,
                turn_event_sink.clone(),
                capture_sink.clone(),
                stop.pausing(self.clarification_handler.clone()),
            )
        };
        let mut result = run_turn(agent_request.clone());
        // A session whose thread cannot be resumed starts over in a fresh thread.
        let mut continuity_reset = None;
        if let Ok(output) = result.as_ref() {
            if let Some(failure) = output
                .thread_resume_failure
                .clone()
                .filter(|_| session_node)
            {
                let mut fresh_request = agent_request;
                fresh_request
                    .metadata
                    .remove("spark.runtime.codex_app_server.thread_id");
                result = run_turn(fresh_request);
                continuity_reset = Some(failure);
            }
        }
        if let Some(output) = stop.finish() {
            return Ok(output);
        }
        let output = result.map_err(|error| {
            if error.artifact {
                CodergenError::Artifact(error.message)
            } else {
                codex_app_server_codergen_error(error)
            }
        })?;
        let usage = output
            .token_usage
            .as_ref()
            .and_then(usage_from_token_usage_payload);
        let response = if let Some(failure) = output.thread_resume_failure.as_ref() {
            CodergenBackendResponse::Outcome(Outcome {
                status: OutcomeStatus::Error,
                failure_reason: failure.message.clone(),
                retryable: Some(false),
                failure_kind: Some(FailureKind::Runtime),
                ..Outcome::new(OutcomeStatus::Error)
            })
        } else if let Some(text) = output.final_assistant_text.as_deref().and_then(non_empty) {
            CodergenBackendResponse::Text(text.to_string())
        } else {
            CodergenBackendResponse::Outcome(Outcome {
                status: OutcomeStatus::Error,
                failure_reason: "codex app-server completed without assistant text".to_string(),
                retryable: Some(false),
                failure_kind: Some(FailureKind::Runtime),
                ..Outcome::new(OutcomeStatus::Error)
            })
        };
        let mut events = capture_event.into_iter().collect::<Vec<_>>();
        for event in &output.events {
            let codergen_event = harness_codergen_event(&request, event, CODEX_EVENTS);
            events.push(codergen_event);
        }
        let completed_event = CodergenEvent::new(
            "codex_app_server_request_completed",
            BTreeMap::from([
                ("backend".to_string(), json!(CODEX_APP_SERVER_BACKEND)),
                ("node_id".to_string(), json!(request.node_id.clone())),
                (
                    "provider_selector".to_string(),
                    json!(request.provider.clone()),
                ),
                ("provider".to_string(), json!("codex")),
                ("model_selector".to_string(), json!(request.model.clone())),
                ("model".to_string(), json!(request.model.clone())),
                (
                    "reasoning_effort".to_string(),
                    json!(request.reasoning_effort.clone()),
                ),
                (
                    "response_contract".to_string(),
                    json!(request.response_contract.clone()),
                ),
                (
                    "runtime_mode".to_string(),
                    json!(request.runtime_mode.clone()),
                ),
                ("token_usage".to_string(), json!(output.token_usage.clone())),
                (
                    "context_capture_kind".to_string(),
                    json!("codex_turn_input"),
                ),
            ]),
        );
        events.extend(
            continuity_reset
                .as_ref()
                .map(|failure| continuity_reset_event(&request, failure)),
        );
        events.push(completed_event);
        // Only a session node's thread outlives its process (others are ephemeral).
        let resume_metadata = output
            .app_thread_id
            .as_deref()
            .and_then(non_empty)
            .filter(|_| session_node)
            .map(|thread_id| {
                BTreeMap::from([(
                    "spark.runtime.codex_app_server.thread_id".to_string(),
                    json!(thread_id),
                )])
            })
            .unwrap_or_default();
        Ok(CodergenBackendOutput {
            response,
            events,
            usage,
            resume_metadata,
        })
    }

    fn run_claude_code_codergen(
        &mut self,
        request: CodergenBackendRequest,
        event_sink: Option<CodergenEventSink>,
    ) -> Result<CodergenBackendOutput, CodergenError> {
        let mut agent_request = codergen_agent_turn_request(&request);
        if self.clarification_handler.is_some() {
            agent_request.prompt.push_str("\n\nInspect available evidence before asking for clarification. Use AskUserQuestion for unresolved questions about the user’s intent that affect the outcome, then continue the same task after the answer.");
        }
        let capture_event =
            crate::initial_context::path_from_metadata(&request.metadata).map(|_| {
                CodergenEvent::new(
                    "initial_context_captured",
                    BTreeMap::from([
                        ("node_id".to_string(), json!(request.node_id.clone())),
                        (
                            "context_capture_kind".to_string(),
                            json!("claude_code_turn_input"),
                        ),
                    ]),
                )
            });
        if let (Some(sink), Some(capture_event)) = (event_sink.as_ref(), capture_event.as_ref()) {
            sink(capture_event.clone());
        }
        // Live prefix contract: the sink receives exactly the events the
        // output batch starts with (same mapping, same order).
        let sink_request = request.clone();
        let stream_sink = event_sink;
        let turn_event_sink: Option<AgentTurnEventSink> = stream_sink.as_ref().map(|sink| {
            let sink = sink.clone();
            std::sync::Arc::new(move |turn_event: TurnStreamEvent| {
                sink(harness_codergen_event(
                    &sink_request,
                    &turn_event,
                    CLAUDE_CODE_EVENTS,
                ));
            }) as AgentTurnEventSink
        });
        let _active_session = self.register_live_turn(
            &request,
            &agent_request,
            "claude-code",
            request.model.clone(),
        );
        let stop = NodeStop::watch(&request, &agent_request, self.cancel_check.clone())?;
        let result = ClaudeCodeBackend::new().run_codergen_turn(
            agent_request,
            turn_event_sink,
            stop.pausing(self.clarification_handler.clone()),
        );
        if let Some(output) = stop.finish() {
            return Ok(output);
        }
        let output = result.map_err(|error| CodergenError::Backend(error.message))?;
        let usage = output
            .token_usage
            .as_ref()
            .and_then(usage_from_claude_code_usage_payload);
        // A turn that exhausted its structured-output retries is a contract
        // violation the parser reports, so it is repaired like one.
        let structured_output_failed = output.events.iter().any(|event| {
            event.status.as_deref() == Some(STRUCTURED_OUTPUT_RETRIES_EXHAUSTED_SUBTYPE)
        });
        // Any text such a turn left behind failed the schema, so it is ignored.
        let response = if structured_output_failed {
            CodergenBackendResponse::Text(String::new())
        } else if let Some(text) = output.final_assistant_text.as_deref().and_then(non_empty) {
            CodergenBackendResponse::Text(text.to_string())
        } else {
            CodergenBackendResponse::Outcome(Outcome {
                status: OutcomeStatus::Error,
                failure_reason: "claude code completed without assistant text".to_string(),
                retryable: Some(false),
                failure_kind: Some(FailureKind::Runtime),
                ..Outcome::new(OutcomeStatus::Error)
            })
        };
        let mut events = capture_event.into_iter().collect::<Vec<_>>();
        for event in &output.events {
            events.push(harness_codergen_event(&request, event, CLAUDE_CODE_EVENTS));
        }
        events.extend(
            output
                .thread_resume_failure
                .as_ref()
                .map(|failure| continuity_reset_event(&request, failure)),
        );
        events.push(CodergenEvent::new(
            "claude_code_request_completed",
            BTreeMap::from([
                ("backend".to_string(), json!(CLAUDE_CODE_BACKEND)),
                ("node_id".to_string(), json!(request.node_id.clone())),
                (
                    "provider_selector".to_string(),
                    json!(request.provider.clone()),
                ),
                ("provider".to_string(), json!("claude-code")),
                ("model_selector".to_string(), json!(request.model.clone())),
                ("model".to_string(), json!(request.model.clone())),
                (
                    "reasoning_effort".to_string(),
                    json!(request.reasoning_effort.clone()),
                ),
                (
                    "response_contract".to_string(),
                    json!(request.response_contract.clone()),
                ),
                (
                    "runtime_mode".to_string(),
                    json!(request.runtime_mode.clone()),
                ),
                ("token_usage".to_string(), json!(output.token_usage.clone())),
                (
                    "context_capture_kind".to_string(),
                    json!("claude_code_turn_input"),
                ),
            ]),
        ));
        let mut resume_metadata = BTreeMap::new();
        if let Some(session_id) = output.app_thread_id.as_deref().and_then(non_empty) {
            resume_metadata.insert(
                "spark.runtime.claude_code.session_id".to_string(),
                json!(session_id),
            );
            // The session's cumulative usage, which the resumed attempt subtracts.
            if let Some(model_usage) = output
                .token_usage
                .as_ref()
                .and_then(|usage| usage.get("model_usage"))
            {
                resume_metadata.insert(
                    MODEL_USAGE_SNAPSHOT_METADATA_KEY.to_string(),
                    model_usage.clone(),
                );
            }
        }
        Ok(CodergenBackendOutput {
            response,
            events,
            usage,
            resume_metadata,
        })
    }

    /// A node's turn on a registered ACP harness: one primary prompt, whose
    /// session record the node's session and contract repairs continue.
    fn run_acp_codergen(
        &mut self,
        request: CodergenBackendRequest,
        harness: &str,
        event_sink: Option<CodergenEventSink>,
    ) -> Result<CodergenBackendOutput, CodergenError> {
        for (required, control) in [
            (request.runtime_mode.requires_steering, "steering"),
            (
                request.runtime_mode.requires_child_intervention,
                "child intervention",
            ),
        ] {
            if required {
                return Err(CodergenError::Backend(format!(
                    "ACP harness {harness} does not support {control}, which node {} requires",
                    request.node_id
                )));
            }
        }
        let mut agent_request = codergen_agent_turn_request(&request);
        // Earlier exchanges, sent only if the session has to start fresh.
        agent_request.history = self.resumed_history(&request)?;
        let provider = HarnessIdentity::Acp(harness.to_string()).selector();
        let turn_event_sink: Option<AgentTurnEventSink> = event_sink.as_ref().map(|sink| {
            let (sink, request, provider) = (sink.clone(), request.clone(), provider.clone());
            std::sync::Arc::new(move |turn_event: TurnStreamEvent| {
                sink(harness_codergen_event(
                    &request,
                    &turn_event,
                    (crate::acp::ACP_BACKEND, &provider, ACP_SESSION_EVENT),
                ));
            }) as AgentTurnEventSink
        });
        let _active_session =
            self.register_live_turn(&request, &agent_request, &provider, request.model.clone());
        let stop = NodeStop::watch(&request, &agent_request, self.cancel_check.clone())?;
        let result = crate::acp::run_turn(
            &agent_request,
            harness,
            turn_event_sink.as_ref(),
            stop.pausing(self.clarification_handler.clone()),
        );
        if let Some(output) = stop.finish() {
            return Ok(output);
        }
        let failed = |failure_reason: String| {
            CodergenBackendResponse::Outcome(Outcome {
                status: OutcomeStatus::Error,
                failure_reason,
                retryable: Some(false),
                failure_kind: Some(FailureKind::Runtime),
                ..Outcome::new(OutcomeStatus::Error)
            })
        };
        let codergen_events = |events: &[TurnStreamEvent]| {
            events
                .iter()
                .map(|event| {
                    harness_codergen_event(
                        &request,
                        event,
                        (crate::acp::ACP_BACKEND, &provider, ACP_SESSION_EVENT),
                    )
                })
                .collect::<Vec<_>>()
        };
        let turn = match result {
            Ok(turn) => turn,
            // The harness may have acted on the prompt: settle, never resend it.
            Err(failure) if failure.prompted => {
                return Ok(CodergenBackendOutput {
                    response: failed(format!(
                        "{} (after the prompt was sent, so it is not retried)",
                        failure.message
                    )),
                    events: codergen_events(&failure.events),
                    usage: None,
                    resume_metadata: BTreeMap::new(),
                });
            }
            Err(failure) => return Err(CodergenError::Backend(failure.message)),
        };
        let output = turn.output;
        let answer = output.final_assistant_text.as_deref().and_then(non_empty);
        let response = match answer {
            Some(text) if turn.stop_reason == StopReason::EndTurn => {
                CodergenBackendResponse::Text(text.to_string())
            }
            _ => failed(format!(
                "ACP harness {harness} ended the turn without an answer ({})",
                crate::acp::stop_label(&turn.stop_reason)
            )),
        };
        // The exchange, for a repair or a later node of the session that
        // cannot continue the harness's own session.
        let mut history = std::mem::take(&mut agent_request.history);
        history.push(HistoryTurn::User(UserTurn::new(request.prompt.clone())));
        history.extend(answer.map(|text| HistoryTurn::Assistant(AssistantTurn::new(text))));
        let mut resume_metadata = self.keep_for_repair(&request.metadata, history)?;
        resume_metadata.extend(
            turn.record
                .map(|record| record.to_metadata())
                .unwrap_or_default(),
        );
        let mut events = codergen_events(&output.events);
        events.extend(
            output
                .thread_resume_failure
                .as_ref()
                .map(|failure| continuity_reset_event(&request, failure)),
        );
        events.push(CodergenEvent::new(
            "agent_harness_request_completed",
            BTreeMap::from([
                ("backend".to_string(), json!(crate::acp::ACP_BACKEND)),
                ("node_id".to_string(), json!(request.node_id.clone())),
                (
                    "provider_selector".to_string(),
                    json!(request.provider.clone()),
                ),
                ("provider".to_string(), json!(provider)),
                ("model_selector".to_string(), json!(request.model.clone())),
                ("model".to_string(), json!(request.model.clone())),
                (
                    "reasoning_effort".to_string(),
                    json!(request.reasoning_effort.clone()),
                ),
                (
                    "response_contract".to_string(),
                    json!(request.response_contract.clone()),
                ),
                (
                    "stop_reason".to_string(),
                    json!(crate::acp::stop_label(&turn.stop_reason)),
                ),
                ("token_usage".to_string(), json!(output.token_usage.clone())),
            ]),
        ));
        Ok(CodergenBackendOutput {
            response,
            events,
            usage: output
                .token_usage
                .as_ref()
                .and_then(usage_from_token_usage_payload),
            resume_metadata,
        })
    }
}

struct NodeStop {
    reason: std::sync::Arc<std::sync::Mutex<Option<Outcome>>>,
    waits: std::sync::Arc<std::sync::Mutex<HumanWaits>>,
    done: std::sync::Arc<std::sync::atomic::AtomicBool>,
    watcher: Option<std::thread::JoinHandle<()>>,
}

impl NodeStop {
    fn watch(
        request: &CodergenBackendRequest,
        agent_request: &AgentTurnRequest,
        cancel_check: Option<crate::codergen::CancelCheck>,
    ) -> Result<Self, CodergenError> {
        let reason = std::sync::Arc::new(std::sync::Mutex::new(None));
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let waits = std::sync::Arc::default();
        let timeout = request.timeout_seconds;
        let deadline = timeout
            .map(|seconds| {
                std::time::Duration::try_from_secs_f64(seconds)
                    .ok()
                    .filter(|limit| !limit.is_zero())
                    .and_then(|limit| std::time::Instant::now().checked_add(limit))
                    .ok_or_else(|| {
                        CodergenError::Backend(format!(
                            "invalid node timeout {seconds} seconds: it must be a positive, representable duration"
                        ))
                    })
            })
            .transpose()?;
        if cancel_check.is_none() && deadline.is_none() {
            return Ok(Self {
                reason,
                waits,
                done,
                watcher: None,
            });
        }
        let (project_path, conversation_id) = (
            agent_request.project_path.clone(),
            agent_request.conversation_id.clone(),
        );
        let watcher = std::thread::spawn({
            let (reason, waits, done) = (reason.clone(), waits.clone(), done.clone());
            move || {
                let mut stopped_at = None;
                while !done.load(std::sync::atomic::Ordering::SeqCst) {
                    let mut slot = reason.lock().unwrap();
                    if slot.is_none() {
                        if cancel_check.as_ref().is_some_and(|canceled| canceled()) {
                            *slot = Some(Outcome {
                                status: OutcomeStatus::Error,
                                failure_reason: "Run canceled while the node was running"
                                    .to_string(),
                                retryable: Some(false),
                                failure_kind: Some(FailureKind::Runtime),
                                ..Outcome::new(OutcomeStatus::Error)
                            });
                        } else if deadline.is_some_and(|at| {
                            // Time spent waiting on a human answer does not count.
                            let waits = waits.lock().unwrap();
                            waits.open == 0
                                && at
                                    .checked_add(waits.total)
                                    .is_some_and(|at| std::time::Instant::now() >= at)
                        }) {
                            *slot = Some(Outcome {
                                status: OutcomeStatus::Error,
                                failure_reason: format!(
                                    "Agent node timed out after {} seconds",
                                    timeout.unwrap_or_default()
                                ),
                                failure_kind: Some(FailureKind::Runtime),
                                ..Outcome::new(OutcomeStatus::Error)
                            });
                        }
                    }
                    // Repeated until the turn ends: the process may not
                    // have registered its interrupt yet. A turn that cannot
                    // take an interrupt, or is still running a grace period
                    // after one, is terminated.
                    if slot.is_some() {
                        let stopped = *stopped_at.get_or_insert_with(std::time::Instant::now);
                        let interrupted = stopped.elapsed() < STOP_GRACE
                            && RustLlmAgentTurnBackend::interrupt(&project_path, &conversation_id);
                        if !interrupted {
                            RustLlmAgentTurnBackend::terminate(&project_path, &conversation_id);
                        }
                    }
                    drop(slot);
                    std::thread::sleep(std::time::Duration::from_millis(250));
                }
            }
        });
        Ok(Self {
            reason,
            waits,
            done,
            watcher: Some(watcher),
        })
    }

    /// The node's clarification handler, with its timeout paused while a
    /// question waits for its answer: a human gate never times out.
    fn pausing(
        &self,
        handler: Option<crate::codergen::ClarificationHandler>,
    ) -> Option<crate::codergen::ClarificationHandler> {
        let waits = self.waits.clone();
        handler.map(|handler| {
            std::sync::Arc::new(move |params| {
                let mut poll = handler(params)?;
                let mut wait = Some(HumanWait::open(waits.clone()));
                Ok(Box::new(move || {
                    let answer = poll();
                    if !matches!(answer, Ok(None)) {
                        drop(wait.take());
                    }
                    answer
                }) as crate::codergen::ClarificationPoll)
            }) as crate::codergen::ClarificationHandler
        })
    }

    /// Stops watching; a stopped node's output is its cancel or timeout failure.
    fn finish(mut self) -> Option<CodergenBackendOutput> {
        self.done.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(watcher) = self.watcher.take() {
            let _ = watcher.join();
        }
        let outcome = self.reason.lock().unwrap().take()?;
        Some(CodergenBackendOutput {
            response: CodergenBackendResponse::Outcome(outcome),
            events: Vec::new(),
            usage: None,
            resume_metadata: BTreeMap::new(),
        })
    }
}

/// A node's open human waits and the time it has spent in them.
#[derive(Default)]
struct HumanWaits {
    open: usize,
    since: Option<std::time::Instant>,
    total: std::time::Duration,
}

/// One question waiting for its answer, closed when answered or dropped.
struct HumanWait(std::sync::Arc<std::sync::Mutex<HumanWaits>>);

impl HumanWait {
    fn open(waits: std::sync::Arc<std::sync::Mutex<HumanWaits>>) -> Self {
        let mut state = waits.lock().unwrap();
        if state.open == 0 {
            state.since = Some(std::time::Instant::now());
        }
        state.open += 1;
        drop(state);
        Self(waits)
    }
}

impl Drop for HumanWait {
    fn drop(&mut self) {
        let mut state = self.0.lock().unwrap();
        state.open -= 1;
        if state.open == 0 {
            if let Some(since) = state.since.take() {
                state.total += since.elapsed();
            }
        }
    }
}

fn codergen_agent_turn_request(request: &CodergenBackendRequest) -> AgentTurnRequest {
    let mut metadata = request.metadata.clone();
    metadata.insert(
        "spark.runtime.codergen.node_id".to_string(),
        json!(request.node_id.clone()),
    );
    metadata.insert(
        "spark.runtime.codergen.response_contract".to_string(),
        json!(request.response_contract.clone()),
    );
    metadata.insert(
        "spark.runtime.codergen.contract_repair_attempts".to_string(),
        json!(request.contract_repair_attempts),
    );
    metadata.insert(
        "spark.runtime.codergen.runtime_mode".to_string(),
        json!(request.runtime_mode.clone()),
    );
    metadata.insert(
        "spark.runtime.codergen.write_contract".to_string(),
        json!(request.write_contract.clone()),
    );
    if let Some(timeout_seconds) = request.timeout_seconds {
        metadata.insert(
            "spark.runtime.codergen.timeout_seconds".to_string(),
            json!(timeout_seconds),
        );
    }
    if let Some(repair_attempt) = request.repair_attempt {
        metadata.insert(
            "spark.runtime.codergen.repair_attempt".to_string(),
            json!(repair_attempt),
        );
    }

    AgentTurnRequest {
        conversation_id: codergen_conversation_id(request),
        project_path: codergen_project_path(request),
        prompt: request.prompt.clone(),
        history: Vec::new(),
        provider: normalize_optional(Some(request.provider.as_str())),
        model: request
            .model
            .as_deref()
            .and_then(non_empty)
            .map(str::to_string),
        reasoning_effort: normalize_optional(request.reasoning_effort.as_deref()).map(|value| {
            if is_codex_provider_selector(&request.provider)
                || is_claude_code_provider_selector(&request.provider)
            {
                value.to_ascii_lowercase()
            } else {
                value
            }
        }),
        chat_mode: Some("agent".to_string()),
        metadata,
    }
}

/// A harness turn's stream event as the node's journal event.
fn harness_codergen_event(
    request: &CodergenBackendRequest,
    event: &TurnStreamEvent,
    (backend, provider, event_type): (&str, &str, &str),
) -> CodergenEvent {
    let mut payload = BTreeMap::from([
        ("node_id".to_string(), json!(request.node_id.clone())),
        ("backend".to_string(), json!(backend)),
        (
            "provider_selector".to_string(),
            json!(request.provider.clone()),
        ),
        ("provider".to_string(), json!(provider)),
        ("model_selector".to_string(), json!(request.model.clone())),
        (
            "reasoning_effort".to_string(),
            json!(request.reasoning_effort.clone()),
        ),
        ("kind".to_string(), json!(event.kind.as_str())),
        (
            "category".to_string(),
            json!(codergen_turn_stream_event_category(event)),
        ),
        (
            "turn_stream_event".to_string(),
            serde_json::to_value(event).unwrap_or_else(|_| json!({})),
        ),
    ]);
    if let Some(tool_call) = event.tool_call.as_ref() {
        payload.insert("tool_event".to_string(), tool_call.clone());
    }
    if let Some(token_usage) = event.token_usage.as_ref() {
        payload.insert("token_usage".to_string(), token_usage.clone());
    }
    CodergenEvent::new(event_type, payload)
}

const CODEX_EVENTS: (&str, &str, &str) = (
    CODEX_APP_SERVER_BACKEND,
    "codex",
    "codex_app_server_session_event",
);
const CLAUDE_CODE_EVENTS: (&str, &str, &str) = (
    CLAUDE_CODE_BACKEND,
    "claude-code",
    "claude_code_session_event",
);
const ACP_SESSION_EVENT: &str = "acp_session_event";

fn codergen_turn_stream_event_category(event: &TurnStreamEvent) -> &'static str {
    match event.kind {
        TurnStreamEventKind::ContentDelta | TurnStreamEventKind::ContentCompleted => {
            match event.channel {
                Some(spark_common::events::TurnStreamChannel::Plan) => "plan",
                Some(spark_common::events::TurnStreamChannel::Reasoning) => "reasoning",
                _ => "assistant_text",
            }
        }
        TurnStreamEventKind::ToolCallStarted
        | TurnStreamEventKind::ToolCallUpdated
        | TurnStreamEventKind::ToolCallCompleted
        | TurnStreamEventKind::ToolCallFailed => "tool_execution",
        TurnStreamEventKind::TokenUsageUpdated => "usage",
        TurnStreamEventKind::RequestUserInputRequested => "request_user_input",
        TurnStreamEventKind::ContextCompactionStarted
        | TurnStreamEventKind::ContextCompactionCompleted => "context_compaction",
        TurnStreamEventKind::ThinkingProgress => "reasoning",
        TurnStreamEventKind::TurnCompleted => "processing",
        TurnStreamEventKind::Error => "error",
        TurnStreamEventKind::Other(_) => "other",
    }
}

fn codergen_project_path(request: &CodergenBackendRequest) -> String {
    request
        .project_path
        .as_ref()
        .map(|path| path.to_string_lossy().trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| ".".to_string())
}

fn codergen_conversation_id(request: &CodergenBackendRequest) -> String {
    metadata_string(&request.metadata, "spark.runtime.conversation_id").unwrap_or_else(|| {
        metadata_string(&request.metadata, "spark.runtime.run_id")
            .map(|run_id| format!("{run_id}:{}", request.node_id))
            .unwrap_or_else(|| format!("codergen:{}", request.node_id))
    })
}

/// A node's provider session could not be resumed, so it started over.
fn continuity_reset_event(
    request: &CodergenBackendRequest,
    failure: &AgentThreadResumeFailure,
) -> CodergenEvent {
    CodergenEvent::new(
        "continuity_reset",
        BTreeMap::from([
            ("node_id".to_string(), json!(request.node_id.clone())),
            (
                "session".to_string(),
                json!(metadata_string(
                    &request.metadata,
                    SESSION_NAME_METADATA_KEY
                )),
            ),
            ("message".to_string(), json!(failure.message.clone())),
            ("error_code".to_string(), json!(failure.error_code.clone())),
            ("details".to_string(), json!(failure.details.clone())),
        ]),
    )
}

fn metadata_string(metadata: &BTreeMap<String, Value>, key: &str) -> Option<String> {
    metadata
        .get(key)
        .and_then(Value::as_str)
        .and_then(non_empty)
        .map(str::to_string)
}

fn usage_from_token_usage_payload(payload: &Value) -> Option<Usage> {
    let total = payload.get("total").unwrap_or(payload);
    let input_tokens = value_u64(total, &["inputTokens", "input_tokens"])
        .or_else(|| value_u64(payload, &["inputTokens", "input_tokens"]))
        .unwrap_or(0);
    let output_tokens = value_u64(total, &["outputTokens", "output_tokens"])
        .or_else(|| value_u64(payload, &["outputTokens", "output_tokens"]))
        .unwrap_or(0);
    let total_tokens = value_u64(total, &["totalTokens", "total_tokens"])
        .or_else(|| value_u64(payload, &["totalTokens", "total_tokens"]))
        .unwrap_or(input_tokens + output_tokens);
    let cache_read_tokens = value_u64(total, &["cachedInputTokens", "cache_read_tokens"])
        .or_else(|| value_u64(payload, &["cachedInputTokens", "cache_read_tokens"]));
    let cache_write_tokens = value_u64(total, &["cacheWriteTokens", "cache_write_tokens"])
        .or_else(|| value_u64(payload, &["cacheWriteTokens", "cache_write_tokens"]));
    let reasoning_tokens = value_u64(total, &["reasoningOutputTokens", "reasoning_tokens"])
        .or_else(|| value_u64(payload, &["reasoningOutputTokens", "reasoning_tokens"]));
    if input_tokens == 0
        && output_tokens == 0
        && total_tokens == 0
        && cache_read_tokens.is_none()
        && cache_write_tokens.is_none()
        && reasoning_tokens.is_none()
    {
        return None;
    }
    Some(
        Usage {
            input_tokens,
            output_tokens,
            total_tokens,
            reasoning_tokens,
            cache_read_tokens,
            cache_write_tokens,
            raw: Some(payload.clone()),
        }
        .normalized(),
    )
}

fn value_u64(value: &Value, keys: &[&str]) -> Option<u64> {
    keys.iter().find_map(|key| value.get(*key)?.as_u64())
}

#[derive(Clone, Default)]
pub struct RustLlmAgentTurnBackend;

impl RustLlmAgentTurnBackend {
    pub fn new() -> Self {
        Self
    }

    /// Controls reach the backend that owns the live turn.
    fn interrupt(project_path: &str, conversation_id: &str) -> bool {
        match Owner::live(project_path, conversation_id) {
            Some(Owner::Codex) => {
                CodexAppServerBackend::new().interrupt(project_path, conversation_id)
            }
            Some(Owner::ClaudeCode) => {
                ClaudeCodeBackend::new().interrupt(project_path, conversation_id)
            }
            Some(Owner::Acp(_)) => crate::acp::interrupt(project_path, conversation_id),
            None => false,
        }
    }

    fn terminate(project_path: &str, conversation_id: &str) -> bool {
        match Owner::live(project_path, conversation_id) {
            Some(Owner::Codex) => {
                CodexAppServerBackend::new().terminate(project_path, conversation_id)
            }
            Some(Owner::ClaudeCode) => {
                ClaudeCodeBackend::new().terminate(project_path, conversation_id)
            }
            Some(Owner::Acp(_)) => crate::acp::terminate(project_path, conversation_id),
            None => false,
        }
    }

    /// The one path that sends a message into a live agent turn, for chat
    /// and run steering alike.
    pub(crate) fn send_live_message(
        project_path: &str,
        conversation_id: &str,
        message_id: &str,
        message: &str,
    ) -> bool {
        match Owner::live(project_path, conversation_id) {
            Some(Owner::Codex) => CodexAppServerBackend::new().send_message(
                project_path,
                conversation_id,
                message_id,
                message,
            ),
            Some(Owner::ClaudeCode) => ClaudeCodeBackend::new().send_message(
                project_path,
                conversation_id,
                message_id,
                message,
            ),
            // ACP v1 allows a new `session/prompt` only when no prompt is in
            // flight (such as during a post-`end_turn` background tool wait),
            // unless the harness steers mid-turn (Antigravity 1.5.0 or
            // later); otherwise the message stays queued for the next turn.
            Some(Owner::Acp(_)) => {
                crate::acp::send_message(project_path, conversation_id, message_id, message)
            }
            None => false,
        }
    }
}

/// The harness running a conversation's live turn. It is recorded before
/// launch, so controls reach that harness alone, whatever the settings say
/// by now.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Owner {
    Codex,
    ClaudeCode,
    Acp(String),
}

type OwnerKey = (String, String);

/// Holds a conversation's ownership until the turn returns, on every path.
struct Ownership(OwnerKey, u64);

impl Owner {
    fn of(provider: Option<&str>) -> Result<Self, String> {
        let Some(provider) = provider.and_then(non_empty) else {
            return Err(
                "Provider must be acp:<harness id> or one of: codex, claude-code.".to_string(),
            );
        };
        match HarnessIdentity::parse(provider)? {
            Some(HarnessIdentity::Codex) => Ok(Self::Codex),
            Some(HarnessIdentity::ClaudeCode) => Ok(Self::ClaudeCode),
            Some(HarnessIdentity::Acp(id)) => Ok(Self::Acp(id)),
            None => Err(format!(
                "Unsupported provider '{provider}'. Provider must be acp:<harness id> or one of: codex, claude-code."
            )),
        }
    }

    fn registry() -> &'static std::sync::Mutex<std::collections::HashMap<OwnerKey, (u64, Owner)>> {
        static OWNERS: std::sync::OnceLock<
            std::sync::Mutex<std::collections::HashMap<OwnerKey, (u64, Owner)>>,
        > = std::sync::OnceLock::new();
        OWNERS.get_or_init(Default::default)
    }

    fn live(project_path: &str, conversation_id: &str) -> Option<Self> {
        Self::registry()
            .lock()
            .unwrap()
            .get(&(project_path.to_string(), conversation_id.to_string()))
            .map(|(_, owner)| owner.clone())
    }

    /// Takes the conversation for one primary turn. An ACP turn never
    /// overlaps another; native harness turns keep their newest-wins registration.
    fn reserve(&self, project_path: &str, conversation_id: &str) -> Result<Ownership, String> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let key = (project_path.to_string(), conversation_id.to_string());
        let mut owners = Self::registry().lock().unwrap();
        if owners
            .get(&key)
            .is_some_and(|(_, live)| matches!(live, Self::Acp(_)) || matches!(self, Self::Acp(_)))
        {
            return Err("Another turn is still running for this conversation.".to_string());
        }
        let token = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        owners.insert(key.clone(), (token, self.clone()));
        Ok(Ownership(key, token))
    }
}

impl Drop for Ownership {
    fn drop(&mut self) {
        let mut owners = Owner::registry().lock().unwrap();
        if owners
            .get(&self.0)
            .is_some_and(|(token, _)| *token == self.1)
        {
            owners.remove(&self.0);
        }
    }
}

/// A live turn took a question's answer.
fn answer_delivered(backend: &str, request_id: &str) -> AgentTurnOutput {
    let mut delivered = TurnStreamEvent::new(TurnStreamEventKind::Other(
        "request_user_input_answer_delivered".to_string(),
    ))
    .expect("answer delivery is a valid turn event");
    delivered.source = TurnStreamSource {
        backend: Some(backend.to_string()),
        item_id: Some(request_id.to_string()),
        raw_kind: Some("request_user_input_answer_delivered".to_string()),
        ..TurnStreamSource::default()
    };
    delivered.status = Some("delivered".to_string());
    AgentTurnOutput {
        events: vec![delivered],
        ..AgentTurnOutput::default()
    }
}

/// A chat turn on a registered ACP harness.
fn run_acp_chat_turn(
    request: &AgentTurnRequest,
    harness: &str,
    event_sink: Option<AgentTurnEventSink>,
) -> Result<AgentTurnOutput, AgentError> {
    let turn = crate::acp::run_turn(request, harness, event_sink.as_ref(), None)
        .map_err(|failure| agent_error(failure.message))?;
    let mut output = turn.output;
    match turn.stop_reason {
        StopReason::EndTurn => Ok(output),
        StopReason::Cancelled => {
            // A stopped turn keeps the continuity change it made.
            let reset = output.thread_resume_failure.take();
            settle_stopped_turn(&mut output, event_sink.as_ref());
            output.thread_resume_failure = reset;
            Ok(output)
        }
        reason => Err(agent_error(format!(
            "ACP harness {harness} ended the turn without an answer ({}).",
            crate::acp::stop_label(&reason)
        ))),
    }
}

/// A stopped chat turn completes with its latest answer text, or
/// "Stopped.", instead of failing on the abort.
fn settle_stopped_turn(output: &mut AgentTurnOutput, event_sink: Option<&AgentTurnEventSink>) {
    output
        .events
        .retain(|event| event.kind != TurnStreamEventKind::Error);
    output.thread_resume_failure = None;
    let (source, text) = crate::events::latest_assistant_text(&output.events).unwrap_or_default();
    let text = non_empty(&text).unwrap_or("Stopped.").to_string();
    let source = TurnStreamSource {
        backend: Some("agent_session".to_string()),
        ..source
    };
    let answer = TurnStreamEvent {
        kind: TurnStreamEventKind::ContentCompleted,
        channel: Some(spark_common::events::TurnStreamChannel::Assistant),
        source: TurnStreamSource {
            raw_kind: Some("turn_interrupted".to_string()),
            ..source.clone()
        },
        content_delta: Some(text.clone()),
        message: Some(text.clone()),
        tool_call: None,
        request_user_input: None,
        token_usage: None,
        error: None,
        error_code: None,
        details: None,
        phase: Some("final_answer".to_string()),
        status: None,
    };
    let completed = TurnStreamEvent {
        kind: TurnStreamEventKind::TurnCompleted,
        channel: None,
        content_delta: None,
        message: None,
        phase: None,
        status: Some("interrupted".to_string()),
        source: TurnStreamSource {
            raw_kind: Some("turn_interrupted".to_string()),
            item_id: None,
            ..source
        },
        ..answer.clone()
    };
    for event in [answer, completed] {
        if let Some(sink) = event_sink {
            sink(event.clone());
        }
        output.events.push(event);
    }
    output.final_assistant_text = Some(text);
}

impl AgentTurnBackend for RustLlmAgentTurnBackend {
    fn interrupt_turn(&self, project_path: &str, conversation_id: &str) -> bool {
        Self::interrupt(project_path, conversation_id)
    }

    fn close_session(&self, project_path: &str, conversation_id: &str) {
        crate::acp::close_session(project_path, conversation_id);
    }

    fn has_pending_acp_continuation(&self, project_path: &str, conversation_id: &str) -> bool {
        crate::acp::has_pending_continuation(project_path, conversation_id)
    }

    fn run_acp_continuation(
        &self,
        project_path: &str,
        conversation_id: &str,
        event_sink: Option<AgentTurnEventSink>,
    ) -> Result<Option<AgentTurnOutput>, AgentError> {
        let Some(harness) = crate::acp::pooled_harness(project_path, conversation_id) else {
            return Ok(None);
        };
        let owner = Owner::Acp(harness.clone());
        let _owned = owner
            .reserve(project_path, conversation_id)
            .map_err(agent_error)?;
        let Some(turn) =
            crate::acp::run_continuation(project_path, conversation_id, event_sink.as_ref())
                .map_err(|failure| agent_error(failure.message))?
        else {
            return Ok(None);
        };
        let mut output = turn.output;
        match turn.stop_reason {
            StopReason::EndTurn => Ok(Some(output)),
            StopReason::Cancelled => {
                let reset = output.thread_resume_failure.take();
                settle_stopped_turn(&mut output, event_sink.as_ref());
                output.thread_resume_failure = reset;
                Ok(Some(output))
            }
            reason => Err(agent_error(format!(
                "ACP harness {harness} ended the continuation without an answer ({}).",
                crate::acp::stop_label(&reason)
            ))),
        }
    }

    fn send_message(
        &self,
        project_path: &str,
        conversation_id: &str,
        message_id: &str,
        message: &str,
    ) -> bool {
        Self::send_live_message(project_path, conversation_id, message_id, message)
    }

    fn run_turn(&self, request: AgentTurnRequest) -> Result<AgentTurnOutput, AgentError> {
        self.run_turn_with_event_sink(request, None)
    }

    fn run_turn_with_event_sink(
        &self,
        request: AgentTurnRequest,
        event_sink: Option<AgentTurnEventSink>,
    ) -> Result<AgentTurnOutput, AgentError> {
        let owner = Owner::of(request.provider.as_deref()).map_err(agent_error)?;
        let _owned = owner
            .reserve(&request.project_path, &request.conversation_id)
            .map_err(agent_error)?;
        match owner {
            Owner::Codex => {
                crate::acp::close_session(&request.project_path, &request.conversation_id);
                CodexAppServerBackend::new()
                    .run_agent_turn_with_event_sink(request, event_sink)
                    .map_err(codex_app_server_agent_error)
            }
            Owner::ClaudeCode => {
                crate::acp::close_session(&request.project_path, &request.conversation_id);
                ClaudeCodeBackend::new()
                    .run_agent_turn_with_event_sink(request, event_sink)
                    .map_err(claude_code_agent_error)
            }
            Owner::Acp(harness) => run_acp_chat_turn(&request, &harness, event_sink),
        }
    }

    fn answer_request_user_input(
        &self,
        request: AgentRequestUserInputAnswerRequest,
    ) -> Result<AgentTurnOutput, AgentError> {
        match Owner::of(request.provider.as_deref()).map_err(agent_error)? {
            Owner::Codex => CodexAppServerBackend::new()
                .answer_request_user_input(request)
                .map_err(codex_app_server_agent_error),
            Owner::ClaudeCode => Ok(ClaudeCodeBackend::new().answer_request_user_input(request)),
            Owner::Acp(_) => {
                // Only the live turn that asked can take a form's reply.
                if request.form.clone().is_some_and(|reply| {
                    crate::acp::answer(
                        &request.project_path,
                        &request.conversation_id,
                        &request.request_id,
                        reply,
                    )
                }) {
                    return Ok(answer_delivered(
                        crate::acp::ACP_BACKEND,
                        &request.request_id,
                    ));
                }
                Ok(AgentTurnOutput {
                    thread_resume_failure: Some(AgentThreadResumeFailure {
                        message: "request-user-input answer could not resume because the live request is no longer pending.".into(),
                        error_code: Some("request_user_input_not_pending".into()),
                        details: Some(json!({"request_id": request.request_id})),
                    }),
                    ..AgentTurnOutput::default()
                })
            }
        }
    }
}

/// Output cap for one utility call; a reasoning budget is added on top.
pub const UTILITY_MAX_OUTPUT_TOKENS: u64 = 4096;
const UTILITY_MAX_TEXT_CHARS: usize = 8192;

/// One stateless model call for Spark housekeeping: no tools, no history, and
/// no persisted session. `metadata` carries `spark.execution.settings` as a
/// chat turn does, so reasoning controls and native agent settings resolve
/// the same way.
#[derive(Debug, Clone, Default)]
pub struct UtilityCall {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
    pub instructions: String,
    pub input: String,
    pub metadata: BTreeMap<String, Value>,
    pub timeout: std::time::Duration,
}

/// Returns the model's trimmed text, or an error on provider failure,
/// timeout, or empty output.
pub fn run_utility_call(call: &UtilityCall) -> Result<String, String> {
    let provider = call.provider.as_deref().unwrap_or("");
    match HarnessIdentity::parse(provider)? {
        Some(HarnessIdentity::Acp(id)) => {
            return Err(format!(
                "ACP harness {id} does not run utility calls; choose codex or claude-code for utility work."
            ));
        }
        Some(HarnessIdentity::Codex | HarnessIdentity::ClaudeCode) => {}
        None => {
            let trimmed = provider.trim();
            return Err(if trimmed.is_empty() {
                "Utility call requires a harness provider: codex or claude-code.".to_string()
            } else {
                format!(
                    "Unsupported utility provider '{trimmed}'. Utility calls require codex or claude-code."
                )
            });
        }
    }
    // A fresh empty directory keeps project instructions, settings and
    // files out of the call; it is removed when the call returns.
    let work_dir =
        tempfile::tempdir().map_err(|error| format!("utility call directory failed: {error}"))?;
    let output = work_dir.path().join("output.txt");
    let command = utility_cli_command(call, work_dir.path(), &output)?;
    let stdout = run_utility_process(command, &call.input, call.timeout)?;
    let text = if is_codex_provider_selector(provider) {
        std::fs::read_to_string(&output)
            .map_err(|error| format!("codex utility call wrote no output: {error}"))?
    } else {
        stdout
    };
    let text = text.trim();
    if text.is_empty() {
        return Err("utility model returned no text".into());
    }
    Ok(text.chars().take(UTILITY_MAX_TEXT_CHARS).collect())
}

/// Builds the Claude Code or Codex one-shot command: prompt on stdin, no
/// tools, no session persistence, run in `work_dir` outside any project.
pub fn utility_cli_command(
    call: &UtilityCall,
    work_dir: &std::path::Path,
    output: &std::path::Path,
) -> Result<std::process::Command, String> {
    let native =
        crate::config::captured_session_config(&call.metadata)?.map(|config| config.native);
    let model = call.model.as_deref().and_then(non_empty);
    let effort = call.reasoning_effort.as_deref().and_then(non_empty);
    let mut command;
    if is_codex_provider_selector(call.provider.as_deref().unwrap_or("")) {
        command =
            std::process::Command::new(crate::codex_app_server::codex_program(native.as_ref()));
        command
            .envs(
                crate::codex_app_server::build_codex_runtime_environment_with_settings(
                    native.as_ref(),
                )
                .map_err(|error| error.message)?,
            )
            .args([
                "exec",
                "--ephemeral",
                "--sandbox",
                "read-only",
                "--skip-git-repo-check",
                "--ignore-rules",
                "-C",
            ])
            .arg(work_dir)
            .arg("-o")
            .arg(output)
            .arg("-c")
            .arg(format!(
                "developer_instructions={}",
                serde_json::to_string(&call.instructions).unwrap_or_default()
            ));
        if let Some(model) = model {
            command.arg("-m").arg(model);
        }
        if let Some(effort) = effort {
            command
                .arg("-c")
                .arg(format!("model_reasoning_effort={effort:?}"));
        }
        if let Some(summary) = call
            .metadata
            .get("spark.execution.settings")
            .and_then(|settings| settings["model_settings"]["reasoning_summary"].as_str())
        {
            command
                .arg("-c")
                .arg(format!("model_reasoning_summary={summary:?}"));
        }
        if let Some(tier) = crate::config::execution_setting(&call.metadata, "service_tier") {
            let tier = crate::codex_app_server::codex_service_tier(Some(tier));
            command.arg("-c").arg(format!("service_tier={tier:?}"));
        }
        command.arg("-");
    } else {
        command = std::process::Command::new(crate::claude_code::claude_program(native.as_ref()));
        command
            .args([
                "-p",
                // No user, project or local settings: hooks, permissions and
                // plugins stay out of the call; sign-in is unaffected.
                "--setting-sources",
                "",
                "--tools",
                "",
                "--strict-mcp-config",
                "--no-session-persistence",
                "--output-format",
                "text",
                "--system-prompt",
            ])
            .arg(&call.instructions)
            .env(
                "CLAUDE_CODE_MAX_OUTPUT_TOKENS",
                UTILITY_MAX_OUTPUT_TOKENS.to_string(),
            );
        if let Some(model) = model {
            command.arg("--model").arg(model);
        }
        if let Some(effort) = effort {
            command.arg("--effort").arg(effort);
        }
        command
            .arg("--settings")
            .arg(crate::claude_code::fast_mode_settings(&call.metadata)?);
        command.env(
            "CLAUDE_CONFIG_DIR",
            crate::claude_code::claude_config_dir(native.as_ref()),
        );
    }
    command.current_dir(work_dir);
    Ok(command)
}

fn run_utility_process(
    mut command: std::process::Command,
    input: &str,
    timeout: std::time::Duration,
) -> Result<String, String> {
    use std::io::{Read, Write};
    use std::process::Stdio;
    let program = command.get_program().to_string_lossy().into_owned();
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Its own group, so a timeout also stops what it starts, such as the agent
    // an npm shim runs, before the call's directory goes.
    crate::process_env::configure_process_group(&mut command);
    let mut child = crate::process_env::spawn_process_group(command)
        .map_err(|error| format!("utility model launch failed for {program}: {error}"))?;
    let mut stdin = child.stdin.take();
    let input = input.to_owned();
    std::thread::spawn(move || {
        if let Some(stdin) = stdin.as_mut() {
            let _ = stdin.write_all(input.as_bytes());
        }
    });
    let read = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut text = String::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_string(&mut text);
            }
            text
        })
    };
    let stdout = read(child.stdout.take().map(|pipe| Box::new(pipe) as _));
    let stderr = read(child.stderr.take().map(|pipe| Box::new(pipe) as _));
    let deadline = std::time::Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child
            .try_wait()
            .map_err(|error| format!("utility model wait failed: {error}"))?
        {
            break status;
        }
        if std::time::Instant::now() >= deadline {
            crate::process_env::terminate_process_group(child.id(), Some(&mut child));
            let _ = child.wait();
            return Err(utility_timeout_message(timeout));
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    let stdout = stdout.join().unwrap_or_default();
    if !status.success() {
        let stderr = stderr.join().unwrap_or_default();
        let detail = non_empty(&stderr)
            .or_else(|| non_empty(&stdout))
            .unwrap_or("no output");
        return Err(format!(
            "utility model command failed ({status}): {}",
            detail.chars().take(500).collect::<String>()
        ));
    }
    Ok(stdout)
}

fn utility_timeout_message(timeout: std::time::Duration) -> String {
    format!(
        "utility model call timed out after {}s",
        timeout.as_secs_f64()
    )
}

/// The harness a provider selector runs on (`codex`, `claude-code`, or
/// `acp:<harness id>`), or `None` for a blank selector. Rejects unknown or
/// direct-API provider selectors.
pub fn provider_identity(provider: &str) -> Result<Option<String>, String> {
    let trimmed = provider.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    match HarnessIdentity::parse(trimmed)? {
        Some(harness) => Ok(Some(harness.selector())),
        None => Err(format!(
            "Unsupported provider '{trimmed}'. Provider must be acp:<harness id> or one of: codex, claude-code."
        )),
    }
}

fn normalize_optional(value: Option<&str>) -> Option<String> {
    value.and_then(|value| non_empty(value).map(str::to_string))
}

fn non_empty(value: &str) -> Option<&str> {
    let value = value.trim();
    (!value.is_empty()).then_some(value)
}

fn codex_app_server_codergen_error(error: CodexAppServerError) -> CodergenError {
    CodergenError::Backend(format!("codex app-server error: {}", error.message))
}

fn codex_app_server_agent_error(error: CodexAppServerError) -> AgentError {
    AgentError {
        message: error.message,
        retryable: error.retryable,
        raw: error.details,
    }
}

fn claude_code_agent_error(error: crate::claude_code::ClaudeCodeError) -> AgentError {
    AgentError {
        message: error.message,
        retryable: error.retryable,
        raw: error.details,
    }
}

fn is_codex_provider_selector(provider: &str) -> bool {
    HarnessIdentity::parse(provider) == Ok(Some(HarnessIdentity::Codex))
}

fn is_claude_code_provider_selector(provider: &str) -> bool {
    HarnessIdentity::parse(provider) == Ok(Some(HarnessIdentity::ClaudeCode))
}

fn agent_error(message: String) -> AgentError {
    AgentError {
        message,
        retryable: false,
        raw: None,
    }
}
