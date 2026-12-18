use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;
use spark_assets::ResourceSource;
use spark_common::debug::ENV_SPARK_DEBUG_CODEX_JSONRPC;
use spark_common::paths::canonicalize_clean;
use spark_common::settings::SettingsOverrides;
use spark_server::run_with_args_and_env;
use spark_server::{
    build_serve_configuration_from_args, resolve_server_settings_with_executable_path,
};

/// Every packaged flow file (`<flow>/<file>.md`); seeding counts files.
fn starter_flow_files() -> Vec<String> {
    spark_assets::flows::starter_flow_assets()
        .expect("packaged starter flow assets")
        .into_iter()
        .map(|asset| asset.name)
        .collect()
}

const TOP_LEVEL_HELP: &str = concat!(
    "usage: spark-server [-h] [-V] {serve,init} ...\n",
    "\n",
    "Spark operator CLI\n",
    "\n",
    "positional arguments:\n",
    "  {serve,init}\n",
    "    serve               Start the Spark API server\n",
    "    init                Initialize Spark runtime directories and seed packaged\n",
    "                        flows\n",
    "\n",
    "options:\n",
    "  -h, --help            show this help message and exit\n",
    "  -V, --version         show version and exit\n",
);

#[test]
fn version_flags_exit_zero_with_workspace_version_without_touching_spark_home() {
    let expected = format!("spark-server {}\n", env!("CARGO_PKG_VERSION"));
    let env = BTreeMap::new();
    for flag in ["--version", "-V"] {
        let output = run_with_args_and_env(["spark-server", flag], &env);
        assert_eq!(output.exit_code, 0, "spark-server {flag}");
        assert_eq!(output.stdout, expected, "spark-server {flag}");
        assert_eq!(output.stderr, "", "spark-server {flag}");

        let proc_out = Command::new(env!("CARGO_BIN_EXE_spark-server"))
            .arg(flag)
            .env_clear()
            .output()
            .expect("run spark-server");
        let stderr = String::from_utf8_lossy(&proc_out.stderr);
        assert_eq!(
            proc_out.status.code(),
            Some(0),
            "spark-server {flag}: {stderr}"
        );
        assert_eq!(stderr, "", "spark-server {flag}");
        assert_eq!(
            String::from_utf8(proc_out.stdout).expect("stdout utf8"),
            expected,
            "spark-server {flag}"
        );
    }
}

#[test]
fn top_level_help_lists_server_commands_and_rejects_worker() {
    let env = BTreeMap::new();
    let output = run_with_args_and_env(["spark-server", "--help"], &env);

    assert_eq!(output.exit_code, 0);
    assert_eq!(output.stdout, TOP_LEVEL_HELP);
    assert_eq!(output.stderr, "");
    assert!(!output.stdout.contains("worker"));

    let rejected = run_with_args_and_env(["spark-server", "worker", "run-node"], &env);
    assert_eq!(rejected.exit_code, 2);
}

#[test]
fn init_source_checkout_guard_matches_runtime_home_contract() {
    let env = BTreeMap::new();
    let output = run_with_args_and_env(["spark-server", "init"], &env);

    assert_eq!(output.exit_code, 1);
    assert_eq!(output.stdout, "");
    assert!(output
        .stderr
        .starts_with("Refusing to use default runtime home ~/.spark from a source checkout"));
    assert!(output.stderr.contains("before `spark-server init`"));
}

#[cfg(unix)]
#[test]
fn cargo_installed_server_process_init_uses_default_home_without_source_checkout_guard() {
    let source_bin = Path::new(env!("CARGO_BIN_EXE_spark-server"));
    // Hard-link beside the build so no writable copy exists for a concurrent
    // spawn to inherit (exec would hit ETXTBSY), even with TMPDIR on another mount.
    let temp = tempfile::tempdir_in(source_bin.parent().expect("bin dir")).expect("tempdir");
    // Canonicalize: init output prints canonical paths (macOS /var -> /private/var).
    let root = canonicalize_clean(temp.path()).expect("canonical tempdir");
    let install_root = root.join("cargo-root");
    let installed_bin = install_root.join("bin/spark-server");
    let home = root.join("home");
    fs::create_dir_all(installed_bin.parent().expect("bin parent")).expect("bin dir");
    fs::create_dir_all(&home).expect("home dir");
    fs::hard_link(source_bin, &installed_bin).expect("link binary");

    let output = Command::new(&installed_bin)
        .arg("init")
        .env_clear()
        .env("HOME", &home)
        .output()
        .expect("run installed spark-server");

    let data_dir = home.join(".spark");
    let flow_count = starter_flow_files().len();
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(String::from_utf8(output.stderr).expect("stderr utf8"), "");
    assert_eq!(
        String::from_utf8(output.stdout).expect("stdout utf8"),
        format!(
            "Initialized Spark at {}\nBundled library: {}\n",
            data_dir.display(),
            data_dir.join("bundled").display()
        )
    );
    assert!(!data_dir.join("config/flow-catalog.toml").exists());
    assert_eq!(
        list_flow_files(&data_dir.join("bundled/flows")).len(),
        flow_count
    );
}

#[test]
fn service_is_an_unknown_command() {
    let output = run_with_args_and_env(["spark-server", "service"], &BTreeMap::new());

    assert_eq!(output.exit_code, 2);
    assert_eq!(output.stdout, "");
    assert_eq!(
        output.stderr,
        "usage: spark-server [-h] [-V] {serve,init} ...\n\
spark-server: error: argument command: invalid choice: 'service'\n"
    );
}

#[test]
fn init_creates_runtime_layout_and_bundled_library() {
    let env = BTreeMap::new();
    let temp = tempfile::tempdir().expect("tempdir");
    // Canonicalize: init output prints canonical paths (macOS /var -> /private/var).
    let root = canonicalize_clean(temp.path()).expect("canonical tempdir");
    let data_dir = root.join("spark-home");
    let bundled = data_dir.join("bundled");

    let output = run_with_args_and_env(
        [
            "spark-server",
            "init",
            "--data-dir",
            data_dir.to_str().expect("utf-8 data dir"),
        ],
        &env,
    );

    assert_eq!(output.exit_code, 0);
    assert_eq!(output.stderr, "");
    assert_eq!(
        output.stdout,
        format!(
            "Initialized Spark at {}\nBundled library: {}\n",
            data_dir.display(),
            bundled.display(),
        )
    );
    for relative in ["config", "runtime"] {
        assert!(data_dir.join(relative).is_dir(), "missing {relative}");
    }
    // No obsolete registration, global log or shared runs directories.
    for relative in ["logs", "workspace", "attractor"] {
        assert!(!data_dir.join(relative).exists(), "obsolete {relative}");
    }
    assert_eq!(
        list_flow_files(&bundled.join("flows")),
        starter_flow_files()
    );
    assert!(bundled.join("guides/assistant.md").is_file());
    for name in ["authoring", "review"] {
        let text = fs::read_to_string(bundled.join(format!("model-profiles/{name}.md"))).unwrap();
        let profile = attractor_dsl::parse_model_profile(name, &text).unwrap();
        assert_eq!(profile.settings, Default::default());
    }
    assert!(!bundled.join("playbooks").exists());
    // Guides are published for agents writing flows at runtime.
    assert!(
        fs::read_to_string(bundled.join("guides/flow-definition-authoring.md"))
            .expect("bundled guide")
            .contains("## Writing Principles")
    );
    assert!(bundled.join("guides/spark-operations.md").is_file());
    for name in [
        "audit-remediation",
        "bug-report",
        "catch-up",
        "council",
        "delegate",
        "research-and-evaluation",
        "software-change",
        "software-delivery",
        "takeover",
        "triage",
        "verify",
    ] {
        let text = fs::read_to_string(bundled.join("skills").join(name).join("SKILL.md"))
            .expect("bundled skill");
        assert!(text
            .replace("\r\n", "\n")
            .starts_with(&format!("---\nname: {name}\ndescription: ")));
    }
    assert!(!data_dir.join("playbooks").exists());
    assert!(!data_dir.join("flows").exists());
    assert!(!data_dir.join("config/flow-catalog.toml").exists());
    // Execution locks travel in the bundled flows' frontmatter.
    let lock = |name: &str| {
        attractor_dsl::read_flow_dir(&bundled.join("flows").join(name))
            .expect("bundled flow loads")
            .execution_lock
            .map(|lock| (lock.scope, lock.key, lock.conflict_policy))
    };
    for name in [
        "math-research/explore-conjecture",
        "math-research/formalize-result",
        "math-research/prove-refute",
    ] {
        assert_eq!(
            lock(name),
            Some(("project".into(), "math-research".into(), "queue".into()))
        );
    }
    assert_eq!(
        lock("software-development/merge-change"),
        Some((
            "project".into(),
            "software-development-integration".into(),
            "queue".into()
        ))
    );
    assert_eq!(lock("software-development/implement-change"), None);
}

#[test]
fn bundled_library_is_rewritten_on_every_start_including_serve() {
    let env = BTreeMap::new();
    let temp = tempfile::tempdir().expect("tempdir");
    let data_dir = temp.path().join("spark-home");
    let data_dir_text = data_dir.to_str().expect("utf-8 data dir");
    let bundled = data_dir.join("bundled");
    let init = run_with_args_and_env(["spark-server", "init", "--data-dir", data_dir_text], &env);
    assert_eq!(init.exit_code, 0, "{}", init.stderr);

    // Local edits, deletions and stray files in the bundled library do not
    // survive a start.
    let edited = bundled.join("flows/examples/simple-linear/plan.md");
    let packaged = fs::read_to_string(&edited).expect("bundled node");
    fs::write(&edited, "edited\n").expect("edit");
    fs::remove_dir_all(bundled.join("flows/examples/parallel-review")).expect("delete flow");
    fs::write(bundled.join("flows/examples/simple-linear/extra.md"), "x").expect("stray");
    let assistant = bundled.join("guides/assistant.md");
    fs::write(&assistant, "edited instructions\n").expect("edit role");
    fs::create_dir_all(bundled.join("roles")).unwrap();
    fs::write(bundled.join("roles/stray.md"), "x").expect("stray role");
    fs::create_dir_all(bundled.join("playbooks")).expect("legacy playbooks dir");
    fs::write(bundled.join("playbooks/bug-report.md"), "legacy\n").expect("legacy playbook");
    let skill = bundled.join("skills/bug-report/SKILL.md");
    let packaged_skill = fs::read_to_string(&skill).expect("bundled skill");
    fs::write(&skill, "edited skill\n").expect("edit skill");
    fs::write(bundled.join("skills/stray.md"), "x").expect("stray skill");
    let guide = bundled.join("guides/flow-definition-authoring.md");
    let packaged_guide = fs::read_to_string(&guide).expect("bundled guide");
    fs::write(&guide, "edited guide\n").expect("edit guide");
    fs::write(bundled.join("guides/stray.md"), "x").expect("stray guide");

    let serve = run_with_args_and_env(
        [
            "spark-server",
            "serve",
            "--data-dir",
            data_dir_text,
            "--host",
            "127.0.0.1",
            "--port",
            "9101",
        ],
        &env,
    );
    assert_eq!(serve.exit_code, 0, "{}", serve.stderr);
    assert_eq!(fs::read_to_string(&edited).expect("rewritten"), packaged);
    assert_eq!(
        list_flow_files(&bundled.join("flows")),
        starter_flow_files()
    );
    assert_ne!(
        fs::read_to_string(&assistant).expect("role"),
        "edited instructions\n"
    );
    assert!(!bundled.join("roles/stray.md").exists());
    assert!(!bundled.join("playbooks").exists());
    assert_eq!(fs::read_to_string(&skill).unwrap(), packaged_skill);
    assert!(!bundled.join("skills/stray.md").exists());
    assert_eq!(fs::read_to_string(&guide).unwrap(), packaged_guide);
    assert!(!bundled.join("guides/stray.md").exists());
    assert!(!data_dir.join("playbooks").exists());
}

#[test]
fn serve_validates_settings_and_parses_host_port_without_binding_socket() {
    let env = BTreeMap::new();
    let temp = tempfile::tempdir().expect("tempdir");
    let data_dir = temp.path().join("spark-home");

    let serve = run_with_args_and_env(
        [
            "spark-server",
            "serve",
            "--data-dir",
            data_dir.to_str().expect("utf-8 data dir"),
            "--host",
            "127.0.0.1",
            "--port",
            "9100",
        ],
        &env,
    );
    assert_eq!(serve.exit_code, 0);
    assert_eq!(serve.stderr, "");
    assert_eq!(
        serve.stdout,
        "spark-server serve configured for 127.0.0.1:9100\n"
    );

    let reload = run_with_args_and_env(
        [
            "spark-server",
            "serve",
            "--data-dir",
            data_dir.to_str().expect("utf-8 data dir"),
            "--reload",
        ],
        &env,
    );
    assert_eq!(reload.exit_code, 2);
    assert!(reload.stderr.contains("unrecognized arguments: --reload"));
}

#[test]
fn serve_debug_codex_jsonrpc_flag_and_env_enable_process_debug_configuration() {
    let temp = tempfile::tempdir().expect("tempdir");
    let data_dir = temp.path().join("spark-home");

    let flag_config = build_serve_configuration_from_args(
        &[
            "serve".to_string(),
            "--data-dir".to_string(),
            data_dir.to_string_lossy().into_owned(),
            "--debug-codex-jsonrpc".to_string(),
        ],
        &BTreeMap::new(),
    )
    .expect("serve config");
    assert!(flag_config.debug_codex_jsonrpc);

    let env_config = build_serve_configuration_from_args(
        &[
            "serve".to_string(),
            "--data-dir".to_string(),
            data_dir.to_string_lossy().into_owned(),
        ],
        &BTreeMap::from([(ENV_SPARK_DEBUG_CODEX_JSONRPC.to_string(), "YES".to_string())]),
    )
    .expect("serve env config");
    assert!(env_config.debug_codex_jsonrpc);

    let default_config = build_serve_configuration_from_args(
        &[
            "serve".to_string(),
            "--data-dir".to_string(),
            data_dir.to_string_lossy().into_owned(),
        ],
        &BTreeMap::new(),
    )
    .expect("serve default config");
    assert!(!default_config.debug_codex_jsonrpc);
}

#[test]
fn serve_configuration_preserves_ui_dir_and_rejects_missing_index() {
    let env = BTreeMap::new();
    let temp = tempfile::tempdir().expect("tempdir");
    // Canonicalize: resolved settings hold canonical paths (macOS /var -> /private/var).
    let root = canonicalize_clean(temp.path()).expect("canonical tempdir");
    let data_dir = root.join("spark-home");
    let ui_dir = root.join("ui");
    fs::create_dir_all(&ui_dir).expect("ui dir");
    fs::write(ui_dir.join("index.html"), "<!doctype html>\n").expect("index");

    let config = build_serve_configuration_from_args(
        &[
            "serve".to_string(),
            "--data-dir".to_string(),
            data_dir.to_string_lossy().into_owned(),
            "--ui-dir".to_string(),
            ui_dir.to_string_lossy().into_owned(),
        ],
        &env,
    )
    .expect("serve config");

    assert_eq!(config.settings.ui_dir.as_deref(), Some(ui_dir.as_path()));

    let missing_ui = temp.path().join("missing-ui");
    fs::create_dir_all(&missing_ui).expect("missing ui dir");
    let error = build_serve_configuration_from_args(
        &[
            "serve".to_string(),
            "--data-dir".to_string(),
            data_dir.to_string_lossy().into_owned(),
            "--ui-dir".to_string(),
            missing_ui.to_string_lossy().into_owned(),
        ],
        &env,
    )
    .expect_err("missing index rejects ui dir");

    assert_eq!(error.exit_code, 1);
    assert!(error.stderr.contains("UI directory"));
    assert!(error.stderr.contains("index.html"));
}

#[test]
fn installed_server_settings_serve_embedded_ui_beside_package_root() {
    let env = BTreeMap::new();
    let temp = tempfile::tempdir().expect("tempdir");
    let data_dir = temp.path().join("spark-home");
    let package_root = temp.path().join("install");
    let executable_path = package_root.join("bin/spark-server");
    // A stray `ui_dist` beside the install is not a UI source.
    let ui_dist = package_root.join("ui_dist");
    fs::create_dir_all(executable_path.parent().expect("bin parent")).expect("bin dir");
    fs::create_dir_all(&ui_dist).expect("ui dist");
    fs::write(ui_dist.join("index.html"), "<main>stray</main>").expect("index");

    let settings = resolve_server_settings_with_executable_path(
        &SettingsOverrides {
            data_dir: Some(data_dir),
            runs_dir: None,
            ui_dir: None,
        },
        &env,
        Some(&executable_path),
    )
    .expect("settings");

    assert_eq!(settings.project_root, package_root);
    assert_eq!(spark_assets::frontend::resolve_index_path(&settings), None);
    let index = spark_assets::frontend::load_index(&settings).expect("packaged index");
    assert_eq!(index.source(), ResourceSource::Packaged);
    assert_eq!(index.filesystem_path(), None);
}

fn list_flow_files(root: &Path) -> Vec<String> {
    let mut files = Vec::new();
    collect_flow_files(root, root, &mut files);
    files.sort();
    files
}

fn collect_flow_files(root: &Path, current: &Path, files: &mut Vec<String>) {
    let entries = fs::read_dir(current).expect("read flow dir");
    for entry in entries {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            collect_flow_files(root, &path, files);
        } else if matches!(
            path.extension().and_then(|value| value.to_str()),
            Some("md")
        ) {
            files.push(
                path.strip_prefix(root)
                    .expect("relative flow")
                    .to_string_lossy()
                    .replace('\\', "/"),
            );
        }
    }
}

#[test]
fn core_runtime_paths_are_loaded_again_on_restart_and_keep_override_precedence() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = canonicalize_clean(temp.path()).unwrap();
    let home = root.join("home");
    fs::create_dir_all(home.join("config")).unwrap();
    let path = home.join("config/spark.toml");
    let first = root.join("first-runs");
    let second = root.join("second-runs");
    let overrides = SettingsOverrides {
        data_dir: Some(home.clone()),
        ..Default::default()
    };
    let env = BTreeMap::new();
    fs::write(
        &path,
        format!("[runtime]\nruns_dir = '{}'\n", first.display()),
    )
    .unwrap();
    let captured = resolve_server_settings_with_executable_path(&overrides, &env, None).unwrap();
    assert_eq!(captured.runs_dir, Some(first.clone()));
    fs::write(
        &path,
        format!(
            "schema_version = 1\n[runtime]\nruns_dir = '{}'\n",
            second.display()
        ),
    )
    .unwrap();
    let restarted = resolve_server_settings_with_executable_path(&overrides, &env, None).unwrap();
    assert_eq!(restarted.runs_dir, Some(second));
    assert_eq!(captured.runs_dir, Some(first.clone()));
    assert_eq!(restarted.data_dir, home);
    let overrides = SettingsOverrides {
        runs_dir: Some(first.clone()),
        ..overrides
    };
    assert_eq!(
        resolve_server_settings_with_executable_path(&overrides, &env, None)
            .unwrap()
            .runs_dir,
        Some(first)
    );
    fs::write(&path, "[runtime]\nruns_dir = 123\n").unwrap();
    assert!(resolve_server_settings_with_executable_path(&overrides, &env, None).is_err());
    // The retired flows_dir setting is rejected, not silently ignored.
    fs::write(&path, "[runtime]\nflows_dir = '/flows'\n").unwrap();
    assert!(resolve_server_settings_with_executable_path(&overrides, &env, None).is_err());
}

/// Runs in a child process without home variables: they are process-wide.
#[cfg(unix)]
#[test]
fn saved_project_roots_load_with_the_supplied_environment_home() {
    const CHILD: &str = "SPARK_SERVER_NO_PROCESS_HOME_TEST";
    if std::env::var_os(CHILD).is_none() {
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "server_shell_contracts::saved_project_roots_load_with_the_supplied_environment_home",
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
    let temp = tempfile::tempdir().unwrap();
    let root = canonicalize_clean(temp.path()).unwrap();
    let home = root.join("home");
    fs::create_dir_all(home.join("config")).unwrap();
    let path = home.join("config/spark.toml");
    let profile = root.join("profile");
    let overrides = SettingsOverrides {
        data_dir: Some(home),
        ..Default::default()
    };
    let supplied = BTreeMap::from([("USERPROFILE".to_string(), profile.display().to_string())]);
    let load = |env: &BTreeMap<String, String>| {
        resolve_server_settings_with_executable_path(&overrides, env, None)
    };
    fs::write(&path, "[runtime]\nproject_roots = ['~/projects']\n").unwrap();
    assert_eq!(
        load(&supplied).unwrap().project_roots,
        vec![profile.join("projects")]
    );
    // A root that stays relative after expansion is still rejected.
    let error = load(&BTreeMap::new()).unwrap_err().to_string();
    assert!(error.contains("absolute"), "{error}");
    fs::write(&path, "[runtime]\nproject_roots = ['relative/projects']\n").unwrap();
    let error = load(&supplied).unwrap_err().to_string();
    assert!(error.contains("absolute"), "{error}");
}

#[test]
fn persisted_connections_apply_on_restart_with_cli_and_environment_precedence() {
    let temp = tempfile::tempdir().unwrap();
    let config = temp.path().join("config");
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("spark.toml"), "[connections]\nserver_host = '127.0.0.2'\nserver_port = 8123\nclient_api_base_url = 'https://spark.example'\n").unwrap();
    let args: Vec<String> = ["serve", "--data-dir", temp.path().to_str().unwrap()]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let persisted = build_serve_configuration_from_args(&args, &BTreeMap::new()).unwrap();
    assert_eq!(
        (persisted.host.as_str(), persisted.port),
        ("127.0.0.2", 8123)
    );
    let env = BTreeMap::from([
        ("SPARK_HOST".into(), "127.0.0.3".into()),
        ("SPARK_PORT".into(), "9123".into()),
    ]);
    let overridden = build_serve_configuration_from_args(&args, &env).unwrap();
    assert_eq!(
        (overridden.host.as_str(), overridden.port),
        ("127.0.0.3", 9123)
    );
    let mut flags = args.clone();
    flags.extend(
        ["--host", "127.0.0.4", "--port", "0"]
            .into_iter()
            .map(str::to_owned),
    );
    let explicit = build_serve_configuration_from_args(&flags, &env).unwrap();
    assert_eq!((explicit.host.as_str(), explicit.port), ("127.0.0.4", 0));
    assert_eq!(explicit.settings.connections.server_port, Some(0));
    let document =
        spark_storage::settings::read_settings_document(&config.join("spark.toml")).unwrap();
    assert_eq!(
        document.values["connections"]["server_port"].as_integer(),
        Some(8123)
    );
}

/// Runs one `provider` agent node through a real worker with a temporary
/// An executable script at `dir/name` (`name.cmd` on Windows) that runs
/// `sh` under `/bin/sh`, or `cmd` under cmd.exe.
pub(crate) fn fake_agent(dir: &Path, name: &str, sh: &str, cmd: &str) -> PathBuf {
    #[cfg(windows)]
    let (path, script) = (
        dir.join(format!("{name}.cmd")),
        format!("@echo off\r\n{}\r\n", cmd.replace('\n', "\r\n")),
    );
    #[cfg(not(windows))]
    let (path, script) = (dir.join(name), format!("#!/bin/sh\n{sh}\n"));
    let _ = (sh, cmd);
    fs::write(&path, script).expect("fake agent");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    path
}

/// A fake agent that writes the environment it was launched with, whole, to
/// the returned `dir/name.env`, and exits.
fn env_dumping_agent(dir: &Path, name: &str) -> (PathBuf, PathBuf) {
    let dump = dir.join(format!("{name}.env"));
    let to = dump.display();
    let agent = fake_agent(
        dir,
        name,
        &format!("env > '{to}.'$$ && mv '{to}.'$$ '{to}'"),
        &format!("set \"PART={to}.%RANDOM%\"\nset > \"%PART%\"\nmove /y \"%PART%\" \"{to}\" > nul"),
    );
    (agent, dump)
}

/// A server on all interfaces prints, and gives its agents, a loopback base
/// URL and a session bearer. Even an agent launched by startup recovery
/// can already reach the protected API.
#[test]
fn serve_on_all_interfaces_gives_agents_a_loopback_base_url() {
    use std::io::{BufRead, BufReader, Read};
    use std::time::Duration;

    struct Server(std::process::Child);
    impl Drop for Server {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    fn get(port: u16, path: &str, extra_headers: &str) -> String {
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(120)))
            .expect("read timeout");
        write!(
            stream,
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{extra_headers}Connection: close\r\n\r\n"
        )
        .expect("request");
        let mut response = Vec::new();
        stream.read_to_end(&mut response).expect("response");
        String::from_utf8_lossy(&response).into_owned()
    }

    let temp = tempfile::tempdir().expect("tempdir");
    let root = canonicalize_clean(temp.path()).expect("canonical tempdir");
    let (ui_dir, home) = (root.join("ui"), root.join("home"));
    fs::create_dir_all(&ui_dir).expect("ui dir");
    fs::create_dir_all(&home).expect("home");
    fs::write(ui_dir.join("index.html"), "<!doctype html>\n").expect("ui index");
    // Each fake agent records the environment Spark launched it with.
    let ((codex, codex_env), (claude, claude_env)) = (
        env_dumping_agent(&root, "codex"),
        env_dumping_agent(&root, "claude"),
    );
    let data_dir = root.join("spark-home");
    let project = root.join("project");
    fs::create_dir_all(&project).expect("project");
    let project = project.to_string_lossy().into_owned();
    fs::create_dir_all(data_dir.join("config")).expect("config dir");
    fs::write(
        data_dir.join("config/spark.toml"),
        "[models]\nprovider = \"codex\"\nmodel = \"test-model\"\n",
    )
    .expect("spark.toml");
    spark_storage::ProjectRegistry::new(&data_dir)
        .ensure_project_paths(&project)
        .expect("register project");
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
    let mut server = Server(
        Command::new(env!("CARGO_BIN_EXE_spark-server"))
            .args(["serve", "--host", "0.0.0.0", "--port", "0", "--data-dir"])
            .arg(root.join("spark-home"))
            .arg("--ui-dir")
            .arg(&ui_dir)
            .current_dir(&root)
            .env("HOME", &home)
            .env_remove("SPARK_HOME")
            .env_remove("SPARK_API_BASE_URL")
            .env("SPARK_API_TOKEN", "foreign")
            .env("SPARK_AGENT_API_TOKEN", "foreign")
            .env("SPARK_AGENT_API_ORIGIN", "foreign")
            .env_remove("SPARK_CLAUDE_CODE_CONFIG_DIR")
            .env_remove("ATTRACTOR_CODEX_RUNTIME_ROOT")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_DATA_HOME")
            .env("SPARK_CODEX_APP_SERVER_BIN", &codex)
            .env("SPARK_CLAUDE_CODE_BIN", &claude)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn spark-server serve"),
    );

    let stdout = BufReader::new(server.0.stdout.take().expect("server stdout"));
    let (lines, printed) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in stdout.lines().map_while(Result::ok) {
            let _ = lines.send(line);
        }
    });
    let mut startup = Vec::new();
    let port: u16 = loop {
        let line = printed
            .recv_timeout(Duration::from_secs(180))
            .unwrap_or_else(|error| panic!("server did not start ({error}): {startup:?}"));
        if let Some(port) = line.strip_prefix("Spark server listening on http://0.0.0.0:") {
            break port.parse().expect("port");
        }
        startup.push(line);
    };
    let base_url = format!("http://127.0.0.1:{port}");
    assert!(
        startup.contains(&format!("Spark agent base URL {base_url}")),
        "{startup:?}"
    );
    assert!(
        !startup.iter().any(|line| line.contains("0.0.0.0")),
        "{startup:?}"
    );

    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while !codex_env.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "startup launched no agent"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let launched = fs::read_to_string(&codex_env).expect("startup agent env");
    let exported = |key: &str| {
        launched
            .lines()
            .find_map(|line| line.strip_prefix(&format!("{key}=")))
            .unwrap_or_else(|| panic!("{key} is not exported: {launched}"))
            .to_string()
    };
    assert_eq!(exported("SPARK_API_BASE_URL"), base_url, "{launched}");
    assert_eq!(exported("SPARK_AGENT_API_ORIGIN"), base_url);
    assert!(!launched
        .lines()
        .any(|line| line == "SPARK_API_TOKEN=foreign"));
    let token = exported("SPARK_AGENT_API_TOKEN");
    assert!(!token.is_empty());
    let projects = reqwest::blocking::Client::new()
        .get(format!("{base_url}/workspace/api/projects"))
        .bearer_auth(token)
        .send()
        .expect("agent request");
    assert_eq!(projects.status(), reqwest::StatusCode::OK);
    let projects: Value = projects.json().expect("projects");
    assert!(
        projects
            .as_array()
            .expect("projects")
            .iter()
            .any(|record| record["project_path"] == project.as_str()),
        "{projects}"
    );
    fs::remove_file(&codex_env).expect("remove startup dump");

    // Model discovery launches both agents over the loopback address, in the
    // background: listed until neither is still being checked.
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        let models = get(
            port,
            "/workspace/api/projects/chat-models",
            &format!(
                "Authorization: Bearer {}\r\n",
                fs::read_to_string(data_dir.join("runtime/owner.token")).unwrap()
            ),
        );
        assert!(models.starts_with("HTTP/1.1 200"), "{models}");
        if !models.contains(r#""status":"checking""#) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the agents' checks ended"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    for dump in [&codex_env, &claude_env] {
        let env = fs::read_to_string(dump)
            .unwrap_or_else(|error| panic!("{} was not launched: {error}", dump.display()));
        assert!(
            env.lines()
                .any(|line| line == format!("SPARK_API_BASE_URL={base_url}")),
            "{}: {env}",
            dump.display()
        );
    }

    let relayed = get(
        port,
        "/workspace/api/projects",
        "X-Forwarded-For: 203.0.113.9\r\n",
    );
    assert!(relayed.starts_with("HTTP/1.1 401"), "{relayed}");
    assert!(relayed.contains(r#"{"detail":"Authentication is required."}"#));
}

#[test]
fn serve_on_ipv6_loopback_brackets_its_agent_and_listening_urls() {
    use std::io::{BufRead, BufReader};
    use std::time::Duration;

    // Only a host without IPv6 loopback skips; any other failure fails.
    if let Err(error) = std::net::TcpListener::bind(("::1", 0)) {
        // EAFNOSUPPORT: 97 on Linux, WSAEAFNOSUPPORT on Windows, 47 elsewhere.
        let no_ipv6 = if cfg!(target_os = "linux") {
            97
        } else if cfg!(windows) {
            10047
        } else {
            47
        };
        assert!(
            matches!(
                error.kind(),
                std::io::ErrorKind::AddrNotAvailable | std::io::ErrorKind::Unsupported
            ) || error.raw_os_error() == Some(no_ipv6),
            "binding [::1] failed: {error}"
        );
        eprintln!("skipped: this host has no IPv6 loopback ({error})");
        return;
    }
    let temp = tempfile::tempdir().expect("tempdir");
    let root = canonicalize_clean(temp.path()).expect("canonical");
    let ui_dir = root.join("ui");
    let home = root.join("home");
    fs::create_dir_all(&ui_dir).expect("ui");
    fs::create_dir_all(&home).expect("home");
    fs::write(ui_dir.join("index.html"), "<!doctype html>\n").expect("index");

    struct ChildGuard(std::process::Child);
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let mut server = ChildGuard(
        Command::new(env!("CARGO_BIN_EXE_spark-server"))
            .args(["serve", "--host", "::1", "--port", "0", "--data-dir"])
            .arg(root.join("spark-home"))
            .arg("--ui-dir")
            .arg(&ui_dir)
            .current_dir(&root)
            .env("HOME", &home)
            .env_remove("SPARK_HOME")
            .env_remove("SPARK_API_BASE_URL")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn spark-server serve"),
    );
    let stdout = BufReader::new(server.0.stdout.take().expect("stdout"));
    let (lines, printed) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in stdout.lines().map_while(Result::ok) {
            let _ = lines.send(line);
        }
    });
    let mut startup = Vec::new();
    let port: u16 = loop {
        let line = printed
            .recv_timeout(Duration::from_secs(60))
            .unwrap_or_else(|error| panic!("server did not start ({error}): {startup:?}"));
        if let Some(port) = line.strip_prefix("Spark server listening on http://[::1]:") {
            break port.parse().expect("port");
        }
        startup.push(line);
    };
    let base_url = format!("http://[::1]:{port}");
    assert!(
        startup.contains(&format!("Spark agent base URL {base_url}")),
        "{startup:?}"
    );
    // The advertised endpoint serves a protected route to this machine.
    let projects = reqwest::blocking::Client::new()
        .get(format!("{base_url}/workspace/api/projects"))
        .bearer_auth(fs::read_to_string(root.join("spark-home/runtime/owner.token")).unwrap())
        .send()
        .expect("request over IPv6");
    assert_eq!(projects.status(), reqwest::StatusCode::OK);
}
