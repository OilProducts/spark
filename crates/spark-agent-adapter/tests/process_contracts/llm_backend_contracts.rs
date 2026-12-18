use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use spark_agent_adapter::{
    AgentRequestUserInputAnswerRequest, AgentTurnBackend, AgentTurnRequest, AssistantTurn,
    HistoryTurn, RustLlmAgentTurnBackend, UserTurn,
};

use super::test_support::ENV_LOCK;

struct EnvVarGuard {
    key: &'static str,
    previous: Option<String>,
}

impl EnvVarGuard {
    fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
        let previous = std::env::var(key).ok();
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

fn fake_codex_app_server_bin() -> &'static str {
    env!("CARGO_BIN_EXE_spark-agent-fake-codex-app-server")
}

#[test]
fn agent_turn_request_round_trips_selector_metadata_and_history() {
    let request = AgentTurnRequest {
        conversation_id: "conversation-contract".to_string(),
        project_path: "/repo".to_string(),
        prompt: "Continue from here".to_string(),
        history: vec![
            HistoryTurn::User(UserTurn::new("Previous question")),
            HistoryTurn::Assistant(AssistantTurn::new("Previous answer")),
        ],
        provider: Some("codex".to_string()),
        model: Some("gpt-codex".to_string()),
        reasoning_effort: Some("HIGH".to_string()),
        chat_mode: Some("agent".to_string()),
        metadata: BTreeMap::from([("caller".to_string(), json!("workspace"))]),
    };

    let encoded = serde_json::to_value(&request).expect("serialize request");
    assert_eq!(encoded["conversation_id"], "conversation-contract");
    assert_eq!(encoded["project_path"], "/repo");
    assert_eq!(encoded["prompt"], "Continue from here");
    assert_eq!(encoded["provider"], "codex");
    assert_eq!(encoded["model"], "gpt-codex");
    assert_eq!(encoded["reasoning_effort"], "HIGH");
    assert_eq!(encoded["chat_mode"], "agent");
    assert_eq!(encoded["metadata"]["caller"], "workspace");
    assert_eq!(encoded["history"][0]["role"], "user");
    assert_eq!(encoded["history"][0]["content"], "Previous question");
    assert_eq!(encoded["history"][1]["role"], "assistant");
    assert_eq!(encoded["history"][1]["content"], "Previous answer");

    let decoded: AgentTurnRequest = serde_json::from_value(encoded).expect("deserialize request");
    assert_eq!(decoded, request);
}

#[test]
fn request_user_input_answer_request_round_trips_resume_lifecycle_fields() {
    let request = AgentRequestUserInputAnswerRequest {
        form: None,
        conversation_id: "conversation-answer".to_string(),
        project_path: "/repo".to_string(),
        request_id: "request-1".to_string(),
        assistant_turn_id: "assistant-turn-1".to_string(),
        answers: BTreeMap::from([
            ("constraints".to_string(), "Keep scope narrow".to_string()),
            ("path_choice".to_string(), "Inline card".to_string()),
        ]),
        request_user_input: Some(json!({
            "request_id": "request-1",
            "status": "pending",
            "questions": [
                {
                    "id": "path_choice",
                    "header": "Path",
                    "question": "Which path should I take?",
                    "question_type": "MULTIPLE_CHOICE",
                    "options": [{"label": "Inline card"}],
                    "allow_other": true,
                    "is_secret": false
                }
            ]
        })),
        history: vec![
            HistoryTurn::User(UserTurn::new("Previous question")),
            HistoryTurn::Assistant(AssistantTurn::new("Previous answer")),
        ],
        provider: Some("codex".to_string()),
        model: Some("gpt-agent".to_string()),
        reasoning_effort: Some("HIGH".to_string()),
        chat_mode: Some("agent".to_string()),
        metadata: BTreeMap::from([("caller".to_string(), json!("workspace"))]),
    };

    let encoded = serde_json::to_value(&request).expect("serialize answer request");
    assert_eq!(encoded["conversation_id"], "conversation-answer");
    assert_eq!(encoded["project_path"], "/repo");
    assert_eq!(encoded["request_id"], "request-1");
    assert_eq!(encoded["assistant_turn_id"], "assistant-turn-1");
    assert_eq!(
        encoded["answers"],
        json!({"constraints": "Keep scope narrow", "path_choice": "Inline card"})
    );
    assert_eq!(encoded["request_user_input"]["status"], "pending");
    assert_eq!(encoded["history"][0]["role"], "user");
    assert_eq!(encoded["provider"], "codex");
    assert_eq!(encoded["model"], "gpt-agent");
    assert_eq!(encoded["reasoning_effort"], "HIGH");
    assert_eq!(encoded["chat_mode"], "agent");
    assert_eq!(encoded["metadata"]["caller"], "workspace");

    let decoded: AgentRequestUserInputAnswerRequest =
        serde_json::from_value(encoded).expect("deserialize answer request");
    assert_eq!(decoded, request);
}

#[test]
fn backends_and_utility_calls_reject_direct_api_providers() {
    for provider in [
        "openai",
        "anthropic",
        "gemini",
        "openrouter",
        "litellm",
        "openai_compatible",
    ] {
        let turn_err = RustLlmAgentTurnBackend::new()
            .run_turn(AgentTurnRequest {
                conversation_id: "conv".to_string(),
                project_path: ".".to_string(),
                prompt: "hello".to_string(),
                history: Vec::new(),
                provider: Some(provider.to_string()),
                model: Some("model".to_string()),
                reasoning_effort: None,
                chat_mode: None,
                metadata: BTreeMap::new(),
            })
            .expect_err("direct API chat turn must fail");
        assert!(
            turn_err.message.contains(provider),
            "{provider}: {turn_err:?}"
        );

        let utility_err = spark_agent_adapter::run_utility_call(&utility_call(provider, json!({})))
            .expect_err("direct API utility call must fail");
        assert!(utility_err.contains(provider), "{provider}: {utility_err}");
    }
}

#[test]
fn agent_turn_backend_starts_codex_workspace_chat_threads_as_durable() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let log_path = temp.path().join("rpc-log.jsonl");
    let _bin_guard = EnvVarGuard::set("SPARK_CODEX_APP_SERVER_BIN", fake_codex_app_server_bin());
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_MODE", "default");
    let _log_guard = EnvVarGuard::set("SPARK_FAKE_CODEX_APP_SERVER_LOG", log_path.as_os_str());
    let _runtime_guard = EnvVarGuard::set(
        "ATTRACTOR_CODEX_RUNTIME_ROOT",
        temp.path().join("codex-runtime"),
    );
    let backend = RustLlmAgentTurnBackend::new();

    let output = backend
        .run_turn(AgentTurnRequest {
            conversation_id: "conversation-chat".to_string(),
            project_path: temp.path().to_string_lossy().into_owned(),
            prompt: "hello".to_string(),
            history: Vec::new(),
            provider: Some("codex".to_string()),
            model: Some("gpt-codex-test".to_string()),
            reasoning_effort: None,
            chat_mode: Some("chat".to_string()),
            metadata: BTreeMap::new(),
        })
        .expect("codex chat output");

    assert_eq!(output.final_assistant_text.as_deref(), Some("Ack"));
    let messages = fs::read_to_string(&log_path)
        .expect("rpc log")
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("json"))
        .collect::<Vec<_>>();
    let thread_start = messages
        .iter()
        .find(|message| message["method"] == json!("thread/start"))
        .expect("thread/start payload");
    assert_eq!(thread_start["params"]["ephemeral"], json!(false));
}

fn utility_call(provider: &str, metadata: Value) -> spark_agent_adapter::UtilityCall {
    spark_agent_adapter::UtilityCall {
        provider: Some(provider.to_string()),
        model: Some("utility-model".to_string()),
        reasoning_effort: Some("low".to_string()),
        instructions: "Name the thread.".to_string(),
        input: "First message".to_string(),
        metadata: serde_json::from_value(metadata).expect("metadata"),
        timeout: Duration::from_secs(5),
    }
}

#[test]
fn utility_cli_commands_are_one_shot_without_tools_sessions_or_project() {
    let temp = tempfile::tempdir().expect("tempdir");
    let work_dir = temp.path().join("work");
    let output = work_dir.join("output.txt");
    let metadata = json!({"spark.execution.settings": {
        "model_settings": {"reasoning_summary": "concise", "service_tier": "fast"},
        "configuration": {"agents": {"native": {
            "claude_binary": "/opt/claude", "codex_binary": "/opt/codex",
            "codex_runtime_root": temp.path().join("codex-runtime"),
            "claude_config_dir": temp.path().join("claude-config")
        }}}
    }});
    let args = |command: &std::process::Command| {
        command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
    };

    let claude = spark_agent_adapter::utility_cli_command(
        &utility_call("claude-code", metadata.clone()),
        &work_dir,
        &output,
    )
    .expect("claude command");
    assert_eq!(claude.get_program(), "/opt/claude");
    assert_eq!(claude.get_current_dir(), Some(work_dir.as_path()));
    let claude_args = args(&claude);
    for expected in [
        &["-p"][..],
        &["--setting-sources", ""],
        &["--tools", ""],
        &["--strict-mcp-config"],
        &["--no-session-persistence"],
        &["--system-prompt", "Name the thread."],
        &["--model", "utility-model"],
        &["--effort", "low"],
        &["--settings", r#"{"fastMode":true}"#],
    ] {
        assert!(
            claude_args
                .windows(expected.len())
                .any(|window| window == expected),
            "{expected:?} in {claude_args:?}"
        );
    }
    assert!(!claude_args.iter().any(|arg| arg == "--resume"));
    assert!(claude
        .get_envs()
        .any(|(key, value)| key == "CLAUDE_CONFIG_DIR"
            && value == Some(temp.path().join("claude-config").as_os_str())));

    // Standard, the unset tier, sets Claude Code fast mode off and sends Codex no tier.
    let mut standard = metadata.clone();
    standard["spark.execution.settings"]["model_settings"]["service_tier"] = Value::Null;
    let claude_standard = spark_agent_adapter::utility_cli_command(
        &utility_call("claude-code", standard.clone()),
        &work_dir,
        &output,
    )
    .expect("standard claude command");
    assert!(args(&claude_standard)
        .windows(2)
        .any(|window| window == ["--settings", r#"{"fastMode":false}"#]));
    let codex_standard = spark_agent_adapter::utility_cli_command(
        &utility_call("codex", standard),
        &work_dir,
        &output,
    )
    .expect("standard codex command");
    assert!(!args(&codex_standard)
        .iter()
        .any(|arg| arg.starts_with("service_tier")));
    // An explicit Standard reaches Codex by its name for it.
    let mut explicit = metadata.clone();
    explicit["spark.execution.settings"]["model_settings"]["service_tier"] = json!("standard");
    let codex_explicit = spark_agent_adapter::utility_cli_command(
        &utility_call("codex", explicit),
        &work_dir,
        &output,
    )
    .expect("explicit standard codex command");
    assert!(args(&codex_explicit)
        .windows(2)
        .any(|window| window == ["-c", "service_tier=\"default\""]));

    let codex = spark_agent_adapter::utility_cli_command(
        &utility_call("codex", metadata),
        &work_dir,
        &output,
    )
    .expect("codex command");
    assert_eq!(codex.get_program(), "/opt/codex");
    assert_eq!(codex.get_current_dir(), Some(work_dir.as_path()));
    for command in [&claude, &codex] {
        for key in ["SPARK_RUN_ID", "SPARK_MISSION_ID"] {
            assert!(
                command
                    .get_envs()
                    .any(|(name, value)| name == key && value == Some(std::ffi::OsStr::new(""))),
                "{key}"
            );
        }
    }
    let codex_args = args(&codex);
    for expected in [
        &[
            "exec",
            "--ephemeral",
            "--sandbox",
            "read-only",
            "--skip-git-repo-check",
        ][..],
        &["-C", work_dir.to_str().unwrap()],
        &["-o", output.to_str().unwrap()],
        &["-c", "developer_instructions=\"Name the thread.\""],
        &["-m", "utility-model"],
        &["-c", "model_reasoning_effort=\"low\""],
        &["-c", "model_reasoning_summary=\"concise\""],
        &["-c", "service_tier=\"fast\""],
    ] {
        assert!(
            codex_args
                .windows(expected.len())
                .any(|window| window == expected),
            "{expected:?} in {codex_args:?}"
        );
    }
    assert_eq!(codex_args.last().map(String::as_str), Some("-"));
}

#[cfg(unix)]
#[test]
fn utility_cli_call_runs_outside_the_project_and_surfaces_timeouts_and_failures() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().expect("tempdir");
    let script = |name: &str, body: &str| {
        let path = temp.path().join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("script");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod");
        path
    };
    let call = |binary: &Path, timeout: Duration| {
        let mut call = utility_call(
            "claude-code",
            json!({"spark.execution.settings": {"configuration": {"agents": {"native": {"claude_binary": binary}}}}}),
        );
        call.timeout = timeout;
        call
    };

    let echo = script(
        "echo.sh",
        "read line; printf '%s from %s\\n' \"$line\" \"$(pwd)\"",
    );
    let text = spark_agent_adapter::run_utility_call(&call(&echo, Duration::from_secs(5)))
        .expect("utility text");
    let cwd = text
        .strip_prefix("First message from ")
        .expect("echoed input");
    assert!(!Path::new(cwd).exists(), "work directory is removed: {cwd}");
    assert_ne!(Path::new(cwd), std::env::current_dir().unwrap());

    let failing = script("fail.sh", "echo 'not logged in' >&2; exit 3");
    let error = spark_agent_adapter::run_utility_call(&call(&failing, Duration::from_secs(5)))
        .expect_err("failure");
    assert!(error.contains("not logged in"), "{error}");

    let slow = script("slow.sh", "sleep 5");
    let started = Instant::now();
    let error = spark_agent_adapter::run_utility_call(&call(&slow, Duration::from_millis(200)))
        .expect_err("timeout");
    assert!(error.contains("timed out"), "{error}");
    assert!(started.elapsed() < Duration::from_secs(3));

    let silent = script("silent.sh", "exit 0");
    let error = spark_agent_adapter::run_utility_call(&call(&silent, Duration::from_secs(5)))
        .expect_err("empty output");
    assert!(error.contains("no text"), "{error}");
}

/// A utility call through a shim, as npm installs Claude Code and Codex, that
/// starts the agent and outlives the call's timeout: the timeout stops the
/// agent too before the call returns and removes its directory. The agent is
/// this test binary, run again in that role.
#[test]
fn utility_cli_timeout_stops_the_agent_a_shim_started() {
    const AGENT_DIR: &str = "SPARK_UTILITY_SHIM_AGENT_DIR";
    const TEST: &str = "llm_backend_contracts::utility_cli_timeout_stops_the_agent_a_shim_started";
    if let Some(dir) = std::env::var_os(AGENT_DIR) {
        let dir = Path::new(&dir);
        let started = format!(
            "{}\n{}",
            std::process::id(),
            std::env::current_dir().unwrap().display()
        );
        fs::write(dir.join("agent.tmp"), started).unwrap();
        fs::rename(dir.join("agent.tmp"), dir.join("agent")).unwrap();
        thread::sleep(Duration::from_secs(60));
        return;
    }
    let temp = tempfile::tempdir().expect("tempdir");
    let exe = std::env::current_exe().unwrap();
    #[cfg(windows)]
    let shim = {
        let shim = temp.path().join("claude.cmd");
        let body = format!(
            "@set \"{AGENT_DIR}={}\"\r\n@\"{}\" --exact {TEST}\r\n",
            temp.path().display(),
            exe.display()
        );
        fs::write(&shim, body).expect("shim");
        shim
    };
    #[cfg(not(windows))]
    let shim = {
        use std::os::unix::fs::PermissionsExt;
        let shim = temp.path().join("claude");
        let body = format!(
            "#!/bin/sh\n{AGENT_DIR}='{}' '{}' --exact {TEST} & wait\n",
            temp.path().display(),
            exe.display()
        );
        fs::write(&shim, body).expect("shim");
        fs::set_permissions(&shim, fs::Permissions::from_mode(0o755)).expect("chmod");
        shim
    };
    let mut call = utility_call(
        "claude-code",
        json!({"spark.execution.settings": {"configuration": {"agents": {"native": {"claude_binary": shim}}}}}),
    );
    call.timeout = Duration::from_secs(5);

    let error = spark_agent_adapter::run_utility_call(&call).expect_err("timeout");

    assert!(error.contains("timed out"), "{error}");
    let agent = fs::read_to_string(temp.path().join("agent")).expect("the shim started the agent");
    let (pid, work_dir) = agent.split_once('\n').unwrap();
    assert!(
        !super::spark_exit_contracts::running(pid.parse().unwrap()),
        "the agent outlived the timeout"
    );
    assert!(!Path::new(work_dir).exists(), "{work_dir} is removed");
}
