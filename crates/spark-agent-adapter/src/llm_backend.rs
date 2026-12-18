use std::collections::BTreeMap;

use agent_client_protocol::v1::schema::StopReason;
use serde_json::{json, Value};
use spark_common::agent_settings::HarnessIdentity;
use spark_common::events::{TurnStreamEvent, TurnStreamEventKind, TurnStreamSource};

use crate::agent::{
    AgentError, AgentRequestUserInputAnswerRequest, AgentThreadResumeFailure, AgentTurnBackend,
    AgentTurnEventSink, AgentTurnOutput, AgentTurnRequest,
};
use crate::claude_code::ClaudeCodeBackend;
use crate::codex_app_server::{CodexAppServerBackend, CodexAppServerError};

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
    history_loader: Option<crate::agent::LazyHistoryLoader>,
) -> Result<AgentTurnOutput, AgentError> {
    let turn = crate::acp::run_turn_with_history_loader(
        request,
        harness,
        event_sink.as_ref(),
        history_loader,
    )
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
        self.run_turn_with_event_sink_and_history_loader(request, event_sink, None)
    }

    fn run_turn_with_event_sink_and_history_loader(
        &self,
        request: AgentTurnRequest,
        event_sink: Option<AgentTurnEventSink>,
        history_loader: Option<crate::agent::LazyHistoryLoader>,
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
                    .run_agent_turn_with_event_sink_and_history_loader(
                        request,
                        event_sink,
                        history_loader,
                    )
                    .map_err(claude_code_agent_error)
            }
            Owner::Acp(harness) => {
                run_acp_chat_turn(&request, &harness, event_sink, history_loader)
            }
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
        if let Some(summary) = crate::config::execution_setting(&call.metadata, "reasoning_summary")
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
        command =
            spark_common::background_command(crate::claude_code::claude_program(native.as_ref()));
        command.envs(crate::process_env::spark_agent_environment(
            std::env::var("PATH").ok().as_deref(),
        ));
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

fn non_empty(value: &str) -> Option<&str> {
    let value = value.trim();
    (!value.is_empty()).then_some(value)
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

fn agent_error(message: String) -> AgentError {
    AgentError {
        message,
        retryable: false,
        raw: None,
    }
}
