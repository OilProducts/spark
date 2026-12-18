use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};
use std::time::Duration;

use serde_json::json;
use spark_common::debug::{codex_jsonrpc_trace_enabled, CODEX_JSONRPC_TRACE_PATH_METADATA_KEY};
use spark_common::events::{TurnStreamEvent, TurnStreamEventKind, TurnStreamSource};

use super::auth;
use super::client::{CodexAppServerClient, CodexAppServerTurnResult};
use super::controls::{interrupt_registry, SteerMessage, TurnStop};
use super::error::{invalid_encrypted_content, CodexAppServerError};
use super::json::{metadata_string, non_empty};
use super::user_input::{
    find_pending_request_user_input, request_user_input_answer_payload,
    request_user_input_response_payload, request_user_input_resume_failure_output,
};
use super::worker::REQUEST_TIMEOUT;
use super::CODEX_APP_SERVER_BACKEND;
use crate::agent::{
    AgentRequestUserInputAnswerRequest, AgentThreadResumeFailure, AgentTurnEventSink,
    AgentTurnOutput, AgentTurnRequest,
};
use crate::stdio_transport::LIMITS;

#[derive(Debug, Default)]
pub struct CodexAppServerBackend;

impl CodexAppServerBackend {
    pub fn new() -> Self {
        Self
    }

    pub fn run_agent_turn(
        &self,
        request: AgentTurnRequest,
    ) -> Result<AgentTurnOutput, CodexAppServerError> {
        self.run_agent_turn_with_event_sink(request, None)
    }

    pub fn run_agent_turn_with_event_sink(
        &self,
        request: AgentTurnRequest,
        event_sink: Option<AgentTurnEventSink>,
    ) -> Result<AgentTurnOutput, CodexAppServerError> {
        let configuration = crate::config::captured_session_config(&request.metadata)
            .map_err(CodexAppServerError::configuration)?;
        let native = configuration.as_ref().map(|config| &config.native);
        let trace_path = native
            .and_then(|config| config.codex_jsonrpc_trace)
            .unwrap_or_else(codex_jsonrpc_trace_enabled)
            .then(|| {
                metadata_string(&request.metadata, &[CODEX_JSONRPC_TRACE_PATH_METADATA_KEY])
                    .map(PathBuf::from)
            })
            .flatten();
        // Registered before the handshake so a stop also ends a stuck `initialize`.
        let stop = TurnStop::new();
        interrupt_registry().lock().unwrap().insert(
            (
                request.project_path.clone(),
                request.conversation_id.clone(),
            ),
            Arc::downgrade(&stop),
        );
        let questions = match request
            .metadata
            .get(crate::codergen::ALLOW_QUESTIONS_METADATA_KEY)
            .and_then(serde_json::Value::as_bool)
        {
            Some(true) => super::client::CodexQuestions::DefaultMode,
            Some(false) => super::client::CodexQuestions::Deny,
            None => super::client::CodexQuestions::Chat,
        };
        let mut client = CodexAppServerClient::connect_with_settings(
            PathBuf::from(&request.project_path),
            trace_path,
            native,
            crate::agent::agent_turn_env(Some(&request)),
            Some(Arc::clone(&stop)),
            questions,
            Some((
                request.project_path.clone(),
                request.conversation_id.clone(),
            )),
        )
        // Startup can fail before a client exists to close the turn.
        .inspect_err(|_| stop.close())?;
        client.developer_instructions = metadata_string(
            &request.metadata,
            &[crate::agent::AGENT_INSTRUCTIONS_METADATA_KEY],
        );
        client.service_tier = super::codex_service_tier(crate::config::execution_setting(
            &request.metadata,
            "service_tier",
        ))
        .to_string();
        let model = request
            .model
            .as_deref()
            .and_then(non_empty)
            .map(str::to_string);
        let resume_thread_id = metadata_string(
            &request.metadata,
            &[
                "spark.runtime.codex_app_server.thread_id",
                "codex_app_server.thread_id",
                "codex_thread_id",
            ],
        );
        let attachments = crate::attachments::request_attachments(&request.metadata);
        let earlier_attachments = if resume_thread_id.is_some() {
            Vec::new()
        } else {
            crate::attachments::history_attachments(&request.history)
        };
        let prompt = crate::attachments::prompt_with_attachment_references(
            &request.prompt,
            &attachments,
            &earlier_attachments,
        );
        let local_images = attachments
            .iter()
            .filter(|attachment| attachment.is_native_image())
            .map(|attachment| attachment.path.clone())
            .collect::<Vec<_>>();
        // The saved thread cannot go on: the caller starts afresh.
        let resume_failed = |item_id: &str, error: CodexAppServerError| {
            let output = thread_resume_failure_output(
                item_id,
                AgentThreadResumeFailure {
                    message: error.message,
                    error_code: Some("codex_app_server_resume_failed".to_string()),
                    details: error.details,
                },
            );
            // No turn will take a message the sink may send.
            stop.close();
            if let Some(sink) = event_sink.as_ref() {
                for event in &output.events {
                    sink(event.clone());
                }
            }
            output
        };
        let resumed = resume_thread_id.is_some();
        let thread_id = if let Some(thread_id) = resume_thread_id {
            match client.resume_thread(&thread_id, model.as_deref(), Some(&request.project_path)) {
                Ok(resumed) => resumed,
                // Authentication failure says nothing about the saved thread's validity.
                Err(error) if auth::requires_login(&error.message) => return Err(error),
                Err(error) => return Ok(resume_failed("thread/resume", error)),
            }
        } else {
            client.start_thread(
                model.as_deref(),
                Some(&request.project_path),
                codex_app_server_thread_is_ephemeral(&request),
            )?
        };
        let capture_path = crate::initial_context::path_from_metadata(&request.metadata);
        let result = client.run_turn_with_capture(
            &thread_id,
            &prompt,
            &local_images,
            model.as_deref(),
            request.reasoning_effort.as_deref(),
            crate::config::execution_setting(&request.metadata, "reasoning_summary"),
            request.chat_mode.as_deref(),
            Some(&request.project_path),
            event_sink.clone(),
            capture_path.as_deref(),
        );
        match result {
            Ok(result) => Ok(agent_output_from_app_server_result(result)),
            // A resumed thread whose saved reasoning Codex no longer accepts,
            // judged by Codex's error alone (`with_diagnostics` keeps it as
            // the cause), never by the app-server's stderr.
            Err(error)
                if resumed
                    && error
                        .details
                        .as_ref()
                        .and_then(|details| details.get("cause"))
                        .is_some_and(invalid_encrypted_content) =>
            {
                Ok(resume_failed("turn/start", error))
            }
            Err(error) => Err(error),
        }
    }

    /// Steers the conversation's running turn with a user message through
    /// `turn/steer`. True once the app-server accepted it.
    pub fn send_message(
        &self,
        project_path: &str,
        conversation_id: &str,
        message_id: &str,
        message: &str,
    ) -> bool {
        self.send_message_with_timeout(
            project_path,
            conversation_id,
            message_id,
            message,
            REQUEST_TIMEOUT,
        )
    }

    /// Lets the stalled-stdin contract shorten just this steer's deadline.
    #[doc(hidden)]
    pub fn send_message_with_timeout(
        &self,
        project_path: &str,
        conversation_id: &str,
        message_id: &str,
        message: &str,
        timeout: Duration,
    ) -> bool {
        let timeout = timeout.min(REQUEST_TIMEOUT);
        let stop = {
            let registry = interrupt_registry().lock().unwrap();
            registry
                .get(&(project_path.to_string(), conversation_id.to_string()))
                .and_then(Weak::upgrade)
        };
        let Some(stop) = stop else {
            return false;
        };
        // Refused before it is queued: longer than one line, or no room.
        if message.len() > LIMITS.frame_bytes {
            return false;
        }
        let Some(held) = stop.steer_budget.try_admit(message.len()) else {
            return false;
        };
        let (sender, receiver) = std::sync::mpsc::channel();
        match stop.messages.lock().unwrap().as_mut() {
            Some(messages) => messages.push_back(SteerMessage {
                id: message_id.to_string(),
                text: message.to_string(),
                timeout,
                accepted: sender,
                _held: held,
            }),
            // The turn has ended and takes no more messages.
            None => return false,
        }
        stop.wake.notify_one();
        // The turn loop answers once turn/steer returns; a turn that ends
        // first answers false.
        match receiver.recv_timeout(timeout + Duration::from_secs(1)) {
            Ok(accepted) => accepted,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => false,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                // Withdraw a message the turn has not taken, so it is only
                // ever queued or delivered, never both. A taken message is
                // mid turn/steer, which its own request timeout bounds.
                let mut messages = stop.messages.lock().unwrap();
                if let Some(messages) = messages.as_mut() {
                    if let Some(index) = messages.iter().position(|queued| queued.id == message_id)
                    {
                        messages.remove(index);
                        return false;
                    }
                }
                drop(messages);
                receiver.recv().unwrap_or(false)
            }
        }
    }

    /// Asks the conversation's running turn, if any, to stop.
    pub fn interrupt(&self, project_path: &str, conversation_id: &str) -> bool {
        Self::signal(project_path, conversation_id, |stop| {
            stop.interrupt.store(true, Ordering::SeqCst);
            stop.wake.notify_one();
        })
    }

    /// Ends the conversation's running turn and kills its app-server, for a
    /// turn that did not stop after its interrupt.
    pub fn terminate(&self, project_path: &str, conversation_id: &str) -> bool {
        Self::signal(project_path, conversation_id, TurnStop::terminate)
    }

    fn signal(project_path: &str, conversation_id: &str, act: impl Fn(&TurnStop)) -> bool {
        let stop = {
            let mut registry = interrupt_registry().lock().unwrap();
            registry.retain(|_, stop| stop.strong_count() > 0);
            registry
                .get(&(project_path.to_string(), conversation_id.to_string()))
                .and_then(Weak::upgrade)
        };
        stop.is_some_and(|stop| {
            act(&stop);
            true
        })
    }

    pub fn answer_request_user_input(
        &self,
        request: AgentRequestUserInputAnswerRequest,
    ) -> Result<AgentTurnOutput, CodexAppServerError> {
        let answers = match request_user_input_answer_payload(&request) {
            Ok(answers) => answers,
            Err(failure) => {
                return Ok(request_user_input_resume_failure_output(
                    request.request_id.as_str(),
                    failure,
                ));
            }
        };
        let Some(pending) = find_pending_request_user_input(&request) else {
            return Ok(request_user_input_resume_failure_output(
                request.request_id.as_str(),
                AgentThreadResumeFailure {
                    message:
                        "request-user-input answer could not resume because the live request is no longer pending."
                            .to_string(),
                    error_code: Some("request_user_input_not_pending".to_string()),
                    details: Some(json!({ "request_id": request.request_id })),
                },
            ));
        };
        pending.deliver_answers(answers.clone());
        Ok(AgentTurnOutput {
            events: vec![TurnStreamEvent {
                kind: TurnStreamEventKind::Other("request_user_input_answer_delivered".to_string()),
                channel: None,
                source: TurnStreamSource {
                    backend: Some(CODEX_APP_SERVER_BACKEND.to_string()),
                    app_thread_id: pending.app_thread_id.clone(),
                    app_turn_id: pending.app_turn_id.clone(),
                    item_id: Some(pending.request_id.clone()),
                    raw_kind: Some("request_user_input_answer_delivered".to_string()),
                    ..TurnStreamSource::default()
                },
                content_delta: None,
                message: Some("request-user-input answer delivered.".to_string()),
                tool_call: None,
                request_user_input: Some(request_user_input_response_payload(&answers)),
                token_usage: None,
                error: None,
                error_code: None,
                details: Some(json!({ "request_id": pending.request_id })),
                phase: Some("request_user_input_answer".to_string()),
                status: Some("delivered".to_string()),
            }],
            ..AgentTurnOutput::default()
        })
    }
}

/// Flow agent turns run in throwaway threads, except a session node's,
/// which a later node resumes.
fn codex_app_server_thread_is_ephemeral(request: &AgentTurnRequest) -> bool {
    request
        .chat_mode
        .as_deref()
        .is_some_and(|mode| mode.trim().eq_ignore_ascii_case("agent"))
        && !request
            .metadata
            .contains_key(crate::codergen::SESSION_NAME_METADATA_KEY)
}

fn agent_output_from_app_server_result(result: CodexAppServerTurnResult) -> AgentTurnOutput {
    let token_usage = result.state.last_token_usage_payload.clone();
    AgentTurnOutput {
        app_thread_id: Some(result.thread_id),
        app_turn_id: Some(result.turn_id),
        final_assistant_text: non_empty(&result.state.resolved_agent_text()).map(str::to_string),
        token_usage: token_usage.clone(),
        token_usage_breakdown: token_usage,
        raw_log_lines: result.raw_log_lines,
        events: result.events,
        thread_resume_failure: None,
    }
}

fn thread_resume_failure_output(
    item_id: &str,
    failure: AgentThreadResumeFailure,
) -> AgentTurnOutput {
    AgentTurnOutput {
        events: vec![TurnStreamEvent {
            kind: TurnStreamEventKind::Error,
            channel: None,
            source: TurnStreamSource {
                backend: Some(CODEX_APP_SERVER_BACKEND.to_string()),
                item_id: non_empty(item_id).map(str::to_string),
                raw_kind: Some("thread_resume_failure".to_string()),
                ..TurnStreamSource::default()
            },
            content_delta: None,
            message: Some(failure.message.clone()),
            tool_call: None,
            request_user_input: None,
            token_usage: None,
            error: Some(failure.message.clone()),
            error_code: failure.error_code.clone(),
            details: failure.details.clone(),
            phase: Some("thread_resume".to_string()),
            status: Some("failed".to_string()),
        }],
        thread_resume_failure: Some(failure),
        ..AgentTurnOutput::default()
    }
}
