use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use attractor_core::{CheckpointState, RunRecord};
use attractor_runtime::{CreateRunRequest, RunStore};
use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use spark_common::settings::SparkSettings;
use spark_http::build_app_with_rust_llm_client;
use spark_storage::{ConversationRepository, ProjectRegistry};
use tower::ServiceExt;
use unified_llm_adapter::{
    ActiveLlmProfile, AdapterError, Client, FinishReason, Message, ProviderAdapter,
    Request as LlmRequest, Response, StreamEvents, Usage,
};

#[tokio::test]
async fn run_routes_launch_retry_continue_and_preserve_route_validation() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    let other_path = temp.path().join("other");
    fs::create_dir_all(&project_path).expect("project dir");
    fs::create_dir_all(&other_path).expect("other dir");
    let flow_name = crate::install_flow(&settings, simple_flow());
    seed_conversation(
        &settings,
        project_path.to_str().expect("utf-8"),
        "conversation-http-run",
    );
    seed_failed_run(&settings, "run-failed", &project_path);
    seed_completed_run(&settings, "run-source", &project_path);
    let app = crate::store_app_default(settings.clone());

    let launched = request_json(
        app.clone(),
        "POST",
        "/workspace/api/runs/launch",
        Some(json!({
            "flow_name": flow_name,
            "summary": "Launch from route.",
            "conversation_handle": "amber-anchor",
            "project_path": project_path.to_string_lossy(),
            "goal": "Route launch",
            "backend": "legacy-extra-field"
        })),
    )
    .await;
    assert_eq!(launched.0, StatusCode::OK);
    assert_eq!(launched.1["ok"], true);
    assert_eq!(launched.1["conversation_id"], "conversation-http-run");
    assert!(launched.1["flow_launch_id"]
        .as_str()
        .expect("launch id")
        .starts_with("flow-launch-"));

    let missing_launch_field = request_json(
        app.clone(),
        "POST",
        "/workspace/api/runs/launch",
        Some(json!({
            "summary": "Missing the flow name.",
            "project_path": project_path.to_string_lossy()
        })),
    )
    .await;
    assert_eq!(missing_launch_field.0, StatusCode::BAD_REQUEST);
    assert!(missing_launch_field.1["detail"]
        .as_str()
        .expect("detail")
        .contains("missing field `flow_name`"));

    let invalid_dir = settings.bundled_dir().join("flows").join("ops/invalid");
    fs::create_dir_all(&invalid_dir).expect("invalid flow dir");
    fs::write(
        invalid_dir.join("flow.md"),
        "---\ntype: Flow\nid: broken\nnodes: [\n---\n",
    )
    .expect("invalid flow");
    let invalid_launch = request_json(
        app.clone(),
        "POST",
        "/workspace/api/runs/launch",
        Some(json!({
            "flow_name": "ops/invalid",
            "summary": "Launch invalid YAML.",
            "conversation_handle": "amber-anchor"
        })),
    )
    .await;
    assert_eq!(invalid_launch.0, StatusCode::INTERNAL_SERVER_ERROR);
    let invalid_launch_detail = invalid_launch.1["detail"].as_str().expect("detail");
    assert!(
        invalid_launch_detail.contains("Expected")
            || invalid_launch_detail.contains("parse")
            || invalid_launch_detail.contains("line")
    );

    let malformed_retry = request_raw(
        app.clone(),
        "POST",
        "/workspace/api/runs/run-failed/retry",
        "{",
    )
    .await;
    assert_eq!(malformed_retry.0, StatusCode::BAD_REQUEST);
    assert!(malformed_retry.1["detail"]
        .as_str()
        .expect("detail")
        .starts_with("Invalid request body: "));

    let retry_extra = request_json(
        app.clone(),
        "POST",
        "/workspace/api/runs/run-failed/retry",
        Some(json!({"conversation_handle": "amber-anchor", "extra": true})),
    )
    .await;
    assert_eq!(retry_extra.0, StatusCode::BAD_REQUEST);
    assert!(retry_extra.1["detail"]
        .as_str()
        .expect("detail")
        .contains("unknown field `extra`"));

    let retry = request_json(
        app.clone(),
        "POST",
        "/workspace/api/runs/run-failed/retry",
        Some(json!({"conversation_handle": "amber-anchor"})),
    )
    .await;
    assert_eq!(retry.0, StatusCode::OK);
    assert_eq!(retry.1["ok"], true);
    assert_eq!(retry.1["operation"], "retry");
    assert_eq!(retry.1["run_id"], "run-failed");

    let continue_extra = request_json(
        app.clone(),
        "POST",
        "/workspace/api/runs/run-source/continue",
        Some(json!({
            "start_node": "task",
            "flow_source_mode": "snapshot",
            "conversation_handle": "amber-anchor",
            "extra": true
        })),
    )
    .await;
    assert_eq!(continue_extra.0, StatusCode::BAD_REQUEST);
    assert!(continue_extra.1["detail"]
        .as_str()
        .expect("detail")
        .contains("unknown field `extra`"));

    let continue_missing_mode = request_json(
        app.clone(),
        "POST",
        "/workspace/api/runs/run-source/continue",
        Some(json!({
            "start_node": "task",
            "conversation_handle": "amber-anchor"
        })),
    )
    .await;
    assert_eq!(continue_missing_mode.0, StatusCode::BAD_REQUEST);
    assert!(continue_missing_mode.1["detail"]
        .as_str()
        .expect("detail")
        .contains("missing field `flow_source_mode`"));

    let mismatch = request_json(
        app.clone(),
        "POST",
        "/workspace/api/runs/run-source/continue",
        Some(json!({
            "start_node": "task",
            "flow_source_mode": "snapshot",
            "conversation_handle": "amber-anchor",
            "project_path": other_path.to_string_lossy()
        })),
    )
    .await;
    assert_eq!(mismatch.0, StatusCode::BAD_REQUEST);
    assert!(mismatch.1["detail"]
        .as_str()
        .expect("detail")
        .contains("does not match"));

    let continued = request_json(
        app.clone(),
        "POST",
        "/workspace/api/runs/run-source/continue",
        Some(json!({
            "start_node": "task",
            "flow_source_mode": "snapshot",
            "conversation_handle": "amber-anchor",
            "project_path": project_path.to_string_lossy(),
            "flow_name": "ignored"
        })),
    )
    .await;
    assert_eq!(continued.0, StatusCode::OK);
    assert_eq!(continued.1["ok"], true);
    assert_eq!(continued.1["operation"], "continue");
    assert_eq!(continued.1["continued_from_run_id"], "run-source");
    assert!(continued.1.get("flow_name").is_none());

    let snapshot = ConversationRepository::new(crate::shared_store(&settings.data_dir))
        .read_snapshot(
            "conversation-http-run",
            Some(project_path.to_str().expect("utf-8")),
        )
        .expect("read snapshot")
        .expect("snapshot");
    assert!(snapshot["run_recoveries"]
        .as_array()
        .expect("recoveries")
        .iter()
        .any(|entry| entry["operation"] == "retry"));
    assert!(snapshot["run_recoveries"]
        .as_array()
        .expect("recoveries")
        .iter()
        .any(|entry| entry["operation"] == "continue"));
    assert!(snapshot["flow_launches"]
        .as_array()
        .expect("launches")
        .iter()
        .any(|entry| entry["flow_name"] == flow_name.as_str() && entry["status"] == "launched"));
    assert!(!snapshot["flow_launches"]
        .as_array()
        .expect("launches")
        .iter()
        .any(|entry| entry["flow_name"] == "ops/invalid"));
}

#[tokio::test]
async fn run_launch_route_executes_codergen_through_injected_rust_llm_client() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project dir");
    let flow_name = crate::install_flow(&settings, simple_flow());
    let calls = Arc::new(Mutex::new(Vec::new()));
    let adapter: Arc<dyn ProviderAdapter> = Arc::new(RecordingAdapter::new(
        "openai_compatible",
        Arc::clone(&calls),
    ));
    let client = Client::new()
        .with_llm_profile_adapter(
            "frontier",
            ActiveLlmProfile::new("openai_compatible", Some("gpt-route-boundary".to_string())),
            adapter,
        )
        .expect("client");
    let app = build_app_with_rust_llm_client(settings, client).expect("app");

    let launched = request_json(
        app,
        "POST",
        "/workspace/api/runs/launch",
        Some(json!({
            "flow_name": flow_name,
            "summary": "Launch through the Rust adapter boundary.",
            "project_path": project_path.to_string_lossy(),
            "model": "gpt-route-boundary",
            "llm_provider": "openai_compatible",
            "llm_profile": "frontier",
            "reasoning_effort": "HIGH"
        })),
    )
    .await;

    assert_eq!(launched.0, StatusCode::OK);
    assert_eq!(launched.1["ok"], true);
    assert_eq!(launched.1["status"], "started");
    // The launch response returns at run start; the codergen invocation
    // happens on the detached execution thread.
    wait_for_codergen_calls(&calls, 1);
    let requests = calls.lock().expect("calls");
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.provider.as_deref(), Some("openai_compatible"));
    assert_eq!(request.model, "gpt-route-boundary");
    assert_eq!(request.messages.len(), 1);
    let prompt = request.messages[0].text();
    assert!(prompt.starts_with("Write a route note\n\nStructured response contract:"));
    assert!(prompt.contains("- \"done\": goes to \"done\". The route note is written."));
    assert_eq!(request.reasoning_effort.as_deref(), Some("high"));
    assert_eq!(request.metadata["spark.runtime.source"], json!("codergen"));
    assert_eq!(
        request.metadata["spark.runtime.provider"],
        json!("openai_compatible")
    );
    assert_eq!(
        request.metadata["spark.runtime.model"],
        json!("gpt-route-boundary")
    );
    assert_eq!(
        request.metadata["spark.runtime.llm_profile"],
        json!("frontier")
    );
    assert_eq!(
        request.metadata["spark.runtime.reasoning_effort"],
        json!("high")
    );
}

/// Only an admitted delegation fixes a run's ID; the public launch route
/// refuses one, even null.
#[tokio::test]
async fn public_run_launch_rejects_a_caller_chosen_run_id() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project dir");
    let flow_name = crate::install_flow(&settings, simple_flow());
    let app = crate::store_app_default(settings.clone());

    for run_id in [json!("run-chosen-by-caller"), Value::Null] {
        let launched = request_json(
            app.clone(),
            "POST",
            "/workspace/api/runs/launch",
            Some(json!({
                "flow_name": flow_name,
                "summary": "Launch under a chosen ID.",
                "project_path": project_path.to_string_lossy(),
                "run_id": run_id
            })),
        )
        .await;
        assert_eq!(
            launched,
            (
                StatusCode::BAD_REQUEST,
                json!({"detail": "run_id is not accepted here."})
            ),
            "{run_id}"
        );
    }

    let runs = request_json(app, "GET", "/attractor/runs", None).await;
    assert_eq!(runs.0, StatusCode::OK);
    assert_eq!(runs.1["runs"], json!([]));
    assert!(RunStore::for_settings(&settings)
        .read_run_meta("run-chosen-by-caller")
        .expect("read run")
        .is_none());
}

/// Launch, retry and continue take only a JSON object; any other JSON value
/// is refused before it reaches a run.
#[tokio::test]
async fn run_actions_reject_non_object_bodies_without_touching_runs() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project dir");
    crate::install_flow(&settings, simple_flow());
    seed_conversation(
        &settings,
        project_path.to_str().expect("utf-8"),
        "conversation-http-run",
    );
    seed_failed_run(&settings, "run-failed", &project_path);
    seed_completed_run(&settings, "run-source", &project_path);
    let app = crate::store_app_default(settings.clone());
    let runs_before = request_json(app.clone(), "GET", "/attractor/runs", None).await;
    assert_eq!(runs_before.0, StatusCode::OK);

    for path in [
        "/workspace/api/runs/launch",
        "/workspace/api/runs/run-failed/retry",
        "/workspace/api/runs/run-source/continue",
    ] {
        for body in ["[]", "null", "\"x\"", "7"] {
            let response = request_raw(app.clone(), "POST", path, body).await;
            assert_eq!(response.0, StatusCode::BAD_REQUEST, "{path} {body}");
            assert!(
                response.1["detail"]
                    .as_str()
                    .expect("detail")
                    .contains("expected a map"),
                "{path} {body}: {}",
                response.1
            );
        }
    }

    let runs_after = request_json(app, "GET", "/attractor/runs", None).await;
    assert_eq!(runs_after, runs_before);
    let store = RunStore::for_settings(&settings);
    for (run_id, status) in [("run-failed", "failed"), ("run-source", "completed")] {
        let run = store.read_run_meta(run_id).expect("read run").expect("run");
        assert_eq!(run.record.expect("record").status, status, "{run_id}");
    }
    let snapshot = ConversationRepository::new(crate::shared_store(&settings.data_dir))
        .read_snapshot(
            "conversation-http-run",
            Some(project_path.to_str().expect("utf-8")),
        )
        .expect("read snapshot")
        .expect("snapshot");
    for key in ["run_recoveries", "flow_launches"] {
        assert!(
            snapshot[key].as_array().is_none_or(Vec::is_empty),
            "{key}: {snapshot}"
        );
    }
}

/// Routes that parse a raw JSON body refuse one without a single JSON media
/// type before reading it. Bodyless actions and optional empty bodies need
/// no media type.
#[tokio::test]
async fn raw_json_routes_need_one_json_media_type() {
    let temp = tempfile::tempdir().expect("tempdir");
    let app = crate::store_app_default(settings(temp.path()));
    let mission_close = "/workspace/api/missions/mission-1/close?project_path=/missing";
    let routes = [
        ("POST", "/workspace/api/runs/launch"),
        ("POST", "/workspace/api/runs/run-1/retry"),
        ("POST", "/workspace/api/runs/run-1/continue"),
        ("POST", mission_close),
        ("POST", "/attractor/pipelines"),
        ("POST", "/attractor/preview"),
        ("POST", "/attractor/api/flows"),
        ("POST", "/attractor/pipelines/run-1/continue"),
        ("POST", "/attractor/pipelines/run-1/steer"),
        ("PATCH", "/attractor/pipelines/run-1/metadata"),
        ("POST", "/attractor/pipelines/run-1/questions/q-1/answer"),
    ];
    let content_types: &[&[&str]] = &[
        &[],
        &["text/plain"],
        &["application/x-www-form-urlencoded"],
        &["application/json", "application/json"],
        &["application/json, text/plain"],
    ];
    for (method, uri) in routes {
        for types in content_types {
            let mut builder = Request::builder().method(method).uri(uri);
            for content_type in *types {
                builder = builder.header("content-type", *content_type);
            }
            let request = builder.body(Body::from("{}")).expect("request");
            let response = app
                .clone()
                .oneshot(crate::local(request))
                .await
                .expect("response");
            let status = response.status();
            let bytes = to_bytes(response.into_body(), usize::MAX)
                .await
                .expect("body");
            assert_eq!(
                (
                    status,
                    serde_json::from_slice::<Value>(&bytes).expect("json")
                ),
                (
                    StatusCode::UNSUPPORTED_MEDIA_TYPE,
                    json!({"detail": "Expected Content-Type: application/json."})
                ),
                "{method} {uri} {types:?}"
            );
        }
    }

    // A JSON media type with a malformed body keeps the route's validation.
    let malformed = request_raw(app.clone(), "POST", "/workspace/api/runs/launch", "{").await;
    assert_eq!(malformed.0, StatusCode::BAD_REQUEST);
    for (method, uri) in [
        ("POST", "/attractor/pipelines/run-1/cancel"),
        ("POST", mission_close),
    ] {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .body(Body::empty())
            .expect("request");
        let status = app
            .clone()
            .oneshot(crate::local(request))
            .await
            .expect("response")
            .status();
        assert_ne!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{method} {uri}");
    }
}

/// Routes with a typed JSON body answer 415 without a JSON media type and
/// keep 400 for a malformed body sent as JSON.
#[tokio::test]
async fn typed_json_routes_need_a_json_media_type() {
    let temp = tempfile::tempdir().expect("tempdir");
    let app = crate::store_app_default(settings(temp.path()));
    for (method, uri) in [
        ("POST", "/workspace/api/projects/register"),
        ("PATCH", "/workspace/api/settings"),
        ("POST", "/workspace/api/settings/validate"),
        ("PATCH", "/attractor/api/llm-profiles"),
    ] {
        for content_type in [None, Some("text/plain")] {
            let mut builder = Request::builder().method(method).uri(uri);
            if let Some(content_type) = content_type {
                builder = builder.header("content-type", content_type);
            }
            let request = builder.body(Body::from("{}")).expect("request");
            let response = app
                .clone()
                .oneshot(crate::local(request))
                .await
                .expect("response");
            let status = response.status();
            let bytes = to_bytes(response.into_body(), usize::MAX)
                .await
                .expect("body");
            assert_eq!(
                (
                    status,
                    serde_json::from_slice::<Value>(&bytes).expect("json")
                ),
                (
                    StatusCode::UNSUPPORTED_MEDIA_TYPE,
                    json!({"detail": "Expected Content-Type: application/json."})
                ),
                "{method} {uri} {content_type:?}"
            );
        }
        let malformed = request_raw(app.clone(), method, uri, "{").await;
        assert_eq!(malformed.0, StatusCode::BAD_REQUEST, "{method} {uri}");
        assert!(malformed.1["detail"].is_string(), "{method} {uri}");
    }
}

async fn request_json(
    app: axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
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
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let value = serde_json::from_slice::<Value>(&bytes).expect("json");
    (status, value)
}

async fn request_raw(
    app: axum::Router,
    method: &str,
    uri: &str,
    body: &str,
) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .expect("request body");
    let response = app.oneshot(crate::local(request)).await.expect("response");
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let value = serde_json::from_slice::<Value>(&bytes).expect("json");
    (status, value)
}

fn seed_failed_run(settings: &SparkSettings, run_id: &str, project_path: &Path) {
    let mut record = RunRecord::new(run_id, project_path.to_string_lossy());
    record.flow_name = "ops/retry".to_string();
    record.status = "failed".to_string();
    record.last_error = "previous failure".to_string();
    RunStore::for_settings(settings)
        .create_run(CreateRunRequest {
            record,
            checkpoint: Some(checkpoint("task")),
            flow_definition_json: Some(simple_flow().to_string()),
            ..CreateRunRequest::default()
        })
        .expect("failed run");
}

fn seed_completed_run(settings: &SparkSettings, run_id: &str, project_path: &Path) {
    let mut record = RunRecord::new(run_id, project_path.to_string_lossy());
    record.flow_name = "ops/source".to_string();
    record.status = "completed".to_string();
    RunStore::for_settings(settings)
        .create_run(CreateRunRequest {
            record,
            checkpoint: Some(checkpoint("task")),
            flow_definition_json: Some(simple_flow().to_string()),
            ..CreateRunRequest::default()
        })
        .expect("completed run");
}

fn checkpoint(current_node: &str) -> CheckpointState {
    CheckpointState {
        timestamp: "2026-06-23T10:00:00Z".to_string(),
        current_node: current_node.to_string(),
        completed_nodes: vec!["start".to_string(), current_node.to_string()],
        context: [
            ("context.seed".to_string(), json!("workspace-route")),
            (
                "_attractor.node_outcomes".to_string(),
                json!({current_node: {"status": "error", "decision": null}}),
            ),
        ]
        .into_iter()
        .collect(),
        retry_counts: Default::default(),
        visit_counts: Default::default(),
        logs: Vec::new(),
    }
}

fn seed_conversation(settings: &SparkSettings, project_path: &str, conversation_id: &str) {
    let registry = ProjectRegistry::new(&settings.data_dir);
    let _project = registry
        .ensure_project_paths(project_path)
        .expect("project");
    write_legacy_conversation_files(
        &settings.data_dir,
        &json!({
            "schema_version": 5,
            "settings_schema_version": 1,
            "revision": 0,
            "conversation_id": conversation_id,
            "conversation_handle": "amber-anchor",
            "project_path": project_path,
            "chat_mode": "chat",
            "provider": "codex",
            "model": null,
            "llm_profile": null,
            "reasoning_effort": null,
            "title": "Run route thread",
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:01Z",
            "turns": [
                {"id": "turn-assistant", "role": "assistant", "content": "Ready.", "timestamp": "2026-01-01T00:00:01Z", "status": "complete", "kind": "message"}
            ],
            "segments": [],
            "event_log": [],
            "flow_run_requests": [],
            "flow_launches": [],
            "run_recoveries": [],
            "proposed_plans": []
        }),
    );
}

fn simple_flow() -> Value {
    json!({
        "schema_version": "2",
        "id": "workspace-run-route",
        "title": "Workspace Run Route",
        "nodes": {
            "start": {
                "kind": "start",
                "config": {"kind": "start"},
                "routes": {"next": {"to": "task", "description": "Enter the first workflow step."}}
            },
            "task": {
                "kind": "agent_task",
                "label": "Task",
                "config": {"kind": "agent_task", "prompt": "Write a route note"},
                "contracts": {"response": "decision_envelope"},
                "routes": {"done": {"to": "done", "description": "The route note is written."}}
            },
            "done": {
                "kind": "exit",
                "config": {"kind": "exit", "result": {"name": "completed", "outcome": "success"}}
            }
        }
    })
}

fn settings(root: &Path) -> SparkSettings {
    crate::isolate_home();
    let settings = SparkSettings {
        startup_sources: Default::default(),
        connections: Default::default(),
        providers: Default::default(),
        agents: Default::default(),
        project_root: root.join("project"),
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

struct RecordingAdapter {
    name: &'static str,
    calls: Arc<Mutex<Vec<LlmRequest>>>,
}

impl RecordingAdapter {
    fn new(name: &'static str, calls: Arc<Mutex<Vec<LlmRequest>>>) -> Self {
        Self { name, calls }
    }
}

impl ProviderAdapter for RecordingAdapter {
    fn name(&self) -> &str {
        self.name
    }

    fn complete(&self, request: LlmRequest) -> Result<Response, AdapterError> {
        self.calls.lock().expect("calls").push(request.clone());
        Ok(Response {
            model: request.model.clone(),
            provider: request.provider.clone().unwrap_or_default(),
            message: Message::assistant(r#"{"decision": "done"}"#),
            finish_reason: FinishReason::Stop,
            usage: Usage {
                input_tokens: 2,
                output_tokens: 3,
                total_tokens: 5,
                ..Usage::default()
            },
            ..Response::default()
        })
    }

    fn stream(&self, _request: LlmRequest) -> Result<StreamEvents, AdapterError> {
        unimplemented!("workspace route codergen uses complete")
    }
}

fn write_legacy_conversation_files(data_dir: &Path, snapshot: &serde_json::Value) {
    crate::write_conversation_snapshot(data_dir, snapshot);
}

fn wait_for_codergen_calls<T>(calls: &std::sync::Arc<std::sync::Mutex<Vec<T>>>, expected: usize) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        if calls.lock().expect("calls").len() >= expected {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "codergen backend was never invoked by the detached run",
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}
