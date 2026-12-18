use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use attractor_api::{AttractorApiService, PipelineStartRequest};
use attractor_core::{RawRuntimeEvent, RunRecord};
use attractor_runtime::{CreateRunRequest, RunStore};
use axum::body::{to_bytes, Body};
use axum::http::{Request, Response, StatusCode};
use futures_util::StreamExt;
use serde_json::{json, Value};
use spark_agent_adapter::{
    AgentError, AgentRawLogLine, AgentRequestUserInputAnswerRequest, AgentThreadResumeFailure,
    AgentTurnBackend, AgentTurnOutput, AgentTurnRequest,
};
use spark_common::events::{
    TurnStreamChannel, TurnStreamEvent, TurnStreamEventKind, TurnStreamSource,
};
use spark_common::settings::SparkSettings;
use spark_storage::conversation::{Accepted, Admission, MessageInput};
use spark_storage::ConversationRepository;
use spark_workspace::{ConversationTurnRequest, TriggerCreateRequest, WorkspaceTriggerService};
use tower::ServiceExt;

#[tokio::test]
async fn live_route_returns_sse_keepalive_and_json_cursor_errors() {
    let temp = tempfile::tempdir().expect("tempdir");
    let app = crate::store_app_default(settings(temp.path()));

    let response = request(app.clone(), "GET", "/workspace/api/live/events", None).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()["content-type"],
        "text/event-stream; charset=utf-8"
    );
    assert_eq!(response.headers()["cache-control"], "no-cache");
    assert_eq!(response.headers()["connection"], "keep-alive");
    let mut stream = response.into_body().into_data_stream();
    assert_eq!(next_sse_chunk(&mut stream).await, ": keepalive\n\n");

    let invalid = request(
        app.clone(),
        "GET",
        "/workspace/api/live/events?conversation_revision=-1",
        None,
    )
    .await;
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        json_body(invalid).await,
        json!({"detail": "conversation_revision must be a non-negative integer."})
    );

    let missing_scope = request(
        app.clone(),
        "GET",
        "/workspace/api/live/events?conversation_id=conversation-live",
        None,
    )
    .await;
    assert_eq!(missing_scope.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        json_body(missing_scope).await,
        json!({"detail": "conversation_project_path is required when conversation_id is provided."})
    );
}

#[tokio::test]
async fn live_route_replays_conversation_snapshots_and_events_from_storage() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project");
    seed_conversation(&settings, &project_path, "conversation-live");
    let app = crate::store_app_default(settings.clone());

    // Without a cursor: the newest window and its watermark.
    let open = request(
        app.clone(),
        "GET",
        &conversation_live_uri("conversation-live", &project_path, None),
        None,
    )
    .await;
    assert_eq!(open.status(), StatusCode::OK);
    let mut open_stream = open.into_body().into_data_stream();
    let window = next_envelope(&mut open_stream).await;
    assert_eq!(window["type"], "conversation.window");
    assert_eq!(window["cursor"], Value::Null);
    assert_eq!(
        window["resource"],
        json!({"kind": "conversation", "id": "conversation-live"})
    );
    let page = &window["payload"];
    assert_eq!(page["conversation_id"], "conversation-live");
    assert_eq!(page["turn_ids"], json!(["turn-live"]));
    assert_eq!(page["older_cursor"], Value::Null);
    let (generation, high) = store_cursor(&settings);
    assert_eq!(page["generation"], generation.as_str());
    assert_eq!(watermark(&window), high);
    assert_eq!(
        carried(std::slice::from_ref(&window), "segment")[0]["id"],
        "segment-live"
    );

    // An older cursor gets the rows changed after it, never a snapshot.
    let replay = request(
        app.clone(),
        "GET",
        &conversation_live_uri("conversation-live", &project_path, Some((&generation, 0))),
        None,
    )
    .await;
    let mut replay_stream = replay.into_body().into_data_stream();
    let replayed = next_envelope(&mut replay_stream).await;
    assert_eq!(replayed["type"], "conversation.changes");
    assert_eq!(replayed["payload"]["from_revision"], "0");
    assert_eq!(watermark(&replayed), high);
    assert_eq!(
        carried(std::slice::from_ref(&replayed), "turn"),
        carried(std::slice::from_ref(&window), "turn")
    );

    // A cursor from another generation, or ahead of the store, resets.
    for (cursor_generation, revision, reason) in [
        ("another-generation", 0, "generation_changed"),
        (generation.as_str(), high + 5, "cursor_ahead"),
    ] {
        let reset = request(
            app.clone(),
            "GET",
            &conversation_live_uri(
                "conversation-live",
                &project_path,
                Some((cursor_generation, revision)),
            ),
            None,
        )
        .await;
        let mut reset_stream = reset.into_body().into_data_stream();
        let envelope = next_envelope(&mut reset_stream).await;
        assert_eq!(envelope["type"], "conversation.reset");
        assert_eq!(envelope["payload"]["code"], "resync_required");
        assert_eq!(envelope["payload"]["reason"], reason);
        assert_eq!(envelope["payload"]["generation"], generation.as_str());
    }
}

#[tokio::test]
async fn live_route_streams_conversation_mutations_on_open_connection() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project");
    seed_conversation(&settings, &project_path, "conversation-live");
    let app = crate::store_app(
        settings.clone(),
        Arc::new(StaticAgentTurnBackend::new("Live route answer.")),
    );

    let (generation, high) = store_cursor(&settings);
    let live = request(
        app.clone(),
        "GET",
        &conversation_live_uri(
            "conversation-live",
            &project_path,
            Some((&generation, high)),
        ),
        None,
    )
    .await;
    assert_eq!(live.status(), StatusCode::OK);
    let mut live_stream = live.into_body().into_data_stream();
    // Caught up already: an empty batch at the same watermark.
    let caught_up = next_envelope(&mut live_stream).await;
    assert_eq!(caught_up["type"], "conversation.changes");
    assert_eq!(caught_up["payload"]["rows"], json!([]));
    assert_eq!(watermark(&caught_up), high);

    let posted = request(
        app,
        "POST",
        "/workspace/api/conversations/conversation-live/turns",
        Some(json!({
            "project_path": project_path,
            "message": "Please run this live."
        })),
    )
    .await;
    assert_eq!(posted.status(), StatusCode::OK);
    let acceptance = json_body(posted).await;

    // The accepted turn arrives as the rows its commit changed.
    let accepted = next_of_type(&mut live_stream, "conversation.changes").await;
    assert_eq!(accepted["cursor"], Value::Null);
    assert!(watermark(&accepted) > high);
    assert_eq!(accepted["payload"]["from_revision"], high.to_string());
    let turns = carried(std::slice::from_ref(&accepted), "turn");
    assert!(turns
        .iter()
        .any(|turn| turn["role"] == "user" && turn["content"] == "Please run this live."));
    assert!(turns
        .iter()
        .any(|turn| turn["id"] == acceptance["assistant_turn_id"]));
    // History stays out of the batch: the seeded turn did not change.
    assert!(turns.iter().all(|turn| turn["id"] != "turn-live"));
}

#[tokio::test]
async fn live_route_streams_full_backend_ingested_revision_range_for_turn_route() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project");
    seed_conversation(&settings, &project_path, "conversation-live-ingested");
    let backend_output = AgentTurnOutput {
        raw_log_lines: vec![AgentRawLogLine {
            direction: "incoming".to_string(),
            line: "{\"event\":\"http-live-ingested\"}".to_string(),
        }],
        events: vec![
            agent_event(
                "session_start",
                "processing",
                json!({"state": "processing"}),
            ),
            content_delta("Live ", "app-turn-live", "final-answer"),
            content_delta("streamed answer.", "app-turn-live", "final-answer"),
            content_completed(
                TurnStreamChannel::Reasoning,
                "Live route reasoning.",
                "app-turn-live",
                "reasoning",
            ),
            model_tool_event("model_tool_call_start", "live-tool-1", "proposed", None),
            model_tool_event(
                "model_tool_call_delta",
                "live-tool-1",
                "streaming",
                Some("{\"query\":\"live route\"}"),
            ),
            model_tool_event("model_tool_call_end", "live-tool-1", "completed", None),
            tool_event(
                TurnStreamEventKind::ToolCallStarted,
                "live-tool-1",
                "running",
                "partial live output",
            ),
            tool_event(
                TurnStreamEventKind::ToolCallCompleted,
                "live-tool-1",
                "completed",
                "full live output",
            ),
            token_usage(json!({"total": {"inputTokens": 11, "outputTokens": 4}})),
            agent_warning_event("Live route compatibility warning."),
            request_user_input_event(),
            processing_completed_event(),
            agent_event("session_end", "closed", json!({"state": "closed"})),
        ],
        final_assistant_text: Some("Live streamed answer.".to_string()),
        token_usage: Some(json!({"total": {"inputTokens": 11, "outputTokens": 4}})),
        token_usage_breakdown: Some(json!({
            "total": {"inputTokens": 11, "outputTokens": 4},
            "last": {"inputTokens": 3, "outputTokens": 1}
        })),
        ..AgentTurnOutput::default()
    };
    let app = crate::store_app(
        settings.clone(),
        Arc::new(StaticAgentTurnBackend::from_output(backend_output)),
    );

    let (generation, high) = store_cursor(&settings);
    let live = request(
        app.clone(),
        "GET",
        &conversation_live_uri(
            "conversation-live-ingested",
            &project_path,
            Some((&generation, high)),
        ),
        None,
    )
    .await;
    assert_eq!(live.status(), StatusCode::OK);
    let mut live_stream = live.into_body().into_data_stream();
    assert_eq!(
        next_envelope(&mut live_stream).await["payload"]["rows"],
        json!([])
    );

    let posted = request(
        app.clone(),
        "POST",
        "/workspace/api/conversations/conversation-live-ingested/turns",
        Some(json!({
            "project_path": project_path,
            "message": "Please stream the ingested backend output."
        })),
    )
    .await;
    assert_eq!(posted.status(), StatusCode::OK);
    let acceptance = json_body(posted).await;
    assert!(acceptance["changes"]["rows"]
        .as_array()
        .expect("rows")
        .iter()
        .any(|row| row["kind"] == "turn"
            && row["payload"]["role"] == "assistant"
            && row["payload"]["status"] == "pending"
            && row["payload"]["content"] == ""));

    // Committed progress arrives as changed rows after each commit; the
    // completed assistant turn signals the turn finished durably.
    let mut envelopes = Vec::new();
    let mut turn_completed = false;
    for _ in 0..40 {
        let envelope = next_envelope(&mut live_stream).await;
        if carried(std::slice::from_ref(&envelope), "turn")
            .iter()
            .any(|turn| {
                turn["role"] == "assistant"
                    && turn["status"] == "complete"
                    && turn["content"] == "Live streamed answer."
            })
        {
            turn_completed = true;
        }
        envelopes.push(envelope);
        if turn_completed {
            break;
        }
    }
    assert!(turn_completed, "completed assistant turn row");
    let final_snapshot = &stored_snapshot(&settings, "conversation-live-ingested");
    let final_revision = final_snapshot["revision"].as_u64().expect("final revision");
    assert!(final_revision > high + 1);
    for _ in 0..40 {
        let last = envelopes
            .iter()
            .rev()
            .find(|envelope| envelope["type"] == "conversation.changes")
            .map(watermark)
            .unwrap_or(0);
        if last >= final_revision {
            break;
        }
        envelopes.push(next_envelope(&mut live_stream).await);
    }
    // Each batch starts where the previous one ended.
    let batches: Vec<&Value> = envelopes
        .iter()
        .filter(|envelope| envelope["type"] == "conversation.changes")
        .collect();
    let watermarks: Vec<u64> = batches.iter().map(|envelope| watermark(envelope)).collect();
    assert!(
        watermarks.windows(2).all(|pair| pair[0] < pair[1]),
        "{watermarks:?}"
    );
    for pair in batches.windows(2) {
        assert_eq!(
            pair[1]["payload"]["from_revision"],
            pair[0]["payload"]["watermark"]
        );
    }
    assert!(final_snapshot["turns"]
        .as_array()
        .expect("turns")
        .iter()
        .any(|turn| turn["role"] == "assistant"
            && turn["status"] == "complete"
            && turn["content"] == "Live streamed answer."
            && turn["token_usage"]["total"]["inputTokens"] == json!(11)
            && turn["token_usage_breakdown"]["last"]["outputTokens"] == json!(1)));
    assert!(final_snapshot["segments"]
        .as_array()
        .expect("segments")
        .iter()
        .any(|segment| segment["kind"] == "reasoning"
            && segment["content"] == "Live route reasoning."));
    assert!(final_snapshot["segments"]
        .as_array()
        .expect("segments")
        .iter()
        .any(|segment| segment["kind"] == "model_tool_call"
            && segment["status"] == "complete"
            && segment["tool_call"]["id"] == "live-tool-1"
            && segment["tool_call"]["arguments"] == json!({"query": "live route"})));
    assert!(final_snapshot["segments"]
        .as_array()
        .expect("segments")
        .iter()
        .any(|segment| segment["kind"] == "tool_call"
            && segment["status"] == "complete"
            && segment["tool_call"]["id"] == "live-tool-1"
            && segment["tool_call"]["output"] == "full live output"));
    assert!(final_snapshot["segments"]
        .as_array()
        .expect("segments")
        .iter()
        .any(|segment| segment["kind"] == "agent_event"
            && segment["event_kind"] == "warning"
            && segment["message"] == "Live route compatibility warning."
            && segment["details"]["message"] == "Live route compatibility warning."));
    assert!(final_snapshot["segments"]
        .as_array()
        .expect("segments")
        .iter()
        .any(|segment| segment["kind"] == "agent_event"
            && segment["event_kind"] == "processing_end"
            && segment["event_status"] == "idle"
            && segment["details"]["state"] == "idle"));
    assert!(final_snapshot["segments"]
        .as_array()
        .expect("segments")
        .iter()
        .any(|segment| segment["kind"] == "agent_event"
            && segment["event_kind"] == "session_end"
            && segment["event_status"] == "closed"
            && segment["details"]["state"] == "closed"));

    assert!(carried(&envelopes, "turn").iter().any(|turn| {
        turn["role"] == "user" && turn["content"] == "Please stream the ingested backend output."
    }));
    assert!(carried(&envelopes, "segment").iter().any(|segment| {
        segment["kind"] == "assistant_message" && segment["content"] == "Live streamed answer."
    }));
    assert!(carried(&envelopes, "segment").iter().any(|segment| {
        segment["kind"] == "reasoning" && segment["content"] == "Live route reasoning."
    }));
    assert!(carried(&envelopes, "segment").iter().any(|segment| {
        segment["kind"] == "model_tool_call"
            && segment["status"] == "complete"
            && segment["tool_call"]["id"] == "live-tool-1"
            && segment["source"]["raw_kind"] == "model_tool_call_end"
    }));
    assert!(carried(&envelopes, "segment").iter().any(|segment| {
        segment["kind"] == "tool_call"
            && segment["status"] == "complete"
            && segment["tool_call"]["output"] == "full live output"
    }));
    assert!(carried(&envelopes, "turn").iter().any(|turn| {
        turn["role"] == "assistant"
            && turn["token_usage"]["total"]["outputTokens"] == json!(4)
            && turn["token_usage_breakdown"]["last"]["inputTokens"] == json!(3)
    }));
    assert!(carried(&envelopes, "segment").iter().any(|segment| {
        segment["kind"] == "request_user_input"
            && segment["request_user_input"]["status"] == "pending"
    }));
    assert!(carried(&envelopes, "segment").iter().any(|segment| {
        segment["kind"] == "agent_event"
            && segment["event_kind"] == "session_start"
            && segment["event_status"] == "processing"
    }));
    assert!(carried(&envelopes, "segment").iter().any(|segment| {
        segment["kind"] == "agent_event"
            && segment["event_kind"] == "warning"
            && segment["message"] == "Live route compatibility warning."
    }));
    assert!(carried(&envelopes, "segment").iter().any(|segment| {
        segment["kind"] == "agent_event"
            && segment["event_kind"] == "processing_end"
            && segment["event_status"] == "idle"
    }));
    assert!(watermarks.last().copied().unwrap_or(0) >= final_revision);

    let raw_log = ConversationRepository::new(crate::shared_store(&settings.data_dir))
        .read_codex_jsonrpc_trace(
            "conversation-live-ingested",
            &project_path.to_string_lossy(),
        )
        .expect("raw log");
    assert!(
        raw_log.is_empty(),
        "Codex JSON-RPC traces are disabled unless SPARK_DEBUG_CODEX_JSONRPC=1"
    );
}

#[tokio::test]
async fn live_route_streams_structured_backend_failure_from_persisted_state() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project");
    seed_conversation(&settings, &project_path, "conversation-live-failure");
    let backend_output = AgentTurnOutput {
        raw_log_lines: vec![AgentRawLogLine {
            direction: "incoming".to_string(),
            line: "{\"event\":\"http-live-thread-resume-failed\"}".to_string(),
        }],
        token_usage: Some(json!({"total": {"inputTokens": 6, "outputTokens": 0}})),
        token_usage_breakdown: Some(json!({
            "total": {"inputTokens": 6, "outputTokens": 0},
            "last": {"inputTokens": 6, "outputTokens": 0}
        })),
        thread_resume_failure: Some(AgentThreadResumeFailure {
            message: "live thread resume failed".to_string(),
            error_code: Some("thread_resume_failed".to_string()),
            details: Some(json!({
                "thread_id": "thread-live-resume",
                "retryable": false
            })),
        }),
        ..AgentTurnOutput::default()
    };
    let app = crate::store_app(
        settings.clone(),
        Arc::new(StaticAgentTurnBackend::from_output(backend_output)),
    );

    let (generation, high) = store_cursor(&settings);
    let live = request(
        app.clone(),
        "GET",
        &conversation_live_uri(
            "conversation-live-failure",
            &project_path,
            Some((&generation, high)),
        ),
        None,
    )
    .await;
    assert_eq!(live.status(), StatusCode::OK);
    let mut live_stream = live.into_body().into_data_stream();
    assert_eq!(
        next_envelope(&mut live_stream).await["payload"]["rows"],
        json!([])
    );

    let posted = request(
        app,
        "POST",
        "/workspace/api/conversations/conversation-live-failure/turns",
        Some(json!({
            "project_path": project_path,
            "message": "Resume and fail with structured details."
        })),
    )
    .await;
    assert_eq!(posted.status(), StatusCode::OK);
    let posted_snapshot = json_body(posted).await;
    assert!(rows_of(&posted_snapshot["changes"], "turn")
        .iter()
        .any(|turn| turn["role"] == "assistant" && turn["status"] == "pending"));

    let mut envelopes = Vec::new();
    let mut failed_envelope = None;
    for _ in 0..20 {
        let envelope = next_envelope(&mut live_stream).await;
        if carried(std::slice::from_ref(&envelope), "turn")
            .iter()
            .any(|turn| {
                turn["role"] == "assistant"
                    && turn["status"] == "failed"
                    && turn["error"] == "live thread resume failed"
            })
        {
            failed_envelope = Some(envelope.clone());
        }
        envelopes.push(envelope);
        if failed_envelope.is_some() {
            break;
        }
    }

    assert!(carried(&envelopes, "turn").iter().any(|turn| {
        turn["role"] == "assistant"
            && turn["status"] == "failed"
            && turn["error"] == "live thread resume failed"
            && turn["error_code"] == "thread_resume_failed"
            && turn["details"]["thread_id"] == "thread-live-resume"
            && turn["token_usage"]["total"]["inputTokens"] == json!(6)
            && turn["token_usage_breakdown"]["last"]["outputTokens"] == json!(0)
    }));
    // The failure's workflow event is a row of the same batch.
    let failed_envelope = failed_envelope.expect("failed turn batch");
    assert_eq!(failed_envelope["type"], "conversation.changes");
    assert_eq!(
        carried_artifacts(std::slice::from_ref(&failed_envelope), "event_log")[0]["details"]
            ["thread_id"],
        "thread-live-resume"
    );
    let raw_log = ConversationRepository::new(crate::shared_store(&settings.data_dir))
        .read_codex_jsonrpc_trace("conversation-live-failure", &project_path.to_string_lossy())
        .expect("raw log");
    assert!(
        raw_log.is_empty(),
        "Codex JSON-RPC traces are disabled unless SPARK_DEBUG_CODEX_JSONRPC=1"
    );
}

#[tokio::test]
async fn live_route_streams_backend_ingested_revision_range_for_request_user_input_answer_route() {
    let temp = tempfile::tempdir().expect("tempdir");
    // Canonicalize: the SSE subscription and route publishes must agree on the
    // canonical project path (macOS /var -> /private/var).
    let root = temp.path().canonicalize().expect("canonical tempdir");
    let settings = settings(&root);
    let project_path = root.join("project");
    fs::create_dir_all(&project_path).expect("project");
    let project_path_text = project_path.to_string_lossy().to_string();
    let answer_output = AgentTurnOutput {
        raw_log_lines: vec![AgentRawLogLine {
            direction: "incoming".to_string(),
            line: "{\"event\":\"http-live-answer\"}".to_string(),
        }],
        events: vec![
            content_delta("Answered ", "app-turn-live-answer", "final-answer"),
            content_delta("over live SSE.", "app-turn-live-answer", "final-answer"),
            token_usage(json!({"total": {"inputTokens": 5, "outputTokens": 3}})),
        ],
        final_assistant_text: Some("Answered over live SSE.".to_string()),
        token_usage: Some(json!({"total": {"inputTokens": 5, "outputTokens": 3}})),
        ..AgentTurnOutput::default()
    };
    // Built first: startup settles turns left in flight, pending questions included.
    let app = crate::store_app(
        settings.clone(),
        Arc::new(StaticAgentTurnBackend::from_output(answer_output)),
    );
    let service = crate::conversations(settings.clone());
    let (prepared, _) = service
        .start_turn(
            "conversation-live-answer",
            ConversationTurnRequest {
                project_path: project_path_text.clone(),
                message: "Need a live answer.".to_string(),
                ..ConversationTurnRequest::default()
            },
        )
        .expect("start turn");
    let pending_snapshot = service
        .ingest_agent_turn_output(
            "conversation-live-answer",
            &project_path_text,
            &prepared.assistant_turn_id,
            "chat",
            AgentTurnOutput {
                events: vec![request_user_input_event()],
                ..AgentTurnOutput::default()
            },
        )
        .expect("pending input");
    let before_revision = pending_snapshot["revision"]
        .as_u64()
        .expect("pending revision");
    let (generation, _) = store_cursor(&settings);

    let live = request(
        app.clone(),
        "GET",
        &conversation_live_uri(
            "conversation-live-answer",
            &project_path,
            Some((&generation, before_revision)),
        ),
        None,
    )
    .await;
    assert_eq!(live.status(), StatusCode::OK);
    let mut live_stream = live.into_body().into_data_stream();

    let posted = request(
        app.clone(),
        "POST",
        "/workspace/api/conversations/conversation-live-answer/request-user-input/decision/answer",
        Some(json!({
            "project_path": project_path_text,
            "answers": {"decision": "Approve"}
        })),
    )
    .await;
    assert_eq!(posted.status(), StatusCode::OK);
    // A MutationAck whose rows cover every commit the answer made.
    let ack = json_body(posted).await;
    let final_revision: u64 = ack["changes"]["watermark"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!(final_revision > before_revision);
    assert!(rows_of(&ack["changes"], "turn")
        .iter()
        .any(|turn| { turn["id"] == prepared.assistant_turn_id && turn["status"] == "complete" }));

    let mut envelopes = Vec::new();
    for _ in 0..20 {
        let envelope = next_of_type(&mut live_stream, "conversation.changes").await;
        let reached = watermark(&envelope);
        envelopes.push(envelope);
        if reached >= final_revision {
            break;
        }
    }
    // Committed state arrives in increasing watermarks up to the final one.
    let watermarks = envelopes.iter().map(watermark).collect::<Vec<_>>();
    assert!(
        watermarks.windows(2).all(|pair| pair[0] < pair[1]),
        "{watermarks:?}"
    );
    assert!(watermarks.last().copied().unwrap() >= final_revision);

    assert!(carried(&envelopes, "segment").iter().any(|segment| {
        segment["kind"] == "request_user_input"
            && segment["request_user_input"]["status"] == "answered"
            && segment["request_user_input"]["answers"]["decision"] == "Approve"
    }));
    assert!(carried(&envelopes, "segment").iter().any(|segment| {
        segment["kind"] == "assistant_message" && segment["content"] == "Answered over live SSE."
    }));
    assert!(carried(&envelopes, "turn").iter().any(|turn| {
        turn["id"] == prepared.assistant_turn_id
            && turn["status"] == "complete"
            && turn["content"] == "Answered over live SSE."
    }));
    assert!(carried(&envelopes, "turn").iter().any(|turn| {
        turn["id"] == prepared.assistant_turn_id
            && turn["token_usage"]["total"]["outputTokens"] == json!(3)
    }));
    // A fresh window after the replay holds the same durable rows the answer
    // route reported.
    let hydrated = request(
        app,
        "GET",
        &format!(
            "/workspace/api/conversations/conversation-live-answer?project_path={}",
            url_encode(&project_path_text)
        ),
        None,
    )
    .await;
    assert_eq!(hydrated.status(), StatusCode::OK);
    let window = json_body(hydrated).await;
    for turn in rows_of(&ack["changes"], "turn") {
        assert!(rows_of(&window, "turn").contains(&turn), "{turn}");
    }

    let raw_log = ConversationRepository::new(crate::shared_store(&settings.data_dir))
        .read_codex_jsonrpc_trace("conversation-live-answer", &project_path.to_string_lossy())
        .expect("raw log");
    assert!(
        raw_log.is_empty(),
        "Codex JSON-RPC traces are disabled unless SPARK_DEBUG_CODEX_JSONRPC=1"
    );
}

struct StaticAgentTurnBackend {
    output: AgentTurnOutput,
}

impl StaticAgentTurnBackend {
    fn new(final_assistant_text: &str) -> Self {
        Self::from_output(AgentTurnOutput {
            final_assistant_text: Some(final_assistant_text.to_string()),
            ..AgentTurnOutput::default()
        })
    }

    fn from_output(mut output: AgentTurnOutput) -> Self {
        add_final_answer_event(&mut output);
        Self { output }
    }
}

fn add_final_answer_event(output: &mut AgentTurnOutput) {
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
        "app-turn-static",
        "final-answer",
    ));
}

impl AgentTurnBackend for StaticAgentTurnBackend {
    fn run_turn(&self, _request: AgentTurnRequest) -> Result<AgentTurnOutput, AgentError> {
        Ok(self.output.clone())
    }

    fn answer_request_user_input(
        &self,
        _request: AgentRequestUserInputAnswerRequest,
    ) -> Result<AgentTurnOutput, AgentError> {
        Ok(self.output.clone())
    }
}

struct StreamingAgentTurnBackend {
    stream_events: Vec<TurnStreamEvent>,
    output: AgentTurnOutput,
}

impl AgentTurnBackend for StreamingAgentTurnBackend {
    fn run_turn(&self, _request: AgentTurnRequest) -> Result<AgentTurnOutput, AgentError> {
        Ok(self.output.clone())
    }

    fn run_turn_with_event_sink(
        &self,
        request: AgentTurnRequest,
        event_sink: Option<spark_agent_adapter::AgentTurnEventSink>,
    ) -> Result<AgentTurnOutput, AgentError> {
        let output = self.run_turn(request)?;
        if let Some(sink) = event_sink {
            // Every event a backend returns has gone through its sink.
            for event in self.stream_events.iter().chain(&output.events) {
                sink(event.clone());
            }
        }
        Ok(output)
    }
}

#[tokio::test]
async fn live_plan_route_promotes_authoritative_claude_result_in_place() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project");
    seed_conversation(&settings, &project_path, "conversation-live-plan-claude");

    let mut narration = content_completed(
        TurnStreamChannel::Assistant,
        "Inspecting.",
        "app-turn-claude",
        "block-1",
    );
    narration.phase = Some("commentary".to_string());
    let mut text_completion = content_completed(
        TurnStreamChannel::Assistant,
        "Draft answer.",
        "app-turn-claude",
        "block-2",
    );
    text_completion.phase = Some("commentary".to_string());
    let final_answer = content_completed(
        TurnStreamChannel::Assistant,
        "Final answer.",
        "app-turn-claude",
        "block-2",
    );
    let events = vec![narration, text_completion, final_answer];
    let app = crate::store_app(
        settings.clone(),
        Arc::new(StreamingAgentTurnBackend {
            stream_events: events.clone(),
            output: AgentTurnOutput {
                events,
                final_assistant_text: Some("Final answer.".to_string()),
                ..AgentTurnOutput::default()
            },
        }),
    );

    let (generation, high) = store_cursor(&settings);
    let live = request(
        app.clone(),
        "GET",
        &conversation_live_uri(
            "conversation-live-plan-claude",
            &project_path,
            Some((&generation, high)),
        ),
        None,
    )
    .await;
    assert_eq!(live.status(), StatusCode::OK);
    let mut live_stream = live.into_body().into_data_stream();
    assert_eq!(
        next_envelope(&mut live_stream).await["payload"]["rows"],
        json!([])
    );

    let posted = request(
        app,
        "POST",
        "/workspace/api/conversations/conversation-live-plan-claude/turns",
        Some(json!({
            "project_path": project_path,
            "message": "Make a plan.",
            "chat_mode": "plan"
        })),
    )
    .await;
    assert_eq!(posted.status(), StatusCode::OK);

    let mut promoted = None;
    for _ in 0..20 {
        let envelope = next_envelope(&mut live_stream).await;
        // A finished segment arrives as a committed row.
        promoted = carried(std::slice::from_ref(&envelope), "segment")
            .into_iter()
            .find(|segment| {
                segment["source"]["item_id"] == "block-2" && segment["phase"] == "final_answer"
            });
        if promoted.is_some() {
            break;
        }
    }
    let segment = &promoted.expect("live final-answer promotion");
    assert_eq!(segment["content"], "Final answer.");
    assert_eq!(segment["status"], "complete");
    assert_eq!(segment["phase"], "final_answer");
}

#[tokio::test]
async fn live_route_streams_transient_deltas_with_stream_sequence_cursors() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project");
    seed_conversation(&settings, &project_path, "conversation-transient");
    let app = crate::store_app(
        settings.clone(),
        Arc::new(StreamingAgentTurnBackend {
            stream_events: vec![
                content_delta("Str", "app-turn-transient", "final-answer"),
                content_delta("eaming.", "app-turn-transient", "final-answer"),
                request_user_input_event(),
            ],
            output: AgentTurnOutput {
                events: vec![content_completed(
                    TurnStreamChannel::Assistant,
                    "Streaming.",
                    "app-turn-transient",
                    "final-answer",
                )],
                final_assistant_text: Some("Streaming.".to_string()),
                ..AgentTurnOutput::default()
            },
        }),
    );

    let (generation, high) = store_cursor(&settings);
    let live = request(
        app.clone(),
        "GET",
        &conversation_live_uri(
            "conversation-transient",
            &project_path,
            Some((&generation, high)),
        ),
        None,
    )
    .await;
    assert_eq!(live.status(), StatusCode::OK);
    let mut live_stream = live.into_body().into_data_stream();
    assert_eq!(
        next_envelope(&mut live_stream).await["payload"]["rows"],
        json!([])
    );

    let posted = request(
        app.clone(),
        "POST",
        "/workspace/api/conversations/conversation-transient/turns",
        Some(json!({
            "project_path": project_path,
            "message": "Stream transient deltas."
        })),
    )
    .await;
    assert_eq!(posted.status(), StatusCode::OK);

    // A catch-up that reads the finished turn may be sent before the
    // deltas queued meanwhile, so read until both have arrived.
    let mut envelopes = Vec::new();
    let mut turn_completed = false;
    let mut streamed = false;
    for _ in 0..60 {
        let envelope = next_envelope(&mut live_stream).await;
        if carried(std::slice::from_ref(&envelope), "turn")
            .iter()
            .any(|turn| turn["status"] == "complete" && turn["content"] == "Streaming.")
        {
            turn_completed = true;
        }
        streamed |= envelope["type"] == "conversation.stream_delta"
            && envelope["payload"]["delta_kind"] == "segment_delta"
            && envelope["payload"]["delta"] == "eaming.";
        envelopes.push(envelope);
        if turn_completed && streamed {
            break;
        }
    }
    assert!(turn_completed, "committed completion turn upsert arrives");

    // Transient deltas ride conversation.stream_delta envelopes with a
    // stream-sequence cursor, no revision, and coalesced render bodies.
    let deltas = envelopes
        .iter()
        .filter(|envelope| envelope["type"] == "conversation.stream_delta")
        .collect::<Vec<_>>();
    assert!(!deltas.is_empty(), "stream deltas were published live");
    for delta in &deltas {
        assert_eq!(delta["cursor"]["kind"], "conversation_stream_sequence");
        assert_eq!(delta["payload"]["type"], "stream_delta");
        assert!(delta["payload"].get("revision").is_none());
        assert_eq!(
            delta["payload"]["conversation_id"],
            "conversation-transient"
        );
    }
    let sequences = deltas
        .iter()
        .map(|delta| delta["cursor"]["value"].as_i64().expect("sequence"))
        .collect::<Vec<_>>();
    let mut sorted = sequences.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sequences, sorted, "stream sequences strictly increase");
    // Each frame carries an incremental delta chained by prev_stream_sequence.
    let segment_deltas: Vec<&Value> = deltas
        .iter()
        .copied()
        .filter(|delta| delta["payload"]["delta_kind"] == "segment_delta")
        .collect();
    let delta_texts = segment_deltas
        .iter()
        .map(|delta| delta["payload"]["delta"].as_str().unwrap_or_default())
        .collect::<Vec<_>>();
    assert_eq!(delta_texts, ["Str", "eaming."]);
    assert!(segment_deltas[0]["payload"]
        .get("prev_stream_sequence")
        .is_none());
    assert_eq!(
        segment_deltas[1]["payload"]["prev_stream_sequence"],
        segment_deltas[0]["payload"]["stream_sequence"]
    );

    // The pending request-user-input mid-turn commit publishes durable
    // segment upserts with real revision cursors.
    assert!(carried(&envelopes, "segment").iter().any(|segment| {
        segment["kind"] == "request_user_input"
            && segment["request_user_input"]["status"] == "pending"
    }));

    // Reconnect hydration restores committed state without any stream deltas.
    let hydrated_snapshot = stored_snapshot(&settings, "conversation-transient");
    let final_revision = hydrated_snapshot["revision"]
        .as_u64()
        .expect("final revision");

    // A reconnect catches up on committed rows only, up to the final
    // revision, never stream deltas.
    let replay = request(
        app,
        "GET",
        &conversation_live_uri(
            "conversation-transient",
            &project_path,
            Some((&generation, high)),
        ),
        None,
    )
    .await;
    assert_eq!(replay.status(), StatusCode::OK);
    let mut replay_stream = replay.into_body().into_data_stream();
    let replayed = vec![next_envelope(&mut replay_stream).await];
    assert_eq!(replayed[0]["type"], "conversation.changes");
    assert!(watermark(&replayed[0]) >= final_revision);
    assert!(carried(&replayed, "turn")
        .iter()
        .any(|turn| { turn["content"] == "Streaming." && turn["status"] == "complete" }));
    assert!(hydrated_snapshot["turns"]
        .as_array()
        .expect("turns")
        .iter()
        .any(|turn| turn["role"] == "assistant"
            && turn["status"] == "complete"
            && turn["content"] == "Streaming."));
    assert!(hydrated_snapshot["segments"]
        .as_array()
        .expect("segments")
        .iter()
        .any(|segment| segment["kind"] == "request_user_input"
            && segment["request_user_input"]["status"] == "pending"));
}

/// Streams `before`, waits for the test to open the gate, then streams `after`.
struct GatedStreamingBackend {
    before: Vec<TurnStreamEvent>,
    after: Vec<TurnStreamEvent>,
    output: AgentTurnOutput,
    gate: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
}

impl AgentTurnBackend for GatedStreamingBackend {
    fn run_turn(&self, _request: AgentTurnRequest) -> Result<AgentTurnOutput, AgentError> {
        Ok(self.output.clone())
    }

    fn run_turn_with_event_sink(
        &self,
        request: AgentTurnRequest,
        event_sink: Option<spark_agent_adapter::AgentTurnEventSink>,
    ) -> Result<AgentTurnOutput, AgentError> {
        let sink = event_sink.expect("event sink");
        for event in &self.before {
            sink(event.clone());
        }
        self.gate
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(60))
            .expect("gate opened");
        for event in &self.after {
            sink(event.clone());
        }
        self.run_turn(request)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_turn_updates_survive_mid_turn_reads_flow_launches_and_title_commits() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project");
    let project = project_path.to_string_lossy().to_string();
    let conversation_id = "conversation-mid-turn";
    seed_conversation(&settings, &project_path, conversation_id);
    write_flow(&settings, "ops/live");

    let mut commentary = content_completed(
        TurnStreamChannel::Assistant,
        "Looking around.",
        "app-turn-mid",
        "commentary-1",
    );
    commentary.phase = Some("commentary".to_string());
    let final_answer = content_completed(
        TurnStreamChannel::Assistant,
        "Half done. All done.",
        "app-turn-mid",
        "final-answer",
    );
    let (open_gate, gate) = std::sync::mpsc::channel();
    let app = crate::store_app(
        settings.clone(),
        Arc::new(GatedStreamingBackend {
            before: vec![
                commentary.clone(),
                content_delta("Half done.", "app-turn-mid", "final-answer"),
            ],
            after: vec![
                content_delta(" All done.", "app-turn-mid", "final-answer"),
                final_answer.clone(),
            ],
            output: AgentTurnOutput {
                events: vec![commentary, final_answer],
                final_assistant_text: Some("Half done. All done.".to_string()),
                ..AgentTurnOutput::default()
            },
            gate: std::sync::Mutex::new(gate),
        }),
    );

    let (generation, high) = store_cursor(&settings);
    let live = request(
        app.clone(),
        "GET",
        &conversation_live_uri(conversation_id, &project_path, Some((&generation, high))),
        None,
    )
    .await;
    let mut live_stream = live.into_body().into_data_stream();
    assert_eq!(
        next_envelope(&mut live_stream).await["payload"]["rows"],
        json!([])
    );

    let posted = request(
        app.clone(),
        "POST",
        &format!("/workspace/api/conversations/{conversation_id}/turns"),
        Some(json!({"project_path": project, "message": "Take your time."})),
    )
    .await;
    assert_eq!(posted.status(), StatusCode::OK);
    let started = json_body(posted).await;
    let turn_id = started["assistant_turn_id"]
        .as_str()
        .expect("assistant turn")
        .to_string();
    let started_revision: i64 = started["revision"].as_str().unwrap().parse().unwrap();

    // Wait until the gated backend has streamed its first half.
    let mut last_sequence;
    loop {
        let envelope = next_envelope(&mut live_stream).await;
        if envelope["type"] != "conversation.stream_delta" {
            continue;
        }
        // The turn's own commits of finished segments move its base forward.
        assert!(envelope["payload"]["base_revision"].as_i64().expect("base") >= started_revision);
        last_sequence = envelope["payload"]["stream_sequence"]
            .as_i64()
            .expect("sequence");
        if envelope["payload"]["delta"] == "Half done." {
            break;
        }
    }

    // Mid-turn reads of the snapshot and the thread list never commit.
    let stored = || {
        crate::shared_store(&settings.data_dir)
            .database()
            .read(|read| read.conversation(conversation_id))
            .expect("rows")
    };
    let stored_before = stored();
    let snapshot_uri = format!(
        "/workspace/api/conversations/{conversation_id}?project_path={}",
        url_encode(&project)
    );
    let mut read_revision = None;
    for _ in 0..2 {
        let snapshot = json_body(request(app.clone(), "GET", &snapshot_uri, None).await).await;
        // Reads leave the revision where the turn's own commits put it...
        let revision = page_revision(&snapshot);
        assert_eq!(*read_revision.get_or_insert(revision), revision);
        // ...and show what the turn has finished so far: a running turn is
        // in the window even before its page would reach it.
        assert!(rows_of(&snapshot, "segment")
            .iter()
            .any(|segment| segment["turn_id"] == turn_id.as_str()
                && segment["content"] == "Looking around."
                && segment["status"] == "complete"));
        let threads = request(
            app.clone(),
            "GET",
            &format!(
                "/workspace/api/projects/conversations?project_path={}",
                url_encode(&project)
            ),
            None,
        )
        .await;
        assert_eq!(threads.status(), StatusCode::OK);
    }
    assert_eq!(stored(), stored_before);

    // The agent launches a flow and the thread title is stored mid-turn.
    let handle = rows_of(
        &json_body(request(app.clone(), "GET", &snapshot_uri, None).await).await,
        "conversation",
    )[0]["handle"]
        .as_str()
        .expect("handle")
        .to_string();
    let launched = request(
        app.clone(),
        "POST",
        &format!("/workspace/api/conversations/by-handle/{handle}/flow-run-requests"),
        Some(json!({"flow_name": "ops/live", "summary": "Run it."})),
    )
    .await;
    assert_eq!(launched.status(), StatusCode::OK);
    // The seeded reply is the only completed one, so a title still fits.
    assert!(
        ConversationRepository::new(crate::shared_store(&settings.data_dir))
            .set_generated_title(conversation_id, &project, "Stored title")
            .expect("store title")
    );
    let mid_turn = json_body(request(app.clone(), "GET", &snapshot_uri, None).await).await;
    let mid_turn_revision = page_revision(&mid_turn);
    assert!(mid_turn_revision > started_revision);
    let mid_turn_status = rows_of(&mid_turn, "turn")
        .iter()
        .find(|turn| turn["id"] == turn_id.as_str())
        .expect("assistant turn")["status"]
        .clone();
    assert!(mid_turn_status == "pending" || mid_turn_status == "streaming");

    // Live updates keep flowing after those commits, each newer for its turn,
    // and the turn's final state is committed. A catch-up reading the
    // finished turn may be sent before deltas queued meanwhile.
    open_gate.send(()).expect("open gate");
    let mut late_deltas = Vec::new();
    let (mut completed, mut streamed) = (false, false);
    while !(completed && streamed) {
        let envelope = next_envelope(&mut live_stream).await;
        if envelope["type"] == "conversation.stream_delta"
            && envelope["payload"]["turn_id"] == turn_id.as_str()
        {
            streamed |= envelope["payload"]["delta_kind"] == "segment_delta"
                && envelope["payload"]["delta"] == " All done."
                && envelope["payload"]["prev_stream_sequence"] == json!(last_sequence);
            late_deltas.push(envelope["payload"].clone());
        }
        completed |= carried(std::slice::from_ref(&envelope), "turn")
            .iter()
            .any(|turn| turn["id"] == turn_id.as_str() && turn["status"] == "complete");
    }
    for delta in &late_deltas {
        let sequence = delta["stream_sequence"].as_i64().expect("sequence");
        assert!(
            sequence > last_sequence,
            "stream sequence advances per turn"
        );
        last_sequence = sequence;
        // Stamped with the turn's base, now behind the conversation revision.
        assert!(delta["base_revision"].as_i64().expect("base") < mid_turn_revision);
    }
}

#[tokio::test]
async fn thread_list_feed_receives_a_background_chats_launch() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project");
    let project = project_path.to_string_lossy().to_string();
    let conversation_id = "conversation-background";
    seed_conversation(&settings, &project_path, conversation_id);
    write_flow(&settings, "ops/live");
    let app = crate::store_app_default(settings.clone());
    let handle = rows_of(
        &json_body(
            request(
                app.clone(),
                "GET",
                &format!(
                    "/workspace/api/conversations/{conversation_id}?project_path={}",
                    url_encode(&project)
                ),
                None,
            )
            .await,
        )
        .await,
        "conversation",
    )[0]["handle"]
        .as_str()
        .expect("handle")
        .to_string();

    // A client following thread lists, not this conversation: it starts
    // from a summary snapshot of every project's threads.
    let live = request(
        app.clone(),
        "GET",
        "/workspace/api/live/events?include_conversations=true",
        None,
    )
    .await;
    let mut live_stream = live.into_body().into_data_stream();
    let snapshot = next_envelope(&mut live_stream).await;
    assert_eq!(snapshot["type"], "conversations.snapshot");
    assert_eq!(
        snapshot["resource"],
        json!({"kind": "conversations", "id": null})
    );
    assert_eq!(snapshot["payload"]["project_path"], Value::Null);
    assert!(carried(std::slice::from_ref(&snapshot), "conversation")
        .iter()
        .any(|row| row["handle"] == handle.as_str()));

    let launched = request(
        app.clone(),
        "POST",
        "/workspace/api/runs/launch",
        Some(json!({
            "flow_name": "ops/live",
            "summary": "Launch from a background chat",
            "conversation_handle": handle,
        })),
    )
    .await;
    assert_eq!(launched.status(), StatusCode::OK);
    let run_id = json_body(launched).await["run_id"]
        .as_str()
        .expect("run id")
        .to_string();

    // The launch's commit arrives as the conversation's summary row.
    loop {
        let changes = next_of_type(&mut live_stream, "conversations.changes").await;
        assert_eq!(
            changes["payload"]["from_revision"],
            snapshot["payload"]["watermark"]
        );
        let rows = changes["payload"]["rows"].as_array().expect("rows");
        assert!(rows.iter().all(|row| row["kind"] == "conversation"));
        if let Some(row) = rows.iter().find(|row| row["id"] == conversation_id) {
            assert_eq!(row["payload"]["launched_run_ids"], json!([run_id]));
            break;
        }
    }
}

#[tokio::test]
async fn thread_list_feed_flips_running_across_an_http_turn() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project");
    let conversation_id = "conversation-running";
    seed_conversation(&settings, &project_path, conversation_id);
    // Held open until the feed shows it running: a turn that finishes first
    // reaches the feed as one row with `running` already cleared.
    let (open_gate, gate) = std::sync::mpsc::channel();
    let app = crate::store_app(
        settings,
        Arc::new(GatedStreamingBackend {
            before: Vec::new(),
            after: Vec::new(),
            output: AgentTurnOutput {
                final_assistant_text: Some("Finished.".to_string()),
                ..AgentTurnOutput::default()
            },
            gate: std::sync::Mutex::new(gate),
        }),
    );
    let live = request(
        app.clone(),
        "GET",
        &format!(
            "/workspace/api/live/events?include_conversations=true&conversations_project_path={}",
            url_encode(&project_path.to_string_lossy())
        ),
        None,
    )
    .await;
    let mut live_stream = live.into_body().into_data_stream();
    assert_eq!(
        next_envelope(&mut live_stream).await["type"],
        "conversations.snapshot"
    );

    let posted = request(
        app,
        "POST",
        &format!("/workspace/api/conversations/{conversation_id}/turns"),
        Some(json!({"project_path": project_path, "message": "Work on this."})),
    )
    .await;
    assert_eq!(posted.status(), StatusCode::OK);

    // The summary reports running when the turn starts and clears when it ends.
    let mut started = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(180);
    loop {
        assert!(tokio::time::Instant::now() < deadline, "started: {started}");
        let envelope = next_envelope(&mut live_stream).await;
        if envelope["type"] != "conversations.changes" {
            continue;
        }
        let Some(row) = envelope["payload"]["rows"]
            .as_array()
            .expect("rows")
            .iter()
            .find(|row| row["id"] == conversation_id)
            .cloned()
        else {
            continue;
        };
        match row["payload"]["running"].as_bool().expect("running") {
            true => {
                started = true;
                let _ = open_gate.send(());
            }
            false if started => break,
            false => {}
        }
    }
}

#[tokio::test]
async fn live_route_replays_run_journals_and_runs_overview() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    let service = AttractorApiService::new(settings.clone());
    let started = service.start_pipeline(PipelineStartRequest {
        run_id: Some("run-live-http".to_string()),
        flow_name: Some(crate::install_flow(&settings, simple_flow())),
        working_directory: project_path.to_string_lossy().to_string(),
        model: Some("compat-model".to_string()),
        launch_context: Some(
            [(
                "context.request.path".to_string(),
                json!("changes/CR-1/request.md\nsecond line"),
            )]
            .into(),
        ),
        ..PipelineStartRequest::default()
    });
    assert_eq!(started.status_code, 200);
    let app = crate::store_app_default(settings);

    let replay = request(
        app.clone(),
        "GET",
        "/workspace/api/live/events?run_id=run-live-http&run_sequence=0",
        None,
    )
    .await;
    assert_eq!(replay.status(), StatusCode::OK);
    let mut replay_stream = replay.into_body().into_data_stream();
    let first = sse_data_json(&next_sse_chunk(&mut replay_stream).await);
    assert_eq!(first["type"], "run.journal_entry");
    assert_eq!(
        first["resource"],
        json!({"kind": "run", "id": "run-live-http"})
    );
    assert_eq!(first["cursor"], json!({"kind": "run_sequence", "value": 1}));

    let overview = request(
        app,
        "GET",
        &format!(
            "/workspace/api/live/events?include_runs_overview=true&runs_project_path={}",
            url_encode(&project_path.to_string_lossy())
        ),
        None,
    )
    .await;
    let mut overview_stream = overview.into_body().into_data_stream();
    let upsert = sse_data_json(&next_sse_chunk(&mut overview_stream).await);
    assert_eq!(upsert["type"], "run.upsert");
    assert_eq!(upsert["payload"]["run"]["run_id"], "run-live-http");
    assert_eq!(upsert["payload"]["run"]["model"], "compat-model");
    assert_eq!(
        upsert["payload"]["run"]["first_launch_input"],
        "changes/CR-1/request.md"
    );
    assert!(upsert["payload"]["run"].get("launch_context").is_none());
}

#[tokio::test]
async fn live_route_replays_manager_loop_child_journals_with_source_local_cursors() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project");
    seed_parent_child_run_journals(&settings, &project_path);
    let app = crate::store_app_default(settings);

    let replay = request(
        app.clone(),
        "GET",
        "/workspace/api/live/events?run_id=run-live-parent&run_sequence=0",
        None,
    )
    .await;
    assert_eq!(replay.status(), StatusCode::OK);
    let mut replay_stream = replay.into_body().into_data_stream();
    let mut parent_envelopes = Vec::new();
    for _ in 0..4 {
        parent_envelopes.push(sse_data_json(&next_sse_chunk(&mut replay_stream).await));
    }
    assert_eq!(
        parent_envelopes
            .iter()
            .map(|envelope| envelope["cursor"]["value"].as_i64().expect("parent cursor"))
            .collect::<Vec<_>>(),
        vec![1, 2, 3, 4]
    );
    assert!(parent_envelopes
        .iter()
        .all(|envelope| envelope["resource"] == json!({"kind": "run", "id": "run-live-parent"})));

    let child_replay = request(
        app.clone(),
        "GET",
        "/workspace/api/live/events?run_id=run-live-child&run_sequence=0",
        None,
    )
    .await;
    let mut child_stream = child_replay.into_body().into_data_stream();
    let mut envelopes = Vec::new();
    for _ in 0..3 {
        envelopes.push(sse_data_json(&next_sse_chunk(&mut child_stream).await));
    }
    let cursor_values = envelopes
        .iter()
        .map(|envelope| envelope["cursor"]["value"].as_i64().expect("run cursor"))
        .collect::<Vec<_>>();
    assert_eq!(cursor_values, vec![1, 2, 3]);

    let child = &envelopes[0];
    assert_eq!(child["type"], "run.journal_entry");
    assert_eq!(
        child["resource"],
        json!({"kind": "run", "id": "run-live-child"})
    );
    assert!(envelopes
        .iter()
        .all(|envelope| envelope["payload"]["source_scope"] == "root"));

    let child_cursor = 2;
    let reconnect = request(
        app,
        "GET",
        &format!("/workspace/api/live/events?run_id=run-live-child&run_sequence={child_cursor}"),
        None,
    )
    .await;
    assert_eq!(reconnect.status(), StatusCode::OK);
    let mut reconnect_stream = reconnect.into_body().into_data_stream();
    let next = sse_data_json(&next_sse_chunk(&mut reconnect_stream).await);
    assert_eq!(next["cursor"]["value"].as_i64().expect("next cursor"), 3);
}

#[tokio::test]
async fn live_route_streams_workspace_run_launches_and_selected_run_updates() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    write_flow(&settings, "ops/live");
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project");
    let app = crate::store_app_default(settings.clone());

    let overview = request(
        app.clone(),
        "GET",
        &format!(
            "/workspace/api/live/events?include_runs_overview=true&runs_project_path={}",
            url_encode(&project_path.to_string_lossy())
        ),
        None,
    )
    .await;
    assert_eq!(overview.status(), StatusCode::OK);
    let mut overview_stream = overview.into_body().into_data_stream();
    assert_eq!(
        next_sse_chunk(&mut overview_stream).await,
        ": keepalive\n\n"
    );

    let launched = request(
        app.clone(),
        "POST",
        "/workspace/api/runs/launch",
        Some(json!({
            "flow_name": "ops/live",
            "summary": "Launch from open SSE overview",
            "project_path": project_path,
            "model": "compat-model",
            "launch_context": {"context.request.objective": "fix the deploy pipeline"}
        })),
    )
    .await;
    assert_eq!(launched.status(), StatusCode::OK);
    let launch_body = json_body(launched).await;
    let launched_run_id = launch_body["run_id"].as_str().expect("run id");

    let upsert = sse_data_json(&next_sse_chunk(&mut overview_stream).await);
    assert_eq!(upsert["type"], "run.upsert");
    assert_eq!(upsert["payload"]["run"]["run_id"], launched_run_id);
    assert_eq!(upsert["payload"]["run"]["model"], "compat-model");
    assert_eq!(
        upsert["payload"]["run"]["first_launch_input"],
        "fix the deploy pipeline"
    );

    let service = AttractorApiService::new(settings.clone());
    // Wait for terminal state: this section exercises steer-event streaming
    // from a settled journal cursor, not detached-launch behavior.
    let started = service.start_pipeline(PipelineStartRequest {
        wait: Some(true),
        run_id: Some("run-live-selected".to_string()),
        flow_name: Some(crate::install_flow(&settings, simple_flow())),
        working_directory: project_path.to_string_lossy().to_string(),
        ..PipelineStartRequest::default()
    });
    assert_eq!(started.status_code, 200);
    let before_sequence = latest_journal_sequence(&settings, "run-live-selected");

    let selected = request(
        app.clone(),
        "GET",
        &format!(
            "/workspace/api/live/events?run_id=run-live-selected&run_sequence={before_sequence}"
        ),
        None,
    )
    .await;
    assert_eq!(selected.status(), StatusCode::OK);
    let mut selected_stream = selected.into_body().into_data_stream();
    assert_eq!(
        next_sse_chunk(&mut selected_stream).await,
        ": keepalive\n\n"
    );

    let steered = request(
        app,
        "POST",
        "/attractor/pipelines/run-live-selected/steer",
        Some(json!({"message": "inspect live stream", "target_run_id": "missing-child"})),
    )
    .await;
    assert_eq!(steered.status(), StatusCode::OK);

    let journal = sse_data_json(&next_sse_chunk(&mut selected_stream).await);
    assert_eq!(journal["type"], "run.question_pending");
    assert_eq!(
        journal["resource"],
        json!({"kind": "run", "id": "run-live-selected"})
    );
    assert!(journal["cursor"]["value"].as_u64().unwrap_or(0) > before_sequence);
}

#[tokio::test]
async fn live_route_fans_out_route_owned_trigger_upsert_and_delete() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    write_flow(&settings, "ops/run");
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project");
    // Triggers record canonical project paths; a temp dir may sit behind a
    // symlink (macOS /var -> /private/var).
    let project_path = project_path.canonicalize().expect("canonical project");
    trigger_project(&settings, &project_path);
    let app = crate::store_app_default(settings);

    let live = request(
        app.clone(),
        "GET",
        &format!(
            "/workspace/api/live/events?include_triggers=true&triggers_project_path={}",
            url_encode(&project_path.to_string_lossy())
        ),
        None,
    )
    .await;
    let mut live_stream = live.into_body().into_data_stream();
    let snapshot = next_envelope(&mut live_stream).await;
    assert_eq!(snapshot["type"], "trigger.snapshot");
    assert_eq!(snapshot["payload"], json!({"triggers": []}));

    let settings_live = request(
        app.clone(),
        "GET",
        "/workspace/api/live/events?include_settings=true",
        None,
    )
    .await;
    let mut settings_stream = settings_live.into_body().into_data_stream();
    assert_eq!(
        next_sse_chunk(&mut settings_stream).await,
        ": keepalive\n\n"
    );

    let created = request(
        app.clone(),
        "POST",
        "/workspace/api/triggers",
        Some(json!({
            "project_path": project_path,
            "name": "Compat webhook",
            "source_type": "webhook",
            "action": {
                "flow_name": "ops/run",
                "static_context": {"origin": "compat"}
            },
            "source": {}
        })),
    )
    .await;
    assert_eq!(created.status(), StatusCode::OK);
    let created_body = json_body(created).await;
    let trigger_id = created_body["id"].as_str().expect("trigger id").to_string();

    let settings_event = sse_data_json(&next_sse_chunk(&mut settings_stream).await);
    assert_eq!(settings_event["type"], "settings.changed");
    assert_eq!(settings_event["payload"]["section"], "triggers");
    let upsert = next_envelope(&mut live_stream).await;
    assert_eq!(upsert["type"], "trigger.upsert");
    assert_eq!(
        upsert["resource"],
        json!({"kind": "trigger", "id": trigger_id})
    );
    assert_eq!(upsert["payload"]["type"], "trigger_upsert");

    let deleted = request(
        app,
        "DELETE",
        &format!(
            "/workspace/api/triggers/{trigger_id}?project_path={}&expected_revision={}",
            url_encode(&project_path.to_string_lossy()),
            created_body["revision"].as_str().unwrap()
        ),
        None,
    )
    .await;
    assert_eq!(deleted.status(), StatusCode::OK);

    let settings_event = sse_data_json(&next_sse_chunk(&mut settings_stream).await);
    assert_eq!(settings_event["type"], "settings.changed");
    assert_eq!(settings_event["payload"]["section"], "triggers");
    let delete = next_envelope(&mut live_stream).await;
    assert_eq!(delete["type"], "trigger.delete");
    assert_eq!(
        delete["resource"],
        json!({"kind": "trigger", "id": trigger_id})
    );
    assert_eq!(
        delete["payload"]["trigger"],
        json!({"status": "deleted", "id": trigger_id, "project_path": project_path})
    );
}

/// The handler subscribes before it reads initial state, so a change made
/// while that read runs still reaches the stream. The conversation database
/// is held, keeping the read open, while a trigger is created.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_route_delivers_a_change_made_while_it_reads_initial_state() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    write_flow(&settings, "ops/run");
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project");
    let project_path = project_path.canonicalize().expect("canonical project");
    trigger_project(&settings, &project_path);
    // Seeded through a store that closes again, so the app loads the
    // conversation from the database when the live route first reads it.
    seed_conversation(&settings, &project_path, "conversation-gap");
    let app = crate::store_app_default(settings.clone());
    let store = crate::shared_store(&settings.data_dir);
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    // Holding the database keeps the handler inside its initial read.
    let writer = std::thread::spawn(move || {
        store
            .database()
            .read(|_| {
                held_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                Ok(())
            })
            .unwrap();
    });
    held_rx.recv().unwrap();
    let uri = format!(
        "/workspace/api/live/events?conversation_id=conversation-gap&conversation_project_path={path}&include_triggers=true&triggers_project_path={path}",
        path = url_encode(&project_path.to_string_lossy())
    );
    let live = tokio::spawn({
        let app = app.clone();
        async move { request(app, "GET", &uri, None).await }
    });
    // ponytail: a pause instead of a signal from inside the blocked read.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let created = request(
        app,
        "POST",
        "/workspace/api/triggers",
        Some(json!({
            "project_path": project_path,
            "name": "Gap webhook",
            "source_type": "webhook",
            "action": {"flow_name": "ops/run"},
            "source": {}
        })),
    )
    .await;
    assert_eq!(created.status(), StatusCode::OK);
    let trigger_id = json_body(created).await["id"].as_str().unwrap().to_string();
    release_tx.send(()).unwrap();
    writer.join().unwrap();

    let mut stream = live.await.unwrap().into_body().into_data_stream();
    let mut types = Vec::new();
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(10), stream.next())
            .await
            .unwrap_or_else(|_| panic!("no trigger.upsert after {types:?}"))
            .expect("SSE stream item")
            .expect("SSE bytes");
        let frame = String::from_utf8(frame.to_vec()).unwrap();
        if frame.starts_with(':') {
            continue;
        }
        let envelope = sse_data_json(&frame);
        if envelope["type"] == "trigger.upsert" {
            assert_eq!(envelope["resource"]["id"], trigger_id);
            break;
        }
        types.push(envelope["type"].clone());
    }
    assert_eq!(types, ["conversation.window", "trigger.snapshot"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_route_streams_mission_upserts_through_turn_delivery() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project");
    let project = project_path.to_string_lossy().to_string();
    let app = crate::store_app(
        settings,
        Arc::new(StaticAgentTurnBackend::new("Starting now.")),
    );
    let live = request(
        app.clone(),
        "GET",
        &format!(
            "/workspace/api/live/events?include_missions=true&missions_project_path={}",
            url_encode(&project)
        ),
        None,
    )
    .await;
    let mut live_stream = live.into_body().into_data_stream();
    assert_eq!(next_sse_chunk(&mut live_stream).await, ": keepalive\n\n");
    let base = format!(
        "/workspace/api/missions?project_path={}",
        url_encode(&project)
    );
    let created = json_body(
        request(
            app.clone(),
            "POST",
            &base,
            Some(json!({"fields": {"title": "Live mission"}})),
        )
        .await,
    )
    .await;
    let id = created["id"].as_str().expect("mission id").to_string();
    let upsert = next_envelope(&mut live_stream).await;
    assert_eq!(upsert["type"], "mission.upsert");
    assert_eq!(upsert["resource"], json!({"kind": "mission", "id": id}));
    assert_eq!(
        upsert["payload"]["mission"]["fields"]["title"],
        "Live mission"
    );
    let started = request(
        app.clone(),
        "POST",
        &format!(
            "/workspace/api/missions/{id}/start?project_path={}",
            url_encode(&project)
        ),
        None,
    )
    .await;
    assert_eq!(started.status(), StatusCode::OK);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        assert!(
            tokio::time::Instant::now() < deadline,
            "mission never settled"
        );
        let frame = next_sse_chunk(&mut live_stream).await;
        if !frame.contains("data: ") {
            continue;
        }
        let envelope = sse_data_json(&frame);
        if envelope["type"] != "mission.upsert" {
            continue;
        }
        // The finished first turn leaves the mission waiting on the user.
        let mission = &envelope["payload"]["mission"];
        if mission["status"] == "needs_you" {
            assert_eq!(mission["conversation_id"], json!(id));
            break;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn thread_list_feed_follows_a_standing_roles_lifecycle_and_turns() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let roles = settings.bundled_dir().join("roles");
    fs::create_dir_all(&roles).expect("roles");
    fs::write(
        roles.join("chief-of-staff.md"),
        include_str!("../../../spark-assets/assets/roles/chief-of-staff.md"),
    )
    .expect("role file");
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project");
    let project = project_path.to_string_lossy().to_string();
    // Hold each turn until the test has seen the role working.
    let (open_gate, gate) = std::sync::mpsc::channel();
    let app = crate::store_app(
        settings,
        Arc::new(GatedStreamingBackend {
            before: Vec::new(),
            after: Vec::new(),
            output: StaticAgentTurnBackend::new("On it.").output,
            gate: std::sync::Mutex::new(gate),
        }),
    );
    let live = request(
        app.clone(),
        "GET",
        "/workspace/api/live/events?include_conversations=true",
        None,
    )
    .await;
    let mut live_stream = live.into_body().into_data_stream();
    assert_eq!(
        next_envelope(&mut live_stream).await["type"],
        "conversations.snapshot"
    );
    let control = |control: &str| {
        format!(
            "/workspace/api/roles/chief-of-staff/{control}?project_path={}",
            url_encode(&project)
        )
    };
    // The role's summary row reaching `state`, skipping other frames.
    async fn summary_state(stream: &mut axum::body::BodyDataStream, state: &str) -> Value {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            assert!(tokio::time::Instant::now() < deadline, "role never {state}");
            let envelope = next_envelope(stream).await;
            if envelope["type"] != "conversations.changes" {
                continue;
            }
            if let Some(conversation) = carried(std::slice::from_ref(&envelope), "conversation")
                .into_iter()
                .find(|conversation| {
                    conversation["standing_role"]["name"] == "chief-of-staff"
                        && conversation["standing_role"]["state"] == state
                })
            {
                return conversation;
            }
        }
    }

    let started = request(app.clone(), "POST", &control("start"), None).await;
    assert_eq!(started.status(), StatusCode::OK);
    // A newly started role appears, works its first turn, and settles.
    let working = summary_state(&mut live_stream, "working").await;
    assert_eq!(working["title"], "Chief of Staff");
    assert_eq!(working["running"], true);
    // Release the first turn and any turn the resume below starts.
    open_gate.send(()).expect("gate");
    open_gate.send(()).expect("gate");
    let idle = summary_state(&mut live_stream, "idle").await;
    assert_eq!(idle["running"], false);
    let stopped = json_body(request(app.clone(), "POST", &control("stop"), None).await).await;
    assert_eq!(stopped["state"], "stopped");
    summary_state(&mut live_stream, "stopped").await;
    // The open conversation's own rows carry the same role state: the
    // browser keeps whichever scope delivers a revision first.
    let page = json_body(
        request(
            app.clone(),
            "GET",
            &format!(
                "/workspace/api/conversations/{}?project_path={}",
                stopped["conversation_id"].as_str().unwrap(),
                url_encode(&project)
            ),
            None,
        )
        .await,
    )
    .await;
    let row = page["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["kind"] == "conversation")
        .unwrap();
    assert_eq!(row["payload"]["standing_role"]["state"], "stopped", "{row}");
    assert_eq!(row["payload"]["title"], "Chief of Staff");
    let resumed = request(app.clone(), "POST", &control("start"), None).await;
    assert_eq!(resumed.status(), StatusCode::OK);
    summary_state(&mut live_stream, "idle").await;
}

/// An app whose bundled library holds the standing role `watcher`.
fn role_app(settings: &SparkSettings) -> axum::Router {
    let roles = settings.bundled_dir().join("roles");
    fs::create_dir_all(&roles).expect("roles");
    fs::write(
        roles.join("watcher.md"),
        "---\ntype: Role\nstanding: true\n---\n\nYou watch.\n",
    )
    .expect("role file");
    crate::store_app(
        settings.clone(),
        Arc::new(StaticAgentTurnBackend::new("On it.")),
    )
}

/// Starts `watcher` and waits for its first turn to settle.
async fn start_watcher(app: &axum::Router, project: &str) {
    let uri = |path: &str| {
        format!(
            "/workspace/api/roles{path}?project_path={}",
            url_encode(project)
        )
    };
    let started = request(app.clone(), "POST", &uri("/watcher/start"), None).await;
    assert_eq!(started.status(), StatusCode::OK);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let roles = json_body(request(app.clone(), "GET", &uri(""), None).await).await;
        if roles["roles"][0]["state"] == "idle" {
            return;
        }
        assert!(tokio::time::Instant::now() < deadline, "{roles}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn watcher_state(envelope: &Value) -> Option<String> {
    carried(std::slice::from_ref(envelope), "conversation")
        .into_iter()
        .find(|conversation| conversation["standing_role"]["name"] == "watcher")
        .and_then(|conversation| {
            conversation["standing_role"]["state"]
                .as_str()
                .map(str::to_string)
        })
}

/// A role's summary change made while nobody is connected reaches a client
/// reconnecting with the cursor it held, and so does a later change to
/// another thread.
#[tokio::test]
async fn a_role_summary_change_during_a_disconnect_arrives_on_reconnect() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project");
    let project = project_path.to_string_lossy().to_string();
    seed_conversation(&settings, &project_path, "conversation-first");
    let app = role_app(&settings);
    start_watcher(&app, &project).await;
    let (generation, held) = store_cursor(&settings);
    let control = format!(
        "/workspace/api/roles/watcher/stop?project_path={}",
        url_encode(&project)
    );
    let stopped = request(app.clone(), "POST", &control, None).await;
    assert_eq!(stopped.status(), StatusCode::OK);
    assert_eq!(json_body(stopped).await["state"], "stopped");

    let live = request(
        app.clone(),
        "GET",
        &summaries_live_uri(Some(&project_path), Some((&generation, held))),
        None,
    )
    .await;
    let mut stream = live.into_body().into_data_stream();
    let envelope = next_of_type(&mut stream, "conversations.changes").await;
    assert_eq!(
        watcher_state(&envelope).as_deref(),
        Some("stopped"),
        "{envelope}"
    );
    // The change is behind the cursor it reports, so a later reconnect has no gap.
    let next_cursor = watermark(&envelope);
    assert!(next_cursor > held);
    drop(stream);

    let (generation, held) = store_cursor(&settings);
    let touched =
        spark_storage::ConversationRepository::new(crate::shared_store(&settings.data_dir));
    touched
        .touch_conversation(
            "conversation-first",
            &registered_path(&settings, &project_path),
        )
        .expect("touch");
    let live = request(
        app,
        "GET",
        &summaries_live_uri(Some(&project_path), Some((&generation, held))),
        None,
    )
    .await;
    let mut stream = live.into_body().into_data_stream();
    let envelope = next_of_type(&mut stream, "conversations.changes").await;
    assert_eq!(
        rows_with_id(std::slice::from_ref(&envelope), "conversation-first").len(),
        1,
        "{envelope}"
    );
}

/// A role's change is a committed row, so a change made in the gap and
/// followed by a restart is in the catch-up as well as a fresh snapshot.
#[tokio::test]
async fn a_role_change_before_a_restart_reaches_catch_up_and_snapshots() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project");
    let project = project_path.to_string_lossy().to_string();
    let app = role_app(&settings);
    start_watcher(&app, &project).await;
    let (generation, held) = store_cursor(&settings);
    let control = format!(
        "/workspace/api/roles/watcher/stop?project_path={}",
        url_encode(&project)
    );
    let stopped = request(app.clone(), "POST", &control, None).await;
    assert_eq!(stopped.status(), StatusCode::OK);
    drop(app);

    let restarted = role_app(&settings);
    let live = request(
        restarted.clone(),
        "GET",
        &summaries_live_uri(Some(&project_path), Some((&generation, held))),
        None,
    )
    .await;
    let mut stream = live.into_body().into_data_stream();
    let caught_up = next_of_type(&mut stream, "conversations.changes").await;
    assert_eq!(
        watcher_state(&caught_up).as_deref(),
        Some("stopped"),
        "{caught_up}"
    );

    let live = request(
        restarted,
        "GET",
        &summaries_live_uri(Some(&project_path), None),
        None,
    )
    .await;
    let mut stream = live.into_body().into_data_stream();
    let snapshot = next_of_type(&mut stream, "conversations.snapshot").await;
    assert_eq!(
        watcher_state(&snapshot).as_deref(),
        Some("stopped"),
        "{snapshot}"
    );
}

/// Opening a chat on a connection that already holds a summary cursor serves
/// both scopes: the chat's window, the summary rows after the cursor and,
/// from then on, later changes in each.
#[tokio::test]
async fn opening_a_chat_while_holding_a_summary_cursor_serves_both_scopes() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project");
    seed_conversation(&settings, &project_path, "conversation-open");
    let app = crate::store_app_default(settings.clone());
    let (generation, held) = store_cursor(&settings);
    seed_conversation(&settings, &project_path, "conversation-new");

    let uri = format!(
        "{}&include_conversations=true&conversations_project_path={}&conversations_generation={generation}&conversations_revision={held}",
        conversation_live_uri("conversation-open", &project_path, None),
        url_encode(&project_path.to_string_lossy()),
    );
    let live = request(app, "GET", &uri, None).await;
    assert_eq!(live.status(), StatusCode::OK);
    let mut stream = live.into_body().into_data_stream();
    let window = next_envelope(&mut stream).await;
    assert_eq!(window["type"], "conversation.window", "{window}");
    assert_eq!(window["resource"]["id"], "conversation-open");
    let changes = next_envelope(&mut stream).await;
    assert_eq!(changes["type"], "conversations.changes", "{changes}");
    assert_eq!(
        rows_with_id(std::slice::from_ref(&changes), "conversation-new").len(),
        1,
        "{changes}"
    );
    assert!(
        rows_with_id(std::slice::from_ref(&changes), "conversation-open").is_empty(),
        "behind the cursor: {changes}"
    );

    // A later turn in the open chat reaches it and the thread list.
    append_turn(&settings, &project_path, "conversation-open", "turn-later");
    let (mut chat, mut summary) = (false, false);
    while !(chat && summary) {
        let envelope = next_envelope(&mut stream).await;
        chat |= envelope["type"] == "conversation.changes"
            && !rows_with_id(std::slice::from_ref(&envelope), "turn-later").is_empty();
        summary |= envelope["type"] == "conversations.changes"
            && !rows_with_id(std::slice::from_ref(&envelope), "conversation-open").is_empty();
    }
}

#[tokio::test]
async fn live_route_streams_source_activation_trigger_upserts() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    write_flow(&settings, "ops/run");
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project");
    trigger_project(&settings, &project_path);
    let project_path_text = project_path.to_string_lossy().to_string();
    let app = crate::store_app_default(settings);

    let live = request(
        app.clone(),
        "GET",
        &format!(
            "/workspace/api/live/events?include_triggers=true&triggers_project_path={}",
            url_encode(&project_path_text)
        ),
        None,
    )
    .await;
    let mut live_stream = live.into_body().into_data_stream();
    let snapshot = next_envelope(&mut live_stream).await;
    assert_eq!(snapshot["type"], "trigger.snapshot");
    assert_eq!(snapshot["payload"], json!({"triggers": []}));

    let created = request(
        app.clone(),
        "POST",
        "/workspace/api/triggers",
        Some(json!({
            "project_path": project_path_text,
            "name": "Due schedule",
            "source_type": "schedule",
            "action": {
                "flow_name": "ops/run",
                "static_context": {"origin": "sse"}
            },
            "source": {
                "kind": "once",
                "run_at": "2026-06-24T09:00:00Z"
            }
        })),
    )
    .await;
    assert_eq!(created.status(), StatusCode::OK);
    let created_body = json_body(created).await;
    let trigger_id = created_body["id"].as_str().expect("trigger id").to_string();

    let mut activation = None;
    for _ in 0..6 {
        let envelope = next_envelope(&mut live_stream).await;
        if envelope["type"] == "trigger.upsert"
            && envelope["resource"] == json!({"kind": "trigger", "id": trigger_id})
            && envelope["payload"]["trigger"]["state"]["last_result"] == "success"
        {
            activation = Some(envelope);
            break;
        }
    }
    let activation = activation.expect("source activation upsert");
    assert_eq!(activation["payload"]["type"], "trigger_upsert");
    assert_eq!(
        activation["payload"]["trigger"]["state"]["recent_history"][0]["message"],
        "Trigger fired successfully."
    );
    drop(app);
}

#[tokio::test]
async fn live_route_streams_webhook_trigger_and_run_upserts() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    write_flow(&settings, "ops/webhook-live");
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project");
    trigger_project(&settings, &project_path);
    let project_path_text = project_path.to_string_lossy().to_string();
    let app = crate::store_app_default(settings);

    let trigger_live = request(
        app.clone(),
        "GET",
        &format!(
            "/workspace/api/live/events?include_triggers=true&triggers_project_path={}",
            url_encode(&project_path_text)
        ),
        None,
    )
    .await;
    let mut trigger_stream = trigger_live.into_body().into_data_stream();
    let trigger_snapshot = sse_data_json(&next_sse_chunk(&mut trigger_stream).await);
    assert_eq!(trigger_snapshot["type"], "trigger.snapshot");

    let runs_live = request(
        app.clone(),
        "GET",
        &format!(
            "/workspace/api/live/events?include_runs_overview=true&runs_project_path={}",
            url_encode(&project_path_text)
        ),
        None,
    )
    .await;
    let mut runs_stream = runs_live.into_body().into_data_stream();
    assert_eq!(next_sse_chunk(&mut runs_stream).await, ": keepalive\n\n");

    let created = request(
        app.clone(),
        "POST",
        "/workspace/api/triggers",
        Some(json!({
            "project_path": project_path_text,
            "name": "Webhook live",
            "source_type": "webhook",
            "action": {
                "flow_name": "ops/webhook-live",
                "static_context": {"origin": "live-webhook"}
            },
            "source": {}
        })),
    )
    .await;
    assert_eq!(created.status(), StatusCode::OK);
    let created_body = json_body(created).await;
    let trigger_id = created_body["id"].as_str().expect("trigger id").to_string();
    let webhook_key = created_body["source"]["webhook_key"]
        .as_str()
        .expect("webhook key")
        .to_string();
    let webhook_secret = created_body["webhook_secret"]
        .as_str()
        .expect("webhook secret")
        .to_string();

    let create_upsert = sse_data_json(&next_sse_chunk(&mut trigger_stream).await);
    assert_eq!(create_upsert["type"], "trigger.upsert");

    let accepted = request_with_headers(
        app,
        "POST",
        "/workspace/api/webhooks",
        &[
            ("X-Spark-Webhook-Key", webhook_key.as_str()),
            ("X-Spark-Webhook-Secret", webhook_secret.as_str()),
            ("X-Spark-Webhook-Request-Id", "live-request"),
        ],
        Some(json!({"payload": "live"})),
    )
    .await;
    assert_eq!(accepted.status(), StatusCode::OK);
    assert_eq!(
        json_body(accepted).await,
        json!({"ok": true, "trigger_id": trigger_id})
    );

    let trigger_upsert = sse_data_json(&next_sse_chunk(&mut trigger_stream).await);
    assert_eq!(trigger_upsert["type"], "trigger.upsert");
    assert_eq!(
        trigger_upsert["resource"],
        json!({"kind": "trigger", "id": trigger_id})
    );
    assert_eq!(
        trigger_upsert["payload"]["trigger"]["state"]["last_result"],
        "success"
    );
    let run_id = trigger_upsert["payload"]["trigger"]["state"]["recent_history"][0]["run_id"]
        .as_str()
        .expect("trigger run id")
        .to_string();

    let run_upsert = sse_data_json(&next_sse_chunk(&mut runs_stream).await);
    assert_eq!(run_upsert["type"], "run.upsert");
    assert_eq!(run_upsert["payload"]["run"]["run_id"], run_id);
    assert_eq!(
        run_upsert["payload"]["run"]["flow_name"],
        "ops/webhook-live"
    );
}

#[tokio::test]
async fn live_route_streams_workflow_log_tail_and_new_milestones() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    write_flow(&settings, "ops/workflow-log");
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project");
    trigger_project(&settings, &project_path);
    let project_path_text = project_path.to_string_lossy().to_string();

    // Built first: startup recovery fails non-terminal runs seeded before app startup.
    let app = crate::store_app_default(settings.clone());

    // Seed one run before any stream connects: create_run atomically inserts
    // its run_started milestone, which arrives as the initial tail for
    // include_workflow_log subscribers.
    let store = RunStore::for_settings(&settings);
    let mut seeded = RunRecord::new("run-log-seeded", "/spark-contract-fixture/project");
    seeded.flow_name = "ops/seeded".to_string();
    seeded.started_at = "2026-01-01T00:00:00Z".to_string();
    store
        .create_run(CreateRunRequest {
            record: seeded,
            ..CreateRunRequest::default()
        })
        .expect("seed run");

    let workflow_live = request(
        app.clone(),
        "GET",
        "/workspace/api/live/events?include_workflow_log=true",
        None,
    )
    .await;
    assert_eq!(workflow_live.status(), StatusCode::OK);
    let mut workflow_stream = workflow_live.into_body().into_data_stream();
    let tail_entry = sse_data_json(&next_sse_chunk(&mut workflow_stream).await);
    assert_eq!(tail_entry["type"], "workflow_log.entry");
    assert_eq!(tail_entry["resource"]["kind"], "workflow_log");
    assert_eq!(tail_entry["payload"]["kind"], "run_started");
    assert_eq!(tail_entry["payload"]["run_id"], "run-log-seeded");
    assert_eq!(tail_entry["payload"]["flow_name"], "ops/seeded");
    assert_eq!(tail_entry["cursor"]["kind"], "workflow_log_seq");

    // A stream without the flag never sees workflow log envelopes: its first
    // frame stays the keepalive even while milestones are published below.
    let plain_live = request(
        app.clone(),
        "GET",
        &format!(
            "/workspace/api/live/events?include_runs_overview=true&runs_project_path={}",
            url_encode(&project_path_text)
        ),
        None,
    )
    .await;
    let mut plain_stream = plain_live.into_body().into_data_stream();
    assert_eq!(next_sse_chunk(&mut plain_stream).await, ": keepalive\n\n");

    // Dispatch a webhook-triggered run: publish_live_run_after projects and
    // publishes the run_started milestone live.
    let created = request(
        app.clone(),
        "POST",
        "/workspace/api/triggers",
        Some(json!({
            "project_path": project_path_text,
            "name": "Workflow log live",
            "source_type": "webhook",
            "action": {
                "flow_name": "ops/workflow-log",
                "static_context": {"origin": "workflow-log"}
            },
            "source": {}
        })),
    )
    .await;
    assert_eq!(created.status(), StatusCode::OK);
    let created_body = json_body(created).await;
    let webhook_key = created_body["source"]["webhook_key"]
        .as_str()
        .expect("webhook key")
        .to_string();
    let webhook_secret = created_body["webhook_secret"]
        .as_str()
        .expect("webhook secret")
        .to_string();

    let accepted = request_with_headers(
        app,
        "POST",
        "/workspace/api/webhooks",
        &[
            ("X-Spark-Webhook-Key", webhook_key.as_str()),
            ("X-Spark-Webhook-Secret", webhook_secret.as_str()),
            ("X-Spark-Webhook-Request-Id", "workflow-log-request"),
        ],
        Some(json!({"payload": "workflow-log"})),
    )
    .await;
    assert_eq!(accepted.status(), StatusCode::OK);

    let live_entry = sse_data_json(&next_sse_chunk(&mut workflow_stream).await);
    assert_eq!(live_entry["type"], "workflow_log.entry");
    assert_eq!(live_entry["payload"]["kind"], "run_started");
    assert_eq!(live_entry["payload"]["flow_name"], "ops/workflow-log");
    assert_ne!(live_entry["payload"]["run_id"], "run-log-seeded");

    // The plain stream's next frame is run detail traffic, not workflow log.
    let plain_next = sse_data_json(&next_sse_chunk(&mut plain_stream).await);
    assert_ne!(plain_next["resource"]["kind"], "workflow_log");
}

#[tokio::test]
async fn dropping_app_cancels_trigger_source_loop() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    write_flow(&settings, "ops/run");
    let app = crate::store_app_default(settings.clone());
    drop(app);

    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project");
    trigger_project(&settings, &project_path);
    let service =
        WorkspaceTriggerService::new(settings.clone(), crate::shared_store(&settings.data_dir));
    let created = service
        .create_trigger(TriggerCreateRequest {
            project_path: project_path.to_string_lossy().into_owned(),
            name: "Dropped app schedule".to_string(),
            enabled: true,
            source_type: "schedule".to_string(),
            action: json!({
                "flow_name": "ops/run",
                "static_context": {"origin": "drop-test"}
            })
            .as_object()
            .expect("action object")
            .clone(),
            source: json!({
                "kind": "once",
                "run_at": "2020-01-01T00:00:00Z"
            })
            .as_object()
            .expect("source object")
            .clone(),
        })
        .expect("create trigger");

    tokio::time::sleep(Duration::from_millis(1200)).await;
    let stored = service
        .get_trigger(&created.project_path, &created.id)
        .expect("stored trigger");
    assert_eq!(stored.state.last_result, None);
    assert!(stored.state.recent_history.is_empty());
}

async fn request(
    app: axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> Response<Body> {
    request_with_headers(app, method, uri, &[], body).await
}

async fn request_with_headers(
    app: axum::Router,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> Response<Body> {
    // A direct loopback client of the listener, as a served app sees it.
    let listener = std::net::SocketAddr::from(([127, 0, 0, 1], 8000));
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", listener.to_string())
        .header("content-type", "application/json")
        .extension(spark_http::ListenerAddr(listener))
        .extension(axum::extract::ConnectInfo(std::net::SocketAddr::from((
            [127, 0, 0, 1],
            40000,
        ))));
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    app.oneshot(
        builder
            .body(match body {
                Some(value) => Body::from(value.to_string()),
                None => Body::empty(),
            })
            .expect("request"),
    )
    .await
    .expect("response")
}

async fn json_body(response: Response<Body>) -> Value {
    serde_json::from_slice(
        &to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body"),
    )
    .expect("json")
}

async fn next_sse_chunk(stream: &mut axum::body::BodyDataStream) -> String {
    // Must exceed the 15s keepalive interval: between keepalives a quiet
    // stream legitimately produces no frames, and a loaded test host can
    // stretch any gap. Callers bound overall progress with their own
    // deadlines.
    let chunk = tokio::time::timeout(Duration::from_secs(60), stream.next())
        .await
        .expect("timely SSE frame")
        .expect("SSE stream item")
        .expect("SSE bytes");
    String::from_utf8(chunk.to_vec()).expect("utf-8 SSE frame")
}

fn sse_data_json(frame: &str) -> Value {
    let data = frame
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .collect::<Vec<_>>()
        .join("\n");
    serde_json::from_str(&data).expect("SSE data JSON")
}

fn content_delta(text: &str, app_turn_id: &str, item_id: &str) -> TurnStreamEvent {
    let mut event = TurnStreamEvent::content_delta(TurnStreamChannel::Assistant, text);
    event.source = TurnStreamSource {
        app_turn_id: Some(app_turn_id.to_string()),
        item_id: Some(item_id.to_string()),
        ..TurnStreamSource::default()
    };
    event.phase = Some("final_answer".to_string());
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
        "arguments": {"query": "live route"},
    });
    if let Some(delta) = delta {
        tool_call["delta"] = json!(delta);
    }

    TurnStreamEvent {
        kind: TurnStreamEventKind::Other(kind.to_string()),
        channel: None,
        source: TurnStreamSource {
            app_turn_id: Some("app-turn-live".to_string()),
            item_id: Some(id.to_string()),
            response_id: Some("resp-live".to_string()),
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
        source: source("app-turn-live", id),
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

fn token_usage(usage: Value) -> TurnStreamEvent {
    TurnStreamEvent {
        kind: TurnStreamEventKind::TokenUsageUpdated,
        channel: None,
        source: TurnStreamSource::default(),
        content_delta: None,
        message: None,
        tool_call: None,
        request_user_input: None,
        token_usage: Some(usage),
        error: None,
        error_code: None,
        details: None,
        phase: None,
        status: None,
    }
}

fn agent_event(kind: &str, status: &str, details: Value) -> TurnStreamEvent {
    TurnStreamEvent {
        kind: TurnStreamEventKind::Other(kind.to_string()),
        channel: None,
        source: TurnStreamSource {
            backend: Some("agent_session".to_string()),
            app_turn_id: Some("app-turn-live".to_string()),
            item_id: Some(kind.to_string()),
            raw_kind: Some(kind.to_string()),
            ..TurnStreamSource::default()
        },
        content_delta: None,
        message: None,
        tool_call: None,
        request_user_input: None,
        token_usage: None,
        error: None,
        error_code: None,
        details: Some(details),
        phase: None,
        status: Some(status.to_string()),
    }
}

fn agent_warning_event(message: &str) -> TurnStreamEvent {
    let mut event = agent_event("warning", "warning", json!({"message": message}));
    event.message = Some(message.to_string());
    event
}

fn processing_completed_event() -> TurnStreamEvent {
    TurnStreamEvent {
        kind: TurnStreamEventKind::TurnCompleted,
        channel: None,
        source: TurnStreamSource {
            backend: Some("agent_session".to_string()),
            app_turn_id: Some("app-turn-live".to_string()),
            item_id: Some("processing".to_string()),
            raw_kind: Some("processing_end".to_string()),
            ..TurnStreamSource::default()
        },
        content_delta: None,
        message: None,
        tool_call: None,
        request_user_input: None,
        token_usage: None,
        error: None,
        error_code: None,
        details: Some(json!({"state": "idle"})),
        phase: Some("turn".to_string()),
        status: Some("idle".to_string()),
    }
}

fn source(app_turn_id: &str, item_id: &str) -> TurnStreamSource {
    TurnStreamSource {
        app_turn_id: Some(app_turn_id.to_string()),
        item_id: Some(item_id.to_string()),
        ..TurnStreamSource::default()
    }
}

fn request_user_input_event() -> TurnStreamEvent {
    TurnStreamEvent {
        kind: TurnStreamEventKind::RequestUserInputRequested,
        channel: None,
        source: TurnStreamSource {
            app_turn_id: Some("app-turn-live".to_string()),
            item_id: Some("approval".to_string()),
            ..TurnStreamSource::default()
        },
        content_delta: None,
        message: None,
        tool_call: None,
        request_user_input: Some(json!({
            "itemId": "approval",
            "questions": [{
                "id": "decision",
                "header": "Approve",
                "question": "Approve this change?",
                "options": [
                    {"label": "Approve", "description": "Continue"},
                    {"label": "Reject", "description": "Stop"}
                ]
            }]
        })),
        token_usage: None,
        error: None,
        error_code: None,
        details: None,
        phase: None,
        status: None,
    }
}

fn seed_conversation(settings: &SparkSettings, project_path: &Path, conversation_id: &str) {
    crate::seed_conversation(
        &settings.data_dir,
        &json!({
            "schema_version": 5, "revision": 1, "conversation_id": conversation_id,
            "project_path": project_path.to_string_lossy(),
            "created_at": "2026-01-01T00:00:00Z", "updated_at": "2026-01-01T00:00:02Z",
            "turns": [{
                "id": "turn-live", "role": "assistant", "content": "Ready.",
                "timestamp": "2026-01-01T00:00:01Z", "status": "complete", "kind": "message"
            }],
            "segments": [{
                "id": "segment-live", "turn_id": "turn-live", "role": "assistant",
                "kind": "message", "content": "Ready.", "timestamp": "2026-01-01T00:00:02Z",
                "status": "complete", "order": 1
            }],
        }),
    );
}

fn write_flow(settings: &SparkSettings, name: &str) {
    attractor_dsl::write_flow_dir(
        &settings.bundled_dir().join("flows").join(name),
        &attractor_dsl::validated_flow(serde_json::from_value(simple_flow()).expect("flow JSON"))
            .expect("valid flow"),
    )
    .expect("write flow");
}

fn simple_flow() -> Value {
    json!({
        "schema_version": "2",
        "id": "live-route",
        "title": "Live Route",
        "goal": "Run live route",
        "nodes": {
            "start": {
                "kind": "start",
                "config": {"kind": "start"},
                "routes": {
                    "next": {"to": "done", "description": "Enter the first workflow step."}
                }
            },
            "done": {
                "kind": "exit",
                "config": {
                    "kind": "exit",
                    "result": {"name": "completed", "outcome": "success"}
                }
            }
        }
    })
}

fn seed_parent_child_run_journals(settings: &SparkSettings, project_path: &Path) {
    let project_path = project_path.to_string_lossy().to_string();
    let store = RunStore::for_settings(settings);
    let mut parent = RunRecord::new("run-live-parent", project_path.clone());
    parent.flow_name = "parent-live".to_string();
    parent.model = "compat-model".to_string();
    parent.started_at = "2026-01-01T00:00:00Z".to_string();
    let parent_paths = store
        .create_run(CreateRunRequest {
            record: parent,
            ..CreateRunRequest::default()
        })
        .expect("parent run");
    let mut child_started = RawRuntimeEvent::new("ChildRunStarted", "run-live-parent");
    child_started.sequence = Some(4);
    child_started.emitted_at = "2026-01-01T00:00:04Z".to_string();
    child_started
        .payload
        .insert("child_run_id".to_string(), json!("run-live-child"));
    child_started
        .payload
        .insert("parent_run_id".to_string(), json!("run-live-parent"));
    child_started
        .payload
        .insert("parent_node_id".to_string(), json!("manager"));
    child_started
        .payload
        .insert("root_run_id".to_string(), json!("run-live-parent"));
    child_started
        .payload
        .insert("child_flow_name".to_string(), json!("child-live"));
    store
        .append_event(&parent_paths, child_started)
        .expect("parent child-started event");

    let mut child = RunRecord::new("run-live-child", project_path);
    child.flow_name = "child-live".to_string();
    child.model = "compat-model".to_string();
    child.started_at = "2026-01-01T00:00:05Z".to_string();
    child.parent_run_id = Some("run-live-parent".to_string());
    child.parent_node_id = Some("manager".to_string());
    child.root_run_id = Some("run-live-parent".to_string());
    child.child_invocation_index = Some(1);
    store
        .create_run(CreateRunRequest {
            record: child,
            ..CreateRunRequest::default()
        })
        .expect("child run");
}

fn latest_journal_sequence(settings: &SparkSettings, run_id: &str) -> u64 {
    RunStore::for_settings(settings)
        .read_run_bundle(run_id)
        .expect("read run")
        .expect("run exists")
        .journal
        .iter()
        .map(|entry| entry.sequence)
        .max()
        .unwrap_or(0)
}

fn settings(root: &Path) -> SparkSettings {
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
        project_roots: Vec::new(),
    };
    std::fs::create_dir_all(&settings.config_dir).expect("config dir");
    std::fs::write(
        settings.config_dir.join("spark.toml"),
        "[models]\nprovider = \"codex\"\nmodel = \"test-model\"\n",
    )
    .expect("spark.toml");
    settings
}

/// Registers the project so triggers can be written in it.
fn trigger_project(settings: &SparkSettings, project: &Path) {
    spark_storage::ProjectRegistry::new(settings.data_dir.clone())
        .ensure_project_paths(&project.to_string_lossy())
        .expect("register project");
}

fn url_encode(value: &str) -> String {
    value
        .bytes()
        .flat_map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                vec![byte as char]
            }
            other => format!("%{other:02X}").chars().collect(),
        })
        .collect()
}

#[tokio::test]
async fn live_route_streams_detached_run_progress_mid_flight() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project");
    let project_path_text = project_path.to_string_lossy().to_string();

    // A custom handler slow enough that the run is verifiably mid-flight when
    // the launch response and first live frames arrive. Slow tool nodes hold
    // the run open without needing a custom handler type.
    let app = crate::store_app_default(settings.clone());

    let live = request(
        app.clone(),
        "GET",
        &format!(
            "/workspace/api/live/events?include_runs_overview=true&runs_project_path={}",
            url_encode(&project_path_text)
        ),
        None,
    )
    .await;
    assert_eq!(live.status(), StatusCode::OK);
    let mut stream = live.into_body().into_data_stream();
    assert_eq!(next_sse_chunk(&mut stream).await, ": keepalive\n\n");

    let launched = request(
        app.clone(),
        "POST",
        "/attractor/pipelines",
        Some(json!({
            "flow_name": crate::install_flow(&settings, json!({
                "schema_version": "2",
                "id": "slow_live",
                "title": "Slow Live",
                "nodes": {
                    "start": {"kind": "start", "config": {"kind": "start"}, "routes": {"next": {"to": "a", "description": "Enter the first workflow step."}}},
                    "a": {
                        "kind": "tool",
                        "config": {"kind": "tool", "command": "sleep 1", "exit_codes": {"0": "done"}},
                        "routes": {"done": {"to": "b", "description": "The first sleep finished."}}
                    },
                    "b": {
                        "kind": "tool",
                        "config": {"kind": "tool", "command": "sleep 1", "exit_codes": {"0": "done"}},
                        "routes": {"done": {"to": "done", "description": "The second sleep finished."}}
                    },
                    "done": {"kind": "exit", "config": {"kind": "exit", "result": {"name": "completed", "outcome": "success"}}}
                }
            })),
            "working_directory": project_path_text,
            "run_id": "run-mid-flight",
            "model": "compat-model"
        })),
    )
    .await;
    assert_eq!(launched.status(), StatusCode::OK);
    let launch_body = json_body(launched).await;
    assert_eq!(launch_body["status"], "started");
    assert_eq!(launch_body["terminal_status"], "running");

    // While the run executes, the bridge must deliver a workflow-log
    // run_started milestone and a run.upsert whose status is still running.
    let store = RunStore::for_settings(&settings);
    let mut saw_running_upsert = false;
    let mut saw_terminal_upsert = false;
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    while !(saw_running_upsert && saw_terminal_upsert) {
        assert!(
            std::time::Instant::now() < deadline,
            "missing frames: running_upsert={saw_running_upsert} terminal_upsert={saw_terminal_upsert}",
        );
        let frame = next_sse_chunk(&mut stream).await;
        if frame.starts_with(": keepalive") {
            continue;
        }
        let envelope = sse_data_json(&frame);
        if envelope["type"] == "run.upsert"
            && envelope["payload"]["run"]["run_id"] == "run-mid-flight"
        {
            match envelope["payload"]["run"]["status"].as_str() {
                Some("running") => {
                    // Confirm the run really is still executing on disk.
                    let record_status = store
                        .read_run_bundle("run-mid-flight")
                        .expect("bundle")
                        .and_then(|bundle| bundle.record)
                        .map(|record| record.status);
                    if record_status.as_deref() == Some("running") {
                        saw_running_upsert = true;
                    }
                }
                Some("completed") => saw_terminal_upsert = true,
                _ => {}
            }
        }
    }
    drop(app);
}

#[tokio::test]
async fn live_route_streams_gate_lifecycle_from_waiting_to_answered() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("gate-project");
    fs::create_dir_all(&project_path).expect("project");
    let project_path_text = project_path.to_string_lossy().to_string();

    // Production-shaped runner: blocking human gates enabled.
    let factory: attractor_api::RuntimeHandlerRunnerFactory =
        Arc::new(|| attractor_runtime::RuntimeHandlerRunner::new().with_blocking_human_gates());
    let app =
        crate::owner::build_app_with_runtime_handler_runner_factory(settings.clone(), factory)
            .expect("app");

    let launched = request(
        app.clone(),
        "POST",
        "/attractor/pipelines",
        Some(json!({
            "flow_name": crate::install_flow(&settings, json!({
                "schema_version": "2",
                "id": "gate_live",
                "title": "Gate Live",
                "nodes": {
                    "start": {"kind": "start", "config": {"kind": "start"}, "routes": {"next": {"to": "review", "description": "Enter the first workflow step."}}},
                    "review": {
                        "kind": "human_gate",
                        "config": {"kind": "human_gate", "prompt": "Ship it?"},
                        "routes": {"approve": {"to": "approved", "label": "Approve", "description": "The change is approved for shipping."}}
                    },
                    "approved": {
                        "kind": "agent_task",
                        "config": {"kind": "agent_task", "prompt": "ship"},
                        "contracts": {"response": "decision_envelope"},
                        "routes": {"done": {"to": "done", "description": "The change shipped."}}
                    },
                    "done": {"kind": "exit", "config": {"kind": "exit", "result": {"name": "completed", "outcome": "success"}}}
                }
            })),
            "working_directory": project_path_text,
            "run_id": "run-gate-live",
            "model": "compat-model"
        })),
    )
    .await;
    assert_eq!(launched.status(), StatusCode::OK);

    let live = request(
        app.clone(),
        "GET",
        "/workspace/api/live/events?run_id=run-gate-live&run_sequence=0",
        None,
    )
    .await;
    assert_eq!(live.status(), StatusCode::OK);
    let mut stream = live.into_body().into_data_stream();

    // Phase 1: the gate opens — the pending question arrives via journal
    // replay (published before this subscription); the record itself parks
    // in 'waiting' on disk.
    let store = RunStore::for_settings(&settings);
    let wait_deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let status = store
            .read_run_bundle("run-gate-live")
            .expect("bundle")
            .and_then(|bundle| bundle.record)
            .map(|record| record.status);
        if status.as_deref() == Some("waiting") {
            break;
        }
        assert!(
            std::time::Instant::now() < wait_deadline,
            "run never parked in waiting (last: {status:?})",
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let mut question_id: Option<String> = None;
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    while question_id.is_none() {
        assert!(
            std::time::Instant::now() < deadline,
            "gate lifecycle frames missing: question={question_id:?}",
        );
        let frame = next_sse_chunk(&mut stream).await;
        if frame.starts_with(": keepalive") {
            continue;
        }
        let envelope = sse_data_json(&frame);
        if envelope["type"] == "run.question_pending" {
            let payload_question_id = envelope["payload"]["payload"]["question_id"]
                .as_str()
                .or_else(|| envelope["payload"]["question_id"].as_str())
                .map(str::to_string);
            if payload_question_id.is_some() {
                question_id = payload_question_id;
            }
        }
    }
    let question_id = question_id.expect("question id");

    // The pending question is also visible on the questions route.
    let questions = request(
        app.clone(),
        "GET",
        "/attractor/pipelines/run-gate-live/questions",
        None,
    )
    .await;
    let questions_body = json_body(questions).await;
    assert_eq!(
        questions_body["questions"][0]["question_id"],
        json!(question_id.clone()),
    );

    // Phase 2: answer through the API route; the waiting gate resumes, the
    // run routes down the approved edge and completes.
    let answered = request(
        app.clone(),
        "POST",
        &format!("/attractor/pipelines/run-gate-live/questions/{question_id}/answer"),
        Some(json!({"question_id": question_id, "selected_value": "approve"})),
    )
    .await;
    assert_eq!(answered.status(), StatusCode::OK);

    let mut saw_question_answered = false;
    let mut saw_pipeline_completed = false;
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    while !saw_question_answered || !saw_pipeline_completed {
        assert!(
            std::time::Instant::now() < deadline,
            "post-answer frames missing: answered={saw_question_answered} completed={saw_pipeline_completed}",
        );
        let frame = next_sse_chunk(&mut stream).await;
        if frame.starts_with(": keepalive") {
            continue;
        }
        let envelope = sse_data_json(&frame);
        match envelope["type"].as_str() {
            Some("run.question_answered") => saw_question_answered = true,
            Some("run.journal_entry") => {
                if envelope["payload"]["raw_type"] == "PipelineCompleted" {
                    saw_pipeline_completed = true;
                }
            }
            _ => {}
        }
    }

    // The run resumed, took the approved route, and completed.
    let final_status = store
        .read_run_record(
            &store
                .find_run_root("run-gate-live")
                .expect("find root")
                .expect("root"),
        )
        .expect("record")
        .expect("record")
        .status;
    assert_eq!(final_status, "completed");
    let bundle = store
        .read_run_bundle("run-gate-live")
        .expect("bundle")
        .expect("run exists");
    assert!(bundle
        .raw_events
        .iter()
        .any(|event| event.event_type == "StageCompleted"
            && event
                .payload
                .get("node_id")
                .and_then(|value| value.as_str())
                == Some("approved")));
    drop(app);
}

#[tokio::test]
async fn execution_transcript_route_serves_sqlite_pages_empty_pages_and_404s() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().canonicalize().expect("canonical tempdir");
    let settings = settings(&root);
    let project_path = root.join("segment-project");
    fs::create_dir_all(&project_path).expect("project");
    let run_store = RunStore::for_settings(&settings);

    let mut record = attractor_core::RunRecord::new(
        "run-segment-live",
        project_path.to_string_lossy().to_string(),
    );
    record.flow_name = "segment-live".to_string();
    record.status = "running".to_string();
    let paths = run_store
        .create_run(CreateRunRequest {
            record,
            ..CreateRunRequest::default()
        })
        .expect("seed run");

    let conv_store = spark_storage::ConversationStore::open(&settings.data_dir).expect("store");
    let repo = ConversationRepository::new(conv_store.clone());
    let expected_project = repo
        .project_paths(&project_path.to_string_lossy())
        .expect("normalize")
        .project_path;
    let conv_id =
        attractor_runtime::execution_conversation_id("run-segment-live", "implement", 1, 0);

    let app = crate::owner::build_app_with_conversation_store(
        settings.clone(),
        conv_store.clone(),
        spark_workspace::WorkspaceConversationService::default_agent_turn_backend(&settings),
    )
    .expect("app");

    // 1. Existing run with no transcript rows yet returns 200 with an empty page
    //    carrying conversation_id and normalized project_path for live subscription.
    let empty_resp = request(
        app.clone(),
        "GET",
        "/attractor/pipelines/run-segment-live/executions/implement/1-0/transcript",
        None,
    )
    .await;
    assert_eq!(empty_resp.status(), StatusCode::OK);
    let empty_body = json_body(empty_resp).await;
    assert_eq!(empty_body["run_id"], "run-segment-live");
    assert_eq!(empty_body["node_id"], "implement");
    assert_eq!(empty_body["stage_index"], 1);
    assert_eq!(empty_body["attempt"], 0);
    assert_eq!(empty_body["project_path"], expected_project);
    assert_eq!(empty_body["conversation_id"], conv_id);
    assert_eq!(empty_body["rows"], json!([]));

    // 2. Once written to SQLite, the route returns the conversation page with rows.
    let rev = repo
        .start_execution_transcript(&conv_id, &expected_project, "Implement feature", json!({}))
        .expect("start transcript");
    let mut exec = spark_storage::conversation::ExecutionState::new(
        repo.clone(),
        &conv_id,
        &expected_project,
        "response",
        None,
    );
    exec.set_base_revision(rev);
    exec.ingest(
        serde_json::from_value(json!({
            "kind": "content_completed",
            "channel": "assistant",
            "phase": "final_answer",
            "message": "Streamed answer.",
            "source": {"app_turn_id": "t1", "item_id": "final-response"},
        }))
        .unwrap(),
    )
    .expect("ingest");
    exec.settle(spark_storage::conversation::ExecutionOutcome::Returned {
        final_text: Some("Streamed answer.".to_string()),
        token_usage: None,
        token_usage_breakdown: None,
        app_thread_id: None,
        app_turn_id: None,
        thread_resume_failure: None,
        continued_question: None,
    })
    .expect("settle");

    let filled_resp = request(
        app.clone(),
        "GET",
        "/attractor/pipelines/run-segment-live/executions/implement/1-0/transcript",
        None,
    )
    .await;
    assert_eq!(filled_resp.status(), StatusCode::OK);
    let filled_body = json_body(filled_resp).await;
    assert_eq!(filled_body["run_id"], "run-segment-live");
    assert_eq!(filled_body["node_id"], "implement");
    assert_eq!(filled_body["stage_index"], 1);
    assert_eq!(filled_body["attempt"], 0);
    assert_eq!(filled_body["project_path"], expected_project);
    assert_eq!(filled_body["conversation_id"], conv_id);
    let rows = filled_body["rows"].as_array().expect("rows");
    assert!(rows.iter().any(|row| row["kind"] == "turn"
        && row["id"] == "prompt"
        && row["payload"]["content"] == "Implement feature"));
    assert!(rows
        .iter()
        .any(|row| row["kind"] == "segment" && row["payload"]["content"] == "Streamed answer."));

    // 3. 404 for unknown pipeline, malformed <stage>-<attempt>, retired /events,
    //    and missing run.json.
    for path in [
        "/attractor/pipelines/unknown-run/executions/implement/1-0/transcript",
        "/attractor/pipelines/run-segment-live/executions/implement/not-an-id/transcript",
        "/attractor/pipelines/run-segment-live/executions/implement/1-0-extra/transcript",
        "/attractor/pipelines/run-segment-live/executions/implement/1-0/events",
    ] {
        let resp = request(app.clone(), "GET", path, None).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{path}");
    }
    let conn = rusqlite::Connection::open(
        paths
            .db_home
            .join(spark_storage::conversation::STATE_DATABASE_FILE_NAME),
    )
    .expect("open state db");
    conn.execute("DELETE FROM runs WHERE run_id = 'run-segment-live'", [])
        .expect("delete run row");
    drop(conn);
    let missing_record = request(
        app.clone(),
        "GET",
        "/attractor/pipelines/run-segment-live/executions/implement/1-0/transcript",
        None,
    )
    .await;
    assert_eq!(missing_record.status(), StatusCode::NOT_FOUND);
    drop(app);
}

struct SlowStreamingCodergenBackend;

impl spark_agent_adapter::CodergenBackend for SlowStreamingCodergenBackend {
    fn run(
        &mut self,
        request: spark_agent_adapter::CodergenBackendRequest,
    ) -> Result<spark_agent_adapter::CodergenBackendOutput, spark_agent_adapter::CodergenError>
    {
        spark_agent_adapter::CodergenBackend::run_with_event_sink(self, request, None)
    }

    fn run_with_event_sink(
        &mut self,
        _request: spark_agent_adapter::CodergenBackendRequest,
        event_sink: Option<spark_agent_adapter::CodergenEventSink>,
    ) -> Result<spark_agent_adapter::CodergenBackendOutput, spark_agent_adapter::CodergenError>
    {
        let streamed = spark_agent_adapter::CodergenStreamEvent::TurnEvent(
            serde_json::from_value(json!({
                "kind": "content_completed",
                "channel": "assistant",
                "content_delta": "Mid-node text",
                "message": "Mid-node text",
                "source": {"backend": "codex_app_server"},
            }))
            .expect("turn stream event"),
        );
        if let Some(sink) = &event_sink {
            sink(streamed.clone());
        }
        // Keep the node running long enough for the live layer to publish
        // the streamed event while execution is still inside this node.
        std::thread::sleep(Duration::from_millis(900));
        Ok(spark_agent_adapter::CodergenBackendOutput {
            response: spark_agent_adapter::CodergenBackendResponse::Text(
                "{\"decision\":\"done\"}".to_string(),
            ),
            events: vec![streamed],
            usage: None,
            resume_metadata: Default::default(),
        })
    }
}

#[tokio::test]
async fn live_route_streams_codergen_segments_while_the_node_executes() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project");
    let project_path_text = project_path.to_string_lossy().to_string();

    let factory: attractor_api::RuntimeHandlerRunnerFactory = Arc::new(|| {
        attractor_runtime::RuntimeHandlerRunner::new()
            .with_codergen_backend_factory(|| Box::new(SlowStreamingCodergenBackend))
    });
    let app =
        crate::owner::build_app_with_runtime_handler_runner_factory(settings.clone(), factory)
            .expect("app");

    // Detached launch returns at prepare time; the codergen node then holds
    // for ~900ms, leaving a wide window to subscribe and observe mid-node.
    let launched = request(
        app.clone(),
        "POST",
        "/attractor/pipelines",
        Some(json!({
            "flow_name": crate::install_flow(&settings, json!({
                "schema_version": "2",
                "id": "mid_node",
                "title": "Mid Node",
                "nodes": {
                    "start": {"kind": "start", "config": {"kind": "start"}, "routes": {"next": {"to": "work", "description": "Enter the first workflow step."}}},
                    "work": {
                        "kind": "agent_task",
                        "config": {"kind": "agent_task", "prompt": "stream"},
                        "contracts": {"response": "decision_envelope"},
                        "routes": {"done": {"to": "done", "description": "The streamed work is complete."}}
                    },
                    "done": {"kind": "exit", "config": {"kind": "exit", "result": {"name": "completed", "outcome": "success"}}}
                }
            })),
            "working_directory": project_path_text,
            "run_id": "run-mid-node",
            "model": "compat-model"
        })),
    )
    .await;
    assert_eq!(launched.status(), StatusCode::OK);

    // Fetch the transcript route to obtain the deterministic conversation_id
    // and normalized project_path, then follow it on the unified conversation
    // SSE channel.
    let transcript_resp = request(
        app.clone(),
        "GET",
        "/attractor/pipelines/run-mid-node/executions/work/1-0/transcript",
        None,
    )
    .await;
    assert_eq!(transcript_resp.status(), StatusCode::OK);
    let transcript_page = json_body(transcript_resp).await;
    let conv_id = transcript_page["conversation_id"]
        .as_str()
        .expect("conversation_id")
        .to_string();
    let normalized_project = transcript_page["project_path"]
        .as_str()
        .expect("project_path")
        .to_string();

    let live = request(
        app.clone(),
        "GET",
        &format!(
            "/workspace/api/live/events?conversation_id={}&conversation_project_path={}",
            url_encode(&conv_id),
            url_encode(&normalized_project),
        ),
        None,
    )
    .await;
    assert_eq!(live.status(), StatusCode::OK);
    let mut stream = live.into_body().into_data_stream();

    // The streamed segment must arrive while the codergen node is still
    // executing (the backend holds the node open for ~900ms after sinking).
    let store = RunStore::for_settings(&settings);
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        assert!(
            std::time::Instant::now() < deadline,
            "never received a mid-node conversation segment row",
        );
        let frame = next_sse_chunk(&mut stream).await;
        if frame.starts_with(": keepalive") {
            continue;
        }
        let envelope = sse_data_json(&frame);
        if !matches!(
            envelope["type"].as_str(),
            Some("conversation.window" | "conversation.changes")
        ) {
            continue;
        }
        let Some(segment_row) = envelope["payload"]["rows"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|row| row["kind"] == "segment" && row["payload"]["content"] == "Mid-node text")
        else {
            continue;
        };
        assert_eq!(envelope["resource"]["kind"], "conversation");
        assert_eq!(envelope["resource"]["id"], conv_id);
        assert_eq!(segment_row["payload"]["status"], "complete");
        // Proof of mid-node delivery: the run record on disk is still running
        // and the stage has not completed.
        let bundle = store
            .read_run_bundle("run-mid-node")
            .expect("bundle")
            .expect("run exists");
        assert_eq!(bundle.record.expect("record").status, "running");
        assert!(
            !bundle.raw_events.iter().any(|event| {
                event.event_type == "StageCompleted"
                    && event
                        .payload
                        .get("node_id")
                        .and_then(|value| value.as_str())
                        == Some("work")
            }),
            "segment must arrive before the codergen stage completes",
        );
        break;
    }
    drop(app);
}

#[tokio::test]
async fn settings_only_stream_receives_conversation_resource_changes() {
    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).unwrap();
    seed_conversation(&settings, &project_path, "settings-live");
    let app = crate::store_app_default(settings);
    let conversation = json_body(
        request(
            app.clone(),
            "GET",
            &format!(
                "/workspace/api/conversations/settings-live?project_path={}",
                url_encode(&project_path.to_string_lossy())
            ),
            None,
        )
        .await,
    )
    .await;
    let response = request(
        app.clone(),
        "GET",
        "/workspace/api/live/events?include_settings=true",
        None,
    )
    .await;
    let mut stream = response.into_body().into_data_stream();
    assert_eq!(next_sse_chunk(&mut stream).await, ": keepalive\n\n");
    for (path, payload, section) in [(
        "/workspace/api/conversations/settings-live/settings",
        json!({"project_path":project_path, "expected_revision":rows_of(&conversation, "conversation")[0]["settings"]["models"]["revision"], "model_settings":{"provider":"claude-code", "model":"claude-sonnet"}}),
        "models",
    )] {
        let saved = request(app.clone(), "PUT", path, Some(payload)).await;
        assert_eq!(saved.status(), StatusCode::OK, "{}", json_body(saved).await);
        let event = sse_data_json(&next_sse_chunk(&mut stream).await);
        assert_eq!(event["type"], "settings.changed");
        assert_eq!(event["resource"]["kind"], "settings");
        assert_eq!(event["payload"]["section"], section);
        assert!(!event["payload"]["revision"].is_null());
    }
}

/// One conversation's full committed state, for assertions only.
fn stored_snapshot(settings: &SparkSettings, conversation_id: &str) -> Value {
    ConversationRepository::new(crate::shared_store(&settings.data_dir))
        .read_snapshot(conversation_id, None)
        .expect("read")
        .expect("stored conversation")
}

/// The live payloads of one row kind that conversation envelopes carry:
/// rows of windows, change batches and summary snapshots.
fn carried(envelopes: &[Value], kind: &str) -> Vec<Value> {
    envelopes
        .iter()
        .filter(|envelope| {
            matches!(
                envelope["type"].as_str(),
                Some(
                    "conversation.window"
                        | "conversation.changes"
                        | "conversations.snapshot"
                        | "conversations.changes"
                )
            )
        })
        .flat_map(|envelope| {
            envelope["payload"]["rows"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .filter(|row| row["kind"] == kind && row["deleted"] == false)
        .map(|row| row["payload"].clone())
        .collect()
}

/// A Page's conversation row revision.
fn page_revision(page: &Value) -> i64 {
    page["rows"]
        .as_array()
        .expect("rows")
        .iter()
        .find(|row| row["kind"] == "conversation")
        .and_then(|row| row["revision"].as_str())
        .expect("conversation row")
        .parse()
        .expect("decimal revision")
}

/// The payloads of one row kind in a Batch (an acceptance's `changes`).
fn rows_of(batch: &Value, kind: &str) -> Vec<Value> {
    batch["rows"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| row["kind"] == kind && row["deleted"] == false)
        .map(|row| row["payload"].clone())
        .collect()
}

/// The artifact payloads of one collection that conversation envelopes carry.
fn carried_artifacts(envelopes: &[Value], collection: &str) -> Vec<Value> {
    envelopes
        .iter()
        .flat_map(|envelope| {
            envelope["payload"]["rows"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .filter(|row| row["kind"] == "artifact" && row["collection"] == collection)
        .map(|row| row["payload"].clone())
        .collect()
}

/// The next data envelope, skipping keepalives.
async fn next_envelope(stream: &mut axum::body::BodyDataStream) -> Value {
    // Keepalives alone must not let a quiet feed wait forever.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(180);
    loop {
        assert!(tokio::time::Instant::now() < deadline, "no live envelope");
        let chunk = next_sse_chunk(stream).await;
        if !chunk.starts_with(':') {
            return sse_data_json(&chunk);
        }
    }
}

/// The next envelope of `event_type`, skipping others and keepalives.
async fn next_of_type(stream: &mut axum::body::BodyDataStream, event_type: &str) -> Value {
    loop {
        let envelope = next_envelope(stream).await;
        if envelope["type"] == event_type {
            return envelope;
        }
    }
}

/// A conversation envelope's decimal-string watermark.
fn watermark(envelope: &Value) -> u64 {
    envelope["payload"]["watermark"]
        .as_str()
        .expect("watermark")
        .parse()
        .expect("decimal watermark")
}

/// The live route for one conversation, with an optional catch-up cursor.
fn conversation_live_uri(
    conversation_id: &str,
    project_path: &Path,
    cursor: Option<(&str, u64)>,
) -> String {
    let mut uri = format!(
        "/workspace/api/live/events?conversation_id={conversation_id}&conversation_project_path={}",
        url_encode(&project_path.to_string_lossy())
    );
    if let Some((generation, revision)) = cursor {
        uri.push_str(&format!(
            "&conversation_generation={generation}&conversation_revision={revision}"
        ));
    }
    uri
}

/// The store's generation and current watermark.
fn store_cursor(settings: &SparkSettings) -> (String, u64) {
    let store = crate::shared_store(&settings.data_dir);
    let database = store.database();
    let watermark = database.read(|read| Ok(read.watermark())).unwrap();
    (database.generation().to_string(), watermark as u64)
}

/// Queues one user message in a conversation, returning its revision.
fn append_turn(
    settings: &SparkSettings,
    project_path: &Path,
    conversation_id: &str,
    id: &str,
) -> u64 {
    let repository = ConversationRepository::new(crate::shared_store(&settings.data_dir));
    let settings_revision = repository
        .read_head(conversation_id, None)
        .expect("read")
        .map_or(0, |head| head["settings_revision"].as_i64().unwrap());
    let (commit, accepted) = repository
        .accept_message(
            conversation_id,
            &project_path.to_string_lossy(),
            MessageInput {
                admission: Admission::Send,
                user_turn_id: id.to_string(),
                content: id.to_string(),
                attachments: None,
                client_request_sha256: None,
                expected_settings_revision: settings_revision,
                settings: Default::default(),
                held: true,
                assistant_turn_id: format!("{id}-reply"),
                execution_settings: json!({}),
            },
        )
        .expect("append turn");
    assert_eq!(accepted, Accepted::Queued);
    commit.expect("commit").revision as u64
}

/// The live route for summary rows, optionally filtered and with a cursor.
fn summaries_live_uri(project_path: Option<&Path>, cursor: Option<(&str, u64)>) -> String {
    let mut uri = "/workspace/api/live/events?include_conversations=true".to_string();
    if let Some(project_path) = project_path {
        uri.push_str(&format!(
            "&conversations_project_path={}",
            url_encode(&project_path.to_string_lossy())
        ));
    }
    if let Some((generation, revision)) = cursor {
        uri.push_str(&format!(
            "&conversations_generation={generation}&conversations_revision={revision}"
        ));
    }
    uri
}

/// Rows of one id across envelopes, tombstones included.
fn rows_with_id(envelopes: &[Value], id: &str) -> Vec<Value> {
    envelopes
        .iter()
        .flat_map(|envelope| {
            envelope["payload"]["rows"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .filter(|row| row["id"] == id)
        .collect()
}

/// A commit racing the subscription's initial read reaches the browser
/// exactly once: in the window when it committed first, otherwise as a
/// change after the window's watermark. Same for a summary scope.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn initial_windows_and_snapshots_hand_off_to_catch_up_without_gaps_or_duplicates() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project");
    seed_conversation(&settings, &project_path, "conversation-handoff");
    let app = crate::store_app_default(settings.clone());
    let store = crate::shared_store(&settings.data_dir);
    for (uri, raced_id) in [
        (
            conversation_live_uri("conversation-handoff", &project_path, None),
            "turn-raced",
        ),
        (
            summaries_live_uri(Some(&project_path), None),
            "conversation-raced",
        ),
    ] {
        let (held_tx, held_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let holder = std::thread::spawn({
            let store = store.clone();
            move || {
                store
                    .database()
                    .read(|_| {
                        held_tx.send(()).unwrap();
                        release_rx.recv().unwrap();
                        Ok(())
                    })
                    .unwrap();
            }
        });
        held_rx.recv().unwrap();
        // The subscriber registers, then blocks reading its initial state;
        // the commit blocks on the same database.
        let live = tokio::spawn({
            let app = app.clone();
            async move { request(app, "GET", &uri, None).await }
        });
        let committer = std::thread::spawn({
            let (settings, project_path) = (settings.clone(), project_path.clone());
            let raced_id = raced_id.to_string();
            move || {
                std::thread::sleep(Duration::from_millis(100));
                if raced_id.starts_with("turn") {
                    append_turn(&settings, &project_path, "conversation-handoff", &raced_id);
                } else {
                    seed_conversation(&settings, &project_path, &raced_id);
                }
            }
        });
        tokio::time::sleep(Duration::from_millis(300)).await;
        release_tx.send(()).unwrap();
        holder.join().unwrap();
        committer.join().unwrap();
        let mut stream = live.await.unwrap().into_body().into_data_stream();
        let mut envelopes = vec![next_envelope(&mut stream).await];
        // A marker commit after the race bounds what the stream may still send.
        let marker = append_turn(
            &settings,
            &project_path,
            "conversation-handoff",
            &format!("marker-{raced_id}"),
        );
        loop {
            let reached = envelopes.last().map(watermark).unwrap_or(0);
            if reached >= marker {
                break;
            }
            envelopes.push(next_envelope(&mut stream).await);
        }
        assert_eq!(
            rows_with_id(&envelopes, raced_id).len(),
            1,
            "{envelopes:#?}"
        );
    }
}

/// A client that was away catches up from its cursor with every row that
/// changed meanwhile, tombstones included, and a deleted conversation
/// answers an old cursor with its tombstone.
#[tokio::test]
async fn disconnected_clients_catch_up_with_changed_rows_and_tombstones() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project");
    seed_conversation(&settings, &project_path, "conversation-away");
    let app = crate::store_app_default(settings.clone());
    let (generation, away_at) = store_cursor(&settings);
    let window = {
        let live = request(
            app.clone(),
            "GET",
            &conversation_live_uri("conversation-away", &project_path, None),
            None,
        )
        .await;
        let mut stream = live.into_body().into_data_stream();
        next_envelope(&mut stream).await
    };
    assert_eq!(watermark(&window), away_at);

    // While away: a new turn, and the seeded segment removed.
    append_turn(
        &settings,
        &project_path,
        "conversation-away",
        "turn-while-away",
    );
    crate::conversation_seed::write_rows(
        &crate::shared_store(&settings.data_dir),
        |tx, revision| {
            tx.execute(
                "UPDATE segments SET deleted = 1, revision = ?1 \
                 WHERE conversation_id = 'conversation-away' AND segment_id = 'segment-live'",
                [revision],
            )?;
            tx.execute(
                "UPDATE conversations SET revision = ?1 WHERE id = 'conversation-away'",
                [revision],
            )
        },
    );
    let back = request(
        app.clone(),
        "GET",
        &conversation_live_uri(
            "conversation-away",
            &project_path,
            Some((&generation, away_at)),
        ),
        None,
    )
    .await;
    let mut stream = back.into_body().into_data_stream();
    let caught_up = next_envelope(&mut stream).await;
    assert_eq!(caught_up["type"], "conversation.changes");
    assert_eq!(caught_up["payload"]["from_revision"], away_at.to_string());
    let rows = caught_up["payload"]["rows"].as_array().unwrap();
    assert!(rows
        .iter()
        .any(|row| row["id"] == "turn-while-away" && row["deleted"] == false));
    let tombstone = rows
        .iter()
        .find(|row| row["id"] == "segment-live")
        .expect("tombstone");
    assert_eq!(tombstone["deleted"], true);
    assert_eq!(tombstone["payload"], Value::Null);
    assert_eq!(tombstone["turn_id"], "turn-live");
    // Unchanged history is not resent.
    assert!(rows.iter().all(|row| row["id"] != "turn-live"));
    let tombstone_revision: u64 = tombstone["revision"].as_str().unwrap().parse().unwrap();
    assert!(tombstone_revision > away_at && tombstone_revision <= watermark(&caught_up));

    // Deleted: an old cursor still gets the conversation's tombstone, in
    // both its own scope and the summary scope; a fresh open is not found.
    let deleted = request(
        app.clone(),
        "DELETE",
        &format!(
            "/workspace/api/conversations/conversation-away?project_path={}",
            url_encode(&project_path.to_string_lossy())
        ),
        None,
    )
    .await;
    assert_eq!(deleted.status(), StatusCode::OK);
    for uri in [
        conversation_live_uri(
            "conversation-away",
            &project_path,
            Some((&generation, away_at)),
        ),
        summaries_live_uri(Some(&project_path), Some((&generation, away_at))),
    ] {
        let live = request(app.clone(), "GET", &uri, None).await;
        let mut stream = live.into_body().into_data_stream();
        let envelope = next_envelope(&mut stream).await;
        let conversation = rows_with_id(std::slice::from_ref(&envelope), "conversation-away");
        assert_eq!(conversation.len(), 1, "{envelope}");
        assert_eq!(conversation[0]["kind"], "conversation");
        assert_eq!(conversation[0]["deleted"], true);
    }
    let reopened = request(
        app,
        "GET",
        &format!(
            "/workspace/api/conversations/conversation-away?project_path={}",
            url_encode(&project_path.to_string_lossy())
        ),
        None,
    )
    .await;
    assert_eq!(reopened.status(), StatusCode::NOT_FOUND);
}

/// Notifications are wakeups, not truth: a commit whose notice never
/// arrives still reaches the subscriber, at its next heartbeat.
#[tokio::test(start_paused = true)]
async fn a_commit_without_a_notice_arrives_at_the_next_heartbeat() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project");
    seed_conversation(&settings, &project_path, "conversation-quiet");
    let app = crate::store_app_default(settings.clone());
    let (generation, high) = store_cursor(&settings);
    let live = request(
        app,
        "GET",
        &conversation_live_uri(
            "conversation-quiet",
            &project_path,
            Some((&generation, high)),
        ),
        None,
    )
    .await;
    let mut stream = live.into_body().into_data_stream();
    assert_eq!(
        next_envelope(&mut stream).await["payload"]["rows"],
        json!([])
    );
    // Committed behind the store's back: no notice is published.
    let revision = crate::conversation_seed::write_rows(
        &crate::shared_store(&settings.data_dir),
        |tx, revision| {
            tx.execute(
                "UPDATE conversations SET revision = ?1 WHERE id = 'conversation-quiet'",
                [revision],
            )?;
            Ok(revision)
        },
    );
    let arrived = next_envelope(&mut stream).await;
    assert_eq!(arrived["type"], "conversation.changes");
    assert_eq!(watermark(&arrived), revision as u64);
    assert_eq!(
        rows_with_id(std::slice::from_ref(&arrived), "conversation-quiet")[0]["revision"],
        revision.to_string()
    );
}

/// A filtered stream advances over revisions of conversations it does not
/// follow: gaps are valid, and only its own rows arrive.
#[tokio::test]
async fn filtered_streams_advance_over_other_scopes_revisions() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_a = temp.path().join("project-a");
    let project_b = temp.path().join("project-b");
    fs::create_dir_all(&project_a).expect("project");
    fs::create_dir_all(&project_b).expect("project");
    seed_conversation(&settings, &project_a, "conversation-a");
    seed_conversation(&settings, &project_b, "conversation-b");
    let app = crate::store_app_default(settings.clone());
    let (generation, high) = store_cursor(&settings);
    let mut conversation_stream = request(
        app.clone(),
        "GET",
        &conversation_live_uri("conversation-a", &project_a, Some((&generation, high))),
        None,
    )
    .await
    .into_body()
    .into_data_stream();
    let mut summary_stream = request(
        app.clone(),
        "GET",
        &summaries_live_uri(Some(&project_a), Some((&generation, high))),
        None,
    )
    .await
    .into_body()
    .into_data_stream();
    assert_eq!(
        next_envelope(&mut conversation_stream).await["payload"]["rows"],
        json!([])
    );
    assert_eq!(
        next_envelope(&mut summary_stream).await["payload"]["rows"],
        json!([])
    );

    let other = append_turn(&settings, &project_b, "conversation-b", "turn-b");
    let own = append_turn(&settings, &project_a, "conversation-a", "turn-a");
    assert!(own > other && other > high);
    for (stream, kinds) in [
        (&mut conversation_stream, vec!["conversation", "turn"]),
        (&mut summary_stream, vec!["conversation"]),
    ] {
        let batch = next_envelope(stream).await;
        assert_eq!(batch["payload"]["from_revision"], high.to_string());
        assert_eq!(watermark(&batch), own);
        let rows = batch["payload"]["rows"].as_array().unwrap();
        assert!(rows
            .iter()
            .all(|row| row["conversation_id"] == "conversation-a"
                && row["revision"] == own.to_string()));
        let mut seen: Vec<&str> = rows
            .iter()
            .map(|row| row["kind"].as_str().unwrap())
            .collect();
        seen.sort();
        assert_eq!(seen, kinds);
    }
}

/// Summary snapshots: complete membership of one project or all, empty
/// lists included, at one watermark.
#[tokio::test]
async fn summary_snapshots_list_empty_one_and_every_project() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_a = temp.path().join("project-a");
    let project_b = temp.path().join("project-b");
    let project_empty = temp.path().join("project-empty");
    for project in [&project_a, &project_b, &project_empty] {
        fs::create_dir_all(project).expect("project");
    }
    seed_conversation(&settings, &project_a, "conversation-a");
    seed_conversation(&settings, &project_b, "conversation-b");
    let app = crate::store_app_default(settings.clone());
    let (_, high) = store_cursor(&settings);
    let listed = |envelope: &Value| {
        let mut ids: Vec<String> = envelope["payload"]["rows"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["payload"]["standing_role"].is_null())
            .map(|row| row["id"].as_str().unwrap().to_string())
            .collect();
        ids.sort();
        ids
    };
    for (filter, expected) in [
        (Some(&project_empty), vec![]),
        (Some(&project_a), vec!["conversation-a".to_string()]),
        (
            None,
            vec!["conversation-a".to_string(), "conversation-b".to_string()],
        ),
    ] {
        let mut stream = request(
            app.clone(),
            "GET",
            &summaries_live_uri(filter.map(|path| path.as_path()), None),
            None,
        )
        .await
        .into_body()
        .into_data_stream();
        let snapshot = next_envelope(&mut stream).await;
        assert_eq!(snapshot["type"], "conversations.snapshot");
        assert_eq!(watermark(&snapshot), high);
        assert_eq!(listed(&snapshot), expected);
        // The HTTP list is the same SummarySnapshot.
        let uri = match filter {
            Some(path) => format!(
                "/workspace/api/projects/conversations?project_path={}",
                url_encode(&path.to_string_lossy())
            ),
            None => "/workspace/api/projects/conversations".to_string(),
        };
        let http = json_body(request(app.clone(), "GET", &uri, None).await).await;
        assert_eq!(http["watermark"], snapshot["payload"]["watermark"]);
        assert_eq!(listed(&json!({"payload": http})), expected);
    }
}

/// A summary catch-up over the limits resets, and the cursorless
/// reconnect gets a complete snapshot, which no limit caps.
#[tokio::test]
async fn summary_catch_up_over_the_limit_resets_to_a_cursorless_snapshot() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project");
    seed_conversation(&settings, &project_path, "conversation-first");
    let app = crate::store_app_default(settings.clone());
    let (generation, high) = store_cursor(&settings);
    let project = registered_path(&settings, &project_path);
    let count = spark_storage::conversation::CATCH_UP_MAX_ROWS + 1;
    crate::conversation_seed::write_rows(
        &crate::shared_store(&settings.data_dir),
        |tx, revision| {
            for index in 0..count {
                let id = format!("bulk-{index:04}");
                tx.execute(
                    "INSERT INTO conversations (id, project_path, handle, created_at, \
                     updated_at, revision, title, preview, running, needs_attention, \
                     launched_run_ids, metadata) VALUES (?1, ?2, ?1, '2026-01-01T00:00:00Z', \
                     '2026-01-01T00:00:00Z', ?3, 'Bulk', '', 0, 0, '[]', ?4)",
                    rusqlite::params![
                        id,
                        project,
                        revision,
                        json!({"revision": 1, "conversation_id": id}).to_string(),
                    ],
                )?;
            }
            Ok(())
        },
    );
    let mut stream = request(
        app.clone(),
        "GET",
        &summaries_live_uri(Some(&project_path), Some((&generation, high))),
        None,
    )
    .await
    .into_body()
    .into_data_stream();
    let reset = next_envelope(&mut stream).await;
    assert_eq!(reset["type"], "conversations.reset");
    assert_eq!(reset["payload"]["code"], "resync_required");
    assert_eq!(reset["payload"]["reason"], "catchup_limit");
    let mut stream = request(
        app,
        "GET",
        &summaries_live_uri(Some(&project_path), None),
        None,
    )
    .await
    .into_body()
    .into_data_stream();
    let snapshot = next_envelope(&mut stream).await;
    assert_eq!(snapshot["type"], "conversations.snapshot");
    let rows = snapshot["payload"]["rows"].as_array().unwrap();
    assert!(
        rows.iter()
            .filter(|row| row["id"].as_str().unwrap().starts_with("bulk-"))
            .count()
            == count
    );
    assert!(rows.iter().any(|row| row["id"] == "conversation-first"));
}

/// Deleting a conversation removes it from its own project's summary scope
/// only; another project's filtered scope never hears of it.
#[tokio::test]
async fn deletions_reach_only_the_affected_summary_membership() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_a = temp.path().join("project-a");
    let project_b = temp.path().join("project-b");
    fs::create_dir_all(&project_a).expect("project");
    fs::create_dir_all(&project_b).expect("project");
    seed_conversation(&settings, &project_a, "conversation-a");
    seed_conversation(&settings, &project_b, "conversation-b");
    let app = crate::store_app_default(settings.clone());
    let mut stream_a = request(
        app.clone(),
        "GET",
        &summaries_live_uri(Some(&project_a), None),
        None,
    )
    .await
    .into_body()
    .into_data_stream();
    let mut stream_b = request(
        app.clone(),
        "GET",
        &summaries_live_uri(Some(&project_b), None),
        None,
    )
    .await
    .into_body()
    .into_data_stream();
    assert_eq!(
        next_envelope(&mut stream_a).await["type"],
        "conversations.snapshot"
    );
    assert_eq!(
        next_envelope(&mut stream_b).await["type"],
        "conversations.snapshot"
    );
    let deleted = request(
        app.clone(),
        "DELETE",
        &format!(
            "/workspace/api/conversations/conversation-a?project_path={}",
            url_encode(&project_a.to_string_lossy())
        ),
        None,
    )
    .await;
    assert_eq!(deleted.status(), StatusCode::OK);
    let removal = next_envelope(&mut stream_a).await;
    let rows = removal["payload"]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (rows[0]["id"].as_str(), rows[0]["deleted"].as_bool()),
        (Some("conversation-a"), Some(true))
    );
    // Project B's next batch is its own change, without A's tombstone.
    let marker = append_turn(&settings, &project_b, "conversation-b", "turn-marker");
    let next = next_envelope(&mut stream_b).await;
    assert_eq!(watermark(&next), marker);
    assert!(rows_with_id(std::slice::from_ref(&next), "conversation-a").is_empty());
    assert_eq!(
        rows_with_id(std::slice::from_ref(&next), "conversation-b").len(),
        1
    );
}

/// The compat SSE fixtures document the conversation envelopes the server
/// sends: same types, resources and payload and row fields.
#[tokio::test]
async fn conversation_sse_fixtures_match_the_live_route() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project");
    seed_conversation(&settings, &project_path, "conversation-compat");
    let app = crate::store_app_default(settings.clone());
    let (generation, _) = store_cursor(&settings);
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../test-fixtures/compat/sse");
    let keys = |value: &Value| {
        let mut keys: Vec<String> = value
            .as_object()
            .map(|object| object.keys().cloned().collect())
            .unwrap_or_default();
        keys.sort();
        keys
    };
    for (name, uri) in [
        (
            "live-conversation-snapshot.json",
            conversation_live_uri("conversation-compat", &project_path, None),
        ),
        (
            "live-conversation-replay.json",
            conversation_live_uri("conversation-compat", &project_path, Some((&generation, 0))),
        ),
        (
            "live-conversation-resync-unavailable.json",
            conversation_live_uri(
                "missing-conversation",
                &project_path,
                Some(("previous-generation", 0)),
            ),
        ),
    ] {
        let fixture: Value =
            serde_json::from_str(&fs::read_to_string(fixtures.join(name)).unwrap()).unwrap();
        let expected = &fixture["frames"][0]["data"];
        assert_eq!(
            serde_json::from_str::<Value>(fixture["frames"][0]["data_text"].as_str().unwrap())
                .unwrap(),
            *expected,
            "{name}"
        );
        let mut stream = request(app.clone(), "GET", &uri, None)
            .await
            .into_body()
            .into_data_stream();
        let actual = next_envelope(&mut stream).await;
        assert_eq!(actual["type"], expected["type"], "{name}");
        assert_eq!(
            actual["resource"]["kind"], expected["resource"]["kind"],
            "{name}"
        );
        assert_eq!(actual["cursor"], expected["cursor"], "{name}");
        assert_eq!(
            keys(&actual["payload"]),
            keys(&expected["payload"]),
            "{name}"
        );
        for (actual_row, expected_row) in actual["payload"]["rows"]
            .as_array()
            .into_iter()
            .flatten()
            .zip(expected["payload"]["rows"].as_array().into_iter().flatten())
        {
            assert_eq!(keys(actual_row), keys(expected_row), "{name}");
            assert_eq!(
                keys(&actual_row["payload"]),
                keys(&expected_row["payload"]),
                "{name}"
            );
        }
    }
}

/// A project's registered path, as the store records it.
fn registered_path(settings: &SparkSettings, project_path: &Path) -> String {
    spark_storage::ProjectRegistry::new(&settings.data_dir)
        .project_paths(&project_path.to_string_lossy())
        .unwrap()
        .project_path
}

async fn assert_no_live_frame(stream: &mut axum::body::BodyDataStream) {
    let next = tokio::time::timeout(Duration::from_millis(75), stream.next()).await;
    assert!(next.is_err(), "unexpected live frame: {next:?}");
}

fn assert_projects_changed(envelope: &Value) {
    assert_eq!(
        envelope,
        &json!({
            "type": "projects.changed",
            "project_path": null,
            "resource": { "kind": "projects", "id": null },
            "cursor": null,
            "payload": {}
        })
    );
}

#[tokio::test]
async fn live_projects_invalidation_covers_register_state_updates_and_delete() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_a = temp.path().join("project-a");
    fs::create_dir_all(&project_a).expect("project a");

    let app = crate::store_app_default(settings.clone());

    let mut projects_stream = request(
        app.clone(),
        "GET",
        "/workspace/api/live/events?include_projects=true",
        None,
    )
    .await
    .into_body()
    .into_data_stream();
    assert_eq!(
        next_sse_chunk(&mut projects_stream).await,
        ": keepalive\n\n"
    );

    let mut settings_stream = request(
        app.clone(),
        "GET",
        "/workspace/api/live/events?include_settings=true",
        None,
    )
    .await
    .into_body()
    .into_data_stream();
    assert_eq!(
        next_sse_chunk(&mut settings_stream).await,
        ": keepalive\n\n"
    );

    let mut excluded_stream = request(
        app.clone(),
        "GET",
        "/workspace/api/live/events?include_projects=false",
        None,
    )
    .await
    .into_body()
    .into_data_stream();
    assert_eq!(
        next_sse_chunk(&mut excluded_stream).await,
        ": keepalive\n\n"
    );

    // 1. Registering a project emits projects.changed, not settings.changed,
    //    and is hidden when include_projects is omitted or false.
    let registered = request(
        app.clone(),
        "POST",
        "/workspace/api/projects/register",
        Some(json!({ "project_path": project_a })),
    )
    .await;
    assert_eq!(registered.status(), StatusCode::OK);
    let registered_a = json_body(registered).await;
    let path_a = registered_a["project_path"].as_str().expect("project_path");
    assert_projects_changed(&next_envelope(&mut projects_stream).await);
    assert_no_live_frame(&mut settings_stream).await;
    assert_no_live_frame(&mut excluded_stream).await;

    // 2. Per-tab state updates (last_accessed_at, active_conversation_id) do NOT fire.
    let tab_only = request(
        app.clone(),
        "PATCH",
        "/workspace/api/projects/state",
        Some(json!({
            "project_path": path_a,
            "last_accessed_at": "2026-12-03T10:00:00Z",
            "active_conversation_id": "chat-tab-1"
        })),
    )
    .await;
    assert_eq!(tab_only.status(), StatusCode::OK);
    assert_no_live_frame(&mut projects_stream).await;
    assert_no_live_frame(&mut settings_stream).await;

    // 3. Shared metadata update (is_favorite) emits projects.changed, not settings.changed.
    let favorited = request(
        app.clone(),
        "PATCH",
        "/workspace/api/projects/state",
        Some(json!({
            "project_path": path_a,
            "is_favorite": true
        })),
    )
    .await;
    assert_eq!(favorited.status(), StatusCode::OK);
    assert_projects_changed(&next_envelope(&mut projects_stream).await);
    assert_no_live_frame(&mut settings_stream).await;
    assert_no_live_frame(&mut excluded_stream).await;

    // 4. Deleting a project emits projects.changed, not settings.changed.
    let deleted = request(
        app.clone(),
        "DELETE",
        &format!(
            "/workspace/api/projects?project_path={}",
            url_encode(path_a)
        ),
        None,
    )
    .await;
    assert_eq!(deleted.status(), StatusCode::OK);
    assert_projects_changed(&next_envelope(&mut projects_stream).await);
    assert_no_live_frame(&mut settings_stream).await;
    assert_no_live_frame(&mut excluded_stream).await;
}

#[tokio::test]
async fn live_projects_invalidation_covers_implicit_auto_registration_only_when_inserted() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_conv = temp.path().join("auto-conv");
    let project_att = temp.path().join("auto-att");
    let project_mission = temp.path().join("auto-mission");
    let project_role = temp.path().join("auto-role");
    for dir in [&project_conv, &project_att, &project_mission, &project_role] {
        fs::create_dir_all(dir).expect("project dir");
    }

    let app = crate::store_app_default(settings.clone());
    let store = crate::shared_store(&settings.data_dir);
    let repository = ConversationRepository::new(store.clone());

    let mut projects_stream = request(
        app.clone(),
        "GET",
        "/workspace/api/live/events?include_projects=true",
        None,
    )
    .await
    .into_body()
    .into_data_stream();
    assert_eq!(
        next_sse_chunk(&mut projects_stream).await,
        ": keepalive\n\n"
    );

    let mut settings_stream = request(
        app.clone(),
        "GET",
        "/workspace/api/live/events?include_settings=true",
        None,
    )
    .await
    .into_body()
    .into_data_stream();
    assert_eq!(
        next_sse_chunk(&mut settings_stream).await,
        ": keepalive\n\n"
    );

    // Implicit auto-registration via creating a conversation on an unregistered path.
    repository
        .touch_conversation("chat-auto-1", &project_conv.to_string_lossy())
        .expect("touch first conversation");
    assert_projects_changed(&next_envelope(&mut projects_stream).await);

    // Touching another conversation on the now-registered path does NOT fire again.
    repository
        .touch_conversation("chat-auto-2", &project_conv.to_string_lossy())
        .expect("touch second conversation");
    assert_no_live_frame(&mut projects_stream).await;

    // Implicit auto-registration via uploading a draft attachment on an unregistered path.
    repository
        .create_attachment(
            "chat-att-1",
            &project_att.to_string_lossy(),
            "note.txt",
            b"hello",
        )
        .expect("upload first attachment");
    assert_projects_changed(&next_envelope(&mut projects_stream).await);

    // Uploading another attachment on the now-registered path does NOT fire again.
    repository
        .create_attachment(
            "chat-att-2",
            &project_att.to_string_lossy(),
            "note2.txt",
            b"world",
        )
        .expect("upload second attachment");
    assert_no_live_frame(&mut projects_stream).await;

    // Implicit auto-registration via creating a mission on an unregistered path.
    let mission_uri = format!(
        "/workspace/api/missions?project_path={}",
        url_encode(&project_mission.to_string_lossy())
    );
    let created_mission = request(
        app.clone(),
        "POST",
        &mission_uri,
        Some(json!({ "actor": "human", "fields": { "title": "First mission" } })),
    )
    .await;
    assert_eq!(created_mission.status(), StatusCode::OK);
    assert_projects_changed(&next_envelope(&mut projects_stream).await);

    // Creating a second mission on the now-registered path does NOT fire again.
    let second_mission = request(
        app.clone(),
        "POST",
        &mission_uri,
        Some(json!({ "actor": "human", "fields": { "title": "Second mission" } })),
    )
    .await;
    assert_eq!(second_mission.status(), StatusCode::OK);
    assert_no_live_frame(&mut projects_stream).await;

    // Implicit auto-registration via store.ensure_project_paths (shared by roles/missions).
    store
        .ensure_project_paths(&project_role.to_string_lossy())
        .expect("ensure role project");
    assert_projects_changed(&next_envelope(&mut projects_stream).await);

    // Calling ensure_project_paths on an already-registered project does NOT fire again.
    store
        .ensure_project_paths(&project_role.to_string_lossy())
        .expect("re-ensure role project");
    assert_no_live_frame(&mut projects_stream).await;

    // None of the implicit auto-registrations emitted settings.changed.
    assert_no_live_frame(&mut settings_stream).await;
}

#[tokio::test]
async fn live_projects_lagged_subscriber_receives_resync_required() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let app = crate::store_app_default(settings.clone());
    let store = crate::shared_store(&settings.data_dir);

    let mut projects_stream = request(
        app.clone(),
        "GET",
        "/workspace/api/live/events?include_projects=true",
        None,
    )
    .await
    .into_body()
    .into_data_stream();
    assert_eq!(
        next_sse_chunk(&mut projects_stream).await,
        ": keepalive\n\n"
    );

    // Overflow the subscriber queue (capacity 256) without reading.
    for _ in 0..300 {
        store.notify_projects_changed();
    }

    let resync = next_envelope(&mut projects_stream).await;
    assert_eq!(resync["type"], "resync_required");
    assert_eq!(resync["project_path"], Value::Null);
    assert_eq!(
        resync["resource"],
        json!({ "kind": "projects", "id": null })
    );
    assert_eq!(resync["cursor"], Value::Null);
    assert!(
        resync["reason"]
            .as_str()
            .is_some_and(|reason| !reason.is_empty()),
        "{resync}"
    );

    // Without include_projects, lagged_resync_envelopes omits projects.
    let without_projects =
        spark_workspace::live::validate_live_query(spark_workspace::live::RawLiveQuery {
            include_settings: Some("true".into()),
            ..Default::default()
        })
        .expect("valid query");
    let resyncs = spark_workspace::live::lagged_resync_envelopes(&without_projects);
    assert!(resyncs
        .iter()
        .all(|envelope| envelope.resource.kind != "projects"));
}

#[tokio::test]
async fn live_route_run_scope_returns_404_and_catches_up_bursts_and_lag_without_spurious_resync() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project");
    let app = crate::store_app_default(settings.clone());
    let conv_store = crate::shared_store(&settings.data_dir);

    // Unknown run_id returns HTTP 404 "Unknown pipeline" before streaming begins.
    let missing = request(
        app.clone(),
        "GET",
        "/workspace/api/live/events?run_id=run-does-not-exist",
        None,
    )
    .await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    assert_eq!(json_body(missing).await["detail"], "Unknown pipeline");

    let run_store = RunStore::for_settings(&settings);
    let mut record = RunRecord::new("run-burst", project_path.to_string_lossy().into_owned());
    record.flow_name = "ops/burst".to_string();
    record.status = "running".to_string();
    let paths = run_store
        .create_run(CreateRunRequest {
            record,
            ..Default::default()
        })
        .expect("create run");
    let initial_seq = run_store
        .latest_event("run-burst")
        .expect("latest")
        .and_then(|event| event.sequence)
        .expect("initial seq");

    let response = request(
        app.clone(),
        "GET",
        &format!(
            "/workspace/api/live/events?run_id=run-burst&run_sequence={initial_seq}&include_runs_overview=true&include_workflow_log=true&include_projects=true"
        ),
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let mut stream = response.into_body().into_data_stream();

    // Drain initial runs_overview and workflow_log frames before the burst.
    let mut saw_initial_upsert = false;
    let mut saw_initial_milestone = false;
    while !(saw_initial_upsert && saw_initial_milestone) {
        let env = next_envelope(&mut stream).await;
        if env["type"] == "run.upsert" && env["payload"]["run"]["run_id"] == "run-burst" {
            saw_initial_upsert = true;
        } else if env["type"] == "workflow_log.entry"
            && env["payload"]["id"] == "run-burst:run_started"
        {
            saw_initial_milestone = true;
        }
    }

    // Trigger unrelated queue overflow (> 256 project change notifications) while
    // writing a burst of 300 journal events + a root human_gate + completion.
    for _ in 0..300 {
        conv_store.notify_projects_changed();
    }
    const BURST_LOGS: usize = 300;
    for index in 0..BURST_LOGS {
        let mut event = RawRuntimeEvent::new("Log", "run-burst");
        event
            .payload
            .insert("msg".to_string(), json!(format!("burst-{index}")));
        run_store.append_event(&paths, event).expect("append burst");
    }
    let mut gate = RawRuntimeEvent::new("human_gate", "run-burst");
    gate.payload
        .insert("question_id".to_string(), json!("q-burst"));
    gate.payload.insert("node_id".to_string(), json!("approve"));
    gate.payload
        .insert("source_scope".to_string(), json!("root"));
    run_store.append_event(&paths, gate).expect("append gate");
    run_store
        .update_run_record("run-burst", |record| {
            record.status = "completed".to_string();
        })
        .expect("complete run");

    let expected_last_seq = initial_seq as i64 + BURST_LOGS as i64 + 1;
    let mut received_run_seqs = Vec::new();
    let mut saw_projects_resync = false;
    let mut saw_waiting_milestone = false;
    let mut saw_completed_milestone = false;
    let mut saw_completed_upsert = false;

    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    while received_run_seqs.last().copied() != Some(expected_last_seq)
        || !saw_projects_resync
        || !saw_waiting_milestone
        || !saw_completed_milestone
        || !saw_completed_upsert
    {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out: last_seq={:?}/{expected_last_seq} projects_resync={saw_projects_resync} waiting_ms={saw_waiting_milestone} completed_ms={saw_completed_milestone} completed_upsert={saw_completed_upsert}",
            received_run_seqs.last()
        );
        let frame = next_sse_chunk(&mut stream).await;
        if frame.starts_with(": keepalive") {
            continue;
        }
        let env = sse_data_json(&frame);
        match env["type"].as_str() {
            Some("resync_required") => {
                let kind = env["resource"]["kind"].as_str().unwrap_or_default();
                assert_eq!(
                    kind, "projects",
                    "SQLite-backed run/overview/workflow_log scopes must never emit spurious resync_required on queue lag: {env}"
                );
                saw_projects_resync = true;
            }
            Some("run.journal_entry" | "run.question_pending" | "run.question_answered") => {
                let seq = env["cursor"]["value"].as_i64().expect("run_sequence");
                received_run_seqs.push(seq);
            }
            Some("workflow_log.entry") => match env["payload"]["id"].as_str() {
                Some("run-burst:waiting:q-burst") => saw_waiting_milestone = true,
                Some("run-burst:run_completed") => saw_completed_milestone = true,
                _ => {}
            },
            Some("run.upsert")
                if env["payload"]["run"]["run_id"] == "run-burst"
                    && env["payload"]["run"]["status"] == "completed" =>
            {
                saw_completed_upsert = true;
            }
            _ => {}
        }
    }
    let expected_seqs: Vec<i64> = ((initial_seq as i64 + 1)..=expected_last_seq).collect();
    assert_eq!(
        received_run_seqs, expected_seqs,
        "burst writes must catch up contiguously without drops or duplicates"
    );
}

#[tokio::test]
async fn live_route_runs_overview_catches_up_live_usage_and_cross_workdir_child_rollups() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_a = temp.path().join("project-a");
    let worktree_b = temp.path().join("worktree-b");
    fs::create_dir_all(&project_a).expect("project a");
    fs::create_dir_all(&worktree_b).expect("worktree b");
    let app = crate::store_app_default(settings.clone());

    let run_store = RunStore::for_settings(&settings);
    let mut parent = RunRecord::new("parent-cross", project_a.to_string_lossy().into_owned());
    parent.model = "gpt-5".to_string();
    parent.status = "running".to_string();
    let parent_paths = run_store
        .create_run(CreateRunRequest {
            record: parent,
            ..Default::default()
        })
        .expect("create parent");

    // Child runs in a completely different project_path and working_directory.
    let mut child = RunRecord::new("child-cross", worktree_b.to_string_lossy().into_owned());
    child.project_path = worktree_b.to_string_lossy().into_owned();
    child.parent_run_id = Some("parent-cross".to_string());
    child.root_run_id = Some("parent-cross".to_string());
    child.model = "gpt-5".to_string();
    child.status = "running".to_string();
    let child_paths = run_store
        .create_run(CreateRunRequest {
            record: child,
            ..Default::default()
        })
        .expect("create child");

    // Subscribe to project_a ONLY.
    let response = request(
        app.clone(),
        "GET",
        &format!(
            "/workspace/api/live/events?include_runs_overview=true&runs_project_path={}",
            url_encode(&project_a.to_string_lossy())
        ),
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let mut stream = response.into_body().into_data_stream();
    let initial = next_envelope(&mut stream).await;
    assert_eq!(initial["type"], "run.upsert");
    assert_eq!(initial["payload"]["run"]["run_id"], "parent-cross");
    assert_eq!(initial["payload"]["run"]["token_usage"], Value::Null);

    // Appending a CodergenAdapter event on the child in worktree_b must bump the
    // parent's revision, wake the project_a subscriber, and emit rolled-up usage
    // without mutating parent's persisted record_json.
    let mut usage_event = RawRuntimeEvent::new("CodergenAdapter", "child-cross");
    usage_event.payload.insert("node_id".into(), json!("work"));
    usage_event.payload.insert(
        "adapter_event_type".into(),
        json!("codex_app_server_session_event"),
    );
    usage_event.payload.insert(
        "payload".into(),
        json!({"model": "gpt-5", "token_usage": {"input_tokens": 80, "output_tokens": 20}}),
    );
    run_store
        .append_event(&child_paths, usage_event)
        .expect("append child usage");

    let live_update = next_envelope(&mut stream).await;
    assert_eq!(live_update["type"], "run.upsert");
    assert_eq!(live_update["payload"]["run"]["run_id"], "parent-cross");
    assert_eq!(live_update["payload"]["run"]["token_usage"], json!(100));
    assert_eq!(
        run_store
            .read_run_record(&parent_paths)
            .expect("parent record")
            .expect("record")
            .token_usage,
        None,
        "live usage overlay must not mutate persisted record_json"
    );

    // Completing child and parent persists subtree_usage_json; wiping run_events
    // still serves the rolled-up parent total on a fresh snapshot.
    run_store
        .update_run_record("child-cross", |r| r.status = "completed".into())
        .expect("complete child");
    run_store
        .update_run_record("parent-cross", |r| r.status = "completed".into())
        .expect("complete parent");
    let conn = rusqlite::Connection::open(
        settings
            .data_dir
            .join(spark_storage::conversation::STATE_DATABASE_FILE_NAME),
    )
    .expect("open sqlite");
    conn.execute("DELETE FROM run_events", [])
        .expect("wipe run_events");
    drop(conn);

    let after_resp = request(
        app.clone(),
        "GET",
        &format!(
            "/workspace/api/live/events?include_runs_overview=true&runs_project_path={}",
            url_encode(&project_a.to_string_lossy())
        ),
        None,
    )
    .await;
    let mut after_stream = after_resp.into_body().into_data_stream();
    let stopped_snapshot = next_envelope(&mut after_stream).await;
    assert_eq!(stopped_snapshot["payload"]["run"]["run_id"], "parent-cross");
    assert_eq!(
        stopped_snapshot["payload"]["run"]["token_usage"],
        json!(100)
    );
}

#[tokio::test]
async fn run_side_effects_delivers_inbox_transitions_without_deadlock_or_lock_leak() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project");
    let project_text = project_path.to_string_lossy().into_owned();

    // Open the ConversationStore directly so dropping both `store` and `app`
    // must release server.lock (proving RunSideEffectTask holds no strong Arc).
    let store = spark_storage::ConversationStore::open(&settings.data_dir).expect("open store");
    let app = crate::owner::build_app_with_conversation_store(
        settings.clone(),
        store.clone(),
        Arc::new(StaticAgentTurnBackend::from_output(AgentTurnOutput {
            final_assistant_text: Some("ok".into()),
            ..Default::default()
        })),
    )
    .expect("build app");

    // Create a mission so we can observe MissionStatus::NeedsYou clearing on external answer.
    let mission_resp = request(
        app.clone(),
        "POST",
        &format!(
            "/workspace/api/missions?project_path={}",
            url_encode(&project_text)
        ),
        Some(json!({ "actor": "human", "fields": { "title": "Side-effect mission" } })),
    )
    .await;
    assert_eq!(mission_resp.status(), StatusCode::OK);
    let mission = json_body(mission_resp).await;
    let mission_id = mission["id"].as_str().expect("mission id").to_string();
    let owner_conv_id = mission["conversation_id"]
        .as_str()
        .expect("mission conversation id")
        .to_string();
    let started_mission = request(
        app.clone(),
        "POST",
        &format!(
            "/workspace/api/missions/{mission_id}/start?project_path={}",
            url_encode(&project_text)
        ),
        None,
    )
    .await;
    assert_eq!(started_mission.status(), StatusCode::OK);

    ConversationRepository::new(store.clone())
        .register_inbox_run(&owner_conv_id, "run-owned-root", "ops/owned", "Owned run")
        .expect("register inbox run");
    let run_store = RunStore::for_settings(&settings);
    let mut root = RunRecord::new("run-owned-root", project_text.clone());
    root.flow_name = "ops/owned".into();
    root.status = "running".into();
    root.launch_context = Some(std::collections::BTreeMap::from([(
        "context.spark_owner".to_string(),
        json!({ "conversation_id": owner_conv_id }),
    )]));
    let root_paths = run_store
        .create_run(CreateRunRequest {
            record: root,
            ..Default::default()
        })
        .expect("create owned root");

    let mut child = RunRecord::new("run-owned-child", project_text.clone());
    child.parent_run_id = Some("run-owned-root".into());
    child.root_run_id = Some("run-owned-root".into());
    child.status = "waiting".into();
    let child_paths = run_store
        .create_run(CreateRunRequest {
            record: child,
            ..Default::default()
        })
        .expect("create child");

    let inbox_run_status = |data_dir: &std::path::Path, run_id: &str| -> Option<String> {
        let conn = rusqlite::Connection::open(
            data_dir.join(spark_storage::conversation::STATE_DATABASE_FILE_NAME),
        )
        .ok()?;
        conn.query_row(
            "SELECT status FROM inbox_runs WHERE run_id = ?1",
            [run_id],
            |row| row.get(0),
        )
        .ok()
    };
    let wait_status = |expected: &str| {
        let data_dir = settings.data_dir.clone();
        let expected = expected.to_string();
        async move {
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            loop {
                if inbox_run_status(&data_dir, "run-owned-root").as_deref() == Some(&expected) {
                    return;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "expected inbox_runs.status == {expected:?}, got {:?}",
                    inbox_run_status(&data_dir, "run-owned-root")
                );
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }
    };

    // 1. Child human_gate wakes RunSideEffectTask -> inbox_runs.status = "waiting" & mission NeedsYou.
    let mut child_gate = RawRuntimeEvent::new("human_gate", "run-owned-child");
    child_gate
        .payload
        .insert("question_id".into(), json!("q-child-1"));
    child_gate.payload.insert("node_id".into(), json!("gate"));
    child_gate
        .payload
        .insert("prompt".into(), json!("Approve child step?"));
    run_store
        .append_event(&child_paths, child_gate)
        .expect("append child gate");
    wait_status("waiting").await;

    let mission_url = format!(
        "/workspace/api/missions/{mission_id}?project_path={}",
        url_encode(&project_text)
    );
    let wait_mission_status = |expected: &str| {
        let app = app.clone();
        let mission_url = mission_url.clone();
        let expected = expected.to_string();
        async move {
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            loop {
                let body = json_body(request(app.clone(), "GET", &mission_url, None).await).await;
                if body["status"].as_str() == Some(&expected) {
                    return;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "expected mission status == {expected:?}, got {}",
                    body["status"]
                );
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }
    };
    wait_mission_status("needs_you").await;

    // 2. External answer on child gate transitions inbox_runs back to "running", clearing NeedsYou.
    let mut completed_interview = attractor_runtime::interview_completed_event(
        "run-owned-child",
        "gate",
        "Approve child step?",
        "approve",
        "user",
    );
    completed_interview
        .payload
        .insert("question_id".into(), json!("q-child-1"));
    run_store
        .append_event(&child_paths, completed_interview)
        .expect("answer child gate");
    run_store
        .transition_wait_status(&child_paths, false)
        .expect("resume child");
    wait_status("running").await;
    wait_mission_status("running").await;

    // 3. Recovery wait transitions inbox_runs.status to "waiting".
    run_store
        .update_run_record("run-owned-root", |r| {
            r.status = "waiting".into();
            r.outcome_reason_code = Some("recovery_decision_required".into());
        })
        .expect("recovery wait");
    wait_status("waiting").await;

    // 4. Paused transition -> "paused", then resume -> "running".
    run_store
        .update_run_record("run-owned-root", |r| {
            r.status = "paused".into();
            r.outcome_reason_code = None;
        })
        .expect("pause run");
    wait_status("paused").await;
    run_store
        .update_run_record("run-owned-root", |r| {
            r.status = "running".into();
        })
        .expect("resume paused run");
    wait_status("running").await;

    // 5. Completing while result.state == "pending" defers delivery until write_result lands.
    run_store
        .update_run_record("run-owned-root", |r| {
            r.status = "completed".into();
        })
        .expect("complete root");
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_ne!(
        inbox_run_status(&settings.data_dir, "run-owned-root").as_deref(),
        Some("completed"),
        "inbox delivery must wait while result.state == pending"
    );
    run_store
        .write_result(
            &root_paths,
            &attractor_core::RunResult::unavailable("run-owned-root", "completed"),
        )
        .expect("write ready result");
    wait_status("completed").await;

    // 6. Wait for the completion inbox turn to settle, then drop `store` and
    //    `app` and verify RunSideEffectTask released server.lock cleanly.
    wait_mission_status("needs_you").await;
    drop(store);
    drop(app);
    let reopen_deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        match spark_storage::ConversationStore::open(&settings.data_dir) {
            Ok(_) => break,
            Err(error) if std::time::Instant::now() < reopen_deadline => {
                let _ = error;
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Err(error) => {
                panic!(
                    "dropping HttpAppState must not leak server.lock via RunSideEffectTask: {error:?}"
                );
            }
        }
    }
}

#[tokio::test]
async fn startup_recovery_delivers_terminal_triggers_and_inbox_without_dropping_notices() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project");
    let project_text = project_path.to_string_lossy().into_owned();
    write_flow(&settings, "ops/on-failure");

    // Seed project, owning chat, flow_event trigger watching ops/interrupted failure,
    // and an interrupted root run (missing flow snapshot so recovery fails it).
    {
        let store = spark_storage::ConversationStore::open(&settings.data_dir).expect("open store");
        let repo = ConversationRepository::new(store.clone());
        repo.touch_conversation("chat-startup-owner", &project_text)
            .expect("touch owner chat");
        let trigger_service = WorkspaceTriggerService::new(settings.clone(), store.clone());
        trigger_service
            .create_trigger(TriggerCreateRequest {
                project_path: project_text.clone(),
                name: "On interrupted failure".into(),
                enabled: true,
                source_type: "flow_event".into(),
                source: json!({
                    "flow_name": "ops/interrupted",
                    "statuses": ["failed"]
                })
                .as_object()
                .cloned()
                .expect("source object"),
                action: json!({
                    "flow_name": "ops/on-failure",
                    "static_context": {}
                })
                .as_object()
                .cloned()
                .expect("action object"),
            })
            .expect("create flow_event trigger");

        let run_store = RunStore::for_settings(&settings);
        let mut interrupted = RunRecord::new("run-startup-crash", project_text.clone());
        interrupted.flow_name = "ops/interrupted".into();
        interrupted.status = "running".into();
        interrupted.launch_context = Some(std::collections::BTreeMap::from([(
            "context.spark_owner".to_string(),
            json!({ "conversation_id": "chat-startup-owner" }),
        )]));
        run_store
            .create_run(CreateRunRequest {
                record: interrupted,
                ..Default::default()
            })
            .expect("seed interrupted run");
    }

    // Booting the app installs inbox runtime + RunSideEffectTask + CommitListener
    // BEFORE recover_interrupted_runs(), so the recovery failure must fire the
    // flow_event trigger, deliver the inbox event, and write the run_failed milestone.
    let app = crate::owner::build_app_with_agent_turn_backend(
        settings.clone(),
        Arc::new(StaticAgentTurnBackend::from_output(AgentTurnOutput {
            final_assistant_text: Some("ok".into()),
            ..Default::default()
        })),
    )
    .expect("boot app");

    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        let milestones =
            spark_workspace::read_workflow_log_tail(&settings, 50).expect("milestones");
        let saw_failed_milestone = milestones
            .iter()
            .any(|entry| entry.id == "run-startup-crash:run_failed");
        let triggered_run = RunStore::for_settings(&settings)
            .list_run_records()
            .expect("runs")
            .iter()
            .any(|record| record.flow_name == "ops/on-failure");
        let inbox_failed = {
            let conn = rusqlite::Connection::open(
                settings
                    .data_dir
                    .join(spark_storage::conversation::STATE_DATABASE_FILE_NAME),
            )
            .expect("open db");
            conn.query_row(
                "SELECT status FROM inbox_runs WHERE run_id = 'run-startup-crash'",
                [],
                |row| row.get::<_, String>(0),
            )
            .ok()
            .as_deref()
                == Some("failed")
        };
        if saw_failed_milestone && triggered_run && inbox_failed {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "startup recovery missed side effects: failed_milestone={saw_failed_milestone} triggered_run={triggered_run} inbox_failed={inbox_failed}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    drop(app);
    let reopen_deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        match spark_storage::ConversationStore::open(&settings.data_dir) {
            Ok(_) => break,
            Err(_) if std::time::Instant::now() < reopen_deadline => {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Err(error) => {
                panic!("server.lock must be released on drop after startup recovery: {error:?}");
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_route_synthesizes_segment_text_for_late_join_from_accumulated_segment_deltas() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project");
    let project = project_path.to_string_lossy().to_string();
    let conversation_id = "conversation-late-join-delta";
    seed_conversation(&settings, &project_path, conversation_id);

    let final_answer = content_completed(
        TurnStreamChannel::Assistant,
        "Part 1 Part 2 Part 3",
        "app-turn-late",
        "final-answer",
    );
    let (open_gate, gate) = std::sync::mpsc::channel();
    let app = crate::store_app(
        settings.clone(),
        Arc::new(GatedStreamingBackend {
            before: vec![
                content_delta("Part 1 ", "app-turn-late", "final-answer"),
                content_delta("Part 2", "app-turn-late", "final-answer"),
            ],
            after: vec![
                content_delta(" Part 3", "app-turn-late", "final-answer"),
                final_answer.clone(),
            ],
            output: AgentTurnOutput {
                events: vec![final_answer],
                final_assistant_text: Some("Part 1 Part 2 Part 3".to_string()),
                ..AgentTurnOutput::default()
            },
            gate: std::sync::Mutex::new(gate),
        }),
    );

    let (generation, high) = store_cursor(&settings);
    let live_one = request(
        app.clone(),
        "GET",
        &conversation_live_uri(conversation_id, &project_path, Some((&generation, high))),
        None,
    )
    .await;
    let mut stream_one = live_one.into_body().into_data_stream();
    assert_eq!(
        next_envelope(&mut stream_one).await["payload"]["rows"],
        json!([])
    );

    let posted = request(
        app.clone(),
        "POST",
        &format!("/workspace/api/conversations/{conversation_id}/turns"),
        Some(json!({"project_path": project, "message": "Stream in parts."})),
    )
    .await;
    assert_eq!(posted.status(), StatusCode::OK);

    // First subscriber receives incremental segment_delta frames.
    let mut saw_part2_seq = None;
    while saw_part2_seq.is_none() {
        let envelope = next_envelope(&mut stream_one).await;
        if envelope["type"] == "conversation.stream_delta"
            && envelope["payload"]["delta_kind"] == "segment_delta"
            && envelope["payload"]["delta"] == "Part 2"
        {
            saw_part2_seq = envelope["payload"]["stream_sequence"].as_u64();
        }
    }
    let part2_seq = saw_part2_seq.unwrap();

    // Late-join subscriber receives a synthesized segment_text frame with the
    // full accumulated text so far, then receives subsequent live segment_delta.
    let late = request(
        app.clone(),
        "GET",
        &conversation_live_uri(conversation_id, &project_path, None),
        None,
    )
    .await;
    let mut late_stream = late.into_body().into_data_stream();
    let window = next_envelope(&mut late_stream).await;
    assert_eq!(window["type"], "conversation.window");
    let replay = next_envelope(&mut late_stream).await;
    assert_eq!(replay["type"], "conversation.stream_delta");
    assert_eq!(replay["payload"]["delta_kind"], "segment_text");
    assert_eq!(replay["payload"]["text"], "Part 1 Part 2");
    assert_eq!(replay["payload"]["stream_sequence"], part2_seq);

    open_gate.send(()).expect("open gate");
    let mut saw_part3 = false;
    while !saw_part3 {
        let envelope = next_envelope(&mut late_stream).await;
        if envelope["type"] == "conversation.stream_delta"
            && envelope["payload"]["delta_kind"] == "segment_delta"
            && envelope["payload"]["delta"] == " Part 3"
        {
            assert_eq!(envelope["payload"]["prev_stream_sequence"], part2_seq);
            saw_part3 = true;
        }
    }
}

#[tokio::test]
async fn live_route_runs_overview_cursor_resumes_incrementally_and_falls_back_on_generation_mismatch(
) {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project");
    let project_str = project_path.to_string_lossy().to_string();

    let run_store = RunStore::for_settings(&settings);
    let seed_run = |run_id: &str, started_at: &str| {
        let paths = run_store.run_root(&project_str, run_id).expect("run root");
        run_store
            .write_run_record(
                &paths,
                &RunRecord {
                    run_id: run_id.to_string(),
                    flow_name: "ops/live".to_string(),
                    status: "completed".to_string(),
                    working_directory: project_str.clone(),
                    project_path: project_str.clone(),
                    started_at: started_at.to_string(),
                    ..Default::default()
                },
            )
            .expect("write run");
    };
    seed_run("run-hist-1", "2026-01-01T00:00:00Z");
    seed_run("run-hist-2", "2026-01-02T00:00:00Z");

    let app = crate::store_app_default(settings.clone());

    // Initial connect without cursor replays both runs and carries generation + watermark.
    let initial_response = request(
        app.clone(),
        "GET",
        &format!(
            "/workspace/api/live/events?include_runs_overview=true&runs_project_path={}",
            url_encode(&project_str)
        ),
        None,
    )
    .await;
    assert_eq!(initial_response.status(), StatusCode::OK);
    let mut initial_stream = initial_response.into_body().into_data_stream();
    let first = next_envelope(&mut initial_stream).await;
    let second = next_envelope(&mut initial_stream).await;
    assert_eq!(first["type"], "run.upsert");
    assert_eq!(second["type"], "run.upsert");
    let generation = first["payload"]["generation"]
        .as_str()
        .expect("runs_overview generation")
        .to_string();
    let watermark = first["payload"]["watermark"]
        .as_str()
        .expect("runs_overview watermark")
        .to_string();
    assert_eq!(first["cursor"]["kind"], "runs_overview_revision");
    assert_eq!(second["payload"]["generation"], generation);
    assert_eq!(second["payload"]["watermark"], watermark);

    // Reconnecting with the current cursor when nothing changed replays zero runs.
    let quiet_response = request(
        app.clone(),
        "GET",
        &format!(
            "/workspace/api/live/events?include_runs_overview=true&runs_project_path={}&runs_overview_generation={}&runs_overview_revision={}",
            url_encode(&project_str),
            url_encode(&generation),
            url_encode(&watermark),
        ),
        None,
    )
    .await;
    assert_eq!(quiet_response.status(), StatusCode::OK);
    let mut quiet_stream = quiet_response.into_body().into_data_stream();
    let first_chunk = tokio::time::timeout(Duration::from_secs(5), quiet_stream.next())
        .await
        .expect("keepalive chunk")
        .expect("stream item")
        .expect("bytes");
    assert_eq!(
        String::from_utf8(first_chunk.to_vec()).unwrap(),
        ": keepalive\n\n",
        "no runs should be replayed when cursor is already at watermark"
    );

    // Updating only run-hist-2 and reconnecting with the saved cursor returns ONLY run-hist-2.
    run_store
        .update_run_record("run-hist-2", |record| {
            record.title = Some("Updated title".to_string());
        })
        .expect("update run-hist-2");
    let incremental_response = request(
        app.clone(),
        "GET",
        &format!(
            "/workspace/api/live/events?include_runs_overview=true&runs_project_path={}&runs_overview_generation={}&runs_overview_revision={}",
            url_encode(&project_str),
            url_encode(&generation),
            url_encode(&watermark),
        ),
        None,
    )
    .await;
    assert_eq!(incremental_response.status(), StatusCode::OK);
    let mut incremental_stream = incremental_response.into_body().into_data_stream();
    let changed = next_envelope(&mut incremental_stream).await;
    assert_eq!(changed["type"], "run.upsert");
    assert_eq!(changed["payload"]["run"]["run_id"], "run-hist-2");
    assert_eq!(changed["payload"]["run"]["title"], "Updated title");
    assert!(
        tokio::time::timeout(Duration::from_millis(200), incremental_stream.next())
            .await
            .is_err(),
        "unchanged run-hist-1 must not be replayed"
    );

    // Reconnecting with a mismatched generation falls back to a full snapshot of both runs.
    let mismatch_response = request(
        app.clone(),
        "GET",
        &format!(
            "/workspace/api/live/events?include_runs_overview=true&runs_project_path={}&runs_overview_generation=stale-generation&runs_overview_revision={}",
            url_encode(&project_str),
            url_encode(&watermark),
        ),
        None,
    )
    .await;
    assert_eq!(mismatch_response.status(), StatusCode::OK);
    let mut mismatch_stream = mismatch_response.into_body().into_data_stream();
    let snap_a = next_envelope(&mut mismatch_stream).await;
    let snap_b = next_envelope(&mut mismatch_stream).await;
    let mut ids = vec![
        snap_a["payload"]["run"]["run_id"]
            .as_str()
            .unwrap()
            .to_string(),
        snap_b["payload"]["run"]["run_id"]
            .as_str()
            .unwrap()
            .to_string(),
    ];
    ids.sort();
    assert_eq!(ids, ["run-hist-1", "run-hist-2"]);
    assert_eq!(snap_a["payload"]["generation"], generation);
}
