use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::json;
use spark_common::events::{
    TurnStreamChannel, TurnStreamEvent, TurnStreamEventKind, TurnStreamSource,
};
use spark_common::paths::{
    canonicalize_clean, ensure_directory, resolve_runtime_workspace_path_with_env,
};
use spark_common::project::{
    build_project_id, normalize_project_path, project_storage_dir, project_work_dir, RunsRoot,
};
use spark_common::settings::{
    parse_project_roots, resolve_settings_with_env, validate_settings, SettingsOverrides,
    SparkSettings,
};
use spark_common::source_checkout::{
    default_api_target_refusal_message, default_runtime_home_refusal_message,
    installed_package_root_from_executable, is_source_checkout,
    require_explicit_agent_base_url_with_env, require_explicit_dev_home_with_env,
};

#[cfg(windows)]
#[test]
fn test_process_starts_with_an_isolated_spark_environment() {
    assert_eq!(std::env::var("SPARK_TEST_ENV_ISOLATED").unwrap(), "1");
    assert_eq!(
        PathBuf::from(std::env::var_os("SPARK_HOME").unwrap()),
        Path::new(env!("CARGO_TARGET_TMPDIR")).join("spark-test-home")
    );
    assert_eq!(std::env::var_os("SPARK_API_BASE_URL"), None);
}

#[cfg(unix)]
fn symlink_dir(original: &Path, link: &Path) {
    std::os::unix::fs::symlink(original, link).expect("symlink dir");
}

// TempDir may hand back a symlinked path (macOS /var -> /private/var); the code
// under test resolves symlinks, so expectations must start from the physical path.
fn canonical_tempdir() -> (tempfile::TempDir, PathBuf) {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = canonicalize_clean(temp.path()).expect("canonical tempdir");
    (temp, root)
}

fn env(entries: &[(&str, &Path)]) -> BTreeMap<String, String> {
    entries
        .iter()
        .map(|(key, value)| ((*key).to_string(), value.to_string_lossy().into_owned()))
        .collect()
}

#[test]
fn settings_resolution_preserves_precedence_and_derived_paths() {
    let (_temp, root) = canonical_tempdir();
    let env_home = root.join("env-home");
    let cli_home = root.join("cli-home");
    let ui = root.join("ui");
    let env = env(&[("SPARK_HOME", &env_home), ("SPARK_UI_DIR", &ui)]);

    let settings = resolve_settings_with_env(
        &SettingsOverrides {
            data_dir: Some(cli_home.clone()),
            ..SettingsOverrides::default()
        },
        &env,
    )
    .expect("settings");

    assert_eq!(settings.data_dir, cli_home);
    assert_eq!(settings.config_dir, settings.data_dir.join("config"));
    assert_eq!(settings.runtime_dir, settings.data_dir.join("runtime"));
    // Runs default to each project's private storage `G/runs`.
    assert_eq!(settings.runs_dir, None);
    let runs = settings.runs_root();
    assert_eq!(runs, RunsRoot::Home(cli_home.clone()));
    assert_eq!(runs.projects_dir(), cli_home.join("projects"));
    assert_eq!(
        runs.project_runs_dir("demo-0123456789ab"),
        project_storage_dir(&cli_home, "demo-0123456789ab").join("runs")
    );
    assert_eq!(
        project_storage_dir(&cli_home, "demo-0123456789ab"),
        cli_home.join("projects/demo-0123456789ab")
    );
    let project = "/work/demo";
    assert_eq!(
        project_work_dir(&cli_home, project).unwrap(),
        cli_home
            .join("projects")
            .join(build_project_id(project).unwrap())
            .join("work")
    );
    // A configured external root keeps `<root>/<project-id>/<run-id>`.
    let external = RunsRoot::External(cli_home.join("elsewhere"));
    assert_eq!(external.projects_dir(), cli_home.join("elsewhere"));
    assert_eq!(
        external.project_runs_dir("demo-0123456789ab"),
        cli_home.join("elsewhere/demo-0123456789ab")
    );
    assert_eq!(settings.bundled_dir(), settings.data_dir.join("bundled"));
    assert_eq!(
        settings.user_definitions_dir(),
        settings.data_dir.join("definitions")
    );
    assert_eq!(settings.ui_dir, Some(ui));
}

/// This repository's ignore rules admit authored definitions and keep Spark's
/// staging names and other local `.spark` data out.
#[test]
fn repository_ignore_rules_admit_definitions_and_exclude_staging() {
    // A checkout can have its own private .spark/.gitignore.
    let (_temp, repo) = canonical_tempdir();
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.gitignore"),
        repo.join(".gitignore"),
    )
    .unwrap();
    assert!(std::process::Command::new("git")
        .current_dir(&repo)
        .args(["init", "-q"])
        .status()
        .expect("git init")
        .success());
    let admitted = [
        ".spark/definitions/flows/review/flow.md",
        ".spark/definitions/roles/reviewer.md",
        ".spark/definitions/triggers/nightly.toml",
    ];
    let ignored = [
        ".spark/definitions/flows/.spark-deleting-abc/flow.md",
        ".spark/definitions/triggers/.spark-storage-abc",
        ".spark/state/checkouts/run/file",
        ".spark/tmp/file",
    ];
    let output = std::process::Command::new("git")
        .current_dir(&repo)
        .args(["-c", "core.excludesFile=", "check-ignore", "--no-index"])
        .args(admitted)
        .args(ignored)
        .output()
        .expect("git check-ignore");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        ignored
    );
}

#[test]
fn project_roots_parse_absolute_entries_and_skip_empty_or_relative_entries() {
    let (_temp, root) = canonical_tempdir();
    let primary = root.join("primary");
    let secondary = root.join("secondary");
    let roots = std::env::join_paths([
        PathBuf::from("relative"),
        primary.clone(),
        PathBuf::new(),
        secondary.clone(),
    ])
    .expect("join paths");
    let roots = parse_project_roots(roots.to_str(), &spark_common::paths::ProcessEnvironment)
        .expect("project roots");

    assert_eq!(roots, vec![primary, secondary]);
}

#[cfg(unix)]
#[test]
fn project_roots_resolve_existing_symlink_prefixes_without_requiring_missing_tails() {
    let (_temp, root) = canonical_tempdir();
    let real_root = root.join("real-root");
    let linked_root = root.join("linked-root");
    std::fs::create_dir_all(&real_root).expect("real root");
    symlink_dir(&real_root, &linked_root);

    let requested_project_root = linked_root.join("future-project");
    let expected_project_root = real_root.join("future-project");
    let roots = std::env::join_paths([requested_project_root, PathBuf::from("relative")])
        .expect("join paths");

    let parsed = parse_project_roots(roots.to_str(), &spark_common::paths::ProcessEnvironment)
        .expect("project roots");

    assert_eq!(parsed, vec![expected_project_root]);
}

#[test]
fn validate_settings_creates_runtime_directories_and_checks_ui_index() {
    let temp = tempfile::tempdir().expect("tempdir");
    let ui = temp.path().join("ui");
    std::fs::create_dir_all(&ui).expect("ui dir");
    std::fs::write(ui.join("index.html"), "<main></main>").expect("ui index");
    let env = env(&[
        ("SPARK_HOME", &temp.path().join("spark-home")),
        ("SPARK_UI_DIR", &ui),
    ]);
    let settings =
        resolve_settings_with_env(&SettingsOverrides::default(), &env).expect("settings");

    validate_settings(&settings).expect("valid settings");

    for path in [&settings.config_dir, &settings.runtime_dir] {
        assert!(path.is_dir(), "{} should be created", path.display());
    }
    // No obsolete registration, global log or shared runs directories.
    for obsolete in ["logs", "workspace", "attractor", "projects"] {
        assert!(!settings.data_dir.join(obsolete).exists(), "{obsolete}");
    }
    let external = temp.path().join("external-runs");
    validate_settings(&SparkSettings {
        runs_dir: Some(external.clone()),
        ..settings
    })
    .expect("valid external runs root");
    assert!(external.is_dir());
}

#[test]
fn directory_creation_errors_use_compatible_message_shape() {
    let temp = tempfile::tempdir().expect("tempdir");
    let blocked = temp.path().join("blocked");
    std::fs::write(&blocked, "not a dir").expect("blocked file");

    let error = ensure_directory(&blocked, "runtime").expect_err("directory creation");

    assert!(error
        .to_string()
        .starts_with("Unable to create runtime directory: "));
}

#[test]
fn project_identity_matches_slug_and_sha1_contract() {
    // Use a prefix that exists on no platform so resolve(strict=false) semantics
    // keep the path verbatim; /tmp is a symlink on macOS and would change the hash.
    let (path, expected) = if cfg!(windows) {
        (
            r"C:\spark-contract-fixture\Spark Demo!",
            "spark-demo-f1cf8a9ff4dd",
        )
    } else {
        (
            "/spark-contract-fixture/Spark Demo!",
            "spark-demo-23a3ac05822d",
        )
    };
    assert_eq!(build_project_id(path).expect("project id"), expected);
    assert_eq!(normalize_project_path("  ").expect("empty normalize"), None);
    assert_eq!(
        build_project_id("  ")
            .expect_err("empty project")
            .to_string(),
        "Project path is required."
    );
}

/// Either separator names one share, so a project opened by either spelling
/// is one project, as `C:/repo` and `C:\repo` are.
#[cfg(windows)]
#[test]
fn unc_project_paths_normalize_to_backslashes_under_either_separator() {
    // A local host's missing share fails fast where a made-up server might not.
    for (forward, backward, verbatim, expected) in [
        (
            "//localhost/spark-missing-share/repo",
            r"\\localhost\spark-missing-share\repo",
            r"\\?\UNC\localhost\spark-missing-share\repo",
            r"\\localhost\spark-missing-share\repo",
        ),
        (
            "//localhost/spark-missing-share",
            r"\\localhost\spark-missing-share",
            r"\\?\UNC\localhost\spark-missing-share",
            r"\\localhost\spark-missing-share\",
        ),
    ] {
        let id = build_project_id(expected).unwrap();
        for path in [forward, backward, verbatim] {
            // Compare text because Path equality ignores prefix separators.
            let normalized = spark_common::paths::normalize_path(path).unwrap();
            assert_eq!(normalized.to_str(), Some(expected), "{path}");
            assert_eq!(build_project_id(path).unwrap(), id, "{path}");
        }
    }
    assert_eq!(
        build_project_id("C:/repo").unwrap(),
        build_project_id(r"C:\repo").unwrap()
    );
    // Device paths keep their namespace: backslashes would make them verbatim.
    for device in ["//?/C:/repo", "//?/GLOBALROOT/Device"] {
        let normalized = spark_common::paths::normalize_path(device).unwrap();
        let text = normalized.to_str().unwrap();
        assert!(text.starts_with("//?/"), "{device} -> {text}");
        assert_ne!(
            build_project_id(device).unwrap(),
            build_project_id(text.replace('/', r"\")).unwrap(),
            "{device}"
        );
    }
}

#[cfg(unix)]
#[test]
fn doubled_posix_root_keeps_literal_backslashes_in_project_names() {
    assert_eq!(
        build_project_id(r"//tmp/team\repo").unwrap(),
        build_project_id(r"/tmp/team\repo").unwrap()
    );
    assert_ne!(
        build_project_id(r"//tmp/team\repo").unwrap(),
        build_project_id("/tmp/team/repo").unwrap()
    );
}

#[cfg(unix)]
#[test]
fn project_identity_resolves_symlinked_prefixes_like_python_resolve_strict_false() {
    let (_temp, root) = canonical_tempdir();
    let real_root = root.join("real-root");
    let linked_root = root.join("linked-root");
    let real_project = real_root.join("Spark Demo!");
    std::fs::create_dir_all(&real_project).expect("real project");
    symlink_dir(&real_root, &linked_root);
    let requested_project = linked_root.join("Spark Demo!");

    assert_eq!(
        normalize_project_path(requested_project.to_string_lossy())
            .expect("normalize project")
            .as_deref(),
        Some(real_project.as_path())
    );
    assert_eq!(
        build_project_id(requested_project.to_string_lossy()).expect("linked project id"),
        build_project_id(real_project.to_string_lossy()).expect("real project id")
    );

    let requested_missing_tail = requested_project.join("future");
    let real_missing_tail = real_project.join("future");
    assert_eq!(
        normalize_project_path(requested_missing_tail.to_string_lossy())
            .expect("normalize missing tail")
            .as_deref(),
        Some(real_missing_tail.as_path())
    );
}

#[test]
fn runtime_workspace_path_remaps_host_root_to_existing_runtime_root() {
    let (_temp, root) = canonical_tempdir();
    let host_root = root.join("host/repo");
    let runtime_root = root.join("runtime/repo");
    let runtime_file = runtime_root.join("project/src/main.rs");
    std::fs::create_dir_all(runtime_file.parent().expect("parent")).expect("runtime dirs");
    std::fs::write(&runtime_file, "fn main() {}\n").expect("runtime file");
    let requested = host_root.join("project/src/main.rs");
    let env = env(&[
        ("ATTRACTOR_HOST_REPO_ROOT", &host_root),
        ("ATTRACTOR_RUNTIME_REPO_ROOT", &runtime_root),
    ]);

    let resolved = resolve_runtime_workspace_path_with_env(requested.to_string_lossy(), &env)
        .expect("runtime path");

    assert_eq!(
        resolved,
        canonicalize_clean(runtime_file).unwrap().to_string_lossy()
    );
}

#[test]
fn runtime_workspace_path_keeps_existing_requested_path() {
    let (_temp, root) = canonical_tempdir();
    let host_root = root.join("host/repo");
    let runtime_root = root.join("runtime/repo");
    let requested = host_root.join("project/src/main.rs");
    let runtime_file = runtime_root.join("project/src/main.rs");
    std::fs::create_dir_all(requested.parent().expect("parent")).expect("host dirs");
    std::fs::create_dir_all(runtime_file.parent().expect("parent")).expect("runtime dirs");
    std::fs::write(&requested, "host").expect("host file");
    std::fs::write(&runtime_file, "runtime").expect("runtime file");
    let env = env(&[
        ("ATTRACTOR_HOST_REPO_ROOT", &host_root),
        ("ATTRACTOR_RUNTIME_REPO_ROOT", &runtime_root),
    ]);

    let resolved = resolve_runtime_workspace_path_with_env(requested.to_string_lossy(), &env)
        .expect("runtime path");

    assert_eq!(
        resolved,
        canonicalize_clean(requested).unwrap().to_string_lossy()
    );
}

#[test]
fn source_checkout_guard_messages_match_cargo_contract() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path();
    std::fs::write(root.join("Cargo.toml"), "[workspace]\n").expect("cargo manifest");
    std::fs::create_dir_all(root.join("crates/spark-cli")).expect("cli crate");
    std::fs::create_dir_all(root.join("crates/spark-server")).expect("server crate");
    std::fs::create_dir_all(root.join("crates/spark-assets/assets/flows")).expect("flows");
    std::fs::create_dir_all(root.join("frontend")).expect("frontend");
    let empty_env = BTreeMap::<String, String>::new();

    assert!(is_source_checkout(root));
    let home_error =
        require_explicit_dev_home_with_env("spark-server init", None, root, &empty_env)
            .expect_err("home guard");
    assert_eq!(
        home_error.to_string(),
        default_runtime_home_refusal_message("spark-server init", root)
    );
    let api_error =
        require_explicit_agent_base_url_with_env("spark flow list", None, root, &empty_env)
            .expect_err("api guard");
    assert_eq!(
        api_error.to_string(),
        default_api_target_refusal_message("spark flow list", root)
    );

    let mut configured_env = BTreeMap::new();
    configured_env.insert(
        "SPARK_HOME".to_string(),
        root.join(".spark-dev").display().to_string(),
    );
    require_explicit_dev_home_with_env("spark-server init", None, root, &configured_env)
        .expect("configured home");
    configured_env.insert("SPARK_HOME".to_string(), String::new());
    require_explicit_dev_home_with_env("spark-server init", None, root, &configured_env)
        .expect_err("empty home does not satisfy guard");
}

#[test]
fn installed_package_root_detection_accepts_cargo_install_roots_without_source_guarding() {
    let temp = tempfile::tempdir().expect("tempdir");
    let install_root = temp.path().join("cargo-root");
    let executable_path = install_root.join("bin/spark-server");
    std::fs::create_dir_all(executable_path.parent().expect("bin parent")).expect("bin dir");

    assert_eq!(
        installed_package_root_from_executable(&executable_path, "spark-server").as_deref(),
        Some(install_root.as_path())
    );
    assert!(!is_source_checkout(&install_root));
    require_explicit_dev_home_with_env(
        "spark-server init",
        None,
        &install_root,
        &BTreeMap::<String, String>::new(),
    )
    .expect("installed cargo root may use default home");
}

#[test]
fn turn_stream_events_round_trip_and_validate_content_channel() {
    let mut event = TurnStreamEvent::content_delta(TurnStreamChannel::Assistant, "Ack");
    event.source = TurnStreamSource {
        backend: Some("codex_app_server".to_string()),
        item_id: Some("msg-1".to_string()),
        raw_kind: Some("response/output_text/delta".to_string()),
        ..TurnStreamSource::default()
    };
    let payload = serde_json::to_value(&event).expect("serialize event");

    assert_eq!(
        payload,
        json!({
            "kind": "content_delta",
            "channel": "assistant",
            "source": {
                "backend": "codex_app_server",
                "item_id": "msg-1",
                "raw_kind": "response/output_text/delta"
            },
            "content_delta": "Ack",
            "message": "Ack"
        })
    );
    assert_eq!(
        serde_json::from_value::<TurnStreamEvent>(payload).expect("deserialize event"),
        event
    );
    assert!(
        serde_json::from_value::<TurnStreamEvent>(json!({"kind": "content_delta"}))
            .expect_err("content channel validation")
            .to_string()
            .contains("content TurnStreamEvent values must set channel")
    );

    let unknown = TurnStreamEvent::new(TurnStreamEventKind::Other("custom".to_string()))
        .expect("unknown kind event");
    assert_eq!(
        serde_json::to_value(unknown).expect("unknown json")["kind"],
        "custom"
    );
}

#[test]
fn reasoning_settings_are_nullable_backward_compatible_and_field_validated() {
    use spark_common::settings::ModelSettings;
    let old: ModelSettings =
        serde_json::from_value(serde_json::json!({"provider":"openai"})).unwrap();
    old.validate().unwrap();
    let value = serde_json::to_value(&old).unwrap();
    for field in ["reasoning_summary", "service_tier"] {
        assert!(value[field].is_null());
    }
    let valid = serde_json::json!({"provider":"anthropic", "reasoning_summary":"detailed","service_tier":"fast"});
    let settings: ModelSettings = serde_json::from_value(valid.clone()).unwrap();
    settings.validate().unwrap();
    let restored: ModelSettings =
        serde_json::from_value(serde_json::to_value(settings.clone()).unwrap()).unwrap();
    assert_eq!(settings, restored);
    for (field, bad) in [
        ("reasoning_summary", serde_json::json!("none")),
        ("service_tier", serde_json::json!("priority")),
        ("service_tier", serde_json::json!("")),
    ] {
        let mut value = valid.clone();
        value[field] = bad;
        let result = serde_json::from_value::<ModelSettings>(value)
            .map_err(|e| e.to_string())
            .and_then(|s| s.validate().map_err(|e| e.to_string()));
        assert!(result.unwrap_err().contains(field));
    }
}

#[test]
fn subagent_segments_nest_under_their_call_without_colliding_with_the_turns() {
    use spark_common::segments::{is_subagent_segment, materialize_segment_for_event};
    let content_in = |kind, channel, text: &str, parent: Option<&str>, item: &str| {
        let mut event = TurnStreamEvent::content_delta(channel, text);
        event.kind = kind;
        event.source.app_turn_id = Some("app-turn".to_string());
        event.source.item_id = Some(item.to_string());
        event.source.parent_call_id = parent.map(str::to_string);
        event
    };
    let content = |kind, channel, text: &str, parent: Option<&str>| {
        content_in(kind, channel, text, parent, "block-1")
    };
    let mut tool = TurnStreamEvent::new(TurnStreamEventKind::ToolCallStarted).unwrap();
    tool.tool_call = Some(
        json!({"id": "toolu_grep", "kind": "dynamic_tool", "title": "Grep",
        "parent_call_id": "toolu_agent"}),
    );
    // Without an app turn id, a subagent's distinct items stay distinct.
    let unscoped = |text: &str, item: &str| {
        let mut event = content_in(
            TurnStreamEventKind::ContentCompleted,
            TurnStreamChannel::Assistant,
            text,
            Some("toolu_agent"),
            item,
        );
        event.source.app_turn_id = None;
        event
    };
    let events = [
        content(
            TurnStreamEventKind::ContentCompleted,
            TurnStreamChannel::Assistant,
            "Delegating.",
            None,
        ),
        content(
            TurnStreamEventKind::ContentDelta,
            TurnStreamChannel::Reasoning,
            "Subagent thinking",
            Some("toolu_agent"),
        ),
        content(
            TurnStreamEventKind::ContentDelta,
            TurnStreamChannel::Assistant,
            "Subagent ",
            Some("toolu_agent"),
        ),
        content(
            TurnStreamEventKind::ContentCompleted,
            TurnStreamChannel::Assistant,
            "Subagent narration",
            Some("toolu_agent"),
        ),
        tool,
        // A turn item named like a scoped subagent item never aliases it.
        content_in(
            TurnStreamEventKind::ContentCompleted,
            TurnStreamChannel::Assistant,
            "Turn item.",
            None,
            "subagent-toolu_agent-block-1",
        ),
        unscoped("First item.", "block-a"),
        unscoped("Second item.", "block-b"),
    ];
    let mut container = json!({"turns": [{"id": "turn-1", "content": "Turn reply."}]});
    for event in &events {
        materialize_segment_for_event(&mut container, "turn-1", event, "t", None);
    }
    // A subagent completion without text never borrows the turn's reply.
    let mut empty = content(
        TurnStreamEventKind::ContentCompleted,
        TurnStreamChannel::Assistant,
        "",
        Some("toolu_other"),
    );
    empty.message = None;
    materialize_segment_for_event(&mut container, "turn-1", &empty, "t", None);

    let segments = container["segments"].as_array().unwrap();
    let shown = segments
        .iter()
        .map(|segment| {
            (
                segment["id"].as_str().unwrap(),
                segment["content"].as_str().unwrap(),
                segment["parent_call_id"].as_str(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        shown,
        [
            ("segment-assistant-app-turn-block-1", "Delegating.", None),
            (
                "segment-subagent-11-toolu_agent-reasoning-app-turn-block-1-0",
                "Subagent thinking",
                Some("toolu_agent")
            ),
            (
                "segment-subagent-11-toolu_agent-assistant-app-turn-block-1",
                "Subagent narration",
                Some("toolu_agent")
            ),
            ("segment-tool-turn-1-toolu_grep", "", Some("toolu_agent")),
            (
                "segment-assistant-app-turn-subagent-toolu_agent-block-1",
                "Turn item.",
                None
            ),
            (
                "segment-subagent-11-toolu_agent-assistant-turn-1-block-a",
                "First item.",
                Some("toolu_agent")
            ),
            (
                "segment-subagent-11-toolu_agent-assistant-turn-1-block-b",
                "Second item.",
                Some("toolu_agent")
            ),
            (
                "segment-subagent-11-toolu_other-assistant-app-turn-block-1",
                "",
                Some("toolu_other")
            ),
        ]
    );
    assert_eq!(
        segments
            .iter()
            .filter(|segment| !is_subagent_segment(segment))
            .count(),
        2
    );

    // Output-only tool_call_updated adopts source.parent_call_id onto the existing tool segment.
    let mut tool_snapshot = json!({"segments": []});
    for event in [
        json!({
            "kind": "tool_call_started",
            "status": "running",
            "tool_call": {"id": "toolu_bash", "kind": "command_execution", "title": "Run command"},
        }),
        json!({
            "kind": "tool_call_updated",
            "content_delta": "partial",
            "source": {"item_id": "toolu_bash", "parent_call_id": "toolu_agent"},
        }),
    ] {
        let event: TurnStreamEvent = serde_json::from_value(event).unwrap();
        materialize_segment_for_event(
            &mut tool_snapshot,
            "turn-1",
            &event,
            "2026-06-01T00:00:00Z",
            None,
        );
    }
    let bash = &tool_snapshot["segments"][0];
    assert_eq!(bash["parent_call_id"], "toolu_agent");
    assert_eq!(bash["tool_call"]["parent_call_id"], "toolu_agent");
    assert_eq!(bash["tool_call"]["output"], "partial");
}

/// A tool call that runs again is open again, and an error keeps the text
/// streamed before it.
#[test]
fn reopened_tool_calls_clear_completion_and_errors_keep_streamed_text() {
    use spark_common::segments::materialize_segment_for_event;
    let mut snapshot = json!({"turns": [{"id": "turn-1", "content": ""}]});
    let mut by_kind = |value: serde_json::Value| {
        let event: TurnStreamEvent = serde_json::from_value(value).unwrap();
        materialize_segment_for_event(&mut snapshot, "turn-1", &event, "t", None).unwrap()
    };
    let call = json!({"id": "toolu_agent", "kind": "subagent", "title": "Review"});
    let done =
        by_kind(json!({"kind": "tool_call_completed", "status": "completed", "tool_call": call}));
    assert_eq!(done["completed_at"], "t");
    let running =
        by_kind(json!({"kind": "tool_call_updated", "status": "running", "tool_call": call}));
    assert_eq!(running["status"], "running");
    assert!(running.get("completed_at").is_none(), "{running}");
    // So does one whose late output names it only by item id.
    by_kind(json!({"kind": "tool_call_completed", "status": "completed", "tool_call": call}));
    let output = by_kind(json!({"kind": "tool_call_updated", "content_delta": "late",
        "source": {"item_id": "toolu_agent"}}));
    assert_eq!(output["status"], "running");
    assert!(output.get("completed_at").is_none(), "{output}");

    by_kind(
        json!({"kind": "content_delta", "channel": "assistant", "content_delta": "Half an answer",
        "source": {"item_id": "block-1"}}),
    );
    let failed = by_kind(json!({"kind": "error", "error": "stream disconnected",
        "message": "stream disconnected", "source": {"item_id": "block-1"}}));
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["content"], "Half an answer");
    assert_eq!(failed["error"], "stream disconnected");
}

/// A subagent's call keeps its parent in the call each update shows, its
/// error is its own, and a message the user sends the turn does not split
/// the subagent's streaming text.
#[test]
fn subagent_segments_keep_their_parent_and_continue_across_delivered_messages() {
    use spark_common::segments::{is_subagent_segment, materialize_segment_for_event};
    let mut snapshot = json!({"turns": [{"id": "turn-1", "content": ""}]});
    for event in [
        // The parent is named only by the source; the call's own payload,
        // and a later one naming no parent, still carry it.
        json!({"kind": "tool_call_started", "status": "running",
            "source": {"item_id": "read-1", "parent_call_id": "toolu_agent"},
            "tool_call": {"id": "read-1", "kind": "dynamic_tool", "title": "Read"}}),
        json!({"kind": "tool_call_completed", "status": "completed",
            "tool_call": {"id": "read-1", "kind": "dynamic_tool", "title": "Read", "output": "ok"}}),
        json!({"kind": "content_delta", "channel": "assistant", "content_delta": "Checking ",
            "source": {"item_id": "block-1", "parent_call_id": "toolu_agent"}}),
        json!({"kind": "content_delta", "channel": "assistant", "content_delta": "Turn text ",
            "source": {"item_id": "block-0"}}),
        json!({"kind": "user_message_delivered", "message": "Also check tests.",
            "source": {"item_id": "msg-1"}}),
        json!({"kind": "content_delta", "channel": "assistant", "content_delta": "the config.",
            "source": {"item_id": "block-1", "parent_call_id": "toolu_agent"}}),
        json!({"kind": "content_completed", "channel": "assistant", "message": "Checking the config.",
            "source": {"item_id": "block-1", "parent_call_id": "toolu_agent"}}),
        json!({"kind": "content_delta", "channel": "assistant", "content_delta": "continues.",
            "source": {"item_id": "block-0"}}),
        json!({"kind": "error", "error": "Subagent crashed.",
            "source": {"item_id": "block-2", "parent_call_id": "toolu_agent"}}),
    ] {
        let event: TurnStreamEvent = serde_json::from_value(event).unwrap();
        materialize_segment_for_event(&mut snapshot, "turn-1", &event, "t", None);
    }
    let segments = snapshot["segments"].as_array().unwrap();
    let read = &segments[0];
    assert_eq!(read["tool_call"]["parent_call_id"], "toolu_agent");
    assert_eq!(read["tool_call"]["output"], "ok");
    let subagent = segments
        .iter()
        .filter(|segment| is_subagent_segment(segment) && segment["kind"] == "assistant_message")
        .map(|segment| {
            (
                segment["content"].as_str().unwrap(),
                segment["status"].as_str().unwrap(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        subagent,
        [("Checking the config.", "complete"), ("", "failed")]
    );
    // The turn's own text still continues after the message.
    let turn = segments
        .iter()
        .filter(|segment| !is_subagent_segment(segment) && segment["kind"] == "assistant_message")
        .map(|segment| segment["content"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(turn, ["Turn text ", "continues."]);
}

#[test]
fn compaction_segment_says_what_it_freed_when_the_backend_reports_it() {
    let content = |message: Option<&str>| {
        let event: TurnStreamEvent = serde_json::from_value(json!({
            "kind": "context_compaction_completed",
            "message": message,
            "source": {"app_turn_id": "turn-app"},
        }))
        .unwrap();
        let mut snapshot = json!({"segments": []});
        spark_common::segments::materialize_segment_for_event(
            &mut snapshot,
            "turn-1",
            &event,
            "2026-10-15T00:00:00Z",
            None,
        )
        .unwrap()["content"]
            .clone()
    };
    assert_eq!(
        content(Some("Context compacted (21.6k \u{2192} 1.9k tokens).")),
        "Context compacted (21.6k \u{2192} 1.9k tokens)."
    );
    assert_eq!(content(None), "Context compacted to continue the turn.");
}

fn acp_config(
    harnesses: serde_json::Value,
) -> Result<spark_common::agent_settings::SessionConfig, String> {
    let config: spark_common::agent_settings::SessionConfig =
        serde_json::from_value(json!({ "acp_harnesses": harnesses }))
            .map_err(|error| error.to_string())?;
    config.validate().map_err(|error| error.to_string())?;
    Ok(config)
}

#[test]
fn acp_selectors_own_their_namespace_and_normalize_native_aliases() {
    use spark_common::agent_settings::HarnessIdentity;
    use spark_common::settings::ModelSettings;

    assert_eq!(
        HarnessIdentity::parse(" Claude_Code "),
        Ok(Some(HarnessIdentity::ClaudeCode))
    );
    assert_eq!(
        HarnessIdentity::parse("CODEX"),
        Ok(Some(HarnessIdentity::Codex))
    );
    assert_eq!(HarnessIdentity::parse("openai"), Ok(None));
    let acp = HarnessIdentity::parse("ACP:my-agent_2").unwrap().unwrap();
    assert_eq!(acp, HarnessIdentity::Acp("my-agent_2".into()));
    assert_eq!(acp.selector(), "acp:my-agent_2");
    assert_eq!(acp.session_owner(), "acp:my-agent_2");
    assert_eq!(
        HarnessIdentity::ClaudeCode.session_owner(),
        "claude_code_cli"
    );
    // A malformed ACP selector never falls through to a direct provider.
    for selector in ["acp:", "acp:Upper", "acp:-x", "acp:a b", "acp:codex/../x"] {
        assert!(HarnessIdentity::parse(selector).is_err(), "{selector}");
    }

    let selection = |provider: Option<&str>| ModelSettings {
        provider: provider.map(str::to_string),
        ..ModelSettings::default()
    };
    assert!(selection(Some("acp:agent")).validate().is_ok());
    assert!(selection(Some("acp:Bad")).validate().is_err());
    assert!(selection(None).validate().is_err());
    // Session controls belong to the ACP harness they were chosen for.
    let controls = |provider: &str, id: &str, value: &str| ModelSettings {
        session_config: [(id.to_string(), value.to_string())].into(),
        ..selection(Some(provider))
    };
    assert!(controls("acp:agent", "Mode/ID", "Auto Edit")
        .validate()
        .is_ok());
    assert!(controls("codex", "mode", "auto").validate().is_err());
    assert!(controls("acp:agent", "mode", " ").validate().is_err());

    assert!(acp_config(json!({"Bad": {"name": "x", "executable": "x"}})).is_err());
    assert!(acp_config(json!({"ok": {"name": "x", "executable": "x", "shell": true}})).is_err());
}

#[test]
fn acp_registrations_keep_literal_args_and_reject_reserved_or_unknown_bindings() {
    let config = acp_config(json!({"agent": {
        "name": "Agent",
        "executable": "/opt/agent bin/run",
        "args": ["acp", "--flag=$HOME", "'quoted' && echo; *"],
        "env": {"AGENT_TOKEN": "secret"}
    }}))
    .expect("valid registration");
    let harness = &config.acp_harnesses["agent"];
    assert_eq!(harness.args, ["acp", "--flag=$HOME", "'quoted' && echo; *"]);
    assert_eq!(
        harness.permission_policy,
        spark_common::agent_settings::AcpPermissionPolicy::Allow
    );

    assert_eq!(
        spark_common::agent_settings::RESERVED_HARNESS_ENV,
        [
            "SPARK_HOME",
            "SPARK_API_BASE_URL",
            spark_common::project::PROJECT_PATH_ENV,
            spark_common::project::PROJECT_WORK_DIR_ENV,
            spark_common::project::CONVERSATION_HANDLE_ENV,
            spark_common::project::MISSION_ID_ENV,
            spark_common::project::RUN_ID_ENV,
        ]
    );
    for reserved in spark_common::agent_settings::RESERVED_HARNESS_ENV {
        assert!(acp_config(
            json!({"agent": {"name": "A", "executable": "a", "env": {reserved: "x"}}})
        )
        .is_err());
        assert!(acp_config(json!({"agent": {"name": "A", "executable": "a",
            "system_instructions": {"env": {reserved: {"text": "{{instructions}}"}}}}}))
        .is_err());
    }
    // Unknown placeholders and channels that never carry the instructions are invalid.
    for channel in [
        json!({"args": ["--system={{instruction}}"]}),
        json!({"env": {"X": {"json": {"a": "{{home}}"}}}, "args": ["{{instructions}}"]}),
        json!({"args": ["--static"]}),
        json!({}),
        json!({"args": ["{{instructions}}"], "config": {"mode": ""}}),
    ] {
        assert!(
            acp_config(
                json!({"agent": {"name": "A", "executable": "a", "system_instructions": channel}})
            )
            .is_err(),
            "{channel}"
        );
    }
}

#[test]
fn acp_instruction_channels_render_exact_bytes_once() {
    use spark_common::agent_settings::{EnvTemplate, InstructionChannel};

    let channel = InstructionChannel {
        env: BTreeMap::from([
            (
                "TEXT".into(),
                EnvTemplate::Text("pre {{instructions}}".into()),
            ),
            (
                "JSON".into(),
                EnvTemplate::Json(
                    json!({"agent": {"prompt": "{{instructions}}", "n": 1}, "file": ["{{instructions_file}}"]}),
                ),
            ),
        ]),
        args: vec!["--prompt-file={{instructions_file}}".into()],
        config: BTreeMap::new(),
    };
    assert!(channel.uses_file());
    let instructions = "Line \"one\"\nTab\t{{instructions_file}} stays literal";
    let (env, args) = channel.render(instructions, "/tmp/i.md").unwrap();
    let env = env.into_iter().collect::<BTreeMap<_, _>>();
    assert_eq!(env["TEXT"], format!("pre {instructions}"));
    let json: serde_json::Value = serde_json::from_str(&env["JSON"]).unwrap();
    assert_eq!(json["agent"]["prompt"], instructions);
    assert_eq!(json["agent"]["n"], 1);
    assert_eq!(json["file"][0], "/tmp/i.md");
    assert_eq!(args, ["--prompt-file=/tmp/i.md"]);
}

#[test]
fn acp_configuration_generation_tracks_launch_settings_but_not_labels() {
    use spark_common::agent_settings::EnvironmentInheritancePolicy;
    let base = json!({"name": "Agent", "executable": "agent", "args": ["acp"], "env": {"K": "v"}});
    let generation = |patch: serde_json::Value| {
        let mut harness = base.clone();
        for (key, value) in patch.as_object().unwrap() {
            harness[key] = value.clone();
        }
        acp_config(json!({"agent": harness})).unwrap().acp_harnesses["agent"]
            .generation(EnvironmentInheritancePolicy::InheritAll)
    };
    let original = generation(json!({}));
    assert_eq!(original, generation(json!({"name": "Renamed"})));
    for change in [
        json!({"executable": "other"}),
        json!({"args": ["acp", "--x"]}),
        json!({"env": {"K": "changed"}}),
        json!({"permission_policy": "deny"}),
        json!({"system_instructions": {"args": ["{{instructions}}"]}}),
    ] {
        let changed = generation(change.clone());
        assert_ne!(original, changed, "{change}");
        assert!(!changed.contains("changed"), "the generation is opaque");
    }
    let harness = &acp_config(json!({"agent": base})).unwrap().acp_harnesses["agent"];
    assert_ne!(
        original,
        harness.generation(EnvironmentInheritancePolicy::InheritNone),
        "the inherited environment shapes the launch"
    );
}

#[test]
fn redacted_acp_environments_restore_only_from_the_same_registration() {
    let inheritance = spark_common::agent_settings::EnvironmentInheritancePolicy::default();
    // A secret in the environment, or only in a declared channel's.
    let registrations = [
        |token: &str| json!({"name": "Agent", "executable": "agent", "env": {"TOKEN": token}}),
        |token: &str| {
            json!({"name": "Agent", "executable": "agent", "system_instructions": {"env": {
                "PROMPT": {"json": {"key": token, "system": "{{instructions_file}}"}},
            }}})
        },
    ];
    for registration in registrations {
        let config = |token: &str| acp_config(json!({"agent": registration(token)})).unwrap();
        let live = config("secret-sentinel");
        let mut captured = live.clone();
        captured.redact_acp_env();
        assert!(captured.validate().is_ok());
        assert!(!json!(captured).to_string().contains("secret-sentinel"));
        let harness = &captured.acp_harnesses["agent"];

        let restored = harness
            .clone()
            .restore_env(Some(&live.acp_harnesses["agent"]), inheritance)
            .unwrap();
        assert_eq!(restored, live.acp_harnesses["agent"]);
        let rotated = config("rotated");
        for current in [None, Some(&rotated.acp_harnesses["agent"])] {
            let error = harness
                .clone()
                .restore_env(current, inheritance)
                .unwrap_err();
            assert!(error.contains("start the work again"), "{error}");
        }
    }
}

#[test]
fn windows_home_tilde_and_verbatim_prefix_helpers_normalize_cleanly() {
    use spark_common::paths::{
        expand_tilde_with_env, strip_verbatim_prefix, user_home_dir_with_env,
    };
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    let env_profile = BTreeMap::from([("USERPROFILE".to_string(), r"C:\Users\alice".to_string())]);
    assert_eq!(
        user_home_dir_with_env(&env_profile),
        Some(PathBuf::from(r"C:\Users\alice"))
    );
    assert_eq!(
        expand_tilde_with_env(Path::new(r"~\.spark"), &env_profile),
        PathBuf::from(r"C:\Users\alice").join(".spark")
    );
    assert_eq!(
        expand_tilde_with_env(Path::new("~/.spark"), &env_profile),
        PathBuf::from(r"C:\Users\alice").join(".spark")
    );

    let env_drive = BTreeMap::from([
        ("HOMEDRIVE".to_string(), "D:".to_string()),
        ("HOMEPATH".to_string(), r"\Users\builder".to_string()),
    ]);
    assert_eq!(
        user_home_dir_with_env(&env_drive),
        Some(PathBuf::from(r"D:\Users\builder"))
    );

    assert_eq!(
        strip_verbatim_prefix(PathBuf::from(r"\\?\C:\Users\alice\repo")),
        PathBuf::from(r"C:\Users\alice\repo")
    );
    assert_eq!(
        strip_verbatim_prefix(PathBuf::from(r"\\?\UNC\fileserver\share\repo")),
        PathBuf::from(r"\\fileserver\share\repo")
    );
    assert_eq!(
        strip_verbatim_prefix(PathBuf::from("/Users/alice/repo")),
        PathBuf::from("/Users/alice/repo")
    );
}

#[test]
fn verbatim_prefixes_are_kept_wherever_win32_would_name_another_target() {
    use spark_common::paths::strip_verbatim_prefix;

    let strip = |text: &str| strip_verbatim_prefix(PathBuf::from(text));
    // 3 + 244 = 247 UTF-16 code units: one under the threshold.
    let longest = format!(r"C:\{}", "a".repeat(244));
    for (verbatim, conventional) in [
        (r"\\?\C:\".to_string(), r"C:\".to_string()),
        (
            r"\\?\d:\Users\alice\notes.v2".into(),
            r"d:\Users\alice\notes.v2".into(),
        ),
        (
            r"\\?\UNC\fileserver\share".into(),
            r"\\fileserver\share".into(),
        ),
        (
            r"\\?\UNC\fileserver\share\repo".into(),
            r"\\fileserver\share\repo".into(),
        ),
        // Only look like device names.
        (
            r"\\?\C:\console\com10\nullable\lpt.txt".into(),
            r"C:\console\com10\nullable\lpt.txt".into(),
        ),
        (format!(r"\\?\{longest}"), longest.clone()),
    ] {
        assert_eq!(strip(&verbatim), PathBuf::from(conventional), "{verbatim}");
    }

    for kept in [
        r"\\?\C:\repo\trailing.".to_string(),
        r"\\?\C:\repo.\file".into(),
        r"\\?\C:\repo\trailing ".into(),
        r"\\?\UNC\fileserver\share \repo".into(),
        r"\\?\C:\repo\nul".into(),
        r"\\?\C:\repo\NUL.txt\file".into(),
        r"\\?\C:\repo\nul .txt".into(),
        r"\\?\C:\repo\con.tar.gz".into(),
        r"\\?\C:\repo\Aux".into(),
        r"\\?\C:\repo\prn.md".into(),
        r"\\?\C:\repo\COM1".into(),
        r"\\?\C:\repo\com9.log".into(),
        r"\\?\C:\repo\LPT1".into(),
        r"\\?\C:\repo\lpt9.txt".into(),
        r"\\?\C:\repo\COM¹".into(),
        r"\\?\UNC\fileserver\share\CON".into(),
        r"\\?\C:\Temp\CONIN$".into(),
        r"\\?\C:\Temp\CONOUT$".into(),
        r"\\?\C:\Temp\conout$.log".into(),
        r"\\?\C:\repo\.\file".into(),
        r"\\?\C:\repo\..\file".into(),
        r"\\?\C:\repo/file".into(),
        // 248 UTF-16 code units, then well over.
        format!(r"\\?\{longest}b"),
        format!(r"\\?\UNC\fileserver\share\{}", "a".repeat(240)),
        // Not the drive or UNC shape.
        r"\\?\C:".into(),
        r"\\?\C:relative".into(),
        r"\\?\UNC\fileserver".into(),
        // A UNC server of `?` or `.` would strip to a device path.
        r"\\?\UNC\?\C:\repo".into(),
        r"\\?\UNC\.\C:\repo".into(),
        r"\\?\UNC\\share\repo".into(),
        r"\\?\UNC\fileserver\\repo".into(),
        r"\\?\Volume{0b1c}\repo".into(),
        r"\\?\GLOBALROOT\Device\HarddiskVolume1".into(),
    ] {
        assert_eq!(strip(&kept), PathBuf::from(&kept), "{kept}");
    }

    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let non_utf8 = PathBuf::from(std::ffi::OsStr::from_bytes(b"\\\\?\\C:\\repo-\xff"));
        assert_eq!(strip_verbatim_prefix(non_utf8.clone()), non_utf8);
    }
}

#[test]
fn home_resolution_skips_empty_values_before_each_fallback() {
    use spark_common::paths::{expand_tilde_with_env, user_home_dir_with_env};

    let vars = |pairs: &[(&str, &str)]| {
        pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect::<BTreeMap<_, _>>()
    };
    let profile = vars(&[("HOME", ""), ("USERPROFILE", r"C:\Users\alice")]);
    assert_eq!(
        user_home_dir_with_env(&profile),
        Some(PathBuf::from(r"C:\Users\alice"))
    );
    let drive = vars(&[
        ("HOME", ""),
        ("USERPROFILE", ""),
        ("HOMEDRIVE", "D:"),
        ("HOMEPATH", r"\Users\builder"),
    ]);
    assert_eq!(
        user_home_dir_with_env(&drive),
        Some(PathBuf::from(r"D:\Users\builder"))
    );
    assert_eq!(
        expand_tilde_with_env(Path::new("~/.spark"), &drive),
        PathBuf::from(r"D:\Users\builder").join(".spark")
    );
    // HOME still comes first when set.
    let both = vars(&[("HOME", "/home/alice"), ("USERPROFILE", r"C:\Users\alice")]);
    assert_eq!(
        user_home_dir_with_env(&both),
        Some(PathBuf::from("/home/alice"))
    );
    let none = vars(&[("HOME", ""), ("HOMEDRIVE", "D:"), ("HOMEPATH", "")]);
    assert_eq!(user_home_dir_with_env(&none), None);
    assert_eq!(
        expand_tilde_with_env(Path::new("~/.spark"), &none),
        PathBuf::from("~/.spark")
    );
}

#[test]
fn settings_expand_tilde_with_the_environment_they_resolve_from() {
    use spark_common::settings::{resolve_data_dir, ENV_PROJECT_ROOTS, ENV_UI_DIR};

    // Resolved paths are conventional: no `\\?\` prefix on Windows.
    let temp = tempfile::tempdir().expect("tempdir");
    let root = spark_common::paths::canonicalize_clean(temp.path()).expect("canonical tempdir");
    let profile = root.join("profile");
    let vars = env(&[
        ("HOME", Path::new("")),
        ("USERPROFILE", &profile),
        (ENV_UI_DIR, Path::new("~/ui")),
        (ENV_PROJECT_ROOTS, Path::new("~/projects")),
    ]);
    assert_eq!(resolve_data_dir(&vars).unwrap(), profile.join(".spark"));
    let settings = resolve_settings_with_env(&SettingsOverrides::default(), &vars).unwrap();
    assert_eq!(settings.data_dir, profile.join(".spark"));
    assert_eq!(settings.ui_dir, Some(profile.join("ui")));
    assert_eq!(settings.project_roots, vec![profile.join("projects")]);

    let drive = env(&[
        ("HOME", Path::new("")),
        ("HOMEDRIVE", &root),
        (
            "HOMEPATH",
            Path::new(&format!("{}drive", std::path::MAIN_SEPARATOR)),
        ),
    ]);
    assert_eq!(
        resolve_data_dir(&drive).unwrap(),
        root.join("drive").join(".spark")
    );
}

/// Runs in a child process without home variables: they are process-wide.
#[cfg(unix)]
#[test]
fn saved_project_roots_validate_and_resolve_with_the_supplied_environment() {
    use spark_common::settings::{resolve_settings_with_persisted, RuntimeSettings};

    const CHILD: &str = "SPARK_NO_PROCESS_HOME_TEST";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "common_contracts::saved_project_roots_validate_and_resolve_with_the_supplied_environment",
                "--nocapture",
            ])
            .env_clear()
            .env("SPARK_TEST_ENV_ISOLATED", "1")
            .env(CHILD, "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    assert_eq!(spark_common::paths::user_home_dir(), None);
    let (_temp, root) = canonical_tempdir();
    let profile = root.join("profile");
    let overrides = SettingsOverrides {
        data_dir: Some(root.join("data")),
        ..Default::default()
    };
    let saved = |path: &str| RuntimeSettings {
        project_roots: vec![path.into()],
        ..Default::default()
    };
    let supplied = env(&[("HOME", Path::new("")), ("USERPROFILE", &profile)]);
    let settings =
        resolve_settings_with_persisted(&overrides, &supplied, &saved("~/projects")).unwrap();
    assert_eq!(settings.project_roots, vec![profile.join("projects")]);
    // A root that stays relative after expansion is still rejected.
    for (vars, path) in [
        (&BTreeMap::new(), "~/projects"),
        (&supplied, "relative/projects"),
    ] {
        let error = resolve_settings_with_persisted(&overrides, vars, &saved(path)).unwrap_err();
        assert!(error.to_string().contains("absolute"), "{path}: {error}");
    }
}

#[cfg(unix)]
#[test]
fn a_backslash_tilde_expands_a_non_utf8_rest_like_a_slash() {
    use spark_common::paths::expand_tilde_with_env;
    use std::os::unix::ffi::OsStrExt;

    let home = BTreeMap::from([("HOME".to_string(), "/home/alice".to_string())]);
    for prefix in [&b"~/"[..], b"~\\"] {
        let path = std::ffi::OsStr::from_bytes(&[prefix, &b"data-\xff"[..]].concat()).to_owned();
        assert_eq!(
            expand_tilde_with_env(Path::new(&path), &home),
            Path::new("/home/alice").join(std::ffi::OsStr::from_bytes(b"data-\xff")),
            "{path:?}"
        );
    }
}

/// Runs in a child process: HOME is process-wide.
#[cfg(unix)]
#[test]
fn a_non_utf8_home_survives_tilde_expansion_and_settings() {
    use spark_common::paths::{
        expand_tilde, normalize_path, user_home_dir, utf8_env_vars, ProcessEnvironment,
    };
    use spark_common::settings::resolve_data_dir;
    use std::os::unix::ffi::OsStrExt;

    const EXPECTED_HOME: &str = "SPARK_NON_UTF8_HOME_TEST";
    let Some(home) = std::env::var_os(EXPECTED_HOME) else {
        let (_temp, root) = canonical_tempdir();
        let home = root.join(std::ffi::OsStr::from_bytes(b"home-\xff"));
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "common_contracts::a_non_utf8_home_survives_tilde_expansion_and_settings",
                "--nocapture",
            ])
            // No SPARK_HOME: the data dir falls back to `~/.spark`.
            .env_clear()
            .env("SPARK_TEST_ENV_ISOLATED", "1")
            .env(EXPECTED_HOME, &home)
            .env("HOME", &home)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    };
    let home = PathBuf::from(home);
    assert!(home.to_str().is_none());
    // Collecting the env skips the non-UTF-8 HOME instead of panicking.
    let vars = utf8_env_vars();
    assert!(!vars.contains_key("HOME"));
    assert_eq!(vars["SPARK_TEST_ENV_ISOLATED"], "1");
    assert_eq!(user_home_dir(), Some(home.clone()));
    assert_eq!(expand_tilde(Path::new("~")), home);
    assert_eq!(expand_tilde(Path::new("~/.spark")), home.join(".spark"));
    let suffix = Path::new(std::ffi::OsStr::from_bytes(b"~/data-\xfe"));
    assert_eq!(
        expand_tilde(suffix),
        home.join(std::ffi::OsStr::from_bytes(b"data-\xfe"))
    );
    assert_eq!(normalize_path("~/.spark").unwrap(), home.join(".spark"));
    assert_eq!(
        resolve_data_dir(&ProcessEnvironment).unwrap(),
        home.join(".spark")
    );
}
