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

        // The same user can open Preview even from a shell inside stable.
        let preview =
            std::path::PathBuf::from(std::env::var_os("HOME").unwrap()).join(".spark-preview");
        std::env::set_var("SPARK_UI_DIR", expected.join("ui"));
        spark_desktop::desktop_core::configure_preview_home().unwrap();
        let paths =
            DesktopPaths::resolve(preview.join("tauri-config"), &ProcessEnvironment).unwrap();
        assert_eq!(paths.data_dir, preview);
        assert!(std::env::var_os("SPARK_UI_DIR").is_none());
        let desktop = load_desktop_settings(&paths).unwrap();
        assert!(!desktop.remote_access_enabled);
        let boot = bootstrap_desktop_runtime(&desktop, &ProcessEnvironment).unwrap();
        assert_eq!(boot.settings.data_dir, preview);
        assert_eq!(boot.bind_host, LOCAL_BIND_HOST);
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
    let legacy_bundled = paths.data_dir.join("bundled");
    fs::create_dir_all(legacy_bundled.join("flows/old")).expect("legacy flows");
    fs::write(legacy_bundled.join("flows/old/flow.md"), "legacy\n").expect("legacy flow");
    fs::create_dir_all(legacy_bundled.join("model-profiles")).expect("legacy profiles");
    fs::write(
        legacy_bundled.join("model-profiles/authoring.md"),
        "legacy\n",
    )
    .expect("legacy profile");
    let user_file = paths.data_dir.join("definitions/custom.md");
    fs::create_dir_all(user_file.parent().expect("user dir")).expect("user dir");
    fs::write(&user_file, "keep me\n").expect("user file");

    let bootstrap =
        bootstrap_desktop_runtime(&DesktopServerSettings::default(), &spark_home(&paths))
            .expect("bootstrap");

    let bundled = bootstrap.settings.bundled_dir();
    assert!(!bundled.join("flows").exists());
    assert!(!bundled.join("model-profiles").exists());
    assert!(bundled.join("guides/assistant.md").is_file());
    assert!(bundled.join("guides/spark-operations.md").is_file());
    assert!(bundled.join("skills/delegate/SKILL.md").is_file());
    assert_eq!(fs::read_to_string(&user_file).unwrap(), "keep me\n");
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
    let runtime = temp.path().join("codex-runtime");
    let mut env = spark_home(&paths);
    env.insert("SPARK_CODEX_APP_SERVER_BIN".into(), codex_bin);
    env.insert(
        "ATTRACTOR_CODEX_RUNTIME_ROOT".into(),
        runtime.to_string_lossy().into_owned(),
    );
    let bootstrap =
        bootstrap_desktop_runtime(&DesktopServerSettings::default(), &env).expect("bootstrap");
    let mut server =
        start_desktop_server(bootstrap.settings, &bootstrap.bind_host).expect("desktop server");

    let conversation_id = "desktop-codex-smoke";
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project dir");
    let client = http_client(&paths);
    let url = format!(
        "{}workspace/api/conversations/{conversation_id}",
        server.url()
    );
    let response = client
        .post(format!("{url}/turns"))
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
    assert_eq!(body["status"], "accepted");
    let id = body["assistant_turn_id"].as_str().expect("assistant turn");
    // The POST acknowledges the turn before Codex starts.
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let page: serde_json::Value = client
            .get(&url)
            .query(&[("project_path", &project_path)])
            .send()
            .expect("conversation response")
            .json()
            .expect("conversation body");
        assert_eq!(page["conversation_id"], conversation_id);
        let rows = page["rows"].as_array().expect("conversation rows");
        let turn = &rows.iter().find(|row| row["id"] == id).expect("turn row")["payload"];
        if turn["status"] == "complete" {
            assert_eq!(turn["role"], "assistant");
            assert_eq!(turn["content"], "Ack");
            assert!(rows.iter().any(|row| {
                row["turn_id"] == id && row["payload"]["source"]["backend"] == "codex_app_server"
            }));
            break;
        }
        assert!(
            Instant::now() < deadline && turn["status"] != "failed",
            "{turn}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(runtime.join(".codex/config.toml").is_file());
    assert!(!runtime.join(".config").exists());
    assert!(!runtime.join(".local/share").exists());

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
    assert_eq!(desktop["permission"].as_array().unwrap().len(), 3);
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
        desktop["permission"][1]["identifier"],
        "allow-desktop-updater"
    );
    assert_eq!(
        desktop["permission"][1]["commands"],
        serde_json::json!({
            "allow": [
                "desktop_updater_status",
                "desktop_check_for_updates",
                "desktop_install_update_and_restart"
            ]
        })
    );
    assert_eq!(
        desktop["permission"][2]["identifier"],
        "allow-desktop-dictation"
    );
    assert_eq!(
        desktop["permission"][2]["commands"]["allow"],
        serde_json::json!([
            "desktop_dictation_ready",
            "desktop_dictation_install",
            "desktop_dictation_start",
            "desktop_dictation_stop",
            "desktop_dictation_cancel"
        ])
    );
    // The wildcard loopback capability must not include microphone access.
    assert_eq!(
        permissions,
        &vec![
            serde_json::json!("core:default"),
            serde_json::json!("allow-desktop-settings"),
            serde_json::json!("allow-desktop-updater"),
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
    let projects_root = temp.path().canonicalize().unwrap().join("projects-root");
    let response = client.patch(format!("{first_url}workspace/api/settings")).json(&serde_json::json!({
        "expected_revision": document["runtime"]["revision"], "section": "runtime", "value": {"project_roots": [projects_root]}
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
    // Reserve the old port unless another listener already took it.
    let first_port: SocketAddr = first_url
        .trim_start_matches("http://")
        .trim_end_matches('/')
        .parse()
        .unwrap();
    drop((model_response, preference_response, client));
    first.shutdown();
    let _held_port = match std::net::TcpListener::bind(first_port) {
        Ok(listener) => Some(listener),
        Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => None,
        Err(error) => panic!("Failed to reserve {first_port}: {error}"),
    };
    let restarted =
        bootstrap_desktop_runtime(&load_desktop_settings(&paths).unwrap(), &spark_home(&paths))
            .unwrap();
    assert_eq!(
        restarted.settings.project_roots,
        vec![projects_root.clone()]
    );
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
        response["runtime"]["effective"]["project_roots"],
        serde_json::json!([projects_root.to_string_lossy().as_ref()])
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
    let seen = std::sync::Arc::new(std::sync::Mutex::new(None));
    let record = seen.clone();
    let mut server = spark_desktop::desktop_core::start_desktop_server_with_before_build(
        bootstrap.settings,
        LOCAL_BIND_HOST,
        None,
        move |api| {
            let locked = matches!(
                spark_storage::ConversationStore::open(&data_dir),
                Err(spark_storage::StorageError::HomeLocked { .. })
            );
            *record.lock().unwrap() = Some((api, locked));
            Ok(())
        },
    )
    .unwrap();
    let (api, locked) = seen.lock().unwrap().take().expect("hook ran");
    assert!(locked);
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
    // Startup recovery delivers this stored message to the first agent.
    {
        let store = spark_storage::ConversationStore::open(&data_dir).unwrap();
        let repo = spark_storage::ConversationRepository::new(store);
        repo.touch_conversation("chat-startup", &project).unwrap();
        repo.append_inbox_event("chat-startup",spark_storage::conversation::NewInboxEvent {
            id:"startup".into(), kind:"thread.message".into(), source:"peer".into(),
            payload:serde_json::json!({"message":"Report your environment.","sender":{"conversation_handle":"peer","project_path":project}}),
        }).unwrap();
    }
    let mut server =
        spark_desktop::desktop_core::start_app_server(bootstrap.settings, LOCAL_BIND_HOST, None)
            .unwrap();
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

// ---------------------------------------------------------------------------
// Unix GUI PATH hydration, startup-error page, and signed desktop updater E2E
// ---------------------------------------------------------------------------

// Throwaway minisign public keys and static signature over TEST_UPDATER_PAYLOAD.
// No private key is committed anywhere in the repository.
const TEST_UPDATER_PUBKEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDE4RTAxQTRDM0MwNjE2QjYKUldTMkZnWThUQnJnR0lYT1FFZm8vek9FcXYySlovd0dZY2tDc1FyeHUyeVFyWE5TaExHcEpGRmgK";
const TEST_UPDATER_WRONG_PUBKEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDZFOUIyRThGN0FCNUYzRkIKUldUNzg3VjZqeTZiYnFqbm9WalpyRCtMb1NwUTVUY3p6Yytjb2U5emg4YVJTNDlTT2RBdDU5Qm8K";
const TEST_UPDATER_PAYLOAD: &[u8] = b"spark-updater-test-payload-v1\n";
const TEST_UPDATER_SIGNATURE: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVTMkZnWThUQnJnR0hIa2JIMzZUNSs4L3Y3ekVEWnBWVGZxcS95cHltY2xCM0VoNE1UdVo1bzUvOW9oZ3hzamFrRGgzOVVUeVNyRHB5Rm9OUWJNb2YybWQ4OFNSL2p5b2dvPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk3MTc1MjQ0CWZpbGU6cGF5bG9hZC5iaW4KSVVvYUhzc2ZEajlWWnllR20vVzVSV09xQXB2UXVpeUZtYVlKR0VBQzI1QUViZmphdURVMjRGeThwc3lHdm5nMVpIeTJJcFZtK1h5YkFWYlAxanVzQWc9PQo=";

#[test]
fn gui_path_extracts_sentinel_path_ignoring_rc_noise() {
    use spark_desktop::gui_path::extract_sentinel_path;

    let noisy = b"Welcome to zsh!\nmotd line\n__SPARK_PATH_START__/opt/homebrew/bin:/usr/local/bin:/usr/bin__SPARK_PATH_END__\nbye\n";
    assert_eq!(
        extract_sentinel_path(noisy),
        Some(std::ffi::OsString::from(
            "/opt/homebrew/bin:/usr/local/bin:/usr/bin"
        ))
    );
    assert_eq!(extract_sentinel_path(b"no sentinels here"), None);
    assert_eq!(
        extract_sentinel_path(b"__SPARK_PATH_START____SPARK_PATH_END__"),
        None
    );
}

#[test]
fn gui_path_merges_shell_before_existing_and_existing_fallbacks_with_dedup() {
    use spark_desktop::gui_path::merge_paths;

    let temp = tempfile::tempdir().expect("tempdir");
    let shell_bin = temp.path().join("shell-bin");
    let shared_bin = temp.path().join("shared-bin");
    let existing_bin = temp.path().join("existing-bin");
    let fallback_bin = temp.path().join("fallback-bin");
    let missing_fallback = temp.path().join("missing-bin");
    for dir in [&shell_bin, &shared_bin, &existing_bin, &fallback_bin] {
        fs::create_dir_all(dir).expect("create bin dir");
    }

    let shell_path = std::env::join_paths([&shell_bin, &shared_bin]).expect("join shell path");
    let existing_path =
        std::env::join_paths([&shared_bin, &existing_bin]).expect("join existing path");
    let merged = merge_paths(
        Some(shell_path.as_os_str()),
        Some(existing_path.as_os_str()),
        &[shared_bin.clone(), fallback_bin.clone(), missing_fallback],
    )
    .expect("merged path");

    let entries: Vec<std::path::PathBuf> = std::env::split_paths(&merged).collect();
    assert_eq!(
        entries,
        vec![shell_bin, shared_bin, existing_bin, fallback_bin]
    );
}

#[cfg(unix)]
#[test]
fn gui_path_probes_interactive_login_shell_and_bounds_hangs_and_background_stdout() {
    use spark_desktop::gui_path::probe_login_shell;
    use std::os::unix::fs::PermissionsExt;

    // Use checked-in executables so parallel spawns can't inherit a writable
    // descriptor for a freshly created script and cause ETXTBSY on Linux.
    let probe = |name: &str, timeout| {
        let shell = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name);
        // A failed spawn also returns None, which could pass the timeout cases.
        let meta = fs::metadata(&shell).expect(name);
        assert!(
            meta.is_file() && meta.permissions().mode() & 0o111 != 0,
            "{name} must be executable"
        );
        probe_login_shell(&shell, timeout)
    };

    // Verify the interactive login flags and ignore shell startup noise.
    assert_eq!(
        probe("fake-interactive-shell", Duration::from_secs(2)),
        Some(std::ffi::OsString::from("/interactive/rc/bin:/usr/bin"))
    );

    // Either the shell or a background child can hold stdout open indefinitely.
    for name in ["fake-hanging-shell", "fake-bg-hang-shell"] {
        let started = Instant::now();
        assert_eq!(probe(name, Duration::from_millis(200)), None, "{name}");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "{name} probe took {:?}",
            started.elapsed()
        );
    }

    // A sentinel lets the probe finish even while a child holds stdout open.
    let started = Instant::now();
    assert_eq!(
        probe("fake-bg-sentinel-shell", Duration::from_millis(500)),
        Some(std::ffi::OsString::from("/bg/holder/bin:/usr/bin"))
    );
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "bg stdout sentinel probe took {:?}",
        started.elapsed()
    );
}

#[test]
fn startup_error_page_escapes_html_and_displays_verbatim_error() {
    let schema_error = spark_storage::StorageError::UnsupportedConversationDatabase {
        path: std::path::PathBuf::from("/tmp/<spark>&\"home\"/'state.sqlite3'"),
        found: 14,
        expected: 15,
    }
    .to_string();

    let html = spark_desktop::render_startup_error_html(&schema_error);
    assert!(html.contains("<title>Spark failed to start</title>"));
    assert!(html.contains("&lt;spark&gt;&amp;&quot;home&quot;/&#39;state.sqlite3&#39;"));
    assert!(!html.contains("<spark>"));
    assert!(html.contains("Use the Spark build that created it"));
    assert!(html.contains("Keep the database and its backups intact"));
}

#[test]
fn updater_config_and_unconfigured_state_and_release_url_derivation() {
    use spark_desktop::updater::{
        configured_updater_endpoints, release_url_from_endpoints, DesktopUpdaterState,
        UpdaterRuntime, UNCONFIGURED_UPDATER_MESSAGE,
    };

    let mut config = tauri::Config::default();
    assert_eq!(configured_updater_endpoints(&config), None);

    config.plugins.0.insert(
        "updater".to_string(),
        serde_json::json!({
            "pubkey": "  ",
            "endpoints": ["https://github.com/OilProducts/spark/releases/latest/download/latest.json"]
        }),
    );
    assert_eq!(configured_updater_endpoints(&config), None);

    config.plugins.0.insert(
        "updater".to_string(),
        serde_json::json!({
            "pubkey": TEST_UPDATER_PUBKEY,
            "endpoints": []
        }),
    );
    assert_eq!(configured_updater_endpoints(&config), None);

    config.plugins.0.insert(
        "updater".to_string(),
        serde_json::json!({
            "pubkey": TEST_UPDATER_PUBKEY,
            "endpoints": ["https://github.com/OilProducts/spark/releases/latest/download/latest.json"]
        }),
    );
    let endpoints = configured_updater_endpoints(&config).expect("configured endpoints");
    let preview: tauri::Config =
        serde_json::from_str(include_str!("../tauri.preview.conf.json")).unwrap();
    assert_eq!(preview.product_name.as_deref(), Some("Spark Preview"));
    config.identifier = preview.identifier;
    assert_eq!(configured_updater_endpoints(&config), None);
    assert_eq!(
        release_url_from_endpoints(&endpoints, "0.2.0"),
        Some("https://github.com/OilProducts/spark/releases/tag/v0.2.0".to_string())
    );
    assert_eq!(
        release_url_from_endpoints(&endpoints, "v0.2.0"),
        Some("https://github.com/OilProducts/spark/releases/tag/v0.2.0".to_string())
    );
    assert_eq!(
        release_url_from_endpoints(&["http://127.0.0.1:8080/latest.json".to_string()], "0.2.0"),
        None
    );

    let unconfigured = UpdaterRuntime::unconfigured("0.1.0");
    assert_eq!(
        unconfigured.status().state,
        DesktopUpdaterState::Unconfigured {
            message: UNCONFIGURED_UPDATER_MESSAGE.to_string(),
        }
    );
}

#[tokio::test]
async fn updater_e2e_verifies_signatures_errors_versions_and_active_work_gates() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;

    use axum::extract::State as AxumState;
    use axum::http::StatusCode;
    use axum::routing::get;
    use axum::Router;
    use spark_desktop::updater::{
        install_update_with_hooks, lock_install, read_active_work, ActiveWorkSummary,
        DesktopUpdaterState, InstallUpdateOutcome, UpdaterRuntime,
    };
    use tauri_plugin_updater::UpdaterExt;

    #[derive(Clone)]
    struct FeedServerState {
        latest_json: Arc<std::sync::Mutex<String>>,
        payload: Arc<std::sync::Mutex<Vec<u8>>>,
        payload_hits: Arc<AtomicUsize>,
        on_payload_request: Arc<std::sync::Mutex<Option<Box<dyn Fn() + Send + Sync>>>>,
    }

    async fn serve_latest(AxumState(state): AxumState<FeedServerState>) -> (StatusCode, String) {
        (StatusCode::OK, state.latest_json.lock().unwrap().clone())
    }

    async fn serve_payload(AxumState(state): AxumState<FeedServerState>) -> (StatusCode, Vec<u8>) {
        state.payload_hits.fetch_add(1, Ordering::SeqCst);
        if let Some(hook) = state.on_payload_request.lock().unwrap().as_ref() {
            hook();
        }
        (StatusCode::OK, state.payload.lock().unwrap().clone())
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback feed");
    let addr = listener.local_addr().expect("feed addr");
    let latest_url = format!("http://{addr}/latest.json");
    let payload_url = format!("http://{addr}/Spark.bin");

    #[cfg(target_os = "linux")]
    let target_key = spark_desktop::updater::linux_updater_target();
    #[cfg(not(target_os = "linux"))]
    let target_key = tauri_plugin_updater::target()
        .unwrap_or_else(|| format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH));

    let make_manifest = |version: &str, signature: &str| {
        serde_json::json!({
            "version": version,
            "notes": "Signed release notes summary",
            "pub_date": "2026-12-13T12:00:00Z",
            "platforms": {
                target_key.clone(): {
                    "signature": signature,
                    "url": payload_url,
                }
            }
        })
        .to_string()
    };

    let server_state = FeedServerState {
        latest_json: Arc::new(std::sync::Mutex::new(make_manifest(
            "99.0.0",
            TEST_UPDATER_SIGNATURE,
        ))),
        payload: Arc::new(std::sync::Mutex::new(TEST_UPDATER_PAYLOAD.to_vec())),
        payload_hits: Arc::new(AtomicUsize::new(0)),
        on_payload_request: Arc::new(std::sync::Mutex::new(None)),
    };

    let app_router = Router::new()
        .route("/latest.json", get(serve_latest))
        .route("/Spark.bin", get(serve_payload))
        .with_state(server_state.clone());
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(listener, app_router).await;
    });

    let mut context = tauri::test::mock_context(tauri::test::noop_assets());
    context.package_info_mut().version = env!("CARGO_PKG_VERSION").parse().unwrap();
    context.config_mut().plugins.0.insert(
        "updater".to_string(),
        serde_json::json!({
            "pubkey": TEST_UPDATER_PUBKEY,
            "endpoints": [latest_url.clone()]
        }),
    );
    let app = tauri::test::mock_builder()
        .plugin(spark_desktop::updater::updater_plugin_builder().build())
        .build(context)
        .expect("build mock tauri app");

    let temp = tempfile::tempdir().expect("tempdir");
    let data_dir = temp.path().join("spark-home");
    fs::create_dir_all(&data_dir).expect("spark home");
    // Initialize empty state DB.
    let _db = spark_storage::StateDatabase::open_shared(&data_dir).expect("open db");
    assert_eq!(
        read_active_work(&data_dir).unwrap(),
        ActiveWorkSummary::default()
    );

    let github_endpoints = vec![
        "https://github.com/OilProducts/spark/releases/latest/download/latest.json".to_string(),
    ];

    // Case 1: Discovery + valid minisign download invokes apply_install & on_restart.
    let update = app
        .updater_builder()
        .pubkey(TEST_UPDATER_PUBKEY)
        .endpoints(vec![latest_url.parse().unwrap()])
        .unwrap()
        .build()
        .unwrap()
        .check()
        .await
        .expect("check update")
        .expect("update available");
    let runtime = tokio::sync::Mutex::new(UpdaterRuntime::configured(env!("CARGO_PKG_VERSION")));
    let status = runtime
        .lock()
        .await
        .record_available(update, &github_endpoints);
    assert_eq!(
        status.state,
        DesktopUpdaterState::Available {
            version: "99.0.0".to_string(),
            notes: Some("Signed release notes summary".to_string()),
            pub_date: status.state.state_pub_date_for_test(),
            release_url: Some(
                "https://github.com/OilProducts/spark/releases/tag/v99.0.0".to_string()
            ),
        }
    );

    // A remote confirmation names the version shown on the other machine.
    assert!(matches!(
        lock_install(&runtime, "98.0.0"),
        Err(spark_http::DesktopUpdateError::StaleVersion)
    ));
    let installing = lock_install(&runtime, "99.0.0").unwrap();
    assert!(matches!(
        lock_install(&runtime, "99.0.0"),
        Err(spark_http::DesktopUpdateError::Busy)
    ));
    drop(installing);
    assert_eq!(server_state.payload_hits.load(Ordering::SeqCst), 0);

    // Stage a verified update as Windows does during the background check.
    runtime.lock().await.download_pending().await.unwrap();
    assert_eq!(server_state.payload_hits.load(Ordering::SeqCst), 1);
    let installed_bytes = Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    let restarted = Arc::new(AtomicBool::new(false));
    let outcome = install_update_with_hooks(
        lock_install(&runtime, "99.0.0").unwrap(),
        &data_dir,
        false,
        {
            let installed_bytes = installed_bytes.clone();
            move |_update, bytes| {
                *installed_bytes.lock().unwrap() = bytes;
                Ok(())
            }
        },
        {
            let restarted = restarted.clone();
            move || restarted.store(true, Ordering::SeqCst)
        },
    )
    .await
    .expect("valid signed update installs");
    assert_eq!(outcome, InstallUpdateOutcome::Restarting);
    assert_eq!(
        installed_bytes.lock().unwrap().as_slice(),
        TEST_UPDATER_PAYLOAD
    );
    assert!(restarted.load(Ordering::SeqCst));
    assert_eq!(server_state.payload_hits.load(Ordering::SeqCst), 1);

    // Case 2: Tampered archive payload fails signature verification before apply_install.
    let mut tampered = TEST_UPDATER_PAYLOAD.to_vec();
    tampered[0] ^= 0xff;
    *server_state.payload.lock().unwrap() = tampered;
    let update = app
        .updater_builder()
        .pubkey(TEST_UPDATER_PUBKEY)
        .endpoints(vec![latest_url.parse().unwrap()])
        .unwrap()
        .build()
        .unwrap()
        .check()
        .await
        .expect("check update")
        .expect("update available");
    runtime
        .lock()
        .await
        .record_available(update, &github_endpoints);
    let err = runtime
        .lock()
        .await
        .download_pending()
        .await
        .expect_err("tampered payload must fail background verification");
    assert!(
        err.to_ascii_lowercase().contains("signature")
            || err.to_ascii_lowercase().contains("download"),
        "{err}"
    );
    assert!(matches!(
        runtime.lock().await.status().state,
        DesktopUpdaterState::Error { .. }
    ));

    // Restore valid payload for remaining cases.
    *server_state.payload.lock().unwrap() = TEST_UPDATER_PAYLOAD.to_vec();

    // Case 3: Wrong public key fails signature verification before apply_install.
    let update = app
        .updater_builder()
        .pubkey(TEST_UPDATER_WRONG_PUBKEY)
        .endpoints(vec![latest_url.parse().unwrap()])
        .unwrap()
        .build()
        .unwrap()
        .check()
        .await
        .expect("check update")
        .expect("update available");
    runtime
        .lock()
        .await
        .record_available(update, &github_endpoints);
    let err = install_update_with_hooks(
        lock_install(&runtime, "99.0.0").unwrap(),
        &data_dir,
        false,
        |_, _| panic!("apply_install must not run with wrong pubkey"),
        || panic!("restart must not run with wrong pubkey"),
    )
    .await
    .expect_err("wrong public key must fail signature verification");
    assert!(
        err.to_ascii_lowercase().contains("signature")
            || err.to_ascii_lowercase().contains("key")
            || err.to_ascii_lowercase().contains("download"),
        "{err}"
    );

    // Case 4: Malformed latest.json and unreachable endpoint return honest errors.
    *server_state.latest_json.lock().unwrap() = "{not valid json".to_string();
    let malformed_err = app
        .updater_builder()
        .pubkey(TEST_UPDATER_PUBKEY)
        .endpoints(vec![latest_url.parse().unwrap()])
        .unwrap()
        .build()
        .unwrap()
        .check()
        .await
        .err()
        .expect("malformed manifest must error");
    assert!(!malformed_err.to_string().is_empty());

    let unreachable_err = app
        .updater_builder()
        .pubkey(TEST_UPDATER_PUBKEY)
        .endpoints(vec!["http://127.0.0.1:1/latest.json".parse().unwrap()])
        .unwrap()
        .build()
        .unwrap()
        .check()
        .await
        .err()
        .expect("unreachable endpoint must error");
    assert!(!unreachable_err.to_string().is_empty());

    // Case 5: Matching or older version returns Ok(None) -> UpToDate.
    *server_state.latest_json.lock().unwrap() =
        make_manifest(env!("CARGO_PKG_VERSION"), TEST_UPDATER_SIGNATURE);
    let same_ver = app
        .updater_builder()
        .pubkey(TEST_UPDATER_PUBKEY)
        .endpoints(vec![latest_url.parse().unwrap()])
        .unwrap()
        .build()
        .unwrap()
        .check()
        .await
        .expect("check same version");
    assert!(same_ver.is_none());
    let up_to_date = runtime.lock().await.record_up_to_date();
    assert_eq!(up_to_date.state, DesktopUpdaterState::UpToDate);

    // Restore 99.0.0 manifest for active-work cases.
    *server_state.latest_json.lock().unwrap() = make_manifest("99.0.0", TEST_UPDATER_SIGNATURE);

    // Case 6a: An idle project with no unsettled turns does not block.
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).unwrap();
    let project_path_str = project_path.to_string_lossy().into_owned();
    spark_storage::ProjectRegistry::new(&data_dir)
        .ensure_project_paths(&project_path_str)
        .expect("register project");
    assert_eq!(
        read_active_work(&data_dir).unwrap(),
        ActiveWorkSummary::default()
    );

    let store = spark_storage::ConversationStore::open(&data_dir).expect("open store");
    let conversations = spark_storage::ConversationRepository::new(store);
    let start_unsettled = |conversation_id: &str, turn_suffix: &str| {
        conversations
            .accept_message(
                conversation_id,
                &project_path_str,
                spark_storage::conversation::MessageInput {
                    admission: spark_storage::conversation::Admission::Start,
                    user_turn_id: format!("turn-user-{turn_suffix}"),
                    content: "Hello".to_string(),
                    attachments: None,
                    client_request_sha256: None,
                    expected_settings_revision: 0,
                    settings: spark_storage::conversation::ConversationMetadataPatch::default(),
                    held: false,
                    assistant_turn_id: format!("turn-assistant-{turn_suffix}"),
                    execution_settings: serde_json::json!({}),
                },
            )
            .expect("accept message");
    };

    // Case 6b: Unsettled conversation blocks pre-download without fetching payload.
    start_unsettled("conv-unsettled-1", "1");
    assert_eq!(
        read_active_work(&data_dir).unwrap(),
        ActiveWorkSummary { active_sessions: 1 }
    );
    let hits_before = server_state.payload_hits.load(Ordering::SeqCst);
    let update = app
        .updater_builder()
        .pubkey(TEST_UPDATER_PUBKEY)
        .endpoints(vec![latest_url.parse().unwrap()])
        .unwrap()
        .build()
        .unwrap()
        .check()
        .await
        .unwrap()
        .unwrap();
    runtime
        .lock()
        .await
        .record_available(update, &github_endpoints);
    let outcome = install_update_with_hooks(
        lock_install(&runtime, "99.0.0").unwrap(),
        &data_dir,
        false,
        |_, _| panic!("pre-download gate must prevent install"),
        || panic!("pre-download gate must prevent restart"),
    )
    .await
    .expect("blocked outcome");
    assert_eq!(
        outcome,
        InstallUpdateOutcome::BlockedByActiveWork {
            active_work: ActiveWorkSummary { active_sessions: 1 }
        }
    );
    assert_eq!(
        server_state.payload_hits.load(Ordering::SeqCst),
        hits_before,
        "pre-download gate must not download payload"
    );

    // Case 6c: force_with_active_work = true proceeds past the gate.
    let forced_install = Arc::new(AtomicBool::new(false));
    let forced_restart = Arc::new(AtomicBool::new(false));
    let outcome = install_update_with_hooks(
        lock_install(&runtime, "99.0.0").unwrap(),
        &data_dir,
        true,
        {
            let forced_install = forced_install.clone();
            move |_, bytes| {
                assert_eq!(bytes, TEST_UPDATER_PAYLOAD);
                forced_install.store(true, Ordering::SeqCst);
                Ok(())
            }
        },
        {
            let forced_restart = forced_restart.clone();
            move || forced_restart.store(true, Ordering::SeqCst)
        },
    )
    .await
    .expect("forced install succeeds");
    assert_eq!(outcome, InstallUpdateOutcome::Restarting);
    assert!(forced_install.load(Ordering::SeqCst));
    assert!(forced_restart.load(Ordering::SeqCst));

    // Settle the conversation so active work returns to 0, then test Case 6d:
    // an unsettled conversation starts DURING the payload download -> triggers post-download re-check.
    conversations
        .settle_execution(
            "conv-unsettled-1",
            &project_path_str,
            "turn-assistant-1",
            spark_storage::conversation::ExecutionOutcome::Returned {
                final_text: Some("Done".to_string()),
                token_usage: None,
                token_usage_breakdown: None,
                app_thread_id: None,
                app_turn_id: None,
                thread_resume_failure: None,
                continued_question: None,
            },
            &std::collections::BTreeMap::new(),
        )
        .expect("settle execution");
    drop(conversations);
    assert_eq!(
        read_active_work(&data_dir).unwrap(),
        ActiveWorkSummary::default()
    );

    let update = app
        .updater_builder()
        .pubkey(TEST_UPDATER_PUBKEY)
        .endpoints(vec![latest_url.parse().unwrap()])
        .unwrap()
        .build()
        .unwrap()
        .check()
        .await
        .unwrap()
        .unwrap();
    runtime
        .lock()
        .await
        .record_available(update, &github_endpoints);

    let data_dir_for_hook = data_dir.clone();
    let project_path_for_hook = project_path_str.clone();
    let inserted_mid_download = Arc::new(AtomicBool::new(false));
    *server_state.on_payload_request.lock().unwrap() = Some(Box::new({
        let inserted = inserted_mid_download.clone();
        move || {
            if !inserted.swap(true, Ordering::SeqCst) {
                let store =
                    spark_storage::ConversationStore::open(&data_dir_for_hook).expect("open store");
                spark_storage::ConversationRepository::new(store)
                    .accept_message(
                        "conv-mid-download",
                        &project_path_for_hook,
                        spark_storage::conversation::MessageInput {
                            admission: spark_storage::conversation::Admission::Start,
                            user_turn_id: "turn-user-mid".to_string(),
                            content: "Started mid-download".to_string(),
                            attachments: None,
                            client_request_sha256: None,
                            expected_settings_revision: 0,
                            settings:
                                spark_storage::conversation::ConversationMetadataPatch::default(),
                            held: false,
                            assistant_turn_id: "turn-assistant-mid".to_string(),
                            execution_settings: serde_json::json!({}),
                        },
                    )
                    .expect("insert mid-download conversation");
            }
        }
    }));

    let before = server_state.payload_hits.load(Ordering::SeqCst);
    runtime.lock().await.download_pending().await.unwrap();
    let outcome = install_update_with_hooks(
        lock_install(&runtime, "99.0.0").unwrap(),
        &data_dir,
        false,
        |_, _| panic!("post-download active-work check must block install"),
        || panic!("post-download active-work check must block restart"),
    )
    .await
    .expect("blocked post-download");
    assert_eq!(
        outcome,
        InstallUpdateOutcome::BlockedByActiveWork {
            active_work: ActiveWorkSummary { active_sessions: 1 }
        }
    );
    assert!(inserted_mid_download.load(Ordering::SeqCst));

    // Confirm the update was re-cached after post-download block so forcing succeeds without re-checking.
    *server_state.on_payload_request.lock().unwrap() = None;
    let outcome = install_update_with_hooks(
        lock_install(&runtime, "99.0.0").unwrap(),
        &data_dir,
        true,
        |_, bytes| {
            assert_eq!(bytes, TEST_UPDATER_PAYLOAD);
            Ok(())
        },
        || {},
    )
    .await
    .expect("re-cached update installs when forced");
    assert_eq!(outcome, InstallUpdateOutcome::Restarting);
    assert_eq!(server_state.payload_hits.load(Ordering::SeqCst), before + 1);

    // Case 6e (Linux): explicit linux-*-tar target never falls back to legacy linux-x86_64.
    #[cfg(target_os = "linux")]
    {
        *server_state.latest_json.lock().unwrap() = serde_json::json!({
            "version": "99.0.0",
            "notes": "Legacy feed only",
            "pub_date": "2026-12-13T12:00:00Z",
            "platforms": {
                "linux-x86_64": {
                    "signature": TEST_UPDATER_SIGNATURE,
                    "url": payload_url,
                },
                "linux-x86_64-appimage": {
                    "signature": TEST_UPDATER_SIGNATURE,
                    "url": payload_url,
                }
            }
        })
        .to_string();
        let legacy_err = app
            .updater_builder()
            .pubkey(TEST_UPDATER_PUBKEY)
            .endpoints(vec![latest_url.parse().unwrap()])
            .unwrap()
            .build()
            .unwrap()
            .check()
            .await
            .err()
            .expect("tarball updater must not fall back to legacy linux-x86_64 keys");
        assert!(
            legacy_err.to_string().contains(&target_key),
            "expected target {target_key} in error: {legacy_err}"
        );
    }

    server_task.abort();
}

trait UpdaterStateTestExt {
    fn state_pub_date_for_test(&self) -> Option<String>;
}

impl UpdaterStateTestExt for spark_desktop::updater::DesktopUpdaterState {
    fn state_pub_date_for_test(&self) -> Option<String> {
        match self {
            spark_desktop::updater::DesktopUpdaterState::Available { pub_date, .. } => {
                pub_date.clone()
            }
            _ => None,
        }
    }
}

#[tokio::test]
#[ignore = "requires SPARK_TEST_UPDATER_ARTIFACT, SPARK_TEST_UPDATER_SIG, and SPARK_TEST_UPDATER_PUBKEY"]
async fn updater_e2e_verifies_real_packaged_artifact_and_rejects_tampered_copy() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    use axum::extract::State as AxumState;
    use axum::http::StatusCode;
    use axum::routing::get;
    use axum::Router;
    use spark_desktop::updater::{install_update_with_hooks, InstallUpdateOutcome, UpdaterRuntime};
    use tauri_plugin_updater::UpdaterExt;

    let artifact_path =
        std::env::var("SPARK_TEST_UPDATER_ARTIFACT").expect("SPARK_TEST_UPDATER_ARTIFACT");
    let sig_path = std::env::var("SPARK_TEST_UPDATER_SIG").expect("SPARK_TEST_UPDATER_SIG");
    let pubkey_path =
        std::env::var("SPARK_TEST_UPDATER_PUBKEY").expect("SPARK_TEST_UPDATER_PUBKEY");

    let artifact_bytes = fs::read(&artifact_path).expect("read artifact");
    let sig_text = fs::read_to_string(&sig_path)
        .expect("read sig")
        .trim()
        .to_string();
    let pubkey_text = fs::read_to_string(&pubkey_path)
        .expect("read pubkey")
        .trim()
        .to_string();

    #[derive(Clone)]
    struct ArtifactFeed {
        latest_json: String,
        payload: Arc<std::sync::Mutex<Vec<u8>>>,
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let addr = listener.local_addr().expect("addr");
    let latest_url = format!("http://{addr}/latest.json");
    let payload_url = format!("http://{addr}/artifact.tar.gz");
    #[cfg(target_os = "linux")]
    let target_key = spark_desktop::updater::linux_updater_target();
    #[cfg(not(target_os = "linux"))]
    let target_key = tauri_plugin_updater::target()
        .expect("current updater target")
        .to_string();

    // Tauri binds the release version to the artifact's signature.
    let installed_version = "0.0.0";
    let latest_json = serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
        "notes": "Real packaged artifact verification",
        "pub_date": "2026-12-13T12:00:00Z",
        "platforms": {
            target_key: {
                "signature": sig_text,
                "url": payload_url,
            }
        }
    })
    .to_string();

    let feed = ArtifactFeed {
        latest_json,
        payload: Arc::new(std::sync::Mutex::new(artifact_bytes.clone())),
    };
    let router = Router::new()
        .route(
            "/latest.json",
            get(|AxumState(state): AxumState<ArtifactFeed>| async move {
                (StatusCode::OK, state.latest_json)
            }),
        )
        .route(
            "/artifact.tar.gz",
            get(|AxumState(state): AxumState<ArtifactFeed>| async move {
                (StatusCode::OK, state.payload.lock().unwrap().clone())
            }),
        )
        .with_state(feed.clone());
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let mut context = tauri::test::mock_context(tauri::test::noop_assets());
    context.package_info_mut().version = installed_version.parse().unwrap();
    context.config_mut().plugins.0.insert(
        "updater".to_string(),
        serde_json::json!({
            "pubkey": pubkey_text,
            "endpoints": [latest_url.clone()]
        }),
    );
    let app = tauri::test::mock_builder()
        .plugin(spark_desktop::updater::updater_plugin_builder().build())
        .build(context)
        .expect("build mock app");

    let temp = tempfile::tempdir().expect("tempdir");
    let data_dir = temp.path().join("spark-home");
    fs::create_dir_all(&data_dir).unwrap();
    let _ = spark_storage::StateDatabase::open_shared(&data_dir).unwrap();
    #[cfg(target_os = "linux")]
    let install_home = temp.path().join("linux-home");
    #[cfg(target_os = "linux")]
    let install_xdg_data = temp.path().join("linux-xdg-data");

    // 1. Valid real artifact passes signature verification (and on Linux, real
    //    staged archive extraction, shared-library check, --version parity,
    //    and atomic `current` activation).
    let update = app
        .updater_builder()
        .pubkey(&pubkey_text)
        .endpoints(vec![latest_url.parse().unwrap()])
        .unwrap()
        .build()
        .unwrap()
        .check()
        .await
        .expect("check real artifact")
        .expect("update available");
    let runtime = tokio::sync::Mutex::new(UpdaterRuntime::configured(installed_version));
    runtime.lock().await.record_available(update, &[]);
    let saw_exact_bytes = Arc::new(AtomicBool::new(false));
    let outcome = install_update_with_hooks(
        spark_desktop::updater::lock_install(&runtime, env!("CARGO_PKG_VERSION")).unwrap(),
        &data_dir,
        false,
        {
            let saw_exact_bytes = saw_exact_bytes.clone();
            let expected = artifact_bytes.clone();
            #[cfg(target_os = "linux")]
            let install_home = install_home.clone();
            #[cfg(target_os = "linux")]
            let install_xdg_data = install_xdg_data.clone();
            move |update, bytes| {
                assert_eq!(bytes.len(), expected.len());
                assert_eq!(bytes, expected);
                #[cfg(target_os = "linux")]
                {
                    let version_dir = spark_desktop::linux_install::apply_verified_update_in(
                        &install_home,
                        &install_xdg_data,
                        &bytes,
                        &update.version,
                    )?;
                    assert!(version_dir.join("spark-desktop").is_file());
                    assert!(version_dir.join("spark").is_file());
                    assert!(install_xdg_data
                        .join("spark/current/spark-desktop")
                        .is_file());
                    assert!(install_home.join(".local/bin/spark").is_symlink());
                }
                #[cfg(not(target_os = "linux"))]
                let _ = update;
                saw_exact_bytes.store(true, Ordering::SeqCst);
                Ok(())
            }
        },
        || {},
    )
    .await
    .expect("real signed artifact must verify");
    assert_eq!(outcome, InstallUpdateOutcome::Restarting);
    assert!(saw_exact_bytes.load(Ordering::SeqCst));

    // 2. Tampered copy fails signature verification before apply_install.
    let mut tampered = artifact_bytes;
    tampered[0] ^= 0xff;
    *feed.payload.lock().unwrap() = tampered;
    let update = app
        .updater_builder()
        .pubkey(&pubkey_text)
        .endpoints(vec![latest_url.parse().unwrap()])
        .unwrap()
        .build()
        .unwrap()
        .check()
        .await
        .expect("check tampered artifact")
        .expect("update available");
    runtime.lock().await.record_available(update, &[]);
    install_update_with_hooks(
        spark_desktop::updater::lock_install(&runtime, env!("CARGO_PKG_VERSION")).unwrap(),
        &data_dir,
        false,
        |_, _| panic!("tampered real artifact must not install"),
        || panic!("tampered real artifact must not restart"),
    )
    .await
    .expect_err("tampered real artifact must fail signature verification");

    server_task.abort();
}
