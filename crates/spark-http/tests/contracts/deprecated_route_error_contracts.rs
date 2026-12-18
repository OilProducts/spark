use std::path::Path;

use crate::build_app;
use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use spark_common::settings::SparkSettings;
use tower::ServiceExt;

#[tokio::test]
async fn retired_workflow_and_event_routes_return_json_not_found() {
    let temp = tempfile::tempdir().expect("tempdir");
    let app = build_app(settings(temp.path())).expect("app");

    for (method, path) in [
        ("GET", "/workspace/api/conversations/missing/events"),
        ("GET", "/workspace/api/missing"),
        ("GET", "/workspace/api/flows"),
        ("GET", "/workspace/api/flows/example"),
        ("GET", "/workspace/api/flows/example/files"),
        ("GET", "/workspace/api/flows/example/validate"),
        ("PUT", "/workspace/api/flows/missing/launch-policy"),
        ("GET", "/workspace/api/definitions"),
        ("GET", "/workspace/api/model-profiles"),
        ("GET", "/workspace/api/model-profiles/review"),
        ("POST", "/workspace/api/runs/launch"),
        ("POST", "/workspace/api/runs/run-1/retry"),
        ("POST", "/workspace/api/runs/run-1/continue"),
        (
            "POST",
            "/workspace/api/conversations/by-handle/amber-anchor/flow-run-requests",
        ),
        (
            "POST",
            "/workspace/api/conversations/conversation-1/flow-run-requests/request-1/review",
        ),
        (
            "POST",
            "/workspace/api/conversations/conversation-1/proposed-plans/plan-1/review",
        ),
        ("GET", "/attractor/status"),
        ("GET", "/attractor/runs"),
        ("GET", "/attractor/runs/events"),
        ("POST", "/attractor/pipelines"),
        ("GET", "/attractor/pipelines/run-1"),
        ("GET", "/attractor/pipelines/run-1/events"),
        ("GET", "/attractor/pipelines/run-1/events?after_sequence=0"),
        ("POST", "/attractor/pipelines/run-1/events"),
        (
            "GET",
            "/attractor/pipelines/run-1/artifacts/artifacts/node/report.txt",
        ),
        (
            "GET",
            "/attractor/pipelines/run-1/executions/node/1-0/transcript",
        ),
        ("POST", "/attractor/pipelines/run-1/cancel"),
        ("POST", "/attractor/pipelines/run-1/continue"),
        ("POST", "/attractor/pipelines/run-1/steer"),
        ("PATCH", "/attractor/pipelines/run-1/metadata"),
        ("POST", "/attractor/pipelines/run-1/questions/q-1/answer"),
        ("POST", "/attractor/preview"),
        ("POST", "/attractor/api/flows"),
        ("GET", "/attractor/missing"),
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
