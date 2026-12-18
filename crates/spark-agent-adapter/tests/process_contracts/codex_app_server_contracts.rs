use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::Duration;

use serde_json::{json, Value};
use spark_agent_adapter::{
    build_codex_runtime_environment, parse_jsonrpc_line, process_codex_app_server_message,
    AgentAttachment, AgentRequestUserInputAnswerRequest, AgentTurnBackend, AgentTurnOutput,
    AgentTurnRequest, CodergenBackend, CodergenBackendRequest, CodexAppServerBackend,
    CodexAppServerClient, CodexAppServerError, CodexAppServerTurnState, HistoryTurn,
    RustLlmAgentTurnBackend, RustLlmCodergenBackend, UserTurn, AGENT_ATTACHMENTS_METADATA_KEY,
    AGENT_INSTRUCTIONS_METADATA_KEY,
};
use spark_common::debug::{CODEX_JSONRPC_TRACE_PATH_METADATA_KEY, ENV_SPARK_DEBUG_CODEX_JSONRPC};
use spark_common::events::{TurnStreamChannel, TurnStreamEventKind};

use super::test_support::ENV_LOCK;

const TURN_START_PARAMS_SCHEMA: &str = r#"{
  "$schema": "http://json-schema.org/draft-07/schema#",
  "title": "TurnStartParams",
  "type": "object",
  "required": ["input", "threadId"],
  "properties": {
    "threadId": {"type": "string"},
    "input": {"type": "array", "items": {"type": "object"}},
    "approvalPolicy": {"type": ["string", "object", "null"]},
    "sandboxPolicy": true,
    "cwd": {"type": ["string", "null"]},
    "model": {"type": ["string", "null"]},
    "effort": {"type": ["string", "null"]},
    "collaborationMode": true,
    "summary": true,
    "serviceTier": {"type": ["string", "null"]},
    "clientUserMessageId": {"type": ["string", "null"]},
    "personality": true,
    "approvalsReviewer": {"type": ["string", "null"]},
    "outputSchema": true
  }
}"#;

const MODEL_LIST_PARAMS_SCHEMA: &str = r#"{
  "$schema": "http://json-schema.org/draft-07/schema#",
  "title": "ModelListParams",
  "type": "object",
  "properties": {
    "cursor": {"type": ["string", "null"]},
    "includeHidden": {"type": ["boolean", "null"]},
    "limit": {"type": ["integer", "null"], "minimum": 0}
  }
}"#;

const MODEL_LIST_RESPONSE_SCHEMA: &str = r#"{
  "$schema": "http://json-schema.org/draft-07/schema#",
  "title": "ModelListResponse",
  "type": "object",
  "required": ["data"],
  "properties": {
    "data": {
      "type": "array",
      "items": {
        "type": "object",
        "required": [
          "defaultReasoningEffort",
          "description",
          "displayName",
          "hidden",
          "id",
          "isDefault",
          "model",
          "supportedReasoningEfforts"
        ],
        "properties": {
          "defaultReasoningEffort": {"type": "string", "minLength": 1},
          "description": {"type": "string"},
          "displayName": {"type": "string"},
          "hidden": {"type": "boolean"},
          "id": {"type": "string"},
          "isDefault": {"type": "boolean"},
          "model": {"type": "string"},
          "supportedReasoningEfforts": {"type": "array"}
        }
      }
    },
    "nextCursor": {"type": ["string", "null"]}
  }
}"#;

const TOOL_REQUEST_USER_INPUT_RESPONSE_SCHEMA: &str = r#"{
  "$schema": "http://json-schema.org/draft-07/schema#",
  "title": "ToolRequestUserInputResponse",
  "type": "object",
  "required": ["answers"],
  "properties": {
    "answers": {
      "type": "object",
      "additionalProperties": {
        "type": "object",
        "required": ["answers"],
        "properties": {
          "answers": {"type": "array", "items": {"type": "string"}}
        }
      }
    }
  }
}"#;

struct EnvVarGuard {
    key: &'static str,
    previous: Option<String>,
}

impl EnvVarGuard {
    fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
        let previous = std::env::var(key).ok();
        std::env::set_var(key, value);
        Self { key, previous }
    }

    fn remove(key: &'static str) -> Self {
        let previous = std::env::var(key).ok();
        std::env::remove_var(key);
        Self { key, previous }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        if let Some(previous) = self.previous.as_ref() {
            std::env::set_var(self.key, previous);
        } else {
            std::env::remove_var(self.key);
        }
    }
}

#[test]
fn jsonrpc_line_parser_accepts_objects_and_ignores_malformed_lines() {
    assert_eq!(
        parse_jsonrpc_line(r#"{"id":1,"result":{}}"#),
        Some(json!({"id": 1, "result": {}}))
    );
    assert_eq!(parse_jsonrpc_line("not json"), None);
    assert_eq!(parse_jsonrpc_line("[1,2,3]"), None);
}

#[test]
fn initialize_and_turn_payload_contracts_match_codex_app_server_schema() {
    let initialize = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "clientInfo": {"name": "spark", "version": "0.1"},
            "capabilities": {"experimentalApi": true}
        }
    });
    assert_eq!(initialize["params"]["clientInfo"]["name"], json!("spark"));
    assert_eq!(
        initialize["params"]["capabilities"]["experimentalApi"],
        json!(true)
    );

    let turn_start = json!({
        "method": "turn/start",
        "params": {
            "threadId": "thread-1",
            "input": [{"type": "text", "text": "hello"}],
            "approvalPolicy": "never",
            "sandboxPolicy": {"type": "dangerFullAccess"},
            "cwd": "/repo",
            "model": "gpt-test",
            "collaborationMode": {
                "mode": "plan",
                "settings": {"model": "gpt-test"}
            },
            "effort": "high"
        }
    });
    assert_schema_valid(TURN_START_PARAMS_SCHEMA, &turn_start["params"]);
    assert_only_schema_declared_keys(TURN_START_PARAMS_SCHEMA, &turn_start["params"]);
    assert_eq!(turn_start["params"]["input"][0]["type"], json!("text"));
    assert_eq!(
        turn_start["params"]["sandboxPolicy"]["type"],
        json!("dangerFullAccess")
    );
    assert!(turn_start["params"].get("reasoningEffort").is_none());
    assert_eq!(
        turn_start["params"]["collaborationMode"]["mode"],
        json!("plan")
    );

    let turn_steer = json!({
        "method": "turn/steer",
        "params": {
            "threadId": "thread-1",
            "expectedTurnId": "turn-1",
            "input": [{"type": "text", "text": "adjust"}]
        }
    });
    assert_eq!(turn_steer["params"]["expectedTurnId"], json!("turn-1"));
}

#[test]
fn interrupt_stops_the_running_turn_as_a_normal_completion() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let log_path = temp.path().join("codex-rpc.jsonl");
    let _bin_guard = EnvVarGuard::set("SPARK_CODEX_APP_SERVER_BIN", fake_codex_app_server_bin());
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_MODE", "interruptible");
    let _log_guard = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_LOG", log_path.as_os_str());
    let _runtime_guard = EnvVarGuard::set(
        "ATTRACTOR_CODEX_RUNTIME_ROOT",
        temp.path().join("codex-runtime"),
    );
    let request = AgentTurnRequest {
        conversation_id: "codex-stop".to_string(),
        project_path: temp.path().to_string_lossy().to_string(),
        prompt: "Work".to_string(),
        history: Vec::new(),
        provider: Some("codex".to_string()),
        model: None,
        reasoning_effort: None,
        chat_mode: None,
        metadata: BTreeMap::new(),
    };
    assert!(!CodexAppServerBackend::new().interrupt(&request.project_path, "codex-stop"));
    let path = request.project_path.clone();

    let output = CodexAppServerBackend::new()
        .run_agent_turn_with_event_sink(
            request,
            Some(Arc::new(move |event| {
                if event.kind == TurnStreamEventKind::ContentDelta {
                    assert!(CodexAppServerBackend::new().interrupt(&path, "codex-stop"));
                }
            })),
        )
        .expect("stopped turn completes");

    assert_eq!(output.final_assistant_text.as_deref(), Some("Half done."));
    let answer = output
        .events
        .iter()
        .find(|event| event.phase.as_deref() == Some("final_answer"))
        .expect("final answer");
    assert_eq!(answer.source.item_id.as_deref(), Some("msg-answer"));
    let completed = output.events.last().expect("turn completed");
    assert_eq!(completed.kind, TurnStreamEventKind::TurnCompleted);
    assert!(completed.error.is_none());
    assert!(read_jsonrpc_log(&log_path)
        .iter()
        .any(|message| message["method"] == "turn/interrupt"));
}

#[test]
fn send_message_reaches_turn_steer_on_the_running_turn() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let log_path = temp.path().join("codex-rpc.jsonl");
    let _bin_guard = EnvVarGuard::set("SPARK_CODEX_APP_SERVER_BIN", fake_codex_app_server_bin());
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_MODE", "steerable");
    let _log_guard = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_LOG", log_path.as_os_str());
    let _runtime_guard = EnvVarGuard::set(
        "ATTRACTOR_CODEX_RUNTIME_ROOT",
        temp.path().join("codex-runtime"),
    );
    let request = AgentTurnRequest {
        conversation_id: "codex-steer".to_string(),
        project_path: temp.path().to_string_lossy().to_string(),
        prompt: "Work".to_string(),
        history: Vec::new(),
        provider: Some("codex".to_string()),
        model: None,
        reasoning_effort: None,
        chat_mode: None,
        metadata: BTreeMap::new(),
    };
    let path = request.project_path.clone();
    let backend = RustLlmAgentTurnBackend::new();
    assert!(!backend.send_message(&path, "codex-steer", "note-1", "Use the docs."));

    let turn = thread::spawn(move || RustLlmAgentTurnBackend::new().run_turn(request));
    let started = std::time::Instant::now();
    while !fs::read_to_string(&log_path)
        .unwrap_or_default()
        .contains("turn/start")
    {
        assert!(started.elapsed() < Duration::from_secs(5), "turn/start");
        thread::sleep(Duration::from_millis(10));
    }
    assert!(backend.send_message(&path, "codex-steer", "note-1", "Use the docs."));
    let output = turn.join().expect("turn thread").expect("turn");

    assert_eq!(output.final_assistant_text.as_deref(), Some("Steered"));
    let delivered = output
        .events
        .iter()
        .position(|event| {
            event.kind == TurnStreamEventKind::Other("user_message_delivered".into())
                && event.source.item_id.as_deref() == Some("note-1")
                && event.message.as_deref() == Some("Use the docs.")
        })
        .expect("delivered event");
    // Reported before the output that follows the steer.
    assert!(output.events[delivered..]
        .iter()
        .any(|event| event.kind == TurnStreamEventKind::ContentCompleted));
    let steer = read_jsonrpc_log(&log_path)
        .into_iter()
        .find(|message| message["method"] == "turn/steer")
        .expect("turn/steer");
    assert_eq!(steer["params"]["expectedTurnId"], json!("turn-steer"));
    assert_eq!(steer["params"]["input"][0]["text"], json!("Use the docs."));
}

/// Points Codex turns at the fake app-server in `mode`, logging its requests
/// to `dir/codex-rpc.jsonl` and gated by files in `dir`.
fn fake_codex(dir: &Path, mode: &str) -> [EnvVarGuard; 5] {
    [
        EnvVarGuard::set("SPARK_CODEX_APP_SERVER_BIN", fake_codex_app_server_bin()),
        EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_MODE", mode),
        EnvVarGuard::set(
            "SPARK_FAKE_CODEX_APP_SERVER_LOG",
            dir.join("codex-rpc.jsonl"),
        ),
        EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_GATE_DIR", dir),
        EnvVarGuard::set("ATTRACTOR_CODEX_RUNTIME_ROOT", dir.join("codex-runtime")),
    ]
}

fn turn_request(dir: &Path, conversation_id: &str) -> AgentTurnRequest {
    AgentTurnRequest {
        conversation_id: conversation_id.to_string(),
        project_path: dir.to_string_lossy().into_owned(),
        prompt: "Work".to_string(),
        history: Vec::new(),
        provider: Some("codex".to_string()),
        model: None,
        reasoning_effort: None,
        chat_mode: None,
        metadata: BTreeMap::new(),
    }
}

/// Runs the turn on its own thread. Every wait on the result below is far
/// shorter than the idle (300 s) and acceptance (61 s) bounds, so a turn or
/// caller that only those bounds would release fails the test.
fn spawn_turn(
    request: AgentTurnRequest,
) -> mpsc::Receiver<Result<AgentTurnOutput, CodexAppServerError>> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || sender.send(CodexAppServerBackend::new().run_agent_turn(request)));
    receiver
}

fn spawn_send_message(dir: &Path, conversation_id: &str, id: &str) -> mpsc::Receiver<bool> {
    let (sender, receiver) = mpsc::channel();
    let (path, conversation_id, id) = (
        dir.to_string_lossy().into_owned(),
        conversation_id.to_string(),
        id.to_string(),
    );
    thread::spawn(move || {
        sender.send(CodexAppServerBackend::new().send_message(
            &path,
            &conversation_id,
            &id,
            "Use the docs.",
        ))
    });
    receiver
}

fn wait_for_logged(dir: &Path, method: &str) {
    let started = std::time::Instant::now();
    while !fs::read_to_string(dir.join("codex-rpc.jsonl"))
        .unwrap_or_default()
        .contains(&format!("\"method\":\"{method}\""))
    {
        assert!(started.elapsed() < Duration::from_secs(10), "{method}");
        thread::sleep(Duration::from_millis(10));
    }
}

const PROMPTLY: Duration = Duration::from_secs(10);

fn delivered_ids(output: &AgentTurnOutput) -> Vec<&str> {
    output
        .events
        .iter()
        .filter(|event| event.kind == TurnStreamEventKind::Other("user_message_delivered".into()))
        .filter_map(|event| event.source.item_id.as_deref())
        .collect()
}

#[test]
fn send_message_is_accepted_only_once_turn_steer_succeeds() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let _env = fake_codex(temp.path(), "steer-gated");
    let turn = spawn_turn(turn_request(temp.path(), "codex-steer-gated"));
    wait_for_logged(temp.path(), "turn/start");

    let accepted = spawn_send_message(temp.path(), "codex-steer-gated", "note-1");
    wait_for_logged(temp.path(), "turn/steer");
    assert_eq!(
        accepted.recv_timeout(Duration::from_millis(300)),
        Err(mpsc::RecvTimeoutError::Timeout),
        "accepted before turn/steer replied"
    );
    fs::write(temp.path().join("steer-reply"), "").expect("open steer gate");
    assert_eq!(accepted.recv_timeout(PROMPTLY), Ok(true));

    let output = turn
        .recv_timeout(PROMPTLY)
        .expect("turn ended")
        .expect("turn");
    assert_eq!(output.final_assistant_text.as_deref(), Some("Steered"));
    assert_eq!(delivered_ids(&output), ["note-1"]);
    let delivered = output
        .events
        .iter()
        .position(|event| event.kind == TurnStreamEventKind::Other("user_message_delivered".into()))
        .expect("delivered");
    let read_during_steer = output
        .events
        .iter()
        .position(|event| event.content_delta.as_deref() == Some("Reading."))
        .expect("output read while turn/steer was outstanding");
    assert!(delivered < read_during_steer);
}

#[test]
fn rejected_steer_is_not_delivered_and_the_turn_takes_the_next_message() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let _env = fake_codex(temp.path(), "steer-rejected");
    let turn = spawn_turn(turn_request(temp.path(), "codex-steer-rejected"));
    wait_for_logged(temp.path(), "turn/start");

    let rejected = spawn_send_message(temp.path(), "codex-steer-rejected", "note-1");
    assert_eq!(rejected.recv_timeout(PROMPTLY), Ok(false));
    let accepted = spawn_send_message(temp.path(), "codex-steer-rejected", "note-2");
    assert_eq!(accepted.recv_timeout(PROMPTLY), Ok(true));

    let output = turn
        .recv_timeout(PROMPTLY)
        .expect("turn ended")
        .expect("turn");
    assert_eq!(delivered_ids(&output), ["note-2"]);
}

#[test]
fn terminate_ends_a_silent_turn_and_withheld_replies_at_once() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let terminated = |result: Result<AgentTurnOutput, CodexAppServerError>| {
        assert_eq!(
            result.expect_err("terminated turn").message,
            "codex app-server was terminated after its turn did not stop"
        );
    };
    let backend = CodexAppServerBackend::new();

    // Stdout silent mid turn.
    let temp = tempfile::tempdir().expect("tempdir");
    let _env = fake_codex(temp.path(), "steerable");
    let path = temp.path().to_string_lossy().into_owned();
    let turn = spawn_turn(turn_request(temp.path(), "codex-silent"));
    wait_for_logged(temp.path(), "turn/start");
    assert!(backend.terminate(&path, "codex-silent"));
    terminated(turn.recv_timeout(PROMPTLY).expect("turn ended"));

    // No initialize reply; a message queued meanwhile is released as not delivered.
    let temp = tempfile::tempdir().expect("tempdir");
    let _env = fake_codex(temp.path(), "initialize-silent");
    let path = temp.path().to_string_lossy().into_owned();
    let turn = spawn_turn(turn_request(temp.path(), "codex-initialize"));
    wait_for_logged(temp.path(), "initialize");
    let queued = spawn_send_message(temp.path(), "codex-initialize", "note-1");
    thread::sleep(Duration::from_millis(200));
    assert!(backend.terminate(&path, "codex-initialize"));
    terminated(turn.recv_timeout(PROMPTLY).expect("turn ended"));
    assert_eq!(queued.recv_timeout(PROMPTLY), Ok(false));

    // No turn/steer reply, with a second message queued behind it.
    let temp = tempfile::tempdir().expect("tempdir");
    let _env = fake_codex(temp.path(), "steer-gated");
    let path = temp.path().to_string_lossy().into_owned();
    let turn = spawn_turn(turn_request(temp.path(), "codex-steer-withheld"));
    wait_for_logged(temp.path(), "turn/start");
    let taken = spawn_send_message(temp.path(), "codex-steer-withheld", "note-1");
    wait_for_logged(temp.path(), "turn/steer");
    let queued = spawn_send_message(temp.path(), "codex-steer-withheld", "note-2");
    thread::sleep(Duration::from_millis(200));
    assert!(backend.terminate(&path, "codex-steer-withheld"));
    terminated(turn.recv_timeout(PROMPTLY).expect("turn ended"));
    assert_eq!(taken.recv_timeout(PROMPTLY), Ok(false));
    assert_eq!(queued.recv_timeout(PROMPTLY), Ok(false));
    assert!(!backend.send_message(&path, "codex-steer-withheld", "note-3", "Late."));

    // No turn/interrupt reply.
    let temp = tempfile::tempdir().expect("tempdir");
    let _env = fake_codex(temp.path(), "steer-gated");
    let path = temp.path().to_string_lossy().into_owned();
    let turn = spawn_turn(turn_request(temp.path(), "codex-interrupt-withheld"));
    wait_for_logged(temp.path(), "turn/start");
    assert!(backend.interrupt(&path, "codex-interrupt-withheld"));
    wait_for_logged(temp.path(), "turn/interrupt");
    assert!(backend.terminate(&path, "codex-interrupt-withheld"));
    terminated(turn.recv_timeout(PROMPTLY).expect("turn ended"));
}

#[cfg(unix)]
#[test]
fn startup_failure_releases_a_message_admitted_during_startup() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    for (stage, error) in [
        ("launch", "codex app-server executable not found"),
        (
            "runtime setup",
            "could not default to the standard service tier",
        ),
    ] {
        let temp = tempfile::tempdir().expect("tempdir");
        let _env = fake_codex(temp.path(), "default");
        let _bin = (stage == "launch")
            .then(|| EnvVarGuard::set("SPARK_CODEX_APP_SERVER_BIN", temp.path().join("missing")));
        if stage == "runtime setup" {
            fs::create_dir_all(temp.path().join("codex-runtime/.codex/config.toml"))
                .expect("unwritable runtime config");
        }
        // Runtime setup opens the seed config after the turn registers, and
        // opening a FIFO holds it there until the test opens the other end.
        let seed = temp.path().join("seed");
        fs::create_dir(&seed).expect("seed dir");
        let fifo = seed.join("config.toml");
        assert!(std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("mkfifo")
            .success());
        let _seed = EnvVarGuard::set("ATTRACTOR_CODEX_SEED_DIR", &seed);

        let turn = spawn_turn(turn_request(temp.path(), "codex-startup-fails"));
        let started = std::time::Instant::now();
        let queued = loop {
            let queued = spawn_send_message(temp.path(), "codex-startup-fails", "note-1");
            // Refused at once until the turn registers; held once it has.
            match queued.recv_timeout(Duration::from_millis(200)) {
                Err(mpsc::RecvTimeoutError::Timeout) => break queued,
                answer => assert_eq!(answer, Ok(false), "{stage}"),
            }
            assert!(
                started.elapsed() < PROMPTLY,
                "{stage}: turn never registered"
            );
        };
        thread::spawn(move || fs::OpenOptions::new().write(true).open(fifo));

        let failure = turn.recv_timeout(PROMPTLY).expect("turn ended");
        let message = failure.expect_err("startup failed").message;
        assert!(message.contains(error), "{stage}: {message}");
        assert_eq!(queued.recv_timeout(PROMPTLY), Ok(false), "{stage}");
    }
}

#[test]
fn app_server_exit_ends_the_turn_even_while_a_question_waits() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // question-then-orphan leaves a descendant holding stdout open for 30 s.
    for mode in [
        "exit-mid-turn",
        "question-then-exit",
        "question-then-orphan",
    ] {
        let temp = tempfile::tempdir().expect("tempdir");
        let _env = fake_codex(temp.path(), mode);
        let descendant = temp.path().join("descendant.pid");
        let _descendant = EnvVarGuard::set(
            "SPARK_FAKE_CODEX_APP_SERVER_DESCENDANT_PID_FILE",
            &descendant,
        );
        let turn = spawn_turn(turn_request(temp.path(), "codex-exit"));
        let error = turn
            .recv_timeout(PROMPTLY)
            .expect("turn ended")
            .expect_err("exited turn");
        assert_eq!(
            error.message, "codex app-server exited before turn completion",
            "{mode}"
        );
        // Ended with the client, while this process lives on.
        #[cfg(unix)]
        if mode == "question-then-orphan" {
            assert_ends(&descendant);
        }
    }
    let late_answer = CodexAppServerBackend::new()
        .answer_request_user_input(AgentRequestUserInputAnswerRequest {
            form: None,
            conversation_id: "codex-exit".to_string(),
            project_path: String::new(),
            request_id: "choice".to_string(),
            assistant_turn_id: "assistant-turn-1".to_string(),
            answers: BTreeMap::from([("choice".to_string(), "A".to_string())]),
            request_user_input: None,
            history: Vec::new(),
            provider: Some("codex".to_string()),
            model: None,
            reasoning_effort: None,
            chat_mode: None,
            metadata: BTreeMap::from([
                (
                    "spark.runtime.codex_app_server.thread_id".to_string(),
                    json!("thread-test"),
                ),
                (
                    "spark.runtime.codex_app_server.turn_id".to_string(),
                    json!("turn-test"),
                ),
            ]),
        })
        .expect("late answer");
    assert_eq!(
        late_answer
            .thread_resume_failure
            .and_then(|failure| failure.error_code)
            .as_deref(),
        Some("request_user_input_not_pending")
    );
}

#[test]
fn server_requests_between_calls_are_answered_while_a_call_waits() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let _env = fake_codex(temp.path(), "server-requests");
    // The fake withholds thread/start's reply until both requests are answered.
    let output = spawn_turn(turn_request(temp.path(), "codex-server-requests"))
        .recv_timeout(PROMPTLY)
        .expect("turn ended")
        .expect("turn");
    assert_eq!(output.final_assistant_text.as_deref(), Some("Ack"));
    let messages = read_jsonrpc_log(&temp.path().join("codex-rpc.jsonl"));
    let reply = |id: &str| {
        messages
            .iter()
            .find(|message| message["id"] == json!(id) && message.get("method").is_none())
            .unwrap_or_else(|| panic!("reply to {id}"))
            .clone()
    };
    assert_eq!(
        reply("approval-1")["result"],
        json!({"decision": "acceptForSession"})
    );
    assert_eq!(
        reply("unsupported-1")["error"]["message"],
        json!("Unsupported request: item/unknown/request")
    );
}

#[test]
fn invalid_utf8_on_stdout_fails_the_turn_explicitly() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let _env = fake_codex(temp.path(), "invalid-utf8");
    let error = spawn_turn(turn_request(temp.path(), "codex-invalid-utf8"))
        .recv_timeout(PROMPTLY)
        .expect("turn ended")
        .expect_err("unreadable stdout");
    assert!(
        error
            .message
            .starts_with("codex app-server stdout read failed: "),
        "{}",
        error.message
    );
}

#[test]
fn oversized_message_is_refused_at_once_and_never_sent() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let _env = fake_codex(temp.path(), "steerable");
    let path = temp.path().to_string_lossy().into_owned();
    let turn = spawn_turn(turn_request(temp.path(), "codex-oversized"));
    wait_for_logged(temp.path(), "turn/start");

    let oversized = "x".repeat(16 * 1024 * 1024 + 1);
    assert!(!CodexAppServerBackend::new().send_message(
        &path,
        "codex-oversized",
        "note-1",
        &oversized
    ));
    let accepted = spawn_send_message(temp.path(), "codex-oversized", "note-2");
    assert_eq!(accepted.recv_timeout(PROMPTLY), Ok(true));
    let output = turn
        .recv_timeout(PROMPTLY)
        .expect("turn ended")
        .expect("turn");
    assert_eq!(delivered_ids(&output), ["note-2"]);
    let steers = read_jsonrpc_log(&temp.path().join("codex-rpc.jsonl"))
        .into_iter()
        .filter(|message| message["method"] == "turn/steer")
        .count();
    assert_eq!(steers, 1);
}

#[test]
fn a_message_sent_once_the_turn_has_completed_is_refused_at_once() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let _env = fake_codex(temp.path(), "default");
    let path = temp.path().to_string_lossy().into_owned();
    let (accepted, accepted_receiver) = mpsc::channel();
    let request = turn_request(temp.path(), "codex-sink-after-completion");
    let (turn_sender, turn) = mpsc::channel();
    thread::spawn(move || {
        let _ = turn_sender.send(CodexAppServerBackend::new().run_agent_turn_with_event_sink(
            request,
            Some(Arc::new(move |event| {
                if event.kind == TurnStreamEventKind::TurnCompleted {
                    let _ = accepted.send(CodexAppServerBackend::new().send_message(
                        &path,
                        "codex-sink-after-completion",
                        "note-1",
                        "Too late.",
                    ));
                }
            })),
        ));
    });

    // Whether it lands before or after the worker takes the result, the
    // completed turn answers it rather than the 61 s facade wait.
    assert_eq!(accepted_receiver.recv_timeout(PROMPTLY), Ok(false));
    let output = turn
        .recv_timeout(PROMPTLY)
        .expect("turn ended")
        .expect("completed turn");
    assert_eq!(output.final_assistant_text.as_deref(), Some("Ack"));
    assert!(delivered_ids(&output).is_empty());
    assert!(!read_jsonrpc_log(&temp.path().join("codex-rpc.jsonl"))
        .iter()
        .any(|message| message["method"] == "turn/steer"));
}

/// A steer stays unread past its request deadline.
#[cfg(unix)]
#[test]
fn a_steer_left_unread_past_its_deadline_is_refused_only_once_it_cannot_be_read() {
    let lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    // Reads no stdin after turn/start until the `resume` gate opens; a steer
    // read then completes the turn.
    let env = fake_codex(temp.path(), "stall-stdin");
    let pid_file = temp.path().join("app-server.pid");
    let pid = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_PID_FILE", &pid_file);
    let turn = spawn_turn(turn_request(temp.path(), "codex-stalled-steer"));
    wait_for_logged(temp.path(), "turn/start");
    // The app-server has its environment: the wait below holds up no other test.
    drop((env, pid, lock));

    let path = temp.path().to_string_lossy().into_owned();
    let (sender, taken) = mpsc::channel();
    let timeout = Duration::from_secs(2);
    let started = std::time::Instant::now();
    thread::spawn(move || {
        sender.send(CodexAppServerBackend::new().send_message_with_timeout(
            &path,
            "codex-stalled-steer",
            "note-1",
            "Use the docs.",
            timeout,
        ))
    });
    thread::sleep(Duration::from_millis(200));
    let queued = spawn_send_message(temp.path(), "codex-stalled-steer", "note-2");
    assert_eq!(taken.recv_timeout(PROMPTLY), Ok(false));
    assert!(started.elapsed() >= timeout);
    let app_server = fs::read_to_string(&pid_file).expect("pid file");
    let app_server = rustix::process::Pid::from_raw(app_server.parse().expect("pid")).expect("pid");
    assert!(
        rustix::process::test_kill_process(app_server).is_err(),
        "refused while the app-server could still read the steer"
    );
    assert_eq!(queued.recv_timeout(PROMPTLY), Ok(false));

    // Reading resumes, if anything is left to read.
    fs::write(temp.path().join("resume"), "").expect("resume gate");
    thread::sleep(Duration::from_millis(300));
    let error = turn
        .recv_timeout(PROMPTLY)
        .expect("turn ended")
        .expect_err("timed-out turn");
    assert_eq!(
        error.message,
        "codex app-server request timed out waiting for response"
    );
    assert!(!read_jsonrpc_log(&temp.path().join("codex-rpc.jsonl"))
        .iter()
        .any(|message| message["method"] == "turn/steer"));
}

#[test]
fn a_sink_can_get_steering_acknowledgement_before_the_turn_finishes() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let _env = fake_codex(temp.path(), "gated");
    let path = temp.path().to_string_lossy().into_owned();
    let (accepted, accepted_receiver) = mpsc::channel();
    let steered = std::sync::Once::new();
    let request = turn_request(temp.path(), "codex-sink-steers");
    let (turn_sender, turn) = mpsc::channel();
    thread::spawn(move || {
        let _ = turn_sender.send(CodexAppServerBackend::new().run_agent_turn_with_event_sink(
            request,
            Some(Arc::new(move |_event| {
                steered.call_once(|| {
                    let _ = accepted.send(CodexAppServerBackend::new().send_message(
                        &path,
                        "codex-sink-steers",
                        "note-1",
                        "Use the docs.",
                    ));
                });
            })),
        ));
    });

    // Let the fake finish on timeout too so the turn can clean up.
    let acknowledgement = accepted_receiver.recv_timeout(PROMPTLY);
    fs::write(temp.path().join("continue"), "").expect("continue gate");
    fs::write(temp.path().join("finish"), "").expect("finish gate");
    let output = turn
        .recv_timeout(PROMPTLY)
        .expect("turn ended")
        .expect("turn");
    assert_eq!(acknowledgement, Ok(true));
    assert_eq!(delivered_ids(&output), ["note-1"]);
}

#[test]
fn a_sink_that_steers_while_far_behind_still_steers_and_sees_every_event() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    // 300 deltas after turn/start; a steer would complete the turn.
    let _env = fake_codex(temp.path(), "turn-burst");
    let path = temp.path().to_string_lossy().into_owned();
    let (accepted, accepted_receiver) = mpsc::channel();
    let steered = std::sync::Once::new();
    let request = turn_request(temp.path(), "codex-sink-burst");
    let (turn_sender, turn) = mpsc::channel();
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let live_events = Arc::clone(&seen);
    thread::spawn(move || {
        let _ = turn_sender.send(CodexAppServerBackend::new().run_agent_turn_with_event_sink(
            request,
            Some(Arc::new(move |event| {
                live_events.lock().unwrap().push(event);
                steered.call_once(|| {
                    let _ = accepted.send(CodexAppServerBackend::new().send_message(
                        &path,
                        "codex-sink-burst",
                        "note-1",
                        "Use the docs.",
                    ));
                });
            })),
        ));
    });

    // The sink waits on its own message while the output it has not taken
    // piles up behind it; the worker keeps going, so the steer lands.
    assert_eq!(accepted_receiver.recv_timeout(PROMPTLY), Ok(true));
    let output = turn
        .recv_timeout(PROMPTLY)
        .expect("turn ended")
        .expect("a slow sink does not fail the turn");
    assert_eq!(delivered_ids(&output), ["note-1"]);
    let seen = seen.lock().unwrap();
    assert_eq!(
        seen.iter()
            .filter(|event| {
                event.kind == TurnStreamEventKind::ContentDelta
                    && event.source.item_id.as_deref() == Some("msg-burst")
            })
            .count(),
        300
    );
    let delivery_and_reply = seen
        .iter()
        .filter(|event| match &event.kind {
            TurnStreamEventKind::Other(kind) if kind == "user_message_delivered" => true,
            TurnStreamEventKind::ContentDelta | TurnStreamEventKind::ContentCompleted => {
                event.source.item_id.as_deref() == Some("msg-test")
            }
            _ => false,
        })
        .map(|event| (&event.kind, event.source.item_id.as_deref()))
        .collect::<Vec<_>>();
    assert_eq!(
        delivery_and_reply,
        [
            (
                &TurnStreamEventKind::Other("user_message_delivered".into()),
                Some("note-1"),
            ),
            (&TurnStreamEventKind::ContentDelta, Some("msg-test")),
            (&TurnStreamEventKind::ContentCompleted, Some("msg-test")),
        ]
    );
}

#[cfg(unix)]
#[test]
fn blocked_trace_storage_neither_holds_up_the_end_nor_queues_without_bound() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let _debug = EnvVarGuard::set(ENV_SPARK_DEBUG_CODEX_JSONRPC, "1");
    // Trace writes block opening a FIFO nothing reads.
    let traced_request = |dir: &Path, conversation_id: &str| {
        let fifo = dir.join("trace.jsonl");
        assert!(std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("mkfifo")
            .success());
        let mut request = turn_request(dir, conversation_id);
        request.metadata.insert(
            CODEX_JSONRPC_TRACE_PATH_METADATA_KEY.to_string(),
            json!(fifo.to_string_lossy()),
        );
        (request, fifo)
    };

    // 300 lines arrive before initialize's reply: the full trace queue fails
    // the connection rather than waiting on storage.
    let temp = tempfile::tempdir().expect("tempdir");
    let _env = fake_codex(temp.path(), "initialize-burst");
    let (request, fifo) = traced_request(temp.path(), "codex-trace-full");
    let error = spawn_turn(request)
        .recv_timeout(PROMPTLY)
        .expect("turn ended")
        .expect_err("trace overflow");
    assert!(
        error
            .message
            .contains("codex app-server overloaded: its trace queue is full"),
        "{}",
        error.message
    );
    release_fifo(&fifo);

    // initialize's reply waits behind its blocked trace; a forced stop
    // settles it, the turn and a queued message anyway.
    let temp = tempfile::tempdir().expect("tempdir");
    let _env = fake_codex(temp.path(), "default");
    let path = temp.path().to_string_lossy().into_owned();
    let (request, fifo) = traced_request(temp.path(), "codex-trace-blocked");
    let turn = spawn_turn(request);
    wait_for_logged(temp.path(), "initialize");
    let queued = spawn_send_message(temp.path(), "codex-trace-blocked", "note-1");
    thread::sleep(Duration::from_millis(200));
    assert!(CodexAppServerBackend::new().terminate(&path, "codex-trace-blocked"));
    let error = turn
        .recv_timeout(PROMPTLY)
        .expect("turn ended")
        .expect_err("terminated turn");
    assert_eq!(
        error.message,
        "codex app-server was terminated after its turn did not stop"
    );
    assert_eq!(queued.recv_timeout(PROMPTLY), Ok(false));
    release_fifo(&fifo);
}

/// Lets the trace write blocked opening `fifo` finish, and sends any later
/// ones to a plain file.
#[cfg(unix)]
fn release_fifo(fifo: &Path) {
    let (opened, reader) = mpsc::channel();
    let path = fifo.to_path_buf();
    thread::spawn(move || opened.send(fs::File::open(path).expect("open fifo")));
    let mut reader = reader
        .recv_timeout(PROMPTLY)
        .expect("a trace write waits on the fifo");
    fs::remove_file(fifo).expect("remove fifo");
    fs::write(fifo, "").expect("plain trace file");
    std::io::copy(&mut reader, &mut std::io::sink()).expect("drain fifo");
}

/// Waits for the process whose id is in `pid_file` to be gone.
#[cfg(unix)]
fn assert_ends(pid_file: &Path) {
    let pid = fs::read_to_string(pid_file)
        .expect("pid file")
        .parse()
        .expect("pid");
    let pid = rustix::process::Pid::from_raw(pid).expect("pid");
    let started = std::time::Instant::now();
    while rustix::process::test_kill_process(pid).is_ok() {
        assert!(started.elapsed() < PROMPTLY, "{pid:?} still running");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn terminate_settles_controls_and_ends_the_process_while_the_sink_is_blocked() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    // Streams output, then never answers turn/steer.
    let _env = fake_codex(temp.path(), "gated-steer-withheld");
    let pid_file = temp.path().join("app-server.pid");
    let _pid = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_PID_FILE", &pid_file);
    let path = temp.path().to_string_lossy().into_owned();
    let (blocked, blocked_receiver) = mpsc::channel();
    let (release, release_receiver) = mpsc::channel::<()>();
    let release_receiver = std::sync::Mutex::new(release_receiver);
    let request = turn_request(temp.path(), "codex-sink-blocked");
    let (turn_sender, turn) = mpsc::channel();
    thread::spawn(move || {
        let _ = turn_sender.send(CodexAppServerBackend::new().run_agent_turn_with_event_sink(
            request,
            Some(Arc::new(move |_event| {
                let _ = blocked.send(());
                let _ = release_receiver.lock().unwrap().recv();
            })),
        ));
    });
    blocked_receiver
        .recv_timeout(PROMPTLY)
        .expect("sink received an event");

    let taken = spawn_send_message(temp.path(), "codex-sink-blocked", "note-1");
    wait_for_logged(temp.path(), "turn/steer");
    let backend = CodexAppServerBackend::new();
    assert!(backend.terminate(&path, "codex-sink-blocked"));
    assert_eq!(taken.recv_timeout(PROMPTLY), Ok(false));
    #[cfg(unix)]
    assert_ends(&pid_file);
    assert_eq!(
        turn.recv_timeout(Duration::from_millis(200)).err(),
        Some(mpsc::RecvTimeoutError::Timeout),
        "returned before the sink took its events"
    );

    drop(release);
    let error = turn
        .recv_timeout(PROMPTLY)
        .expect("turn ended")
        .expect_err("terminated turn");
    assert_eq!(
        error.message,
        "codex app-server was terminated after its turn did not stop"
    );
}

#[test]
fn codergen_question_uses_in_process_answer_path_and_denies_when_disallowed() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let _env = fake_codex(temp.path(), "request-user-input");
    let request = |timeout_seconds: Option<f64>| CodergenBackendRequest {
        node_id: "task".to_string(),
        prompt: "Ask me".to_string(),
        context: BTreeMap::new(),
        response_contract: String::new(),
        contract_repair_attempts: 0,
        timeout_seconds,
        write_contract: Default::default(),
        provider: "codex".to_string(),
        model: Some("gpt-codex-test".to_string()),
        reasoning_effort: None,
        repair_attempt: None,
        runtime_mode: Default::default(),
        project_path: Some(temp.path().to_path_buf()),
        metadata: BTreeMap::new(),
        ..CodergenBackendRequest::default()
    };

    // Interactive node: enables default-mode questions, emits RequestUserInputRequested,
    // pauses node timeout while HumanWait is held, and wakes immediately via
    // RustLlmAgentTurnBackend::answer_request_user_input.
    let (raised, raised_receiver) = mpsc::channel();
    let clock = spark_agent_adapter::HumanWaitClock::new();
    let project_path = temp.path().to_string_lossy().into_owned();
    let answerer = {
        let project_path = project_path.clone();
        let clock = clock.clone();
        thread::spawn(move || {
            let (request_id, wait_guard) =
                raised_receiver.recv_timeout(PROMPTLY).expect("question");
            // Wait longer than the 0.8s node timeout while HumanWait is held.
            thread::sleep(Duration::from_millis(1100));
            drop(wait_guard);
            let delivery = spark_agent_adapter::RustLlmAgentTurnBackend::new()
                .answer_request_user_input(AgentRequestUserInputAnswerRequest {
                    conversation_id: "codergen:task".to_string(),
                    project_path,
                    request_id,
                    assistant_turn_id: "response".to_string(),
                    answers: BTreeMap::from([("choice".to_string(), "A".to_string())]),
                    form: None,
                    request_user_input: None,
                    history: Vec::new(),
                    provider: Some("codex".to_string()),
                    model: None,
                    reasoning_effort: None,
                    chat_mode: Some("agent".to_string()),
                    metadata: BTreeMap::new(),
                })
                .expect("answer delivery");
            assert!(
                delivery.thread_resume_failure.is_none(),
                "{:?}",
                delivery.thread_resume_failure
            );
            let _ = clock;
        })
    };
    let mut backend = RustLlmCodergenBackend::new();
    backend.set_allow_questions(true);
    backend.set_human_wait_clock(clock.clone());
    let sink: spark_agent_adapter::CodergenEventSink = Arc::new(move |event| {
        if let spark_agent_adapter::CodergenStreamEvent::TurnEvent(turn_event) = event {
            if turn_event.kind == TurnStreamEventKind::RequestUserInputRequested {
                let request_id = turn_event
                    .request_user_input
                    .as_ref()
                    .and_then(|v| v.get("request_id").or_else(|| v.get("itemId")))
                    .and_then(Value::as_str)
                    .or(turn_event.source.item_id.as_deref())
                    .expect("request_id")
                    .to_string();
                let wait = clock.pause();
                let _ = raised.send((request_id, wait));
            }
        }
    });
    let output = backend
        .run_with_event_sink(request(Some(0.8)), Some(sink))
        .expect("answered node");
    answerer.join().expect("answerer");
    assert!(
        matches!(
            output.response,
            spark_agent_adapter::CodergenBackendResponse::Text(ref text) if text == "Ack"
        ),
        "{:?}",
        output.response
    );
    let log = read_jsonrpc_log(&temp.path().join("codex-rpc.jsonl"));
    assert!(log
        .iter()
        .any(|message| message["id"] == json!("server-request-1")
            && message["result"] == json!({"answers": {"choice": {"answers": ["A"]}}})));
    let thread_start = log
        .iter()
        .find(|message| message["method"] == "thread/start")
        .expect("thread/start");
    assert_eq!(
        thread_start["params"]["config"],
        json!({
            "features.concurrent_reasoning_summaries": true,
            "features.default_mode_request_user_input": true,
        })
    );

    // Non-interactive node (`allow_questions == false`): does not enable
    // default-mode questions, refuses `item/tool/requestUserInput` with an
    // RPC error, and emits no `RequestUserInputRequested` event.
    let temp_deny = tempfile::tempdir().expect("tempdir");
    let _env_deny = fake_codex(temp_deny.path(), "request-user-input");
    let seen_question = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let seen_question_sink = Arc::clone(&seen_question);
    let mut deny_backend = RustLlmCodergenBackend::new();
    deny_backend.set_allow_questions(false);
    let mut deny_req = request(None);
    deny_req.project_path = Some(temp_deny.path().to_path_buf());
    let _ = deny_backend.run_with_event_sink(
        deny_req,
        Some(Arc::new(move |event| {
            if let spark_agent_adapter::CodergenStreamEvent::TurnEvent(turn_event) = event {
                if turn_event.kind == TurnStreamEventKind::RequestUserInputRequested {
                    seen_question_sink.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            }
        })),
    );
    assert!(
        !seen_question.load(std::sync::atomic::Ordering::SeqCst),
        "disallowed node must not emit RequestUserInputRequested"
    );
    let deny_log = read_jsonrpc_log(&temp_deny.path().join("codex-rpc.jsonl"));
    assert!(deny_log.iter().any(
        |message| message["id"] == json!("server-request-1") && message.get("error").is_some()
    ));
    let deny_thread_start = deny_log
        .iter()
        .find(|message| message["method"] == "thread/start")
        .expect("thread/start");
    assert_eq!(
        deny_thread_start["params"]["config"],
        json!({
            "features.concurrent_reasoning_summaries": true,
        })
    );
}

#[test]
fn model_list_is_supported_and_matches_generated_schema_shape() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let _bin_guard = EnvVarGuard::set("SPARK_CODEX_APP_SERVER_BIN", fake_codex_app_server_bin());
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_MODE", "model-list");
    let _runtime_guard = EnvVarGuard::set(
        "ATTRACTOR_CODEX_RUNTIME_ROOT",
        temp.path().join("codex-runtime"),
    );

    assert_schema_valid(MODEL_LIST_PARAMS_SCHEMA, &json!({"limit": 100}));
    let mut client = CodexAppServerClient::connect(temp.path().to_path_buf()).expect("connect");
    let models = client.list_models().expect("model/list");

    assert_schema_valid(MODEL_LIST_RESPONSE_SCHEMA, &models);
    assert_eq!(models["data"][0]["id"], json!("gpt-codex-test"));
}

#[cfg(unix)]
#[test]
fn appimage_libraries_stay_out_of_codex_discovery_and_host_helpers() {
    use std::os::unix::fs::PermissionsExt;
    let _lock = ENV_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let wrapper = temp.path().join("codex");
    fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\n[ \"$LD_LIBRARY_PATH\" = /opt/lib:/tmp/.mount_Spark2/lib ] || exit 1\nexec '{}' \"$@\"\n",
            fake_codex_app_server_bin()
        ),
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    let _bin = EnvVarGuard::set("SPARK_CODEX_APP_SERVER_BIN", &wrapper);
    let _mode = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_MODE", "model-list");
    let _runtime = EnvVarGuard::set("ATTRACTOR_CODEX_RUNTIME_ROOT", temp.path());
    let _image = EnvVarGuard::set("APPIMAGE", "/opt/Spark.AppImage");
    let _dir = EnvVarGuard::set("APPDIR", "/tmp/.mount_Spark");
    let paths =
        "/tmp/.mount_Spark/usr/lib/:/tmp/.mount_Spark/lib64/:/opt/lib:/tmp/.mount_Spark2/lib";
    let _libs = EnvVarGuard::set("LD_LIBRARY_PATH", paths);
    let mut client = CodexAppServerClient::connect(temp.path().to_owned()).unwrap();
    assert_eq!(
        client.list_models().unwrap()["data"][0]["id"],
        "gpt-codex-test"
    );
    assert_eq!(std::env::var("LD_LIBRARY_PATH").unwrap(), paths);

    let mut isolated = std::process::Command::new("/bin/sh");
    isolated.env_clear();
    spark_common::configure_background_command(&mut isolated);
    assert!(isolated.get_envs().all(|(key, _)| key != "LD_LIBRARY_PATH"));

    let _only_bundle = EnvVarGuard::set("LD_LIBRARY_PATH", "/tmp/.mount_Spark/usr/lib/:");
    assert!(spark_common::background_command("/bin/sh")
        .args(["-c", "test -z \"${LD_LIBRARY_PATH+x}\""])
        .status()
        .unwrap()
        .success());
}

#[cfg(unix)]
#[test]
fn app_server_launch_requests_raw_reasoning_from_the_harness() {
    use std::os::unix::fs::PermissionsExt;
    let _lock = ENV_LOCK.lock().expect("env lock");
    let temp = tempfile::tempdir().expect("tempdir");
    let args_path = temp.path().join("args.log");
    let wrapper = temp.path().join("codex");
    fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nexec '{}' \"$@\"\n",
            args_path.display(),
            fake_codex_app_server_bin()
        ),
    )
    .expect("wrapper");
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).expect("executable");
    let _bin_guard = EnvVarGuard::set("SPARK_CODEX_APP_SERVER_BIN", wrapper.as_os_str());
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_MODE", "default");
    let _runtime_guard = EnvVarGuard::set(
        "ATTRACTOR_CODEX_RUNTIME_ROOT",
        temp.path().join("codex-runtime"),
    );

    CodexAppServerClient::connect(temp.path().to_path_buf()).expect("connect");

    assert_eq!(
        fs::read_to_string(&args_path)
            .expect("args")
            .lines()
            .collect::<Vec<_>>(),
        ["-c", "show_raw_agent_reasoning=true", "app-server"]
    );
}

/// The app-server, whose shell commands inherit its environment, gets the
/// turn's project work area.
#[cfg(unix)]
#[test]
fn app_server_runs_with_the_turns_project_work_dir() {
    use std::os::unix::fs::PermissionsExt;
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let seen = temp.path().join("work-dir.log");
    let wrapper = temp.path().join("codex");
    fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nprintf '%s|%s|%s|%s|%s' \"$SPARK_PROJECT_PATH\" \"$SPARK_PROJECT_WORK_DIR\" \"$SPARK_CONVERSATION_HANDLE\" \"$SPARK_MISSION_ID\" \"$SPARK_RUN_ID\" > '{}'\nexec '{}' \"$@\"\n",
            seen.display(),
            fake_codex_app_server_bin()
        ),
    )
    .expect("wrapper");
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).expect("executable");
    let _bin_guard = EnvVarGuard::set("SPARK_CODEX_APP_SERVER_BIN", wrapper.as_os_str());
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_MODE", "default");
    let _runtime_guard = EnvVarGuard::set(
        "ATTRACTOR_CODEX_RUNTIME_ROOT",
        temp.path().join("codex-runtime"),
    );
    let mut request = turn_request(temp.path(), "codex-work");
    request.metadata.insert(
        spark_agent_adapter::PROJECT_PATH_METADATA_KEY.to_string(),
        json!("/repo/project"),
    );
    request.metadata.insert(
        spark_agent_adapter::PROJECT_WORK_DIR_METADATA_KEY.to_string(),
        json!("/spark-home/projects/p/work"),
    );
    request.metadata.insert(
        spark_agent_adapter::CONVERSATION_HANDLE_METADATA_KEY.to_string(),
        json!("amber-owl"),
    );
    request.metadata.insert(
        spark_agent_adapter::MISSION_ID_METADATA_KEY.to_string(),
        json!("mission-codex-1"),
    );
    request.metadata.insert(
        spark_agent_adapter::RUN_ID_METADATA_KEY.to_string(),
        json!("run-codex-1"),
    );

    CodexAppServerBackend::new()
        .run_agent_turn(request)
        .expect("turn completes");

    assert_eq!(
        fs::read_to_string(&seen).expect("recorded"),
        "/repo/project|/spark-home/projects/p/work|amber-owl|mission-codex-1|run-codex-1"
    );
}

#[test]
fn agent_turn_preserves_plan_mode_and_resolves_default_model() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let log_path = temp.path().join("codex-rpc.jsonl");
    let _home_guard = EnvVarGuard::set("SPARK_HOME", temp.path().join("spark-home"));
    let _bin_guard = EnvVarGuard::set("SPARK_CODEX_APP_SERVER_BIN", fake_codex_app_server_bin());
    let _mode_guard = EnvVarGuard::remove("SPARK_FAKE_CODEX_APP_SERVER_MODE");
    let _log_guard = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_LOG", log_path.as_os_str());
    let _runtime_guard = EnvVarGuard::set(
        "ATTRACTOR_CODEX_RUNTIME_ROOT",
        temp.path().join("codex-runtime"),
    );
    // Codex config, data and seed stay inside the fixture, whatever the runner inherits.
    let _xdg_config_guard = EnvVarGuard::remove("XDG_CONFIG_HOME");
    let _xdg_data_guard = EnvVarGuard::remove("XDG_DATA_HOME");
    let _seed_guard =
        EnvVarGuard::set("ATTRACTOR_CODEX_SEED_DIR", temp.path().join("missing-seed"));
    let mut request = turn_request(temp.path(), "plan-mode");
    request.prompt = "Plan this".to_string();
    request.chat_mode = Some("plan".to_string());
    request.reasoning_effort = Some("high".to_string());

    let output = RustLlmAgentTurnBackend::new()
        .run_turn(request)
        .expect("turn completes");
    assert_eq!(output.final_assistant_text.as_deref(), Some("Ack"));

    let messages = read_jsonrpc_log(&log_path);
    let methods = messages
        .iter()
        .filter_map(|message| message["method"].as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        methods,
        [
            "initialize",
            "initialized",
            "thread/start",
            "model/list",
            "turn/start"
        ]
    );
    let turn_start = messages
        .iter()
        .find(|message| message["method"] == json!("turn/start"))
        .expect("turn/start payload");
    assert_eq!(turn_start["params"]["model"], json!("gpt-codex-test"));
    // No summary was chosen, so Spark's detailed default is sent explicitly.
    assert_eq!(turn_start["params"]["summary"], json!("detailed"));
    // No tier was chosen, so Standard is sent explicitly.
    for message in messages.iter().filter(|message| {
        message["method"] == json!("thread/start") || message["method"] == json!("turn/start")
    }) {
        assert_eq!(
            message["params"]["serviceTier"],
            json!("default"),
            "{message}"
        );
    }
    assert_eq!(
        turn_start["params"]["collaborationMode"],
        json!({
            "mode": "plan",
            "settings": {"model": "gpt-codex-test", "reasoning_effort": "high"}
        })
    );
}

/// An unreachable stored ACP default fails the settings resolution of turns
/// that inherit it, and never a turn that selects its own harness.
#[test]
fn turn_with_its_own_harness_ignores_an_unreachable_acp_default() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let config = temp.path().join("spark-home/config");
    fs::create_dir_all(&config).expect("config dir");
    fs::write(
        config.join("spark.toml"),
        "[models]\nprovider = \"acp:offline\"\n[agents.acp_harnesses.offline]\nname = \"Offline\"\nexecutable = \"/nonexistent/acp-agent\"\n",
    )
    .expect("spark.toml");
    let _home_guard = EnvVarGuard::set("SPARK_HOME", temp.path().join("spark-home"));
    let _bin_guard = EnvVarGuard::set("SPARK_CODEX_APP_SERVER_BIN", fake_codex_app_server_bin());
    let _mode_guard = EnvVarGuard::remove("SPARK_FAKE_CODEX_APP_SERVER_MODE");
    let _log_guard = EnvVarGuard::set(
        "SPARK_FAKE_CODEX_APP_SERVER_LOG",
        temp.path().join("codex-rpc.jsonl"),
    );
    let _runtime_guard = EnvVarGuard::set(
        "ATTRACTOR_CODEX_RUNTIME_ROOT",
        temp.path().join("codex-runtime"),
    );
    // Codex config, data and seed stay inside the fixture, whatever the runner inherits.
    let _xdg_config_guard = EnvVarGuard::remove("XDG_CONFIG_HOME");
    let _xdg_data_guard = EnvVarGuard::remove("XDG_DATA_HOME");
    let _seed_guard =
        EnvVarGuard::set("ATTRACTOR_CODEX_SEED_DIR", temp.path().join("missing-seed"));
    // Spark resolves an inheriting turn's settings before backend dispatch.
    let settings = spark_common::settings::resolve_settings_with_env(
        &spark_common::settings::SettingsOverrides {
            data_dir: Some(temp.path().join("spark-home")),
            ..Default::default()
        },
        &spark_common::paths::ProcessEnvironment,
    )
    .expect("settings");
    let error =
        spark_agent_adapter::config::read_workspace_model_defaults(&settings, Some(temp.path()))
            .expect_err("the inherited ACP default is unreachable");
    assert!(error.contains("acp:offline"), "{error}");

    let mut request = turn_request(temp.path(), "explicit-codex");
    request.prompt = "Hello".to_string();
    request.model = Some("gpt-codex-test".to_string());
    request.metadata.insert(
        "spark.config_dir".to_string(),
        json!(config.to_string_lossy()),
    );

    let output = RustLlmAgentTurnBackend::new()
        .run_turn(request)
        .expect("turn completes");
    assert_eq!(output.final_assistant_text.as_deref(), Some("Ack"));
}

#[test]
fn turn_effort_rides_in_the_collaboration_mode_when_a_chat_mode_is_sent() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let log_path = temp.path().join("codex-rpc.jsonl");
    let _bin_guard = EnvVarGuard::set("SPARK_CODEX_APP_SERVER_BIN", fake_codex_app_server_bin());
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_MODE", "default");
    let _log_guard = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_LOG", log_path.as_os_str());
    let _runtime_guard = EnvVarGuard::set(
        "ATTRACTOR_CODEX_RUNTIME_ROOT",
        temp.path().join("codex-runtime"),
    );
    // (chat mode, requested effort, expected collaboration mode, expected top-level effort)
    let mode = |mode: &str, effort: Option<&str>| {
        let mut settings = json!({"model": "gpt-codex-test"});
        if let Some(effort) = effort {
            settings["reasoning_effort"] = json!(effort);
        }
        Some(json!({"mode": mode, "settings": settings}))
    };
    let cases = [
        (
            Some("agent"),
            Some("high"),
            mode("default", Some("high")),
            None,
        ),
        (
            Some("plan"),
            Some("xhigh"),
            mode("plan", Some("xhigh")),
            None,
        ),
        (None, Some("medium"), None, Some("medium")),
        (Some("agent"), None, mode("default", None), None),
        (Some("plan"), None, mode("plan", None), None),
        (None, None, None, None),
        (Some("agent"), Some("  "), mode("default", None), None),
        (Some("plan"), Some("  "), mode("plan", None), None),
        (None, Some("  "), None, None),
        (
            Some("plan"),
            Some(" XHigh "),
            mode("plan", Some("xhigh")),
            None,
        ),
        (None, Some(" LOW "), None, Some("low")),
        (
            Some("agent"),
            Some("Max"),
            mode("default", Some("Max")),
            None,
        ),
        (None, Some("Max"), None, Some("Max")),
    ];

    let mut client = CodexAppServerClient::connect(temp.path().to_path_buf()).expect("connect");
    let thread_id = client
        .start_thread(None, Some(temp.path().to_string_lossy().as_ref()), true)
        .expect("thread/start");
    for (chat_mode, effort, _, _) in &cases {
        client
            .run_turn(
                &thread_id,
                "Work",
                Some("gpt-codex-test"),
                *effort,
                *chat_mode,
                None,
                None,
            )
            .expect("turn/start");
    }

    let turn_starts = read_jsonrpc_log(&log_path)
        .into_iter()
        .filter(|message| message["method"] == "turn/start")
        .map(|message| message["params"].clone())
        .collect::<Vec<_>>();
    assert_eq!(turn_starts.len(), cases.len());
    for ((chat_mode, effort, collaboration_mode, top_level_effort), params) in
        cases.iter().zip(&turn_starts)
    {
        let case = format!("chat mode {chat_mode:?}, effort {effort:?}: {params}");
        assert_eq!(params["model"], json!("gpt-codex-test"), "{case}");
        // `get` tells an absent key from a null one; whole-object equality does too.
        assert_eq!(
            params.get("collaborationMode"),
            collaboration_mode.as_ref(),
            "{case}"
        );
        assert_eq!(
            params.get("effort"),
            top_level_effort.map(|effort| json!(effort)).as_ref(),
            "{case}"
        );
    }
}

#[test]
fn pinned_instructions_reach_codex_as_developer_instructions_on_start_and_resume() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let log_path = temp.path().join("codex-rpc.jsonl");
    let _bin_guard = EnvVarGuard::set("SPARK_CODEX_APP_SERVER_BIN", fake_codex_app_server_bin());
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_MODE", "default");
    let _log_guard = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_LOG", log_path.as_os_str());
    let _runtime_guard = EnvVarGuard::set(
        "ATTRACTOR_CODEX_RUNTIME_ROOT",
        temp.path().join("codex-runtime"),
    );
    let mut request = AgentTurnRequest {
        conversation_id: "conversation-mission".to_string(),
        project_path: temp.path().to_string_lossy().to_string(),
        prompt: "Run run-1 ended completed.".to_string(),
        history: Vec::new(),
        provider: Some("codex".to_string()),
        model: Some("gpt-codex-test".to_string()),
        reasoning_effort: None,
        chat_mode: None,
        metadata: BTreeMap::from([
            (
                AGENT_INSTRUCTIONS_METADATA_KEY.to_string(),
                json!("Mission frame: pinned."),
            ),
            (
                "spark.execution.settings".to_string(),
                json!({"model_settings": {"service_tier": "fast"}}),
            ),
        ]),
    };
    CodexAppServerBackend::new()
        .run_agent_turn(request.clone())
        .expect("fresh thread");
    request.metadata.insert(
        "spark.runtime.codex_app_server.thread_id".to_string(),
        json!("thread-test"),
    );
    // Back to Standard, the unset tier, on the same thread: the resume and
    // its turn say so, or Codex keeps the thread's Fast.
    request.metadata.remove("spark.execution.settings");
    CodexAppServerBackend::new()
        .run_agent_turn(request)
        .expect("resumed thread");

    let messages = fs::read_to_string(&log_path)
        .expect("rpc log")
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("json"))
        .collect::<Vec<_>>();
    for method in ["thread/start", "thread/resume"] {
        let message = messages
            .iter()
            .find(|message| message["method"] == json!(method))
            .unwrap_or_else(|| panic!("{method} sent"));
        assert_eq!(
            message["params"]["developerInstructions"],
            json!("Mission frame: pinned.")
        );
        assert_eq!(
            message["params"]["serviceTier"],
            json!(if method == "thread/start" {
                "fast"
            } else {
                "default"
            }),
            "{method}"
        );
        // Tool calls never wait on reasoning summaries.
        assert_eq!(
            message["params"]["config"],
            json!({"features.concurrent_reasoning_summaries": true}),
            "{method}"
        );
        // A resumed thread's history is not replayed.
        assert_eq!(
            message["params"]["excludeTurns"],
            if method == "thread/resume" {
                json!(true)
            } else {
                Value::Null
            },
            "{method}"
        );
    }
    let turns: Vec<_> = messages
        .iter()
        .filter(|message| message["method"] == json!("turn/start"))
        .collect();
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[0]["params"]["serviceTier"], json!("fast"));
    assert_eq!(turns[1]["params"]["serviceTier"], json!("default"));
    for turn in turns {
        let params = turn["params"].to_string();
        assert!(params.contains("Run run-1 ended completed."));
        assert!(!params.contains("Mission frame"));
    }
}

#[test]
fn codex_app_server_trace_file_is_debug_only_and_uses_jsonl_records() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let _bin_guard = EnvVarGuard::set("SPARK_CODEX_APP_SERVER_BIN", fake_codex_app_server_bin());
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_MODE", "default");
    let _runtime_guard = EnvVarGuard::set(
        "ATTRACTOR_CODEX_RUNTIME_ROOT",
        temp.path().join("codex-runtime"),
    );
    let trace_path = temp.path().join("codex-jsonrpc-trace.jsonl");
    let mut metadata = std::collections::BTreeMap::new();
    metadata.insert(
        CODEX_JSONRPC_TRACE_PATH_METADATA_KEY.to_string(),
        json!(trace_path.to_string_lossy().to_string()),
    );
    let request = AgentTurnRequest {
        conversation_id: "conversation-trace".to_string(),
        project_path: temp.path().to_string_lossy().to_string(),
        prompt: "Trace this".to_string(),
        history: Vec::new(),
        provider: Some("codex".to_string()),
        model: Some("gpt-codex-test".to_string()),
        reasoning_effort: None,
        chat_mode: Some("agent".to_string()),
        metadata,
    };

    let _debug_guard = EnvVarGuard::remove(ENV_SPARK_DEBUG_CODEX_JSONRPC);
    let output = CodexAppServerBackend::new()
        .run_agent_turn(request.clone())
        .expect("turn without debug");
    assert_eq!(output.final_assistant_text.as_deref(), Some("Ack"));
    assert!(!trace_path.exists());

    drop(_debug_guard);
    let _debug_guard = EnvVarGuard::set(ENV_SPARK_DEBUG_CODEX_JSONRPC, "1");
    let output = CodexAppServerBackend::new()
        .run_agent_turn(request)
        .expect("turn with debug");
    assert_eq!(output.final_assistant_text.as_deref(), Some("Ack"));
    let records = fs::read_to_string(&trace_path)
        .expect("trace")
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("trace json"))
        .collect::<Vec<_>>();
    assert!(records.iter().any(|record| {
        record["direction"] == json!("outgoing")
            && record["line"]
                .as_str()
                .is_some_and(|line| line.contains(r#""method":"turn/start""#))
            && record["timestamp"]
                .as_str()
                .is_some_and(|value| !value.is_empty())
    }));
    assert!(records.iter().any(|record| {
        record["direction"] == json!("incoming")
            && record["line"]
                .as_str()
                .is_some_and(|line| line.contains(r#""method":"turn/completed""#))
    }));
}

#[test]
fn request_user_input_response_shape_matches_generated_schema() {
    let response = json!({
        "answers": {
            "choice": {"answers": ["Inline card"]},
            "notes": {"answers": []}
        }
    });
    assert_schema_valid(TOOL_REQUEST_USER_INPUT_RESPONSE_SCHEMA, &response);
}

/// A subagent's own question reaches the turn under its call, waits for
/// its answer, and the turn completes once it is answered.
#[test]
fn app_server_subagent_question_is_shown_answered_and_completes_the_turn() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let log_path = temp.path().join("codex-rpc.jsonl");
    let _bin_guard = EnvVarGuard::set("SPARK_CODEX_APP_SERVER_BIN", fake_codex_app_server_bin());
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_MODE", "subagent-question");
    let _log_guard = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_LOG", log_path.as_os_str());
    let _runtime_guard = EnvVarGuard::set(
        "ATTRACTOR_CODEX_RUNTIME_ROOT",
        temp.path().join("codex-runtime"),
    );
    let project_path = temp.path().to_string_lossy().into_owned();
    let (event_sender, event_receiver) = mpsc::channel();
    let request = AgentTurnRequest {
        conversation_id: "conversation-subagent-input".to_string(),
        project_path: project_path.clone(),
        prompt: "Delegate".to_string(),
        history: Vec::new(),
        provider: Some("codex".to_string()),
        model: Some("gpt-codex-test".to_string()),
        reasoning_effort: None,
        chat_mode: Some("agent".to_string()),
        metadata: BTreeMap::new(),
    };
    let run_handle = thread::spawn(move || {
        CodexAppServerBackend::new().run_agent_turn_with_event_sink(
            request,
            Some(Arc::new(move |event| {
                if event.kind == TurnStreamEventKind::RequestUserInputRequested {
                    let _ = event_sender.send(event);
                }
            })),
        )
    });

    let question = event_receiver
        .recv_timeout(Duration::from_secs(5))
        .expect("the subagent's question is shown");
    assert_eq!(
        question.source.parent_call_id.as_deref(),
        Some("thread-child")
    );
    assert_eq!(
        question.request_user_input.as_ref().unwrap()["questions"][0]["id"],
        json!("choice")
    );
    CodexAppServerBackend::new()
        .answer_request_user_input(AgentRequestUserInputAnswerRequest {
            form: None,
            conversation_id: "conversation-subagent-input".to_string(),
            project_path,
            request_id: "choice".to_string(),
            assistant_turn_id: "assistant-turn-1".to_string(),
            answers: BTreeMap::from([("choice".to_string(), "A".to_string())]),
            request_user_input: None,
            history: Vec::new(),
            provider: Some("codex".to_string()),
            model: Some("gpt-codex-test".to_string()),
            reasoning_effort: None,
            chat_mode: Some("agent".to_string()),
            metadata: BTreeMap::from([
                (
                    "spark.runtime.codex_app_server.thread_id".to_string(),
                    json!("thread-test"),
                ),
                (
                    "spark.runtime.codex_app_server.turn_id".to_string(),
                    json!("turn-test"),
                ),
            ]),
        })
        .expect("answer delivery");

    let output = run_handle
        .join()
        .expect("turn thread")
        .expect("turn output");
    assert_eq!(output.final_assistant_text.as_deref(), Some("Ack"));
    let answered = read_jsonrpc_log(&log_path)
        .into_iter()
        .find(|message| {
            message["id"] == json!("server-request-1") && message.get("result").is_some()
        })
        .expect("the subagent's question is answered");
    assert_eq!(
        answered["result"],
        json!({"answers": {"choice": {"answers": ["A"]}}})
    );
}

#[test]
fn app_server_parallel_subagent_questions_both_receive_their_answers_and_complete_the_turn() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let log_path = temp.path().join("codex-rpc.jsonl");
    let _bin_guard = EnvVarGuard::set("SPARK_CODEX_APP_SERVER_BIN", fake_codex_app_server_bin());
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_MODE", "subagent-questions");
    let _log_guard = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_LOG", log_path.as_os_str());
    let _runtime_guard = EnvVarGuard::set(
        "ATTRACTOR_CODEX_RUNTIME_ROOT",
        temp.path().join("codex-runtime"),
    );
    let project_path = temp.path().to_string_lossy().into_owned();
    let (event_sender, event_receiver) = mpsc::channel();
    let request = AgentTurnRequest {
        conversation_id: "conversation-parallel-subagent-input".to_string(),
        project_path: project_path.clone(),
        prompt: "Delegate two".to_string(),
        history: Vec::new(),
        provider: Some("codex".to_string()),
        model: Some("gpt-codex-test".to_string()),
        reasoning_effort: None,
        chat_mode: Some("agent".to_string()),
        metadata: BTreeMap::new(),
    };
    let run_handle = thread::spawn(move || {
        CodexAppServerBackend::new().run_agent_turn_with_event_sink(
            request,
            Some(Arc::new(move |event| {
                if event.kind == TurnStreamEventKind::RequestUserInputRequested {
                    let _ = event_sender.send(event);
                }
            })),
        )
    });

    let first = event_receiver
        .recv_timeout(Duration::from_secs(5))
        .expect("first child question");
    let second = event_receiver
        .recv_timeout(Duration::from_secs(5))
        .expect("second child question");
    let parents: Vec<_> = [&first, &second]
        .iter()
        .map(|event| event.source.parent_call_id.as_deref())
        .collect();
    assert_eq!(parents, [Some("thread-child-a"), Some("thread-child-b")]);

    for (q_id, answer) in [("choice-a", "A1"), ("choice-b", "B2")] {
        CodexAppServerBackend::new()
            .answer_request_user_input(AgentRequestUserInputAnswerRequest {
                form: None,
                conversation_id: "conversation-parallel-subagent-input".to_string(),
                project_path: project_path.clone(),
                request_id: q_id.to_string(),
                assistant_turn_id: "assistant-turn-1".to_string(),
                answers: BTreeMap::from([(q_id.to_string(), answer.to_string())]),
                request_user_input: None,
                history: Vec::new(),
                provider: Some("codex".to_string()),
                model: Some("gpt-codex-test".to_string()),
                reasoning_effort: None,
                chat_mode: Some("agent".to_string()),
                metadata: BTreeMap::from([
                    (
                        "spark.runtime.codex_app_server.thread_id".to_string(),
                        json!("thread-test"),
                    ),
                    (
                        "spark.runtime.codex_app_server.turn_id".to_string(),
                        json!("turn-test"),
                    ),
                ]),
            })
            .expect("parallel answer delivery");
    }

    let output = run_handle
        .join()
        .expect("turn thread")
        .expect("turn output");
    assert_eq!(output.final_assistant_text.as_deref(), Some("Ack"));
    let log = read_jsonrpc_log(&log_path);
    for (rpc_id, q_id, answer) in [
        ("server-request-a", "choice-a", "A1"),
        ("server-request-b", "choice-b", "B2"),
    ] {
        let reply = log
            .iter()
            .find(|message| message["id"] == json!(rpc_id) && message.get("result").is_some())
            .unwrap_or_else(|| panic!("missing reply for {rpc_id}"));
        assert_eq!(
            reply["result"],
            json!({"answers": {q_id: {"answers": [answer]}}})
        );
    }
}

#[test]
fn app_server_request_user_input_blocks_until_backend_answer_is_submitted() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let log_path = temp.path().join("codex-rpc.jsonl");
    let _bin_guard = EnvVarGuard::set("SPARK_CODEX_APP_SERVER_BIN", fake_codex_app_server_bin());
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_MODE", "request-user-input");
    let _log_guard = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_LOG", log_path.as_os_str());
    let _runtime_guard = EnvVarGuard::set(
        "ATTRACTOR_CODEX_RUNTIME_ROOT",
        temp.path().join("codex-runtime"),
    );
    let project_path = temp.path().to_string_lossy().into_owned();
    let (event_sender, event_receiver) = mpsc::channel();
    let request = AgentTurnRequest {
        conversation_id: "conversation-input".to_string(),
        project_path: project_path.clone(),
        prompt: "Ask me".to_string(),
        history: Vec::new(),
        provider: Some("codex".to_string()),
        model: Some("gpt-codex-test".to_string()),
        reasoning_effort: None,
        chat_mode: Some("agent".to_string()),
        metadata: BTreeMap::new(),
    };

    let run_handle = thread::spawn(move || {
        CodexAppServerBackend::new().run_agent_turn_with_event_sink(
            request,
            Some(Arc::new(move |event| {
                if event.kind == TurnStreamEventKind::RequestUserInputRequested {
                    let _ = event_sender.send(event);
                }
            })),
        )
    });

    let request_event = event_receiver
        .recv_timeout(Duration::from_secs(5))
        .expect("pending request event");
    assert_eq!(
        request_event.request_user_input.as_ref().unwrap()["questions"][0]["id"],
        json!("choice")
    );
    let messages_before_answer = read_jsonrpc_log(&log_path);
    assert!(
        !messages_before_answer
            .iter()
            .any(|message| message["id"] == json!("server-request-1")
                && message.get("result").is_some()),
        "requestUserInput should not be answered before user input"
    );

    let delivery = CodexAppServerBackend::new()
        .answer_request_user_input(AgentRequestUserInputAnswerRequest {
            form: None,
            conversation_id: "conversation-input".to_string(),
            project_path,
            request_id: "choice".to_string(),
            assistant_turn_id: "assistant-turn-1".to_string(),
            answers: BTreeMap::from([("choice".to_string(), "A".to_string())]),
            request_user_input: None,
            history: Vec::new(),
            provider: Some("codex".to_string()),
            model: Some("gpt-codex-test".to_string()),
            reasoning_effort: None,
            chat_mode: Some("agent".to_string()),
            metadata: BTreeMap::from([
                (
                    "spark.runtime.codex_app_server.thread_id".to_string(),
                    json!("thread-test"),
                ),
                (
                    "spark.runtime.codex_app_server.turn_id".to_string(),
                    json!("turn-test"),
                ),
            ]),
        })
        .expect("answer delivery");
    assert!(delivery.thread_resume_failure.is_none());
    assert!(delivery.events.iter().any(|event| {
        event.source.raw_kind.as_deref() == Some("request_user_input_answer_delivered")
    }));

    let output = run_handle
        .join()
        .expect("turn thread")
        .expect("turn output");
    assert_eq!(output.final_assistant_text.as_deref(), Some("Ack"));
    let messages_after_answer = read_jsonrpc_log(&log_path);
    let request_user_input_response = messages_after_answer
        .iter()
        .find(|message| {
            message["id"] == json!("server-request-1") && message.get("result").is_some()
        })
        .expect("request-user-input response");
    assert_eq!(
        request_user_input_response["result"],
        json!({"answers": {"choice": {"answers": ["A"]}}})
    );
}

#[test]
fn interrupt_while_awaiting_request_user_input_stops_the_turn() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let log_path = temp.path().join("codex-rpc.jsonl");
    let _bin_guard = EnvVarGuard::set("SPARK_CODEX_APP_SERVER_BIN", fake_codex_app_server_bin());
    let _mode_guard =
        EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_MODE", "interruptible-question");
    let _log_guard = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_LOG", log_path.as_os_str());
    let _runtime_guard = EnvVarGuard::set(
        "ATTRACTOR_CODEX_RUNTIME_ROOT",
        temp.path().join("codex-runtime"),
    );
    let project_path = temp.path().to_string_lossy().into_owned();
    let (event_sender, event_receiver) = mpsc::channel();
    let request = AgentTurnRequest {
        conversation_id: "codex-stop-question".to_string(),
        project_path: project_path.clone(),
        prompt: "Ask me".to_string(),
        history: Vec::new(),
        provider: Some("codex".to_string()),
        model: None,
        reasoning_effort: None,
        chat_mode: Some("agent".to_string()),
        metadata: BTreeMap::new(),
    };
    let run_handle = thread::spawn(move || {
        CodexAppServerBackend::new().run_agent_turn_with_event_sink(
            request,
            Some(Arc::new(move |event| {
                if event.kind == TurnStreamEventKind::RequestUserInputRequested {
                    let _ = event_sender.send(event);
                }
            })),
        )
    });
    event_receiver
        .recv_timeout(Duration::from_secs(5))
        .expect("pending request event");

    assert!(CodexAppServerBackend::new().interrupt(&project_path, "codex-stop-question"));
    let output = run_handle
        .join()
        .expect("turn thread")
        .expect("stopped turn completes");

    assert_eq!(output.final_assistant_text.as_deref(), Some("Stopped."));
    let completed = output.events.last().expect("turn completed");
    assert_eq!(completed.kind, TurnStreamEventKind::TurnCompleted);
    assert!(completed.error.is_none());
    let messages = read_jsonrpc_log(&log_path);
    assert!(messages
        .iter()
        .any(|message| message["method"] == "turn/interrupt"));
    assert!(!messages.iter().any(
        |message| message["id"] == json!("server-request-1") && message.get("result").is_some()
    ));
    let late_answer = CodexAppServerBackend::new()
        .answer_request_user_input(AgentRequestUserInputAnswerRequest {
            form: None,
            conversation_id: "codex-stop-question".to_string(),
            project_path,
            request_id: "choice".to_string(),
            assistant_turn_id: "assistant-turn-1".to_string(),
            answers: BTreeMap::from([("choice".to_string(), "A".to_string())]),
            request_user_input: None,
            history: Vec::new(),
            provider: Some("codex".to_string()),
            model: None,
            reasoning_effort: None,
            chat_mode: Some("agent".to_string()),
            metadata: BTreeMap::new(),
        })
        .expect("late answer");
    assert_eq!(
        late_answer
            .thread_resume_failure
            .and_then(|failure| failure.error_code)
            .as_deref(),
        Some("request_user_input_not_pending")
    );
}

#[test]
fn runtime_environment_prepends_first_party_tool_bin_to_path() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let placeholder = PathBuf::from(format!(
        "/usr/local/bin{}{}",
        std::path::MAIN_SEPARATOR,
        "placeholder"
    ));
    let original_path = std::env::join_paths(
        std::env::var_os("PATH")
            .into_iter()
            .flat_map(|value| std::env::split_paths(&value).collect::<Vec<_>>())
            .chain(std::iter::once(placeholder.clone())),
    )
    .expect("join PATH");
    let _runtime_guard = EnvVarGuard::set(
        "ATTRACTOR_CODEX_RUNTIME_ROOT",
        temp.path().join("codex-runtime"),
    );
    let _seed_guard =
        EnvVarGuard::set("ATTRACTOR_CODEX_SEED_DIR", temp.path().join("missing-seed"));
    // Windows keeps its search path as `Path`: Codex gets one `PATH` built on
    // it, never a competing second spelling. On Unix keep existing PATH entries
    // intact so sibling tests spawning system binaries never observe an empty PATH.
    #[cfg(windows)]
    let _path_guard = EnvVarGuard::remove("PATH");
    let inherited_key = if cfg!(windows) { "Path" } else { "PATH" };
    let _inherited_guard = EnvVarGuard::set(inherited_key, &original_path);

    let env = build_codex_runtime_environment().expect("runtime env");
    assert_eq!(
        env.keys()
            .filter(|key| key.eq_ignore_ascii_case("PATH"))
            .collect::<Vec<_>>(),
        ["PATH"]
    );
    let path = env.get("PATH").expect("PATH");
    let entries = std::env::split_paths(path).collect::<Vec<_>>();
    let current_exe_parent = std::env::current_exe()
        .expect("current exe")
        .parent()
        .expect("current exe parent")
        .to_path_buf();

    assert_eq!(entries.first(), Some(&current_exe_parent));
    assert_eq!(entries.last(), Some(&placeholder));
}

/// Without a complete Codex bundle, the default launch runs the shim a bare
/// `codex` finds first: an earlier `codex.bat` before a later npm `codex.cmd`.
#[cfg(windows)]
#[test]
fn windows_default_codex_launch_runs_the_first_shim_on_path() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let (earlier, npm) = (temp.path().join("earlier"), temp.path().join("npm"));
    for dir in [&earlier, &npm] {
        fs::create_dir_all(dir).expect("shim dir");
    }
    fs::write(
        earlier.join("codex.bat"),
        format!("@\"{}\" %*\r\n", fake_codex_app_server_bin()),
    )
    .expect("batch shim");
    // The later shim fails any launch that reaches it.
    fs::write(npm.join("codex.cmd"), "@exit /b 1\r\n").expect("npm shim");
    let _bin_guard = EnvVarGuard::remove("SPARK_CODEX_APP_SERVER_BIN");
    let _path_guard = EnvVarGuard::set(
        "PATH",
        std::env::join_paths([&earlier, &npm]).expect("PATH"),
    );
    let _runtime_guard = EnvVarGuard::set(
        "ATTRACTOR_CODEX_RUNTIME_ROOT",
        temp.path().join("codex-runtime"),
    );
    let _seed_guard =
        EnvVarGuard::set("ATTRACTOR_CODEX_SEED_DIR", temp.path().join("missing-seed"));

    CodexAppServerClient::connect(temp.path().to_path_buf()).expect("the earlier codex.bat");
}

#[test]
fn runtime_environment_preserves_the_user_profile_in_the_codex_child() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let runtime_root = temp.path().join("codex-runtime");
    let profile = temp.path().join("profile.txt");
    let _bin_guard = EnvVarGuard::set("SPARK_CODEX_APP_SERVER_BIN", fake_codex_app_server_bin());
    let _runtime_guard = EnvVarGuard::set("ATTRACTOR_CODEX_RUNTIME_ROOT", &runtime_root);
    let _seed_guard =
        EnvVarGuard::set("ATTRACTOR_CODEX_SEED_DIR", temp.path().join("missing-seed"));
    let _profile_guard = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_PROFILE_FILE", &profile);
    let host_profile = temp.path().join("host-profile");
    // Windows environment names are case-insensitive.
    let key = if cfg!(windows) {
        "UserProfile"
    } else {
        "USERPROFILE"
    };
    let _inherited_guard = EnvVarGuard::set(key, &host_profile);

    // Connecting waits for the app-server, which records the profile first.
    CodexAppServerClient::connect(temp.path().to_path_buf()).expect("connect");

    assert_eq!(
        fs::read_to_string(&profile).map(PathBuf::from).ok(),
        Some(host_profile)
    );
}

#[test]
fn runtime_environment_never_overwrites_an_existing_runtime_auth_file() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let runtime_root = temp.path().join("runtime-codex");
    let isolated_codex_home = runtime_root.join(".codex");
    let host_codex_home = temp.path().join("host-codex-home");
    fs::create_dir_all(&host_codex_home).expect("host codex home");
    fs::create_dir_all(&isolated_codex_home).expect("runtime codex home");
    // A login (including an existing stale login) is replaced only by Codex's
    // managed sign-in flow, never by host credentials or startup migration.
    fs::write(
        isolated_codex_home.join("auth.json"),
        r#"{"owner":"runtime"}"#,
    )
    .expect("runtime auth");
    fs::write(host_codex_home.join("auth.json"), r#"{"owner":"host"}"#).expect("host auth");
    fs::write(
        host_codex_home.join("config.toml"),
        "model = \"gpt-5.6-sol\"\n",
    )
    .expect("host config");
    let _runtime_guard = EnvVarGuard::set("ATTRACTOR_CODEX_RUNTIME_ROOT", &runtime_root);
    let _seed_guard =
        EnvVarGuard::set("ATTRACTOR_CODEX_SEED_DIR", temp.path().join("missing-seed"));
    let _codex_home_guard = EnvVarGuard::set("CODEX_HOME", &host_codex_home);

    build_codex_runtime_environment().expect("runtime env");

    assert_eq!(
        fs::read_to_string(isolated_codex_home.join("auth.json")).expect("runtime auth"),
        r#"{"owner":"runtime"}"#
    );
    // The host config is not copied either; Spark's own config is created.
    let config = fs::read_to_string(isolated_codex_home.join("config.toml")).expect("config");
    assert!(!config.contains("gpt-5.6-sol"), "{config}");
    assert!(config.contains("service_tier = \"default\""), "{config}");
}

#[test]
fn runtime_environment_seeds_only_from_the_explicit_seed_dir_never_the_host_home() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let runtime_root = temp.path().join("runtime-codex");
    let home = temp.path().join("home");
    let host_codex_home = home.join(".codex");
    let seed_dir = temp.path().join("seed");
    for (dir, model) in [(&host_codex_home, "host-model"), (&seed_dir, "seed-model")] {
        fs::create_dir_all(dir.join("plugins/cache/plugin")).expect("plugin cache");
        fs::write(dir.join("plugins/cache/plugin/manifest"), model).expect("plugin");
        fs::write(dir.join("auth.json"), r#"{"seed":true}"#).expect("auth");
        fs::write(
            dir.join("config.toml"),
            format!("model = \"{model}\"\nservice_tier = \"fast\"\n"),
        )
        .expect("config");
    }
    let _runtime_guard = EnvVarGuard::set("ATTRACTOR_CODEX_RUNTIME_ROOT", &runtime_root);
    let _seed_guard = EnvVarGuard::set("ATTRACTOR_CODEX_SEED_DIR", &seed_dir);
    let _home_guard = EnvVarGuard::set("HOME", &home);
    let _xdg_config = EnvVarGuard::set("XDG_CONFIG_HOME", home.join("config"));
    let _xdg_data = EnvVarGuard::set("XDG_DATA_HOME", home.join("data"));
    let _codex_home_guard = EnvVarGuard::set("CODEX_HOME", &host_codex_home);

    let env = build_codex_runtime_environment().expect("runtime env");
    let isolated_codex_home = runtime_root.join(".codex");

    assert_eq!(
        env.get("CODEX_HOME").map(PathBuf::from),
        Some(isolated_codex_home.clone())
    );
    for key in ["HOME", "XDG_CONFIG_HOME", "XDG_DATA_HOME"] {
        assert_eq!(env.get(key).cloned(), std::env::var_os(key), "{key}");
    }
    assert!(!home.join("config").exists());
    assert!(!home.join("data").exists());
    assert!(!isolated_codex_home.join("auth.json").exists());
    assert_eq!(
        fs::read_to_string(isolated_codex_home.join("config.toml")).expect("seeded config"),
        "model = \"seed-model\"\nservice_tier = \"default\"\n"
    );
    assert_eq!(
        fs::read_to_string(isolated_codex_home.join("plugins/cache/plugin/manifest"))
            .expect("seeded plugin"),
        "seed-model"
    );

    // Without a seed dir, the host home's config and plugins still stay out.
    let runtime_root = temp.path().join("runtime-unseeded");
    let _runtime_guard = EnvVarGuard::set("ATTRACTOR_CODEX_RUNTIME_ROOT", &runtime_root);
    let _seed_guard =
        EnvVarGuard::set("ATTRACTOR_CODEX_SEED_DIR", temp.path().join("missing-seed"));
    build_codex_runtime_environment().expect("runtime env");
    let isolated_codex_home = runtime_root.join(".codex");
    assert_eq!(
        fs::read_to_string(isolated_codex_home.join("config.toml")).expect("own config"),
        "service_tier = \"default\"\n"
    );
    assert!(!isolated_codex_home.join("plugins/cache").exists());
    assert_eq!(
        fs::read_to_string(host_codex_home.join("config.toml")).expect("host config"),
        "model = \"host-model\"\nservice_tier = \"fast\"\n"
    );
}

#[test]
fn app_server_error_codex_will_retry_is_a_warning_and_the_turn_goes_on() {
    let mut state = CodexAppServerTurnState::default();
    let events = process_codex_app_server_message(
        &json!({
            "method": "error",
            "params": {"error": {"message": "stream disconnected"}, "threadId": "t", "turnId": "u", "willRetry": true}
        }),
        &mut state,
    );

    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, TurnStreamEventKind::Other("warning".into()));
    assert_eq!(
        events[0].message.as_deref(),
        Some("stream disconnected; retrying")
    );
    assert!(events[0].error.is_none());
    assert!(
        state.turn_status.is_none() && state.turn_error.is_none() && state.last_error.is_none()
    );
}

#[test]
fn app_server_token_usage_records_context_occupancy() {
    let mut state = CodexAppServerTurnState::default();
    let events = process_codex_app_server_message(
        &json!({
            "method": "thread/tokenUsage/updated",
            "params": {"threadId": "t", "turnId": "u", "tokenUsage": {
                "total": {"totalTokens": 90000, "inputTokens": 80000, "cachedInputTokens": 0, "outputTokens": 10000, "reasoningOutputTokens": 0},
                "last": {"totalTokens": 25000, "inputTokens": 24000, "cachedInputTokens": 20000, "outputTokens": 1000, "reasoningOutputTokens": 0},
                "modelContextWindow": 258400
            }}
        }),
        &mut state,
    );

    let context = json!({"used_tokens": 24000, "window_tokens": 258400});
    assert_eq!(events[0].token_usage.as_ref().unwrap()["context"], context);
    assert_eq!(state.last_token_usage_payload.unwrap()["context"], context);
}

#[test]
fn app_server_error_notification_reads_generated_error_message_shape() {
    let mut state = CodexAppServerTurnState::default();
    let events = process_codex_app_server_message(
        &json!({
            "method": "error",
            "params": {"error": {"message": "schema shaped failure"}}
        }),
        &mut state,
    );

    assert_eq!(state.turn_error.as_deref(), Some("schema shaped failure"));
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, TurnStreamEventKind::Error);
    assert_eq!(events[0].error.as_deref(), Some("schema shaped failure"));
}

#[test]
fn app_server_notifications_normalize_assistant_plan_reasoning_tool_usage_and_completion() {
    let mut state = CodexAppServerTurnState::default();
    let messages = [
        json!({"method": "item/agentMessage/delta", "params": {"turnId": "turn-1", "itemId": "msg-1", "delta": "Ack"}}),
        json!({"method": "item/plan/delta", "params": {"turnId": "turn-1", "itemId": "plan-1", "delta": "1. Patch\n"}}),
        json!({"method": "item/reasoning/summaryTextDelta", "params": {"turnId": "turn-1", "itemId": "reason-1", "summaryIndex": 0, "delta": "Thinking"}}),
        json!({"method": "item/commandExecution/outputDelta", "params": {"turnId": "turn-1", "itemId": "cmd-1", "delta": "ok\n"}}),
        json!({"method": "thread/tokenUsage/updated", "params": {"turnId": "turn-1", "tokenUsage": {"total": {"inputTokens": 2, "cachedInputTokens": 0, "outputTokens": 1, "reasoningOutputTokens": 1, "totalTokens": 3}}}}),
        json!({"method": "item/completed", "params": {"turnId": "turn-1", "item": {"type": "AgentMessage", "id": "msg-1", "content": [{"type": "Text", "text": "Ack"}], "phase": "final_answer"}}}),
        json!({"method": "turn/completed", "params": {"turn": {"id": "turn-1", "status": "completed"}}}),
    ];
    let events = messages
        .iter()
        .flat_map(|message| process_codex_app_server_message(message, &mut state))
        .collect::<Vec<_>>();

    assert_eq!(state.resolved_agent_text(), "Ack");
    assert_eq!(state.resolved_plan_text(), "1. Patch");
    assert_eq!(state.resolved_command_text(), "ok");
    assert_eq!(state.last_token_total, Some(3));
    assert!(events.iter().any(|event| {
        event.kind == TurnStreamEventKind::ContentDelta
            && event.channel == Some(TurnStreamChannel::Assistant)
            && event.content_delta.as_deref() == Some("Ack")
            && event.source.backend.as_deref() == Some("codex_app_server")
    }));
    assert!(events
        .iter()
        .any(|event| event.channel == Some(TurnStreamChannel::Plan)));
    assert!(events
        .iter()
        .any(|event| event.channel == Some(TurnStreamChannel::Reasoning)));
    assert!(events
        .iter()
        .any(|event| event.kind == TurnStreamEventKind::ToolCallUpdated));
    assert!(events
        .iter()
        .any(|event| event.kind == TurnStreamEventKind::TokenUsageUpdated));
    assert!(events
        .iter()
        .any(|event| event.kind == TurnStreamEventKind::TurnCompleted));
}

#[test]
fn app_server_reasoning_reports_live_thinking_and_keeps_raw_text_apart_from_summaries() {
    let mut state = CodexAppServerTurnState::default();
    let messages = [
        json!({"method": "item/started", "params": {"turnId": "turn-1", "item": {"type": "reasoning", "id": "r1", "summary": [], "content": []}}}),
        json!({"method": "item/reasoning/textDelta", "params": {"turnId": "turn-1", "itemId": "r1", "contentIndex": 0, "delta": "raw thought"}}),
        json!({"method": "item/completed", "params": {"turnId": "turn-1", "item": {"type": "reasoning", "id": "r1",
            "summary": ["The summary."], "content": ["raw thought"]}}}),
    ];
    let events = messages
        .iter()
        .flat_map(|message| process_codex_app_server_message(message, &mut state))
        .collect::<Vec<_>>();

    let thinking = events
        .iter()
        .filter_map(|event| event.thinking_state())
        .collect::<Vec<_>>();
    assert_eq!(thinking, vec![(true, None), (false, None)]);
    let text = |kind: TurnStreamEventKind| {
        events
            .iter()
            .filter(|event| {
                event.kind == kind && event.channel == Some(TurnStreamChannel::Reasoning)
            })
            .map(|event| {
                (
                    event.source.item_id.as_deref().unwrap_or(""),
                    event.content_delta.as_deref().unwrap_or(""),
                )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        text(TurnStreamEventKind::ContentDelta),
        vec![("r1:raw", "raw thought")]
    );
    assert_eq!(
        text(TurnStreamEventKind::ContentCompleted),
        vec![("r1:raw", "raw thought"), ("r1", "The summary.")]
    );
}

#[test]
fn app_server_completed_reasoning_items_emit_reasoning_completions_per_summary_part() {
    let mut state = CodexAppServerTurnState::default();
    let messages = [
        json!({"method": "item/reasoning/summaryTextDelta", "params": {"turnId": "turn-1", "itemId": "reason-1", "summaryIndex": 0, "delta": "**Inspecting the repo**"}}),
        json!({"method": "item/completed", "params": {"turnId": "turn-1", "item": {
            "type": "reasoning",
            "id": "reason-1",
            "summary": [
                {"type": "summary_text", "text": "**Inspecting the repo**\n\nLooked at the build files."},
                {"type": "summary_text", "text": "**Choosing a fix**\n\nSmallest coherent change wins."}
            ]
        }}}),
        json!({"method": "turn/completed", "params": {"turn": {"id": "turn-1", "status": "completed"}}}),
    ];
    let events = messages
        .iter()
        .flat_map(|message| process_codex_app_server_message(message, &mut state))
        .collect::<Vec<_>>();

    let completions = events
        .iter()
        .filter(|event| {
            event.kind == TurnStreamEventKind::ContentCompleted
                && event.channel == Some(TurnStreamChannel::Reasoning)
        })
        .collect::<Vec<_>>();
    assert_eq!(
        completions.len(),
        2,
        "one completion per summary part: {events:?}"
    );
    assert_eq!(
        completions[0].content_delta.as_deref(),
        Some("**Inspecting the repo**\n\nLooked at the build files.")
    );
    assert_eq!(completions[0].source.item_id.as_deref(), Some("reason-1"));
    assert_eq!(completions[0].source.summary_index, Some(0));
    assert_eq!(
        completions[1].content_delta.as_deref(),
        Some("**Choosing a fix**\n\nSmallest coherent change wins.")
    );
    assert_eq!(completions[1].source.summary_index, Some(1));
}

#[test]
fn app_server_completed_reasoning_items_without_summary_emit_nothing() {
    let mut state = CodexAppServerTurnState::default();
    let message = json!({"method": "item/completed", "params": {"turnId": "turn-1", "item": {
        "type": "reasoning",
        "id": "reason-2",
        "summary": [],
        "encrypted_content": "opaque"
    }}});
    let events = process_codex_app_server_message(&message, &mut state);
    assert!(
        events.iter().all(|event| {
            !(event.kind == TurnStreamEventKind::ContentCompleted
                && event.channel == Some(TurnStreamChannel::Reasoning))
        }),
        "{events:?}"
    );
}

#[test]
fn app_server_tool_items_emit_frontend_renderable_tool_call_payloads() {
    let mut state = CodexAppServerTurnState::default();
    let events = recorded_tool_notification_messages()
        .iter()
        .flat_map(|message| process_codex_app_server_message(message, &mut state))
        .collect::<Vec<_>>();

    let started = events
        .iter()
        .find(|event| event.kind == TurnStreamEventKind::ToolCallStarted)
        .and_then(|event| event.tool_call.as_ref())
        .expect("started tool call");
    assert_eq!(started["id"], json!("cmd-1"));
    assert_eq!(started["kind"], json!("command_execution"));
    assert_eq!(started["status"], json!("running"));
    assert_eq!(started["title"], json!("Run command"));
    assert_eq!(started["command"], json!("cargo test"));
    assert_eq!(started["output"], Value::Null);

    let completed_command = events
        .iter()
        .filter(|event| event.kind == TurnStreamEventKind::ToolCallCompleted)
        .find_map(|event| {
            let tool_call = event.tool_call.as_ref()?;
            (tool_call["kind"] == "command_execution").then_some(tool_call)
        })
        .expect("completed command tool call");
    assert_eq!(completed_command["id"], json!("cmd-1"));
    assert_eq!(completed_command["status"], json!("completed"));
    assert_eq!(completed_command["title"], json!("Run command"));
    assert_eq!(completed_command["command"], json!("cargo test"));
    assert_eq!(completed_command["output"], json!("test result: ok\n"));

    let file_change = events
        .iter()
        .filter(|event| event.kind == TurnStreamEventKind::ToolCallCompleted)
        .find_map(|event| {
            let tool_call = event.tool_call.as_ref()?;
            (tool_call["kind"] == "file_change").then_some(tool_call)
        })
        .expect("file change tool call");
    assert_eq!(file_change["id"], json!("file-1"));
    assert_eq!(file_change["status"], json!("completed"));
    assert_eq!(file_change["title"], json!("Apply file changes"));
    assert_eq!(
        file_change["file_paths"],
        json!(["src/lib.rs", "tests/lib_contracts.rs"])
    );
    // Paths without diffs are no edit evidence.
    assert!(file_change.get("file_changes").is_none());
}

/// The tool events one `fileChange` item notification produces.
fn file_change_events(
    method: &str,
    status: &str,
    changes: Value,
) -> Vec<(TurnStreamEventKind, Value)> {
    let message = json!({"method": method, "params": {"turnId": "turn-1", "item": {
        "type": "fileChange", "id": "patch-1", "status": status, "changes": changes}}});
    process_codex_app_server_message(&message, &mut CodexAppServerTurnState::default())
        .into_iter()
        .filter_map(|event| Some((event.kind, event.tool_call?)))
        .collect()
}

#[test]
fn app_server_file_changes_carry_each_native_change_on_start_and_completion() {
    let changes = json!([
        {"path": "src/lib.rs", "kind": {"type": "update", "move_path": null}, "diff": "@@ -1 +1 @@\n-old\n+new\n"},
        {"path": "src/new.rs", "kind": {"type": "add"}, "diff": "fn a() {}\nfn b() {}\n"},
        {"path": "src/gone.rs", "kind": {"type": "delete"}, "diff": "fn gone() {}"},
        {"path": "src/old.rs", "kind": {"type": "update", "move_path": "src/moved.rs"},
         "diff": "@@ -1 +1 @@\n-x\n+y\n\n\nMoved to: src/moved.rs"},
        {"path": "src/lib.rs", "kind": {"type": "update", "move_path": null}, "diff": "@@ -9 +9 @@\n-a\n+b\n"},
    ]);
    let expected = json!([
        {"path": "src/lib.rs", "kind": "update", "diff": "@@ -1 +1 @@\n-old\n+new\n"},
        {"path": "src/new.rs", "kind": "add", "diff": "+fn a() {}\n+fn b() {}\n"},
        {"path": "src/gone.rs", "kind": "delete", "diff": "-fn gone() {}\n"},
        {"path": "src/moved.rs", "kind": "move", "move_from": "src/old.rs", "diff": "@@ -1 +1 @@\n-x\n+y\n"},
        {"path": "src/lib.rs", "kind": "update", "diff": "@@ -9 +9 @@\n-a\n+b\n"},
    ]);
    for (method, status, kind) in [
        (
            "item/started",
            "inProgress",
            TurnStreamEventKind::ToolCallStarted,
        ),
        (
            "item/completed",
            "completed",
            TurnStreamEventKind::ToolCallCompleted,
        ),
    ] {
        let events = file_change_events(method, status, changes.clone());
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0].0, kind);
        assert_eq!(events[0].1["file_changes"], expected);
        assert_eq!(
            events[0].1["file_paths"],
            json!(["src/gone.rs", "src/lib.rs", "src/new.rs", "src/old.rs"])
        );
    }
}

#[test]
fn app_server_declined_or_failed_file_changes_complete_as_failed_tool_calls() {
    let changes =
        json!([{"path": "a.rs", "kind": {"type": "update"}, "diff": "@@ -1 +1 @@\n-a\n+b\n"}]);
    for status in ["declined", "failed"] {
        let events = file_change_events("item/completed", status, changes.clone());
        assert_eq!(events[0].0, TurnStreamEventKind::ToolCallFailed, "{status}");
        assert_eq!(events[0].1["status"], "failed");
        assert_eq!(events[0].1["file_changes"][0]["path"], "a.rs");
    }
    // Any declined item, not only a file change, ends as a failed call.
    let message = json!({"method": "item/completed", "params": {"turnId": "turn-1", "item": {
        "type": "commandExecution", "id": "cmd-1", "command": "rm -rf build", "status": "declined"}}});
    let events =
        process_codex_app_server_message(&message, &mut CodexAppServerTurnState::default());
    let call = events
        .iter()
        .find(|event| event.tool_call.is_some())
        .expect("tool event");
    assert_eq!(call.kind, TurnStreamEventKind::ToolCallFailed);
    assert_eq!(call.tool_call.as_ref().unwrap()["status"], "failed");
}

#[test]
fn app_server_file_changes_cap_diff_text_per_call_and_keep_every_path() {
    let update =
        |path: &str, diff: String| json!({"path": path, "kind": {"type": "update"}, "diff": diff});
    let changes = json!([
        update("first.rs", "a".repeat(40 * 1024)),
        update("second.rs", "é".repeat(20 * 1024)),
        update("third.rs", "tail".to_string()),
    ]);
    let events = file_change_events("item/completed", "completed", changes);
    let entries = events[0].1["file_changes"].as_array().unwrap().clone();
    let summary = entries
        .iter()
        .map(|entry| {
            (
                entry["path"].as_str().unwrap(),
                entry["diff"].as_str().unwrap().len(),
                entry.get("truncated").cloned(),
            )
        })
        .collect::<Vec<_>>();
    // 64 KiB in all, cut on a character boundary.
    assert_eq!(
        summary,
        [
            ("first.rs", 40 * 1024, None),
            ("second.rs", 24 * 1024, Some(json!(true))),
            ("third.rs", 0, Some(json!(true))),
        ]
    );
}

#[test]
fn app_server_tool_approval_requests_emit_normalized_tool_call_payloads() {
    let mut state = CodexAppServerTurnState::default();
    let events = recorded_tool_notification_messages()
        .iter()
        .filter(|message| {
            message["method"]
                .as_str()
                .is_some_and(|method| method.ends_with("/requestApproval"))
        })
        .flat_map(|message| process_codex_app_server_message(message, &mut state))
        .collect::<Vec<_>>();

    let command = events[0].tool_call.as_ref().expect("command tool call");
    assert_eq!(command["id"], json!("cmd-approve"));
    assert_eq!(command["kind"], json!("command_execution"));
    assert_eq!(command["status"], json!("running"));
    assert_eq!(command["title"], json!("Run command"));
    assert_eq!(command["command"], json!("cargo fmt --all"));

    let file_change = events[1].tool_call.as_ref().expect("file tool call");
    assert_eq!(file_change["id"], json!("file-approve"));
    assert_eq!(file_change["kind"], json!("file_change"));
    assert_eq!(file_change["status"], json!("running"));
    assert_eq!(file_change["title"], json!("Apply file changes"));
    assert_eq!(file_change["file_paths"], json!(["Cargo.toml"]));
}

#[test]
fn fake_app_server_tool_trace_emits_normalized_frontend_renderable_tool_events() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let fixture_path = recorded_tool_notification_fixture_path();
    let _bin_guard = EnvVarGuard::set("SPARK_CODEX_APP_SERVER_BIN", fake_codex_app_server_bin());
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_MODE", "tool-calls");
    let _trace_guard = EnvVarGuard::set(
        "SPARK_FAKE_CODEX_APP_SERVER_TOOL_TRACE",
        fixture_path.as_os_str(),
    );
    let _runtime_guard = EnvVarGuard::set(
        "ATTRACTOR_CODEX_RUNTIME_ROOT",
        temp.path().join("codex-runtime"),
    );
    let output = CodexAppServerBackend::new()
        .run_agent_turn(AgentTurnRequest {
            conversation_id: "conversation-tool-trace".to_string(),
            project_path: temp.path().to_string_lossy().into_owned(),
            prompt: "Run the trace".to_string(),
            history: Vec::new(),
            provider: Some("codex".to_string()),
            model: Some("gpt-codex-test".to_string()),
            reasoning_effort: None,
            chat_mode: Some("agent".to_string()),
            metadata: BTreeMap::new(),
        })
        .expect("tool trace turn");

    let tool_calls = output
        .events
        .iter()
        .filter_map(|event| event.tool_call.as_ref())
        .collect::<Vec<_>>();
    assert!(tool_calls.iter().any(|tool_call| {
        tool_call["id"] == json!("cmd-1")
            && tool_call["kind"] == json!("command_execution")
            && tool_call["title"] == json!("Run command")
            && tool_call["command"] == json!("cargo test")
            && tool_call["output"] == json!("test result: ok\n")
    }));
    assert!(tool_calls.iter().any(|tool_call| {
        tool_call["id"] == json!("cmd-approve")
            && tool_call["kind"] == json!("command_execution")
            && tool_call["title"] == json!("Run command")
            && tool_call["command"] == json!("cargo fmt --all")
    }));
    assert!(tool_calls.iter().any(|tool_call| {
        tool_call["id"] == json!("file-1")
            && tool_call["kind"] == json!("file_change")
            && tool_call["title"] == json!("Apply file changes")
            && tool_call["file_paths"] == json!(["src/lib.rs", "tests/lib_contracts.rs"])
    }));
    assert!(tool_calls.iter().any(|tool_call| {
        tool_call["id"] == json!("file-approve")
            && tool_call["kind"] == json!("file_change")
            && tool_call["title"] == json!("Apply file changes")
            && tool_call["file_paths"] == json!(["Cargo.toml"])
    }));
}

#[test]
fn app_server_notifications_preserve_stream_delta_whitespace() {
    let mut state = CodexAppServerTurnState::default();
    let messages = [
        json!({"method": "item/agentMessage/delta", "params": {"turnId": "turn-1", "itemId": "msg-1", "delta": "Hello "}}),
        json!({"method": "item/agentMessage/delta", "params": {"turnId": "turn-1", "itemId": "msg-1", "delta": " world"}}),
        json!({"method": "item/agentMessage/delta", "params": {"turnId": "turn-1", "itemId": "msg-1", "delta": " "}}),
        json!({"method": "item/plan/delta", "params": {"turnId": "turn-1", "itemId": "plan-1", "delta": "Plan step \n"}}),
        json!({"method": "item/reasoning/summaryTextDelta", "params": {"turnId": "turn-1", "itemId": "reason-1", "summaryIndex": 0, "delta": "Thinking "}}),
        json!({"method": "item/reasoning/summaryTextDelta", "params": {"turnId": "turn-1", "itemId": "reason-1", "summaryIndex": 0, "delta": " more"}}),
        json!({"method": "item/commandExecution/outputDelta", "params": {"turnId": "turn-1", "itemId": "cmd-1", "delta": "ok \n"}}),
    ];
    let events = messages
        .iter()
        .flat_map(|message| process_codex_app_server_message(message, &mut state))
        .collect::<Vec<_>>();

    assert_eq!(state.agent_chunks, ["Hello ", " world", " "]);
    assert_eq!(state.plan_chunks, ["Plan step \n"]);
    assert_eq!(state.command_chunks, ["ok \n"]);

    let assistant_deltas = events
        .iter()
        .filter(|event| {
            event.kind == TurnStreamEventKind::ContentDelta
                && event.channel == Some(TurnStreamChannel::Assistant)
        })
        .map(|event| event.content_delta.as_deref().unwrap_or(""))
        .collect::<Vec<_>>();
    assert_eq!(assistant_deltas, ["Hello ", " world", " "]);

    let reasoning_deltas = events
        .iter()
        .filter(|event| {
            event.kind == TurnStreamEventKind::ContentDelta
                && event.channel == Some(TurnStreamChannel::Reasoning)
        })
        .map(|event| event.content_delta.as_deref().unwrap_or(""))
        .collect::<Vec<_>>();
    assert_eq!(reasoning_deltas, ["Thinking ", " more"]);

    let command_delta = events
        .iter()
        .find(|event| event.kind == TurnStreamEventKind::ToolCallUpdated)
        .and_then(|event| event.content_delta.as_deref());
    assert_eq!(command_delta, Some("ok \n"));
}

#[test]
fn app_server_request_user_input_notification_preserves_payload() {
    let mut state = CodexAppServerTurnState::default();
    let events = process_codex_app_server_message(
        &json!({
            "method": "item/tool/requestUserInput",
            "params": {
                "itemId": "input-1",
                "questions": [{"id": "choice", "question": "Pick one"}]
            }
        }),
        &mut state,
    );

    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].kind,
        TurnStreamEventKind::RequestUserInputRequested
    );
    assert_eq!(events[0].source.item_id.as_deref(), Some("input-1"));
    assert_eq!(
        events[0]
            .request_user_input
            .as_ref()
            .and_then(Value::as_object)
            .unwrap()["questions"][0]["id"],
        json!("choice")
    );
}

fn recorded_tool_notification_fixture_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../test-fixtures/compat/agent/codex-app-server-tool-notifications.jsonl")
}

fn recorded_tool_notification_messages() -> Vec<Value> {
    fs::read_to_string(recorded_tool_notification_fixture_path())
        .expect("tool notification fixture")
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str::<Value>(line).expect("tool notification json"))
        .collect()
}

fn assert_schema_valid(schema: &str, instance: &Value) {
    let schema = serde_json::from_str::<Value>(schema).expect("schema json");
    let validator = jsonschema::validator_for(&schema).expect("schema validator");
    assert!(
        validator.is_valid(instance),
        "instance did not match schema: {instance}"
    );
}

fn assert_only_schema_declared_keys(schema: &str, instance: &Value) {
    let schema = serde_json::from_str::<Value>(schema).expect("schema json");
    let declared = schema
        .get("properties")
        .and_then(Value::as_object)
        .expect("schema properties");
    let instance = instance.as_object().expect("instance object");
    let unknown = instance
        .keys()
        .filter(|key| !declared.contains_key(*key))
        .cloned()
        .collect::<Vec<_>>();
    assert!(unknown.is_empty(), "unknown schema keys: {unknown:?}");
}

fn read_jsonrpc_log(path: &std::path::Path) -> Vec<Value> {
    fs::read_to_string(path)
        .expect("rpc log")
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("json"))
        .collect()
}

fn fake_codex_app_server_bin() -> &'static str {
    env!("CARGO_BIN_EXE_spark-agent-fake-codex-app-server")
}

#[test]
fn codex_managed_login_reconnects_without_cloning_or_erasing_runtime_state() {
    use spark_agent_adapter::codex_app_server::auth::{CodexConnection, CodexLoginMethod};
    use spark_common::agent_settings::NativeAgentSettings;
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let _home = EnvVarGuard::set("CODEX_HOME", temp.path().join("host"));
    let log = temp.path().join("rpc.jsonl");
    let _log = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_LOG", &log);
    let _mode = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_MODE", "auth-expired");
    let native = NativeAgentSettings {
        codex_binary: Some(fake_codex_app_server_bin().into()),
        codex_runtime_root: Some(temp.path().join("runtime").to_string_lossy().into_owned()),
        codex_seed_dir: Some(temp.path().join("seed").to_string_lossy().into_owned()),
        ..Default::default()
    };
    let runtime_home = temp.path().join("runtime/.codex");
    fs::create_dir_all(runtime_home.join("sessions")).unwrap();
    fs::create_dir_all(temp.path().join("host")).unwrap();
    fs::create_dir_all(temp.path().join("seed")).unwrap();
    fs::write(temp.path().join("host/auth.json"), "host credentials").unwrap();
    fs::write(temp.path().join("seed/auth.json"), "seed credentials").unwrap();
    fs::write(runtime_home.join("auth.json"), "stale credentials").unwrap();
    fs::write(
        runtime_home.join("sessions/saved.jsonl"),
        "saved conversation",
    )
    .unwrap();
    let mut connection = CodexConnection::default();
    let expired = connection.status(temp.path(), &native).unwrap();
    assert_eq!(expired.status, "disconnected");
    assert!(expired.message.unwrap().contains("needs sign-in"));
    for method in [CodexLoginMethod::Browser, CodexLoginMethod::Device] {
        let started = connection
            .start_login(temp.path(), &native, method)
            .unwrap();
        assert_eq!(started.status, "pending");
        assert!(started
            .login_url
            .unwrap()
            .starts_with("https://auth.openai.com/"));
        assert_eq!(
            started.user_code.is_some(),
            matches!(method, CodexLoginMethod::Device)
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        loop {
            let status = connection.status(temp.path(), &native).unwrap();
            if status.status != "pending" {
                assert_eq!(status.status, "connected");
                assert_eq!(
                    status.account.as_ref().unwrap().email.as_deref(),
                    Some("spark@example.test")
                );
                assert!(!serde_json::to_string(&status)
                    .unwrap()
                    .contains("must-not-leak"));
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "login completion timed out"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
    assert_eq!(
        connection.status(temp.path(), &native).unwrap().status,
        "connected"
    );
    assert_eq!(
        fs::read_to_string(runtime_home.join("sessions/saved.jsonl")).unwrap(),
        "saved conversation"
    );
    assert_eq!(
        fs::read_to_string(runtime_home.join("auth.json")).unwrap(),
        "stale credentials"
    );
    assert_eq!(
        fs::read_to_string(temp.path().join("host/auth.json")).unwrap(),
        "host credentials"
    );
    let requests = read_jsonrpc_log(&log);
    assert!(requests
        .iter()
        .any(|request| request["method"] == "account/read"
            && request["params"]["refreshToken"] == true));
    assert!(!requests
        .iter()
        .any(|request| request["method"] == "account/logout"));
}

#[test]
fn codex_managed_login_handles_cancellation_decline_and_process_exit() {
    use spark_agent_adapter::codex_app_server::auth::{CodexConnection, CodexLoginMethod};
    use spark_common::agent_settings::NativeAgentSettings;
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let _home = EnvVarGuard::set("CODEX_HOME", temp.path().join("host"));
    let log = temp.path().join("rpc.jsonl");
    let _log = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_LOG", &log);
    let native = NativeAgentSettings {
        codex_binary: Some(fake_codex_app_server_bin().into()),
        codex_runtime_root: Some(temp.path().join("runtime").to_string_lossy().into_owned()),
        codex_seed_dir: Some(temp.path().join("seed").to_string_lossy().into_owned()),
        ..Default::default()
    };
    for mode in ["auth-pending", "auth-failure", "auth-exit"] {
        let _mode = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_MODE", mode);
        let mut connection = CodexConnection::default();
        connection
            .start_login(temp.path(), &native, CodexLoginMethod::Browser)
            .unwrap();
        if mode == "auth-pending" {
            // Duplicate clicks reuse the pending flow instead of competing for its callback port.
            connection
                .start_login(temp.path(), &native, CodexLoginMethod::Browser)
                .unwrap();
            assert_eq!(
                connection.status(temp.path(), &native).unwrap().status,
                "pending"
            );
            assert_eq!(connection.cancel_login().status, "disconnected");
            let requests = read_jsonrpc_log(&log);
            assert_eq!(
                requests
                    .iter()
                    .filter(|request| request["method"] == "account/login/start")
                    .count(),
                1
            );
            assert!(requests
                .iter()
                .any(|request| request["method"] == "account/login/cancel"));
        } else {
            let deadline = std::time::Instant::now() + Duration::from_secs(3);
            loop {
                let status = connection.status(temp.path(), &native).unwrap();
                if status.status != "pending" {
                    assert_eq!(status.status, "disconnected");
                    assert!(status.message.unwrap().contains(if mode == "auth-failure" {
                        "declined"
                    } else {
                        "exited"
                    }));
                    break;
                }
                assert!(std::time::Instant::now() < deadline);
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

#[test]
fn codex_auth_failure_during_resume_does_not_invalidate_the_saved_thread() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let _home = EnvVarGuard::set("CODEX_HOME", temp.path().join("host"));
    let _bin = EnvVarGuard::set("SPARK_CODEX_APP_SERVER_BIN", fake_codex_app_server_bin());
    let _runtime = EnvVarGuard::set("ATTRACTOR_CODEX_RUNTIME_ROOT", temp.path().join("runtime"));
    let _mode = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_MODE", "auth-resume-error");
    let request = AgentTurnRequest {
        conversation_id: "saved-conversation".into(),
        project_path: temp.path().to_string_lossy().into_owned(),
        prompt: "Continue".into(),
        history: vec![],
        provider: Some("codex".into()),
        model: Some("gpt-codex-test".into()),
        reasoning_effort: None,
        chat_mode: Some("agent".into()),
        metadata: BTreeMap::from([(
            "spark.runtime.codex_app_server.thread_id".into(),
            json!("saved-thread"),
        )]),
    };
    let error = CodexAppServerBackend::new()
        .run_agent_turn(request.clone())
        .unwrap_err();
    assert!(error.message.contains("Codex connection needs sign-in"));
    drop(_mode);
    let _mode = EnvVarGuard::set(
        "SPARK_FAKE_CODEX_APP_SERVER_MODE",
        "auth-resume-unauthorized",
    );
    let error = CodexAppServerBackend::new()
        .run_agent_turn(request.clone())
        .unwrap_err();
    assert!(error.message.contains("Codex connection needs sign-in"));
    drop(_mode);
    let _mode = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_MODE", "default");
    let resumed = CodexAppServerBackend::new()
        .run_agent_turn(request)
        .unwrap();
    assert!(resumed.thread_resume_failure.is_none());
    assert_eq!(resumed.final_assistant_text.as_deref(), Some("Ack"));
    let mut state = CodexAppServerTurnState::default();
    let events = process_codex_app_server_message(
        &json!({"method": "error", "params": {"error": {"message": "Your refresh token has expired. Please sign in again."}}}),
        &mut state,
    );
    assert_eq!(events[0].error_code.as_deref(), Some("codex_auth_required"));
    assert!(
        !spark_agent_adapter::codex_app_server::auth::requires_login(
            "Failed to refresh token: connection timed out"
        )
    );
}

#[test]
fn model_list_parses_across_payload_dialects() {
    use spark_agent_adapter::codex_models_from_list_result;

    // The shape the current codex app-server emits: data entries with
    // camelCase fields and object-shaped reasoning efforts.
    let parsed = codex_models_from_list_result(&serde_json::json!({
        "data": [
            {
                "id": "gpt-5.5",
                "displayName": "GPT-5.5",
                "isDefault": true,
                "defaultReasoningEffort": "Medium",
                "supportedReasoningEfforts": [
                    {"reasoningEffort": "Low", "description": "Fast"},
                    {"reasoningEffort": "Medium", "description": "Balanced"},
                    {"reasoningEffort": "xhigh", "description": "Max"},
                ],
            },
            {"model": "gpt-5.5-mini", "label": "GPT-5.5 Mini"},
        ],
    }));
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].id, "gpt-5.5");
    assert_eq!(parsed[0].display, "GPT-5.5");
    assert!(parsed[0].is_default);
    assert_eq!(
        parsed[0].supported_reasoning_efforts,
        vec!["low", "medium", "xhigh"]
    );
    assert_eq!(
        parsed[0].default_reasoning_effort.as_deref(),
        Some("medium")
    );
    assert_eq!(parsed[1].id, "gpt-5.5-mini");
    assert_eq!(parsed[1].display, "GPT-5.5 Mini");
    assert!(!parsed[1].is_default);
    assert!(parsed[1].supported_service_tiers.is_empty());

    // Service tiers: `priority` is Fast, Standard is implicit, unknown tiers
    // drop, and `serviceTiers` wins over `additionalSpeedTiers`.
    let parsed = codex_models_from_list_result(&serde_json::json!({
        "data": [
            {
                "id": "tiered",
                "serviceTiers": [
                    {"id": "standard"},
                    {"id": " Priority "},
                    {"id": "ultrafast"},
                    {"id": "fast"},
                    {"id": "turbo"},
                    {"id": "flex"},
                ],
                "additionalSpeedTiers": ["flex"],
            },
            {"id": "speed", "additionalSpeedTiers": ["fast", "ultrafast"]},
            {"id": "snake", "service_tiers": [{"id": "FLEX"}]},
        ],
    }));
    assert_eq!(
        parsed[0].supported_service_tiers,
        ["fast", "ultrafast", "flex"]
    );
    assert_eq!(parsed[1].supported_service_tiers, ["fast", "ultrafast"]);
    assert_eq!(parsed[2].supported_service_tiers, ["flex"]);

    // Snake_case under "models" with string efforts and nested reasoning.
    let parsed = codex_models_from_list_result(&serde_json::json!({
        "models": [{
            "name": "gpt-legacy",
            "display_name": "Legacy",
            "is_default": true,
            "reasoning": {"supported_efforts": ["low", "high"], "default": "high"},
        }],
    }));
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].id, "gpt-legacy");
    assert_eq!(parsed[0].supported_reasoning_efforts, vec!["low", "high"]);
    assert_eq!(parsed[0].default_reasoning_effort.as_deref(), Some("high"));

    assert!(codex_models_from_list_result(&serde_json::json!({})).is_empty());
}

#[test]
fn list_available_codex_models_queries_the_local_app_server() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let _bin_guard = EnvVarGuard::set("SPARK_CODEX_APP_SERVER_BIN", fake_codex_app_server_bin());
    let models = spark_agent_adapter::list_available_codex_models().expect("model list");
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].id, "gpt-codex-test");
    assert_eq!(models[0].display, "Codex Test");
    assert!(models[0].is_default);
    assert_eq!(models[0].supported_reasoning_efforts, vec!["medium"]);
    assert_eq!(
        models[0].default_reasoning_effort.as_deref(),
        Some("medium")
    );
}

#[test]
fn captured_native_configuration_controls_actual_codex_launch_and_runtime_home() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let _home = EnvVarGuard::set("HOME", temp.path());
    let _codex_home = EnvVarGuard::set("CODEX_HOME", temp.path().join("empty-codex-home"));
    let _binary = EnvVarGuard::set("SPARK_CODEX_APP_SERVER_BIN", "/missing/later-binary");
    let _runtime = EnvVarGuard::set(
        "ATTRACTOR_CODEX_RUNTIME_ROOT",
        temp.path().join("later-runtime"),
    );
    let captured = temp.path().join("captured-runtime");
    let request: AgentTurnRequest = serde_json::from_value(json!({
        "conversation_id": "captured-native", "project_path": temp.path(), "prompt": "Hello", "history": [], "provider": "codex", "model": "gpt-codex-test",
        "metadata": {"spark.execution.settings": {"configuration": {"agents": {"native": {
            "codex_binary": fake_codex_app_server_bin(), "codex_runtime_root": captured,
            "codex_seed_dir": temp.path().join("empty-seed"), "codex_jsonrpc_trace": false
        }}}}}
    })).unwrap();
    CodexAppServerBackend::new()
        .run_agent_turn(request)
        .unwrap();
    assert!(captured.join(".codex").is_dir());
    assert!(!temp.path().join("later-runtime").exists());
    let config = std::fs::read_to_string(captured.join(".codex/config.toml")).unwrap();
    assert!(config.contains("service_tier"));
    assert!(config
        .lines()
        .any(|line| line == "service_tier = \"default\""));
}

#[test]
fn workflow_native_tracing_uses_saved_settings_and_retains_captured_choice() {
    use spark_agent_adapter::{CodergenHandler, CodergenRequest, RustLlmCodergenBackend};
    use spark_common::debug::CODEX_JSONRPC_TRACE_FILE_NAME;
    use spark_common::paths::ProcessEnvironment;
    use spark_storage::settings::read_execution_configuration;

    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let _bin = EnvVarGuard::set("SPARK_CODEX_APP_SERVER_BIN", fake_codex_app_server_bin());
    let _mode = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_MODE", "default");
    let _runtime = EnvVarGuard::set("ATTRACTOR_CODEX_RUNTIME_ROOT", temp.path().join("runtime"));
    let _seed = EnvVarGuard::set("ATTRACTOR_CODEX_SEED_DIR", temp.path().join("empty-seed"));
    let _debug = EnvVarGuard::remove(ENV_SPARK_DEBUG_CODEX_JSONRPC);
    let config_dir = temp.path().join("config");
    fs::create_dir_all(&config_dir).unwrap();
    let core = config_dir.join("spark.toml");
    let capture = || read_execution_configuration(&config_dir, &ProcessEnvironment).unwrap();
    let graph = serde_json::from_value::<attractor_core::FlowDefinition>(json!({
        "schema_version": "1", "id": "trace", "title": "Trace",
        "nodes": {"task": {
            "kind": "agent_task",
            "config": {"kind": "agent_task", "prompt": "Say hello"},
            "execution": {"llm_provider": "codex", "llm_model": "gpt-codex-test"}
        }}
    }))
    .unwrap()
    .to_runtime_dot_graph();
    let execute = |name: &str,
                   configuration: &spark_common::settings::ExecutionConfiguration,
                   expected: bool| {
        let logs = temp.path().join(name);
        let request: CodergenRequest = serde_json::from_value(json!({
            "node_id": "task", "node": graph.nodes["task"], "graph": graph,
            "logs_root": logs, "project_path": temp.path(),
            "settings": {"provider": "codex", "model": "gpt-codex-test"},
            "metadata": {"spark.execution.settings": {"configuration": configuration}}
        }))
        .unwrap();
        let result = CodergenHandler::with_backend(RustLlmCodergenBackend::new())
            .execute(request)
            .expect("workflow native launch");
        assert_eq!(result.response_text, "Ack");
        let trace = logs.join("task").join(CODEX_JSONRPC_TRACE_FILE_NAME);
        assert_eq!(trace.exists(), expected, "{name}");
        if expected {
            let records: Vec<Value> = fs::read_to_string(trace)
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            assert!(records
                .iter()
                .any(|record| record["direction"] == "outgoing"));
            assert!(records
                .iter()
                .any(|record| record["direction"] == "incoming"));
        }
    };

    execute("default-disabled", &capture(), false);
    fs::write(&core, "[agents.native]\ncodex_jsonrpc_trace = true\n").unwrap();
    let enabled = capture();
    execute("saved-enabled", &enabled, true);
    fs::write(&core, "[agents.native]\ncodex_jsonrpc_trace = false\n").unwrap();
    let disabled = capture();
    execute("active-enabled", &enabled, true);
    execute("new-disabled", &disabled, false);
    fs::write(&core, "[agents.native]\ncodex_jsonrpc_trace = true\n").unwrap();
    let _off = EnvVarGuard::set(ENV_SPARK_DEBUG_CODEX_JSONRPC, "0");
    execute("environment-disabled", &capture(), false);
    drop(_off);
    fs::write(&core, "[agents.native]\ncodex_jsonrpc_trace = false\n").unwrap();
    let _on = EnvVarGuard::set(ENV_SPARK_DEBUG_CODEX_JSONRPC, "1");
    execute("environment-enabled", &capture(), true);
    execute("active-disabled", &disabled, false);
}

/// `UserInput` text and localImage variants from the installed Codex
/// app-server schema (`codex app-server generate-json-schema`, 0.160).
const USER_INPUT_SCHEMA: &str = r#"{
  "$schema": "http://json-schema.org/draft-07/schema#",
  "oneOf": [
    {
      "type": "object",
      "required": ["text", "type"],
      "properties": {
        "type": {"enum": ["text"]},
        "text": {"type": "string"},
        "text_elements": {"type": "array"}
      },
      "additionalProperties": false
    },
    {
      "type": "object",
      "required": ["path", "type"],
      "properties": {
        "type": {"enum": ["localImage"]},
        "path": {"type": "string"},
        "detail": true
      },
      "additionalProperties": false
    }
  ]
}"#;

fn test_attachment(
    dir: &std::path::Path,
    name: &str,
    media_type: &str,
    bytes: &[u8],
) -> AgentAttachment {
    let path = dir.join(name);
    fs::write(&path, bytes).expect("attachment bytes");
    AgentAttachment {
        id: format!("att-{name}"),
        filename: name.to_string(),
        media_type: media_type.to_string(),
        size_bytes: bytes.len() as u64,
        path: path.to_string_lossy().to_string(),
    }
}

#[test]
fn turn_input_sends_images_as_local_images_and_other_files_as_references() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let log_path = temp.path().join("codex-rpc.jsonl");
    let _bin_guard = EnvVarGuard::set("SPARK_CODEX_APP_SERVER_BIN", fake_codex_app_server_bin());
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_MODE", "default");
    let _log_guard = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_LOG", log_path.as_os_str());
    let _runtime_guard = EnvVarGuard::set(
        "ATTRACTOR_CODEX_RUNTIME_ROOT",
        temp.path().join("codex-runtime"),
    );
    let screenshot = test_attachment(temp.path(), "shot.png", "image/png", b"\x89PNG\r\n\x1a\n");
    let photo = test_attachment(temp.path(), "photo.jpg", "image/jpeg", &[0xFF, 0xD8, 0xFF]);
    let notes = test_attachment(temp.path(), "notes.txt", "text/plain", b"notes");
    let earlier = test_attachment(temp.path(), "old.pdf", "application/pdf", b"%PDF-1.4");
    let mut earlier_turn = UserTurn::new("Earlier message");
    earlier_turn.attachments = vec![earlier.clone()];
    let mut request = AgentTurnRequest {
        conversation_id: "conversation-attachments".to_string(),
        project_path: temp.path().to_string_lossy().to_string(),
        prompt: "Compare these".to_string(),
        history: vec![HistoryTurn::User(earlier_turn)],
        provider: Some("codex".to_string()),
        model: Some("gpt-codex-test".to_string()),
        reasoning_effort: None,
        chat_mode: None,
        metadata: BTreeMap::from([(
            AGENT_ATTACHMENTS_METADATA_KEY.to_string(),
            json!([screenshot, photo, notes]),
        )]),
    };
    CodexAppServerBackend::new()
        .run_agent_turn(request.clone())
        .expect("fresh thread");
    request.metadata.insert(
        "spark.runtime.codex_app_server.thread_id".to_string(),
        json!("thread-test"),
    );
    CodexAppServerBackend::new()
        .run_agent_turn(request.clone())
        .expect("resumed thread");
    request.metadata.clear();
    request.history.clear();
    request.prompt = "Plain text".to_string();
    CodexAppServerBackend::new()
        .run_agent_turn(request)
        .expect("text-only turn");

    let inputs = read_jsonrpc_log(&log_path)
        .into_iter()
        .filter(|message| message["method"] == json!("turn/start"))
        .map(|message| message["params"]["input"].clone())
        .collect::<Vec<_>>();
    assert_eq!(inputs.len(), 3);
    for item in inputs
        .iter()
        .flat_map(|input| input.as_array().expect("input"))
    {
        assert_schema_valid(USER_INPUT_SCHEMA, item);
    }
    let fresh = inputs[0].as_array().expect("fresh input");
    assert_eq!(fresh.len(), 3);
    let text = fresh[0]["text"].as_str().expect("text item");
    assert!(text.starts_with("Compare these\n\nAttached files"));
    assert!(text.contains(&format!("notes.txt (text/plain, 5 bytes): {}", notes.path)));
    assert!(text.contains("Files attached earlier in this conversation"));
    assert!(text.contains(&earlier.path));
    assert!(!text.contains("shot.png"));
    assert_eq!(
        fresh[1],
        json!({"type": "localImage", "path": screenshot.path})
    );
    assert_eq!(fresh[2], json!({"type": "localImage", "path": photo.path}));
    // A resumed thread already holds earlier turns.
    let resumed_text = inputs[1][0]["text"].as_str().expect("resumed text");
    assert!(resumed_text.contains(&notes.path));
    assert!(!resumed_text.contains("earlier"));
    assert_eq!(inputs[2], json!([{"type": "text", "text": "Plain text"}]));
}

#[test]
fn app_server_collab_agent_calls_become_subagent_tool_calls() {
    let mut state = CodexAppServerTurnState::default();
    let item = |status: &str, states: Value| {
        json!({"id": "collab-1", "type": "collabAgentToolCall", "tool": "spawnAgent",
            "prompt": "Find the config loader.", "model": "gpt-5.5", "status": status,
            "senderThreadId": "thread-parent", "receiverThreadIds": ["thread-child"], "agentsStates": states})
    };
    let events = [
        json!({"method": "item/started", "params": {"threadId": "thread-parent", "turnId": "turn-1", "item": item("inProgress", json!({}))}}),
        // A completed spawn only launched its agent, which runs on.
        json!({"method": "item/completed", "params": {"threadId": "thread-parent", "turnId": "turn-1",
            "item": item("completed", json!({"thread-child": {"status": "pendingInit", "message": null}}))}}),
    ]
    .iter()
    .flat_map(|message| process_codex_app_server_message(message, &mut state))
    .collect::<Vec<_>>();

    let kinds = events
        .iter()
        .map(|event| event.kind.clone())
        .collect::<Vec<_>>();
    assert_eq!(
        kinds,
        [
            TurnStreamEventKind::ToolCallStarted,
            TurnStreamEventKind::ToolCallUpdated
        ]
    );
    for (event, status) in events.iter().zip(["running", "running"]) {
        let call = event.tool_call.as_ref().unwrap();
        // The call is its agent thread's, whatever reports it.
        assert_eq!(call["id"], "thread-child");
        assert_eq!(call["kind"], "subagent");
        assert_eq!(call["title"], "Spawn agent");
        assert_eq!(call["prompt"], "Find the config loader.");
        assert_eq!(call["model"], "gpt-5.5");
        assert_eq!(call["status"], status);
        assert_eq!(event.source.item_id.as_deref(), Some("collab-1"));
        // No child agent has replied yet.
        assert!(call.get("output").is_none());
    }

    // A spawn ends its agent's call only when its agent state is terminal,
    // or it failed itself.
    // That holds whether or not the agent's started activity came first.
    let ended = |status: &str, states: Value, after_activity: bool| {
        let mut state = CodexAppServerTurnState::default();
        let on = |item: Value| {
            json!({"method": "item/completed", "params": {"threadId": "thread-parent",
                "turnId": "turn-1", "item": item}})
        };
        if after_activity {
            process_codex_app_server_message(
                &on(
                    json!({"id": "act-1", "type": "subAgentActivity", "kind": "started",
                    "agentThreadId": "thread-child", "agentPath": "/root/finder"}),
                ),
                &mut state,
            );
        }
        let event = process_codex_app_server_message(&on(item(status, states)), &mut state)
            .pop()
            .unwrap();
        (event.kind, event.tool_call.unwrap()["status"].clone())
    };
    for after_activity in [false, true] {
        assert_eq!(
            ended(
                "completed",
                json!({"thread-child": {"status": "completed", "message": "Found it."}}),
                after_activity
            ),
            (TurnStreamEventKind::ToolCallCompleted, json!("completed"))
        );
        assert_eq!(
            ended(
                "completed",
                json!({"thread-child": {"status": "errored"}}),
                after_activity
            ),
            (TurnStreamEventKind::ToolCallFailed, json!("failed"))
        );
        assert_eq!(
            ended("failed", json!({}), after_activity),
            (TurnStreamEventKind::ToolCallFailed, json!("failed"))
        );
        assert_eq!(
            ended("completed", json!({}), after_activity),
            (TurnStreamEventKind::ToolCallUpdated, json!("running"))
        );
    }
}

#[test]
fn app_server_collab_agent_states_become_the_subagent_reply() {
    let tool_call = |states: Value| {
        let mut state = CodexAppServerTurnState::default();
        let message = json!({"method": "item/completed", "params": {"threadId": "thread-parent", "turnId": "turn-1",
            "item": {"id": "collab-2", "type": "collabAgentToolCall", "tool": "wait", "status": "completed",
                "senderThreadId": "thread-parent", "receiverThreadIds": ["thread-a", "thread-b"], "model": null, "agentsStates": states}}});
        process_codex_app_server_message(&message, &mut state)
            .into_iter()
            .find_map(|event| event.tool_call)
            .expect("collab call")
    };

    // A reply keeps its Markdown as sent, such as an indented code block;
    // a null model is absent.
    let reply = "    fn load() {}\n\nIn src/config.rs.";
    let one = tool_call(json!({"thread-a": {"status": "completed", "message": reply}}));
    assert_eq!(one["title"], "Wait for agents");
    assert_eq!(one["summary"], "thread-a: completed");
    assert_eq!(one["output"], reply);
    assert!(one.get("model").is_none(), "{one}");

    let two = tool_call(json!({
        "thread-a": {"status": "completed", "message": "Loader in src/config.rs."},
        "thread-b": {"status": "errored", "message": "Timed out."},
        "thread-c": {"status": "running", "message": null},
    }));
    assert_eq!(
        two["summary"],
        "thread-a: completed, thread-b: errored, thread-c: running"
    );
    assert_eq!(
        two["output"],
        "### thread-a (completed)\n\nLoader in src/config.rs.\n\n### thread-b (errored)\n\nTimed out."
    );
    // Of several agents, a lone reply still names its agent.
    let lone = tool_call(json!({
        "thread-a": {"status": "completed", "message": "Loader in src/config.rs."},
        "thread-b": {"status": "running", "message": null},
    }));
    assert_eq!(
        lone["output"],
        "### thread-a (completed)\n\nLoader in src/config.rs."
    );
    // Waiting is not a subagent of its own.
    assert_eq!(lone["kind"], "dynamic_tool");
}

#[test]
fn app_server_subagent_activity_is_one_subagent_call_and_collab_waits_are_not() {
    let mut state = CodexAppServerTurnState::default();
    let item = |method: &str, item: Value| json!({"method": method, "params": {"threadId": "thread-parent", "turnId": "turn-1", "item": item}});
    let messages = [
        item(
            "item/completed",
            json!({"id": "act-1", "type": "subAgentActivity", "kind": "started",
            "agent_thread_id": "thread-review", "agent_path": "/root/frontend_review",
            "model": "gpt-5.5", "reasoning_effort": "high"}),
        ),
        item(
            "item/completed",
            json!({"id": "act-2", "type": "SubAgentActivity", "kind": "interacted",
            "agentThreadId": "thread-review", "agentPath": "/root/frontend_review"}),
        ),
        // A bare wait on no known agent is a plain call.
        item(
            "item/completed",
            json!({"id": "wait-0", "type": "collabAgentToolCall", "tool": "wait",
            "status": "completed", "agentsStates": {}}),
        ),
        // A wait's reply reaches the subagent it came from.
        item(
            "item/completed",
            json!({"id": "wait-1", "type": "collabAgentToolCall", "tool": "wait",
            "status": "completed", "agents_states": {"thread-review": {"status": "completed", "message": "Looks fine."}}}),
        ),
        item(
            "item/completed",
            json!({"id": "close-1", "type": "collabAgentToolCall", "tool": "closeAgent",
            "status": "completed", "agentsStates": {}}),
        ),
        item(
            "item/completed",
            json!({"id": "act-3", "type": "subAgentActivity", "kind": "completed",
            "agentThreadId": "thread-review", "agentPath": "/root/frontend_review"}),
        ),
        // Interacting after completion must keep the last known status rather than reopening it.
        item(
            "item/started",
            json!({"id": "act-4", "type": "subAgentActivity", "kind": "interacted",
            "agentThreadId": "thread-review", "agentPath": "/root/frontend_review"}),
        ),
        // Interruption is terminal, whether reported by subAgentActivity or agentsStates.
        item(
            "item/completed",
            json!({"id": "act-5", "type": "subAgentActivity", "kind": "interrupted",
            "agentThreadId": "thread-review", "agentPath": "/root/frontend_review"}),
        ),
        item(
            "item/completed",
            json!({"id": "act-6", "type": "subAgentActivity", "kind": "started",
            "agentThreadId": "thread-stopped", "agentPath": "/root/backend_review"}),
        ),
        item(
            "item/completed",
            json!({"id": "wait-2", "type": "collabAgentToolCall", "tool": "wait",
            "status": "completed", "agentsStates": {"thread-stopped": {"status": "interrupted", "message": "Stopped early."}}}),
        ),
    ];
    let calls = messages
        .iter()
        .flat_map(|message| process_codex_app_server_message(message, &mut state))
        .filter_map(|event| Some((event.kind, event.tool_call?)))
        .collect::<Vec<_>>();

    let subagent = calls
        .iter()
        .filter(|(_, call)| call["kind"] == "subagent" && call["id"] == "thread-review")
        .collect::<Vec<_>>();
    assert_eq!(
        subagent
            .iter()
            .map(|(kind, call)| (kind.clone(), call["status"].as_str().unwrap()))
            .collect::<Vec<_>>(),
        [
            (TurnStreamEventKind::ToolCallUpdated, "running"),
            (TurnStreamEventKind::ToolCallUpdated, "running"),
            (TurnStreamEventKind::ToolCallCompleted, "completed"),
            (TurnStreamEventKind::ToolCallCompleted, "completed"),
            (TurnStreamEventKind::ToolCallCompleted, "completed"),
            (TurnStreamEventKind::ToolCallFailed, "failed"),
        ]
    );
    for (_, call) in &subagent {
        assert_eq!(call["id"], "thread-review");
        assert_eq!(call["title"], "frontend_review");
        assert_eq!(call["model"], "gpt-5.5");
        assert_eq!(call["reasoning_effort"], "high");
    }
    assert_eq!(subagent[2].1["output"], "Looks fine.");
    assert_eq!(subagent[3].1["output"], "Looks fine.");

    let stopped = calls
        .iter()
        .filter(|(_, call)| call["kind"] == "subagent" && call["id"] == "thread-stopped")
        .map(|(kind, call)| (kind.clone(), call["status"].as_str().unwrap()))
        .collect::<Vec<_>>();
    assert_eq!(
        stopped,
        [
            (TurnStreamEventKind::ToolCallUpdated, "running"),
            (TurnStreamEventKind::ToolCallFailed, "failed"),
        ]
    );

    let plain = calls
        .iter()
        .filter(|(_, call)| call["kind"] != "subagent")
        .map(|(_, call)| (call["id"].as_str().unwrap(), call["kind"].as_str().unwrap()))
        .collect::<Vec<_>>();
    assert_eq!(
        plain,
        [
            ("wait-0", "dynamic_tool"),
            ("wait-1", "dynamic_tool"),
            ("close-1", "dynamic_tool"),
            ("wait-2", "dynamic_tool"),
        ]
    );
}

/// A spawn and its agent's activities are one call keyed by the agent
/// thread, in either order; the activity's name and status stand.
#[test]
fn app_server_spawn_and_activity_are_one_subagent_call_in_either_order() {
    let item = |method: &str, item: Value| json!({"method": method, "params": {"threadId": "thread-parent", "turnId": "turn-1", "item": item}});
    let spawn = |status: &str, receivers: Value| {
        json!({"id": "collab-1", "type": "collabAgentToolCall", "tool": "spawnAgent", "status": status,
            "prompt": "Review the frontend.", "model": "gpt-5.5", "receiverThreadIds": receivers, "agentsStates": {}})
    };
    let activity = json!({"id": "act-1", "type": "subAgentActivity", "kind": "started",
        "agentThreadId": "thread-x", "agentPath": "/root/frontend_review"});
    let orders = [
        // The spawn starts before its thread exists; the activity comes
        // before the spawn completes.
        vec![
            item("item/started", spawn("inProgress", json!([]))),
            item("item/completed", activity.clone()),
            item("item/completed", spawn("completed", json!(["thread-x"]))),
        ],
        // The spawn names its thread from the start.
        vec![
            item("item/started", spawn("inProgress", json!(["thread-x"]))),
            item("item/completed", activity.clone()),
            item("item/completed", spawn("completed", json!(["thread-x"]))),
        ],
    ];
    for messages in orders {
        let mut state = CodexAppServerTurnState::default();
        let calls = messages
            .iter()
            .flat_map(|message| process_codex_app_server_message(message, &mut state))
            .filter_map(|event| event.tool_call)
            .collect::<Vec<_>>();
        assert!(
            calls.iter().all(|call| call["id"] == "thread-x"),
            "{calls:?}"
        );
        let last = calls.last().unwrap();
        assert_eq!(last["kind"], "subagent");
        assert_eq!(last["title"], "frontend_review");
        assert_eq!(last["status"], "running");
        assert_eq!(last["prompt"], "Review the frontend.");
        assert_eq!(last["model"], "gpt-5.5");
    }
}

#[test]
fn app_server_stale_spawn_or_start_activity_does_not_reopen_terminal_subagent() {
    let item = |method: &str, item: Value| json!({"method": method, "params": {"threadId": "thread-parent", "turnId": "turn-1", "item": item}});
    let spawn = |agents_states: Value| {
        json!({"id": "collab-1", "type": "collabAgentToolCall", "tool": "spawnAgent", "status": "completed",
            "prompt": "Review.", "receiverThreadIds": ["thread-x"], "agentsStates": agents_states})
    };
    let wait = |status: &str| {
        json!({"id": "wait-1", "type": "collabAgentToolCall", "tool": "wait", "status": "completed",
            "agentsStates": {"thread-x": {"status": status, "message": "Done."}}})
    };
    let started = json!({"id": "act-1", "type": "subAgentActivity", "kind": "started",
        "agentThreadId": "thread-x", "agentPath": "/root/reviewer"});

    let cases: [(&str, Vec<Value>, &str); 3] = [
        (
            "late empty spawn after wait completed",
            vec![
                item("item/started", started.clone()),
                item("item/completed", wait("completed")),
                item("item/completed", spawn(json!({}))),
            ],
            "completed",
        ),
        (
            "late pendingInit spawn after wait failed",
            vec![
                item("item/started", started.clone()),
                item("item/completed", wait("errored")),
                item(
                    "item/completed",
                    spawn(json!({"thread-x": {"status": "pendingInit", "message": null}})),
                ),
            ],
            "failed",
        ),
        (
            "late started activity after completed spawn",
            vec![
                item(
                    "item/completed",
                    spawn(json!({"thread-x": {"status": "completed", "message": "Done."}})),
                ),
                item("item/completed", started),
            ],
            "completed",
        ),
    ];

    for (label, messages, expected_status) in cases {
        let mut state = CodexAppServerTurnState::default();
        let last = messages
            .iter()
            .flat_map(|message| process_codex_app_server_message(message, &mut state))
            .filter_map(|event| event.tool_call)
            .filter(|call| call["kind"] == "subagent" && call["id"] == "thread-x")
            .last()
            .unwrap_or_else(|| panic!("missing subagent call for {label}"));
        assert_eq!(last["status"], expected_status, "{label}");
    }
}

/// One agent turn of the fake app-server replaying `messages` on thread
/// `thread-test`, turn `turn-test`, before it answers "Ack".
fn run_fixture_turn(messages: &[Value]) -> AgentTurnOutput {
    run_fixture_turn_in("tool-calls", messages)
}

/// One agent turn of the fake app-server in `mode` replaying `messages`.
fn run_fixture_turn_in(mode: &str, messages: &[Value]) -> AgentTurnOutput {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let fixture = temp.path().join("fixture.jsonl");
    fs::write(
        &fixture,
        messages
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();
    let _bin_guard = EnvVarGuard::set("SPARK_CODEX_APP_SERVER_BIN", fake_codex_app_server_bin());
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_MODE", mode);
    let _trace_guard = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_TOOL_TRACE", &fixture);
    let _runtime_guard = EnvVarGuard::set(
        "ATTRACTOR_CODEX_RUNTIME_ROOT",
        temp.path().join("codex-runtime"),
    );
    CodexAppServerBackend::new()
        .run_agent_turn(AgentTurnRequest {
            conversation_id: "conversation-fixture".to_string(),
            project_path: temp.path().to_string_lossy().into_owned(),
            prompt: "Review it".to_string(),
            history: Vec::new(),
            provider: Some("codex".to_string()),
            model: Some("gpt-codex-test".to_string()),
            reasoning_effort: None,
            chat_mode: Some("agent".to_string()),
            metadata: BTreeMap::new(),
        })
        .expect("fixture turn")
}

#[test]
fn app_server_subagent_thread_items_nest_under_its_call_without_ending_the_turn() {
    let parent = |method: &str, item: Value| json!({"method": method, "params": {"threadId": "thread-test", "turnId": "turn-test", "item": item}});
    let child = |method: &str, params: Value| {
        let mut params = params;
        params["threadId"] = json!("thread-child");
        params["turnId"] = json!("turn-child");
        json!({"method": method, "params": params})
    };
    let messages = [
        // The subagent's thread reports before its parent says it started.
        child(
            "item/started",
            json!({"item": {"id": "child-prompt", "type": "userMessage",
            "content": [{"type": "text", "text": "Review the frontend."}]}}),
        ),
        child(
            "item/agentMessage/delta",
            json!({"itemId": "child-msg", "delta": "Frontend "}),
        ),
        child(
            "item/started",
            json!({"item": {"id": "child-cmd", "type": "commandExecution", "command": "npm test", "status": "inProgress"}}),
        ),
        parent(
            "item/started",
            json!({"id": "act-1", "type": "subAgentActivity", "kind": "started",
            "agentThreadId": "thread-child", "agentPath": "/root/frontend_review", "model": "gpt-5.5"}),
        ),
        child(
            "item/completed",
            json!({"item": {"id": "child-cmd", "type": "commandExecution", "command": "npm test",
            "status": "completed", "aggregatedOutput": "ok"}}),
        ),
        child(
            "item/completed",
            json!({"item": {"id": "child-msg", "type": "agentMessage", "text": "Frontend looks fine.", "phase": "final_answer"}}),
        ),
        // The subagent's own turn ending, even failed, does not end the turn.
        json!({"method": "turn/completed", "params": {"threadId": "thread-child", "turn": {"id": "turn-child", "status": "failed"}}}),
        json!({"method": "error", "params": {"threadId": "thread-child", "turnId": "turn-child", "message": "child broke"}}),
        parent(
            "item/completed",
            json!({"id": "parent-note", "type": "agentMessage", "text": "Review is back.", "phase": "commentary"}),
        ),
        parent(
            "item/completed",
            json!({"id": "act-2", "type": "subAgentActivity", "kind": "completed",
            "agentThreadId": "thread-child", "agentPath": "/root/frontend_review"}),
        ),
        // An unknown thread's output is not the turn's.
        json!({"method": "item/agentMessage/delta", "params": {"threadId": "thread-other", "turnId": "turn-other", "itemId": "other", "delta": "Stray."}}),
    ];
    let output = run_fixture_turn(&messages);

    assert_eq!(output.final_assistant_text.as_deref(), Some("Ack"));
    // Every event stays the turn's own thread and turn.
    assert!(output.events.iter().all(|event| {
        event.source.app_thread_id.as_deref() == Some("thread-test")
            && event.source.app_turn_id.as_deref() == Some("turn-test")
    }));
    let calls = |id: &str| {
        output
            .events
            .iter()
            .filter_map(|event| event.tool_call.as_ref())
            .filter(|call| call["id"] == id)
            .collect::<Vec<_>>()
    };
    let subagent = calls("thread-child");
    // Its thread's prompt fills the call once the call is known.
    assert_eq!(
        subagent
            .iter()
            .map(|call| (call["status"].as_str().unwrap(), call["prompt"].as_str()))
            .collect::<Vec<_>>(),
        [
            ("running", None),
            ("running", Some("Review the frontend.")),
            ("completed", Some("Review the frontend."))
        ]
    );
    assert!(subagent
        .iter()
        .all(|call| call["title"] == "frontend_review" && call["model"] == "gpt-5.5"));
    // The turn ran on after the subagent's turn ended.
    assert!(output.events.iter().any(|event| {
        event.source.parent_call_id.is_none()
            && event.content_delta.as_deref() == Some("Review is back.")
    }));
    let command = calls("child-cmd");
    assert_eq!(command.len(), 2);
    assert!(command
        .iter()
        .all(|call| call["parent_call_id"] == "thread-child"));
    let child_text = output
        .events
        .iter()
        .filter(|event| event.channel == Some(TurnStreamChannel::Assistant))
        .filter(|event| event.source.parent_call_id.as_deref() == Some("thread-child"))
        .map(|event| (event.kind.clone(), event.content_delta.clone().unwrap()))
        .collect::<Vec<_>>();
    assert_eq!(
        child_text,
        [
            (TurnStreamEventKind::ContentDelta, "Frontend ".to_string()),
            (
                TurnStreamEventKind::ContentCompleted,
                "Frontend looks fine.".to_string()
            ),
        ]
    );
    assert!(!output.events.iter().any(|event| {
        event.content_delta.as_deref() == Some("Stray.")
            || event.error.as_deref() == Some("child broke")
    }));
}

/// A subagent's own subagents nest under the thread that started them, at
/// any depth, with their tools and replies, even when their thread reports
/// before its parent names it.
#[test]
fn app_server_nested_subagents_nest_under_the_thread_that_started_them() {
    let on = |thread: &str, method: &str, params: Value| {
        let mut params = params;
        params["threadId"] = json!(thread);
        params["turnId"] = json!(thread.replace("thread", "turn"));
        json!({"method": method, "params": params})
    };
    let activity = |id: &str, kind: &str, thread: &str, path: &str| {
        json!({"item": {"id": id, "type": "subAgentActivity", "kind": kind,
            "agentThreadId": thread, "agentPath": path}})
    };
    let command = |status: &str| {
        json!({"item": {"id": "grand-cmd", "type": "commandExecution", "command": "npm run lint:css",
            "status": status, "aggregatedOutput": "ok"}})
    };
    let reply = |id: &str, text: &str| json!({"item": {"id": id, "type": "agentMessage", "text": text, "phase": "final_answer"}});
    let messages = [
        on(
            "thread-test",
            "item/started",
            activity("act-1", "started", "thread-child", "/root/frontend_review"),
        ),
        // The grandchild reports before its parent names it.
        on("thread-grand", "item/started", command("inProgress")),
        on(
            "thread-child",
            "item/started",
            activity(
                "act-2",
                "started",
                "thread-grand",
                "/root/frontend_review/css",
            ),
        ),
        // The grandchild's prompt fills its call under the child.
        on(
            "thread-grand",
            "item/started",
            json!({"item": {"id": "grand-prompt", "type": "userMessage",
                "content": [{"type": "text", "text": "Check the CSS."}]}}),
        ),
        // A subagent messaging the turn's thread or an ancestor is not a
        // subagent of its own.
        on(
            "thread-child",
            "item/completed",
            activity("act-root", "interacted", "thread-test", "/root"),
        ),
        on(
            "thread-grand",
            "item/completed",
            activity(
                "act-up",
                "interacted",
                "thread-child",
                "/root/frontend_review",
            ),
        ),
        // So is one naming a thread no one has named, by the root's or an
        // ancestor's path.
        on(
            "thread-child",
            "item/completed",
            activity(
                "act-root-path",
                "interacted",
                "thread-unnamed-root",
                "/root",
            ),
        ),
        on(
            "thread-grand",
            "item/completed",
            activity(
                "act-up-path",
                "interacted",
                "thread-unnamed-parent",
                "/root/frontend_review",
            ),
        ),
        on("thread-grand", "item/completed", command("completed")),
        on(
            "thread-grand",
            "item/started",
            activity(
                "act-3",
                "started",
                "thread-deep",
                "/root/frontend_review/css/colors",
            ),
        ),
        on(
            "thread-deep",
            "item/completed",
            reply("deep-msg", "Colors fine."),
        ),
        on(
            "thread-grand",
            "item/completed",
            reply("grand-msg", "CSS fine."),
        ),
        on(
            "thread-child",
            "item/completed",
            activity(
                "act-4",
                "completed",
                "thread-grand",
                "/root/frontend_review/css",
            ),
        ),
        on(
            "thread-test",
            "item/completed",
            activity(
                "act-5",
                "completed",
                "thread-child",
                "/root/frontend_review",
            ),
        ),
    ];
    let output = run_fixture_turn(&messages);

    assert_eq!(output.final_assistant_text.as_deref(), Some("Ack"));
    assert!(output.events.iter().all(|event| {
        event.source.app_thread_id.as_deref() == Some("thread-test")
            && event.source.app_turn_id.as_deref() == Some("turn-test")
    }));
    // Each call's events, as (status, its parent on the event and the call).
    let calls = |id: &str| {
        output
            .events
            .iter()
            .filter(|event| {
                event
                    .tool_call
                    .as_ref()
                    .is_some_and(|call| call["id"] == id)
            })
            .map(|event| {
                let call = event.tool_call.as_ref().unwrap();
                assert_eq!(
                    event.source.parent_call_id.as_deref(),
                    call["parent_call_id"].as_str()
                );
                (
                    call["status"].as_str().unwrap().to_string(),
                    call["parent_call_id"].as_str().map(str::to_string),
                )
            })
            .collect::<Vec<_>>()
    };
    let under = |parent: &str, statuses: &[&str]| {
        statuses
            .iter()
            .map(|status| (status.to_string(), Some(parent.to_string())))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        calls("thread-child"),
        [
            ("running".to_string(), None),
            ("completed".to_string(), None)
        ]
    );
    assert_eq!(
        calls("thread-grand"),
        under("thread-child", &["running", "running", "completed"])
    );
    assert!(calls("thread-test").is_empty());
    assert!(calls("thread-unnamed-root").is_empty());
    assert!(calls("thread-unnamed-parent").is_empty());
    assert!(!output.events.iter().any(|event| event
        .tool_call
        .as_ref()
        .is_some_and(|call| call["title"] == "root")));
    assert_eq!(
        calls("grand-cmd"),
        under("thread-grand", &["running", "completed"])
    );
    assert_eq!(calls("thread-deep"), under("thread-grand", &["running"]));
    let grand = output
        .events
        .iter()
        .find_map(|event| {
            event
                .tool_call
                .as_ref()
                .filter(|call| call["id"] == "thread-grand")
        })
        .unwrap();
    assert_eq!(grand["title"], "css");
    assert!(output
        .events
        .iter()
        .any(|event| event.tool_call.as_ref().is_some_and(
            |call| call["id"] == "thread-grand" && call["prompt"] == "Check the CSS."
        )));
    let replies = output
        .events
        .iter()
        .filter(|event| event.kind == TurnStreamEventKind::ContentCompleted)
        .filter_map(|event| {
            Some((
                event.source.parent_call_id.as_deref()?,
                event.content_delta.as_deref()?,
            ))
        })
        .collect::<Vec<_>>();
    assert_eq!(
        replies,
        [
            ("thread-deep", "Colors fine."),
            ("thread-grand", "CSS fine.")
        ]
    );
}

#[test]
fn codex_usage_reads_each_plan_limit_window() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let _home = EnvVarGuard::set("CODEX_HOME", temp.path().join("host"));
    let _mode = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_MODE", "default");
    let native = spark_common::agent_settings::NativeAgentSettings {
        codex_binary: Some(fake_codex_app_server_bin().into()),
        codex_runtime_root: Some(temp.path().join("runtime").to_string_lossy().into_owned()),
        codex_seed_dir: Some(temp.path().join("seed").to_string_lossy().into_owned()),
        ..Default::default()
    };
    let windows =
        spark_agent_adapter::codex_app_server::auth::read_usage(temp.path(), &native).unwrap();
    assert_eq!(
        windows,
        vec![
            spark_agent_adapter::UsageWindow {
                label: "5-hour".into(),
                used_percent: 41.0,
                resets_at: Some("2026-11-27T13:04:25Z".into()),
            },
            spark_agent_adapter::UsageWindow {
                label: "Weekly".into(),
                used_percent: 1.0,
                resets_at: None,
            },
        ]
    );
}

#[test]
fn app_server_mcp_dynamic_web_search_and_image_items_are_dynamic_tool_calls() {
    let item = |method: &str, item: Value| json!({"method": method, "params": {"threadId": "thread-test", "turnId": "turn-test", "item": item}});
    let mut state = CodexAppServerTurnState::default();
    let events = [
        item("item/started", json!({"type": "mcpToolCall", "id": "mcp-1", "server": "docs", "tool": "search", "status": "inProgress", "arguments": {"q": "x"}})),
        item("item/completed", json!({"type": "mcpToolCall", "id": "mcp-1", "server": "docs", "tool": "search", "status": "completed",
            "result": {"content": [{"type": "text", "text": "Found it."}], "structuredContent": null}, "error": null})),
        item("item/completed", json!({"type": "mcpToolCall", "id": "mcp-2", "server": "docs", "tool": "fetch", "status": "failed",
            "result": null, "error": {"message": "server unavailable"}})),
        item("item/completed", json!({"type": "dynamicToolCall", "id": "dyn-1", "tool": "lookup", "status": "completed", "success": true,
            "contentItems": [{"type": "inputText", "text": "42"}]})),
        item("item/completed", json!({"type": "dynamicToolCall", "id": "dyn-2", "tool": "lookup", "status": "completed", "success": false,
            "contentItems": null})),
        item("item/started", json!({"type": "webSearch", "id": "web-1", "query": ""})),
        item("item/completed", json!({"type": "webSearch", "id": "web-1", "query": "rust lazylock",
            "action": {"type": "search", "query": "rust lazylock"}})),
        item("item/completed", json!({"type": "webSearch", "id": "web-2", "query": "",
            "action": {"type": "openPage", "url": "https://example.test/doc"}})),
        item("item/completed", json!({"type": "imageView", "id": "img-1", "path": "/tmp/shot.png"})),
    ]
    .iter()
    .flat_map(|message| process_codex_app_server_message(message, &mut state))
    .collect::<Vec<_>>();
    let calls = events
        .iter()
        .map(|event| {
            (
                event.kind.clone(),
                event.tool_call.clone().expect("tool call"),
            )
        })
        .collect::<Vec<_>>();
    let call = |index: usize| &calls[index].1;
    assert!(calls.iter().all(|(_, call)| call["kind"] == "dynamic_tool"));

    assert_eq!(calls[0].0, TurnStreamEventKind::ToolCallStarted);
    assert_eq!(call(0)["status"], "running");
    assert_eq!(call(0)["title"], "docs: search");
    assert_eq!(calls[1].0, TurnStreamEventKind::ToolCallCompleted);
    assert_eq!(call(1)["output"], "Found it.");
    assert_eq!(calls[2].0, TurnStreamEventKind::ToolCallFailed);
    assert_eq!(call(2)["title"], "docs: fetch");
    assert_eq!(call(2)["output"], "server unavailable");

    assert_eq!(call(3)["title"], "lookup");
    assert_eq!(call(3)["status"], "completed");
    assert_eq!(call(3)["output"], "42");
    assert_eq!(calls[4].0, TurnStreamEventKind::ToolCallFailed);

    assert_eq!(calls[5].0, TurnStreamEventKind::ToolCallStarted);
    assert_eq!(call(5)["title"], "Web search");
    assert_eq!(call(6)["status"], "completed");
    assert_eq!(call(6)["command"], "rust lazylock");
    assert_eq!(call(7)["command"], "Open https://example.test/doc");

    assert_eq!(call(8)["title"], "View image");
    assert_eq!(call(8)["file_paths"], json!(["/tmp/shot.png"]));
    assert_eq!(call(8)["status"], "completed");
}

#[test]
fn app_server_tool_rows_show_web_searches_and_keep_media_data_out_of_output() {
    let item = |item: Value| json!({"method": "item/completed", "params": {"threadId": "thread-test", "turnId": "turn-test", "item": item}});
    let image = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk";
    let output = run_fixture_turn(&[
        item(
            json!({"type": "webSearch", "id": "web-1", "query": "rust lazylock",
            "action": {"type": "search", "query": "rust lazylock"}}),
        ),
        item(json!({"type": "webSearch", "id": "web-2", "query": "",
            "action": {"type": "findInPage", "url": "https://example.test/doc", "pattern": "LazyLock"}})),
        item(
            json!({"type": "mcpToolCall", "id": "mcp-1", "server": "browser", "tool": "screenshot", "status": "completed", "error": null,
            "result": {"structuredContent": null, "content": [
                {"type": "text", "text": "Captured the page."},
                {"type": "image", "mimeType": "image/png", "data": image},
                {"type": "audio", "mimeType": "audio/wav", "data": image},
                {"type": "resource", "resource": {"uri": "file:///shot.png", "mimeType": "image/png", "blob": image}},
                {"type": "resource", "resource": {"uri": "file:///notes.txt", "text": "Page notes."}},
                {"type": "resource_link", "uri": "file:///linked.txt"},
                {"type": "resource_link", "uri": "  "},
            ]}}),
        ),
        item(
            json!({"type": "mcpToolCall", "id": "mcp-2", "server": "db", "tool": "query", "status": "completed", "error": null,
            "result": {"content": [], "structuredContent": {"rows": 3}}}),
        ),
        item(
            json!({"type": "dynamicToolCall", "id": "dyn-1", "tool": "render", "status": "completed", "success": true,
            "contentItems": [{"type": "inputText", "text": "Rendered."}, {"type": "inputImage", "imageUrl": format!("data:image/png;base64,{image}")}]}),
        ),
    ]);
    let call = |id: &str| {
        output
            .events
            .iter()
            .filter_map(|event| event.tool_call.as_ref())
            .rfind(|call| call["id"] == id)
            .unwrap_or_else(|| panic!("{id} call"))
            .clone()
    };
    // The search's query or page action is the row's shown command.
    assert_eq!(call("web-1")["command"], "rust lazylock");
    assert_eq!(
        call("web-2")["command"],
        "Find \"LazyLock\" in https://example.test/doc"
    );
    // Readable text stays; media is named, never inlined.
    assert_eq!(
        call("mcp-1")["output"],
        "Captured the page.\n\n[image]\n\n[audio]\n\n[resource]\n\nPage notes.\n\nfile:///linked.txt"
    );
    assert_eq!(call("mcp-2")["output"], r#"{"rows":3}"#);
    assert_eq!(call("dyn-1")["output"], "Rendered.\n\n[inputImage]");
    let serialized = serde_json::to_string(
        &output
            .events
            .iter()
            .map(|event| &event.tool_call)
            .collect::<Vec<_>>(),
    )
    .unwrap();
    assert!(!serialized.contains(image));
}

#[test]
fn app_server_error_details_are_shown_and_sign_in_failures_still_normalize() {
    let error = |error: Value| {
        process_codex_app_server_message(
            &json!({"method": "error", "params": {"error": error, "willRetry": false}}),
            &mut CodexAppServerTurnState::default(),
        )
        .remove(0)
    };
    let detailed =
        error(json!({"message": "Bad request", "additionalDetails": "model overloaded"}));
    assert_eq!(
        detailed.error.as_deref(),
        Some("Bad request (model overloaded)")
    );
    let blank = error(json!({"message": "  ", "additionalDetails": "model overloaded"}));
    assert_eq!(blank.error.as_deref(), Some("model overloaded"));
    let unauthorized =
        error(json!({"message": "unauthorized", "additionalDetails": "token revoked"}));
    assert_eq!(
        unauthorized.error_code.as_deref(),
        Some("codex_auth_required")
    );
}

#[test]
fn app_server_crash_names_its_last_stderr_line_without_escapes_or_notes() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let _env = fake_codex(temp.path(), "panic-mid-turn");
    let error = CodexAppServerBackend::new()
        .run_agent_turn(turn_request(temp.path(), "codex-crash"))
        .expect_err("crashed turn");
    assert_eq!(
        error.message,
        "codex app-server exited before turn completion: thread 'main' panicked at src/fake.rs:7:5:\nfake app-server crash"
    );
    let details = error.details.expect("diagnostics");
    assert!(details["stderr"]
        .as_str()
        .is_some_and(|stderr| stderr.contains("RUST_BACKTRACE")));
    assert!(details["executable"].is_string());

    // A thread that cannot start keeps the app-server's diagnostics too.
    let _mode = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_MODE", "thread-start-error");
    let error = CodexAppServerBackend::new()
        .run_agent_turn(turn_request(temp.path(), "codex-start"))
        .expect_err("thread/start failure");
    assert_eq!(
        error.message,
        "codex app-server thread/start failed: thread start failed"
    );
    let details = error.details.expect("diagnostics");
    assert!(details["executable"].is_string());
    assert_eq!(details["cause"]["error"]["message"], "thread start failed");
}

#[test]
fn invalid_encrypted_content_on_a_resumed_thread_is_a_thread_resume_failure() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let resumed = |conversation_id: &str| {
        let mut request = turn_request(temp.path(), conversation_id);
        request.metadata.insert(
            "spark.runtime.codex_app_server.thread_id".to_string(),
            json!("thread-test"),
        );
        CodexAppServerBackend::new().run_agent_turn(request)
    };
    let verification_failure = "The encrypted content for item rs_test could not be verified.";
    let env = fake_codex(temp.path(), "invalid-encrypted-content");

    // A fresh thread has no saved reasoning to refuse: its turn just fails,
    // with the error notification's message over the turn's generic one.
    let error = CodexAppServerBackend::new()
        .run_agent_turn(turn_request(temp.path(), "codex-fresh"))
        .expect_err("failed fresh turn");
    assert_eq!(error.message, verification_failure);

    let output = resumed("codex-resumed").expect("resume failure is an outcome");
    let failure = output.thread_resume_failure.expect("thread resume failure");
    assert_eq!(
        failure.error_code.as_deref(),
        Some("codex_app_server_resume_failed")
    );
    assert_eq!(failure.message, verification_failure);
    assert_eq!(
        failure.details.expect("details")["cause"]["message"],
        verification_failure
    );
    assert!(output.final_assistant_text.is_none());
    drop(env);

    // Another failure keeps the saved thread, whatever stderr says.
    let _env = fake_codex(temp.path(), "unrelated-turn-error");
    let error = resumed("codex-unrelated").expect_err("failed resumed turn");
    assert_eq!(error.message, "Rate limit reached");
    let details = error.details.expect("diagnostics");
    assert!(details["stderr"]
        .as_str()
        .is_some_and(|stderr| stderr.contains("invalid_encrypted_content")));
}

#[test]
fn a_classified_turn_end_upgrades_an_earlier_generic_error() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let verification_failure = "The encrypted content for item rs_test could not be verified.";
    let turn_error =
        json!({"message": verification_failure, "codexErrorInfo": null, "additionalDetails": null});
    let fixture = temp.path().join("fixture.jsonl");
    fs::write(
        &fixture,
        [
            json!({"method": "error", "params": {"threadId": "thread-test", "turnId": "turn-test", "error": {"message": "Bad request", "additionalDetails": null}, "willRetry": false}}),
            json!({"method": "turn/completed", "params": {"threadId": "thread-test", "turn": {"id": "turn-test", "status": "failed", "error": turn_error}}}),
        ]
        .map(|message| message.to_string())
        .join("\n"),
    )
    .unwrap();
    let _env = fake_codex(temp.path(), "fixture-turn");
    let _fixture = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_TOOL_TRACE", &fixture);
    let mut request = turn_request(temp.path(), "codex-upgraded");
    request.metadata.insert(
        "spark.runtime.codex_app_server.thread_id".to_string(),
        json!("thread-test"),
    );

    let output = CodexAppServerBackend::new()
        .run_agent_turn(request)
        .expect("resume failure is an outcome");
    let failure = output.thread_resume_failure.expect("thread resume failure");
    assert_eq!(failure.message, verification_failure);
    assert_eq!(failure.details.expect("details")["cause"], turn_error);

    // A later generic error never replaces the classified one.
    let mut state = CodexAppServerTurnState::default();
    for message in [
        json!({"method": "error", "params": {"error": turn_error, "willRetry": false}}),
        json!({"method": "error", "params": {"error": null, "message": "Later", "willRetry": false}}),
        json!({"method": "turn/completed", "params": {"turn": {"status": "failed", "error": null}}}),
    ] {
        process_codex_app_server_message(&message, &mut state);
    }
    assert_eq!(state.turn_error.as_deref(), Some(verification_failure));
    assert_eq!(state.last_error.as_deref(), Some(verification_failure));

    // A sign-in failure named by its message alone upgrades a generic one
    // too, through the turn's end or a later error notification.
    let generic = json!({"method": "error", "params": {"threadId": "thread-test", "turnId": "turn-test", "error": {"message": "Bad request"}, "willRetry": false}});
    let unauthorized = json!({"message": "unauthorized", "codexErrorInfo": null});
    let turn_end = |error: &Value| json!({"method": "turn/completed", "params": {"threadId": "thread-test", "turn": {"id": "turn-test", "status": "failed", "error": error}}});
    for sequence in [
        [generic.clone(), turn_end(&unauthorized)],
        [
            json!({"method": "error", "params": {"threadId": "thread-test", "turnId": "turn-test", "error": unauthorized, "willRetry": false}}),
            turn_end(&Value::Null),
        ],
    ] {
        let messages = std::iter::once(generic.clone()).chain(sequence);
        fs::write(
            &fixture,
            messages
                .map(|message| message.to_string())
                .collect::<Vec<_>>()
                .join("\n"),
        )
        .unwrap();
        let error = CodexAppServerBackend::new()
            .run_agent_turn(turn_request(temp.path(), "codex-signed-out"))
            .expect_err("signed-out turn");
        assert_eq!(
            error.message,
            spark_agent_adapter::codex_app_server::auth::AUTH_REQUIRED_MESSAGE
        );
        assert_eq!(error.details.expect("details")["cause"], unauthorized);
    }
}

#[test]
fn thread_replies_without_a_thread_id_carry_diagnostics() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let _env = fake_codex(temp.path(), "thread-no-id");
    let has_stderr = |details: &Value| {
        details["stderr"]
            .as_str()
            .is_some_and(|stderr| stderr.contains("thread store unavailable"))
            && details["executable"].is_string()
    };

    let error = CodexAppServerBackend::new()
        .run_agent_turn(turn_request(temp.path(), "codex-no-id"))
        .expect_err("thread/start without an id");
    assert_eq!(error.message, "codex app-server did not return a thread id");
    assert!(has_stderr(&error.details.expect("diagnostics")));

    let mut request = turn_request(temp.path(), "codex-no-id-resume");
    request.metadata.insert(
        "spark.runtime.codex_app_server.thread_id".to_string(),
        json!("thread-test"),
    );
    let failure = CodexAppServerBackend::new()
        .run_agent_turn(request)
        .expect("resume failure is an outcome")
        .thread_resume_failure
        .expect("thread resume failure");
    assert_eq!(
        failure.message,
        "codex app-server did not return a thread id for thread/resume"
    );
    assert!(has_stderr(&failure.details.expect("diagnostics")));
}

#[test]
fn app_server_settles_commands_still_running_when_the_turn_completes() {
    let parent = |method: &str, item: Value| json!({"method": method, "params": {"threadId": "thread-test", "turnId": "turn-test", "item": item}});
    let command = |id: &str| json!({"type": "commandExecution", "id": id, "command": "sleep 100", "status": "inProgress", "aggregatedOutput": null});
    let output = run_fixture_turn(&[
        parent("item/started", command("cmd-done")),
        parent(
            "item/completed",
            json!({"type": "commandExecution", "id": "cmd-done", "command": "sleep 100", "status": "completed", "aggregatedOutput": "ok"}),
        ),
        parent("item/started", command("cmd-dangling")),
        json!({"method": "item/commandExecution/outputDelta", "params": {"threadId": "thread-test", "turnId": "turn-test", "itemId": "cmd-dangling", "delta": "partial\n"}}),
        parent(
            "item/started",
            json!({"id": "act-1", "type": "subAgentActivity", "kind": "started", "agentThreadId": "thread-child", "agentPath": "/root/worker"}),
        ),
        json!({"method": "item/started", "params": {"threadId": "thread-child", "turnId": "turn-child", "item": command("cmd-child")}}),
        json!({"method": "item/started", "params": {"threadId": "thread-child", "turnId": "turn-child", "item": command("cmd-child-late")}}),
        // The subagent's turn ends before its command does; the command
        // still completes, so nothing settles it.
        json!({"method": "turn/completed", "params": {"threadId": "thread-child", "turn": {"id": "turn-child", "status": "completed"}}}),
        json!({"method": "item/completed", "params": {"threadId": "thread-child", "turnId": "turn-child", "item":
            {"type": "commandExecution", "id": "cmd-child-late", "command": "sleep 100", "status": "completed", "aggregatedOutput": "done"}}}),
    ]);
    let late = output
        .events
        .iter()
        .filter(|event| event.source.item_id.as_deref() == Some("cmd-child-late"))
        .map(|event| event.kind.clone())
        .collect::<Vec<_>>();
    assert_eq!(
        late,
        [
            TurnStreamEventKind::ToolCallStarted,
            TurnStreamEventKind::ToolCallCompleted
        ]
    );
    let completed = output
        .events
        .iter()
        .position(|event| event.kind == TurnStreamEventKind::TurnCompleted)
        .expect("turn completed");
    let settled = output.events[..completed]
        .iter()
        .filter(|event| event.kind == TurnStreamEventKind::ToolCallFailed)
        .map(|event| {
            (
                event.source.item_id.as_deref(),
                event.tool_call.clone().unwrap(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(settled.len(), 2, "{settled:?}");
    let (id, call) = &settled[0];
    assert_eq!(*id, Some("cmd-dangling"));
    assert_eq!(call["status"], "failed");
    assert_eq!(call["command"], "sleep 100");
    // What it printed stays shown.
    assert_eq!(call["output"], "partial\n");
    let started = output
        .events
        .iter()
        .find(|event| event.source.item_id.as_deref() == Some("cmd-dangling"))
        .and_then(|event| event.tool_call.as_ref())
        .expect("started command");
    assert_eq!(started["output"], Value::Null);
    let (id, call) = &settled[1];
    assert_eq!(*id, Some("cmd-child"));
    assert_eq!(call["parent_call_id"], "thread-child");
    assert_eq!(output.final_assistant_text.as_deref(), Some("Ack"));
}

#[test]
fn app_server_retried_reply_replaces_the_abandoned_partial_one() {
    let message = |method: &str, params: Value| json!({"method": method, "params": params});
    let delta = |item: &str, text: &str| {
        message(
            "item/agentMessage/delta",
            json!({"threadId": "thread-test", "turnId": "turn-test", "itemId": item, "delta": text}),
        )
    };
    let completed = |item: &str, text: &str| {
        message(
            "item/completed",
            json!({"threadId": "thread-test", "turnId": "turn-test", "item": {"type": "agentMessage", "id": item, "text": text, "phase": "commentary"}}),
        )
    };
    let retry = message(
        "error",
        json!({"threadId": "thread-test", "turnId": "turn-test", "error": {"message": "stream disconnected"}, "willRetry": true}),
    );

    // Completed commentary, an abandoned partial answer, and a replacement
    // that streams through the turn's end without its own completion.
    let output = run_fixture_turn_in(
        "fixture-turn",
        &[
            delta("msg-commentary", "Looking."),
            completed("msg-commentary", "Looking."),
            delta("msg-1", "The answer is"),
            retry.clone(),
            delta("msg-2", "The answer is 42."),
            message(
                "turn/completed",
                json!({"threadId": "thread-test", "turn": {"id": "turn-test", "status": "completed"}}),
            ),
        ],
    );
    assert_eq!(
        output.final_assistant_text.as_deref(),
        Some("The answer is 42.")
    );

    // A reply completed while the abandoned one streamed keeps its text.
    let mut state = CodexAppServerTurnState::default();
    for notification in [
        delta("msg-1", "Partial"),
        delta("msg-note", "Noted."),
        completed("msg-note", "Noted."),
        retry.clone(),
    ] {
        process_codex_app_server_message(&notification, &mut state);
    }
    assert_eq!(state.agent_chunks, ["Noted."]);
    assert_eq!(state.resolved_agent_text(), "Noted.");

    // A reply that has said nothing yet is not the latest one, and a retry
    // drops chunks no item claims.
    let mut state = CodexAppServerTurnState::default();
    for notification in [
        delta("msg-note", "Noted."),
        completed("msg-note", "Noted."),
        delta("msg-blank", "  "),
    ] {
        process_codex_app_server_message(&notification, &mut state);
    }
    assert_eq!(state.resolved_agent_text(), "Noted.");
    process_codex_app_server_message(
        &message(
            "item/agentMessage/delta",
            json!({"threadId": "thread-test", "turnId": "turn-test", "delta": "Orphan"}),
        ),
        &mut state,
    );
    process_codex_app_server_message(&retry, &mut state);
    assert_eq!(state.agent_chunks, ["Noted."]);

    // A silent reconnect (no willRetry notification) can leave an older item's
    // deltas buffered before a replacement item completes directly.
    let silent = run_fixture_turn_in(
        "fixture-turn",
        &[
            delta("msg-old", "Abandoned partial answer. "),
            message(
                "item/completed",
                json!({"threadId": "thread-test", "turnId": "turn-test", "item": {"type": "agentMessage", "id": "msg-final", "text": "REPLACEMENT", "phase": "final_answer"}}),
            ),
            message(
                "turn/completed",
                json!({"threadId": "thread-test", "turn": {"id": "turn-test", "status": "completed"}}),
            ),
        ],
    );
    assert_eq!(silent.final_assistant_text.as_deref(), Some("REPLACEMENT"));
}

#[test]
fn interrupt_during_a_retry_does_not_answer_with_the_abandoned_reply() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let _env = fake_codex(temp.path(), "interruptible-retry");
    let path = temp.path().to_string_lossy().into_owned();
    let output = CodexAppServerBackend::new()
        .run_agent_turn_with_event_sink(
            turn_request(temp.path(), "codex-stop-retry"),
            Some(Arc::new(move |event| {
                if event.kind == TurnStreamEventKind::Other("warning".into()) {
                    assert!(CodexAppServerBackend::new().interrupt(&path, "codex-stop-retry"));
                }
            })),
        )
        .expect("stopped turn completes");

    assert_eq!(output.final_assistant_text.as_deref(), Some("Stopped."));
    let answer = output
        .events
        .iter()
        .find(|event| event.phase.as_deref() == Some("final_answer"))
        .expect("final answer");
    assert_eq!(answer.content_delta.as_deref(), Some("Stopped."));
    assert_eq!(answer.source.item_id.as_deref(), Some("turn-test-stopped"));
}

#[test]
fn app_server_turn_state_bounds_command_chunks_and_prunes_completed_buffers() {
    let mut state = CodexAppServerTurnState::default();
    let big_delta = "a".repeat(1024);
    for _ in 0..32 {
        process_codex_app_server_message(
            &json!({
                "method": "item/commandExecution/outputDelta",
                "params": {"turnId": "turn-1", "itemId": "cmd-1", "delta": big_delta}
            }),
            &mut state,
        );
    }
    let retained_cmd_bytes: usize = state.command_chunks.iter().map(String::len).sum();
    assert!(
        retained_cmd_bytes <= spark_common::segments::LIVE_TOOL_OUTPUT_LIMIT_BYTES,
        "command_chunks must stay bounded at 8 KiB, got {retained_cmd_bytes}"
    );
    assert!(retained_cmd_bytes > 0);

    // Completed plan clears plan_chunks while preserving resolved_plan_text().
    process_codex_app_server_message(
        &json!({"method": "item/plan/delta", "params": {"turnId": "turn-1", "itemId": "plan-1", "delta": "1. Draft"}}),
        &mut state,
    );
    assert_eq!(state.plan_chunks, ["1. Draft"]);
    process_codex_app_server_message(
        &json!({"method": "item/completed", "params": {"turnId": "turn-1", "item": {"type": "plan", "id": "plan-1", "text": "1. Final plan"}}}),
        &mut state,
    );
    assert!(state.plan_chunks.is_empty());
    assert_eq!(state.resolved_plan_text(), "1. Final plan");

    // Completing a later assistant message prunes earlier completed items' chunks.
    process_codex_app_server_message(
        &json!({"method": "item/agentMessage/delta", "params": {"turnId": "turn-1", "itemId": "msg-1", "delta": "Earlier commentary"}}),
        &mut state,
    );
    process_codex_app_server_message(
        &json!({"method": "item/completed", "params": {"turnId": "turn-1", "item": {"type": "agentMessage", "id": "msg-1", "text": "Earlier commentary"}}}),
        &mut state,
    );
    process_codex_app_server_message(
        &json!({"method": "item/agentMessage/delta", "params": {"turnId": "turn-1", "itemId": "msg-2", "delta": "Latest reply"}}),
        &mut state,
    );
    process_codex_app_server_message(
        &json!({"method": "item/completed", "params": {"turnId": "turn-1", "item": {"type": "agentMessage", "id": "msg-2", "text": "Latest reply"}}}),
        &mut state,
    );
    assert_eq!(state.agent_chunks, ["Latest reply"]);
    assert_eq!(state.resolved_agent_text(), "Latest reply");
}
