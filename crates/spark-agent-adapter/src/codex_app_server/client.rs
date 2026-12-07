use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use spark_common::events::TurnStreamEvent;
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};

use super::auth;
use super::controls::TurnStop;
use super::environment::build_codex_runtime_environment_with_settings;
use super::error::{connection_lost, overloaded, rpc_error, CodexAppServerError};
use super::events::CodexAppServerTurnState;
use super::executable::codex_program;
use super::json::{json_len, non_empty};
use super::models::model_id_from_model_list_entry;
use super::trace::Trace;
use super::worker::{Command, Ended, TurnMessage, Worker, REQUEST_EXITED, TURN_EXITED};
use crate::agent::{AgentRawLogLine, AgentTurnEventSink};
use crate::stdio_transport::{self, Blocking, Budget, Connection, Held, LIMITS};

const COLLABORATION_MODE_DEFAULT: &str = "default";
const COLLABORATION_MODE_PLAN: &str = "plan";
/// Reasoning summary level sent when a turn does not choose one.
const DEFAULT_REASONING_SUMMARY: &str = "detailed";
/// How long an exited app-server's stderr is waited on to close.
const EXIT_STDERR_WAIT: Duration = Duration::from_millis(500);
/// The most stderr an exit's message quotes.
const STDERR_EXCERPT_BYTES: usize = 500;
const STDERR_EXCERPT_LINES: usize = 3;

#[derive(Debug, Clone, PartialEq)]
pub struct CodexAppServerTurnResult {
    pub thread_id: String,
    pub turn_id: String,
    pub state: CodexAppServerTurnState,
    pub events: Vec<TurnStreamEvent>,
    pub raw_log_lines: Vec<AgentRawLogLine>,
}

/// How a Codex app-server turn handles `item/tool/requestUserInput`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CodexQuestions {
    /// Non-interactive turn: refuse `requestUserInput`.
    Deny,
    /// Chat turn: accept `requestUserInput` without enabling default-mode questions.
    Chat,
    /// Interactive agent node: enable default-mode questions and accept `requestUserInput`.
    DefaultMode,
}

/// A synchronous handle on one app-server. Its connection's worker owns the
/// JSON-RPC state and keeps servicing the app-server between calls.
pub struct CodexAppServerClient {
    /// Declared before `connection`: the worker runs until this closes, and
    /// dropping the connection waits for the worker.
    commands: UnboundedSender<(Command, Held)>,
    command_budget: Budget,
    controls: Arc<TurnStop>,
    /// Enable `features.default_mode_request_user_input` on started/resumed threads.
    default_mode_questions: bool,
    /// Pinned system instructions sent as `developerInstructions` on
    /// `thread/start` and `thread/resume`.
    pub(super) developer_instructions: Option<String>,
    /// Sent as `serviceTier` on `thread/start`, `thread/resume` and
    /// `turn/start`, as Codex names it. Standard (`default`) is sent explicitly:
    /// a resumed thread otherwise keeps its earlier tier over config.toml's.
    pub(super) service_tier: String,
    executable: PathBuf,
    connection: Connection,
}

impl CodexAppServerClient {
    pub fn connect(working_dir: PathBuf) -> Result<Self, CodexAppServerError> {
        Self::connect_with_trace_path(working_dir, None)
    }

    pub fn connect_with_trace_path(
        working_dir: PathBuf,
        trace_path: Option<PathBuf>,
    ) -> Result<Self, CodexAppServerError> {
        Self::connect_with_settings(
            working_dir,
            trace_path,
            None,
            BTreeMap::new(),
            None,
            CodexQuestions::Chat,
            None,
        )
    }

    /// `controls` are a registered turn's; a standalone client gets its own.
    /// `turn_env` adds to the runtime environment the turn's own bindings.
    pub(super) fn connect_with_settings(
        working_dir: PathBuf,
        trace_path: Option<PathBuf>,
        native: Option<&spark_common::agent_settings::NativeAgentSettings>,
        turn_env: BTreeMap<String, OsString>,
        controls: Option<Arc<TurnStop>>,
        questions: CodexQuestions,
        turn_scope: Option<(String, String)>,
    ) -> Result<Self, CodexAppServerError> {
        let controls = controls.unwrap_or_else(TurnStop::new);
        if !working_dir.exists() {
            return Err(CodexAppServerError::configuration(format!(
                "codex app-server working directory is unavailable in the runtime: {}",
                working_dir.display()
            )));
        }
        let executable = codex_program(native);
        let mut command = std::process::Command::new(&executable);
        command
            // Models that return raw reasoning stream it as item/reasoning/textDelta.
            .arg("-c")
            .arg("show_raw_agent_reasoning=true")
            .arg("app-server")
            .current_dir(&working_dir)
            .envs(build_codex_runtime_environment_with_settings(native)?)
            .envs(turn_env);
        let launch_failed = |error: std::io::Error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                CodexAppServerError::configuration(format!(
                    "codex app-server executable not found: {} (install Codex, or set its program \
                     in Settings > Models & accounts > Agent harnesses)",
                    executable.display()
                ))
            } else {
                CodexAppServerError::runtime(format!(
                    "codex app-server launch failed for {}: {error}",
                    executable.display()
                ))
            }
        };
        let (completions, completed) = unbounded_channel();
        let allow_questions = questions != CodexQuestions::Deny;
        let default_mode_questions = questions == CodexQuestions::DefaultMode;
        let trace = match trace_path {
            Some(path) => Some(Trace::new(
                path,
                Blocking::spawn(&LIMITS).map_err(launch_failed)?,
                completions.clone(),
            )),
            None => None,
        };
        let (commands, received) = unbounded_channel();
        let worker = Worker::new(
            Arc::clone(&controls),
            allow_questions,
            turn_scope,
            trace,
            completions,
        );
        // Its own process group, so a forced stop also ends the agent's tools.
        let connection = stdio_transport::launch(command, LIMITS, move |endpoints| {
            worker.run(endpoints, received, completed)
        })
        .map_err(launch_failed)?;
        controls.attach(connection.stop_handle());
        let mut client = Self {
            commands,
            command_budget: Budget::new(&LIMITS),
            controls,
            default_mode_questions,
            developer_instructions: None,
            service_tier: super::codex_service_tier(None).to_string(),
            executable,
            connection,
        };
        let response = client
            .send_request(
                "initialize",
                Some(json!({
                    "clientInfo": {"name": "spark", "version": "0.1"},
                    "capabilities": {"experimentalApi": true},
                })),
            )
            .map_err(|error| client.with_diagnostics(error))?;
        if response.get("error").is_some() {
            return Err(
                client.with_diagnostics(rpc_error("codex app-server initialize failed", &response))
            );
        }
        client
            .notify("initialized")
            .map_err(|error| client.with_diagnostics(error))?;
        Ok(client)
    }

    pub fn start_thread(
        &mut self,
        model: Option<&str>,
        cwd: Option<&str>,
        ephemeral: bool,
    ) -> Result<String, CodexAppServerError> {
        let mut params = json!({
            "cwd": cwd,
            "sandbox": "danger-full-access",
            "approvalPolicy": "never",
            "ephemeral": ephemeral,
        });
        if let Some(model) = model.and_then(non_empty) {
            params["model"] = json!(model);
        }
        params["config"] = self.thread_config();
        if let Some(instructions) = &self.developer_instructions {
            params["developerInstructions"] = json!(instructions);
        }
        params["serviceTier"] = json!(self.service_tier);
        let response = self
            .send_request("thread/start", Some(params))
            .map_err(|error| self.with_diagnostics(error))?;
        if response.get("error").is_some() {
            return Err(
                self.with_diagnostics(rpc_error("codex app-server thread/start failed", &response))
            );
        }
        response
            .pointer("/result/thread/id")
            .and_then(Value::as_str)
            .and_then(non_empty)
            .map(str::to_string)
            .ok_or_else(|| {
                self.with_diagnostics(CodexAppServerError::runtime(
                    "codex app-server did not return a thread id",
                ))
            })
    }

    pub fn resume_thread(
        &mut self,
        thread_id: &str,
        model: Option<&str>,
        cwd: Option<&str>,
    ) -> Result<String, CodexAppServerError> {
        let mut params = json!({
            "threadId": thread_id,
            "cwd": cwd,
            "sandbox": "danger-full-access",
            "approvalPolicy": "never",
            // The turn needs no replay of the thread's history.
            "excludeTurns": true,
        });
        if let Some(model) = model.and_then(non_empty) {
            params["model"] = json!(model);
        }
        params["config"] = self.thread_config();
        if let Some(instructions) = &self.developer_instructions {
            params["developerInstructions"] = json!(instructions);
        }
        params["serviceTier"] = json!(self.service_tier);
        let response = self
            .send_request("thread/resume", Some(params))
            .map_err(|error| self.with_diagnostics(error))?;
        if response.get("error").is_some() {
            return Err(self.with_diagnostics(rpc_error(
                "codex app-server thread/resume failed",
                &response,
            )));
        }
        response
            .pointer("/result/thread/id")
            .and_then(Value::as_str)
            .and_then(non_empty)
            .map(str::to_string)
            .ok_or_else(|| {
                self.with_diagnostics(CodexAppServerError::runtime(
                    "codex app-server did not return a thread id for thread/resume",
                ))
            })
    }

    pub fn list_models(&mut self) -> Result<Value, CodexAppServerError> {
        let response = self
            .send_request("model/list", Some(json!({ "limit": 100 })))
            .map_err(|error| self.with_diagnostics(error))?;
        if response.get("error").is_some() {
            return Err(
                self.with_diagnostics(rpc_error("codex app-server model/list failed", &response))
            );
        }
        Ok(response.get("result").cloned().unwrap_or_else(|| json!({})))
    }

    /// Config overrides for a started or resumed thread: tool calls never
    /// wait on detailed reasoning summaries, and a clarifying turn may ask
    /// questions in default mode.
    fn thread_config(&self) -> Value {
        let mut config = json!({"features.concurrent_reasoning_summaries": true});
        if self.default_mode_questions {
            config["features.default_mode_request_user_input"] = json!(true);
        }
        config
    }

    /// Adds the app-server's stderr to `error`; an exit's message also names
    /// what it last said.
    fn with_diagnostics(&self, mut error: CodexAppServerError) -> CodexAppServerError {
        if matches!(error.message.as_str(), REQUEST_EXITED | TURN_EXITED) {
            // Its last words may still be in flight once stdout has closed.
            let _ = self.connection.exit_code_within(EXIT_STDERR_WAIT);
            if let Some(excerpt) = stderr_excerpt(&self.connection.stderr()) {
                error.message = auth::normalize_auth_error(format!("{}: {excerpt}", error.message));
            }
        }
        let stderr = Some(self.connection.stderr()).filter(|value| !value.trim().is_empty());
        let cause = error.details.take();
        error.details = Some(json!({
            "cause": cause,
            "executable": self.executable,
            "stderr": stderr,
        }));
        error
    }

    fn default_model(&mut self) -> Result<Option<String>, CodexAppServerError> {
        let models = self.list_models()?;
        let Some(entries) = models.get("data").and_then(Value::as_array) else {
            return Ok(None);
        };
        let fallback = entries
            .iter()
            .find_map(|entry| model_id_from_model_list_entry(entry));
        let default = entries
            .iter()
            .find(|entry| {
                entry
                    .get("isDefault")
                    .or_else(|| entry.get("is_default"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
            })
            .and_then(model_id_from_model_list_entry);
        Ok(default.or(fallback))
    }

    pub fn run_turn(
        &mut self,
        thread_id: &str,
        prompt: &str,
        model: Option<&str>,
        reasoning_effort: Option<&str>,
        chat_mode: Option<&str>,
        cwd: Option<&str>,
        event_sink: Option<AgentTurnEventSink>,
    ) -> Result<CodexAppServerTurnResult, CodexAppServerError> {
        self.run_turn_with_capture(
            thread_id,
            prompt,
            &[],
            model,
            reasoning_effort,
            None,
            chat_mode,
            cwd,
            event_sink,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn run_turn_with_capture(
        &mut self,
        thread_id: &str,
        prompt: &str,
        local_images: &[String],
        model: Option<&str>,
        reasoning_effort: Option<&str>,
        reasoning_summary: Option<&str>,
        chat_mode: Option<&str>,
        cwd: Option<&str>,
        event_sink: Option<AgentTurnEventSink>,
        capture_path: Option<&Path>,
    ) -> Result<CodexAppServerTurnResult, CodexAppServerError> {
        // An image-only turn sends no empty text item.
        let mut input = Vec::new();
        if !prompt.is_empty() || local_images.is_empty() {
            input.push(json!({"type": "text", "text": prompt}));
        }
        input.extend(
            local_images
                .iter()
                .map(|path| json!({"type": "localImage", "path": path})),
        );
        let mut params = json!({
            "threadId": thread_id,
            "input": input,
            "approvalPolicy": "never",
            "sandboxPolicy": {"type": "dangerFullAccess"},
            "cwd": cwd,
        });
        let effort = normalize_reasoning_effort(reasoning_effort)?;
        let effective_model = model.and_then(non_empty).map(str::to_string);
        if chat_mode.is_some() {
            let effective_model = match effective_model {
                Some(model) => model,
                None => self.default_model()?.ok_or_else(|| {
                    CodexAppServerError::runtime(
                        "codex app-server turn/start requires a resolved model",
                    )
                })?,
            };
            params["model"] = json!(&effective_model);
            params["collaborationMode"] =
                collaboration_mode_for_chat_mode(chat_mode, &effective_model, effort.as_deref());
        } else {
            if let Some(model) = effective_model {
                params["model"] = json!(model);
            }
            if let Some(effort) = effort {
                params["effort"] = json!(effort);
            }
        }
        // Without an explicit level Codex falls back to its own default (auto),
        // bypassing model_reasoning_summary in config.toml, so Spark's default
        // stays detailed summaries; an explicitly chosen level wins.
        params["summary"] = json!(reasoning_summary.unwrap_or(DEFAULT_REASONING_SUMMARY));
        params["serviceTier"] = json!(self.service_tier);
        if let Some(path) = capture_path {
            crate::initial_context::write_capture_if_absent(path, prompt, "codex_turn_input")
                .map_err(|error| {
                    CodexAppServerError::artifact(format!(
                        "persist initial LLM context at {}: {error}",
                        path.display()
                    ))
                })?;
        }
        let (messages, received) = mpsc::channel();
        let bytes = json_len(&params);
        self.submit(
            Command::Turn {
                thread_id: thread_id.to_string(),
                params,
                sink: event_sink.is_some(),
                messages,
            },
            bytes,
        )
        .map_err(|error| self.with_diagnostics(error))?;
        // This thread is the sink's, so the sink has seen every event before
        // the turn returns, and the worker never waits on a callback.
        for message in received {
            match message {
                TurnMessage::Event(event) => {
                    if let Some(sink) = event_sink.as_ref() {
                        sink(event);
                    }
                }
                TurnMessage::Done(result) => {
                    return result.map_err(|error| self.with_diagnostics(error))
                }
            }
        }
        Err(self.with_diagnostics(connection_lost()))
    }

    pub fn steer_turn(
        &mut self,
        thread_id: &str,
        turn_id: &str,
        message: &str,
    ) -> Result<(), CodexAppServerError> {
        let response = self.send_request(
            "turn/steer",
            Some(json!({
                "threadId": thread_id,
                "expectedTurnId": turn_id,
                "input": [{"type": "text", "text": message}],
            })),
        )?;
        if response.get("error").is_some() {
            return Err(rpc_error("codex app-server turn/steer failed", &response));
        }
        Ok(())
    }

    pub fn send_request(
        &mut self,
        method: &str,
        params: Option<Value>,
    ) -> Result<Value, CodexAppServerError> {
        let (reply, response) = mpsc::channel();
        let bytes = params.as_ref().map_or(0, json_len);
        self.submit(
            Command::Request {
                method: method.to_string(),
                params,
                reply,
            },
            bytes,
        )?;
        response.recv().map_err(|_| connection_lost())?
    }

    fn notify(&mut self, method: &str) -> Result<(), CodexAppServerError> {
        let (reply, written) = mpsc::channel();
        self.submit(
            Command::Notify {
                method: method.to_string(),
                reply,
            },
            0,
        )?;
        written.recv().map_err(|_| connection_lost())?
    }

    /// The next notification, or a server request as one, if one arrives
    /// within `wait`; why not once the connection has ended and none is left.
    pub(super) fn next_message(&mut self, wait: Duration) -> Result<Option<Value>, Ended> {
        let (reply, next) = mpsc::channel();
        self.submit(Command::Next { wait, reply }, 0)
            .map_err(Ended::Failed)?;
        next.recv().map_err(|_| Ended::Failed(connection_lost()))?
    }

    /// Hands the worker a command, unless its queue is full.
    fn submit(&self, command: Command, bytes: usize) -> Result<(), CodexAppServerError> {
        let held = self
            .command_budget
            .try_admit(bytes)
            .ok_or_else(|| overloaded("its command queue"))?;
        self.commands
            .send((command, held))
            .map_err(|_| connection_lost())
    }
}

impl Drop for CodexAppServerClient {
    fn drop(&mut self) {
        // Takes no more messages. The connection, dropped after the command
        // sender, kills a still-live app-server at once.
        self.controls.close();
    }
}

// Codex runs a collaboration-mode turn at the mode's settings, ignoring a
// top-level `effort`, so a mode-bearing turn carries its effort here.
fn collaboration_mode_for_chat_mode(
    chat_mode: Option<&str>,
    model: &str,
    effort: Option<&str>,
) -> Value {
    let mode = match chat_mode.map(str::trim).map(str::to_ascii_lowercase) {
        Some(mode) if mode == COLLABORATION_MODE_PLAN => COLLABORATION_MODE_PLAN,
        _ => COLLABORATION_MODE_DEFAULT,
    };
    let mut settings = json!({"model": model});
    if let Some(effort) = effort {
        settings["reasoning_effort"] = json!(effort);
    }
    json!({"mode": mode, "settings": settings})
}

fn normalize_reasoning_effort(value: Option<&str>) -> Result<Option<String>, CodexAppServerError> {
    let Some(value) = value.and_then(non_empty) else {
        return Ok(None);
    };
    Ok(Some(
        crate::config::validate_reasoning_effort(value, None)
            .map_err(CodexAppServerError::configuration)?,
    ))
}

/// The last lines stderr held before its trailing `note:` lines (such as
/// Rust's `RUST_BACKTRACE` hint), without terminal escapes, clipped to its
/// last `STDERR_EXCERPT_BYTES`: where a crash says what went wrong.
fn stderr_excerpt(stderr: &str) -> Option<String> {
    static ANSI: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)?|[@-_])")
            .expect("ANSI escape pattern")
    });
    let plain = ANSI.replace_all(stderr, "");
    let mut lines = plain
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>();
    while lines.last().is_some_and(|line| line.starts_with("note:")) {
        lines.pop();
    }
    let excerpt = lines[lines.len().saturating_sub(STDERR_EXCERPT_LINES)..].join("\n");
    if excerpt.len() <= STDERR_EXCERPT_BYTES {
        return non_empty(&excerpt).map(str::to_string);
    }
    let start = excerpt.ceil_char_boundary(excerpt.len() - STDERR_EXCERPT_BYTES);
    Some(format!("…{}", &excerpt[start..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stderr_excerpt_keeps_the_crash_line_without_escapes_or_notes() {
        let stderr = "INFO starting\n\x1b[31mthread 'main' panicked at src/main.rs:3:5:\x1b[0m\nboom\nnote: run with `RUST_BACKTRACE=1` environment variable to display a backtrace\n";
        assert_eq!(
            stderr_excerpt(stderr).as_deref(),
            Some("INFO starting\nthread 'main' panicked at src/main.rs:3:5:\nboom")
        );
        assert_eq!(stderr_excerpt("note: only a note\n\n"), None);
        // Clipped to its tail on a character boundary.
        let long = format!("{}é!", "é".repeat(400));
        let excerpt = stderr_excerpt(&long).expect("excerpt");
        assert!(excerpt.starts_with('…') && excerpt.ends_with("é!"));
        assert!(excerpt.len() <= STDERR_EXCERPT_BYTES + '…'.len_utf8());
    }
}
