//! The ACP engine against a scripted fake agent over the shared stdio
//! transport: negotiation, streaming, permissions, cancellation,
//! instruction channels and session continuity.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use agent_client_protocol::v1::schema::StopReason;
use serde_json::{json, Value};
use spark_agent_adapter::acp::{self, AcpSessionRecord, AcpTurn};
use spark_agent_adapter::{
    AgentTurnEventSink, AgentTurnRequest, AssistantTurn, HistoryTurn, UserTurn,
    AGENT_INSTRUCTIONS_METADATA_KEY, CONVERSATION_HANDLE_METADATA_KEY,
    PROJECT_WORK_DIR_METADATA_KEY,
};
use spark_common::events::{TurnStreamChannel, TurnStreamEvent, TurnStreamEventKind};

const FAKE: &str = env!("CARGO_BIN_EXE_spark-agent-fake-acp");

/// A request for `acp:fake`, registered with `registration` merged over a
/// default that runs the fake with `script`; the fake logs to `dir/acp.log`.
fn request(dir: &Path, script: Value, registration: Value) -> AgentTurnRequest {
    let mut script = script;
    script["log"] = json!(dir.join("acp.log"));
    let mut harness = json!({
        "name": "Fake ACP",
        "executable": FAKE,
        "env": {"SPARK_FAKE_ACP": script.to_string()},
    });
    for (key, value) in registration.as_object().unwrap() {
        match key.as_str() {
            "env" => harness["env"]
                .as_object_mut()
                .unwrap()
                .extend(value.as_object().unwrap().clone()),
            _ => harness[key] = value.clone(),
        }
    }
    AgentTurnRequest {
        conversation_id: format!("acp-{}", dir.display()),
        project_path: dir.to_string_lossy().into_owned(),
        prompt: "Do the thing.".to_string(),
        history: Vec::new(),
        provider: Some("acp:fake".to_string()),
        model: None,
        reasoning_effort: None,
        chat_mode: None,
        metadata: BTreeMap::from([(
            "spark.execution.settings".to_string(),
            json!({"configuration": {"agents": {"acp_harnesses": {"fake": harness}}}}),
        )]),
    }
}

/// Runs the turn, collecting what the sink saw; `on_event` runs in the sink.
fn run(
    request: &AgentTurnRequest,
    on_event: impl Fn(&TurnStreamEvent) + Send + Sync + 'static,
) -> (Result<AcpTurn, String>, Vec<TurnStreamEvent>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink: AgentTurnEventSink = {
        let seen = Arc::clone(&seen);
        Arc::new(move |event: TurnStreamEvent| {
            on_event(&event);
            seen.lock().unwrap().push(event);
        })
    };
    let result = acp::run_turn(request, "fake", Some(&sink)).map_err(|failure| failure.message);
    let seen = seen.lock().unwrap().clone();
    (result, seen)
}

fn log(dir: &Path) -> Vec<Value> {
    std::fs::read_to_string(dir.join("acp.log"))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn received(dir: &Path, method: &str) -> Vec<Value> {
    log(dir)
        .into_iter()
        .filter(|entry| entry["received"]["method"] == method)
        .map(|entry| entry["received"]["params"].clone())
        .collect()
}

fn launches(dir: &Path) -> usize {
    log(dir)
        .iter()
        .filter(|entry| entry.get("argv").is_some())
        .count()
}

fn chunk(kind: &str, text: &str) -> Value {
    json!({"sessionUpdate": kind, "content": {"type": "text", "text": text}})
}

fn other(events: &[TurnStreamEvent], kind: &str) -> Vec<TurnStreamEvent> {
    events
        .iter()
        .filter(|event| event.kind == TurnStreamEventKind::Other(kind.to_string()))
        .cloned()
        .collect()
}

/// Elsewhere than Windows a launch searches PATH as the system does: an entry
/// relative to the work area, such as `node_modules/.bin`, finds the project's
/// program, an empty entry the work area itself, and a file it cannot run
/// earlier on PATH is passed over. A program on no PATH entry is not
/// installed; one found whose interpreter is missing failed to launch.
#[cfg(unix)]
#[test]
fn acp_unix_launch_searches_path_from_the_work_area_past_files_it_cannot_run() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    let bin = project.join("node_modules").join(".bin");
    let blocker = temp.path().join("blocker");
    for dir in [&bin, &blocker] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::os::unix::fs::symlink(FAKE, bin.join("agent")).unwrap();
    std::os::unix::fs::symlink(FAKE, project.join("local")).unwrap();
    std::fs::write(blocker.join("agent"), "not a program").unwrap();
    let broken = bin.join("broken");
    std::fs::write(&broken, "#!/missing/interpreter\n").unwrap();
    std::fs::set_permissions(&broken, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let path = format!("{}::node_modules/.bin", blocker.display());
    let discover = |executable: &str| {
        let harness = serde_json::from_value(json!({
            "name": "Project agent",
            "executable": executable,
            "env": {"PATH": path},
        }))
        .unwrap();
        acp::discover(
            "project",
            &harness,
            spark_common::agent_settings::EnvironmentInheritancePolicy::InheritNone,
            &project,
        )
    };

    for executable in ["agent", "local"] {
        let found = discover(executable);
        assert_eq!(
            found.setup_status, "ready",
            "{executable}: {:?}",
            found.error
        );
    }
    let local = request(
        &project,
        json!({}),
        json!({"executable": "local", "env": {"PATH": path}}),
    );
    run(&local, |_| {}).0.expect("turn");
    // An explicit empty PATH names the work area alone, after Spark's tools.
    let harness = serde_json::from_value(json!({
        "name": "Project agent",
        "executable": "local",
        "env": {"PATH": ""},
    }))
    .unwrap();
    let found = acp::discover(
        "project",
        &harness,
        spark_common::agent_settings::EnvironmentInheritancePolicy::InheritNone,
        &project,
    );
    assert_eq!(found.setup_status, "ready", "{:?}", found.error);
    let missing = discover("missing-agent");
    assert_eq!(missing.setup_status, "not_installed", "{:?}", missing.error);
    for executable in ["broken", broken.to_str().unwrap()] {
        let failed = discover(executable);
        assert_eq!(failed.setup_status, "unreachable", "{executable}");
        assert!(
            failed
                .error
                .as_deref()
                .is_some_and(|error| error.contains("launch failed")),
            "{executable}: {:?}",
            failed.error
        );
    }
}

/// Windows runs a batch shim through cmd.exe, which takes no line break in an
/// argument: a raw `{{instructions}}` argument launches for setup and a chat
/// without pinned instructions, a launch with multiline ones fails first, and
/// instructions through a file reach the agent whole.
#[cfg(windows)]
#[test]
fn acp_windows_batch_shim_takes_instructions_through_a_file_not_an_argument() {
    let dir = tempfile::tempdir().unwrap();
    let shim = dir.path().join("agent.cmd");
    std::fs::write(&shim, format!("@\"{FAKE}\" %*\r\n")).unwrap();
    let instructions = "Be exact.\nSay so twice.";
    let chat = |args: Value, instructions: Option<&str>| {
        let mut chat = request(
            dir.path(),
            json!({}),
            json!({"executable": shim, "system_instructions": {"args": args}}),
        );
        if let Some(instructions) = instructions {
            chat.metadata.insert(
                AGENT_INSTRUCTIONS_METADATA_KEY.to_string(),
                json!(instructions),
            );
        }
        (setup(&chat), run(&chat, |_| {}).0)
    };

    let raw = json!(["--system", "{{instructions}}"]);
    let (found, turn) = chat(raw.clone(), None);
    assert_eq!(found.setup_status, "ready", "{:?}", found.error);
    turn.expect("turn without instructions");
    let before = launches(dir.path());
    let (_, turn) = chat(raw, Some(instructions));
    let error = turn.err().unwrap();
    assert!(error.contains("{{instructions_file}}"), "{error}");
    assert_eq!(launches(dir.path()), before + 1, "only setup launched");

    let (found, turn) = chat(json!(["{{instructions_file}}"]), Some(instructions));
    assert_eq!(found.setup_status, "ready", "{:?}", found.error);
    turn.expect("turn");
    let startup = log(dir.path())
        .into_iter()
        .rev()
        .find(|entry| entry.get("argv").is_some())
        .unwrap();
    let file = startup["argv"][0].as_str().unwrap();
    assert_eq!(startup["files"][file], instructions);
}

/// Discovery of the harness `request` registers, in its project.
#[cfg(windows)]
fn setup(request: &AgentTurnRequest) -> acp::AcpDiscovery {
    let harness = serde_json::from_value(
        request.metadata["spark.execution.settings"]["configuration"]["agents"]["acp_harnesses"]
            ["fake"]
            .clone(),
    )
    .unwrap();
    acp::discover(
        "fake",
        &harness,
        spark_common::agent_settings::EnvironmentInheritancePolicy::InheritCoreOnly,
        Path::new(&request.project_path),
    )
}

/// A Windows probe and turn run the program the harness's own child would:
/// by the `PATHEXT` it registers, in any spelling, past a project's
/// extensionless npm script to a shim or an extensionless native agent, an
/// explicit relative path from the project, and an explicit path without
/// `.exe`. Where the launch would run an `agent.cmd.exe` beside the
/// `agent.cmd` found, both name it, so multiline instructions reach it as an
/// argument.
#[cfg(windows)]
#[test]
fn acp_windows_launch_finds_the_program_by_the_harness_pathext_and_project() {
    let dir = tempfile::tempdir().unwrap();
    let (bin, beside) = (dir.path().join("bin"), dir.path().join("beside"));
    let shadow = dir.path().join("node_modules").join(".bin");
    let native = dir.path().join("native");
    for directory in [&bin, &beside, &shadow, &native] {
        std::fs::create_dir_all(directory).unwrap();
    }
    // An npm install from WSL writes a script no Windows launch can start.
    std::fs::write(shadow.join("agent"), "#!/bin/sh\nexit 1\n").unwrap();
    std::fs::copy(FAKE, native.join("agent")).unwrap();
    // Spark's own PATHEXT would pick the failing batch file.
    std::fs::write(bin.join("agent.bat"), "@exit /b 1\r\n").unwrap();
    std::fs::write(bin.join("agent.cmd"), format!("@\"{FAKE}\" %*\r\n")).unwrap();
    std::fs::write(beside.join("agent.cmd"), "@exit /b 1\r\n").unwrap();
    std::fs::copy(FAKE, beside.join("agent.cmd.exe")).unwrap();
    for registration in [
        json!({
            "executable": "agent",
            "env": {"PATH": format!(r"node_modules\.bin;{}", bin.display()), "Pathext": ".CMD;.BAT;.EXE"},
        }),
        json!({
            "executable": "agent",
            "env": {"PATH": format!(r"node_modules\.bin;{}", native.display())},
        }),
        json!({"executable": r"bin\agent.cmd"}),
        json!({"executable": FAKE.strip_suffix(".exe").unwrap()}),
        json!({
            "executable": "agent",
            "env": {"PATH": beside, "Pathext": ".CMD"},
            "system_instructions": {"args": ["--system", "{{instructions}}"]},
        }),
    ] {
        let mut chat = request(dir.path(), json!({}), registration.clone());
        chat.metadata.insert(
            AGENT_INSTRUCTIONS_METADATA_KEY.to_string(),
            json!("Be exact.\nSay so twice."),
        );
        let found = setup(&chat);
        assert_eq!(
            found.setup_status, "ready",
            "{registration}: {:?}",
            found.error
        );
        if let Err(error) = run(&chat, |_| {}).0 {
            panic!("{registration}: {error}");
        }
    }
}

#[test]
fn acp_turn_streams_updates_while_the_prompt_is_open_and_returns_them_once() {
    let dir = tempfile::tempdir().unwrap();
    let gate = dir.path().join("gate");
    let script = json!({
        "updates": [
            chunk("agent_thought_chunk", "Thinking."),
            chunk("agent_message_chunk", "Looking "),
            chunk("agent_message_chunk", "around."),
            {"sessionUpdate": "tool_call", "toolCallId": "t1", "title": "List files",
             "kind": "execute", "status": "pending", "rawInput": {"command": "ls"}},
            {"sessionUpdate": "tool_call_update", "toolCallId": "t1", "status": "completed",
             "rawOutput": {"stdout": "a.txt"}},
            {"sessionUpdate": "usage_update", "used": 900, "size": 200000},
            {"sessionUpdate": "plan", "entries": [{"content": "Look", "priority": "high", "status": "completed"}]},
            chunk("agent_message_chunk", "Done."),
        ],
        "gate": gate,
        "usage": {"inputTokens": 12, "outputTokens": 5, "thoughtTokens": 2, "cachedReadTokens": 30, "cachedWriteTokens": 4, "totalTokens": 53},
        "log_env": ["HARNESS_ONLY", "SPARK_PROJECT_WORK_DIR"],
    });
    let mut request = request(dir.path(), script, json!({"env": {"HARNESS_ONLY": "kept"}}));
    request.metadata.insert(
        PROJECT_WORK_DIR_METADATA_KEY.to_string(),
        json!(dir.path().join("work")),
    );

    // The fake holds its response until the sink has seen the last chunk,
    // so delivery happens while the prompt is still open.
    let (result, seen) = run(&request, move |event| {
        if event.content_delta.as_deref() == Some("Done.")
            && event.kind == TurnStreamEventKind::ContentDelta
        {
            std::fs::write(&gate, "").unwrap();
        }
    });
    let turn = result.expect("turn");

    assert_eq!(turn.stop_reason, StopReason::EndTurn);
    assert_eq!(
        turn.output.events, seen,
        "every event is delivered exactly once, in order"
    );
    assert_eq!(turn.output.final_assistant_text.as_deref(), Some("Done."));
    let completed = seen
        .iter()
        .filter(|event| event.kind == TurnStreamEventKind::ContentCompleted)
        .map(|event| (event.message.clone().unwrap(), event.phase.clone()))
        .collect::<Vec<_>>();
    assert_eq!(
        completed,
        [
            ("Thinking.".to_string(), None),
            (
                "Looking around.".to_string(),
                Some("commentary".to_string())
            ),
            ("Done.".to_string(), Some("final_answer".to_string())),
        ]
    );
    let tools = seen
        .iter()
        .filter_map(|event| Some((event.kind.clone(), event.tool_call.clone()?)))
        .collect::<Vec<_>>();
    assert_eq!(tools[0].0, TurnStreamEventKind::ToolCallStarted);
    assert_eq!(tools[0].1["kind"], "command_execution");
    assert_eq!(tools[0].1["command"], "ls");
    assert_eq!(tools[1].0, TurnStreamEventKind::ToolCallCompleted);
    // An object output is shown as its JSON text.
    assert_eq!(tools[1].1["output"], "{\n  \"stdout\": \"a.txt\"\n}");
    // Context occupancy is not request consumption; plans are not the plan channel.
    assert_eq!(other(&seen, "context_usage_updated").len(), 1);
    assert_eq!(other(&seen, "plan_updated").len(), 1);
    // ACP counts each token type once; Spark's input includes the cache and
    // its output includes thinking.
    let usage = json!({
        "input_tokens": 46, "cached_input_tokens": 30, "cache_creation_input_tokens": 4,
        "output_tokens": 7, "reasoning_tokens": 2, "total_tokens": 53,
    });
    assert_eq!(turn.output.token_usage, Some(usage.clone()));
    let usage_events = seen
        .iter()
        .filter(|event| event.kind == TurnStreamEventKind::TokenUsageUpdated)
        .map(|event| event.token_usage.clone())
        .collect::<Vec<_>>();
    assert_eq!(usage_events, [Some(usage)]);
    let terminal = seen
        .iter()
        .filter(|event| event.kind == TurnStreamEventKind::TurnCompleted)
        .collect::<Vec<_>>();
    assert_eq!(terminal.len(), 1);
    assert_eq!(terminal[0].status.as_deref(), Some("end_turn"));
    assert_eq!(
        seen.last().unwrap().kind,
        TurnStreamEventKind::TurnCompleted
    );

    let record = turn.record.expect("session record");
    assert_eq!(record.session_id, "fake-session");
    assert_eq!(turn.output.app_thread_id.as_deref(), Some("fake-session"));
    assert_eq!(record.instructions_sha256, None);
    let established = other(&seen, "session_established");
    assert_eq!(established[0].details, Some(json!(record)));

    let initialize = &received(dir.path(), "initialize")[0];
    assert_eq!(initialize["protocolVersion"], 1);
    assert_eq!(
        initialize["clientCapabilities"]["elicitation"],
        json!({"form": {}}),
        "only form elicitation is advertised: {initialize}"
    );
    let new = &received(dir.path(), "session/new")[0];
    assert!(new.get("systemPrompt").is_none());
    assert_eq!(
        new["cwd"],
        json!(spark_common::paths::canonicalize_clean(dir.path()).unwrap())
    );
    let prompt = &received(dir.path(), "session/prompt")[0];
    assert_eq!(
        prompt["prompt"],
        json!([{"type": "text", "text": "Do the thing."}])
    );
    let startup = &log(dir.path())[0];
    assert_eq!(startup["env"]["HARNESS_ONLY"], "kept");
    assert_eq!(
        startup["env"]["SPARK_PROJECT_WORK_DIR"],
        json!(dir.path().join("work"))
    );
}

#[test]
fn acp_subagent_calls_nest_their_tools_and_report_text_output() {
    let dir = tempfile::tempdir().unwrap();
    let child = |kind: &str, text: &str| {
        let mut update = chunk(kind, text);
        update["_meta"] = json!({"parentToolUseId": "task-1"});
        update
    };
    let script = json!({
        "updates": [
            {"sessionUpdate": "tool_call", "toolCallId": "task-1", "title": "Find the loader", "kind": "think",
             "status": "in_progress", "_meta": {"claudeCode": {"toolName": "Task"}},
             "rawInput": {"description": "Find the loader", "prompt": "Locate the config loader.",
                          "subagent_type": "Explore"}},
            child("agent_thought_chunk", "Searching."),
            child("agent_message_chunk", "Looking for "),
            {"sessionUpdate": "tool_call", "toolCallId": "grep-1", "title": "grep load_config",
             "kind": "search", "status": "completed", "_meta": {"parentToolUseId": "task-1"},
             "rawOutput": {"matches": 1}},
            child("agent_message_chunk", "the loader."),
            // Unrelated metadata on the completion keeps the call's name.
            {"sessionUpdate": "tool_call_update", "toolCallId": "task-1", "status": "completed",
             "_meta": {"claudeCode": {"toolResponse": {"ok": true}}},
             "rawOutput": [{"type": "text", "text": "## Found\n\nsrc/config.rs"}]},
            chunk("agent_message_chunk", "Do"),
            // A subagent's text interleaved with the turn's never splits or
            // replaces the turn's reply.
            child("agent_message_chunk", "Late note."),
            chunk("agent_message_chunk", "ne."),
        ],
    });
    let turn = run(&request(dir.path(), script, json!({})), |_| {})
        .0
        .expect("turn");

    let calls = turn
        .output
        .events
        .iter()
        .filter_map(|event| event.tool_call.clone())
        .collect::<Vec<_>>();
    let started = &calls[0];
    assert_eq!(started["kind"], "subagent");
    assert_eq!(started["name"], "Task");
    assert_eq!(started["title"], "Find the loader");
    assert_eq!(started["subagent_type"], "Explore");
    assert_eq!(started["prompt"], "Locate the config loader.");
    assert!(started.get("parent_call_id").is_none());
    // A call the subagent made nests under it; an object output is text.
    assert_eq!(calls[1]["parent_call_id"], "task-1");
    assert_eq!(calls[1]["kind"], "dynamic_tool");
    assert_eq!(calls[1]["output"], "{\n  \"matches\": 1\n}");
    // The subagent's reply is its text content, not a JSON array.
    assert_eq!(calls[2]["kind"], "subagent");
    assert_eq!(calls[2]["name"], "Task");
    assert_eq!(calls[2]["output"], "## Found\n\nsrc/config.rs");
    assert_eq!(turn.output.final_assistant_text.as_deref(), Some("Done."));

    // Each agent's messages complete under it; the subagent's text
    // continues around its own tool call and is never the turn's answer.
    let completed = turn
        .output
        .events
        .iter()
        .filter(|event| event.kind == TurnStreamEventKind::ContentCompleted)
        .map(|event| {
            (
                event.source.parent_call_id.as_deref(),
                event.message.as_deref().unwrap(),
                event.phase.as_deref(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        completed,
        [
            (Some("task-1"), "Searching.", None),
            (Some("task-1"), "Looking for ", Some("commentary")),
            (Some("task-1"), "the loader.", Some("commentary")),
            (None, "Done.", Some("final_answer")),
            (Some("task-1"), "Late note.", Some("commentary")),
        ]
    );
    assert!(turn
        .output
        .events
        .iter()
        .filter(|event| event.kind == TurnStreamEventKind::ContentDelta)
        .all(|event| event.source.parent_call_id.is_some()
            == event.content_delta.as_deref().is_some_and(|text| {
                ["Searching.", "Looking for ", "the loader.", "Late note."].contains(&text)
            })));
}

#[test]
fn acp_antigravity_subagent_names_its_fields_and_owns_its_conversation_calls() {
    let dir = tempfile::tempdir().unwrap();
    let text = |text: &str| json!([{"type": "content", "content": {"type": "text", "text": text}}]);
    let script = json!({
        "updates": [
            {"sessionUpdate": "tool_call", "toolCallId": "sub-1", "title": "invoke_subagent", "kind": "other",
             "status": "in_progress",
             "rawInput": {"Role": "Reviewer", "TypeName": "browser", "Task": "Check the page.", "Model": "gemini-3"}},
            // An empty input keeps what is known; an empty output shows the
            // text content, which names the subagent's conversation.
            {"sessionUpdate": "tool_call_update", "toolCallId": "sub-1", "status": "in_progress",
             "rawInput": {}, "rawOutput": {}, "content": text("{\"conversationId\": \"conv-9\"}")},
            // A structured result shows unwrapped.
            {"sessionUpdate": "tool_call_update", "toolCallId": "sub-1", "status": "in_progress",
             "rawOutput": {"result": {"conversationId": "conv-9"}}},
            // The subagent's calls are scoped to its conversation.
            {"sessionUpdate": "tool_call", "toolCallId": "conv-9:call-1", "title": "Read file", "kind": "read",
             "status": "pending",
             "rawOutput": {"result": [{"type": "text", "text": "file body"}, {"type": "image", "data": "aGk=", "mimeType": "image/png"}]}},
            {"sessionUpdate": "tool_call_update", "toolCallId": "conv-9:call-1", "status": "completed"},
            // Another conversation's calls are not this subagent's, and an empty
            // rawInput update keeps non-object input intact.
            {"sessionUpdate": "tool_call", "toolCallId": "conv-90:call-1", "title": "Other", "kind": "read",
             "status": "pending", "rawInput": ["original"]},
            {"sessionUpdate": "tool_call_update", "toolCallId": "conv-90:call-1", "status": "completed",
             "rawInput": {}},
            {"sessionUpdate": "tool_call_update", "toolCallId": "sub-1", "status": "completed",
             "rawOutput": {"response": "All good."}},
            chunk("agent_message_chunk", "Done."),
        ],
    });
    let turn = run(&request(dir.path(), script, json!({})), |_| {})
        .0
        .expect("turn");

    let calls = turn
        .output
        .events
        .iter()
        .filter_map(|event| {
            Some((
                event.source.parent_call_id.clone(),
                event.tool_call.clone()?,
            ))
        })
        .collect::<Vec<_>>();
    let subagent = calls
        .iter()
        .filter(|(_, call)| call["id"] == "sub-1")
        .map(|(_, call)| call)
        .collect::<Vec<_>>();
    assert_eq!(subagent.len(), 4);
    for call in &subagent {
        assert_eq!(call["kind"], "subagent");
        assert_eq!(call["title"], "Reviewer");
        assert_eq!(call["subagent_type"], "browser");
        assert_eq!(call["prompt"], "Check the page.");
        assert_eq!(call["model"], "gemini-3");
    }
    assert_eq!(subagent[1]["output"], "{\"conversationId\": \"conv-9\"}");
    // A lone wrapper's text is the output.
    assert_eq!(
        subagent[2]["output"],
        "{\n  \"conversationId\": \"conv-9\"\n}"
    );
    assert_eq!(subagent[3]["output"], "All good.");

    let child = calls
        .iter()
        .filter(|(_, call)| call["id"] == "conv-9:call-1")
        .collect::<Vec<_>>();
    assert_eq!(child.len(), 2);
    for (parent, call) in &child {
        assert_eq!(parent.as_deref(), Some("sub-1"));
        assert_eq!(call["parent_call_id"], "sub-1");
        // Of mixed content, the text is shown.
        assert_eq!(call["output"], "file body");
    }
    let other_calls = calls
        .iter()
        .filter(|(_, call)| call["id"] == "conv-90:call-1")
        .collect::<Vec<_>>();
    assert_eq!(other_calls.len(), 2);
    for (parent, other) in other_calls {
        assert!(parent.is_none() && other.get("parent_call_id").is_none());
        assert_eq!(other["input"], json!(["original"]));
    }
}

#[test]
fn acp_subagent_calls_stay_subagents_keep_results_and_own_their_conversations() {
    let text = |text: &str| json!([{"type": "content", "content": {"type": "text", "text": text}}]);
    let uuid = "3f2b8c1e-9d4a-4b6e-8f1a-2c3d4e5f6a7b";
    let subagent = |id: &str, role: &str| {
        json!({"sessionUpdate": "tool_call", "toolCallId": id, "title": "invoke_subagent", "kind": "other",
            "status": "in_progress", "rawInput": {"Role": role}})
    };
    // A subagent still in progress holds the turn open.
    let done = |id: &str| json!({"sessionUpdate": "tool_call_update", "toolCallId": id, "status": "completed"});
    let unscoped = json!({"sessionUpdate": "tool_call", "toolCallId": format!("{uuid}:call-2"),
        "title": "Edit file", "kind": "edit", "status": "pending"});
    let run_updates = |updates: Vec<Value>| {
        let dir = tempfile::tempdir().unwrap();
        let script = json!({"updates": updates});
        run(&request(dir.path(), script, json!({})), |_| {})
            .0
            .expect("turn")
            .output
            .events
            .into_iter()
            .filter_map(|event| event.tool_call)
            .collect::<Vec<_>>()
    };

    let calls = run_updates(vec![
        subagent("sub-a", "Reviewer"),
        // A refined title keeps the call a subagent; its conversation is
        // named in JSON within prose.
        json!({"sessionUpdate": "tool_call_update", "toolCallId": "sub-a", "title": "Reviewing the backend",
            "content": text("Created the following subagent:\n{\"conversationId\": \"conv-p\"}")}),
        json!({"sessionUpdate": "tool_call", "toolCallId": "conv-p:call-1", "title": "Read file",
            "kind": "read", "status": "completed"}),
        // The one invoke_subagent no conversation names owns a call scoped
        // to an unknown conversation; another agent's Task does not count.
        subagent("sub-b", "Fixer"),
        json!({"sessionUpdate": "tool_call", "toolCallId": "task-1", "title": "Explore", "kind": "think",
            "status": "in_progress", "_meta": {"claudeCode": {"toolName": "Task"}}}),
        unscoped.clone(),
        done("task-1"),
        json!({"sessionUpdate": "tool_call_update", "toolCallId": "sub-a", "status": "completed",
            "rawOutput": {"response": "All good."}}),
        // Empty results never hide what was reported.
        json!({"sessionUpdate": "tool_call_update", "toolCallId": "sub-a", "status": "completed",
            "rawOutput": {}, "content": []}),
        done("sub-b"),
        chunk("agent_message_chunk", "Done."),
    ]);
    let of = |id: &str| {
        calls
            .iter()
            .filter(|call| call["id"] == id)
            .collect::<Vec<_>>()
    };
    let sub_a = of("sub-a");
    assert_eq!(sub_a.len(), 4);
    assert!(sub_a
        .iter()
        .all(|call| call["kind"] == "subagent" && call["name"] == "invoke_subagent"));
    assert_eq!(sub_a[3]["output"], "All good.");
    assert!(of("conv-p:call-1")
        .iter()
        .all(|call| call["parent_call_id"] == "sub-a"));
    let scoped = of(&format!("{uuid}:call-2"));
    assert!(!scoped.is_empty() && scoped.iter().all(|call| call["parent_call_id"] == "sub-b"));

    // With several unnamed subagents, the owner is not guessed.
    let calls = run_updates(vec![
        subagent("sub-x", "One"),
        subagent("sub-y", "Two"),
        unscoped,
        done("sub-x"),
        done("sub-y"),
        chunk("agent_message_chunk", "Done."),
    ]);
    let scoped = calls
        .iter()
        .filter(|call| call["id"] == format!("{uuid}:call-2"))
        .collect::<Vec<_>>();
    assert!(
        !scoped.is_empty()
            && scoped
                .iter()
                .all(|call| call.get("parent_call_id").is_none())
    );

    // A subagent call scoped to a conversation never runs under itself.
    let nested = format!("{uuid}:sub-n");
    let calls = run_updates(vec![
        json!({"sessionUpdate": "tool_call", "toolCallId": nested, "title": "invoke_subagent",
            "kind": "other", "status": "in_progress", "rawInput": {"Role": "Nested"}}),
        done(&nested),
        chunk("agent_message_chunk", "Done."),
    ]);
    let nested_calls = calls
        .iter()
        .filter(|call| call["id"] == nested)
        .collect::<Vec<_>>();
    assert_eq!(nested_calls.len(), 2);
    assert!(nested_calls
        .iter()
        .all(|call| call["kind"] == "subagent" && call.get("parent_call_id").is_none()));

    // A conversation's metadata parent owns its later calls and no longer
    // counts as unnamed, so the one remaining subagent owns a new conversation.
    let other = "7a1d0c2e-5b3f-4c8d-9e6a-1b2c3d4e5f60";
    let scoped_call = |id: String, meta: Value| {
        json!({"sessionUpdate": "tool_call", "toolCallId": id, "title": "Read file",
            "kind": "read", "status": "completed", "_meta": meta})
    };
    let calls = run_updates(vec![
        subagent("sub-a", "One"),
        subagent("sub-b", "Two"),
        scoped_call(format!("{uuid}:c1"), json!({"parentToolUseId": "sub-b"})),
        scoped_call(format!("{uuid}:c2"), json!({})),
        scoped_call(format!("{other}:c3"), json!({})),
        done("sub-a"),
        done("sub-b"),
        chunk("agent_message_chunk", "Done."),
    ]);
    let parent = |id: String| {
        let parents = calls
            .iter()
            .filter(|call| call["id"] == id)
            .map(|call| call["parent_call_id"].clone())
            .collect::<Vec<_>>();
        assert!(!parents.is_empty(), "{id} was shown");
        parents
    };
    assert!(parent(format!("{uuid}:c1")).iter().all(|p| p == "sub-b"));
    assert!(parent(format!("{uuid}:c2")).iter().all(|p| p == "sub-b"));
    assert!(parent(format!("{other}:c3")).iter().all(|p| p == "sub-a"));

    // Metadata arriving after the sole-subagent inference replaces it: the
    // conversation's later calls follow the named parent, and the inferred
    // one owns another conversation again.
    let calls = run_updates(vec![
        subagent("sub-a", "One"),
        json!({"sessionUpdate": "tool_call", "toolCallId": format!("{uuid}:d1"), "title": "Read file",
            "kind": "read", "status": "in_progress"}),
        subagent("sub-b", "Two"),
        json!({"sessionUpdate": "tool_call_update", "toolCallId": format!("{uuid}:d1"),
            "status": "completed", "_meta": {"parentToolUseId": "sub-b"}}),
        scoped_call(format!("{uuid}:d2"), json!({})),
        scoped_call(format!("{other}:d3"), json!({})),
        done("sub-a"),
        done("sub-b"),
        chunk("agent_message_chunk", "Done."),
    ]);
    let parent = |id: String| {
        calls
            .iter()
            .filter(|call| call["id"] == id)
            .map(|call| {
                call["parent_call_id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string()
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(parent(format!("{uuid}:d1")), ["sub-a", "sub-b"]);
    assert_eq!(parent(format!("{uuid}:d2")), ["sub-b"]);
    assert_eq!(parent(format!("{other}:d3")), ["sub-a"]);
}

#[test]
fn acp_diff_content_becomes_file_changes_beside_output_and_locations() {
    let dir = tempfile::tempdir().unwrap();
    let old = (1..=8).map(|n| format!("line {n}\n")).collect::<String>();
    let script = json!({
        "updates": [
            {"sessionUpdate": "tool_call", "toolCallId": "e1", "title": "Edit files", "kind": "edit",
             "status": "pending", "locations": [{"path": "/p/a.rs"}]},
            {"sessionUpdate": "tool_call_update", "toolCallId": "e1", "status": "completed", "content": [
                {"type": "content", "content": {"type": "text", "text": "Edited."}},
                {"type": "diff", "path": "/p/new.rs", "newText": "fn main() {}\n"},
                {"type": "diff", "path": "/p/a.rs", "oldText": old, "newText": "line 1\nline 2\nline 3\nline 4\nline 5\n"},
                {"type": "diff", "path": "/p/a.rs", "oldText": "x\ny", "newText": "x\nY\n"},
            ]},
            chunk("agent_message_chunk", "Done."),
        ],
    });
    let (result, seen) = run(&request(dir.path(), script, json!({})), |_| {});
    result.expect("turn");

    let completed = seen
        .iter()
        .find(|event| event.kind == TurnStreamEventKind::ToolCallCompleted)
        .and_then(|event| event.tool_call.clone())
        .expect("completed tool call");
    assert_eq!(completed["output"], "Edited.");
    assert_eq!(completed["file_paths"], json!(["/p/a.rs"]));
    // A new file as added lines; edits as line diffs with three lines of
    // context, in the order sent and one entry per diff.
    assert_eq!(
        completed["file_changes"],
        json!([
            {"path": "/p/new.rs", "diff": "+fn main() {}\n"},
            {"path": "/p/a.rs", "diff": "@@\n line 3\n line 4\n line 5\n-line 6\n-line 7\n-line 8\n"},
            {"path": "/p/a.rs", "diff": "@@\n x\n-y\n+Y\n"},
        ])
    );
}

#[test]
fn acp_permission_policy_answers_from_the_offered_options() {
    let option = |id: &str, kind: &str| json!({"optionId": id, "name": id, "kind": kind});
    let cases = [
        (
            "allow",
            vec![
                option("always", "allow_always"),
                option("no", "reject_once"),
            ],
            Some("always"),
        ),
        (
            "allow",
            vec![
                option("always", "allow_always"),
                option("once", "allow_once"),
            ],
            Some("once"),
        ),
        (
            "deny",
            vec![
                option("once", "allow_once"),
                option("never", "reject_always"),
            ],
            Some("never"),
        ),
        ("allow", vec![option("no", "reject_once")], None),
    ];
    for (policy, options, expected) in cases {
        let dir = tempfile::tempdir().unwrap();
        let script = json!({
            "permission": {
                "toolCall": {"toolCallId": "t1", "title": "Edit file"},
                "options": options,
            },
            "updates": [chunk("agent_message_chunk", "Asked.")],
        });
        let request = request(dir.path(), script, json!({"permission_policy": policy}));
        let (result, seen) = run(&request, |_| {});
        result.expect("turn");
        let reply = log(dir.path())
            .into_iter()
            .find(|entry| entry["received"]["id"] == "permission-1")
            .expect("permission reply")["received"]["result"]["outcome"]
            .clone();
        match expected {
            Some(option_id) => {
                assert_eq!(reply, json!({"outcome": "selected", "optionId": option_id}));
                assert!(other(&seen, "warning").is_empty());
            }
            None => {
                assert_eq!(reply, json!({"outcome": "cancelled"}));
                assert_eq!(
                    other(&seen, "warning").len(),
                    1,
                    "{policy}: refusal is visible"
                );
            }
        }
    }
}

#[test]
fn acp_interrupt_cancels_the_open_prompt_and_keeps_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let script = json!({
        "updates": [chunk("agent_message_chunk", "Working")],
        "await_cancel": "respond",
    });
    let request = request(dir.path(), script, json!({}));
    let (project, conversation) = (
        request.project_path.clone(),
        request.conversation_id.clone(),
    );
    let (result, seen) = run(&request, move |event| {
        if event.kind == TurnStreamEventKind::ContentDelta {
            assert!(acp::interrupt(&project, &conversation));
        }
    });
    let turn = result.expect("cancelled turn");
    assert_eq!(turn.stop_reason, StopReason::Cancelled);
    assert!(turn.record.is_some(), "a settled cancel keeps continuity");
    assert_eq!(turn.output.final_assistant_text, None);
    assert_eq!(received(dir.path(), "session/cancel").len(), 1);
    assert!(
        seen.iter()
            .all(|event| event.kind != TurnStreamEventKind::TurnCompleted),
        "the caller settles a cancelled turn"
    );
    assert!(!acp::interrupt(
        &request.project_path,
        &request.conversation_id
    ));
}

#[test]
fn acp_cancel_that_never_settles_stops_the_process_and_drops_continuity() {
    let dir = tempfile::tempdir().unwrap();
    let script = json!({
        "updates": [chunk("agent_message_chunk", "Working")],
        "await_cancel": "ignore",
    });
    let request = request(dir.path(), script, json!({}));
    let (project, conversation) = (
        request.project_path.clone(),
        request.conversation_id.clone(),
    );
    let (result, _) = run(&request, move |event| {
        if event.kind == TurnStreamEventKind::ContentDelta {
            acp::interrupt(&project, &conversation);
        }
    });
    let turn = result.expect("stopped turn");
    assert_eq!(turn.stop_reason, StopReason::Cancelled);
    assert!(turn.record.is_none());
    assert_eq!(turn.output.app_thread_id, None);
    assert!(turn.output.thread_resume_failure.is_some());
}

#[test]
fn acp_pinned_instructions_reach_every_harness() {
    let _env = super::test_support::ENV_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    // Exact bytes, including quoting, newlines and trailing whitespace.
    let instructions = "Be \"exact\".\nLine two\\n  \n";

    // Neither channel: instructions lead a fresh session and are only resent
    // once when instructions actually change, without discarding the session.
    let dir = tempfile::tempdir().unwrap();
    let mut no_channel = request(
        dir.path(),
        json!({
            "resume": true,
            "log_env": [
                "PATH",
                "SPARK_CONVERSATION_HANDLE",
                "SPARK_PROJECT_PATH",
                "SPARK_PROJECT_WORK_DIR",
                "SPARK_MISSION_ID",
                "SPARK_RUN_ID"
            ]
        }),
        json!({}),
    );
    no_channel.metadata.insert(
        AGENT_INSTRUCTIONS_METADATA_KEY.to_string(),
        json!(instructions),
    );
    no_channel.metadata.insert(
        CONVERSATION_HANDLE_METADATA_KEY.to_string(),
        json!("delicate-owl"),
    );
    no_channel.metadata.insert(
        spark_agent_adapter::PROJECT_PATH_METADATA_KEY.to_string(),
        json!("/repo/project"),
    );
    no_channel.metadata.insert(
        PROJECT_WORK_DIR_METADATA_KEY.to_string(),
        json!("/spark-home/projects/p/work"),
    );
    no_channel.metadata.insert(
        spark_agent_adapter::MISSION_ID_METADATA_KEY.to_string(),
        json!("mission-acp-1"),
    );
    let turn = run(&no_channel, |_| {}).0.expect("turn");
    assert!(received(dir.path(), "session/new")[0]["systemPrompt"].is_null());
    let prompt = received(dir.path(), "session/prompt")[0].to_string();
    assert!(
        prompt.contains("<instructions>") && prompt.contains("exact"),
        "{prompt}"
    );
    let startup_env = &log(dir.path())[0]["env"];
    assert_eq!(startup_env["SPARK_CONVERSATION_HANDLE"], "delicate-owl");
    assert_eq!(startup_env["SPARK_PROJECT_PATH"], "/repo/project");
    assert_eq!(
        startup_env["SPARK_PROJECT_WORK_DIR"],
        "/spark-home/projects/p/work"
    );
    assert_eq!(startup_env["SPARK_MISSION_ID"], "mission-acp-1");
    assert_eq!(startup_env["SPARK_RUN_ID"], "");
    let exe_dir = std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let child_path = startup_env["PATH"].as_str().unwrap_or_default();
    assert!(
        std::env::split_paths(child_path).any(|entry| entry.to_string_lossy() == exe_dir),
        "expected ACP child PATH to include {exe_dir}, got {child_path}"
    );
    let record = turn.record.unwrap();
    // Warm reuse with unchanged instructions: no repeated <instructions> block.
    run(&with_history(no_channel.clone(), &record), |_| {})
        .0
        .expect("warm reused");
    assert_eq!(launches(dir.path()), 1, "warm chat session is reused");
    let warm_prompt = received(dir.path(), "session/prompt")[1].to_string();
    assert!(!warm_prompt.contains("<instructions>"), "{warm_prompt}");

    // Warm reuse with changed instructions: keeps the live session and sends
    // the replacement instructions once.
    let updated_instructions = "Be concise.\nUpdated rule.";
    let mut warm_changed = no_channel.clone();
    warm_changed.metadata.insert(
        AGENT_INSTRUCTIONS_METADATA_KEY.to_string(),
        json!(updated_instructions),
    );
    let turn = run(&with_history(warm_changed.clone(), &record), |_| {})
        .0
        .expect("warm updated");
    assert_eq!(
        launches(dir.path()),
        1,
        "changed in-prompt instructions reuse the warm session"
    );
    let updated_record = turn.record.unwrap();
    assert_eq!(
        updated_record.instructions_sha256,
        Some(spark_common::project::sha256_hex(
            updated_instructions.as_bytes()
        ))
    );
    let warm_updated_prompt = received(dir.path(), "session/prompt")[2].to_string();
    assert!(
        warm_updated_prompt.contains("instructions changed")
            && warm_updated_prompt.contains("<instructions>")
            && warm_updated_prompt.contains("Updated rule."),
        "{warm_updated_prompt}"
    );
    // Next warm turn with the updated instructions does not resend them.
    run(&with_history(warm_changed.clone(), &updated_record), |_| {})
        .0
        .expect("warm steady after update");
    assert_eq!(launches(dir.path()), 1);
    let steady_prompt = received(dir.path(), "session/prompt")[3].to_string();
    assert!(!steady_prompt.contains("<instructions>"), "{steady_prompt}");

    // Cold resume with unchanged instructions: resumes without resending them.
    assert!(acp::close_session(
        &warm_changed.project_path,
        &warm_changed.conversation_id
    ));
    run(&with_history(warm_changed.clone(), &updated_record), |_| {})
        .0
        .expect("cold resumed");
    assert_eq!(received(dir.path(), "session/resume").len(), 1);
    assert_eq!(received(dir.path(), "session/new").len(), 1);
    let cold_prompt = received(dir.path(), "session/prompt")[4].to_string();
    assert!(!cold_prompt.contains("<instructions>"), "{cold_prompt}");

    // Cold resume with changed instructions: still resumes (no fresh reset) and
    // sends the new instructions once.
    assert!(acp::close_session(
        &warm_changed.project_path,
        &warm_changed.conversation_id
    ));
    let third_instructions = "Third version of instructions.";
    let mut cold_changed = warm_changed.clone();
    cold_changed.metadata.insert(
        AGENT_INSTRUCTIONS_METADATA_KEY.to_string(),
        json!(third_instructions),
    );
    let turn = run(&with_history(cold_changed, &updated_record), |_| {})
        .0
        .expect("cold resumed with updated instructions");
    assert_eq!(received(dir.path(), "session/resume").len(), 2);
    assert_eq!(received(dir.path(), "session/new").len(), 1);
    assert_eq!(turn.output.thread_resume_failure, None);
    let cold_updated_prompt = received(dir.path(), "session/prompt")[5].to_string();
    assert!(
        cold_updated_prompt.contains("instructions changed")
            && cold_updated_prompt.contains("<instructions>")
            && cold_updated_prompt.contains("Third version"),
        "{cold_updated_prompt}"
    );
    assert_eq!(
        turn.record.unwrap().instructions_sha256,
        Some(spark_common::project::sha256_hex(
            third_instructions.as_bytes()
        ))
    );

    // Instruction-free work runs on the same harness.
    let dir = tempfile::tempdir().unwrap();
    run(&request(dir.path(), json!({}), json!({})), |_| {})
        .0
        .expect("flow node");

    // Advertised systemPrompt carries them on session/new, never in the prompt.
    let dir = tempfile::tempdir().unwrap();
    let mut advertised = request(dir.path(), json!({"system_prompt": true}), json!({}));
    advertised.metadata.insert(
        AGENT_INSTRUCTIONS_METADATA_KEY.to_string(),
        json!(instructions),
    );
    let turn = run(&advertised, |_| {}).0.expect("turn");
    let new = &received(dir.path(), "session/new")[0];
    assert_eq!(new["systemPrompt"]["mode"], "append");
    assert_eq!(new["systemPrompt"]["content"][0]["text"], instructions);
    assert!(!received(dir.path(), "session/prompt")[0]
        .to_string()
        .contains("exact"));
    assert_eq!(
        turn.record.unwrap().instructions_sha256,
        Some(spark_common::project::sha256_hex(instructions.as_bytes()))
    );

    // A declared channel renders at the first launch; systemPrompt is never sent.
    let dir = tempfile::tempdir().unwrap();
    let script = json!({
        "system_prompt": true,
        "log_env": ["FAKE_TEXT", "FAKE_JSON"],
        "config_options": [{
            "id": "persona", "name": "Persona", "type": "select", "currentValue": "default",
            "options": [{"value": "default", "name": "Default"}, {"value": "Custom-Mode", "name": "Custom"}],
        }],
    });
    let mut channel = request(
        dir.path(),
        script,
        json!({"args": ["--acp"], "system_instructions": {
            "env": {
                "FAKE_TEXT": {"text": "{{instructions}}"},
                "FAKE_JSON": {"json": {"system": "{{instructions}}"}},
            },
            "args": ["{{instructions_file}}"],
            "config": {"persona": "Custom-Mode"},
        }}),
    );
    channel.metadata.insert(
        AGENT_INSTRUCTIONS_METADATA_KEY.to_string(),
        json!(instructions),
    );
    run(&channel, |_| {}).0.expect("turn");
    assert_eq!(launches(dir.path()), 1, "no relaunch during setup");
    let startup = &log(dir.path())[0];
    assert_eq!(startup["env"]["FAKE_TEXT"], instructions);
    let rendered: Value =
        serde_json::from_str(startup["env"]["FAKE_JSON"].as_str().unwrap()).unwrap();
    assert_eq!(rendered, json!({"system": instructions}));
    let argv = startup["argv"].as_array().unwrap();
    assert_eq!(argv[0], "--acp");
    assert_eq!(startup["files"][argv[1].as_str().unwrap()], instructions);
    assert!(received(dir.path(), "session/new")[0]
        .get("systemPrompt")
        .is_none());
    let set = received(dir.path(), "session/set_config_option");
    assert_eq!(set.len(), 1);
    assert_eq!(
        (set[0]["configId"].clone(), set[0]["value"].clone()),
        (json!("persona"), json!("Custom-Mode"))
    );
    assert!(!received(dir.path(), "session/prompt")[0]
        .to_string()
        .contains("exact"));
}

/// A declared channel's `PATH` follows Spark's tool directory, and the
/// harness, registered by bare name, is found and launched on that `PATH`.
#[test]
fn acp_channel_path_follows_sparks_tool_directory() {
    let _env = super::test_support::ENV_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let fake = Path::new(FAKE);
    let fake_dir = fake.parent().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut channel = request(
        dir.path(),
        json!({"log_env": ["PATH"]}),
        json!({
            "executable": fake.file_name().unwrap().to_str().unwrap(),
            "system_instructions": {"env": {
                "PATH": {"text": fake_dir},
                "FAKE_TEXT": {"text": "{{instructions}}"},
            }},
        }),
    );
    channel.metadata.insert(
        AGENT_INSTRUCTIONS_METADATA_KEY.to_string(),
        json!("Be brief."),
    );
    run(&channel, |_| {})
        .0
        .expect("the harness launches from the channel's PATH");
    let path = log(dir.path())[0]["env"]["PATH"]
        .as_str()
        .unwrap()
        .to_string();
    let entries = std::env::split_paths(&path).collect::<Vec<_>>();
    let exe_dir = std::env::current_exe().unwrap();
    assert_eq!(entries.len(), 2, "{path}");
    assert_eq!(entries[0], exe_dir.parent().unwrap(), "{path}");
    assert_eq!(entries[1], fake_dir, "{path}");
}

/// Spark's tool directory stays one PATH entry when its name holds `;`, the
/// Windows separator, so agent shells and ACP lookup find the tools beside
/// Spark: a harness installed there launches by bare name. Spark's directory
/// is the running binary's, so a link to this binary runs in it as a child.
#[test]
fn acp_finds_a_harness_beside_spark_in_a_directory_named_with_a_semicolon() {
    const CHILD: &str = "SPARK_SEMICOLON_INSTALL_CONTRACT";
    let agent = format!("beside-spark-agent{}", std::env::consts::EXE_SUFFIX);
    if std::env::var_os(CHILD).is_none() {
        let temp = tempfile::tempdir().unwrap();
        let install = temp.path().join("Spark;beta");
        std::fs::create_dir(&install).unwrap();
        let exe = std::env::current_exe().unwrap();
        let spark = install.join(exe.file_name().unwrap());
        for (from, to) in [
            (exe.as_path(), &spark),
            (Path::new(FAKE), &install.join(&agent)),
        ] {
            std::fs::hard_link(from, to)
                .or_else(|_| std::fs::copy(from, to).map(drop))
                .unwrap();
        }
        // Cross-filesystem copy fallback can briefly hit ETXTBSY on Linux if a
        // parallel test forks while the writable fd is open and has not exec'd yet.
        let output = (0..20)
            .find_map(|attempt| {
                match std::process::Command::new(&spark)
                    .args([
                        "--exact",
                        "acp_contracts::acp_finds_a_harness_beside_spark_in_a_directory_named_with_a_semicolon",
                    ])
                    .env(CHILD, "1")
                    .output()
                {
                    Err(error)
                        if error.kind() == std::io::ErrorKind::ExecutableFileBusy
                            && attempt < 19 =>
                    {
                        std::thread::sleep(std::time::Duration::from_millis(25));
                        None
                    }
                    result => Some(result),
                }
            })
            .expect("retry loop yields")
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let install =
        spark_common::paths::canonicalize_clean(std::env::current_exe().unwrap().parent().unwrap())
            .unwrap();
    let elsewhere = install.parent().unwrap().join("elsewhere");
    let path = spark_agent_adapter::codex_app_server::spark_agent_environment(Some(
        elsewhere.to_str().unwrap(),
    ))
    .into_iter()
    .find(|(key, _)| key == "PATH")
    .unwrap()
    .1;
    assert_eq!(
        std::env::split_paths(&path).collect::<Vec<_>>(),
        [install.clone(), elsewhere],
        "{path:?}"
    );

    let dir = tempfile::tempdir().unwrap();
    let beside = request(
        dir.path(),
        json!({"log_env": ["PATH"]}),
        json!({"executable": agent}),
    );
    run(&beside, |_| {})
        .0
        .expect("the harness beside Spark launches");
    let path = log(dir.path())[0]["env"]["PATH"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(std::env::split_paths(&path).next(), Some(install), "{path}");
}

#[test]
fn acp_unsupported_settings_fail_before_the_prompt() {
    let options = json!([{
        "id": "model", "name": "Model", "category": "model", "type": "select",
        "currentValue": "small",
        "options": [{"value": "small", "name": "Small"}, {"value": "Large-1", "name": "Large"}],
    }]);

    let dir = tempfile::tempdir().unwrap();
    let mut plan = request(dir.path(), json!({}), json!({}));
    plan.chat_mode = Some("plan".to_string());
    assert!(run(&plan, |_| {}).0.err().unwrap().contains("Plan mode"));
    assert_eq!(launches(dir.path()), 0);

    let dir = tempfile::tempdir().unwrap();
    let mut effort = request(dir.path(), json!({"config_options": options}), json!({}));
    effort.reasoning_effort = Some("high".to_string());
    let error = run(&effort, |_| {}).0.err().expect("no effort selection");
    assert!(error.contains("reasoning effort"), "{error}");
    assert!(received(dir.path(), "session/prompt").is_empty());

    let dir = tempfile::tempdir().unwrap();
    let mut unknown = request(dir.path(), json!({"config_options": options}), json!({}));
    unknown.model = Some("huge".to_string());
    assert!(run(&unknown, |_| {}).0.err().unwrap().contains("\"huge\""));
    assert!(received(dir.path(), "session/prompt").is_empty());

    let dir = tempfile::tempdir().unwrap();
    let mut model = request(dir.path(), json!({"config_options": options}), json!({}));
    model.model = Some("Large-1".to_string());
    run(&model, |_| {}).0.expect("turn");
    let set = received(dir.path(), "session/set_config_option");
    assert_eq!(
        (set[0]["configId"].clone(), set[0]["value"].clone()),
        (json!("model"), json!("Large-1"))
    );
    assert_eq!(received(dir.path(), "session/prompt").len(), 1);
}

/// Session controls apply by exact config and value ID after model and effort,
/// only for the harness they were chosen for, and fail before the prompt
/// when the harness no longer offers them.
#[test]
fn acp_session_controls_apply_exactly_for_their_harness_and_fail_when_stale() {
    let options = json!([
        {"id": "model", "name": "Model", "category": "model", "type": "select", "currentValue": "small",
         "options": [{"value": "small", "name": "Small"}, {"value": "Large-1", "name": "Large"}]},
        {"id": "effort", "name": "Effort", "category": "thought_level", "type": "select", "currentValue": "Low",
         "options": [{"value": "Low", "name": "Low"}, {"value": "High", "name": "High"}]},
        {"id": "approval", "name": "Approval", "category": "mode", "type": "select", "currentValue": "ask",
         "options": [
            {"group": "manual", "name": "Manual", "options": [{"value": "ask", "name": "Ask"}]},
            {"group": "auto", "name": "Automatic", "options": [{"value": "Auto/Edit", "name": "Auto edit"}]},
         ]},
        {"id": "verbose", "name": "Verbose", "type": "boolean", "currentValue": false},
    ]);
    let turn = |dir: &Path, provider: &str, controls: Value| {
        let mut request = request(dir, json!({"config_options": options}), json!({}));
        request.model = Some("Large-1".to_string());
        request.reasoning_effort = Some("High".to_string());
        request
            .metadata
            .get_mut("spark.execution.settings")
            .unwrap()["model_settings"] = json!({"provider": provider, "session_config": controls});
        run(&request, |_| {}).0
    };
    let applied = |dir: &Path| {
        received(dir, "session/set_config_option")
            .iter()
            .map(|set| json!([set["configId"], set["value"]]))
            .collect::<Vec<_>>()
    };

    let dir = tempfile::tempdir().unwrap();
    turn(dir.path(), "acp:fake", json!({"approval": "Auto/Edit"})).expect("turn");
    assert_eq!(
        applied(dir.path()),
        [
            json!(["model", "Large-1"]),
            json!(["effort", "High"]),
            json!(["approval", "Auto/Edit"])
        ]
    );
    assert_eq!(received(dir.path(), "session/prompt").len(), 1);

    for (controls, expected) in [
        (
            json!({"approval": "auto/edit"}),
            "does not offer the value \"auto/edit\"; it offers [\"ask\", \"Auto/Edit\"]",
        ),
        (
            json!({"retired": "on"}),
            "offers no config option \"retired\"",
        ),
        (json!({"verbose": "true"}), "\"verbose\""),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let error = turn(dir.path(), "acp:fake", controls)
            .err()
            .expect("stale control fails");
        assert!(error.contains(expected), "{error}");
        assert!(received(dir.path(), "session/prompt").is_empty());
    }

    // Choosing the mode resets the model, or drops the effort: an earlier
    // explicit selection no longer holds, so nothing is prompted.
    let mut reset = options.clone();
    reset[0]["currentValue"] = json!("small");
    reset[1]["currentValue"] = json!("High");
    let mut dropped = options.clone();
    dropped[0]["currentValue"] = json!("Large-1");
    dropped.as_array_mut().unwrap().remove(1);
    for (acknowledged, expected) in [
        (
            reset,
            "config option \"model\" is \"small\" after the later selections, not the selected \"Large-1\"",
        ),
        (
            dropped,
            "no longer offers config option \"effort\" after the later selections",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut request = request(
            dir.path(),
            json!({"config_options": options, "on_set": {"approval=Auto/Edit": acknowledged}}),
            json!({}),
        );
        request.model = Some("Large-1".to_string());
        request.reasoning_effort = Some("High".to_string());
        request
            .metadata
            .get_mut("spark.execution.settings")
            .unwrap()["model_settings"] =
            json!({"provider": "acp:fake", "session_config": {"approval": "Auto/Edit"}});
        let error = run(&request, |_| {}).0.err().expect("a replaced selection fails");
        assert!(error.contains(expected), "{error}");
        assert_eq!(applied(dir.path()).len(), 3);
        assert!(received(dir.path(), "session/prompt").is_empty());
    }

    let dir = tempfile::tempdir().unwrap();
    turn(dir.path(), "acp:other", json!({"approval": "gone"})).expect("another harness's controls");
    assert_eq!(
        applied(dir.path()),
        [json!(["model", "Large-1"]), json!(["effort", "High"])]
    );
}

#[test]
fn acp_failures_propagate_without_a_second_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let crash = request(
        dir.path(),
        json!({"exit_on_prompt": {"code": 7, "stderr": "fatal: model unavailable"}}),
        json!({}),
    );
    let error = run(&crash, |_| {}).0.err().expect("crash fails");
    assert!(error.contains("fatal: model unavailable"), "{error}");

    let dir = tempfile::tempdir().unwrap();
    // A line that is not JSON-RPC ends the turn, even with an answer to follow.
    let malformed = request(
        dir.path(),
        json!({"malformed_on_prompt": true, "updates": [chunk("agent_message_chunk", "Fine.")]}),
        json!({}),
    );
    let error = run(&malformed, |_| {})
        .0
        .err()
        .expect("malformed output fails");
    assert!(error.contains("malformed protocol output"), "{error}");
    assert_eq!(received(dir.path(), "session/prompt").len(), 1);

    let dir = tempfile::tempdir().unwrap();
    let refused = request(
        dir.path(),
        json!({"prompt_error": {"code": -32603, "message": "upstream broke"}}),
        json!({}),
    );
    let error = run(&refused, |_| {}).0.err().expect("prompt error fails");
    assert!(error.contains("upstream broke"), "{error}");
    assert_eq!(
        received(dir.path(), "session/prompt").len(),
        1,
        "never retried"
    );

    let dir = tempfile::tempdir().unwrap();
    let old = request(dir.path(), json!({"protocol_version": 2}), json!({}));
    assert!(run(&old, |_| {})
        .0
        .err()
        .unwrap()
        .contains("protocol version"));

    let dir = tempfile::tempdir().unwrap();
    let missing = request(
        dir.path(),
        json!({}),
        json!({"executable": "/nonexistent/acp-agent"}),
    );
    assert!(run(&missing, |_| {}).0.err().unwrap().contains("not found"));
}

/// A record matching what `request` would establish for `dir`.
fn saved(dir: &Path, request: &AgentTurnRequest, session_id: &str) -> AcpSessionRecord {
    let harness: spark_common::agent_settings::AcpHarness = serde_json::from_value(
        request.metadata["spark.execution.settings"]["configuration"]["agents"]["acp_harnesses"]
            ["fake"]
            .clone(),
    )
    .unwrap();
    AcpSessionRecord {
        harness: "fake".to_string(),
        session_id: session_id.to_string(),
        cwd: spark_common::paths::canonicalize_clean(dir)
            .unwrap()
            .to_string_lossy()
            .into_owned(),
        configuration_generation: acp::launch_generation(&harness, Default::default()),
        instructions_sha256: None,
    }
}

fn with_history(mut request: AgentTurnRequest, record: &AcpSessionRecord) -> AgentTurnRequest {
    request.history = vec![
        HistoryTurn::User(UserTurn::new("Earlier question")),
        HistoryTurn::Assistant(AssistantTurn::new("Earlier answer")),
    ];
    request.metadata.extend(record.to_metadata());
    request
}

#[test]
fn acp_continuity_resumes_matching_sessions_and_resets_once_otherwise() {
    // The inherited environment is part of a launch's identity.
    let _env = super::test_support::ENV_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    // Resume: same session, no history re-sent.
    let dir = tempfile::tempdir().unwrap();
    let base = request(dir.path(), json!({"resume": true, "load": true}), json!({}));
    let record = saved(dir.path(), &base, "Mixed-Case-Session");
    let turn = run(&with_history(base, &record), |_| {})
        .0
        .expect("resumed");
    assert_eq!(
        received(dir.path(), "session/resume")[0]["sessionId"],
        "Mixed-Case-Session"
    );
    assert!(received(dir.path(), "session/load").is_empty());
    assert!(received(dir.path(), "session/new").is_empty());
    assert_eq!(turn.record.as_ref(), Some(&record));
    assert_eq!(turn.output.thread_resume_failure, None);
    assert!(!received(dir.path(), "session/prompt")[0]
        .to_string()
        .contains("Earlier"));

    // Load: replayed history is not reported again.
    let dir = tempfile::tempdir().unwrap();
    let base = request(
        dir.path(),
        json!({"load": true, "replay": [chunk("agent_message_chunk", "Replayed")],
               "updates": [chunk("agent_message_chunk", "Fresh")]}),
        json!({}),
    );
    let record = saved(dir.path(), &base, "s-1");
    let (result, seen) = run(&with_history(base, &record), |_| {});
    let turn = result.expect("loaded");
    assert_eq!(received(dir.path(), "session/load").len(), 1);
    assert!(seen
        .iter()
        .all(|event| event.content_delta.as_deref() != Some("Replayed")));
    assert_eq!(turn.output.final_assistant_text.as_deref(), Some("Fresh"));

    // Rejected resume: one explicit reset, then one fresh session with history.
    let dir = tempfile::tempdir().unwrap();
    let base = request(
        dir.path(),
        json!({"resume": true, "resume_error": {"code": -32002, "message": "gone"}}),
        json!({}),
    );
    let record = saved(dir.path(), &base, "s-1");
    let (result, seen) = run(&with_history(base, &record), |_| {});
    let turn = result.expect("fresh fallback");
    let reset = other(&seen, "continuity_reset");
    assert_eq!(reset.len(), 1);
    let reset_at = seen.iter().position(|event| event == &reset[0]).unwrap();
    let established_at = seen
        .iter()
        .position(|event| event.kind == TurnStreamEventKind::Other("session_established".into()))
        .unwrap();
    assert!(reset_at < established_at, "reset precedes fresh setup");
    assert_eq!(received(dir.path(), "session/new").len(), 1);
    let failure = turn.output.thread_resume_failure.expect("continuity reset");
    assert_eq!(failure.error_code.as_deref(), Some("thread_resume_failure"));
    let prompt = received(dir.path(), "session/prompt")[0].to_string();
    assert!(
        prompt.contains("Earlier question") && prompt.contains("Earlier answer"),
        "{prompt}"
    );

    // Changed configuration: no resume attempt at all.
    let dir = tempfile::tempdir().unwrap();
    let base = request(dir.path(), json!({"resume": true}), json!({}));
    let mut record = saved(dir.path(), &base, "s-1");
    record.configuration_generation = "older".to_string();
    let turn = run(&with_history(base, &record), |_| {}).0.expect("fresh");
    assert!(received(dir.path(), "session/resume").is_empty());
    assert_eq!(received(dir.path(), "session/new").len(), 1);
    assert!(turn.output.thread_resume_failure.is_some());

    // No restore capability: reset rather than a silent new session.
    let dir = tempfile::tempdir().unwrap();
    let base = request(dir.path(), json!({}), json!({}));
    let record = saved(dir.path(), &base, "s-1");
    let turn = run(&with_history(base, &record), |_| {}).0.expect("fresh");
    assert!(turn
        .output
        .thread_resume_failure
        .unwrap()
        .message
        .contains("cannot resume"));

    // A login requirement is a setup failure, never a fresh retry.
    let dir = tempfile::tempdir().unwrap();
    let base = request(
        dir.path(),
        json!({"resume": true, "resume_error": {"code": -32000, "message": "auth"}}),
        json!({}),
    );
    let record = saved(dir.path(), &base, "s-1");
    let error = run(&with_history(base, &record), |_| {})
        .0
        .err()
        .expect("auth");
    assert!(error.contains("needs you to sign in"), "{error}");
    assert!(received(dir.path(), "session/new").is_empty());
}

#[test]
fn acp_fresh_session_bounds_replayed_history_and_preserves_current_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let mut req = request(dir.path(), json!({}), json!({}));
    req.metadata.insert(
        AGENT_INSTRUCTIONS_METADATA_KEY.to_string(),
        json!("Workspace instructions."),
    );
    req.prompt = "Did you push main?".to_string();
    for i in 0..30 {
        let padding = "x".repeat(1_200);
        req.history.push(HistoryTurn::User(UserTurn::new(format!(
            "old-user-{i} {padding}"
        ))));
        req.history
            .push(HistoryTurn::Assistant(AssistantTurn::new(format!(
                "old-assistant-{i} {padding}"
            ))));
    }
    run(&req, |_| {}).0.expect("fresh turn");
    let prompts = received(dir.path(), "session/prompt");
    let prompt_text = prompts[0]["prompt"][0]["text"]
        .as_str()
        .expect("prompt text");
    assert!(
        prompt_text.len() <= 36 * 1024,
        "expected bounded fresh prompt <= 36 KiB, got {} bytes",
        prompt_text.len()
    );
    assert!(prompt_text.contains("<instructions>"), "{prompt_text}");
    assert!(prompt_text.contains("earlier turns omitted"));
    assert!(!prompt_text.contains("old-user-0 "));
    assert!(prompt_text.contains("old-assistant-29 "));
    assert!(prompt_text.ends_with("\n\n---\n\nDid you push main?"));
}

/// Two runs of one flow node at once each get their own process and
/// session; a harness with no instruction channel still runs flow nodes,
/// which carry no pinned instructions, but never utility calls.
#[test]
fn acp_parallel_runs_of_one_flow_node_keep_separate_sessions() {
    use spark_agent_adapter::{
        run_utility_call, CodergenBackend, CodergenBackendRequest, CodergenBackendResponse,
        RustLlmCodergenBackend, UtilityCall,
    };

    let dir = tempfile::tempdir().unwrap();
    let gate = dir.path().join("gate");
    let script = json!({"gate": gate, "updates": [chunk("agent_message_chunk", "Reviewed.")]});
    let base = request(dir.path(), script, json!({}));
    let node = |run_id: &str| {
        let mut metadata = base.metadata.clone();
        metadata.insert("spark.runtime.run_id".to_string(), json!(run_id));
        CodergenBackendRequest {
            node_id: "review".to_string(),
            prompt: "Review it.".to_string(),
            provider: "acp:fake".to_string(),
            project_path: Some(dir.path().to_path_buf()),
            metadata,
            ..CodergenBackendRequest::default()
        }
    };
    let runs = ["run-a", "run-b"].map(|run_id| {
        let request = node(run_id);
        std::thread::spawn(move || RustLlmCodergenBackend::new().run(request))
    });
    // Both prompts are open at once before either may finish.
    let waited = std::time::Instant::now();
    while received(dir.path(), "session/prompt").len() < 2 {
        assert!(
            waited.elapsed() < std::time::Duration::from_secs(10),
            "both runs prompt"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    std::fs::write(&gate, "").unwrap();
    for run in runs {
        let output = run.join().unwrap().expect("node turn");
        assert_eq!(
            output.response,
            CodergenBackendResponse::Text("Reviewed.".to_string())
        );
        assert!(AcpSessionRecord::from_metadata(&output.resume_metadata).is_some());
        assert!(output.events.iter().any(|event| matches!(
            event,
            spark_agent_adapter::CodergenStreamEvent::RequestCompleted { provider, .. }
                if provider == "acp:fake"
        )));
    }
    assert_eq!(launches(dir.path()), 2);
    assert!(received(dir.path(), "session/new")
        .iter()
        .all(|params| params.get("systemPrompt").is_none()));

    let error = run_utility_call(&UtilityCall {
        provider: Some("acp:fake".to_string()),
        model: None,
        reasoning_effort: None,
        instructions: "Summarize.".to_string(),
        input: "Text.".to_string(),
        metadata: base.metadata.clone(),
        timeout: std::time::Duration::from_secs(5),
    })
    .expect_err("utility calls need a utility-capable provider");
    assert!(error.contains("does not run utility calls"), "{error}");
}

/// The public chat backend over `request`, collecting what its sink saw.
fn chat(
    request: AgentTurnRequest,
    on_event: impl Fn(&TurnStreamEvent) + Send + Sync + 'static,
) -> (
    Result<spark_agent_adapter::AgentTurnOutput, spark_agent_adapter::AgentError>,
    Vec<TurnStreamEvent>,
) {
    use spark_agent_adapter::{AgentTurnBackend, RustLlmAgentTurnBackend};
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink: AgentTurnEventSink = {
        let seen = Arc::clone(&seen);
        Arc::new(move |event: TurnStreamEvent| {
            on_event(&event);
            seen.lock().unwrap().push(event);
        })
    };
    let backend = RustLlmAgentTurnBackend::new();
    let result = backend.run_turn_with_event_sink(request, Some(sink));
    let seen = seen.lock().unwrap().clone();
    (result, seen)
}

fn interrupt_chat(project: &str, conversation: &str) -> bool {
    use spark_agent_adapter::{AgentTurnBackend, RustLlmAgentTurnBackend};
    RustLlmAgentTurnBackend::new().interrupt_turn(project, conversation)
}

fn terminals(events: &[TurnStreamEvent]) -> Vec<Option<String>> {
    events
        .iter()
        .filter(|event| event.kind == TurnStreamEventKind::TurnCompleted)
        .map(|event| event.status.clone())
        .collect()
}

fn agents(request: &mut AgentTurnRequest) -> &mut Value {
    &mut request
        .metadata
        .get_mut("spark.execution.settings")
        .unwrap()["configuration"]["agents"]
}

#[test]
fn acp_chat_cancel_settles_once_and_explicit_reasoning_controls_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let script = json!({
        "updates": [chunk("agent_message_chunk", "Working")],
        "await_cancel": "respond",
    });
    let cancelled = request(dir.path(), script, json!({}));
    let (project, conversation) = (
        cancelled.project_path.clone(),
        cancelled.conversation_id.clone(),
    );
    let (result, seen) = chat(cancelled, move |event| {
        if event.kind == TurnStreamEventKind::ContentDelta {
            assert!(interrupt_chat(&project, &conversation));
        }
    });
    let output = result.expect("stopped turn");
    assert_eq!(terminals(&seen), [Some("interrupted".to_string())]);
    assert_eq!(terminals(&output.events), [Some("interrupted".to_string())]);

    for (key, value) in [("reasoning_summary", json!("auto"))] {
        let dir = tempfile::tempdir().unwrap();
        let mut request = request(dir.path(), json!({}), json!({}));
        request
            .metadata
            .get_mut("spark.execution.settings")
            .unwrap()["model_settings"] = json!({"provider": "acp:fake", key: value});
        let error = chat(request, |_| {}).0.err().expect("refused").message;
        assert!(error.contains(key), "{error}");
        assert_eq!(launches(dir.path()), 0, "{key} is refused before launch");
    }
}

#[test]
fn acp_chat_starts_fresh_when_the_inherited_environment_changes() {
    let _env = super::test_support::ENV_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let script = json!({"resume": true, "updates": [chunk("agent_message_chunk", "Hi.")]});
    let mut first = request(dir.path(), script, json!({}));
    agents(&mut first)["environment_inheritance"] = json!("inherit_all");
    let mut second = first.clone();
    let (result, seen) = chat(first, |_| {});
    result.expect("first turn");
    let record: AcpSessionRecord = serde_json::from_value(
        other(&seen, "session_established")[0]
            .details
            .clone()
            .unwrap(),
    )
    .unwrap();

    second.metadata.extend(record.to_metadata());
    let output = chat(second.clone(), |_| {}).0.expect("same settings");
    assert_eq!(
        launches(dir.path()),
        1,
        "same settings reuse the live session"
    );
    assert_eq!(received(dir.path(), "session/resume").len(), 0);
    assert!(output.thread_resume_failure.is_none());

    agents(&mut second)["environment_inheritance"] = json!("inherit_none");
    let output = chat(second, |_| {}).0.expect("fresh session");
    assert_eq!(launches(dir.path()), 2, "changed environment relaunches");
    assert_eq!(
        received(dir.path(), "session/resume").len(),
        0,
        "never resumed"
    );
    assert_eq!(received(dir.path(), "session/new").len(), 2);
    assert!(output.thread_resume_failure.is_some());
}

/// A sink that stops taking events neither holds back cancellation nor lets
/// the harness's output queue up without bound.
#[cfg(unix)]
#[test]
fn acp_blocked_sink_keeps_cancellation_independent_and_gets_every_update() {
    let exists = |path: &Path| path.exists();
    let wait = |what: &str, done: &dyn Fn() -> bool| {
        let started = std::time::Instant::now();
        while !done() {
            assert!(
                started.elapsed() < std::time::Duration::from_secs(10),
                "{what}"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    };
    let blocking = |dir: &Path| {
        let (entered, release) = (dir.join("entered"), dir.join("release"));
        move |event: &TurnStreamEvent| {
            if event.kind == TurnStreamEventKind::ContentDelta && !entered.exists() {
                std::fs::write(&entered, "").unwrap();
                while !release.exists() {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            }
        }
    };

    // Cancellation reaches the harness while the sink is blocked.
    let dir = tempfile::tempdir().unwrap();
    let script = json!({
        "updates": [chunk("agent_message_chunk", "Working")],
        "await_cancel": "respond",
    });
    let cancelled = request(dir.path(), script, json!({}));
    let (project, conversation) = (
        cancelled.project_path.clone(),
        cancelled.conversation_id.clone(),
    );
    let turn = std::thread::spawn({
        let sink = blocking(dir.path());
        move || chat(cancelled, sink)
    });
    wait("the sink blocks", &|| exists(&dir.path().join("entered")));
    assert!(interrupt_chat(&project, &conversation));
    wait("cancel is sent", &|| {
        received(dir.path(), "session/cancel").len() == 1
    });
    std::fs::write(dir.path().join("release"), "").unwrap();
    let (result, _) = turn.join().unwrap();
    let output = result.expect("cancelled turn");
    assert_eq!(terminals(&output.events), [Some("interrupted".to_string())]);

    // A sink far behind still gets every update, and the turn succeeds.
    let dir = tempfile::tempdir().unwrap();
    let updates = (0..400)
        .map(|n| chunk("agent_message_chunk", &format!("{n} ")))
        .collect::<Vec<_>>();
    let flooding = request(dir.path(), json!({"updates": updates}), json!({}));
    let turn = std::thread::spawn({
        let sink = blocking(dir.path());
        move || chat(flooding, sink)
    });
    wait("the sink blocks", &|| exists(&dir.path().join("entered")));
    // Lets the burst pile up behind the blocked sink; passes either way.
    std::thread::sleep(std::time::Duration::from_millis(200));
    std::fs::write(dir.path().join("release"), "").unwrap();
    let (result, seen) = turn.join().unwrap();
    result.expect("a slow sink does not fail the turn");
    let chunks = seen
        .iter()
        .filter(|event| event.kind == TurnStreamEventKind::ContentDelta)
        .count();
    assert_eq!(chunks, 400);
}

// ---- forms ----------------------------------------------------------------

fn form_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "name": {"type": "string", "title": "Name", "minLength": 1},
            "count": {"type": "integer", "minimum": 0},
            "agree": {"type": "boolean", "default": true},
            "color": {"type": "string", "enum": ["red", "green"]},
            "tags": {"type": "array", "items": {"type": "string", "enum": ["a", "b"]}},
        },
        "required": ["name", "count", "agree"],
    })
}

fn form(extra: Value) -> Value {
    let mut form = json!({"params": {
        "mode": "form",
        "message": "Pick the details.",
        "requestedSchema": form_schema(),
    }});
    form.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    form
}

fn typed_reply() -> spark_common::forms::FormReply {
    serde_json::from_value(json!({
        "action": "accept",
        "content": {"name": "x", "count": 0, "agree": false, "tags": []},
    }))
    .unwrap()
}

/// Form requests the sink saw, as `(status, request)`.
fn forms_seen(events: &[TurnStreamEvent]) -> Vec<(String, Value)> {
    events
        .iter()
        .filter(|event| event.kind == TurnStreamEventKind::RequestUserInputRequested)
        .map(|event| {
            let request = event.request_user_input.clone().unwrap();
            let status = request["status"].as_str().unwrap_or("pending").to_string();
            (status, request)
        })
        .collect()
}

/// What Spark replied to the fake's request `id`.
fn reply_to(dir: &Path, id: &str) -> Vec<Value> {
    log(dir)
        .into_iter()
        .filter(|entry| entry["received"]["id"] == id && entry["received"].get("method").is_none())
        .map(|entry| entry["received"].clone())
        .collect()
}

#[test]
fn acp_chat_form_reaches_its_live_turn_once_with_typed_values() {
    let dir = tempfile::tempdir().unwrap();
    let request = request(dir.path(), json!({"forms": [form(json!({}))]}), json!({}));
    let (project, conversation) = (
        request.project_path.clone(),
        request.conversation_id.clone(),
    );
    let delivered = Arc::new(Mutex::new(Vec::new()));
    let (result, seen) = run(&request, {
        let delivered = Arc::clone(&delivered);
        move |event| {
            let Some(asked) = &event.request_user_input else {
                return;
            };
            let id = asked["request_id"].as_str().unwrap();
            let mut delivered = delivered.lock().unwrap();
            delivered.push(acp::answer(
                &project,
                &conversation,
                "acp-form-stale",
                typed_reply(),
            ));
            delivered.push(acp::answer(&project, &conversation, id, typed_reply()));
            // A duplicate reply finds nothing pending.
            delivered.push(acp::answer(
                &project,
                &conversation,
                id,
                spark_common::forms::FormReply::Decline,
            ));
        }
    });
    assert_eq!(
        result.expect("answered turn").stop_reason,
        StopReason::EndTurn
    );
    assert_eq!(*delivered.lock().unwrap(), [false, true, false]);
    let forms = forms_seen(&seen);
    assert_eq!(forms.len(), 1, "an answered form never expires: {forms:?}");
    let (status, asked) = &forms[0];
    assert_eq!(status, "pending");
    assert!(asked["request_id"]
        .as_str()
        .unwrap()
        .starts_with("acp-form-"));
    assert_eq!(asked["questions"], json!([]));
    // The form shows people the Spark request ID their reply answers.
    assert_eq!(
        asked["form"],
        json!({
            "request_id": asked["request_id"],
            "harness": "acp:fake",
            "harness_label": "Fake ACP",
            "message": "Pick the details.",
            "schema": form_schema(),
        })
    );
    let event = seen
        .iter()
        .find(|event| event.request_user_input.is_some())
        .unwrap();
    let correlation = event.details.as_ref().unwrap();
    assert_eq!(correlation["session_id"], "fake-session");
    assert_eq!(correlation["rpc_request_id"], "form-1");
    assert!(correlation["connection"]
        .as_str()
        .is_some_and(|id| !id.is_empty()));
    assert!(event.source.app_turn_id.is_some(), "tied to its prompt");
    assert_eq!(
        reply_to(dir.path(), "form-1"),
        [json!({"jsonrpc": "2.0", "id": "form-1", "result": {
            "action": "accept",
            "content": {"name": "x", "count": 0, "agree": false, "tags": []},
        }})],
        "false, zero and an empty selection reach the harness as typed; omitted fields stay omitted"
    );
    let id = asked["request_id"].as_str().unwrap();
    assert!(
        !acp::answer(
            &request.project_path,
            &request.conversation_id,
            id,
            typed_reply()
        ),
        "an ended turn's form is never revived"
    );
}

#[test]
fn acp_pending_forms_expire_on_cancel_withdrawal_and_connection_loss() {
    // An interrupt cancels the form with the harness, then the prompt.
    let dir = tempfile::tempdir().unwrap();
    let script = json!({"forms": [form(json!({}))], "await_cancel": "respond"});
    let request = request(dir.path(), script, json!({}));
    let (project, conversation) = (
        request.project_path.clone(),
        request.conversation_id.clone(),
    );
    let (result, seen) = run(&request, move |event| {
        if event.request_user_input.is_some() && event.status.is_none() {
            assert!(acp::interrupt(&project, &conversation));
        }
    });
    assert_eq!(
        result.expect("cancelled turn").stop_reason,
        StopReason::Cancelled
    );
    assert_eq!(
        reply_to(dir.path(), "form-1")[0]["result"],
        json!({"action": "cancel"})
    );
    assert_eq!(received(dir.path(), "session/cancel").len(), 1);
    let forms = forms_seen(&seen);
    let statuses = forms
        .iter()
        .map(|(status, _)| status.as_str())
        .collect::<Vec<_>>();
    assert_eq!(statuses, ["pending", "expired"]);
    assert_eq!(forms[0].1["request_id"], forms[1].1["request_id"]);

    // The harness withdraws its own request.
    let dir = tempfile::tempdir().unwrap();
    let script = json!({"forms": [form(json!({"withdraw": true}))]});
    let (result, seen) = run(&request_in(dir.path(), script), |_| {});
    assert_eq!(
        result.expect("finished turn").stop_reason,
        StopReason::EndTurn
    );
    let statuses = forms_seen(&seen)
        .into_iter()
        .map(|(status, _)| status)
        .collect::<Vec<_>>();
    assert_eq!(statuses, ["pending", "expired"]);
    assert!(reply_to(dir.path(), "form-1")[0].get("error").is_some());

    // The connection is lost while the form waits.
    let dir = tempfile::tempdir().unwrap();
    let crash = dir.path().join("crash");
    let script = json!({"forms": [form(json!({"exit": crash}))]});
    let (result, seen) = run(&request_in(dir.path(), script), move |event| {
        if event.request_user_input.is_some() {
            std::fs::write(&crash, "").unwrap();
        }
    });
    result.err().expect("a lost connection fails the turn");
    let statuses = forms_seen(&seen)
        .into_iter()
        .map(|(status, _)| status)
        .collect::<Vec<_>>();
    assert_eq!(statuses, ["pending", "expired"]);
}

fn request_in(dir: &Path, script: Value) -> AgentTurnRequest {
    request(dir, script, json!({}))
}

#[test]
fn acp_sdk_shaped_form_is_asked_as_sent_and_answered_exactly() {
    use agent_client_protocol::v1::schema::{
        CreateElicitationResponse, ElicitationSchema, EnumOption, IntegerPropertySchema,
        MultiSelectItems, MultiSelectPropertySchema, StringPropertySchema, TitledMultiSelectItems,
    };
    use spark_common::forms::check_reply;
    let meta = serde_json::Map::from_iter([("origin".to_string(), json!("sdk"))]);
    let option = |value: &str, title: &str| {
        EnumOption::new(value, title)
            .description(format!("About {title}"))
            .meta(meta.clone())
    };
    let mut tags = MultiSelectPropertySchema::titled(Vec::new()).max_items(2);
    tags.items = MultiSelectItems::Titled(
        TitledMultiSelectItems::new(vec![option("a", "A"), option("b", "B")]).meta(meta.clone()),
    );
    let sdk = ElicitationSchema::new()
        .property(
            "plan",
            StringPropertySchema::new()
                .title("Plan")
                .one_of(vec![option("free", "Free"), option("pro", "Pro")])
                .meta(meta.clone()),
            true,
        )
        .property(
            "count",
            IntegerPropertySchema::new()
                .minimum(0)
                .maximum(9_007_199_254_740_993),
            true,
        )
        .property("tags", tags, false)
        .property("note", StringPropertySchema::new(), false);
    // What the SDK emits, plus the nulls it reads as omitted keywords.
    let mut schema = serde_json::to_value(&sdk).unwrap();
    for (field, key) in [
        ("note", "minLength"),
        ("note", "pattern"),
        ("note", "format"),
        ("note", "default"),
        ("note", "enum"),
        ("plan", "enum"),
        ("plan", "description"),
        ("count", "default"),
        ("tags", "default"),
        ("tags", "minItems"),
    ] {
        schema["properties"][field][key] = Value::Null;
    }
    schema["properties"]["plan"]["oneOf"][0]["description"] = Value::Null;
    schema["properties"]["tags"]["items"]["anyOf"][1]["_meta"] = Value::Null;
    serde_json::from_value::<ElicitationSchema>(schema.clone()).expect("the SDK reads it");

    let dir = tempfile::tempdir().unwrap();
    let params = json!({"mode": "form", "message": "Plan?", "requestedSchema": schema});
    let request = request_in(dir.path(), json!({"forms": [{"params": params}]}));
    let (project, conversation) = (
        request.project_path.clone(),
        request.conversation_id.clone(),
    );
    let answer = |count: Value| {
        serde_json::from_value::<spark_common::forms::FormReply>(json!({
            "action": "accept",
            "content": {"plan": "pro", "count": count, "tags": ["b"]},
        }))
        .unwrap()
    };
    let delivered = Arc::new(Mutex::new(Vec::new()));
    let (result, seen) = run(&request, {
        let delivered = Arc::clone(&delivered);
        move |event| {
            let Some(asked) = &event.request_user_input else {
                return;
            };
            let (id, asked) = (
                asked["request_id"].as_str().unwrap(),
                &asked["form"]["schema"],
            );
            // One past the declared maximum is refused, though both round to the same f64.
            let over = answer(json!(9_007_199_254_740_994_u64));
            assert!(check_reply(asked, &over)
                .unwrap_err()
                .contains("above its maximum"));
            let reply = answer(json!(9_007_199_254_740_993_u64));
            assert_eq!(check_reply(asked, &reply), Ok(()));
            let sent = acp::answer(&project, &conversation, id, reply);
            delivered.lock().unwrap().push(sent);
        }
    });
    assert_eq!(
        result.expect("answered turn").stop_reason,
        StopReason::EndTurn
    );
    assert_eq!(*delivered.lock().unwrap(), [true]);
    let forms = forms_seen(&seen);
    assert_eq!(forms.len(), 1, "{forms:?}");
    assert_eq!(forms[0].1["form"]["schema"], schema, "the original schema");
    assert!(other(&seen, "warning").is_empty());
    let replied = &reply_to(dir.path(), "form-1")[0]["result"];
    assert_eq!(
        replied.to_string(),
        r#"{"action":"accept","content":{"plan":"pro","count":9007199254740993,"tags":["b"]}}"#
    );
    serde_json::from_value::<CreateElicitationResponse>(replied.clone())
        .expect("the SDK reads the reply");
}

#[test]
fn acp_unsupported_form_schemas_and_modes_are_refused_explicitly() {
    let dir = tempfile::tempdir().unwrap();
    let nested = json!({"params": {
        "mode": "form",
        "message": "Address?",
        "requestedSchema": {"type": "object", "properties": {"address": {"type": "object"}}},
    }});
    let url = json!({"params": {
        "mode": "url",
        "message": "Sign in.",
        "elicitationId": "e-1",
        "url": "https://example.com/sign-in",
    }});
    let (result, seen) = run(
        &request_in(dir.path(), json!({"forms": [nested, url]})),
        |_| {},
    );
    assert_eq!(
        result.expect("finished turn").stop_reason,
        StopReason::EndTurn
    );
    for id in ["form-1", "form-2"] {
        assert_eq!(reply_to(dir.path(), id)[0]["error"]["code"], -32602, "{id}");
    }
    assert!(forms_seen(&seen).is_empty(), "nothing is asked in part");
    let warnings = other(&seen, "warning");
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].message.as_deref().unwrap().contains("address"));
}

#[test]
fn acp_flow_form_uses_in_process_answer_path_and_denies_when_disallowed() {
    use spark_agent_adapter::{
        AgentRequestUserInputAnswerRequest, AgentTurnBackend, CodergenBackend,
        CodergenBackendRequest, CodergenStreamEvent, RustLlmAgentTurnBackend,
        RustLlmCodergenBackend,
    };

    let dir = tempfile::tempdir().unwrap();
    let agent_request = request_in(
        dir.path(),
        json!({"answers": ["Done."], "forms": [form(json!({}))]}),
    );
    let mut metadata = agent_request.metadata.clone();
    metadata.insert("spark.runtime.run_id".into(), json!("run-acp-form"));
    metadata.insert(
        "spark.runtime.conversation_id".into(),
        json!("run-acp-form:work"),
    );
    let codergen_request = CodergenBackendRequest {
        node_id: "work".to_string(),
        prompt: agent_request.prompt.clone(),
        provider: "acp:fake".to_string(),
        project_path: Some(dir.path().to_path_buf()),
        metadata: metadata.clone(),
        ..CodergenBackendRequest::default()
    };

    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_sink = Arc::clone(&seen);
    let project_path = dir.path().to_string_lossy().into_owned();
    let mut backend = RustLlmCodergenBackend::new();
    backend.set_allow_questions(true);
    let output = backend
        .run_with_event_sink(
            codergen_request,
            Some(Arc::new(move |event: CodergenStreamEvent| {
                if let CodergenStreamEvent::TurnEvent(turn_event) = event {
                    if let Some(asked) = turn_event
                        .request_user_input
                        .as_ref()
                        .filter(|_| turn_event.status.is_none())
                    {
                        let request_id = asked["request_id"].as_str().unwrap().to_string();
                        let reply_req: AgentRequestUserInputAnswerRequest =
                            serde_json::from_value(json!({
                                "conversation_id": "run-acp-form:work",
                                "project_path": project_path,
                                "request_id": request_id,
                                "assistant_turn_id": "response",
                                "form": typed_reply(),
                                "provider": "acp:fake",
                            }))
                            .unwrap();
                        let delivered = RustLlmAgentTurnBackend::new()
                            .answer_request_user_input(reply_req)
                            .unwrap();
                        assert!(delivered.thread_resume_failure.is_none());
                    }
                    seen_sink.lock().unwrap().push(turn_event);
                }
            })),
        )
        .expect("answered ACP flow node");
    assert!(matches!(
        output.response,
        spark_agent_adapter::CodergenBackendResponse::Text(_)
    ));
    assert_eq!(forms_seen(&seen.lock().unwrap()).len(), 1);
    assert_eq!(
        reply_to(dir.path(), "form-1")[0]["result"],
        json!({"action": "accept", "content": {"name": "x", "count": 0, "agree": false, "tags": []}})
    );

    // Non-interactive flow node (`allow_questions == false`) does not advertise
    // elicitation and refuses form requests without emitting RequestUserInputRequested.
    let dir_deny = tempfile::tempdir().unwrap();
    let deny_agent_req = request_in(dir_deny.path(), json!({"forms": [form(json!({}))]}));
    let mut deny_metadata = deny_agent_req.metadata.clone();
    deny_metadata.insert("spark.runtime.run_id".into(), json!("run-acp-deny"));
    deny_metadata.insert(
        "spark.runtime.conversation_id".into(),
        json!("run-acp-deny:work"),
    );
    let deny_request = CodergenBackendRequest {
        node_id: "work".to_string(),
        prompt: deny_agent_req.prompt,
        provider: "acp:fake".to_string(),
        project_path: Some(dir_deny.path().to_path_buf()),
        metadata: deny_metadata,
        ..CodergenBackendRequest::default()
    };
    let seen_deny = Arc::new(Mutex::new(Vec::new()));
    let seen_deny_sink = Arc::clone(&seen_deny);
    let mut deny_backend = RustLlmCodergenBackend::new();
    deny_backend.set_allow_questions(false);
    let _ = deny_backend.run_with_event_sink(
        deny_request,
        Some(Arc::new(move |event: CodergenStreamEvent| {
            if let CodergenStreamEvent::TurnEvent(turn_event) = event {
                seen_deny_sink.lock().unwrap().push(turn_event);
            }
        })),
    );
    assert!(
        forms_seen(&seen_deny.lock().unwrap()).is_empty(),
        "disallowed ACP node must not emit RequestUserInputRequested"
    );
    assert!(
        reply_to(dir_deny.path(), "form-1")[0]
            .get("error")
            .is_some(),
        "disallowed ACP node must refuse elicitation with an RPC error"
    );
}

#[test]
fn acp_chat_form_answers_reach_only_the_live_turn_that_asked() {
    use spark_agent_adapter::{
        AgentRequestUserInputAnswerRequest, AgentTurnBackend, AgentTurnOutput,
        RustLlmAgentTurnBackend,
    };
    let dir = tempfile::tempdir().unwrap();
    let request = request(dir.path(), json!({"forms": [form(json!({}))]}), json!({}));
    let answer = {
        let (project, conversation) = (
            request.project_path.clone(),
            request.conversation_id.clone(),
        );
        move |request_id: &str| -> AgentTurnOutput {
            let request: AgentRequestUserInputAnswerRequest = serde_json::from_value(json!({
                "conversation_id": conversation,
                "project_path": project,
                "request_id": request_id,
                "assistant_turn_id": "turn-assistant",
                "form": typed_reply(),
                "provider": "acp:fake",
            }))
            .unwrap();
            RustLlmAgentTurnBackend::new()
                .answer_request_user_input(request)
                .unwrap()
        }
    };
    let delivered = Arc::new(Mutex::new(Vec::new()));
    let (result, seen) = chat(request, {
        let (delivered, answer) = (Arc::clone(&delivered), answer.clone());
        move |event| {
            if let Some(asked) = event
                .request_user_input
                .as_ref()
                .filter(|_| event.status.is_none())
            {
                delivered
                    .lock()
                    .unwrap()
                    .push(answer(asked["request_id"].as_str().unwrap()));
            }
        }
    });
    result.expect("answered chat turn");
    let delivered = delivered.lock().unwrap().clone();
    assert_eq!(delivered.len(), 1);
    assert_eq!(
        delivered[0].events[0].source.raw_kind.as_deref(),
        Some("request_user_input_answer_delivered")
    );
    assert_eq!(
        reply_to(dir.path(), "form-1")[0]["result"]["action"],
        "accept"
    );
    let (_, asked) = forms_seen(&seen).remove(0);
    let stale = answer(asked["request_id"].as_str().unwrap());
    assert_eq!(
        stale
            .thread_resume_failure
            .and_then(|failure| failure.error_code)
            .as_deref(),
        Some("request_user_input_not_pending"),
        "an ended turn's form is never answered from history"
    );
}

#[test]
fn acp_defers_end_turn_while_background_tool_call_runs_and_delivers_wakeup() {
    let dir = tempfile::tempdir().unwrap();
    let gate = dir.path().join("bg-done");
    let script = json!({
        "updates": [
            {"sessionUpdate": "tool_call", "toolCallId": "bg-1", "title": "cargo test",
             "kind": "execute", "status": "in_progress",
             "rawInput": {"CommandLine": "cargo test"}},
            chunk("agent_message_chunk", "Running tests now."),
        ],
        "post_prompt_gate": gate,
        "post_prompt_updates": [
            {"sessionUpdate": "tool_call_update", "toolCallId": "bg-1", "status": "completed",
             "rawOutput": {"output": "1 passed", "exit_code": 0}},
            chunk("agent_message_chunk", "All tests passed."),
            {"sessionUpdate": "usage_update", "used": 1200, "size": 200000},
        ],
    });
    let req = request(dir.path(), script, json!({}));
    let saw_commentary = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let saw_completed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let handle = std::thread::spawn({
        let req = req.clone();
        let saw_commentary = Arc::clone(&saw_commentary);
        let saw_completed = Arc::clone(&saw_completed);
        move || {
            run(&req, move |event| {
                if event.kind == TurnStreamEventKind::ContentCompleted
                    && event.message.as_deref() == Some("Running tests now.")
                {
                    saw_commentary.store(true, std::sync::atomic::Ordering::SeqCst);
                }
                if event.kind == TurnStreamEventKind::TurnCompleted {
                    saw_completed.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            })
        }
    });

    // Wait until end_turn closed the commentary while holding the turn open.
    let started = std::time::Instant::now();
    while !saw_commentary.load(std::sync::atomic::Ordering::SeqCst) {
        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "commentary closes when deferred end_turn arrives"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        !saw_completed.load(std::sync::atomic::Ordering::SeqCst),
        "turn stays active while the background tool call is still in_progress"
    );

    // Release the background command completion and post-wakeup response.
    std::fs::write(&gate, "").unwrap();
    let (result, seen) = handle.join().unwrap();
    let turn = result.expect("deferred turn completes");
    assert_eq!(turn.stop_reason, StopReason::EndTurn);
    assert_eq!(
        turn.output.final_assistant_text.as_deref(),
        Some("All tests passed.")
    );
    let completed_messages = seen
        .iter()
        .filter(|event| event.kind == TurnStreamEventKind::ContentCompleted)
        .map(|event| (event.message.clone().unwrap(), event.phase.clone()))
        .collect::<Vec<_>>();
    assert_eq!(
        completed_messages,
        [
            (
                "Running tests now.".to_string(),
                Some("commentary".to_string())
            ),
            (
                "All tests passed.".to_string(),
                Some("final_answer".to_string())
            ),
        ]
    );
    let completed_tool = seen
        .iter()
        .find(|event| event.kind == TurnStreamEventKind::ToolCallCompleted)
        .and_then(|event| event.tool_call.as_ref())
        .expect("background tool call completes");
    assert_eq!(completed_tool["command"], "cargo test");
    assert!(completed_tool["output"]
        .as_str()
        .is_some_and(|output| output.contains("\"1 passed\"")));
    assert_eq!(terminals(&seen), [Some("end_turn".to_string())]);
    assert!(acp::close_session(&req.project_path, &req.conversation_id));
}

#[test]
fn acp_interrupt_during_deferred_background_wait_cancels_cleanly_or_forces_stop() {
    // Settled cancel: harness closes the background tool call after session/cancel.
    let dir = tempfile::tempdir().unwrap();
    let script = json!({
        "updates": [
            {"sessionUpdate": "tool_call", "toolCallId": "bg-1", "title": "cargo test",
             "kind": "execute", "status": "in_progress"},
            chunk("agent_message_chunk", "Running."),
        ],
        "post_prompt_await_cancel": "respond",
        "post_prompt_updates": [
            {"sessionUpdate": "tool_call_update", "toolCallId": "bg-1", "status": "failed"},
        ],
    });
    let req = request(dir.path(), script, json!({}));
    let (project, conversation) = (req.project_path.clone(), req.conversation_id.clone());
    let (result, _) = run(&req, move |event| {
        if event.kind == TurnStreamEventKind::ContentCompleted {
            assert!(acp::interrupt(&project, &conversation));
        }
    });
    let turn = result.expect("settled cancel");
    assert_eq!(turn.stop_reason, StopReason::Cancelled);
    assert!(turn.record.is_some());
    assert_eq!(received(dir.path(), "session/cancel").len(), 1);
    assert!(acp::close_session(&req.project_path, &req.conversation_id));

    // Ignored cancel: process is force-stopped after CANCEL_GRACE and continuity dropped.
    let dir = tempfile::tempdir().unwrap();
    let script = json!({
        "updates": [
            {"sessionUpdate": "tool_call", "toolCallId": "bg-2", "title": "cargo test",
             "kind": "execute", "status": "in_progress"},
            chunk("agent_message_chunk", "Running."),
        ],
        "post_prompt_await_cancel": "ignore",
    });
    let req = request(dir.path(), script, json!({}));
    let (project, conversation) = (req.project_path.clone(), req.conversation_id.clone());
    let (result, _) = run(&req, move |event| {
        if event.kind == TurnStreamEventKind::ContentCompleted {
            assert!(acp::interrupt(&project, &conversation));
        }
    });
    let turn = result.expect("forced stop");
    assert_eq!(turn.stop_reason, StopReason::Cancelled);
    assert!(turn.record.is_none());
    assert!(turn.output.thread_resume_failure.is_some());
}

/// A live follow-up sent during a background wait that never answers a
/// cancel ends the turn cancelled with no usage: the earlier prompt's is not
/// the follow-up's.
#[test]
fn acp_cancelled_follow_up_after_a_background_wait_reports_no_usage() {
    let dir = tempfile::tempdir().unwrap();
    let script = json!({
        "updates": [
            {"sessionUpdate": "tool_call", "toolCallId": "bg-1", "title": "cargo test",
             "kind": "execute", "status": "in_progress"},
            chunk("agent_message_chunk", "Running."),
        ],
        "usages": [{"inputTokens": 10, "outputTokens": 5, "totalTokens": 15}],
        "hang_prompt": 1,
    });
    let req = request(dir.path(), script, json!({}));
    let waiting = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let handle = std::thread::spawn({
        let (req, waiting) = (req.clone(), Arc::clone(&waiting));
        move || {
            let (project, conversation) = (req.project_path.clone(), req.conversation_id.clone());
            run(&req, move |event| {
                if event.kind == TurnStreamEventKind::ContentCompleted {
                    waiting.store(true, std::sync::atomic::Ordering::SeqCst);
                }
                if event.kind == TurnStreamEventKind::Other("user_message_delivered".into()) {
                    assert!(acp::interrupt(&project, &conversation));
                }
            })
        }
    });
    let started = std::time::Instant::now();
    while !waiting.load(std::sync::atomic::Ordering::SeqCst) {
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(acp::send_message(
        &req.project_path,
        &req.conversation_id,
        "msg-1",
        "Also check the docs."
    ));
    let (result, _) = handle.join().unwrap();
    let turn = result.expect("forced stop");
    assert_eq!(turn.stop_reason, StopReason::Cancelled);
    assert!(turn.record.is_none());
    assert_eq!(turn.output.token_usage, None);
    assert_eq!(received(dir.path(), "session/prompt").len(), 2);
    assert_eq!(received(dir.path(), "session/cancel").len(), 1);
}

#[test]
fn acp_daemon_tool_call_does_not_block_and_warm_session_reuses_process_across_turns() {
    use spark_agent_adapter::{configure_agent_api, AgentApi, AgentSession};
    let origin = "http://127.0.0.1:9876";
    let tokens = Arc::new(spark_agent_adapter::AgentTokens::default());
    configure_agent_api(AgentApi {
        tokens: Arc::downgrade(&tokens),
        base_url: origin.into(),
        loopback_url: None,
    })
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let options = json!([{
        "id": "model", "name": "Model", "category": "model", "type": "select",
        "currentValue": "small",
        "options": [{"value": "small", "name": "Small"}, {"value": "Large-1", "name": "Large"}],
    }]);
    let script = json!({
        "resume": true,
        "config_options": options,
        "updates": [
            {"sessionUpdate": "tool_call", "toolCallId": "srv-1", "title": "vite dev",
             "kind": "execute", "status": "in_progress",
             "rawInput": {"CommandLine": "npm run dev", "IsDaemon": true}},
        ],
        "log_env": ["SPARK_AGENT_API_TOKEN", "SPARK_AGENT_API_ORIGIN", "SPARK_API_TOKEN"],
        "answers": ["Server started.", "Still running.", "Resumed cold."],
    });
    let first = request(
        dir.path(),
        script.clone(),
        json!({"env": {"SPARK_API_TOKEN": "foreign"}}),
    );
    let turn1 = run(&first, |_| {})
        .0
        .expect("first turn finishes despite daemon");
    let env = &log(dir.path())[0]["env"];
    assert_eq!(env["SPARK_AGENT_API_ORIGIN"], origin);
    assert_eq!(env["SPARK_API_TOKEN"], "");
    let token = env["SPARK_AGENT_API_TOKEN"].as_str().unwrap();
    let identity = AgentSession::Conversation(first.conversation_id.clone());
    assert_eq!(tokens.resolve(token), Some(identity.clone()));

    // A second conversation has its own worker while the first is parked.
    let other_dir = tempfile::tempdir().unwrap();
    let other = request(other_dir.path(), script, json!({}));
    run(&other, |_| {}).0.unwrap();
    let other_log = log(other_dir.path());
    let other_token = other_log[0]["env"]["SPARK_AGENT_API_TOKEN"]
        .as_str()
        .unwrap();
    assert_ne!(token, other_token);
    assert_eq!(
        tokens.resolve(other_token),
        Some(AgentSession::Conversation(other.conversation_id.clone()))
    );
    acp::close_session(&other.project_path, &other.conversation_id);
    assert_eq!(
        turn1.output.final_assistant_text.as_deref(),
        Some("Server started.")
    );
    let record = turn1.record.expect("session record");
    assert_eq!(launches(dir.path()), 1);

    // Second turn with changed model reuses the warm process without relaunching.
    let mut second = with_history(first.clone(), &record);
    second.model = Some("Large-1".to_string());
    let turn2 = run(&second, |_| {}).0.expect("second turn on warm process");
    assert_eq!(
        turn2.output.final_assistant_text.as_deref(),
        Some("Still running.")
    );
    assert_eq!(launches(dir.path()), 1);
    assert_eq!(received(dir.path(), "session/resume").len(), 0);
    let set = received(dir.path(), "session/set_config_option");
    assert_eq!(set.len(), 1);
    assert_eq!(
        (set[0]["configId"].clone(), set[0]["value"].clone()),
        (json!("model"), json!("Large-1"))
    );

    assert_eq!(tokens.resolve(token), Some(identity));
    assert!(!serde_json::to_string(&second).unwrap().contains(token));
    assert!(!serde_json::to_string(&record).unwrap().contains(token));

    // Closing the pooled session drops the process; the next turn resumes cold.
    assert!(acp::close_session(
        &first.project_path,
        &first.conversation_id
    ));
    let turn3 = run(&with_history(first, &record), |_| {})
        .0
        .expect("cold resume after close");
    assert_eq!(
        turn3.output.final_assistant_text.as_deref(),
        Some("Resumed cold.")
    );
    assert_eq!(launches(dir.path()), 2);
    let cold = log(dir.path())
        .into_iter()
        .filter(|entry| entry.get("argv").is_some())
        .nth(1)
        .unwrap();
    assert_eq!(cold["env"]["SPARK_AGENT_API_TOKEN"], token);
    assert_eq!(received(dir.path(), "session/resume").len(), 1);
}

#[test]
fn acp_delivers_live_message_during_deferred_background_wait() {
    let dir = tempfile::tempdir().unwrap();
    let gate = dir.path().join("bg-done");
    let script = json!({
        "prompt_updates": [
            [
                {"sessionUpdate": "tool_call", "toolCallId": "bg-1", "title": "just test",
                 "kind": "execute", "status": "in_progress",
                 "rawInput": {"CommandLine": "just test"}},
                chunk("agent_message_chunk", "Running tests. Should I push when green?"),
            ],
            [
                chunk("agent_message_chunk", "Got it — will push once tests pass."),
            ],
        ],
        "post_prompt_gate": gate,
        "post_prompt_updates": [
            {"sessionUpdate": "tool_call_update", "toolCallId": "bg-1", "status": "completed",
             "rawOutput": {"output": "all passed", "exit_code": 0}},
            chunk("agent_message_chunk", "Tests passed and pushed."),
            {"sessionUpdate": "usage_update", "used": 1400, "size": 200000},
        ],
        // The live reply's prompt reports no usage.
        "usages": [{"inputTokens": 10, "outputTokens": 5, "totalTokens": 15}, null],
    });
    let req = request(dir.path(), script, json!({}));
    let saw_question = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let saw_reply = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let handle = std::thread::spawn({
        let req = req.clone();
        let saw_question = Arc::clone(&saw_question);
        let saw_reply = Arc::clone(&saw_reply);
        move || {
            run(&req, move |event| {
                if event.kind == TurnStreamEventKind::ContentCompleted {
                    match event.message.as_deref() {
                        Some("Running tests. Should I push when green?") => {
                            saw_question.store(true, std::sync::atomic::Ordering::SeqCst);
                        }
                        Some("Got it — will push once tests pass.") => {
                            saw_reply.store(true, std::sync::atomic::Ordering::SeqCst);
                        }
                        _ => {}
                    }
                }
            })
        }
    });

    // Wait until prompt 1 ended into DeferredEnd::WaitingForTools.
    let started = std::time::Instant::now();
    while !saw_question.load(std::sync::atomic::Ordering::SeqCst) {
        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "question commentary closes when deferred end_turn arrives"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    // Deliver the user's answer live while bg-1 is still running.
    assert!(
        acp::send_message(
            &req.project_path,
            &req.conversation_id,
            "msg-1",
            "Yes, go ahead and push."
        ),
        "live message must be accepted during post-end_turn background tool wait"
    );

    // Wait until the agent answers the live message while bg-1 is STILL open.
    let replied = std::time::Instant::now();
    while !saw_reply.load(std::sync::atomic::Ordering::SeqCst) {
        assert!(
            replied.elapsed() < std::time::Duration::from_secs(10),
            "agent replies to live message before background tool completes"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    // Release bg-1 completion and post-wakeup final answer.
    std::fs::write(&gate, "").unwrap();
    let (result, seen) = handle.join().unwrap();
    let turn = result.expect("turn settles after background wakeup");
    assert_eq!(turn.stop_reason, StopReason::EndTurn);
    assert_eq!(
        turn.output.final_assistant_text.as_deref(),
        Some("Tests passed and pushed.")
    );
    assert!(
        seen.iter().any(|event| {
            event.kind == TurnStreamEventKind::Other("user_message_delivered".into())
                && event.source.item_id.as_deref() == Some("msg-1")
                && event.status.as_deref() == Some("delivered")
        }),
        "must emit user_message_delivered for the live reply"
    );
    let prompts = received(dir.path(), "session/prompt");
    let texts = prompts
        .iter()
        .map(|prompt| prompt["prompt"][0]["text"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(texts, ["Do the thing.", "Yes, go ahead and push."]);
    assert_eq!(
        turn.output.token_usage, None,
        "the turn's usage is its last prompt's, none here"
    );
    assert_eq!(launches(dir.path()), 1);
    assert!(acp::close_session(&req.project_path, &req.conversation_id));
}

#[test]
fn acp_post_tool_wakeup_does_not_settle_after_thought_before_delayed_tools_and_answer() {
    let dir = tempfile::tempdir().unwrap();
    let gate = dir.path().join("bg-done");
    let script = json!({
        "updates": [
            {"sessionUpdate": "tool_call", "toolCallId": "bg-1", "title": "bench",
             "kind": "execute", "status": "in_progress",
             "rawInput": {"CommandLine": "bench"}},
            chunk("agent_message_chunk", "Running bench."),
        ],
        "post_prompt_gate": gate,
        "post_prompt_updates": [
            {"sessionUpdate": "tool_call_update", "toolCallId": "bg-1", "status": "completed",
             "rawOutput": {"output": "ok", "exit_code": 0}},
            chunk("agent_thought_chunk", "Planning four file edits."),
            // Usage arriving with only thoughts open must not shrink the deadline to 2s.
            {"sessionUpdate": "usage_update", "used": 1200, "size": 200000},
            {"sleep_ms": 2500},
            {"sessionUpdate": "tool_call", "toolCallId": "edit-1", "title": "edit_file",
             "kind": "edit", "status": "in_progress"},
            {"sessionUpdate": "tool_call_update", "toolCallId": "edit-1", "status": "completed",
             "rawOutput": {"output": "edited"}},
            chunk("agent_message_chunk", "Applied edits."),
            {"sessionUpdate": "usage_update", "used": 1500, "size": 200000},
        ],
    });
    let req = request(dir.path(), script, json!({}));
    let saw_commentary = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let handle = std::thread::spawn({
        let req = req.clone();
        let saw_commentary = Arc::clone(&saw_commentary);
        move || {
            run(&req, move |event| {
                if event.kind == TurnStreamEventKind::ContentCompleted
                    && event.message.as_deref() == Some("Running bench.")
                {
                    saw_commentary.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            })
        }
    });

    let started = std::time::Instant::now();
    while !saw_commentary.load(std::sync::atomic::Ordering::SeqCst) {
        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "commentary closes when deferred end_turn arrives"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    std::fs::write(&gate, "").unwrap();

    let (result, seen) = handle.join().unwrap();
    let turn = result.expect("turn waits through post-thought gap for delayed tool and answer");
    assert_eq!(turn.stop_reason, StopReason::EndTurn);
    assert_eq!(
        turn.output.final_assistant_text.as_deref(),
        Some("Applied edits.")
    );
    assert!(
        seen.iter().any(|event| {
            event.kind == TurnStreamEventKind::ToolCallCompleted
                && event.source.item_id.as_deref() == Some("edit-1")
        }),
        "delayed tool call must be captured in the same turn"
    );
    assert!(acp::close_session(&req.project_path, &req.conversation_id));
}

#[cfg(unix)]
#[test]
fn antigravity_usage_reads_windows_from_headless_slash_usage_and_reports_errors() {
    use spark_common::agent_settings::{
        AcpHarness, AcpPermissionPolicy, EnvironmentInheritancePolicy,
    };
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;

    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("agy");
    let fake = |body: &str| {
        fs::write(&script, format!("#!/bin/sh\n{body}\n")).unwrap();
        let mut perms = fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&script, perms).unwrap();
    };
    let harness = AcpHarness {
        name: "Antigravity".into(),
        executable: script.to_string_lossy().into_owned(),
        args: vec!["acp".into()],
        env: BTreeMap::new(),
        permission_policy: AcpPermissionPolicy::Allow,
        system_instructions: None,
    };
    assert!(acp::is_antigravity_harness(&harness));
    assert!(!acp::is_antigravity_harness(&AcpHarness {
        executable: "/usr/bin/other-agent".into(),
        ..harness.clone()
    }));

    fake(
        r#"if [ "$1" = "-p" ] && [ "$2" = "/usage" ] && [ "$3" = "--output-format" ] && [ "$4" = "json" ]; then
cat <<'EOF'
{"status":"SUCCESS","num_turns":0,"command":{"name":"usage","data":{"groups":[{"name":"Gemini Models","buckets":[{"window":"weekly","remaining_fraction":0.75,"reset_time":"2026-11-28T13:35:29Z"},{"window":"5h","remaining_fraction":0.1,"reset_time":"2026-11-21T18:35:29Z"}]},{"name":"Claude and GPT models","buckets":[{"window":"weekly","remaining_fraction":1.0,"reset_time":""}]}]}}}
EOF
else
  echo "unexpected args: $*" >&2
  exit 1
fi"#,
    );
    let windows = acp::read_antigravity_usage(&harness, EnvironmentInheritancePolicy::InheritAll)
        .expect("antigravity usage");
    assert_eq!(windows.len(), 3);
    assert_eq!(windows[0].label, "Weekly · Gemini Models");
    assert!((windows[0].used_percent - 25.0).abs() < 1e-6);
    assert_eq!(
        windows[0].resets_at.as_deref(),
        Some("2026-11-28T13:35:29Z")
    );
    assert_eq!(windows[1].label, "5-hour · Gemini Models");
    assert!((windows[1].used_percent - 90.0).abs() < 1e-6);
    assert_eq!(
        windows[1].resets_at.as_deref(),
        Some("2026-11-21T18:35:29Z")
    );
    assert_eq!(windows[2].label, "Weekly · Claude and GPT models");
    assert!((windows[2].used_percent - 0.0).abs() < 1e-6);
    assert_eq!(windows[2].resets_at, None);

    fake(r#"printf '{"status":"ERROR","error":"Please sign in first."}'"#);
    let error = acp::read_antigravity_usage(&harness, EnvironmentInheritancePolicy::InheritAll)
        .expect_err("error status must fail");
    assert!(error.contains("Please sign in first."), "{error}");

    fake(r#"printf '{"status":"SUCCESS","command":{"data":{}}}'"#);
    let error = acp::read_antigravity_usage(&harness, EnvironmentInheritancePolicy::InheritAll)
        .expect_err("unknown shape must fail");
    assert!(error.contains("unknown format"), "{error}");
}

#[test]
fn acp_harness_default_marker_runs_on_non_choice_harness_and_refuses_choice_harness() {
    use spark_common::agent_settings::ACP_HARNESS_DEFAULT_MODEL;

    // Non-choice harness accepts the marker without sending session/set_config_option.
    let dir = tempfile::tempdir().unwrap();
    let mut plain = request(
        dir.path(),
        json!({"updates": [chunk("agent_message_chunk", "Done.")]}),
        json!({}),
    );
    plain.model = Some(ACP_HARNESS_DEFAULT_MODEL.to_string());
    let (result, _) = run(&plain, |_| {});
    assert_eq!(
        result
            .expect("plain turn")
            .output
            .final_assistant_text
            .as_deref(),
        Some("Done.")
    );
    assert!(received(dir.path(), "session/set_config_option").is_empty());

    // Choice-offering harness refuses the harness-default marker.
    let dir = tempfile::tempdir().unwrap();
    let mut choosy = request(
        dir.path(),
        json!({
            "config_options": [{
                "id": "model",
                "name": "Model",
                "category": "model",
                "type": "select",
                "currentValue": "m-default",
                "options": [{"value": "m-default", "name": "Default"}]
            }],
            "updates": [chunk("agent_message_chunk", "Never.")]
        }),
        json!({}),
    );
    choosy.model = Some(ACP_HARNESS_DEFAULT_MODEL.to_string());
    let (result, _) = run(&choosy, |_| {});
    let error = result.err().expect("choosy harness must refuse marker");
    assert!(
        error.contains("offers a choice of model") && error.contains(ACP_HARNESS_DEFAULT_MODEL),
        "{error}"
    );

    // Non-choice harness with legacy `models.currentModelId`: on a cold cache,
    // `Turn::select` probes through the shared discovery cache and accepts the
    // matching revealed model without `session/set_config_option`, while
    // refusing a mismatched model.
    let dir = tempfile::tempdir().unwrap();
    let legacy_script = json!({
        "models": {"currentModelId": "gemini-2.5-pro"},
        "updates": [chunk("agent_message_chunk", "Legacy done.")]
    });
    let mut legacy = request(dir.path(), legacy_script.clone(), json!({}));
    legacy.model = Some("gemini-2.5-pro".to_string());
    let (result, _) = run(&legacy, |_| {});
    assert_eq!(
        result
            .expect("revealed model turn")
            .output
            .final_assistant_text
            .as_deref(),
        Some("Legacy done.")
    );
    assert!(received(dir.path(), "session/set_config_option").is_empty());

    let mut mismatched = request(dir.path(), legacy_script, json!({}));
    mismatched.conversation_id = "acp-mismatch".to_string();
    mismatched.model = Some("other-model".to_string());
    let (result, _) = run(&mismatched, |_| {});
    let error = result.err().expect("mismatched model must fail");
    assert!(error.contains("offers no model selection"), "{error}");

    // When the shared discovery failed, the turn reports that failure rather
    // than claiming the harness offers no model selection.
    let dir = tempfile::tempdir().unwrap();
    let signed_in = dir.path().join("signed-in");
    let mut unavailable = request(
        dir.path(),
        json!({
            "models": {"currentModelId": "gemini-2.5-pro"},
            "new_error": {"code": -32000, "message": "Authentication required: sign in"},
            "signed_in": signed_in,
            "updates": [chunk("agent_message_chunk", "Never.")]
        }),
        json!({}),
    );
    unavailable.model = Some("gemini-2.5-pro".to_string());
    let harness: spark_common::agent_settings::AcpHarness = serde_json::from_value(
        unavailable.metadata["spark.execution.settings"]["configuration"]["agents"]
            ["acp_harnesses"]["fake"]
            .clone(),
    )
    .unwrap();
    let failed = acp::discover_cached("fake", &harness, Default::default(), dir.path());
    assert_ne!(failed.setup_status, "ready");
    // The turn's own session now succeeds; the cached discovery still failed.
    std::fs::write(&signed_in, "").unwrap();
    let (result, _) = run(&unavailable, |_| {});
    let error = result.err().expect("failed discovery must fail the turn");
    assert!(
        error.ends_with(&acp::probe_error("fake", &failed)),
        "{error}"
    );
}

// ---- Antigravity extensions ------------------------------------------------

/// An Antigravity before mid-turn steering, whose other extensions apply.
fn antigravity_info() -> Value {
    json!({"name": "antigravity", "version": "1.4.0"})
}

fn antigravity_append() -> Value {
    json!({"antigravity": {"systemPrompt": {"append": true}}})
}

/// Antigravity's advertised `_meta` append carries the instructions on
/// session setup, never in the prompt. Unchanged instructions keep the warm
/// session; changed ones drop it, and the cold `session/resume` (or
/// `session/load`) carries the new ones on the same session.
#[test]
fn acp_antigravity_system_prompt_append_rides_session_meta_and_follows_changes() {
    let sha = |text: &str| Some(spark_common::project::sha256_hex(text.as_bytes()));
    let dir = tempfile::tempdir().unwrap();
    let instructions = "Be \"exact\".\nLine two.";
    let script = json!({"resume": true, "agent_meta": antigravity_append()});
    let mut first = request(dir.path(), script, json!({}));
    first.metadata.insert(
        AGENT_INSTRUCTIONS_METADATA_KEY.to_string(),
        json!(instructions),
    );
    let turn = run(&first, |_| {}).0.expect("turn");
    let new = &received(dir.path(), "session/new")[0];
    assert_eq!(
        new["_meta"],
        json!({"antigravity": {"systemPrompt": {"append": instructions}}})
    );
    assert!(new["systemPrompt"].is_null());
    let prompt = received(dir.path(), "session/prompt")[0].to_string();
    assert!(!prompt.contains("<instructions>"), "{prompt}");
    let record = turn.record.unwrap();
    assert_eq!(record.instructions_sha256, sha(instructions));

    // Unchanged instructions: the warm session, nothing resent.
    run(&with_history(first.clone(), &record), |_| {})
        .0
        .expect("warm");
    assert_eq!(launches(dir.path()), 1);
    assert!(!received(dir.path(), "session/prompt")[1]
        .to_string()
        .contains("<instructions>"));

    // Changed instructions: a cold resume of the same session carries them.
    let updated = "Be concise.";
    let mut changed = first.clone();
    changed
        .metadata
        .insert(AGENT_INSTRUCTIONS_METADATA_KEY.to_string(), json!(updated));
    let turn = run(&with_history(changed, &record), |_| {})
        .0
        .expect("cold resume");
    assert_eq!(launches(dir.path()), 2, "the warm session was dropped");
    let resume = received(dir.path(), "session/resume");
    assert_eq!(resume.len(), 1);
    assert_eq!(resume[0]["sessionId"], record.session_id);
    assert_eq!(
        resume[0]["_meta"]["antigravity"]["systemPrompt"]["append"],
        updated
    );
    assert_eq!(turn.output.thread_resume_failure, None);
    assert_eq!(turn.record.unwrap().instructions_sha256, sha(updated));
    assert!(!received(dir.path(), "session/prompt")[2]
        .to_string()
        .contains("<instructions>"));
    assert!(acp::close_session(
        &first.project_path,
        &first.conversation_id
    ));

    // Capabilities `_meta` without the append, or empty, keeps the
    // instructions in the prompt.
    for agent_meta in [json!({}), json!({"other": {"systemPrompt": true}})] {
        let dir = tempfile::tempdir().unwrap();
        let mut plain = request(dir.path(), json!({"agent_meta": agent_meta}), json!({}));
        plain.metadata.insert(
            AGENT_INSTRUCTIONS_METADATA_KEY.to_string(),
            json!(instructions),
        );
        run(&plain, |_| {}).0.expect("turn");
        assert!(received(dir.path(), "session/new")[0]["_meta"].is_null());
        assert!(received(dir.path(), "session/prompt")[0]
            .to_string()
            .contains("<instructions>"));
        assert!(acp::close_session(
            &plain.project_path,
            &plain.conversation_id
        ));
    }

    // A harness that only loads sessions carries them on `session/load`.
    let dir = tempfile::tempdir().unwrap();
    let script = json!({"load": true, "agent_meta": antigravity_append()});
    let mut flow = request(dir.path(), script, json!({}));
    flow.metadata.insert(
        AGENT_INSTRUCTIONS_METADATA_KEY.to_string(),
        json!(instructions),
    );
    flow.metadata
        .insert("spark.runtime.run_id".to_string(), json!("run"));
    let mut record = saved(dir.path(), &flow, "saved-1");
    record.instructions_sha256 = sha("Older instructions.");
    flow.metadata.extend(record.to_metadata());
    let turn = run(&flow, |_| {}).0.expect("loaded");
    let load = received(dir.path(), "session/load");
    assert_eq!(load.len(), 1);
    assert_eq!(
        load[0]["_meta"]["antigravity"]["systemPrompt"]["append"],
        instructions
    );
    assert!(received(dir.path(), "session/new").is_empty());
    assert_eq!(turn.output.thread_resume_failure, None);
    assert_eq!(turn.record.unwrap().instructions_sha256, sha(instructions));
}

/// Antigravity 1.5.0 or later takes a live message into its open prompt as
/// a second `session/prompt`, with no `session/cancel`; the turn goes on
/// until the steered prompt answers. An older one is never sent a message
/// mid-prompt.
#[test]
fn acp_antigravity_steers_a_live_message_into_the_open_prompt_without_cancel() {
    let dir = tempfile::tempdir().unwrap();
    let script = json!({
        "agent_info": {"name": "antigravity", "version": "1.5.0"},
        "await_steer": true,
        "prompt_updates": [
            [chunk("agent_message_chunk", "Working on it.")],
            [chunk("agent_message_chunk", "Checked the tests too.")],
        ],
    });
    let req = request(dir.path(), script, json!({}));
    let working = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let handle = std::thread::spawn({
        let (req, working) = (req.clone(), Arc::clone(&working));
        move || {
            run(&req, move |event| {
                if event.content_delta.as_deref() == Some("Working on it.") {
                    working.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            })
        }
    });
    let started = std::time::Instant::now();
    while !working.load(std::sync::atomic::Ordering::SeqCst) {
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        acp::send_message(
            &req.project_path,
            &req.conversation_id,
            "msg-1",
            "Check the tests too."
        ),
        "a steering harness takes a message while its prompt is open"
    );
    let (result, seen) = handle.join().unwrap();
    let turn = result.expect("steered turn");
    assert_eq!(turn.stop_reason, StopReason::EndTurn);
    assert_eq!(
        turn.output.final_assistant_text.as_deref(),
        Some("Checked the tests too.")
    );
    let texts = received(dir.path(), "session/prompt")
        .iter()
        .map(|prompt| prompt["prompt"][0]["text"].as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    assert_eq!(texts, ["Do the thing.", "Check the tests too."]);
    assert!(received(dir.path(), "session/cancel").is_empty());
    assert!(seen.iter().any(|event| {
        event.kind == TurnStreamEventKind::Other("user_message_delivered".into())
            && event.source.item_id.as_deref() == Some("msg-1")
    }));
    let completed = seen
        .iter()
        .filter(|event| event.kind == TurnStreamEventKind::ContentCompleted)
        .map(|event| (event.message.clone().unwrap(), event.phase.clone().unwrap()))
        .collect::<Vec<_>>();
    assert_eq!(
        completed,
        [
            ("Working on it.".to_string(), "commentary".to_string()),
            (
                "Checked the tests too.".to_string(),
                "final_answer".to_string()
            ),
        ]
    );
    assert_eq!(terminals(&seen), [Some("end_turn".to_string())]);
    assert!(acp::close_session(&req.project_path, &req.conversation_id));

    // Before 1.5.0, its prereleases included, the message waits for the
    // next turn.
    for version in ["1.4.9", "1.5.0-rc.1"] {
        let dir = tempfile::tempdir().unwrap();
        let gate = dir.path().join("gate");
        let script = json!({
            "agent_info": {"name": "antigravity", "version": version},
            "gate": gate,
            "updates": [chunk("agent_message_chunk", "Working on it.")],
        });
        let req = request(dir.path(), script, json!({}));
        let (project, conversation) = (req.project_path.clone(), req.conversation_id.clone());
        let refused = Arc::new(Mutex::new(Vec::new()));
        let (result, _) = run(&req, {
            let refused = Arc::clone(&refused);
            move |event| {
                if event.kind == TurnStreamEventKind::ContentDelta
                    && event.content_delta.as_deref() == Some("Working on it.")
                {
                    refused.lock().unwrap().push(acp::send_message(
                        &project,
                        &conversation,
                        "msg-1",
                        "Too early.",
                    ));
                    std::fs::write(&gate, "").unwrap();
                }
            }
        });
        result.expect("turn");
        assert_eq!(*refused.lock().unwrap(), [false], "{version}");
        assert_eq!(received(dir.path(), "session/prompt").len(), 1);
        assert!(acp::close_session(&req.project_path, &req.conversation_id));
    }
}

/// Antigravity's `update_steps` checklist reads as the plan, in the shape a
/// native `plan` update has, and never as a tool call or background work.
#[test]
fn acp_antigravity_update_steps_become_plan_updates_not_tool_rows() {
    let dir = tempfile::tempdir().unwrap();
    let steps = |first: &str, second: &str| {
        json!({"steps": [
            {"title": "Read the code", "status": first},
            {"title": "Write the fix", "status": second},
        ]})
    };
    let script = json!({"agent_info": antigravity_info(),
    "updates": [
        {"sessionUpdate": "tool_call", "toolCallId": "steps-1", "title": "Run update_steps",
         "status": "in_progress", "rawInput": steps("done", "in_progress")},
        {"sessionUpdate": "tool_call_update", "toolCallId": "steps-1", "status": "completed",
         "rawInput": steps("done", "done")},
        // An update without steps adds nothing.
        {"sessionUpdate": "tool_call_update", "toolCallId": "steps-1", "status": "completed"},
        {"sessionUpdate": "plan", "entries": [
            {"content": "Ship it", "priority": "medium", "status": "pending"},
        ]},
        // A tool of another kind that shares the title stays a tool call.
        {"sessionUpdate": "tool_call", "toolCallId": "cmd-1", "title": "Run update_steps",
         "kind": "execute", "status": "completed"},
        chunk("agent_message_chunk", "Done."),
    ]});
    let (result, seen) = run(&request(dir.path(), script, json!({})), |_| {});
    let turn = result.expect("the open checklist never holds the turn");
    assert_eq!(turn.output.final_assistant_text.as_deref(), Some("Done."));
    let entry = |content: &str, status: &str| json!({"content": content, "priority": "medium", "status": status});
    let plans = other(&seen, "plan_updated")
        .into_iter()
        .map(|event| event.details.unwrap()["entries"].clone())
        .collect::<Vec<_>>();
    assert_eq!(
        plans,
        [
            json!([
                entry("Read the code", "completed"),
                entry("Write the fix", "in_progress")
            ]),
            json!([
                entry("Read the code", "completed"),
                entry("Write the fix", "completed")
            ]),
            json!([entry("Ship it", "pending")]),
        ]
    );
    let calls = seen
        .iter()
        .filter_map(|event| event.tool_call.as_ref())
        .map(|call| (call["id"].clone(), call["kind"].clone()))
        .collect::<Vec<_>>();
    assert_eq!(calls, [(json!("cmd-1"), json!("command_execution"))]);
}

/// An Antigravity `schedule` call is background work: `end_turn` holds the
/// turn until it ends and the harness's wakeup settles.
#[test]
fn acp_antigravity_schedule_holds_the_turn_like_a_background_command() {
    let dir = tempfile::tempdir().unwrap();
    let gate = dir.path().join("wake");
    let script = json!({"agent_info": antigravity_info(),

        "updates": [
            {"sessionUpdate": "tool_call", "toolCallId": "sched-1", "title": "Run schedule?",
             "status": "pending", "rawInput": {"delay": "5m"}},
            {"sessionUpdate": "tool_call_update", "toolCallId": "sched-1",
             "title": "Running schedule"},
            chunk("agent_message_chunk", "I'll check back in five minutes."),
        ],
        "post_prompt_gate": gate,
        "post_prompt_updates": [
            {"sessionUpdate": "tool_call_update", "toolCallId": "sched-1", "status": "completed"},
            chunk("agent_message_chunk", "Checked: all green."),
            {"sessionUpdate": "usage_update", "used": 1200, "size": 200000},
        ],
    });
    let req = request(dir.path(), script, json!({}));
    let held = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let completed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let handle = std::thread::spawn({
        let (req, held, completed) = (req.clone(), Arc::clone(&held), Arc::clone(&completed));
        move || {
            run(&req, move |event| {
                if event.kind == TurnStreamEventKind::ContentCompleted
                    && event.message.as_deref() == Some("I'll check back in five minutes.")
                {
                    held.store(true, std::sync::atomic::Ordering::SeqCst);
                }
                if event.kind == TurnStreamEventKind::TurnCompleted {
                    completed.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            })
        }
    });
    let started = std::time::Instant::now();
    while !held.load(std::sync::atomic::Ordering::SeqCst) {
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert!(
        !completed.load(std::sync::atomic::Ordering::SeqCst),
        "the scheduled wake holds the turn open"
    );
    std::fs::write(&gate, "").unwrap();
    let (result, seen) = handle.join().unwrap();
    let turn = result.expect("turn settles after the wake");
    assert_eq!(
        turn.output.final_assistant_text.as_deref(),
        Some("Checked: all green.")
    );
    assert_eq!(terminals(&seen), [Some("end_turn".to_string())]);
    assert!(acp::close_session(&req.project_path, &req.conversation_id));
}

/// Antigravity's subagent titles and swarm worker launches are subagents,
/// with their fields, model and conversation; an MCP tool, a tool of another
/// kind, or a swarm action other than `add` with the same name is not.
#[test]
fn acp_antigravity_subagent_titles_and_swarm_workers_are_subagents_unless_mcp() {
    let dir = tempfile::tempdir().unwrap();
    let conversation = "5f0c3a52-2d8e-4c55-9a1f-6c1e0b7d2a11";
    let mcp_conversation = "0b8e1f4c-7d2a-4e8b-9c3f-2a6d5e1b4c70";
    let named_conversation = "c3d9a1e2-4b5f-4a6c-8d7e-9f0a1b2c3d4e";
    let script = json!({"agent_info": antigravity_info(),
    "updates": [
        {"sessionUpdate": "tool_call", "toolCallId": "sa-1", "title": "Run invoke_subagent?",
         "status": "pending", "rawInput": {"Role": "Reviewer", "Task": "Check the page."}},
        {"sessionUpdate": "tool_call_update", "toolCallId": "sa-1", "title": "Running invoke_subagent",
         "status": "in_progress"},
        {"sessionUpdate": "tool_call_update", "toolCallId": "sa-1", "status": "completed",
         "rawOutput": "Looks fine."},
        {"sessionUpdate": "tool_call", "toolCallId": "sa-2", "title": "Running start_subagent",
         "kind": "other", "status": "completed", "rawInput": {"Role": "Researcher"}},
        {"sessionUpdate": "tool_call", "toolCallId": "sa-3", "title": "Run invoke_subagent",
         "status": "completed"},
        {"sessionUpdate": "tool_call", "toolCallId": "mcp-1", "title": "Running invoke_subagent",
         "status": "completed", "_meta": {"is_mcp_tool_call": true}},
        // The MCP marker may first come on an update, after the title
        // classified the call, and after it reported a conversation.
        {"sessionUpdate": "tool_call", "toolCallId": "mcp-2", "title": "Running invoke_subagent",
         "status": "in_progress", "rawOutput": {"conversationId": mcp_conversation}},
        {"sessionUpdate": "tool_call_update", "toolCallId": "mcp-2", "status": "in_progress",
         "_meta": {"is_mcp_tool_call": true}},
        {"sessionUpdate": "tool_call", "toolCallId": format!("{mcp_conversation}:c1"),
         "title": "Read file", "kind": "read", "status": "completed"},
        {"sessionUpdate": "tool_call_update", "toolCallId": "mcp-2", "status": "completed"},
        {"sessionUpdate": "tool_call", "toolCallId": "ex-1", "title": "Run invoke_subagent",
         "kind": "execute", "status": "completed"},
        {"sessionUpdate": "tool_call", "toolCallId": "sw-1", "title": "Running swarm",
         "status": "in_progress",
         "rawInput": {"action": "add", "role": "Implementer", "name": "worker-a",
                      "tasks": ["Write the parser.", "Test it."], "model": "gemini-3-flash"}},
        {"sessionUpdate": "tool_call_update", "toolCallId": "sw-1", "status": "in_progress",
         "rawOutput": {"conversation_id": conversation, "model": "gemini-3-pro"}},
        {"sessionUpdate": "tool_call", "toolCallId": format!("{conversation}:c1"), "title": "Read file",
         "kind": "read", "status": "completed"},
        {"sessionUpdate": "tool_call_update", "toolCallId": "sw-1", "status": "completed"},
        // A swarm worker named by its programmatic name, whatever its title.
        {"sessionUpdate": "tool_call", "toolCallId": "sw-3", "name": "swarm",
         "title": "Add a test worker", "status": "in_progress",
         "rawInput": {"action": "add", "role": "Tester", "brief": "Test the parser."},
         "rawOutput": {"conversation_id": named_conversation, "model": "gemini-3-flash"}},
        {"sessionUpdate": "tool_call", "toolCallId": format!("{named_conversation}:c1"),
         "title": "Run tests", "kind": "execute", "status": "completed"},
        {"sessionUpdate": "tool_call_update", "toolCallId": "sw-3", "status": "completed"},
        {"sessionUpdate": "tool_call", "toolCallId": "sw-2", "title": "Running swarm",
         "status": "completed", "rawInput": {"action": "list"}},
        chunk("agent_message_chunk", "Done."),
    ]});
    let (result, seen) = run(&request(dir.path(), script, json!({})), |_| {});
    result.expect("turn");
    let last = |id: &str| {
        seen.iter()
            .rev()
            .find_map(|event| event.tool_call.clone().filter(|call| call["id"] == id))
            .unwrap_or_else(|| panic!("{id} reported"))
    };
    for id in ["sa-1", "sa-2", "sa-3", "sw-1"] {
        assert_eq!(last(id)["kind"], "subagent", "{id}");
    }
    for id in ["mcp-1", "mcp-2", "sw-2"] {
        assert_eq!(last(id)["kind"], "dynamic_tool", "{id}");
    }
    assert_eq!(last("mcp-2")["name"], "Running invoke_subagent");
    assert!(
        last(&format!("{mcp_conversation}:c1"))["parent_call_id"].is_null(),
        "an MCP tool owns no subagent conversation"
    );
    assert_eq!(last("ex-1")["kind"], "command_execution");
    // Every row of a recognized subagent stays one, whatever later titles say.
    assert!(seen
        .iter()
        .filter_map(|event| event.tool_call.as_ref())
        .filter(|call| call["id"] == "sa-1")
        .all(|call| call["kind"] == "subagent" && call["name"] == "invoke_subagent"));
    let reviewer = last("sa-1");
    assert_eq!(
        (&reviewer["title"], &reviewer["prompt"], &reviewer["output"]),
        (
            &json!("Reviewer"),
            &json!("Check the page."),
            &json!("Looks fine.")
        )
    );
    assert_eq!(last("sa-2")["name"], "start_subagent");
    let worker = last("sw-1");
    assert_eq!(worker["name"], "swarm");
    assert_eq!(worker["title"], "Implementer");
    assert_eq!(worker["prompt"], "Write the parser.\nTest it.");
    assert_eq!(
        worker["model"], "gemini-3-pro",
        "the model the swarm reports"
    );
    let child = last(&format!("{conversation}:c1"));
    assert_eq!(child["parent_call_id"], "sw-1");
    let named = last("sw-3");
    assert_eq!(
        [
            &named["kind"],
            &named["name"],
            &named["title"],
            &named["prompt"],
            &named["model"]
        ],
        [
            "subagent",
            "swarm",
            "Tester",
            "Test the parser.",
            "gemini-3-flash"
        ]
    );
    assert_eq!(
        last(&format!("{named_conversation}:c1"))["parent_call_id"],
        "sw-3"
    );
}

/// An Antigravity `interaction_` permission request is a question for the
/// user: one single-select choice of the offered options, answered with the
/// chosen option, or cancelled when declined. The policy never answers it.
#[test]
fn acp_antigravity_interaction_permission_is_a_question_not_a_policy_answer() {
    let option = |id: &str, name: &str| json!({"optionId": id, "name": name, "kind": "allow_once"});
    for (reply, expected) in [
        (
            json!({"action": "accept", "content": {"choice": "sqlite"}}),
            json!({"outcome": "selected", "optionId": "sqlite"}),
        ),
        (
            json!({"action": "decline"}),
            json!({"outcome": "cancelled"}),
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let script = json!({"agent_info": antigravity_info(),

            "permission": {
                "toolCall": {"toolCallId": "interaction_7", "title": "Which database?"},
                "options": [option("pg", "Postgres"), option("sqlite", "SQLite")],
            },
            "updates": [chunk("agent_message_chunk", "Asked.")],
        });
        let req = request(dir.path(), script, json!({"permission_policy": "allow"}));
        let (project, conversation) = (req.project_path.clone(), req.conversation_id.clone());
        let delivered = Arc::new(Mutex::new(Vec::new()));
        let (result, seen) = run(&req, {
            let delivered = Arc::clone(&delivered);
            move |event| {
                let Some(asked) = event.request_user_input.as_ref() else {
                    return;
                };
                if asked.get("status").is_some() {
                    return;
                }
                let id = asked["request_id"].as_str().unwrap();
                let reply = serde_json::from_value(reply.clone()).unwrap();
                delivered
                    .lock()
                    .unwrap()
                    .push(acp::answer(&project, &conversation, id, reply));
            }
        });
        result.expect("turn");
        assert_eq!(*delivered.lock().unwrap(), [true]);
        let forms = forms_seen(&seen);
        assert_eq!(forms.len(), 1, "an answered question never expires");
        let form = &forms[0].1["form"];
        assert_eq!(form["message"], "Which database?");
        assert_eq!(
            form["schema"],
            json!({
                "type": "object",
                "properties": {"choice": {"type": "string", "title": "Answer", "oneOf": [
                    {"const": "pg", "title": "Postgres"},
                    {"const": "sqlite", "title": "SQLite"},
                ]}},
                "required": ["choice"],
            })
        );
        let answer = reply_to(dir.path(), "permission-1");
        assert_eq!(answer.len(), 1);
        assert_eq!(answer[0]["result"]["outcome"], expected);
        assert!(other(&seen, "warning").is_empty());
        assert!(acp::close_session(&req.project_path, &req.conversation_id));
    }
}

/// A call an update first shows is `update_steps` is the plan from then on,
/// and the row shown for it before is closed; one its title shows is never
/// a row, and its plan comes when an update brings the steps; an MCP tool
/// that shares the title and input stays a tool call.
#[test]
fn acp_antigravity_update_steps_named_by_a_later_update_become_plan_updates() {
    let dir = tempfile::tempdir().unwrap();
    let steps = |first: &str| json!({"steps": [{"title": "Read the code", "status": first}]});
    let script = json!({"agent_info": antigravity_info(),
    "updates": [
        {"sessionUpdate": "tool_call", "toolCallId": "steps-1", "title": "", "status": "pending"},
        {"sessionUpdate": "tool_call_update", "toolCallId": "steps-1", "title": "Run update_steps",
         "status": "in_progress", "rawInput": steps("in_progress")},
        {"sessionUpdate": "tool_call_update", "toolCallId": "steps-1", "status": "completed",
         "rawInput": steps("done")},
        {"sessionUpdate": "tool_call", "toolCallId": "steps-2", "title": "Run update_steps",
         "status": "pending"},
        {"sessionUpdate": "tool_call_update", "toolCallId": "steps-2", "status": "in_progress"},
        {"sessionUpdate": "tool_call_update", "toolCallId": "steps-2", "status": "completed",
         "rawInput": steps("pending")},
        {"sessionUpdate": "tool_call", "toolCallId": "mcp-1", "title": "Run update_steps",
         "status": "completed", "rawInput": steps("done"), "_meta": {"is_mcp_tool_call": true}},
        chunk("agent_message_chunk", "Done."),
    ]});
    let (result, seen) = run(&request(dir.path(), script, json!({})), |_| {});
    result.expect("turn");
    let plans = other(&seen, "plan_updated")
        .into_iter()
        .map(|event| event.details.unwrap()["entries"][0]["status"].clone())
        .collect::<Vec<_>>();
    assert_eq!(
        plans,
        [json!("in_progress"), json!("completed"), json!("pending")]
    );
    let calls = seen
        .iter()
        .filter_map(|event| event.tool_call.as_ref())
        .map(|call| (call["id"].clone(), call["status"].clone()))
        .collect::<Vec<_>>();
    assert_eq!(calls, [(json!("mcp-1"), json!("completed"))]);
}

/// Runs a turn on an Antigravity 1.5.0 that steers, sending `msg-1` into it
/// once its first prompt is working. `script` adds to the fake's script.
fn steered(
    dir: &Path,
    script: Value,
) -> (
    AgentTurnRequest,
    Result<AcpTurn, String>,
    Vec<TurnStreamEvent>,
) {
    steered_with(dir, script, |_, _| {})
}

/// [`steered`], with `on_event` seeing each event and the turn's request.
fn steered_with(
    dir: &Path,
    script: Value,
    on_event: impl Fn(&AgentTurnRequest, &TurnStreamEvent) + Send + Sync + 'static,
) -> (
    AgentTurnRequest,
    Result<AcpTurn, String>,
    Vec<TurnStreamEvent>,
) {
    let mut full = json!({
        "agent_info": {"name": "antigravity", "version": "1.5.0"},
        "await_steer": true,
        "prompt_updates": [
            [chunk("agent_message_chunk", "Working on it.")],
            [chunk("agent_message_chunk", "Still on the first ask.")],
        ],
    });
    full.as_object_mut()
        .unwrap()
        .extend(script.as_object().unwrap().clone());
    let req = request(dir, full, json!({}));
    let working = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let handle = std::thread::spawn({
        let (req, working) = (req.clone(), Arc::clone(&working));
        move || {
            let seen_by = req.clone();
            run(&req, move |event| {
                if event.content_delta.as_deref() == Some("Working on it.") {
                    working.store(true, std::sync::atomic::Ordering::SeqCst);
                }
                on_event(&seen_by, event);
            })
        }
    });
    let started = std::time::Instant::now();
    while !working.load(std::sync::atomic::Ordering::SeqCst) {
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(acp::send_message(
        &req.project_path,
        &req.conversation_id,
        "msg-1",
        "Check the tests too."
    ));
    let (result, seen) = handle.join().unwrap();
    (req, result, seen)
}

/// The steering prompt's answer decides the turn: the prompt it steered
/// answering later, with an error or another stop reason, changes nothing.
#[test]
fn acp_antigravity_steering_answer_outranks_a_late_answer_to_the_steered_prompt() {
    for late in ["error", "max_tokens"] {
        let dir = tempfile::tempdir().unwrap();
        let (req, result, seen) = steered(
            dir.path(),
            json!({"late_original": late, "prompt_updates": [
                [chunk("agent_message_chunk", "Working on it.")],
                [chunk("agent_message_chunk", "Checked the tests too.")],
            ]}),
        );
        let turn = result.unwrap_or_else(|error| panic!("{late}: {error}"));
        assert_eq!(turn.stop_reason, StopReason::EndTurn, "{late}");
        assert_eq!(
            turn.output.final_assistant_text.as_deref(),
            Some("Checked the tests too."),
            "{late}"
        );
        assert!(other(&seen, "user_message_not_delivered").is_empty());
        assert_eq!(terminals(&seen), [Some("end_turn".to_string())], "{late}");
        assert!(acp::close_session(&req.project_path, &req.conversation_id));
    }
}

/// An MCP tool titled `Run schedule` is no background schedule: pending at
/// `end_turn`, it does not hold the turn.
#[test]
fn acp_antigravity_mcp_tool_titled_schedule_does_not_hold_the_turn() {
    let dir = tempfile::tempdir().unwrap();
    let script = json!({"agent_info": antigravity_info(),
    "updates": [
        {"sessionUpdate": "tool_call", "toolCallId": "mcp-1", "title": "Run schedule",
         "status": "pending", "_meta": {"is_mcp_tool_call": true}},
        chunk("agent_message_chunk", "Done."),
    ]});
    let started = std::time::Instant::now();
    let (result, seen) = run(&request(dir.path(), script, json!({})), |_| {});
    let turn = result.expect("turn");
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
    assert_eq!(turn.output.final_assistant_text.as_deref(), Some("Done."));
    assert_eq!(terminals(&seen), [Some("end_turn".to_string())]);
}

/// A steering prompt the harness refuses is reported not delivered, whether
/// the refusal comes before the prompt it steered answers or after; the turn
/// ends as that prompt did, its message whole and its final answer, also
/// when a second steer is sent before the first settles and both are refused.
#[test]
fn acp_antigravity_refused_steering_is_not_delivered_in_either_order() {
    for steers in [1, 2] {
        for order in ["first", "last"] {
            let case = format!("{steers} steers, refused {order}");
            let dir = tempfile::tempdir().unwrap();
            let second = Arc::new(Mutex::new(None));
            let (req, result, seen) = steered_with(
                dir.path(),
                json!({"steer_error": order, "steers": steers}),
                {
                    let second = Arc::clone(&second);
                    move |req, event| {
                        let first_delivered = event.kind
                            == TurnStreamEventKind::Other("user_message_delivered".into())
                            && event.source.item_id.as_deref() == Some("msg-1");
                        if steers == 2 && first_delivered {
                            // Sent from another thread, as this one delivers events.
                            let (req, second) = (req.clone(), Arc::clone(&second));
                            std::thread::spawn(move || {
                                let sent = acp::send_message(
                                    &req.project_path,
                                    &req.conversation_id,
                                    "msg-2",
                                    "Run the linter too.",
                                );
                                *second.lock().unwrap() = Some(sent);
                            });
                        }
                    }
                },
            );
            let turn = result.unwrap_or_else(|error| panic!("{case}: {error}"));
            assert_eq!(turn.stop_reason, StopReason::EndTurn, "{case}");
            let mut messages = vec![("msg-1", "Check the tests too.")];
            if steers == 2 {
                assert_eq!(*second.lock().unwrap(), Some(true), "{case}");
                messages.push(("msg-2", "Run the linter too."));
            }
            for (id, text) in messages {
                let reports = seen
                    .iter()
                    .filter(|event| event.source.item_id.as_deref() == Some(id))
                    .map(|event| (event.kind.clone(), event.message.clone().unwrap()))
                    .collect::<Vec<_>>();
                assert_eq!(
                    reports,
                    [
                        (
                            TurnStreamEventKind::Other("user_message_delivered".into()),
                            text.to_string()
                        ),
                        (
                            TurnStreamEventKind::Other("user_message_not_delivered".into()),
                            "Not delivered: the harness refused it: steering refused (-32603)"
                                .to_string()
                        ),
                    ],
                    "{case}: {id}"
                );
            }
            let expected_text = if order == "first" {
                "Working on it.Still on the first ask."
            } else {
                "Working on it."
            };
            let completed = seen
                .iter()
                .filter(|event| event.kind == TurnStreamEventKind::ContentCompleted)
                .map(|event| (event.message.clone().unwrap(), event.phase.clone().unwrap()))
                .collect::<Vec<_>>();
            assert_eq!(
                completed,
                [(expected_text.to_string(), "final_answer".to_string())],
                "{case}"
            );
            assert_eq!(
                turn.output.final_assistant_text.as_deref(),
                Some(expected_text),
                "{case}"
            );
            assert!(received(dir.path(), "session/cancel").is_empty());
            assert_eq!(terminals(&seen), [Some("end_turn".to_string())], "{case}");
            assert!(acp::close_session(&req.project_path, &req.conversation_id));
        }
    }
}

/// A refused steer undoes only its own split: refused after the turn's
/// message it split has ended and a later steer split the next, it leaves
/// that later steer's answer a message of its own.
#[test]
fn acp_antigravity_refused_steer_leaves_a_later_steers_split() {
    let dir = tempfile::tempdir().unwrap();
    let second = Arc::new(Mutex::new(None));
    let (req, result, seen) = steered_with(
        dir.path(),
        json!({"steer_error": "earlier", "steers": 2,
        "between_steers": [chunk("agent_message_chunk", "Between steers.")],
        "prompt_updates": [
            [chunk("agent_message_chunk", "Working on it.")],
            [chunk("agent_message_chunk", "Ran the linter too.")],
        ]}),
        {
            let second = Arc::clone(&second);
            move |req, event| {
                if event.kind == TurnStreamEventKind::ContentDelta
                    && event.content_delta.as_deref() == Some("Between steers.")
                {
                    // Sent from another thread, as this one delivers events.
                    let (req, second) = (req.clone(), Arc::clone(&second));
                    std::thread::spawn(move || {
                        let sent = acp::send_message(
                            &req.project_path,
                            &req.conversation_id,
                            "msg-2",
                            "Run the linter too.",
                        );
                        *second.lock().unwrap() = Some(sent);
                    });
                }
            }
        },
    );
    let turn = result.expect("turn");
    assert_eq!(*second.lock().unwrap(), Some(true));
    assert_eq!(turn.stop_reason, StopReason::EndTurn);
    assert_eq!(other(&seen, "user_message_not_delivered").len(), 1);
    assert_eq!(
        other(&seen, "user_message_not_delivered")[0]
            .source
            .item_id
            .as_deref(),
        Some("msg-1")
    );
    let completed = seen
        .iter()
        .filter(|event| event.kind == TurnStreamEventKind::ContentCompleted)
        .map(|event| (event.message.clone().unwrap(), event.phase.clone().unwrap()))
        .collect::<Vec<_>>();
    assert_eq!(
        completed,
        [
            ("Working on it.".to_string(), "commentary".to_string()),
            ("Between steers.".to_string(), "commentary".to_string()),
            (
                "Ran the linter too.".to_string(),
                "final_answer".to_string()
            ),
        ]
    );
    assert_eq!(
        turn.output.final_assistant_text.as_deref(),
        Some("Ran the linter too.")
    );
    assert_eq!(terminals(&seen), [Some("end_turn".to_string())]);
    assert!(acp::close_session(&req.project_path, &req.conversation_id));
}

/// The turn's completed messages, with each one's channel and phase.
fn completed_messages(
    seen: &[TurnStreamEvent],
) -> Vec<(String, Option<TurnStreamChannel>, Option<String>)> {
    seen.iter()
        .filter(|event| event.kind == TurnStreamEventKind::ContentCompleted)
        .map(|event| {
            (
                event.message.clone().unwrap(),
                event.channel.clone(),
                event.phase.clone(),
            )
        })
        .collect()
}

/// The turn's message a steer the harness took interrupts stays progress:
/// with nothing after the steer, whether the steered prompt answers first
/// or late, it completes as commentary, not the turn's final answer.
#[test]
fn acp_antigravity_accepted_steer_with_no_reply_leaves_progress_commentary() {
    for late in [None, Some("end_turn")] {
        let dir = tempfile::tempdir().unwrap();
        let mut script = json!({"prompt_updates": [
            [chunk("agent_message_chunk", "Working on it.")],
            [],
        ]});
        if let Some(late) = late {
            script["late_original"] = json!(late);
        }
        let (req, result, seen) = steered(dir.path(), script);
        result.unwrap_or_else(|error| panic!("{late:?}: {error}"));
        assert!(other(&seen, "user_message_not_delivered").is_empty());
        assert_eq!(
            completed_messages(&seen),
            [(
                "Working on it.".to_string(),
                Some(TurnStreamChannel::Assistant),
                Some("commentary".to_string())
            )],
            "{late:?}"
        );
        assert!(acp::close_session(&req.project_path, &req.conversation_id));
    }
}

/// An accepted steer ends the turn's unnamed reasoning as it does its
/// unnamed reply; named reasoning continues across it as one message.
#[test]
fn acp_antigravity_accepted_steer_splits_unnamed_reasoning_only() {
    let named = |text: &str| {
        json!({"sessionUpdate": "agent_thought_chunk", "messageId": "t1",
               "content": {"type": "text", "text": text}})
    };
    let cases = [
        (
            chunk("agent_thought_chunk", "Working on it."),
            chunk("agent_thought_chunk", "Thinking about tests."),
            vec!["Working on it.", "Thinking about tests."],
        ),
        (
            named("Working on it."),
            named(" Thinking about tests."),
            vec!["Working on it. Thinking about tests."],
        ),
    ];
    for (before, after, reasoning) in cases {
        let dir = tempfile::tempdir().unwrap();
        let (req, result, seen) = steered(
            dir.path(),
            json!({"prompt_updates": [
                [before],
                [after, chunk("agent_message_chunk", "Checked the tests too.")],
            ]}),
        );
        result.expect("turn");
        let mut expected = reasoning
            .iter()
            .map(|text| (text.to_string(), Some(TurnStreamChannel::Reasoning), None))
            .collect::<Vec<_>>();
        expected.push((
            "Checked the tests too.".to_string(),
            Some(TurnStreamChannel::Assistant),
            Some("final_answer".to_string()),
        ));
        assert_eq!(completed_messages(&seen), expected);
        assert!(acp::close_session(&req.project_path, &req.conversation_id));
    }
}

/// A question the harness asks during a scheduled wakeup pauses settling:
/// answered after the wakeup's settle window has passed, it still reaches
/// the harness, and the turn settles once the harness acts on the answer.
#[test]
fn acp_antigravity_question_during_a_wakeup_waits_for_its_answer() {
    let dir = tempfile::tempdir().unwrap();
    let gate = dir.path().join("wake");
    let usage = json!({"sessionUpdate": "usage_update", "used": 1200, "size": 200000});
    let script = json!({"agent_info": antigravity_info(),

        "updates": [
            {"sessionUpdate": "tool_call", "toolCallId": "sched-1", "title": "Running schedule",
             "status": "in_progress"},
            chunk("agent_message_chunk", "I'll check back."),
        ],
        "post_prompt_gate": gate,
        "post_prompt_updates": [
            {"sessionUpdate": "tool_call_update", "toolCallId": "sched-1", "status": "completed"},
            chunk("agent_message_chunk", "Checking."),
            // Settles two seconds after this, unless a question waits.
            usage,
            {"jsonrpc": "2.0", "id": "ask-1", "method": "session/request_permission", "params": {
                "sessionId": "fake-session",
                "toolCall": {"toolCallId": "interaction_1", "title": "Which database?"},
                "options": [
                    {"optionId": "pg", "name": "Postgres", "kind": "allow_once"},
                    {"optionId": "sqlite", "name": "SQLite", "kind": "allow_once"},
                ],
            }},
            chunk("agent_message_chunk", " Using SQLite."),
            usage,
        ],
    });
    let req = request(dir.path(), script, json!({}));
    let (project, conversation) = (req.project_path.clone(), req.conversation_id.clone());
    let delivered = Arc::new(Mutex::new(Vec::new()));
    let (result, seen) = run(&req, {
        let delivered = Arc::clone(&delivered);
        move |event| {
            if event.message.as_deref() == Some("I'll check back.") {
                std::fs::write(&gate, "").unwrap();
            }
            let Some(asked) = event.request_user_input.as_ref() else {
                return;
            };
            if asked.get("status").is_some() {
                return;
            }
            let (project, conversation, delivered) = (
                project.clone(),
                conversation.clone(),
                Arc::clone(&delivered),
            );
            let id = asked["request_id"].as_str().unwrap().to_string();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(3));
                let reply = serde_json::from_value(
                    json!({"action": "accept", "content": {"choice": "sqlite"}}),
                )
                .unwrap();
                delivered
                    .lock()
                    .unwrap()
                    .push(acp::answer(&project, &conversation, &id, reply));
            });
        }
    });
    let turn = result.expect("turn settles after the answer");
    assert_eq!(*delivered.lock().unwrap(), [true]);
    assert_eq!(forms_seen(&seen).len(), 1, "the question never expired");
    assert_eq!(
        reply_to(dir.path(), "ask-1")[0]["result"]["outcome"],
        json!({"outcome": "selected", "optionId": "sqlite"})
    );
    assert!(turn
        .output
        .final_assistant_text
        .as_deref()
        .is_some_and(|text| text.ends_with("Using SQLite.")));
    assert_eq!(terminals(&seen), [Some("end_turn".to_string())]);
    assert!(acp::close_session(&req.project_path, &req.conversation_id));
}

/// Steering leaves streaming messages open: the turn's own message, named
/// and continued after a refused steer, completes once with all its text,
/// and a subagent's message streams across an accepted steer.
#[test]
fn acp_antigravity_steering_keeps_named_and_subagent_messages_whole() {
    let named = |text: &str| {
        json!({"sessionUpdate": "agent_message_chunk", "messageId": "m1",
               "content": {"type": "text", "text": text}})
    };
    let dir = tempfile::tempdir().unwrap();
    let (req, result, seen) = steered(
        dir.path(),
        json!({"steer_error": "first", "prompt_updates": [
            [named("Working on it.")],
            [named(" Still on it.")],
        ]}),
    );
    let turn = result.expect("turn");
    let completed = seen
        .iter()
        .filter(|event| event.kind == TurnStreamEventKind::ContentCompleted)
        .map(|event| (event.message.clone().unwrap(), event.phase.clone().unwrap()))
        .collect::<Vec<_>>();
    assert_eq!(
        completed,
        [(
            "Working on it. Still on it.".to_string(),
            "final_answer".to_string()
        )]
    );
    assert_eq!(
        turn.output.final_assistant_text.as_deref(),
        Some("Working on it. Still on it.")
    );
    assert!(acp::close_session(&req.project_path, &req.conversation_id));

    let sub = |text: &str| {
        json!({"sessionUpdate": "agent_message_chunk", "_meta": {"parent_tool_call_id": "sa-1"},
               "content": {"type": "text", "text": text}})
    };
    let dir = tempfile::tempdir().unwrap();
    let (req, result, seen) = steered(
        dir.path(),
        json!({"prompt_updates": [
            [
                {"sessionUpdate": "tool_call", "toolCallId": "sa-1", "title": "Running invoke_subagent",
                 "status": "in_progress"},
                sub("Sub one."),
                chunk("agent_message_chunk", "Working on it."),
            ],
            [
                sub(" Sub two."),
                {"sessionUpdate": "tool_call_update", "toolCallId": "sa-1", "status": "completed"},
                chunk("agent_message_chunk", "Checked the tests too."),
            ],
        ]}),
    );
    result.expect("turn");
    let subagent = seen
        .iter()
        .filter(|event| {
            event.kind == TurnStreamEventKind::ContentCompleted
                && event.source.parent_call_id.as_deref() == Some("sa-1")
        })
        .map(|event| event.message.clone().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(subagent, ["Sub one. Sub two."]);
    assert!(acp::close_session(&req.project_path, &req.conversation_id));
}

/// A harness that is not Antigravity keeps its tools and permissions as
/// ACP reports them, whatever their titles or IDs: an `update_steps` tool is
/// a row, `start_subagent` a tool, a pending `schedule` no background work,
/// and an `interaction_` permission the configured policy's to answer.
#[test]
fn acp_non_antigravity_tools_and_permissions_keep_their_plain_meaning() {
    let dir = tempfile::tempdir().unwrap();
    let script = json!({
        "agent_info": {"name": "other-agent", "version": "2.0.0"},
        "updates": [
            {"sessionUpdate": "tool_call", "toolCallId": "steps-1", "title": "Run update_steps",
             "status": "completed", "rawInput": {"steps": [{"title": "A", "status": "done"}]}},
            {"sessionUpdate": "tool_call", "toolCallId": "sa-1", "title": "Running start_subagent",
             "status": "completed"},
            {"sessionUpdate": "tool_call", "toolCallId": "sched-1", "title": "Run schedule",
             "status": "pending"},
            chunk("agent_message_chunk", "Done."),
        ],
        "permission": {
            "toolCall": {"toolCallId": "interaction_7", "title": "Which database?"},
            "options": [
                {"optionId": "pg", "name": "Postgres", "kind": "allow_once"},
                {"optionId": "no", "name": "No", "kind": "reject_once"},
            ],
        },
    });
    let started = std::time::Instant::now();
    let (result, seen) = run(
        &request(dir.path(), script, json!({"permission_policy": "allow"})),
        |_| {},
    );
    let turn = result.expect("turn");
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
    assert_eq!(turn.output.final_assistant_text.as_deref(), Some("Done."));
    assert!(other(&seen, "plan_updated").is_empty());
    let kinds = seen
        .iter()
        .filter_map(|event| event.tool_call.as_ref())
        .map(|call| (call["id"].clone(), call["kind"].clone()))
        .collect::<Vec<_>>();
    assert_eq!(
        kinds,
        [
            (json!("steps-1"), json!("dynamic_tool")),
            (json!("sa-1"), json!("dynamic_tool")),
            (json!("sched-1"), json!("dynamic_tool")),
        ]
    );
    assert!(forms_seen(&seen).is_empty());
    assert_eq!(
        reply_to(dir.path(), "permission-1")[0]["result"]["outcome"],
        json!({"outcome": "selected", "optionId": "pg"})
    );
}

/// Harness discovery reports steering as live turns negotiate it: supported
/// for Antigravity 1.5.0 or later, not for an older one or another agent.
#[test]
fn acp_discovery_reports_steering_as_turns_negotiate_it() {
    let dir = tempfile::tempdir().unwrap();
    for (info, state) in [
        (
            json!({"name": "antigravity", "version": "1.5.0"}),
            "supported",
        ),
        (
            json!({"name": "antigravity", "version": "1.4.9"}),
            "unsupported",
        ),
        (
            json!({"name": "antigravity", "version": "1.5.0-rc.1"}),
            "unsupported",
        ),
        (
            json!({"name": "other-agent", "version": "9.0.0"}),
            "unsupported",
        ),
    ] {
        let script = json!({"agent_info": info, "log": dir.path().join("acp.log")});
        let harness = serde_json::from_value(json!({
            "name": "Fake ACP",
            "executable": FAKE,
            "env": {"SPARK_FAKE_ACP": script.to_string()},
        }))
        .unwrap();
        let found = acp::discover("fake", &harness, Default::default(), dir.path());
        assert_eq!(found.setup_status, "ready", "{:?}", found.error);
        assert_eq!(found.capabilities["steering"].state, state, "{info}");
    }
}

/// A cancellation the user asks for decides the turn even after a steering
/// prompt answered `end_turn`, once the prompt it steered acknowledges it.
#[test]
fn acp_antigravity_cancel_after_a_steering_answer_ends_the_turn_cancelled() {
    let dir = tempfile::tempdir().unwrap();
    let (req, result, _) = steered_with(
        dir.path(),
        json!({
            "late_original": "await_cancel",
            "usages": [null, {"inputTokens": 10, "outputTokens": 5, "totalTokens": 15}],
        }),
        |req, event| {
            // The steering prompt has answered.
            if event.source.raw_kind.as_deref() == Some("prompt_usage") {
                assert!(acp::interrupt(&req.project_path, &req.conversation_id));
            }
        },
    );
    assert_eq!(result.expect("turn").stop_reason, StopReason::Cancelled);
    assert_eq!(received(dir.path(), "session/cancel").len(), 1);
    assert!(acp::close_session(&req.project_path, &req.conversation_id));
}

/// A cancel decides a steered turn after the steered prompt answered
/// `end_turn`, whether the harness fails the steering prompt for it or never
/// answers it and is stopped after the grace period.
#[test]
fn acp_antigravity_cancel_after_the_steered_prompt_answered_ends_the_turn_cancelled() {
    for on_cancel in ["error", "ignore"] {
        let dir = tempfile::tempdir().unwrap();
        let (req, result, seen) = steered_with(
            dir.path(),
            json!({
                "steer_on_cancel": on_cancel,
                "usages": [{"inputTokens": 10, "outputTokens": 5, "totalTokens": 15}, null],
            }),
            |req, event| {
                // The steered prompt has answered; the steering one is open.
                if event.source.raw_kind.as_deref() == Some("prompt_usage") {
                    assert!(acp::interrupt(&req.project_path, &req.conversation_id));
                }
            },
        );
        let turn = result.unwrap_or_else(|error| panic!("{on_cancel}: {error}"));
        assert_eq!(turn.stop_reason, StopReason::Cancelled, "{on_cancel}");
        assert!(turn.record.is_none(), "{on_cancel}");
        assert_eq!(
            terminals(&seen),
            Vec::<Option<String>>::new(),
            "{on_cancel}"
        );
        assert!(other(&seen, "user_message_not_delivered").is_empty());
        assert_eq!(received(dir.path(), "session/cancel").len(), 1);
        acp::close_session(&req.project_path, &req.conversation_id);
    }
}

/// A steered turn's usage is the deciding answer's, the steering prompt's,
/// whichever answer arrives first, and none when that answer reports none.
#[test]
fn acp_antigravity_steered_turn_usage_does_not_depend_on_answer_order() {
    let original = json!({"inputTokens": 10, "outputTokens": 5, "totalTokens": 15});
    let steering = json!({"inputTokens": 13, "outputTokens": 7, "totalTokens": 20});
    for steering_usage in [steering, Value::Null] {
        // The steered prompt answers first, then after the steering one.
        let usages = [None, Some("end_turn")].map(|late| {
            let dir = tempfile::tempdir().unwrap();
            let mut script = json!({"usages": [original, steering_usage]});
            if let Some(late) = late {
                script["late_original"] = json!(late);
            }
            let (req, result, _) = steered(dir.path(), script);
            let turn = result.expect("turn");
            assert!(acp::close_session(&req.project_path, &req.conversation_id));
            turn.output.token_usage
        });
        assert_eq!(usages[0], usages[1], "{steering_usage}");
        assert_eq!(usages[0].is_some(), !steering_usage.is_null());
    }
}

/// An Antigravity `schedule` holds the turn for its wake whatever ACP kind it
/// reports, such as `execute`; a daemon one does not.
#[test]
fn acp_antigravity_schedule_of_any_kind_holds_the_turn_for_its_wake() {
    let dir = tempfile::tempdir().unwrap();
    let gate = dir.path().join("wake");
    let script = json!({
        "agent_info": antigravity_info(),
        "updates": [
            {"sessionUpdate": "tool_call", "toolCallId": "sched-1", "title": "Running schedule",
             "kind": "execute", "status": "pending", "rawInput": {"delay": "1m"}},
            {"sessionUpdate": "tool_call", "toolCallId": "sched-2", "title": "Running schedule",
             "kind": "execute", "status": "pending", "rawInput": {"IsDaemon": true}},
            chunk("agent_message_chunk", "I'll check back."),
        ],
        "post_prompt_gate": gate,
        "post_prompt_updates": [
            {"sessionUpdate": "tool_call_update", "toolCallId": "sched-1", "status": "completed"},
            chunk("agent_message_chunk", "Woke up: all green."),
            {"sessionUpdate": "usage_update", "used": 1200, "size": 200000},
        ],
    });
    let req = request(dir.path(), script, json!({}));
    let held = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let completed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let handle = std::thread::spawn({
        let (req, held, completed) = (req.clone(), Arc::clone(&held), Arc::clone(&completed));
        move || {
            run(&req, move |event| {
                if event.kind == TurnStreamEventKind::ContentCompleted
                    && event.message.as_deref() == Some("I'll check back.")
                {
                    held.store(true, std::sync::atomic::Ordering::SeqCst);
                }
                if event.kind == TurnStreamEventKind::TurnCompleted {
                    completed.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            })
        }
    });
    let started = std::time::Instant::now();
    while !held.load(std::sync::atomic::Ordering::SeqCst) {
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert!(
        !completed.load(std::sync::atomic::Ordering::SeqCst),
        "the scheduled wake holds the turn open"
    );
    std::fs::write(&gate, "").unwrap();
    let (result, seen) = handle.join().unwrap();
    let turn = result.expect("turn settles after the wake, not the daemon");
    assert_eq!(
        turn.output.final_assistant_text.as_deref(),
        Some("Woke up: all green.")
    );
    assert_eq!(terminals(&seen), [Some("end_turn".to_string())]);
    assert!(acp::close_session(&req.project_path, &req.conversation_id));
}

/// A subagent's `role` titles it on every harness; only an Antigravity
/// swarm worker takes its `name`, `brief`, reported model or snake_case
/// `conversation_id`, and an empty reported model keeps its input's.
#[test]
fn acp_swarm_fields_apply_only_to_antigravity_swarm_workers() {
    let child_conv = "11111111-2222-3333-4444-555555555555";
    let swarm_fields = json!({
        "rawInput": {"role": "Swarm role", "name": "worker-1", "brief": "Swarm brief"},
        "rawOutput": {"model": "swarm-model", "conversation_id": child_conv},
    });
    let call = |id: &str, title: &str, extra: Value| {
        let mut call = json!({"sessionUpdate": "tool_call", "toolCallId": id,
            "title": title, "status": "completed"});
        call.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        call
    };
    let child = call(
        &format!("{child_conv}:call-1"),
        "Read file",
        json!({"kind": "read"}),
    );
    let mut agent = swarm_fields.clone();
    agent["_meta"] = json!({"toolName": "Agent"});
    let cases = [
        (
            json!({"name": "opencode", "version": "1.5.0"}),
            call("sub-1", "Run Agent", agent),
        ),
        // Not `invoke_subagent`, which adopts a lone unnamed conversation.
        (
            antigravity_info(),
            call("sub-1", "Running start_subagent", swarm_fields),
        ),
    ];
    for (agent_info, subagent) in cases {
        let dir = tempfile::tempdir().unwrap();
        let script = json!({"agent_info": agent_info,
            "updates": [subagent, child, chunk("agent_message_chunk", "Done.")]});
        let (result, seen) = run(&request(dir.path(), script, json!({})), |_| {});
        result.expect("turn");
        let last = |id: &str| {
            seen.iter()
                .rev()
                .find_map(|event| event.tool_call.clone().filter(|call| call["id"] == id))
                .unwrap_or_else(|| panic!("{id} reported"))
        };
        let sub = last("sub-1");
        assert_eq!(
            (&sub["kind"], &sub["title"]),
            (&json!("subagent"), &json!("Swarm role"))
        );
        assert!(sub.get("prompt").is_none(), "{sub}");
        assert!(sub.get("model").is_none(), "{sub}");
        assert!(last(&format!("{child_conv}:call-1"))
            .get("parent_call_id")
            .is_none());
    }

    let dir = tempfile::tempdir().unwrap();
    let script = json!({"agent_info": antigravity_info(), "updates": [
        call("sw-1", "Running swarm", json!({
            "rawInput": {"action": "add", "name": "worker-1", "model": "gemini-3-flash"},
            "rawOutput": {"model": " ", "conversation_id": child_conv}})),
        chunk("agent_message_chunk", "Done."),
    ]});
    let (result, seen) = run(&request(dir.path(), script, json!({})), |_| {});
    result.expect("turn");
    let worker = seen
        .iter()
        .find_map(|event| event.tool_call.clone().filter(|call| call["id"] == "sw-1"))
        .expect("swarm worker");
    assert_eq!(
        [&worker["kind"], &worker["title"], &worker["model"]],
        ["subagent", "worker-1", "gemini-3-flash"]
    );
}

/// Runs a turn, failing once it takes longer than a held turn would not.
fn run_promptly(request: &AgentTurnRequest) -> (Result<AcpTurn, String>, Vec<TurnStreamEvent>) {
    let (sender, receiver) = std::sync::mpsc::channel();
    let request = request.clone();
    std::thread::spawn(move || sender.send(run(&request, |_| {})));
    receiver
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("the turn was not held open")
}

/// A denied pending Antigravity `schedule` and an unstarted blank
/// placeholder hold neither their own turn nor the next on the warm session,
/// and neither is ever reported, not even as a failed tool.
#[test]
fn acp_antigravity_denied_schedule_and_blank_placeholder_hold_no_turn() {
    let dir = tempfile::tempdir().unwrap();
    let script = json!({"agent_info": antigravity_info(),
        "prompt_permissions": [{
            "toolCall": {"toolCallId": "sched-1", "title": "Run schedule?"},
            "options": [{"optionId": "no", "name": "No", "kind": "reject_once"}],
        }, null],
        "prompt_updates": [
            [
                {"sessionUpdate": "tool_call", "toolCallId": "sched-1", "title": "Run schedule?",
                 "status": "pending", "rawInput": {"delay": "5m"}},
                {"sessionUpdate": "tool_call", "toolCallId": "blank-1", "title": "",
                 "status": "in_progress"},
            ],
            [],
        ],
        "answers": ["Not scheduled.", "Next answer."],
    });
    let first = request(dir.path(), script, json!({"permission_policy": "deny"}));
    let (result, seen) = run_promptly(&first);
    let turn = result.expect("first turn");
    assert_eq!(
        turn.output.final_assistant_text.as_deref(),
        Some("Not scheduled.")
    );
    let reported = |seen: &[TurnStreamEvent]| {
        seen.iter()
            .filter_map(|event| event.tool_call.as_ref())
            .map(|call| (call["id"].clone(), call["status"].clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(reported(&seen), [(json!("sched-1"), json!("pending"))]);

    let second = with_history(first.clone(), &turn.record.expect("session record"));
    let (result, seen) = run_promptly(&second);
    let turn = result.expect("second turn");
    assert_eq!(
        turn.output.final_assistant_text.as_deref(),
        Some("Next answer.")
    );
    assert_eq!(
        launches(dir.path()),
        1,
        "the warm session served both turns"
    );
    assert!(reported(&seen).is_empty(), "{:?}", reported(&seen));
    assert_eq!(terminals(&seen), [Some("end_turn".to_string())]);
    assert!(acp::close_session(
        &first.project_path,
        &first.conversation_id
    ));
}

/// A late answer to the steered prompt, outranked by the steering answer,
/// reports no usage over the deciding answer's.
#[test]
fn acp_antigravity_outranked_late_answer_reports_no_usage() {
    let dir = tempfile::tempdir().unwrap();
    let (req, result, seen) = steered(
        dir.path(),
        json!({"late_original": "end_turn", "usages": [
            {"inputTokens": 100, "outputTokens": 1, "totalTokens": 101},
            {"inputTokens": 7, "outputTokens": 3, "totalTokens": 10},
        ]}),
    );
    let turn = result.expect("turn");
    let deciding = json!({
        "input_tokens": 7, "cached_input_tokens": 0, "cache_creation_input_tokens": 0,
        "output_tokens": 3, "reasoning_tokens": null, "total_tokens": 10,
    });
    assert_eq!(turn.output.token_usage, Some(deciding.clone()));
    let usage_events = seen
        .iter()
        .filter(|event| event.kind == TurnStreamEventKind::TokenUsageUpdated)
        .map(|event| event.token_usage.clone())
        .collect::<Vec<_>>();
    assert_eq!(usage_events, [Some(deciding)]);
    assert!(acp::close_session(&req.project_path, &req.conversation_id));
}
