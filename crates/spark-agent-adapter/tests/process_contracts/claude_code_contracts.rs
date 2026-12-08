use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use serde_json::json;
use spark_agent_adapter::claude_code::auth::{
    ClaudeCodeConnection, ClaudeCodeConnectionStatus, AUTH_REQUIRED_MESSAGE,
};
use spark_agent_adapter::{
    list_available_claude_code_models, AgentAttachment, AgentTurnBackend, AgentTurnEventSink,
    AgentTurnRequest, ClaudeCodeBackend, ClaudeCodeModelMetadata, CodergenBackend,
    CodergenBackendRequest, CodergenBackendResponse, CodergenError, CodergenRuntimeMode,
    HistoryTurn, RustLlmAgentTurnBackend, RustLlmCodergenBackend, UserTurn,
    AGENT_ATTACHMENTS_METADATA_KEY, AGENT_INSTRUCTIONS_METADATA_KEY,
};
use spark_common::events::{TurnStreamChannel, TurnStreamEvent, TurnStreamEventKind};

use super::test_support::ENV_LOCK;

struct EnvVarGuard {
    key: &'static str,
    previous: Option<String>,
}

#[test]
fn claude_code_chat_dispatch_resumes_then_retries_once_fresh() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let log_path = temp.path().join("claude-args.log");
    let _bin_guard = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "resume-failure");
    let _log_guard = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_LOG", log_path.as_os_str());
    let mut request = agent_request(temp.path());
    request.metadata.insert(
        "spark.runtime.claude_code.session_id".to_string(),
        json!("sess-dead"),
    );

    let output = RustLlmAgentTurnBackend::new()
        .run_turn(request)
        .expect("fresh retry succeeds");

    assert_eq!(
        output.app_thread_id.as_deref(),
        Some("sess-fake-claude-fresh")
    );
    assert_eq!(
        output
            .thread_resume_failure
            .as_ref()
            .and_then(|failure| failure.error_code.as_deref()),
        Some("thread_resume_failure")
    );
    let log = std::fs::read_to_string(log_path).expect("args log");
    assert_eq!(log.matches("-- invocation --").count(), 2);
    assert_eq!(log.matches("--resume").count(), 1);
    assert!(log.contains("sess-dead"));
}

#[test]
fn claude_code_lazy_history_loader_runs_only_on_resume_fallback_and_supplies_earlier_attachments() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let earlier_file = temp.path().join("earlier-notes.txt");
    std::fs::write(&earlier_file, "earlier context").expect("write attachment");
    let _bin_guard = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());

    // 1. Successful resume never invokes the lazy history loader.
    let _ok_mode = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "success");
    let ok_calls = Arc::new(AtomicUsize::new(0));
    let ok_counter = Arc::clone(&ok_calls);
    let mut ok_request = agent_request(temp.path());
    ok_request.metadata.insert(
        "spark.runtime.claude_code.session_id".to_string(),
        json!("sess-live"),
    );
    let ok_output = RustLlmAgentTurnBackend::new()
        .run_turn_with_event_sink_and_history_loader(
            ok_request,
            None,
            Some(Arc::new(move || {
                ok_counter.fetch_add(1, Ordering::SeqCst);
                Ok(Vec::new())
            })),
        )
        .expect("resumed turn succeeds");
    assert!(ok_output.thread_resume_failure.is_none());
    assert_eq!(
        ok_calls.load(Ordering::SeqCst),
        0,
        "successful --resume must not call lazy history loader"
    );

    // 2. Rejected --resume falls back to a fresh session in the same call,
    //    invoking the lazy loader once and forwarding earlier attachment
    //    references into the fresh session's prompt.
    drop(_ok_mode);
    let _fail_mode = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "resume-failure");
    let fallback_calls = Arc::new(AtomicUsize::new(0));
    let fallback_counter = Arc::clone(&fallback_calls);
    let attachment = AgentAttachment {
        id: "att-earlier".to_string(),
        filename: "earlier-notes.txt".to_string(),
        media_type: "text/plain".to_string(),
        size_bytes: 15,
        path: earlier_file.to_string_lossy().into_owned(),
    };
    let mut fail_request = agent_request(temp.path());
    fail_request.metadata.insert(
        "spark.runtime.claude_code.session_id".to_string(),
        json!("sess-dead"),
    );
    let fail_output = RustLlmAgentTurnBackend::new()
        .run_turn_with_event_sink_and_history_loader(
            fail_request,
            None,
            Some(Arc::new(move || {
                fallback_counter.fetch_add(1, Ordering::SeqCst);
                let mut turn = UserTurn::new("Earlier question");
                turn.attachments.push(attachment.clone());
                Ok(vec![HistoryTurn::User(turn)])
            })),
        )
        .expect("fresh fallback succeeds");
    assert_eq!(
        fail_output
            .thread_resume_failure
            .as_ref()
            .and_then(|failure| failure.error_code.as_deref()),
        Some("thread_resume_failure")
    );
    assert_eq!(
        fallback_calls.load(Ordering::SeqCst),
        1,
        "fresh fallback must invoke lazy history loader once"
    );
    assert!(
        fail_output
            .raw_log_lines
            .iter()
            .any(|line| line.direction == "stdin" && line.line.contains("earlier-notes.txt")),
        "fresh fallback prompt must include earlier attachment reference from lazy history: {:?}",
        fail_output.raw_log_lines
    );
}

#[test]
fn claude_code_pins_instructions_on_every_spawn_as_a_system_prompt_file() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let log_path = temp.path().join("claude-args.log");
    let _bin_guard = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "resume-failure");
    let _log_guard = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_LOG", log_path.as_os_str());
    let mut request = agent_request(temp.path());
    request.metadata.insert(
        "spark.runtime.claude_code.session_id".to_string(),
        json!("sess-dead"),
    );
    request.metadata.insert(
        AGENT_INSTRUCTIONS_METADATA_KEY.to_string(),
        json!("Mission frame: pinned."),
    );

    RustLlmAgentTurnBackend::new()
        .run_turn(request)
        .expect("fresh retry succeeds");

    // Both the resumed spawn and the fresh retry carry the file.
    let log = std::fs::read_to_string(log_path).expect("args log");
    assert_eq!(log.matches("-- invocation --").count(), 2);
    assert_eq!(log.matches("--append-system-prompt-file").count(), 2);
    assert_eq!(
        log.matches("APPEND_SYSTEM_PROMPT=Mission frame: pinned.")
            .count(),
        2
    );
}

#[test]
fn claude_code_rebuilds_the_system_prompt_on_fresh_and_resumed_spawns() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let log_path = temp.path().join("claude-args.log");
    let _bin_guard = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "resume-failure");
    let _log_guard = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_LOG", log_path.as_os_str());
    let mut request = agent_request(temp.path());
    request.metadata.insert(
        "spark.runtime.claude_code.session_id".to_string(),
        json!("sess-dead"),
    );

    RustLlmAgentTurnBackend::new()
        .run_turn(request)
        .expect("fresh retry succeeds");

    let invocations = logged_invocations(&log_path);
    assert_eq!(invocations.len(), 2);
    assert_eq!(
        arg_after(&invocations[0], "--resume").as_deref(),
        Some("sess-dead")
    );
    assert_eq!(arg_after(&invocations[1], "--resume"), None);
    for args in &invocations {
        assert_eq!(
            arg_after(args, "--system-prompt-snapshot").as_deref(),
            Some("off")
        );
    }
}

impl EnvVarGuard {
    fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
        let previous = std::env::var(key).ok();
        std::env::set_var(key, value);
        Self { key, previous }
    }

    fn remove(key: &'static str) -> Self {
        let previous = std::env::var(key).ok();
        std::env::remove_var(key);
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

fn fake_claude_code_bin() -> &'static str {
    env!("CARGO_BIN_EXE_spark-agent-fake-claude-code")
}

fn agent_request(project_path: &std::path::Path) -> AgentTurnRequest {
    AgentTurnRequest {
        conversation_id: "run-1:implement".to_string(),
        project_path: project_path.to_string_lossy().to_string(),
        prompt: "Prepare the change.".to_string(),
        history: Vec::new(),
        provider: Some("claude-code".to_string()),
        model: Some("claude-opus-4-8".to_string()),
        reasoning_effort: None,
        chat_mode: None,
        metadata: BTreeMap::new(),
    }
}

#[test]
fn claude_code_backend_maps_stream_json_to_turn_events_and_final_text() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let log_path = temp.path().join("claude-args.log");
    let _bin_guard = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "default");
    let _log_guard = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_LOG", log_path.as_os_str());

    let output = ClaudeCodeBackend::new()
        .run_agent_turn(agent_request(temp.path()))
        .expect("turn");

    assert_eq!(output.final_assistant_text.as_deref(), Some("All set."));
    assert_eq!(output.app_thread_id.as_deref(), Some("sess-fake-claude-1"));
    let app_turn_id = output.app_turn_id.as_deref().expect("app turn id");
    assert!(uuid::Uuid::parse_str(app_turn_id).is_ok());
    assert!(output
        .events
        .iter()
        .all(|event| { event.source.app_turn_id.as_deref() == Some(app_turn_id) }));
    let kinds = output
        .events
        .iter()
        .map(|event| event.kind.as_str().to_string())
        .collect::<Vec<_>>();
    assert_eq!(
        kinds,
        vec![
            "system_init",
            "content_delta",
            "content_completed",
            "content_delta",
            "content_completed",
            "tool_call_started",
            "tool_call_completed",
            "content_delta",
            "content_completed",
            "tool_call_started",
            "tool_call_completed",
            "content_delta",
            "content_completed",
            "content_completed",
            "token_usage_updated",
            "turn_completed",
        ],
    );
    let content_events = output
        .events
        .iter()
        .filter(|event| event.kind == TurnStreamEventKind::ContentCompleted)
        .collect::<Vec<_>>();
    assert_eq!(
        content_events
            .iter()
            .map(|event| event.source.item_id.as_deref())
            .collect::<Vec<_>>(),
        vec![
            Some("block-1"),
            Some("block-2"),
            Some("block-3"),
            Some("block-4"),
            Some("block-4")
        ]
    );
    assert_eq!(
        content_events.last().unwrap().phase.as_deref(),
        Some("final_answer")
    );
    assert_eq!(
        content_events.last().unwrap().content_delta.as_deref(),
        Some("All set.")
    );
    let deltas = output
        .events
        .iter()
        .filter(|event| event.kind == TurnStreamEventKind::ContentDelta)
        .collect::<Vec<_>>();
    for (delta, completed) in deltas.iter().zip(&content_events) {
        assert_eq!(delta.source.item_id, completed.source.item_id);
    }
    assert_eq!(deltas.len(), 4);
    assert_eq!(
        deltas.last().unwrap().source.item_id,
        content_events.last().unwrap().source.item_id
    );
    let tool_started = output
        .events
        .iter()
        .find(|event| event.kind == TurnStreamEventKind::ToolCallStarted)
        .expect("tool call event");
    assert_eq!(
        tool_started.tool_call.as_ref().unwrap()["name"],
        json!("Bash")
    );
    assert_eq!(
        output.token_usage.as_ref().unwrap()["input_tokens"],
        json!(12)
    );

    // The CLI was invoked headless with stream-json output and the model flag.
    let args = std::fs::read_to_string(&log_path).expect("args log");
    for expected in [
        "-p",
        "stream-json",
        "--include-partial-messages",
        "--verbose",
        "--thinking-display\nsummarized\n",
        "--permission-mode",
        "--model",
        // No tier was chosen, so fast mode is off whatever the user's settings say.
        "--settings\n{\"fastMode\":false}\n",
        // Background tasks hold the turn open instead of being disabled.
        "CLAUDE_CODE_DISABLE_BACKGROUND_TASKS=\n",
        "BASH_MAX_TIMEOUT_MS=3600000",
        "CLAUDE_CODE_AUTO_COMPACT_WINDOW=300000",
        // Spark's agents don't use Claude Code's auto-memory.
        "CLAUDE_CODE_DISABLE_AUTO_MEMORY=1\n",
    ] {
        assert!(args.contains(expected), "missing {expected} in: {args}");
    }
    // No effort was requested, so the CLI keeps its own default.
    assert!(!args.contains("--effort"), "unexpected --effort in: {args}");
    // Spark's own binaries, the spark CLI among them, come first on the agent's PATH.
    let spark_bin_dir = std::env::current_exe()
        .expect("current exe")
        .parent()
        .expect("current exe parent")
        .canonicalize()
        .expect("canonical exe dir");
    assert!(
        args.contains(&format!("PATH_FIRST={}", spark_bin_dir.display())),
        "spark binaries not first on PATH in: {args}"
    );
}

#[test]
fn claude_code_backend_passes_the_requested_effort_to_the_cli() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let log_path = temp.path().join("claude-args.log");
    let _bin_guard = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "default");
    let _log_guard = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_LOG", log_path.as_os_str());
    let mut request = agent_request(temp.path());
    request.reasoning_effort = Some("high".to_string());

    ClaudeCodeBackend::new()
        .run_agent_turn(request)
        .expect("turn");

    let args = std::fs::read_to_string(&log_path).expect("args log");
    assert!(
        args.contains("--effort\nhigh\n"),
        "missing --effort high in: {args}"
    );
}

#[test]
fn claude_code_backend_maps_the_service_tier_to_fast_mode() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let log_path = temp.path().join("claude-args.log");
    let _bin_guard = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "default");
    let _log_guard = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_LOG", log_path.as_os_str());
    let mut request = agent_request(temp.path());
    request.metadata.insert(
        "spark.execution.reasoning".to_string(),
        json!({"service_tier": "fast"}),
    );

    ClaudeCodeBackend::new()
        .run_agent_turn(request.clone())
        .expect("turn");

    let args = std::fs::read_to_string(&log_path).expect("args log");
    assert!(
        args.contains("--settings\n{\"fastMode\":true}\n"),
        "missing fast mode in: {args}"
    );
    // Claude Code has no other tier; the turn refuses rather than run at another.
    std::fs::remove_file(&log_path).expect("clear log");
    request.metadata.insert(
        "spark.execution.reasoning".to_string(),
        json!({"service_tier": "ultrafast"}),
    );
    let error = ClaudeCodeBackend::new()
        .run_agent_turn(request)
        .expect_err("unsupported tier");
    assert!(error.message.contains("ultrafast"), "{}", error.message);
    assert!(!log_path.exists(), "the CLI must not start");
}

#[test]
fn claude_code_tool_calls_emit_canonical_payloads_through_completion() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let _bin_guard = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "tool-payloads");

    let output = ClaudeCodeBackend::new()
        .run_agent_turn(agent_request(temp.path()))
        .expect("turn");
    let payload = |kind, id| {
        output
            .events
            .iter()
            .find(|event| {
                event.kind == kind
                    && event
                        .tool_call
                        .as_ref()
                        .and_then(|call| call["id"].as_str())
                        == Some(id)
            })
            .and_then(|event| event.tool_call.as_ref())
            .expect("tool payload")
    };

    let described = payload(TurnStreamEventKind::ToolCallStarted, "toolu_bash_described");
    assert_eq!(described["kind"], "command_execution");
    assert_eq!(described["command"], "cargo test");
    assert_eq!(described["title"], "Run the tests");
    let completed = payload(
        TurnStreamEventKind::ToolCallCompleted,
        "toolu_bash_described",
    );
    assert_eq!(completed["kind"], described["kind"]);
    assert_eq!(completed["command"], described["command"]);
    assert_eq!(completed["title"], described["title"]);
    assert_eq!(completed["output"], "tests passed");
    assert_eq!(completed["is_error"], false);

    assert_eq!(
        payload(TurnStreamEventKind::ToolCallStarted, "toolu_bash_plain")["title"],
        "printf first"
    );
    for kind in [
        TurnStreamEventKind::ToolCallStarted,
        TurnStreamEventKind::ToolCallCompleted,
    ] {
        assert_eq!(
            payload(kind, "toolu_read")["file_paths"],
            json!(["/tmp/example.rs"])
        );
    }
    let unknown = payload(TurnStreamEventKind::ToolCallCompleted, "toolu_unknown");
    assert_eq!(unknown["kind"], "dynamic_tool");
    assert_eq!(unknown["title"], "McpWidget");
    assert_eq!(unknown["output"], "done");
}

#[test]
fn claude_code_file_edits_carry_their_diffs_from_the_structured_result_or_the_input() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let _bin_guard = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "file-edits");

    let output = ClaudeCodeBackend::new()
        .run_agent_turn(agent_request(temp.path()))
        .expect("turn");
    let ended = |id: &str| {
        output
            .events
            .iter()
            .filter(|event| event.kind != TurnStreamEventKind::ToolCallStarted)
            .find_map(|event| {
                let call = event.tool_call.as_ref()?;
                (call["id"] == id).then(|| (event.kind.clone(), call.clone()))
            })
            .expect("tool result")
    };
    let changes = |id: &str| ended(id).1["file_changes"].clone();

    for event in &output.events {
        if event.kind == TurnStreamEventKind::ToolCallStarted {
            assert_eq!(event.tool_call.as_ref().unwrap()["kind"], "file_change");
        }
    }
    // The CLI's hunks, under the path it reports, as given; old text replaced is an update.
    assert_eq!(
        changes("toolu_patch"),
        json!([{"path": "/p/real.rs", "kind": "update",
            "diff": "@@ -1,3 +1,3 @@\n a\n-b\n+B\n c\n@@ -9,1 +9,1 @@\n--- x\n+++ y\n"}])
    );
    // Without one, the input's strings line by line; a missing final newline changes nothing.
    assert_eq!(
        changes("toolu_edit"),
        json!([{"path": "/p/a.rs", "kind": "update", "diff": "@@\n-b\n+B\n c\n"}])
    );
    // Without old text the edit may have created the file: no operation.
    assert_eq!(
        changes("toolu_edit_empty"),
        json!([{"path": "/p/b.rs", "diff": "@@\n+x\n"}])
    );
    assert_eq!(
        changes("toolu_create"),
        json!([{"path": "/p/new.rs", "kind": "add", "diff": "+one\n+two\n"}])
    );
    assert_eq!(
        changes("toolu_overwrite"),
        json!([{"path": "/p/a.rs", "kind": "update", "diff": "@@ -1,1 +1,1 @@\n-old\n+new\n"}])
    );
    let (_, multi) = ended("toolu_multi");
    assert_eq!(
        multi["file_changes"],
        json!([
            {"path": "/p/a.rs", "kind": "update", "diff": "@@\n-a\n+A\n"},
            {"path": "/p/a.rs", "kind": "update", "diff": "@@\n-c\n+C\n"},
        ])
    );
    assert!(multi.get("file_paths").is_none(), "{multi}");
    let (kind, failed) = ended("toolu_failed");
    assert_eq!(kind, TurnStreamEventKind::ToolCallFailed);
    assert!(failed.get("file_changes").is_none(), "{failed}");
    assert_eq!(
        changes("toolu_pair_1"),
        json!([{"path": "/p/a.rs", "kind": "update", "diff": "@@\n-p\n+P\n"}])
    );
    assert_eq!(
        changes("toolu_pair_2"),
        json!([{"path": "/p/a.rs", "kind": "update", "diff": "@@\n-q\n+Q\n"}])
    );
}

#[test]
fn claude_code_multi_block_completions_consume_partial_ids_in_order() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let _bin_guard = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "multi-block");

    let output = ClaudeCodeBackend::new()
        .run_agent_turn(agent_request(temp.path()))
        .expect("turn");
    let ids = output
        .events
        .iter()
        .filter(|event| {
            matches!(
                event.kind,
                TurnStreamEventKind::ContentDelta | TurnStreamEventKind::ContentCompleted
            )
        })
        .map(|event| event.source.item_id.as_deref())
        .collect::<Vec<_>>();
    assert_eq!(
        ids,
        vec![
            Some("block-1"),
            Some("block-2"),
            Some("block-1"),
            Some("block-2"),
            Some("block-2")
        ]
    );
}

#[test]
fn claude_code_completions_mint_ids_without_partial_events() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let _bin_guard = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "no-partials");

    let output = ClaudeCodeBackend::new()
        .run_agent_turn(agent_request(temp.path()))
        .expect("turn");
    assert!(output
        .events
        .iter()
        .all(|event| event.kind != TurnStreamEventKind::ContentDelta));
    let ids = output
        .events
        .iter()
        .filter(|event| event.kind == TurnStreamEventKind::ContentCompleted)
        .map(|event| event.source.item_id.as_deref())
        .collect::<Vec<_>>();
    assert_eq!(
        ids,
        vec![
            Some("block-1"),
            Some("block-2"),
            Some("block-3"),
            Some("block-4"),
            Some("block-4")
        ]
    );
}

#[test]
fn claude_code_result_only_and_empty_result_contracts() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let _bin_guard = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());

    let result_mode = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "result-only");
    let output = ClaudeCodeBackend::new()
        .run_agent_turn(agent_request(temp.path()))
        .expect("result-only turn");
    let final_event = output
        .events
        .iter()
        .find(|event| event.phase.as_deref() == Some("final_answer"))
        .expect("final answer event");
    assert_eq!(final_event.source.item_id.as_deref(), Some("block-1"));
    assert_eq!(
        final_event.content_delta.as_deref(),
        Some("Result without blocks.")
    );
    drop(result_mode);

    let _empty_mode = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "empty-result");
    let output = ClaudeCodeBackend::new()
        .run_agent_turn(agent_request(temp.path()))
        .expect("empty-result turn");
    assert!(output
        .events
        .iter()
        .all(|event| event.phase.as_deref() != Some("final_answer")));
    assert_eq!(output.final_assistant_text, None);
}

#[test]
fn claude_code_usage_is_the_per_model_delta_of_cumulative_model_usage() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let _bin_guard = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "default");

    let fresh = ClaudeCodeBackend::new()
        .run_agent_turn(agent_request(temp.path()))
        .expect("fresh turn");
    let usage = fresh.token_usage.expect("fresh usage");
    assert_eq!(usage["input_tokens"], json!(12));
    assert_eq!(usage["cached_input_tokens"], json!(5));
    assert_eq!(usage["output_tokens"], json!(34));
    assert_eq!(
        usage["by_model"]["claude-opus-4-8"],
        json!({"input_tokens": 10, "cached_input_tokens": 5, "cache_creation_input_tokens": 2,
            "output_tokens": 30, "total_tokens": 40, "cost_usd": 0.5})
    );
    assert_eq!(
        usage["by_model"]["claude-haiku-4-5"]["input_tokens"],
        json!(2)
    );
    assert_eq!(fresh.token_usage_breakdown.as_ref(), Some(&usage));

    let mut resumed_request = agent_request(temp.path());
    resumed_request.metadata.insert(
        "spark.runtime.claude_code.session_id".to_string(),
        json!(fresh.app_thread_id.expect("session id")),
    );
    resumed_request.metadata.insert(
        "spark.runtime.claude_code.model_usage".to_string(),
        usage["model_usage"].clone(),
    );
    let resumed = ClaudeCodeBackend::new()
        .run_agent_turn(resumed_request)
        .expect("resumed turn")
        .token_usage
        .expect("resumed usage");
    assert_eq!(
        resumed["by_model"],
        json!({"claude-opus-4-8": {"input_tokens": 101, "cached_input_tokens": 100,
            "cache_creation_input_tokens": 0, "output_tokens": 10, "total_tokens": 111,
            "cost_usd": 0.25}})
    );
    assert_eq!(resumed["input_tokens"], json!(101));
    assert_eq!(resumed["cost_usd"], json!(0.25));
}

#[test]
fn claude_code_codergen_streams_prefix_and_reports_completed_event_with_usage() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let _bin_guard = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "default");

    let mut backend = RustLlmCodergenBackend::new();
    let streamed = Arc::new(Mutex::new(Vec::new()));
    let sink_events = Arc::clone(&streamed);
    let capture_path = temp.path().join("initial-context.txt");
    let request = CodergenBackendRequest {
        node_id: "implement".to_string(),
        prompt: "Prepare the change.".to_string(),
        provider: "claude-code".to_string(),
        model: Some("claude-opus-4-8".to_string()),
        runtime_mode: CodergenRuntimeMode::agent(),
        project_path: Some(temp.path().to_path_buf()),
        metadata: BTreeMap::from([(
            "spark.runtime.initial_context_path".to_string(),
            json!(capture_path.to_string_lossy().to_string()),
        )]),
        ..CodergenBackendRequest::default()
    };
    let output = backend
        .run_with_event_sink(
            request,
            Some(Arc::new(move |event| {
                sink_events.lock().expect("sink lock").push(event);
            })),
        )
        .expect("codergen output");

    assert_eq!(
        output.response,
        CodergenBackendResponse::Text("All set.".to_string())
    );
    let usage = output.usage.expect("usage mapped");
    assert_eq!(usage.input_tokens, 12);
    assert_eq!(usage.output_tokens, 34);
    assert_eq!(usage.cache_read_tokens, Some(5));

    assert!(output.events.iter().all(|event| matches!(
        event,
        spark_agent_adapter::CodergenStreamEvent::TurnEvent(_)
            | spark_agent_adapter::CodergenStreamEvent::RequestCompleted { .. }
    )));
    match output.events.last().expect("terminal event") {
        spark_agent_adapter::CodergenStreamEvent::RequestCompleted {
            provider,
            token_usage,
            ..
        } => {
            assert_eq!(provider, "claude-code");
            assert_eq!(
                token_usage.as_ref().expect("token_usage")["output_tokens"],
                json!(34)
            );
        }
        other => panic!("expected RequestCompleted, got {other:?}"),
    }
    assert_eq!(
        std::fs::read_to_string(&capture_path).expect("initial context"),
        "Prepare the change."
    );
    assert_eq!(
        std::fs::read_to_string(capture_path.with_extension("kind")).expect("initial context kind"),
        "claude_code_turn_input"
    );

    // Live prefix contract: the sink saw exactly the leading events of the
    // returned batch, in order.
    let streamed = streamed.lock().expect("streamed lock");
    assert!(!streamed.is_empty());
    assert_eq!(streamed.len(), output.events.len() - 1);
    for (streamed_event, batch_event) in streamed.iter().zip(output.events.iter()) {
        assert_eq!(streamed_event, batch_event);
    }
}

#[test]
fn codergen_rejects_an_unrepresentable_timeout_before_starting_the_agent() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let log_path = temp.path().join("claude-args.log");
    let _bin_guard = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let _log_guard = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_LOG", log_path.as_os_str());
    for seconds in [1e100, f64::INFINITY, f64::NAN, -1.0, 0.0] {
        let error = RustLlmCodergenBackend::new()
            .run(CodergenBackendRequest {
                node_id: "implement".to_string(),
                prompt: "Prepare the change.".to_string(),
                provider: "claude-code".to_string(),
                runtime_mode: CodergenRuntimeMode::agent(),
                project_path: Some(temp.path().to_path_buf()),
                timeout_seconds: Some(seconds),
                ..CodergenBackendRequest::default()
            })
            .expect_err("invalid timeout");
        assert!(
            error.to_string().contains("invalid node timeout"),
            "{error}"
        );
    }
    assert!(!log_path.exists(), "the agent must not start");
}

#[test]
fn claude_code_model_discovery_queries_catalog_over_stdio_and_maps_default_to_blank() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let log_path = temp.path().join("claude-args.log");
    let _bin_guard = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let _log_guard = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_LOG", log_path.as_os_str());

    let models = list_available_claude_code_models().expect("model catalog");

    assert_eq!(
        models,
        vec![
            ClaudeCodeModelMetadata {
                id: String::new(),
                display: "Default (recommended)".to_string(),
                supported_efforts: vec![],
                supported_service_tiers: vec![],
            },
            ClaudeCodeModelMetadata {
                id: "claude-fable-5[1m]".to_string(),
                display: "Fable".to_string(),
                supported_efforts: vec!["low".to_string(), "high".to_string()],
                supported_service_tiers: vec!["fast".to_string()],
            },
            ClaudeCodeModelMetadata {
                id: "sonnet".to_string(),
                display: "Sonnet".to_string(),
                supported_efforts: vec![],
                supported_service_tiers: vec![],
            },
        ],
    );
    let args = std::fs::read_to_string(&log_path).expect("args log");
    for expected in ["-p", "--input-format", "stream-json"] {
        assert!(args.contains(expected), "missing {expected} in: {args}");
    }
}

/// Opt-in smoke against the real Claude Code CLI and its login. Run with:
/// `cargo test -p spark-agent-adapter --test process_contracts real_claude_code -- --ignored`
#[test]
#[ignore = "requires an installed, logged-in claude CLI; consumes real usage"]
fn real_claude_code_cli_completes_a_text_only_turn() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let _mode_guard = EnvVarGuard::set("SPARK_CLAUDE_CODE_PERMISSION_MODE", "default");

    let mut request = agent_request(temp.path());
    request.model = None; // user's default model
    request.prompt =
        "Reply with exactly the text SPARK_SMOKE_OK and nothing else. Do not use any tools."
            .to_string();
    let output = ClaudeCodeBackend::new()
        .run_agent_turn(request)
        .expect("real claude turn");

    let text = output.final_assistant_text.expect("assistant text");
    assert!(
        text.contains("SPARK_SMOKE_OK"),
        "unexpected assistant text: {text}"
    );
    assert!(output.token_usage.is_some(), "usage payload missing");
    assert!(output.app_thread_id.is_some(), "session id missing");
}

/// Opt-in smoke: verifies the undocumented `list_models` control request
/// still answers on the installed CLI. Run with the same command as above.
#[test]
#[ignore = "requires an installed, logged-in claude CLI"]
fn real_claude_code_cli_lists_models_over_control_protocol() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let models = list_available_claude_code_models().expect("real model catalog");
    assert!(!models.is_empty(), "empty model catalog from real CLI");
}

/// Opt-in smoke: a background Bash task holds a real chat turn open until its
/// follow-up result, and Stop while only that task runs ends the turn.
#[test]
#[ignore = "requires an installed, logged-in claude CLI; consumes real usage"]
fn real_claude_code_background_task_holds_the_turn_and_stop_ends_it() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let prompt = "Use the Bash tool with run_in_background set to true to run `sleep 20 && echo BUILD_DONE`. \
        Then reply STARTED and end your turn without waiting. When the background task completes, reply FINISHED.";
    let request = |prompt: &str| {
        let mut request = agent_request(temp.path());
        request.model = Some("haiku".to_string());
        request.prompt = prompt.to_string();
        request
    };

    let started = std::time::Instant::now();
    let output = ClaudeCodeBackend::new()
        .run_agent_turn(request(prompt))
        .expect("background turn");
    let text = output.final_assistant_text.unwrap_or_default();
    assert!(text.contains("FINISHED"), "unexpected final text: {text}");
    assert!(started.elapsed() >= std::time::Duration::from_secs(20));

    let stop_request = request(prompt);
    let (path, id) = (
        stop_request.project_path.clone(),
        stop_request.conversation_id.clone(),
    );
    let stopped = std::sync::atomic::AtomicBool::new(false);
    let started = std::time::Instant::now();
    let output = ClaudeCodeBackend::new()
        .run_agent_turn_with_event_sink(
            stop_request,
            Some(Arc::new(move |event| {
                if event.kind == TurnStreamEventKind::TokenUsageUpdated
                    && !stopped.swap(true, std::sync::atomic::Ordering::SeqCst)
                {
                    assert!(ClaudeCodeBackend::new().interrupt(&path, &id));
                }
            })),
        )
        .expect("stopped turn");
    assert!(started.elapsed() < std::time::Duration::from_secs(20));
    let text = output.final_assistant_text.unwrap_or_default();
    assert!(
        text.contains("STARTED") && !text.contains("FINISHED"),
        "unexpected final text: {text}"
    );
}

#[test]
fn claude_code_error_result_surfaces_as_backend_error() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let _bin_guard = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "error");

    let mut backend = RustLlmCodergenBackend::new();
    let request = CodergenBackendRequest {
        node_id: "implement".to_string(),
        prompt: "Prepare the change.".to_string(),
        provider: "claude-code".to_string(),
        runtime_mode: CodergenRuntimeMode::agent(),
        project_path: Some(temp.path().to_path_buf()),
        ..CodergenBackendRequest::default()
    };
    let error = backend.run(request).expect_err("backend error");
    match error {
        CodergenError::Backend(message) => {
            assert!(
                message.contains("error_during_execution") && message.contains("simulated failure"),
                "unexpected error message: {message}"
            );
        }
        other => panic!("expected backend error, got: {other:?}"),
    }
}

#[test]
fn captured_native_configuration_controls_actual_claude_launch() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let log = temp.path().join("args.log");
    let _log = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_LOG", &log);
    let _binary = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", "/missing/later-binary");
    let _permission = EnvVarGuard::set("SPARK_CLAUDE_CODE_PERMISSION_MODE", "bypassPermissions");
    let mut request = agent_request(temp.path());
    request.metadata.insert(
        "spark.execution.settings".into(),
        json!({"configuration": {"agents": {"native": {
            "claude_binary": fake_claude_code_bin(), "claude_permission_mode": "acceptEdits",
            "claude_config_dir": temp.path().join("captured-config")
        }}}}),
    );
    ClaudeCodeBackend::new().run_agent_turn(request).unwrap();
    let args = std::fs::read_to_string(log).unwrap();
    assert!(args.contains("acceptEdits"));
    assert!(!args.contains("bypassPermissions"));
}

fn answer_request(
    request: &AgentTurnRequest,
) -> spark_agent_adapter::AgentRequestUserInputAnswerRequest {
    spark_agent_adapter::AgentRequestUserInputAnswerRequest {
        form: None,
        conversation_id: request.conversation_id.clone(),
        project_path: request.project_path.clone(),
        request_id: "question-1".into(),
        assistant_turn_id: "assistant-1".into(),
        answers: BTreeMap::from([("question-1".into(), "Blue".into())]),
        request_user_input: None,
        history: Vec::new(),
        provider: request.provider.clone(),
        model: request.model.clone(),
        reasoning_effort: None,
        chat_mode: None,
        metadata: BTreeMap::new(),
    }
}

#[test]
fn claude_code_question_round_trip_routes_answers_and_rejects_dead_requests() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let _bin = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let _mode = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "question");
    let request = agent_request(temp.path());
    let answer = answer_request(&request);
    let live_answer = answer.clone();
    let output = RustLlmAgentTurnBackend::new()
        .run_turn_with_event_sink(
            request,
            Some(Arc::new(move |event| {
                if event.kind != TurnStreamEventKind::RequestUserInputRequested {
                    return;
                }
                assert_eq!(
                    event.request_user_input.as_ref().unwrap()["request_id"],
                    "question-1"
                );
                assert_eq!(
                    event.request_user_input.as_ref().unwrap()["questions"][0]["id"],
                    "question-1"
                );
                let backend = RustLlmAgentTurnBackend::new();
                let mut wrong = live_answer.clone();
                wrong.request_id = "unrelated".into();
                assert!(backend
                    .answer_request_user_input(wrong)
                    .unwrap()
                    .thread_resume_failure
                    .is_some());
                let mut wrong = live_answer.clone();
                wrong.conversation_id = "another-conversation".into();
                assert!(backend
                    .answer_request_user_input(wrong)
                    .unwrap()
                    .thread_resume_failure
                    .is_some());
                let delivered = backend
                    .answer_request_user_input(live_answer.clone())
                    .unwrap();
                assert!(delivered.thread_resume_failure.is_none());
                assert_eq!(
                    delivered.events[0].source.raw_kind.as_deref(),
                    Some("request_user_input_answer_delivered")
                );
                assert!(backend
                    .answer_request_user_input(live_answer.clone())
                    .unwrap()
                    .thread_resume_failure
                    .is_some());
            })),
        )
        .unwrap();
    assert_eq!(output.final_assistant_text.as_deref(), Some("All set."));
    assert!(output
        .raw_log_lines
        .iter()
        .any(|line| line.direction == "stdin" && line.line.contains("updatedInput")));
    let dead = RustLlmAgentTurnBackend::new()
        .answer_request_user_input(answer)
        .unwrap();
    assert_eq!(
        dead.thread_resume_failure.unwrap().error_code.as_deref(),
        Some("request_user_input_not_pending")
    );
}

#[test]
fn claude_code_interrupt_completes_normally_and_matches_receipt_ids() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let _bin = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    for mode in [
        "interrupt",
        "interrupt-question",
        "interrupt-wrong-id",
        "interrupt-aborted",
        "legacy",
    ] {
        let _mode = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", mode);
        let request = agent_request(temp.path());
        let path = request.project_path.clone();
        let id = request.conversation_id.clone();
        let output = ClaudeCodeBackend::new()
            .run_agent_turn_with_event_sink(
                request,
                Some(Arc::new(move |event| {
                    let trigger = if mode == "interrupt-question" {
                        event.kind == TurnStreamEventKind::RequestUserInputRequested
                    } else {
                        event.source.raw_kind.as_deref() == Some("system_init")
                    };
                    if trigger {
                        assert_eq!(
                            ClaudeCodeBackend::new().interrupt(&path, &id),
                            mode != "legacy"
                        );
                    }
                })),
            )
            .unwrap();
        assert!(output
            .events
            .iter()
            .any(|event| event.kind == TurnStreamEventKind::TurnCompleted));
        assert!(output.thread_resume_failure.is_none());
        assert!(output.events.iter().all(|event| event.error.is_none()));
        assert_eq!(
            output
                .raw_log_lines
                .iter()
                .any(|line| line.direction == "control"),
            mode == "interrupt-wrong-id"
        );
    }
}

#[test]
fn claude_code_control_answers_every_request_despite_malformed_traffic() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let _bin = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    // The fake asserts each answer it is owed before finishing the turn.
    for mode in [
        "malformed-json",
        "malformed-request",
        "malformed-response",
        "unknown-subtype",
        "dead-question",
        "request-before-init",
        "duplicate-id",
    ] {
        let _mode = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", mode);
        let request = agent_request(temp.path());
        let answer = answer_request(&request);
        let output = ClaudeCodeBackend::new()
            .run_agent_turn_with_event_sink(request, Some(Arc::new(|_| {})))
            .unwrap();
        assert_eq!(output.final_assistant_text.as_deref(), Some("All set."));
        if mode.starts_with("malformed") {
            assert!(output
                .raw_log_lines
                .iter()
                .any(|line| line.direction == "control"));
        }
        assert!(ClaudeCodeBackend::new()
            .answer_request_user_input(answer)
            .thread_resume_failure
            .is_some());
    }
}

#[test]
fn claude_code_init_fallback_denies_an_outstanding_question() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let _bin = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let _mode = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "question-before-init");

    let started = std::time::Instant::now();
    let output = ClaudeCodeBackend::new()
        .run_agent_turn_with_event_sink(agent_request(temp.path()), Some(Arc::new(|_| {})))
        .unwrap();

    // The fake asserts it received the denial before its result.
    assert_eq!(output.final_assistant_text.as_deref(), Some("All set."));
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
}

#[test]
fn claude_code_question_without_a_handler_is_denied() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let _bin = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let _mode = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "question-denied");
    // The flow path, and the sink-less entry points the boundary CLI uses.
    let outputs = [
        ClaudeCodeBackend::new()
            .run_agent_turn_without_questions(agent_request(temp.path()), Some(Arc::new(|_| {})))
            .unwrap(),
        ClaudeCodeBackend::new()
            .run_agent_turn(agent_request(temp.path()))
            .unwrap(),
        RustLlmAgentTurnBackend::new()
            .run_turn(agent_request(temp.path()))
            .unwrap(),
    ];
    for output in outputs {
        assert_eq!(output.final_assistant_text.as_deref(), Some("All set."));
        assert!(output
            .events
            .iter()
            .all(|event| event.kind != TurnStreamEventKind::RequestUserInputRequested));
    }
}

#[test]
fn claude_code_plan_mode_turn_submits_exit_plan_mode_as_the_plan() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let log = temp.path().join("args.log");
    let _bin = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let _mode = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "exit-plan-mode");
    let _log = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_LOG", &log);
    let plan_events = |output: &spark_agent_adapter::AgentTurnOutput| {
        output
            .events
            .iter()
            .filter(|event| event.channel == Some(TurnStreamChannel::Plan))
            .cloned()
            .collect::<Vec<_>>()
    };

    // The fake asserts the deny in plan mode and the allow otherwise.
    let mut request = agent_request(temp.path());
    request.chat_mode = Some("plan".into());
    // The mode is per turn, resumed or not.
    request.metadata.insert(
        "spark.runtime.claude_code.session_id".into(),
        json!("sess-plan"),
    );
    let output = ClaudeCodeBackend::new()
        .run_agent_turn_with_event_sink(request, Some(Arc::new(|_| {})))
        .unwrap();
    assert_eq!(output.final_assistant_text.as_deref(), Some("All set."));
    let plans = plan_events(&output);
    assert_eq!(plans.len(), 1);
    assert_eq!(plans[0].kind, TurnStreamEventKind::ContentCompleted);
    assert_eq!(
        plans[0].content_delta.as_deref(),
        Some("# Plan\n\n- Do the thing.")
    );
    let args = std::fs::read_to_string(&log).unwrap();
    assert!(args.contains("--resume\nsess-plan"));
    assert!(args.contains("--permission-mode\nplan\n"));

    std::fs::remove_file(&log).unwrap();
    let mut request = agent_request(temp.path());
    request.chat_mode = Some("chat".into());
    let output = ClaudeCodeBackend::new()
        .run_agent_turn_with_event_sink(request, Some(Arc::new(|_| {})))
        .unwrap();
    assert_eq!(output.final_assistant_text.as_deref(), Some("All set."));
    assert!(plan_events(&output).is_empty());
    let args = std::fs::read_to_string(&log).unwrap();
    assert!(args.contains("--permission-mode\nbypassPermissions\n"));
}

#[test]
fn claude_code_background_task_holds_the_turn_until_its_follow_up_result() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let log_path = temp.path().join("claude.log");
    let _bin = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let _mode = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "background");
    let _log = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_LOG", log_path.as_os_str());

    let output = ClaudeCodeBackend::new()
        .run_agent_turn(agent_request(temp.path()))
        .unwrap();

    assert_eq!(
        output.final_assistant_text.as_deref(),
        Some("Build finished.")
    );
    let texts = output
        .events
        .iter()
        .filter(|event| event.kind == TurnStreamEventKind::ContentCompleted)
        .map(|event| (event.content_delta.as_deref(), event.phase.as_deref()))
        .collect::<Vec<_>>();
    assert!(texts.contains(&(Some("Started a background build."), Some("commentary"))));
    assert_eq!(
        texts.last(),
        Some(&(Some("Build finished."), Some("final_answer")))
    );
    assert_eq!(
        output
            .events
            .iter()
            .filter(|event| event.kind == TurnStreamEventKind::TurnCompleted)
            .count(),
        1
    );
    // The background Bash task's notification is not a subagent's: the
    // command's call keeps its own start and result.
    let bash = output
        .events
        .iter()
        .filter_map(|event| event.tool_call.as_ref())
        .filter(|call| call["id"] == "toolu_build")
        .collect::<Vec<_>>();
    assert_eq!(bash.len(), 2, "{bash:?}");
    assert!(bash
        .iter()
        .all(|call| call["kind"] == "command_execution" && call.get("summary").is_none()));
    // A background agent runs on past its launch result, whose metadata is
    // never its output, until its notification ends it with its reply.
    let agent = output
        .events
        .iter()
        .filter_map(|event| {
            let call = event.tool_call.as_ref()?;
            (call["id"] == "toolu_bg_agent").then(|| {
                (
                    event.kind.clone(),
                    event.status.clone().unwrap_or_default(),
                    call.clone(),
                )
            })
        })
        .collect::<Vec<_>>();
    assert_eq!(
        agent
            .iter()
            .map(|(kind, status, _)| (kind.clone(), status.as_str()))
            .collect::<Vec<_>>(),
        [
            (TurnStreamEventKind::ToolCallStarted, "started"),
            (TurnStreamEventKind::ToolCallUpdated, "running"),
            (TurnStreamEventKind::ToolCallCompleted, "completed"),
        ]
    );
    for (_, _, call) in &agent {
        assert!(call.get("output").is_none(), "{call}");
        // A blank parent id is no parent.
        assert!(call.get("parent_call_id").is_none(), "{call}");
    }
    assert_eq!(agent[2].2["summary"], "Backend looks fine.");
    // Usage is the last cumulative modelUsage, not a sum of results.
    assert_eq!(output.token_usage.unwrap()["output_tokens"], json!(50));
    let log = std::fs::read_to_string(log_path).unwrap();
    assert!(
        log.contains("STDIN_CLOSED"),
        "stdin closed at turn end: {log}"
    );
}

#[test]
fn claude_code_reporting_session_state_ends_the_turn_at_idle_and_ignores_late_frames() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let log_path = temp.path().join("claude.log");
    let _bin = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let _mode = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "session-state");
    let _log = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_LOG", log_path.as_os_str());

    let output = ClaudeCodeBackend::new()
        .run_agent_turn(agent_request(temp.path()))
        .unwrap();

    // The result while the CLI still ran its queued notification was not
    // the turn's last, and the empty result racing the context usage
    // request replaced nothing.
    assert_eq!(
        output.final_assistant_text.as_deref(),
        Some("Build finished.")
    );
    assert_eq!(
        output
            .events
            .iter()
            .filter(|event| event.kind == TurnStreamEventKind::TurnCompleted)
            .count(),
        1
    );
    // The late init reached no event either; session state is raw log only.
    let system = |subtype: &str| TurnStreamEventKind::Other(format!("system_{subtype}"));
    assert_eq!(
        output
            .events
            .iter()
            .filter(|event| event.kind == system("init"))
            .count(),
        1
    );
    assert!(!output
        .events
        .iter()
        .any(|event| event.kind == system("session_state_changed")));
    assert!(output
        .raw_log_lines
        .iter()
        .any(|line| line.line.contains("session_state_changed")));
    // The context usage answer still arrived after the late frames.
    assert_eq!(
        output.token_usage.as_ref().unwrap()["context"],
        json!({"used_tokens": 24000, "window_tokens": 1000000})
    );
    let log = std::fs::read_to_string(log_path).unwrap();
    assert_eq!(
        log.matches("GET_CONTEXT_USAGE detail=\"summary\"").count(),
        1,
        "{log}"
    );
}

#[test]
fn claude_code_interrupt_while_waiting_on_background_tasks_ends_the_turn() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let log_path = temp.path().join("claude.log");
    let _bin = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let _mode = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "background-interrupt");
    let _log = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_LOG", &log_path);
    let request = agent_request(temp.path());
    let (path, id) = (
        request.project_path.clone(),
        request.conversation_id.clone(),
    );

    let started = std::time::Instant::now();
    let stopped = std::sync::atomic::AtomicBool::new(false);
    let output = ClaudeCodeBackend::new()
        .run_agent_turn_with_event_sink(
            request,
            Some(Arc::new(move |event| {
                // The first result's usage arrives while only the build runs.
                if event.kind == TurnStreamEventKind::TokenUsageUpdated
                    && !stopped.swap(true, std::sync::atomic::Ordering::SeqCst)
                {
                    // Within the raw limit, but its escaped JSON line is not:
                    // refused, it starts no model work for Stop to wait on.
                    let quotes = "\"".repeat(9 << 20);
                    assert!(!ClaudeCodeBackend::new().send_message(&path, &id, "note-1", &quotes));
                    assert!(ClaudeCodeBackend::new().interrupt(&path, &id));
                }
            })),
        )
        .unwrap();

    assert!(started.elapsed() < std::time::Duration::from_secs(3));
    // Ended by closing its input, not by an interrupt or a kill.
    assert!(std::fs::read_to_string(&log_path)
        .unwrap()
        .contains("STDIN_CLOSED"));
    assert!(!output
        .raw_log_lines
        .iter()
        .any(|line| line.direction == "stdin" && line.line.contains("\"interrupt\"")));
    assert!(!output.events.iter().any(|event| matches!(
        &event.kind,
        TurnStreamEventKind::Other(kind) if kind.starts_with("user_message_")
    )));
    assert_eq!(
        output.final_assistant_text.as_deref(),
        Some("Started a background build.")
    );
    let last = output.events.last().unwrap();
    assert_eq!(last.kind, TurnStreamEventKind::TurnCompleted);
    assert!(last.error.is_none());
    assert!(output.events.iter().any(|event| {
        event.phase.as_deref() == Some("final_answer")
            && event.content_delta.as_deref() == Some("Started a background build.")
    }));
}

#[test]
fn claude_code_interrupt_after_a_queued_result_interrupts_the_next_model_turn() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let _bin = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let _mode = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "queued-interrupt");
    let request = agent_request(temp.path());
    let (path, id) = (
        request.project_path.clone(),
        request.conversation_id.clone(),
    );
    let stopped = std::sync::atomic::AtomicBool::new(false);
    let output = ClaudeCodeBackend::new()
        .run_agent_turn_with_event_sink(
            request,
            Some(Arc::new(move |event| {
                if event.kind == TurnStreamEventKind::TokenUsageUpdated
                    && !stopped.swap(true, std::sync::atomic::Ordering::SeqCst)
                {
                    assert!(ClaudeCodeBackend::new().interrupt(&path, &id));
                }
            })),
        )
        .unwrap();

    // The fake asserts it received the interrupt before stdin closed.
    assert!(output.raw_log_lines.iter().any(|line| {
        line.direction == "stdin" && line.line.contains(r#""subtype":"interrupt""#)
    }));
    let last = output.events.last().unwrap();
    assert_eq!(last.kind, TurnStreamEventKind::TurnCompleted);
    assert!(last.error.is_none());
}

#[test]
fn claude_code_message_sent_mid_turn_folds_in_and_holds_the_turn_until_delivered() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let log_path = temp.path().join("claude.log");
    let _bin = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let _mode = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "mid-turn-message");
    let _log = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_LOG", &log_path);
    let request = agent_request(temp.path());
    let (path, id) = (
        request.project_path.clone(),
        request.conversation_id.clone(),
    );
    let backend = || RustLlmAgentTurnBackend::new();
    assert!(!backend().send_message(&path, &id, "note-1", "Also check the docs."));
    let sent = std::sync::atomic::AtomicBool::new(false);
    let output = backend()
        .run_turn_with_event_sink(
            request,
            Some(Arc::new(move |event| {
                if event.kind == TurnStreamEventKind::ContentDelta
                    && !sent.swap(true, std::sync::atomic::Ordering::SeqCst)
                {
                    // Longer than one stdin line: refused at once, never sent.
                    let oversized = "x".repeat((16 << 20) + 1);
                    assert!(!backend().send_message(&path, &id, "note-0", &oversized));
                    assert!(backend().send_message(&path, &id, "note-1", "Also check the docs."));
                }
            })),
        )
        .unwrap();

    // The first result did not list the message, so the turn ran on to the one that did.
    assert_eq!(
        output.final_assistant_text.as_deref(),
        Some("Read your note.")
    );
    let message = output
        .raw_log_lines
        .iter()
        .filter(|line| line.direction == "stdin")
        .map(|line| serde_json::from_str::<serde_json::Value>(&line.line).unwrap())
        .find(|line| line["message"]["content"] == json!("Also check the docs."))
        .expect("mid-turn message on stdin");
    assert!(message["uuid"].as_str().is_some());
    assert!(message.get("priority").is_none());
    let log = std::fs::read_to_string(&log_path).unwrap();
    assert!(log.contains("MID_TURN=\"Also check the docs.\""), "{log}");
    assert!(log.contains("STDIN_CLOSED"), "{log}");
    assert!(!output.events.iter().any(|event| {
        event.kind == TurnStreamEventKind::Other("user_message_not_delivered".into())
    }));
}

#[test]
fn claude_code_reports_a_mid_turn_message_the_stopped_turn_never_used() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let _bin = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let _mode = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "mid-turn-stop");
    let request = agent_request(temp.path());
    let (path, id) = (
        request.project_path.clone(),
        request.conversation_id.clone(),
    );
    let sent = std::sync::atomic::AtomicBool::new(false);
    let output = ClaudeCodeBackend::new()
        .run_agent_turn_with_event_sink(
            request,
            Some(Arc::new(move |event| {
                if event.kind == TurnStreamEventKind::ContentDelta
                    && !sent.swap(true, std::sync::atomic::Ordering::SeqCst)
                {
                    let backend = ClaudeCodeBackend::new();
                    assert!(backend.send_message(&path, &id, "note-1", "Too late."));
                    assert!(backend.interrupt(&path, &id));
                    // A stopping turn takes no more messages.
                    assert!(!backend.send_message(&path, &id, "note-2", "Later."));
                }
            })),
        )
        .unwrap();

    let not_delivered = output
        .events
        .iter()
        .filter(|event| {
            event.kind == TurnStreamEventKind::Other("user_message_not_delivered".into())
        })
        .collect::<Vec<_>>();
    assert_eq!(not_delivered.len(), 1);
    assert_eq!(not_delivered[0].source.item_id.as_deref(), Some("note-1"));
    // The receipt listing the queued message still counts as the interrupt.
    assert_eq!(output.final_assistant_text.as_deref(), Some("Working."));
    assert!(output.events.iter().all(|event| event.error.is_none()));
}

#[test]
fn claude_code_answers_the_cli_and_terminates_while_the_sink_is_blocked() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let log_path = temp.path().join("claude.log");
    let _bin = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let _mode = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "blocked-sink");
    let _log = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_LOG", &log_path);
    let request = agent_request(temp.path());
    let (path, id) = (
        request.project_path.clone(),
        request.conversation_id.clone(),
    );
    let (release, released) = std::sync::mpsc::channel::<()>();
    let released = Mutex::new(released);
    let turn = std::thread::spawn(move || {
        ClaudeCodeBackend::new().run_agent_turn_with_event_sink(
            request,
            Some(Arc::new(move |_event| {
                let _ = released.lock().unwrap().recv();
            })),
        )
    });
    let log = || std::fs::read_to_string(&log_path).unwrap_or_default();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    // The sink still holds the first event when the permission request is answered.
    while !log().contains("ANSWERED") {
        assert!(
            std::time::Instant::now() < deadline,
            "unanswered: {}",
            log()
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(ClaudeCodeBackend::new().terminate(&path, &id));
    // The process is gone before the sink is released, checked with `kill -0`.
    #[cfg(unix)]
    {
        let pid = log()
            .lines()
            .find_map(|line| line.strip_prefix("PID=").map(str::to_string))
            .expect("pid");
        let alive = || {
            std::process::Command::new("kill")
                .args(["-0", &pid])
                .stderr(std::process::Stdio::null())
                .status()
                .unwrap()
                .success()
        };
        while alive() {
            assert!(std::time::Instant::now() < deadline, "{pid} still running");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
    // The turn returns only once the sink has every event.
    assert!(!turn.is_finished());
    drop(release);
    let output = turn.join().unwrap().unwrap();
    assert!(output
        .raw_log_lines
        .iter()
        .any(|line| line.direction == "stdin" && line.line.contains("\"behavior\":\"allow\"")));
}

#[test]
fn claude_code_invalid_utf8_on_stdout_fails_the_turn_without_resuming() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let log_path = temp.path().join("claude.log");
    let _bin = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let _mode = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "invalid-utf8");
    let _log = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_LOG", &log_path);

    let error = ClaudeCodeBackend::new()
        .run_agent_turn(agent_request(temp.path()))
        .unwrap_err();

    assert!(
        error.message.starts_with("claude code stdout read failed"),
        "{error:?}"
    );
    assert!(!error.retryable);
    // Its session is known, yet a transport failure brings no second attempt.
    let log = std::fs::read_to_string(log_path).unwrap();
    assert_eq!(log.matches("-- invocation --").count(), 1, "{log}");
}

/// The turn's events as the sink sees them, with a sink that sends one live
/// message at the first text delta and then waits for `released`.
fn sink_sending_one_message(
    path: String,
    id: String,
    released: std::sync::mpsc::Receiver<()>,
) -> (AgentTurnEventSink, Arc<Mutex<Vec<TurnStreamEvent>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let events = seen.clone();
    let released = Mutex::new(released);
    let sink: AgentTurnEventSink = Arc::new(move |event: TurnStreamEvent| {
        let first = event.kind == TurnStreamEventKind::ContentDelta
            && !events
                .lock()
                .unwrap()
                .iter()
                .any(|seen: &TurnStreamEvent| seen.kind == TurnStreamEventKind::ContentDelta);
        events.lock().unwrap().push(event);
        if first {
            assert!(ClaudeCodeBackend::new().send_message(&path, &id, "note-1", "Also this."));
            let _ = released.lock().unwrap().recv();
        }
    });
    (sink, seen)
}

fn not_delivered(events: &[TurnStreamEvent]) -> Vec<Option<String>> {
    events
        .iter()
        .filter(|event| {
            event.kind == TurnStreamEventKind::Other("user_message_not_delivered".into())
        })
        .map(|event| event.source.item_id.clone())
        .collect()
}

/// Unix only: the fixture closes its stdin descriptor, and `kill -0` checks
/// its cleanup.
#[cfg(unix)]
#[test]
fn claude_code_failed_stdin_write_ends_the_turn_and_settles_its_message() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let log_path = temp.path().join("claude.log");
    let _bin = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let _mode = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "closed-stdin");
    let _log = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_LOG", &log_path);
    let request = agent_request(temp.path());
    let (_release, released) = std::sync::mpsc::channel();
    drop(_release);
    let (sink, seen) = sink_sending_one_message(
        request.project_path.clone(),
        request.conversation_id.clone(),
        released,
    );

    let started = std::time::Instant::now();
    let error = ClaudeCodeBackend::new()
        .run_agent_turn_with_event_sink(request, Some(sink))
        .unwrap_err();

    // The process outlives its stdin, which used to hold the turn open.
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
    assert!(
        error.message.starts_with("claude code stdin write failed"),
        "{error:?}"
    );
    assert!(!error.retryable);
    assert_eq!(
        not_delivered(&seen.lock().unwrap()),
        [Some("note-1".to_string())]
    );
    let log = std::fs::read_to_string(&log_path).unwrap();
    assert_eq!(log.matches("-- invocation --").count(), 1, "{log}");
    let pid = log
        .lines()
        .find_map(|line| line.strip_prefix("PID="))
        .expect("pid");
    assert!(!std::process::Command::new("kill")
        .args(["-0", pid])
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap()
        .success());
}

#[test]
fn claude_code_blocked_sink_gets_every_event() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let log_path = temp.path().join("claude.log");
    let _bin = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let _mode = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "flood");
    let _log = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_LOG", &log_path);
    let request = agent_request(temp.path());
    let (release, released) = std::sync::mpsc::channel();
    let (sink, seen) = sink_sending_one_message(
        request.project_path.clone(),
        request.conversation_id.clone(),
        released,
    );
    let turn = std::thread::spawn(move || {
        ClaudeCodeBackend::new().run_agent_turn_with_event_sink(request, Some(sink))
    });
    // The turn ends, closing stdin, while the sink still waits.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !std::fs::read_to_string(&log_path)
        .unwrap_or_default()
        .contains("STDIN_CLOSED")
    {
        assert!(std::time::Instant::now() < deadline, "turn never ended");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    drop(release);

    turn.join()
        .unwrap()
        .expect("a blocked sink does not fail the turn");
    let seen = seen.lock().unwrap();
    let deltas = seen
        .iter()
        .filter(|event| event.kind == TurnStreamEventKind::ContentDelta)
        .count();
    assert_eq!(deltas, 301);
    assert!(not_delivered(&seen).is_empty());
}

#[test]
fn claude_code_crash_after_init_resumes_the_session_once() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let _bin = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    // crash-orphan leaves a descendant holding stdout and stderr open;
    // crash-chatty-orphan's descendant also keeps writing to stdout.
    for mode in ["crash-after-init", "crash-orphan", "crash-chatty-orphan"] {
        let temp = tempfile::tempdir().unwrap();
        let log_path = temp.path().join("claude.log");
        let _mode = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", mode);
        let _log = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_LOG", log_path.as_os_str());

        let started = std::time::Instant::now();
        let output = ClaudeCodeBackend::new()
            .run_agent_turn(agent_request(temp.path()))
            .unwrap();

        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "{mode}"
        );
        assert_eq!(output.final_assistant_text.as_deref(), Some("Recovered."));
        assert_eq!(output.app_thread_id.as_deref(), Some("sess-fake-claude-1"));
        assert!(output.thread_resume_failure.is_none());
        // The first process's output stays in the turn.
        assert!(output
            .events
            .iter()
            .any(|event| event.content_delta.as_deref() == Some("Working.")));
        let log = std::fs::read_to_string(log_path).unwrap();
        assert_eq!(log.matches("-- invocation --").count(), 2);
        assert!(log.contains("--resume\nsess-fake-claude-1"));
        assert!(log.contains("USER_CONTENT=\"Your previous process exited"));
    }
}

#[test]
fn claude_code_interrupt_does_not_hide_api_failures_and_process_death_expires_questions() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let _bin = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    for mode in ["interrupt-error", "dead-question-exit"] {
        let _mode = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", mode);
        let request = agent_request(temp.path());
        let answer = answer_request(&request);
        let path = request.project_path.clone();
        let id = request.conversation_id.clone();
        let error = ClaudeCodeBackend::new()
            .run_agent_turn_with_event_sink(
                request,
                Some(Arc::new(move |event| {
                    if mode == "interrupt-error"
                        && event.source.raw_kind.as_deref() == Some("system_init")
                    {
                        assert!(ClaudeCodeBackend::new().interrupt(&path, &id));
                    }
                })),
            )
            .unwrap_err();
        assert!(error.message.contains(if mode == "interrupt-error" {
            "error_during_execution"
        } else {
            "without a result event"
        }));
        assert_eq!(
            ClaudeCodeBackend::new()
                .answer_request_user_input(answer)
                .thread_resume_failure
                .unwrap()
                .error_code
                .as_deref(),
            Some("request_user_input_not_pending")
        );
    }
}

fn sign_in_settings(
    config_dir: &std::path::Path,
) -> spark_common::agent_settings::NativeAgentSettings {
    spark_common::agent_settings::NativeAgentSettings {
        claude_binary: Some(fake_claude_code_bin().into()),
        claude_config_dir: Some(config_dir.to_string_lossy().into()),
        ..Default::default()
    }
}

fn settled_status(
    connection: &mut ClaudeCodeConnection,
    native: &spark_common::agent_settings::NativeAgentSettings,
    done: impl Fn(&ClaudeCodeConnectionStatus) -> bool,
) -> ClaudeCodeConnectionStatus {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let status = connection.status(native).unwrap();
        if done(&status) || std::time::Instant::now() > deadline {
            return status;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

#[test]
fn claude_code_sign_in_relays_the_link_and_pasted_code_to_the_cli() {
    let temp = tempfile::tempdir().unwrap();
    let native = sign_in_settings(temp.path());
    let mut connection = ClaudeCodeConnection::default();
    assert_eq!(connection.status(&native).unwrap().status, "disconnected");

    let (sender, completed) = std::sync::mpsc::channel();
    let pending = connection
        .start_login(&native, move |status| {
            let _ = sender.send(status.status);
        })
        .unwrap();
    assert_eq!(pending.status, "pending");
    // Terminal hyperlink escapes around the printed link are dropped.
    assert_eq!(
        pending.login_url.as_deref(),
        Some("https://claude.com/cai/oauth/authorize?code=true&state=fake")
    );
    assert!(connection
        .submit_code(&native, "good#state\nextra")
        .is_err());

    connection.submit_code(&native, "missing-state").unwrap();
    let rejected = settled_status(&mut connection, &native, |status| status.message.is_some());
    assert_eq!(rejected.status, "pending");
    assert!(rejected.message.unwrap().starts_with("Invalid code"));

    connection.submit_code(&native, "  good#state \n").unwrap();
    assert_eq!(
        completed
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap(),
        "connected"
    );
    let connected = connection.status(&native).unwrap();
    assert_eq!(connected.status, "connected");
    let account = connected.account.unwrap();
    assert_eq!(account.email.as_deref(), Some("spark@example.test"));
    assert_eq!(account.plan.as_deref(), Some("max"));
    assert!(connected.login_url.is_none());
    // Afterwards the CLI itself is asked, and no login is waiting for a code.
    assert_eq!(connection.status(&native).unwrap().status, "connected");
    assert!(connection.submit_code(&native, "good#state").is_err());
}

#[test]
fn claude_code_sign_in_reports_cli_failures_and_cancels_without_signing_in() {
    let temp = tempfile::tempdir().unwrap();
    let native = sign_in_settings(temp.path());
    let mut connection = ClaudeCodeConnection::default();

    connection.start_login(&native, |_| {}).unwrap();
    connection.submit_code(&native, "wrong#state").unwrap();
    let failed = settled_status(&mut connection, &native, |status| {
        status.status != "pending"
    });
    assert_eq!(failed.status, "disconnected");
    assert_eq!(
        failed.message.as_deref(),
        Some("Login failed: Invalid authorization code")
    );

    connection.start_login(&native, |_| {}).unwrap();
    let cancelled = connection.cancel_login();
    assert_eq!(cancelled.status, "disconnected");
    assert!(connection.submit_code(&native, "good#state").is_err());
    assert_eq!(connection.status(&native).unwrap().status, "disconnected");
    assert!(!temp.path().join("fake-signed-in").exists());

    // A sign-in started before the program changed takes no code for the new one.
    connection.start_login(&native, |_| {}).unwrap();
    let replaced = spark_common::agent_settings::NativeAgentSettings {
        claude_binary: Some("/nonexistent/replacement-claude".into()),
        ..native.clone()
    };
    assert!(connection.submit_code(&replaced, "good#state").is_err());
    assert_eq!(connection.status(&native).unwrap().status, "disconnected");
    assert!(!temp.path().join("fake-signed-in").exists());
}

#[cfg(unix)]
#[test]
fn a_stuck_auth_status_fails_instead_of_blocking_the_connection() {
    let temp = tempfile::tempdir().expect("tempdir");
    let pid_file = temp.path().join("pid");
    let program = temp.path().join("claude");
    std::fs::write(
        &program,
        format!(
            "#!/bin/sh\necho $$ > '{}'\nexec sleep 600\n",
            pid_file.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(
        &program,
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    let native = spark_common::agent_settings::NativeAgentSettings {
        claude_binary: Some(program.to_string_lossy().into()),
        claude_config_dir: Some(temp.path().to_string_lossy().into()),
        ..Default::default()
    };

    let started = std::time::Instant::now();
    let error = ClaudeCodeConnection::default().status(&native).unwrap_err();
    assert!(started.elapsed() < std::time::Duration::from_secs(20));
    assert!(
        error.message.contains("did not report its sign-in status"),
        "{}",
        error.message
    );
    // The stuck process is stopped, not left behind.
    let pid = std::fs::read_to_string(&pid_file).unwrap();
    let alive = std::process::Command::new("kill")
        .args(["-0", pid.trim()])
        .status()
        .unwrap()
        .success();
    assert!(!alive, "stuck auth status {pid} still running");
}

#[test]
fn configured_claude_config_dir_reaches_auth_status_login_and_turns() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let config_dir = temp.path().join("claude-config");
    std::fs::create_dir_all(&config_dir).unwrap();
    let log = temp.path().join("claude-args.log");
    let _log = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_LOG", &log);
    let _binary = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", "/missing/env-binary");
    let native = sign_in_settings(&config_dir);

    // The fake CLI keeps its sign-in under CLAUDE_CONFIG_DIR.
    let mut connection = ClaudeCodeConnection::default();
    connection.start_login(&native, |_| {}).unwrap();
    connection.submit_code(&native, "good#state").unwrap();
    settled_status(&mut connection, &native, |status| {
        status.status == "connected"
    });
    assert!(config_dir.join("fake-signed-in").exists());
    assert_eq!(
        ClaudeCodeConnection::default()
            .status(&native)
            .unwrap()
            .status,
        "connected"
    );

    let mut request = agent_request(temp.path());
    request.metadata.insert(
        "spark.execution.settings".into(),
        json!({"configuration": {"agents": {"native": native}}}),
    );
    ClaudeCodeBackend::new().run_agent_turn(request).unwrap();
    let args = std::fs::read_to_string(log).unwrap();
    assert!(
        args.contains(&format!("CLAUDE_CONFIG_DIR={}\n", config_dir.display())),
        "{args}"
    );
}

#[test]
fn default_claude_config_dir_is_spark_owned_and_needs_its_own_sign_in() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let spark_home = temp.path().join("spark-home");
    let config_dir = spark_home.join("runtime/claude");
    let _spark_home = EnvVarGuard::set("SPARK_HOME", &spark_home);
    let _configured = EnvVarGuard::set("SPARK_CLAUDE_CODE_CONFIG_DIR", "");
    let _bin = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let log = temp.path().join("claude-args.log");
    let _log = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_LOG", &log);
    let native = spark_common::agent_settings::NativeAgentSettings {
        claude_binary: Some(fake_claude_code_bin().into()),
        ..Default::default()
    };

    // A fresh Spark-owned dir is not signed in, even if ~/.claude is.
    let mut connection = ClaudeCodeConnection::default();
    assert_eq!(connection.status(&native).unwrap().status, "disconnected");
    assert!(config_dir.is_dir());
    // Seeded without commit/PR attribution; an existing file is kept.
    let settings = config_dir.join("settings.json");
    let seeded: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
    assert_eq!(seeded["attribution"], json!({"commit": "", "pr": ""}));
    std::fs::write(&settings, "{}").unwrap();
    connection.status(&native).unwrap();
    assert_eq!(std::fs::read_to_string(&settings).unwrap(), "{}");
    let _mode = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "not-logged-in");
    let error = ClaudeCodeBackend::new()
        .run_agent_turn(agent_request(temp.path()))
        .expect_err("not signed in");
    assert_eq!(error.message, AUTH_REQUIRED_MESSAGE);
    let args = std::fs::read_to_string(&log).unwrap();
    assert!(
        args.contains(&format!("CLAUDE_CONFIG_DIR={}\n", config_dir.display())),
        "{args}"
    );

    // Sign-in runs `claude auth login` against that same dir.
    connection.start_login(&native, |_| {}).unwrap();
    connection.submit_code(&native, "good#state").unwrap();
    settled_status(&mut connection, &native, |status| {
        status.status == "connected"
    });
    assert!(config_dir.join("fake-signed-in").exists());
}

#[test]
fn claude_code_auth_failure_asks_for_sign_in_and_keeps_the_cli_reason() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let _bin_guard = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "auth-error");

    let error = ClaudeCodeBackend::new()
        .run_agent_turn(agent_request(temp.path()))
        .expect_err("auth failure");
    assert_eq!(error.message, AUTH_REQUIRED_MESSAGE);
    assert_eq!(
        error.details.unwrap()["result"],
        "Failed to authenticate: OAuth session expired and could not be refreshed"
    );
}

#[test]
fn claude_code_sends_images_as_base64_blocks_and_files_as_references() {
    use base64::Engine as _;

    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let log_path = temp.path().join("claude-args.log");
    let _bin_guard = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "default");
    let _log_guard = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_LOG", log_path.as_os_str());
    let attachment = |name: &str, media_type: &str, bytes: &[u8]| {
        let path = temp.path().join(name);
        std::fs::write(&path, bytes).expect("attachment bytes");
        AgentAttachment {
            id: format!("att-{name}"),
            filename: name.to_string(),
            media_type: media_type.to_string(),
            size_bytes: bytes.len() as u64,
            path: path.to_string_lossy().to_string(),
        }
    };
    let screenshot = attachment("shot.png", "image/png", b"\x89PNG\r\n\x1a\nfake");
    // Its bytes, not its label, name its type.
    let photo = attachment("photo.png", "image/png", b"\xff\xd8\xff\xe0fake");
    let animation = attachment("loop.gif", "image/gif", b"GIF89afake");
    let log = attachment("build.log", "text/plain", b"error");
    let earlier = attachment("spec.pdf", "application/pdf", b"%PDF-1.4");
    let mut earlier_turn = UserTurn::new("");
    earlier_turn.attachments = vec![earlier.clone()];

    // Image-only message on a fresh session.
    let mut request = agent_request(temp.path());
    request.prompt = String::new();
    request.history = vec![HistoryTurn::User(earlier_turn)];
    request.metadata.insert(
        AGENT_ATTACHMENTS_METADATA_KEY.to_string(),
        json!([screenshot, animation, photo, log]),
    );
    RustLlmAgentTurnBackend::new()
        .run_turn(request)
        .expect("attachment turn");
    // Text-only input stays a plain string.
    RustLlmAgentTurnBackend::new()
        .run_turn(agent_request(temp.path()))
        .expect("text turn");

    let contents = std::fs::read_to_string(&log_path)
        .expect("log")
        .lines()
        .filter_map(|line| line.strip_prefix("USER_CONTENT="))
        .map(|line| serde_json::from_str::<serde_json::Value>(line).expect("content json"))
        .collect::<Vec<_>>();
    assert_eq!(contents.len(), 2);
    let blocks = contents[0].as_array().expect("content blocks");
    assert_eq!(blocks.len(), 4);
    assert_eq!(blocks[0]["type"], "text");
    let text = blocks[0]["text"].as_str().expect("text");
    assert!(text.starts_with("Attached files"));
    assert!(text.contains(&log.path));
    assert!(text.contains(&format!("Files attached earlier in this conversation (local copies):\n- spec.pdf (application/pdf, 8 bytes): {}", earlier.path)));
    assert!(!text.contains("shot.png"));
    assert_eq!(
        blocks[1],
        json!({"type": "image", "source": {"type": "base64", "media_type": "image/png",
            "data": base64::engine::general_purpose::STANDARD.encode(b"\x89PNG\r\n\x1a\nfake")}})
    );
    assert_eq!(blocks[2]["source"]["media_type"], "image/gif");
    assert_eq!(blocks[3]["source"]["media_type"], "image/jpeg");
    assert_eq!(contents[1], json!("Prepare the change."));
}

fn envelope_node_request(
    project_path: &std::path::Path,
    response_contract: Option<&str>,
) -> spark_agent_adapter::CodergenRequest {
    use attractor_core::{DotAttribute, DotValue, DotValueType};
    let source = json!({"schema_version":"2", "id":"flow",
        "nodes":{"start":{"kind":"start", "routes":{"next":{"to":"review", "description":"Begin."}}},
            "review":{"kind":"agent_task", "config":{"kind":"agent_task", "prompt":"Review the change."},
                "contracts":{"response":"decision_envelope"},
                "routes":{"approve":{"to":"end", "description":"The change is ready."},
                    "rework":{"to":"fix", "description":"The change needs fixes."}}},
            "fix":{"kind":"agent_task", "config":{"kind":"agent_task", "prompt":"fix"},
                "contracts":{"response":"decision_envelope"},
                "routes":{"fixed":{"to":"end", "description":"Fixed."}}},
            "end":{"kind":"exit", "config":{"kind":"exit", "result":{"name":"completed", "outcome":"success"}}}}
    });
    let mut graph = attractor_dsl::validated_flow(serde_json::from_value(source).unwrap())
        .unwrap()
        .to_runtime_dot_graph();
    let node = graph.nodes.get_mut("review").unwrap();
    node.attrs.remove("codergen.response_contract");
    let mut attrs = vec![("spark.writes_context", r#"["context.review.notes"]"#)];
    attrs.extend(response_contract.map(|value| ("codergen.response_contract", value)));
    for (key, value) in attrs {
        node.attrs.insert(
            key.to_string(),
            DotAttribute {
                key: key.to_string(),
                value: DotValue::String(value.to_string()),
                value_type: DotValueType::String,
                line: 0,
            },
        );
    }
    spark_agent_adapter::CodergenRequest {
        node_id: "review".to_string(),
        node: node.clone(),
        graph,
        context: Default::default(),
        logs_root: None,
        settings: attractor_core::AgentSettings {
            provider: "claude-code".to_string(),
            ..Default::default()
        },
        project_path: Some(project_path.to_path_buf()),
        metadata: BTreeMap::new(),
        session: None,
        owner_clarifications: Vec::new(),
        conversation_store: None,
        storage_project_path: None,
    }
}

/// Each logged invocation's argument list.
fn logged_invocations(log_path: &std::path::Path) -> Vec<Vec<String>> {
    std::fs::read_to_string(log_path)
        .expect("args log")
        .split("-- invocation --")
        .filter(|chunk| chunk.contains("-p"))
        .map(|chunk| chunk.lines().map(str::to_string).collect())
        .collect()
}

fn arg_after(args: &[String], flag: &str) -> Option<String> {
    args.windows(2)
        .find(|pair| pair[0] == flag)
        .map(|pair| pair[1].clone())
}

#[test]
fn claude_code_decision_envelope_node_passes_its_schema_and_decides_from_the_structured_result() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let log_path = temp.path().join("claude-args.log");
    let _bin_guard = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "structured");
    let _log_guard = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_LOG", log_path.as_os_str());
    let request = envelope_node_request(temp.path(), Some("decision_envelope"));
    let expected_schema = spark_agent_adapter::decision_envelope_json_schema(
        &request.graph,
        "review",
        &attractor_core::resolve_context_write_contract(&request.node.attrs),
    );

    let execution =
        spark_agent_adapter::CodergenHandler::with_backend(RustLlmCodergenBackend::new())
            .execute(request)
            .expect("execution");

    assert_eq!(
        execution.outcome.status,
        attractor_core::OutcomeStatus::Completed
    );
    assert_eq!(execution.outcome.decision, "approve");
    assert_eq!(execution.repair_attempts, 0);
    let invocations = logged_invocations(&log_path);
    assert_eq!(invocations.len(), 1);
    let schema = arg_after(&invocations[0], "--json-schema").expect("--json-schema");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&schema).unwrap(),
        expected_schema
    );
    assert_eq!(
        expected_schema["properties"]["decision"]["enum"],
        json!(["approve", "rework"])
    );

    // A node without the envelope contract passes no schema.
    std::fs::remove_file(&log_path).unwrap();
    spark_agent_adapter::CodergenHandler::with_backend(RustLlmCodergenBackend::new())
        .execute(envelope_node_request(temp.path(), None))
        .expect("execution");
    let invocations = logged_invocations(&log_path);
    assert_eq!(invocations.len(), 1);
    assert!(!invocations[0].iter().any(|arg| arg == "--json-schema"));
}

#[test]
fn claude_code_envelope_repairs_resume_the_first_attempts_session() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let log_path = temp.path().join("claude-args.log");
    let _bin_guard = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let _log_guard = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_LOG", log_path.as_os_str());
    for (mode, reason) in [
        ("structured-violation", "context.undeclared"),
        ("structured-retries", "empty response"),
        // Exhaustion wins over any envelope-looking text the turn left behind.
        ("structured-retries-result-text", "empty response"),
        ("structured-retries-assistant-text", "empty response"),
    ] {
        let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", mode);
        let _ = std::fs::remove_file(&log_path);

        let execution =
            spark_agent_adapter::CodergenHandler::with_backend(RustLlmCodergenBackend::new())
                .execute(envelope_node_request(
                    temp.path(),
                    Some("decision_envelope"),
                ))
                .expect("execution");

        assert_eq!(
            execution.outcome.status,
            attractor_core::OutcomeStatus::Completed,
            "{mode}"
        );
        assert_eq!(execution.outcome.decision, "approve", "{mode}");
        assert_eq!(execution.repair_attempts, 1, "{mode}");
        assert!(
            execution.contract_violations[0].reason.contains(reason),
            "{mode}: {:?}",
            execution.contract_violations
        );
        let invocations = logged_invocations(&log_path);
        assert_eq!(invocations.len(), 2, "{mode}");
        assert_eq!(arg_after(&invocations[0], "--resume"), None, "{mode}");
        assert_eq!(
            arg_after(&invocations[1], "--resume").as_deref(),
            Some("sess-fake-claude-1"),
            "{mode}"
        );
        // The repair keeps the schema, and its message is the short in-session one.
        assert!(invocations[1].iter().any(|arg| arg == "--json-schema"));
        let log = std::fs::read_to_string(&log_path).unwrap();
        let repair_message = log
            .lines()
            .filter(|line| line.starts_with("USER_CONTENT="))
            .nth(1)
            .expect("repair message");
        assert!(
            repair_message.contains("Validation error"),
            "{repair_message}"
        );
        assert!(
            !repair_message.contains("Review the change."),
            "{repair_message}"
        );

        // Run usage counts both attempts; the resumed one only its delta.
        let completed = execution
            .events
            .iter()
            .filter_map(|event| match event {
                spark_agent_adapter::CodergenStreamEvent::RequestCompleted {
                    token_usage, ..
                } => Some(token_usage.as_ref().expect("token_usage")["output_tokens"].clone()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(completed, vec![json!(10), json!(5)], "{mode}");
    }
}

#[test]
fn claude_code_envelope_repairs_stop_at_the_limit_when_retries_stay_exhausted() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let log_path = temp.path().join("claude-args.log");
    let _bin_guard = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let _log_guard = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_LOG", log_path.as_os_str());
    let _mode_guard = EnvVarGuard::set(
        "SPARK_FAKE_CLAUDE_CODE_MODE",
        "structured-retries-result-text-always",
    );

    let execution =
        spark_agent_adapter::CodergenHandler::with_backend(RustLlmCodergenBackend::new())
            .execute(envelope_node_request(
                temp.path(),
                Some("decision_envelope"),
            ))
            .expect("execution");

    assert_eq!(
        execution.outcome.status,
        attractor_core::OutcomeStatus::Error
    );
    assert_eq!(
        execution.outcome.failure_kind,
        Some(attractor_core::FailureKind::Contract)
    );
    assert!(execution.outcome.decision.is_empty());
    assert_eq!(
        execution.repair_attempts,
        spark_agent_adapter::codergen::DEFAULT_CONTRACT_REPAIR_ATTEMPTS
    );
    assert_eq!(execution.contract_violations.len(), 2);
    let invocations = logged_invocations(&log_path);
    assert_eq!(invocations.len(), 2);
    assert_eq!(
        arg_after(&invocations[1], "--resume").as_deref(),
        Some("sess-fake-claude-1")
    );
}

/// Opt-in smoke: one decision-envelope node against the real CLI's
/// `--json-schema`. Run with the same command as the other real tests.
#[test]
#[ignore = "requires an installed, logged-in claude CLI; consumes real usage"]
fn real_claude_code_decision_envelope_node_returns_a_schema_valid_decision() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let _mode_guard = EnvVarGuard::set("SPARK_CLAUDE_CODE_PERMISSION_MODE", "default");
    let mut request = envelope_node_request(temp.path(), Some("decision_envelope"));
    request.node.attrs.get_mut("prompt").expect("prompt").value = attractor_core::DotValue::String(
        "Do not use any tools. Finish with the decision rework.".to_string(),
    );

    let execution =
        spark_agent_adapter::CodergenHandler::with_backend(RustLlmCodergenBackend::new())
            .execute(request)
            .expect("execution");

    assert_eq!(
        execution.outcome.status,
        attractor_core::OutcomeStatus::Completed
    );
    assert_eq!(execution.outcome.decision, "rework");
    assert!(execution.contract_violations.is_empty());
}

#[test]
fn claude_code_status_frames_become_compaction_and_warnings_and_the_turn_records_context_usage() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let log_path = temp.path().join("claude-args.log");
    let _bin = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let _mode = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "status-events");
    let _log = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_LOG", log_path.as_os_str());

    let output = ClaudeCodeBackend::new()
        .run_agent_turn(agent_request(temp.path()))
        .unwrap();

    let shown = output
        .events
        .iter()
        .filter(|event| {
            !matches!(&event.kind, TurnStreamEventKind::Other(kind) if kind.starts_with("system_"))
        })
        .map(|event| (event.kind.as_str(), event.message.as_deref()))
        .collect::<Vec<_>>();
    assert_eq!(
        &shown[..4],
        [
            (
                "warning",
                Some("API error 529 (overloaded); retrying in 4s (attempt 2 of 10)")
            ),
            // `allowed` shows nothing.
            (
                "warning",
                Some("Rate limit warning: 5-hour window at 82%, resets 15:00 UTC")
            ),
            ("context_compaction_started", None),
            (
                "context_compaction_completed",
                Some("Context compacted (21.6k \u{2192} 1.9k tokens).")
            ),
        ]
    );
    // The compaction summary is neither a user nor an assistant message.
    assert!(!output.events.iter().any(|event| event
        .message
        .as_deref()
        .is_some_and(|text| text.contains("being continued"))));
    assert_eq!(output.final_assistant_text.as_deref(), Some("Done."));
    assert_eq!(
        output.token_usage.as_ref().unwrap()["context"],
        json!({"used_tokens": 24000, "window_tokens": 1000000})
    );
    let log = std::fs::read_to_string(log_path).unwrap();
    assert!(log.contains("GET_CONTEXT_USAGE"), "{log}");
}

#[test]
fn claude_code_subagent_frames_nest_under_the_spawning_call() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let _bin = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let _mode = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "subagent");

    let output = ClaudeCodeBackend::new()
        .run_agent_turn(agent_request(temp.path()))
        .unwrap();

    // The subagent's text and thinking stream under its call, never as the
    // main turn's.
    let content = output
        .events
        .iter()
        .filter(|event| event.channel.is_some())
        .map(|event| {
            (
                event.kind.as_str(),
                event.message.as_deref().unwrap_or(""),
                event.source.parent_call_id.as_deref(),
                event.source.item_id.clone(),
            )
        })
        .collect::<Vec<_>>();
    let subagent = content
        .iter()
        .filter(|(_, _, parent, _)| *parent == Some("toolu_agent"))
        .map(|(kind, text, _, _)| (*kind, *text))
        .collect::<Vec<_>>();
    assert_eq!(
        subagent,
        [
            ("content_delta", "Subagent partial"),
            ("content_completed", "Subagent thinking"),
            ("content_completed", "Subagent narration"),
            ("content_completed", "Config loads in src/config.rs."),
        ]
    );
    // The streamed block completes as the same item.
    assert_eq!(content[1].3, content[3].3);
    assert!(content
        .iter()
        .filter(|(_, _, parent, _)| parent.is_none())
        .all(|(_, text, _, _)| !text.contains("Subagent") && !text.contains("config.rs")));
    assert_eq!(output.final_assistant_text.as_deref(), Some("Done."));

    let calls = |id: &str| {
        output
            .events
            .iter()
            .filter_map(|event| {
                let call = event.tool_call.as_ref()?;
                (call["id"] == id).then(|| (event.kind.clone(), event.status.clone(), call.clone()))
            })
            .collect::<Vec<_>>()
    };
    let grep = calls("toolu_sub_grep");
    assert_eq!(grep.len(), 2);
    assert!(grep
        .iter()
        .all(|(_, _, call)| call["parent_call_id"] == "toolu_agent"));

    // task_progress and task_notification update the parent, whose
    // tool_result alone ends it; task_started and task_updated add nothing.
    let agent = calls("toolu_agent");
    let kinds = agent
        .iter()
        .map(|(kind, status, _)| (kind.as_str(), status.as_deref()))
        .collect::<Vec<_>>();
    assert_eq!(
        kinds,
        [
            ("tool_call_started", Some("started")),
            ("tool_call_started", Some("updated")),
            ("tool_call_started", Some("completed")),
            ("tool_call_completed", Some("completed")),
        ]
    );
    let started = &agent[0].2;
    assert_eq!(started["kind"], "subagent");
    assert_eq!(started["title"], "Find the config loader");
    assert_eq!(started["subagent_type"], "Explore");
    assert_eq!(started["model"], "haiku");
    assert_eq!(started["run_in_background"], false);
    assert!(started.get("parent_call_id").is_none());
    let progress = &agent[1].2;
    assert_eq!(progress["progress"], "Running Grep");
    assert_eq!(
        (
            &progress["tool_uses"],
            &progress["total_tokens"],
            &progress["duration_ms"],
            &progress["last_tool_name"]
        ),
        (&json!(1), &json!(1200), &json!(900), &json!("Grep"))
    );
    assert_eq!(agent[2].2["duration_ms"], 1500);
    let completed = &agent[3].2;
    assert_eq!(completed["summary"], "Found the config loader");
    // The subagent's whole reply is kept; storage keeps a preview inline.
    // Without the hand-back frame, its indent and the agentId/usage trailer.
    let reply = completed["output"].as_str().unwrap();
    assert_eq!(
        reply,
        format!(
            "Config loads in src/config.rs.\n\n{}",
            "- detail\n".repeat(600).trim_end()
        )
    );
    assert_eq!(
        (&completed["duration_ms"], &completed["total_tokens"]),
        (&json!(1600), &json!(1500))
    );
    assert!(!output
        .events
        .iter()
        .any(|event| matches!(&event.kind, TurnStreamEventKind::Other(kind) if kind.starts_with("system_task"))));
}

#[test]
fn claude_code_session_nodes_resume_the_stored_session_with_its_usage() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let log_path = temp.path().join("claude-args.log");
    let _bin_guard = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let _log_guard = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_LOG", log_path.as_os_str());
    let mode_guard = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "structured");
    let run = |contract: Option<&str>, handle: Option<spark_agent_adapter::SessionHandle>| {
        let _ = std::fs::remove_file(&log_path);
        let mut request = envelope_node_request(temp.path(), contract);
        request.session = Some(spark_agent_adapter::CodergenSession {
            name: "reviewer".to_string(),
            handle,
            history_path: None,
        });
        let execution =
            spark_agent_adapter::CodergenHandler::with_backend(RustLlmCodergenBackend::new())
                .execute(request)
                .expect("execution");
        (execution, logged_invocations(&log_path))
    };

    let (first, invocations) = run(Some("decision_envelope"), None);
    assert_eq!(arg_after(&invocations[0], "--resume"), None);
    let handle = first.session.expect("session handle");
    assert_eq!(handle.provider, "claude-code");
    assert_eq!(
        handle.resume["spark.runtime.claude_code.session_id"],
        "sess-fake-claude-1"
    );
    assert!(handle
        .resume
        .contains_key(spark_agent_adapter::MODEL_USAGE_SNAPSHOT_METADATA_KEY));

    // The next node resumes it, and counts only its own usage.
    let (second, invocations) = run(Some("decision_envelope"), Some(handle.clone()));
    assert_eq!(invocations.len(), 1);
    assert_eq!(
        arg_after(&invocations[0], "--resume").as_deref(),
        Some("sess-fake-claude-1")
    );
    let output_tokens = second.events.iter().find_map(|event| match event {
        spark_agent_adapter::CodergenStreamEvent::RequestCompleted { token_usage, .. } => {
            token_usage.as_ref().map(|u| u["output_tokens"].clone())
        }
        _ => None,
    });
    assert_eq!(output_tokens, Some(json!(5)));
    assert!(!second.events.iter().any(|event| matches!(
        event,
        spark_agent_adapter::CodergenStreamEvent::ContinuityReset { .. }
    )));

    // A session that cannot be resumed starts over, and the node says so.
    drop(mode_guard);
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "resume-failure");
    let (reset, _) = run(None, Some(handle));
    let reset_session = reset
        .events
        .iter()
        .find_map(|event| match event {
            spark_agent_adapter::CodergenStreamEvent::ContinuityReset { session, .. } => {
                session.as_deref()
            }
            _ => None,
        })
        .expect("continuity_reset event");
    assert_eq!(reset_session, "reviewer");
    assert_eq!(
        reset.session.expect("fresh handle").resume["spark.runtime.claude_code.session_id"],
        "sess-fake-claude-fresh"
    );
}

#[test]
fn claude_code_resumed_prompt_waits_past_results_of_commands_queued_ahead_of_it() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let log_path = temp.path().join("claude.log");
    let usage = |input: u64, output: u64| {
        json!({"claude-opus-4-8": {"inputTokens": input, "outputTokens": output,
            "cacheReadInputTokens": 0, "cacheCreationInputTokens": 0, "thinkingTokens": 0, "costUSD": 0.0}})
    };
    let metadata = BTreeMap::from([
        (
            "spark.config_dir".to_string(),
            json!(temp.path().join("config")),
        ),
        (
            "spark.runtime.claude_code.session_id".to_string(),
            json!("sess-stored"),
        ),
        (
            spark_agent_adapter::MODEL_USAGE_SNAPSHOT_METADATA_KEY.to_string(),
            usage(5, 50),
        ),
    ]);
    let mut agent_turn = agent_request(temp.path());
    agent_turn.metadata = metadata.clone();
    let codergen = CodergenBackendRequest {
        node_id: "implement".to_string(),
        prompt: "Prepare the change.".to_string(),
        provider: "claude-code".to_string(),
        model: Some("claude-opus-4-8".to_string()),
        runtime_mode: CodergenRuntimeMode::agent(),
        project_path: Some(temp.path().to_path_buf()),
        metadata,
        ..CodergenBackendRequest::default()
    };

    // An empty and a nonempty unrelated result, a nonempty one where only the
    // prompt's result marks it processed, and a control without one.
    let _home_guard = EnvVarGuard::set("SPARK_HOME", temp.path());
    let _bin_guard = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let _log_guard = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_LOG", log_path.as_os_str());
    for mode in [
        "resumed-stale-empty",
        "resumed-stale-answer",
        "resumed-unstarted",
        "resumed-current",
    ] {
        let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", mode);
        for operation in ["agent-turn", "codergen"] {
            let case = format!("{mode} {operation}");
            let _ = std::fs::remove_file(&log_path);
            let response = if operation == "agent-turn" {
                let output = RustLlmAgentTurnBackend::new()
                    .run_turn(agent_turn.clone())
                    .unwrap_or_else(|error| panic!("{case}: {error:?}"));
                serde_json::to_value(output).unwrap()
            } else {
                let output = RustLlmCodergenBackend::new()
                    .run(codergen.clone())
                    .unwrap_or_else(|error| panic!("{case}: {error:?}"));
                serde_json::to_value(output).unwrap()
            };
            let output = &response;

            let (answer, final_usage, events) = if operation == "agent-turn" {
                (
                    output["final_assistant_text"].clone(),
                    output["token_usage"].clone(),
                    output["events"].as_array().cloned().unwrap_or_default(),
                )
            } else {
                (
                    output["response"]["value"].clone(),
                    output["usage"].clone(),
                    output["events"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|event| event["kind"] == "turn_event")
                        .map(|event| event["payload"].clone())
                        .collect(),
                )
            };
            assert_eq!(answer, json!("CURRENT ANSWER"), "{case}: {response}");
            if operation == "codergen" {
                assert_eq!(output["response"]["kind"], "text", "{case}");
            }
            assert_eq!(final_usage["output_tokens"], json!(40), "{case}");

            let log = std::fs::read_to_string(&log_path).unwrap();
            let invocations = logged_invocations(&log_path);
            assert_eq!(invocations.len(), 1, "{case}");
            assert_eq!(
                arg_after(&invocations[0], "--resume").as_deref(),
                Some("sess-stored"),
                "{case}"
            );
            // The frames name the uuid the prompt actually went out with.
            let prompt = log
                .lines()
                .find_map(|line| line.strip_prefix("PROMPT_UUID="))
                .expect("prompt uuid");
            assert!(uuid::Uuid::parse_str(prompt).is_ok(), "{case}: {prompt}");
            if operation == "agent-turn" {
                let sent = output["raw_log_lines"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|line| line["direction"] == "stdin")
                    .map(|line| {
                        serde_json::from_str::<serde_json::Value>(line["line"].as_str().unwrap())
                            .unwrap()
                    })
                    .find(|line| line["type"] == "user")
                    .expect("prompt on stdin");
                assert_eq!(sent["uuid"], json!(prompt), "{case}");
            }
            let position = |kind: &str, state: &str| {
                events.iter().position(|event| {
                    event["kind"] == kind
                        && event["details"]["command_uuid"] == prompt
                        && event["details"]["state"] == state
                })
            };
            let queued = position("command_lifecycle", "queued").expect("prompt queued");
            let started = position("command_lifecycle", "started");
            assert_eq!(started.is_some(), mode != "resumed-unstarted", "{case}");
            // The model works on the prompt from here on.
            let requesting = events
                .iter()
                .position(|event| {
                    event["kind"] == "system_status"
                        && event["details"]["user_message_uuids"] == json!([prompt])
                })
                .expect("prompt requesting");
            assert!(
                queued < started.unwrap_or(requesting) && started.unwrap_or(queued) < requesting
            );
            // Another command's start, before the prompt's, admits nothing.
            if mode != "resumed-current" {
                assert!(events.iter().take(requesting).any(|event| {
                    event["kind"] == "command_lifecycle"
                        && event["details"]["command_uuid"] == "foreign-command"
                        && event["details"]["state"] == "started"
                }));
            }

            // Only the current result completes the turn, with its own text and usage.
            let of_kind = |kind: &str| {
                events
                    .iter()
                    .enumerate()
                    .filter(|(_, event)| event["kind"] == kind)
                    .collect::<Vec<_>>()
            };
            let completed = of_kind("turn_completed");
            assert_eq!(completed.len(), 1, "{case}: {events:?}");
            assert!(completed[0].0 > requesting, "{case}");
            assert_eq!(completed[0].1["status"], "success", "{case}");
            assert!(completed[0].1.get("error").is_none(), "{case}");
            let usages = of_kind("token_usage_updated");
            assert_eq!(usages.len(), 1, "{case}");
            assert_eq!(usages[0].1["token_usage"]["output_tokens"], json!(40));
            let texts = events
                .iter()
                .filter_map(|event| event["content_delta"].as_str())
                .collect::<Vec<_>>();
            assert!(!texts.is_empty(), "{case}");
            assert!(
                texts.iter().all(|text| *text == "CURRENT ANSWER"),
                "{case}: {texts:?}"
            );
            // The context usage request follows the current result.
            assert_eq!(log.matches("GET_CONTEXT_USAGE").count(), 1, "{case}: {log}");
            assert!(
                log.find("CURRENT_RESULT").expect("current result")
                    < log.find("GET_CONTEXT_USAGE").unwrap(),
                "{case}: {log}"
            );
        }
    }
}

#[test]
fn thinking_without_text_reports_live_progress_only_and_adds_no_transcript_event() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let _bin_guard = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "empty-thinking");
    let live = Arc::new(Mutex::new(Vec::new()));
    let sink_events = live.clone();
    let sink: AgentTurnEventSink = Arc::new(move |event: TurnStreamEvent| {
        if let Some(state) = event.thinking_state() {
            sink_events.lock().unwrap().push(state);
        }
    });

    let output = ClaudeCodeBackend::new()
        .run_agent_turn_with_event_sink(agent_request(temp.path()), Some(sink))
        .expect("turn");

    // Shown at the block's start, updates throttled, closed with the last estimate.
    assert_eq!(
        *live.lock().unwrap(),
        vec![(true, None), (false, Some(186))]
    );
    assert_eq!(output.final_assistant_text.as_deref(), Some("All set."));
    assert!(output.events.iter().all(|event| {
        event.thinking_state().is_none() && event.channel != Some(TurnStreamChannel::Reasoning)
    }));
}

#[test]
fn thinking_delta_estimates_reach_live_clients_without_system_token_events() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let _bin_guard = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "thinking-delta-estimates");
    let live = Arc::new(Mutex::new(Vec::new()));
    let sink_events = live.clone();
    let sink: AgentTurnEventSink = Arc::new(move |event: TurnStreamEvent| {
        if let Some(state) = event.thinking_state() {
            sink_events.lock().unwrap().push(state);
        }
    });

    let output = ClaudeCodeBackend::new()
        .run_agent_turn_with_event_sink(agent_request(temp.path()), Some(sink))
        .expect("turn");

    assert_eq!(
        *live.lock().unwrap(),
        vec![(true, None), (true, Some(120)), (false, Some(186))]
    );
    // Live only: no transcript row and nothing in the turn's recorded events.
    assert!(!output
        .events
        .iter()
        .any(|event| event.channel == Some(TurnStreamChannel::Reasoning)));
    let recorded = serde_json::to_string(&output.events).expect("events");
    assert!(!recorded.contains("thinking_progress"), "{recorded}");
    assert!(!recorded.contains("estimated_tokens"), "{recorded}");
}

#[test]
fn claude_code_usage_reads_each_plan_limit_window() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let windows =
        spark_agent_adapter::claude_code::auth::read_usage(&sign_in_settings(temp.path())).unwrap();
    assert_eq!(
        windows,
        vec![
            spark_agent_adapter::UsageWindow {
                label: "Weekly".into(),
                used_percent: 33.0,
                resets_at: Some("2026-11-23T23:59:59.830429+00:00".into()),
            },
            spark_agent_adapter::UsageWindow {
                label: "Weekly · Fable".into(),
                used_percent: 8.0,
                resets_at: Some("2026-11-23T23:59:59.830575+00:00".into()),
            },
        ]
    );
}

#[test]
fn claude_code_missing_resumed_session_starts_fresh_without_a_failed_turn_event() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let _bin_guard = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    // The slow refusal arrives after the one-shot init fallback.
    for (mode, preset) in [
        ("missing-session", None),
        ("missing-session", Some("1")),
        ("missing-session-slow", None),
    ] {
        let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", mode);
        let log_path = temp.path().join(format!("claude-{mode}-{preset:?}.log"));
        let _log_guard = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_LOG", log_path.as_os_str());
        let _mcp_guard = match preset {
            Some(value) => EnvVarGuard::set("MCP_CONNECTION_NONBLOCKING", value),
            None => EnvVarGuard::remove("MCP_CONNECTION_NONBLOCKING"),
        };
        let mut request = agent_request(temp.path());
        request.metadata.insert(
            "spark.runtime.claude_code.session_id".to_string(),
            json!("sess-dead"),
        );
        let seen = Arc::new(Mutex::new(Vec::<TurnStreamEvent>::new()));
        let sink_seen = seen.clone();
        let output = ClaudeCodeBackend::new()
            .run_agent_turn_with_event_sink(
                request,
                Some(Arc::new(move |event| sink_seen.lock().unwrap().push(event))),
            )
            .expect("fresh retry succeeds");

        assert_eq!(
            output.app_thread_id.as_deref(),
            Some("sess-fake-claude-fresh")
        );
        assert_eq!(
            output
                .thread_resume_failure
                .as_ref()
                .and_then(|failure| failure.error_code.as_deref()),
            Some("thread_resume_failure")
        );
        // The failed resume reports no turn of its own, live or recorded.
        for events in [&seen.lock().unwrap()[..], &output.events[..]] {
            assert!(events.iter().all(|event| event.error.is_none()));
            assert_eq!(
                events
                    .iter()
                    .filter(|event| event.kind == TurnStreamEventKind::TurnCompleted)
                    .count(),
                1
            );
        }
        let invocations = logged_invocations(&log_path);
        assert_eq!(invocations.len(), 2);
        assert_eq!(
            arg_after(&invocations[0], "--resume").as_deref(),
            Some("sess-dead")
        );
        assert_eq!(arg_after(&invocations[1], "--resume"), None);
        let mcp = |args: &[String]| {
            args.iter()
                .find_map(|line| line.strip_prefix("MCP_CONNECTION_NONBLOCKING="))
                .map(str::to_string)
        };
        // Only a resume waits for MCP servers, unless the environment chose.
        assert_eq!(mcp(&invocations[0]).as_deref(), Some(preset.unwrap_or("0")));
        assert_eq!(mcp(&invocations[1]).as_deref(), Some(preset.unwrap_or("")));
        for args in &invocations {
            assert!(args.iter().any(|arg| arg == "--forward-subagent-text"));
        }
    }
}

#[test]
fn claude_code_api_failure_reports_its_errors_status_and_reason_as_retryable() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let _bin_guard = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "api-overloaded");
    let seen = Arc::new(Mutex::new(Vec::<TurnStreamEvent>::new()));
    let sink_seen = seen.clone();

    let error = ClaudeCodeBackend::new()
        .run_agent_turn_with_event_sink(
            agent_request(temp.path()),
            Some(Arc::new(move |event| sink_seen.lock().unwrap().push(event))),
        )
        .expect_err("api failure");

    assert_eq!(
        error.message,
        "claude code turn failed (error_during_execution, API error 529, api_error): API Error: 529 Overloaded"
    );
    assert!(error.retryable);
    // Sign-in comes first, from a later error or from the result's text.
    for mode in ["api-overloaded-auth", "api-rate-limited-auth"] {
        let _mode = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", mode);
        let error = ClaudeCodeBackend::new()
            .run_agent_turn(agent_request(temp.path()))
            .expect_err(mode);
        assert_eq!(error.message, AUTH_REQUIRED_MESSAGE, "{mode}");
        assert!(!error.retryable, "{mode}");
    }
    let completed = seen
        .lock()
        .unwrap()
        .iter()
        .find(|event| event.kind == TurnStreamEventKind::TurnCompleted)
        .cloned()
        .expect("turn completed");
    assert_eq!(
        completed.error.as_deref(),
        Some("API Error: 529 Overloaded")
    );
}

#[test]
fn claude_code_a_message_the_cli_drops_is_settled_and_does_not_hold_the_turn() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let _bin = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    // Dropped before the result, after one that counted it as queued, and
    // after one that counted only the CLI's own queued command.
    for (mode, reply) in [
        ("mid-turn-dropped", "Done."),
        ("mid-turn-dropped-late", "Done."),
        ("mid-turn-refused-overlap", "Continued."),
    ] {
        let log_path = temp.path().join(format!("{mode}.log"));
        let _log = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_LOG", &log_path);
        let _mode = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", mode);
        let request = agent_request(temp.path());
        let (path, id) = (
            request.project_path.clone(),
            request.conversation_id.clone(),
        );
        let sent = std::sync::atomic::AtomicBool::new(false);
        let output = ClaudeCodeBackend::new()
            .run_agent_turn_with_event_sink(
                request,
                Some(Arc::new(move |event| {
                    if event.kind == TurnStreamEventKind::ContentDelta
                        && !sent.swap(true, std::sync::atomic::Ordering::SeqCst)
                    {
                        assert!(ClaudeCodeBackend::new().send_message(
                            &path,
                            &id,
                            "note-1",
                            "Also this."
                        ));
                    }
                })),
            )
            .unwrap();

        assert_eq!(
            output.final_assistant_text.as_deref(),
            Some(reply),
            "{mode}"
        );
        assert_eq!(not_delivered(&output.events), [Some("note-1".to_string())]);
        // Delivered first: the not-delivered event marks the message's segment.
        let position = |kind: &str| {
            output
                .events
                .iter()
                .position(|event| event.kind == TurnStreamEventKind::Other(kind.into()))
                .unwrap()
        };
        assert!(position("user_message_delivered") < position("user_message_not_delivered"));
        // Ended after its result: the context usage survives the promoted
        // result's rebuilt usage, in the output and in its usage event.
        if mode == "mid-turn-dropped-late" {
            let context = json!({"used_tokens": 24000, "window_tokens": 1000000});
            assert_eq!(output.token_usage.as_ref().unwrap()["context"], context);
            let usage_event = output
                .events
                .iter()
                .rev()
                .find(|event| event.kind == TurnStreamEventKind::TokenUsageUpdated)
                .unwrap();
            assert_eq!(
                usage_event.token_usage.as_ref().unwrap()["context"],
                context
            );
        }
        assert!(std::fs::read_to_string(&log_path)
            .unwrap()
            .contains("STDIN_CLOSED"));
    }
}

#[test]
fn claude_code_an_error_naming_a_missing_session_after_startup_stays_a_failure() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let _bin_guard = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "session-marker-error");
    // A fresh turn, and a resumed one that started and did work.
    for resumed in [false, true] {
        let log_path = temp.path().join(format!("claude-{resumed}.log"));
        let _log_guard = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_LOG", log_path.as_os_str());
        let mut request = agent_request(temp.path());
        if resumed {
            request.metadata.insert(
                "spark.runtime.claude_code.session_id".to_string(),
                json!("sess-dead"),
            );
        }
        let seen = Arc::new(Mutex::new(Vec::<TurnStreamEvent>::new()));
        let sink_seen = seen.clone();
        let error = ClaudeCodeBackend::new()
            .run_agent_turn_with_event_sink(
                request,
                Some(Arc::new(move |event| sink_seen.lock().unwrap().push(event))),
            )
            .expect_err("the turn fails");

        assert_eq!(
            error.message,
            "claude code turn failed (error_during_execution): No conversation found with session ID: sess-dead",
            "resumed: {resumed}"
        );
        let completed = seen
            .lock()
            .unwrap()
            .iter()
            .filter(|event| event.kind == TurnStreamEventKind::TurnCompleted)
            .map(|event| event.error.clone())
            .collect::<Vec<_>>();
        assert_eq!(
            completed,
            [Some(
                "No conversation found with session ID: sess-dead".to_string()
            )]
        );
        assert_eq!(logged_invocations(&log_path).len(), 1, "resumed: {resumed}");
    }
}

#[test]
fn claude_code_a_success_result_whose_terminal_reason_fails_is_a_failure() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let _bin_guard = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "setup-refused");
    let seen = Arc::new(Mutex::new(Vec::<TurnStreamEvent>::new()));
    let sink_seen = seen.clone();

    let error = ClaudeCodeBackend::new()
        .run_agent_turn_with_event_sink(
            agent_request(temp.path()),
            Some(Arc::new(move |event| sink_seen.lock().unwrap().push(event))),
        )
        .expect_err("setup refused");

    assert_eq!(
        error.message,
        "claude code turn failed (error, turn_setup_failed): Your organization's settings could not be loaded."
    );
    assert!(!error.retryable);
    assert!(seen.lock().unwrap().iter().any(|event| {
        event.kind == TurnStreamEventKind::TurnCompleted
            && event.status.as_deref() == Some("error")
            && event.error_code.as_deref() == Some("error")
            && event.error.as_deref() == Some("Your organization's settings could not be loaded.")
    }));
}

#[test]
fn claude_code_a_rate_limited_success_result_is_a_retryable_failure_despite_login_narration() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let _bin_guard = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    let _mode_guard = EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", "api-rate-limited-narrated");
    let seen = Arc::new(Mutex::new(Vec::<TurnStreamEvent>::new()));
    let sink_seen = seen.clone();

    let error = ClaudeCodeBackend::new()
        .run_agent_turn_with_event_sink(
            agent_request(temp.path()),
            Some(Arc::new(move |event| sink_seen.lock().unwrap().push(event))),
        )
        .expect_err("rate limited");

    assert_eq!(
        error.message,
        "claude code turn failed (error, API error 429, api_error): API Error: 429 Too Many Requests"
    );
    assert!(error.retryable);
    let completed = seen
        .lock()
        .unwrap()
        .iter()
        .find(|event| event.kind == TurnStreamEventKind::TurnCompleted)
        .cloned()
        .expect("turn completed");
    assert_eq!(completed.status.as_deref(), Some("error"));
    assert_eq!(completed.error_code.as_deref(), Some("error"));
}

#[test]
fn claude_code_a_prompt_the_cli_drops_fails_the_turn() {
    let _lock = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let _bin_guard = EnvVarGuard::set("SPARK_CLAUDE_CODE_BIN", fake_claude_code_bin());
    for state in ["cancelled", "refused"] {
        let _mode_guard =
            EnvVarGuard::set("SPARK_FAKE_CLAUDE_CODE_MODE", format!("prompt-{state}"));
        let error = ClaudeCodeBackend::new()
            .run_agent_turn(agent_request(temp.path()))
            .expect_err(state);

        assert!(
            error
                .message
                .contains(&format!("claude code {state} the prompt")),
            "{error:?}"
        );
        assert!(!error.retryable, "{state}");
    }
}
