use std::path::Path;

use attractor_api::{AttractorApiService, PipelineStartRequest};
use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use spark_common::settings::SparkSettings;
use spark_http::build_app;
use tower::ServiceExt;

#[tokio::test]
async fn removed_workspace_and_attractor_event_routes_are_not_found() {
    let temp = tempfile::tempdir().expect("tempdir");
    let app = build_app(settings(temp.path())).expect("app");

    for path in [
        "/workspace/api/conversations/missing/events",
        "/attractor/runs/events",
    ] {
        let response = request(app.clone(), "GET", path).await;
        assert_eq!(response.status, StatusCode::NOT_FOUND, "{path}");
        assert_eq!(
            response.body_json(),
            json!({"detail": "Not Found"}),
            "{path}"
        );
    }
}

/// The runtime's journal SSE is not served, even for a run that exists;
/// its journal stays readable through the run's other routes.
#[tokio::test]
async fn pipeline_events_route_is_not_found_and_boundaries_stay_json() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let service = AttractorApiService::new(settings.clone());
    service.start_pipeline(PipelineStartRequest {
        run_id: Some("run-http-events".to_string()),
        flow_name: Some(crate::install_flow(&settings, simple_flow())),
        working_directory: temp.path().join("Project").to_string_lossy().to_string(),
        ..PipelineStartRequest::default()
    });
    let app = build_app(settings.clone()).expect("app");
    let run_root = attractor_runtime::RunStore::for_settings(&settings)
        .find_run_root("run-http-events")
        .expect("find run root")
        .expect("run root");
    let artifact = run_root.artifacts_dir().join("node/report.txt");
    std::fs::create_dir_all(artifact.parent().expect("artifact parent")).expect("mkdir");
    std::fs::write(&artifact, "artifact-body").expect("write artifact");

    let run = request(app.clone(), "GET", "/attractor/pipelines/run-http-events").await;
    assert_eq!(run.status, StatusCode::OK);
    for path in [
        "/attractor/pipelines/run-http-events/artifacts/artifacts/node/report.txt",
        "/attractor/pipelines/run-http-events/artifacts/artifacts//node/report.txt",
    ] {
        let response = request(app.clone(), "GET", path).await;
        assert_eq!(response.status, StatusCode::OK, "{path}");
        assert_eq!(
            String::from_utf8(response.body).expect("utf8"),
            "artifact-body",
            "{path}"
        );
    }
    for (method, path) in [
        ("GET", "/attractor/pipelines/run-http-events/events"),
        (
            "GET",
            "/attractor/pipelines/run-http-events/events?after_sequence=0",
        ),
        (
            "GET",
            "/attractor/pipelines/run-http-events/events?after_sequence=bad",
        ),
        (
            "GET",
            "/attractor/pipelines/missing/events?after_sequence=0",
        ),
        ("POST", "/attractor/pipelines/run-http-events/events"),
        // Paths the runtime would collapse onto the canonical URL.
        (
            "GET",
            "/attractor/pipelines//pipelines/run-http-events/events?after_sequence=0",
        ),
        ("GET", "/attractor//pipelines/run-http-events/events"),
        ("GET", "/attractor/pipelines/run-http-events//events"),
    ] {
        let response = request(app.clone(), method, path).await;
        assert_eq!(response.status, StatusCode::NOT_FOUND, "{method} {path}");
        assert!(
            response.content_type.starts_with("application/json"),
            "{method} {path}"
        );
        assert_eq!(
            response.body_json(),
            json!({"detail": "Not Found"}),
            "{method} {path}"
        );
    }

    for path in ["/workspace/api/missing", "/attractor/missing"] {
        let response = request(app.clone(), "GET", path).await;
        assert_eq!(response.status, StatusCode::NOT_FOUND, "{path}");
        assert!(
            response.content_type.starts_with("application/json"),
            "{path}"
        );
        assert_eq!(
            response.body_json(),
            json!({"detail": "Not Found"}),
            "{path}"
        );
    }
}

#[derive(Debug)]
struct TestResponse {
    status: StatusCode,
    content_type: String,
    body: Vec<u8>,
}

impl TestResponse {
    fn body_json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("json body")
    }
}

async fn request(app: axum::Router, method: &str, uri: &str) -> TestResponse {
    let response = app
        .oneshot(crate::local(
            Request::builder()
                .method(method)
                .uri(uri)
                .body(Body::empty())
                .expect("request"),
        ))
        .await
        .expect("response");
    let status = response.status();
    let headers = response.headers().clone();
    let body = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body")
        .to_vec();
    TestResponse {
        status,
        content_type: header_value(&headers, "content-type").unwrap_or_default(),
        body,
    }
}

fn header_value(headers: &axum::http::HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
}

fn simple_flow() -> Value {
    json!({
        "schema_version": "2",
        "id": "api-inspect",
        "title": "API Inspect",
        "nodes": {
            "start": {
                "kind": "start",
                "config": {"kind": "start"},
                "routes": {
                    "next": {"to": "task", "description": "Enter the first workflow step."}
                }
            },
            "task": {
                "kind": "agent_task",
                "label": "Task",
                "config": {"kind": "agent_task", "prompt": "Write an inspection note"},
                "contracts": {"response": "decision_envelope"},
                "routes": {"done": {"to": "done", "description": "The step is complete."}}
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

fn settings(root: &Path) -> SparkSettings {
    crate::isolate_home();
    let settings = SparkSettings {
        startup_sources: Default::default(),
        connections: Default::default(),
        providers: Default::default(),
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
