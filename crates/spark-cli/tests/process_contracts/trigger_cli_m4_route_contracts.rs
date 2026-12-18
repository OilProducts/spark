use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::{json, Map, Value};
use spark_common::settings::SparkSettings;
use spark_http::build_app;
use spark_storage::{TriggerAction, TriggerDefinition, TriggerRepositories};
use tokio::task::JoinHandle;

fn owner_token(root: &Path) -> String {
    fs::read_to_string(root.join("spark-home/runtime/owner.token")).unwrap()
}

fn spark_bin() -> &'static str {
    env!("CARGO_BIN_EXE_spark")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn trigger_cli_exercises_real_m4_routes_and_storage_effects() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    write_flow(&settings, "ops/run");
    let project_dir = registered_project(&settings, &temp.path().join("project"));
    let project = project_dir.as_str();
    let org = spark_common::project::definitions_dir(Path::new(project));
    let server = spawn_server(settings.clone()).await;

    let create_payload = temp.path().join("trigger-create.json");
    fs::write(
        &create_payload,
        json!({
            "name": "Compat webhook",
            "source_type": "webhook",
            "action": {
                "flow_name": "ops/run",
                "static_context": {"origin": "compat"}
            },
            "source": {}
        })
        .to_string(),
    )
    .expect("write create payload");
    let created = run_spark(
        temp.path(),
        [
            "trigger",
            "create",
            "--project",
            project,
            "--json",
            create_payload.to_str().expect("create path"),
            "--base-url",
            server.base_url.as_str(),
        ],
    );
    assert_eq!(created.status.code(), Some(0), "{}", stderr(&created));
    let created_payload: Value = serde_json::from_slice(&created.stdout).expect("created json");
    assert_eq!(created_payload["name"], "Compat webhook");
    assert_eq!(created_payload["source_type"], "webhook");
    assert!(created_payload["source"]["secret_hash"].is_null());
    assert!(
        created_payload["webhook_secret"]
            .as_str()
            .expect("webhook secret")
            .len()
            == 32
    );
    assert_eq!(created_payload["project_path"], project);
    let trigger_id = created_payload["id"]
        .as_str()
        .expect("trigger id")
        .to_string();
    let repositories = TriggerRepositories::from_settings(&settings);
    assert!(org.join(format!("triggers/{trigger_id}.toml")).exists());
    assert!(repositories
        .runtime_state(project)
        .unwrap()
        .get(&trigger_id)
        .unwrap()
        .is_some());

    let listed = run_spark(
        temp.path(),
        [
            "trigger",
            "list",
            "--project",
            project,
            "--text",
            "--base-url",
            server.base_url.as_str(),
        ],
    );
    assert_eq!(listed.status.code(), Some(0), "{}", stderr(&listed));
    assert!(stdout(&listed).contains(&format!("  project={project} enabled=true")));

    let described = run_spark(
        temp.path(),
        [
            "trigger",
            "get",
            trigger_id.as_str(),
            "--project",
            project,
            "--text",
            "--base-url",
            server.base_url.as_str(),
        ],
    );
    assert_eq!(described.status.code(), Some(0), "{}", stderr(&described));
    let described_stdout = stdout(&described);
    assert!(described_stdout.contains(&format!("ID: {trigger_id}\n")));
    assert!(described_stdout.contains("Source Type: webhook\n"));
    assert!(described_stdout.contains(&format!("Project: {project}\n")));
    assert!(!described_stdout.contains("Project Target"));
    assert!(described_stdout.contains("Last Fired: (never)\n"));
    assert!(!described_stdout.contains("Webhook Secret:"));

    let update_payload = temp.path().join("trigger-update.json");
    fs::write(
        &update_payload,
        json!({"expected_revision": created_payload["revision"], "name": "Compat webhook updated", "regenerate_webhook_secret": true}).to_string(),
    )
    .expect("write update payload");
    let updated = run_spark(
        temp.path(),
        [
            "trigger",
            "update",
            trigger_id.as_str(),
            "--project",
            project,
            "--json",
            update_payload.to_str().expect("update path"),
            "--base-url",
            server.base_url.as_str(),
        ],
    );
    assert_eq!(updated.status.code(), Some(0), "{}", stderr(&updated));
    let updated_payload: Value = serde_json::from_slice(&updated.stdout).expect("updated json");
    assert_eq!(updated_payload["name"], "Compat webhook updated");
    assert!(
        updated_payload["webhook_secret"]
            .as_str()
            .expect("updated webhook secret")
            .len()
            == 32
    );

    let deleted = run_spark(
        temp.path(),
        [
            "trigger",
            "delete",
            trigger_id.as_str(),
            "--project",
            project,
            "--expected-revision",
            updated_payload["revision"].as_str().unwrap(),
            "--base-url",
            server.base_url.as_str(),
        ],
    );
    assert_eq!(deleted.status.code(), Some(0), "{}", stderr(&deleted));
    let deleted_payload: Value = serde_json::from_slice(&deleted.stdout).expect("deleted json");
    assert_eq!(
        deleted_payload,
        json!({"id": trigger_id, "status": "deleted", "project_path": project})
    );
    assert!(repositories
        .definitions(project)
        .unwrap()
        .get(&trigger_id)
        .expect("read deleted trigger")
        .is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn trigger_cli_real_routes_preserve_protected_and_validation_errors() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    write_flow(&settings, "ops/run");
    let project_dir = registered_project(&settings, &temp.path().join("project"));
    let project = project_dir.as_str();
    let definitions = TriggerRepositories::from_settings(&settings)
        .definitions(project)
        .unwrap();
    definitions
        .put(&protected_definition("trigger-protected"))
        .expect("protected definition");
    let server = spawn_server(settings.clone()).await;

    let protected_delete = run_spark(
        temp.path(),
        [
            "trigger",
            "delete",
            "trigger-protected",
            "--project",
            project,
            "--expected-revision",
            "protected",
            "--base-url",
            server.base_url.as_str(),
        ],
    );
    assert_eq!(protected_delete.status.code(), Some(1));
    assert_eq!(stdout(&protected_delete), "");
    assert_eq!(
        stderr(&protected_delete),
        format!(
            "{{\"ok\": false, \"error\": \"Protected triggers cannot be deleted.\", \"exit_code\": 1, \"status_code\": 400, \"target\": \"{}\", \"target_source\": \"flag\"}}\n",
            server.base_url
        )
    );

    let protected_update_payload = temp.path().join("protected-update.json");
    fs::write(
        &protected_update_payload,
        json!({"expected_revision": definitions.get("trigger-protected").unwrap().unwrap().revision, "action": {"static_context": {"changed": true}}}).to_string(),
    )
    .expect("write protected update payload");
    let protected_update = run_spark(
        temp.path(),
        [
            "trigger",
            "update",
            "trigger-protected",
            "--project",
            project,
            "--json",
            protected_update_payload
                .to_str()
                .expect("protected update path"),
            "--base-url",
            server.base_url.as_str(),
        ],
    );
    assert_eq!(protected_update.status.code(), Some(1));
    assert_eq!(
        stderr(&protected_update),
        format!(
            "{{\"ok\": false, \"error\": \"Protected triggers do not allow static context changes.\", \"exit_code\": 1, \"status_code\": 400, \"target\": \"{}\", \"target_source\": \"flag\"}}\n",
            server.base_url
        )
    );

    let unknown_flow_payload = temp.path().join("unknown-flow.json");
    fs::write(
        &unknown_flow_payload,
        json!({
            "name": "Unknown flow",
            "source_type": "webhook",
            "action": {"flow_name": "missing"},
            "source": {}
        })
        .to_string(),
    )
    .expect("write unknown flow payload");
    let unknown_flow = run_spark(
        temp.path(),
        [
            "trigger",
            "create",
            "--project",
            project,
            "--json",
            unknown_flow_payload.to_str().expect("unknown flow path"),
            "--base-url",
            server.base_url.as_str(),
        ],
    );
    // Saved but not activated: the reason is in its state.
    assert_eq!(
        unknown_flow.status.code(),
        Some(0),
        "{}",
        stderr(&unknown_flow)
    );
    let unknown_flow: Value = serde_json::from_slice(&unknown_flow.stdout).unwrap();
    assert_eq!(unknown_flow["enabled"], false);
    assert_eq!(
        unknown_flow["state"]["activation_error"],
        "Unknown flow: missing"
    );
    assert!(definitions
        .get("trigger-protected")
        .expect("read protected trigger")
        .is_some());

    let missing_project = run_spark(
        temp.path(),
        [
            "trigger",
            "get",
            "trigger-protected",
            "--base-url",
            server.base_url.as_str(),
        ],
    );
    assert_ne!(missing_project.status.code(), Some(0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn flow_validate_through_the_api_reports_an_invalid_project_copy_without_bundled_fallback() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    write_flow(&settings, "ops/run");
    let project = registered_project(&settings, &temp.path().join("project"));
    let copy = spark_common::project::definitions_dir(Path::new(&project)).join("flows/ops/run");
    fs::create_dir_all(&copy).expect("copy dir");
    fs::write(
        copy.join("flow.md"),
        "---\ntype: Flow\nid: old\nschema_version: '1'\n---\n",
    )
    .expect("flow.md");
    fs::write(
        copy.join("start.md"),
        "---\ntype: start\nroutes:\n- to: done\n  condition: outcome=success\n---\n",
    )
    .expect("start.md");
    let copy = copy
        .canonicalize()
        .expect("canonical")
        .display()
        .to_string();
    let server = spawn_server(settings).await;
    let validate = |extra: &[&str]| {
        let mut args = vec![
            "flow",
            "validate",
            "ops/run",
            "--project",
            project.as_str(),
            "--base-url",
            server.base_url.as_str(),
        ];
        args.extend_from_slice(extra);
        let output = run_spark(temp.path(), args);
        assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
        stdout(&output)
    };

    let payload: Value = serde_json::from_str(&validate(&[])).expect("validation JSON");
    assert_eq!(payload["status"], "validation_error", "{payload}");
    assert_eq!(payload["path"], copy.as_str());
    let error = payload["error"].as_str().expect("error");
    assert!(error.contains(&copy), "{payload}");
    assert!(error.contains("convert this flow's routes"), "{payload}");

    let text = validate(&["--text"]);
    assert!(text.contains(&format!("Path: {copy}")), "{text}");
    assert!(text.contains("convert this flow's routes"), "{text}");
}

/// How `env-b` answers discovery: only for `/b/repo`, and by flow name.
async fn discovery_peer(uri: axum::http::Uri) -> axum::response::Response {
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    let flow_md = "---\ntype: Flow\nid: implement-change\ntitle: Implement Change\nschema_version: '2'\ninputs:\n- key: context.request.change\n  label: Change\n  description: What to change.\n  required: true\n---\n";
    let detail = |status: StatusCode, detail: &str| {
        (status, axum::Json(json!({"detail": detail}))).into_response()
    };
    let target = uri.to_string();
    if target == "/workspace/api/flows?project_path=%2Fb%2Frepo" {
        return axum::Json(json!([
            {"name": "software-development/implement-change", "title": "Implement Change",
             "description": "Builds one change."},
            {"name": "ops/run", "title": "ops/run", "description": ""},
        ]))
        .into_response();
    }
    let flow = target
        .strip_prefix("/workspace/api/flows/")
        .and_then(|rest| rest.strip_suffix("/files?project_path=%2Fb%2Frepo"));
    match flow {
        Some("software-development%2Fimplement-change") => axum::Json(json!({
            "name": "software-development/implement-change",
            "files": [{"name": "flow.md", "content": flow_md}],
        }))
        .into_response(),
        Some("missing") => detail(StatusCode::NOT_FOUND, "Unknown flow: missing"),
        Some("revoked") => detail(StatusCode::FORBIDDEN, "Revoked token."),
        Some("starting") => detail(StatusCode::SERVICE_UNAVAILABLE, "Peer is starting."),
        Some("plain") => "all good".into_response(),
        _ => detail(StatusCode::IM_A_TEAPOT, &target),
    }
}

fn link(settings: &SparkSettings, environment_id: &str, origin: &str) {
    spark_storage::environment::EnvironmentRepository::new(&settings.data_dir)
        .save_link(
            &spark_storage::environment::EnvironmentLink {
                environment_id: environment_id.into(),
                origin: origin.into(),
                label: environment_id.into(),
                cert_sha256: None,
                created_at: spark_storage::environment::now(),
            },
            "peer-token",
        )
        .expect("save link");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn linked_flow_discovery_prints_the_peers_flows_and_exits_nonzero_on_its_failures() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let peer = serve(
        axum::Router::new().fallback(|uri: axum::http::Uri| async move {
            (
                [("x-spark-environment-id", "env-b")],
                discovery_peer(uri).await,
            )
        }),
    )
    .await;
    link(&settings, "env-b", &peer.base_url);
    let server = spawn_server(settings.clone()).await;
    let on_b = |args: &[&'static str]| {
        let mut args = args.to_vec();
        args.extend(["--environment", "env-b", "--project", "/b/repo"]);
        args.extend(["--base-url", server.base_url.as_str()]);
        run_spark(temp.path(), args)
    };

    let listed = on_b(&["flow", "list", "--text"]);
    assert_eq!(listed.status.code(), Some(0), "{}", stderr(&listed));
    assert_eq!(
        stdout(&listed),
        "software-development/implement-change: Implement Change\n  Builds one change.\nops/run\n"
    );
    let inputs = on_b(&[
        "flow",
        "get",
        "software-development/implement-change",
        "--inputs",
    ]);
    assert_eq!(inputs.status.code(), Some(0), "{}", stderr(&inputs));
    assert_eq!(
        serde_json::from_slice::<Value>(&inputs.stdout).expect("inputs json"),
        json!([{
            "key": "context.request.change",
            "label": "Change",
            "type": "string",
            "description": "What to change.",
            "required": true,
        }])
    );

    for (flow, exit, status, says) in [
        ("missing", 3, 404, "Unknown flow: missing"),
        ("revoked", 1, 403, "link it again"),
        ("starting", 1, 503, "Peer is starting."),
        ("plain", 1, 503, "answered 200 with a body that is not JSON"),
    ] {
        let failed = on_b(&["flow", "get", flow, "--inputs"]);
        assert_eq!(
            failed.status.code(),
            Some(exit),
            "{flow}: {}",
            stderr(&failed)
        );
        assert!(failed.stdout.is_empty(), "{flow}: {}", stdout(&failed));
        let error: Value = serde_json::from_slice(&failed.stderr).expect("stderr json");
        assert_eq!(error["status_code"], status, "{flow}: {error}");
        assert!(
            error["error"].as_str().expect("error").contains(says),
            "{flow}: {error}"
        );
    }
}

/// The CLI gives up on a request after 30 s; a server gives a linked
/// environment 20 s, so a stalled peer is reported, by name, first.
// ponytail: waits out the real 20 s peer limit; add a timeout seam if this
// test's run time starts to matter.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stalled_linked_environment_is_reported_before_the_cli_gives_up() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    // Accepts connections, through its backlog, and never answers them.
    let stalled = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let origin = format!("http://{}", stalled.local_addr().expect("address"));
    link(&settings, "env-b", &origin);
    let server = spawn_server(settings.clone()).await;

    let started = std::time::Instant::now();
    let base_url = server.base_url.clone();
    let home = temp.path().to_path_buf();
    let listed = tokio::task::spawn_blocking(move || {
        run_spark(
            &home,
            [
                "flow",
                "list",
                "--environment",
                "env-b",
                "--text",
                "--base-url",
                &base_url,
            ],
        )
    })
    .await
    .expect("spark");
    let elapsed = started.elapsed();

    assert_eq!(listed.status.code(), Some(1), "{}", stderr(&listed));
    assert!(listed.stdout.is_empty(), "{}", stdout(&listed));
    let error: Value = serde_json::from_slice(&listed.stderr).expect("stderr json");
    assert_eq!(error["status_code"], 503, "{error}");
    let message = error["error"].as_str().expect("error");
    assert!(message.starts_with(&origin), "{message}");
    assert!(message.contains("did not answer within 20s"), "{message}");
    assert!(
        elapsed >= std::time::Duration::from_secs(20)
            && elapsed < std::time::Duration::from_secs(30),
        "{elapsed:?}"
    );
    drop(stalled);
}

struct TestServer {
    base_url: String,
    handle: JoinHandle<()>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn spawn_server(settings: SparkSettings) -> TestServer {
    serve(build_app(settings).expect("app")).await
}

async fn serve(app: axum::Router) -> TestServer {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind server");
    let base_url = spark_http::listener_url(listener.local_addr().expect("local addr"));
    let handle = tokio::spawn(async move {
        let _ = spark_http::serve(listener, app, std::future::pending()).await;
    });
    TestServer { base_url, handle }
}

fn run_spark<'a>(home: &Path, args: impl IntoIterator<Item = &'a str>) -> Output {
    Command::new(spark_bin())
        .args(args)
        .env_clear()
        .env("HOME", home)
        .env("SPARK_HOME", home.join("spark-home"))
        .output()
        .expect("run spark")
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("stdout utf8")
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("stderr utf8")
}

fn protected_definition(id: &str) -> TriggerDefinition {
    TriggerDefinition {
        revision: String::new(),
        project_path: String::new(),
        id: id.to_string(),
        name: "Protected".to_string(),
        protected: true,
        source_type: "webhook".to_string(),
        action: TriggerAction {
            mission_id: None,
            conversation_id: None,
            message: None,
            role: None,
            mode: "static".to_string(),
            flow_name: "ops/run".to_string(),
            static_context: Map::from_iter([("origin".to_string(), json!("compat"))]),
        },
        source: Map::new(),
        created_at: "2026-06-22T16:16:08Z".to_string(),
        updated_at: "2026-06-22T16:16:08Z".to_string(),
    }
}

/// Registers the project. Returns the registered project path.
fn registered_project(settings: &SparkSettings, project: &Path) -> String {
    fs::create_dir_all(project).expect("project dir");
    spark_storage::ProjectRegistry::new(settings.data_dir.clone())
        .ensure_project_paths(&project.to_string_lossy())
        .expect("register project")
        .project_path
}

fn write_flow(settings: &SparkSettings, name: &str) {
    crate::write_flow_json(
        &settings.bundled_dir().join("flows").join(name),
        json!({
            "schema_version": "2",
            "id": "trigger-flow",
            "title": "Trigger Flow",
            "nodes": {
                "start": {
                    "kind": "start",
                    "config": {"kind": "start"},
                    "routes": {"next": {"to": "done", "description": "Enter the first workflow step."}},
                },
                "done": {
                    "kind": "exit",
                    "config": {"kind": "exit", "result": {"name": "completed", "outcome": "success"}},
                },
            },
        }),
    );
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
    fs::create_dir_all(&settings.config_dir).expect("config dir");
    fs::write(
        settings.config_dir.join("spark.toml"),
        "[models]\nprovider = \"codex\"\nmodel = \"test-model\"\n",
    )
    .expect("spark.toml");
    settings
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mission_cli_and_ui_http_share_revisions_and_durable_records() {
    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    let project = temp.path().join("project");
    fs::create_dir_all(&project).unwrap();
    let project = project.to_str().unwrap();
    // Mission turns run on an agent that answers without spawning a real CLI.
    let server = serve(
        spark_http::build_app_with_agent_turn_backend(
            settings.clone(),
            std::sync::Arc::new(QuietAgent),
        )
        .expect("app"),
    )
    .await;
    let payload_file = temp.path().join("mission.json");
    fs::write(
        &payload_file,
        json!({"fields":{"title":"Mission from CLI","description":"First line\nSecond line"}})
            .to_string(),
    )
    .unwrap();
    let output = run_spark(
        temp.path(),
        [
            "mission",
            "create",
            "--project",
            project,
            "--json",
            payload_file.to_str().unwrap(),
            "--base-url",
            &server.base_url,
        ],
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let created: Value = serde_json::from_slice(&output.stdout).unwrap();
    let id = created["id"].as_str().unwrap();
    let client = reqwest::Client::new();
    let url = format!("{}/workspace/api/missions/{id}", server.base_url);
    let response = client
        .patch(&url)
        .query(&[("project_path", project)])
        .json(&json!({"revision":created["revision"],"fields":{"archived":true},"actor":"human"}))
        .bearer_auth(owner_token(temp.path()))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let output = run_spark(
        temp.path(),
        [
            "mission",
            "get",
            id,
            "--project",
            project,
            "--base-url",
            &server.base_url,
        ],
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let mission: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(mission["fields"]["archived"], true);
    assert_eq!(mission["status"], "draft");
    assert_eq!(mission["activity"][0]["actor"], "assistant");
    assert_eq!(mission["activity"][1]["actor"], "human");
    fs::write(
        &payload_file,
        json!({"revision":1,"fields":{"title":"Stale overwrite"}}).to_string(),
    )
    .unwrap();
    let output = run_spark(
        temp.path(),
        [
            "mission",
            "update",
            id,
            "--project",
            project,
            "--json",
            payload_file.to_str().unwrap(),
            "--base-url",
            &server.base_url,
        ],
    );
    assert_ne!(output.status.code(), Some(0));
    let output = run_spark(
        temp.path(),
        [
            "mission",
            "list",
            "--project",
            project,
            "--base-url",
            &server.base_url,
        ],
    );
    let listed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(listed["missions"][0]["revision"], 2);
    assert_eq!(listed["missions"][0]["fields"]["title"], "Mission from CLI");
    assert_eq!(listed.as_object().unwrap().len(), 1);
    for key in [
        "stage",
        "hooks",
        "priority",
        "acceptance_criteria",
        "next_action",
        "blocked",
        "needs_input",
        "conversations",
        "artifacts",
        "runs",
        "state",
    ] {
        fs::write(
            &payload_file,
            json!({"revision":2,"fields":{key:null}}).to_string(),
        )
        .unwrap();
        let output = run_spark(
            temp.path(),
            [
                "mission",
                "update",
                id,
                "--project",
                project,
                "--json",
                payload_file.to_str().unwrap(),
                "--base-url",
                &server.base_url,
            ],
        );
        assert_ne!(output.status.code(), Some(0), "{key}");
    }
    let project_id = spark_storage::ProjectRegistry::new(&settings.data_dir)
        .ensure_project_paths(project)
        .unwrap()
        .project_id;
    assert_eq!(
        spark_storage::workspace_records::RecordRepository::missions(
            &settings.data_dir,
            &project_id
        )
        .read(id)
        .unwrap()
        .unwrap()["activity"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let mission_cli = |args: &[&str]| {
        let mut argv = vec!["mission"];
        argv.extend_from_slice(args);
        argv.extend_from_slice(&[id, "--project", project, "--base-url", &server.base_url]);
        let output = run_spark(temp.path(), argv);
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let started = mission_cli(&["start"]);
    assert_eq!(started["conversation_id"], id);
    assert!(started["started_at"].is_string());
    let waiting = mission_cli(&["wait", "--reason", "Review pending"]);
    assert_eq!(waiting["wait_reason"], "Review pending");
    registered_project(&settings, Path::new(project));
    let mission_action = serde_json::json!({"name":"Review watcher", "source_type":"schedule", "action":{"mode":"mission","mission_id":id},"source":{"kind":"interval","interval_seconds":300}}).to_string();
    let action_file = temp.path().join("mission-trigger.json");
    fs::write(&action_file, mission_action).unwrap();
    let output = run_spark(
        temp.path(),
        vec![
            "trigger",
            "create",
            "--project",
            project,
            "--json",
            action_file.to_str().unwrap(),
            "--base-url",
            &server.base_url,
        ],
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let trigger: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(trigger["action"]["mission_id"], id);
    fs::write(&action_file, serde_json::json!({"expected_revision":trigger["revision"], "name":"Updated watcher", "action":{"mode":"mission", "mission_id":id}}).to_string()).unwrap();
    let updated = run_spark(
        temp.path(),
        vec![
            "trigger",
            "update",
            trigger["id"].as_str().unwrap(),
            "--project",
            project,
            "--json",
            action_file.to_str().unwrap(),
            "--base-url",
            &server.base_url,
        ],
    );
    assert_eq!(updated.status.code(), Some(0), "{}", stderr(&updated));
    let updated: Value = serde_json::from_slice(&updated.stdout).unwrap();
    assert_eq!(updated["action"]["mission_id"], id);
    assert_eq!(updated["name"], "Updated watcher");

    // The mission's agent launches directly from its conversation.
    write_flow(&settings, "work/parse");
    let snapshot: Value = client
        .get(format!(
            "{}/workspace/api/conversations/{id}",
            server.base_url
        ))
        .query(&[("project_path", project)])
        .bearer_auth(owner_token(temp.path()))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    // A Page: the handle is on its conversation row.
    let handle = page_handle(&snapshot);
    let handle = handle.as_str();
    let sent = run_spark(
        temp.path(),
        [
            "send",
            "--to",
            handle,
            "--from",
            handle,
            "--message",
            "Focus on the parser",
            "--base-url",
            &server.base_url,
        ],
    );
    assert_eq!(sent.status.code(), Some(0), "{}", stderr(&sent));
    assert_eq!(
        serde_json::from_slice::<Value>(&sent.stdout).unwrap()["conversation_id"],
        id
    );
    let output = run_spark(
        temp.path(),
        [
            "run",
            "start",
            "--conversation",
            handle,
            "--flow",
            "work/parse",
            "--summary",
            "Parse it",
            "--base-url",
            &server.base_url,
        ],
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let launched: Value = serde_json::from_slice(&output.stdout).unwrap();
    let run_id = launched["run_id"].as_str().unwrap();
    let mission = mission_cli(&["get"]);
    assert_eq!(mission["runs"][0]["run_id"], run_id);
    assert_eq!(mission["runs"][0]["summary"], "Parse it");
    // A launch from the mission's own handle is held to the mission budget.
    fs::write(
        &payload_file,
        json!({"revision": mission["revision"], "fields": {"budget": {"total_runs": 1}}})
            .to_string(),
    )
    .unwrap();
    mission_cli(&["update", "--json", payload_file.to_str().unwrap()]);
    let refused = run_spark(
        temp.path(),
        [
            "run",
            "start",
            "--conversation",
            handle,
            "--flow",
            "work/parse",
            "--summary",
            "Parse again",
            "--base-url",
            &server.base_url,
        ],
    );
    assert_ne!(refused.status.code(), Some(0));
    assert!(
        stderr(&refused).contains("total_runs (1)"),
        "{}",
        stderr(&refused)
    );

    let closed = mission_cli(&["close", "--status", "done", "--reason", "Parser shipped"]);
    assert_eq!(closed["status"], "closed");
    assert_eq!(closed["closed"]["actor"], "assistant");
    assert_eq!(closed["closed"]["reason"], "Parser shipped");
    for removed in ["events", "pause", "resume"] {
        let output = run_spark(
            temp.path(),
            [
                "mission",
                removed,
                id,
                "--project",
                project,
                "--base-url",
                &server.base_url,
            ],
        );
        assert_ne!(output.status.code(), Some(0), "{removed}");
    }
}

struct QuietAgent;
impl spark_agent_adapter::AgentTurnBackend for QuietAgent {
    fn run_turn(
        &self,
        _request: spark_agent_adapter::AgentTurnRequest,
    ) -> Result<spark_agent_adapter::AgentTurnOutput, spark_agent_adapter::AgentError> {
        Ok(final_answer("Understood."))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settings_cli_validates_and_saves_through_the_real_revision_checked_route() {
    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    let _ = fs::remove_file(settings.config_dir.join("spark.toml"));
    let server = spawn_server(settings.clone()).await;
    let read = run_spark(
        temp.path(),
        ["settings", "get", "--base-url", &server.base_url],
    );
    assert!(read.status.success(), "{}", stderr(&read));
    let first: Value = serde_json::from_slice(&read.stdout).unwrap();
    let payload = temp.path().join("settings.json");
    fs::write(
        &payload,
        json!({
            "expected_revision": first["runtime"]["revision"],
            "section": "runtime", "value": {"runs_dir": "/from-cli", "project_roots": []}
        })
        .to_string(),
    )
    .unwrap();
    let validated = run_spark(
        temp.path(),
        [
            "settings",
            "validate",
            "--json",
            payload.to_str().unwrap(),
            "--base-url",
            &server.base_url,
        ],
    );
    assert!(validated.status.success(), "{}", stderr(&validated));
    assert!(!settings.config_dir.join("spark.toml").exists());
    let saved = run_spark(
        temp.path(),
        [
            "settings",
            "set",
            "--json",
            payload.to_str().unwrap(),
            "--base-url",
            &server.base_url,
        ],
    );
    assert!(saved.status.success(), "{}", stderr(&saved));
    let document: Value = serde_json::from_slice(&saved.stdout).unwrap();
    assert_eq!(document["runtime"]["stored"]["runs_dir"], "/from-cli");
    let stale = run_spark(
        temp.path(),
        [
            "settings",
            "set",
            "--json",
            payload.to_str().unwrap(),
            "--base-url",
            &server.base_url,
        ],
    );
    assert!(!stale.status.success());
    assert!(stderr(&stale).contains("Settings changed"));
    let read = run_spark(
        temp.path(),
        ["settings", "get", "--base-url", &server.base_url],
    );
    let latest: Value = serde_json::from_slice(&read.stdout).unwrap();
    assert_eq!(
        latest["runtime"]["revision"],
        document["runtime"]["revision"]
    );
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn playbook_cli_lists_gets_and_validates_mission_playbooks() {
    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    let project = temp.path().join("project");
    fs::create_dir_all(&project).unwrap();
    let org_playbooks = spark_common::project::definitions_dir(&project).join("playbooks");
    let project = project.to_str().unwrap();
    let bundled_playbooks = settings.bundled_dir().join("playbooks");
    fs::create_dir_all(&bundled_playbooks).unwrap();
    fs::write(
        bundled_playbooks.join("bug-report.md"),
        "---\ntitle: Bug report\ndescription: Fix a bug.\n---\n\nReproduce, then fix.\n",
    )
    .unwrap();
    fs::create_dir_all(&org_playbooks).unwrap();
    fs::write(
        org_playbooks.join("bug-report.md"),
        "---\ntitle: Org bug report\ndescription: Fix it here.\n---\n\nOrg steps.\n",
    )
    .unwrap();
    let server = serve(
        spark_http::build_app_with_agent_turn_backend(
            settings.clone(),
            std::sync::Arc::new(QuietAgent),
        )
        .expect("app"),
    )
    .await;
    let spark = |args: &[&str]| {
        let mut argv = args.to_vec();
        argv.extend_from_slice(&["--base-url", &server.base_url]);
        run_spark(temp.path(), argv)
    };

    let output = spark(&["playbook", "list"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        json!([{"name":"bug-report","title":"Bug report","description":"Fix a bug."}])
    );
    let output = spark(&["playbook", "get", "bug-report"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let playbook: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(playbook["text"], "Reproduce, then fix.");
    // `--project` resolves through the project's definitions first.
    let output = spark(&["playbook", "list", "--project", project]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        json!([{"name":"bug-report","title":"Org bug report","description":"Fix it here."}])
    );
    let output = spark(&["playbook", "get", "bug-report", "--project", project]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let playbook: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(playbook["text"], "Org steps.");

    let payload_file = temp.path().join("mission.json");
    fs::write(
        &payload_file,
        json!({"fields":{"title":"Fix it","playbook":"bug-report"}}).to_string(),
    )
    .unwrap();
    let create = [
        "mission",
        "create",
        "--project",
        project,
        "--json",
        payload_file.to_str().unwrap(),
    ];
    let output = spark(&create);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let created: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(created["fields"]["playbook"], "bug-report");

    fs::write(
        &payload_file,
        json!({"fields":{"title":"Fix it","playbook":"missing"}}).to_string(),
    )
    .unwrap();
    let output = spark(&create);
    assert_ne!(output.status.code(), Some(0));
    assert!(
        stderr(&output).contains("Unknown playbook `missing`"),
        "{}",
        stderr(&output)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mission_create_from_a_conversation_takes_its_project_and_records_the_source() {
    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    let project = temp.path().join("chat-project");
    let other = temp.path().join("other-project");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&other).unwrap();
    let paths = spark_storage::ProjectRegistry::new(&settings.data_dir)
        .ensure_project_paths(project.to_str().unwrap())
        .unwrap();
    // Created through a store that closes before the server opens its own.
    {
        let repository = spark_storage::ConversationRepository::new(
            spark_storage::ConversationStore::open(&settings.data_dir).unwrap(),
        );
        repository
            .conversation_handle("conversation-chat", Some("amber-anchor"))
            .unwrap();
        repository
            .touch_conversation("conversation-chat", &paths.project_path)
            .unwrap();
    }
    let server = serve(build_app(settings.clone()).expect("app")).await;
    let payload_file = temp.path().join("mission.json");
    fs::write(
        &payload_file,
        json!({"fields":{"title":"From chat"}}).to_string(),
    )
    .unwrap();
    let create = |extra: &[&str]| {
        let mut argv = vec![
            "mission",
            "create",
            "--conversation",
            "amber-anchor",
            "--json",
            payload_file.to_str().unwrap(),
            "--base-url",
            &server.base_url,
        ];
        argv.extend_from_slice(extra);
        run_spark(temp.path(), argv)
    };

    let output = create(&[]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let created: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(created["project_path"], paths.project_path.as_str());
    assert_eq!(created["source_conversation_id"], "conversation-chat");

    // The conversation names the project; naming one too is refused before
    // any request, matching or not.
    for project in [paths.project_path.as_str(), other.to_str().unwrap()] {
        let output = create(&["--project", project]);
        assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
        assert!(
            stderr(&output).contains("cannot be used with"),
            "{}",
            stderr(&output)
        );
    }
    let listed: Value = reqwest::Client::new()
        .get(format!("{}/workspace/api/missions", server.base_url))
        .bearer_auth(owner_token(temp.path()))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let projects: Vec<&str> = listed["missions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|mission| mission["project_path"].as_str().unwrap())
        .collect();
    assert_eq!(projects, [paths.project_path.as_str()]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_start_from_a_conversation_suggests_flows_its_project_defines() {
    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    let project = temp.path().join("chat-project");
    fs::create_dir_all(&project).unwrap();
    let paths = spark_storage::ProjectRegistry::new(&settings.data_dir)
        .ensure_project_paths(project.to_str().unwrap())
        .unwrap();
    // Created through a store that closes before the server opens its own.
    {
        let repository = spark_storage::ConversationRepository::new(
            spark_storage::ConversationStore::open(&settings.data_dir).unwrap(),
        );
        repository
            .conversation_handle("conversation-chat", Some("amber-anchor"))
            .unwrap();
        repository
            .touch_conversation("conversation-chat", &paths.project_path)
            .unwrap();
    }
    // Only the project defines the flow.
    let name = crate::install_org_flow(
        &project,
        json!({
            "schema_version": "2",
            "id": "design_change",
            "title": "Design Change",
            "nodes": {
                "start": {
                    "kind": "start",
                    "config": {"kind": "start"},
                    "routes": {"next": {"to": "done", "description": "Enter the first workflow step."}},
                },
                "done": {
                    "kind": "exit",
                    "config": {"kind": "exit", "result": {"name": "completed", "outcome": "success"}},
                },
            },
        }),
    );
    let server = serve(build_app(settings.clone()).expect("app")).await;

    let output = run_spark(
        temp.path(),
        [
            "run",
            "start",
            "--conversation",
            "amber-anchor",
            "--flow",
            "design-change",
            "--summary",
            "Design it",
            "--base-url",
            &server.base_url,
        ],
    );

    assert_eq!(output.status.code(), Some(3), "{}", stderr(&output));
    let error: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(
        error["error"],
        format!("Unknown flow: design-change; did you mean {name}?")
    );
    assert_eq!(error["status_code"], 404);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_events_until_done_ends_when_a_queued_run_is_canceled() {
    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    let project = registered_project(&settings, &temp.path().join("locked-project"));
    let release = temp.path().join("release");
    // Each run holds the project's lock until `release` exists.
    let name = crate::install_org_flow(
        Path::new(&project),
        json!({
            "schema_version": "2",
            "id": "locked_wait",
            "title": "Locked Wait",
            "execution_lock": {"scope": "project", "key": "tail", "conflict_policy": "queue"},
            "nodes": {
                "start": {
                    "kind": "start",
                    "config": {"kind": "start"},
                    "routes": {"next": {"to": "work", "description": "Enter the first workflow step."}},
                },
                "work": {
                    "kind": "tool",
                    "config": {
                        "kind": "tool",
                        "command": format!(
                            "for i in $(seq 1 1200); do [ -f '{}' ] && exit 0; sleep 0.05; done; exit 1",
                            release.display()
                        ),
                        "exit_codes": {"0": "done"},
                    },
                    "routes": {"done": {"to": "done", "description": "The step is complete."}},
                },
                "done": {
                    "kind": "exit",
                    "config": {"kind": "exit", "result": {"name": "completed", "outcome": "success"}},
                },
            },
        }),
    );
    let server = spawn_server(settings.clone()).await;
    let base_url = server.base_url.as_str();
    let spark = |args: &[&str]| -> Value {
        let output = run_spark(
            temp.path(),
            args.iter().copied().chain(["--base-url", base_url]),
        );
        assert!(output.status.success(), "{args:?}: {}", stderr(&output));
        serde_json::from_slice(&output.stdout).unwrap()
    };
    let start = |summary: &str| {
        let started = spark(&[
            "run",
            "start",
            "--project",
            &project,
            "--flow",
            &name,
            "--summary",
            summary,
        ]);
        started["run_id"].as_str().expect("run id").to_string()
    };
    start("Hold the lock");
    let queued = start("Wait for the lock");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while spark(&["run", "get", &queued])["status"] != "queued" {
        assert!(
            std::time::Instant::now() < deadline,
            "{queued} never queued"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }

    let mut tail = Command::new(spark_bin())
        .args([
            "run",
            "events",
            &queued,
            "--until-done",
            "--base-url",
            base_url,
        ])
        .env_clear()
        .env("HOME", temp.path())
        .env("SPARK_HOME", temp.path().join("spark-home"))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn tail");
    let (lines_tx, lines) = std::sync::mpsc::channel();
    let tail_stdout = tail.stdout.take().unwrap();
    std::thread::spawn(move || {
        for line in std::io::BufRead::lines(std::io::BufReader::new(tail_stdout)) {
            let _ = lines_tx.send(line.expect("tail line"));
        }
    });
    let mut events = vec![lines
        .recv_timeout(std::time::Duration::from_secs(30))
        .expect("the tail replays the queued run's history")];
    spark(&["run", "cancel", &queued]);

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let status = loop {
        if let Some(status) = tail.try_wait().unwrap() {
            break status;
        }
        if std::time::Instant::now() > deadline {
            let _ = tail.kill();
            panic!("the tail of canceled run {queued} never ended");
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    fs::write(&release, "").unwrap();
    let mut tail_stderr = String::new();
    std::io::Read::read_to_string(&mut tail.stderr.take().unwrap(), &mut tail_stderr).unwrap();
    assert_eq!(status.code(), Some(0), "{tail_stderr}");
    events.extend(lines.iter());
    let events: Vec<Value> = events
        .iter()
        .map(|line| serde_json::from_str(line).expect("event JSON"))
        .collect();
    let raw_types: Vec<&str> = events
        .iter()
        .map(|event| event["payload"]["raw_type"].as_str().unwrap_or_default())
        .collect();
    assert!(raw_types.contains(&"CancelRequested"), "{raw_types:?}");
    let last = events.last().unwrap();
    assert_eq!(last["payload"]["raw_type"], "runtime", "{raw_types:?}");
    assert_eq!(last["payload"]["payload"]["status"], "canceled");
    assert_eq!(spark(&["run", "get", &queued])["status"], "canceled");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn role_cli_lists_starts_messages_and_stops_standing_roles() {
    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    let roles = settings.bundled_dir().join("roles");
    fs::create_dir_all(&roles).unwrap();
    for (name, text) in [
        (
            "coordinator",
            include_str!("../../../spark-assets/assets/roles/coordinator.md"),
        ),
        (
            "chief-of-staff",
            include_str!("../../../spark-assets/assets/roles/chief-of-staff.md"),
        ),
    ] {
        fs::write(roles.join(format!("{name}.md")), text).unwrap();
    }
    let project = temp.path().join("project");
    fs::create_dir_all(&project).unwrap();
    let project = project.to_str().unwrap();
    let server = serve(
        spark_http::build_app_with_agent_turn_backend(
            settings.clone(),
            std::sync::Arc::new(QuietAgent),
        )
        .expect("app"),
    )
    .await;
    let role_cli = |args: &[&str]| {
        let mut argv = vec!["role"];
        argv.extend_from_slice(args);
        argv.extend_from_slice(&["--project", project, "--base-url", &server.base_url]);
        run_spark(temp.path(), argv)
    };
    let json_of = |output: Output| {
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    // No role exists until it is started.
    let listed = json_of(role_cli(&["list"]));
    assert_eq!(listed["roles"], json!([]), "{listed}");
    assert_ne!(role_cli(&["start"]).status.code(), Some(0));
    let started = json_of(role_cli(&["start", "chief-of-staff"]));
    assert_eq!(started["name"], "chief-of-staff");
    let conversation: Value = reqwest::Client::new()
        .get(format!(
            "{}/workspace/api/conversations/{}",
            server.base_url,
            started["conversation_id"].as_str().unwrap()
        ))
        .query(&[("project_path", project)])
        .bearer_auth(owner_token(temp.path()))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let handle = page_handle(&conversation);
    assert_ne!(
        role_cli(&["send", "chief-of-staff", "--message", "Fixed it"])
            .status
            .code(),
        Some(0)
    );
    let sent = json_of(run_spark(
        temp.path(),
        [
            "send",
            "--to",
            &handle,
            "--from",
            &handle,
            "--message",
            "Fixed it",
            "--base-url",
            &server.base_url,
        ],
    ));
    assert_eq!(sent["conversation_id"], started["conversation_id"]);
    let listed = json_of(role_cli(&["list"]));
    assert_eq!(listed["roles"][0]["event_seq"], 1, "{listed}");
    let stopped = json_of(role_cli(&["stop", "chief-of-staff"]));
    assert_eq!(stopped["state"], "stopped");

    registered_project(&settings, Path::new(project));
    let payload = temp.path().join("role-trigger.json");
    fs::write(
        &payload,
        json!({"name": "Failures", "source_type": "flow_event",
            "action": {"mode": "role", "role": "chief-of-staff"},
            "source": {"statuses": ["failed", "validation_error"]}})
        .to_string(),
    )
    .unwrap();
    let created = run_spark(
        temp.path(),
        [
            "trigger",
            "create",
            "--project",
            project,
            "--json",
            payload.to_str().unwrap(),
            "--base-url",
            &server.base_url,
        ],
    );
    assert_eq!(created.status.code(), Some(0), "{}", stderr(&created));
    let listed = run_spark(
        temp.path(),
        ["trigger", "list", "--text", "--base-url", &server.base_url],
    );
    assert!(
        stdout(&listed).contains("Failures [flow_event] -> chief-of-staff"),
        "{}",
        stdout(&listed)
    );
}

/// The conversation handle a conversation Page's conversation row carries.
fn page_handle(page: &Value) -> String {
    page["rows"]
        .as_array()
        .expect("page rows")
        .iter()
        .find(|row| row["kind"] == "conversation")
        .and_then(|row| row["payload"]["handle"].as_str())
        .expect("conversation handle")
        .to_string()
}

/// `conversation create`, `settings`, `retry`, `answer`, `interrupt` and
/// `delete` reach the real routes, resolving the handle to its id and project.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn conversation_cli_creates_controls_and_deletes_through_the_real_routes() {
    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    let project = registered_project(&settings, &temp.path().join("project"));
    let server = serve(
        spark_http::build_app_with_agent_turn_backend(
            settings.clone(),
            std::sync::Arc::new(QuietAgent),
        )
        .expect("app"),
    )
    .await;
    let base_url = server.base_url.clone();
    let home = temp.path().to_path_buf();
    let spark = move |args: Vec<String>| {
        let home = home.clone();
        let base_url = base_url.clone();
        async move {
            tokio::task::spawn_blocking(move || {
                let args = args
                    .iter()
                    .map(String::as_str)
                    .chain(["--base-url", &base_url])
                    .collect::<Vec<_>>();
                run_spark(&home, args)
            })
            .await
            .expect("spark")
        }
    };
    let words = |text: &str| text.split(' ').map(str::to_string).collect::<Vec<_>>();

    let created = spark(
        [
            words("conversation create --message"),
            vec!["Hello there".to_string()],
            words("--model test-model --effort high --mode plan --project"),
            vec![project.clone()],
        ]
        .concat(),
    )
    .await;
    assert_eq!(created.status.code(), Some(0), "{}", stderr(&created));
    let accepted: Value = serde_json::from_slice(&created.stdout).unwrap();
    let conversation = accepted["changes"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["kind"] == "conversation")
        .expect("conversation row")
        .clone();
    let conversation_id = conversation["id"].as_str().unwrap();
    assert!(
        conversation_id.starts_with("conversation-"),
        "{conversation_id}"
    );
    assert_eq!(conversation["payload"]["project_path"], project.as_str());
    let handle = conversation["payload"]["handle"]
        .as_str()
        .expect("handle")
        .to_string();

    // Wait for the quiet agent's turn to finish before changing settings.
    let mut transcript = String::new();
    for _ in 0..50 {
        let read = spark(words(&format!("conversation read {handle} --text"))).await;
        assert_eq!(read.status.code(), Some(0), "{}", stderr(&read));
        transcript = stdout(&read);
        if transcript.contains("Understood.") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(transcript.contains("Hello there"), "{transcript}");
    assert!(transcript.contains("Understood."), "{transcript}");

    let changed = spark(words(&format!(
        "conversation settings {handle} --model other-model --effort low --mode plan"
    )))
    .await;
    assert_eq!(changed.status.code(), Some(0), "{}", stderr(&changed));
    let shown = spark(words(&format!("conversation settings {handle}"))).await;
    assert_eq!(shown.status.code(), Some(0), "{}", stderr(&shown));
    let shown = stdout(&shown);
    assert!(shown.contains("other-model"), "{shown}");
    let shown: serde_json::Value = serde_json::from_str(&shown).expect("settings JSON");
    assert_eq!(shown["chat_mode"], "plan", "{shown}");

    let retry = spark(words(&format!("conversation retry {handle}"))).await;
    assert_eq!(retry.status.code(), Some(1), "{}", stdout(&retry));
    assert!(
        stderr(&retry).contains("no failed turn"),
        "{}",
        stderr(&retry)
    );
    let answer = spark(words(&format!("conversation answer {handle} --text yes"))).await;
    assert_eq!(answer.status.code(), Some(1), "{}", stdout(&answer));
    assert!(
        stderr(&answer).contains("no pending request"),
        "{}",
        stderr(&answer)
    );

    let interrupted = spark(words(&format!("conversation interrupt {handle}"))).await;
    assert_eq!(
        interrupted.status.code(),
        Some(0),
        "{}",
        stderr(&interrupted)
    );
    let interrupted: Value = serde_json::from_slice(&interrupted.stdout).unwrap();
    assert_eq!(interrupted["interrupted"], false);

    let deleted = spark(words(&format!("conversation delete {handle}"))).await;
    assert_eq!(deleted.status.code(), Some(0), "{}", stderr(&deleted));
    let gone = spark(words(&format!("conversation read {handle}"))).await;
    assert_eq!(gone.status.code(), Some(3), "{}", stderr(&gone));
}

/// Idle `conversation create`, peer `conversation create --message` (with
/// ambient `SPARK_CONVERSATION_HANDLE`), `--detached`, and `--message -`
/// stdin messaging through the real server routes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn conversation_cli_peer_create_idle_detached_and_stdin_through_real_routes() {
    use std::io::Write as _;
    use std::process::Stdio;

    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    let project = registered_project(&settings, &temp.path().join("project"));
    let server = serve(
        spark_http::build_app_with_agent_turn_backend(
            settings.clone(),
            std::sync::Arc::new(QuietAgent),
        )
        .expect("app"),
    )
    .await;
    let base_url = server.base_url.clone();
    let home = temp.path().to_path_buf();
    let run_cli =
        move |args: Vec<String>, extra_env: Vec<(String, String)>, stdin_text: Option<String>| {
            let home = home.clone();
            let base_url = base_url.clone();
            async move {
                tokio::task::spawn_blocking(move || {
                    let mut cmd = Command::new(spark_bin());
                    cmd.args(&args)
                        .args(["--base-url", &base_url])
                        .env_clear()
                        .env("SPARK_HOME", home.join("spark-home"))
                        .env("HOME", &home)
                        .stdout(Stdio::piped())
                        .stderr(Stdio::piped());
                    for (k, v) in extra_env {
                        cmd.env(k, v);
                    }
                    if stdin_text.is_some() {
                        cmd.stdin(Stdio::piped());
                    } else {
                        cmd.stdin(Stdio::null());
                    }
                    let mut child = cmd.spawn().expect("spawn spark");
                    if let Some(text) = stdin_text {
                        child
                            .stdin
                            .take()
                            .expect("stdin")
                            .write_all(text.as_bytes())
                            .expect("write stdin");
                    }
                    child.wait_with_output().expect("wait spark")
                })
                .await
                .expect("join spark")
            }
        };

    // 1. Seed a sender conversation by creating an idle one (no ambient handle).
    let sender_out = run_cli(
        vec![
            "conversation".into(),
            "create".into(),
            "--project".into(),
            project.clone(),
        ],
        vec![],
        None,
    )
    .await;
    assert_eq!(sender_out.status.code(), Some(0), "{}", stderr(&sender_out));
    let sender_json: Value = serde_json::from_slice(&sender_out.stdout).unwrap();
    let sender_handle = sender_json["conversation_handle"]
        .as_str()
        .expect("sender handle")
        .to_string();

    let session_env = vec![
        ("SPARK_API_TOKEN".to_string(), owner_token(temp.path())),
        ("SPARK_PROJECT_PATH".to_string(), project.clone()),
        (
            "SPARK_CONVERSATION_HANDLE".to_string(),
            sender_handle.clone(),
        ),
    ];

    // 2. Idle create inside an agent session (ambient SPARK_CONVERSATION_HANDLE must not error).
    let idle_out = run_cli(
        vec![
            "conversation".into(),
            "create".into(),
            "--model".into(),
            "test-model".into(),
            "--effort".into(),
            "high".into(),
            "--mode".into(),
            "plan".into(),
        ],
        session_env.clone(),
        None,
    )
    .await;
    assert_eq!(idle_out.status.code(), Some(0), "{}", stderr(&idle_out));
    let idle_json: Value = serde_json::from_slice(&idle_out.stdout).unwrap();
    let idle_handle = idle_json["conversation_handle"]
        .as_str()
        .expect("idle handle")
        .to_string();
    assert_eq!(idle_json["project_path"], project.as_str());
    assert_eq!(idle_json["chat_mode"], "plan");
    assert_eq!(idle_json["effective"]["model"], "test-model");
    assert_eq!(idle_json["effective"]["reasoning_effort"], "high");
    assert!(idle_json["settings"]["models"].is_object(), "{idle_json}");

    // `spark send --message -` reads multi-line text from stdin and delivers to the idle conversation.
    let sent_out = run_cli(
        vec![
            "send".into(),
            "--to".into(),
            idle_handle.clone(),
            "--message".into(),
            "-".into(),
        ],
        session_env.clone(),
        Some("Hello from stdin\nSecond line\n".to_string()),
    )
    .await;
    assert_eq!(sent_out.status.code(), Some(0), "{}", stderr(&sent_out));

    let mut idle_transcript = String::new();
    for _ in 0..50 {
        let read = run_cli(
            vec![
                "conversation".into(),
                "read".into(),
                idle_handle.clone(),
                "--text".into(),
            ],
            vec![],
            None,
        )
        .await;
        assert_eq!(read.status.code(), Some(0), "{}", stderr(&read));
        idle_transcript = stdout(&read);
        if idle_transcript.contains("Understood.") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(
        idle_transcript.contains("Hello from stdin\nSecond line"),
        "{idle_transcript}"
    );
    assert!(
        idle_transcript.contains(&sender_handle),
        "{idle_transcript}"
    );

    // 3. Agent-initiated `conversation create --message -` delivers turn 1 as a thread.message.
    let peer_out = run_cli(
        vec![
            "conversation".into(),
            "create".into(),
            "--message".into(),
            "-".into(),
            "--model".into(),
            "test-model".into(),
            "--mode".into(),
            "plan".into(),
        ],
        session_env.clone(),
        Some("Peer opening via stdin\nLine two".to_string()),
    )
    .await;
    assert_eq!(peer_out.status.code(), Some(0), "{}", stderr(&peer_out));
    let peer_json: Value = serde_json::from_slice(&peer_out.stdout).unwrap();
    let peer_handle = peer_json["conversation_handle"]
        .as_str()
        .expect("peer handle")
        .to_string();
    assert_eq!(peer_json["message_accepted"], true);
    assert_eq!(peer_json["chat_mode"], "plan");

    let mut peer_transcript = String::new();
    for _ in 0..50 {
        let read = run_cli(
            vec![
                "conversation".into(),
                "read".into(),
                peer_handle.clone(),
                "--text".into(),
            ],
            vec![],
            None,
        )
        .await;
        assert_eq!(read.status.code(), Some(0), "{}", stderr(&read));
        peer_transcript = stdout(&read);
        if peer_transcript.contains("Understood.") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(
        peer_transcript.contains("Peer opening via stdin\nLine two"),
        "{peer_transcript}"
    );
    assert!(
        peer_transcript.contains(&sender_handle),
        "agent-initiated create should deliver thread.message with sender handle:\n{peer_transcript}"
    );
    let peer_json_read = run_cli(
        vec!["conversation".into(), "read".into(), peer_handle.clone()],
        vec![],
        None,
    )
    .await;
    assert_eq!(
        peer_json_read.status.code(),
        Some(0),
        "{}",
        stderr(&peer_json_read)
    );
    let peer_page: Value = serde_json::from_slice(&peer_json_read.stdout).unwrap();
    let peer_user_turn = peer_page["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["kind"] == "turn" && row["payload"]["role"] == "user")
        .expect("peer user turn");
    let peer_inbox_events = peer_user_turn["payload"]["inbox_events"]
        .as_array()
        .expect("structured inbox_events on spark conversation read");
    assert_eq!(peer_inbox_events.len(), 1);
    assert_eq!(peer_inbox_events[0]["kind"], "thread.message");
    assert_eq!(
        peer_inbox_events[0]["payload"]["sender"]["conversation_handle"],
        sender_handle
    );
    assert_eq!(
        peer_inbox_events[0]["payload"]["sender"]["conversation_kind"],
        "chat"
    );

    // 4. `--detached --message -` inside an agent session sends a regular human turn via `/turns`.
    let detached_out = run_cli(
        vec![
            "conversation".into(),
            "create".into(),
            "--detached".into(),
            "--message".into(),
            "-".into(),
        ],
        session_env.clone(),
        Some("Detached human prompt\n".to_string()),
    )
    .await;
    assert_eq!(
        detached_out.status.code(),
        Some(0),
        "{}",
        stderr(&detached_out)
    );
    let detached_json: Value = serde_json::from_slice(&detached_out.stdout).unwrap();
    let detached_handle = detached_json["changes"]["rows"]
        .as_array()
        .expect("turn acceptance rows")
        .iter()
        .find(|row| row["kind"] == "conversation")
        .expect("conversation row")["payload"]["handle"]
        .as_str()
        .expect("detached handle")
        .to_string();

    let mut detached_transcript = String::new();
    for _ in 0..50 {
        let read = run_cli(
            vec![
                "conversation".into(),
                "read".into(),
                detached_handle.clone(),
                "--text".into(),
            ],
            vec![],
            None,
        )
        .await;
        assert_eq!(read.status.code(), Some(0), "{}", stderr(&read));
        detached_transcript = stdout(&read);
        if detached_transcript.contains("Understood.") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(
        detached_transcript.contains("Detached human prompt"),
        "{detached_transcript}"
    );
    assert!(
        !detached_transcript.contains(&sender_handle),
        "detached create must NOT deliver as thread.message from ambient handle:\n{detached_transcript}"
    );
    let detached_json_read = run_cli(
        vec![
            "conversation".into(),
            "read".into(),
            detached_handle.clone(),
        ],
        vec![],
        None,
    )
    .await;
    assert_eq!(
        detached_json_read.status.code(),
        Some(0),
        "{}",
        stderr(&detached_json_read)
    );
    let detached_page: Value = serde_json::from_slice(&detached_json_read.stdout).unwrap();
    let detached_user_turn = detached_page["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["kind"] == "turn" && row["payload"]["role"] == "user")
        .expect("detached human user turn");
    assert!(
        detached_user_turn["payload"].get("inbox_events").is_none(),
        "ordinary human turn must omit inbox_events: {detached_user_turn}"
    );

    // 5. Empty/whitespace stdin is rejected clearly for both commands.
    for args in [
        vec![
            "send".into(),
            "--to".into(),
            idle_handle.clone(),
            "--message".into(),
            "-".into(),
        ],
        vec![
            "conversation".into(),
            "create".into(),
            "--message".into(),
            "-".into(),
        ],
    ] {
        let blank_out = run_cli(args.clone(), session_env.clone(), Some("   \n\t ".into())).await;
        assert_eq!(
            blank_out.status.code(),
            Some(2),
            "{args:?}: {}",
            stderr(&blank_out)
        );
        assert!(
            stderr(&blank_out).contains("--message from stdin"),
            "{args:?}: {}",
            stderr(&blank_out)
        );
    }
}

/// `project register|metadata|state|delete`, `inbox`, `trigger issues` and
/// `role get|memory` reach the real routes and their storage.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn project_inbox_trigger_issue_and_role_cli_use_the_real_routes() {
    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    let roles = settings.bundled_dir().join("roles");
    fs::create_dir_all(&roles).unwrap();
    fs::write(
        roles.join("coordinator.md"),
        include_str!("../../../spark-assets/assets/roles/coordinator.md"),
    )
    .unwrap();
    let project_dir = temp.path().join("project");
    fs::create_dir_all(&project_dir).unwrap();
    let server = spawn_server(settings.clone()).await;
    let spark = |args: &[&str]| {
        let mut argv = args.to_vec();
        argv.extend_from_slice(&["--base-url", &server.base_url]);
        run_spark(temp.path(), argv)
    };
    let ok = |output: Output| {
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        stdout(&output)
    };
    let json_of = |output: Output| serde_json::from_str::<Value>(&ok(output)).unwrap();

    let registered = json_of(spark(&[
        "project",
        "register",
        project_dir.to_str().unwrap(),
    ]));
    let project = registered["project_path"].as_str().unwrap().to_string();
    let project = project.as_str();
    assert_eq!(registered["is_favorite"], false);

    let metadata = json_of(spark(&["project", "metadata", project]));
    assert_eq!(metadata["name"], "project");
    assert_eq!(metadata["directory"], project);
    assert_eq!(
        ok(spark(&["project", "metadata", project, "--text"])),
        format!("Name: project\nDirectory: {project}\nBranch: (none)\nCommit: (none)\n")
    );

    let favorite = json_of(spark(&["project", "state", project, "--favorite", "true"]));
    assert_eq!(favorite["is_favorite"], true);
    let listed = ok(spark(&["project", "list", "--text"]));
    assert!(
        listed.contains(&format!("project: {project} [favorite]")),
        "{listed}"
    );

    // Without a registered harness, Antigravity's route answers at once.
    assert_eq!(
        json_of(spark(&["usage", "--provider", "antigravity"])),
        json!({"antigravity": {"registered": false, "windows": []}})
    );
    assert_eq!(
        ok(spark(&["usage", "--provider", "antigravity", "--text"])),
        "antigravity: not registered\n"
    );

    // Nothing waits on a human yet, in any project or in this one.
    assert_eq!(json_of(spark(&["inbox"])), json!({"items": []}));
    assert_eq!(
        ok(spark(&["inbox", "--project", project, "--text"])),
        "Nothing is waiting on you.\n"
    );

    // An unreadable definition is an issue, not a trigger.
    let triggers = spark_common::project::definitions_dir(Path::new(project)).join("triggers");
    fs::create_dir_all(&triggers).unwrap();
    fs::write(triggers.join("broken.toml"), "not = [valid").unwrap();
    let issues = json_of(spark(&["trigger", "issues", "--project", project]));
    assert_eq!(issues.as_array().unwrap().len(), 1, "{issues}");
    assert_eq!(issues[0]["project_path"], project);
    let text = ok(spark(&["trigger", "issues", "--all-projects", "--text"]));
    assert!(text.starts_with(&format!("{project}: ")), "{text}");

    let role = json_of(spark(&["role", "get", "coordinator", "--project", project]));
    assert_eq!(role["layer"], "bundled");
    assert_eq!(role["files"][0]["name"], "coordinator.md");
    let text = ok(spark(&[
        "role",
        "get",
        "coordinator",
        "--project",
        project,
        "--text",
    ]));
    assert!(
        text.starts_with("Layer: bundled\nPath: roles/coordinator.md\n\n==> coordinator.md <==\n"),
        "{text}"
    );
    assert_eq!(
        json_of(spark(&[
            "role",
            "memory",
            "coordinator",
            "--project",
            project
        ])),
        json!({"role": "coordinator", "files": []})
    );
    let memory = spark_common::project::project_storage_dir_for(&settings.data_dir, project)
        .unwrap()
        .join("memory/coordinator");
    fs::create_dir_all(&memory).unwrap();
    fs::write(memory.join("index.md"), "# Index\n").unwrap();
    assert_eq!(
        ok(spark(&[
            "role",
            "memory",
            "coordinator",
            "--project",
            project,
            "--text",
        ])),
        "index.md\n"
    );
    assert_eq!(
        ok(spark(&[
            "role",
            "memory",
            "coordinator",
            "--project",
            project,
            "--file",
            "index.md",
            "--text",
        ])),
        "# Index\n"
    );

    // Existing HTTP clients resolve relative project paths against the server's
    // working directory.
    let relative = "src";
    assert!(std::env::current_dir().unwrap().join(relative).is_dir());
    let _ = json_of(spark(&["project", "register", relative]));
    let _ = json_of(spark(&["project", "delete", relative]));
    let listed = ok(spark(&["project", "list", "--text"]));
    assert!(
        listed.contains(&format!("project: {project} [favorite]")),
        "{listed}"
    );

    let deleted = json_of(spark(&["project", "delete", project]));
    assert_eq!(deleted["status"], "deleted");
    assert_eq!(deleted["project_path"], project);
    assert!(!ok(spark(&["project", "list", "--text"])).contains(project));
    let missing = spark(&["project", "delete", project]);
    assert_eq!(missing.status.code(), Some(3), "{}", stderr(&missing));
}

/// `connection` and `usage` read Claude and Codex through the real routes,
/// which run the fake provider binaries the workspace build provides.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connection_and_usage_cli_read_claude_and_codex_through_the_real_routes() {
    let temp = tempfile::tempdir().unwrap();
    let mut settings = settings(temp.path());
    let binaries = std::env::current_exe()
        .unwrap()
        .parent()
        .and_then(Path::parent)
        .unwrap()
        .to_owned();
    let binary = |name: &str| {
        let path = binaries.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        assert!(
            path.exists(),
            "{} is missing; run the full gate's `cargo test --workspace`, which builds it",
            path.display()
        );
        path.to_string_lossy().into_owned()
    };
    // A signed-in Claude Code; Codex has never signed in.
    let claude_config = temp.path().join("claude");
    fs::create_dir_all(&claude_config).unwrap();
    fs::write(claude_config.join("fake-signed-in"), "").unwrap();
    let config = settings.config_dir.join("spark.toml");
    let mut toml = fs::read_to_string(&config).unwrap();
    toml.push_str(&format!(
        "\n[agents.native]\nclaude_binary = {:?}\ncodex_binary = {:?}\n",
        binary("spark-agent-fake-claude-code"),
        binary("spark-agent-fake-codex-app-server"),
    ));
    fs::write(&config, toml).unwrap();
    // Spark takes these homes from its startup settings, not spark.toml.
    settings.agents.native.codex_runtime_root =
        Some(temp.path().join("codex-runtime").to_string_lossy().into());
    settings.agents.native.claude_config_dir = Some(claude_config.to_string_lossy().into());
    let server = spawn_server(settings).await;
    let spark = |args: &[&str]| {
        let mut argv = args.to_vec();
        argv.extend_from_slice(&["--base-url", &server.base_url]);
        run_spark(temp.path(), argv)
    };
    let ok = |output: Output| {
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        stdout(&output)
    };

    let connection: Value = serde_json::from_str(&ok(spark(&["connection"]))).unwrap();
    assert_eq!(connection["claude"]["status"], "connected", "{connection}");
    assert_eq!(
        connection["claude"]["account"]["email"],
        "spark@example.test"
    );
    assert_eq!(
        connection["codex"]["status"], "disconnected",
        "{connection}"
    );
    let text = ok(spark(&["connection", "--text"]));
    assert!(
        text.starts_with("claude: connected (spark@example.test"),
        "{text}"
    );
    assert!(text.contains("\ncodex: disconnected"), "{text}");

    let usage: Value =
        serde_json::from_str(&ok(spark(&["usage", "--provider", "claude"]))).unwrap();
    assert_eq!(
        usage["claude"]["windows"][0]["used_percent"], 33.0,
        "{usage}"
    );
    let usage: Value = serde_json::from_str(&ok(spark(&["usage", "--provider", "codex"]))).unwrap();
    assert_eq!(
        usage["codex"]["windows"][0]["used_percent"], 41.0,
        "{usage}"
    );
    let text = ok(spark(&["usage", "--text"]));
    assert_eq!(
        text,
        "claude:\n  \
         - Weekly: 33% used, resets 2026-11-23T23:59:59.830429+00:00\n  \
         - Weekly · Fable: 8% used, resets 2026-11-23T23:59:59.830575+00:00\n\
         codex:\n  \
         - 5-hour: 41% used, resets 2026-11-27T13:04:25Z\n  \
         - Weekly: 1% used\n\
         antigravity: not registered\n"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn send_to_self_at_creates_armed_once_conversation_trigger_through_real_routes() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_dir = registered_project(&settings, &temp.path().join("project"));
    let project = project_dir.as_str();
    let server = spawn_server(settings.clone()).await;

    // Create an ordinary local conversation in the registered project.
    let created_chat = run_spark(
        temp.path(),
        [
            "conversation",
            "create",
            "--project",
            project,
            "--base-url",
            server.base_url.as_str(),
        ],
    );
    assert_eq!(
        created_chat.status.code(),
        Some(0),
        "{}",
        stderr(&created_chat)
    );
    let chat: Value = serde_json::from_slice(&created_chat.stdout).expect("chat json");
    let conversation_id = chat["conversation_id"].as_str().expect("conversation_id");
    let handle = chat["conversation_handle"]
        .as_str()
        .expect("conversation_handle");

    // Schedule a one-shot self-message via `spark send --to self --at ...`.
    let scheduled = Command::new(spark_bin())
        .args([
            "send",
            "--to",
            "self",
            "--at",
            "2030-01-01T10:00:00Z",
            "--message",
            "Check deployment status",
            "--base-url",
            server.base_url.as_str(),
        ])
        .env_clear()
        .env("HOME", temp.path())
        .env("SPARK_HOME", temp.path().join("spark-home"))
        .env("SPARK_API_TOKEN", owner_token(temp.path()))
        .env("SPARK_CONVERSATION_HANDLE", handle)
        .output()
        .expect("run spark send --at");
    assert_eq!(scheduled.status.code(), Some(0), "{}", stderr(&scheduled));
    let trigger: Value = serde_json::from_slice(&scheduled.stdout).expect("trigger json");
    let trigger_id = trigger["id"].as_str().expect("trigger id");
    assert_eq!(trigger["enabled"], true, "{trigger}");
    assert_eq!(trigger["project_path"], project);
    assert_eq!(trigger["source_type"], "schedule");
    assert_eq!(
        trigger["source"],
        json!({"kind": "once", "run_at": "2030-01-01T10:00:00Z"})
    );
    assert_eq!(trigger["action"]["mode"], "conversation");
    assert_eq!(trigger["action"]["conversation_id"], conversation_id);
    assert_eq!(trigger["action"]["message"], "Check deployment status");
    assert_eq!(trigger["state"]["next_run_at"], "2030-01-01T10:00:00Z");
    let name = trigger["name"].as_str().expect("trigger name");
    assert!(!name.contains("Check deployment status"));
    assert!(!name.contains(handle));

    // Trigger text views render the conversation target.
    let listed = run_spark(
        temp.path(),
        [
            "trigger",
            "list",
            "--project",
            project,
            "--text",
            "--base-url",
            server.base_url.as_str(),
        ],
    );
    assert_eq!(listed.status.code(), Some(0), "{}", stderr(&listed));
    assert!(
        stdout(&listed).contains(&format!(
            "{trigger_id}: {name} [schedule] -> {conversation_id}"
        )),
        "{}",
        stdout(&listed)
    );

    let described = run_spark(
        temp.path(),
        [
            "trigger",
            "get",
            trigger_id,
            "--project",
            project,
            "--text",
            "--base-url",
            server.base_url.as_str(),
        ],
    );
    assert_eq!(described.status.code(), Some(0), "{}", stderr(&described));
    assert!(
        stdout(&described).contains(&format!("Conversation Target: {conversation_id}\n")),
        "{}",
        stdout(&described)
    );

    // A mission conversation cannot use `spark send --to self --at`.
    let created_mission = run_spark(
        temp.path(),
        [
            "mission",
            "create",
            "--project",
            project,
            "--title",
            "Release",
            "--base-url",
            server.base_url.as_str(),
        ],
    );
    assert_eq!(
        created_mission.status.code(),
        Some(0),
        "{}",
        stderr(&created_mission)
    );
    let mission: Value = serde_json::from_slice(&created_mission.stdout).expect("mission json");
    let mission_handle = mission["conversation_handle"]
        .as_str()
        .expect("mission handle");
    let mission_send = Command::new(spark_bin())
        .args([
            "send",
            "--to",
            "self",
            "--at",
            "2030-01-01T10:00:00Z",
            "--message",
            "Ping",
            "--base-url",
            server.base_url.as_str(),
        ])
        .env_clear()
        .env("HOME", temp.path())
        .env("SPARK_HOME", temp.path().join("spark-home"))
        .env("SPARK_API_TOKEN", owner_token(temp.path()))
        .env("SPARK_CONVERSATION_HANDLE", mission_handle)
        .output()
        .expect("run spark send --at for mission");
    assert_eq!(mission_send.status.code(), Some(1));
    assert!(mission_send.stdout.is_empty());
    assert!(
        stderr(&mission_send).contains("ordinary local conversation"),
        "{}",
        stderr(&mission_send)
    );
}
