#[path = "../../../crates/spark-http/tests/contracts/isolated_home.rs"]
mod isolated_home;
#[path = "../../../crates/test-fixtures/isolated_spark_env.rs"]
mod isolated_spark_env;
use isolated_home::isolate_home;

use std::fs;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use spark_common::paths::ProcessEnvironment;
use spark_desktop::desktop_core::{
    bootstrap_desktop_runtime, core_config_file, desktop_settings_revision, frontend_url_for_addr,
    load_desktop_settings, server_host_for_settings, set_remote_access_enabled, settings_view,
    start_desktop_server, DesktopPaths, DesktopServerSettings, LOCAL_BIND_HOST, REMOTE_BIND_HOST,
};

#[test]
fn desktop_uses_spark_home_or_home_dot_spark_as_its_data_directory() {
    const CHILD: &str = "SPARK_DESKTOP_DATA_DIR_TEST_EXPECTED";
    const NAME: &str = "desktop_uses_spark_home_or_home_dot_spark_as_its_data_directory";
    if let Ok(expected) = std::env::var(CHILD) {
        let expected = std::path::PathBuf::from(expected);
        let paths = DesktopPaths::resolve(expected.join("tauri-config"), &ProcessEnvironment)
            .expect("resolve paths");
        assert_eq!(paths.data_dir, expected);
        fs::create_dir_all(expected.join("config")).unwrap();
        fs::write(
            expected.join("config/spark.toml"),
            "[desktop]\nremote_access_enabled = true\n",
        )
        .unwrap();
        let desktop = load_desktop_settings(&paths).expect("desktop settings");
        assert!(desktop.remote_access_enabled);

        let boot = bootstrap_desktop_runtime(&desktop, &ProcessEnvironment).expect("bootstrap");
        assert_eq!(boot.settings.data_dir, expected);
        assert_eq!(boot.settings.bundled_dir(), expected.join("bundled"));
        assert_eq!(boot.bind_host, REMOTE_BIND_HOST);
        return;
    }
    let temp = tempfile::tempdir().expect("tempdir");
    // Canonicalize: TempDir may be symlinked (macOS /var -> /private/var) while
    // resolved settings paths are physical.
    let root = temp.path().canonicalize().expect("canonical tempdir");
    let home = root.join("home");
    fs::create_dir_all(&home).unwrap();
    for spark_home in [None, Some(root.join("spark-home"))] {
        let expected = spark_home.clone().unwrap_or_else(|| home.join(".spark"));
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .args(["--exact", NAME, "--nocapture"])
            .env(CHILD, &expected)
            .env("HOME", &home);
        match &spark_home {
            Some(path) => child.env("SPARK_HOME", path),
            None => child.env_remove("SPARK_HOME"),
        };
        let output = child.output().unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn first_launch_writes_the_bundled_library_into_desktop_runtime() {
    let temp = tempfile::tempdir().expect("tempdir");
    let paths = DesktopPaths::new(temp.path().join("data"), temp.path().join("config"));

    let bootstrap =
        bootstrap_desktop_runtime(&DesktopServerSettings::default(), &spark_home(&paths))
            .expect("bootstrap");

    let bundled = bootstrap.settings.bundled_dir();
    assert!(bundled
        .join("flows/software-development/implement-change/flow.md")
        .is_file());
    assert!(bundled.join("roles/coordinator.md").is_file());
    for name in ["authoring", "review"] {
        assert!(bundled.join(format!("model-profiles/{name}.md")).is_file());
    }
    assert!(!bootstrap
        .settings
        .config_dir
        .join("flow-catalog.toml")
        .exists());
}

#[test]
fn remote_toggle_maps_to_local_or_remote_bind_host_and_requires_confirmation() {
    let temp = tempfile::tempdir().expect("tempdir");
    let paths = DesktopPaths::new(temp.path().join("data"), temp.path().join("config"));

    let default_settings = load_desktop_settings(&paths).expect("default settings");
    assert_eq!(server_host_for_settings(&default_settings), LOCAL_BIND_HOST);
    assert!(set_remote_access_enabled(
        &paths,
        true,
        false,
        &desktop_settings_revision(&paths).unwrap()
    )
    .is_err());

    let enabled = set_remote_access_enabled(
        &paths,
        true,
        true,
        &desktop_settings_revision(&paths).unwrap(),
    )
    .expect("enable remote");
    assert_eq!(server_host_for_settings(&enabled), REMOTE_BIND_HOST);
    assert!(fs::read_to_string(core_config_file(&paths))
        .unwrap()
        .contains("remote_access_enabled = true"));

    let disabled = set_remote_access_enabled(
        &paths,
        false,
        false,
        &desktop_settings_revision(&paths).unwrap(),
    )
    .expect("disable remote");
    assert_eq!(server_host_for_settings(&disabled), LOCAL_BIND_HOST);
}

#[test]
fn settings_view_marks_remote_change_as_restart_required_for_running_server() {
    let view = settings_view(
        &DesktopServerSettings {
            remote_access_enabled: true,
        },
        LOCAL_BIND_HOST,
        "http://127.0.0.1:42001/",
        "revision".into(),
    );

    assert_eq!(view.bind_host, REMOTE_BIND_HOST);
    assert!(view.requires_restart);
}

#[test]
fn frontend_url_uses_in_process_server_port_and_loopback_for_unspecified_bind() {
    let local = frontend_url_for_addr(SocketAddr::from(([127, 0, 0, 1], 49152)));
    let remote_bound = frontend_url_for_addr(SocketAddr::from(([0, 0, 0, 0], 49153)));

    assert_eq!(local, "http://127.0.0.1:49152/");
    assert_eq!(remote_bound, "http://127.0.0.1:49153/");
}

#[test]
fn desktop_server_serves_web_ui_from_in_process_loopback_url() {
    let temp = tempfile::tempdir().expect("tempdir");
    let paths = DesktopPaths::new(temp.path().join("data"), temp.path().join("config"));
    let bootstrap =
        bootstrap_desktop_runtime(&DesktopServerSettings::default(), &spark_home(&paths))
            .expect("bootstrap");

    let mut server =
        start_desktop_server(bootstrap.settings, &bootstrap.bind_host).expect("desktop server");
    let server_url = server.url().to_string();

    assert!(server_url.starts_with("http://127.0.0.1:"), "{server_url}");
    let response = http_client(&paths)
        .get(&server_url)
        .send()
        .expect("desktop index response");

    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        Some("text/html; charset=utf-8")
    );
    assert!(response
        .text()
        .expect("index html")
        .contains("<div id=\"root\"></div>"));

    server.shutdown();
}

#[test]
fn desktop_server_shutdown_request_does_not_wait_for_live_event_stream_to_drain() {
    let temp = tempfile::tempdir().expect("tempdir");
    let paths = DesktopPaths::new(temp.path().join("data"), temp.path().join("config"));
    let bootstrap =
        bootstrap_desktop_runtime(&DesktopServerSettings::default(), &spark_home(&paths))
            .expect("bootstrap");
    let mut server =
        start_desktop_server(bootstrap.settings, &bootstrap.bind_host).expect("desktop server");

    assert!(server
        .bootstrap_url
        .starts_with(&format!("{}auth/bootstrap?token=", server.url())));
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let response = client.get(&server.bootstrap_url).send().unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::SEE_OTHER);
    let cookie = response.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let live_events_response = client
        .get(format!("{}workspace/api/live/events", server.url()))
        .header("cookie", cookie)
        .send()
        .expect("live events response");
    assert_eq!(live_events_response.status(), reqwest::StatusCode::OK);

    let started_at = Instant::now();
    server.request_shutdown();

    assert!(
        started_at.elapsed() < Duration::from_millis(250),
        "shutdown request should not block on the live events connection"
    );
    drop(live_events_response);
}

#[test]
#[ignore = "requires SPARK_CODEX_APP_SERVER_BIN or a real codex app-server binary"]
fn desktop_server_codex_smoke_persists_codex_app_server_backend_marker() {
    let codex_bin = std::env::var("SPARK_CODEX_APP_SERVER_BIN")
        .expect("set SPARK_CODEX_APP_SERVER_BIN to codex app-server or the repo fake binary");
    assert!(!codex_bin.trim().is_empty());

    let temp = tempfile::tempdir().expect("tempdir");
    let paths = DesktopPaths::new(temp.path().join("data"), temp.path().join("config"));
    let log_path = temp.path().join("fake-codex-rpc.jsonl");
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_MODE", "default");
    let _log_guard = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_LOG", &log_path);
    let _runtime_guard = EnvVarGuard::set(
        "ATTRACTOR_CODEX_RUNTIME_ROOT",
        temp.path().join("codex-runtime"),
    );
    let bootstrap =
        bootstrap_desktop_runtime(&DesktopServerSettings::default(), &spark_home(&paths))
            .expect("bootstrap");
    let settings = bootstrap.settings.clone();
    let mut server =
        start_desktop_server(bootstrap.settings, &bootstrap.bind_host).expect("desktop server");

    let conversation_id = "desktop-codex-smoke";
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project dir");
    let response = http_client(&paths)
        .post(format!(
            "{}workspace/api/conversations/{conversation_id}/turns",
            server.url()
        ))
        .json(&serde_json::json!({
            "project_path": project_path,
            "message": "Run the desktop Codex smoke.",
            "provider": "codex",
            "model": "gpt-codex-test",
            "reasoning_effort": "HIGH",
            "chat_mode": "chat"
        }))
        .send()
        .expect("conversation turn response");

    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let body = response
        .json::<serde_json::Value>()
        .expect("conversation turn body");
    assert_eq!(body["conversation_id"], conversation_id);
    assert!(body["turns"].as_array().is_some_and(|turns| {
        turns.iter().any(|turn| {
            turn["role"] == "assistant" && turn["status"] == "complete" && turn["content"] == "Ack"
        })
    }));

    let snapshot: serde_json::Value = http_client(&paths)
        .get(format!(
            "{}workspace/api/conversations/{conversation_id}?project_path={}",
            server.url(),
            project_path.to_string_lossy()
        ))
        .send()
        .expect("conversation response")
        .json()
        .expect("conversation body");
    assert!(snapshot["segments"].as_array().is_some_and(|segments| {
        segments
            .iter()
            .any(|segment| segment["source"]["backend"] == "codex_app_server")
    }));
    let _ = settings;

    server.shutdown();
}

/// Points settings resolution at the test's data directory, never the real one.
fn spark_home(paths: &DesktopPaths) -> std::collections::BTreeMap<String, String> {
    isolate_home();
    [(
        "SPARK_HOME".to_string(),
        paths.data_dir.to_string_lossy().into_owned(),
    )]
    .into()
}

fn http_client(paths: &DesktopPaths) -> reqwest::blocking::Client {
    let token = fs::read_to_string(paths.data_dir.join("runtime/owner.token")).unwrap();
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
    reqwest::blocking::Client::builder()
        .default_headers(headers)
        .no_proxy()
        .timeout(Duration::from_secs(15))
        .build()
        .expect("http client")
}

struct EnvVarGuard {
    key: &'static str,
    previous: Option<std::ffi::OsString>,
}

impl EnvVarGuard {
    fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
        let previous = std::env::var_os(key);
        std::env::set_var(key, value);
        Self { key, previous }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        if let Some(previous) = self.previous.as_ref() {
            std::env::set_var(self.key, previous);
        } else {
            std::env::remove_var(self.key);
        }
    }
}

#[test]
fn main_window_leaves_file_drops_to_the_web_ui() {
    // Synthetic frontend drop events bypass Tauri's native drag-drop handler, so
    // only the window builder shows whether real file drops reach HTML5 handlers.
    let source = include_str!("../src/lib.rs");
    let builder = &source[source
        .find("WebviewWindowBuilder::new(app, \"main\"")
        .expect("main window builder")..];
    let builder = &builder[..builder.find(".build()").expect("window build call")];
    assert!(builder.contains(".disable_drag_drop_handler()"));
}

#[test]
fn tauri_frontend_hooks_and_dist_name_the_repository_frontend() {
    // The Tauri CLI otherwise runs hooks from the first ancestor without a
    // package.json; an explicit cwd makes them relative to this directory,
    // like frontendDist.
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let frontend = manifest.join("../../frontend").canonicalize().unwrap();
    let config: serde_json::Value =
        serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
    let build = &config["build"];
    for (hook, script) in [("beforeBuildCommand", "build"), ("beforeDevCommand", "dev")] {
        assert_eq!(build[hook]["cwd"], ".", "{hook}");
        let command = build[hook]["script"].as_str().unwrap();
        let prefix = command
            .strip_prefix("npm --prefix ")
            .and_then(|rest| rest.strip_suffix(&format!(" run {script}")))
            .unwrap_or_else(|| panic!("{hook}: {command}"));
        assert_eq!(manifest.join(prefix).canonicalize().unwrap(), frontend);
    }
    let dist = manifest.join(build["frontendDist"].as_str().unwrap());
    assert_eq!(dist.parent().unwrap().canonicalize().unwrap(), frontend);
    assert_eq!(dist.file_name().unwrap(), "dist");
}

#[test]
fn desktop_permissions_are_restricted_to_expected_commands_and_origins() {
    let capability: serde_json::Value =
        serde_json::from_str(include_str!("../capabilities/default.json")).unwrap();
    let permissions = capability["permissions"].as_array().unwrap();
    assert_eq!(capability["windows"], serde_json::json!(["main"]));
    assert_eq!(
        capability["remote"],
        serde_json::json!({"urls": ["http://127.0.0.1:*"]})
    );
    let desktop: serde_json::Value =
        serde_json::from_str(include_str!("../permissions/desktop.json")).unwrap();
    assert_eq!(desktop["permission"].as_array().unwrap().len(), 1);
    assert_eq!(
        desktop["permission"][0]["identifier"],
        "allow-desktop-settings"
    );
    assert_eq!(
        desktop["permission"][0]["commands"],
        serde_json::json!({
            "allow": [
                "desktop_client_identity",
                "desktop_server_settings",
                "set_desktop_remote_access_enabled",
                "set_desktop_lan_sharing_enabled"
            ]
        })
    );
    assert_eq!(
        permissions,
        &vec![
            serde_json::json!("core:default"),
            serde_json::json!("allow-desktop-settings"),
            serde_json::json!({
                "identifier": "opener:allow-open-url",
                "allow": [{"url": "http://*"}, {"url": "https://*"}]
            })
        ]
    );
}

#[test]
fn desktop_runtime_and_model_settings_survive_restarts_on_different_ports() {
    let temp = tempfile::tempdir().unwrap();
    let paths = DesktopPaths::new(temp.path().join("data"), temp.path().join("config"));
    let client_id = spark_desktop::desktop_core::desktop_client_identity(&paths).unwrap();
    let desktop = load_desktop_settings(&paths).unwrap();
    let bootstrap = bootstrap_desktop_runtime(&desktop, &spark_home(&paths)).unwrap();
    let mut first = start_desktop_server(bootstrap.settings, LOCAL_BIND_HOST).unwrap();
    let first_url = first.url().to_string();
    let client = http_client(&paths);
    let document: serde_json::Value = client
        .get(format!("{first_url}workspace/api/settings"))
        .send()
        .unwrap()
        .json()
        .unwrap();
    let runs = temp.path().canonicalize().unwrap().join("new-runs");
    let response = client.patch(format!("{first_url}workspace/api/settings")).json(&serde_json::json!({
        "expected_revision": document["runtime"]["revision"], "section": "runtime", "value": {"runs_dir": runs, "project_roots": []}
    })).send().unwrap();
    assert!(
        response.status().is_success(),
        "{}",
        response.text().unwrap()
    );
    let saved: serde_json::Value = response.json().unwrap();
    let model_response = client.patch(format!("{first_url}workspace/api/settings")).json(&serde_json::json!({
        "expected_revision": saved["models"]["revision"], "section": "models", "value": {"provider": "codex", "model": "restart-model"}
    })).send().unwrap();
    assert!(model_response.status().is_success());
    let preference_response = client.patch(format!("{first_url}workspace/api/settings")).json(&serde_json::json!({
        "expected_revision": "absent", "section": "client_preferences",
        "value": {"client_id": client_id, "preferences": {"editor_mode": "files", "editor_sidebar_width": 400}}
    })).send().unwrap();
    assert!(preference_response.status().is_success());
    // One server per Spark home: the first releases it before the restart.
    // Holding its old port makes the replacement necessarily get another.
    let first_port: SocketAddr = first_url
        .trim_start_matches("http://")
        .trim_end_matches('/')
        .parse()
        .unwrap();
    first.shutdown();
    let _held_port = std::net::TcpListener::bind(first_port).unwrap();
    let restarted =
        bootstrap_desktop_runtime(&load_desktop_settings(&paths).unwrap(), &spark_home(&paths))
            .unwrap();
    assert_eq!(restarted.settings.runs_dir, Some(runs.clone()));
    let mut second = start_desktop_server(restarted.settings, LOCAL_BIND_HOST).unwrap();
    assert_ne!(second.url(), first_url);
    let client = http_client(&paths);
    assert_eq!(
        spark_desktop::desktop_core::desktop_client_identity(&paths).unwrap(),
        client_id
    );
    let preferences: serde_json::Value = client
        .get(format!(
            "{}workspace/api/settings?client_id={client_id}",
            second.url()
        ))
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(
        preferences["preferences"]["effective"]["editor_sidebar_width"],
        400
    );
    assert_eq!(
        preferences["preferences"]["effective"]["editor_mode"],
        "files"
    );
    let response: serde_json::Value = client
        .get(format!("{}workspace/api/settings", second.url()))
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(
        response["runtime"]["effective"]["runs_dir"],
        runs.to_string_lossy().as_ref()
    );
    assert_eq!(response["models"]["stored"]["model"], "restart-model");
    assert_eq!(response["models"]["effective"]["model"], "restart-model");
    second.shutdown();
}

#[test]
fn a_second_desktop_server_on_one_home_reports_the_lock_and_releases_everything() {
    let temp = tempfile::tempdir().unwrap();
    let paths = DesktopPaths::new(temp.path().join("data"), temp.path().join("config"));
    let bootstrap =
        bootstrap_desktop_runtime(&DesktopServerSettings::default(), &spark_home(&paths)).unwrap();
    let mut first = start_desktop_server(bootstrap.settings.clone(), LOCAL_BIND_HOST).unwrap();
    let error = match start_desktop_server(bootstrap.settings.clone(), LOCAL_BIND_HOST) {
        Ok(_) => panic!("a second server on the same home started"),
        Err(error) => error,
    };
    assert!(
        error.starts_with("Unable to initialize desktop server:")
            && error.contains("Another Spark server"),
        "{error}"
    );
    // The failed start left the running server untouched.
    let status = http_client(&paths)
        .get(format!("{}workspace/api/settings", first.url()))
        .send()
        .unwrap()
        .status();
    assert!(status.is_success());
    first.shutdown();
    // Neither start kept the home: a fresh server opens it.
    let mut again = start_desktop_server(bootstrap.settings, LOCAL_BIND_HOST).unwrap();
    again.shutdown();
}

#[test]
fn native_settings_save_publishes_through_existing_http_live_transport() {
    use std::io::{BufRead, BufReader};
    let temp = tempfile::tempdir().unwrap();
    let paths = DesktopPaths::new(temp.path().join("data"), temp.path().join("config"));
    let bootstrap =
        bootstrap_desktop_runtime(&DesktopServerSettings::default(), &spark_home(&paths)).unwrap();
    let mut server = start_desktop_server(bootstrap.settings, &bootstrap.bind_host).unwrap();
    let response = http_client(&paths)
        .get(format!(
            "{}workspace/api/live/events?include_settings=true",
            server.url()
        ))
        .send()
        .unwrap();
    assert!(response.status().is_success());
    let original = desktop_settings_revision(&paths).unwrap();
    assert!(server
        .save_remote_access(&paths, true, false, &original)
        .is_err());
    assert_eq!(desktop_settings_revision(&paths).unwrap(), original);
    server
        .save_remote_access(&paths, true, true, &original)
        .unwrap();
    let revision = desktop_settings_revision(&paths).unwrap();
    assert!(server
        .save_remote_access(&paths, false, false, &original)
        .is_err());
    let mut stream = BufReader::new(response);
    loop {
        let mut line = String::new();
        assert!(stream.read_line(&mut line).unwrap() > 0);
        if let Some(payload) = line.strip_prefix("data: ") {
            let event: serde_json::Value = serde_json::from_str(payload).unwrap();
            if event["type"] == "settings.changed" {
                assert_eq!(event["payload"]["section"], "desktop");
                assert_eq!(event["payload"]["revision"], revision);
                break;
            }
        }
    }
    drop(stream);
    server.shutdown();
}

#[test]
fn desktop_retains_environment_selected_startup_paths() {
    const CHILD: &str = "SPARK_DESKTOP_PRECEDENCE_TEST_ROOT";
    let Ok(root) = std::env::var(CHILD) else {
        let temp = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "desktop_retains_environment_selected_startup_paths",
                "--nocapture",
            ])
            .env(CHILD, temp.path())
            .env(
                "SPARK_CLAUDE_CODE_CONFIG_DIR",
                temp.path().join("environment-claude"),
            )
            .env("SPARK_HOME", temp.path().join("data"))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    };
    let root = std::path::PathBuf::from(root);
    let boot =
        bootstrap_desktop_runtime(&DesktopServerSettings::default(), &ProcessEnvironment).unwrap();
    assert_eq!(
        boot.settings.data_dir,
        root.join("data").canonicalize().unwrap()
    );
    let selected = root
        .join("environment-claude")
        .to_string_lossy()
        .into_owned();
    assert_eq!(
        boot.settings.agents.native.claude_config_dir,
        Some(selected.clone())
    );
    let core = boot.settings.config_dir.join("spark.toml");
    let source = fs::read_to_string(&core).unwrap();
    fs::write(
        &core,
        format!("{source}\n[agents.native]\nclaude_config_dir='/after-restart'\n"),
    )
    .unwrap();
    let mut captured = spark_storage::settings::read_execution_configuration(
        &boot.settings.config_dir,
        &std::collections::BTreeMap::new(),
    )
    .unwrap();
    assert_eq!(
        captured.agents.native.claude_config_dir.as_deref(),
        Some("/after-restart")
    );
    captured.retain_startup_settings(&boot.settings);
    assert_eq!(captured.agents.native.claude_config_dir, Some(selected));
}

#[test]
fn desktop_server_runs_before_build_hook_with_its_agent_api_under_the_home_lock() {
    let temp = tempfile::tempdir().unwrap();
    let paths = DesktopPaths::new(temp.path().join("data"), temp.path().join("config"));
    let bootstrap =
        bootstrap_desktop_runtime(&DesktopServerSettings::default(), &spark_home(&paths)).unwrap();
    let data_dir = bootstrap.settings.data_dir.clone();
    fs::create_dir_all(&bootstrap.settings.config_dir).unwrap();
    fs::write(
        bootstrap.settings.config_dir.join("spark.toml"),
        "[models]\nprovider = \"codex\"\nmodel = \"test-model\"\n",
    )
    .unwrap();
    // Startup launches it, and its unknown flow seals it at once.
    let admitted = admit(
        &data_dir,
        "flow",
        serde_json::json!({"flow_name": "missing/flow", "summary": "Run it."}),
        "/b/project",
    );
    let phase = {
        let data_dir = data_dir.clone();
        let admitted = admitted.clone();
        move || {
            spark_storage::environment::EnvironmentRepository::new(&data_dir)
                .in_(&admitted)
                .unwrap()
                .unwrap()
                .phase
        }
    };
    let seen = std::sync::Arc::new(std::sync::Mutex::new(None));
    let record = seen.clone();
    let in_hook = phase.clone();
    let mut server = spark_desktop::desktop_core::start_desktop_server_with_before_build(
        bootstrap.settings,
        LOCAL_BIND_HOST,
        move |api| {
            // The server holds the home lock, and has not yet launched the
            // admitted delegation, or anything else that could spawn agents.
            let locked = matches!(
                spark_storage::ConversationStore::open(&data_dir),
                Err(spark_storage::StorageError::HomeLocked { .. })
            );
            *record.lock().unwrap() = Some((api, locked, in_hook()));
            Ok(())
        },
    )
    .unwrap();
    let (api, locked, phase_in_hook) = seen.lock().unwrap().take().expect("hook ran");
    assert!(locked);
    assert_eq!(phase_in_hook, "accepted");
    assert_eq!(phase(), "sealed", "startup launched it after the hook");
    assert_eq!(format!("{}/", api.base_url), server.url());
    assert_eq!(api.loopback_url, None);
    server.shutdown();
}

#[test]
fn the_app_server_gives_an_agent_launched_at_startup_its_home_and_url() {
    const CHILD: &str = "SPARK_DESKTOP_STARTUP_AGENT_ROOT";
    const NAME: &str = "the_app_server_gives_an_agent_launched_at_startup_its_home_and_url";
    // The agent API is set once per process, so the app's start runs alone.
    let Ok(root) = std::env::var(CHILD) else {
        let temp = tempfile::tempdir().unwrap();
        let root = spark_common::paths::canonicalize_clean(temp.path()).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME, "--nocapture"])
            .env(CHILD, &root)
            .env("SPARK_CODEX_APP_SERVER_BIN", env_dumping_agent(&root))
            .env("ATTRACTOR_CODEX_RUNTIME_ROOT", root.join("codex-runtime"))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    };
    let root = std::path::PathBuf::from(root);
    let paths = DesktopPaths::new(root.join("data"), root.join("config"));
    let bootstrap =
        bootstrap_desktop_runtime(&DesktopServerSettings::default(), &spark_home(&paths)).unwrap();
    let data_dir = bootstrap.settings.data_dir.clone();
    fs::create_dir_all(&bootstrap.settings.config_dir).unwrap();
    fs::write(
        bootstrap.settings.config_dir.join("spark.toml"),
        "[models]\nprovider = \"codex\"\nmodel = \"test-model\"\n",
    )
    .unwrap();
    let project = root.join("project");
    fs::create_dir_all(&project).unwrap();
    let project = project.to_string_lossy().into_owned();
    spark_storage::ProjectRegistry::new(&data_dir)
        .ensure_project_paths(&project)
        .unwrap();
    // A chat delegated while no server ran: its turn is startup's first agent.
    admit(
        &data_dir,
        "conversation",
        serde_json::json!({"message": "Report your environment."}),
        &project,
    );

    let mut server =
        spark_desktop::desktop_core::start_app_server(bootstrap.settings, LOCAL_BIND_HOST).unwrap();
    let dump = root.join("agent.env");
    let deadline = Instant::now() + Duration::from_secs(60);
    while !dump.exists() {
        assert!(Instant::now() < deadline, "no agent was launched");
        std::thread::sleep(Duration::from_millis(50));
    }
    let env = fs::read_to_string(&dump).unwrap();
    let has = |line: String| env.lines().any(|candidate| candidate == line);
    assert!(
        has(format!(
            "SPARK_API_BASE_URL={}",
            server.url().trim_end_matches('/')
        )),
        "{env}"
    );
    assert!(has(format!("SPARK_HOME={}", data_dir.display())), "{env}");
    server.shutdown();
}

#[test]
fn desktop_server_enforces_native_lan_sharing_confirmation_boundary() {
    let temp = tempfile::tempdir().unwrap();
    let paths = DesktopPaths::new(temp.path().join("data"), temp.path().join("config"));
    let bootstrap =
        bootstrap_desktop_runtime(&DesktopServerSettings::default(), &spark_home(&paths)).unwrap();
    let mut server = start_desktop_server(bootstrap.settings, LOCAL_BIND_HOST).unwrap();
    let client = http_client(&paths);

    // HTTP PUT /environment/sharing with enabled: true MUST return 403 Forbidden in Desktop mode
    // and leave LAN sharing disabled.
    let forbidden = client
        .put(format!("{}environment/sharing", server.url()))
        .json(&serde_json::json!({"enabled": true, "confirmed": true}))
        .send()
        .unwrap();
    assert_eq!(forbidden.status(), reqwest::StatusCode::FORBIDDEN);
    let forbidden_body: serde_json::Value = forbidden.json().unwrap();
    assert_eq!(
        forbidden_body["detail"],
        "Enabling LAN sharing in Spark Desktop requires confirming in the Spark Desktop app."
    );
    let status: serde_json::Value = client
        .get(format!("{}environment/sharing", server.url()))
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(status["enabled"], false);
    assert_eq!(status["active"], false);

    // Native enable without warning confirmation fails and leaves sharing disabled.
    let unconfirmed_err = server
        .set_lan_sharing(true, false, None)
        .expect_err("unconfirmed native enable must fail");
    assert!(
        unconfirmed_err.to_ascii_lowercase().contains("confirm"),
        "{unconfirmed_err}"
    );
    let status: serde_json::Value = client
        .get(format!("{}environment/sharing", server.url()))
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(status["enabled"], false);
    assert_eq!(status["active"], false);

    // Native enable with confirmation activates LAN sharing live without restart.
    let enabled = server
        .set_lan_sharing(true, true, None)
        .expect("confirmed native enable should succeed");
    assert!(enabled.enabled);
    assert!(enabled.active);
    assert!(enabled.port.is_some());

    let live_status: serde_json::Value = client
        .get(format!("{}environment/sharing", server.url()))
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(live_status["enabled"], true);
    assert_eq!(live_status["active"], true);
    assert_eq!(live_status["port"], serde_json::json!(enabled.port));

    // HTTP PUT /environment/sharing with enabled: false still works for local-owner requests.
    let disabled = client
        .put(format!("{}environment/sharing", server.url()))
        .json(&serde_json::json!({"enabled": false}))
        .send()
        .unwrap();
    assert_eq!(disabled.status(), reqwest::StatusCode::OK);
    let disabled_body: serde_json::Value = disabled.json().unwrap();
    assert_eq!(disabled_body["enabled"], false);
    assert_eq!(disabled_body["active"], false);

    // Native enable & disable round-trip also works cleanly.
    let reenabled = server
        .set_lan_sharing(true, true, None)
        .expect("re-enable via native command");
    assert!(reenabled.active);
    let redisabled = server
        .set_lan_sharing(false, false, None)
        .expect("disable via native command");
    assert!(!redisabled.enabled);
    assert!(!redisabled.active);

    server.shutdown();
}

/// Records `delegation_id` as admitted from another environment and not yet
/// launched, as a server that stopped before launching it leaves it.
fn admit(
    data_dir: &std::path::Path,
    kind: &str,
    request: serde_json::Value,
    project_path: &str,
) -> String {
    let delegation_id = "00000000-0000-4000-8000-000000000001".to_string();
    spark_storage::environment::EnvironmentRepository::new(data_dir)
        .admit_in(&spark_storage::environment::DelegationIn {
            delegation_id: delegation_id.clone(),
            origin_environment_id: "environment-a".into(),
            project_path: project_path.into(),
            kind: kind.into(),
            request,
            request_sha256: "sha".into(),
            target_kind: if kind == "flow" {
                "run"
            } else {
                "conversation"
            }
            .into(),
            target_id: "00000000-0000-4000-8000-000000000002".into(),
            phase: "accepted".into(),
            result: None,
            created_at: spark_storage::environment::now(),
            sealed_at: None,
            canceled_at: None,
        })
        .unwrap();
    delegation_id
}

/// An agent that writes the environment it was launched with to
/// `agent.env` in `dir`, whole, and exits.
fn env_dumping_agent(dir: &std::path::Path) -> std::path::PathBuf {
    let dump = dir.join("agent.env");
    #[cfg(windows)]
    let (agent, script) = (
        dir.join("agent.cmd"),
        format!(
            "@set \"PART={0}.%RANDOM%\"\r\n@set > \"%PART%\"\r\n@move /y \"%PART%\" \"{0}\" > nul\r\n",
            dump.display()
        ),
    );
    #[cfg(not(windows))]
    let (agent, script) = (
        dir.join("agent"),
        format!(
            "#!/bin/sh\nenv > '{0}.'$$ && mv '{0}.'$$ '{0}'\n",
            dump.display()
        ),
    );
    fs::write(&agent, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&agent, fs::Permissions::from_mode(0o755)).unwrap();
    }
    agent
}
