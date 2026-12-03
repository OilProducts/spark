//! Fake Claude Code CLI for process contracts: speaks just enough of the
//! `claude -p --output-format stream-json` surface to exercise the backend.

use serde_json::{json, Value};
use std::env;
use std::io::{Read, Write};

fn main() {
    // Bound blocked protocol contracts so a missing answer fails instead of hanging the gate.
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_secs(15));
        eprintln!("fake Claude Code timed out waiting for control traffic");
        std::process::exit(3);
    });
    let args = env::args().skip(1).collect::<Vec<_>>();
    if args.first().map(String::as_str) == Some("auth") {
        fake_auth(&args[1..]);
    }
    let mut model = String::from("claude-opus-4-8");
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--model" {
            if let Some(value) = iter.next() {
                model = value.clone();
            }
        }
    }

    if let Ok(log_path) = env::var("SPARK_FAKE_CLAUDE_CODE_LOG") {
        if !log_path.trim().is_empty() {
            if let Ok(mut log) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&log_path)
            {
                let background =
                    env::var("CLAUDE_CODE_DISABLE_BACKGROUND_TASKS").unwrap_or_default();
                // The file is gone once the turn ends, so record its content.
                let instructions = args
                    .windows(2)
                    .find(|pair| pair[0] == "--append-system-prompt-file")
                    .and_then(|pair| std::fs::read_to_string(&pair[1]).ok())
                    .map(|text| format!("\nAPPEND_SYSTEM_PROMPT={text}"))
                    .unwrap_or_default();
                let path_first = env::var_os("PATH")
                    .and_then(|path| env::split_paths(&path).next())
                    .map(|dir| dir.display().to_string())
                    .unwrap_or_default();
                let config_dir = env::var("CLAUDE_CONFIG_DIR").unwrap_or_default();
                let _ = writeln!(
                    log,
                    "{}\nCLAUDE_CODE_DISABLE_BACKGROUND_TASKS={background}\nBASH_MAX_TIMEOUT_MS={}\nCLAUDE_CODE_AUTO_COMPACT_WINDOW={}\nCLAUDE_CONFIG_DIR={config_dir}\nCLAUDE_CODE_DISABLE_AUTO_MEMORY={}\nMCP_CONNECTION_NONBLOCKING={}\nPATH_FIRST={path_first}{instructions}\n-- invocation --",
                    args.join("\n"),
                    env::var("BASH_MAX_TIMEOUT_MS").unwrap_or_default(),
                    env::var("CLAUDE_CODE_AUTO_COMPACT_WINDOW").unwrap_or_default(),
                    env::var("CLAUDE_CODE_DISABLE_AUTO_MEMORY").unwrap_or_default(),
                    env::var("MCP_CONNECTION_NONBLOCKING").unwrap_or_default()
                );
            }
        }
    }

    // Control-protocol mode: with stream-json input the caller drives via
    // control requests (model discovery) instead of a prompt turn, and keeps
    // stdin open, so answer line by line instead of reading to EOF.
    let mut prompt_uuid = String::new();
    if args
        .windows(2)
        .any(|pair| pair[0] == "--input-format" && pair[1] == "stream-json")
    {
        let stdin = std::io::stdin();
        let mut line = String::new();
        while stdin
            .read_line(&mut line)
            .map(|read| read > 0)
            .unwrap_or(false)
        {
            if let Ok(message) = serde_json::from_str::<serde_json::Value>(&line) {
                if message["type"] == "user" {
                    assert_eq!(message["message"]["role"], "user");
                    prompt_uuid = message["uuid"]
                        .as_str()
                        .expect("user messages carry a uuid")
                        .to_string();
                    assert_user_content(&message["message"]["content"]);
                    append_log(&format!("USER_CONTENT={}", message["message"]["content"]));
                    break;
                }
                if message["type"] == "control_request"
                    && message["request"]["subtype"] == "get_usage"
                {
                    // Trimmed from a real CLI 2.1.296 reply.
                    println!(
                        "{}",
                        serde_json::json!({
                            "type": "control_response",
                            "response": {
                                "subtype": "success",
                                "request_id": message["request_id"],
                                "response": {
                                    "subscription_type": "max",
                                    "rate_limits_available": true,
                                    "rate_limits": {"five_hour": null, "limits": [
                                        {"kind": "weekly_all", "group": "weekly", "percent": 33, "resets_at": "2026-11-23T23:59:59.830429+00:00", "scope": null, "is_active": true},
                                        {"kind": "weekly_scoped", "group": "weekly", "percent": 8, "resets_at": "2026-11-23T23:59:59.830575+00:00", "scope": {"model": {"id": null, "display_name": "Fable"}, "surface": null}, "is_active": false},
                                    ]},
                                },
                            },
                        })
                    );
                    line.clear();
                    continue;
                }
                if message["type"] == "control_request"
                    && message["request"]["subtype"] == "list_models"
                {
                    println!(
                        "{}",
                        serde_json::json!({
                            "type": "control_response",
                            "response": {
                                "subtype": "success",
                                "request_id": message["request_id"],
                                "response": {"models": [
                                    {
                                        "value": "default",
                                        "displayName": "Default (recommended)",
                                        "resolvedModel": "claude-fable-5[1m]",
                                    },
                                    {
                                        "value": "claude-fable-5[1m]",
                                        "displayName": "Fable",
                                        "supportsEffort": true,
                                        "supportedEffortLevels": ["low", "high"],
                                        "supportsFastMode": true,
                                    },
                                    {"value": "sonnet", "displayName": "Sonnet", "supportsFastMode": false},
                                ]},
                            },
                        })
                    );
                    return;
                }
            }
            line.clear();
        }
    }

    let mode = env::var("SPARK_FAKE_CLAUDE_CODE_MODE").unwrap_or_default();
    if mode == "resume-failure" && args.iter().any(|arg| arg == "--resume") {
        eprintln!("simulated resumed-session failure");
        std::process::exit(1);
    }
    if mode.starts_with("missing-session") && args.iter().any(|arg| arg == "--resume") {
        // As CLI 2.1.330 fails a resume of a session it does not have: an
        // error result under a session id it never saves, then exit 1. Slow,
        // it comes after the adapter gave up on system/init and closed stdin.
        if mode == "missing-session-slow" {
            drain_stdin();
        }
        println!(
            "{}",
            json!({"type": "result", "subtype": "error_during_execution", "is_error": true,
                "session_id": "sess-never-saved", "num_turns": 0,
                "errors": ["No conversation found with session ID: sess-dead"]})
        );
        std::process::exit(1);
    }
    if mode == "setup-refused" {
        // As CLI 2.1.330 reports managed settings refusing the turn: a
        // success subtype, with no system/init, whose terminal reason fails.
        println!(
            "{}",
            json!({"type": "result", "subtype": "success", "is_error": false, "result": "",
                "session_id": "sess-never-saved", "num_turns": 0, "terminal_reason": "turn_setup_failed",
                "errors": ["Your organization's settings could not be loaded."]})
        );
        return;
    }
    let session_id = if mode == "resume-failure" || mode.starts_with("missing-session") {
        "sess-fake-claude-fresh"
    } else {
        "sess-fake-claude-1"
    };
    let stdout = std::io::stdout();
    let mut out = stdout.lock();

    let emit = |out: &mut dyn Write, mut line: serde_json::Value| {
        if mode == "legacy" && line["type"] == "system" {
            line.as_object_mut().unwrap().remove("capabilities");
        }
        writeln!(out, "{line}").unwrap();
        out.flush().unwrap();
    };

    if mode == "question-before-init" {
        // Never sends system/init: the init fallback must answer the
        // outstanding question before it closes stdin.
        emit(
            &mut out,
            json!({"type": "control_request", "request_id": "early-q", "request": {"subtype": "can_use_tool", "tool_name": "AskUserQuestion", "input": {"questions": [{"question": "Which?", "options": [{"label": "A"}, {"label": "B"}]}]}}}),
        );
        let response = read_control();
        assert_eq!(response["response"]["request_id"], "early-q");
        assert_eq!(response["response"]["response"]["behavior"], "deny");
        emit(
            &mut out,
            json!({"type": "result", "subtype": "success", "is_error": false, "result": "All set.", "session_id": session_id}),
        );
        return;
    }
    // A command lifecycle frame names its command; its own uuid is unrelated.
    let lifecycle = |command: &str, state: &str| {
        json!({"type": "command_lifecycle", "session_id": session_id, "uuid": format!("frame-{state}"),
            "command_uuid": command, "state": state})
    };
    if mode.starts_with("resumed-") {
        append_log(&format!("PROMPT_UUID={prompt_uuid}"));
        emit(&mut out, lifecycle(&prompt_uuid, "queued"));
    }
    if mode == "request-before-init" {
        emit(
            &mut out,
            json!({"type": "control_request", "request_id": "early-1", "request": {"subtype": "can_use_tool", "tool_name": "Bash", "input": {"command": "true"}}}),
        );
        assert_eq!(
            read_control(),
            json!({"type": "control_response", "response": {"subtype": "success", "request_id": "early-1", "response": {"behavior": "allow", "updatedInput": {"command": "true"}}}})
        );
    }
    emit(
        &mut out,
        serde_json::json!({
            "type": "system",
            "subtype": "init",
            "session_id": session_id,
            "model": model,
            "tools": ["Bash", "Read", "Edit", "AskUserQuestion"],
            "capabilities": if mode == "legacy" { vec![] } else { vec!["interrupt_receipt_v1", "msg_lifecycle_v1"] },
        }),
    );

    if mode == "legacy" {
        let mut remaining = String::new();
        std::io::stdin().read_to_string(&mut remaining).unwrap();
        assert!(remaining.is_empty(), "legacy must receive EOF after prompt");
    }
    if mode == "blocked-sink" {
        // Needs an answer while Spark's sink is blocked, then waits to be stopped.
        append_log(&format!("PID={}", std::process::id()));
        emit(
            &mut out,
            json!({"type": "control_request", "request_id": "permission-1", "request": {"subtype": "can_use_tool", "tool_name": "Bash", "input": {"command": "true"}}}),
        );
        assert_eq!(read_control()["response"]["response"]["behavior"], "allow");
        append_log("ANSWERED");
        drain_stdin();
        return;
    }
    if mode == "invalid-utf8" {
        out.write_all(b"\xff\xfe\n").unwrap();
        out.flush().unwrap();
        drain_stdin();
        return;
    }
    // Unix only, as is its contract: it closes file descriptor 0.
    #[cfg(unix)]
    if mode == "closed-stdin" {
        // Stops reading but keeps running with stdout open, so a live
        // message's write fails.
        append_log(&format!("PID={}", std::process::id()));
        drop(unsafe { <std::fs::File as std::os::fd::FromRawFd>::from_raw_fd(0) });
        emit(
            &mut out,
            json!({"type": "stream_event", "session_id": session_id,
                "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "Working."}}}),
        );
        std::thread::sleep(std::time::Duration::from_secs(60));
        return;
    }
    if mode == "flood" {
        // A burst of output while the sink is blocked, then a result that
        // takes the live message along.
        let delta = |text: &str| {
            json!({"type": "stream_event", "session_id": session_id,
                "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": text}}})
        };
        emit(&mut out, delta("Working."));
        let live = read_control();
        assert_eq!(live["type"], "user");
        for _ in 0..300 {
            emit(&mut out, delta("."));
        }
        emit(
            &mut out,
            json!({"type": "result", "subtype": "success", "is_error": false, "result": "Done.",
                "session_id": session_id, "user_message_uuids": [live["uuid"]]}),
        );
        drain_stdin();
        append_log("STDIN_CLOSED");
        return;
    }
    if mode.starts_with("malformed") {
        if mode == "malformed-json" {
            writeln!(out, "{{invalid").unwrap();
            out.flush().unwrap();
        } else if mode == "malformed-response" {
            // An unknown id, then missing, null and non-string ids, which must
            // not be taken for the absent context-usage request.
            for response in [
                json!({"subtype": "success", "request_id": "unknown", "response": {"still_queued": []}}),
                json!({"subtype": "success", "response": {"totalTokens": 1, "maxTokens": 2}}),
                json!({"subtype": "success", "request_id": null, "response": {}}),
                json!({"subtype": "success", "request_id": 7, "response": {}}),
            ] {
                emit(
                    &mut out,
                    json!({"type": "control_response", "response": response}),
                );
            }
        } else {
            emit(
                &mut out,
                json!({"type": "control_request", "request": {"subtype": "can_use_tool"}}),
            );
        }
        emit(
            &mut out,
            json!({"type": "control_request", "request_id": "after-malformed", "request": {"subtype": "can_use_tool", "tool_name": "Bash", "input": {"command": "true"}}}),
        );
        assert_eq!(
            read_control(),
            json!({"type": "control_response", "response": {"subtype": "success", "request_id": "after-malformed", "response": {"behavior": "allow", "updatedInput": {"command": "true"}}}})
        );
    }
    if mode == "unknown-subtype" {
        emit(
            &mut out,
            json!({"type": "control_request", "request_id": "unknown-1", "request": {"subtype": "mystery"}}),
        );
        assert_eq!(
            read_control(),
            json!({"type": "control_response", "response": {"subtype": "error", "request_id": "unknown-1", "error": "unsupported control request subtype: mystery"}})
        );
    }
    if mode == "duplicate-id" {
        // Each repeat of an answered id still gets exactly one answer.
        for (id, request, error) in [
            (
                "dup-1",
                json!({"subtype": "can_use_tool"}),
                "can_use_tool needs a tool_name and an object input",
            ),
            (
                "dup-2",
                json!({"subtype": "mystery"}),
                "unsupported control request subtype: mystery",
            ),
        ] {
            emit(
                &mut out,
                json!({"type": "control_request", "request_id": id, "request": request}),
            );
            assert_eq!(
                read_control()["response"],
                json!({"subtype": "error", "request_id": id, "error": error})
            );
            emit(
                &mut out,
                json!({"type": "control_request", "request_id": id, "request": {"subtype": "can_use_tool", "tool_name": "Bash", "input": {"command": "true"}}}),
            );
            assert_eq!(
                read_control()["response"],
                json!({"subtype": "error", "request_id": id, "error": "duplicate control request id"})
            );
        }
    }
    if mode == "question-denied" {
        emit(
            &mut out,
            json!({"type": "control_request", "request_id": "question-1", "request": {"subtype": "can_use_tool", "tool_name": "AskUserQuestion", "input": {"questions": [{"question": "Which color?", "options": [{"label": "Red"}]}]}}}),
        );
        let denial = read_control();
        assert_eq!(denial["response"]["request_id"], "question-1");
        assert_eq!(denial["response"]["response"]["behavior"], "deny");
        assert!(denial["response"]["response"]["message"]
            .as_str()
            .unwrap()
            .contains("best judgment"));
    }
    if mode == "exit-plan-mode" {
        // Probe 1: ExitPlanMode reaches can_use_tool with the plan as input.
        emit(
            &mut out,
            json!({"type": "control_request", "request_id": "exit-plan", "session_id": session_id, "request": {"subtype": "can_use_tool", "tool_name": "ExitPlanMode", "input": {"plan": "# Plan\n\n- Do the thing.", "planFilePath": "/tmp/plan.md"}}}),
        );
        let answer = read_control()["response"].clone();
        assert_eq!(answer["request_id"], "exit-plan");
        if args
            .windows(2)
            .any(|pair| pair == ["--permission-mode", "plan"])
        {
            assert_eq!(answer["response"]["behavior"], "deny");
            assert!(answer["response"]["message"]
                .as_str()
                .unwrap()
                .contains("submitted to the user for review"));
        } else {
            assert_eq!(answer["response"]["behavior"], "allow");
        }
    }
    if mode == "background" || mode == "background-interrupt" {
        // Probe 3: a background task keeps the session working past the
        // first result, and its completion starts a follow-up turn.
        let usage = |input: u64, output: u64| {
            json!({"claude-opus-4-8": {"inputTokens": input, "outputTokens": output,
            "cacheReadInputTokens": 0, "cacheCreationInputTokens": 0, "thinkingTokens": 0, "costUSD": 0.0}})
        };
        let tasks = |live: bool| {
            let mut tasks = vec![
                json!({"task_id": "watch", "task_type": "monitor", "description": "watcher", "ambient": true}),
            ];
            if live {
                tasks.push(
                    json!({"task_id": "build", "task_type": "local_bash", "description": "build"}),
                );
            }
            json!({"type": "system", "subtype": "background_tasks_changed", "session_id": session_id, "tasks": tasks})
        };
        if mode == "background" {
            emit(
                &mut out,
                json!({"type": "assistant", "session_id": session_id, "message": {"role": "assistant", "content": [{"type": "tool_use", "id": "toolu_build", "name": "Bash", "input": {"command": "cargo build", "run_in_background": true}}]}}),
            );
            emit(
                &mut out,
                json!({"type": "user", "session_id": session_id, "parent_tool_use_id": null, "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_build", "content": "Command running in background with ID: build"}]}}),
            );
            // A background Agent, as CLI 2.1.296 launches one: a blank
            // parent id is the turn's own, and its tool_result only says it
            // launched.
            emit(
                &mut out,
                json!({"type": "assistant", "session_id": session_id, "parent_tool_use_id": "", "message": {"role": "assistant", "content": [{"type": "tool_use", "id": "toolu_bg_agent", "name": "Agent", "input": {"description": "Review the backend", "prompt": "Review it.", "run_in_background": true}}]}}),
            );
            emit(
                &mut out,
                json!({"type": "user", "session_id": session_id, "parent_tool_use_id": "", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_bg_agent", "content": [{"type": "text", "text": "Async agent launched successfully. (This tool result is internal metadata, not the agent's reply.)"}]}]},
                    "tool_use_result": {"isAsync": true, "status": "async_launched", "agentId": "agent-bg"}}),
            );
        }
        emit(&mut out, tasks(true));
        emit(
            &mut out,
            json!({"type": "assistant", "session_id": session_id, "message": {"role": "assistant", "content": [{"type": "text", "text": "Started a background build."}]}}),
        );
        emit(
            &mut out,
            json!({"type": "result", "subtype": "success", "is_error": false, "result": "Started a background build.",
                "session_id": session_id, "result_index": 0, "queued_turn_count": 0, "modelUsage": usage(3, 30)}),
        );
        if mode == "background" {
            emit(
                &mut out,
                json!({"type": "system", "subtype": "task_notification", "session_id": session_id, "task_id": "build", "tool_use_id": "toolu_build", "status": "completed", "summary": "Build done"}),
            );
            emit(
                &mut out,
                json!({"type": "system", "subtype": "task_notification", "session_id": session_id, "task_id": "agent-bg", "tool_use_id": "toolu_bg_agent", "status": "completed", "summary": "Backend looks fine."}),
            );
            emit(&mut out, tasks(false));
            // CLI 2.1.330 answers the notification with an empty result
            // before the wake turn it starts.
            emit(
                &mut out,
                json!({"type": "result", "subtype": "success", "is_error": false, "result": "",
                    "session_id": session_id, "num_turns": 0, "origin": {"kind": "task-notification"}}),
            );
            emit(
                &mut out,
                json!({"type": "assistant", "session_id": session_id, "message": {"role": "assistant", "content": [{"type": "text", "text": "Build finished."}]}}),
            );
            emit(
                &mut out,
                json!({"type": "result", "subtype": "success", "is_error": false, "result": "Build finished.",
                    "session_id": session_id, "result_index": 1, "queued_turn_count": 0, "modelUsage": usage(5, 50)}),
            );
        }
        drain_stdin();
        append_log("STDIN_CLOSED");
        return;
    }
    if mode == "session-state" {
        // As CLI 2.1.335 reports its session state when asked: `idle` while
        // a background Bash task still runs, then `running` across queued
        // task notifications after the task list empties, through a result
        // that is not the turn's last.
        let reads = env::var("CLAUDE_CODE_SDK_READS_SESSION_STATE").as_deref() == Ok("1");
        let state = |out: &mut dyn Write, state: &str| {
            if reads {
                emit(
                    out,
                    json!({"type": "system", "subtype": "session_state_changed", "session_id": session_id,
                        "state": state, "sdk_host_only": true}),
                );
            }
        };
        let tasks = |live: bool| {
            let tasks = if live {
                vec![json!({"task_id": "build", "task_type": "local_bash", "description": "build"})]
            } else {
                Vec::new()
            };
            json!({"type": "system", "subtype": "background_tasks_changed", "session_id": session_id, "tasks": tasks})
        };
        let answer = |out: &mut dyn Write, text: &str| {
            emit(
                out,
                json!({"type": "assistant", "session_id": session_id, "message": {"role": "assistant", "content": [{"type": "text", "text": text}]}}),
            );
            emit(
                out,
                json!({"type": "result", "subtype": "success", "is_error": false, "result": text,
                    "session_id": session_id, "num_turns": 1, "queued_turn_count": 0,
                    "modelUsage": {"claude-opus-4-8": {"inputTokens": 3, "outputTokens": 30,
                        "cacheReadInputTokens": 0, "cacheCreationInputTokens": 0, "thinkingTokens": 0, "costUSD": 0.0}}}),
            );
        };
        state(&mut out, "running");
        emit(&mut out, tasks(true));
        answer(&mut out, "Started a background build.");
        state(&mut out, "idle");
        emit(
            &mut out,
            json!({"type": "system", "subtype": "task_notification", "session_id": session_id, "task_id": "build", "status": "completed", "summary": "Build done"}),
        );
        emit(&mut out, tasks(false));
        state(&mut out, "running");
        answer(&mut out, "Noted the build.");
        answer(&mut out, "Build finished.");
        state(&mut out, "idle");
        // Frames racing the context usage request must not end the turn
        // again: a late init and an empty result before the answer.
        let request = read_control();
        emit(
            &mut out,
            json!({"type": "system", "subtype": "init", "session_id": session_id, "model": model,
                "capabilities": ["interrupt_receipt_v1"]}),
        );
        emit(
            &mut out,
            json!({"type": "result", "subtype": "success", "is_error": false, "result": "",
                "session_id": session_id, "num_turns": 0, "queued_turn_count": 0}),
        );
        assert!(answer_context_usage(&request), "{request}");
        drain_stdin();
        return;
    }
    if mode.starts_with("resumed-") {
        // As CLI 2.1.296 resumes a session whose background task expired: it
        // queues the prompt, answers a task notification of its own with an
        // unrelated result, and only then starts the prompt. -unstarted never
        // reports the start; only its result names the prompt.
        let usage = |input: u64, output: u64| {
            json!({"claude-opus-4-8": {"inputTokens": input, "outputTokens": output,
            "cacheReadInputTokens": 0, "cacheCreationInputTokens": 0, "thinkingTokens": 0, "costUSD": 0.0}})
        };
        if mode != "resumed-current" {
            emit(&mut out, lifecycle("foreign-command", "started"));
            emit(
                &mut out,
                json!({"type": "result", "subtype": "success", "is_error": false,
                    "result": if mode == "resumed-stale-empty" { "" } else { "UNRELATED OLD ANSWER" },
                    "session_id": session_id, "queued_turn_count": 0, "user_message_uuids": [], "modelUsage": usage(7, 70)}),
            );
            emit(&mut out, lifecycle("foreign-command", "completed"));
        }
        if mode != "resumed-unstarted" {
            emit(&mut out, lifecycle(&prompt_uuid, "started"));
        }
        emit(
            &mut out,
            json!({"type": "system", "subtype": "status", "status": "requesting", "session_id": session_id,
                "user_message_uuids": [prompt_uuid]}),
        );
        emit(
            &mut out,
            json!({"type": "control_request", "request_id": "current-permission", "request": {"subtype": "can_use_tool", "tool_name": "Bash", "input": {"command": "true"}}}),
        );
        // A turn that ended at the unrelated result asks for its context
        // usage first: answer, and never send the current answer.
        let reply = read_control();
        if answer_context_usage(&reply) {
            return;
        }
        assert_eq!(reply["response"]["request_id"], "current-permission");
        emit(
            &mut out,
            json!({"type": "assistant", "session_id": session_id, "message": {"role": "assistant", "content": [{"type": "text", "text": "CURRENT ANSWER"}]}}),
        );
        append_log("CURRENT_RESULT");
        emit(
            &mut out,
            json!({"type": "result", "subtype": "success", "is_error": false, "result": "CURRENT ANSWER",
                "session_id": session_id, "queued_turn_count": 0, "user_message_uuids": [prompt_uuid], "modelUsage": usage(9, 90)}),
        );
        drain_stdin();
        return;
    }
    if mode == "mid-turn-continue" {
        // The text block streaming when the message arrives keeps streaming
        // the moment the CLI reads it.
        emit(
            &mut out,
            json!({"type": "stream_event", "session_id": session_id,
                "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "Working"}}}),
        );
        let message = read_control();
        let uuid = message["uuid"].as_str().expect("uuid").to_string();
        emit(
            &mut out,
            json!({"type": "stream_event", "session_id": session_id,
                "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": " still."}}}),
        );
        emit(
            &mut out,
            json!({"type": "assistant", "session_id": session_id, "message": {"role": "assistant", "content": [{"type": "text", "text": "Working still."}]}}),
        );
        emit(
            &mut out,
            json!({"type": "assistant", "session_id": session_id, "message": {"role": "assistant", "content": [{"type": "text", "text": "Read your note."}]}}),
        );
        emit(
            &mut out,
            json!({"type": "result", "subtype": "success", "is_error": false, "result": "Read your note.",
                "session_id": session_id, "queued_turn_count": 0, "user_message_uuids": [uuid]}),
        );
        drain_stdin();
        return;
    }
    if mode == "mid-turn-dropped" || mode == "mid-turn-dropped-late" {
        // The CLI drops a live message unread, before or after the result
        // that would have listed it.
        emit(
            &mut out,
            json!({"type": "stream_event", "session_id": session_id,
                "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "Working."}}}),
        );
        let message = read_control();
        assert_eq!(message["type"], "user");
        let dropped = lifecycle(
            message["uuid"].as_str().expect("uuid"),
            if mode == "mid-turn-dropped" {
                "cancelled"
            } else {
                "discarded"
            },
        );
        if mode == "mid-turn-dropped" {
            emit(&mut out, dropped.clone());
        } else {
            emit(
                &mut out,
                lifecycle(dropped["command_uuid"].as_str().unwrap(), "queued"),
            );
        }
        emit(
            &mut out,
            json!({"type": "assistant", "session_id": session_id, "message": {"role": "assistant", "content": [{"type": "text", "text": "Done."}]}}),
        );
        emit(
            &mut out,
            // Late, the result still counts the message as queued.
            json!({"type": "result", "subtype": "success", "is_error": false, "result": "Done.",
                "session_id": session_id, "queued_turn_count": u64::from(mode == "mid-turn-dropped-late"),
                "user_message_uuids": [], "modelUsage": {"claude-opus-4-8": {"inputTokens": 3, "outputTokens": 30}}}),
        );
        if mode == "mid-turn-dropped-late" {
            emit(&mut out, dropped);
        }
        drain_stdin();
        append_log("STDIN_CLOSED");
        return;
    }
    if mode == "mid-turn-refused-overlap" {
        // A result counts a queued command of the CLI's own; the live
        // message, never queued, is refused after it.
        emit(
            &mut out,
            json!({"type": "stream_event", "session_id": session_id,
                "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "Working."}}}),
        );
        let message = read_control();
        assert_eq!(message["type"], "user");
        emit(&mut out, lifecycle("auto-continue", "queued"));
        emit(
            &mut out,
            json!({"type": "result", "subtype": "success", "is_error": false, "result": "Done.",
                "session_id": session_id, "queued_turn_count": 1, "user_message_uuids": []}),
        );
        emit(
            &mut out,
            lifecycle(message["uuid"].as_str().expect("uuid"), "refused"),
        );
        emit(&mut out, lifecycle("auto-continue", "started"));
        // Only a turn still held open can answer.
        emit(
            &mut out,
            json!({"type": "control_request", "request_id": "continued-1", "request": {"subtype": "can_use_tool", "tool_name": "Bash", "input": {"command": "true"}}}),
        );
        assert_eq!(read_control()["response"]["request_id"], "continued-1");
        emit(
            &mut out,
            json!({"type": "assistant", "session_id": session_id, "message": {"role": "assistant", "content": [{"type": "text", "text": "Continued."}]}}),
        );
        emit(
            &mut out,
            json!({"type": "result", "subtype": "success", "is_error": false, "result": "Continued.",
                "session_id": session_id, "queued_turn_count": 0, "user_message_uuids": []}),
        );
        drain_stdin();
        append_log("STDIN_CLOSED");
        return;
    }
    if mode == "mid-turn-message" || mode == "mid-turn-stop" {
        // Probe 4: a message with no priority folds into the running turn and
        // a later result lists its uuid.
        emit(
            &mut out,
            json!({"type": "stream_event", "session_id": session_id,
                "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "Working."}}}),
        );
        emit(
            &mut out,
            json!({"type": "assistant", "session_id": session_id, "message": {"role": "assistant", "content": [{"type": "text", "text": "Working."}]}}),
        );
        let message = read_control();
        assert_eq!(message["type"], "user");
        assert!(message.get("priority").is_none(), "no priority: {message}");
        let uuid = message["uuid"].as_str().expect("uuid").to_string();
        append_log(&format!("MID_TURN={}", message["message"]["content"]));
        if mode == "mid-turn-stop" {
            let interrupt = read_control();
            assert_eq!(interrupt["request"], json!({"subtype": "interrupt"}));
            // 2.1.296 names the message it still holds for a follow-up turn.
            emit(
                &mut out,
                json!({"type": "control_response", "response": {"subtype": "success", "request_id": interrupt["request_id"], "response": {"still_queued": [uuid]}}}),
            );
            emit(
                &mut out,
                json!({"type": "result", "subtype": "error_during_execution", "is_error": true,
                    "terminal_reason": "aborted_streaming", "session_id": session_id, "queued_turn_count": 0}),
            );
        } else {
            // A result that does not list the message must not end the turn.
            emit(
                &mut out,
                json!({"type": "result", "subtype": "success", "is_error": false, "result": "Working.",
                    "session_id": session_id, "queued_turn_count": 0, "user_message_uuids": []}),
            );
            // Runtime callers set a decision envelope as the final answer.
            let answer = std::env::var("SPARK_FAKE_FINAL_ANSWER")
                .unwrap_or_else(|_| "Read your note.".to_string());
            emit(
                &mut out,
                json!({"type": "assistant", "session_id": session_id, "message": {"role": "assistant", "content": [{"type": "text", "text": answer}]}}),
            );
            let mut result = json!({"type": "result", "subtype": "success", "is_error": false, "result": answer,
                "session_id": session_id, "queued_turn_count": 0, "user_message_uuids": [uuid]});
            if let Ok(structured) = serde_json::from_str::<serde_json::Value>(&answer) {
                result["structured_output"] = structured;
            }
            emit(&mut out, result);
        }
        drain_stdin();
        append_log("STDIN_CLOSED");
        return;
    }
    if mode == "queued-interrupt" {
        // A queued message holds the turn past the first result, so Stop must
        // interrupt the queued model turn instead of closing stdin.
        emit(
            &mut out,
            json!({"type": "result", "subtype": "success", "is_error": false, "result": "First answer.",
                "session_id": session_id, "queued_turn_count": 1, "modelUsage": {"claude-opus-4-8": {"inputTokens": 1, "outputTokens": 1}}}),
        );
        let interrupt = read_control();
        assert_eq!(interrupt["request"], json!({"subtype": "interrupt"}));
        emit(
            &mut out,
            json!({"type": "control_response", "response": {"subtype": "success", "request_id": interrupt["request_id"], "response": {"still_queued": []}}}),
        );
        emit(
            &mut out,
            json!({"type": "result", "subtype": "error_during_execution", "is_error": true,
                "terminal_reason": "aborted_streaming", "session_id": session_id, "queued_turn_count": 0}),
        );
        drain_stdin();
        return;
    }
    if mode == "crash-after-init" || mode == "crash-orphan" || mode == "crash-chatty-orphan" {
        if !args.iter().any(|arg| arg == "--resume") {
            emit(
                &mut out,
                json!({"type": "assistant", "session_id": session_id, "message": {"role": "assistant", "content": [{"type": "text", "text": "Working."}]}}),
            );
            if mode == "crash-orphan" {
                // A surviving descendant inherits stdout and stderr, so
                // neither reaches EOF when this process exits.
                std::process::Command::new("sleep")
                    .arg("30")
                    .spawn()
                    .unwrap();
            }
            if mode == "crash-chatty-orphan" {
                // The descendant keeps writing blank and non-JSON lines, so
                // stdout is never quiet after this process exits.
                std::process::Command::new("sh")
                    .args([
                        "-c",
                        "for i in $(seq 1500); do echo; echo noise; sleep 0.02; done",
                    ])
                    .spawn()
                    .unwrap();
            }
            std::process::exit(1);
        }
        emit(
            &mut out,
            json!({"type": "result", "subtype": "success", "is_error": false, "result": "Recovered.", "session_id": session_id}),
        );
        return;
    }
    if mode == "question"
        || mode == "dead-question"
        || mode == "dead-question-exit"
        || mode == "interrupt-question"
    {
        assert!(args
            .windows(2)
            .any(|pair| pair == ["--permission-prompt-tool", "stdio"]));
        let input = json!({"questions": [{"question": "Which color?", "header": "Color", "options": [{"label": "Red", "description": "Warm"}, {"label": "Blue", "description": "Cool"}], "multiSelect": false}]});
        emit(
            &mut out,
            json!({"type": "control_request", "request_id": "permission-1", "request": {"subtype": "can_use_tool", "tool_name": "Bash", "input": {"command": "true"}, "tool_use_id": "tool-permission"}}),
        );
        assert_eq!(
            read_control(),
            json!({"type": "control_response", "response": {"subtype": "success", "request_id": "permission-1", "response": {"behavior": "allow", "updatedInput": {"command": "true"}}}})
        );
        emit(
            &mut out,
            json!({"type": "assistant", "session_id": session_id, "message": {
                "role": "assistant", "content": [{"type": "tool_use", "id": "tool-question", "name": "AskUserQuestion", "input": input}]
            }}),
        );
        emit(
            &mut out,
            json!({"type": "control_request", "request_id": "question-1", "request": {"subtype": "can_use_tool", "tool_name": "AskUserQuestion", "input": input, "tool_use_id": "tool-question", "display_name": "AskUserQuestion", "requires_user_interaction": true}}),
        );
        if mode == "dead-question-exit" {
            std::process::exit(1);
        }
        if mode == "question" {
            let mut answered = input.clone();
            answered["answers"] = json!({"Which color?": "Blue"});
            assert_eq!(
                read_control(),
                json!({"type": "control_response", "response": {"subtype": "success", "request_id": "question-1", "response": {"behavior": "allow", "updatedInput": answered}}})
            );
        }
    }
    if mode == "interrupt"
        || mode == "interrupt-question"
        || mode == "interrupt-wrong-id"
        || mode == "interrupt-aborted"
        || mode == "interrupt-error"
    {
        if mode != "interrupt-question" {
            emit(
                &mut out,
                json!({"type": "stream_event", "session_id": session_id,
            "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "Shortened turn."}}}),
            );
        }
        let interrupt = read_control();
        assert_eq!(interrupt["type"], "control_request");
        assert_eq!(interrupt["request"], json!({"subtype": "interrupt"}));
        assert!(interrupt["request_id"].as_str().is_some());
        if mode == "interrupt-question" {
            emit(
                &mut out,
                json!({"type": "control_cancel_request", "request_id": "question-1"}),
            );
        }
        emit(
            &mut out,
            json!({"type": "control_response", "response": {"subtype": "success", "request_id": if mode == "interrupt-wrong-id" { json!("wrong") } else { interrupt["request_id"].clone() }, "response": {"still_queued": []}}}),
        );
        if mode == "interrupt-question" {
            emit(
                &mut out,
                json!({"type": "user", "session_id": session_id, "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "tool-question", "is_error": true, "content": "User rejected tool use"}]}, "tool_result_meta": [{"id": "tool-question", "non_execution_kind": "user-rejected"}]}),
            );
            emit(
                &mut out,
                json!({"type": "result", "subtype": "error_during_execution", "is_error": true,
                "terminal_reason": "aborted_tools", "session_id": session_id,
                "errors": ["[ede_diagnostic] result_type=user last_content_type=n/a stop_reason=tool_use"]}),
            );
            std::process::exit(1);
        }
    }

    if mode == "interrupt-aborted" || mode == "interrupt-error" {
        emit(
            &mut out,
            json!({"type": "result", "subtype": "error_during_execution", "is_error": true,
            "terminal_reason": if mode == "interrupt-error" { "api_error" } else { "aborted_streaming" },
            "errors": ["[ede_diagnostic] result_type=user last_content_type=n/a stop_reason=null"],
            "session_id": session_id, "num_turns": 2, "usage": {"input_tokens": 0, "output_tokens": 0}}),
        );
        std::process::exit(1);
    }

    if mode == "session-marker-error" {
        // A failure after startup whose error merely names a missing session.
        emit(
            &mut out,
            json!({"type": "assistant", "session_id": session_id, "message": {"role": "assistant", "content": [{"type": "text", "text": "Looking."}]}}),
        );
        emit(
            &mut out,
            json!({"type": "result", "subtype": "error_during_execution", "is_error": true,
                "session_id": session_id, "num_turns": 1,
                "errors": ["No conversation found with session ID: sess-dead"]}),
        );
        return;
    }
    if mode.starts_with("api-") {
        // An API failure as CLI 2.1.330 reports it: the reason is in
        // `errors`, beside its own diagnostics, and not in `result`. The
        // -auth modes also need sign-in, in a later error or in the text.
        emit(
            &mut out,
            json!({"type": "assistant", "session_id": session_id, "message": {"role": "assistant", "content": [{"type": "text", "text": "Looking."}]}}),
        );
        let mut result = json!({"type": "result", "subtype": "error_during_execution", "is_error": true,
            "session_id": session_id, "num_turns": 1, "api_error_status": 529, "terminal_reason": "api_error",
            "errors": ["[ede_diagnostic] result_type=assistant stop_reason=null", "API Error: 529 Overloaded"]});
        if mode == "api-overloaded-auth" {
            result["errors"]
                .as_array_mut()
                .unwrap()
                .push(json!("Failed to authenticate: OAuth session expired"));
        }
        if mode == "api-rate-limited-auth" {
            result["api_error_status"] = json!(429);
            result["errors"] = json!(["API Error: 429 Too Many Requests"]);
            result["result"] = json!("Not logged in \u{b7} Please run /login");
        }
        if mode == "api-rate-limited-narrated" {
            // As CLI 2.1.330 reports a 429: a success subtype, no `result`,
            // after narration that only mentions the sign-in.
            emit(
                &mut out,
                json!({"type": "assistant", "session_id": session_id, "message": {"role": "assistant", "content": [{"type": "text", "text": "The README says: if access fails, please run /login."}]}}),
            );
            result["subtype"] = json!("success");
            result["api_error_status"] = json!(429);
            result["errors"] = json!(["API Error: 429 Too Many Requests"]);
        }
        emit(&mut out, result);
        return;
    }
    if let Some(state) = mode.strip_prefix("prompt-") {
        // The CLI drops the prompt itself before reading it.
        emit(&mut out, lifecycle(&prompt_uuid, state));
        drain_stdin();
        return;
    }
    if mode == "error" || mode == "auth-error" || mode == "not-logged-in" {
        emit(
            &mut out,
            serde_json::json!({
                "type": "result",
                "subtype": "error_during_execution",
                "is_error": true,
                "result": match mode.as_str() {
                    "auth-error" => {
                        "Failed to authenticate: OAuth session expired and could not be refreshed"
                    }
                    // What a never-signed-in CLAUDE_CONFIG_DIR ends a turn with.
                    "not-logged-in" => "Not logged in \u{b7} Please run /login",
                    _ => "simulated failure",
                },
                "session_id": session_id,
                "num_turns": 1,
                "usage": {"input_tokens": 3, "output_tokens": 1},
            }),
        );
        return;
    }

    if mode.starts_with("structured") {
        // `--json-schema`: the answer arrives as a StructuredOutput call and
        // the result's text is that object. The first attempt of the
        // violation and retries modes fails; a resumed repair answers validly.
        // The retries-*-text modes leave a parseable envelope in the result
        // or in assistant text; -always never stops exhausting retries.
        let resumed = args.iter().any(|arg| arg == "--resume");
        let usage = |tokens: u64| {
            json!({"claude-opus-4-8": {"inputTokens": tokens, "outputTokens": tokens,
            "cacheReadInputTokens": 0, "cacheCreationInputTokens": 0, "thinkingTokens": 0, "costUSD": 0.0}})
        };
        let model_usage = usage(if resumed { 15 } else { 10 });
        if mode.starts_with("structured-retries") && (!resumed || mode.ends_with("-always")) {
            let leftover = json!({"decision": "rework"}).to_string();
            let mut result = json!({"type": "result", "subtype": "error_max_structured_output_retries",
                "is_error": true, "session_id": session_id, "modelUsage": model_usage});
            if mode.contains("result-text") {
                result["result"] = json!(leftover);
            }
            if mode.contains("assistant-text") {
                emit(
                    &mut out,
                    json!({"type": "assistant", "session_id": session_id, "message": {"role": "assistant",
                        "content": [{"type": "text", "text": leftover}]}}),
                );
            }
            emit(&mut out, result);
            return;
        }
        let answer = if mode == "structured-violation" && !resumed {
            json!({"decision": "approve", "context_updates": {"context.undeclared": 1}})
        } else {
            json!({"decision": "approve"})
        };
        emit(
            &mut out,
            json!({"type": "assistant", "session_id": session_id, "message": {"role": "assistant", "content": [
                {"type": "tool_use", "id": "toolu_structured", "name": "StructuredOutput", "input": answer}
            ]}}),
        );
        emit(
            &mut out,
            json!({"type": "result", "subtype": "success", "is_error": false, "result": answer.to_string(),
                "structured_output": answer, "session_id": session_id, "modelUsage": model_usage}),
        );
        return;
    }

    if mode == "status-events" {
        // Frames as CLI 2.1.296 reports compaction, retries and rate limits.
        for frame in [
            json!({"type": "system", "subtype": "api_retry", "session_id": session_id, "attempt": 2, "max_retries": 10,
                "retry_delay_ms": 3500, "error_status": 529, "error": "overloaded"}),
            json!({"type": "rate_limit_event", "session_id": session_id, "rate_limit_info": {"status": "allowed",
                "resetsAt": 1_790_000_000, "rateLimitType": "five_hour"}}),
            json!({"type": "rate_limit_event", "session_id": session_id, "rate_limit_info": {"status": "allowed_warning",
                "resetsAt": 1_790_002_800, "rateLimitType": "five_hour",
                "unifiedWindows": {"five_hour": {"utilization": 0.82, "resetsAt": 1_790_002_800}}}}),
            json!({"type": "system", "subtype": "status", "session_id": session_id, "status": "compacting"}),
            json!({"type": "system", "subtype": "status", "session_id": session_id, "status": null, "compact_result": "success"}),
            json!({"type": "system", "subtype": "compact_boundary", "session_id": session_id,
                "compact_metadata": {"trigger": "auto", "pre_tokens": 21559, "post_tokens": 1887, "duration_ms": 4697}}),
            json!({"type": "user", "session_id": session_id, "message": {"role": "user",
                "content": "This session is being continued from a previous conversation. Summary: ..."}}),
            json!({"type": "assistant", "session_id": session_id, "message": {"role": "assistant", "content": [{"type": "text", "text": "Done."}]}}),
            json!({"type": "result", "subtype": "success", "is_error": false, "result": "Done.", "session_id": session_id,
                "modelUsage": {"claude-opus-4-8": {"inputTokens": 3, "outputTokens": 30, "contextWindow": 1_000_000}}}),
        ] {
            emit(&mut out, frame);
        }
        drain_stdin();
        return;
    }
    if mode == "subagent" {
        // Frames as CLI 2.1.296 reports a synchronous Agent subagent.
        let parent = "toolu_agent";
        let sub = |content: serde_json::Value, role: &str| {
            json!({"type": role, "session_id": session_id, "parent_tool_use_id": parent,
                "agent_id": "agent-1", "message": {"role": role, "content": content}})
        };
        for frame in [
            json!({"type": "assistant", "session_id": session_id, "parent_tool_use_id": null, "message": {"role": "assistant", "content": [
                {"type": "text", "text": "Delegating."},
                {"type": "tool_use", "id": parent, "name": "Agent", "input": {
                    "description": "Find the config loader", "prompt": "Locate where config is loaded.", "subagent_type": "Explore",
                    "model": "haiku", "run_in_background": false}}]}}),
            json!({"type": "system", "subtype": "task_started", "session_id": session_id, "task_id": "task-1", "tool_use_id": parent,
                "description": "Find the config loader", "subagent_type": "Explore", "task_type": "local_agent", "spawn_depth": 1,
                "prompt": "Locate where config is loaded."}),
            sub(
                json!([{"type": "text", "text": "Locate where config is loaded."}]),
                "user",
            ),
            json!({"type": "stream_event", "session_id": session_id, "parent_tool_use_id": parent,
                "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "Subagent partial"}}}),
            sub(
                json!([{"type": "thinking", "thinking": "Subagent thinking"},
                {"type": "text", "text": "Subagent narration"},
                {"type": "tool_use", "id": "toolu_sub_grep", "name": "Grep", "input": {"pattern": "load_config", "path": "/src"}}]),
                "assistant",
            ),
            json!({"type": "system", "subtype": "task_progress", "session_id": session_id, "task_id": "task-1", "tool_use_id": parent,
                "description": "Running Grep", "usage": {"total_tokens": 1200, "tool_uses": 1, "duration_ms": 900}, "last_tool_name": "Grep"}),
            sub(
                json!([{"type": "tool_result", "tool_use_id": "toolu_sub_grep", "content": "src/config.rs"}]),
                "user",
            ),
            sub(
                json!([{"type": "text", "text": "Config loads in src/config.rs."}]),
                "assistant",
            ),
            json!({"type": "system", "subtype": "task_updated", "session_id": session_id, "task_id": "task-1",
                "patch": {"status": "completed", "end_time": 1_790_000_000}}),
            json!({"type": "system", "subtype": "task_notification", "session_id": session_id, "task_id": "task-1",
                "status": "completed", "summary": "Found the config loader", "usage": {"total_tokens": 1500, "tool_uses": 1, "duration_ms": 1500}}),
            // A long Markdown reply, as a subagent's report often is,
            // wrapped as CLI 2.1.330 hands it back to the parent model.
            json!({"type": "user", "session_id": session_id, "parent_tool_use_id": null, "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": parent, "content": [
                    {"type": "text", "text": format!(
                        "  <tools-used-before-summary>Grep</tools-used-before-summary>\n[Subagent hand-back] The text below is the final report of a subagent this session delegated to. The report follows:\n  Config loads in src/config.rs.\n  \n{}",
                        "  - detail\n".repeat(600).trim_end())},
                    {"type": "text", "text": "agentId: agent-1 (use SendMessage with to: 'agent-1' to continue this agent)\n<usage>subagent_tokens: 1500\ntool_uses: 1\nduration_ms: 1600</usage>"}]}]},
                "tool_use_result": {"status": "completed", "agentId": "agent-1", "totalDurationMs": 1600,
                    "totalTokens": 1500, "totalToolUseCount": 1}}),
            json!({"type": "assistant", "session_id": session_id, "parent_tool_use_id": null, "message": {"role": "assistant", "content": [{"type": "text", "text": "Done."}]}}),
            json!({"type": "result", "subtype": "success", "is_error": false, "result": "Done.", "session_id": session_id}),
        ] {
            emit(&mut out, frame);
        }
        drain_stdin();
        return;
    }
    if mode == "result-only" || mode == "empty-result" {
        emit(
            &mut out,
            serde_json::json!({
                "type": "result",
                "subtype": "success",
                "is_error": false,
                "result": if mode == "empty-result" { "" } else { "Result without blocks." },
                "session_id": session_id,
                "usage": {"input_tokens": 1, "output_tokens": 1},
            }),
        );
        return;
    }

    if mode == "tool-payloads" {
        for (id, name, input, output) in [
            (
                "toolu_bash_described",
                "Bash",
                serde_json::json!({"command": "cargo test", "description": "Run the tests"}),
                "tests passed",
            ),
            (
                "toolu_bash_plain",
                "Bash",
                serde_json::json!({"command": "printf first\nprintf second"}),
                "first\nsecond",
            ),
            (
                "toolu_read",
                "Read",
                serde_json::json!({"file_path": "/tmp/example.rs"}),
                "fn main() {}",
            ),
            (
                "toolu_unknown",
                "McpWidget",
                serde_json::json!({"value": 1}),
                "done",
            ),
        ] {
            emit(
                &mut out,
                serde_json::json!({"type": "assistant", "session_id": session_id,
                "message": {"role": "assistant", "content": [
                    {"type": "tool_use", "id": id, "name": name, "input": input}
                ]}}),
            );
            emit(
                &mut out,
                serde_json::json!({"type": "user", "session_id": session_id,
                "message": {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": id, "content": output}
                ]}}),
            );
        }
        emit(
            &mut out,
            serde_json::json!({"type": "result", "subtype": "success",
            "is_error": false, "result": "Tools complete.", "session_id": session_id,
            "usage": {"input_tokens": 1, "output_tokens": 1}}),
        );
        return;
    }

    if mode == "file-edits" {
        // Edit results as the CLI reports them: a structured result rides on
        // the user message, beside its tool_result blocks.
        let call = |id: &str, name: &str, input: serde_json::Value| json!({"type": "tool_use", "id": id, "name": name, "input": input});
        let result = |id: &str, is_error: bool| json!({"type": "tool_result", "tool_use_id": id, "content": "ok", "is_error": is_error});
        let edit = |old: &str, new: &str| json!({"file_path": "/p/a.rs", "old_string": old, "new_string": new});
        for (calls, results, structured) in [
            (
                vec![call("toolu_patch", "Edit", edit("b", "B"))],
                vec![result("toolu_patch", false)],
                json!({"filePath": "/p/real.rs", "structuredPatch": [
                    {"oldStart": 1, "oldLines": 3, "newStart": 1, "newLines": 3, "lines": [" a", "-b", "+B", " c"]},
                    {"oldStart": 9, "oldLines": 1, "newStart": 9, "newLines": 1, "lines": ["--- x", "+++ y"]}]}),
            ),
            (
                vec![call("toolu_edit", "Edit", edit("b\nc\n", "B\nc"))],
                vec![result("toolu_edit", false)],
                serde_json::Value::Null,
            ),
            (
                vec![call(
                    "toolu_create",
                    "Write",
                    json!({"file_path": "/p/new.rs", "content": "one\ntwo\n"}),
                )],
                vec![result("toolu_create", false)],
                json!({"type": "create", "filePath": "/p/new.rs", "content": "one\ntwo\n", "structuredPatch": []}),
            ),
            (
                vec![call(
                    "toolu_overwrite",
                    "Write",
                    json!({"file_path": "/p/a.rs", "content": "new\n"}),
                )],
                vec![result("toolu_overwrite", false)],
                json!({"type": "update", "filePath": "/p/a.rs", "content": "new\n", "originalFile": "old\n",
                    "structuredPatch": [{"oldStart": 1, "oldLines": 1, "newStart": 1, "newLines": 1, "lines": ["-old", "+new"]}]}),
            ),
            (
                vec![call(
                    "toolu_edit_empty",
                    "Edit",
                    json!({"file_path": "/p/b.rs", "old_string": "", "new_string": "x\n"}),
                )],
                vec![result("toolu_edit_empty", false)],
                serde_json::Value::Null,
            ),
            (
                vec![call(
                    "toolu_multi",
                    "MultiEdit",
                    json!({"file_path": "/p/a.rs", "edits": [
                    {"old_string": "a", "new_string": "A"}, {"old_string": "c", "new_string": "C"}]}),
                )],
                vec![result("toolu_multi", false)],
                serde_json::Value::Null,
            ),
            (
                vec![call("toolu_failed", "Edit", edit("x", "y"))],
                vec![result("toolu_failed", true)],
                serde_json::Value::Null,
            ),
            // One structured result for two tool results belongs to neither.
            (
                vec![
                    call("toolu_pair_1", "Edit", edit("p", "P")),
                    call("toolu_pair_2", "Edit", edit("q", "Q")),
                ],
                vec![result("toolu_pair_1", false), result("toolu_pair_2", false)],
                json!({"filePath": "/p/other.rs", "structuredPatch": [
                    {"oldStart": 1, "oldLines": 1, "newStart": 1, "newLines": 1, "lines": ["-z", "+Z"]}]}),
            ),
        ] {
            emit(
                &mut out,
                json!({"type": "assistant", "session_id": session_id,
                    "message": {"role": "assistant", "content": calls}}),
            );
            emit(
                &mut out,
                json!({"type": "user", "session_id": session_id, "tool_use_result": structured,
                    "message": {"role": "user", "content": results}}),
            );
        }
        emit(
            &mut out,
            json!({"type": "result", "subtype": "success", "is_error": false,
                "result": "Edited.", "session_id": session_id}),
        );
        return;
    }

    if mode == "empty-thinking" {
        // What the CLI streams when it withholds thinking text.
        for line in [
            serde_json::json!({"type": "stream_event", "session_id": session_id,
                "event": {"type": "message_start"}}),
            serde_json::json!({"type": "stream_event", "session_id": session_id,
                "event": {"type": "content_block_start", "index": 0,
                    "content_block": {"type": "thinking", "thinking": "", "signature": ""}}}),
            serde_json::json!({"type": "system", "subtype": "thinking_tokens", "session_id": session_id,
                "estimated_tokens": 50, "estimated_tokens_delta": 50}),
            serde_json::json!({"type": "stream_event", "session_id": session_id,
                "event": {"type": "content_block_delta", "index": 0,
                    "delta": {"type": "thinking_delta", "thinking": "", "estimated_tokens": 50}}}),
            serde_json::json!({"type": "system", "subtype": "thinking_tokens", "session_id": session_id,
                "estimated_tokens": 186, "estimated_tokens_delta": 136}),
            serde_json::json!({"type": "assistant", "session_id": session_id,
                "message": {"role": "assistant", "content": [{"type": "thinking", "thinking": "", "signature": "s"}]}}),
            serde_json::json!({"type": "stream_event", "session_id": session_id,
                "event": {"type": "content_block_stop", "index": 0}}),
            serde_json::json!({"type": "assistant", "session_id": session_id,
                "message": {"role": "assistant", "content": [{"type": "text", "text": "All set."}]}}),
            serde_json::json!({"type": "result", "subtype": "success", "is_error": false,
                "result": "All set.", "session_id": session_id,
                "usage": {"input_tokens": 1, "output_tokens": 2}}),
        ] {
            emit(&mut out, line);
        }
        return;
    }

    if mode == "thinking-delta-estimates" {
        // Only the deltas carry estimates: no system thinking_tokens frames.
        let delta = |tokens: u64| {
            serde_json::json!({"type": "stream_event", "session_id": session_id,
                "event": {"type": "content_block_delta", "index": 0,
                    "delta": {"type": "thinking_delta", "thinking": "", "estimated_tokens": tokens}}})
        };
        emit(
            &mut out,
            serde_json::json!({"type": "stream_event", "session_id": session_id,
                "event": {"type": "content_block_start", "index": 0,
                    "content_block": {"type": "thinking", "thinking": "", "signature": ""}}}),
        );
        emit(&mut out, delta(50));
        // Past the adapter's one-second throttle, so an update shows live.
        std::thread::sleep(std::time::Duration::from_millis(1100));
        emit(&mut out, delta(120));
        emit(&mut out, delta(186));
        for line in [
            serde_json::json!({"type": "assistant", "session_id": session_id,
                "message": {"role": "assistant", "content": [{"type": "thinking", "thinking": "", "signature": "s"}]}}),
            serde_json::json!({"type": "stream_event", "session_id": session_id,
                "event": {"type": "content_block_stop", "index": 0}}),
            serde_json::json!({"type": "result", "subtype": "success", "is_error": false,
                "result": "All set.", "session_id": session_id,
                "usage": {"input_tokens": 1, "output_tokens": 2}}),
        ] {
            emit(&mut out, line);
        }
        return;
    }

    if mode == "multi-block" {
        for line in [
            serde_json::json!({"type": "stream_event", "session_id": session_id,
                "event": {"type": "message_start"}}),
            serde_json::json!({"type": "stream_event", "session_id": session_id,
                "event": {"type": "content_block_delta", "index": 0,
                    "delta": {"type": "text_delta", "text": "First block."}}}),
            serde_json::json!({"type": "stream_event", "session_id": session_id,
                "event": {"type": "content_block_delta", "index": 1,
                    "delta": {"type": "text_delta", "text": "Second block."}}}),
            serde_json::json!({"type": "assistant", "session_id": session_id,
            "message": {"role": "assistant", "content": [
                {"type": "text", "text": "First block."},
                {"type": "text", "text": "Second block."}
            ]}}),
            serde_json::json!({"type": "result", "subtype": "success", "is_error": false,
                "result": "Second block.", "session_id": session_id,
                "usage": {"input_tokens": 1, "output_tokens": 2}}),
        ] {
            emit(&mut out, line);
        }
        return;
    }

    let partials = mode != "no-partials";
    if partials {
        emit(
            &mut out,
            serde_json::json!({"type": "stream_event", "session_id": session_id,
                "event": {"type": "message_start"}}),
        );
        emit(
            &mut out,
            serde_json::json!({"type": "stream_event", "session_id": session_id,
                "event": {"type": "content_block_delta", "index": 0,
                    "delta": {"type": "thinking_delta", "thinking": "I should inspect before changing anything."}}}),
        );
    }

    emit(
        &mut out,
        serde_json::json!({
            "type": "assistant",
            "session_id": session_id,
            "message": {
                "role": "assistant",
                "content": [{"type": "thinking", "thinking": "I should inspect before changing anything."}],
            },
        }),
    );
    if partials {
        emit(
            &mut out,
            serde_json::json!({"type": "stream_event", "session_id": session_id,
                "event": {"type": "content_block_delta", "index": 1,
                    "delta": {"type": "text_delta", "text": "Inspecting the repository."}}}),
        );
    }
    emit(
        &mut out,
        serde_json::json!({"type": "assistant", "session_id": session_id,
        "message": {"role": "assistant", "content": [
            {"type": "text", "text": "Inspecting the repository."}
        ]}}),
    );
    emit(
        &mut out,
        serde_json::json!({"type": "assistant", "session_id": session_id,
        "message": {"role": "assistant", "content": [
            {"type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {"command": "ls"}}
        ]}}),
    );
    emit(
        &mut out,
        serde_json::json!({
            "type": "user",
            "session_id": session_id,
            "message": {
                "role": "user",
                "content": [
                    {"type": "tool_result", "tool_use_id": "toolu_1", "content": "README.md"},
                ],
            },
        }),
    );
    if partials {
        emit(
            &mut out,
            serde_json::json!({"type": "stream_event", "session_id": session_id,
                "event": {"type": "message_start"}}),
        );
        emit(
            &mut out,
            serde_json::json!({"type": "stream_event", "session_id": session_id,
                "event": {"type": "content_block_delta", "index": 0,
                    "delta": {"type": "text_delta", "text": "The repository looks ready; running tests."}}}),
        );
    }
    emit(
        &mut out,
        serde_json::json!({
            "type": "assistant",
            "session_id": session_id,
            "message": {
                "role": "assistant",
                "content": [{"type": "text", "text": "The repository looks ready; running tests."}],
            },
        }),
    );
    emit(
        &mut out,
        serde_json::json!({"type": "assistant", "session_id": session_id,
        "message": {"role": "assistant", "content": [
            {"type": "tool_use", "id": "toolu_2", "name": "Bash", "input": {"command": "cargo test"}}
        ]}}),
    );
    emit(
        &mut out,
        serde_json::json!({
            "type": "user",
            "session_id": session_id,
            "message": {
                "role": "user",
                "content": [
                    {"type": "tool_result", "tool_use_id": "toolu_2", "content": "ok"},
                ],
            },
        }),
    );
    if partials {
        emit(
            &mut out,
            serde_json::json!({"type": "stream_event", "session_id": session_id,
                "event": {"type": "message_start"}}),
        );
        emit(
            &mut out,
            serde_json::json!({"type": "stream_event", "session_id": session_id,
                "event": {"type": "content_block_delta", "index": 0,
                    "delta": {"type": "text_delta", "text": "All set."}}}),
        );
    }
    emit(
        &mut out,
        serde_json::json!({
            "type": "assistant",
            "session_id": session_id,
            "message": {
                "role": "assistant",
                "content": [{"type": "text", "text": "All set."}],
            },
        }),
    );
    emit(
        &mut out,
        serde_json::json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "result": "All set.",
            "session_id": session_id,
            "num_turns": 2,
            "duration_ms": 1200,
            "total_cost_usd": 0.0,
            "usage": {
                "input_tokens": 12,
                "output_tokens": 34,
                "cache_read_input_tokens": 5,
                "cache_creation_input_tokens": 2,
            },
            // Cumulative per session, as 2.1.28x reports it: a resumed turn
            // carries the first turn's usage plus its own.
            "modelUsage": if args.iter().any(|arg| arg == "--resume") {
                json!({
                    "claude-opus-4-8": {"inputTokens": 4, "outputTokens": 40,
                        "cacheReadInputTokens": 105, "cacheCreationInputTokens": 2,
                        "thinkingTokens": 0, "costUSD": 0.75},
                    "claude-haiku-4-5": {"inputTokens": 2, "outputTokens": 4,
                        "cacheReadInputTokens": 0, "cacheCreationInputTokens": 0,
                        "thinkingTokens": 0, "costUSD": 0.01},
                })
            } else {
                json!({
                    "claude-opus-4-8": {"inputTokens": 3, "outputTokens": 30,
                        "cacheReadInputTokens": 5, "cacheCreationInputTokens": 2,
                        "thinkingTokens": 0, "costUSD": 0.5},
                    "claude-haiku-4-5": {"inputTokens": 2, "outputTokens": 4,
                        "cacheReadInputTokens": 0, "cacheCreationInputTokens": 0,
                        "thinkingTokens": 0, "costUSD": 0.01},
                })
            },
        }),
    );
}

/// Reads stdin to EOF, answering the `get_context_usage` request Spark
/// sends once a turn's final result is in.
fn drain_stdin() {
    let mut line = String::new();
    while std::io::stdin()
        .read_line(&mut line)
        .map(|read| read > 0)
        .unwrap_or(false)
    {
        answer_context_usage(&serde_json::from_str::<Value>(&line).unwrap_or_default());
        line.clear();
    }
}

/// Answers a `get_context_usage` request; false for any other message.
fn answer_context_usage(message: &Value) -> bool {
    if message["request"]["subtype"] != "get_context_usage" {
        return false;
    }
    append_log(&format!(
        "GET_CONTEXT_USAGE detail={}",
        message["request"]["detail"]
    ));
    println!(
        "{}",
        json!({"type": "control_response", "response": {"subtype": "success", "request_id": message["request_id"],
            "response": {"totalTokens": 24000, "maxTokens": 1000000, "percentage": 2.4, "categories": []}}})
    );
    true
}

fn read_control() -> Value {
    let mut line = String::new();
    assert!(
        std::io::stdin().read_line(&mut line).unwrap() > 0,
        "expected control message before EOF"
    );
    serde_json::from_str(&line).unwrap()
}

/// `claude auth status|login` as 2.1.28x prints them. The sign-in lives in a
/// marker file under CLAUDE_CONFIG_DIR; the code `good#state` completes login.
fn fake_auth(args: &[String]) -> ! {
    let marker = std::path::PathBuf::from(env::var("CLAUDE_CONFIG_DIR").unwrap_or_default())
        .join("fake-signed-in");
    if args.first().map(String::as_str) == Some("status") {
        let signed_in = marker.exists();
        let mut report =
            json!({"loggedIn": signed_in, "authMethod": "none", "apiProvider": "firstParty"});
        if signed_in {
            report["authMethod"] = json!("claude.ai");
            report["email"] = json!("spark@example.test");
            report["subscriptionType"] = json!("max");
        }
        println!("{}", serde_json::to_string_pretty(&report).unwrap());
        std::process::exit(if signed_in { 0 } else { 1 });
    }
    println!("Opening browser to sign in\u{2026}");
    println!("If the browser didn't open, visit: \u{1b}]8;;https://claude.com/cai/oauth/authorize?code=true&state=fake\u{7}https://claude.com/cai/oauth/authorize?code=true&state=fake\u{1b}]8;;\u{7}");
    print!("Paste code here if prompted > ");
    std::io::stdout().flush().unwrap();
    let mut line = String::new();
    while std::io::stdin()
        .read_line(&mut line)
        .map(|read| read > 0)
        .unwrap_or(false)
    {
        match line.trim() {
            "good#state" => {
                std::fs::write(&marker, "").unwrap();
                println!("Login successful.");
                std::process::exit(0);
            }
            code if !code.contains('#') => {
                eprintln!("Invalid code. Please make sure the full code was copied.")
            }
            _ => {
                eprintln!("Login failed: Invalid authorization code");
                std::process::exit(1);
            }
        }
        line.clear();
    }
    std::process::exit(1)
}

/// The stream-json user content shapes the installed CLI accepts: a plain
/// string, or non-empty text blocks plus base64 image blocks in the formats
/// Claude reads natively.
fn assert_user_content(content: &Value) {
    if content.is_string() {
        return;
    }
    let blocks = content
        .as_array()
        .expect("content is a string or block array");
    assert!(!blocks.is_empty(), "content blocks must not be empty");
    for block in blocks {
        match block["type"].as_str() {
            Some("text") => assert!(
                block["text"].as_str().is_some_and(|text| !text.is_empty()),
                "text blocks need text: {block}"
            ),
            Some("image") => {
                assert_eq!(block["source"]["type"], "base64", "{block}");
                assert!(
                    ["image/png", "image/jpeg", "image/gif", "image/webp"]
                        .contains(&block["source"]["media_type"].as_str().unwrap_or_default()),
                    "unsupported image media type: {block}"
                );
                assert!(
                    block["source"]["data"]
                        .as_str()
                        .is_some_and(|data| !data.is_empty()),
                    "image blocks need data: {block}"
                );
            }
            _ => panic!("unexpected content block: {block}"),
        }
    }
}

fn append_log(line: &str) {
    let Ok(log_path) = env::var("SPARK_FAKE_CLAUDE_CODE_LOG") else {
        return;
    };
    if let Ok(mut log) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)
    {
        let _ = writeln!(log, "{line}");
    }
}
