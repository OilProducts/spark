use std::fs;
use std::path::{Path, PathBuf};

use crate::build_app;
use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use spark_common::settings::SparkSettings;
use tower::ServiceExt;

#[tokio::test]
async fn source_frontend_dist_serves_index_icon_favicon_and_json_asset_errors() {
    let temp = tempfile::tempdir().expect("tempdir");
    let app = build_app(settings_with_project_root(temp.path(), repo_root())).expect("app");

    let index = request_bytes(app.clone(), "/").await;
    assert_eq!(index.0, StatusCode::OK);
    assert_eq!(index.1, "text/html; charset=utf-8");
    let index_text = String::from_utf8(index.2).expect("index utf-8");
    assert!(index_text.contains("<title>Spark</title>"));

    let icon = request_bytes(app.clone(), "/assets/spark-app-icon.png").await;
    assert_eq!(icon.0, StatusCode::OK);
    assert_eq!(icon.1, "image/png");
    assert_eq!(
        icon.2,
        fs::read(repo_root().join("apps/spark-gpui/icons/128x128@2x.png")).unwrap()
    );

    let favicon = request_bytes(app.clone(), "/favicon.ico").await;
    assert_eq!(favicon.0, StatusCode::OK);
    assert_eq!(favicon.1, "image/png");
    assert_eq!(favicon.2, icon.2);

    let missing = request_json(app.clone(), "/assets/missing.png").await;
    assert_eq!(missing.0, StatusCode::NOT_FOUND);
    assert_eq!(missing.1, "application/json");
    assert_eq!(missing.2, json!({"detail": "Asset not found"}));

    let traversal = request_json(app.clone(), "/assets/../Cargo.toml").await;
    assert_eq!(traversal.0, StatusCode::NOT_FOUND);
    assert_eq!(traversal.1, "application/json");
    assert_eq!(traversal.2, json!({"detail": "Asset not found"}));

    let encoded_traversal = request_json(app.clone(), "/assets/%2e%2e/Cargo.toml").await;
    assert_eq!(encoded_traversal.0, StatusCode::NOT_FOUND);
    assert_eq!(encoded_traversal.1, "application/json");
    assert_eq!(encoded_traversal.2, json!({"detail": "Asset not found"}));

    let absolute = request_json(app, "/assets//tmp/spark-secret.txt").await;
    assert_eq!(absolute.0, StatusCode::NOT_FOUND);
    assert_eq!(absolute.1, "application/json");
}

#[tokio::test]
async fn explicit_ui_dir_serves_development_assets_and_blocks_symlink_escape() {
    let temp = tempfile::tempdir().expect("tempdir");
    let ui_root = temp.path().join("ui");
    let assets_dir = ui_root.join("assets");
    fs::create_dir_all(&assets_dir).expect("assets");
    fs::write(
        ui_root.join("index.html"),
        "<!doctype html><main id=\"root\">Explicit UI</main>\n",
    )
    .expect("index");
    fs::write(
        assets_dir.join("compat-app.js"),
        "window.__sparkCompatAsset = { status: 'ok' };\n",
    )
    .expect("js");
    fs::write(
        assets_dir.join("spark-app-icon.png"),
        b"spark-compat-favicon\n",
    )
    .expect("icon");
    fs::write(temp.path().join("secret.txt"), "outside").expect("secret");
    #[cfg(unix)]
    std::os::unix::fs::symlink(
        temp.path().join("secret.txt"),
        assets_dir.join("escape.txt"),
    )
    .expect("symlink");

    let mut settings = settings(temp.path());
    settings.ui_dir = Some(ui_root);
    let app = build_app(settings).expect("app");

    let index = request_bytes(app.clone(), "/").await;
    assert_eq!(index.0, StatusCode::OK);
    assert_eq!(index.1, "text/html; charset=utf-8");
    assert_eq!(
        String::from_utf8(index.2).expect("index utf-8"),
        "<!doctype html><main id=\"root\">Explicit UI</main>\n"
    );

    let script = request_bytes(app.clone(), "/assets/compat-app.js").await;
    assert_eq!(script.0, StatusCode::OK);
    assert_eq!(script.1, "text/javascript; charset=utf-8");
    assert_eq!(
        String::from_utf8(script.2).expect("script utf-8"),
        "window.__sparkCompatAsset = { status: 'ok' };\n"
    );

    let favicon = request_bytes(app.clone(), "/favicon.ico").await;
    assert_eq!(favicon.0, StatusCode::OK);
    assert_eq!(favicon.1, "image/png");
    assert_eq!(favicon.2, b"spark-compat-favicon\n");

    #[cfg(unix)]
    {
        let escaped = request_json(app.clone(), "/assets/escape.txt").await;
        assert_eq!(escaped.0, StatusCode::NOT_FOUND);
        assert_eq!(escaped.1, "application/json");
        assert_eq!(escaped.2, json!({"detail": "Asset not found"}));
    }
}

#[tokio::test]
async fn packaged_frontend_dist_serves_when_source_tree_ui_is_unavailable() {
    let temp = tempfile::tempdir().expect("tempdir");
    let app = build_app(settings(temp.path())).expect("app");

    let index = request_bytes(app.clone(), "/").await;
    assert_eq!(index.0, StatusCode::OK);
    assert_eq!(index.1, "text/html; charset=utf-8");
    let index_text = String::from_utf8(index.2).expect("index utf-8");
    assert!(index_text.contains("<title>Spark</title>"));
    let built = repo_root().join("apps/spark-gpui/dist/index.html");
    if built.is_file() {
        assert_eq!(index_text, fs::read_to_string(built).unwrap());
        assert!(index_text.contains("import('./assets/spark-"));
        for path in index_text
            .split('\'')
            .filter_map(|s| s.strip_prefix("./assets/"))
        {
            assert_eq!(
                request_bytes(app.clone(), &format!("/assets/{path}"))
                    .await
                    .0,
                StatusCode::OK
            );
        }
    }

    let icon = request_bytes(app.clone(), "/assets/spark-app-icon.png").await;
    assert_eq!(icon.0, StatusCode::OK);
    assert_eq!(icon.1, "image/png");
    assert!(icon.2.starts_with(b"\x89PNG"));

    let favicon = request_bytes(app.clone(), "/favicon.ico").await;
    assert_eq!(favicon.0, StatusCode::OK);
    assert_eq!(favicon.1, "image/png");
    assert_eq!(favicon.2, icon.2);

    let missing = request_json(app, "/assets/missing.png").await;
    assert_eq!(missing.0, StatusCode::NOT_FOUND);
    assert_eq!(missing.1, "application/json");
    assert_eq!(missing.2, json!({"detail": "Asset not found"}));
}

#[tokio::test]
async fn api_and_legacy_root_paths_do_not_fall_back_to_html() {
    let temp = tempfile::tempdir().expect("tempdir");
    let app = build_app(settings_with_project_root(temp.path(), repo_root())).expect("app");

    for path in [
        "/workspace/api/missing",
        "/attractor/status",
        "/status",
        "/docs",
    ] {
        let response = request_json(app.clone(), path).await;
        assert_eq!(response.0, StatusCode::NOT_FOUND, "{path}");
        assert_eq!(response.1, "application/json", "{path}");
        assert_eq!(response.2, json!({"detail": "Not Found"}), "{path}");
    }
}

async fn request_bytes(app: axum::Router, uri: &str) -> (StatusCode, String, Vec<u8>) {
    let request = Request::builder().uri(uri);
    let response = app
        .oneshot(crate::local(request.body(Body::empty()).expect("request")))
        .await
        .expect("response");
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
    (status, content_type, bytes.to_vec())
}

async fn request_json(app: axum::Router, uri: &str) -> (StatusCode, String, Value) {
    let response = request_bytes(app, uri).await;
    (
        response.0,
        response.1,
        serde_json::from_slice(&response.2).expect("json response"),
    )
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates dir")
        .parent()
        .expect("repo root")
        .to_path_buf()
}

fn settings_with_project_root(root: &Path, project_root: PathBuf) -> SparkSettings {
    crate::isolate_home();
    SparkSettings {
        project_root,
        ..settings(root)
    }
}

fn settings(root: &Path) -> SparkSettings {
    crate::isolate_home();
    SparkSettings {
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
    }
}

#[tokio::test]
async fn ui_is_gzipped_on_request_and_only_hashed_bundles_are_cached_for_good() {
    let temp = tempfile::tempdir().expect("tempdir");
    let ui_root = temp.path().join("ui");
    let assets = ui_root.join("assets");
    fs::create_dir_all(assets.join("snippets")).expect("assets");
    fs::write(ui_root.join("index.html"), "<!doctype html>".repeat(10)).expect("index");
    let immutable = "public, max-age=31536000, immutable";
    let files = [
        (
            "snippets/spark-012345abcdef.js",
            "text/javascript; charset=utf-8",
            "no-cache",
        ),
        (
            "spark-012345abcdef_bg.js",
            "text/javascript; charset=utf-8",
            "no-cache",
        ),
        ("spark-012345abcdef.wasm", "application/wasm", immutable),
        ("spark_bg.wasm", "application/wasm", "no-cache"),
        (
            "spark-abcdefghijkl.js",
            "text/javascript; charset=utf-8",
            "no-cache",
        ),
        (
            "spark-012345abcdef.js",
            "text/javascript; charset=utf-8",
            immutable,
        ),
        ("spark-012345abcdef_bg.wasm", "application/wasm", immutable),
        ("DejaVuSans-Bold-012345abcdef.ttf", "font/ttf", immutable),
    ];
    for (name, _, _) in files {
        fs::write(assets.join(name), "test".repeat(100)).unwrap();
    }
    fs::write(ui_root.join("assets/spark-app-icon.png"), b"icon").expect("icon");
    let mut settings = settings(temp.path());
    settings.ui_dir = Some(ui_root);
    let app = build_app(settings).expect("app");

    let headers = |uri: &str| {
        let uri = uri.to_owned();
        let app = app.clone();
        async move {
            let request = Request::builder()
                .uri(uri)
                .header("accept-encoding", "gzip")
                .body(Body::empty())
                .expect("request");
            let response = app.oneshot(crate::local(request)).await.expect("response");
            let header = |name: &str| {
                response
                    .headers()
                    .get(name)
                    .map(|value| value.to_str().expect("header").to_string())
            };
            assert_eq!(response.status(), StatusCode::OK);
            (
                header("content-encoding"),
                header("cache-control"),
                header("content-type"),
            )
        }
    };
    assert_eq!(
        headers("/assets/spark-012345abcdef.js").await.0.as_deref(),
        Some("gzip")
    );
    let (encoding, cache, _) = headers("/").await;
    assert_eq!(encoding.as_deref(), Some("gzip"));
    assert_eq!(cache.as_deref(), Some("no-cache"));
    for (name, mime, policy) in files {
        let (_, cache, content_type) = headers(&format!("/assets/{name}")).await;
        assert_eq!(content_type.as_deref(), Some(mime), "{name}");
        assert_eq!(cache.as_deref(), Some(policy), "{name}");
    }
    assert_eq!(
        headers("/assets/spark-app-icon.png").await.1,
        Some("no-cache".to_string())
    );
}
