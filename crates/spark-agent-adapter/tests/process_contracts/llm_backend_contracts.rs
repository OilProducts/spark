use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use spark_agent_adapter::{
    ActiveCodergenSession, AgentRequestUserInputAnswerRequest, AgentTurnBackend, AgentTurnRequest,
    AssistantTurn, CodergenBackend, CodergenBackendRequest, CodergenChildInterventionRequest,
    CodergenRuntimeMode, CodergenSessionInterventionBroker, ExecutionEnvironment, HistoryTurn,
    ProviderProfile, RustLlmAgentTurnBackend, RustLlmCodergenBackend, Session, SessionConfig,
    SessionState, UserTurn,
};
use spark_common::events::{TurnStreamChannel, TurnStreamEventKind};
use unified_llm_adapter::{
    stream_events, ActiveLlmProfile, AdapterError, AdapterErrorKind, Client, ContentPart,
    FinishReason, Message, MessageRole, ProviderAdapter, Request, Response, StreamEvent,
    StreamEventType, StreamEvents, ToolCall, Usage,
};

use super::test_support::ENV_LOCK;

fn tool_names(request: &Request) -> Vec<String> {
    request.tools.iter().map(|tool| tool.name.clone()).collect()
}

fn tool_parameters(request: &Request, name: &str) -> Value {
    request
        .tools
        .iter()
        .find(|tool| tool.name == name)
        .and_then(|tool| tool.parameters.clone())
        .expect("tool parameters")
}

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
        llm_profile: None,
        reasoning_effort: Some("HIGH".to_string()),
        repair_attempt: None,
        runtime_mode: Default::default(),
        project_path: Some(project_path.to_path_buf()),
        metadata: BTreeMap::from([(
            "spark.runtime.initial_context_path".to_string(),
            json!(capture_path.to_string_lossy().to_string()),
        )]),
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
        provider: Some("openrouter".to_string()),
        model: Some("openrouter/model".to_string()),
        llm_profile: Some("implementation".to_string()),
        reasoning_effort: Some("HIGH".to_string()),
        chat_mode: Some("agent".to_string()),
        metadata: BTreeMap::from([("caller".to_string(), json!("workspace"))]),
    };

    let encoded = serde_json::to_value(&request).expect("serialize request");
    assert_eq!(encoded["conversation_id"], "conversation-contract");
    assert_eq!(encoded["project_path"], "/repo");
    assert_eq!(encoded["prompt"], "Continue from here");
    assert_eq!(encoded["provider"], "openrouter");
    assert_eq!(encoded["model"], "openrouter/model");
    assert_eq!(encoded["llm_profile"], "implementation");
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
        llm_profile: Some("implementation".to_string()),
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
    assert_eq!(encoded["llm_profile"], "implementation");
    assert_eq!(encoded["reasoning_effort"], "HIGH");
    assert_eq!(encoded["chat_mode"], "agent");
    assert_eq!(encoded["metadata"]["caller"], "workspace");

    let decoded: AgentRequestUserInputAnswerRequest =
        serde_json::from_value(encoded).expect("deserialize answer request");
    assert_eq!(decoded, request);
}

#[test]
fn codergen_backend_enters_rust_unified_llm_adapter_boundary() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let adapter: Arc<dyn ProviderAdapter> =
        Arc::new(RecordingAdapter::new("openai", Arc::clone(&calls)));
    let client = Client::from_adapters(vec![adapter], None).expect("client");
    let mut backend = RustLlmCodergenBackend::new(client);

    let output = backend
        .run(CodergenBackendRequest {
            node_id: "task".to_string(),
            prompt: "Write the runtime note".to_string(),
            context: BTreeMap::new(),
            response_contract: "decision_envelope".to_string(),
            contract_repair_attempts: 0,
            timeout_seconds: None,
            write_contract: Default::default(),
            provider: "OpenAI".to_string(),
            model: Some("gpt-boundary".to_string()),
            llm_profile: None,
            reasoning_effort: Some("HIGH".to_string()),
            repair_attempt: None,
            runtime_mode: Default::default(),
            project_path: None,
            metadata: BTreeMap::new(),
        })
        .expect("codergen output");

    assert_eq!(output.response_text(), "adapter response for gpt-boundary");
    assert_eq!(output.usage.expect("usage").total_tokens, 7);
    let requests = calls.lock().expect("calls");
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.provider.as_deref(), Some("openai"));
    assert_eq!(request.model, "gpt-boundary");
    assert_eq!(
        request.messages,
        vec![Message::user("Write the runtime note")]
    );
    assert_eq!(request.reasoning_effort.as_deref(), Some("HIGH"));
    assert_eq!(
        request.metadata["spark.runtime.backend"],
        json!("rust_unified_llm_adapter")
    );
    assert_eq!(request.metadata["spark.runtime.source"], json!("codergen"));
    assert_eq!(request.metadata["spark.runtime.provider"], json!("openai"));
    assert_eq!(
        request.metadata["spark.runtime.model"],
        json!("gpt-boundary")
    );
    assert!(!request.metadata.contains_key("spark.runtime.llm_profile"));
    assert_eq!(
        request.metadata["spark.runtime.reasoning_effort"],
        json!("HIGH")
    );
    assert_eq!(
        request.metadata["spark.runtime.response_contract"],
        json!("decision_envelope")
    );
    assert_eq!(
        request.metadata["spark.runtime.provider_selector"],
        json!("OpenAI")
    );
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
    let client = Client::new();
    let mut backend = RustLlmCodergenBackend::new(client);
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
            llm_profile: None,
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
        })
        .expect("codergen output");

    assert_eq!(output.response_text(), "Ack");
    assert_eq!(output.usage.expect("usage").total_tokens, 3);
    assert!(output.events.iter().any(|event| {
        event.event_type == "codex_app_server_session_event"
            && event.payload["turn_stream_event"]["source"]["backend"] == json!("codex_app_server")
            && event.payload["turn_stream_event"]["source"]["app_thread_id"] == json!("thread-test")
            && event.payload["turn_stream_event"]["source"]["app_turn_id"] == json!("turn-test")
    }));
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
        fs::read_to_string(capture_path).expect("initial context"),
        turn_start["params"]["input"][0]["text"]
            .as_str()
            .expect("turn input text")
    );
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
        let mut backend = RustLlmCodergenBackend::new(Client::new());
        assert!(backend
            .run(codex_codergen_request(
                temp.path(),
                &capture_path,
                "must not be captured",
            ))
            .is_err());
        assert!(!capture_path.exists(), "{mode} created an artifact");
    }

    std::env::set_var("SPARK_FAKE_CODEX_APP_SERVER_MODE", "thread-resume-error");
    let capture_path = temp.path().join("resume-context.txt");
    let mut request = codex_codergen_request(temp.path(), &capture_path, "must not be captured");
    request.metadata.insert(
        "spark.runtime.codex_app_server.thread_id".to_string(),
        json!("thread-existing"),
    );
    let mut backend = RustLlmCodergenBackend::new(Client::new());
    let output = backend.run(request).expect("resume failure is an outcome");
    assert!(matches!(
        output.response,
        spark_agent_adapter::CodergenBackendResponse::Outcome(_)
    ));
    assert!(!capture_path.exists());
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
        Arc::new(move |event: spark_agent_adapter::CodergenEvent| {
            captured_events.lock().expect("events").push(event)
        }) as spark_agent_adapter::CodergenEventSink
    };
    let mut backend = RustLlmCodergenBackend::new(Client::new());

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
    assert!(captured_events.lock().expect("events").iter().any(|event| {
        event.event_type == "initial_context_captured"
            && event.payload["context_capture_kind"] == json!("codex_turn_input")
    }));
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
    let mut backend = RustLlmCodergenBackend::new(Client::new());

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
    let mut backend = RustLlmCodergenBackend::new(Client::new());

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
        fs::read(capture_path).expect("capture"),
        b"first request bytes"
    );
}

#[test]
fn codergen_backend_agent_mode_uses_rust_session_boundary() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let adapter: Arc<dyn ProviderAdapter> = Arc::new(RecordingAdapter::new(
        "openai_compatible",
        Arc::clone(&calls),
    ));
    let client = Client::from_adapters(vec![adapter], None).expect("client");
    let mut backend = RustLlmCodergenBackend::new(client);

    let output = backend
        .run(CodergenBackendRequest {
            node_id: "agent_task".to_string(),
            prompt: "Inspect the workspace before answering".to_string(),
            context: BTreeMap::new(),
            response_contract: "decision_envelope".to_string(),
            contract_repair_attempts: 1,
            timeout_seconds: Some(30.0),
            write_contract: Default::default(),
            provider: "openai-compatible".to_string(),
            model: Some("agent-model".to_string()),
            llm_profile: None,
            reasoning_effort: Some("HIGH".to_string()),
            repair_attempt: None,
            runtime_mode: CodergenRuntimeMode {
                requires_tools: true,
                requires_steering: true,
                requires_child_intervention: true,
                requires_session_events: true,
                ..CodergenRuntimeMode::agent()
            },
            project_path: Some("/repo".into()),
            metadata: BTreeMap::from([("caller".to_string(), json!("codergen-test"))]),
        })
        .expect("agent codergen output");

    assert_eq!(output.response_text(), "adapter response for agent-model");
    assert_eq!(output.usage.expect("usage").total_tokens, 7);
    let session_event_categories = output
        .events
        .iter()
        .filter(|event| event.event_type == "rust_agent_session_event")
        .map(|event| event.payload["category"].as_str().unwrap_or(""))
        .collect::<Vec<_>>();
    assert!(session_event_categories.contains(&"lifecycle"));
    assert!(session_event_categories.contains(&"user_input"));
    assert!(session_event_categories.contains(&"assistant_text"));
    assert!(session_event_categories.contains(&"usage"));
    assert!(session_event_categories.contains(&"processing"));
    assert!(output.events.iter().any(|event| {
        event.event_type == "rust_agent_session_event"
            && event.payload["kind"] == json!("session_start")
    }));
    assert!(output.events.iter().any(|event| {
        event.event_type == "rust_agent_session_event"
            && event.payload["kind"] == json!("session_end")
    }));
    assert!(output.events.iter().any(|event| {
        event.event_type == "rust_agent_session_event"
            && event
                .payload
                .get("turn_stream_event")
                .is_some_and(|turn_stream_event| {
                    turn_stream_event["kind"] == json!("content_completed")
                        && turn_stream_event["channel"] == json!("assistant")
                })
    }));
    let completion = output
        .events
        .iter()
        .find(|event| event.event_type == "rust_agent_adapter_request_completed")
        .expect("completion event");
    assert_eq!(
        completion.payload["provider_selector"],
        json!("openai-compatible")
    );
    assert_eq!(completion.payload["provider"], json!("openai_compatible"));
    assert_eq!(completion.payload["model_selector"], json!("agent-model"));
    assert_eq!(completion.payload["model"], json!("agent-model"));
    assert_eq!(completion.payload["reasoning_effort"], json!("HIGH"));
    assert_eq!(
        completion.payload["response_contract"],
        json!("decision_envelope")
    );
    assert_eq!(completion.payload["timeout_seconds"], json!(30.0));
    assert_eq!(completion.payload["runtime_mode"]["mode"], json!("agent"));
    let requests = calls.lock().expect("calls");
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.provider.as_deref(), Some("openai_compatible"));
    assert_eq!(request.model, "agent-model");
    assert_eq!(request.messages.len(), 2);
    assert!(request.messages[0].text().contains("OpenAI-compatible"));
    assert_eq!(
        request.messages[1],
        Message::user("Inspect the workspace before answering")
    );
    assert_eq!(
        tool_names(request),
        [
            "read_file",
            "apply_patch",
            "write_file",
            "shell",
            "grep",
            "glob",
            "spawn_agent",
            "send_input",
            "wait",
            "close_agent",
        ]
    );
    assert_eq!(request.metadata["caller"], json!("codergen-test"));
    assert_eq!(
        request.metadata["spark.runtime.source"],
        json!("agent_turn")
    );
    assert_eq!(
        request.metadata["spark.runtime.codergen.node_id"],
        json!("agent_task")
    );
    assert_eq!(
        request.metadata["spark.runtime.codergen.response_contract"],
        json!("decision_envelope")
    );
    assert_eq!(
        request.metadata["spark.runtime.codergen.timeout_seconds"],
        json!(30.0)
    );
    assert_eq!(
        request.metadata["spark.runtime.codergen.runtime_mode"]["mode"],
        json!("agent")
    );
    assert_eq!(
        request.metadata["spark.runtime.codergen.write_contract"]["allowed_keys"],
        json!([])
    );
}

#[test]
fn codergen_backend_agent_mode_delivers_child_intervention_to_active_session() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let intervention_results = Arc::new(Mutex::new(Vec::new()));
    let broker = CodergenSessionInterventionBroker::default();
    let adapter: Arc<dyn ProviderAdapter> = Arc::new(InterventionDuringStreamAdapter::new(
        "openai",
        Arc::clone(&calls),
        broker.clone(),
        Arc::clone(&intervention_results),
    ));
    let client = Client::from_adapters(vec![adapter], None).expect("client");
    let mut backend = RustLlmCodergenBackend::with_intervention_broker(client, broker.clone());

    let output = backend
        .run(CodergenBackendRequest {
            node_id: "agent_task".to_string(),
            prompt: "Run the implementation task".to_string(),
            context: BTreeMap::new(),
            response_contract: String::new(),
            contract_repair_attempts: 0,
            timeout_seconds: None,
            write_contract: Default::default(),
            provider: "OpenAI".to_string(),
            model: Some("gpt-steer".to_string()),
            llm_profile: None,
            reasoning_effort: Some("medium".to_string()),
            repair_attempt: None,
            runtime_mode: CodergenRuntimeMode::agent(),
            project_path: Some("/repo".into()),
            metadata: BTreeMap::from([
                ("caller".to_string(), json!("intervention-test")),
                ("spark.runtime.run_id".to_string(), json!("child-1")),
                ("spark.runtime.root_run_id".to_string(), json!("root-1")),
                (
                    "spark.runtime.conversation_id".to_string(),
                    json!("intervention-delivered"),
                ),
            ]),
        })
        .expect("agent codergen output");

    assert_eq!(output.response_text(), "final answer after steering");
    let results = intervention_results.lock().expect("intervention results");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].status, "delivered");
    assert_eq!(results[0].delivery_mode, "live_turn");
    assert_eq!(results[0].message, "Sent to the running agent turn.");
    assert_eq!(results[0].reason, "scope check");
    assert_eq!(results[0].target_node_id.as_deref(), Some("agent_task"));
    drop(results);

    let requests = calls.lock().expect("calls");
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[1].messages.last(),
        Some(&Message::user("Please keep the current change bounded."))
    );
    drop(requests);

    // The live message is shown delivered once, before the model reads it.
    let kinds = output
        .events
        .iter()
        .filter(|event| event.event_type == "rust_agent_session_event")
        .map(|event| event.payload["kind"].as_str().unwrap_or_default())
        .collect::<Vec<_>>();
    let delivered = kinds
        .iter()
        .position(|kind| *kind == "user_message_delivered")
        .expect("delivered event");
    let injected = kinds
        .iter()
        .position(|kind| *kind == "steering_injected")
        .expect("steering event");
    assert!(delivered < injected, "{kinds:?}");
    assert_eq!(
        kinds
            .iter()
            .filter(|kind| **kind == "user_message_delivered")
            .count(),
        1
    );
    let delivered_event = output
        .events
        .iter()
        .find(|event| event.payload["kind"] == json!("user_message_delivered"))
        .unwrap();
    let turn_event = &delivered_event.payload["turn_stream_event"];
    assert_eq!(
        turn_event["message"],
        json!("Please keep the current change bounded.")
    );
    assert_eq!(turn_event["status"], json!("delivered"));
    let message_id = turn_event["source"]["item_id"]
        .as_str()
        .expect("message id");
    let steering_event = output
        .events
        .iter()
        .find(|event| event.payload["kind"] == json!("steering_injected"))
        .unwrap();
    let data = &steering_event.payload["session_event"]["data"];
    assert_eq!(
        data["content"],
        json!("Please keep the current change bounded.")
    );
    assert_eq!(data["item_id"], json!(message_id));

    let inactive = broker.request_child_intervention(CodergenChildInterventionRequest {
        child_run_id: "child-1".to_string(),
        message: "late".to_string(),
        parent_run_id: "parent-1".to_string(),
        parent_node_id: "manager".to_string(),
        root_run_id: "root-1".to_string(),
        reason: String::new(),
        source: "manager_loop".to_string(),
        cycle: None,
        target_node_id: Some("agent_task".to_string()),
        provider: None,
        model: None,
        llm_profile: None,
        reasoning_effort: None,
    });
    assert_eq!(inactive.status, "rejected");
    assert_eq!(inactive.reason, "backend_steering_unsupported");
}

#[test]
fn codergen_backend_agent_mode_rejects_stale_child_run_intervention() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let intervention_results = Arc::new(Mutex::new(Vec::new()));
    let broker = CodergenSessionInterventionBroker::default();
    let adapter: Arc<dyn ProviderAdapter> =
        Arc::new(InterventionDuringStreamAdapter::with_request(
            "openai",
            Arc::clone(&calls),
            broker.clone(),
            Arc::clone(&intervention_results),
            intervention_request("stale-child", "root-1", Some("agent_task")),
        ));
    let client = Client::from_adapters(vec![adapter], None).expect("client");
    let mut backend = RustLlmCodergenBackend::with_intervention_broker(client, broker);

    let output = backend
        .run(CodergenBackendRequest {
            node_id: "agent_task".to_string(),
            prompt: "Run the implementation task".to_string(),
            context: BTreeMap::new(),
            response_contract: String::new(),
            contract_repair_attempts: 0,
            timeout_seconds: None,
            write_contract: Default::default(),
            provider: "OpenAI".to_string(),
            model: Some("gpt-steer".to_string()),
            llm_profile: None,
            reasoning_effort: Some("medium".to_string()),
            repair_attempt: None,
            runtime_mode: CodergenRuntimeMode::agent(),
            project_path: Some("/repo".into()),
            metadata: BTreeMap::from([
                ("spark.runtime.run_id".to_string(), json!("child-1")),
                ("spark.runtime.root_run_id".to_string(), json!("root-1")),
                (
                    "spark.runtime.conversation_id".to_string(),
                    json!("intervention-stale"),
                ),
            ]),
        })
        .expect("agent codergen output");

    assert_eq!(
        output.response_text(),
        "intermediate answer before steering"
    );
    let results = intervention_results.lock().expect("intervention results");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].status, "rejected");
    assert_eq!(results[0].reason, "backend_steering_unsupported");
    assert!(results[0].message.contains("intervention child run"));
    assert_eq!(calls.lock().expect("calls").len(), 1);
    assert!(!output.events.iter().any(|event| {
        event.event_type == "rust_agent_session_event"
            && event.payload["kind"] == json!("steering_injected")
    }));
}

#[test]
fn codergen_backend_agent_mode_rejects_target_mismatch_intervention() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let intervention_results = Arc::new(Mutex::new(Vec::new()));
    let broker = CodergenSessionInterventionBroker::default();
    let adapter: Arc<dyn ProviderAdapter> =
        Arc::new(InterventionDuringStreamAdapter::with_request(
            "openai",
            Arc::clone(&calls),
            broker.clone(),
            Arc::clone(&intervention_results),
            intervention_request("child-1", "root-1", Some("other_task")),
        ));
    let client = Client::from_adapters(vec![adapter], None).expect("client");
    let mut backend = RustLlmCodergenBackend::with_intervention_broker(client, broker);

    let output = backend
        .run(CodergenBackendRequest {
            node_id: "agent_task".to_string(),
            prompt: "Run the implementation task".to_string(),
            context: BTreeMap::new(),
            response_contract: String::new(),
            contract_repair_attempts: 0,
            timeout_seconds: None,
            write_contract: Default::default(),
            provider: "OpenAI".to_string(),
            model: Some("gpt-steer".to_string()),
            llm_profile: None,
            reasoning_effort: Some("medium".to_string()),
            repair_attempt: None,
            runtime_mode: CodergenRuntimeMode::agent(),
            project_path: Some("/repo".into()),
            metadata: BTreeMap::from([
                ("spark.runtime.run_id".to_string(), json!("child-1")),
                ("spark.runtime.root_run_id".to_string(), json!("root-1")),
                (
                    "spark.runtime.conversation_id".to_string(),
                    json!("intervention-mismatch"),
                ),
            ]),
        })
        .expect("agent codergen output");

    assert_eq!(
        output.response_text(),
        "intermediate answer before steering"
    );
    let results = intervention_results.lock().expect("intervention results");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].status, "rejected");
    assert_eq!(results[0].reason, "backend_steering_unsupported");
    assert_eq!(results[0].target_node_id.as_deref(), Some("other_task"));
    assert!(results[0].message.contains("target node"));
    assert_eq!(calls.lock().expect("calls").len(), 1);
    assert!(!output.events.iter().any(|event| {
        event.event_type == "rust_agent_session_event"
            && event.payload["kind"] == json!("steering_injected")
    }));
}

#[test]
fn codergen_broker_routes_overlapping_active_sessions_by_child_root_and_target() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let adapter: Arc<dyn ProviderAdapter> =
        Arc::new(RecordingAdapter::new("openai", Arc::clone(&calls)));
    let client = Client::from_adapters(vec![adapter], None).expect("client");
    let broker = CodergenSessionInterventionBroker::default();
    let mut first_session = codergen_intervention_session("child-1", "root-1", "gpt-first");
    let mut second_session = codergen_intervention_session("child-2", "root-1", "gpt-second");
    let _first_guard = broker.register(active_codergen_session(
        &mut first_session,
        "first_task",
        "child-1",
        "root-1",
        "gpt-first",
    ));
    let _second_guard = broker.register(active_codergen_session(
        &mut second_session,
        "second_task",
        "child-2",
        "root-1",
        "gpt-second",
    ));

    let first_result = broker.request_child_intervention(intervention_request(
        "child-1",
        "root-1",
        Some("first_task"),
    ));
    let second_result = broker.request_child_intervention(intervention_request(
        "child-2",
        "root-1",
        Some("second_task"),
    ));

    assert_eq!(first_result.status, "delivered");
    assert_eq!(second_result.status, "delivered");
    first_session
        .process_input(&client, "start first task")
        .expect("first session completes");
    second_session
        .process_input(&client, "start second task")
        .expect("second session completes");

    let calls = calls.lock().expect("calls");
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].model, "gpt-first");
    assert_eq!(
        calls[0].messages.last(),
        Some(&Message::user("Please keep the current change bounded."))
    );
    assert_eq!(calls[1].model, "gpt-second");
    assert_eq!(
        calls[1].messages.last(),
        Some(&Message::user("Please keep the current change bounded."))
    );
}

#[test]
fn codergen_broker_rejects_late_intervention_after_close_error_or_abort_while_registered() {
    #[derive(Clone, Copy)]
    enum TerminalAction {
        Close,
        Error,
        Abort,
    }

    let cases = [
        ("explicit_close", TerminalAction::Close),
        ("unrecoverable_error", TerminalAction::Error),
        ("abort", TerminalAction::Abort),
    ];
    for (case, action) in cases {
        let child_run_id = format!("child-{case}");
        let mut session = codergen_intervention_session(&child_run_id, "root-1", "gpt-stale");
        let broker = CodergenSessionInterventionBroker::default();
        let _guard = broker.register(active_codergen_session(
            &mut session,
            "agent_task",
            &child_run_id,
            "root-1",
            "gpt-stale",
        ));

        match action {
            TerminalAction::Close => session.close(),
            TerminalAction::Error => session.mark_unrecoverable_error("provider failed"),
            TerminalAction::Abort => session.abort(),
        }

        let late = broker.request_child_intervention(intervention_request(
            &child_run_id,
            "root-1",
            Some("agent_task"),
        ));
        assert_eq!(late.status, "rejected", "{case}");
        assert_eq!(late.reason, "backend_steering_unsupported", "{case}");
        assert!(
            late.message.contains("no longer accepting steering"),
            "{case}: {}",
            late.message
        );
    }
}

#[test]
fn codergen_broker_rejects_late_intervention_after_session_completion_while_registered() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let adapter: Arc<dyn ProviderAdapter> =
        Arc::new(RecordingAdapter::new("openai", Arc::clone(&calls)));
    let client = Client::from_adapters(vec![adapter], None).expect("client");
    let mut session = Session::new(
        ProviderProfile::new("openai", "gpt-late"),
        ExecutionEnvironment::default().with_metadata(BTreeMap::from([
            ("spark.runtime.run_id".to_string(), json!("child-1")),
            ("spark.runtime.root_run_id".to_string(), json!("root-1")),
        ])),
        SessionConfig::default(),
    );
    let broker = CodergenSessionInterventionBroker::default();
    let _guard = broker.register(ActiveCodergenSession {
        node_id: "agent_task".to_string(),
        child_run_id: Some("child-1".to_string()),
        root_run_id: Some("root-1".to_string()),
        provider: "openai".to_string(),
        model: Some("gpt-late".to_string()),
        llm_profile: None,
        reasoning_effort: None,
        project_path: None,
        metadata: BTreeMap::new(),
        steering: session.steering_handle(),
        live_turn: None,
    });

    session
        .process_input(&client, "finish the task")
        .expect("session completes");
    assert_eq!(session.state, SessionState::Idle);

    let late = broker.request_child_intervention(intervention_request(
        "child-1",
        "root-1",
        Some("agent_task"),
    ));
    assert_eq!(late.status, "rejected");
    assert_eq!(late.reason, "backend_steering_unsupported");
    assert!(late.message.contains("no longer accepting steering"));
    assert_eq!(calls.lock().expect("calls").len(), 1);
    assert!(!session
        .history
        .iter()
        .any(|turn| matches!(turn, HistoryTurn::Steering(_))));
}

#[test]
fn codergen_backend_agent_mode_propagates_session_model_usage_update() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let adapter: Arc<dyn ProviderAdapter> =
        Arc::new(RecordingAdapter::new("openai", Arc::clone(&calls)));
    let client = Client::from_adapters(vec![adapter], None).expect("client");
    let mut backend = RustLlmCodergenBackend::new(client);

    let output = backend
        .run(CodergenBackendRequest {
            node_id: "agent_stream_usage".to_string(),
            prompt: "Use the streaming session path".to_string(),
            context: BTreeMap::new(),
            response_contract: String::new(),
            contract_repair_attempts: 0,
            timeout_seconds: None,
            write_contract: Default::default(),
            provider: "OpenAI".to_string(),
            model: Some("gpt-stream".to_string()),
            llm_profile: None,
            reasoning_effort: None,
            repair_attempt: None,
            runtime_mode: CodergenRuntimeMode::agent(),
            project_path: None,
            metadata: BTreeMap::new(),
        })
        .expect("agent codergen output");

    assert_eq!(output.response_text(), "adapter response for gpt-stream");
    assert_eq!(output.usage.expect("usage").total_tokens, 7);
    let usage_event = output
        .events
        .iter()
        .find(|event| {
            event.event_type == "rust_agent_session_event"
                && event.payload["kind"] == json!("model_usage_update")
        })
        .expect("session usage event");
    assert!(usage_event.payload.get("derived_from").is_none());
    assert_eq!(
        usage_event.payload["session_event"]["data"]["usage"]["total_tokens"],
        json!(7)
    );
    assert_eq!(
        usage_event.payload["turn_stream_event"]["token_usage"]["total"]["totalTokens"],
        json!(7)
    );
    assert_eq!(calls.lock().expect("calls").len(), 1);
}

#[test]
fn codergen_backend_agent_mode_uses_model_usage_update_when_final_text_is_empty() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let adapter: Arc<dyn ProviderAdapter> =
        Arc::new(UsageOnlyStreamAdapter::new("openai", Arc::clone(&calls)));
    let client = Client::from_adapters(vec![adapter], None).expect("client");
    let mut backend = RustLlmCodergenBackend::new(client);

    let output = backend
        .run(CodergenBackendRequest {
            node_id: "agent_usage_only".to_string(),
            prompt: "Return usage without content".to_string(),
            context: BTreeMap::new(),
            response_contract: String::new(),
            contract_repair_attempts: 0,
            timeout_seconds: None,
            write_contract: Default::default(),
            provider: "OpenAI".to_string(),
            model: Some("gpt-usage-only".to_string()),
            llm_profile: None,
            reasoning_effort: None,
            repair_attempt: None,
            runtime_mode: CodergenRuntimeMode::agent(),
            project_path: None,
            metadata: BTreeMap::new(),
        })
        .expect("agent codergen output");

    let spark_agent_adapter::codergen::CodergenBackendResponse::Outcome(outcome) = output.response
    else {
        panic!("empty final text should produce an observable failure outcome");
    };
    assert_eq!(outcome.status, attractor_core::OutcomeStatus::Error);
    assert_eq!(
        outcome.failure_kind,
        Some(attractor_core::FailureKind::Runtime)
    );
    assert!(outcome
        .failure_reason
        .contains("completed without assistant text"));
    let usage = output.usage.expect("usage from model_usage_update");
    assert_eq!(usage.input_tokens, 5);
    assert_eq!(usage.total_tokens, 5);
    assert_eq!(usage.cache_write_tokens, Some(6));
    assert_eq!(calls.lock().expect("calls").len(), 1);
}

#[test]
fn codergen_backend_agent_mode_keeps_tool_failures_model_visible_and_distinguishes_tool_events() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let adapter: Arc<dyn ProviderAdapter> = Arc::new(ToolFailureThenAnswerAdapter::new(
        "openai_compatible",
        Arc::clone(&calls),
    ));
    let client = Client::from_adapters(vec![adapter], None).expect("client");
    let mut backend = RustLlmCodergenBackend::new(client);
    let temp = tempfile::tempdir().expect("tempdir");

    let output = backend
        .run(CodergenBackendRequest {
            node_id: "agent_tool_task".to_string(),
            prompt: "Read the missing file and report back".to_string(),
            context: BTreeMap::new(),
            response_contract: "decision_envelope".to_string(),
            contract_repair_attempts: 1,
            timeout_seconds: Some(30.0),
            write_contract: Default::default(),
            provider: "openai-compatible".to_string(),
            model: Some("agent-tool-model".to_string()),
            llm_profile: None,
            reasoning_effort: Some("low".to_string()),
            repair_attempt: None,
            runtime_mode: CodergenRuntimeMode::agent(),
            project_path: Some(temp.path().to_path_buf()),
            metadata: BTreeMap::new(),
        })
        .expect("agent codergen output");

    assert_eq!(output.response_text(), "tool failure was visible");
    let requests = calls.lock().expect("calls");
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[0].messages.last().expect("first user message"),
        &Message::user("Read the missing file and report back")
    );
    let second_request = &requests[1];
    assert_eq!(second_request.messages.len(), 4);
    assert!(second_request.messages.iter().any(|message| {
        message.role == MessageRole::Assistant
            && message.content.iter().any(|part| {
                matches!(
                    part,
                    ContentPart::ToolCall { tool_call }
                        if tool_call.id == "call-missing" && tool_call.name == "read_file"
                )
            })
    }));
    assert!(second_request.messages.iter().any(|message| {
        message.role == MessageRole::Tool
            && message.content.iter().any(|part| {
                matches!(
                    part,
                    ContentPart::ToolResult { tool_result }
                        if tool_result.tool_call_id == "call-missing" && tool_result.is_error
                )
            })
    }));

    let model_tool_event = output
        .events
        .iter()
        .find(|event| {
            event.event_type == "rust_agent_session_event"
                && event.payload["category"] == json!("model_tool_call")
        })
        .expect("model tool event");
    assert_eq!(
        model_tool_event.payload["tool_event"]["kind"],
        json!("model_tool_call")
    );
    assert_eq!(
        model_tool_event.payload["tool_event"]["name"],
        json!("read_file")
    );
    let execution_tool_event = output
        .events
        .iter()
        .find(|event| {
            event.event_type == "rust_agent_session_event"
                && event.payload["category"] == json!("tool_execution")
                && event.payload["kind"] == json!("tool_call_end")
        })
        .expect("tool execution event");
    assert_eq!(
        execution_tool_event.payload["tool_event"]["kind"],
        json!("tool_call")
    );
    assert_eq!(
        execution_tool_event.payload["tool_event"]["status"],
        json!("failed")
    );
    assert!(
        execution_tool_event.payload["session_event"]["data"]["error"]
            .to_string()
            .contains("missing.txt")
    );
}

#[test]
fn codergen_backend_agent_mode_surfaces_provider_failures_with_session_error_events() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let adapter: Arc<dyn ProviderAdapter> = Arc::new(AuthFailingAdapter::new(
        "openai_compatible",
        Arc::clone(&calls),
    ));
    let client = Client::from_adapters(vec![adapter], None).expect("client");
    let mut backend = RustLlmCodergenBackend::new(client);

    let output = backend
        .run(CodergenBackendRequest {
            node_id: "agent_auth_task".to_string(),
            prompt: "Use the agent path".to_string(),
            context: BTreeMap::new(),
            response_contract: "decision_envelope".to_string(),
            contract_repair_attempts: 1,
            timeout_seconds: Some(10.0),
            write_contract: Default::default(),
            provider: "openai-compatible".to_string(),
            model: Some("agent-auth-model".to_string()),
            llm_profile: None,
            reasoning_effort: None,
            repair_attempt: None,
            runtime_mode: CodergenRuntimeMode::agent(),
            project_path: None,
            metadata: BTreeMap::new(),
        })
        .expect("provider failure is returned as codergen failure output");

    let spark_agent_adapter::codergen::CodergenBackendResponse::Outcome(outcome) = output.response
    else {
        panic!("provider failure should be a failure outcome");
    };
    assert_eq!(outcome.status, attractor_core::OutcomeStatus::Error);
    assert_eq!(
        outcome.failure_kind,
        Some(attractor_core::FailureKind::Runtime)
    );
    assert_eq!(outcome.retryable, Some(false));
    assert!(outcome
        .failure_reason
        .contains("AuthenticationError: missing API key"));
    let error_event = output
        .events
        .iter()
        .find(|event| {
            event.event_type == "rust_agent_session_event"
                && event.payload["category"] == json!("error")
        })
        .expect("session error event");
    assert_eq!(
        error_event.payload["session_event"]["data"]["error_kind"],
        json!("authentication")
    );
    assert_eq!(
        error_event.payload["session_event"]["data"]["retryable"],
        json!(false)
    );
    assert_eq!(
        error_event.payload["session_event"]["data"]["provider"],
        json!("openai_compatible")
    );
    assert!(output.events.iter().any(|event| {
        event.event_type == "rust_agent_session_event"
            && event.payload["kind"] == json!("session_end")
            && event.payload["session_event"]["data"]["reason"] == json!("unrecoverable_error")
    }));
    assert_eq!(calls.lock().expect("calls").len(), 1);
}

#[test]
fn agent_turn_backend_builds_session_and_preserves_metadata_and_output_contract() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let adapter: Arc<dyn ProviderAdapter> =
        Arc::new(RecordingAdapter::new("openai", Arc::clone(&calls)));
    let client = Client::from_adapters(vec![adapter], Some("OPENAI")).expect("client");
    let backend = RustLlmAgentTurnBackend::new(client);

    let output = backend
        .run_turn(AgentTurnRequest {
            conversation_id: "conversation-1".to_string(),
            project_path: "/repo".to_string(),
            prompt: "Plan the next step".to_string(),
            history: Vec::new(),
            provider: None,
            model: Some("gpt-agent".to_string()),
            llm_profile: None,
            reasoning_effort: Some("HIGH".to_string()),
            chat_mode: Some("agent".to_string()),
            metadata: BTreeMap::from([("caller".to_string(), json!("workspace"))]),
        })
        .expect("agent output");

    assert_eq!(
        output.final_assistant_text.as_deref(),
        Some("adapter response for gpt-agent")
    );
    let token_usage = output.token_usage.expect("usage");
    assert_eq!(
        token_usage,
        json!({
            "total": {
                "inputTokens": 3,
                "cachedInputTokens": 3,
                "outputTokens": 4,
                "totalTokens": 7
            },
            "last": {
                "inputTokens": 3,
                "cachedInputTokens": 3,
                "outputTokens": 4,
                "totalTokens": 7
            }
        })
    );
    assert!(token_usage.get("total_tokens").is_none());
    assert_eq!(output.token_usage_breakdown.as_ref(), Some(&token_usage));
    assert!(output.raw_log_lines.is_empty());
    assert!(output.thread_resume_failure.is_none());
    assert_eq!(
        output
            .events
            .iter()
            .map(|event| event.kind.clone())
            .collect::<Vec<_>>(),
        vec![
            TurnStreamEventKind::Other("session_start".to_string()),
            TurnStreamEventKind::Other("assistant_text_start".to_string()),
            TurnStreamEventKind::ContentDelta,
            TurnStreamEventKind::ContentCompleted,
            TurnStreamEventKind::TokenUsageUpdated,
            TurnStreamEventKind::TurnCompleted
        ]
    );
    assert_eq!(
        output.events[0].source.raw_kind.as_deref(),
        Some("session_start")
    );
    assert_eq!(output.events[1].channel, Some(TurnStreamChannel::Assistant));
    assert_eq!(
        output.events[1].source.raw_kind.as_deref(),
        Some("assistant_text_start")
    );
    assert_eq!(output.events[2].channel, Some(TurnStreamChannel::Assistant));
    assert_eq!(
        output.events[2].content_delta.as_deref(),
        Some("adapter response for gpt-agent")
    );
    assert_eq!(
        output.events[2].source.backend.as_deref(),
        Some("agent_session")
    );
    assert_eq!(
        output.events[2].source.raw_kind.as_deref(),
        Some("assistant_text_delta")
    );
    let requests = calls.lock().expect("calls");
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.provider.as_deref(), Some("openai"));
    assert_eq!(request.model, "gpt-agent");
    assert_eq!(request.messages.len(), 2);
    assert!(!request.messages[0].text().trim().is_empty());
    assert!(request.messages[0].text().contains("OpenAI coding agent"));
    assert!(request.messages[0].text().contains("apply_patch"));
    assert_eq!(request.messages[1], Message::user("Plan the next step"));
    assert_eq!(
        tool_names(request),
        [
            "read_file",
            "apply_patch",
            "write_file",
            "shell",
            "grep",
            "glob",
            "spawn_agent",
            "send_input",
            "wait",
            "close_agent",
        ]
    );
    assert_eq!(
        request.provider_options,
        BTreeMap::from([(
            "openai".to_string(),
            json!({"reasoning": {"effort": "HIGH"}})
        )])
    );
    assert_eq!(request.reasoning_effort.as_deref(), Some("HIGH"));
    assert_eq!(request.metadata["caller"], json!("workspace"));
    assert_eq!(
        request.metadata["spark.runtime.source"],
        json!("agent_turn")
    );
    assert_eq!(request.metadata["spark.runtime.provider"], json!("openai"));
    assert_eq!(request.metadata["spark.runtime.model"], json!("gpt-agent"));
    assert!(!request.metadata.contains_key("spark.runtime.llm_profile"));
    assert_eq!(
        request.metadata["spark.runtime.reasoning_effort"],
        json!("HIGH")
    );
    assert_eq!(
        request.metadata["spark.runtime.conversation_id"],
        json!("conversation-1")
    );
    assert_eq!(
        request.metadata["spark.runtime.project_path"],
        json!("/repo")
    );
    assert_eq!(request.metadata["spark.runtime.chat_mode"], json!("agent"));
    assert_eq!(
        request.metadata["spark.runtime.model_selector"],
        json!("gpt-agent")
    );
}

#[test]
fn agent_turn_backend_seeds_session_from_request_history_before_current_prompt() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let adapter: Arc<dyn ProviderAdapter> =
        Arc::new(RecordingAdapter::new("openai", Arc::clone(&calls)));
    let client = Client::from_adapters(vec![adapter], Some("OPENAI")).expect("client");
    let backend = RustLlmAgentTurnBackend::new(client);

    backend
        .run_turn(AgentTurnRequest {
            conversation_id: "conversation-history".to_string(),
            project_path: "/repo".to_string(),
            prompt: "Current question".to_string(),
            history: vec![
                HistoryTurn::User(UserTurn::new("Previous question")),
                HistoryTurn::Assistant(AssistantTurn::new("Previous answer")),
            ],
            provider: Some("openai".to_string()),
            model: Some("gpt-agent".to_string()),
            llm_profile: None,
            reasoning_effort: None,
            chat_mode: Some("agent".to_string()),
            metadata: BTreeMap::new(),
        })
        .expect("agent output");

    let requests = calls.lock().expect("calls");
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.messages.len(), 4);
    assert_eq!(request.messages[0].role, MessageRole::System);
    assert_eq!(request.messages[1], Message::user("Previous question"));
    assert_eq!(request.messages[2], Message::assistant("Previous answer"));
    assert_eq!(request.messages[3], Message::user("Current question"));
}

#[test]
fn agent_turn_backend_answers_request_user_input_through_rust_session_lifecycle() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let adapter: Arc<dyn ProviderAdapter> =
        Arc::new(RecordingAdapter::new("openai", Arc::clone(&calls)));
    let client = Client::from_adapters(vec![adapter], Some("OPENAI")).expect("client");
    let backend = RustLlmAgentTurnBackend::new(client);

    let output = backend
        .answer_request_user_input(AgentRequestUserInputAnswerRequest {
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
                "status": "answered",
                "questions": [
                    {
                        "id": "path_choice",
                        "header": "Path",
                        "question": "Which path should I take?",
                        "question_type": "MULTIPLE_CHOICE",
                        "options": [{"label": "Inline card"}],
                        "allow_other": true,
                        "is_secret": false
                    },
                    {
                        "id": "constraints",
                        "header": "Constraints",
                        "question": "What constraints matter?",
                        "question_type": "FREEFORM",
                        "options": [],
                        "allow_other": false,
                        "is_secret": false
                    }
                ]
            })),
            history: vec![
                HistoryTurn::User(UserTurn::new("Use request_user_input.")),
                HistoryTurn::Assistant(AssistantTurn::new("Which path should I take?")),
            ],
            provider: None,
            model: Some("gpt-agent".to_string()),
            llm_profile: None,
            reasoning_effort: Some("HIGH".to_string()),
            chat_mode: Some("agent".to_string()),
            metadata: BTreeMap::from([("caller".to_string(), json!("workspace"))]),
        })
        .expect("answer output");

    assert_eq!(
        output.final_assistant_text.as_deref(),
        Some("adapter response for gpt-agent")
    );
    assert!(output.thread_resume_failure.is_none());
    assert_eq!(
        output
            .events
            .iter()
            .map(|event| event.kind.clone())
            .collect::<Vec<_>>(),
        vec![
            TurnStreamEventKind::Other("session_start".to_string()),
            TurnStreamEventKind::Other("assistant_text_start".to_string()),
            TurnStreamEventKind::ContentDelta,
            TurnStreamEventKind::ContentCompleted,
            TurnStreamEventKind::TokenUsageUpdated,
            TurnStreamEventKind::TurnCompleted
        ]
    );
    let requests = calls.lock().expect("calls");
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.provider.as_deref(), Some("openai"));
    assert_eq!(request.model, "gpt-agent");
    assert_eq!(request.messages.len(), 4);
    assert_eq!(
        request.messages[1],
        Message::user("Use request_user_input.")
    );
    assert_eq!(
        request.messages[2],
        Message::assistant("Which path should I take?")
    );
    assert_eq!(request.messages[3].role, MessageRole::User);
    let answer_message = request.messages[3].text();
    assert!(answer_message.contains("Inline card"));
    assert!(answer_message.contains("Keep scope narrow"));
    assert_eq!(
        request.metadata["spark.runtime.source"],
        json!("request_user_input_answer")
    );
    assert_eq!(
        request.metadata["spark.runtime.request_user_input.request_id"],
        json!("request-1")
    );
    assert_eq!(
        request.metadata["spark.runtime.request_user_input.assistant_turn_id"],
        json!("assistant-turn-1")
    );
    assert_eq!(
        request.metadata["spark.runtime.request_user_input.answers"]["path_choice"],
        json!("Inline card")
    );
    assert_eq!(
        request.metadata["spark.runtime.request_user_input.answers"]["constraints"],
        json!("Keep scope narrow")
    );
    assert_eq!(
        request.metadata["spark.runtime.request_user_input"]["questions"][0]["question"],
        json!("Which path should I take?")
    );
    assert_eq!(
        request.metadata["spark.runtime.request_user_input"]["questions"][1]["question"],
        json!("What constraints matter?")
    );
    assert_eq!(
        request.metadata["spark.runtime.conversation_id"],
        json!("conversation-answer")
    );
    assert_eq!(
        request.metadata["spark.runtime.project_path"],
        json!("/repo")
    );
    assert_eq!(request.metadata["spark.runtime.chat_mode"], json!("agent"));
    assert_eq!(
        request.metadata["spark.runtime.reasoning_effort"],
        json!("HIGH")
    );
    assert_eq!(request.metadata["caller"], json!("workspace"));
}

#[test]
fn agent_turn_backend_answer_preserves_profile_selector_semantics() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let adapter: Arc<dyn ProviderAdapter> = Arc::new(RecordingAdapter::new(
        "openai_compatible",
        Arc::clone(&calls),
    ));
    let client = Client::new()
        .with_llm_profile_adapter(
            "implementation",
            ActiveLlmProfile::new("openai_compatible", Some("local-default".to_string())),
            adapter,
        )
        .expect("profile client");
    let backend = RustLlmAgentTurnBackend::new(client);

    backend
        .answer_request_user_input(AgentRequestUserInputAnswerRequest {
            form: None,
            conversation_id: "conversation-profile-answer".to_string(),
            project_path: "/repo".to_string(),
            request_id: "request-1".to_string(),
            assistant_turn_id: "assistant-turn-profile".to_string(),
            answers: BTreeMap::from([("path_choice".to_string(), "Inline card".to_string())]),
            request_user_input: Some(json!({
                "itemId": "request-1",
                "questions": [
                    {
                        "id": "path_choice",
                        "question": "Which path should I take?",
                        "options": [{"label": "Inline card"}]
                    }
                ]
            })),
            history: vec![HistoryTurn::Assistant(AssistantTurn::new(
                "Which path should I take?",
            ))],
            provider: None,
            model: None,
            llm_profile: Some("implementation".to_string()),
            reasoning_effort: None,
            chat_mode: Some("chat".to_string()),
            metadata: BTreeMap::new(),
        })
        .expect("answer output");

    let requests = calls.lock().expect("calls");
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.provider.as_deref(), Some("openai_compatible"));
    assert_eq!(request.model, "local-default");
    assert_eq!(
        tool_names(request),
        [
            "read_file",
            "apply_patch",
            "write_file",
            "shell",
            "grep",
            "glob",
            "spawn_agent",
            "send_input",
            "wait",
            "close_agent",
        ]
    );
    assert_eq!(
        request.provider_options,
        BTreeMap::from([("openai_compatible".to_string(), json!({}))])
    );
    assert_eq!(
        request.metadata["spark.runtime.source"],
        json!("request_user_input_answer")
    );
    assert_eq!(
        request.metadata["spark.runtime.llm_profile"],
        json!("implementation")
    );
    assert_eq!(
        request.metadata["spark.runtime.llm_profile_selector"],
        json!("implementation")
    );
    assert!(request
        .metadata
        .get("spark.runtime.provider_selector")
        .is_none());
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
    let backend = RustLlmAgentTurnBackend::new(Client::new());

    let output = backend
        .run_turn(AgentTurnRequest {
            conversation_id: "conversation-chat".to_string(),
            project_path: temp.path().to_string_lossy().into_owned(),
            prompt: "hello".to_string(),
            history: Vec::new(),
            provider: Some("codex".to_string()),
            model: Some("gpt-codex-test".to_string()),
            llm_profile: None,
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
fn agent_turn_backend_answer_reports_recoverable_resume_failure_as_output() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let adapter: Arc<dyn ProviderAdapter> =
        Arc::new(RecordingAdapter::new("openai", Arc::clone(&calls)));
    let client = Client::from_adapters(vec![adapter], Some("OPENAI")).expect("client");
    let backend = RustLlmAgentTurnBackend::new(client);

    let output = backend
        .answer_request_user_input(AgentRequestUserInputAnswerRequest {
            form: None,
            conversation_id: "conversation-answer".to_string(),
            project_path: "/repo".to_string(),
            request_id: "request-1".to_string(),
            assistant_turn_id: "assistant-turn-1".to_string(),
            answers: BTreeMap::from([("path_choice".to_string(), "Inline card".to_string())]),
            request_user_input: Some(json!({
                "request_id": "request-2",
                "status": "pending",
                "questions": [{"id": "path_choice", "question": "Which path?"}]
            })),
            history: Vec::new(),
            provider: None,
            model: Some("gpt-agent".to_string()),
            llm_profile: None,
            reasoning_effort: None,
            chat_mode: Some("agent".to_string()),
            metadata: BTreeMap::new(),
        })
        .expect("recoverable resume failure output");

    assert!(calls.lock().expect("calls").is_empty());
    let failure = output
        .thread_resume_failure
        .as_ref()
        .expect("thread resume failure");
    assert_eq!(
        failure.error_code.as_deref(),
        Some("request_user_input_id_mismatch")
    );
    assert_eq!(
        failure.details.as_ref().unwrap()["request_id"],
        json!("request-1")
    );
    assert_eq!(output.events.len(), 1);
    assert_eq!(output.events[0].kind, TurnStreamEventKind::Error);
    assert_eq!(
        output.events[0].source.item_id.as_deref(),
        Some("request-1")
    );
    assert_eq!(output.events[0].status.as_deref(), Some("failed"));
}

#[test]
fn agent_turn_backend_does_not_reuse_prior_history_as_current_final_text_after_stream_error() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let adapter: Arc<dyn ProviderAdapter> =
        Arc::new(ErroringStreamAdapter::new("openai", Arc::clone(&calls)));
    let client = Client::from_adapters(vec![adapter], Some("OPENAI")).expect("client");
    let backend = RustLlmAgentTurnBackend::new(client);

    let output = backend
        .run_turn(AgentTurnRequest {
            conversation_id: "conversation-history-error".to_string(),
            project_path: "/repo".to_string(),
            prompt: "Current question".to_string(),
            history: vec![
                HistoryTurn::User(UserTurn::new("Previous question")),
                HistoryTurn::Assistant(AssistantTurn::new("Previous answer")),
            ],
            provider: Some("openai".to_string()),
            model: Some("gpt-agent".to_string()),
            llm_profile: None,
            reasoning_effort: None,
            chat_mode: Some("agent".to_string()),
            metadata: BTreeMap::new(),
        })
        .expect("agent output");

    assert_eq!(calls.lock().expect("calls").len(), 1);
    assert_eq!(output.final_assistant_text, None);
    assert!(output
        .events
        .iter()
        .any(|event| event.kind == TurnStreamEventKind::Error));
    assert_eq!(
        output.token_usage,
        Some(json!({
            "total": {"inputTokens": 1, "cachedInputTokens": 0, "outputTokens": 1, "totalTokens": 2},
            "last": {"inputTokens": 1, "cachedInputTokens": 0, "outputTokens": 1, "totalTokens": 2},
        }))
    );
}

#[test]
fn agent_turn_backend_routes_llm_profile_through_session_boundary() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let adapter: Arc<dyn ProviderAdapter> = Arc::new(RecordingAdapter::new(
        "openai_compatible",
        Arc::clone(&calls),
    ));
    let client = Client::new()
        .with_llm_profile_adapter(
            "implementation",
            ActiveLlmProfile::new("openai_compatible", Some("local-default".to_string())),
            adapter,
        )
        .expect("profile client");
    let backend = RustLlmAgentTurnBackend::new(client);

    let output = backend
        .run_turn(AgentTurnRequest {
            conversation_id: "conversation-2".to_string(),
            project_path: "/repo".to_string(),
            prompt: "Use the selected profile".to_string(),
            history: Vec::new(),
            provider: None,
            model: None,
            llm_profile: Some("implementation".to_string()),
            reasoning_effort: None,
            chat_mode: Some("chat".to_string()),
            metadata: BTreeMap::new(),
        })
        .expect("agent output");

    assert_eq!(
        output.final_assistant_text.as_deref(),
        Some("adapter response for local-default")
    );
    let requests = calls.lock().expect("calls");
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.provider.as_deref(), Some("openai_compatible"));
    assert_eq!(request.model, "local-default");
    assert_eq!(request.messages.len(), 2);
    assert!(!request.messages[0].text().trim().is_empty());
    assert!(request.messages[0].text().contains("OpenAI-compatible"));
    assert!(request.messages[0].text().contains("apply_patch"));
    assert_eq!(
        request.messages[1],
        Message::user("Use the selected profile")
    );
    assert_eq!(
        tool_names(request),
        [
            "read_file",
            "apply_patch",
            "write_file",
            "shell",
            "grep",
            "glob",
            "spawn_agent",
            "send_input",
            "wait",
            "close_agent",
        ]
    );
    assert_eq!(
        request.metadata["spark.runtime.provider"],
        json!("openai_compatible")
    );
    assert_eq!(
        request.metadata["spark.runtime.llm_profile"],
        json!("implementation")
    );
    assert_eq!(
        request.metadata["spark.runtime.llm_profile_selector"],
        json!("implementation")
    );
    assert_eq!(
        request.metadata["spark.runtime.conversation_id"],
        json!("conversation-2")
    );
}

#[test]
fn agent_turn_backend_uses_anthropic_native_profile_at_adapter_boundary() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let adapter: Arc<dyn ProviderAdapter> =
        Arc::new(RecordingAdapter::new("anthropic", Arc::clone(&calls)));
    let client = Client::from_adapters(vec![adapter], None).expect("client");
    let backend = RustLlmAgentTurnBackend::new(client);

    backend
        .run_turn(AgentTurnRequest {
            conversation_id: "conversation-anthropic".to_string(),
            project_path: "/repo".to_string(),
            prompt: "Edit the file".to_string(),
            history: Vec::new(),
            provider: Some("Claude".to_string()),
            model: Some("claude-sonnet-4-5".to_string()),
            llm_profile: None,
            reasoning_effort: None,
            chat_mode: Some("agent".to_string()),
            metadata: BTreeMap::new(),
        })
        .expect("agent output");

    let requests = calls.lock().expect("calls");
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.provider.as_deref(), Some("anthropic"));
    assert_eq!(request.model, "claude-sonnet-4-5");
    assert!(request.messages[0]
        .text()
        .contains("Anthropic coding agent"));
    assert!(request.messages[0].text().contains("old_string"));
    assert_eq!(
        tool_names(request),
        [
            "read_file",
            "write_file",
            "edit_file",
            "shell",
            "grep",
            "glob",
            "spawn_agent",
            "send_input",
            "wait",
            "close_agent",
        ]
    );
    assert!(request.tools.iter().all(|tool| tool.name != "apply_patch"));
    assert_eq!(
        tool_parameters(request, "edit_file")["properties"]["old_string"]["type"],
        json!("string")
    );
    assert_eq!(
        tool_parameters(request, "shell")["properties"]["timeout_ms"]["default"],
        json!(120_000)
    );
    assert_eq!(
        request.provider_options,
        BTreeMap::from([("anthropic".to_string(), json!({}))])
    );
}

#[test]
fn agent_turn_backend_uses_gemini_native_profile_at_adapter_boundary() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let adapter: Arc<dyn ProviderAdapter> =
        Arc::new(RecordingAdapter::new("gemini", Arc::clone(&calls)));
    let client = Client::from_adapters(vec![adapter], None).expect("client");
    let backend = RustLlmAgentTurnBackend::new(client);

    backend
        .run_turn(AgentTurnRequest {
            conversation_id: "conversation-gemini".to_string(),
            project_path: "/repo".to_string(),
            prompt: "Inspect several files".to_string(),
            history: Vec::new(),
            provider: Some("Google-Gemini".to_string()),
            model: Some("gemini-3.1-pro-preview".to_string()),
            llm_profile: None,
            reasoning_effort: None,
            chat_mode: Some("agent".to_string()),
            metadata: BTreeMap::new(),
        })
        .expect("agent output");

    let requests = calls.lock().expect("calls");
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.provider.as_deref(), Some("gemini"));
    assert_eq!(request.model, "gemini-3.1-pro-preview");
    assert!(request.messages[0].text().contains("Gemini coding agent"));
    assert!(request.messages[0].text().contains("GEMINI.md"));
    assert!(request.messages[0]
        .text()
        .contains("thinking configuration"));
    assert_eq!(
        tool_names(request),
        [
            "read_file",
            "read_many_files",
            "write_file",
            "edit_file",
            "shell",
            "grep",
            "glob",
            "list_dir",
            "spawn_agent",
            "send_input",
            "wait",
            "close_agent",
        ]
    );
    assert!(request.tools.iter().all(|tool| tool.name != "apply_patch"));
    assert_eq!(
        tool_parameters(request, "read_many_files")["properties"]["paths"]["type"],
        json!("array")
    );
    assert_eq!(
        tool_parameters(request, "list_dir")["properties"]["depth"]["default"],
        json!(0)
    );
    assert_eq!(
        request.provider_options,
        BTreeMap::from([("gemini".to_string(), json!({}))])
    );
}

#[test]
fn agent_turn_backend_normalizes_openai_compatible_selectors_at_adapter_boundary() {
    for (selector, provider) in [
        ("openai-compatible", "openai_compatible"),
        ("openrouter", "openrouter"),
        ("litellm", "litellm"),
    ] {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let adapter: Arc<dyn ProviderAdapter> =
            Arc::new(RecordingAdapter::new(provider, Arc::clone(&calls)));
        let client = Client::from_adapters(vec![adapter], None).expect("client");
        let backend = RustLlmAgentTurnBackend::new(client);

        backend
            .run_turn(AgentTurnRequest {
                conversation_id: format!("conversation-{selector}"),
                project_path: "/repo".to_string(),
                prompt: "Use the compatibility selector".to_string(),
                history: Vec::new(),
                provider: Some(selector.to_string()),
                model: Some("explicit-model".to_string()),
                llm_profile: None,
                reasoning_effort: Some("HIGH".to_string()),
                chat_mode: Some("agent".to_string()),
                metadata: BTreeMap::new(),
            })
            .expect("agent output");

        let requests = calls.lock().expect("calls");
        assert_eq!(requests.len(), 1);
        let request = &requests[0];
        assert_eq!(request.provider.as_deref(), Some(provider));
        assert!(request.messages[0].text().contains("OpenAI-compatible"));
        assert_eq!(
            tool_names(request),
            [
                "read_file",
                "apply_patch",
                "write_file",
                "shell",
                "grep",
                "glob",
                "spawn_agent",
                "send_input",
                "wait",
                "close_agent",
            ]
        );
        assert_eq!(
            request.provider_options,
            BTreeMap::from([(provider.to_string(), json!({}))])
        );
        assert_eq!(request.metadata["spark.runtime.provider"], json!(provider));
    }
}

#[test]
fn agent_turn_backend_preserves_configured_profile_ids_before_provider_alias_normalization() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let adapter: Arc<dyn ProviderAdapter> = Arc::new(RecordingAdapter::new(
        "openai_compatible",
        Arc::clone(&calls),
    ));
    let client = Client::new()
        .with_llm_profile_adapter(
            "team-profile",
            ActiveLlmProfile::new("openai_compatible", Some("team-model".to_string())),
            adapter,
        )
        .expect("profile client");
    let backend = RustLlmAgentTurnBackend::new(client);

    backend
        .run_turn(AgentTurnRequest {
            conversation_id: "conversation-team-profile".to_string(),
            project_path: "/repo".to_string(),
            prompt: "Use the configured profile id".to_string(),
            history: Vec::new(),
            provider: Some("Team-Profile".to_string()),
            model: None,
            llm_profile: None,
            reasoning_effort: None,
            chat_mode: Some("agent".to_string()),
            metadata: BTreeMap::new(),
        })
        .expect("agent output");

    let requests = calls.lock().expect("calls");
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.provider.as_deref(), Some("openai_compatible"));
    assert_eq!(request.model, "team-model");
    assert_eq!(
        request.metadata["spark.runtime.llm_profile"],
        json!("team-profile")
    );
}

#[test]
fn agent_turn_backend_keys_openai_provider_options_by_native_profile_for_configured_routes() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let adapter: Arc<dyn ProviderAdapter> =
        Arc::new(RecordingAdapter::new("openai", Arc::clone(&calls)));
    let client = Client::new()
        .with_llm_profile_adapter(
            "team-openai",
            ActiveLlmProfile::new("openai", Some("gpt-team".to_string())),
            adapter,
        )
        .expect("profile client");
    let backend = RustLlmAgentTurnBackend::new(client);

    backend
        .run_turn(AgentTurnRequest {
            conversation_id: "conversation-team-openai".to_string(),
            project_path: "/repo".to_string(),
            prompt: "Use the configured OpenAI profile".to_string(),
            history: Vec::new(),
            provider: None,
            model: None,
            llm_profile: Some("team-openai".to_string()),
            reasoning_effort: Some("HIGH".to_string()),
            chat_mode: Some("agent".to_string()),
            metadata: BTreeMap::new(),
        })
        .expect("agent output");

    let requests = calls.lock().expect("calls");
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.provider.as_deref(), Some("openai"));
    assert_eq!(request.model, "gpt-team");
    assert!(request.messages[0].text().contains("OpenAI coding agent"));
    assert_eq!(request.reasoning_effort.as_deref(), Some("HIGH"));
    assert_eq!(
        request.provider_options,
        BTreeMap::from([(
            "openai".to_string(),
            json!({"reasoning": {"effort": "HIGH"}})
        )])
    );
    assert_eq!(request.metadata["spark.runtime.provider"], json!("openai"));
    assert_eq!(
        request.metadata["spark.runtime.llm_profile"],
        json!("team-openai")
    );
}

#[test]
fn agent_turn_backend_keys_anthropic_and_gemini_provider_options_by_native_profile_for_configured_routes(
) {
    for (profile_id, provider, model, prompt_marker) in [
        (
            "team-anthropic",
            "anthropic",
            "claude-sonnet-4-5",
            "Anthropic coding agent",
        ),
        (
            "team-gemini",
            "gemini",
            "gemini-3.1-pro-preview",
            "Gemini coding agent",
        ),
    ] {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let adapter: Arc<dyn ProviderAdapter> =
            Arc::new(RecordingAdapter::new(provider, Arc::clone(&calls)));
        let client = Client::new()
            .with_llm_profile_adapter(
                profile_id,
                ActiveLlmProfile::new(provider, Some(model.to_string())),
                adapter,
            )
            .expect("profile client");
        let backend = RustLlmAgentTurnBackend::new(client);

        backend
            .run_turn(AgentTurnRequest {
                conversation_id: format!("conversation-{profile_id}"),
                project_path: "/repo".to_string(),
                prompt: "Use the configured native profile".to_string(),
                history: Vec::new(),
                provider: None,
                model: None,
                llm_profile: Some(profile_id.to_string()),
                reasoning_effort: None,
                chat_mode: Some("agent".to_string()),
                metadata: BTreeMap::new(),
            })
            .expect("agent output");

        let requests = calls.lock().expect("calls");
        assert_eq!(requests.len(), 1);
        let request = &requests[0];
        assert_eq!(request.provider.as_deref(), Some(provider));
        assert_eq!(request.model, model);
        assert!(request.messages[0].text().contains(prompt_marker));
        assert_eq!(
            request.provider_options,
            BTreeMap::from([(provider.to_string(), json!({}))])
        );
        assert_eq!(request.metadata["spark.runtime.provider"], json!(provider));
        assert_eq!(
            request.metadata["spark.runtime.llm_profile"],
            json!(profile_id)
        );
    }
}

#[test]
fn codergen_backend_routes_provider_profile_selector_through_openai_compatible() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let adapter: Arc<dyn ProviderAdapter> = Arc::new(RecordingAdapter::new(
        "openai_compatible",
        Arc::clone(&calls),
    ));
    let client = Client::new()
        .with_llm_profile_adapter(
            "implementation",
            ActiveLlmProfile::new("openai_compatible", Some("local-default".to_string())),
            adapter,
        )
        .expect("profile client");
    let mut backend = RustLlmCodergenBackend::new(client);

    let output = backend
        .run(CodergenBackendRequest {
            node_id: "task".to_string(),
            prompt: "Use the selected profile".to_string(),
            context: BTreeMap::new(),
            response_contract: String::new(),
            contract_repair_attempts: 0,
            timeout_seconds: None,
            write_contract: Default::default(),
            provider: "Implementation".to_string(),
            model: Some("local-explicit".to_string()),
            llm_profile: None,
            reasoning_effort: None,
            repair_attempt: None,
            runtime_mode: Default::default(),
            project_path: None,
            metadata: BTreeMap::new(),
        })
        .expect("codergen output");

    assert_eq!(
        output.response_text(),
        "adapter response for local-explicit"
    );
    let requests = calls.lock().expect("calls");
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.provider.as_deref(), Some("openai_compatible"));
    assert_eq!(request.model, "local-explicit");
    assert_eq!(
        request.metadata["spark.runtime.provider"],
        json!("openai_compatible")
    );
    assert_eq!(
        request.metadata["spark.runtime.llm_profile"],
        json!("implementation")
    );
}

#[test]
fn codergen_backend_routes_codex_provider_with_profile_through_app_server() {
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
    let calls = Arc::new(Mutex::new(Vec::new()));
    let adapter: Arc<dyn ProviderAdapter> = Arc::new(RecordingAdapter::new(
        "openai_compatible",
        Arc::clone(&calls),
    ));
    let client = Client::new()
        .with_llm_profile_adapter(
            "implementation",
            ActiveLlmProfile::new("openai_compatible", Some("local-default".to_string())),
            adapter,
        )
        .expect("profile client");
    let mut backend = RustLlmCodergenBackend::new(client);

    let output = backend
        .run(CodergenBackendRequest {
            node_id: "task".to_string(),
            prompt: "Use Codex even with a profile selector".to_string(),
            context: BTreeMap::new(),
            response_contract: String::new(),
            contract_repair_attempts: 0,
            timeout_seconds: None,
            write_contract: Default::default(),
            provider: "codex".to_string(),
            model: None,
            llm_profile: Some("implementation".to_string()),
            reasoning_effort: None,
            repair_attempt: None,
            runtime_mode: Default::default(),
            project_path: Some(temp.path().to_path_buf()),
            metadata: BTreeMap::new(),
        })
        .expect("codergen output");

    assert_eq!(output.response_text(), "Ack");
    assert!(calls.lock().expect("calls").is_empty());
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
    assert_eq!(
        turn_start["params"]["collaborationMode"],
        json!({
            "mode": "default",
            "settings": {"model": "gpt-codex-test"}
        })
    );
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
    let mut backend =
        RustLlmCodergenBackend::with_intervention_broker(Client::new(), broker.clone());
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
            llm_profile: None,
            reasoning_effort: None,
            repair_attempt: None,
            runtime_mode: CodergenRuntimeMode::agent(),
            project_path: Some(project_path),
            metadata: BTreeMap::from([
                ("spark.runtime.run_id".to_string(), json!("child-1")),
                ("spark.runtime.root_run_id".to_string(), json!("root-1")),
            ]),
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
        llm_profile: None,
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

#[test]
fn codergen_backend_requires_explicit_model_or_profile_default_for_profiles() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let adapter: Arc<dyn ProviderAdapter> = Arc::new(RecordingAdapter::new(
        "openai_compatible",
        Arc::clone(&calls),
    ));
    let client = Client::new()
        .with_llm_profile_adapter(
            "implementation",
            ActiveLlmProfile::new("openai_compatible", None),
            adapter,
        )
        .expect("profile client");
    let mut backend = RustLlmCodergenBackend::new(client);

    let error = backend
        .run(CodergenBackendRequest {
            node_id: "task".to_string(),
            prompt: "Need a model".to_string(),
            context: BTreeMap::new(),
            response_contract: String::new(),
            contract_repair_attempts: 0,
            timeout_seconds: None,
            write_contract: Default::default(),
            provider: "implementation".to_string(),
            model: None,
            llm_profile: None,
            reasoning_effort: None,
            repair_attempt: None,
            runtime_mode: Default::default(),
            project_path: None,
            metadata: BTreeMap::new(),
        })
        .expect_err("configuration error");

    assert!(error
        .to_string()
        .contains("ConfigurationError: No model configured"));
    assert!(calls.lock().expect("calls").is_empty());
}

#[test]
fn codergen_backend_reports_missing_profile_configuration() {
    let adapter: Arc<dyn ProviderAdapter> = Arc::new(RecordingAdapter::new(
        "openai",
        Arc::new(Mutex::new(Vec::new())),
    ));
    let client = Client::from_adapters(vec![adapter], None).expect("client");
    let mut backend = RustLlmCodergenBackend::new(client);

    let error = backend
        .run(CodergenBackendRequest {
            node_id: "task".to_string(),
            prompt: "Use missing profile".to_string(),
            context: BTreeMap::new(),
            response_contract: String::new(),
            contract_repair_attempts: 0,
            timeout_seconds: None,
            write_contract: Default::default(),
            provider: "OpenAI".to_string(),
            model: Some("gpt-boundary".to_string()),
            llm_profile: Some("missing".to_string()),
            reasoning_effort: None,
            repair_attempt: None,
            runtime_mode: Default::default(),
            project_path: None,
            metadata: BTreeMap::new(),
        })
        .expect_err("missing profile");

    assert!(error
        .to_string()
        .contains("ConfigurationError: LLM profile 'missing' was not found."));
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

struct RecordingAdapter {
    name: &'static str,
    calls: Arc<Mutex<Vec<Request>>>,
}

impl RecordingAdapter {
    fn new(name: &'static str, calls: Arc<Mutex<Vec<Request>>>) -> Self {
        Self { name, calls }
    }
}

impl ProviderAdapter for RecordingAdapter {
    fn name(&self) -> &str {
        self.name
    }

    fn complete(&self, request: Request) -> Result<Response, AdapterError> {
        self.calls.lock().expect("calls").push(request.clone());
        Ok(Response {
            model: request.model.clone(),
            provider: request.provider.clone().unwrap_or_default(),
            message: Message::assistant(format!("adapter response for {}", request.model)),
            finish_reason: FinishReason::Stop,
            usage: Usage {
                input_tokens: 3,
                output_tokens: 4,
                total_tokens: 7,
                cache_read_tokens: Some(5),
                ..Usage::default()
            },
            ..Response::default()
        })
    }

    fn stream(&self, request: Request) -> Result<StreamEvents, AdapterError> {
        self.calls.lock().expect("calls").push(request.clone());
        Ok(stream_events(
            vec![
                Ok(StreamEvent::text_delta(format!(
                    "adapter response for {}",
                    request.model
                ))),
                Ok(StreamEvent::finish(
                    FinishReason::Stop,
                    Some(Usage {
                        input_tokens: 3,
                        output_tokens: 4,
                        total_tokens: 7,
                        cache_read_tokens: Some(5),
                        ..Usage::default()
                    }),
                )),
            ]
            .into_iter(),
        ))
    }
}

struct InterventionDuringStreamAdapter {
    name: &'static str,
    calls: Arc<Mutex<Vec<Request>>>,
    broker: CodergenSessionInterventionBroker,
    intervention_results: Arc<Mutex<Vec<spark_agent_adapter::CodergenChildInterventionResult>>>,
    request: CodergenChildInterventionRequest,
}

impl InterventionDuringStreamAdapter {
    fn new(
        name: &'static str,
        calls: Arc<Mutex<Vec<Request>>>,
        broker: CodergenSessionInterventionBroker,
        intervention_results: Arc<Mutex<Vec<spark_agent_adapter::CodergenChildInterventionResult>>>,
    ) -> Self {
        Self::with_request(
            name,
            calls,
            broker,
            intervention_results,
            intervention_request("child-1", "root-1", Some("agent_task")),
        )
    }

    fn with_request(
        name: &'static str,
        calls: Arc<Mutex<Vec<Request>>>,
        broker: CodergenSessionInterventionBroker,
        intervention_results: Arc<Mutex<Vec<spark_agent_adapter::CodergenChildInterventionResult>>>,
        request: CodergenChildInterventionRequest,
    ) -> Self {
        Self {
            name,
            calls,
            broker,
            intervention_results,
            request,
        }
    }
}

fn intervention_request(
    child_run_id: &str,
    root_run_id: &str,
    target_node_id: Option<&str>,
) -> CodergenChildInterventionRequest {
    CodergenChildInterventionRequest {
        child_run_id: child_run_id.to_string(),
        message: "Please keep the current change bounded.".to_string(),
        parent_run_id: "parent-1".to_string(),
        parent_node_id: "manager".to_string(),
        root_run_id: root_run_id.to_string(),
        reason: "scope check".to_string(),
        source: "manager_loop".to_string(),
        cycle: Some(3),
        target_node_id: target_node_id.map(str::to_string),
        provider: None,
        model: None,
        llm_profile: None,
        reasoning_effort: None,
    }
}

fn codergen_intervention_session(child_run_id: &str, root_run_id: &str, model: &str) -> Session {
    Session::new(
        ProviderProfile::new("openai", model),
        ExecutionEnvironment::default().with_metadata(BTreeMap::from([
            ("spark.runtime.run_id".to_string(), json!(child_run_id)),
            ("spark.runtime.root_run_id".to_string(), json!(root_run_id)),
        ])),
        SessionConfig::default(),
    )
}

fn active_codergen_session(
    session: &mut Session,
    node_id: &str,
    child_run_id: &str,
    root_run_id: &str,
    model: &str,
) -> ActiveCodergenSession {
    ActiveCodergenSession {
        node_id: node_id.to_string(),
        child_run_id: Some(child_run_id.to_string()),
        root_run_id: Some(root_run_id.to_string()),
        provider: "openai".to_string(),
        model: Some(model.to_string()),
        llm_profile: None,
        reasoning_effort: None,
        project_path: None,
        metadata: BTreeMap::new(),
        steering: session.steering_handle(),
        live_turn: None,
    }
}

impl ProviderAdapter for InterventionDuringStreamAdapter {
    fn name(&self) -> &str {
        self.name
    }

    fn complete(&self, request: Request) -> Result<Response, AdapterError> {
        let call_index = {
            let mut calls = self.calls.lock().expect("calls");
            calls.push(request.clone());
            calls.len()
        };
        if call_index == 1 {
            let result = self.broker.request_child_intervention(self.request.clone());
            self.intervention_results
                .lock()
                .expect("intervention results")
                .push(result);
            return Ok(Response {
                model: request.model.clone(),
                provider: request.provider.clone().unwrap_or_default(),
                message: Message::assistant("intermediate answer before steering"),
                finish_reason: FinishReason::Stop,
                usage: Usage {
                    input_tokens: 2,
                    output_tokens: 3,
                    total_tokens: 5,
                    ..Usage::default()
                },
                ..Response::default()
            });
        }

        Ok(Response {
            model: request.model.clone(),
            provider: request.provider.clone().unwrap_or_default(),
            message: Message::assistant("final answer after steering"),
            finish_reason: FinishReason::Stop,
            usage: Usage {
                input_tokens: 4,
                output_tokens: 5,
                total_tokens: 9,
                ..Usage::default()
            },
            ..Response::default()
        })
    }

    fn stream(&self, request: Request) -> Result<StreamEvents, AdapterError> {
        self.complete(request).map(|response| {
            stream_events(
                vec![
                    Ok(StreamEvent::text_delta(response.text())),
                    Ok(StreamEvent::finish(
                        response.finish_reason,
                        Some(response.usage),
                    )),
                ]
                .into_iter(),
            )
        })
    }
}

struct ToolFailureThenAnswerAdapter {
    name: &'static str,
    calls: Arc<Mutex<Vec<Request>>>,
}

impl ToolFailureThenAnswerAdapter {
    fn new(name: &'static str, calls: Arc<Mutex<Vec<Request>>>) -> Self {
        Self { name, calls }
    }
}

impl ProviderAdapter for ToolFailureThenAnswerAdapter {
    fn name(&self) -> &str {
        self.name
    }

    fn complete(&self, request: Request) -> Result<Response, AdapterError> {
        let call_index = {
            let mut calls = self.calls.lock().expect("calls");
            calls.push(request.clone());
            calls.len()
        };
        if call_index == 1 {
            return Ok(Response {
                model: request.model.clone(),
                provider: request.provider.clone().unwrap_or_default(),
                message: Message::assistant("Need to inspect a file"),
                tool_calls: vec![ToolCall::new(
                    "call-missing",
                    "read_file",
                    json!({"path": "missing.txt"}),
                )],
                finish_reason: FinishReason::ToolCalls,
                usage: Usage {
                    input_tokens: 2,
                    output_tokens: 3,
                    total_tokens: 5,
                    ..Usage::default()
                },
                ..Response::default()
            });
        }

        Ok(Response {
            model: request.model.clone(),
            provider: request.provider.clone().unwrap_or_default(),
            message: Message::assistant("tool failure was visible"),
            finish_reason: FinishReason::Stop,
            usage: Usage {
                input_tokens: 4,
                output_tokens: 5,
                total_tokens: 9,
                ..Usage::default()
            },
            ..Response::default()
        })
    }

    fn stream(&self, request: Request) -> Result<StreamEvents, AdapterError> {
        self.complete(request).map(|response| {
            let mut events = vec![Ok(StreamEvent::text_delta(response.text()))];
            events.extend(response.tool_calls.iter().map(|tool_call| {
                Ok(StreamEvent {
                    tool_call: Some(tool_call.clone()),
                    ..StreamEvent::new(StreamEventType::ToolCallEnd)
                })
            }));
            events.push(Ok(StreamEvent::finish(
                response.finish_reason,
                Some(response.usage),
            )));
            stream_events(events.into_iter())
        })
    }
}

struct AuthFailingAdapter {
    name: &'static str,
    calls: Arc<Mutex<Vec<Request>>>,
}

impl AuthFailingAdapter {
    fn new(name: &'static str, calls: Arc<Mutex<Vec<Request>>>) -> Self {
        Self { name, calls }
    }
}

impl ProviderAdapter for AuthFailingAdapter {
    fn name(&self) -> &str {
        self.name
    }

    fn complete(&self, request: Request) -> Result<Response, AdapterError> {
        self.calls.lock().expect("calls").push(request);
        let mut error = AdapterError::provider(
            AdapterErrorKind::Authentication,
            "missing API key",
            Some(self.name.to_string()),
        );
        error.error_code = Some("missing_api_key".to_string());
        Err(error)
    }

    fn stream(&self, request: Request) -> Result<StreamEvents, AdapterError> {
        self.complete(request)
            .map(|_| stream_events(Vec::new().into_iter()))
    }
}

struct UsageOnlyStreamAdapter {
    name: &'static str,
    calls: Arc<Mutex<Vec<Request>>>,
}

impl UsageOnlyStreamAdapter {
    fn new(name: &'static str, calls: Arc<Mutex<Vec<Request>>>) -> Self {
        Self { name, calls }
    }
}

impl ProviderAdapter for UsageOnlyStreamAdapter {
    fn name(&self) -> &str {
        self.name
    }

    fn complete(&self, request: Request) -> Result<Response, AdapterError> {
        self.calls.lock().expect("calls").push(request.clone());
        Ok(Response {
            model: request.model.clone(),
            provider: request.provider.clone().unwrap_or_default(),
            finish_reason: FinishReason::Stop,
            usage: Usage {
                input_tokens: 5,
                output_tokens: 0,
                total_tokens: 5,
                cache_write_tokens: Some(6),
                ..Usage::default()
            },
            ..Response::default()
        })
    }

    fn stream(&self, request: Request) -> Result<StreamEvents, AdapterError> {
        self.calls.lock().expect("calls").push(request);
        Ok(stream_events(
            vec![Ok(StreamEvent::finish(
                FinishReason::Stop,
                Some(Usage {
                    input_tokens: 5,
                    output_tokens: 0,
                    total_tokens: 5,
                    cache_write_tokens: Some(6),
                    ..Usage::default()
                }),
            ))]
            .into_iter(),
        ))
    }
}

struct ErroringStreamAdapter {
    name: &'static str,
    calls: Arc<Mutex<Vec<Request>>>,
}

impl ErroringStreamAdapter {
    fn new(name: &'static str, calls: Arc<Mutex<Vec<Request>>>) -> Self {
        Self { name, calls }
    }
}

impl ProviderAdapter for ErroringStreamAdapter {
    fn name(&self) -> &str {
        self.name
    }

    fn complete(&self, request: Request) -> Result<Response, AdapterError> {
        self.calls.lock().expect("calls").push(request.clone());
        Ok(Response {
            model: request.model.clone(),
            provider: request.provider.clone().unwrap_or_default(),
            message: Message::assistant("unused non-streaming response"),
            finish_reason: FinishReason::Stop,
            ..Response::default()
        })
    }

    fn stream(&self, request: Request) -> Result<StreamEvents, AdapterError> {
        self.calls.lock().expect("calls").push(request);
        Ok(stream_events(
            vec![Ok(StreamEvent {
                error: Some(AdapterError::new(AdapterErrorKind::Stream, "stream failed")),
                usage: Some(Usage {
                    input_tokens: 1,
                    output_tokens: 1,
                    total_tokens: 2,
                    ..Usage::default()
                }),
                raw: Some(json!({"error": "stream failed"})),
                ..StreamEvent::new(StreamEventType::Error)
            })]
            .into_iter(),
        ))
    }
}

#[test]
fn non_codex_turns_stream_the_same_events_the_batch_returns() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let adapter: Arc<dyn ProviderAdapter> =
        Arc::new(RecordingAdapter::new("openai", Arc::clone(&calls)));
    let client = Client::from_adapters(vec![adapter], Some("OPENAI")).expect("client");
    let backend = RustLlmAgentTurnBackend::new(client);

    let streamed = Arc::new(Mutex::new(Vec::new()));
    let sink_events = Arc::clone(&streamed);
    let output = backend
        .run_turn_with_event_sink(
            AgentTurnRequest {
                conversation_id: "conversation-stream".to_string(),
                project_path: "/repo".to_string(),
                prompt: "Stream this turn".to_string(),
                history: Vec::new(),
                provider: None,
                model: Some("gpt-agent".to_string()),
                llm_profile: None,
                reasoning_effort: None,
                chat_mode: Some("agent".to_string()),
                metadata: BTreeMap::new(),
            },
            Some(Arc::new(move |event| {
                sink_events.lock().expect("streamed").push(event);
            })),
        )
        .expect("agent output");

    let streamed = streamed.lock().expect("streamed").clone();
    assert!(
        !streamed.is_empty(),
        "the live sink must receive events during a non-codex turn",
    );
    // Live-plus-batch parity, mirroring the codex backend: every event the
    // durable batch carries was also delivered to the sink, in order.
    assert_eq!(streamed, output.events);
}

#[test]
fn agent_codergen_streams_a_prefix_of_the_output_events() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let adapter: Arc<dyn ProviderAdapter> =
        Arc::new(RecordingAdapter::new("openai", Arc::clone(&calls)));
    let client = Client::from_adapters(vec![adapter], Some("OPENAI")).expect("client");
    let mut backend = RustLlmCodergenBackend::new(client);

    let streamed = Arc::new(Mutex::new(Vec::new()));
    let sink_events = Arc::clone(&streamed);
    let output = backend
        .run_with_event_sink(
            CodergenBackendRequest {
                node_id: "implement".to_string(),
                prompt: "Do the work".to_string(),
                runtime_mode: CodergenRuntimeMode::agent(),
                provider: "openai".to_string(),
                model: Some("gpt-agent".to_string()),
                ..CodergenBackendRequest::default()
            },
            Some(Arc::new(move |event| {
                sink_events.lock().expect("streamed").push(event);
            })),
        )
        .expect("codergen output");

    let streamed = streamed.lock().expect("streamed").clone();
    assert!(!streamed.is_empty(), "sink must receive events");
    // Prefix contract: streamed events lead output.events by count and type.
    assert!(streamed.len() <= output.events.len());
    for (streamed_event, batch_event) in streamed.iter().zip(output.events.iter()) {
        assert_eq!(streamed_event.event_type, batch_event.event_type);
        assert_eq!(
            streamed_event.payload.get("kind"),
            batch_event.payload.get("kind"),
        );
    }
    // The batch-only tail is the terminal completion record.
    assert_eq!(
        output.events.last().expect("terminal").event_type,
        "rust_agent_adapter_request_completed",
    );
}

#[test]
fn chat_and_workflow_preserve_unlisted_effort_through_compatible_provider_dispatch() {
    use unified_llm_adapter::{
        NativeCompleteRequest, NativeCompleteResponse, NativeCompleteTransport,
        NativeStreamResponse, OpenAICompatibleAdapter, OpenAICompatibleRequestConfig,
    };

    #[derive(Default)]
    struct CaptureTransport(Mutex<Vec<NativeCompleteRequest>>);

    impl NativeCompleteTransport for CaptureTransport {
        fn complete(
            &self,
            request: NativeCompleteRequest,
        ) -> Result<NativeCompleteResponse, AdapterError> {
            self.0.lock().unwrap().push(request);
            Ok(NativeCompleteResponse::ok(json!({
                "id": "reply", "model": "custom-model",
                "choices": [{"index": 0, "message": {"role": "assistant", "content": "Done"},
                             "finish_reason": "stop"}]
            })))
        }

        fn stream(
            &self,
            request: NativeCompleteRequest,
        ) -> Result<NativeStreamResponse, AdapterError> {
            self.0.lock().unwrap().push(request);
            Ok(NativeStreamResponse::ok([json!({
                "id": "reply", "model": "custom-model",
                "choices": [{"index": 0, "delta": {"role": "assistant", "content": "Done"},
                             "finish_reason": "stop"}]
            })]))
        }
    }

    let transport = Arc::new(CaptureTransport::default());
    let adapter = Arc::new(OpenAICompatibleAdapter::openai_compatible(
        OpenAICompatibleRequestConfig {
            base_url: Some("https://compatible.example/v1".to_string()),
            reasoning_efforts: vec!["low".to_string(), "high".to_string()],
            ..Default::default()
        },
        transport.clone(),
    ));
    let client = Client::new()
        .with_llm_profile_adapter(
            "implementation",
            ActiveLlmProfile::new("openai_compatible", Some("custom-model".to_string())),
            adapter,
        )
        .unwrap();
    let backend = RustLlmAgentTurnBackend::new(client.clone());
    backend
        .run_turn(AgentTurnRequest {
            conversation_id: "effort-case".to_string(),
            project_path: "/repo".to_string(),
            prompt: "Reply".to_string(),
            history: Vec::new(),
            provider: None,
            model: None,
            llm_profile: Some("implementation".to_string()),
            reasoning_effort: Some("FutureEffort".to_string()),
            chat_mode: Some("chat".to_string()),
            metadata: BTreeMap::new(),
        })
        .unwrap();

    let mut handler =
        spark_agent_adapter::CodergenHandler::with_backend(RustLlmCodergenBackend::new(client));
    // The launch-resolved effort reaches the provider in both workflow execution modes.
    for runtime_mode in ["text_only", "agent"] {
        let mut attrs = BTreeMap::new();
        for (key, value) in [("prompt", "Reply"), ("codergen.runtime_mode", runtime_mode)] {
            attrs.insert(
                key.to_string(),
                attractor_core::DotAttribute {
                    key: key.to_string(),
                    value: attractor_core::DotValue::String(value.to_string()),
                    value_type: attractor_core::DotValueType::String,
                    line: 1,
                },
            );
        }
        let node = attractor_core::DotNode {
            node_id: "effort-case".to_string(),
            attrs,
            line: 1,
            declaration_order: 0,
            explicit_attr_keys: Default::default(),
        };
        handler
            .execute(spark_agent_adapter::CodergenRequest {
                node_id: node.node_id.clone(),
                node,
                graph: serde_json::from_value(json!({"graph_id": "effort-case"})).unwrap(),
                context: BTreeMap::new(),
                logs_root: None,
                settings: attractor_core::AgentSettings {
                    provider: "implementation".to_string(),
                    reasoning_effort: Some("FutureEffort".to_string()),
                    ..Default::default()
                },
                project_path: None,
                metadata: BTreeMap::new(),
                session: None,
                owner_clarifications: Vec::new(),
            })
            .unwrap();
    }

    let requests = transport.0.lock().unwrap();
    assert_eq!(requests.len(), 3);
    for request in requests.iter() {
        assert_eq!(request.body["model"], "custom-model");
        assert_eq!(request.body["reasoning_effort"], "FutureEffort");
    }
}

struct FailingUtilityAdapter {
    delay: Duration,
    aborted: Arc<Mutex<bool>>,
}

impl ProviderAdapter for FailingUtilityAdapter {
    fn name(&self) -> &str {
        "openai"
    }

    fn complete(&self, _request: Request) -> Result<Response, AdapterError> {
        unreachable!("utility calls stream so a timeout can abort them")
    }

    fn stream(&self, request: Request) -> Result<StreamEvents, AdapterError> {
        // Like the HTTP transport: wait for the provider, but give up as soon
        // as the request's abort signal fires.
        let signal = request
            .abort_signal
            .expect("utility calls carry an abort signal");
        let deadline = Instant::now() + self.delay;
        while Instant::now() < deadline {
            if signal.aborted() {
                *self.aborted.lock().unwrap() = true;
                return Err(unified_llm_adapter::abort_error("request", signal.reason()));
            }
            thread::sleep(Duration::from_millis(5));
        }
        Err(AdapterError::new(
            AdapterErrorKind::Authentication,
            "provider rejected the key",
        ))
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
        ..Default::default()
    }
}

#[test]
fn utility_api_call_sends_one_completion_without_tools_or_history() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let adapter: Arc<dyn ProviderAdapter> =
        Arc::new(RecordingAdapter::new("anthropic", Arc::clone(&calls)));
    let client = Client::from_adapters(vec![adapter], None).expect("client");
    let call = utility_call(
        "anthropic",
        json!({"spark.execution.settings": {"model_settings": {"thinking": "budget", "thinking_budget_tokens": 2048}}}),
    );

    let text = spark_agent_adapter::run_utility_call(&client, &call).expect("utility text");

    assert_eq!(text, "adapter response for utility-model");
    let calls = calls.lock().expect("calls");
    assert_eq!(calls.len(), 1);
    let request = &calls[0];
    assert!(request.tools.is_empty());
    assert!(request.tool_choice.is_none());
    assert_eq!(
        request
            .messages
            .iter()
            .map(|message| (message.role, message.text()))
            .collect::<Vec<_>>(),
        vec![
            (MessageRole::System, "Name the thread.".to_string()),
            (MessageRole::User, "First message".to_string()),
        ]
    );
    assert_eq!(request.reasoning_effort.as_deref(), Some("low"));
    assert_eq!(request.thinking.as_deref(), Some("budget"));
    // Bounded output leaves room for the requested thinking budget.
    assert_eq!(
        request.max_tokens,
        Some(spark_agent_adapter::llm_backend::UTILITY_MAX_OUTPUT_TOKENS + 2048)
    );
}

#[test]
fn utility_api_provider_errors_and_timeouts_are_errors() {
    let aborted = Arc::new(Mutex::new(false));
    let failing = |delay| {
        let adapter: Arc<dyn ProviderAdapter> = Arc::new(FailingUtilityAdapter {
            delay,
            aborted: Arc::clone(&aborted),
        });
        Client::from_adapters(vec![adapter], None).expect("client")
    };
    let mut call = utility_call("openai", json!({}));

    let error = spark_agent_adapter::run_utility_call(&failing(Duration::ZERO), &call)
        .expect_err("provider error");
    assert!(error.contains("provider rejected the key"), "{error}");

    call.timeout = Duration::from_millis(50);
    let started = Instant::now();
    let error = spark_agent_adapter::run_utility_call(&failing(Duration::from_secs(2)), &call)
        .expect_err("timeout");
    assert!(error.contains("timed out"), "{error}");
    assert!(started.elapsed() < Duration::from_secs(1));
    // The in-flight request was cancelled, not abandoned.
    assert!(*aborted.lock().unwrap());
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
    let client = Client::default();

    let echo = script(
        "echo.sh",
        "read line; printf '%s from %s\\n' \"$line\" \"$(pwd)\"",
    );
    let text = spark_agent_adapter::run_utility_call(&client, &call(&echo, Duration::from_secs(5)))
        .expect("utility text");
    let cwd = text
        .strip_prefix("First message from ")
        .expect("echoed input");
    assert!(!Path::new(cwd).exists(), "work directory is removed: {cwd}");
    assert_ne!(Path::new(cwd), std::env::current_dir().unwrap());

    let failing = script("fail.sh", "echo 'not logged in' >&2; exit 3");
    let error =
        spark_agent_adapter::run_utility_call(&client, &call(&failing, Duration::from_secs(5)))
            .expect_err("failure");
    assert!(error.contains("not logged in"), "{error}");

    let slow = script("slow.sh", "sleep 5");
    let started = Instant::now();
    let error =
        spark_agent_adapter::run_utility_call(&client, &call(&slow, Duration::from_millis(200)))
            .expect_err("timeout");
    assert!(error.contains("timed out"), "{error}");
    assert!(started.elapsed() < Duration::from_secs(3));

    let silent = script("silent.sh", "exit 0");
    let error =
        spark_agent_adapter::run_utility_call(&client, &call(&silent, Duration::from_secs(5)))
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

    let error =
        spark_agent_adapter::run_utility_call(&Client::default(), &call).expect_err("timeout");

    assert!(error.contains("timed out"), "{error}");
    let agent = fs::read_to_string(temp.path().join("agent")).expect("the shim started the agent");
    let (pid, work_dir) = agent.split_once('\n').unwrap();
    assert!(
        !super::spark_exit_contracts::running(pid.parse().unwrap()),
        "the agent outlived the timeout"
    );
    assert!(!Path::new(work_dir).exists(), "{work_dir} is removed");
}

type StreamScript = dyn Fn(usize, &Request) -> Result<Vec<StreamEvent>, AdapterError> + Send + Sync;

/// An `openai` model whose streamed responses come from `script`, by call index.
struct ScriptedStreamAdapter {
    calls: Arc<Mutex<Vec<Request>>>,
    script: Box<StreamScript>,
}

impl ProviderAdapter for ScriptedStreamAdapter {
    fn name(&self) -> &str {
        "openai"
    }

    fn complete(&self, _request: Request) -> Result<Response, AdapterError> {
        unreachable!("native agent sessions stream")
    }

    fn stream(&self, request: Request) -> Result<StreamEvents, AdapterError> {
        let index = {
            let mut calls = self.calls.lock().unwrap();
            calls.push(request.clone());
            calls.len() - 1
        };
        (self.script)(index, &request).map(|events| stream_events(events.into_iter().map(Ok)))
    }
}

fn scripted_client(
    script: impl Fn(usize, &Request) -> Result<Vec<StreamEvent>, AdapterError> + Send + Sync + 'static,
) -> (Client, Arc<Mutex<Vec<Request>>>) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let adapter: Arc<dyn ProviderAdapter> = Arc::new(ScriptedStreamAdapter {
        calls: calls.clone(),
        script: Box::new(script),
    });
    (
        Client::from_adapters(vec![adapter], None).expect("client"),
        calls,
    )
}

fn reply(text: &str, tool_calls: Vec<ToolCall>) -> Vec<StreamEvent> {
    let finish = if tool_calls.is_empty() {
        FinishReason::Stop
    } else {
        FinishReason::ToolCalls
    };
    let mut events = vec![StreamEvent::text_delta(text)];
    events.extend(tool_calls.into_iter().map(|tool_call| StreamEvent {
        tool_call: Some(tool_call),
        ..StreamEvent::new(StreamEventType::ToolCallEnd)
    }));
    events.push(StreamEvent::finish(finish, None));
    events
}

/// Blocks like a slow model until the request is aborted.
fn until_aborted(request: &Request) -> Result<Vec<StreamEvent>, AdapterError> {
    let signal = request.abort_signal.clone().expect("abort signal");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !signal.aborted() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    Err(unified_llm_adapter::abort_error("request", signal.reason()))
}

fn native_chat_request(conversation_id: &str, project_path: &str) -> AgentTurnRequest {
    AgentTurnRequest {
        conversation_id: conversation_id.to_string(),
        project_path: project_path.to_string(),
        prompt: "Do the work".to_string(),
        history: Vec::new(),
        provider: Some("openai".to_string()),
        model: Some("gpt-live".to_string()),
        llm_profile: None,
        reasoning_effort: None,
        chat_mode: Some("agent".to_string()),
        metadata: BTreeMap::new(),
    }
}

fn live_backend() -> RustLlmAgentTurnBackend {
    RustLlmAgentTurnBackend::new(Client::new())
}

type Streamed = Arc<Mutex<Vec<spark_common::events::TurnStreamEvent>>>;

fn streaming_sink() -> (Streamed, spark_agent_adapter::AgentTurnEventSink) {
    let streamed: Streamed = Arc::default();
    let sink = streamed.clone();
    (
        streamed,
        Arc::new(move |event| sink.lock().unwrap().push(event)),
    )
}

fn other_events<'a>(
    events: &'a [spark_common::events::TurnStreamEvent],
    kind: &str,
) -> Vec<&'a spark_common::events::TurnStreamEvent> {
    events
        .iter()
        .filter(|event| event.kind == TurnStreamEventKind::Other(kind.to_string()))
        .collect()
}

#[test]
fn chat_message_sent_mid_turn_is_delivered_once_and_read_at_the_next_round() {
    let project = tempfile::tempdir().unwrap();
    let project_path = project.path().to_string_lossy().into_owned();
    let path = project_path.clone();
    let (client, calls) = scripted_client(move |index, _| {
        Ok(if index == 0 {
            assert!(live_backend().send_message(
                &path,
                "live-chat",
                "message-1",
                "Also update the docs."
            ));
            reply("Working.", Vec::new())
        } else {
            reply("Done.", Vec::new())
        })
    });
    let (streamed, sink) = streaming_sink();

    let output = RustLlmAgentTurnBackend::new(client)
        .run_turn_with_event_sink(native_chat_request("live-chat", &project_path), Some(sink))
        .expect("turn output");

    assert_eq!(output.final_assistant_text.as_deref(), Some("Done."));
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(
        calls[1].messages.last(),
        Some(&Message::user("Also update the docs."))
    );
    for events in [&output.events, &*streamed.lock().unwrap()] {
        let delivered = other_events(events, "user_message_delivered");
        assert_eq!(delivered.len(), 1, "{events:?}");
        assert_eq!(delivered[0].source.item_id.as_deref(), Some("message-1"));
        assert_eq!(
            delivered[0].message.as_deref(),
            Some("Also update the docs.")
        );
        assert_eq!(delivered[0].status.as_deref(), Some("delivered"));
        let position = |predicate: &dyn Fn(&spark_common::events::TurnStreamEvent) -> bool| {
            events.iter().position(|event| predicate(event)).unwrap()
        };
        let delivered_at = position(&|event| {
            event.kind == TurnStreamEventKind::Other("user_message_delivered".into())
        });
        let answer_at = position(&|event| {
            event.kind == TurnStreamEventKind::ContentCompleted
                && event.content_delta.as_deref() == Some("Done.")
        });
        assert!(delivered_at < answer_at);
        assert!(other_events(events, "user_message_not_delivered").is_empty());
    }
    // The turn has ended, so a later message is not taken.
    assert!(!live_backend().send_message(&project_path, "live-chat", "message-2", "Late."));
}

#[test]
fn chat_stop_reports_an_unread_message_not_delivered_and_completes_stopped() {
    let project = tempfile::tempdir().unwrap();
    let project_path = project.path().to_string_lossy().into_owned();
    let path = project_path.clone();
    let (client, calls) = scripted_client(move |_, request| {
        assert!(live_backend().send_message(&path, "stop-chat", "message-1", "Never read."));
        assert!(live_backend().interrupt_turn(&path, "stop-chat"));
        until_aborted(request)
    });
    let (streamed, sink) = streaming_sink();

    let output = RustLlmAgentTurnBackend::new(client)
        .run_turn_with_event_sink(native_chat_request("stop-chat", &project_path), Some(sink))
        .expect("a stopped turn completes");

    assert_eq!(calls.lock().unwrap().len(), 1);
    assert_eq!(output.final_assistant_text.as_deref(), Some("Stopped."));
    assert!(output.thread_resume_failure.is_none());
    for events in [&output.events, &*streamed.lock().unwrap()] {
        assert!(!events
            .iter()
            .any(|event| event.kind == TurnStreamEventKind::Error));
        let delivered = other_events(events, "user_message_delivered");
        let not_delivered = other_events(events, "user_message_not_delivered");
        assert_eq!(delivered.len(), 1);
        assert_eq!(not_delivered.len(), 1);
        assert_eq!(
            not_delivered[0].source.item_id.as_deref(),
            Some("message-1")
        );
        assert_eq!(
            not_delivered[0].message.as_deref(),
            Some("Not sent: the turn ended before the agent read it.")
        );
    }
}

#[test]
fn chat_stop_kills_a_running_shell_command_and_keeps_the_latest_answer() {
    let project = tempfile::tempdir().unwrap();
    let project_path = project.path().to_string_lossy().into_owned();
    let (client, calls) = scripted_client(|_, _| {
        Ok(reply(
            "Running the slow check.",
            vec![ToolCall::new(
                "call-sleep",
                "shell",
                json!({"command": "touch started && sleep 30", "timeout_ms": 60000}),
            )],
        ))
    });
    let (_, sink) = streaming_sink();
    let (sender, receiver) = std::sync::mpsc::channel();
    thread::spawn({
        let project_path = project_path.clone();
        move || {
            let output = RustLlmAgentTurnBackend::new(client).run_turn_with_event_sink(
                native_chat_request("stop-shell", &project_path),
                Some(sink),
            );
            sender.send(output).unwrap();
        }
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while !project.path().join("started").exists() {
        assert!(Instant::now() < deadline, "the command never started");
        thread::sleep(Duration::from_millis(10));
    }
    assert!(live_backend().interrupt_turn(&project_path, "stop-shell"));

    let output = receiver
        .recv_timeout(Duration::from_secs(3))
        .expect("the command is killed")
        .expect("a stopped turn completes");
    assert_eq!(calls.lock().unwrap().len(), 1);
    assert_eq!(
        output.final_assistant_text.as_deref(),
        Some("Running the slow check.")
    );
    assert!(!output
        .events
        .iter()
        .any(|event| event.kind == TurnStreamEventKind::Error));
}

const SDK_AGENT_ENV_DIR_ENV: &str = "SPARK_SDK_AGENT_ENV_CONTRACT_DIR";
const SDK_AGENT_API_BASE_URL: &str = "http://127.0.0.1:43123";

/// An SDK agent's shell reaches this Spark as Codex and Claude Code shells do.
/// Spark's home and API are set once per process, and other tests here need
/// them unset, so a copy of this binary runs the turn. A loopback endpoint
/// blanks the managed owner-access values Spark itself inherited.
#[test]
fn sdk_agent_shell_sees_sparks_home_and_api() {
    let dir = tempfile::tempdir().unwrap();
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", "llm_backend_contracts::sdk_agent_env_role"])
        .env(SDK_AGENT_ENV_DIR_ENV, dir.path());
    for key in spark_agent_adapter::MANAGED_AGENT_API_KEYS {
        command.env(key, "stale");
    }
    let output = command.output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let dump = fs::read(dir.path().join("agent-env")).expect("the shell ran");
    // Windows' `cmd /U` writes the dump as UTF-16.
    #[cfg(windows)]
    let dump = String::from_utf16(
        &dump
            .chunks_exact(2)
            .map(|unit| u16::from_le_bytes([unit[0], unit[1]]))
            .collect::<Vec<_>>(),
    );
    #[cfg(not(windows))]
    let dump = String::from_utf8(dump);
    let env = super::local_environment_contracts::env_lines(&dump.expect("environment dump text"));
    let spark_home = dir.path().join("spark-home").display().to_string();
    let mut expected = vec![
        ("SPARK_HOME", spark_home.as_str()),
        ("SPARK_API_BASE_URL", SDK_AGENT_API_BASE_URL),
    ];
    expected.extend(spark_agent_adapter::MANAGED_AGENT_API_KEYS.map(|key| (key, "")));
    for (key, value) in expected {
        assert_eq!(env.get(key).map(String::as_str), Some(value), "{key}");
    }
}

/// The turn `sdk_agent_shell_sees_sparks_home_and_api` runs. A no-op in the
/// ordinary test run.
#[test]
fn sdk_agent_env_role() {
    let Some(dir) = std::env::var_os(SDK_AGENT_ENV_DIR_ENV) else {
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    spark_agent_adapter::configure_codex_spark_home(dir.join("spark-home")).unwrap();
    spark_agent_adapter::configure_agent_api(spark_agent_adapter::AgentApi {
        base_url: SDK_AGENT_API_BASE_URL.to_string(),
        token: None,
        loopback_url: None,
    })
    .unwrap();
    // The default shell writes the environment it gives commands.
    #[cfg(windows)]
    const DUMP_ENV: &str = "cmd /U /C set > agent-env";
    #[cfg(not(windows))]
    const DUMP_ENV: &str = "env > agent-env";
    let (client, calls) = scripted_client(|index, _| {
        Ok(match index {
            0 => reply(
                "",
                vec![ToolCall::new(
                    "call-env",
                    "shell",
                    json!({"command": DUMP_ENV}),
                )],
            ),
            _ => reply("Done.", Vec::new()),
        })
    });
    let output = RustLlmAgentTurnBackend::new(client)
        .run_turn(native_chat_request("sdk-agent-env", &dir.to_string_lossy()))
        .expect("turn");
    assert_eq!(calls.lock().unwrap().len(), 2);
    assert_eq!(output.final_assistant_text.as_deref(), Some("Done."));
}

fn native_node_request(node_id: &str, timeout_seconds: Option<f64>) -> CodergenBackendRequest {
    CodergenBackendRequest {
        node_id: node_id.to_string(),
        prompt: "Do the work".to_string(),
        timeout_seconds,
        provider: "openai".to_string(),
        model: Some("gpt-live".to_string()),
        runtime_mode: CodergenRuntimeMode::agent(),
        metadata: BTreeMap::from([
            (
                "spark.runtime.run_id".to_string(),
                json!(format!("run-{node_id}")),
            ),
            ("spark.runtime.root_run_id".to_string(), json!("root-1")),
        ]),
        ..CodergenBackendRequest::default()
    }
}

fn failure_reason(output: spark_agent_adapter::CodergenBackendOutput) -> String {
    match output.response {
        spark_agent_adapter::CodergenBackendResponse::Outcome(outcome) => outcome.failure_reason,
        other => panic!("a stopped node fails: {other:?}"),
    }
}

#[test]
fn native_node_timeout_and_run_cancel_stop_the_turn_within_the_grace_period() {
    let (client, _) = scripted_client(|_, request| until_aborted(request));
    let mut backend = RustLlmCodergenBackend::new(client.clone());
    let started = Instant::now();
    let output = backend
        .run(native_node_request("timed", Some(0.5)))
        .expect("timed-out node output");
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(
        failure_reason(output),
        "Agent node timed out after 0.5 seconds"
    );

    let mut backend = RustLlmCodergenBackend::new(client);
    let canceled = Arc::new(std::sync::atomic::AtomicBool::new(false));
    backend.set_cancel_check(Arc::new({
        let canceled = canceled.clone();
        move || canceled.load(std::sync::atomic::Ordering::SeqCst)
    }));
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(300));
        canceled.store(true, std::sync::atomic::Ordering::SeqCst);
    });
    let started = Instant::now();
    let output = backend
        .run(native_node_request("canceled", None))
        .expect("canceled node output");
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(
        failure_reason(output),
        "Run canceled while the node was running"
    );
}

#[test]
fn steering_a_native_node_after_it_stops_taking_messages_is_rejected_as_not_live() {
    let (client, _) = scripted_client(|_, _| Ok(reply("Done.", Vec::new())));
    let broker = CodergenSessionInterventionBroker::default();
    let mut backend = RustLlmCodergenBackend::with_intervention_broker(client, broker.clone());
    let late = Arc::new(Mutex::new(None));
    let sink: spark_agent_adapter::CodergenEventSink = Arc::new({
        let late = late.clone();
        move |event| {
            // The turn has finished reading messages but its node still runs.
            if event.payload["kind"] == json!("processing_end") {
                *late.lock().unwrap() = Some(broker.request_child_intervention(
                    intervention_request("run-late", "root-1", Some("late")),
                ));
            }
        }
    });

    let output = backend
        .run_with_event_sink(native_node_request("late", None), Some(sink))
        .expect("node output");

    assert_eq!(output.response_text(), "Done.");
    let late = late.lock().unwrap().clone().expect("late steer attempted");
    assert_eq!(late.status, "rejected");
    assert_eq!(late.reason, "no_live_session");
    assert_eq!(late.delivery_mode, "live_turn");
}

/// Answering a clarification resumes the native turn as a live turn: a
/// message sent while it runs is read, and Stop aborts its blocked request.
#[test]
fn a_native_turn_resumed_by_a_clarification_answer_takes_steers_and_stops() {
    let project = tempfile::tempdir().unwrap();
    let project_path = project.path().to_string_lossy().into_owned();
    let path = project_path.clone();
    let (client, calls) = scripted_client(move |index, request| {
        if index == 0 {
            assert!(live_backend().send_message(
                &path,
                "answer-chat",
                "message-1",
                "Keep it short."
            ));
            return Ok(reply("Using the inline card.", Vec::new()));
        }
        assert_eq!(
            request.messages.last(),
            Some(&Message::user("Keep it short."))
        );
        assert!(live_backend().interrupt_turn(&path, "answer-chat"));
        until_aborted(request)
    });

    let output = RustLlmAgentTurnBackend::new(client)
        .answer_request_user_input(AgentRequestUserInputAnswerRequest {
            form: None,
            conversation_id: "answer-chat".to_string(),
            project_path: project_path.clone(),
            request_id: "request-1".to_string(),
            assistant_turn_id: "assistant-turn-1".to_string(),
            answers: BTreeMap::from([("path_choice".to_string(), "Inline card".to_string())]),
            request_user_input: Some(json!({
                "request_id": "request-1",
                "status": "answered",
                "questions": [{
                    "id": "path_choice",
                    "header": "Path",
                    "question": "Which path should I take?",
                    "question_type": "FREEFORM",
                    "options": [],
                    "allow_other": false,
                    "is_secret": false
                }]
            })),
            history: vec![
                HistoryTurn::User(UserTurn::new("Do the work")),
                HistoryTurn::Assistant(AssistantTurn::new("Which path should I take?")),
            ],
            provider: Some("openai".to_string()),
            model: Some("gpt-live".to_string()),
            llm_profile: None,
            reasoning_effort: None,
            chat_mode: Some("agent".to_string()),
            metadata: BTreeMap::new(),
        })
        .expect("a stopped turn completes");

    assert_eq!(calls.lock().unwrap().len(), 2);
    assert_eq!(
        output.final_assistant_text.as_deref(),
        Some("Using the inline card.")
    );
    assert!(output.thread_resume_failure.is_none());
    assert!(!output
        .events
        .iter()
        .any(|event| event.kind == TurnStreamEventKind::Error));
    let delivered = other_events(&output.events, "user_message_delivered");
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].source.item_id.as_deref(), Some("message-1"));
    assert_eq!(
        output.events.last().map(|event| &event.kind),
        Some(&TurnStreamEventKind::TurnCompleted)
    );
    assert!(!live_backend().interrupt_turn(&project_path, "answer-chat"));
}

fn with_usage(
    mut events: Vec<StreamEvent>,
    input_tokens: u64,
    output_tokens: u64,
) -> Vec<StreamEvent> {
    events.last_mut().expect("finish").usage = Some(Usage {
        input_tokens,
        output_tokens,
        ..Usage::default()
    });
    events
}

/// A tool round then an answer: 100 then 200 input tokens, 10 output each.
fn two_request_client() -> (Client, Arc<Mutex<Vec<Request>>>) {
    scripted_client(|index, _| {
        Ok(if index == 0 {
            with_usage(
                reply(
                    "Checking.",
                    vec![ToolCall::new("call-1", "shell", json!({"command": "true"}))],
                ),
                100,
                10,
            )
        } else {
            with_usage(reply("Done.", Vec::new()), 200, 10)
        })
    })
}

#[test]
fn native_chat_usage_sums_every_request_and_reports_the_context_the_last_one_filled() {
    let project = tempfile::tempdir().unwrap();
    let (client, calls) = two_request_client();
    let mut request = native_chat_request("usage-chat", &project.path().to_string_lossy());
    request.model = Some("gpt-5.5".to_string());

    let output = RustLlmAgentTurnBackend::new(client)
        .run_turn(request)
        .expect("turn output");

    assert_eq!(calls.lock().unwrap().len(), 2);
    let usage = output.token_usage.expect("usage");
    assert_eq!(usage["total"]["inputTokens"], json!(300));
    assert_eq!(usage["total"]["outputTokens"], json!(20));
    assert_eq!(usage["total"]["totalTokens"], json!(320));
    assert_eq!(usage["last"]["inputTokens"], json!(200));
    assert_eq!(
        usage["context"],
        json!({"window_tokens": 1_050_000, "used_tokens": 200})
    );
}

#[test]
fn native_node_usage_sums_every_request_live_and_on_completion() {
    let (client, _) = two_request_client();
    let streamed = Arc::new(Mutex::new(Vec::new()));
    let sink_events = Arc::clone(&streamed);
    let output = RustLlmCodergenBackend::new(client)
        .run_with_event_sink(
            native_node_request("usage-node", None),
            Some(Arc::new(move |event| {
                sink_events.lock().unwrap().push(event);
            })),
        )
        .expect("node output");

    let usage = output.usage.expect("usage");
    assert_eq!((usage.input_tokens, usage.output_tokens), (300, 20));
    let completed = output.events.last().expect("completion");
    assert_eq!(completed.payload["token_usage"]["input_tokens"], json!(300));
    // Live, each usage event carries the node's running total at the top
    // level, where run usage reads it.
    let live = streamed
        .lock()
        .unwrap()
        .iter()
        .filter(|event| event.payload["kind"] == json!("model_usage_update"))
        .map(|event| event.payload["token_usage"]["total"]["inputTokens"].clone())
        .collect::<Vec<_>>();
    assert_eq!(live, vec![json!(100), json!(300)]);
}

#[test]
fn native_attachments_are_file_references_with_image_parts_only_for_vision_models() {
    let project = tempfile::tempdir().unwrap();
    let image_path = project.path().join("shot.png");
    fs::write(&image_path, b"png-bytes").unwrap();
    let notes_path = project.path().join("notes.txt");
    fs::write(&notes_path, b"notes").unwrap();
    let attachments = json!([
        {"id": "a1", "filename": "shot.png", "media_type": "image/png", "size_bytes": 9,
            "path": image_path.to_string_lossy()},
        {"id": "a2", "filename": "notes.txt", "media_type": "text/plain", "size_bytes": 5,
            "path": notes_path.to_string_lossy()},
    ]);
    for (model, vision) in [("gpt-5.5", true), ("gpt-live", false)] {
        let (client, calls) = scripted_client(|_, _| Ok(reply("Seen.", Vec::new())));
        let mut request = native_chat_request("attach-chat", &project.path().to_string_lossy());
        request.model = Some(model.to_string());
        request.metadata.insert(
            spark_agent_adapter::AGENT_ATTACHMENTS_METADATA_KEY.to_string(),
            attachments.clone(),
        );

        let output = RustLlmAgentTurnBackend::new(client)
            .run_turn(request)
            .expect("an attachment turn runs");

        assert_eq!(output.final_assistant_text.as_deref(), Some("Seen."));
        let calls = calls.lock().unwrap();
        let message = calls[0].messages.last().expect("user message");
        assert_eq!(message.role, MessageRole::User);
        let text = message.text();
        assert!(text.starts_with("Do the work\n\nAttached files"), "{text}");
        for path in [&image_path, &notes_path] {
            assert!(text.contains(&*path.to_string_lossy()), "{text}");
        }
        let images = message
            .content
            .iter()
            .filter_map(|part| match part {
                ContentPart::Image { image } => Some(image.clone()),
                _ => None,
            })
            .collect::<Vec<_>>();
        if vision {
            assert_eq!(images.len(), 1, "{model}");
            assert_eq!(images[0].data.as_deref(), Some(&b"png-bytes"[..]));
            assert_eq!(images[0].media_type.as_deref(), Some("image/png"));
        } else {
            assert!(images.is_empty(), "{model}");
        }
    }
}

#[test]
fn a_native_message_sent_mid_turn_with_attachments_reaches_the_agent_as_references() {
    let project = tempfile::tempdir().unwrap();
    let project_path = project.path().to_string_lossy().into_owned();
    let attachment: spark_agent_adapter::AgentAttachment = serde_json::from_value(json!({
        "id": "a1", "filename": "log.txt", "media_type": "text/plain", "size_bytes": 3,
        "path": "/tmp/log.txt"}))
    .unwrap();
    let message = spark_agent_adapter::attachments::message_with_attachment_references(
        "See the log.",
        &[attachment],
    );
    let path = project_path.clone();
    let sent = message.clone();
    let (client, calls) = scripted_client(move |index, _| {
        if index == 0 {
            assert!(live_backend().send_message(&path, "attach-live", "message-1", &sent));
        }
        Ok(reply("Done.", Vec::new()))
    });

    RustLlmAgentTurnBackend::new(client)
        .run_turn(native_chat_request("attach-live", &project_path))
        .expect("turn output");

    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    let read = calls[1].messages.last().unwrap().text();
    assert!(read.starts_with("See the log.\n\nAttached files"), "{read}");
    assert!(
        read.contains("- log.txt (text/plain, 3 bytes): /tmp/log.txt"),
        "{read}"
    );
}

#[test]
fn a_retried_native_request_shows_a_retry_notice() {
    let project = tempfile::tempdir().unwrap();
    let (client, calls) = scripted_client(|index, _| {
        if index == 0 {
            let mut error = AdapterError::new(AdapterErrorKind::Server, "overloaded");
            error.retryable = true;
            error.retry_after = Some(0.0);
            return Err(error);
        }
        Ok(reply("Done.", Vec::new()))
    });
    let (streamed, sink) = streaming_sink();

    let output = RustLlmAgentTurnBackend::new(client)
        .run_turn_with_event_sink(
            native_chat_request("retry-chat", &project.path().to_string_lossy()),
            Some(sink),
        )
        .expect("a retried turn completes");

    assert_eq!(calls.lock().unwrap().len(), 2);
    assert_eq!(output.final_assistant_text.as_deref(), Some("Done."));
    for events in [&output.events, &*streamed.lock().unwrap()] {
        let notices = other_events(events, "warning");
        assert_eq!(notices.len(), 1, "{events:?}");
        assert_eq!(
            notices[0].message.as_deref(),
            Some("overloaded; retrying in 0s (attempt 1 of 2)")
        );
    }
}

/// An OpenAI-compatible endpoint that answers one streamed request with
/// "Seen." and hands back the request body.
fn one_shot_compatible_server() -> (String, std::sync::mpsc::Receiver<Value>) {
    use std::io::{BufRead, BufReader, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    let (sender, receiver) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut length = 0;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if line == "\r\n" {
                break;
            }
            if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                length = value.trim().parse::<usize>().unwrap();
            }
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        sender.send(serde_json::from_slice(&body).unwrap()).unwrap();
        let chunk = |delta: Value, finish: Value| {
            json!({"id": "fake", "object": "chat.completion.chunk", "model": "local-vl",
                "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]})
        };
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n\
             data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
            chunk(json!({"content": "Seen."}), Value::Null),
            chunk(json!({}), json!("stop")),
        )
        .unwrap();
    });
    (base_url, receiver)
}

#[test]
fn a_profiles_vision_applies_only_to_models_the_catalog_does_not_know() {
    let project = tempfile::tempdir().unwrap();
    let image_path = project.path().join("shot.png");
    fs::write(&image_path, b"png-bytes").unwrap();
    let attachments = json!([{"id": "a1", "filename": "shot.png", "media_type": "image/png",
        "size_bytes": 9, "path": image_path.to_string_lossy()}]);
    // The bundled catalog has no non-vision model, so this thread's catalog
    // declares one; `local-vl` stays unknown to it.
    let catalog = unified_llm_adapter::ModelCatalog::from_json(
        r#"[{"id": "team-text", "provider": "openai_compatible", "display_name": "Team Text",
            "context_window": null, "supports_tools": true, "supports_vision": false}]"#,
    )
    .unwrap();
    let image_parts = |model: &str| {
        let (base_url, bodies) = one_shot_compatible_server();
        let config = tempfile::tempdir().unwrap();
        fs::write(
            config.path().join("spark.toml"),
            format!(
                "[llm_profiles.seeing]\nprovider = 'openai_compatible'\nbase_url = '{base_url}'\n\
                 models = ['local-vl', 'team-text']\nvision = true\n"
            ),
        )
        .unwrap();
        let client =
            Client::from_env_map_and_profiles(&BTreeMap::new(), config.path(), None).unwrap();
        let mut request = native_chat_request("vision-profile", &project.path().to_string_lossy());
        request.provider = None;
        request.model = Some(model.to_string());
        request.llm_profile = Some("seeing".to_string());
        request.metadata.insert(
            spark_agent_adapter::AGENT_ATTACHMENTS_METADATA_KEY.to_string(),
            attachments.clone(),
        );
        let output = unified_llm_adapter::with_thread_catalog(catalog.clone(), || {
            RustLlmAgentTurnBackend::new(client).run_turn(request)
        })
        .expect("turn output");
        assert_eq!(output.final_assistant_text.as_deref(), Some("Seen."));
        let body = bodies.recv_timeout(Duration::from_secs(5)).unwrap();
        let user = body["messages"].as_array().unwrap().last().unwrap().clone();
        user["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|part| part["type"] == "image_url")
            .count()
    };

    // A catalogued non-vision model: the catalog wins over the profile.
    assert_eq!(image_parts("team-text"), 0);
    // A self-hosted model the catalog does not know: the profile declares it.
    assert_eq!(image_parts("local-vl"), 1);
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
    let plain = RustLlmCodergenBackend::new(Client::new())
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
    let first = RustLlmCodergenBackend::new(Client::new())
        .run(session_request(&BTreeMap::new()))
        .expect("first session node");
    assert_eq!(
        logged_codex_requests(&log_path, "thread/start")[0]["params"]["ephemeral"],
        json!(false)
    );
    assert_eq!(first.resume_metadata[thread_key], json!("thread-test"));
    fs::remove_file(&log_path).unwrap();
    RustLlmCodergenBackend::new(Client::new())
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
    let reset = RustLlmCodergenBackend::new(Client::new())
        .run(session_request(&first.resume_metadata))
        .expect("restarted session node");
    std::env::remove_var("SPARK_FAKE_CODEX_APP_SERVER_MODE");
    assert!(matches!(
        reset.response,
        spark_agent_adapter::CodergenBackendResponse::Text(_)
    ));
    assert!(reset
        .events
        .iter()
        .any(|event| event.event_type == "continuity_reset"
            && event.payload["session"] == json!("worker")));
    assert_eq!(
        logged_codex_requests(&log_path, "thread/start")[0]["params"]["ephemeral"],
        json!(false)
    );
    assert_eq!(reset.resume_metadata[thread_key], json!("thread-test"));
}

#[test]
fn native_session_history_round_trips_through_the_sessions_file() {
    let temp = tempfile::tempdir().expect("tempdir");
    let history_path = temp.path().join("sessions/run/planner.json");
    let calls = Arc::new(Mutex::new(Vec::new()));
    let adapter: Arc<dyn ProviderAdapter> = Arc::new(RecordingAdapter::new(
        "openai_compatible",
        Arc::clone(&calls),
    ));
    let client = Client::from_adapters(vec![adapter], None).expect("client");
    let request = |prompt: &str, resume: &BTreeMap<String, Value>| {
        let mut metadata = BTreeMap::from([(
            spark_agent_adapter::SESSION_HISTORY_PATH_METADATA_KEY.to_string(),
            json!(history_path.to_string_lossy()),
        )]);
        metadata.extend(resume.clone());
        CodergenBackendRequest {
            node_id: "plan".to_string(),
            prompt: prompt.to_string(),
            provider: "openai-compatible".to_string(),
            model: Some("agent-model".to_string()),
            runtime_mode: CodergenRuntimeMode::agent(),
            project_path: Some(temp.path().to_path_buf()),
            metadata,
            ..CodergenBackendRequest::default()
        }
    };

    let first = RustLlmCodergenBackend::new(client.clone())
        .run(request("Draft the plan", &BTreeMap::new()))
        .expect("first node");
    let saved: Vec<HistoryTurn> =
        serde_json::from_str(&fs::read_to_string(&history_path).expect("sessions file"))
            .expect("history");
    assert!(matches!(saved.first(), Some(HistoryTurn::User(_))));
    assert_eq!(
        first.resume_metadata[spark_agent_adapter::NATIVE_SESSION_HISTORY_METADATA_KEY],
        json!(history_path.to_string_lossy())
    );

    // A later node in a fresh backend continues the saved conversation.
    RustLlmCodergenBackend::new(client)
        .run(request("Revise the plan", &first.resume_metadata))
        .expect("second node");
    let calls = calls.lock().unwrap();
    let messages = serde_json::to_string(&calls.last().expect("second call").messages).unwrap();
    assert!(messages.contains("Draft the plan"), "{messages}");
    assert!(
        messages.contains("adapter response for agent-model"),
        "{messages}"
    );
    assert!(messages.contains("Revise the plan"), "{messages}");
}
