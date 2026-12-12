use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::owner::build_app_with_runtime_handler_runner_factory;
use attractor_core::{CheckpointState, RunRecord};
use attractor_runtime::{CreateRunRequest, RunStore};
use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use spark_agent_adapter::{
    CodergenBackend, CodergenBackendOutput, CodergenBackendRequest, CodergenBackendResponse,
    CodergenError, Usage,
};
use spark_common::settings::SparkSettings;
use spark_storage::{ConversationRepository, ProjectRegistry};
use tower::ServiceExt;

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

    let parent = launched.1["run_id"].as_str().unwrap();
    let token = crate::shared_store(&settings.data_dir)
        .agent_tokens
        .token(spark_agent_adapter::AgentSession::Run(parent.into()))
        .unwrap();
    let child = super::environment_auth_route_contracts::agent_request(
        &app,
        &token,
        "POST",
        "/workspace/api/runs/launch",
        json!({"flow_name": flow_name,"summary": "From run","conversation_handle":"amber-anchor",
            "launch_context":{"context.spark_owner":{"conversation_id":"spoof"}}}),
        StatusCode::OK,
    )
    .await;
    let runs = RunStore::for_settings(&settings);
    let owner = |id: &str| runs.run_owner(id).unwrap().unwrap().owner_conversation_id;
    assert_eq!(owner(parent).as_deref(), Some("conversation-http-run"));
    assert_eq!(owner(child["run_id"].as_str().unwrap()), owner(parent));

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
async fn run_launch_route_executes_codergen_through_injected_backend_factory() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project dir");
    let flow_name = crate::install_flow(&settings, simple_flow());
    let calls = Arc::new(Mutex::new(Vec::new()));
    let factory_calls = Arc::clone(&calls);
    let app = build_app_with_runtime_handler_runner_factory(
        settings,
        Arc::new(move || {
            let calls = Arc::clone(&factory_calls);
            attractor_runtime::RuntimeHandlerRunner::new().with_codergen_backend_factory(
                move || Box::new(RecordingCodergenBackend::new(Arc::clone(&calls))),
            )
        }),
    )
    .expect("app");

    let launched = request_json(
        app,
        "POST",
        "/workspace/api/runs/launch",
        Some(json!({
            "flow_name": flow_name,
            "summary": "Launch through the harness backend boundary.",
            "project_path": project_path.to_string_lossy(),
            "model": "gpt-route-boundary",
            "llm_provider": "codex",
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
    assert_eq!(request.provider, "codex");
    assert_eq!(request.model.as_deref(), Some("gpt-route-boundary"));
    assert!(request
        .prompt
        .starts_with("Write a route note\n\nStructured response contract:"));
    assert!(request
        .prompt
        .contains("- \"done\": goes to \"done\". The route note is written."));
    assert_eq!(request.reasoning_effort.as_deref(), Some("high"));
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
            "run_recoveries": []
        }),
    );
}

pub(super) fn simple_flow() -> Value {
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
                "config": {
                    "kind": "exit",
                    "result": {"name": "completed", "outcome": "success"},
                    "result_summary": false
                }
            }
        }
    })
}

fn settings(root: &Path) -> SparkSettings {
    crate::isolate_home();
    let settings = SparkSettings {
        startup_sources: Default::default(),
        connections: Default::default(),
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

struct RecordingCodergenBackend {
    calls: Arc<Mutex<Vec<CodergenBackendRequest>>>,
}

impl RecordingCodergenBackend {
    fn new(calls: Arc<Mutex<Vec<CodergenBackendRequest>>>) -> Self {
        Self { calls }
    }
}

impl CodergenBackend for RecordingCodergenBackend {
    fn run(
        &mut self,
        request: CodergenBackendRequest,
    ) -> Result<CodergenBackendOutput, CodergenError> {
        self.calls.lock().expect("calls").push(request);
        Ok(CodergenBackendOutput {
            response: CodergenBackendResponse::Text(r#"{"decision": "done"}"#.to_string()),
            events: Vec::new(),
            usage: Some(Usage {
                input_tokens: 2,
                output_tokens: 3,
                total_tokens: 5,
                ..Usage::default()
            }),
            resume_metadata: Default::default(),
        })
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

struct BlockingCodergenBackend {
    entered: Arc<Mutex<Option<tokio::sync::oneshot::Sender<()>>>>,
    release: Arc<Mutex<Option<std::sync::mpsc::Receiver<()>>>>,
}

impl CodergenBackend for BlockingCodergenBackend {
    fn run(
        &mut self,
        _request: CodergenBackendRequest,
    ) -> Result<CodergenBackendOutput, CodergenError> {
        if let Some(tx) = self.entered.lock().expect("entered").take() {
            let _ = tx.send(());
        }
        if let Some(rx) = self.release.lock().expect("release").take() {
            let _ = rx.recv();
        }
        Ok(CodergenBackendOutput {
            response: CodergenBackendResponse::Text(r#"{"decision": "done"}"#.to_string()),
            events: Vec::new(),
            usage: None,
            resume_metadata: Default::default(),
        })
    }
}

#[test]
fn blocking_attractor_and_workspace_handlers_do_not_starve_single_worker_runtime() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("single-worker runtime");
    runtime.block_on(async {
        let temp = tempfile::tempdir().expect("tempdir");
        let settings = settings(temp.path());
        let project_path = temp.path().join("project");
        fs::create_dir_all(&project_path).expect("project dir");
        let flow_name = crate::install_flow(&settings, simple_flow());

        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let entered = Arc::new(Mutex::new(Some(entered_tx)));
        let release = Arc::new(Mutex::new(Some(release_rx)));
        let app = build_app_with_runtime_handler_runner_factory(
            settings.clone(),
            Arc::new(move || {
                let entered = Arc::clone(&entered);
                let release = Arc::clone(&release);
                attractor_runtime::RuntimeHandlerRunner::new().with_codergen_backend_factory(
                    move || {
                        Box::new(BlockingCodergenBackend {
                            entered: Arc::clone(&entered),
                            release: Arc::clone(&release),
                        })
                    },
                )
            }),
        )
        .expect("app");

        // 1. A synchronous `/attractor/pipelines` (`wait: true`) request blocks on
        //    its barrier; unrelated routes still complete on the single worker.
        let blocking_attractor = tokio::spawn({
            let app = app.clone();
            let flow_name = flow_name.clone();
            let working_directory = project_path.to_string_lossy().to_string();
            async move {
                request_json(
                    app,
                    "POST",
                    "/attractor/pipelines",
                    Some(json!({
                        "flow_name": flow_name,
                        "working_directory": working_directory,
                        "wait": true,
                        "run_id": "run-single-worker-non-starvation"
                    })),
                )
                .await
            }
        });

        tokio::time::timeout(std::time::Duration::from_secs(5), entered_rx)
            .await
            .expect("blocking attractor handler entered")
            .expect("entered signal");

        for uri in [
            "/environment",
            "/workspace/api/projects",
            "/workspace/api/settings",
            "/attractor/runs",
        ] {
            let (status, _) = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                request_json(app.clone(), "GET", uri, None),
            )
            .await
            .unwrap_or_else(|_| panic!("{uri} starved behind blocking attractor handler"));
            assert_eq!(status, StatusCode::OK, "{uri}");
        }

        assert!(
            !blocking_attractor.is_finished(),
            "POST /attractor/pipelines with wait=true should still be blocked on its barrier"
        );
        release_tx.send(()).expect("release attractor handler");
        let (attractor_status, attractor_body) =
            tokio::time::timeout(std::time::Duration::from_secs(5), blocking_attractor)
                .await
                .expect("attractor task finished")
                .expect("attractor join");
        assert_eq!(attractor_status, StatusCode::OK);
        assert_eq!(attractor_body["terminal_status"], json!("completed"));

        // 2. A blocking `/workspace/api/settings` PATCH waiting on the exclusive
        //    settings file lock does not starve unrelated routes either.
        let (settings_status, current_settings) =
            request_json(app.clone(), "GET", "/workspace/api/settings", None).await;
        assert_eq!(settings_status, StatusCode::OK);
        let revision = current_settings["runtime"]["revision"]
            .as_str()
            .expect("runtime revision")
            .to_string();
        let runtime_value = current_settings["runtime"]["stored"].clone();

        let lock_path = settings.config_dir.join("spark.toml.lock");
        let lock_file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .expect("settings lock file");
        lock_file.lock().expect("hold settings lock");

        let blocking_patch = tokio::spawn({
            let app = app.clone();
            async move {
                request_json(
                    app,
                    "PATCH",
                    "/workspace/api/settings",
                    Some(json!({
                        "section": "runtime",
                        "expected_revision": revision,
                        "value": runtime_value
                    })),
                )
                .await
            }
        });

        // Give the spawned PATCH task a turn to reach `lock_exclusive()`.
        tokio::task::yield_now().await;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(
            !blocking_patch.is_finished(),
            "PATCH /workspace/api/settings should still be waiting on the settings lock"
        );

        for uri in ["/environment", "/workspace/api/projects"] {
            let (status, _) = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                request_json(app.clone(), "GET", uri, None),
            )
            .await
            .unwrap_or_else(|_| panic!("{uri} starved behind blocking workspace settings PATCH"));
            assert_eq!(status, StatusCode::OK, "{uri}");
        }

        drop(lock_file);
        let (patch_status, _) =
            tokio::time::timeout(std::time::Duration::from_secs(5), blocking_patch)
                .await
                .expect("settings PATCH finished after unlock")
                .expect("settings PATCH join");
        assert_eq!(patch_status, StatusCode::OK);
    });
}

#[tokio::test]
async fn oversized_run_artifact_read_returns_413_without_loading_into_memory() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project dir");
    let flow_name = crate::install_flow(&settings, simple_flow());
    let calls = Arc::new(Mutex::new(Vec::new()));
    let factory_calls = Arc::clone(&calls);
    let app = build_app_with_runtime_handler_runner_factory(
        settings.clone(),
        Arc::new(move || {
            let calls = Arc::clone(&factory_calls);
            attractor_runtime::RuntimeHandlerRunner::new().with_codergen_backend_factory(
                move || Box::new(RecordingCodergenBackend::new(Arc::clone(&calls))),
            )
        }),
    )
    .expect("app");

    let (started_status, _) = request_json(
        app.clone(),
        "POST",
        "/attractor/pipelines",
        Some(json!({
            "flow_name": flow_name,
            "working_directory": project_path.to_string_lossy(),
            "wait": true,
            "run_id": "run-oversized-artifact"
        })),
    )
    .await;
    assert_eq!(started_status, StatusCode::OK);

    let bundle = attractor_runtime::RunStore::for_settings(&settings)
        .read_run_bundle("run-oversized-artifact")
        .expect("read bundle")
        .expect("run bundle");
    let huge_path = bundle.paths.artifacts_dir().join("huge.bin");
    let huge_file = fs::File::create(&huge_path).expect("create huge artifact");
    // On Unix `set_len` creates a sparse file consuming zero disk blocks, so a
    // multi-GiB length proves the server fails from metadata without reading it.
    let huge_size = if cfg!(unix) {
        4 * 1024 * 1024 * 1024
    } else {
        attractor_runtime::MAX_ARTIFACT_READ_BYTES + 1
    };
    huge_file.set_len(huge_size).expect("set huge artifact len");
    fs::write(bundle.paths.artifacts_dir().join("ok.txt"), "ok").expect("write small artifact");

    for uri in [
        "/attractor/pipelines/run-oversized-artifact/artifacts/artifacts/huge.bin",
        "/attractor/pipelines/run-oversized-artifact/artifacts/artifacts/huge.bin?download=1",
    ] {
        let (status, body) = request_json(app.clone(), "GET", uri, None).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{uri}");
        assert!(
            body["detail"]
                .as_str()
                .is_some_and(|detail| detail.contains("too large")),
            "expected size limit detail for {uri}, got {body}"
        );
    }

    let ok_response = app
        .oneshot(crate::local(
            Request::builder()
                .method("GET")
                .uri("/attractor/pipelines/run-oversized-artifact/artifacts/artifacts/ok.txt")
                .body(Body::empty())
                .expect("ok request"),
        ))
        .await
        .expect("ok response");
    assert_eq!(ok_response.status(), StatusCode::OK);
    let ok_bytes = to_bytes(ok_response.into_body(), usize::MAX)
        .await
        .expect("ok body");
    assert_eq!(&ok_bytes[..], b"ok");
}

#[tokio::test]
async fn agent_continue_adds_an_owned_root_and_retry_reuses_its_slot() {
    use super::environment_auth_route_contracts::agent_request;
    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    let project = settings.project_root.to_str().unwrap();
    fs::create_dir_all(project).unwrap();
    use super::workspace_conversation_turn_route_contracts::ScriptedAgentTurnBackend;
    let app = crate::store_app(
        settings.clone(),
        Arc::new(ScriptedAgentTurnBackend::new(vec![
                spark_agent_adapter::AgentTurnOutput {
                    final_assistant_text: Some("Ready".into()),
                    ..Default::default()
                };
                4
            ])),
    );
    let store = crate::shared_store(&settings.data_dir);
    let missions =
        spark_workspace::missions::WorkspaceMissionService::new(settings.clone(), store.clone());
    let mission = missions
        .create(
            project,
            serde_json::from_value(
                json!({"fields":{"title":"Recovery","budget":{"total_runs":3}}}),
            )
            .unwrap(),
        )
        .unwrap();
    missions.start(project, &mission.id).unwrap();
    let token = store
        .agent_tokens
        .token(spark_agent_adapter::AgentSession::Conversation(
            mission.id.clone(),
        ))
        .unwrap();
    let runs = RunStore::for_settings(&settings);
    for (id, status) in [
        ("root", "completed"),
        ("child", "completed"),
        ("failed", "failed"),
    ] {
        let mut record = RunRecord::new(id, project);
        record.flow_name = "ops/source".into();
        record.status = status.into();
        if id == "child" {
            record.parent_run_id = Some("root".into());
            record.root_run_id = Some("root".into());
        } else {
            record.launch_context = Some(
                [(
                    "context.spark_owner".into(),
                    json!({"conversation_id":mission.id}),
                )]
                .into(),
            );
        }
        runs.create_run(CreateRunRequest {
            record,
            checkpoint: Some(checkpoint("task")),
            flow_definition_json: Some(simple_flow().to_string()),
            ..Default::default()
        })
        .unwrap();
    }
    let repo = ConversationRepository::new(store);
    repo.register_inbox_run(&mission.id, "failed", "ops/source", "first")
        .unwrap();
    repo.set_inbox_run_status(&mission.id, "failed", "failed")
        .unwrap();
    let path = "/workspace/api/runs/child/continue";
    let body = json!({"start_node":"task","flow_source_mode":"snapshot","conversation_handle":repo.find_conversation_handle(&mission.id).unwrap()});
    let continued = agent_request(&app, &token, "POST", path, body.clone(), StatusCode::OK).await;
    let id = continued["run_id"].as_str().unwrap();
    assert_ne!(id, "child");
    assert_eq!(
        runs.run_owner(id)
            .unwrap()
            .unwrap()
            .owner_conversation_id
            .as_ref(),
        Some(&mission.id)
    );
    assert!(repo
        .inbox_runs(&mission.id)
        .unwrap()
        .iter()
        .any(|row| row.run_id == id));
    agent_request(&app, &token, "POST", path, body, StatusCode::CONFLICT).await;
    let retried = agent_request(
        &app,
        &token,
        "POST",
        "/workspace/api/runs/failed/retry",
        json!({}),
        StatusCode::OK,
    )
    .await;
    assert_eq!(retried["run_id"], "failed");
    assert_eq!(repo.inbox_runs(&mission.id).unwrap().len(), 2);
}
