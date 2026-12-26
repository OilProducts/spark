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
    let project_dir = registered_project(&settings, &temp.path().join("project"));
    let project = project_dir.as_str();
    let org = spark_common::project::definitions_dir(Path::new(project));
    let server = spawn_server(settings.clone()).await;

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
    let conversation_id = chat["conversation_id"]
        .as_str()
        .expect("conversation id")
        .to_string();

    let create_payload = temp.path().join("trigger-create.json");
    fs::write(
        &create_payload,
        json!({
            "name": "Compat webhook",
            "source_type": "webhook",
            "action": {
                "mode": "conversation",
                "conversation_id": conversation_id,
                "message": "Compat webhook fired"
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
        json!({
            "expected_revision": definitions.get("trigger-protected").unwrap().unwrap().revision,
            "action": {
                "mode": "conversation",
                "conversation_id": "conversation-other",
                "message": "Changed"
            }
        })
        .to_string(),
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
            "{{\"ok\": false, \"error\": \"Protected triggers do not allow conversation target or message changes.\", \"exit_code\": 1, \"status_code\": 400, \"target\": \"{}\", \"target_source\": \"flag\"}}\n",
            server.base_url
        )
    );

    let unknown_chat_payload = temp.path().join("unknown-chat.json");
    fs::write(
        &unknown_chat_payload,
        json!({
            "name": "Unknown chat",
            "source_type": "webhook",
            "action": {
                "mode": "conversation",
                "conversation_id": "missing-chat",
                "message": "Ping"
            },
            "source": {}
        })
        .to_string(),
    )
    .expect("write unknown chat payload");
    let unknown_chat = run_spark(
        temp.path(),
        [
            "trigger",
            "create",
            "--project",
            project,
            "--json",
            unknown_chat_payload.to_str().expect("unknown chat path"),
            "--base-url",
            server.base_url.as_str(),
        ],
    );
    // Saved but not activated: the reason is in its state.
    assert_eq!(
        unknown_chat.status.code(),
        Some(0),
        "{}",
        stderr(&unknown_chat)
    );
    let unknown_chat: Value = serde_json::from_slice(&unknown_chat.stdout).unwrap();
    assert_eq!(unknown_chat["enabled"], false);
    assert_eq!(
        unknown_chat["state"]["activation_error"],
        "Choose an existing conversation in this trigger's project."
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

/// How `env-b` answers remote chat reads: only for `/b/repo`, and by handle.
async fn discovery_peer(uri: axum::http::Uri) -> axum::response::Response {
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    let detail = |status: StatusCode, detail: &str| {
        (status, axum::Json(json!({"detail": detail}))).into_response()
    };
    let target = uri.to_string();
    if target == "/workspace/api/projects/conversations?project_path=%2Fb%2Frepo" {
        return axum::Json(json!({
            "rows": [
                {"kind": "conversation", "id": "c-1", "payload": {"handle": "blue-fox", "title": "Remote Review"}},
                {"kind": "conversation", "id": "c-2", "payload": {"handle": "quiet-lark", "title": ""}},
            ]
        }))
        .into_response();
    }
    let handle = target.strip_prefix("/workspace/api/conversations/by-handle/");
    match handle {
        Some("blue-fox") => axum::Json(json!({
            "rows": [
                {"kind": "conversation", "id": "c-1", "payload": {"handle": "blue-fox", "title": "Remote Review"}},
                {"kind": "turn", "id": "t-1", "position": "1", "payload": {"role": "user", "kind": "message", "content": "Hello from peer"}},
            ]
        }))
        .into_response(),
        Some("missing") => detail(StatusCode::NOT_FOUND, "Unknown conversation handle: missing"),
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
async fn linked_conversation_discovery_prints_the_peers_chats_and_exits_nonzero_on_its_failures() {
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

    let listed = run_spark(
        temp.path(),
        [
            "conversation",
            "list",
            "--environment",
            "env-b",
            "--project",
            "/b/repo",
            "--text",
            "--base-url",
            server.base_url.as_str(),
        ],
    );
    assert_eq!(listed.status.code(), Some(0), "{}", stderr(&listed));
    assert_eq!(
        stdout(&listed),
        "blue-fox@env-b: Remote Review\nquiet-lark@env-b\n"
    );

    let read = run_spark(
        temp.path(),
        [
            "conversation",
            "read",
            "blue-fox@env-b",
            "--text",
            "--base-url",
            server.base_url.as_str(),
        ],
    );
    assert_eq!(read.status.code(), Some(0), "{}", stderr(&read));
    assert!(stdout(&read).contains("Conversation: blue-fox@env-b — Remote Review"));
    assert!(stdout(&read).contains("Hello from peer"));

    for (handle, exit, status, says) in [
        (
            "missing",
            3,
            Some(404),
            "Unknown conversation handle: missing",
        ),
        ("revoked", 1, Some(403), "Revoked token."),
        ("starting", 1, Some(503), "Peer is starting."),
        (
            "plain",
            1,
            None,
            "answered 200 OK with a body that is not JSON",
        ),
    ] {
        let failed = run_spark(
            temp.path(),
            [
                "conversation",
                "read",
                handle,
                "--environment",
                "env-b",
                "--base-url",
                server.base_url.as_str(),
            ],
        );
        assert_eq!(
            failed.status.code(),
            Some(exit),
            "{handle}: {}",
            stderr(&failed)
        );
        assert!(failed.stdout.is_empty(), "{handle}: {}", stdout(&failed));
        let error: Value = serde_json::from_slice(&failed.stderr).expect("stderr json");
        match status {
            Some(code) => assert_eq!(error["status_code"], code, "{handle}: {error}"),
            None => assert!(error["status_code"].is_null(), "{handle}: {error}"),
        }
        assert!(
            error["error"].as_str().expect("error").contains(says),
            "{handle}: {error}"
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
                "environment",
                "link",
                "projects",
                "env-b",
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
            mode: "conversation".to_string(),
            flow_name: String::new(),
            static_context: Map::new(),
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

/// `project register|metadata|state|delete`, `inbox`, and `trigger issues`
/// reach the real routes and their storage.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn project_inbox_and_trigger_issue_cli_use_the_real_routes() {
    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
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

    for args in [
        "project register src",
        "project delete .",
        "conversation create --project .",
        "conversation list --project ../repo",
        "conversation create --environment mac --project .",
        "request list --project .",
        "board list --project .",
        "inbox --project ~/repo",
    ] {
        let result = spark(&args.split_whitespace().collect::<Vec<_>>());
        assert_eq!(result.status.code(), Some(2), "{args}: {}", stderr(&result));
        assert!(
            stderr(&result).contains("absolute"),
            "{args}: {}",
            stderr(&result)
        );
    }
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
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn conversation_instructions_sets_and_clears_through_real_routes() {
    use std::io::Write;
    use std::process::Stdio;

    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_dir = registered_project(&settings, &temp.path().join("project"));
    let project = project_dir.as_str();
    let server = spawn_server(settings.clone()).await;

    let created = run_spark(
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
    assert_eq!(created.status.code(), Some(0), "{}", stderr(&created));
    let chat: Value = serde_json::from_slice(&created.stdout).expect("chat json");
    let handle = chat["conversation_handle"]
        .as_str()
        .expect("conversation_handle");

    // Set via inline --message.
    let set = run_spark(
        temp.path(),
        [
            "conversation",
            "instructions",
            handle,
            "--message",
            "Keep replies concise.",
            "--base-url",
            server.base_url.as_str(),
        ],
    );
    assert_eq!(set.status.code(), Some(0), "{}", stderr(&set));
    assert_eq!(
        serde_json::from_slice::<Value>(&set.stdout).expect("set json"),
        json!({"ok": true})
    );

    // Update via stdin (`--message -`).
    let mut child = Command::new(spark_bin())
        .args([
            "conversation",
            "instructions",
            handle,
            "--message",
            "-",
            "--base-url",
            server.base_url.as_str(),
        ])
        .env_clear()
        .env("HOME", temp.path())
        .env("SPARK_HOME", temp.path().join("spark-home"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn spark");
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"Line one\nLine two\n")
        .unwrap();
    let from_stdin = child.wait_with_output().expect("wait spark");
    assert_eq!(from_stdin.status.code(), Some(0), "{}", stderr(&from_stdin));
    assert_eq!(
        serde_json::from_slice::<Value>(&from_stdin.stdout).expect("stdin json"),
        json!({"ok": true})
    );

    // Clear via `--clear`.
    let cleared = run_spark(
        temp.path(),
        [
            "conversation",
            "instructions",
            handle,
            "--clear",
            "--base-url",
            server.base_url.as_str(),
        ],
    );
    assert_eq!(cleared.status.code(), Some(0), "{}", stderr(&cleared));
    assert_eq!(
        serde_json::from_slice::<Value>(&cleared.stdout).expect("clear json"),
        json!({"ok": true})
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn board_cli_posts_searches_reads_replies_follows_dedups_and_unfollows_through_real_routes() {
    use std::io::Write;
    use std::process::Stdio;

    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_dir = registered_project(&settings, &temp.path().join("project"));
    let project = project_dir.as_str();
    let server = spawn_server(settings.clone()).await;

    // Create an ordinary local conversation to follow board topics.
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

    // Post a topic via stdin `--message -`.
    let mut post_child = Command::new(spark_bin())
        .args([
            "board",
            "post",
            "--project",
            project,
            "--subject",
            "Release readiness",
            "--message",
            "-",
            "--base-url",
            server.base_url.as_str(),
        ])
        .current_dir(project)
        .env_clear()
        .env("HOME", temp.path())
        .env("SPARK_HOME", temp.path().join("spark-home"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn spark board post");
    post_child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"Opening checklist line 1.\nLine 2.\n")
        .unwrap();
    let posted = post_child
        .wait_with_output()
        .expect("wait spark board post");
    assert_eq!(posted.status.code(), Some(0), "{}", stderr(&posted));
    let posted_json: Value = serde_json::from_slice(&posted.stdout).expect("post json");
    let topic_id = posted_json["id"].as_i64().expect("topic id");
    assert!(topic_id > 0);
    let topic_id_str = topic_id.to_string();

    // Follow the topic from the conversation (first follow creates trigger).
    let run_as_chat = |args: &[&str]| {
        Command::new(spark_bin())
            .args(args)
            .env_clear()
            .env("HOME", temp.path())
            .env("SPARK_HOME", temp.path().join("spark-home"))
            .env("SPARK_API_TOKEN", owner_token(temp.path()))
            .env("SPARK_CONVERSATION_HANDLE", handle)
            .env("SPARK_PROJECT_PATH", project)
            .output()
            .expect("run spark as chat")
    };
    let followed = run_as_chat(&[
        "board",
        "follow",
        &topic_id_str,
        "--base-url",
        server.base_url.as_str(),
    ]);
    assert_eq!(followed.status.code(), Some(0), "{}", stderr(&followed));
    let follow_json: Value = serde_json::from_slice(&followed.stdout).expect("follow json");
    let trigger_id = follow_json["trigger_id"].as_str().expect("trigger_id");
    let revision = follow_json["revision"].as_str().expect("revision");
    assert_eq!(follow_json["topic_id"], topic_id);
    assert_eq!(follow_json["already_following"], false);
    assert_eq!(follow_json["trigger"]["enabled"], true);
    assert_eq!(follow_json["trigger"]["source_type"], "board_reply");
    assert_eq!(
        follow_json["trigger"]["source"],
        json!({"topic_id": topic_id})
    );
    assert_eq!(follow_json["trigger"]["action"]["mode"], "conversation");
    assert_eq!(
        follow_json["trigger"]["action"]["conversation_id"],
        conversation_id
    );
    assert_eq!(
        follow_json["unfollow_command"],
        format!("spark trigger delete {trigger_id} --expected-revision {revision}")
    );

    // Repeat follow reuses the same trigger without creating duplicates.
    let refollowed = run_as_chat(&[
        "board",
        "follow",
        &topic_id_str,
        "--text",
        "--base-url",
        server.base_url.as_str(),
    ]);
    assert_eq!(refollowed.status.code(), Some(0), "{}", stderr(&refollowed));
    assert!(stdout(&refollowed).contains(&format!(
        "Already following board topic #{topic_id} via trigger {trigger_id}."
    )));
    assert!(stdout(&refollowed).contains(&format!(
        "spark trigger delete {trigger_id} --expected-revision {revision}"
    )));

    // Reply, list, search, and read through real routes.
    let replied = run_spark(
        temp.path(),
        [
            "board",
            "reply",
            &topic_id_str,
            "--project",
            project,
            "--message",
            "Green across all checks.",
            "--base-url",
            server.base_url.as_str(),
        ],
    );
    assert_eq!(replied.status.code(), Some(0), "{}", stderr(&replied));
    let reply_json: Value = serde_json::from_slice(&replied.stdout).expect("reply json");
    let reply_id = reply_json["id"].as_i64().expect("reply id");
    assert!(reply_id > topic_id);

    let listed = run_spark(
        temp.path(),
        [
            "board",
            "list",
            "--project",
            project,
            "--limit",
            "10",
            "--text",
            "--base-url",
            server.base_url.as_str(),
        ],
    );
    assert_eq!(listed.status.code(), Some(0), "{}", stderr(&listed));
    assert!(stdout(&listed).contains(&format!("#{topic_id} Release readiness")));
    assert!(stdout(&listed).contains("1 reply"));

    let searched = run_spark(
        temp.path(),
        [
            "board",
            "search",
            "all checks",
            "--project",
            project,
            "--base-url",
            server.base_url.as_str(),
        ],
    );
    assert_eq!(searched.status.code(), Some(0), "{}", stderr(&searched));
    let search_json: Value = serde_json::from_slice(&searched.stdout).expect("search json");
    assert_eq!(search_json["topics"].as_array().unwrap().len(), 1);
    assert_eq!(search_json["topics"][0]["id"], topic_id);

    let read = run_spark(
        temp.path(),
        [
            "board",
            "read",
            &topic_id_str,
            "--project",
            project,
            "--last",
            "10",
            "--text",
            "--base-url",
            server.base_url.as_str(),
        ],
    );
    assert_eq!(read.status.code(), Some(0), "{}", stderr(&read));
    assert!(stdout(&read).contains("Opening checklist line 1.\nLine 2."));
    assert!(stdout(&read).contains("Green across all checks."));

    // Following a missing topic reports failure to arm with trigger ID and reason.
    let missing_follow = run_as_chat(&[
        "board",
        "follow",
        "999999",
        "--base-url",
        server.base_url.as_str(),
    ]);
    assert_eq!(missing_follow.status.code(), Some(1));
    assert!(stderr(&missing_follow).contains("failed to arm"));

    // Unfollow using the exact taught `unfollow_command` output (verifying args + revision).
    let unfollow_command = follow_json["unfollow_command"]
        .as_str()
        .expect("unfollow_command");
    let mut unfollow_args: Vec<&str> = unfollow_command.split_whitespace().skip(1).collect();
    unfollow_args.extend(["--base-url", server.base_url.as_str()]);
    let unfollowed = run_as_chat(&unfollow_args);
    assert_eq!(unfollowed.status.code(), Some(0), "{}", stderr(&unfollowed));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn board_cli_joins_hosts_retries_idempotently_and_leaves_through_real_routes() {
    let host_temp = tempfile::tempdir().expect("host tempdir");
    let host_settings = settings(host_temp.path());
    let host_project = registered_project(&host_settings, &host_temp.path().join("shared-host"));
    let host_server = spawn_server(host_settings.clone()).await;

    let client_temp = tempfile::tempdir().expect("client tempdir");
    let client_settings = settings(client_temp.path());
    let local_project = registered_project(&client_settings, &client_temp.path().join("local-app"));
    let client_server = spawn_server(client_settings.clone()).await;

    // Pair client -> host via real CLI environment pairing commands.
    let pair = run_spark(
        host_temp.path(),
        [
            "environment",
            "pair-code",
            "--label",
            "host-link",
            "--base-url",
            host_server.base_url.as_str(),
        ],
    );
    assert_eq!(pair.status.code(), Some(0), "{}", stderr(&pair));
    let pair_json: Value = serde_json::from_slice(&pair.stdout).expect("pair json");
    let host_env_id = pair_json["environment_id"]
        .as_str()
        .expect("host environment_id")
        .to_string();
    let code = pair_json["code"].as_str().expect("pair code");

    let linked = run_spark(
        client_temp.path(),
        [
            "environment",
            "link",
            "add",
            "--origin",
            host_server.base_url.as_str(),
            "--expected-id",
            host_env_id.as_str(),
            "--code",
            code,
            "--label",
            "host-box",
            "--base-url",
            client_server.base_url.as_str(),
        ],
    );
    assert_eq!(linked.status.code(), Some(0), "{}", stderr(&linked));

    let board = |args: &[&str]| {
        let base = ["board", "--base-url", &client_server.base_url];
        run_spark(
            client_temp.path(),
            [base.as_slice(), args, &["--project", &local_project]].concat(),
        )
    };
    let ok = |args: &[&str]| {
        let result = board(args);
        assert!(result.status.success(), "{args:?}: {}", stderr(&result));
        stdout(&result)
    };
    let parsed = |args: &[&str]| serde_json::from_str::<Value>(&ok(args)).unwrap();
    let conflict = |args: &[&str]| {
        let result = board(args);
        assert_eq!(result.status.code(), Some(1));
        assert_eq!(
            serde_json::from_slice::<Value>(&result.stderr).unwrap()["status_code"],
            409
        );
    };

    let local = parsed(&["status"]);
    assert!(local["binding"].is_null());
    let local_post = [
        "post",
        "--subject",
        "Local only",
        "--message",
        "Stays local",
        "--client-post-id",
        "local-topic-1",
    ];
    let topic = parsed(&local_post);
    let retry = parsed(&local_post);
    assert_eq!(retry["id"], topic["id"]);
    assert_eq!(retry["duplicate"], true);
    conflict(&[
        "post",
        "--subject",
        "Local only",
        "--message",
        "Different",
        "--client-post-id",
        "local-topic-1",
    ]);

    let host = format!("{host_project}@{host_env_id}");
    assert!(ok(&["join", "shared-host@host-box", "--text"]).contains(&host));
    assert!(ok(&["status", "--text"]).contains(&host));

    // Both boards have topic #1. A draft pinned to the old one must not land on the new one.
    let opening = parsed(&[
        "post",
        "--subject",
        "Hosted thread",
        "--message",
        "Posted across link",
        "--client-post-id",
        "remote-post-1",
    ]);
    assert_eq!(opening["id"], topic["id"]);
    let id = opening["id"].to_string();
    conflict(&[
        "reply",
        &id,
        "--message",
        "Stale",
        "--board-key",
        local["board_key"].as_str().unwrap(),
    ]);
    let page = parsed(&["read", &id]);
    assert_eq!(page["replies"], json!([]));
    let reply = [
        "reply",
        &id,
        "--message",
        "First remote reply",
        "--client-post-id",
        "remote-reply-1",
        "--board-key",
        page["board_key"].as_str().unwrap(),
        "--text",
    ];
    ok(&reply);
    assert!(ok(&reply).contains("already posted (duplicate retry)."));

    let listed = ok(&["list", "--text"]);
    assert!(listed.starts_with(&format!("Shared board: {host}\n")));
    assert!(listed.contains("Hosted thread") && !listed.contains("Local only"));
    let read = ok(&["read", &id, "--text"]);
    assert!(read.starts_with(&format!("Shared board: {host}\n")));
    assert!(read.contains("Posted across link") && read.contains("First remote reply"));

    assert!(ok(&["leave", "--text"]).contains("local board"));
    conflict(&reply);
    let restored = ok(&["list", "--text"]);
    assert!(!restored.contains("Shared board:"));
    assert!(restored.contains("Local only") && !restored.contains("Hosted thread"));
}
