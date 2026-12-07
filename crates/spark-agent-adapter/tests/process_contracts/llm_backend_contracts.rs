use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use spark_agent_adapter::{
    AgentRequestUserInputAnswerRequest, AgentTurnBackend, AgentTurnRequest, AssistantTurn,
    CodergenBackend, CodergenBackendRequest, CodergenChildInterventionRequest, CodergenRuntimeMode,
    CodergenSessionInterventionBroker, HistoryTurn, RustLlmAgentTurnBackend,
    RustLlmCodergenBackend, UserTurn,
};

use super::test_support::ENV_LOCK;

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

fn fake_codex_app_server_bin() -> &'static str {
    env!("CARGO_BIN_EXE_spark-agent-fake-codex-app-server")
}

fn codex_codergen_request(
    project_path: &Path,
    capture_path: &Path,
    prompt: &str,
) -> CodergenBackendRequest {
    CodergenBackendRequest {
        node_id: "task".to_string(),
        prompt: prompt.to_string(),
        context: BTreeMap::new(),
        response_contract: String::new(),
        contract_repair_attempts: 0,
        timeout_seconds: None,
        write_contract: Default::default(),
        provider: "codex".to_string(),
        model: Some("gpt-codex-test".to_string()),
        reasoning_effort: Some("HIGH".to_string()),
        repair_attempt: None,
        runtime_mode: Default::default(),
        project_path: Some(project_path.to_path_buf()),
        metadata: BTreeMap::from([(
            "spark.runtime.initial_context_path".to_string(),
            json!(capture_path.to_string_lossy().to_string()),
        )]),
        ..CodergenBackendRequest::default()
    }
}

fn wait_for_logged_method(log_path: &Path, method: &str) {
    let started = Instant::now();
    loop {
        if started.elapsed() > Duration::from_secs(5) {
            panic!("timed out waiting for logged method {method}");
        }
        if fs::read_to_string(log_path)
            .ok()
            .into_iter()
            .flat_map(|content| {
                content
                    .lines()
                    .map(|line| line.to_string())
                    .collect::<Vec<_>>()
            })
            .filter_map(|line| serde_json::from_str::<Value>(&line).ok())
            .any(|message| message["method"] == json!(method))
        {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn agent_turn_request_round_trips_selector_metadata_and_history() {
    let request = AgentTurnRequest {
        conversation_id: "conversation-contract".to_string(),
        project_path: "/repo".to_string(),
        prompt: "Continue from here".to_string(),
        history: vec![
            HistoryTurn::User(UserTurn::new("Previous question")),
            HistoryTurn::Assistant(AssistantTurn::new("Previous answer")),
        ],
        provider: Some("codex".to_string()),
        model: Some("gpt-codex".to_string()),
        reasoning_effort: Some("HIGH".to_string()),
        chat_mode: Some("agent".to_string()),
        metadata: BTreeMap::from([("caller".to_string(), json!("workspace"))]),
    };

    let encoded = serde_json::to_value(&request).expect("serialize request");
    assert_eq!(encoded["conversation_id"], "conversation-contract");
    assert_eq!(encoded["project_path"], "/repo");
    assert_eq!(encoded["prompt"], "Continue from here");
    assert_eq!(encoded["provider"], "codex");
    assert_eq!(encoded["model"], "gpt-codex");
    assert_eq!(encoded["reasoning_effort"], "HIGH");
    assert_eq!(encoded["chat_mode"], "agent");
    assert_eq!(encoded["metadata"]["caller"], "workspace");
    assert_eq!(encoded["history"][0]["role"], "user");
    assert_eq!(encoded["history"][0]["content"], "Previous question");
    assert_eq!(encoded["history"][1]["role"], "assistant");
    assert_eq!(encoded["history"][1]["content"], "Previous answer");

    let decoded: AgentTurnRequest = serde_json::from_value(encoded).expect("deserialize request");
    assert_eq!(decoded, request);
}

#[test]
fn request_user_input_answer_request_round_trips_resume_lifecycle_fields() {
    let request = AgentRequestUserInputAnswerRequest {
        form: None,
        conversation_id: "conversation-answer".to_string(),
        project_path: "/repo".to_string(),
        request_id: "request-1".to_string(),
        assistant_turn_id: "assistant-turn-1".to_string(),
        answers: BTreeMap::from([
            ("constraints".to_string(), "Keep scope narrow".to_string()),
            ("path_choice".to_string(), "Inline card".to_string()),
        ]),
        request_user_input: Some(json!({
            "request_id": "request-1",
            "status": "pending",
            "questions": [
                {
                    "id": "path_choice",
                    "header": "Path",
                    "question": "Which path should I take?",
                    "question_type": "MULTIPLE_CHOICE",
                    "options": [{"label": "Inline card"}],
                    "allow_other": true,
                    "is_secret": false
                }
            ]
        })),
        history: vec![
            HistoryTurn::User(UserTurn::new("Previous question")),
            HistoryTurn::Assistant(AssistantTurn::new("Previous answer")),
        ],
        provider: Some("codex".to_string()),
        model: Some("gpt-agent".to_string()),
        reasoning_effort: Some("HIGH".to_string()),
        chat_mode: Some("agent".to_string()),
        metadata: BTreeMap::from([("caller".to_string(), json!("workspace"))]),
    };

    let encoded = serde_json::to_value(&request).expect("serialize answer request");
    assert_eq!(encoded["conversation_id"], "conversation-answer");
    assert_eq!(encoded["project_path"], "/repo");
    assert_eq!(encoded["request_id"], "request-1");
    assert_eq!(encoded["assistant_turn_id"], "assistant-turn-1");
    assert_eq!(
        encoded["answers"],
        json!({"constraints": "Keep scope narrow", "path_choice": "Inline card"})
    );
    assert_eq!(encoded["request_user_input"]["status"], "pending");
    assert_eq!(encoded["history"][0]["role"], "user");
    assert_eq!(encoded["provider"], "codex");
    assert_eq!(encoded["model"], "gpt-agent");
    assert_eq!(encoded["reasoning_effort"], "HIGH");
    assert_eq!(encoded["chat_mode"], "agent");
    assert_eq!(encoded["metadata"]["caller"], "workspace");

    let decoded: AgentRequestUserInputAnswerRequest =
        serde_json::from_value(encoded).expect("deserialize answer request");
    assert_eq!(decoded, request);
}

#[test]
fn backends_and_utility_calls_reject_direct_api_providers() {
    for provider in [
        "openai",
        "anthropic",
        "gemini",
        "openrouter",
        "litellm",
        "openai_compatible",
    ] {
        let codergen_err = RustLlmCodergenBackend::new()
            .run(CodergenBackendRequest {
                node_id: "task".to_string(),
                prompt: "hello".to_string(),
                provider: provider.to_string(),
                model: Some("model".to_string()),
                ..CodergenBackendRequest::default()
            })
            .expect_err("direct API codergen must fail");
        assert!(
            codergen_err.to_string().contains(provider),
            "{provider}: {codergen_err}"
        );

        let turn_err = RustLlmAgentTurnBackend::new()
            .run_turn(AgentTurnRequest {
                conversation_id: "conv".to_string(),
                project_path: ".".to_string(),
                prompt: "hello".to_string(),
                history: Vec::new(),
                provider: Some(provider.to_string()),
                model: Some("model".to_string()),
                reasoning_effort: None,
                chat_mode: None,
                metadata: BTreeMap::new(),
            })
            .expect_err("direct API chat turn must fail");
        assert!(
            turn_err.message.contains(provider),
            "{provider}: {turn_err:?}"
        );

        let utility_err = spark_agent_adapter::run_utility_call(&utility_call(provider, json!({})))
            .expect_err("direct API utility call must fail");
        assert!(utility_err.contains(provider), "{provider}: {utility_err}");
    }
}

#[test]
fn codergen_backend_routes_codex_selector_through_app_server() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let log_path = temp.path().join("rpc-log.jsonl");
    let _bin_guard = EnvVarGuard::set("SPARK_CODEX_APP_SERVER_BIN", fake_codex_app_server_bin());
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_MODE", "default");
    let _log_guard = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_LOG", log_path.as_os_str());
    let runtime_root = temp.path().join("codex-runtime");
    let _runtime_guard = EnvVarGuard::set("ATTRACTOR_CODEX_RUNTIME_ROOT", runtime_root.as_os_str());
    let mut backend = RustLlmCodergenBackend::new();
    let capture_path = temp.path().join("initial-context.txt");

    let output = backend
        .run(CodergenBackendRequest {
            node_id: "task".to_string(),
            prompt: "Write the runtime note".to_string(),
            context: BTreeMap::new(),
            response_contract: String::new(),
            contract_repair_attempts: 0,
            timeout_seconds: None,
            write_contract: Default::default(),
            provider: "codex".to_string(),
            model: Some("gpt-codex-test".to_string()),
            reasoning_effort: Some("HIGH".to_string()),
            repair_attempt: None,
            runtime_mode: Default::default(),
            project_path: Some(temp.path().to_path_buf()),
            metadata: BTreeMap::from([
                (
                    "spark.execution.reasoning".into(),
                    json!({"reasoning_summary":"concise", "service_tier":"flex"}),
                ),
                (
                    "spark.runtime.initial_context_path".to_string(),
                    json!(capture_path.to_string_lossy().to_string()),
                ),
            ]),
            ..CodergenBackendRequest::default()
        })
        .expect("codergen output");

    assert_eq!(output.response_text(), "Ack");
    assert_eq!(output.usage.expect("usage").total_tokens, 3);
    assert!(output.events.iter().any(|event| matches!(
        event,
        spark_agent_adapter::CodergenStreamEvent::TurnEvent(turn)
            if turn.source.backend.as_deref() == Some("codex_app_server")
                && turn.source.app_thread_id.as_deref() == Some("thread-test")
                && turn.source.app_turn_id.as_deref() == Some("turn-test")
    )));
    let messages = fs::read_to_string(&log_path)
        .expect("rpc log")
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("json"))
        .collect::<Vec<_>>();
    let methods = messages
        .iter()
        .filter_map(|message| message["method"].as_str().map(str::to_string))
        .collect::<Vec<_>>();
    assert_eq!(
        methods,
        ["initialize", "initialized", "thread/start", "turn/start"]
    );
    let turn_start = messages
        .iter()
        .find(|message| message["method"] == json!("turn/start"))
        .expect("turn/start payload");
    let thread_start = messages
        .iter()
        .find(|message| message["method"] == json!("thread/start"))
        .expect("thread/start payload");
    assert_eq!(thread_start["params"]["ephemeral"], json!(true));
    // The mode's settings carry the effort; Codex ignores a top-level one beside them.
    assert!(turn_start["params"].get("effort").is_none());
    assert_eq!(turn_start["params"]["summary"], json!("concise"));
    assert_eq!(turn_start["params"]["serviceTier"], json!("flex"));
    assert_eq!(thread_start["params"]["serviceTier"], json!("flex"));
    assert!(turn_start["params"].get("reasoningEffort").is_none());
    assert_eq!(turn_start["params"]["model"], json!("gpt-codex-test"));
    assert_eq!(
        fs::read_to_string(&capture_path).expect("initial context"),
        turn_start["params"]["input"][0]["text"]
            .as_str()
            .expect("turn input text")
    );
    assert_eq!(
        fs::read_to_string(capture_path.with_extension("kind")).expect("initial context kind"),
        "codex_turn_input"
    );
    assert!(output.events.iter().all(|event| !matches!(
        event,
        spark_agent_adapter::CodergenStreamEvent::TurnEvent(turn)
            if turn.kind.as_str() == "initial_context_captured"
    )));
    assert_eq!(
        turn_start["params"]["collaborationMode"],
        json!({
            "mode": "default",
            "settings": {"model": "gpt-codex-test", "reasoning_effort": "high"}
        })
    );
}

#[test]
fn codex_pre_turn_failures_do_not_create_initial_context() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let _bin_guard = EnvVarGuard::set("SPARK_CODEX_APP_SERVER_BIN", fake_codex_app_server_bin());
    let _runtime_guard = EnvVarGuard::set(
        "ATTRACTOR_CODEX_RUNTIME_ROOT",
        temp.path().join("codex-runtime"),
    );

    for mode in ["initialize-error", "thread-start-error"] {
        std::env::set_var("SPARK_FAKE_CODEX_APP_SERVER_MODE", mode);
        let capture_path = temp.path().join(format!("{mode}-context.txt"));
        let mut backend = RustLlmCodergenBackend::new();
        assert!(backend
            .run(codex_codergen_request(
                temp.path(),
                &capture_path,
                "must not be captured",
            ))
            .is_err());
        assert!(!capture_path.exists(), "{mode} created an artifact");
        assert!(
            !capture_path.with_extension("kind").exists(),
            "{mode} created a kind artifact"
        );
    }

    std::env::set_var("SPARK_FAKE_CODEX_APP_SERVER_MODE", "thread-resume-error");
    let capture_path = temp.path().join("resume-context.txt");
    let mut request = codex_codergen_request(temp.path(), &capture_path, "must not be captured");
    request.metadata.insert(
        "spark.runtime.codex_app_server.thread_id".to_string(),
        json!("thread-existing"),
    );
    let mut backend = RustLlmCodergenBackend::new();
    let output = backend.run(request).expect("resume failure is an outcome");
    assert!(matches!(
        output.response,
        spark_agent_adapter::CodergenBackendResponse::Outcome(_)
    ));
    assert!(!capture_path.exists());
    assert!(!capture_path.with_extension("kind").exists());
}

#[test]
fn codex_capture_precedes_turn_transport_and_survives_provider_failure() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let log_path = temp.path().join("rpc-log.jsonl");
    let capture_path = temp.path().join("initial-context.txt");
    let _bin_guard = EnvVarGuard::set("SPARK_CODEX_APP_SERVER_BIN", fake_codex_app_server_bin());
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_MODE", "turn-start-error");
    let _log_guard = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_LOG", log_path.as_os_str());
    let _runtime_guard = EnvVarGuard::set(
        "ATTRACTOR_CODEX_RUNTIME_ROOT",
        temp.path().join("codex-runtime"),
    );
    let captured_events = Arc::new(Mutex::new(Vec::new()));
    let event_sink = {
        let captured_events = Arc::clone(&captured_events);
        Arc::new(move |event: spark_agent_adapter::CodergenStreamEvent| {
            captured_events.lock().expect("events").push(event)
        }) as spark_agent_adapter::CodergenEventSink
    };
    let mut backend = RustLlmCodergenBackend::new();

    assert!(backend
        .run_with_event_sink(
            codex_codergen_request(temp.path(), &capture_path, "exact turn input"),
            Some(event_sink),
        )
        .is_err());

    assert_eq!(
        fs::read(&capture_path).expect("capture"),
        b"exact turn input"
    );
    assert_eq!(
        fs::read_to_string(capture_path.with_extension("kind")).expect("capture kind"),
        "codex_turn_input"
    );
    assert!(captured_events
        .lock()
        .expect("events")
        .iter()
        .all(|event| !matches!(
            event,
            spark_agent_adapter::CodergenStreamEvent::TurnEvent(turn)
                if turn.kind.as_str() == "initial_context_captured"
        )));
    assert!(fs::read_to_string(log_path)
        .expect("rpc log")
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .any(|message| message["method"] == json!("turn/start")));
}

#[test]
fn codex_capture_failure_returns_artifact_error_without_turn_transport() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let log_path = temp.path().join("rpc-log.jsonl");
    let capture_path = temp.path().join("initial-context.txt");
    fs::create_dir(&capture_path).expect("blocking capture directory");
    let _bin_guard = EnvVarGuard::set("SPARK_CODEX_APP_SERVER_BIN", fake_codex_app_server_bin());
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_MODE", "default");
    let _log_guard = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_LOG", log_path.as_os_str());
    let _runtime_guard = EnvVarGuard::set(
        "ATTRACTOR_CODEX_RUNTIME_ROOT",
        temp.path().join("codex-runtime"),
    );
    let mut backend = RustLlmCodergenBackend::new();

    let error = backend
        .run(codex_codergen_request(
            temp.path(),
            &capture_path,
            "must not be transported",
        ))
        .expect_err("capture failure");

    assert!(matches!(
        error,
        spark_agent_adapter::CodergenError::Artifact(_)
    ));
    let methods = fs::read_to_string(log_path)
        .expect("rpc log")
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter_map(|message| message["method"].as_str().map(str::to_string))
        .collect::<Vec<_>>();
    assert_eq!(methods, ["initialize", "initialized", "thread/start"]);
}

#[test]
fn codex_retry_contract_repair_and_resume_preserve_first_capture() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let capture_path = temp.path().join("initial-context.txt");
    let _bin_guard = EnvVarGuard::set("SPARK_CODEX_APP_SERVER_BIN", fake_codex_app_server_bin());
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_MODE", "default");
    let _runtime_guard = EnvVarGuard::set(
        "ATTRACTOR_CODEX_RUNTIME_ROOT",
        temp.path().join("codex-runtime"),
    );
    let mut backend = RustLlmCodergenBackend::new();

    backend
        .run(codex_codergen_request(
            temp.path(),
            &capture_path,
            "first request bytes",
        ))
        .expect("first request");
    let mut repair = codex_codergen_request(temp.path(), &capture_path, "replacement repair");
    repair.contract_repair_attempts = 1;
    repair.repair_attempt = Some(1);
    repair.metadata.insert(
        "spark.runtime.codex_app_server.thread_id".to_string(),
        json!("thread-test"),
    );
    backend.run(repair).expect("resumed repair request");

    assert_eq!(
        fs::read(&capture_path).expect("capture"),
        b"first request bytes"
    );
    assert_eq!(
        fs::read_to_string(capture_path.with_extension("kind")).expect("capture kind"),
        "codex_turn_input"
    );
}

#[test]
fn agent_turn_backend_starts_codex_workspace_chat_threads_as_durable() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let log_path = temp.path().join("rpc-log.jsonl");
    let _bin_guard = EnvVarGuard::set("SPARK_CODEX_APP_SERVER_BIN", fake_codex_app_server_bin());
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_MODE", "default");
    let _log_guard = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_LOG", log_path.as_os_str());
    let _runtime_guard = EnvVarGuard::set(
        "ATTRACTOR_CODEX_RUNTIME_ROOT",
        temp.path().join("codex-runtime"),
    );
    let backend = RustLlmAgentTurnBackend::new();

    let output = backend
        .run_turn(AgentTurnRequest {
            conversation_id: "conversation-chat".to_string(),
            project_path: temp.path().to_string_lossy().into_owned(),
            prompt: "hello".to_string(),
            history: Vec::new(),
            provider: Some("codex".to_string()),
            model: Some("gpt-codex-test".to_string()),
            reasoning_effort: None,
            chat_mode: Some("chat".to_string()),
            metadata: BTreeMap::new(),
        })
        .expect("codex chat output");

    assert_eq!(output.final_assistant_text.as_deref(), Some("Ack"));
    let messages = fs::read_to_string(&log_path)
        .expect("rpc log")
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("json"))
        .collect::<Vec<_>>();
    let thread_start = messages
        .iter()
        .find(|message| message["method"] == json!("thread/start"))
        .expect("thread/start payload");
    assert_eq!(thread_start["params"]["ephemeral"], json!(false));
}

#[test]
fn codergen_backend_delivers_child_intervention_to_codex_app_server_turn() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let log_path = temp.path().join("rpc-log.jsonl");
    let _bin_guard = EnvVarGuard::set("SPARK_CODEX_APP_SERVER_BIN", fake_codex_app_server_bin());
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_MODE", "steerable");
    let _log_guard = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_LOG", log_path.as_os_str());
    let runtime_root = temp.path().join("codex-runtime");
    let _runtime_guard = EnvVarGuard::set("ATTRACTOR_CODEX_RUNTIME_ROOT", runtime_root.as_os_str());
    let broker = CodergenSessionInterventionBroker::default();
    let mut backend = RustLlmCodergenBackend::with_intervention_broker(broker.clone());
    let project_path = temp.path().to_path_buf();

    let run_handle = thread::spawn(move || {
        backend.run(CodergenBackendRequest {
            node_id: "task".to_string(),
            prompt: "Wait for intervention".to_string(),
            context: BTreeMap::new(),
            response_contract: String::new(),
            contract_repair_attempts: 0,
            timeout_seconds: None,
            write_contract: Default::default(),
            provider: "codex".to_string(),
            model: Some("gpt-codex-test".to_string()),
            reasoning_effort: None,
            repair_attempt: None,
            runtime_mode: CodergenRuntimeMode::agent(),
            project_path: Some(project_path),
            metadata: BTreeMap::from([
                ("spark.runtime.run_id".to_string(), json!("child-1")),
                ("spark.runtime.root_run_id".to_string(), json!("root-1")),
            ]),
            ..CodergenBackendRequest::default()
        })
    });

    wait_for_logged_method(&log_path, "turn/start");
    let intervention = broker.request_child_intervention(CodergenChildInterventionRequest {
        child_run_id: "child-1".to_string(),
        message: "Use the intervention".to_string(),
        parent_run_id: "parent-1".to_string(),
        parent_node_id: "manager".to_string(),
        root_run_id: "root-1".to_string(),
        reason: "operator".to_string(),
        source: "test".to_string(),
        cycle: None,
        target_node_id: Some("task".to_string()),
        provider: None,
        model: None,
        reasoning_effort: None,
    });

    assert_eq!(intervention.status, "delivered");
    assert_eq!(intervention.delivery_mode, "live_turn");
    let output = run_handle
        .join()
        .expect("codex codergen thread")
        .expect("codex codergen output");
    assert_eq!(output.response_text(), "Steered");
    let messages = fs::read_to_string(&log_path)
        .expect("rpc log")
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("json"))
        .collect::<Vec<_>>();
    let turn_steer = messages
        .iter()
        .find(|message| message["method"] == json!("turn/steer"))
        .expect("turn/steer");
    assert_eq!(turn_steer["params"]["threadId"], json!("thread-steer"));
    assert_eq!(turn_steer["params"]["expectedTurnId"], json!("turn-steer"));
    assert_eq!(
        turn_steer["params"]["input"][0]["text"],
        json!("Use the intervention")
    );
}

trait ResponseText {
    fn response_text(&self) -> String;
}

impl ResponseText for spark_agent_adapter::CodergenBackendOutput {
    fn response_text(&self) -> String {
        match &self.response {
            spark_agent_adapter::codergen::CodergenBackendResponse::Text(text) => text.clone(),
            spark_agent_adapter::codergen::CodergenBackendResponse::Boolean(value) => {
                value.to_string()
            }
            spark_agent_adapter::codergen::CodergenBackendResponse::Outcome(outcome) => {
                outcome.notes.clone()
            }
        }
    }
}

fn utility_call(provider: &str, metadata: Value) -> spark_agent_adapter::UtilityCall {
    spark_agent_adapter::UtilityCall {
        provider: Some(provider.to_string()),
        model: Some("utility-model".to_string()),
        reasoning_effort: Some("low".to_string()),
        instructions: "Name the thread.".to_string(),
        input: "First message".to_string(),
        metadata: serde_json::from_value(metadata).expect("metadata"),
        timeout: Duration::from_secs(5),
    }
}

#[test]
fn utility_cli_commands_are_one_shot_without_tools_sessions_or_project() {
    let temp = tempfile::tempdir().expect("tempdir");
    let work_dir = temp.path().join("work");
    let output = work_dir.join("output.txt");
    let metadata = json!({"spark.execution.settings": {
        "model_settings": {"reasoning_summary": "concise", "service_tier": "fast"},
        "configuration": {"agents": {"native": {
            "claude_binary": "/opt/claude", "codex_binary": "/opt/codex",
            "codex_runtime_root": temp.path().join("codex-runtime"),
            "claude_config_dir": temp.path().join("claude-config")
        }}}
    }});
    let args = |command: &std::process::Command| {
        command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
    };

    let claude = spark_agent_adapter::utility_cli_command(
        &utility_call("claude-code", metadata.clone()),
        &work_dir,
        &output,
    )
    .expect("claude command");
    assert_eq!(claude.get_program(), "/opt/claude");
    assert_eq!(claude.get_current_dir(), Some(work_dir.as_path()));
    let claude_args = args(&claude);
    for expected in [
        &["-p"][..],
        &["--setting-sources", ""],
        &["--tools", ""],
        &["--strict-mcp-config"],
        &["--no-session-persistence"],
        &["--system-prompt", "Name the thread."],
        &["--model", "utility-model"],
        &["--effort", "low"],
        &["--settings", r#"{"fastMode":true}"#],
    ] {
        assert!(
            claude_args
                .windows(expected.len())
                .any(|window| window == expected),
            "{expected:?} in {claude_args:?}"
        );
    }
    assert!(!claude_args.iter().any(|arg| arg == "--resume"));
    assert!(claude
        .get_envs()
        .any(|(key, value)| key == "CLAUDE_CONFIG_DIR"
            && value == Some(temp.path().join("claude-config").as_os_str())));

    // Standard, the unset tier, sets Claude Code fast mode off and sends Codex no tier.
    let mut standard = metadata.clone();
    standard["spark.execution.settings"]["model_settings"]["service_tier"] = Value::Null;
    let claude_standard = spark_agent_adapter::utility_cli_command(
        &utility_call("claude-code", standard.clone()),
        &work_dir,
        &output,
    )
    .expect("standard claude command");
    assert!(args(&claude_standard)
        .windows(2)
        .any(|window| window == ["--settings", r#"{"fastMode":false}"#]));
    let codex_standard = spark_agent_adapter::utility_cli_command(
        &utility_call("codex", standard),
        &work_dir,
        &output,
    )
    .expect("standard codex command");
    assert!(!args(&codex_standard)
        .iter()
        .any(|arg| arg.starts_with("service_tier")));
    // An explicit Standard reaches Codex by its name for it.
    let mut explicit = metadata.clone();
    explicit["spark.execution.settings"]["model_settings"]["service_tier"] = json!("standard");
    let codex_explicit = spark_agent_adapter::utility_cli_command(
        &utility_call("codex", explicit),
        &work_dir,
        &output,
    )
    .expect("explicit standard codex command");
    assert!(args(&codex_explicit)
        .windows(2)
        .any(|window| window == ["-c", "service_tier=\"default\""]));

    let codex = spark_agent_adapter::utility_cli_command(
        &utility_call("codex", metadata),
        &work_dir,
        &output,
    )
    .expect("codex command");
    assert_eq!(codex.get_program(), "/opt/codex");
    assert_eq!(codex.get_current_dir(), Some(work_dir.as_path()));
    let codex_args = args(&codex);
    for expected in [
        &[
            "exec",
            "--ephemeral",
            "--sandbox",
            "read-only",
            "--skip-git-repo-check",
        ][..],
        &["-C", work_dir.to_str().unwrap()],
        &["-o", output.to_str().unwrap()],
        &["-c", "developer_instructions=\"Name the thread.\""],
        &["-m", "utility-model"],
        &["-c", "model_reasoning_effort=\"low\""],
        &["-c", "model_reasoning_summary=\"concise\""],
        &["-c", "service_tier=\"fast\""],
    ] {
        assert!(
            codex_args
                .windows(expected.len())
                .any(|window| window == expected),
            "{expected:?} in {codex_args:?}"
        );
    }
    assert_eq!(codex_args.last().map(String::as_str), Some("-"));
}

#[cfg(unix)]
#[test]
fn utility_cli_call_runs_outside_the_project_and_surfaces_timeouts_and_failures() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().expect("tempdir");
    let script = |name: &str, body: &str| {
        let path = temp.path().join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("script");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod");
        path
    };
    let call = |binary: &Path, timeout: Duration| {
        let mut call = utility_call(
            "claude-code",
            json!({"spark.execution.settings": {"configuration": {"agents": {"native": {"claude_binary": binary}}}}}),
        );
        call.timeout = timeout;
        call
    };

    let echo = script(
        "echo.sh",
        "read line; printf '%s from %s\\n' \"$line\" \"$(pwd)\"",
    );
    let text = spark_agent_adapter::run_utility_call(&call(&echo, Duration::from_secs(5)))
        .expect("utility text");
    let cwd = text
        .strip_prefix("First message from ")
        .expect("echoed input");
    assert!(!Path::new(cwd).exists(), "work directory is removed: {cwd}");
    assert_ne!(Path::new(cwd), std::env::current_dir().unwrap());

    let failing = script("fail.sh", "echo 'not logged in' >&2; exit 3");
    let error = spark_agent_adapter::run_utility_call(&call(&failing, Duration::from_secs(5)))
        .expect_err("failure");
    assert!(error.contains("not logged in"), "{error}");

    let slow = script("slow.sh", "sleep 5");
    let started = Instant::now();
    let error = spark_agent_adapter::run_utility_call(&call(&slow, Duration::from_millis(200)))
        .expect_err("timeout");
    assert!(error.contains("timed out"), "{error}");
    assert!(started.elapsed() < Duration::from_secs(3));

    let silent = script("silent.sh", "exit 0");
    let error = spark_agent_adapter::run_utility_call(&call(&silent, Duration::from_secs(5)))
        .expect_err("empty output");
    assert!(error.contains("no text"), "{error}");
}

/// A utility call through a shim, as npm installs Claude Code and Codex, that
/// starts the agent and outlives the call's timeout: the timeout stops the
/// agent too before the call returns and removes its directory. The agent is
/// this test binary, run again in that role.
#[test]
fn utility_cli_timeout_stops_the_agent_a_shim_started() {
    const AGENT_DIR: &str = "SPARK_UTILITY_SHIM_AGENT_DIR";
    const TEST: &str = "llm_backend_contracts::utility_cli_timeout_stops_the_agent_a_shim_started";
    if let Some(dir) = std::env::var_os(AGENT_DIR) {
        let dir = Path::new(&dir);
        let started = format!(
            "{}\n{}",
            std::process::id(),
            std::env::current_dir().unwrap().display()
        );
        fs::write(dir.join("agent.tmp"), started).unwrap();
        fs::rename(dir.join("agent.tmp"), dir.join("agent")).unwrap();
        thread::sleep(Duration::from_secs(60));
        return;
    }
    let temp = tempfile::tempdir().expect("tempdir");
    let exe = std::env::current_exe().unwrap();
    #[cfg(windows)]
    let shim = {
        let shim = temp.path().join("claude.cmd");
        let body = format!(
            "@set \"{AGENT_DIR}={}\"\r\n@\"{}\" --exact {TEST}\r\n",
            temp.path().display(),
            exe.display()
        );
        fs::write(&shim, body).expect("shim");
        shim
    };
    #[cfg(not(windows))]
    let shim = {
        use std::os::unix::fs::PermissionsExt;
        let shim = temp.path().join("claude");
        let body = format!(
            "#!/bin/sh\n{AGENT_DIR}='{}' '{}' --exact {TEST} & wait\n",
            temp.path().display(),
            exe.display()
        );
        fs::write(&shim, body).expect("shim");
        fs::set_permissions(&shim, fs::Permissions::from_mode(0o755)).expect("chmod");
        shim
    };
    let mut call = utility_call(
        "claude-code",
        json!({"spark.execution.settings": {"configuration": {"agents": {"native": {"claude_binary": shim}}}}}),
    );
    call.timeout = Duration::from_secs(5);

    let error = spark_agent_adapter::run_utility_call(&call).expect_err("timeout");

    assert!(error.contains("timed out"), "{error}");
    let agent = fs::read_to_string(temp.path().join("agent")).expect("the shim started the agent");
    let (pid, work_dir) = agent.split_once('\n').unwrap();
    assert!(
        !super::spark_exit_contracts::running(pid.parse().unwrap()),
        "the agent outlived the timeout"
    );
    assert!(!Path::new(work_dir).exists(), "{work_dir} is removed");
}

fn logged_codex_requests(log_path: &Path, method: &str) -> Vec<Value> {
    fs::read_to_string(log_path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|message| message["method"] == json!(method))
        .collect()
}

#[test]
fn codex_session_nodes_keep_a_resumable_thread_and_restart_one_that_fails_to_resume() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let log_path = temp.path().join("rpc-log.jsonl");
    let capture_path = temp.path().join("initial-context.txt");
    let _bin_guard = EnvVarGuard::set("SPARK_CODEX_APP_SERVER_BIN", fake_codex_app_server_bin());
    let _log_guard = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_LOG", log_path.as_os_str());
    let _runtime_guard = EnvVarGuard::set(
        "ATTRACTOR_CODEX_RUNTIME_ROOT",
        temp.path().join("codex-runtime"),
    );
    let thread_key = "spark.runtime.codex_app_server.thread_id";
    let session_request = |resume: &BTreeMap<String, Value>| {
        let mut request = codex_codergen_request(temp.path(), &capture_path, "work");
        request.metadata.insert(
            spark_agent_adapter::SESSION_NAME_METADATA_KEY.to_string(),
            json!("worker"),
        );
        request.metadata.extend(resume.clone());
        request
    };

    // A plain node's thread is throwaway.
    std::env::set_var("SPARK_FAKE_CODEX_APP_SERVER_MODE", "default");
    let plain = RustLlmCodergenBackend::new()
        .run(codex_codergen_request(temp.path(), &capture_path, "work"))
        .expect("plain node");
    assert!(plain.resume_metadata.is_empty());
    assert_eq!(
        logged_codex_requests(&log_path, "thread/start")[0]["params"]["ephemeral"],
        json!(true)
    );

    // A session node keeps its thread, and the next node resumes it in a
    // new app-server process.
    fs::remove_file(&log_path).unwrap();
    let first = RustLlmCodergenBackend::new()
        .run(session_request(&BTreeMap::new()))
        .expect("first session node");
    assert_eq!(
        logged_codex_requests(&log_path, "thread/start")[0]["params"]["ephemeral"],
        json!(false)
    );
    assert_eq!(first.resume_metadata[thread_key], json!("thread-test"));
    fs::remove_file(&log_path).unwrap();
    RustLlmCodergenBackend::new()
        .run(session_request(&first.resume_metadata))
        .expect("resumed session node");
    assert_eq!(
        logged_codex_requests(&log_path, "thread/resume")[0]["params"]["threadId"],
        json!("thread-test")
    );
    assert!(logged_codex_requests(&log_path, "thread/start").is_empty());

    // A thread that cannot be resumed is replaced by a fresh persistent one.
    fs::remove_file(&log_path).unwrap();
    std::env::set_var("SPARK_FAKE_CODEX_APP_SERVER_MODE", "thread-resume-error");
    let reset_streamed = Arc::new(Mutex::new(Vec::new()));
    let reset_sink = {
        let reset_streamed = Arc::clone(&reset_streamed);
        Arc::new(move |event: spark_agent_adapter::CodergenStreamEvent| {
            reset_streamed.lock().expect("events").push(event);
        }) as spark_agent_adapter::CodergenEventSink
    };
    let reset = RustLlmCodergenBackend::new()
        .run_with_event_sink(session_request(&first.resume_metadata), Some(reset_sink))
        .expect("restarted session node");
    std::env::remove_var("SPARK_FAKE_CODEX_APP_SERVER_MODE");
    assert!(matches!(
        reset.response,
        spark_agent_adapter::CodergenBackendResponse::Text(_)
    ));
    assert!(reset.events.iter().any(|event| matches!(
        event,
        spark_agent_adapter::CodergenStreamEvent::ContinuityReset {
            session: Some(session),
            ..
        } if session == "worker"
    )));
    // Live prefix contract still holds across the continuity-reset retry: the
    // suppressed first-attempt thread_resume_failure error does not leak into
    // the sink or shift the prefix ahead of ContinuityReset and RequestCompleted.
    let reset_streamed = reset_streamed.lock().expect("events");
    assert_eq!(reset_streamed.len(), reset.events.len() - 2);
    for (streamed_event, batch_event) in reset_streamed.iter().zip(reset.events.iter()) {
        assert_eq!(streamed_event, batch_event);
    }
    assert_eq!(
        logged_codex_requests(&log_path, "thread/start")[0]["params"]["ephemeral"],
        json!(false)
    );
    assert_eq!(reset.resume_metadata[thread_key], json!("thread-test"));
}
