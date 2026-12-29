use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use spark_agent_adapter::{
    AgentError, AgentRequestUserInputAnswerRequest, AgentThreadResumeFailure, AgentTurnBackend,
    AgentTurnOutput, AgentTurnRequest,
};
use spark_common::events::{
    TurnStreamChannel, TurnStreamEvent, TurnStreamEventKind, TurnStreamSource,
};
use spark_common::settings::SparkSettings;
use spark_workspace::ConversationTurnRequest;
use tokio::time::{sleep, Duration};
use tower::ServiceExt;

fn install_assistant_guide(settings: &SparkSettings) -> &'static str {
    let guides = settings.bundled_dir().join("guides");
    std::fs::create_dir_all(&guides).unwrap();
    let guide = "test-assistant-guide";
    std::fs::write(guides.join("assistant.md"), guide).unwrap();
    guide
}

#[tokio::test]
async fn conversation_turn_route_executes_injected_backend_and_preserves_validation() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = project_settings(temp.path(), "/projects/http-turn");
    let guide = install_assistant_guide(&settings);
    let backend = ScriptedAgentTurnBackend::new(vec![
        AgentTurnOutput {
            final_assistant_text: Some("Previous route answer.".to_string()),
            ..AgentTurnOutput::default()
        },
        AgentTurnOutput {
            raw_log_lines: vec![spark_agent_adapter::AgentRawLogLine {
                direction: "outgoing".to_string(),
                line: "{\"event\":\"http-route-turn\"}".to_string(),
            }],
            events: vec![
                content_completed(
                    TurnStreamChannel::Assistant,
                    "Scripted route answer.",
                    "app-route-turn",
                    "final-answer",
                ),
                content_delta(
                    TurnStreamChannel::Reasoning,
                    "Checking route contracts",
                    "app-route-turn",
                    "reasoning",
                ),
                content_completed(
                    TurnStreamChannel::Reasoning,
                    "Checking route contracts.",
                    "app-route-turn",
                    "reasoning",
                ),
                model_tool_event("model_tool_call_start", "route-tool-1", "proposed", None),
                model_tool_event(
                    "model_tool_call_delta",
                    "route-tool-1",
                    "streaming",
                    Some("{\"query\":\"http route\"}"),
                ),
                model_tool_event("model_tool_call_end", "route-tool-1", "completed", None),
                tool_event(
                    TurnStreamEventKind::ToolCallStarted,
                    "route-tool-1",
                    "running",
                    "partial route output",
                ),
                tool_event(
                    TurnStreamEventKind::ToolCallCompleted,
                    "route-tool-1",
                    "completed",
                    "full route output",
                ),
                request_user_input_event(),
            ],
            final_assistant_text: Some("Scripted route answer.".to_string()),
            token_usage: Some(json!({"total": {"inputTokens": 8, "outputTokens": 4}})),
            ..AgentTurnOutput::default()
        },
    ]);
    let backend_requests = backend.requests();
    let app = crate::store_app(settings.clone(), Arc::new(backend));

    let first = request_json(
        app.clone(),
        "POST",
        "/workspace/api/conversations/conversation-http-turn/turns",
        Some(json!({
            "project_path": "/projects/http-turn",
            "message": "Prime route history",
            "provider": "codex",
            "chat_mode": "chat"
        })),
    )
    .await;
    assert_eq!(first.0, StatusCode::OK);
    wait_for_conversation_snapshot(
        &settings,
        "conversation-http-turn",
        "/projects/http-turn",
        |snapshot| {
            snapshot["turns"]
                .as_array()
                .expect("turns")
                .iter()
                .any(|turn| {
                    turn["role"] == "assistant"
                        && turn["status"] == "complete"
                        && turn["content"] == "Previous route answer."
                })
        },
    )
    .await;

    let response = request_json(
        app.clone(),
        "POST",
        "/workspace/api/conversations/conversation-http-turn/turns",
        Some(json!({
            "project_path": "/projects/http-turn",
            "message": "Ship it",
            "provider": "codex",
            "model": "gpt-5",
            "reasoning_effort": "HIGH",
            "chat_mode": "chat"
        })),
    )
    .await;
    assert_eq!(response.0, StatusCode::OK);
    // The acceptance: ids, status, and only the rows it committed. The
    // earlier exchange is history, which acceptance never reads or returns.
    assert_eq!(response.1["status"], "accepted");
    let changes = &response.1["changes"];
    assert_eq!(crate::row_payloads(changes, "turn").len(), 2);
    assert!(changes["rows"]
        .as_array()
        .unwrap()
        .iter()
        .all(|row| row["revision"] == response.1["revision"]));
    let effective = &crate::conversation_payload(changes)["effective"];
    assert_eq!(effective["provider"], "codex");
    assert_eq!(effective["model"], "gpt-5");
    assert_eq!(effective["reasoning_effort"], "high");
    assert_eq!(
        crate::stored_snapshot(&settings.data_dir, "conversation-http-turn")["turns"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    let assistant_turn = crate::row_payloads(&response.1["changes"], "turn")
        .into_iter()
        .find(|turn| turn["role"] == "assistant" && turn["status"] == "pending")
        .expect("assistant turn");
    assert_eq!(assistant_turn["content"], "");

    let final_snapshot = wait_for_conversation_snapshot(
        &settings,
        "conversation-http-turn",
        "/projects/http-turn",
        |snapshot| {
            let answer_complete = snapshot["turns"]
                .as_array()
                .expect("turns")
                .iter()
                .any(|turn| {
                    turn["role"] == "assistant"
                        && turn["status"] == "complete"
                        && turn["content"] == "Scripted route answer."
                });
            let input_pending = snapshot["segments"]
                .as_array()
                .expect("segments")
                .iter()
                .any(|segment| segment["kind"] == "request_user_input");
            answer_complete && input_pending
        },
    )
    .await;
    let assistant_turn = final_snapshot["turns"]
        .as_array()
        .expect("turns")
        .iter()
        .find(|turn| turn["role"] == "assistant" && turn["content"] == "Scripted route answer.")
        .expect("assistant turn");
    assert_eq!(
        assistant_turn["token_usage"]["total"]["inputTokens"],
        json!(8)
    );
    assert!(final_snapshot["segments"]
        .as_array()
        .expect("segments")
        .iter()
        .any(|segment| segment["kind"] == "assistant_message"
            && segment["content"] == "Scripted route answer."));
    assert!(final_snapshot["segments"]
        .as_array()
        .expect("segments")
        .iter()
        .any(|segment| segment["kind"] == "request_user_input"
            && segment["request_user_input"]["status"] == "pending"));
    assert!(final_snapshot["segments"]
        .as_array()
        .expect("segments")
        .iter()
        .any(|segment| segment["kind"] == "reasoning"
            && segment["content"] == "Checking route contracts."
            && segment["source"]["item_id"] == "reasoning"));
    assert!(final_snapshot["segments"]
        .as_array()
        .expect("segments")
        .iter()
        .any(|segment| segment["kind"] == "model_tool_call"
            && segment["status"] == "complete"
            && segment["tool_call"]["id"] == "route-tool-1"
            && segment["tool_call"]["arguments"] == json!({"query": "http route"})
            && segment["source"]["raw_kind"] == "model_tool_call_end"));
    assert!(final_snapshot["segments"]
        .as_array()
        .expect("segments")
        .iter()
        .any(|segment| segment["kind"] == "tool_call"
            && segment["status"] == "complete"
            && segment["tool_call"]["id"] == "route-tool-1"
            && segment["tool_call"]["output"] == "full route output"));

    let backend_requests = backend_requests.lock().expect("backend requests");
    assert_eq!(backend_requests.len(), 2);
    let backend_request = &backend_requests[1];
    assert_eq!(backend_request.conversation_id, "conversation-http-turn");
    assert_eq!(backend_request.project_path, "/projects/http-turn");
    assert_eq!(backend_request.prompt, "Ship it");
    assert!(
        backend_request.metadata[spark_agent_adapter::AGENT_INSTRUCTIONS_METADATA_KEY]
            .as_str()
            .expect("pinned frame")
            .starts_with(guide),
        "turns pin the assistant frame as instructions"
    );
    assert_eq!(backend_request.provider.as_deref(), Some("codex"));
    assert_eq!(backend_request.model.as_deref(), Some("gpt-5"));
    assert_eq!(backend_request.reasoning_effort.as_deref(), Some("high"));
    assert_eq!(backend_request.chat_mode.as_deref(), Some("chat"));
    let user_turn_id = backend_request.metadata["spark.workspace.user_turn_id"]
        .as_str()
        .expect("user turn id");
    let assistant_turn_id = backend_request.metadata["spark.workspace.assistant_turn_id"]
        .as_str()
        .expect("assistant turn id");
    assert!(crate::row_payloads(&response.1["changes"], "turn")
        .into_iter()
        .any(|turn| turn["id"] == user_turn_id && turn["content"] == "Ship it"));
    assert_eq!(assistant_turn["id"], assistant_turn_id);
    let history = serde_json::to_value(&backend_request.history).expect("history");
    assert_eq!(history.as_array().expect("history").len(), 2);
    assert_eq!(history[0]["role"], "user");
    assert_eq!(history[0]["content"], "Prime route history");
    assert_eq!(history[1]["role"], "assistant");
    assert_eq!(history[1]["content"], "Previous route answer.");
    assert!(history[0].get("id").is_none());
    assert!(history[1].get("status").is_none());
    drop(backend_requests);

    let project = spark_storage::ProjectRegistry::new(&settings.data_dir)
        .ensure_project_paths("/projects/http-turn")
        .expect("project");
    // Conversation state lives in the store's rows, not split files.
    for legacy in [
        "conversation.json",
        "transcript.jsonl",
        "events.jsonl",
        "state.json",
    ] {
        assert!(!project
            .conversations_dir
            .join("conversation-http-turn")
            .join(legacy)
            .exists());
    }
    let persisted = crate::conversations(settings.clone())
        .get_snapshot("conversation-http-turn", Some("/projects/http-turn"))
        .expect("persisted snapshot");
    assert_eq!(persisted["turns"], final_snapshot["turns"]);
    assert_eq!(persisted["segments"], final_snapshot["segments"]);
    let raw_log =
        spark_storage::ConversationRepository::new(crate::shared_store(&settings.data_dir))
            .read_codex_jsonrpc_trace("conversation-http-turn", "/projects/http-turn")
            .expect("raw log");
    assert!(
        raw_log.is_empty(),
        "Codex JSON-RPC traces are disabled unless SPARK_DEBUG_CODEX_JSONRPC=1"
    );

    crate::conversations(settings.clone())
        .start_turn(
            "conversation-http-queued",
            ConversationTurnRequest {
                project_path: "/projects/http-turn".to_string(),
                message: "Leave pending".to_string(),
                ..ConversationTurnRequest::default()
            },
        )
        .expect("pending turn");
    // A turn that has not started cannot take the message, so it queues.
    let queued = request_json(
        app.clone(),
        "POST",
        "/workspace/api/conversations/conversation-http-queued/turns",
        Some(json!({"project_path": "/projects/http-turn", "message": "Again"})),
    )
    .await;
    assert_eq!(queued.0, StatusCode::OK, "{}", queued.1);
    assert_eq!(queued.1["status"], "queued");
    assert_eq!(queued.1["assistant_turn_id"], Value::Null);
    let stored = crate::stored_snapshot(&settings.data_dir, "conversation-http-queued");
    let turns = stored["turns"].as_array().expect("turns");
    assert_eq!(turns.len(), 3);
    assert_eq!(turns[1]["status"], "pending");
    assert_eq!(turns[2]["content"], "Again");
    assert_eq!(turns[2]["status"], "queued");

    let empty = request_json(
        app.clone(),
        "POST",
        "/workspace/api/conversations/conversation-empty/turns",
        Some(json!({"project_path": "/projects/http-turn", "message": "   "})),
    )
    .await;
    assert_eq!(empty.0, StatusCode::BAD_REQUEST);
    assert_eq!(empty.1, json!({"detail": "Message is required."}));

    let missing_model = request_json(
        app.clone(),
        "POST",
        "/workspace/api/conversations/conversation-model/turns",
        Some(json!({"project_path": "/projects/http-turn", "message": "Hi", "provider": "claude-code"})),
    )
    .await;
    assert_eq!(missing_model.0, StatusCode::BAD_REQUEST);
    assert_eq!(
        missing_model.1,
        json!({"detail": "Provider claude-code requires an explicit model."})
    );

    let malformed = request_text(
        app,
        "POST",
        "/workspace/api/conversations/conversation-http-turn/turns",
        "{not-json",
        Some("application/json"),
    )
    .await;
    assert_eq!(malformed.0, StatusCode::BAD_REQUEST);
    assert!(malformed.2.starts_with("application/json"));
}

#[tokio::test]
async fn conversation_turn_route_rejects_direct_api_provider_and_routes_harness_turns() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = project_settings(temp.path(), "/projects/http-rust-agent");
    let guide = install_assistant_guide(&settings);
    let backend = ScriptedAgentTurnBackend::new(vec![AgentTurnOutput {
        events: vec![TurnStreamEvent::content_delta(
            TurnStreamChannel::Assistant,
            "route adapter response for gpt-route-agent",
        )],
        final_assistant_text: Some("route adapter response for gpt-route-agent".to_string()),
        ..AgentTurnOutput::default()
    }]);
    let requests = backend.requests();
    let app = crate::store_app(settings.clone(), Arc::new(backend));

    let rejected = request_json(
        app.clone(),
        "POST",
        "/workspace/api/conversations/conversation-http-rejected/turns",
        Some(json!({
            "project_path": "/projects/http-rust-agent",
            "message": "Direct API provider should be rejected.",
            "provider": "openai_compatible",
            "model": "gpt-route-agent"
        })),
    )
    .await;
    assert_eq!(rejected.0, StatusCode::BAD_REQUEST, "{}", rejected.1);

    let response = request_json(
        app,
        "POST",
        "/workspace/api/conversations/conversation-http-rust-agent/turns",
        Some(json!({
            "project_path": "/projects/http-rust-agent",
            "message": "Route through the harness agent backend.",
            "provider": "codex",
            "model": "gpt-route-agent",
            "reasoning_effort": "HIGH",
            "chat_mode": "chat"
        })),
    )
    .await;

    assert_eq!(response.0, StatusCode::OK);
    let turns = crate::row_payloads(&response.1["changes"], "turn");
    let assistant_turn = turns
        .into_iter()
        .find(|turn| turn["role"] == "assistant")
        .expect("assistant turn");
    assert_eq!(assistant_turn["status"], "pending");
    assert_eq!(assistant_turn["content"], "");

    let final_snapshot = wait_for_conversation_snapshot(
        &settings,
        "conversation-http-rust-agent",
        "/projects/http-rust-agent",
        |snapshot| {
            let turn_completed = snapshot["turns"]
                .as_array()
                .expect("turns")
                .iter()
                .any(|turn| {
                    turn["role"] == "assistant"
                        && turn["status"] == "complete"
                        && turn["content"] == "route adapter response for gpt-route-agent"
                });
            let segment_completed = snapshot["segments"]
                .as_array()
                .expect("segments")
                .iter()
                .any(|segment| {
                    segment["kind"] == "assistant_message"
                        && segment["status"] == "complete"
                        && segment["content"] == "route adapter response for gpt-route-agent"
                });
            turn_completed && segment_completed
        },
    )
    .await;
    let assistant_turn = final_snapshot["turns"]
        .as_array()
        .expect("turns")
        .iter()
        .find(|turn| turn["role"] == "assistant")
        .expect("assistant turn");
    assert_eq!(assistant_turn["status"], "complete");
    assert_eq!(
        assistant_turn["content"],
        "route adapter response for gpt-route-agent"
    );

    let requests = requests.lock().expect("requests");
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.provider.as_deref(), Some("codex"));
    assert_eq!(request.model.as_deref(), Some("gpt-route-agent"));
    assert_eq!(request.prompt, "Route through the harness agent backend.");
    assert_eq!(request.reasoning_effort.as_deref(), Some("high"));
    assert_eq!(request.chat_mode.as_deref(), Some("chat"));
    let instructions = request.metadata[spark_agent_adapter::AGENT_INSTRUCTIONS_METADATA_KEY]
        .as_str()
        .expect("pinned instructions");
    assert!(instructions.starts_with(guide), "{instructions}");
}

#[tokio::test]
async fn conversation_turn_route_persists_structured_backend_error_output() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = project_settings(temp.path(), "/projects/http-output-error");
    let app = crate::store_app(
        settings.clone(),
        Arc::new(ScriptedAgentTurnBackend::new(vec![AgentTurnOutput {
            events: vec![stream_error_event("route backend stream failed")],
            token_usage: Some(json!({"total": {"inputTokens": 9, "outputTokens": 1}})),
            ..AgentTurnOutput::default()
        }])),
    );

    let response = request_json(
        app,
        "POST",
        "/workspace/api/conversations/conversation-http-output-error/turns",
        Some(json!({
            "project_path": "/projects/http-output-error",
            "message": "Preserve this failed output"
        })),
    )
    .await;

    assert_eq!(response.0, StatusCode::OK);
    let started_assistant_turn = crate::row_payloads(&response.1["changes"], "turn")
        .into_iter()
        .find(|turn| turn["role"] == "assistant")
        .expect("assistant turn");
    assert_eq!(started_assistant_turn["status"], "pending");
    assert_eq!(started_assistant_turn["content"], "");

    let final_snapshot = wait_for_conversation_snapshot(
        &settings,
        "conversation-http-output-error",
        "/projects/http-output-error",
        |snapshot| {
            snapshot["turns"]
                .as_array()
                .expect("turns")
                .iter()
                .any(|turn| {
                    // The error commits as it happens; the usage, when the
                    // call returns.
                    turn["role"] == "assistant"
                        && turn["status"] == "failed"
                        && turn["token_usage"].is_object()
                })
        },
    )
    .await;
    let assistant_turn = final_snapshot["turns"]
        .as_array()
        .expect("turns")
        .iter()
        .find(|turn| turn["role"] == "assistant")
        .expect("assistant turn");
    assert_eq!(assistant_turn["status"], "failed");
    assert_eq!(assistant_turn["error"], "route backend stream failed");
    assert_eq!(
        assistant_turn["token_usage"],
        json!({"total": {"inputTokens": 9, "outputTokens": 1}})
    );
    assert!(final_snapshot["segments"]
        .as_array()
        .expect("segments")
        .iter()
        .any(|segment| segment["kind"] == "assistant_message"
            && segment["status"] == "failed"
            && segment["error"] == "route backend stream failed"));
    let persisted = crate::conversations(settings.clone())
        .get_snapshot(
            "conversation-http-output-error",
            Some("/projects/http-output-error"),
        )
        .expect("persisted snapshot");
    assert_eq!(persisted["turns"], final_snapshot["turns"]);
    assert_eq!(persisted["segments"], final_snapshot["segments"]);

    let events = wait_for_conversation_events(
        &settings,
        "conversation-http-output-error",
        "/projects/http-output-error",
        0,
        |events| {
            events.iter().any(|event| {
                event["type"] == "turn_upsert"
                    && event["turn"]["status"] == "failed"
                    && event["turn"]["error"] == "route backend stream failed"
            }) && events.iter().any(|event| {
                event["type"] == "segment_upsert"
                    && event["segment"]["status"] == "failed"
                    && event["segment"]["error"] == "route backend stream failed"
            })
        },
    )
    .await;
    assert!(events.iter().any(|event| {
        event["type"] == "turn_upsert"
            && event["turn"]["status"] == "failed"
            && event["turn"]["error"] == "route backend stream failed"
    }));
    assert!(events.iter().any(|event| {
        event["type"] == "segment_upsert"
            && event["segment"]["status"] == "failed"
            && event["segment"]["error"] == "route backend stream failed"
    }));
}

#[tokio::test]
async fn conversation_turn_route_persists_thread_resume_failure_details() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = project_settings(temp.path(), "/projects/http-resume-failure");
    let app = crate::store_app(
        settings.clone(),
        Arc::new(ScriptedAgentTurnBackend::new(vec![AgentTurnOutput {
            token_usage: Some(json!({"total": {"inputTokens": 5, "outputTokens": 0}})),
            thread_resume_failure: Some(AgentThreadResumeFailure {
                message: "route thread resume failed".to_string(),
                error_code: Some("thread_resume_failed".to_string()),
                details: Some(json!({"thread_id": "thread-http-resume"})),
            }),
            ..AgentTurnOutput::default()
        }])),
    );

    let response = request_json(
        app,
        "POST",
        "/workspace/api/conversations/conversation-http-resume-failure/turns",
        Some(json!({
            "project_path": "/projects/http-resume-failure",
            "message": "Resume this thread"
        })),
    )
    .await;

    assert_eq!(response.0, StatusCode::OK);
    let started_assistant_turn = crate::row_payloads(&response.1["changes"], "turn")
        .into_iter()
        .find(|turn| turn["role"] == "assistant")
        .expect("assistant turn");
    assert_eq!(started_assistant_turn["status"], "pending");

    let final_snapshot = wait_for_conversation_snapshot(
        &settings,
        "conversation-http-resume-failure",
        "/projects/http-resume-failure",
        |snapshot| {
            snapshot["turns"]
                .as_array()
                .expect("turns")
                .iter()
                .any(|turn| {
                    turn["role"] == "assistant"
                        && turn["status"] == "failed"
                        && turn["error_code"] == "thread_resume_failed"
                })
        },
    )
    .await;
    let assistant_turn = final_snapshot["turns"]
        .as_array()
        .expect("turns")
        .iter()
        .find(|turn| turn["role"] == "assistant")
        .expect("assistant turn");
    assert_eq!(assistant_turn["status"], "failed");
    assert_eq!(assistant_turn["error"], "route thread resume failed");
    assert_eq!(assistant_turn["error_code"], "thread_resume_failed");
    assert_eq!(
        assistant_turn["token_usage"],
        json!({"total": {"inputTokens": 5, "outputTokens": 0}})
    );
    assert_eq!(final_snapshot["event_log"][0]["kind"], "continuity_reset");
    assert_eq!(
        final_snapshot["event_log"][0]["details"]["thread_id"],
        "thread-http-resume"
    );
    let persisted = crate::conversations(settings.clone())
        .get_snapshot(
            "conversation-http-resume-failure",
            Some("/projects/http-resume-failure"),
        )
        .expect("persisted snapshot");
    assert_eq!(persisted["turns"], final_snapshot["turns"]);
    assert_eq!(persisted["event_log"], final_snapshot["event_log"]);

    let events = wait_for_conversation_events(
        &settings,
        "conversation-http-resume-failure",
        "/projects/http-resume-failure",
        0,
        |events| {
            events.iter().any(|event| {
                event["type"] == "turn_upsert"
                    && event["turn"]["status"] == "failed"
                    && event["turn"]["error_code"] == "thread_resume_failed"
            })
        },
    )
    .await;
    assert!(!events.is_empty());
}

async fn wait_for_conversation_events<F>(
    settings: &SparkSettings,
    conversation_id: &str,
    project_path: &str,
    revision: i64,
    predicate: F,
) -> Vec<Value>
where
    F: Fn(&[Value]) -> bool,
{
    let _ = (project_path, revision);
    let mut last_events = Vec::new();
    for _ in 0..100 {
        let events = crate::stored_upserts(settings, conversation_id);
        if predicate(&events) {
            return events;
        }
        last_events = events;
        sleep(Duration::from_millis(10)).await;
    }
    panic!(
        "conversation events did not satisfy predicate: {}",
        serde_json::to_string_pretty(&last_events).expect("events json")
    );
}

#[tokio::test]
async fn conversation_turn_route_returns_workspace_error_for_backend_trait_failure() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = project_settings(temp.path(), "/projects/http-backend-error");
    let backend = ScriptedAgentTurnBackend::new(Vec::new());
    let backend_requests = backend.requests();
    let app = crate::store_app(settings.clone(), Arc::new(backend));

    let response = request_json(
        app,
        "POST",
        "/workspace/api/conversations/conversation-http-backend-error/turns",
        Some(json!({
            "project_path": "/projects/http-backend-error",
            "message": "Backend should fail"
        })),
    )
    .await;

    assert_eq!(response.0, StatusCode::OK);
    let started_assistant_turn = crate::row_payloads(&response.1["changes"], "turn")
        .into_iter()
        .find(|turn| turn["role"] == "assistant")
        .expect("assistant turn");
    assert_eq!(started_assistant_turn["status"], "pending");

    let final_snapshot = wait_for_conversation_snapshot(
        &settings,
        "conversation-http-backend-error",
        "/projects/http-backend-error",
        |snapshot| {
            snapshot["turns"]
                .as_array()
                .expect("turns")
                .iter()
                .any(|turn| {
                    turn["role"] == "assistant"
                        && turn["status"] == "failed"
                        && turn["error"] == "No scripted agent output available."
                })
        },
    )
    .await;
    assert!(final_snapshot["turns"]
        .as_array()
        .expect("turns")
        .iter()
        .any(|turn| turn["role"] == "assistant"
            && turn["status"] == "failed"
            && turn["error"] == "No scripted agent output available."));
    let backend_requests = backend_requests.lock().expect("backend requests");
    assert_eq!(backend_requests.len(), 1);
    assert_eq!(backend_requests[0].prompt, "Backend should fail");
}

#[tokio::test]
async fn request_user_input_answer_route_continues_pending_requests() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = project_settings(temp.path(), "/projects/http-input");
    // Built first: startup settles turns left in flight, pending questions included.
    let backend = ScriptedAgentTurnBackend::with_answer_outputs(
        Vec::new(),
        vec![AgentTurnOutput {
            final_assistant_text: Some("Route answer after input.".to_string()),
            token_usage: Some(json!({"total": {"inputTokens": 4, "outputTokens": 2}})),
            ..AgentTurnOutput::default()
        }],
    );
    let answer_requests = backend.answer_requests();
    let app = crate::store_app(settings.clone(), Arc::new(backend));
    let service = crate::conversations(settings.clone());
    let (prepared, _) = service
        .start_turn(
            "conversation-http-input",
            ConversationTurnRequest {
                project_path: "/projects/http-input".to_string(),
                message: "Need input".to_string(),
                provider: Some("claude-code".to_string()),
                model: Some("claude-route-input".to_string()),
                reasoning_effort: Some("HIGH".to_string()),
                chat_mode: Some("chat".to_string()),
                ..ConversationTurnRequest::default()
            },
        )
        .expect("start");
    service
        .ingest_agent_turn_output(
            "conversation-http-input",
            "/projects/http-input",
            &prepared.assistant_turn_id,
            "chat",
            AgentTurnOutput {
                events: vec![request_user_input_event()],
                ..AgentTurnOutput::default()
            },
        )
        .expect("pending request");

    use super::environment_auth_route_contracts::agent_request;
    use spark_agent_adapter::AgentSession;
    let store = crate::shared_store(&settings.data_dir);
    let path =
        "/workspace/api/conversations/conversation-http-input/request-user-input/decision/answer";
    let body = json!({"project_path": "/projects/http-input", "answers": {"decision": "Approve"}});
    let token = store
        .agent_tokens
        .token(AgentSession::Conversation("conversation-http-input".into()))
        .unwrap();
    agent_request(
        &app,
        &token,
        "POST",
        path,
        body.clone(),
        StatusCode::FORBIDDEN,
    )
    .await;
    store.ensure_project_paths("/projects/other").unwrap();
    spark_storage::ConversationRepository::new(store.clone())
        .touch_conversation("peer", "/projects/other")
        .unwrap();
    let peer = store
        .agent_tokens
        .token(AgentSession::Conversation("peer".into()))
        .unwrap();
    let answered = agent_request(&app, &peer, "POST", path, body, StatusCode::OK).await;
    let segment = crate::row_payloads(&answered["changes"], "segment")
        .into_iter()
        .find(|segment| segment["kind"] == "request_user_input")
        .expect("request segment");
    assert_eq!(segment["request_user_input"]["status"], "answered");
    assert_eq!(segment["status"], "complete");
    let assistant_turn = crate::row_payloads(&answered["changes"], "turn")
        .into_iter()
        .find(|turn| turn["id"] == prepared.assistant_turn_id)
        .expect("assistant turn");
    assert_eq!(assistant_turn["status"], "complete");
    assert_eq!(assistant_turn["content"], "Route answer after input.");
    assert_eq!(
        assistant_turn["token_usage"]["total"]["inputTokens"],
        json!(4)
    );
    let answer_requests = answer_requests.lock().expect("answer requests");
    assert_eq!(answer_requests.len(), 1);
    assert_eq!(
        answer_requests[0].conversation_id,
        "conversation-http-input"
    );
    assert_eq!(answer_requests[0].project_path, "/projects/http-input");
    assert_eq!(answer_requests[0].request_id, "input-1");
    assert_eq!(
        answer_requests[0].assistant_turn_id,
        prepared.assistant_turn_id
    );
    assert_eq!(answer_requests[0].answers["decision"], "Approve");
    assert_eq!(answer_requests[0].provider.as_deref(), Some("claude-code"));
    assert_eq!(
        answer_requests[0].model.as_deref(),
        Some("claude-route-input")
    );
    assert_eq!(answer_requests[0].reasoning_effort.as_deref(), Some("high"));
    assert_eq!(answer_requests[0].chat_mode.as_deref(), Some("chat"));
    drop(answer_requests);

    let changed = request_json(
        app.clone(),
        "POST",
        "/workspace/api/conversations/conversation-http-input/request-user-input/decision/answer",
        Some(json!({
            "project_path": "/projects/http-input",
            "answers": {"decision": "Reject"}
        })),
    )
    .await;
    assert_eq!(changed.0, StatusCode::CONFLICT);

    let missing = request_json(
        app,
        "POST",
        "/workspace/api/conversations/conversation-http-input/request-user-input/missing/answer",
        Some(json!({
            "project_path": "/projects/http-input",
            "answers": {"decision": "Approve"}
        })),
    )
    .await;
    assert_eq!(missing.0, StatusCode::NOT_FOUND);
    assert_eq!(
        missing.1,
        json!({"detail": "Unknown conversation input request: missing"})
    );
}

#[tokio::test]
async fn workspace_request_user_input_answer_route_rejects_run_node_conversations() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let backend = ScriptedAgentTurnBackend::with_answer_outputs(Vec::new(), Vec::new());
    let answer_requests = backend.answer_requests();
    let app = crate::store_app(settings.clone(), Arc::new(backend));

    let store = crate::shared_store(&settings.data_dir);
    let repo = spark_storage::ConversationRepository::new(store);
    let project_path = repo
        .project_paths("/projects/run-node-isolation")
        .expect("project paths")
        .project_path;
    let run_node_id = "run-1:work:0:0";
    crate::seed_historical_run_node(
        &settings.data_dir,
        run_node_id,
        &project_path,
        Some("input-1"),
    );

    let (status, body, _) = request_json(
        app,
        "POST",
        &format!("/workspace/api/conversations/{run_node_id}/request-user-input/input-1/answer"),
        Some(json!({
            "project_path": "/projects/run-node-isolation",
            "answers": {"decision": "Approve"}
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(
        body["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("workflow run node")),
        "{body}"
    );
    assert!(
        answer_requests.lock().unwrap().is_empty(),
        "workspace route must not deliver answers to a run_node turn"
    );
    let snapshot = repo
        .read_snapshot(run_node_id, None)
        .expect("read snapshot")
        .expect("run_node snapshot");
    let segment = snapshot["segments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|seg| seg["kind"] == "request_user_input")
        .expect("question segment");
    assert_eq!(segment["status"], "pending");
    assert_eq!(segment["request_user_input"]["status"], "pending");
}

#[tokio::test]
async fn request_user_input_answer_route_carries_a_typed_form_reply_end_to_end() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = project_settings(temp.path(), "/projects/http-form");
    let backend = ScriptedAgentTurnBackend::with_answer_outputs(
        Vec::new(),
        vec![AgentTurnOutput {
            final_assistant_text: Some("Form taken.".to_string()),
            ..AgentTurnOutput::default()
        }],
    );
    let answer_requests = backend.answer_requests();
    let app = crate::store_app(settings.clone(), Arc::new(backend));
    let service = crate::conversations(settings.clone());
    let (prepared, _) = service
        .start_turn(
            "conversation-http-form",
            ConversationTurnRequest {
                project_path: "/projects/http-form".to_string(),
                message: "Need a form".to_string(),
                provider: Some("claude-code".to_string()),
                model: Some("claude-route-form".to_string()),
                chat_mode: Some("chat".to_string()),
                ..ConversationTurnRequest::default()
            },
        )
        .expect("start");
    let form = json!({"harness": "acp:fake", "harness_label": "Fake", "message": "Pick.",
        "schema": {"type": "object", "properties": {
            "count": {"type": "integer"}, "agree": {"type": "boolean"},
            "tags": {"type": "array", "items": {"type": "string", "enum": ["a", "b"]}}},
            "required": ["count"]}});
    let mut asked = request_user_input_event();
    asked.source.item_id = Some("acp-form-1".to_string());
    asked.request_user_input =
        Some(json!({"request_id": "acp-form-1", "questions": [], "form": form}));
    service
        .ingest_agent_turn_output(
            "conversation-http-form",
            "/projects/http-form",
            &prepared.assistant_turn_id,
            "chat",
            AgentTurnOutput {
                events: vec![asked],
                ..AgentTurnOutput::default()
            },
        )
        .expect("pending form");

    let path =
        "/workspace/api/conversations/conversation-http-form/request-user-input/acp-form-1/answer";
    for body in [
        json!({"project_path": "/projects/http-form", "answers": {"count": "0"}}),
        json!({"project_path": "/projects/http-form",
            "form": {"action": "accept", "content": {"count": 0.5}}}),
        json!({"project_path": "/projects/http-form", "form": {"action": "maybe"}}),
    ] {
        let refused = request_json(app.clone(), "POST", path, Some(body.clone())).await;
        assert!(refused.0.is_client_error(), "{body}: {refused:?}");
    }
    assert!(
        answer_requests.lock().unwrap().is_empty(),
        "nothing reached the agent"
    );

    let reply = json!({"action": "accept", "content": {"count": 0, "agree": false, "tags": []}});
    let answered = request_json(
        app.clone(),
        "POST",
        path,
        Some(json!({"project_path": "/projects/http-form", "form": reply})),
    )
    .await;
    assert_eq!(answered.0, StatusCode::OK, "{answered:?}");
    let segment = crate::row_payloads(&answered.1["changes"], "segment")
        .into_iter()
        .find(|segment| segment["kind"] == "request_user_input")
        .expect("request segment");
    assert_eq!(segment["request_user_input"]["status"], "answered");
    assert_eq!(segment["request_user_input"]["form"], form);
    assert_eq!(segment["request_user_input"]["reply"], reply);
    let answer_requests = answer_requests.lock().expect("answer requests");
    assert_eq!(answer_requests.len(), 1);
    assert_eq!(answer_requests[0].request_id, "acp-form-1");
    assert_eq!(
        json!(answer_requests[0].form),
        reply,
        "typed, not stringified"
    );
    assert!(answer_requests[0].answers.is_empty());
}

#[tokio::test]
async fn request_user_input_answer_route_returns_backend_errors_without_expiring_request() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = project_settings(temp.path(), "/projects/http-input-backend-error");
    let backend = ScriptedAgentTurnBackend::with_answer_outputs(Vec::new(), Vec::new());
    let answer_requests = backend.answer_requests();
    let app = crate::store_app(settings.clone(), Arc::new(backend));
    let service = crate::conversations(settings.clone());
    let (prepared, _) = service
        .start_turn(
            "conversation-http-input-backend-error",
            ConversationTurnRequest {
                project_path: "/projects/http-input-backend-error".to_string(),
                message: "Need input".to_string(),
                ..ConversationTurnRequest::default()
            },
        )
        .expect("start");
    service
        .ingest_agent_turn_output(
            "conversation-http-input-backend-error",
            "/projects/http-input-backend-error",
            &prepared.assistant_turn_id,
            "chat",
            AgentTurnOutput {
                events: vec![request_user_input_event()],
                ..AgentTurnOutput::default()
            },
        )
        .expect("pending request");

    let response = request_json(
        app,
        "POST",
        "/workspace/api/conversations/conversation-http-input-backend-error/request-user-input/decision/answer",
        Some(json!({
            "project_path": "/projects/http-input-backend-error",
            "answers": {"decision": "Approve"}
        })),
    )
    .await;

    assert_eq!(response.0, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        response.1,
        json!({"detail": "No scripted agent answer output available."})
    );
    assert!(response.1.get("segments").is_none());
    let answer_requests = answer_requests.lock().expect("answer requests");
    assert_eq!(answer_requests.len(), 1);
    assert_eq!(answer_requests[0].request_id, "input-1");
    drop(answer_requests);

    let snapshot = crate::conversations(settings)
        .get_snapshot(
            "conversation-http-input-backend-error",
            Some("/projects/http-input-backend-error"),
        )
        .expect("stored snapshot");
    let segment = snapshot["segments"]
        .as_array()
        .expect("segments")
        .iter()
        .find(|segment| segment["kind"] == "request_user_input")
        .expect("request segment");
    assert_eq!(segment["status"], "complete");
    assert_eq!(segment["request_user_input"]["status"], "answered");
    assert_eq!(
        segment["request_user_input"]["answers"]["decision"],
        "Approve"
    );
    assert!(segment.get("error").is_none());
    let assistant_turn = snapshot["turns"]
        .as_array()
        .expect("turns")
        .iter()
        .find(|turn| turn["id"] == prepared.assistant_turn_id)
        .expect("assistant turn");
    assert_eq!(assistant_turn["status"], "streaming");
    assert!(assistant_turn.get("error").is_none());
}

/// The browser names the user turn so it can render it before the response;
/// resending the same request returns the current state without a new turn.
#[tokio::test]
async fn conversation_turn_route_keeps_client_turn_id_and_ignores_a_resend() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = project_settings(temp.path(), "/projects/client-id");
    let backend = ScriptedAgentTurnBackend::new(vec![AgentTurnOutput {
        final_assistant_text: Some("Only answer.".to_string()),
        ..AgentTurnOutput::default()
    }]);
    let backend_requests = backend.requests();
    let app = crate::store_app(settings.clone(), Arc::new(backend));
    let uri = "/workspace/api/conversations/conversation-client-id/turns";
    let body = json!({
        "project_path": "/projects/client-id",
        "message": "Hello",
        "provider": "codex",
        "client_turn_id": "turn-browser1",
    });
    let turns_of = |snapshot: &Value| snapshot["turns"].as_array().expect("turns").clone();

    let (status, first, _) = request_json(app.clone(), "POST", uri, Some(body.clone())).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(first["user_turn_id"], "turn-browser1");
    assert_eq!(first["client_turn_id"], "turn-browser1");
    let user_turn = crate::row_payloads(&first["changes"], "turn")
        .into_iter()
        .find(|turn| turn["role"] == "user")
        .expect("user turn")
        .clone();
    assert_eq!(user_turn["id"], "turn-browser1");
    assert_eq!(user_turn["content"], "Hello");
    let answered = wait_for_conversation_snapshot(
        &settings,
        "conversation-client-id",
        "/projects/client-id",
        |snapshot| {
            snapshot["turns"]
                .as_array()
                .expect("turns")
                .iter()
                .any(|turn| turn["role"] == "assistant" && turn["status"] == "complete")
        },
    )
    .await;

    let (status, resent, _) = request_json(app.clone(), "POST", uri, Some(body.clone())).await;
    assert_eq!(status, StatusCode::OK);
    // The original acceptance again, at its rows' current state; no new turn.
    assert_eq!(resent["user_turn_id"], first["user_turn_id"]);
    assert_eq!(resent["assistant_turn_id"], first["assistant_turn_id"]);
    assert_eq!(resent["status"], "accepted");
    assert!(crate::row_payloads(&resent["changes"], "turn")
        .iter()
        .any(|turn| turn["id"] == first["assistant_turn_id"] && turn["status"] == "complete"));
    assert_eq!(
        turns_of(&crate::stored_snapshot(
            &settings.data_dir,
            "conversation-client-id"
        ))
        .len(),
        turns_of(&answered).len()
    );
    assert_eq!(backend_requests.lock().expect("requests").len(), 1);
    // Reusing the id for a different message is a conflict.
    let mut conflicting = body;
    conflicting["message"] = json!("Something else");
    let (status, conflict, _) = request_json(app.clone(), "POST", uri, Some(conflicting)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{conflict}");
    assert_eq!(conflict["code"], "turn_id_conflict");
    assert!(conflict["detail"]
        .as_str()
        .unwrap()
        .starts_with("turn_id_conflict"));
    // The conflict starts nothing either.
    assert_eq!(backend_requests.lock().expect("requests").len(), 1);

    let (status, _, _) = request_json(
        app.clone(),
        "POST",
        uri,
        Some(json!({
            "project_path": "/projects/client-id",
            "message": "Bad id",
            "client_turn_id": "../escape",
        })),
    )
    .await;
    assert!(status.is_client_error(), "{status}");
}

pub(super) async fn request_json(
    app: axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value, String) {
    let mut builder = Request::builder().method(method).uri(uri);
    let request = if let Some(body) = body {
        builder = builder.header("content-type", "application/json");
        builder
            .body(Body::from(body.to_string()))
            .expect("request body")
    } else {
        builder.body(Body::empty()).expect("request body")
    };
    let response = app.oneshot(crate::local(request)).await.expect("response");
    let status = response.status();
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_string();
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let value = serde_json::from_slice::<Value>(&bytes).expect("json");
    (status, value, content_type)
}

pub(super) async fn wait_for_conversation_snapshot<F>(
    settings: &SparkSettings,
    conversation_id: &str,
    project_path: &str,
    predicate: F,
) -> Value
where
    F: Fn(&Value) -> bool,
{
    let service = crate::conversations(settings.clone());
    let mut last_snapshot = None;
    for _ in 0..100 {
        let snapshot = service
            .get_snapshot(conversation_id, Some(project_path))
            .expect("snapshot");
        if predicate(&snapshot) {
            return snapshot;
        }
        last_snapshot = Some(snapshot);
        sleep(Duration::from_millis(10)).await;
    }
    panic!(
        "conversation snapshot did not satisfy predicate: {}",
        serde_json::to_string_pretty(&last_snapshot).expect("snapshot json")
    );
}

async fn request_text(
    app: axum::Router,
    method: &str,
    uri: &str,
    body: &str,
    content_type: Option<&str>,
) -> (StatusCode, String, String) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(content_type) = content_type {
        builder = builder.header("content-type", content_type);
    }
    let request = builder
        .body(Body::from(body.to_string()))
        .expect("request body");
    let response = app.oneshot(crate::local(request)).await.expect("response");
    let status = response.status();
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_string();
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    (
        status,
        String::from_utf8(bytes.to_vec()).expect("utf-8"),
        content_type,
    )
}

#[derive(Clone)]
pub(super) struct ScriptedAgentTurnBackend {
    requests: Arc<Mutex<Vec<AgentTurnRequest>>>,
    outputs: Arc<Mutex<VecDeque<AgentTurnOutput>>>,
    answer_requests: Arc<Mutex<Vec<AgentRequestUserInputAnswerRequest>>>,
    answer_outputs: Arc<Mutex<VecDeque<AgentTurnOutput>>>,
}

impl ScriptedAgentTurnBackend {
    pub(super) fn new(outputs: Vec<AgentTurnOutput>) -> Self {
        Self::with_answer_outputs(outputs, Vec::new())
    }

    fn with_answer_outputs(
        mut outputs: Vec<AgentTurnOutput>,
        mut answer_outputs: Vec<AgentTurnOutput>,
    ) -> Self {
        for (index, output) in outputs.iter_mut().enumerate() {
            add_final_answer_event(output, &format!("scripted-turn-{index}"));
        }
        for (index, output) in answer_outputs.iter_mut().enumerate() {
            add_final_answer_event(output, &format!("scripted-answer-{index}"));
        }
        Self {
            requests: Arc::new(Mutex::new(Vec::new())),
            outputs: Arc::new(Mutex::new(VecDeque::from(outputs))),
            answer_requests: Arc::new(Mutex::new(Vec::new())),
            answer_outputs: Arc::new(Mutex::new(VecDeque::from(answer_outputs))),
        }
    }

    pub(super) fn requests(&self) -> Arc<Mutex<Vec<AgentTurnRequest>>> {
        Arc::clone(&self.requests)
    }

    fn answer_requests(&self) -> Arc<Mutex<Vec<AgentRequestUserInputAnswerRequest>>> {
        Arc::clone(&self.answer_requests)
    }
}

fn add_final_answer_event(output: &mut AgentTurnOutput, app_turn_id: &str) {
    if output
        .events
        .iter()
        .any(|event| event.kind == TurnStreamEventKind::Error)
    {
        return;
    }
    let Some(text) = output.final_assistant_text.clone() else {
        return;
    };
    if output.events.iter().any(|event| {
        event.kind == TurnStreamEventKind::ContentCompleted
            && event.channel == Some(TurnStreamChannel::Assistant)
            && event.phase.as_deref() == Some("final_answer")
    }) {
        return;
    }
    output.events.push(content_completed(
        TurnStreamChannel::Assistant,
        &text,
        app_turn_id,
        "final",
    ));
}

impl AgentTurnBackend for ScriptedAgentTurnBackend {
    fn run_turn(&self, request: AgentTurnRequest) -> Result<AgentTurnOutput, AgentError> {
        self.requests.lock().expect("requests").push(request);
        self.outputs
            .lock()
            .expect("outputs")
            .pop_front()
            .ok_or_else(|| AgentError {
                message: "No scripted agent output available.".to_string(),
                retryable: false,
                raw: None,
            })
    }

    fn answer_request_user_input(
        &self,
        request: AgentRequestUserInputAnswerRequest,
    ) -> Result<AgentTurnOutput, AgentError> {
        self.answer_requests
            .lock()
            .expect("answer requests")
            .push(request);
        self.answer_outputs
            .lock()
            .expect("answer outputs")
            .pop_front()
            .ok_or_else(|| AgentError {
                message: "No scripted agent answer output available.".to_string(),
                retryable: false,
                raw: None,
            })
    }
}

fn request_user_input_event() -> TurnStreamEvent {
    TurnStreamEvent {
        kind: TurnStreamEventKind::RequestUserInputRequested,
        channel: None,
        source: TurnStreamSource {
            app_turn_id: Some("app-turn".to_string()),
            item_id: Some("input-1".to_string()),
            ..TurnStreamSource::default()
        },
        content_delta: None,
        message: None,
        tool_call: None,
        request_user_input: Some(json!({
            "itemId": "input-1",
            "questions": [
                {
                    "id": "decision",
                    "header": "Approve",
                    "question": "Approve this change?",
                    "options": [
                        {"label": "Approve", "description": "Continue"},
                        {"label": "Reject", "description": "Stop"}
                    ]
                }
            ]
        })),
        token_usage: None,
        error: None,
        error_code: None,
        details: None,
        phase: None,
        status: None,
    }
}

fn content_delta(
    channel: TurnStreamChannel,
    text: &str,
    app_turn_id: &str,
    item_id: &str,
) -> TurnStreamEvent {
    let mut event = TurnStreamEvent::content_delta(channel, text);
    event.source = source(app_turn_id, item_id);
    event
}

fn content_completed(
    channel: TurnStreamChannel,
    text: &str,
    app_turn_id: &str,
    item_id: &str,
) -> TurnStreamEvent {
    TurnStreamEvent {
        kind: TurnStreamEventKind::ContentCompleted,
        channel: Some(channel),
        source: source(app_turn_id, item_id),
        content_delta: Some(text.to_string()),
        message: Some(text.to_string()),
        tool_call: None,
        request_user_input: None,
        token_usage: None,
        error: None,
        error_code: None,
        details: None,
        phase: Some("final_answer".to_string()),
        status: None,
    }
}

fn model_tool_event(kind: &str, id: &str, status: &str, delta: Option<&str>) -> TurnStreamEvent {
    let mut tool_call = json!({
        "id": id,
        "kind": "model_tool_call",
        "status": status,
        "name": "lookup",
        "title": "lookup",
        "arguments": {"query": "http route"},
    });
    if let Some(delta) = delta {
        tool_call["delta"] = json!(delta);
    }

    TurnStreamEvent {
        kind: TurnStreamEventKind::Other(kind.to_string()),
        channel: None,
        source: TurnStreamSource {
            app_turn_id: Some("app-route-turn".to_string()),
            item_id: Some(id.to_string()),
            response_id: Some("resp-route".to_string()),
            raw_kind: Some(kind.to_string()),
            ..TurnStreamSource::default()
        },
        content_delta: delta.map(str::to_string),
        message: None,
        tool_call: Some(tool_call),
        request_user_input: None,
        token_usage: None,
        error: None,
        error_code: None,
        details: None,
        phase: None,
        status: Some(status.to_string()),
    }
}

fn tool_event(kind: TurnStreamEventKind, id: &str, status: &str, output: &str) -> TurnStreamEvent {
    TurnStreamEvent {
        kind,
        channel: None,
        source: source("app-route-turn", id),
        content_delta: None,
        message: None,
        tool_call: Some(json!({
            "id": id,
            "kind": "command_execution",
            "status": status,
            "title": "Run command",
            "output": output,
            "file_paths": [],
        })),
        request_user_input: None,
        token_usage: None,
        error: None,
        error_code: None,
        details: None,
        phase: None,
        status: None,
    }
}

fn stream_error_event(message: &str) -> TurnStreamEvent {
    TurnStreamEvent {
        kind: TurnStreamEventKind::Error,
        channel: Some(TurnStreamChannel::Assistant),
        source: TurnStreamSource {
            app_turn_id: Some("app-turn".to_string()),
            item_id: Some("error-item".to_string()),
            ..TurnStreamSource::default()
        },
        content_delta: None,
        message: Some(message.to_string()),
        tool_call: None,
        request_user_input: None,
        token_usage: None,
        error: Some(message.to_string()),
        error_code: None,
        details: None,
        phase: Some("final_answer".to_string()),
        status: Some("failed".to_string()),
    }
}

fn source(app_turn_id: &str, item_id: &str) -> TurnStreamSource {
    TurnStreamSource {
        app_turn_id: Some(app_turn_id.to_string()),
        item_id: Some(item_id.to_string()),
        ..TurnStreamSource::default()
    }
}

pub(super) fn project_settings(root: &Path, path: &str) -> SparkSettings {
    let config = settings(root);
    crate::shared_store(&config.data_dir)
        .ensure_project_paths(path)
        .unwrap();
    config
}

pub(super) fn settings(root: &Path) -> SparkSettings {
    crate::isolate_home();
    let settings = SparkSettings {
        startup_sources: Default::default(),
        connections: Default::default(),
        agents: Default::default(),
        project_root: root.join("source"),
        data_dir: root.join("spark-home"),
        config_dir: root.join("spark-home/config"),
        runtime_dir: root.join("spark-home/runtime"),
        runs_dir: None,
        ui_dir: None,
        project_roots: Vec::<PathBuf>::new(),
    };
    std::fs::create_dir_all(&settings.config_dir).expect("config dir");
    std::fs::write(
        settings.config_dir.join("spark.toml"),
        "[models]\nprovider = \"codex\"\nmodel = \"test-model\"\n",
    )
    .expect("spark.toml");
    settings
}

#[tokio::test]
async fn conversation_stop_routes_to_backend_without_completing_or_failing_turn() {
    struct StopBackend(Arc<Mutex<Vec<(String, String)>>>);
    impl AgentTurnBackend for StopBackend {
        fn run_turn(&self, _: AgentTurnRequest) -> Result<AgentTurnOutput, AgentError> {
            unreachable!()
        }
        fn interrupt_turn(&self, project_path: &str, conversation_id: &str) -> bool {
            self.0
                .lock()
                .unwrap()
                .push((project_path.into(), conversation_id.into()));
            true
        }
    }
    let temp = tempfile::tempdir().unwrap();
    let settings = project_settings(temp.path(), "/projects/stop");
    let calls = Arc::new(Mutex::new(Vec::new()));
    let backend = Arc::new(StopBackend(calls.clone()));
    let service = crate::conversations_with_backend(settings.clone(), backend.clone());
    let app = crate::store_app(settings, backend);
    service
        .start_turn(
            "stop-me",
            ConversationTurnRequest {
                project_path: "/projects/stop".into(),
                message: "Work".into(),
                provider: Some("claude-code".into()),
                model: Some("claude-sonnet".into()),
                ..ConversationTurnRequest::default()
            },
        )
        .unwrap();
    let before = service
        .get_snapshot("stop-me", Some("/projects/stop"))
        .unwrap();
    let response = request_json(
        app,
        "POST",
        "/workspace/api/conversations/stop-me/interrupt",
        Some(json!({"project_path": "/projects/stop"})),
    )
    .await;
    assert_eq!(response.0, StatusCode::OK);
    assert_eq!(response.1, json!({"interrupted": true}));
    assert_eq!(
        *calls.lock().unwrap(),
        vec![("/projects/stop".into(), "stop-me".into())]
    );
    assert_eq!(
        service
            .get_snapshot("stop-me", Some("/projects/stop"))
            .unwrap(),
        before
    );
}

#[tokio::test]
async fn startup_settles_chat_turns_a_previous_process_left_in_flight() {
    let temp = tempfile::tempdir().unwrap();
    let settings = project_settings(temp.path(), "/projects/settle");
    let project = "/projects/settle";
    let service = crate::conversations(settings.clone());
    let repository =
        spark_storage::ConversationRepository::new(crate::shared_store(&settings.data_dir));
    let start = |conversation_id: &str| {
        service
            .start_turn(
                conversation_id,
                ConversationTurnRequest {
                    project_path: project.into(),
                    message: "Work".into(),
                    ..ConversationTurnRequest::default()
                },
            )
            .unwrap()
            .0
            .assistant_turn_id
    };
    let log = |conversation_id: &str, turn_id: &str, event: TurnStreamEvent| {
        repository
            .record_provider_event(
                conversation_id,
                project,
                turn_id,
                &event,
                &Default::default(),
            )
            .unwrap();
    };

    // Left streaming: one completed unit committed, one tool still running.
    let interrupted = start("left-streaming");
    let mut commentary =
        content_completed(TurnStreamChannel::Assistant, "Halfway.", "app-1", "note");
    commentary.phase = Some("commentary".into());
    log("left-streaming", &interrupted, commentary);
    log(
        "left-streaming",
        &interrupted,
        tool_event(TurnStreamEventKind::ToolCallStarted, "exec", "running", ""),
    );

    // Left with its TurnCompleted already committed.
    let completed = start("left-completed");
    log(
        "left-completed",
        &completed,
        content_completed(TurnStreamChannel::Assistant, "Done.", "app-2", "answer"),
    );
    log(
        "left-completed",
        &completed,
        serde_json::from_value(json!({"kind": "turn_completed", "status": "completed"})).unwrap(),
    );

    // Left streaming on a question: its provider request died with the process.
    let asking = start("left-asking");
    let mut asked = content_completed(TurnStreamChannel::Assistant, "Asking.", "app-3", "note");
    asked.phase = Some("commentary".into());
    log("left-asking", &asking, asked);
    log("left-asking", &asking, request_user_input_event());

    // Left with only commentary before its committed TurnCompleted.
    let commentary_only = start("left-commentary-only");
    let mut note = content_completed(TurnStreamChannel::Assistant, "Noted.", "app-4", "note");
    note.phase = Some("commentary".into());
    log("left-commentary-only", &commentary_only, note);
    log(
        "left-commentary-only",
        &commentary_only,
        serde_json::from_value(json!({"kind": "turn_completed", "status": "completed"})).unwrap(),
    );

    let _app = crate::store_app(
        settings.clone(),
        Arc::new(ScriptedAgentTurnBackend::new(Vec::new())),
    );

    let find = |snapshot: &Value, key: &str, id: &str| {
        snapshot[key]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == id)
            .cloned()
            .unwrap_or_else(|| panic!("{id} in {snapshot:#}"))
    };
    let settled = service
        .get_snapshot("left-streaming", Some(project))
        .unwrap();
    let turn = find(&settled, "turns", &interrupted);
    assert_eq!(turn["status"], "failed");
    assert_eq!(turn["error"], "Spark restarted before this turn finished.");
    assert!(settled["segments"]
        .as_array()
        .unwrap()
        .iter()
        .any(|segment| {
            segment["turn_id"] == interrupted.as_str() && segment["content"] == "Halfway."
        }));
    let of_kind = |snapshot: &Value, turn_id: &str, kind: &str| {
        snapshot["segments"]
            .as_array()
            .unwrap()
            .iter()
            .find(|segment| segment["turn_id"] == turn_id && segment["kind"] == kind)
            .cloned()
            .unwrap_or_else(|| panic!("{kind} segment in {snapshot:#}"))
    };
    assert_eq!(
        of_kind(&settled, &interrupted, "tool_call")["status"],
        "failed"
    );

    let settled = service
        .get_snapshot("left-completed", Some(project))
        .unwrap();
    let turn = find(&settled, "turns", &completed);
    assert_eq!(turn["status"], "complete");
    assert_eq!(turn["content"], "Done.");

    let asked = service.get_snapshot("left-asking", Some(project)).unwrap();
    assert_eq!(find(&asked, "turns", &asking)["status"], "failed");
    let question = of_kind(&asked, &asking, "request_user_input");
    assert_eq!(question["status"], "failed");
    assert_eq!(question["request_user_input"]["status"], "expired");
    assert!(asked["segments"]
        .as_array()
        .unwrap()
        .iter()
        .any(|segment| segment["turn_id"] == asking.as_str() && segment["content"] == "Asking."));

    let noted = service
        .get_snapshot("left-commentary-only", Some(project))
        .unwrap();
    assert_eq!(
        find(&noted, "turns", &commentary_only)["status"],
        "complete"
    );
    assert!(noted["segments"].as_array().unwrap().iter().any(|segment| {
        segment["turn_id"] == commentary_only.as_str() && segment["content"] == "Noted."
    }));

    // Settled once: a later startup changes nothing.
    let revision = settled["revision"].clone();
    let asked_revision = asked["revision"].clone();
    let noted_revision = noted["revision"].clone();
    let _app = crate::store_app(
        settings.clone(),
        Arc::new(ScriptedAgentTurnBackend::new(Vec::new())),
    );
    assert_eq!(
        service
            .get_snapshot("left-completed", Some(project))
            .unwrap()["revision"],
        revision
    );
    assert_eq!(
        service.get_snapshot("left-asking", Some(project)).unwrap()["revision"],
        asked_revision
    );
    assert_eq!(
        service
            .get_snapshot("left-commentary-only", Some(project))
            .unwrap()["revision"],
        noted_revision
    );
}

#[tokio::test]
async fn retry_route_resends_only_a_failed_turn() {
    use super::workspace_conversation_attachment_route_contracts::{upload, PROJECT};
    use spark_agent_adapter::AGENT_ATTACHMENTS_METADATA_KEY;

    let temp = tempfile::tempdir().expect("tempdir");
    let settings = project_settings(temp.path(), PROJECT);
    let backend = ScriptedAgentTurnBackend::new(vec![
        AgentTurnOutput {
            events: vec![stream_error_event("sign in first")],
            ..AgentTurnOutput::default()
        },
        AgentTurnOutput {
            final_assistant_text: Some("Done.".to_string()),
            ..AgentTurnOutput::default()
        },
    ]);
    let requests = backend.requests();
    let app = crate::store_app(settings.clone(), Arc::new(backend));
    let (id, project) = ("conversation-http-retry", PROJECT);
    let base = format!("/workspace/api/conversations/{id}");
    let body = json!({"project_path": project});
    let assistant_turn = |snapshot: &Value, status: &str| {
        snapshot["turns"]
            .as_array()
            .expect("turns")
            .iter()
            .find(|turn| turn["role"] == "assistant" && turn["status"] == status)
            .map(|turn| turn["id"].as_str().expect("id").to_string())
    };

    let (status, file) = upload(&app, id, "sizes.txt", b"12 x 16".to_vec()).await;
    assert_eq!(status, StatusCode::OK, "{file}");
    let sent = request_json(
        app.clone(),
        "POST",
        &format!("{base}/turns"),
        Some(json!({"project_path": project, "message": "Try again later", "attachment_ids": [file["id"]]})),
    )
    .await;
    assert_eq!(sent.0, StatusCode::OK);
    let failed = wait_for_conversation_snapshot(&settings, id, project, |snapshot| {
        assistant_turn(snapshot, "failed").is_some()
    })
    .await;
    let failed_id = assistant_turn(&failed, "failed").expect("failed turn");

    for turn in ["turn-unknown", failed["turns"][0]["id"].as_str().unwrap()] {
        let rejected = request_json(
            app.clone(),
            "POST",
            &format!("{base}/turns/{turn}/retry"),
            Some(body.clone()),
        )
        .await;
        assert_eq!(rejected.0, StatusCode::NOT_FOUND, "{}", rejected.1);
    }

    let retried = request_json(
        app.clone(),
        "POST",
        &format!("{base}/turns/{failed_id}/retry"),
        Some(body.clone()),
    )
    .await;
    assert_eq!(retried.0, StatusCode::OK, "{}", retried.1);
    let accepted = retried.1["changes"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["kind"] == "conversation" && row["id"] == id)
        .expect("retry returns the updated chat");
    assert_eq!(accepted["revision"], retried.1["revision"]);
    assert_eq!(accepted["payload"]["running"], true);
    let completed = wait_for_conversation_snapshot(&settings, id, project, |snapshot| {
        assistant_turn(snapshot, "complete").is_some()
    })
    .await;
    {
        let requests = requests.lock().expect("requests");
        assert_eq!(requests.len(), 2);
        for request in requests.iter() {
            assert_eq!(request.prompt, "Try again later");
            let sent = &request.metadata[AGENT_ATTACHMENTS_METADATA_KEY];
            assert_eq!(sent[0]["filename"], "sizes.txt");
            assert_eq!(sent[0]["id"], file["id"]);
        }
    }

    let complete_id = assistant_turn(&completed, "complete").expect("complete turn");
    let rejected = request_json(
        app,
        "POST",
        &format!("{base}/turns/{complete_id}/retry"),
        Some(body),
    )
    .await;
    assert_eq!(rejected.0, StatusCode::CONFLICT, "{}", rejected.1);
}

const MEASURE_PHASE_ENV: &str = "SPARK_HTTP_MEASURE_PHASE";
const MEASURE_ID: &str = "conversation-http-measure";
const MEASURE_PROJECT: &str = "/projects/http-measure";
const MEASURE_TEXT: &str = "lorem ipsum dolor sit amet lorem ipsum dolor sit amet lorem ipsum \
    dolor sit amet lorem ipsum dolor sit amet lorem ipsum dolor sit amet lorem ipsum dolor sit \
    amet lorem ipsum dolor sit amet lorem ipsum dolor sit amet lorem ipsum dolor sit amet";

/// Manual end-to-end acceptance measurement through the HTTP turn route;
/// no thresholds. Run with
/// `cargo test --release --all-features -p spark-http --test contracts -- --ignored --exact
/// workspace_conversation_turn_route_contracts::measure_http_acceptance --nocapture`.
/// `SPARK_MEASURE_TURNS` (default `100,10000,100000`), `SPARK_MEASURE_SYNC`
/// (default `NORMAL,FULL`) and `SPARK_MEASURE_REPS` (default 50) select the
/// workload; each configuration seeds and measures in separate processes.
#[test]
#[ignore = "manual measurement"]
fn measure_http_acceptance() {
    let env = |name: &str| std::env::var(name).ok();
    if let Some(phase) = env(MEASURE_PHASE_ENV) {
        let root = PathBuf::from(env("SPARK_MEASURE_ROOT").expect("root"));
        let turns: usize = env("SPARK_MEASURE_TURNS").expect("turns").parse().unwrap();
        if phase == "seed" {
            seed_http_measurement(&settings(&root), turns);
        } else {
            let reps = env("SPARK_MEASURE_REPS").map_or(50, |reps| reps.parse().unwrap());
            let sync = env("SPARK_MEASURE_SYNC").expect("sync");
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .unwrap();
            let result = runtime.block_on(measure_http(&root, turns, &sync, reps));
            println!("MEASURE {result}");
        }
        return;
    }
    let list = |name: &str, default: &str| -> Vec<String> {
        env(name)
            .unwrap_or_else(|| default.to_string())
            .split(',')
            .map(str::to_string)
            .collect()
    };
    for turns in list("SPARK_MEASURE_TURNS", "100,10000,100000") {
        for sync in list("SPARK_MEASURE_SYNC", "NORMAL,FULL") {
            let temp = tempfile::tempdir().expect("tempdir");
            for phase in ["seed", "measure"] {
                let output = std::process::Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--ignored",
                        "--exact",
                        "workspace_conversation_turn_route_contracts::measure_http_acceptance",
                        "--nocapture",
                    ])
                    .env(MEASURE_PHASE_ENV, phase)
                    .env("SPARK_MEASURE_ROOT", temp.path())
                    .env("SPARK_MEASURE_TURNS", &turns)
                    .env("SPARK_MEASURE_SYNC", &sync)
                    .output()
                    .expect("measurement child");
                let stdout = String::from_utf8_lossy(&output.stdout);
                assert!(output.status.success(), "{stdout}\n{output:?}");
                for line in stdout.lines().filter(|line| line.starts_with("MEASURE ")) {
                    println!("{line}");
                }
            }
        }
    }
}

fn measure_message(id: String, role: &str) -> spark_storage::conversation::TranscriptTurn {
    spark_storage::conversation::TranscriptTurn {
        id,
        role: role.to_string(),
        kind: Some("message".to_string()),
        content: MEASURE_TEXT.to_string(),
        status: "complete".to_string(),
        timestamp: "2026-01-01T00:00:00Z".to_string(),
        ..Default::default()
    }
}

/// The history is SQL rows written in a single transaction: alternating
/// user and assistant turns, each answer with one segment.
fn seed_http_measurement(settings: &SparkSettings, turns: usize) {
    let mut turn_values = Vec::with_capacity(turns);
    let mut segments = Vec::new();
    for index in 0..turns {
        let turn_id = format!("turn-h{index}");
        let role = if index % 2 == 1 { "assistant" } else { "user" };
        turn_values.push(serde_json::to_value(measure_message(turn_id.clone(), role)).unwrap());
        if role == "assistant" {
            segments.push(json!({
                "id": format!("segment-{turn_id}"), "turn_id": turn_id, "order": 1,
                "kind": "assistant_message", "role": "assistant",
                "status": "complete", "timestamp": "2026-01-01T00:00:00Z",
                "updated_at": "2026-01-01T00:00:00Z", "content": MEASURE_TEXT,
            }));
        }
    }
    crate::seed_conversation(
        &settings.data_dir,
        &json!({
            "schema_version": 5, "revision": 1, "conversation_id": MEASURE_ID,
            "project_path": MEASURE_PROJECT, "title": "Measured",
            "created_at": "2026-01-01T00:00:00Z", "updated_at": "2026-01-01T00:00:00Z",
            "turns": turn_values, "segments": segments,
        }),
    );
}

/// Answers every turn at once and keeps no requests, so memory readings
/// are the app's own.
struct InstantAnswerBackend;

impl AgentTurnBackend for InstantAnswerBackend {
    fn run_turn(&self, _request: AgentTurnRequest) -> Result<AgentTurnOutput, AgentError> {
        let mut output = AgentTurnOutput {
            final_assistant_text: Some("Answer.".to_string()),
            ..AgentTurnOutput::default()
        };
        add_final_answer_event(&mut output, "measure-turn");
        Ok(output)
    }
}

fn measure_rss_kib() -> u64 {
    let output = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .expect("ps");
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse()
        .unwrap_or(0)
}

/// Cold app build and newest page, cold first acceptance (which loads the
/// conversation), then warm acceptance latency through the route. Each
/// answer finishes before the next send; the time from acceptance to the
/// stored assistant turn's completion (the background history build and
/// answer) is reported separately, at 1 ms polling resolution.
async fn measure_http(root: &Path, turns: usize, sync: &str, reps: usize) -> Value {
    use std::time::Instant;
    let settings = settings(root);
    let rss_before_open = measure_rss_kib();
    let started = Instant::now();
    let app = crate::store_app(settings.clone(), Arc::new(InstantAnswerBackend));
    let app_build_us = started.elapsed().as_micros() as u64;
    let store = crate::shared_store(&settings.data_dir);
    store.database().set_synchronous(sync).unwrap();
    let page_uri = format!(
        "/workspace/api/conversations/{MEASURE_ID}?project_path={}&limit=50",
        crate::encode_query(MEASURE_PROJECT)
    );
    let get_page = || async {
        let started = Instant::now();
        let (status, body, _) = request_text(app.clone(), "GET", &page_uri, "", None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        (started.elapsed(), body.len())
    };
    let (cold_page, page_bytes) = get_page().await;
    let rss_after_open = measure_rss_kib();

    let uri = format!("/workspace/api/conversations/{MEASURE_ID}/turns");
    let mut sent = 0;
    let mut send = || {
        sent += 1;
        let (app, uri, store) = (app.clone(), uri.clone(), store.clone());
        async move {
            let body = json!({
                "project_path": MEASURE_PROJECT,
                "message": format!("Question {sent}"),
                "provider": "codex",
                "chat_mode": "chat",
            });
            let started = Instant::now();
            let (status, body, _) = request_text(
                app,
                "POST",
                &uri,
                &body.to_string(),
                Some("application/json"),
            )
            .await;
            let elapsed = started.elapsed();
            assert_eq!(status, StatusCode::OK, "{body}");
            let acceptance: Value = serde_json::from_str(&body).unwrap();
            let assistant = acceptance["assistant_turn_id"]
                .as_str()
                .unwrap()
                .to_string();
            loop {
                let row = store
                    .database()
                    .read(|read| read.turn_row(MEASURE_ID, &assistant))
                    .unwrap()
                    .unwrap();
                if row.payload.unwrap()["status"] == "complete" {
                    break;
                }
                sleep(Duration::from_millis(1)).await;
            }
            let completion = started.elapsed() - elapsed;
            let rows = acceptance["changes"]["rows"].as_array().unwrap().len();
            (elapsed, completion, body.len(), rows)
        }
    };
    let (cold_accept, cold_completion, _, _) = send().await;
    let rss_after_cold_load = measure_rss_kib();
    let mut warm = Vec::with_capacity(reps);
    let mut completions = Vec::with_capacity(reps);
    let (mut response_bytes, mut response_rows) = (0, 0);
    for _ in 0..reps {
        let (elapsed, completion, bytes, rows) = send().await;
        warm.push(elapsed);
        completions.push(completion);
        response_bytes = response_bytes.max(bytes);
        response_rows = response_rows.max(rows);
    }
    let (warm_page, _) = get_page().await;
    warm.sort();
    completions.sort();
    let at = |samples: &[Duration], q: f64| {
        let index = ((q * samples.len() as f64).ceil() as usize).clamp(1, samples.len()) - 1;
        samples[index].as_micros() as u64
    };
    let percentiles = |samples: &[Duration]| json!({"p50_us": at(samples, 0.50), "p95_us": at(samples, 0.95), "p99_us": at(samples, 0.99)});
    json!({
        "turns": turns,
        "synchronous": sync,
        "repetitions": reps,
        "cold_app_build_us": app_build_us,
        "cold_page_us": cold_page.as_micros() as u64,
        "warm_page_us": warm_page.as_micros() as u64,
        "page_response_bytes": page_bytes,
        "cold_first_acceptance_us": cold_accept.as_micros() as u64,
        "warm_acceptance": percentiles(&warm),
        "cold_completion_after_acceptance_us": cold_completion.as_micros() as u64,
        "warm_completion_after_acceptance": percentiles(&completions),
        "acceptance_response_bytes": response_bytes,
        "acceptance_response_rows": response_rows,
        "rss_kib": {"before_open": rss_before_open, "after_open_and_page": rss_after_open,
            "after_cold_load": rss_after_cold_load, "end": measure_rss_kib()},
    })
}
