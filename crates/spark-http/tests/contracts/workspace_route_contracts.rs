use std::fs;
use std::path::Path;

use crate::build_app;
use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use spark_common::settings::SparkSettings;
use tower::ServiceExt;

#[tokio::test]
async fn codex_connection_routes_validate_login_input_and_cancel_without_changing_files() {
    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    let app = build_app(settings.clone()).expect("app");
    for body in [
        json!({"method": "unknown"}),
        json!({"method": "browser", "access_token": "unexpected"}),
        json!({}),
    ] {
        let response = app
            .clone()
            .oneshot(crate::local(
                Request::builder()
                    .method("POST")
                    .uri("/workspace/api/codex/login")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }
    let response = app
        .oneshot(crate::local(
            Request::builder()
                .method("DELETE")
                .uri("/workspace/api/codex/login")
                .body(Body::empty())
                .unwrap(),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["cache-control"], "no-store");
    let body: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(body["status"], "disconnected");
    assert!(body["login_url"].is_null());
    assert!(!settings.runtime_dir.join("codex/.codex/auth.json").exists());
}

#[tokio::test]
async fn claude_connection_routes_validate_codes_and_cancel() {
    let temp = tempfile::tempdir().unwrap();
    let app = build_app(settings(temp.path())).expect("app");
    for (body, status) in [
        (
            json!({"code": "a#b", "token": "unexpected"}),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (json!({}), StatusCode::UNPROCESSABLE_ENTITY),
        // No sign-in is waiting for a code.
        (json!({"code": "a#b"}), StatusCode::BAD_REQUEST),
    ] {
        let response = app
            .clone()
            .oneshot(crate::local(
                Request::builder()
                    .method("POST")
                    .uri("/workspace/api/claude/login/code")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), status, "{body}");
    }
    let response = app
        .oneshot(crate::local(
            Request::builder()
                .method("DELETE")
                .uri("/workspace/api/claude/login")
                .body(Body::empty())
                .unwrap(),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["cache-control"], "no-store");
    let body: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(body["status"], "disconnected");
    assert!(body["login_url"].is_null());
}

/// Deleting a project removes its conversations from the store before its
/// directory goes; deleting it again is unknown.
#[tokio::test]
async fn project_deletion_route_removes_conversations_then_the_directory() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().canonicalize().expect("canonical tempdir");
    let settings = settings(&root);
    let project_dir = root.join("doomed");
    fs::create_dir_all(&project_dir).expect("project");
    let app = build_app(settings.clone()).expect("app");
    let registered = request_json(
        app.clone(),
        "POST",
        "/workspace/api/projects/register",
        Some(json!({"project_path": project_dir})),
    )
    .await;
    let project_path = registered.1["project_path"].as_str().unwrap().to_string();
    let saved = request_json(
        app.clone(),
        "PUT",
        "/workspace/api/conversations/conversation-doomed/settings",
        Some(json!({"project_path": project_path, "chat_mode": "plan", "expected_revision": "0"})),
    )
    .await;
    assert_eq!(saved.0, StatusCode::OK, "{}", saved.1);
    let project_root = spark_storage::ProjectRegistry::new(&settings.data_dir)
        .project_paths(&project_path)
        .unwrap()
        .root;
    assert!(project_root.exists());

    let remove = format!(
        "/workspace/api/projects?project_path={}",
        crate::encode_query(&project_path)
    );
    let deleted = request_json(app.clone(), "DELETE", &remove, None).await;
    assert_eq!(deleted.0, StatusCode::OK, "{}", deleted.1);
    assert_eq!(deleted.1["status"], "deleted");
    assert_eq!(deleted.1["project_path"], project_path.as_str());
    assert!(!project_root.exists());
    let listed = request_json(
        app.clone(),
        "GET",
        "/workspace/api/projects/conversations",
        None,
    )
    .await;
    assert!(
        !listed.1.to_string().contains("conversation-doomed"),
        "{}",
        listed.1
    );
    // Stale reads and state updates of the deleted project resurrect nothing.
    stale_project_reads(&app, &project_path).await;
    let favorite = request_json(
        app.clone(),
        "PATCH",
        "/workspace/api/projects/state",
        Some(json!({"project_path": project_path, "is_favorite": true})),
    )
    .await;
    assert_eq!(favorite.0, StatusCode::NOT_FOUND, "{}", favorite.1);
    assert!(!project_root.exists());
    assert_eq!(
        spark_storage::ProjectRegistry::new(&settings.data_dir)
            .read_project_record(&project_path)
            .unwrap(),
        None
    );
    let projects = request_json(app.clone(), "GET", "/workspace/api/projects", None).await;
    assert!(!projects.1.to_string().contains("doomed"), "{}", projects.1);
    let again = request_json(app, "DELETE", &remove, None).await;
    assert_eq!(again.0, StatusCode::NOT_FOUND, "{}", again.1);
}

/// Reads of a project and its conversations, as a stale browser tab sends them.
async fn stale_project_reads(app: &axum::Router, project_path: &str) {
    let project = crate::encode_query(project_path);
    for uri in [
        format!("/workspace/api/projects/conversations?project_path={project}"),
        format!("/workspace/api/conversations/conversation-doomed?project_path={project}"),
        format!("/workspace/api/conversations/conversation-unseen?project_path={project}"),
    ] {
        request_json(app.clone(), "GET", &uri, None).await;
    }
}

/// A store opened for one Spark home never serves settings for another;
/// the refusal comes before any startup work in either home.
#[tokio::test]
async fn app_on_a_store_refuses_settings_for_another_home() {
    let temp = tempfile::tempdir().expect("tempdir");
    let ours = settings(&temp.path().join("ours"));
    let theirs = settings(&temp.path().join("theirs"));
    let store = spark_storage::ConversationStore::open(&theirs.data_dir).expect("store");
    let backend = spark_workspace::WorkspaceConversationService::default_agent_turn_backend(&ours);
    let Err(error) = crate::owner::build_app_with_conversation_store(
        ours.clone(),
        store.clone(),
        backend.clone(),
    ) else {
        panic!("mismatched homes were accepted");
    };
    assert!(
        error.to_string().contains("belongs to Spark home"),
        "{error}"
    );
    assert!(!ours.data_dir.exists());
    let no_projects = spark_storage::ProjectRegistry::new(&theirs.data_dir)
        .list_project_records()
        .expect("projects");
    assert!(no_projects.is_empty());

    // Another spelling of the store's own home is the same home.
    let mut same = theirs.clone();
    same.data_dir = theirs.data_dir.join(".");
    assert!(crate::owner::build_app_with_conversation_store(same, store, backend).is_ok());
}

/// While a deletion's cleanup is pending, stale reads neither register nor
/// recreate anything, and the finished cleanup leaves no project behind.
#[tokio::test]
async fn stale_reads_during_pending_project_cleanup_recreate_nothing() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().canonicalize().expect("canonical tempdir");
    let settings = settings(&root);
    let project_dir = root.join("pending");
    fs::create_dir_all(&project_dir).expect("project");
    let store = crate::shared_store(&settings.data_dir);
    let app = crate::owner::build_app_with_conversation_store(
        settings.clone(),
        store.clone(),
        spark_workspace::WorkspaceConversationService::default_agent_turn_backend(&settings),
    )
    .expect("app on the home's store");
    let registered = request_json(
        app.clone(),
        "POST",
        "/workspace/api/projects/register",
        Some(json!({"project_path": project_dir})),
    )
    .await;
    let project_path = registered.1["project_path"].as_str().unwrap().to_string();
    let saved = request_json(
        app.clone(),
        "PUT",
        "/workspace/api/conversations/conversation-doomed/settings",
        Some(json!({"project_path": project_path, "chat_mode": "plan", "expected_revision": "0"})),
    )
    .await;
    assert_eq!(saved.0, StatusCode::OK, "{}", saved.1);
    let paths = spark_storage::ProjectRegistry::new(&settings.data_dir)
        .project_paths(&project_path)
        .unwrap();
    store
        .database()
        .fail_next_checkpoints([spark_storage::conversation::CheckpointFault::Busy]);
    let remove = format!(
        "/workspace/api/projects?project_path={}",
        crate::encode_query(&project_path)
    );
    let deferred = request_json(app.clone(), "DELETE", &remove, None).await;
    assert_eq!(
        deferred.0,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        deferred.1
    );

    stale_project_reads(&app, &project_path).await;
    assert!(!paths.conversations_dir.join("conversation-unseen").exists());
    let favorite = request_json(
        app.clone(),
        "PATCH",
        "/workspace/api/projects/state",
        Some(json!({"project_path": project_path, "is_favorite": true})),
    )
    .await;
    assert_eq!(favorite.0, StatusCode::CONFLICT, "{}", favorite.1);

    assert!(store.finish_project_deletion(&project_path).unwrap());
    assert!(!paths.root.exists());
    stale_project_reads(&app, &project_path).await;
    let favorite = request_json(
        app.clone(),
        "PATCH",
        "/workspace/api/projects/state",
        Some(json!({"project_path": project_path, "is_favorite": true})),
    )
    .await;
    assert_eq!(favorite.0, StatusCode::NOT_FOUND, "{}", favorite.1);
    assert!(!paths.root.exists());
    assert_eq!(
        spark_storage::ProjectRegistry::new(&settings.data_dir)
            .read_project_record(&project_path)
            .unwrap(),
        None
    );
    // Explicit registration still brings the project back.
    let again = request_json(
        app.clone(),
        "POST",
        "/workspace/api/projects/register",
        Some(json!({"project_path": project_dir})),
    )
    .await;
    assert_eq!(again.0, StatusCode::OK, "{}", again.1);
    assert!(paths.root.exists());
}

#[tokio::test]
async fn workspace_project_routes_persist_records_and_return_json_errors() {
    let temp = tempfile::tempdir().expect("tempdir");
    // Canonicalize: registered project paths come back canonical (macOS /var -> /private/var).
    let root = temp.path().canonicalize().expect("canonical tempdir");
    let settings = settings(&root);
    let project_dir = root.join("project");
    fs::create_dir_all(&project_dir).expect("project");
    let app = build_app(settings.clone()).expect("app");

    let register = request_json(
        app.clone(),
        "POST",
        "/workspace/api/projects/register",
        Some(json!({"project_path": project_dir})),
    )
    .await;
    assert_eq!(register.0, StatusCode::OK);
    assert_eq!(
        register.1["project_path"].as_str(),
        Some(project_dir.to_string_lossy().as_ref())
    );
    assert_eq!(register.1["display_name"], "project");
    assert!(!project_dir.join(".spark").exists());

    let list = request_json(app.clone(), "GET", "/workspace/api/projects", None).await;
    assert_eq!(list.0, StatusCode::OK);
    // The registered project plus the default Home project.
    assert_eq!(list.1.as_array().expect("projects").len(), 2);

    // The registry is a database row: no project file is written.
    let project_root = settings
        .data_dir
        .join("projects")
        .join(register.1["project_id"].as_str().expect("project id"));
    assert!(!project_root.join("project.toml").exists());

    // The open chat is recorded, a patch without it keeps it, and null clears it.
    for (patch, open) in [
        (
            json!({"active_conversation_id": "conversation-a"}),
            json!("conversation-a"),
        ),
        (json!({"is_favorite": true}), json!("conversation-a")),
        (json!({"active_conversation_id": null}), Value::Null),
    ] {
        let mut body = json!({"project_path": project_dir});
        body.as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        let updated = request_json(
            app.clone(),
            "PATCH",
            "/workspace/api/projects/state",
            Some(body),
        )
        .await;
        assert_eq!(updated.0, StatusCode::OK, "{}", updated.1);
        assert_eq!(updated.1["active_conversation_id"], open, "{}", updated.1);
    }

    let missing = request_json(app, "GET", "/workspace/api/missing", None).await;
    assert_eq!(missing.0, StatusCode::NOT_FOUND);
    assert_eq!(missing.1, json!({"detail": "Not Found"}));
}

#[tokio::test]
async fn workspace_browse_and_metadata_routes_match_validation_contracts() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().join("Browse Root");
    fs::create_dir_all(root.join("Alpha")).expect("alpha");
    fs::create_dir_all(root.join("zeta")).expect("zeta");
    fs::write(root.join("notes.txt"), "ignored").expect("file");
    let mut settings = settings(temp.path());
    settings.project_roots = vec![root.clone()];
    let app = build_app(settings).expect("app");

    let browse = request_json(app.clone(), "GET", "/workspace/api/projects/browse", None).await;
    assert_eq!(browse.0, StatusCode::OK);
    assert_eq!(
        browse.1["current_path"].as_str(),
        Some(root.to_string_lossy().as_ref())
    );
    assert_eq!(browse.1["entries"][0]["name"], "Alpha");
    assert_eq!(browse.1["entries"][1]["name"], "zeta");

    let bad_browse = request_json(
        app.clone(),
        "GET",
        "/workspace/api/projects/browse?path=relative",
        None,
    )
    .await;
    assert_eq!(bad_browse.0, StatusCode::BAD_REQUEST);
    assert_eq!(
        bad_browse.1,
        json!({"detail": "Browse path must be absolute."})
    );

    let metadata = request_json(
        app,
        "GET",
        &format!(
            "/workspace/api/projects/metadata?directory={}",
            root.to_string_lossy().replace(' ', "%20")
        ),
        None,
    )
    .await;
    assert_eq!(metadata.0, StatusCode::OK);
    assert_eq!(metadata.1["name"], "Browse Root");
    assert_eq!(metadata.1["branch"], Value::Null);
    assert_eq!(metadata.1["commit"], Value::Null);
}

#[tokio::test]
async fn workspace_public_extractor_errors_return_json_envelopes() {
    let temp = tempfile::tempdir().expect("tempdir");
    let app = build_app(settings(temp.path())).expect("app");

    let missing_query =
        request_json(app.clone(), "GET", "/workspace/api/projects/metadata", None).await;
    assert_eq!(missing_query.0, StatusCode::BAD_REQUEST);
    assert!(missing_query.2.starts_with("application/json"));
    assert!(missing_query.1["detail"]
        .as_str()
        .expect("detail")
        .contains("directory"));

    let malformed_body = request_raw(
        app,
        "POST",
        "/workspace/api/projects/register",
        "{not-json",
        Some("application/json"),
    )
    .await;
    assert_eq!(malformed_body.0, StatusCode::BAD_REQUEST);
    assert!(malformed_body.2.starts_with("application/json"));
    assert!(malformed_body.1["detail"]
        .as_str()
        .expect("detail")
        .contains("Failed to parse"));
}

#[tokio::test]
async fn project_conversations_route_returns_summary_shape_for_existing_state() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_dir = temp.path().join("project-a");
    fs::create_dir_all(&project_dir).expect("project dir");
    let app = crate::store_app_default(settings.clone());

    let register = request_json(
        app.clone(),
        "POST",
        "/workspace/api/projects/register",
        Some(json!({"project_path": project_dir})),
    )
    .await;
    assert_eq!(register.0, StatusCode::OK);
    crate::seed_conversation(
        &settings.data_dir,
        &json!({
            "schema_version": 5,
            "revision": 2,
            "conversation_id": "conversation-a",
            "conversation_handle": "amber-anchor",
            "project_path": project_dir,
            "title": "Design thread",
            "created_at": "2026-03-07T14:00:00Z",
            "updated_at": "2026-03-07T14:02:00Z",
            "turns": [
                {
                    "id": "turn-a-1",
                    "role": "user",
                    "content": "Design thread preview",
                    "timestamp": "2026-03-07T14:02:00Z",
                    "kind": "message"
                }
            ],
            "segments": []
        }),
    );

    let listed = request_json(
        app,
        "GET",
        &format!(
            "/workspace/api/projects/conversations?project_path={}",
            crate::encode_query(register.1["project_path"].as_str().expect("project path"))
        ),
        None,
    )
    .await;

    assert_eq!(listed.0, StatusCode::OK);
    let entries = crate::summary_entries(&listed.1);
    assert_eq!(entries.len(), 1);
    let thread = entries
        .iter()
        .find(|entry| entry["conversation_id"] == "conversation-a")
        .expect("thread");
    assert_eq!(thread["handle"], "amber-anchor");
    assert_eq!(thread["title"], "Design thread");
    assert_eq!(thread["preview"], "Design thread preview");
    assert!(thread.get("turns").is_none());
    assert!(listed.1["watermark"].as_str().is_some());
}

#[tokio::test]
async fn rejected_registrations_record_nothing() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let app = build_app(settings.clone()).expect("app");
    let file = temp.path().join("file");
    fs::write(&file, "").unwrap();

    for body in [
        json!({"project_path": temp.path().join("missing").to_string_lossy()}),
        json!({"project_path": file.to_string_lossy()}),
    ] {
        let rejected = request_json(
            app.clone(),
            "POST",
            "/workspace/api/projects/register",
            Some(body.clone()),
        )
        .await;
        assert_eq!(
            rejected.0,
            StatusCode::BAD_REQUEST,
            "{body}: {}",
            rejected.1
        );
    }
    assert!(!temp.path().join("missing").exists());
    let projects = request_json(app, "GET", "/workspace/api/projects", None).await;
    let listed = projects.1.as_array().expect("projects");
    assert!(
        listed
            .iter()
            .all(|project| project["display_name"] == "Home"),
        "{}",
        projects.1
    );
}

#[tokio::test]
async fn startup_registers_home_without_writing_definitions_or_config() {
    let temp = tempfile::tempdir().expect("tempdir");
    crate::isolate_home();
    let home = std::path::PathBuf::from(std::env::var("HOME").unwrap());
    // Spark's default SPARK_HOME is ~/.spark, where Home's definitions would go.
    let spark_home = home.join(".spark");
    let mut settings = settings(temp.path());
    settings.data_dir = spark_home.clone();
    settings.config_dir = spark_home.join("config");
    fs::create_dir_all(&settings.config_dir).unwrap();
    let config_files = [
        ("spark.toml", "[server]\n"),
        ("settings.toml", "# global settings\n"),
        ("client-settings.json", "{}\n"),
    ];
    for (name, text) in config_files {
        fs::write(settings.config_dir.join(name), text).unwrap();
    }

    let app = build_app(settings.clone()).expect("app");
    assert!(!spark_home.join("definitions").exists());
    let projects = request_json(app, "GET", "/workspace/api/projects", None).await;
    assert_eq!(
        projects.1[0]["project_path"],
        home.to_string_lossy().as_ref(),
        "{}",
        projects.1
    );
    let mut names = fs::read_dir(&settings.config_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    names.sort();
    let mut expected = config_files.map(|(name, _)| name.to_string()).to_vec();
    expected.sort();
    assert_eq!(names, expected);
    for (name, text) in config_files {
        assert_eq!(
            fs::read_to_string(settings.config_dir.join(name)).unwrap(),
            text
        );
    }
}

#[tokio::test]
async fn home_project_is_default_and_lists_span_projects() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().canonicalize().expect("canonical tempdir");
    let settings = settings(&root);
    let app = build_app(settings.clone()).expect("app");
    let home = spark_common::project::normalize_project_path(&std::env::var("HOME").unwrap())
        .unwrap()
        .unwrap()
        .to_string_lossy()
        .into_owned();

    let projects = request_json(app.clone(), "GET", "/workspace/api/projects", None).await;
    assert_eq!(projects.0, StatusCode::OK);
    let listed = projects.1.as_array().expect("projects");
    assert_eq!(listed.len(), 1, "{}", projects.1);
    assert_eq!(listed[0]["project_path"], home.as_str());
    assert_eq!(listed[0]["display_name"], "Home");
    assert_eq!(listed[0]["is_default"], true);
    assert_eq!(listed[0]["folder_exists"], true);
    let remove_home = format!(
        "/workspace/api/projects?project_path={}",
        crate::encode_query(&home)
    );
    let refused = request_json(app.clone(), "DELETE", &remove_home, None).await;
    assert_eq!(refused.0, StatusCode::BAD_REQUEST, "{}", refused.1);
    let projects = request_json(app.clone(), "GET", "/workspace/api/projects", None).await;
    assert_eq!(projects.1.as_array().unwrap().len(), 1);

    let mut paths = vec![];
    for name in ["project-a", "project-b"] {
        let dir = root.join(name);
        fs::create_dir_all(&dir).expect("project dir");
        let registered = request_json(
            app.clone(),
            "POST",
            "/workspace/api/projects/register",
            Some(json!({"project_path": dir})),
        )
        .await;
        assert_eq!(registered.1["is_default"], false);
        let project_path = registered.1["project_path"].as_str().unwrap().to_string();
        let conversation = format!("/workspace/api/conversations/conversation-{name}");
        // A conversation without rows is not found; its revision is 0.
        let snapshot = request_json(
            app.clone(),
            "GET",
            &format!(
                "{conversation}?project_path={}",
                crate::encode_query(&project_path)
            ),
            None,
        )
        .await;
        assert_eq!(snapshot.0, StatusCode::NOT_FOUND);
        let saved = request_json(
            app.clone(),
            "PUT",
            &format!("{conversation}/settings"),
            Some(json!({"project_path": project_path, "chat_mode": "plan", "expected_revision": "0"})),
        )
        .await;
        assert_eq!(saved.0, StatusCode::OK, "{}", saved.1);
        paths.push(project_path);
    }
    let project_paths = |items: &Value| {
        let entries = crate::summary_entries(items);
        let mut paths: Vec<String> = entries
            .iter()
            .map(|item| item["project_path"].as_str().unwrap().to_string())
            .collect();
        paths.sort();
        paths
    };

    let all = request_json(
        app.clone(),
        "GET",
        "/workspace/api/projects/conversations",
        None,
    )
    .await;
    assert_eq!(all.0, StatusCode::OK, "{}", all.1);
    assert_eq!(project_paths(&all.1), paths);
    let scoped = format!(
        "/workspace/api/projects/conversations?project_path={}",
        crate::encode_query(&paths[0])
    );
    let chats = request_json(app.clone(), "GET", &scoped, None).await;
    assert_eq!(project_paths(&chats.1), [paths[0].clone()]);

    assert_eq!(chats.1["project_path"], paths[0].as_str());

    fs::remove_dir_all(root.join("project-b")).expect("remove project folder");
    let projects = request_json(app, "GET", "/workspace/api/projects", None).await;
    let folder_exists = |path: &str| {
        projects
            .1
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["project_path"] == path)
            .unwrap()["folder_exists"]
            .clone()
    };
    assert_eq!(folder_exists(&paths[0]), true);
    assert_eq!(folder_exists(&paths[1]), false);
}

#[tokio::test]
async fn project_selection_rejects_relative_paths_and_never_registers_an_unknown_chat_project() {
    let temp = tempfile::tempdir().unwrap();
    let config = settings(temp.path());
    let app = build_app(config).unwrap();
    let root = "/workspace/api";
    for (method, route, body) in [
        ("GET", "projects/conversations?project_path=.", None),
        (
            "POST",
            "projects/register",
            Some(json!({"project_path": "repo"})),
        ),
        (
            "POST",
            "conversations",
            Some(json!({"project_path": "~/repo"})),
        ),
        (
            "POST",
            "settings/validate",
            Some(
                json!({"expected_revision":"0","section": "conversation_models", "value": {"conversation_id": "x", "project_path": ".", "model_settings": null}}),
            ),
        ),
    ] {
        let (status, response, _) =
            request_json(app.clone(), method, &format!("{root}/{route}"), body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{route}: {response}");
        assert!(
            response["detail"].as_str().unwrap().contains("absolute"),
            "{route}: {response}"
        );
    }

    let path = temp.path().join("repo");
    fs::create_dir(&path).unwrap();
    for (method, route) in [
        ("POST", "conversations"),
        ("POST", "conversations/new-turn/turns"),
        ("PUT", "conversations/new-settings/settings"),
    ] {
        let mut body = json!({"project_path": path});
        if route.ends_with("/turns") {
            body["message"] = json!("hello");
        }
        let (status, response, _) =
            request_json(app.clone(), method, &format!("{root}/{route}"), Some(body)).await;
        assert_eq!(status, StatusCode::CONFLICT, "{route}: {response}");
        assert!(
            response["detail"].as_str().unwrap().contains("register"),
            "{response}"
        );
    }
    let (_, projects, _) = request_json(app.clone(), "GET", "/workspace/api/projects", None).await;
    assert_eq!(projects.as_array().unwrap().len(), 1);
    assert_eq!(projects[0]["is_default"], true);
    let (_, chats, _) =
        request_json(app, "GET", "/workspace/api/projects/conversations", None).await;
    assert!(chats["rows"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn a_chat_without_a_project_belongs_to_home() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().canonicalize().expect("canonical tempdir");
    let settings = settings(&root);
    write_default_model(&settings);
    let project = root.join("bound-project");
    fs::create_dir_all(&project).unwrap();
    let project = project.to_string_lossy().into_owned();
    crate::shared_store(&settings.data_dir)
        .ensure_project_paths(&project)
        .unwrap();
    let agent = std::sync::Arc::new(GatedAgent::default());
    agent.release();
    let app = crate::owner::build_app_with_agent_turn_backend(settings, agent).expect("app");
    let home = spark_common::project::normalize_project_path(&std::env::var("HOME").unwrap())
        .unwrap()
        .unwrap()
        .to_string_lossy()
        .into_owned();

    // New chats with no project, through either write that creates a chat.
    let settings_chat = request_json(
        app.clone(),
        "PUT",
        "/workspace/api/conversations/home-settings-chat/settings",
        Some(json!({"chat_mode": "plan", "expected_revision": "0"})),
    )
    .await;
    assert_eq!(settings_chat.0, StatusCode::OK, "{}", settings_chat.1);
    assert_eq!(
        crate::conversation_payload(&settings_chat.1["changes"])["project_path"],
        home.as_str()
    );
    let turn_chat = request_json(
        app.clone(),
        "POST",
        "/workspace/api/conversations/home-turn-chat/turns",
        Some(json!({"message": "Hello"})),
    )
    .await;
    assert_eq!(turn_chat.0, StatusCode::OK, "{}", turn_chat.1);
    let turn_chat_row = crate::conversation_payload(&turn_chat.1["changes"]);
    assert_eq!(turn_chat_row["project_path"], home.as_str());

    // An explicit project still binds, and later writes keep that binding.
    let bound = request_json(
        app.clone(),
        "PUT",
        "/workspace/api/conversations/bound-chat/settings",
        Some(json!({"project_path": project})),
    )
    .await;
    assert_eq!(
        crate::conversation_payload(&bound.1["changes"])["project_path"],
        project.as_str(),
        "{}",
        bound.1
    );
    let rebound = request_json(
        app.clone(),
        "PUT",
        "/workspace/api/conversations/bound-chat/settings",
        Some(json!({
            "chat_mode": "plan",
            "expected_revision": crate::conversation_payload(&bound.1["changes"])["metadata"]["settings_revision"].to_string(),
        })),
    )
    .await;
    assert_eq!(rebound.0, StatusCode::OK, "{}", rebound.1);
    assert_eq!(
        crate::conversation_payload(&rebound.1["changes"])["project_path"],
        project.as_str()
    );
}

#[tokio::test]
async fn retired_role_mission_and_playbook_routes_are_gone() {
    let temp = tempfile::tempdir().unwrap();
    let app = crate::store_app_default(settings(temp.path()));
    for (method, path) in [
        ("GET", "roles"),
        ("GET", "roles/coordinator/file"),
        ("GET", "roles/coordinator/memory"),
        ("POST", "roles/coordinator/start"),
        ("GET", "missions"),
        ("POST", "missions"),
        ("GET", "missions/example"),
        ("PATCH", "missions/example"),
        ("POST", "missions/example/events"),
        ("POST", "missions/example/start"),
        ("GET", "playbooks"),
        ("GET", "playbooks/example"),
    ] {
        let request = Request::builder()
            .method(method)
            .uri(format!("/workspace/api/{path}"))
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(crate::local(request)).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{method} {path}");
    }
}

async fn request_json(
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
    execute_request(app, request).await
}

async fn request_raw(
    app: axum::Router,
    method: &str,
    uri: &str,
    body: &str,
    content_type: Option<&str>,
) -> (StatusCode, Value, String) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(content_type) = content_type {
        builder = builder.header("content-type", content_type);
    }
    let request = builder
        .body(Body::from(body.to_string()))
        .expect("request body");
    execute_request(app, request).await
}

async fn execute_request(app: axum::Router, request: Request<Body>) -> (StatusCode, Value, String) {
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

fn write_default_model(settings: &SparkSettings) {
    fs::create_dir_all(&settings.config_dir).expect("config dir");
    fs::write(
        settings.config_dir.join("spark.toml"),
        "[models]\nprovider = \"codex\"\nmodel = \"test-model\"\n",
    )
    .expect("spark.toml");
}

pub(super) fn settings(root: &Path) -> SparkSettings {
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

#[derive(Default)]
struct GatedAgent {
    released: std::sync::Mutex<bool>,
    opened: std::sync::Condvar,
}
impl GatedAgent {
    fn release(&self) {
        *self.released.lock().unwrap() = true;
        self.opened.notify_all();
    }
}
impl spark_agent_adapter::AgentTurnBackend for GatedAgent {
    fn run_turn(
        &self,
        _request: spark_agent_adapter::AgentTurnRequest,
    ) -> Result<spark_agent_adapter::AgentTurnOutput, spark_agent_adapter::AgentError> {
        let (released, _) = self
            .opened
            .wait_timeout_while(
                self.released.lock().unwrap(),
                std::time::Duration::from_secs(60),
                |released| !*released,
            )
            .unwrap();
        assert!(*released, "chat agent gate was never released");
        Ok(final_answer("Understood."))
    }
}

#[tokio::test]
async fn runtime_settings_http_preserve_sections_reject_stale_writes_and_scope_invalid_values() {
    let temp = tempfile::tempdir().unwrap();
    let config = settings(temp.path());
    fs::create_dir_all(&config.config_dir).unwrap();
    let path = config.config_dir.join("spark.toml");
    fs::write(
        &path,
        "[desktop]\nremote_access_enabled = false\n[extension]\nkeep = 12\n",
    )
    .unwrap();
    let app = build_app(config.clone()).expect("app");
    let first = request_json(app.clone(), "GET", "/workspace/api/settings", None).await;
    let revision = first.1["runtime"]["revision"].clone();
    let payload = json!({"expected_revision": revision, "section": "runtime", "value": {"ui_dir": "/new/ui", "project_roots": []}});
    let valid = request_json(
        app.clone(),
        "POST",
        "/workspace/api/settings/validate",
        Some(payload.clone()),
    )
    .await;
    assert_eq!(valid.0, StatusCode::OK, "{}", valid.1);
    assert_eq!(
        first.1["runtime"]["revision"],
        request_json(app.clone(), "GET", "/workspace/api/settings", None)
            .await
            .1["runtime"]["revision"]
    );
    let saved = request_json(
        app.clone(),
        "PATCH",
        "/workspace/api/settings",
        Some(payload.clone()),
    )
    .await;
    assert_eq!(saved.0, StatusCode::OK, "{}", saved.1);
    assert_eq!(saved.1["runtime"]["stored"]["ui_dir"], "/new/ui");
    assert_eq!(saved.1["runtime"]["effective"]["ui_dir"], json!(null));
    assert_ne!(saved.1["runtime"]["revision"], revision);
    let persisted = fs::read_to_string(&path).unwrap();
    assert!(persisted.contains("keep = 12"));
    assert!(persisted.contains("remote_access_enabled = false"));
    let conflict = request_json(
        app.clone(),
        "PATCH",
        "/workspace/api/settings",
        Some(payload),
    )
    .await;
    assert_eq!(conflict.0, StatusCode::CONFLICT);
    let bad = request_json(app.clone(), "PATCH", "/workspace/api/settings", Some(json!({
        "expected_revision": saved.1["runtime"]["revision"], "section": "runtime", "value": {"project_roots": ["relative-secret-value"]}
    }))).await;
    assert_eq!(bad.0, StatusCode::BAD_REQUEST);
    assert!(!bad.1.to_string().contains("relative-secret-value"));
    assert_eq!(fs::read_to_string(&path).unwrap(), persisted);
    let wrong_type = request_json(app.clone(), "PATCH", "/workspace/api/settings", Some(json!({
        "expected_revision": saved.1["runtime"]["revision"], "section": "runtime", "value": {"project_roots": "secret-value"}
    }))).await;
    assert_eq!(wrong_type.0, StatusCode::BAD_REQUEST);
    assert!(!wrong_type.1.to_string().contains("secret-value"));
    fs::write(&path, "[runtime]\nproject_roots = 'secret-from-file'\n").unwrap();
    let bad_file = request_json(app, "GET", "/workspace/api/settings", None).await;
    assert_eq!(bad_file.0, StatusCode::OK);
    assert_eq!(
        bad_file.1["runtime"]["stored"]["project_roots"],
        "secret-from-file"
    );
    assert!(!bad_file.1["runtime"]["validation_errors"]
        .to_string()
        .contains("secret-from-file"));
    assert!(bad_file.1["runtime"]["effective"].is_null());
    assert!(!bad_file.1["runtime"]["repair_defaults"].is_null());
}

#[tokio::test]
async fn model_settings_http_scopes_have_independent_conflicts_and_browser_import_preserves_authority(
) {
    let temp = tempfile::tempdir().unwrap();
    let config = settings(temp.path());
    spark_storage::ProjectRegistry::new(&config.data_dir)
        .register_project("/projects/scoped")
        .unwrap();
    let app = build_app(config.clone()).expect("app");
    let workspace = request_json(app.clone(), "GET", "/workspace/api/settings", None)
        .await
        .1;
    let project_rejected = request_json(
        app.clone(),
        "GET",
        "/workspace/api/settings?project_path=/projects/scoped",
        None,
    )
    .await;
    assert_eq!(project_rejected.0, StatusCode::BAD_REQUEST);
    let group = json!({"provider": "codex", "model": "workspace-model"});
    let payload = json!({"expected_revision": workspace["models"]["revision"], "section": "models", "value": group});
    let saved = request_json(
        app.clone(),
        "PATCH",
        "/workspace/api/settings",
        Some(payload.clone()),
    )
    .await;
    assert_eq!(saved.0, StatusCode::OK, "{}", saved.1);
    assert_eq!(
        request_json(
            app.clone(),
            "PATCH",
            "/workspace/api/settings",
            Some(payload)
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let removed_project_models = request_json(
        app.clone(),
        "PATCH",
        "/workspace/api/settings",
        Some(json!({"expected_revision": "r-1", "section": "project_models", "value": {"project_path": "/projects/scoped", "model_settings": {"provider": "claude-code", "model": "claude-sonnet"}}})),
    )
    .await;
    assert_eq!(
        removed_project_models.0,
        StatusCode::BAD_REQUEST,
        "{}",
        removed_project_models.1
    );
    let bytes = fs::read(config.config_dir.join("spark.toml")).unwrap();
    let invalid = request_json(app, "PATCH", "/workspace/api/settings", Some(json!({"expected_revision": saved.1["models"]["revision"], "section": "models", "value": {"provider": "openai", "llm_profile": "SECRET_DO_NOT_EXPOSE"}}))).await;
    assert_eq!(invalid.0, StatusCode::BAD_REQUEST);
    assert!(!invalid.1.to_string().contains("SECRET_DO_NOT_EXPOSE"));
    assert_eq!(
        fs::read(config.config_dir.join("spark.toml")).unwrap(),
        bytes
    );
}

#[tokio::test]
async fn utility_model_settings_http_round_trip_and_clear() {
    let temp = tempfile::tempdir().unwrap();
    let app = build_app(settings(temp.path())).expect("app");
    let read = || request_json(app.clone(), "GET", "/workspace/api/settings", None);
    let initial = read().await.1;
    assert!(initial["utility_models"]["stored"].is_null());
    let patch = |revision: &Value, value: Value| {
        request_json(
            app.clone(),
            "PATCH",
            "/workspace/api/settings",
            Some(
                json!({"expected_revision": revision, "section": "utility_models", "value": value}),
            ),
        )
    };
    let invalid = patch(
        &initial["utility_models"]["revision"],
        json!({"provider": "codex", "reasoning_summary": "sometimes"}),
    )
    .await;
    assert_eq!(invalid.0, StatusCode::BAD_REQUEST, "{}", invalid.1);
    let saved = patch(
        &initial["utility_models"]["revision"],
        json!({"provider": "claude-code", "model": "haiku"}),
    )
    .await;
    assert_eq!(saved.0, StatusCode::OK, "{}", saved.1);
    assert_eq!(saved.1["utility_models"]["stored"]["model"], "haiku");
    assert_eq!(
        read().await.1["utility_models"]["effective"]["provider"],
        "claude-code"
    );
    assert_eq!(read().await.1["models"], saved.1["models"]);
    let cleared = patch(&saved.1["utility_models"]["revision"], Value::Null).await;
    assert_eq!(cleared.0, StatusCode::OK, "{}", cleared.1);
    assert!(read().await.1["utility_models"]["stored"].is_null());
}

#[tokio::test]
async fn conversation_resource_requires_revisions_for_every_model_selector() {
    let temp = tempfile::tempdir().unwrap();
    let config = settings(temp.path());
    crate::shared_store(&config.data_dir)
        .ensure_project_paths("/projects/revisions")
        .unwrap();
    let app = build_app(config).expect("app");
    let uri = "/workspace/api/conversations/revision-chat/settings";
    let read_uri =
        "/workspace/api/settings?conversation_id=revision-chat&project_path=/projects/revisions";
    let initial = request_json(app.clone(), "GET", read_uri, None).await;
    assert_eq!(initial.0, StatusCode::OK);
    let initial_revision = initial.1["models"]["revision"].clone();
    let selectors = [
        json!({"provider": "codex"}),
        json!({"model": "new-model"}),
        json!({"reasoning_effort": "high"}),
        json!({"model_settings": {"provider": "codex"}}),
        json!({"model_settings": null}),
    ];
    for mut payload in selectors.clone() {
        payload["project_path"] = json!("/projects/revisions");
        let response = request_json(app.clone(), "PUT", uri, Some(payload)).await;
        assert_eq!(response.0, StatusCode::BAD_REQUEST, "{:?}", response.1);
        assert!(response.1["detail"]
            .as_str()
            .unwrap()
            .contains("expected_revision"));
    }
    let saved = request_json(
        app.clone(),
        "PUT",
        uri,
        Some(json!({
            "project_path": "/projects/revisions", "expected_revision": initial_revision,
            "provider": "codex", "model": "gpt-5"
        })),
    )
    .await;
    assert_eq!(saved.0, StatusCode::OK, "{:?}", saved.1);
    // Rejected updates leave the stored conversation unchanged.
    let stored = || request_json(app.clone(), "GET", read_uri, None);
    let before = stored().await.1;
    for mut payload in selectors {
        payload["project_path"] = json!("/projects/revisions");
        payload["expected_revision"] = initial_revision.clone();
        let response = request_json(app.clone(), "PUT", uri, Some(payload)).await;
        assert_eq!(response.0, StatusCode::CONFLICT, "{:?}", response.1);
        assert_eq!(stored().await.1, before);
    }
    let read = request_json(app, "GET", read_uri, None).await;
    assert_eq!(
        read.1,
        crate::conversation_payload(&saved.1["changes"])["settings"]
    );
}

#[tokio::test]
async fn scoped_conversation_settings_get_set_and_inherit_use_common_revisions() {
    let temp = tempfile::tempdir().unwrap();
    let config = settings(temp.path());
    crate::shared_store(&config.data_dir)
        .ensure_project_paths("/projects/scoped-chat")
        .unwrap();
    let app = build_app(config).expect("app");
    let uri =
        "/workspace/api/settings?project_path=/projects/scoped-chat&conversation_id=scoped-chat";
    let before = request_json(app.clone(), "GET", uri, None).await;
    assert_eq!(before.0, StatusCode::OK);
    assert_eq!(before.1["models"]["scope"], "conversation");
    let value = json!({"project_path":"/projects/scoped-chat", "conversation_id":"scoped-chat", "model_settings":{"provider":"claude-code", "model":"claude-sonnet"}});
    let payload = json!({"section":"conversation_models", "expected_revision":before.1["models"]["revision"], "value":value});
    let saved = request_json(
        app.clone(),
        "PATCH",
        "/workspace/api/settings",
        Some(payload.clone()),
    )
    .await;
    assert_eq!(saved.0, StatusCode::OK, "{:?}", saved.1);
    assert_eq!(saved.1["models"]["source"], "conversation");
    let stale = request_json(
        app.clone(),
        "PATCH",
        "/workspace/api/settings",
        Some(payload),
    )
    .await;
    assert_eq!(stale.0, StatusCode::CONFLICT);
    let unchanged = request_json(app.clone(), "PATCH", "/workspace/api/settings", Some(json!({"section":"conversation_models", "expected_revision":saved.1["models"]["revision"], "value":{"project_path":"/projects/scoped-chat", "conversation_id":"scoped-chat"}}))).await;
    assert_eq!(unchanged.1, saved.1);
    let inherited = request_json(app.clone(), "PATCH", "/workspace/api/settings", Some(json!({"section":"conversation_models", "expected_revision":saved.1["models"]["revision"], "value":{"project_path":"/projects/scoped-chat", "conversation_id":"scoped-chat", "model_settings":null}}))).await;
    assert_eq!(inherited.0, StatusCode::OK);
    assert_eq!(inherited.1["models"]["source"], "workspace");
    let read = request_json(app, "GET", uri, None).await;
    assert_eq!(read.1, inherited.1);
}

#[tokio::test]
async fn client_preferences_are_isolated_revision_checked_and_validated() {
    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    let mut app = build_app(settings.clone()).expect("app");
    let uri = "/workspace/api/settings?client_id=browser-one";
    let initial = request_json(app.clone(), "GET", uri, None).await;
    assert_eq!(initial.0, StatusCode::OK);
    assert_eq!(
        initial.1["preferences"]["effective"]["editor_sidebar_width"],
        336
    );
    assert_eq!(initial.1["preferences"]["effective"]["show_thinking"], true);
    let payload = json!({"section":"client_preferences", "expected_revision": initial.1["preferences"]["revision"],
        "value":{"client_id":"browser-one", "preferences":{"editor_mode":"files", "editor_sidebar_width":400,
            "show_advanced_controls":true,"expand_child_flows":true,"graph_settings_open":true,"show_thinking":false,
            "runs_scope":"all","triggers_scope":"active","home_sidebar_primary_split_ratio":0.6,"appearance":"dark"}}});
    let saved = request_json(
        app.clone(),
        "PATCH",
        "/workspace/api/settings",
        Some(payload.clone()),
    )
    .await;
    assert_eq!(saved.0, StatusCode::OK, "{saved:?}");
    for (field, expected) in [
        ("home_sidebar_primary_split_ratio", json!(0.6)),
        ("show_advanced_controls", json!(true)),
        ("expand_child_flows", json!(true)),
        ("graph_settings_open", json!(true)),
        ("show_thinking", json!(false)),
        ("runs_scope", json!("all")),
        ("triggers_scope", json!("active")),
        ("appearance", json!("dark")),
        ("editor_mode", json!("files")),
    ] {
        assert_eq!(saved.1["preferences"]["stored"][field], expected);
        // One app per home: the old one releases the home before a restart.
        drop(app);
        app = build_app(settings.clone()).expect("app");
        let restarted = request_json(app.clone(), "GET", uri, None).await;
        assert_eq!(restarted.1["preferences"]["effective"][field], expected);
    }
    let file = settings.config_dir.join("clients/browser-one.toml");
    let original = fs::read(&file).unwrap();
    assert_eq!(
        request_json(
            app.clone(),
            "PATCH",
            "/workspace/api/settings",
            Some(payload)
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    for preferences in [
        json!({"editor_sidebar_width":12}),
        json!({"home_sidebar_primary_split_ratio":-0.1}),
        json!({"home_sidebar_primary_split_ratio":1.1}),
        json!({"home_sidebar_primary_split_ratio":"0.5"}),
        json!({"selected_record":"session-only"}),
        json!({"runs_scope":"unknown"}),
        json!({"triggers_scope":"unknown"}),
        json!({"appearance":"sepia"}),
        json!({"expand_child_flows":"true"}),
    ] {
        let bad = json!({"section":"client_preferences", "expected_revision":saved.1["preferences"]["revision"],
            "value":{"client_id":"browser-one", "preferences":preferences}});
        assert_eq!(
            request_json(app.clone(), "PATCH", "/workspace/api/settings", Some(bad))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(fs::read(&file).unwrap(), original);
    // An unknown mode, such as the old `raw`, falls back to structured.
    let legacy = json!({"section":"client_preferences", "expected_revision":saved.1["preferences"]["revision"],
        "value":{"client_id":"browser-one", "preferences":{"editor_mode":"raw"}}});
    let legacy = request_json(
        app.clone(),
        "PATCH",
        "/workspace/api/settings",
        Some(legacy),
    )
    .await;
    assert_eq!(legacy.0, StatusCode::OK, "{legacy:?}");
    assert_eq!(
        legacy.1["preferences"]["effective"]["editor_mode"],
        "structured"
    );
    let other = request_json(
        app.clone(),
        "GET",
        "/workspace/api/settings?client_id=browser-two",
        None,
    )
    .await;
    assert_eq!(
        other.1["preferences"]["effective"]["editor_mode"],
        "structured"
    );
    assert!(!settings
        .config_dir
        .join("clients/browser-two.toml")
        .exists());
    for bad_scope in [
        "client_id=..%2Fescape",
        "client_id=",
        "client_id=browser-one&project_path=%2Ftmp",
    ] {
        assert_eq!(
            request_json(
                app.clone(),
                "GET",
                &format!("/workspace/api/settings?{bad_scope}"),
                None
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
    }
    drop(app);
    let restarted = build_app(settings).expect("app");
    let read = request_json(restarted, "GET", uri, None).await;
    assert_eq!(
        read.1["preferences"]["stored"],
        legacy.1["preferences"]["stored"]
    );
}

#[tokio::test]
async fn removed_profile_routes_return_not_found_and_settings_omits_profiles() {
    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    let app = build_app(settings.clone()).expect("app");
    for (method, path) in [
        ("GET", "/attractor/api/llm-profiles"),
        ("GET", "/attractor/api/execution-placement-settings"),
        ("PATCH", "/attractor/api/execution-placement-settings"),
    ] {
        let removed = request_json(app.clone(), method, path, None).await;
        assert_eq!(removed.0, StatusCode::NOT_FOUND, "{method} {path}");
    }
    let workspace = request_json(app, "GET", "/workspace/api/settings", None).await;
    assert_eq!(workspace.0, StatusCode::OK);
    assert!(workspace.1.get("llm_profiles").is_none());
    assert!(workspace.1.get("execution_placement").is_none());
    assert!(workspace.1.get("execution_profiles").is_none());
}

#[tokio::test]
async fn file_edited_model_defaults_have_scoped_errors_and_chat_rejects_before_persistence() {
    for group in [
        "provider='nonexistent-provider'",
        "provider='openai'\nmodel='claude-sonnet-4-5'",
        "provider='codex'\nreasoning_summary='invalid'",
        "llm_profile='missing'",
        "provider='openai_compatible'",
    ] {
        let temp = tempfile::tempdir().unwrap();
        let settings = settings(temp.path());
        let project = temp.path().join("project");
        fs::create_dir_all(&project).unwrap();
        let project_path = project.to_string_lossy().into_owned();
        let registry = spark_storage::ProjectRegistry::new(&settings.data_dir);
        registry.register_project(&project_path).unwrap();
        let path = settings.config_dir.join("spark.toml");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, format!("[models]\n{group}\n")).unwrap();
        let app = build_app(settings.clone()).expect("app");
        let read = request_json(app.clone(), "GET", "/workspace/api/settings", None).await;
        assert_eq!(read.0, StatusCode::OK, "{group}: {read:?}");
        assert!(read.1["models"]["effective"].is_null());
        assert!(!read.1["models"]["validation_errors"]
            .as_array()
            .unwrap()
            .is_empty());
        let rejected = request_json(
            app.clone(),
            "POST",
            "/workspace/api/conversations/invalid-defaults/turns",
            Some(json!({
                "project_path": project_path,
                "message": "Hello?"
            })),
        )
        .await;
        assert_eq!(rejected.0, StatusCode::BAD_REQUEST, "{group}: {rejected:?}");
        let persisted = request_json(
            app,
            "GET",
            &format!(
                "/workspace/api/conversations/invalid-defaults?project_path={}",
                crate::encode_query(&project_path)
            ),
            None,
        )
        .await;
        assert_eq!(persisted.0, StatusCode::NOT_FOUND, "{group}: {persisted:?}");
    }
}

/// A final answer as a codex turn reports it.
fn final_answer(text: &str) -> spark_agent_adapter::AgentTurnOutput {
    static ITEMS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let item = ITEMS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut event = spark_common::events::TurnStreamEvent::content_delta(
        spark_common::events::TurnStreamChannel::Assistant,
        text,
    );
    event.kind = spark_common::events::TurnStreamEventKind::ContentCompleted;
    event.phase = Some("final_answer".into());
    event.source.app_turn_id = Some(format!("app-turn-{item}"));
    event.source.item_id = Some(format!("item-{item}"));
    spark_agent_adapter::AgentTurnOutput {
        events: vec![event],
        final_assistant_text: Some(text.into()),
        ..Default::default()
    }
}

/// The next live event, past the keepalives a slow test outlasts.
async fn next_live_event<B, E>(events: &mut B) -> String
where
    B: futures_util::Stream<Item = Result<axum::body::Bytes, E>> + Unpin,
    E: std::fmt::Debug,
{
    use futures_util::StreamExt;
    loop {
        let event = tokio::time::timeout(std::time::Duration::from_secs(120), events.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let event = String::from_utf8(event.to_vec()).unwrap();
        if event != ": keepalive\n\n" {
            return event;
        }
    }
}

/// Nothing but keepalives arrives for a moment.
async fn assert_no_live_event<B, E>(events: &mut B)
where
    B: futures_util::Stream<Item = Result<axum::body::Bytes, E>> + Unpin,
    E: std::fmt::Debug,
{
    use futures_util::StreamExt;
    while let Ok(event) =
        tokio::time::timeout(std::time::Duration::from_millis(50), events.next()).await
    {
        let event = event.unwrap().unwrap();
        assert_eq!(event.as_ref(), b": keepalive\n\n", "unexpected live event");
    }
}

#[tokio::test]
async fn peer_changes_cover_pending_messages_requests_and_deleted_participants() {
    use spark_storage::conversation::NewInboxEvent;

    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    crate::shared_store(&settings.data_dir)
        .ensure_project_paths("/project")
        .unwrap();
    let repo = spark_storage::ConversationRepository::new(crate::shared_store(&settings.data_dir));
    for id in ["a", "b"] {
        repo.touch_conversation(id, "/project").unwrap();
    }
    let live = crate::store_app_default(settings)
        .oneshot(crate::local(
            Request::builder()
                .uri("/workspace/api/live/events?include_peers=true")
                .body(Body::empty())
                .unwrap(),
        ))
        .await
        .unwrap();
    assert_eq!(live.status(), StatusCode::OK);
    let mut events = live.into_body().into_data_stream();
    let check = |frame: String, attention: bool| {
        let event: Value = serde_json::from_str(frame.strip_prefix("data: ").unwrap()).unwrap();
        assert_eq!(event["type"], "peers.changed");
        assert_eq!(event["resource"]["kind"], "peers");
        assert_eq!(event["payload"]["attention_changed"], attention);
    };
    check(next_live_event(&mut events).await, true);

    let mut event = NewInboxEvent {
        id: "message".into(),
        kind: "thread.message".into(),
        source: "a".into(),
        payload: json!({"message": "Hello"}),
    };
    repo.append_inbox_event("b", event.clone())
        .unwrap()
        .unwrap();
    check(next_live_event(&mut events).await, false);
    assert!(repo.inbox_events("b").unwrap()[0].delivered_at.is_none());
    assert_eq!(repo.peer_links().unwrap().len(), 1);
    assert!(repo
        .append_inbox_event("b", event.clone())
        .unwrap()
        .is_none());

    event.id = "request".into();
    event.payload["request"] = json!({"id": "r", "status": "open", "version": 1});
    repo.append_peer_request("b", event.clone(), 0)
        .unwrap()
        .unwrap();
    check(next_live_event(&mut events).await, false);
    repo.delete_conversation("a", "/project").unwrap();
    check(next_live_event(&mut events).await, true);
    assert!(repo.peer_links().unwrap().is_empty());
    assert!(repo.peer_requests(None, false).unwrap().is_empty());

    for (kind, source, status, version) in [
        ("user.request", "b", "open", 1),
        ("user.response", "user", "resolved", 2),
    ] {
        event.id = kind.into();
        event.kind = kind.into();
        event.source = source.into();
        event.payload["request"] = json!({"id": "human", "status": status, "version": version});
        repo.append_inbox_event("b", event.clone())
            .unwrap()
            .unwrap();
        check(next_live_event(&mut events).await, true);
    }

    event.id = "missing-sender-id".into();
    event.kind = "thread.message".into();
    event.source = "peer@other".into();
    event.payload = json!({"sender": {"environment_id": "other"}});
    repo.append_inbox_event("b", event.clone())
        .unwrap()
        .unwrap();
    assert_no_live_event(&mut events).await;

    event.id = "remote".into();
    event.payload = json!({"message": "Hello", "sender": {
        "environment_id": "other", "conversation_id": "remote-chat", "conversation_handle": "peer@other"
    }});
    // A qualified remote handle may also be the recipient's local ID.
    repo.touch_conversation("peer@other", "/project").unwrap();
    for recipient in ["b", "peer@other"] {
        repo.append_inbox_event(recipient, event.clone())
            .unwrap()
            .unwrap();
        check(next_live_event(&mut events).await, false);
        assert!(repo
            .append_inbox_event(recipient, event.clone())
            .unwrap()
            .is_none());
        assert_no_live_event(&mut events).await;
    }

    let create = || {
        repo.create_with_opening_event("child", "/project", Default::default(), Some(event.clone()))
    };
    create().unwrap();
    check(next_live_event(&mut events).await, false);
    assert_eq!(repo.peer_links().unwrap().len(), 3);
    assert!(create().is_err());
    event.id = "self".into();
    event.source = "peer@other".into();
    event.payload = json!({"message": "Local note"});
    repo.append_inbox_event("peer@other", event)
        .unwrap()
        .unwrap();
    assert_no_live_event(&mut events).await;
}

/// Lists models at `uri`, then, for each harness still being checked, waits
/// for the live event announcing its check ended, and lists again.
async fn settled_models<B, E>(app: &axum::Router, uri: &str, events: &mut B) -> Value
where
    B: futures_util::Stream<Item = Result<axum::body::Bytes, E>> + Unpin,
    E: std::fmt::Debug,
{
    let (status, listed, _) = request_json(app.clone(), "GET", uri, None).await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    let checking = |listed: &Value| {
        listed["providers"]
            .as_object()
            .unwrap()
            .iter()
            .filter(|(_, provider)| provider["status"] == "checking")
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>()
    };
    let mut pending = checking(&listed);
    while !pending.is_empty() {
        let event = next_live_event(events).await;
        assert!(event.contains("\"type\":\"harness.checked\""), "{event}");
        pending.retain(|id| !event.contains(&format!("\"provider\":\"{id}\"")));
    }
    let listed = request_json(app.clone(), "GET", uri, None).await.1;
    assert!(checking(&listed).is_empty(), "{listed}");
    listed
}

#[tokio::test]
async fn chat_model_route_exposes_efforts_with_or_without_a_project() {
    use futures_util::StreamExt;
    use std::time::Duration;

    const CHILD: &str = "SPARK_REACHABLE_MODELS_TEST";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "workspace_route_contracts::chat_model_route_exposes_efforts_with_or_without_a_project", "--nocapture"])
            .env_clear().env(CHILD, "1").output().unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let mut settings = settings(temp.path());
    // Cargo puts test executables under <profile>/build/.../out or <profile>/deps.
    let test = std::env::current_exe().unwrap();
    let binaries = test
        .ancestors()
        .find(|dir| dir.ends_with("build") || dir.ends_with("deps"))
        .and_then(Path::parent)
        .expect("Cargo profile directory");
    std::env::set_var(
        "SPARK_CODEX_APP_SERVER_BIN",
        binaries.join("spark-agent-fake-codex-app-server"),
    );
    std::env::set_var(
        "SPARK_CLAUDE_CODE_BIN",
        binaries.join("spark-agent-fake-claude-code"),
    );
    let codex_log = temp.path().join("codex.log");
    let claude_log = temp.path().join("claude.log");
    std::env::set_var("SPARK_FAKE_CODEX_APP_SERVER_LOG", &codex_log);
    std::env::set_var("SPARK_FAKE_CLAUDE_CODE_LOG", &claude_log);
    let runtime = temp.path().join("codex-runtime");
    settings.agents.native.codex_runtime_root = Some(runtime.to_string_lossy().into());
    let app = build_app(settings).expect("app");
    let live = app
        .clone()
        .oneshot(crate::local(
            Request::builder()
                .uri("/workspace/api/live/events?include_settings=true")
                .body(Body::empty())
                .unwrap(),
        ))
        .await
        .unwrap();
    assert_eq!(live.status(), StatusCode::OK);
    let mut events = live.into_body().into_data_stream();
    assert_eq!(events.next().await.unwrap().unwrap(), ": keepalive\n\n");
    let uri = "/workspace/api/projects/chat-models";
    let initial = settled_models(&app, uri, &mut events).await;
    for provider in ["anthropic", "openai", "gemini", "openrouter", "litellm"] {
        assert!(initial["providers"].get(provider).is_none());
        assert!(!initial["models"]
            .as_array()
            .unwrap()
            .iter()
            .any(|model| model["provider"] == provider));
    }
    assert!(initial.get("provider_reasoning_efforts").is_none());
    assert_eq!(
        initial,
        request_json(
            app.clone(),
            "GET",
            "/workspace/api/projects/chat-models?project_path=%2Fproject",
            None
        )
        .await
        .1
    );
    let count_native = || {
        let codex = fs::read_to_string(&codex_log)
            .unwrap()
            .lines()
            .filter(|line| line.contains("model/list"))
            .count();
        let claude = fs::read_to_string(&claude_log)
            .unwrap()
            .lines()
            .filter(|line| *line == "-- invocation --")
            .count();
        (codex, claude)
    };
    assert_eq!(count_native(), (1, 1));
    for _ in 0..3 {
        let status =
            request_json(app.clone(), "GET", "/workspace/api/codex/connection", None).await;
        assert_eq!(status.0, StatusCode::OK);
        assert_eq!(status.1["status"], "disconnected");
        assert_eq!(initial, request_json(app.clone(), "GET", uri, None).await.1);
        assert_eq!(count_native(), (1, 1));
        assert_no_live_event(&mut events).await;
    }
    let view = request_json(app.clone(), "GET", "/workspace/api/settings", None)
        .await
        .1;
    let saved = request_json(
        app.clone(),
        "PATCH",
        "/workspace/api/settings",
        Some(json!({"section":"agents", "expected_revision":view["agents"]["revision"], "value":view["agents"]["stored"]})),
    )
    .await;
    assert_eq!(saved.0, StatusCode::OK, "{}", saved.1);
    let event = next_live_event(&mut events).await;
    assert!(event.contains("settings.changed"), "{event}");
    let refreshed = settled_models(&app, uri, &mut events).await;
    assert_eq!(
        refreshed,
        request_json(app.clone(), "GET", uri, None).await.1
    );
    assert_eq!(count_native(), (2, 2));
    // Completion refreshes without depending on the dialog's status polling.
    let login = request_json(
        app.clone(),
        "POST",
        "/workspace/api/codex/login",
        Some(json!({"method":"browser"})),
    )
    .await;
    assert_eq!(login.0, StatusCode::OK, "{}", login.1);
    for _ in 0..100 {
        let status =
            request_json(app.clone(), "GET", "/workspace/api/codex/connection", None).await;
        if status.1["status"] == "connected" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let event = next_live_event(&mut events).await;
    assert!(event.contains("settings.changed"), "{event}");
    assert!(event.contains("\"section\":\"codex\""), "{event}");
    settled_models(&app, uri, &mut events).await;
    assert_eq!(count_native(), (3, 2));
    request_json(app.clone(), "GET", "/workspace/api/codex/connection", None).await;
    request_json(app.clone(), "GET", uri, None).await;
    assert_eq!(count_native(), (3, 2));
    assert_no_live_event(&mut events).await;
    // An externally completed sign-out is observed by the existing connection check.
    fs::remove_file(runtime.join(".codex/fake-login-complete")).unwrap();
    request_json(app.clone(), "GET", "/workspace/api/codex/connection", None).await;
    let event = next_live_event(&mut events).await;
    assert!(event.contains("settings.changed"), "{event}");
    assert!(event.contains("\"section\":\"codex\""), "{event}");
    settled_models(&app, uri, &mut events).await;
    assert_eq!(count_native(), (4, 2));
    request_json(app.clone(), "GET", "/workspace/api/codex/connection", None).await;
    request_json(app.clone(), "GET", uri, None).await;
    assert_eq!(count_native(), (4, 2));
    assert_no_live_event(&mut events).await;
    assert_eq!(
        request_json(
            app,
            "GET",
            "/workspace/api/projects/chat-models?project_path=",
            None
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn reasoning_controls_round_trip_and_validate_at_settings_scopes() {
    let temp = tempfile::tempdir().unwrap();
    let config = settings(temp.path());
    spark_storage::ProjectRegistry::new(&config.data_dir)
        .register_project("/projects/reasoning")
        .unwrap();
    let app = build_app(config).expect("app");
    let group = json!({"provider":"codex", "model":"future-model", "reasoning_summary":"concise", "service_tier":"fast"});
    for (scope, query) in [
        ("models", ""),
        (
            "conversation_models",
            "?project_path=/projects/reasoning&conversation_id=reasoning-chat",
        ),
    ] {
        let uri = format!("/workspace/api/settings{query}");
        let initial = request_json(app.clone(), "GET", &uri, None).await;
        let value = if scope == "models" {
            group.clone()
        } else {
            json!({"project_path":"/projects/reasoning", "conversation_id":"reasoning-chat", "model_settings":group})
        };
        let saved = request_json(app.clone(), "PATCH", "/workspace/api/settings", Some(json!({"section":scope,"expected_revision":initial.1["models"]["revision"],"value":value}))).await;
        assert_eq!(saved.0, StatusCode::OK, "{scope}: {}", saved.1);
        let read = request_json(app.clone(), "GET", &uri, None).await;
        for field in ["reasoning_summary", "service_tier"] {
            assert_eq!(
                read.1["models"]["effective"][field], group[field],
                "{scope}: {field}"
            );
        }
        for field in ["reasoning_summary", "service_tier"] {
            let mut bad = value.clone();
            let target = if scope == "models" {
                &mut bad
            } else {
                &mut bad["model_settings"]
            };
            target[field] = json!("invalid");
            let rejected = request_json(app.clone(), "PATCH", "/workspace/api/settings", Some(json!({"section":scope,"expected_revision":read.1["models"]["revision"],"value":bad}))).await;
            assert_eq!(
                rejected.0,
                StatusCode::BAD_REQUEST,
                "{scope}: {}",
                rejected.1
            );
            assert!(
                rejected.1.to_string().contains(field),
                "{scope}: {}",
                rejected.1
            );
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn antigravity_usage_route_reports_unregistered_and_reads_registered_harness() {
    use std::os::unix::fs::PermissionsExt as _;

    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    let app = build_app(settings.clone()).expect("app");

    // Without a registered Antigravity harness, the endpoint reports unregistered without error.
    let response = app
        .clone()
        .oneshot(crate::local(
            Request::builder()
                .method("GET")
                .uri("/workspace/api/antigravity/usage")
                .body(Body::empty())
                .unwrap(),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["cache-control"], "no-store");
    let body: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(body, json!({"registered": false, "windows": []}));

    // Register a fake `agy` ACP harness and verify the route returns its parsed windows.
    let script = temp.path().join("agy");
    fs::write(
        &script,
        r#"#!/bin/sh
cat <<'EOF'
{"status":"SUCCESS","num_turns":0,"command":{"name":"usage","data":{"groups":[{"name":"Gemini Models","buckets":[{"window":"5h","remaining_fraction":0.6,"reset_time":"2026-11-21T18:35:29Z"}]}]}}}
EOF
"#,
    )
    .unwrap();
    let mut perms = fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&script, perms).unwrap();
    fs::create_dir_all(&settings.config_dir).unwrap();
    fs::write(
        settings.config_dir.join("spark.toml"),
        format!(
            "schema_version = 1\n\n[agents.acp_harnesses.antigravity]\nname = \"Antigravity\"\nexecutable = {:?}\nargs = [\"acp\"]\npermission_policy = \"allow\"\n",
            script.to_string_lossy()
        ),
    )
    .unwrap();

    let response = app
        .oneshot(crate::local(
            Request::builder()
                .method("GET")
                .uri("/workspace/api/antigravity/usage")
                .body(Body::empty())
                .unwrap(),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["cache-control"], "no-store");
    let body: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(body["registered"], json!(true));
    assert_eq!(body["name"], json!("Antigravity"));
    assert_eq!(body["windows"][0]["label"], json!("5-hour · Gemini Models"));
    assert!((body["windows"][0]["used_percent"].as_f64().unwrap() - 40.0).abs() < 1e-6);
    assert_eq!(
        body["windows"][0]["resets_at"],
        json!("2026-11-21T18:35:29Z")
    );
}

#[tokio::test]
async fn fresh_install_defaults_validate_and_refuse_chat_until_a_model_is_chosen() {
    use spark_common::settings::{ModelSettings, NO_MODEL_SELECTED_ERROR};

    let defaults = ModelSettings::default();
    assert_eq!(defaults.provider, None);
    assert_eq!(defaults.model, None);
    assert!(defaults.validate().is_err());

    let temp = tempfile::tempdir().unwrap();
    let config = settings(temp.path());
    let project = temp.path().join("fresh-project");
    fs::create_dir_all(&project).unwrap();
    let project_path = project.to_string_lossy().into_owned();
    spark_storage::ProjectRegistry::new(&config.data_dir)
        .register_project(&project_path)
        .unwrap();
    let agent = std::sync::Arc::new(GatedAgent::default());
    agent.release();
    let app = crate::owner::build_app_with_agent_turn_backend(config.clone(), agent).expect("app");

    // Fresh install loads workspace settings without validation errors; project-only scope is rejected.
    let (status, workspace, _) =
        request_json(app.clone(), "GET", "/workspace/api/settings", None).await;
    assert_eq!(status, StatusCode::OK, "{workspace}");
    assert!(workspace["models"]["stored"].is_null());
    assert!(workspace["models"]["effective"].is_null());
    assert_eq!(workspace["models"]["validation_errors"], json!([]));

    let (status, project_view, _) = request_json(
        app.clone(),
        "GET",
        &format!(
            "/workspace/api/settings?project_path={}",
            crate::encode_query(&project_path)
        ),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{project_view}");

    // Conversation view reports no model selected rather than invalid defaults.
    let (status, conv_view, _) = request_json(
        app.clone(),
        "GET",
        &format!(
            "/workspace/api/settings?project_path={}&conversation_id=fresh-chat",
            crate::encode_query(&project_path)
        ),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{conv_view}");
    assert!(conv_view["models"]["effective"].is_null());
    assert_eq!(conv_view["models"]["validation_errors"], json!([]));

    // Chat turn with no model chosen anywhere is refused with the choose-a-model error.
    let (turn_status, turn_body, _) = request_json(
        app.clone(),
        "POST",
        "/workspace/api/conversations/fresh-chat/turns",
        Some(json!({
            "project_path": project_path,
            "message": "Hello?"
        })),
    )
    .await;
    assert_eq!(turn_status, StatusCode::BAD_REQUEST, "{turn_body}");
    assert_eq!(turn_body["detail"], NO_MODEL_SELECTED_ERROR);

    // Choosing a model in workspace Settings lets chat succeed; clearing it restores unset defaults cleanly.
    let (save_status, saved, _) = request_json(
        app.clone(),
        "PATCH",
        "/workspace/api/settings",
        Some(json!({
            "expected_revision": workspace["models"]["revision"],
            "section": "models",
            "value": {"provider": "codex", "model": "gpt-codex-test"}
        })),
    )
    .await;
    assert_eq!(save_status, StatusCode::OK, "{saved}");
    assert_eq!(saved["models"]["effective"]["model"], "gpt-codex-test");

    let (ok_status, ok_turn, _) = request_json(
        app.clone(),
        "POST",
        "/workspace/api/conversations/fresh-chat/turns",
        Some(json!({
            "project_path": project_path,
            "message": "Now it works"
        })),
    )
    .await;
    assert_eq!(ok_status, StatusCode::OK, "{ok_turn}");
    assert_eq!(ok_turn["status"], "accepted", "{ok_turn}");

    let (clear_status, cleared, _) = request_json(
        app.clone(),
        "PATCH",
        "/workspace/api/settings",
        Some(json!({
            "expected_revision": saved["models"]["revision"],
            "section": "models",
            "value": null
        })),
    )
    .await;
    assert_eq!(clear_status, StatusCode::OK, "{cleared}");
    assert!(cleared["models"]["stored"].is_null());
    assert!(cleared["models"]["effective"].is_null());
    assert_eq!(cleared["models"]["validation_errors"], json!([]));

    let (after_clear_status, after_clear_body, _) = request_json(
        app,
        "POST",
        "/workspace/api/conversations/fresh-chat-after-clear/turns",
        Some(json!({
            "project_path": project_path,
            "message": "Cleared again"
        })),
    )
    .await;
    assert_eq!(
        after_clear_status,
        StatusCode::BAD_REQUEST,
        "{after_clear_body}"
    );
    assert_eq!(after_clear_body["detail"], NO_MODEL_SELECTED_ERROR);
}

#[tokio::test]
async fn empty_model_settings_group_is_rejected_on_save_and_on_read() {
    let temp = tempfile::tempdir().unwrap();
    let config = settings(temp.path());
    let project = temp.path().join("empty-group-project");
    fs::create_dir_all(&project).unwrap();
    let project_path = project.to_string_lossy().into_owned();
    spark_storage::ProjectRegistry::new(&config.data_dir)
        .register_project(&project_path)
        .unwrap();
    let app = build_app(config.clone()).expect("app");

    let (status, workspace, _) =
        request_json(app.clone(), "GET", "/workspace/api/settings", None).await;
    assert_eq!(status, StatusCode::OK, "{workspace}");
    let workspace_rev = workspace["models"]["revision"]
        .as_str()
        .unwrap()
        .to_string();

    // Saving an empty group is rejected at every scope.
    for (label, payload) in [
        (
            "workspace models",
            json!({"expected_revision": workspace_rev, "section": "models", "value": {}}),
        ),
        (
            "workspace utility_models",
            json!({"expected_revision": workspace_rev, "section": "utility_models", "value": {}}),
        ),
        (
            "conversation_models",
            json!({"expected_revision": "0", "section": "conversation_models", "value": {"conversation_id": "empty-chat", "project_path": project_path, "model_settings": {}}}),
        ),
    ] {
        let (save_status, body, _) = request_json(
            app.clone(),
            "PATCH",
            "/workspace/api/settings",
            Some(payload),
        )
        .await;
        assert_eq!(
            save_status,
            StatusCode::BAD_REQUEST,
            "{label} must reject empty group: {body}"
        );
    }

    let (put_status, put_body, _) = request_json(
        app.clone(),
        "PUT",
        "/workspace/api/conversations/empty-chat/settings",
        Some(json!({
            "project_path": project_path,
            "expected_revision": "0",
            "model_settings": {}
        })),
    )
    .await;
    assert_eq!(put_status, StatusCode::BAD_REQUEST, "{put_body}");

    // Reading hand-edited empty [models] and [utility_models] sections reports validation errors with null repair_defaults.
    fs::create_dir_all(&config.config_dir).unwrap();
    fs::write(
        config.config_dir.join("spark.toml"),
        "schema_version = 1\n\n[models]\n\n[utility_models]\n",
    )
    .unwrap();
    assert!(
        spark_storage::settings::load_core_settings(&config.config_dir.join("spark.toml")).is_err()
    );
    assert!(spark_storage::settings::read_workspace_model_defaults(&config).is_err());

    let (read_status, workspace_bad, _) =
        request_json(app, "GET", "/workspace/api/settings", None).await;
    assert_eq!(read_status, StatusCode::OK, "{workspace_bad}");
    for section in ["models", "utility_models"] {
        assert!(
            workspace_bad[section]["effective"].is_null(),
            "{section}: {workspace_bad}"
        );
        assert!(
            workspace_bad[section]
                .as_object()
                .unwrap()
                .contains_key("repair_defaults"),
            "{section} should include repair_defaults: {workspace_bad}"
        );
        assert!(
            workspace_bad[section]["repair_defaults"].is_null(),
            "{section} repair_defaults should be null: {workspace_bad}"
        );
        assert!(
            !workspace_bad[section]["validation_errors"]
                .as_array()
                .unwrap()
                .is_empty(),
            "{section} should report validation_errors: {workspace_bad}"
        );
    }
}

#[tokio::test]
async fn missing_harness_refusal_wording_for_chat() {
    use spark_common::settings::{NO_HARNESS_SELECTED_ERROR, NO_MODEL_SELECTED_ERROR};

    let temp = tempfile::tempdir().unwrap();
    let config = settings(temp.path());
    let project = temp.path().join("no-harness-project");
    fs::create_dir_all(&project).unwrap();
    let project_path = project.to_string_lossy().into_owned();
    spark_storage::ProjectRegistry::new(&config.data_dir)
        .ensure_project_paths(&project_path)
        .unwrap();
    let app = build_app(config.clone()).expect("app");

    // 1. Chat turn sending only a model (no harness anywhere) says no harness is selected.
    let (model_only_status, model_only_body, _) = request_json(
        app.clone(),
        "POST",
        "/workspace/api/conversations/chat-only-model/turns",
        Some(json!({
            "project_path": project_path,
            "message": "Hello?",
            "model": "gpt-5.4"
        })),
    )
    .await;
    assert_eq!(
        model_only_status,
        StatusCode::BAD_REQUEST,
        "{model_only_body}"
    );
    let model_only_err = model_only_body["detail"].as_str().unwrap();
    assert_eq!(model_only_err, NO_HARNESS_SELECTED_ERROR);
    assert!(!model_only_err.contains("No model is selected."));

    let plain_conv_id = "chat";
    let (plain_turn_status, plain_turn_body, _) = request_json(
        app.clone(),
        "POST",
        &format!("/workspace/api/conversations/{plain_conv_id}/turns"),
        Some(json!({
            "project_path": project_path,
            "message": "Hello?"
        })),
    )
    .await;
    assert_eq!(
        plain_turn_status,
        StatusCode::BAD_REQUEST,
        "{plain_turn_body}"
    );
    assert_eq!(plain_turn_body["detail"], NO_MODEL_SELECTED_ERROR);

    let (status, workspace, _) =
        request_json(app.clone(), "GET", "/workspace/api/settings", None).await;
    assert_eq!(status, StatusCode::OK, "{workspace}");
    let (save_status, saved, _) = request_json(
        app.clone(),
        "PATCH",
        "/workspace/api/settings",
        Some(json!({
            "expected_revision": workspace["models"]["revision"],
            "section": "models",
            "value": {"provider": "codex", "model": "gpt-codex-test"}
        })),
    )
    .await;
    assert_eq!(save_status, StatusCode::OK, "{saved}");

    let (conv_status, conv_view, _) = request_json(
        app,
        "GET",
        &format!(
            "/workspace/api/settings?project_path={}&conversation_id={}",
            crate::encode_query(&project_path),
            crate::encode_query(plain_conv_id),
        ),
        None,
    )
    .await;
    assert_eq!(conv_status, StatusCode::OK, "{conv_view}");
    assert_eq!(conv_view["models"]["source"], "workspace");
    assert_eq!(conv_view["models"]["effective"]["model"], "gpt-codex-test");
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
        let malformed = request_raw(app.clone(), method, uri, "{", Some("application/json")).await;
        assert_eq!(malformed.0, StatusCode::BAD_REQUEST, "{method} {uri}");
        assert!(malformed.1["detail"].is_string(), "{method} {uri}");
    }
}

#[test]
fn blocking_workspace_handlers_do_not_starve_single_worker_runtime() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("single-worker runtime");
    runtime.block_on(async {
        let temp = tempfile::tempdir().expect("tempdir");
        let settings = settings(temp.path());
        write_default_model(&settings);
        let app = build_app(settings.clone()).expect("app");

        // A blocking `/workspace/api/settings` PATCH waiting on the exclusive
        // settings file lock does not starve unrelated routes on a single worker.
        let (settings_status, current_settings, _) =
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

        // Give the spawned PATCH task a turn to reach `lock()`.
        tokio::task::yield_now().await;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(
            !blocking_patch.is_finished(),
            "PATCH /workspace/api/settings should still be waiting on the settings lock"
        );

        for uri in ["/environment", "/workspace/api/projects"] {
            let (status, _, _) = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                request_json(app.clone(), "GET", uri, None),
            )
            .await
            .unwrap_or_else(|_| panic!("{uri} starved behind blocking workspace settings PATCH"));
            assert_eq!(status, StatusCode::OK, "{uri}");
        }

        drop(lock_file);
        let (patch_status, _, _) =
            tokio::time::timeout(std::time::Duration::from_secs(5), blocking_patch)
                .await
                .expect("settings PATCH finished after unlock")
                .expect("settings PATCH join");
        assert_eq!(patch_status, StatusCode::OK);
    });
}

#[tokio::test]
async fn board_browsing_is_bounded_project_scoped_and_stateless() {
    use super::environment_auth_route_contracts::agent_request as api;
    let temp = tempfile::tempdir().unwrap();
    let cfg = settings(temp.path());
    let app = crate::store_app_default(cfg.clone());
    let owner = fs::read_to_string(cfg.runtime_dir.join("owner.token")).unwrap();
    let store = crate::shared_store(&cfg.data_dir);
    let project = |name| {
        fs::create_dir_all(temp.path().join(name)).unwrap();
        store
            .ensure_project_paths(temp.path().join(name).to_str().unwrap())
            .unwrap()
            .project_path
    };
    let here = project("One");
    let there = project("Two");
    let board = "/workspace/api/board";
    let query = format!("project_path={}", crate::encode_query(&here));
    let ok = StatusCode::OK;
    for body in [
        json!({"subject":"  ", "message":"hello"}),
        json!({"subject":"Hello", "message":" "}),
        json!({"subject":"Hello", "message":"🦉".repeat(4097)}),
        json!({"subject":"Hello", "message":"hello","author":"forged"}),
    ] {
        let mut body = body;
        body["project_path"] = json!(here);
        api(&app, &owner, "POST", board, body, StatusCode::BAD_REQUEST).await;
    }
    for (id, path, subject) in [
        (1, &here, "Loans"),
        (2, &here, "Dates"),
        (3, &there, "Loans"),
    ] {
        let result = api(
            &app,
            &owner,
            "POST",
            board,
            json!({"project_path":path,"subject":subject,"message":"Details"}),
            ok,
        )
        .await;
        assert_eq!(result, json!({"id":id}));
    }
    for (id, text) in [(4, "First"), (5, "Insurance 20%"), (6, "Last")] {
        let result = api(
            &app,
            &owner,
            "POST",
            &format!("{board}/1/replies"),
            json!({"project_path":here,"message":text}),
            ok,
        )
        .await;
        assert_eq!(result, json!({"id":id,"notification_errors":[]}));
    }
    for id in [3, 4, 999] {
        api(
            &app,
            &owner,
            "GET",
            &format!("{board}/{id}?{query}"),
            Value::Null,
            StatusCode::NOT_FOUND,
        )
        .await;
        api(
            &app,
            &owner,
            "POST",
            &format!("{board}/{id}/replies"),
            json!({"project_path":here,"message":"test"}),
            StatusCode::NOT_FOUND,
        )
        .await;
    }
    for path in [
        "?limit=0",
        "?limit=101",
        "/1?last=101",
        "/1?after=2&before=4",
        "/1?before=-1",
    ] {
        api(
            &app,
            &owner,
            "GET",
            &format!("{board}{path}&{query}"),
            Value::Null,
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
    for (filter, expected, more) in [
        ("limit=1", 1, true),
        ("before=6", 2, false),
        ("q=loans", 1, false),
        ("q=insurance%2020%25", 1, false),
    ] {
        let list = api(
            &app,
            &owner,
            "GET",
            &format!("{board}?{query}&{filter}"),
            Value::Null,
            ok,
        )
        .await;
        let topics = list["topics"].as_array().unwrap();
        assert_eq!(topics.len(), 1);
        assert_eq!(topics[0]["id"], expected);
        assert_eq!(topics[0]["author"], "user");
        assert!(topics[0].get("message").is_none());
        assert_eq!(list["has_more"], more);
    }
    for (filter, ids, more) in [
        ("last=2", vec![5, 6], true),
        ("before=5", vec![4], false),
        ("after=4&last=1", vec![5], true),
        ("after=6", vec![], false),
        ("last=2", vec![5, 6], true),
    ] {
        let result = api(
            &app,
            &owner,
            "GET",
            &format!("{board}/1?{query}&{filter}"),
            Value::Null,
            ok,
        )
        .await;
        assert_eq!(result["message"], "Details");
        assert_eq!(result["topic"]["last_id"], 6);
        assert_eq!(result["topic"]["reply_count"], 3);
        assert_eq!(result["has_more"], more);
        assert_eq!(
            result["replies"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["id"].as_i64().unwrap())
                .collect::<Vec<_>>(),
            ids
        );
    }
}

#[tokio::test]
async fn board_authors_and_follows_use_authenticated_conversations() {
    use super::environment_auth_route_contracts::agent_request as api;
    use spark_agent_adapter::AgentSession;
    use spark_storage::environment::EnvironmentRepository;

    let temp = tempfile::tempdir().unwrap();
    let cfg = settings(temp.path());
    let app = crate::store_app_default(cfg.clone());
    let store = crate::shared_store(&cfg.data_dir);
    fs::create_dir_all(&cfg.project_root).unwrap();
    let project = store
        .ensure_project_paths(cfg.project_root.to_str().unwrap())
        .unwrap()
        .project_path;
    let other = store
        .ensure_project_paths(temp.path().to_str().unwrap())
        .unwrap()
        .project_path;
    let repo = spark_storage::ConversationRepository::new(store.clone());
    repo.touch_conversation("reader", &project).unwrap();
    repo.set_inbox_paused("reader", &project, true).unwrap();
    let agent = store
        .agent_tokens
        .token(AgentSession::Conversation("reader".into()))
        .unwrap();
    let owner = fs::read_to_string(cfg.runtime_dir.join("owner.token")).unwrap();
    let env = EnvironmentRepository::new(&cfg.data_dir);
    let (code, _) = env.create_pairing_code("peer").unwrap();
    let (_, peer) = env.pair(&code, "peer").unwrap().unwrap();
    let board = "/workspace/api/board";
    let ok = StatusCode::OK;
    let post = json!({"project_path":project,"subject":"Opening","message":"Check date"});
    api(
        &app,
        &peer,
        "POST",
        board,
        post.clone(),
        StatusCode::FORBIDDEN,
    )
    .await;
    let mut foreign = post.clone();
    foreign["project_path"] = json!(other);
    api(&app, &agent, "POST", board, foreign, StatusCode::FORBIDDEN).await;
    let binding = format!(
        "{board}/binding?project_path={}",
        crate::encode_query(&other)
    );
    assert_eq!(
        api(&app, &agent, "GET", &binding, Value::Null, ok).await["can_post"],
        false
    );
    let topic = api(&app, &agent, "POST", board, post, ok).await;
    assert_eq!(topic["id"], 1);
    let path = format!("{board}/1?project_path={}", crate::encode_query(&project));
    let read = api(&app, &peer, "GET", &path, Value::Null, ok).await;
    assert_eq!(read["can_post"], false);
    assert_eq!(
        read["topic"]["author"],
        repo.find_conversation_handle("reader").unwrap().unwrap()
    );
    let trigger = api(
        &app,
        &agent,
        "POST",
        "/workspace/api/triggers",
        json!({
            "project_path": project,
            "name": "Watch",
            "source_type": "board_reply",
            "source": {"topic_id": 1},
            "action": {"mode": "conversation", "conversation_id": "reader"},
            "enabled": true,
        }),
        ok,
    )
    .await;
    assert_eq!(trigger["enabled"], true, "{trigger}");
    let replies = format!("{board}/1/replies");
    let body = json!({"project_path":project,"message":"Discussion only"});
    let (code, _) = env.create_pairing_code("paired").unwrap();
    let (_, paired) = env
        .pair_environment(
            &code,
            "paired",
            Some("04773d11-5c42-45cd-8790-c8192bd33135".into()),
        )
        .unwrap()
        .unwrap();
    for invalid in ["user", "guest-name@elsewhere", "", "Not a handle"] {
        let mut claimed = body.clone();
        claimed["sender_handle"] = json!(invalid);
        api(
            &app,
            &paired,
            "POST",
            &replies,
            claimed,
            StatusCode::FORBIDDEN,
        )
        .await;
    }
    let mut claimed = body.clone();
    claimed["environment_id"] = json!("elsewhere");
    api(
        &app,
        &paired,
        "POST",
        &replies,
        claimed,
        StatusCode::BAD_REQUEST,
    )
    .await;
    api(
        &app,
        &peer,
        "POST",
        &replies,
        body.clone(),
        StatusCode::FORBIDDEN,
    )
    .await;
    api(&app, &agent, "POST", &replies, body.clone(), ok).await;
    assert!(repo.inbox_events("reader").unwrap().is_empty());
    let result = api(&app, &owner, "POST", &replies, body.clone(), ok).await;
    assert_eq!(result, json!({"id":3,"notification_errors":[]}));
    let events = repo.pending_inbox_events("reader").unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].payload["source_payload"],
        json!({"author":"user","topic_id":1,"reply_id":3})
    );
    repo.delete_conversation("reader", &project).unwrap();
    let result = api(&app, &owner, "POST", &replies, body, ok).await;
    assert_eq!(result["notification_errors"].as_array().unwrap().len(), 1);
    assert_eq!(
        api(&app, &owner, "GET", &path, Value::Null, ok).await["topic"]["reply_count"],
        3
    );
    let result = api(
        &app,
        &paired,
        "POST",
        &replies,
        json!({"project_path":project,"message":"Hello"}),
        ok,
    )
    .await;
    assert_eq!(
        result["notification_errors"],
        json!(["Check the board host's triggers for details."])
    );
}
