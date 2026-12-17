//! Claude Code CLI backend: runs an agent turn by driving `claude -p` with
//! stream-json output. Authentication comes from the Claude Code login on the
//! host (subscription or API key) — Spark never handles the credential.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::env;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;
use std::time::Duration;

use crate::Usage;
use serde_json::{json, Value};
use spark_common::agent_settings::NativeAgentSettings;
use spark_common::events::{
    TurnStreamChannel, TurnStreamEvent, TurnStreamEventKind, TurnStreamSource,
};
use uuid::Uuid;

use crate::agent::{
    AgentRawLogLine, AgentThreadResumeFailure, AgentTurnEventSink, AgentTurnOutput,
    AgentTurnRequest, LazyHistoryLoader,
};
use crate::file_changes::{self, prefixed, FileChange};

pub mod auth;
mod control;

pub const CLAUDE_CODE_BACKEND: &str = "claude_code_cli";

const CLAUDE_CODE_BIN_ENV: &str = "SPARK_CLAUDE_CODE_BIN";
const CLAUDE_CODE_PERMISSION_MODE_ENV: &str = "SPARK_CLAUDE_CODE_PERMISSION_MODE";
const CLAUDE_CODE_CONFIG_DIR_ENV: &str = "SPARK_CLAUDE_CODE_CONFIG_DIR";
const MCP_CONNECTION_NONBLOCKING_ENV: &str = "MCP_CONNECTION_NONBLOCKING";
const DEFAULT_PERMISSION_MODE: &str = "bypassPermissions";
/// How a `--resume` of a session the CLI no longer has fails.
const MISSING_SESSION_ERROR: &str = "No conversation found with session ID:";
/// Claude Code's own diagnostics in a result's `errors`, not the failure.
const DIAGNOSTIC_ERROR_PREFIX: &str = "[ede_diagnostic]";
/// Claude Code's frame around a foreground subagent's report, whose every
/// line it indents by two spaces.
const SUBAGENT_HAND_BACK: &str = "[Subagent hand-back]";
const SUBAGENT_REPORT_FOLLOWS: &str = "The report follows:";
const TOOL_RESULT_PREVIEW_LIMIT: usize = 4000;
/// The resumed session's cumulative `modelUsage` at the start of a turn, as
/// recorded in the previous turn's usage payload under `model_usage`.
pub const MODEL_USAGE_SNAPSHOT_METADATA_KEY: &str = "spark.runtime.claude_code.model_usage";
/// Result subtype of a `--json-schema` turn whose answer never validated.
pub const STRUCTURED_OUTPUT_RETRIES_EXHAUSTED_SUBTYPE: &str = "error_max_structured_output_retries";

#[derive(Debug, Clone, PartialEq)]
pub struct ClaudeCodeError {
    pub message: String,
    pub retryable: bool,
    pub details: Option<Value>,
}

/// The `--settings` value for the request's service tier. Standard sets fast
/// mode off, so a user-level fastMode never applies.
pub(crate) fn fast_mode_settings(metadata: &BTreeMap<String, Value>) -> Result<String, String> {
    let fast_mode = match crate::config::execution_setting(metadata, "service_tier") {
        None | Some("standard") => false,
        Some("fast") => true,
        Some(tier) => {
            return Err(format!(
                "claude code does not offer the {tier} service tier"
            ))
        }
    };
    Ok(json!({ "fastMode": fast_mode }).to_string())
}

impl ClaudeCodeError {
    fn configuration(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            retryable: false,
            details: None,
        }
    }

    fn runtime(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            retryable: true,
            details: None,
        }
    }
}

#[derive(Debug, Default)]
pub struct ClaudeCodeBackend;

impl ClaudeCodeBackend {
    pub fn new() -> Self {
        Self
    }

    pub fn answer_request_user_input(
        &self,
        request: crate::agent::AgentRequestUserInputAnswerRequest,
    ) -> AgentTurnOutput {
        control::answer(request)
    }

    pub fn interrupt(&self, project_path: &str, conversation_id: &str) -> bool {
        control::interrupt(project_path, conversation_id)
    }

    /// Ends the turn and kills its process, for a stop the CLI cannot take
    /// as an interrupt.
    pub fn terminate(&self, project_path: &str, conversation_id: &str) -> bool {
        control::terminate(project_path, conversation_id)
    }

    /// Writes a user message into the running turn with no priority, so it
    /// folds in between tool rounds. The turn stays open until a result
    /// lists it as delivered.
    pub fn send_message(
        &self,
        project_path: &str,
        conversation_id: &str,
        message_id: &str,
        message: &str,
    ) -> bool {
        control::send_message(project_path, conversation_id, message_id, message)
    }

    pub fn run_agent_turn(
        &self,
        request: AgentTurnRequest,
    ) -> Result<AgentTurnOutput, ClaudeCodeError> {
        self.run_agent_turn_with_event_sink(request, None)
    }

    /// A turn whose `AskUserQuestion` calls reach the request-user-input route
    /// through the event sink. Without a sink nobody sees the question, so it
    /// is denied.
    pub fn run_agent_turn_with_event_sink(
        &self,
        request: AgentTurnRequest,
        event_sink: Option<AgentTurnEventSink>,
    ) -> Result<AgentTurnOutput, ClaudeCodeError> {
        self.run_agent_turn_with_event_sink_and_history_loader(request, event_sink, None)
    }

    /// Like [`Self::run_agent_turn_with_event_sink`], with an optional lazy
    /// history loader invoked only if `--resume` is rejected and this turn
    /// restarts on a fresh session.
    pub fn run_agent_turn_with_event_sink_and_history_loader(
        &self,
        request: AgentTurnRequest,
        event_sink: Option<AgentTurnEventSink>,
        history_loader: Option<LazyHistoryLoader>,
    ) -> Result<AgentTurnOutput, ClaudeCodeError> {
        let questions = if event_sink.is_some() {
            control::Questions::Chat
        } else {
            control::Questions::Deny
        };
        self.run(request, event_sink, questions, history_loader)
    }

    /// A turn nobody can answer questions in; `AskUserQuestion` is denied.
    pub fn run_agent_turn_without_questions(
        &self,
        request: AgentTurnRequest,
        event_sink: Option<AgentTurnEventSink>,
    ) -> Result<AgentTurnOutput, ClaudeCodeError> {
        self.run(request, event_sink, control::Questions::Deny, None)
    }

    fn run(
        &self,
        mut request: AgentTurnRequest,
        event_sink: Option<AgentTurnEventSink>,
        questions: control::Questions,
        history_loader: Option<LazyHistoryLoader>,
    ) -> Result<AgentTurnOutput, ClaudeCodeError> {
        let resumed_session_id =
            metadata_string(&request.metadata, "spark.runtime.claude_code.session_id")
                .or_else(|| metadata_string(&request.metadata, "claude_code.session_id"));
        let mut turn = Turn::new(&request, resumed_session_id.is_some());
        let mut thread_resume_failure = None;
        let result = self.run_with_respawn(
            &request,
            &event_sink,
            resumed_session_id.as_deref(),
            &questions,
            &mut turn,
        );
        // A turn that dies mid-thought never closes its block.
        let thinking_ended = turn.state.end_thinking();
        turn.push(thinking_ended, |event| {
            if let Some(sink) = &event_sink {
                sink(event.clone());
            }
        });
        if let Err(error) = result {
            // The stored session never started or no longer exists, so start
            // a fresh one.
            let Some(discarded_session_id) = resumed_session_id.filter(|_| {
                turn.resume_rejected
                    || (turn.state.session_id.is_none()
                        && error.message.contains("without a result event"))
            }) else {
                return Err(error);
            };
            if request.history.is_empty() {
                if let Some(loader) = &history_loader {
                    request.history =
                        loader().map_err(|error| ClaudeCodeError::configuration(error.message))?;
                }
            }
            turn = Turn::new(&request, false);
            self.run_with_respawn(&request, &event_sink, None, &questions, &mut turn)?;
            thread_resume_failure = Some(AgentThreadResumeFailure {
                message: format!(
                    "claude code could not resume session {discarded_session_id}; started a fresh session"
                ),
                error_code: Some("thread_resume_failure".to_string()),
                details: Some(json!({"discarded_session_id": discarded_session_id})),
            });
        }

        let Turn {
            app_turn_id,
            state,
            events,
            raw_log_lines,
            ..
        } = turn;
        if state.is_error
            && state.result_subtype.as_deref() != Some(STRUCTURED_OUTPUT_RETRIES_EXHAUSTED_SUBTYPE)
        {
            let text = state.error_text();
            let result = state.result_payload.clone().unwrap_or_default();
            let api_status = result["api_error_status"].as_u64();
            let mut reasons = vec![state.result_subtype.clone().unwrap_or("error".into())];
            reasons.extend(api_status.map(|status| format!("API error {status}")));
            reasons.extend(
                result["terminal_reason"]
                    .as_str()
                    .filter(|reason| *reason != "completed")
                    .map(str::to_string),
            );
            // Any reason, in `errors` or the result's own text, may be the
            // sign-in; earlier assistant text that mentions it is not.
            let auth_required = result_errors(&result)
                .into_iter()
                .chain(state.result_text.as_deref())
                .any(auth::requires_login);
            return Err(ClaudeCodeError {
                message: if auth_required {
                    auth::AUTH_REQUIRED_MESSAGE.to_string()
                } else {
                    format!("claude code turn failed ({}): {text}", reasons.join(", "))
                },
                // Rate limited or overloaded: the same turn may succeed later.
                retryable: !auth_required && matches!(api_status, Some(429 | 529)),
                details: state.result_payload.clone(),
            });
        }
        Ok(AgentTurnOutput {
            app_thread_id: state.session_id.clone(),
            app_turn_id: Some(app_turn_id),
            final_assistant_text: non_empty(&state.resolved_final_text()).map(str::to_string),
            token_usage: state.usage_payload.clone(),
            token_usage_breakdown: state.usage_payload,
            events,
            raw_log_lines: raw_log_lines.into_vec(),
            thread_resume_failure,
        })
    }

    /// Runs the turn's process; if it dies before the turn ends once its
    /// session is known, resumes that session once to finish the turn.
    fn run_with_respawn(
        &self,
        request: &AgentTurnRequest,
        event_sink: &Option<AgentTurnEventSink>,
        resume_session_id: Option<&str>,
        questions: &control::Questions,
        turn: &mut Turn,
    ) -> Result<(), ClaudeCodeError> {
        let Err(error) = self.run_process(
            request,
            event_sink,
            resume_session_id,
            None,
            questions,
            turn,
        ) else {
            return Ok(());
        };
        let Some(session_id) = turn.state.session_id.clone().filter(|_| !turn.stopping) else {
            return Err(error);
        };
        tracing::warn!(error = %error.message, "Claude Code exited mid-turn; resuming its session");
        turn.raw_log_lines.push(
            "control",
            format!("Claude Code control: respawning with --resume {session_id}"),
        );
        self.run_process(
            request,
            event_sink,
            Some(&session_id),
            Some(CONTINUATION_PROMPT),
            questions,
            turn,
        )
        .map_err(|_| error)
    }

    /// One Claude process. Ok once the turn has ended; Err if the process
    /// exited first.
    fn run_process(
        &self,
        request: &AgentTurnRequest,
        event_sink: &Option<AgentTurnEventSink>,
        resume_session_id: Option<&str>,
        continuation: Option<&str>,
        questions: &control::Questions,
        turn: &mut Turn,
    ) -> Result<(), ClaudeCodeError> {
        let working_dir = PathBuf::from(&request.project_path);
        if !working_dir.exists() {
            return Err(ClaudeCodeError::configuration(format!(
                "claude code working directory is unavailable in the runtime: {}",
                working_dir.display()
            )));
        }
        let configuration = crate::config::captured_session_config(&request.metadata)
            .map_err(ClaudeCodeError::configuration)?;
        let native = configuration.as_ref().map(|config| &config.native);
        let (executable, mut command) = claude_command(native);
        command
            .envs(crate::agent::agent_turn_env(Some(request)))
            .arg("-p")
            .arg("--output-format")
            .arg("stream-json")
            .arg("--input-format")
            .arg("stream-json")
            .arg("--permission-prompt-tool")
            .arg("stdio")
            .arg("--include-partial-messages")
            // A foreground subagent's text streams under its call, as a
            // background one's does.
            .arg("--forward-subagent-text")
            .arg("--verbose")
            // Without it thinking blocks carry no text, and the
            // showThinkingSummaries setting does not change that.
            // ponytail: hidden flag, seen on CLI 2.1.317; an older CLI that
            // lacks it fails the launch. Add a version gate if that matters.
            .arg("--thinking-display")
            .arg("summarized")
            // Resumes otherwise reuse the session's first system prompt and
            // ignore the instructions appended below.
            .arg("--system-prompt-snapshot")
            .arg("off")
            .arg("--permission-mode")
            .arg(if plan_mode(request) {
                "plan".to_string()
            } else {
                native
                    .and_then(|config| config.claude_permission_mode.clone())
                    .unwrap_or_else(permission_mode)
            })
            .current_dir(&working_dir);
        if let Some(model) = request.model.as_deref().and_then(non_empty) {
            command.arg("--model").arg(model);
        }
        if let Some(effort) = request.reasoning_effort.as_deref().and_then(non_empty) {
            command.arg("--effort").arg(effort);
        }
        command
            .arg("--settings")
            .arg(fast_mode_settings(&request.metadata).map_err(ClaudeCodeError::configuration)?);
        if let Some(session_id) = resume_session_id {
            command.arg("--resume").arg(session_id);
            // A resumed session's tools include its MCP servers', so connect
            // them before its first request rather than racing it.
            if env::var_os(MCP_CONNECTION_NONBLOCKING_ENV).is_none()
                && !command
                    .get_envs()
                    .any(|(key, _)| key == MCP_CONNECTION_NONBLOCKING_ENV)
            {
                command.env(MCP_CONNECTION_NONBLOCKING_ENV, "0");
            }
        }
        if let Some(schema) = request
            .metadata
            .get(crate::codergen::DECISION_ENVELOPE_SCHEMA_METADATA_KEY)
        {
            command.arg("--json-schema").arg(schema.to_string());
        }
        // Pinned instructions ride every spawn, resumed or not; the file lives
        // until this turn's process has exited.
        let instructions = metadata_string(
            &request.metadata,
            crate::agent::AGENT_INSTRUCTIONS_METADATA_KEY,
        )
        .map(|text| {
            let mut file = tempfile::NamedTempFile::new()?;
            file.write_all(text.as_bytes())?;
            Ok::<_, std::io::Error>(file)
        })
        .transpose()
        .map_err(|error| {
            ClaudeCodeError::runtime(format!("claude code instructions write failed: {error}"))
        })?;
        if let Some(file) = &instructions {
            command.arg("--append-system-prompt-file").arg(file.path());
        }
        // Background tasks hold the turn open, so keep them on even when Spark
        // itself runs under an agent that disabled them. Long gates such as
        // `just test` exceed Claude Code's 10-minute foreground cap.
        // ponytail: fixed 1h cap; make it configurable if a gate needs longer.
        command
            .env_remove("CLAUDE_CODE_DISABLE_BACKGROUND_TASKS")
            .env("BASH_DEFAULT_TIMEOUT_MS", "3600000")
            .env("BASH_MAX_TIMEOUT_MS", "3600000")
            // Compact well before the CLI's 1M default. A user's Claude
            // settings `env` can still override this.
            .env("CLAUDE_CODE_AUTO_COMPACT_WINDOW", "300000")
            // CLI 2.1.335+ then reports system/session_state_changed, whose
            // `idle` the turn waits for before it ends.
            .env("CLAUDE_CODE_SDK_READS_SESSION_STATE", "1");

        // Attachments are read before spawning so a missing file fails cleanly.
        let content = match continuation {
            Some(text) => json!(text),
            None => {
                let (prompt_text, content) =
                    user_message_content(request, resume_session_id.is_none())?;
                crate::initial_context::capture_if_configured(
                    &request.metadata,
                    &prompt_text,
                    "claude_code_turn_input",
                )
                .map_err(|error| {
                    ClaudeCodeError::configuration(format!(
                        "initial context capture failed: {error}"
                    ))
                })?;
                content
            }
        };
        let (connection, _live, messages) = control::start(
            command,
            request,
            resume_session_id.filter(|_| continuation.is_none()),
            questions.clone(),
            content,
            turn,
            event_sink.is_some(),
        )
        .map_err(|error| launch_error(&executable, error))?;
        // The sink runs here, off the connection worker, which keeps
        // answering the CLI and other threads meanwhile.
        let mut outcome = None;
        for message in messages {
            match message {
                control::Message::Event(event) => {
                    if let Some(sink) = event_sink {
                        sink(event);
                    }
                }
                control::Message::Done(done, ended, late) => {
                    *turn = *done;
                    outcome = Some(ended);
                    if let Some(sink) = event_sink {
                        late.into_iter().for_each(|event| sink(event));
                    }
                    break;
                }
            }
        }
        match outcome {
            Some(control::Outcome::Ended) => Ok(()),
            Some(control::Outcome::Failed(message)) => Err(ClaudeCodeError {
                message,
                retryable: false,
                details: None,
            }),
            Some(control::Outcome::Exited(status)) => {
                let stderr = connection.stderr();
                let stderr_lines = stderr.lines().collect::<Vec<_>>();
                let stderr_tail = stderr_lines[stderr_lines.len().saturating_sub(10)..].join("\n");
                Err(ClaudeCodeError::runtime(format!(
                    "claude code exited ({status}) {}; stderr tail:\n{stderr_tail}",
                    if turn.state.result_payload.is_none() {
                        "without a result event"
                    } else {
                        "before the turn ended"
                    }
                )))
            }
            None => Err(ClaudeCodeError {
                message: "claude code connection worker stopped".into(),
                retryable: false,
                details: None,
            }),
        }
    }
}

const CONTINUATION_PROMPT: &str =
    "Your previous process exited before this turn finished. Continue the task where you left off.";
const EXIT_GRACE: Duration = Duration::from_secs(3);
const MAX_RAW_LOG_LINES: usize = 256;
const MAX_RAW_LOG_BYTES: usize = 256 * 1024;

/// Bounded tail buffer for raw stdio/control log lines gathered during one turn.
#[derive(Default)]
struct BoundedRawLog {
    lines: VecDeque<AgentRawLogLine>,
    bytes: usize,
}

impl BoundedRawLog {
    fn push(&mut self, direction: impl Into<String>, line: String) {
        let direction = direction.into();
        let line = if line.len() > MAX_RAW_LOG_BYTES {
            spark_common::segments::truncate_utf8(&line, MAX_RAW_LOG_BYTES).0
        } else {
            line
        };
        let entry_bytes = line.len();
        while self.lines.len() >= MAX_RAW_LOG_LINES
            || (!self.lines.is_empty() && self.bytes + entry_bytes > MAX_RAW_LOG_BYTES)
        {
            if let Some(dropped) = self.lines.pop_front() {
                self.bytes = self.bytes.saturating_sub(dropped.line.len());
            }
        }
        self.bytes += entry_bytes;
        self.lines.push_back(AgentRawLogLine { direction, line });
    }

    fn extend_from(&mut self, other: &mut Self) {
        while let Some(entry) = other.lines.pop_front() {
            other.bytes = other.bytes.saturating_sub(entry.line.len());
            self.push(entry.direction, entry.line);
        }
    }

    fn into_vec(self) -> Vec<AgentRawLogLine> {
        self.lines.into_iter().collect()
    }
}

/// Everything one turn has gathered, across its results and processes.
#[derive(Default)]
struct Turn {
    app_turn_id: String,
    state: ClaudeCodeTurnState,
    events: Vec<TurnStreamEvent>,
    raw_log_lines: BoundedRawLog,
    stopping: bool,
    /// The CLI refused at startup to resume the stored session.
    resume_rejected: bool,
}

impl Turn {
    fn new(request: &AgentTurnRequest, resumed: bool) -> Self {
        let mut state = ClaudeCodeTurnState::default();
        if resumed {
            if let Some(snapshot) = request.metadata.get(MODEL_USAGE_SNAPSHOT_METADATA_KEY) {
                state.start_model_usage = snapshot.clone();
            }
        }
        Self {
            app_turn_id: Uuid::new_v4().to_string(),
            state,
            events: Vec::new(),
            raw_log_lines: BoundedRawLog::default(),
            ..Self::default()
        }
    }

    /// Records `events`, each after `deliver` has seen it.
    fn push(&mut self, events: Vec<TurnStreamEvent>, mut deliver: impl FnMut(&TurnStreamEvent)) {
        for mut event in events {
            event.source.app_turn_id = Some(self.app_turn_id.clone());
            deliver(&event);
            // Thinking progress is live-only: it is never part of the turn's record.
            if event.thinking_state().is_none() {
                self.events.push(event);
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeCodeModelMetadata {
    pub id: String,
    pub display: String,
    /// Effort levels the model accepts; empty when it reports none.
    pub supported_efforts: Vec<String>,
    /// Service tiers beyond the implicit Standard: `fast` when the model
    /// supports fast mode.
    pub supported_service_tiers: Vec<String>,
}

const MODEL_DISCOVERY_REQUEST_ID: &str = "spark-model-discovery";
const MODEL_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(20);

/// Queries the installed CLI's selectable model catalog over its stdio
/// control protocol (`control_request` subtype `list_models`). The protocol
/// is what the Agent SDK's `supportedModels()` uses; it is not formally
/// documented, so failures here are expected to fall back to static aliases
/// at the caller.
pub fn list_available_claude_code_models() -> Result<Vec<ClaudeCodeModelMetadata>, ClaudeCodeError>
{
    list_available_claude_code_models_with_settings(None)
}

pub fn list_available_claude_code_models_with_settings(
    native: Option<&spark_common::agent_settings::NativeAgentSettings>,
) -> Result<Vec<ClaudeCodeModelMetadata>, ClaudeCodeError> {
    let (executable, mut command) = claude_command(native);
    command
        .arg("-p")
        .arg("--verbose")
        .arg("--input-format")
        .arg("stream-json")
        .arg("--output-format")
        .arg("stream-json")
        // Discovery is project-independent; a neutral working directory keeps
        // project-level hooks and instructions out of the probe.
        .current_dir(env::temp_dir());
    let (answer, answered) = mpsc::channel();
    let connection = crate::stdio_transport::launch(
        command,
        crate::stdio_transport::LIMITS,
        |endpoints| async move {
            let _ = answer.send(discover_models(endpoints).await);
        },
    )
    .map_err(|error| log_model_discovery_error(launch_error(&executable, error)))?;
    let outcome = answered
        .recv()
        .unwrap_or_else(|_| Err("claude code model discovery stopped".into()));
    drop(connection);
    let message =
        outcome.map_err(|error| log_model_discovery_error(ClaudeCodeError::runtime(error)))?;
    let response = message.get("response").cloned().unwrap_or(Value::Null);
    if response.get("request_id").and_then(Value::as_str) != Some(MODEL_DISCOVERY_REQUEST_ID) {
        return Err(log_model_discovery_error(ClaudeCodeError::runtime(
            "claude code control response did not match the list_models request",
        )));
    }
    if response.get("subtype").and_then(Value::as_str) != Some("success") {
        let detail = response
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("unknown error");
        return Err(log_model_discovery_error(ClaudeCodeError::runtime(
            format!("claude code list_models request failed: {detail}"),
        )));
    }
    Ok(claude_code_models_from_list_result(
        response.get("response").unwrap_or(&Value::Null),
    ))
}

/// Sends the `list_models` request and waits for the first control response.
/// The CLI answers on its own schedule (startup hooks run first), so the
/// timeout bounds the wait; stdin stays open until then so the CLI does not
/// treat input as finished.
async fn discover_models(endpoints: crate::stdio_transport::Endpoints) -> Result<Value, String> {
    let crate::stdio_transport::Endpoints {
        mut stdout,
        stdin,
        status,
        ..
    } = endpoints;
    let request = json!({
        "type": "control_request",
        "request_id": MODEL_DISCOVERY_REQUEST_ID,
        "request": {"subtype": "list_models"},
    });
    stdin
        .send(request.to_string())
        .map_err(|refused| format!("claude code control request write failed: {refused:?}"))?;
    let response = tokio::time::timeout(MODEL_DISCOVERY_TIMEOUT, async {
        while let Some(line) = stdout.next().await {
            let Ok(message) = serde_json::from_str::<Value>(&line.text) else {
                continue;
            };
            if message["type"] == "control_response" {
                return Some(message);
            }
        }
        None
    })
    .await;
    response
        .ok()
        .flatten()
        .ok_or_else(|| match status.borrow().write_failure.clone() {
            Some(error) => format!("claude code control request write failed: {error}"),
            None => {
                "claude code exited or timed out without answering the list_models control request"
                    .into()
            }
        })
}

/// Maps a `list_models` result (`{"models": [...]}`) onto the metadata the
/// chooser needs. The `default` pseudo-entry maps to an empty id: a blank
/// model means "the CLI's default" on this provider, so the catalog's own
/// label ends up on the state a fresh conversation is actually in.
pub fn claude_code_models_from_list_result(result: &Value) -> Vec<ClaudeCodeModelMetadata> {
    let Some(entries) = result.get("models").and_then(Value::as_array) else {
        return Vec::new();
    };
    entries
        .iter()
        .filter_map(|entry| {
            let value = entry
                .get("value")
                .and_then(Value::as_str)
                .and_then(non_empty)?;
            let id = if value == "default" { "" } else { value };
            let display = entry
                .get("displayName")
                .and_then(Value::as_str)
                .and_then(non_empty)
                .unwrap_or(value);
            let supported_efforts = entry
                .get("supportedEffortLevels")
                .and_then(Value::as_array)
                .map(|levels| {
                    levels
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let fast = entry.get("supportsFastMode").and_then(Value::as_bool) == Some(true);
            Some(ClaudeCodeModelMetadata {
                id: id.to_string(),
                display: display.to_string(),
                supported_efforts,
                supported_service_tiers: fast.then(|| "fast".to_string()).into_iter().collect(),
            })
        })
        .collect()
}

fn log_model_discovery_error(error: ClaudeCodeError) -> ClaudeCodeError {
    tracing::warn!(
        error = %error.message,
        "Claude Code model discovery failed"
    );
    error
}

/// The turn's text and its stream-json `content`: the plain prompt string
/// for text-only turns, else text plus base64 image blocks. Files that are
/// not native images travel as local references in the text, as do earlier
/// attachments when the session starts fresh.
fn user_message_content(
    request: &AgentTurnRequest,
    fresh_session: bool,
) -> Result<(String, Value), ClaudeCodeError> {
    use base64::Engine as _;

    let attachments = crate::attachments::request_attachments(&request.metadata);
    let earlier = if fresh_session {
        crate::attachments::history_attachments(&request.history)
    } else {
        Vec::new()
    };
    let text = crate::attachments::prompt_with_attachment_references(
        &request.prompt,
        &attachments,
        &earlier,
    );
    let images = attachments
        .iter()
        .filter(|attachment| attachment.is_native_image())
        .collect::<Vec<_>>();
    if images.is_empty() {
        return Ok((text.clone(), Value::String(text)));
    }
    let mut blocks = Vec::new();
    if !text.is_empty() {
        blocks.push(json!({"type": "text", "text": text}));
    }
    for image in images {
        let bytes = std::fs::read(&image.path).map_err(|error| {
            ClaudeCodeError::configuration(format!(
                "claude code could not read attachment {}: {error}",
                image.filename
            ))
        })?;
        // The API rejects an image whose declared type does not match its bytes.
        let media_type = sniffed_image_media_type(&bytes).unwrap_or(&image.media_type);
        blocks.push(json!({
            "type": "image",
            "source": {
                "type": "base64",
                "media_type": media_type,
                "data": base64::engine::general_purpose::STANDARD.encode(bytes),
            },
        }));
    }
    Ok((text, Value::Array(blocks)))
}

/// The native image format `bytes` start with, if any.
fn sniffed_image_media_type(bytes: &[u8]) -> Option<&'static str> {
    match bytes {
        [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', ..] => Some("image/png"),
        [0xff, 0xd8, 0xff, ..] => Some("image/jpeg"),
        [b'G', b'I', b'F', b'8', b'7' | b'9', b'a', ..] => Some("image/gif"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some("image/webp"),
        _ => None,
    }
}

/// Accumulates one `claude -p` stream-json turn and maps each protocol
/// message onto the TurnStreamEvent vocabulary the journal already renders.
#[derive(Debug, Default)]
struct ClaudeCodeTurnState {
    session_id: Option<String>,
    assistant_texts: Vec<String>,
    result_text: Option<String>,
    result_subtype: Option<String>,
    result_payload: Option<Value>,
    usage_payload: Option<Value>,
    start_model_usage: Value,
    is_error: bool,
    /// The final result has been reported; earlier results are commentary.
    completed: bool,
    block_counter: usize,
    /// Each agent's streamed blocks, keyed by the subagent call it runs
    /// under; None is the turn's own agent.
    blocks: BTreeMap<Option<String>, AgentBlocks>,
    last_text_item_id: Option<String>,
    /// The item the latest result's text was reported under.
    result_item_id: Option<String>,
    tool_calls: BTreeMap<String, Value>,
    /// Correlates Claude task lifecycle frames (`task_id`) back to the spawning
    /// `tool_use_id` when later progress/notification frames omit `tool_use_id`.
    task_tool_use_ids: BTreeMap<String, String>,
    /// Background agent calls whose launch result left them running; only
    /// their task_notification ends them.
    background_agents: BTreeSet<String>,
    /// The thinking block in progress, as the live indicator reports it.
    thinking_block: Option<ThinkingBlockProgress>,
}

/// The item ids of one agent's blocks: those streaming, by content index,
/// and those streamed but not yet completed, oldest first.
#[derive(Debug, Default)]
struct AgentBlocks {
    partial: BTreeMap<usize, String>,
    pending_text: VecDeque<String>,
    pending_reasoning: VecDeque<String>,
}

#[derive(Debug)]
struct ThinkingBlockProgress {
    estimated_tokens: Option<u64>,
    reported_at: std::time::Instant,
}

/// Token updates arrive per delta; live clients need about one a second.
const THINKING_PROGRESS_INTERVAL: Duration = Duration::from_secs(1);

impl ClaudeCodeTurnState {
    fn resolved_final_text(&self) -> String {
        self.result_text
            .clone()
            .unwrap_or_else(|| self.assistant_texts.join("\n"))
            .trim()
            .to_string()
    }

    /// Why a failed result failed: its `errors`, else its text.
    fn error_text(&self) -> String {
        let errors = self
            .result_payload
            .as_ref()
            .map(result_errors)
            .unwrap_or_default();
        if errors.is_empty() {
            self.resolved_final_text()
        } else {
            errors.join("\n")
        }
    }

    /// `last` marks a result that ends the turn.
    fn ingest(&mut self, message: &Value, last: bool) -> Vec<TurnStreamEvent> {
        let message_type = message.get("type").and_then(Value::as_str).unwrap_or("");
        if let Some(session_id) = message.get("session_id").and_then(Value::as_str) {
            self.session_id
                .get_or_insert_with(|| session_id.to_string());
        }
        match message_type {
            "system" => self.ingest_system(message),
            "assistant" => self.ingest_assistant(message),
            "stream_event" => self.ingest_stream_event(message),
            "user" => self.ingest_user(message),
            "result" => self.ingest_result(message, last),
            // Protocol traffic; Control answers it and the raw log keeps it.
            "control_response" => Vec::new(),
            "rate_limit_event" => {
                let info = &message["rate_limit_info"];
                match rate_limit_message(info) {
                    Some(text) => vec![self.warning("rate_limit_event", text, message)],
                    None => Vec::new(),
                }
            }
            other => vec![stream_event(
                TurnStreamEventKind::Other(other.to_string()),
                self.session_id.as_deref(),
                other,
                |event| {
                    event.details = Some(message.clone());
                },
            )],
        }
    }

    fn delivered_events(&self, sent: Vec<(String, String)>) -> Vec<TurnStreamEvent> {
        sent.into_iter()
            .map(|(message_id, message)| {
                stream_event(
                    TurnStreamEventKind::Other("user_message_delivered".into()),
                    self.session_id.as_deref(),
                    "user_message_delivered",
                    |event| {
                        event.source.item_id = Some(message_id);
                        event.message = Some(message);
                        event.status = Some("delivered".into());
                    },
                )
            })
            .collect()
    }

    fn ingest_system(&mut self, message: &Value) -> Vec<TurnStreamEvent> {
        let subtype = message
            .get("subtype")
            .and_then(Value::as_str)
            .unwrap_or("system");
        let compaction = |kind, text: Option<String>| {
            stream_event(
                kind,
                self.session_id.as_deref(),
                &format!("system_{subtype}"),
                |event| {
                    event.message = text;
                    event.details = Some(message.clone());
                },
            )
        };
        match subtype {
            "status" if message["status"] == "compacting" => {
                return vec![compaction(
                    TurnStreamEventKind::ContextCompactionStarted,
                    None,
                )];
            }
            "compact_boundary" => {
                let metadata = &message["compact_metadata"];
                let freed = match (
                    metadata["pre_tokens"].as_u64(),
                    metadata["post_tokens"].as_u64(),
                ) {
                    (Some(pre), Some(post)) => Some(format!(
                        "Context compacted ({} \u{2192} {} tokens).",
                        short_tokens(pre),
                        short_tokens(post)
                    )),
                    _ => None,
                };
                return vec![compaction(
                    TurnStreamEventKind::ContextCompactionCompleted,
                    freed,
                )];
            }
            "api_retry" => {
                let text = retry_message(message);
                return vec![self.warning("system_api_retry", text, message)];
            }
            "thinking_tokens" => {
                return if parent_tool_use_id(message).is_none() {
                    self.thinking_tokens(message["estimated_tokens"].as_u64())
                } else {
                    Vec::new()
                };
            }
            // A subagent's lifecycle updates the tool call that spawned it.
            "task_started" | "task_updated" => {
                self.record_task_tool_use_id(message);
                return Vec::new();
            }
            "task_progress" | "task_notification" => {
                self.record_task_tool_use_id(message);
                return self.subagent_update(subtype, message).into_iter().collect();
            }
            // Turn control only; the raw log keeps it.
            "session_state_changed" => return Vec::new(),
            _ => {}
        }
        let raw_kind = format!("system_{subtype}");
        vec![stream_event(
            TurnStreamEventKind::Other(raw_kind.clone()),
            self.session_id.as_deref(),
            &raw_kind,
            |event| {
                event.message = message
                    .get("model")
                    .and_then(Value::as_str)
                    .map(|model| format!("claude code session started (model {model})"));
                event.details = Some(message.clone());
            },
        )]
    }

    fn thinking_tokens(&mut self, estimated_tokens: Option<u64>) -> Vec<TurnStreamEvent> {
        let now = std::time::Instant::now();
        let (due, estimated_tokens) = match self.thinking_block.as_mut() {
            Some(block) => {
                block.estimated_tokens = estimated_tokens.or(block.estimated_tokens);
                let due = block.reported_at.elapsed() >= THINKING_PROGRESS_INTERVAL;
                if due {
                    block.reported_at = now;
                }
                (due, block.estimated_tokens)
            }
            None => {
                self.thinking_block = Some(ThinkingBlockProgress {
                    estimated_tokens,
                    reported_at: now,
                });
                (true, estimated_tokens)
            }
        };
        if due {
            vec![self.thinking_event(true, estimated_tokens)]
        } else {
            Vec::new()
        }
    }

    /// Closes the thinking block in progress, if any, with its last estimate.
    fn end_thinking(&mut self) -> Vec<TurnStreamEvent> {
        match self.thinking_block.take() {
            Some(block) => vec![self.thinking_event(false, block.estimated_tokens)],
            None => Vec::new(),
        }
    }

    fn thinking_event(&self, active: bool, estimated_tokens: Option<u64>) -> TurnStreamEvent {
        let mut event = TurnStreamEvent::thinking_progress(active, estimated_tokens);
        event.source.backend = Some(CLAUDE_CODE_BACKEND.to_string());
        event.source.app_thread_id = self.session_id.clone();
        event.source.raw_kind = Some("thinking_progress".to_string());
        event
    }

    /// A backend-neutral warning, shown as an agent event.
    fn warning(&self, raw_kind: &str, text: String, message: &Value) -> TurnStreamEvent {
        stream_event(
            TurnStreamEventKind::Other("warning".into()),
            self.session_id.as_deref(),
            raw_kind,
            |event| {
                event.message = Some(text);
                event.details = Some(message.clone());
            },
        )
    }

    fn record_task_tool_use_id(&mut self, message: &Value) {
        if let (Some(task_id), Some(tool_use_id)) = (
            message
                .get("task_id")
                .and_then(Value::as_str)
                .filter(|id| !id.trim().is_empty()),
            message
                .get("tool_use_id")
                .and_then(Value::as_str)
                .filter(|id| !id.trim().is_empty()),
        ) {
            self.task_tool_use_ids
                .insert(task_id.to_string(), tool_use_id.to_string());
        }
    }

    /// Folds a `task_progress` or `task_notification` frame into the parent
    /// subagent call and re-emits it; no new segment.
    fn subagent_update(&mut self, subtype: &str, message: &Value) -> Option<TurnStreamEvent> {
        let id = message
            .get("tool_use_id")
            .and_then(Value::as_str)
            .filter(|id| !id.trim().is_empty())
            .map(str::to_string)
            .or_else(|| {
                message
                    .get("task_id")
                    .and_then(Value::as_str)
                    .and_then(|task_id| self.task_tool_use_ids.get(task_id).cloned())
            })?;
        // Background Bash tasks report through the same frames; only a
        // subagent call takes them.
        let tool_call = self
            .tool_calls
            .get_mut(&id)?
            .as_object_mut()
            .filter(|call| call.get("kind").and_then(Value::as_str) == Some("subagent"))?;
        let status = if subtype == "task_progress" {
            if let Some(description) = message.get("description").filter(|value| value.is_string())
            {
                tool_call.insert("progress".to_string(), description.clone());
            }
            "updated"
        } else {
            if let Some(summary) = message.get("summary").filter(|value| value.is_string()) {
                tool_call.insert("summary".to_string(), summary.clone());
            }
            match message.get("status").and_then(Value::as_str) {
                Some("completed") => "completed",
                _ => "failed",
            }
        };
        for (key, pointer) in [
            ("tool_uses", "/usage/tool_uses"),
            ("total_tokens", "/usage/total_tokens"),
            ("duration_ms", "/usage/duration_ms"),
        ] {
            if let Some(value) = message.pointer(pointer).filter(|value| value.is_u64()) {
                tool_call.insert(key.to_string(), value.clone());
            }
        }
        if let Some(name) = message
            .get("last_tool_name")
            .filter(|value| value.is_string())
        {
            tool_call.insert("last_tool_name".to_string(), name.clone());
        }
        let tool_call = Value::Object(tool_call.clone());
        // Progress re-upserts the running segment live, as does a foreground
        // agent's notification, whose tool_result follows and ends it. A
        // background agent's launch result did not end it, so its
        // notification does.
        let background = status != "updated" && self.background_agents.remove(&id);
        let kind = match status {
            "completed" if background => TurnStreamEventKind::ToolCallCompleted,
            "failed" if background => TurnStreamEventKind::ToolCallFailed,
            _ => TurnStreamEventKind::ToolCallStarted,
        };
        Some(stream_event(
            kind,
            self.session_id.as_deref(),
            &format!("system_{subtype}"),
            |event| {
                event.tool_call = Some(tool_call);
                event.status = Some(status.to_string());
            },
        ))
    }

    fn ingest_assistant(&mut self, message: &Value) -> Vec<TurnStreamEvent> {
        // A subagent's text, thinking and tool calls nest under the call that
        // spawned it; only the turn's own text is its reply.
        let parent_call_id = parent_tool_use_id(message);
        let parent = parent_call_id.map(str::to_string);
        let mut events = Vec::new();
        let blocks = message
            .pointer("/message/content")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for block in blocks {
            match block.get("type").and_then(Value::as_str).unwrap_or("") {
                "text" => {
                    let text = block.get("text").and_then(Value::as_str).unwrap_or("");
                    if text.trim().is_empty() {
                        continue;
                    }
                    let item_id = self.completed_item_id(&parent, TurnStreamChannel::Assistant);
                    if parent.is_none() {
                        self.last_text_item_id = Some(item_id.clone());
                        self.assistant_texts.push(text.to_string());
                    }
                    events.push(stream_event(
                        TurnStreamEventKind::ContentCompleted,
                        self.session_id.as_deref(),
                        "assistant_text",
                        |event| {
                            event.channel = Some(TurnStreamChannel::Assistant);
                            event.content_delta = Some(text.to_string());
                            event.message = Some(text.to_string());
                            event.source.item_id = Some(item_id);
                            event.source.parent_call_id = parent.clone();
                            event.phase = Some("commentary".to_string());
                        },
                    ));
                }
                "thinking" => {
                    let thinking = block.get("thinking").and_then(Value::as_str).unwrap_or("");
                    if thinking.trim().is_empty() {
                        continue;
                    }
                    let item_id = self.completed_item_id(&parent, TurnStreamChannel::Reasoning);
                    events.push(stream_event(
                        TurnStreamEventKind::ContentCompleted,
                        self.session_id.as_deref(),
                        "assistant_thinking",
                        |event| {
                            event.channel = Some(TurnStreamChannel::Reasoning);
                            event.content_delta = Some(thinking.to_string());
                            event.message = Some(thinking.to_string());
                            event.source.item_id = Some(item_id);
                            event.source.parent_call_id = parent.clone();
                            event.phase = Some("commentary".to_string());
                        },
                    ));
                }
                "tool_use" => {
                    let mut tool_call = canonical_tool_call(&block);
                    if let Some(parent_call_id) = parent_call_id {
                        tool_call["parent_call_id"] = json!(parent_call_id);
                    }
                    if let Some(id) = block.get("id").and_then(Value::as_str) {
                        self.tool_calls.insert(id.to_string(), tool_call.clone());
                    }
                    events.push(stream_event(
                        TurnStreamEventKind::ToolCallStarted,
                        self.session_id.as_deref(),
                        "tool_use",
                        |event| {
                            event.tool_call = Some(tool_call);
                            event.status = Some("started".to_string());
                        },
                    ));
                }
                _ => {}
            }
        }
        events
    }

    fn ingest_stream_event(&mut self, message: &Value) -> Vec<TurnStreamEvent> {
        // A subagent streams its own blocks; the thinking indicator is the
        // turn's own agent's.
        let parent = parent_tool_use_id(message).map(str::to_string);
        let event = message.get("event").unwrap_or(message);
        match event.get("type").and_then(Value::as_str) {
            Some("message_start") => {
                self.blocks.entry(parent).or_default().partial.clear();
                return Vec::new();
            }
            Some("content_block_delta") => {}
            _ if parent.is_some() => return Vec::new(),
            Some("content_block_start") => {
                let thinking = matches!(
                    event.pointer("/content_block/type").and_then(Value::as_str),
                    Some("thinking" | "redacted_thinking")
                );
                return if thinking {
                    // Shows the indicator before the first token estimate.
                    self.thinking_tokens(None)
                } else {
                    self.end_thinking()
                };
            }
            Some("content_block_stop" | "message_stop") => return self.end_thinking(),
            _ => return Vec::new(),
        }
        let Some(index) = event
            .get("index")
            .and_then(Value::as_u64)
            .map(|value| value as usize)
        else {
            return Vec::new();
        };
        let delta = event.get("delta").unwrap_or(&Value::Null);
        let (channel, text, raw_kind) = match delta.get("type").and_then(Value::as_str) {
            Some("text_delta") => (
                TurnStreamChannel::Assistant,
                delta.get("text").and_then(Value::as_str),
                "assistant_text_delta",
            ),
            Some("thinking_delta") => (
                TurnStreamChannel::Reasoning,
                delta.get("thinking").and_then(Value::as_str),
                "assistant_thinking_delta",
            ),
            _ => return Vec::new(),
        };
        // A withheld thought's deltas carry only this estimate, with empty text.
        let mut events = match delta.get("estimated_tokens").and_then(Value::as_u64) {
            Some(tokens) if channel == TurnStreamChannel::Reasoning && parent.is_none() => {
                self.thinking_tokens(Some(tokens))
            }
            _ => Vec::new(),
        };
        let Some(text) = text.filter(|text| !text.is_empty()) else {
            return events;
        };
        let (item_id, is_new) = self.item_id_for_partial(&parent, index);
        if is_new {
            let blocks = self.blocks.entry(parent.clone()).or_default();
            match channel {
                TurnStreamChannel::Assistant => blocks.pending_text.push_back(item_id.clone()),
                TurnStreamChannel::Reasoning => blocks.pending_reasoning.push_back(item_id.clone()),
                _ => {}
            }
        }
        events.push(stream_event(
            TurnStreamEventKind::ContentDelta,
            self.session_id.as_deref(),
            raw_kind,
            |stream_event| {
                stream_event.channel = Some(channel);
                stream_event.content_delta = Some(text.to_string());
                stream_event.message = Some(text.to_string());
                stream_event.source.item_id = Some(item_id);
                stream_event.source.parent_call_id = parent;
                stream_event.phase = Some("commentary".to_string());
            },
        ));
        events
    }

    fn item_id_for_partial(&mut self, parent: &Option<String>, index: usize) -> (String, bool) {
        let blocks = self.blocks.entry(parent.clone()).or_default();
        if let Some(item_id) = blocks.partial.get(&index) {
            return (item_id.clone(), false);
        }
        self.block_counter += 1;
        let item_id = format!("block-{}", self.block_counter);
        blocks.partial.insert(index, item_id.clone());
        (item_id, true)
    }

    fn completed_item_id(&mut self, parent: &Option<String>, channel: TurnStreamChannel) -> String {
        let blocks = self.blocks.entry(parent.clone()).or_default();
        let pending = match channel {
            TurnStreamChannel::Assistant => blocks.pending_text.pop_front(),
            TurnStreamChannel::Reasoning => blocks.pending_reasoning.pop_front(),
            _ => None,
        };
        pending.unwrap_or_else(|| {
            self.block_counter += 1;
            format!("block-{}", self.block_counter)
        })
    }

    fn ingest_user(&mut self, message: &Value) -> Vec<TurnStreamEvent> {
        let mut events = Vec::new();
        let blocks = message
            .pointer("/message/content")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let is_result =
            |block: &Value| block.get("type").and_then(Value::as_str) == Some("tool_result");
        // The message's structured result is attributable only to its sole tool result.
        let structured = message
            .get("tool_use_result")
            .filter(|_| blocks.iter().filter(|block| is_result(block)).count() == 1);
        for block in blocks {
            if !is_result(&block) {
                continue;
            }
            let is_error = block
                .get("is_error")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let id = block.get("tool_use_id").cloned().unwrap_or(Value::Null);
            let mut tool_call = block
                .get("tool_use_id")
                .and_then(Value::as_str)
                .and_then(|id| self.tool_calls.get(id).cloned())
                .unwrap_or_else(|| json!({"id": id}));
            let changes = (!is_error)
                .then(|| file_changes::payload(edit_file_changes(&tool_call, structured)))
                .flatten();
            let is_subagent = tool_call["kind"] == "subagent";
            let output = tool_result_output(&block, !is_subagent);
            // A background agent's launch result is internal metadata: the
            // agent runs on until its task_notification ends it.
            let launched = is_subagent
                && !is_error
                && (structured.is_some_and(|result| {
                    result["isAsync"] == true || result["status"] == "async_launched"
                }) || output
                    .as_str()
                    .is_some_and(|text| text.starts_with("Async agent launched successfully.")));
            if let Some(payload) = tool_call.as_object_mut() {
                if !launched {
                    let output = match output.as_str() {
                        Some(text) if is_subagent && !is_error => {
                            json!(unwrap_subagent_report(text))
                        }
                        _ => output,
                    };
                    payload.insert("output".to_string(), output);
                }
                payload.insert("is_error".to_string(), Value::Bool(is_error));
                // A subagent's run totals, as its structured result reports them.
                for (key, field) in [
                    ("duration_ms", "totalDurationMs"),
                    ("total_tokens", "totalTokens"),
                    ("tool_uses", "totalToolUseCount"),
                ] {
                    if let Some(value) = structured
                        .filter(|_| is_subagent)
                        .and_then(|result| result.get(field))
                        .filter(|value| value.is_u64())
                    {
                        payload.insert(key.to_string(), value.clone());
                    }
                }
                if let Some(changes) = changes {
                    payload.insert("file_changes".to_string(), changes);
                }
                if let Some(parent_call_id) = parent_tool_use_id(message) {
                    payload.insert("parent_call_id".to_string(), json!(parent_call_id));
                }
            }
            if let Some(id) = id.as_str() {
                self.tool_calls.insert(id.to_string(), tool_call.clone());
                if launched {
                    self.background_agents.insert(id.to_string());
                }
            }
            let (kind, status) = if is_error {
                (TurnStreamEventKind::ToolCallFailed, "failed")
            } else if launched {
                (TurnStreamEventKind::ToolCallUpdated, "running")
            } else {
                (TurnStreamEventKind::ToolCallCompleted, "completed")
            };
            events.push(stream_event(
                kind,
                self.session_id.as_deref(),
                "tool_result",
                |event| {
                    event.tool_call = Some(tool_call);
                    event.status = Some(status.to_string());
                },
            ));
        }
        events
    }

    fn ingest_result(&mut self, message: &Value, last: bool) -> Vec<TurnStreamEvent> {
        let mut events = self.end_thinking();
        events.extend(self.result_events(message, last));
        events
    }

    fn result_events(&mut self, message: &Value, last: bool) -> Vec<TurnStreamEvent> {
        // Each result claims the latest assistant text once; a later result
        // with no new text gets its own item, while promoting the same result
        // on a stop reuses its item.
        let item_id = self.last_text_item_id.take().or_else(|| {
            self.result_item_id
                .clone()
                .filter(|_| self.result_payload.as_ref() == Some(message))
        });
        self.completed = last;
        self.result_payload = Some(message.clone());
        self.is_error = message
            .get("is_error")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        // A failing result may still say "success", such as on a failing
        // terminal_reason or the CLI's 429 and 529 results.
        self.result_subtype = message
            .get("subtype")
            .and_then(Value::as_str)
            .filter(|subtype| !(self.is_error && *subtype == "success"))
            .map(str::to_string)
            .or_else(|| self.is_error.then(|| "error".to_string()));
        self.result_text = message
            .get("result")
            .and_then(Value::as_str)
            .map(str::to_string);
        let mut events = Vec::new();
        if let Some(text) = self.result_text.as_deref().and_then(non_empty) {
            let item_id = item_id.unwrap_or_else(|| {
                self.block_counter += 1;
                format!("block-{}", self.block_counter)
            });
            self.result_item_id = Some(item_id.clone());
            events.push(stream_event(
                TurnStreamEventKind::ContentCompleted,
                self.session_id.as_deref(),
                "result_text",
                |event| {
                    event.channel = Some(TurnStreamChannel::Assistant);
                    event.content_delta = Some(text.to_string());
                    event.message = Some(text.to_string());
                    event.source.item_id = Some(item_id);
                    event.phase =
                        Some(if last { "final_answer" } else { "commentary" }.to_string());
                },
            ));
        }
        if let Some(model_usage) = message.get("modelUsage").filter(|value| value.is_object()) {
            let usage_payload =
                usage_payload_from_model_usage(model_usage, &self.start_model_usage);
            self.usage_payload = Some(usage_payload.clone());
            events.push(stream_event(
                TurnStreamEventKind::TokenUsageUpdated,
                self.session_id.as_deref(),
                "result_usage",
                |event| {
                    event.token_usage = Some(usage_payload.clone());
                },
            ));
        }
        if !last {
            return events;
        }
        events.push(stream_event(
            TurnStreamEventKind::TurnCompleted,
            self.session_id.as_deref(),
            "result",
            |event| {
                event.status = self.result_subtype.clone();
                if self.is_error {
                    event.error = Some(self.error_text());
                    event.error_code = self.result_subtype.clone();
                }
            },
        ));
        events
    }
}

fn canonical_tool_call(block: &Value) -> Value {
    let name = block.get("name").and_then(Value::as_str).unwrap_or("");
    let input = block.get("input").cloned().unwrap_or(Value::Null);
    let mut payload = serde_json::Map::from_iter([
        (
            "id".to_string(),
            block.get("id").cloned().unwrap_or(Value::Null),
        ),
        ("name".to_string(), Value::String(name.to_string())),
        ("input".to_string(), input.clone()),
    ]);
    let input_string = |key| input.get(key).and_then(Value::as_str).and_then(non_empty);

    match name {
        "Bash" => {
            let command = input_string("command");
            payload.insert("kind".to_string(), json!("command_execution"));
            if let Some(command) = command {
                payload.insert("command".to_string(), json!(command));
            }
            let title = input_string("description")
                .or_else(|| {
                    command
                        .and_then(|command| command.lines().next())
                        .and_then(non_empty)
                })
                .unwrap_or(name);
            payload.insert("title".to_string(), json!(title));
        }
        "Read" | "Write" | "Edit" | "NotebookEdit" => {
            let path = input_string("file_path").or_else(|| input_string("notebook_path"));
            if let Some(path) = path {
                payload.insert("file_paths".to_string(), json!([path]));
            }
            if matches!(name, "Write" | "Edit") {
                payload.insert("kind".to_string(), json!("file_change"));
            }
            payload.insert("title".to_string(), json!(name));
        }
        // Its path is reported only through its diff entries.
        "MultiEdit" => {
            payload.insert("kind".to_string(), json!("file_change"));
            payload.insert("title".to_string(), json!(name));
        }
        "Glob" | "Grep" => {
            if let Some(path) = input_string("path") {
                payload.insert("file_paths".to_string(), json!([path]));
            }
            payload.insert("title".to_string(), json!(name));
        }
        "Agent" | "Task" => {
            payload.insert("kind".to_string(), json!("subagent"));
            payload.insert(
                "title".to_string(),
                json!(input_string("description").unwrap_or(name)),
            );
            for key in ["subagent_type", "prompt", "model"] {
                if let Some(value) = input_string(key) {
                    payload.insert(key.to_string(), json!(value));
                }
            }
            if let Some(background) = input.get("run_in_background").filter(|v| v.is_boolean()) {
                payload.insert("run_in_background".to_string(), background.clone());
            }
        }
        _ => {
            payload.insert("kind".to_string(), json!("dynamic_tool"));
            payload.insert("title".to_string(), json!(name));
        }
    }
    Value::Object(payload)
}

/// What an Edit, Write or MultiEdit call changed: the hunks of the CLI's
/// structured result when it has any, else the call's own input.
fn edit_file_changes(call: &Value, result: Option<&Value>) -> Vec<FileChange> {
    let name = call["name"].as_str().unwrap_or("");
    if !matches!(name, "Edit" | "Write" | "MultiEdit") {
        return Vec::new();
    }
    let text = |value: &Value, key: &str| value[key].as_str().unwrap_or("").to_string();
    let input = &call["input"];
    let input_path = text(input, "file_path");
    let Some(path) = non_empty(&input_path) else {
        return Vec::new();
    };
    let result = result.unwrap_or(&Value::Null);
    // An edit with old text replaced existing text; one without may have
    // created the file, so its operation stays unknown.
    let replaces = |edit: &Value| {
        edit["old_string"]
            .as_str()
            .is_some_and(|old| !old.is_empty())
    };
    let edits = input["edits"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let kind = match name {
        "Write" => match result["type"].as_str() {
            Some("create") => Some("add"),
            Some("update") => Some("update"),
            _ => None,
        },
        "Edit" => replaces(input).then_some("update"),
        _ => (!edits.is_empty() && edits.iter().all(replaces)).then_some("update"),
    };
    if let Some(hunks) = result["structuredPatch"]
        .as_array()
        .filter(|hunks| !hunks.is_empty())
    {
        let result_path = text(result, "filePath");
        let diff = hunks
            .iter()
            .flat_map(|hunk| {
                let header = format!(
                    "@@ -{},{} +{},{} @@\n",
                    hunk["oldStart"], hunk["oldLines"], hunk["newStart"], hunk["newLines"]
                );
                let lines = hunk["lines"].as_array().into_iter().flatten();
                std::iter::once(header).chain(
                    lines
                        .filter_map(Value::as_str)
                        .map(|line| format!("{line}\n")),
                )
            })
            .collect();
        let path = non_empty(&result_path).unwrap_or(path);
        return vec![FileChange::new(path, kind, diff)];
    }
    let compare = |edit: &Value| {
        let mut change =
            FileChange::compare(path, &text(edit, "old_string"), &text(edit, "new_string"));
        change.kind = replaces(edit).then_some("update");
        change
    };
    match name {
        "Write" => vec![FileChange::new(
            path,
            kind,
            prefixed(&text(input, "content"), '+'),
        )],
        "Edit" => vec![compare(input)],
        _ => edits.iter().map(compare).collect(),
    }
}

fn stream_event(
    kind: TurnStreamEventKind,
    session_id: Option<&str>,
    raw_kind: &str,
    fill: impl FnOnce(&mut TurnStreamEvent),
) -> TurnStreamEvent {
    let mut event = TurnStreamEvent {
        kind,
        channel: None,
        source: TurnStreamSource {
            backend: Some(CLAUDE_CODE_BACKEND.to_string()),
            app_thread_id: session_id.map(str::to_string),
            raw_kind: Some(raw_kind.to_string()),
            ..TurnStreamSource::default()
        },
        content_delta: None,
        message: None,
        tool_call: None,
        request_user_input: None,
        token_usage: None,
        error: None,
        error_code: None,
        details: None,
        phase: None,
        status: None,
    };
    fill(&mut event);
    event
}

/// A tool result's text, cut to a preview unless `bounded` is false: a
/// subagent's reply is kept whole, and storage keeps its full text beside
/// the transcript's preview.
/// The subagent call a frame belongs to, if any; a blank id is the turn's own.
fn parent_tool_use_id(message: &Value) -> Option<&str> {
    message["parent_tool_use_id"]
        .as_str()
        .filter(|id| !id.trim().is_empty())
}

fn tool_result_output(block: &Value, bounded: bool) -> Value {
    let text = match block.get("content") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| item.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    };
    if bounded && text.chars().count() > TOOL_RESULT_PREVIEW_LIMIT {
        let truncated: String = text.chars().take(TOOL_RESULT_PREVIEW_LIMIT).collect();
        json!(format!("{truncated}\n… [truncated]"))
    } else {
        json!(text)
    }
}

/// A foreground subagent's report as the subagent wrote it, without what
/// Claude Code wraps it in for the parent model: the tools note, the
/// hand-back frame and its indent, and the agentId line and `<usage>` block
/// that end the result. Notes before the frame and worktree details stay.
fn unwrap_subagent_report(text: &str) -> String {
    let mut lines = text.trim_end().lines().collect::<Vec<_>>();
    // The CLI's trailer: its agentId line, any worktree lines, then usage.
    let mut details = Vec::new();
    let usage = lines
        .iter()
        .rposition(|line| line.starts_with("<usage>subagent_tokens: "))
        .filter(|_| lines.last().is_some_and(|line| line.ends_with("</usage>")));
    if let Some(usage) = usage {
        let worktree = |line: &&&str| {
            line.starts_with("worktreePath: ") || line.starts_with("worktreeBranch: ")
        };
        let after_agent = usage - lines[..usage].iter().rev().take_while(worktree).count();
        if after_agent > 0 && lines[after_agent - 1].starts_with("agentId: ") {
            details = lines[after_agent..usage].to_vec();
            lines.truncate(after_agent - 1);
        }
    }
    fn tools_note(line: &&str) -> bool {
        let line = line.trim();
        line.starts_with("<tools-used-before-summary>")
            && line.ends_with("</tools-used-before-summary>")
    }
    fn unindent<'a>(line: &&'a str) -> &'a str {
        line.strip_prefix("  ").unwrap_or(line)
    }
    let frame = lines.iter().position(|line| {
        line.starts_with(SUBAGENT_HAND_BACK) && line.ends_with(SUBAGENT_REPORT_FOLLOWS)
    });
    let report = match frame {
        Some(frame) => lines[..frame]
            .iter()
            .filter(|line| !line.trim().is_empty() && !tools_note(line))
            .map(unindent)
            .chain(lines[frame + 1..].iter().map(unindent))
            .collect(),
        // Unframed, only a leading note is the CLI's.
        None => lines[usize::from(lines.first().is_some_and(tools_note))..].to_vec(),
    };
    report
        .into_iter()
        .chain(details)
        .collect::<Vec<_>>()
        .join("\n")
        .trim_end()
        .to_string()
}

/// A result's `errors`, less Claude Code's own diagnostics.
fn result_errors(message: &Value) -> Vec<&str> {
    message["errors"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|error| !error.starts_with(DIAGNOSTIC_ERROR_PREFIX) && !error.trim().is_empty())
        .collect()
}

/// `modelUsage` is cumulative per Claude session, so a turn's usage is the
/// per-model delta against the session's snapshot at turn start. Input
/// includes cache reads and creation; cached input is the cache reads. The
/// cumulative snapshot rides along as `model_usage` for the next resumed turn.
fn usage_payload_from_model_usage(model_usage: &Value, start: &Value) -> Value {
    let read = |entry: &Value, key: &str| entry.get(key).and_then(Value::as_f64).unwrap_or(0.0);
    let mut by_model = serde_json::Map::new();
    let (mut input, mut cached, mut creation, mut output, mut cost) = (0, 0, 0, 0, 0.0);
    for (model, current) in model_usage.as_object().into_iter().flatten() {
        let delta = |key| (read(current, key) - read(&start[model.as_str()], key)).max(0.0);
        let model_cached = delta("cacheReadInputTokens") as u64;
        let model_creation = delta("cacheCreationInputTokens") as u64;
        let model_input = delta("inputTokens") as u64 + model_cached + model_creation;
        let model_output = delta("outputTokens") as u64;
        let model_cost = delta("costUSD");
        if model_input + model_output == 0 && model_cost == 0.0 {
            continue;
        }
        input += model_input;
        cached += model_cached;
        creation += model_creation;
        output += model_output;
        cost += model_cost;
        by_model.insert(
            model.clone(),
            json!({
                "input_tokens": model_input,
                "cached_input_tokens": model_cached,
                "cache_creation_input_tokens": model_creation,
                "output_tokens": model_output,
                "total_tokens": model_input + model_output,
                "cost_usd": model_cost,
            }),
        );
    }
    let mut payload = json!({
        "input_tokens": input,
        "cached_input_tokens": cached,
        "cache_creation_input_tokens": creation,
        "output_tokens": output,
        "total_tokens": input + output,
        "cost_usd": cost,
        "by_model": by_model,
        "model_usage": model_usage,
    });
    // Without a live context usage answer only the window is known.
    // ponytail: the largest window stands in for the session's main model.
    if let Some(window) = model_usage
        .as_object()
        .into_iter()
        .flat_map(|models| models.values())
        .filter_map(|entry| entry["contextWindow"].as_u64())
        .max()
    {
        payload["context"] = json!({"window_tokens": window});
    }
    payload
}

/// `21559` as `21.6k`.
fn short_tokens(tokens: u64) -> String {
    match tokens {
        0..=999 => tokens.to_string(),
        1_000..=999_999 => format!("{:.1}k", tokens as f64 / 1e3),
        _ => format!("{:.1}M", tokens as f64 / 1e6),
    }
}

/// `api_retry`: "API error 529 (overloaded); retrying in 4s (attempt 2 of 10)".
fn retry_message(message: &Value) -> String {
    let mut text = "API error".to_string();
    if let Some(status) = message["error_status"].as_u64() {
        text.push_str(&format!(" {status}"));
    }
    if let Some(error) = message["error"].as_str().and_then(non_empty) {
        text.push_str(&format!(" ({error})"));
    }
    text.push_str("; retrying");
    if let Some(delay) = message["retry_delay_ms"].as_u64() {
        text.push_str(&format!(" in {}s", delay.div_ceil(1000)));
    }
    if let (Some(attempt), Some(max)) =
        (message["attempt"].as_u64(), message["max_retries"].as_u64())
    {
        text.push_str(&format!(" (attempt {attempt} of {max})"));
    }
    text
}

/// A `rate_limit_event` worth showing; `allowed` is not.
fn rate_limit_message(info: &Value) -> Option<String> {
    let status = info["status"].as_str()?;
    if status == "allowed" {
        return None;
    }
    let resets = info["resetsAt"]
        .as_i64()
        .and_then(|at| time::OffsetDateTime::from_unix_timestamp(at).ok())
        .map(|at| format!("{:02}:{:02} UTC", at.hour(), at.minute()));
    if status == "rejected" {
        return Some(match resets {
            Some(at) => format!("Rate limited until {at}"),
            None => "Rate limited".to_string(),
        });
    }
    let kind = info["rateLimitType"].as_str();
    let mut text = "Rate limit warning".to_string();
    if let Some(kind) = kind {
        let window = kind
            .replace("five", "5")
            .replace("seven", "7")
            .replace('_', "-");
        text.push_str(&format!(": {window} window"));
        if let Some(used) = info["unifiedWindows"][kind]["utilization"].as_f64() {
            text.push_str(&format!(" at {:.0}%", used * 100.0));
        }
    }
    if let Some(at) = resets {
        text.push_str(&format!(", resets {at}"));
    }
    Some(text)
}

pub fn usage_from_claude_code_usage_payload(payload: &Value) -> Option<Usage> {
    let object = payload.as_object()?;
    let read = |key: &str| object.get(key).and_then(Value::as_u64);
    let usage = Usage {
        input_tokens: read("input_tokens").unwrap_or(0),
        output_tokens: read("output_tokens").unwrap_or(0),
        total_tokens: 0,
        reasoning_tokens: None,
        cache_read_tokens: read("cached_input_tokens"),
        cache_write_tokens: read("cache_creation_input_tokens"),
        raw: Some(payload.clone()),
    };
    Some(usage.normalized())
}

pub(crate) fn claude_code_executable() -> PathBuf {
    env::var(CLAUDE_CODE_BIN_ENV)
        .ok()
        .and_then(|value| non_empty(&value).map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("claude"))
}

/// The Claude Code program every launch runs: the configured one, else
/// [`claude_code_executable`], named as discovery finds it, so a Windows
/// `claude.cmd` shim runs.
pub(crate) fn claude_program(native: Option<&NativeAgentSettings>) -> PathBuf {
    crate::process_env::launch_program(
        native
            .and_then(|config| config.claude_binary.as_ref())
            .map(PathBuf::from)
            .unwrap_or_else(claude_code_executable),
    )
}

/// The CLI as every Spark launch sees it: the configured binary and config
/// dir, which is where Claude Code keeps its sign-in.
pub(crate) fn claude_command(native: Option<&NativeAgentSettings>) -> (PathBuf, Command) {
    let executable = claude_program(native);
    let mut command = spark_common::background_command(&executable);
    // Its own process group, so a forced stop also ends the agent's tools.
    crate::process_env::configure_process_group(&mut command);
    // The agent's shell runs the spark CLI against this Spark, as Codex sessions do.
    command.envs(crate::process_env::spark_agent_environment(
        env::var("PATH").ok().as_deref(),
    ));
    command.env("CLAUDE_CONFIG_DIR", claude_config_dir(native));
    // Spark's agents don't use Claude Code's auto-memory.
    command.env("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1");
    (executable, command)
}

/// The configured config dir, else Spark's own `<SPARK_HOME>/runtime/claude`,
/// so the user's personal ~/.claude never reaches Spark's agents.
pub(crate) fn claude_config_dir(native: Option<&NativeAgentSettings>) -> PathBuf {
    let configured = match native {
        Some(config) => config.claude_config_dir.clone(),
        None => env::var(CLAUDE_CODE_CONFIG_DIR_ENV)
            .ok()
            .and_then(|value| non_empty(&value).map(str::to_string)),
    };
    configured.map(PathBuf::from).unwrap_or_else(|| {
        let mut env_map = crate::process_env::process_environment();
        env_map.extend(crate::process_env::spark_agent_environment(None));
        let dir = crate::process_env::spark_runtime_dir(&env_map, "claude");
        let _ = std::fs::create_dir_all(&dir);
        // Seed settings once: no AI attribution trailers on commits or PRs.
        // create_new leaves an existing file, and the user's edits, alone.
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dir.join("settings.json"))
        {
            let _ = file.write_all(br#"{"attribution":{"commit":"","pr":""}}"#);
        }
        dir
    })
}

fn launch_error(executable: &Path, error: std::io::Error) -> ClaudeCodeError {
    if error.kind() == std::io::ErrorKind::NotFound {
        ClaudeCodeError::configuration(format!(
            "claude code executable not found: {} (install Claude Code, or set its program \
             in Settings > Models & accounts > Agent harnesses or {CLAUDE_CODE_BIN_ENV})",
            executable.display()
        ))
    } else {
        ClaudeCodeError::runtime(format!(
            "claude code launch failed for {}: {error}",
            executable.display()
        ))
    }
}

fn permission_mode() -> String {
    env::var(CLAUDE_CODE_PERMISSION_MODE_ENV)
        .ok()
        .and_then(|value| non_empty(&value).map(str::to_string))
        .unwrap_or_else(|| DEFAULT_PERMISSION_MODE.to_string())
}

fn plan_mode(request: &AgentTurnRequest) -> bool {
    request
        .chat_mode
        .as_deref()
        .is_some_and(|mode| mode.trim().eq_ignore_ascii_case("plan"))
}

fn metadata_string(metadata: &BTreeMap<String, Value>, key: &str) -> Option<String> {
    metadata
        .get(key)
        .and_then(Value::as_str)
        .and_then(non_empty)
        .map(str::to_string)
}

fn non_empty(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}
