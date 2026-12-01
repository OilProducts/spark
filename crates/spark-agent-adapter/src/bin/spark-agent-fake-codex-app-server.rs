use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{json, Value};

fn main() {
    let mode =
        env::var("SPARK_FAKE_CODEX_APP_SERVER_MODE").unwrap_or_else(|_| "default".to_string());
    let log_path = env::var_os("SPARK_FAKE_CODEX_APP_SERVER_LOG").map(PathBuf::from);
    if let Some(pid_file) = env::var_os("SPARK_FAKE_CODEX_APP_SERVER_PID_FILE") {
        fs::write(pid_file, std::process::id().to_string()).expect("write pid file");
    }
    // The profile directory as the app-server reads it, by any spelling on Windows.
    if let Some(file) = env::var_os("SPARK_FAKE_CODEX_APP_SERVER_PROFILE_FILE") {
        let profile = env::var_os("USERPROFILE").unwrap_or_default();
        fs::write(file, profile.to_string_lossy().as_bytes()).expect("write profile file");
    }
    // Diagnostics a failure's error should carry, written well before it.
    match mode.as_str() {
        "thread-no-id" => eprintln!("fake app-server: thread store unavailable"),
        "unrelated-turn-error" => {
            eprintln!("fake app-server: earlier request failed: invalid_encrypted_content")
        }
        _ => {}
    }
    if mode == "hold-stdout" {
        // A descendant that keeps the app-server's stdout open after it exits.
        std::thread::sleep(std::time::Duration::from_secs(30));
    } else if matches!(
        mode.as_str(),
        "steerable" | "steer-rejected" | "steer-gated"
    ) {
        run_steerable(log_path, &mode);
    } else {
        run_default(
            log_path,
            &mode,
            mode == "model-list",
            matches!(
                mode.as_str(),
                "request-user-input"
                    | "subagent-question"
                    | "subagent-questions"
                    | "interruptible-question"
                    | "interruptible-questions"
                    | "question-then-exit"
                    | "question-then-orphan"
            ),
            matches!(mode.as_str(), "tool-calls" | "fixture-turn"),
        );
    }
}

fn run_default(
    log_path: Option<PathBuf>,
    mode: &str,
    model_list_only: bool,
    request_user_input: bool,
    tool_calls: bool,
) {
    let stdin = io::stdin();
    // Unlocked, so a gated turn's thread can write while this loop answers requests.
    let mut stdout = io::stdout();
    let mut awaiting_request_user_input_responses: usize = 0;
    // server-requests: thread/start waits until both server requests are answered.
    let mut server_request_replies = 0;
    let mut withheld_thread_start = None;
    let fake_login =
        PathBuf::from(env::var_os("CODEX_HOME").unwrap_or_default()).join("fake-login-complete");

    for raw in stdin.lock().lines().map_while(Result::ok) {
        let message = serde_json::from_str::<Value>(&raw).expect("json-rpc request");
        log_message(log_path.as_ref(), &message);
        if awaiting_request_user_input_responses > 0 && message.get("method").is_none() {
            awaiting_request_user_input_responses -= 1;
            if awaiting_request_user_input_responses == 0 {
                emit_turn_completion(
                    &mut stdout,
                    "thread-test",
                    "turn-test",
                    "msg-test",
                    "Ack",
                    true,
                );
            }
            continue;
        }

        let method = message.get("method").and_then(Value::as_str).unwrap_or("");
        let request_id = message.get("id").cloned().unwrap_or(Value::Null);
        if mode == "server-requests" && method.is_empty() {
            server_request_replies += 1;
            if server_request_replies == 2 {
                if let Some(request_id) = withheld_thread_start.take() {
                    write_json(
                        &mut stdout,
                        json!({"id": request_id, "result": {"thread": {"id": "thread-test"}}}),
                    );
                }
            }
            continue;
        }
        match method {
            // Never answered, like a wedged app-server.
            "initialize" if mode == "initialize-silent" => {}
            // More output than any of Spark's queues holds, before the reply.
            "initialize" if mode == "initialize-burst" => {
                for _ in 0..300 {
                    write_json(&mut stdout, burst_delta());
                }
                write_json(
                    &mut stdout,
                    json!({"id": request_id, "result": {"userAgent": "fake"}}),
                );
            }
            "initialize" if mode == "initialize-error" => write_json(
                &mut stdout,
                json!({"id": request_id, "error": {"code": -32000, "message": "initialize failed"}}),
            ),
            "initialize" => write_json(
                &mut stdout,
                json!({"id": request_id, "result": {"userAgent": "fake"}}),
            ),
            // Traffic between Spark's calls: requests it must answer unprompted.
            "initialized" if mode == "server-requests" => {
                write_json(
                    &mut stdout,
                    json!({"id": "approval-1", "method": "item/commandExecution/requestApproval", "params": {"threadId": "thread-test", "turnId": "turn-test", "itemId": "cmd-1", "command": "ls"}}),
                );
                write_json(
                    &mut stdout,
                    json!({"id": "unsupported-1", "method": "item/unknown/request", "params": {}}),
                );
            }
            "initialized" => {}
            "thread/start" if mode == "server-requests" && server_request_replies < 2 => {
                withheld_thread_start = Some(request_id);
            }
            "account/rateLimits/read" => write_json(
                &mut stdout,
                json!({"id": request_id, "result": {"rateLimitsByLimitId": {"codex": {
                    "limitId": "codex", "limitName": null,
                    "primary": {"usedPercent": 41, "windowDurationMins": 300, "resetsAt": 1795784665},
                    "secondary": {"usedPercent": 1, "windowDurationMins": 10080, "resetsAt": null},
                }}}}),
            ),
            "account/read" if mode == "auth-expired" && !fake_login.exists() => write_json(
                &mut stdout,
                json!({"id": request_id, "error": {"message": "Your access token could not be refreshed because your refresh token was already used. Please log out and sign in again."}}),
            ),
            "account/read" => write_json(
                &mut stdout,
                json!({"id": request_id, "result": {
                    "account": if fake_login.exists() { json!({"type": "chatgpt", "email": "spark@example.test", "planType": "plus", "accessToken": "must-not-leak"}) } else { Value::Null },
                    "requiresOpenaiAuth": true,
                }}),
            ),
            "account/login/start" => {
                let device = message.pointer("/params/type").and_then(Value::as_str)
                    == Some("chatgptDeviceCode");
                let result = if device {
                    json!({"type": "chatgptDeviceCode", "loginId": "login-test", "verificationUrl": "https://auth.openai.com/codex/device", "userCode": "ABCD-1234"})
                } else {
                    json!({"type": "chatgpt", "loginId": "login-test", "authUrl": "https://auth.openai.com/test-login"})
                };
                if mode != "auth-pending" && mode != "auth-failure" && mode != "auth-exit" {
                    fs::write(&fake_login, "connected").expect("persist fake login");
                }
                // Arriving before the RPC response exercises notification routing.
                write_json(
                    &mut stdout,
                    json!({"method": "account/login/completed", "params": {"loginId": "unrelated", "success": false, "error": "unrelated login"}}),
                );
                if mode != "auth-pending" && mode != "auth-exit" {
                    write_json(
                        &mut stdout,
                        json!({"method": "account/login/completed", "params": {"loginId": "login-test", "success": mode != "auth-failure", "error": "Sign-in declined."}}),
                    );
                }
                write_json(&mut stdout, json!({"id": request_id, "result": result}));
                if mode == "auth-exit" {
                    return;
                }
            }
            "account/login/cancel" => {
                write_json(&mut stdout, json!({"id": request_id, "result": {}}))
            }
            "thread/start" if mode == "thread-start-error" => write_json(
                &mut stdout,
                json!({"id": request_id, "error": {"code": -32000, "message": "thread start failed"}}),
            ),
            "thread/start" | "thread/resume" if mode == "thread-no-id" => write_json(
                &mut stdout,
                json!({"id": request_id, "result": {"thread": {}}}),
            ),
            "thread/start" if !model_list_only => write_json(
                &mut stdout,
                json!({"id": request_id, "result": {"thread": {"id": "thread-test"}}}),
            ),
            "thread/resume" if mode == "thread-resume-error" => write_json(
                &mut stdout,
                json!({"id": request_id, "error": {"code": -32000, "message": "thread resume failed"}}),
            ),
            "thread/resume" if mode == "auth-resume-error" => write_json(
                &mut stdout,
                json!({"id": request_id, "error": {"code": -32000, "message": "Your access token could not be refreshed because your refresh token was already used."}}),
            ),
            "thread/resume" if mode == "auth-resume-unauthorized" => write_json(
                &mut stdout,
                json!({"id": request_id, "error": {"code": -32000, "message": "Permission denied", "data": {"codexErrorInfo": "unauthorized"}}}),
            ),
            "thread/resume" if !model_list_only => write_json(
                &mut stdout,
                json!({"id": request_id, "result": {"thread": {"id": "thread-test"}}}),
            ),
            "turn/start" if mode == "turn-start-error" => write_json(
                &mut stdout,
                json!({"id": request_id, "error": {"code": -32000, "message": "turn start failed"}}),
            ),
            "turn/start" if !model_list_only => {
                write_json(
                    &mut stdout,
                    json!({"id": request_id, "result": {"turn": {"id": "turn-test", "status": "inProgress", "items": []}}}),
                );
                if request_user_input {
                    let mut questions = vec![json!({
                        "id": "choice",
                        "header": "Choice",
                        "question": "Pick one",
                        "options": [{"label": "A", "description": "Use A"}]
                    })];
                    if mode == "interruptible-questions" {
                        questions.push(json!({
                            "id": "notes",
                            "header": "Notes",
                            "question": "Anything else?",
                            "options": null
                        }));
                    }
                    if mode == "subagent-questions" {
                        for (act_id, thread_id, turn_id, path, req_id, item_id, q_id) in [
                            (
                                "act-a",
                                "thread-child-a",
                                "turn-child-a",
                                "/root/reviewer_a",
                                "server-request-a",
                                "input-a",
                                "choice-a",
                            ),
                            (
                                "act-b",
                                "thread-child-b",
                                "turn-child-b",
                                "/root/reviewer_b",
                                "server-request-b",
                                "input-b",
                                "choice-b",
                            ),
                        ] {
                            write_json(
                                &mut stdout,
                                json!({"method": "item/started", "params": {"threadId": "thread-test", "turnId": "turn-test",
                                    "item": {"id": act_id, "type": "subAgentActivity", "kind": "started",
                                        "agentThreadId": thread_id, "agentPath": path}}}),
                            );
                            write_json(
                                &mut stdout,
                                json!({
                                    "id": req_id,
                                    "method": "item/tool/requestUserInput",
                                    "params": {
                                        "threadId": thread_id,
                                        "turnId": turn_id,
                                        "itemId": item_id,
                                        "questions": [{
                                            "id": q_id,
                                            "header": "Choice",
                                            "question": format!("Pick for {q_id}"),
                                            "options": [{"label": "A", "description": "Use A"}]
                                        }],
                                        "autoResolutionMs": null
                                    }
                                }),
                            );
                        }
                        awaiting_request_user_input_responses = 2;
                        continue;
                    }
                    // A subagent's own thread asks instead of the turn's.
                    let (thread, turn) = if mode == "subagent-question" {
                        write_json(
                            &mut stdout,
                            json!({"method": "item/started", "params": {"threadId": "thread-test", "turnId": "turn-test",
                                "item": {"id": "act-1", "type": "subAgentActivity", "kind": "started",
                                    "agentThreadId": "thread-child", "agentPath": "/root/reviewer"}}}),
                        );
                        ("thread-child", "turn-child")
                    } else {
                        ("thread-test", "turn-test")
                    };
                    write_json(
                        &mut stdout,
                        json!({
                            "id": "server-request-1",
                            "method": "item/tool/requestUserInput",
                            "params": {
                                "threadId": thread,
                                "turnId": turn,
                                "itemId": "input-test",
                                "questions": questions,
                                "autoResolutionMs": null
                            }
                        }),
                    );
                    awaiting_request_user_input_responses = 1;
                    if mode == "question-then-orphan" {
                        let descendant =
                            std::process::Command::new(env::current_exe().expect("current exe"))
                                .env("SPARK_FAKE_CODEX_APP_SERVER_MODE", "hold-stdout")
                                .env_remove("SPARK_FAKE_CODEX_APP_SERVER_PID_FILE")
                                .spawn()
                                .expect("spawn descendant");
                        if let Some(pid_file) =
                            env::var_os("SPARK_FAKE_CODEX_APP_SERVER_DESCENDANT_PID_FILE")
                        {
                            fs::write(pid_file, descendant.id().to_string())
                                .expect("write descendant pid file");
                        }
                    }
                    if mode == "question-then-exit" || mode == "question-then-orphan" {
                        return;
                    }
                } else if mode == "exit-mid-turn" {
                    return;
                } else if mode == "panic-mid-turn" {
                    // Like a crashing Rust app-server on a color terminal.
                    eprint!(
                        "\x1b[31mthread 'main' panicked at src/fake.rs:7:5:\x1b[0m\nfake app-server crash\nnote: run with `RUST_BACKTRACE=1` environment variable to display a backtrace\n"
                    );
                    std::process::exit(101);
                } else if mode == "invalid-encrypted-content" || mode == "unrelated-turn-error" {
                    // The specific error, then a turn end that only says it failed.
                    let message = if mode == "invalid-encrypted-content" {
                        "The encrypted content for item rs_test could not be verified."
                    } else {
                        "Rate limit reached"
                    };
                    write_json(
                        &mut stdout,
                        json!({"method": "error", "params": {"threadId": "thread-test", "turnId": "turn-test", "error": {"message": message, "codexErrorInfo": null, "additionalDetails": null}, "willRetry": false}}),
                    );
                    write_json(
                        &mut stdout,
                        json!({"method": "turn/completed", "params": {"threadId": "thread-test", "turn": {"id": "turn-test", "status": "failed", "error": {"message": "turn failed"}}}}),
                    );
                } else if mode == "stall-stdin" {
                    // Reads nothing more until the `resume` gate opens.
                    wait_for_gate("resume", GATED_TURN.load(Ordering::SeqCst));
                } else if mode == "turn-burst" {
                    for _ in 0..300 {
                        write_json(&mut stdout, burst_delta());
                    }
                } else if mode == "invalid-utf8" {
                    stdout
                        .write_all(b"\xff\xfe\n")
                        .expect("write invalid utf-8");
                    stdout.flush().expect("flush invalid utf-8");
                } else if mode == "gated" || mode == "gated-steer-withheld" {
                    // Like the real app-server, keep answering requests (turn/steer) mid turn.
                    let turn = GATED_TURN.fetch_add(1, Ordering::SeqCst) + 1;
                    std::thread::spawn(move || emit_gated_turn(&mut io::stdout(), turn));
                } else if mode == "interruptible" || mode == "interruptible-retry" {
                    // Runs until Spark sends turn/interrupt.
                    write_json(
                        &mut stdout,
                        json!({"method": "item/agentMessage/delta", "params": {"threadId": "thread-test", "turnId": "turn-test", "itemId": "msg-answer", "delta": "Half done."}}),
                    );
                    if mode == "interruptible-retry" {
                        // The partial reply is abandoned; the retry waits.
                        write_json(
                            &mut stdout,
                            json!({"method": "error", "params": {"threadId": "thread-test", "turnId": "turn-test", "error": {"message": "stream disconnected"}, "willRetry": true}}),
                        );
                    }
                } else if mode == "fixture-turn" {
                    // The fixture ends the turn itself.
                    emit_tool_notifications(&mut stdout);
                } else if tool_calls {
                    emit_tool_notifications(&mut stdout);
                    emit_turn_completion(
                        &mut stdout,
                        "thread-test",
                        "turn-test",
                        "msg-test",
                        "Ack",
                        true,
                    );
                } else {
                    emit_turn_completion(
                        &mut stdout,
                        "thread-test",
                        "turn-test",
                        "msg-test",
                        "Ack",
                        true,
                    );
                }
            }
            "turn/steer" if mode == "gated-steer-withheld" => {}
            "turn/steer" if mode == "turn-burst" || mode == "stall-stdin" => {
                write_json(&mut stdout, json!({"id": request_id, "result": {}}));
                emit_turn_completion(
                    &mut stdout,
                    "thread-test",
                    "turn-test",
                    "msg-test",
                    "Ack",
                    false,
                );
            }
            "turn/steer" if mode == "gated" => write_json(
                &mut stdout,
                json!({"id": request_id, "result": {"turnId": "turn-test"}}),
            ),
            "turn/interrupt" if mode == "gated" => {
                // Like the real app-server, a stopped turn ends as interrupted and says no more.
                GATED_TURN.fetch_add(1, Ordering::SeqCst);
                write_json(&mut stdout, json!({"id": request_id, "result": {}}));
                write_json(
                    &mut stdout,
                    json!({"method": "turn/completed", "params": {"threadId": "thread-test", "turn": {"id": "turn-test", "status": "interrupted", "error": null}}}),
                );
            }
            "turn/interrupt"
                if matches!(
                    mode,
                    "interruptible"
                        | "interruptible-retry"
                        | "interruptible-question"
                        | "interruptible-questions"
                ) =>
            {
                assert_eq!(
                    message["params"],
                    json!({"threadId": "thread-test", "turnId": "turn-test"})
                );
                write_json(&mut stdout, json!({"id": request_id, "result": {}}));
                write_json(
                    &mut stdout,
                    json!({"method": "turn/completed", "params": {"threadId": "thread-test", "turn": {"id": "turn-test", "status": "interrupted", "error": null}}}),
                );
            }
            "model/list" => write_json(
                &mut stdout,
                json!({
                    "id": request_id,
                    "result": {"data": [{
                        "id": "gpt-codex-test",
                        "model": "gpt-codex-test",
                        "displayName": "Codex Test",
                        "description": "Test model",
                        "isDefault": true,
                        "hidden": false,
                        "defaultReasoningEffort": "medium",
                        "supportedReasoningEfforts": [{"reasoningEffort": "medium", "description": "Medium"}]
                    }]}
                }),
            ),
            _ => write_json(
                &mut stdout,
                json!({"id": request_id, "error": {"code": -32601, "message": format!("unexpected method {method}")}}),
            ),
        }
    }
}

fn burst_delta() -> Value {
    json!({"method": "item/agentMessage/delta", "params": {"threadId": "thread-test", "turnId": "turn-test", "itemId": "msg-burst", "delta": "x"}})
}

fn emit_tool_notifications(stdout: &mut impl Write) {
    let fixture_path = env::var("SPARK_FAKE_CODEX_APP_SERVER_TOOL_TRACE")
        .expect("SPARK_FAKE_CODEX_APP_SERVER_TOOL_TRACE");
    for line in fs::read_to_string(fixture_path)
        .expect("tool notification fixture")
        .lines()
        .filter(|line| !line.trim().is_empty())
    {
        let message = serde_json::from_str::<Value>(line).expect("tool notification json");
        write_json(stdout, message);
    }
}

/// A long turn that streams commentary and a partial answer, then waits for
/// the `continue` and `finish` files in SPARK_FAKE_CODEX_APP_SERVER_GATE_DIR.
fn emit_gated_turn(stdout: &mut impl Write, turn: usize) {
    let delta = |item_id: &str, text: &str| json!({"method": "item/agentMessage/delta", "params": {"threadId": "thread-test", "turnId": "turn-test", "itemId": item_id, "delta": text}});
    let completed = |item_id: &str, text: &str, phase: &str| json!({"method": "item/completed", "params": {"threadId": "thread-test", "turnId": "turn-test", "item": {"type": "AgentMessage", "id": item_id, "content": [{"type": "Text", "text": text}], "phase": phase}}});
    write_json(stdout, delta("msg-commentary", "Planning the work."));
    write_json(
        stdout,
        completed("msg-commentary", "Planning the work.", "commentary"),
    );
    write_json(stdout, delta("msg-answer", "Half done."));
    if !wait_for_gate("continue", turn) {
        return;
    }
    write_json(stdout, delta("msg-answer", " Still going."));
    if !wait_for_gate("finish", turn) {
        return;
    }
    write_json(stdout, delta("msg-answer", " All done."));
    write_json(
        stdout,
        completed(
            "msg-answer",
            "Half done. Still going. All done.",
            "final_answer",
        ),
    );
    write_json(
        stdout,
        json!({"method": "turn/completed", "params": {"threadId": "thread-test", "turn": {"id": "turn-test", "status": "completed"}}}),
    );
}

/// The current gated turn; an interrupt moves past it, so its thread stops.
static GATED_TURN: AtomicUsize = AtomicUsize::new(0);

/// Waits for the named file in SPARK_FAKE_CODEX_APP_SERVER_GATE_DIR; false
/// once `turn` was interrupted instead.
fn wait_for_gate(name: &str, turn: usize) -> bool {
    let gate_dir = PathBuf::from(
        env::var_os("SPARK_FAKE_CODEX_APP_SERVER_GATE_DIR")
            .expect("SPARK_FAKE_CODEX_APP_SERVER_GATE_DIR"),
    );
    while !gate_dir.join(name).exists() {
        if GATED_TURN.load(Ordering::SeqCst) != turn {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    true
}

/// A silent turn that ends once steered. `steer-rejected` refuses the first
/// steer; `steer-gated` streams output and then holds each steer's reply
/// until the `steer-reply` gate opens, and never answers `turn/interrupt`.
fn run_steerable(log_path: Option<PathBuf>, mode: &str) {
    let stdin = io::stdin();
    let mut stdout = io::stdout().lock();
    let mut rejected_a_steer = false;

    for raw in stdin.lock().lines().map_while(Result::ok) {
        let message = serde_json::from_str::<Value>(&raw).expect("json-rpc request");
        log_message(log_path.as_ref(), &message);
        let method = message.get("method").and_then(Value::as_str).unwrap_or("");
        let request_id = message.get("id").cloned().unwrap_or(Value::Null);
        match method {
            "initialize" => write_json(
                &mut stdout,
                json!({"id": request_id, "result": {"userAgent": "fake"}}),
            ),
            "initialized" => {}
            "thread/start" => write_json(
                &mut stdout,
                json!({"id": request_id, "result": {"thread": {"id": "thread-steer"}}}),
            ),
            "turn/start" => write_json(
                &mut stdout,
                json!({"id": request_id, "result": {"turn": {"id": "turn-steer", "status": "inProgress", "items": []}}}),
            ),
            "turn/steer" if mode == "steer-rejected" && !rejected_a_steer => {
                rejected_a_steer = true;
                write_json(
                    &mut stdout,
                    json!({"id": request_id, "error": {"code": -32000, "message": "turn is not steerable"}}),
                );
            }
            "turn/interrupt" if mode == "steer-gated" => {}
            "turn/steer" => {
                if mode == "steer-gated" {
                    write_json(
                        &mut stdout,
                        json!({"method": "item/agentMessage/delta", "params": {"threadId": "thread-steer", "turnId": "turn-steer", "itemId": "msg-before-reply", "delta": "Reading."}}),
                    );
                    wait_for_gate("steer-reply", GATED_TURN.load(Ordering::SeqCst));
                }
                write_json(&mut stdout, json!({"id": request_id, "result": {}}));
                // Runtime callers set a decision envelope as the final answer.
                let answer = std::env::var("SPARK_FAKE_FINAL_ANSWER")
                    .unwrap_or_else(|_| "Steered".to_string());
                emit_turn_completion(
                    &mut stdout,
                    "thread-steer",
                    "turn-steer",
                    "msg-steer",
                    &answer,
                    false,
                );
            }
            _ => write_json(
                &mut stdout,
                json!({"id": request_id, "error": {"code": -32601, "message": format!("unexpected method {method}")}}),
            ),
        }
    }
}

fn emit_turn_completion(
    stdout: &mut impl Write,
    thread_id: &str,
    turn_id: &str,
    item_id: &str,
    text: &str,
    include_usage: bool,
) {
    write_json(
        stdout,
        json!({"method": "item/agentMessage/delta", "params": {"threadId": thread_id, "turnId": turn_id, "itemId": item_id, "delta": text}}),
    );
    write_json(
        stdout,
        json!({"method": "item/completed", "params": {"threadId": thread_id, "turnId": turn_id, "item": {"type": "AgentMessage", "id": item_id, "content": [{"type": "Text", "text": text}], "phase": "final_answer"}}}),
    );
    if include_usage {
        write_json(
            stdout,
            json!({"method": "thread/tokenUsage/updated", "params": {"threadId": thread_id, "turnId": turn_id, "tokenUsage": {"total": {"inputTokens": 2, "cachedInputTokens": 0, "outputTokens": 1, "totalTokens": 3}}}}),
        );
    }
    write_json(
        stdout,
        json!({"method": "turn/completed", "params": {"threadId": thread_id, "turn": {"id": turn_id, "status": "completed"}}}),
    );
}

fn write_json(stdout: &mut impl Write, value: Value) {
    writeln!(stdout, "{value}").expect("write json-rpc response");
    stdout.flush().expect("flush json-rpc response");
}

fn log_message(log_path: Option<&PathBuf>, message: &Value) {
    let Some(log_path) = log_path else {
        return;
    };
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)
        .expect("open fake codex app-server log");
    writeln!(file, "{message}").expect("write fake codex app-server log");
}
