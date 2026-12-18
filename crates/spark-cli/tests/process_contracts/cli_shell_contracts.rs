use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;
use spark_cli::{
    request_plan_with_args_env_and_stdin, run_with_args_and_env, run_with_args_env_and_stdin,
    ConversationAction, HttpMethod, View,
};

/// The one JSON object a failure writes to stderr.
fn stderr_json(output: &spark_cli::CommandOutput) -> Value {
    assert_eq!(output.stderr.lines().count(), 1, "{}", output.stderr);
    serde_json::from_str(&output.stderr).expect("stderr json")
}

#[test]
fn start_unknown_image_argument_is_a_json_usage_error() {
    let env = BTreeMap::new();
    let output = run_with_args_and_env(
        [
            "spark",
            "run",
            "start",
            "--flow",
            "test-dispatch",
            "--summary",
            "Launch directly",
            "--project",
            "/tmp/project",
            "--image",
            "direct-selection",
        ],
        &env,
    );

    assert_eq!(output.exit_code, 2);
    assert_eq!(output.stdout, "");
    let error = stderr_json(&output);
    assert_eq!(error["ok"], false);
    assert_eq!(error["exit_code"], 2);
    let message = error["error"].as_str().unwrap();
    assert!(
        message.contains("unexpected argument '--image'"),
        "{message}"
    );
    assert!(!message.contains("as a value"), "{message}");
    assert!(message.contains("Usage: spark run start"), "{message}");
}

#[test]
fn run_start_with_conversation_posts_by_handle_and_prints_response_json() {
    let env = BTreeMap::new();
    let (base_url, requests) = serve_once(HttpResponse::json(
        200,
        r#"{"ok":true,"flow_run_request_id":"flow-run-request-123"}"#,
    ));

    let output = run_with_args_and_env(
        [
            "spark",
            "run",
            "start",
            "--conversation",
            "amber-otter",
            "--flow",
            "software-development/implement-change-request",
            "--summary",
            "Run the approved scope",
            "--goal",
            "Implement it.",
            "--context",
            r#"{"context.request.summary":"Run the approved scope"}"#,
            "--model",
            "gpt-5",
            "--provider",
            "OpenAI",
            "--reasoning-effort",
            "FutureEffort",
            "--node-overrides",
            r#"{"verify":{"llm_model":"gpt-5.5","reasoning_effort":"high"}}"#,
            "--base-url",
            base_url.as_str(),
        ],
        &env,
    );

    assert_eq!(output.exit_code, 0);
    assert_eq!(output.stderr, "");
    assert_eq!(
        serde_json::from_str::<Value>(&output.stdout).expect("stdout json")["flow_run_request_id"],
        "flow-run-request-123"
    );
    let request = requests
        .recv_timeout(Duration::from_secs(2))
        .expect("request");
    assert_eq!(request.method, "POST");
    assert_eq!(
        request.path,
        "/workspace/api/conversations/by-handle/amber-otter/flow-run-requests"
    );
    assert_eq!(
        serde_json::from_str::<Value>(&request.body).expect("request json"),
        serde_json::json!({
            "flow_name": "software-development/implement-change-request",
            "goal": "Implement it.",
            "launch_context": {"context.request.summary": "Run the approved scope"},
            "llm_provider": "openai",
            "model": "gpt-5",
            "node_overrides": {"verify": {"llm_model": "gpt-5.5", "reasoning_effort": "high"}},
            "reasoning_effort": "FutureEffort",
            "summary": "Run the approved scope"
        })
    );
}

#[test]
fn run_start_rejects_supplied_node_overrides_that_are_not_a_json_object() {
    let env = BTreeMap::new();
    let command = |base_url: &str, overrides: &str| -> Vec<String> {
        [
            "--flow",
            "test",
            "--summary",
            "Launch",
            "--node-overrides",
            overrides,
            "--base-url",
            base_url,
        ]
        .map(str::to_string)
        .to_vec()
    };
    for prefix in [
        ["spark", "run", "start", "--conversation", "amber-otter"],
        ["spark", "run", "start", "--project", "/tmp/project"],
    ] {
        // An empty `"$OVERRIDES"` must not launch without the overrides.
        for (overrides, exit_code, error) in [
            ("", 2, "must not be empty"),
            ("  ", 2, "must not be empty"),
            (
                r#"["verify"]"#,
                1,
                "--node-overrides must be a JSON object keyed by node id.",
            ),
            ("{", 1, "--node-overrides inline value is not valid JSON"),
        ] {
            let (base_url, requests) = serve_once(HttpResponse::json(200, r#"{"ok":true}"#));
            let args = prefix
                .map(str::to_string)
                .into_iter()
                .chain(command(&base_url, overrides));
            let output = run_with_args_and_env(args, &env);
            assert_eq!(
                output.exit_code, exit_code,
                "{prefix:?} {overrides:?}: {output:?}"
            );
            assert_eq!(output.stdout, "");
            let stderr = stderr_json(&output);
            assert_eq!(stderr["exit_code"], exit_code);
            assert!(
                stderr["error"].as_str().unwrap().contains(error),
                "{prefix:?} {overrides:?}: {}",
                output.stderr
            );
            assert!(
                requests.recv_timeout(Duration::from_millis(200)).is_err(),
                "{prefix:?} {overrides:?} dispatched a request"
            );
        }

        // An empty object is still a valid value and is sent as given.
        let (base_url, requests) = serve_once(HttpResponse::json(200, r#"{"ok":true}"#));
        let args = prefix
            .map(str::to_string)
            .into_iter()
            .chain(command(&base_url, "{}"));
        let output = run_with_args_and_env(args, &env);
        assert_eq!(output.exit_code, 0, "{prefix:?}: {output:?}");
        let request = requests
            .recv_timeout(Duration::from_secs(2))
            .expect("request");
        assert_eq!(
            serde_json::from_str::<Value>(&request.body).expect("request json")["node_overrides"],
            serde_json::json!({})
        );
    }
}

#[test]
fn run_start_requires_a_conversation_or_a_project() {
    let env = BTreeMap::new();

    let output = run_with_args_and_env(
        [
            "spark",
            "run",
            "start",
            "--flow",
            "test",
            "--summary",
            "Launch directly",
            "--base-url",
            "http://127.0.0.1:8010",
        ],
        &env,
    );

    assert_eq!(output.exit_code, 2);
    assert_eq!(output.stdout, "");
    let error = stderr_json(&output);
    assert_eq!(error["exit_code"], 2);
    let message = error["error"].as_str().unwrap();
    assert!(
        message
            .contains("--conversation <HANDLE> (or SPARK_CONVERSATION_HANDLE) or --project <PATH>"),
        "{message}"
    );
}

#[test]
fn run_start_retry_and_continue_send_expected_json_bodies() {
    let env = BTreeMap::new();
    let (launch_base_url, launch_requests) = serve_once(HttpResponse::json(
        200,
        r#"{"ok":true,"operation":"launch"}"#,
    ));
    let launch_output = run_with_args_and_env(
        [
            "spark",
            "run",
            "start",
            "--flow",
            "test",
            "--summary",
            "Launch directly",
            "--project",
            "/tmp/project",
            "--model",
            "gpt-5.3",
            "--provider",
            "Anthropic",
            "--reasoning-effort",
            "LOW",
            "--base-url",
            launch_base_url.as_str(),
        ],
        &env,
    );
    assert_eq!(launch_output.exit_code, 0);
    let launch_request = launch_requests
        .recv_timeout(Duration::from_secs(2))
        .expect("launch request");
    assert_eq!(launch_request.path, "/workspace/api/runs/launch");
    assert_eq!(
        serde_json::from_str::<Value>(&launch_request.body).expect("launch body"),
        serde_json::json!({
            "flow_name": "test",
            "llm_provider": "anthropic",
            "model": "gpt-5.3",
            "project_path": "/tmp/project",
            "reasoning_effort": "LOW",
            "summary": "Launch directly"
        })
    );

    let (retry_base_url, retry_requests) = serve_once(HttpResponse::json(
        200,
        r#"{"ok":true,"operation":"retry"}"#,
    ));
    let retry_output = run_with_args_and_env(
        [
            "spark",
            "run",
            "retry",
            "run-1",
            "--conversation",
            "amber-otter",
            "--base-url",
            retry_base_url.as_str(),
        ],
        &env,
    );
    assert_eq!(retry_output.exit_code, 0);
    let retry_request = retry_requests
        .recv_timeout(Duration::from_secs(2))
        .expect("retry request");
    assert_eq!(retry_request.path, "/workspace/api/runs/run-1/retry");
    assert_eq!(
        serde_json::from_str::<Value>(&retry_request.body).expect("retry body"),
        serde_json::json!({"conversation_handle": "amber-otter"})
    );

    let (continue_base_url, continue_requests) = serve_once(HttpResponse::json(
        200,
        r#"{"ok":true,"operation":"continue"}"#,
    ));
    let continue_output = run_with_args_and_env(
        [
            "spark",
            "run",
            "continue",
            "run-1",
            "--from",
            "next",
            "--project",
            "/repo",
            "--conversation",
            "amber-otter",
            "--model",
            "gpt-5.4",
            "--provider",
            "openai",
            "--reasoning-effort",
            "high",
            "--base-url",
            continue_base_url.as_str(),
        ],
        &env,
    );
    assert_eq!(continue_output.exit_code, 0);
    let continue_request = continue_requests
        .recv_timeout(Duration::from_secs(2))
        .expect("continue request");
    assert_eq!(continue_request.path, "/workspace/api/runs/run-1/continue");
    assert_eq!(
        serde_json::from_str::<Value>(&continue_request.body).expect("continue body"),
        serde_json::json!({
            "conversation_handle": "amber-otter",
            "flow_source_mode": "snapshot",
            "llm_provider": "openai",
            "model": "gpt-5.4",
            "project_path": "/repo",
            "reasoning_effort": "high",
            "start_node": "next"
        })
    );

    // `--flow` continues from the flow's current definition instead.
    let plan = request_plan_with_args_env_and_stdin(
        [
            "spark",
            "run",
            "continue",
            "run-1",
            "--from",
            "next",
            "--flow",
            "team/work",
            "--base-url",
            "http://127.0.0.1:8010",
        ],
        &env,
        "",
    )
    .expect("continue plan");
    assert_eq!(plan.path, "/workspace/api/runs/run-1/continue");
    assert_eq!(
        plan.body.expect("continue body"),
        serde_json::json!({
            "flow_name": "team/work",
            "flow_source_mode": "flow_name",
            "start_node": "next"
        })
    );
}

#[test]
fn flow_get_prints_the_files_response_and_text_prints_each_file_exactly() {
    let env = BTreeMap::new();
    let files = serde_json::json!({
        "name": "software-development/implement-change-request",
        "layer": "project",
        "path": "/project/.spark/definitions/flows/software-development/implement-change-request",
        "files": [
            {"name": "flow.md", "content": "---\nid: implement_change_request\n---\nGoal.\n"},
            {"name": "start.md", "content": "---\r\nkind: start\r\n---"},
        ],
    });
    let (text_base_url, text_requests) = serve_once(HttpResponse::json(200, files.to_string()));
    let text_output = run_with_args_and_env(
        [
            "spark",
            "flow",
            "get",
            "software-development/implement-change-request",
            "--project",
            "/project",
            "--text",
            "--base-url",
            text_base_url.as_str(),
        ],
        &env,
    );
    assert_eq!(text_output.exit_code, 0, "{}", text_output.stderr);
    assert_eq!(
        text_output.stdout,
        "Layer: project\n\
Path: /project/.spark/definitions/flows/software-development/implement-change-request\n\
\n==> flow.md <==\n---\nid: implement_change_request\n---\nGoal.\n\
\n==> start.md <==\n---\r\nkind: start\r\n---\n"
    );
    let request = text_requests
        .recv_timeout(Duration::from_secs(2))
        .expect("text request");
    assert_eq!(
        request.path,
        "/workspace/api/flows/software-development%2Fimplement-change-request/files?project_path=%2Fproject"
    );

    let (json_base_url, _json_requests) = serve_once(HttpResponse::json(200, files.to_string()));
    let json_output = run_with_args_and_env(
        [
            "spark",
            "flow",
            "get",
            "software-development/implement-change-request",
            "--base-url",
            json_base_url.as_str(),
        ],
        &env,
    );
    assert_eq!(json_output.exit_code, 0, "{}", json_output.stderr);
    assert_eq!(
        serde_json::from_str::<Value>(&json_output.stdout).expect("stdout json"),
        files
    );
}

#[test]
fn http_errors_map_detail_payloads_and_validation_arrays() {
    let env = BTreeMap::new();
    for (status, body, exit_code, message) in [
        (
            404,
            r#"{"detail":"Unknown pipeline"}"#,
            3,
            "Unknown pipeline",
        ),
        (
            422,
            r#"{"detail":[{"loc":["body","flow_name"],"msg":"Field required"},{"loc":["query","surface"],"msg":"Invalid surface"}]}"#,
            1,
            "flow_name: Field required; query.surface: Invalid surface",
        ),
        (
            409,
            r#"{"error":"Conflict from top level","detail":"Lower priority detail"}"#,
            1,
            "Conflict from top level",
        ),
        (
            400,
            r#"{"detail":{"error":"Nested detail error"}}"#,
            1,
            "Nested detail error",
        ),
    ] {
        let (base_url, _requests) = serve_once(HttpResponse::json(status, body));
        let output = run_with_args_and_env(
            [
                "spark",
                "run",
                "get",
                "run-1",
                "--base-url",
                base_url.as_str(),
            ],
            &env,
        );
        assert_eq!(output.exit_code, exit_code, "{status}");
        assert_eq!(output.stdout, "");
        assert_eq!(
            output.stderr,
            format!(
                "{{\"ok\": false, \"error\": \"{message}\", \"exit_code\": {exit_code}, \"status_code\": {status}, \"target\": \"{base_url}\", \"target_source\": \"flag\"}}\n"
            )
        );
    }

    let (text_error_base_url, _text_error_requests) =
        serve_once(HttpResponse::text(500, "Plain text failure\n"));
    let text_error_output = run_with_args_and_env(
        [
            "spark",
            "run",
            "get",
            "run-1",
            "--base-url",
            text_error_base_url.as_str(),
        ],
        &env,
    );
    assert_eq!(text_error_output.exit_code, 1);
    let error = stderr_json(&text_error_output);
    assert_eq!(error["error"], "Plain text failure");
    assert_eq!(error["status_code"], 500);
}

#[test]
fn http_transport_failures_return_request_failed_json() {
    let env = BTreeMap::new();
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind unused port");
    let base_url = format!("http://{}", listener.local_addr().expect("local addr"));
    drop(listener);

    let output = run_with_args_and_env(
        ["spark", "flow", "list", "--base-url", base_url.as_str()],
        &env,
    );

    assert_eq!(output.exit_code, 1);
    assert_eq!(output.stdout, "");
    assert!(output
        .stderr
        .starts_with("{\"ok\": false, \"error\": \"Request failed: "));
    let error = stderr_json(&output);
    assert_eq!(error["exit_code"], 1);
    assert_eq!(error["target"], base_url);
    assert_eq!(error["target_source"], "flag");
    assert!(error.get("status_code").is_none());
}

#[test]
fn run_events_streams_sse_json_lines_and_text() {
    let env = BTreeMap::new();
    let (json_base_url, json_requests) = serve_once(HttpResponse::sse(
        200,
        ": keepalive\n\
data: not-json\n\
\n\
data: {\n\
data: \"type\":\"run.journal_entry\",\"payload\":{\"sequence\":8,\"type\":\"log\",\"msg\":\"hello\"}}\n\
\n",
    ));
    let json_output = run_with_args_and_env(
        [
            "spark",
            "run",
            "events",
            "run-123",
            "--after",
            "7",
            "--base-url",
            json_base_url.as_str(),
        ],
        &env,
    );
    assert_eq!(json_output.exit_code, 0);
    assert_eq!(
        json_output.stdout,
        "{\"type\":\"run.journal_entry\",\"payload\":{\"sequence\":8,\"type\":\"log\",\"msg\":\"hello\"}}\n"
    );
    assert_eq!(
        json_requests
            .recv_timeout(Duration::from_secs(2))
            .expect("json sse request")
            .path,
        "/workspace/api/live/events?run_id=run-123&run_sequence=7"
    );

    let (text_base_url, _text_requests) = serve_once(HttpResponse::sse(
        200,
        "data: {\"payload\":{\"sequence\":9,\"type\":\"progress\",\"summary\":\"done\"}}\n\n",
    ));
    let text_output = run_with_args_and_env(
        [
            "spark",
            "run",
            "events",
            "run-123",
            "--text",
            "--base-url",
            text_base_url.as_str(),
        ],
        &env,
    );
    assert_eq!(text_output.exit_code, 0);
    assert_eq!(text_output.stdout, "9 progress: done\n");
}

#[test]
fn conversation_requests_use_local_handles_and_json() {
    let mut env = BTreeMap::from([("SPARK_API_BASE_URL".into(), "http://127.0.0.1:9".into())]);
    let path = "/workspace/api/conversation-requests";
    let create = "spark request create --to blue-fox --message -";
    let list = "spark request list";
    let unfiltered =
        request_plan_with_args_env_and_stdin(list.split_whitespace(), &env, "").unwrap();
    assert_eq!(unfiltered.path, path);
    let missing =
        request_plan_with_args_env_and_stdin(create.split_whitespace(), &env, "Hi").unwrap_err();
    assert_eq!(missing.exit_code, 2);
    let no_session = request_plan_with_args_env_and_stdin(
        ["spark", "request", "list", "--from", "self"],
        &env,
        "",
    )
    .unwrap_err();
    assert!(no_session.stderr.contains("SPARK_CONVERSATION_HANDLE"));

    env.insert("SPARK_CONVERSATION_HANDLE".into(), "amber-owl".into());
    env.insert("SPARK_PROJECT_PATH".into(), "/ambient".into());
    let plan = |args: &str| {
        request_plan_with_args_env_and_stdin(args.split_whitespace(), &env, "One\nTwo\n").unwrap()
    };
    let created = plan(create);
    assert_eq!(created.method, HttpMethod::Post);
    assert_eq!(created.path, path);
    assert_eq!(created.view, View::Json);
    assert_eq!(
        created.body.unwrap(),
        serde_json::json!({
            "conversation_handle": "amber-owl", "to": "blue-fox", "message": "One\nTwo"
        })
    );
    for (args, status, message) in [
        ("resolve req/1 --message -", "resolved", "One\nTwo"),
        ("withdraw req/1", "withdrawn", "Request withdrawn."),
        ("withdraw req/1 --message Later", "withdrawn", "Later"),
    ] {
        let updated = plan(&format!("spark request {args} --from blue-fox"));
        assert_eq!(updated.method, HttpMethod::Post);
        assert_eq!(updated.path, format!("{path}/req%2F1"));
        assert_eq!(
            updated.body.unwrap(),
            serde_json::json!({
                "conversation_handle": "blue-fox", "status": status, "message": message
            })
        );
    }
    assert_eq!(
        plan(list).path,
        format!("{path}?conversation_handle=amber-owl")
    );
    let sent = plan("spark send --request req-1 --to blue-fox --message -");
    assert_eq!(sent.method, HttpMethod::Post);
    assert_eq!(
        sent.path,
        "/workspace/api/conversations/by-handle/blue-fox/messages"
    );
    assert_eq!(
        sent.body.unwrap(),
        serde_json::json!({
            "conversation_handle": "amber-owl", "request_id": "req-1", "message": "One\nTwo"
        })
    );
    assert_eq!(
        plan("spark request list --all").path,
        format!("{path}?conversation_handle=amber-owl&all=true")
    );
    assert_eq!(
        plan("spark request list --from blue-fox").path,
        format!("{path}?from=blue-fox")
    );
    assert_eq!(
        plan("spark request list --to self").path,
        format!("{path}?to=amber-owl")
    );
    let project = plan("spark request list --project .");
    let url = reqwest::Url::parse(&format!("{}{}", project.base_url, project.path)).unwrap();
    assert_eq!(
        url.query_pairs().collect::<Vec<_>>(),
        [(
            "project_path".into(),
            std::env::current_dir().unwrap().to_string_lossy()
        )]
    );
    let all = plan("spark request list --from self --to blue-fox --conversation self --all");
    assert_eq!(all.method, HttpMethod::Get);
    assert_eq!(
        all.path,
        format!("{path}?from=amber-owl&to=blue-fox&conversation_handle=amber-owl&all=true")
    );
    assert_eq!(all.body, None);

    // Human (`user`) request paths reuse the existing conversation-requests routes.
    let to_user = plan("spark request create --to user --message -");
    assert_eq!(to_user.method, HttpMethod::Post);
    assert_eq!(to_user.path, path);
    assert_eq!(
        to_user.body.unwrap(),
        serde_json::json!({
            "conversation_handle": "amber-owl", "to": "user", "message": "One\nTwo"
        })
    );
    assert_eq!(
        plan("spark request list --to user").path,
        format!("{path}?to=user")
    );
    let resolve_user = plan("spark request resolve req-9 --from user --message Approved");
    assert_eq!(resolve_user.method, HttpMethod::Post);
    assert_eq!(resolve_user.path, format!("{path}/req-9"));
    assert_eq!(
        resolve_user.body.unwrap(),
        serde_json::json!({
            "conversation_handle": "user", "status": "resolved", "message": "Approved"
        })
    );
}

#[test]
fn conversation_requests_reject_remote_targets_and_invalid_input() {
    let mut env = BTreeMap::from([
        ("SPARK_API_BASE_URL".into(), "http://127.0.0.1:9".into()),
        ("SPARK_CONVERSATION_HANDLE".into(), "amber-owl".into()),
    ]);
    for args in [
        "spark request create --to blue-fox@Desk --message Hi",
        "spark request create --to blue-fox --from red-fox@Desk --message Hi",
        "spark request create --to blue-fox --message -",
        "spark request update req --status completed --message Hi",
        "spark request resolve req@Desk --message Hi",
        "spark request resolve req",
        "spark request withdraw req --message -",
        "spark request list --conversation blue-fox@Desk",
        "spark request list --to blue-fox@Desk",
        "spark request list --environment Desk",
        "spark send --request req@Desk --to blue-fox --message Hi",
        "spark send --request req --to blue-fox@Desk --message Hi",
        "spark send --request req --from red-fox@Desk --to blue-fox --message Hi",
    ] {
        let err =
            request_plan_with_args_env_and_stdin(args.split_whitespace(), &env, "  ").unwrap_err();
        assert_eq!(err.exit_code, 2, "{args}");
    }
    env.insert("SPARK_CONVERSATION_HANDLE".into(), "amber-owl@Desk".into());
    let err =
        request_plan_with_args_env_and_stdin(["spark", "request", "list"], &env, "").unwrap_err();
    assert_eq!(err.exit_code, 2);
}

#[test]
fn send_messages_a_conversation_by_handle_and_replaces_the_role_and_mission_sends() {
    let env = BTreeMap::new();
    let plan = spark_cli::request_plan_with_args_env_and_stdin(
        [
            "spark",
            "send",
            "--to",
            "brisk-otter",
            "--from",
            "amber-anchor",
            "--message",
            "Prefer small diffs",
            "--base-url",
            "http://localhost:8000",
        ],
        &env,
        "",
    )
    .unwrap();
    assert_eq!(plan.method, HttpMethod::Post);
    assert_eq!(
        plan.path,
        "/workspace/api/conversations/by-handle/brisk-otter/messages"
    );
    assert_eq!(
        plan.body.unwrap(),
        serde_json::json!({"conversation_handle": "amber-anchor", "message": "Prefer small diffs"})
    );
    let stdin_plan = spark_cli::request_plan_with_args_env_and_stdin(
        [
            "spark",
            "send",
            "--to",
            "brisk-otter",
            "--from",
            "amber-anchor",
            "--message",
            "-",
            "--base-url",
            "http://localhost:8000",
        ],
        &env,
        "Line one\nLine two\n",
    )
    .unwrap();
    assert_eq!(
        stdin_plan.body.unwrap(),
        serde_json::json!({"conversation_handle": "amber-anchor", "message": "Line one\nLine two"})
    );
    for blank in ["", "   \n\t  "] {
        let err = spark_cli::request_plan_with_args_env_and_stdin(
            [
                "spark",
                "send",
                "--to",
                "brisk-otter",
                "--from",
                "amber-anchor",
                "--message",
                "-",
                "--base-url",
                "http://localhost:8000",
            ],
            &env,
            blank,
        )
        .expect_err("blank stdin must fail");
        assert_eq!(err.exit_code, 2, "{blank:?}: {}", err.stderr);
        assert!(
            stderr_json(&err)["error"]
                .as_str()
                .unwrap()
                .contains("--message from stdin"),
            "{}",
            err.stderr
        );
    }
    for missing in ["--to", "--from", "--message"] {
        let mut args = vec!["spark", "send", "--base-url", "http://localhost:8000"];
        for (flag, value) in [
            ("--to", "brisk-otter"),
            ("--from", "amber-anchor"),
            ("--message", "Hi"),
        ] {
            if flag != missing {
                args.extend([flag, value]);
            }
        }
        assert!(
            spark_cli::request_plan_with_args_env_and_stdin(args, &env, "").is_err(),
            "{missing}"
        );
    }
    for removed in [
        &["spark", "role", "send", "coordinator", "--project", "/p"][..],
        &["spark", "mission", "send", "mission-1", "--project", "/p"][..],
    ] {
        let output = run_with_args_and_env(removed.iter().copied(), &env);
        assert_eq!(output.exit_code, 2, "{output:?}");
        assert!(
            stderr_json(&output)["error"]
                .as_str()
                .unwrap()
                .contains("unrecognized subcommand 'send'"),
            "{}",
            output.stderr
        );
    }
}

#[test]
fn flow_validate_dir_rejects_single_flow_files() {
    let temp_dir = temp_dir("flow-validate-yaml");
    let flow_path = temp_dir.join("flow.yaml");
    // A whole-flow YAML file is no longer a flow source.
    fs::write(&flow_path, "id: workflow\n").expect("write flow");
    let flow_path = flow_path.to_str().expect("path");
    let env = BTreeMap::new();

    let yaml_file = run_with_args_and_env(["spark", "flow", "validate", "--dir", flow_path], &env);
    assert_eq!(yaml_file.exit_code, 1, "{yaml_file:?}");
    assert_eq!(yaml_file.stdout, "");
    assert_eq!(
        yaml_file.stderr,
        format!(
            "{{\"ok\": false, \"error\": \"Flow directory not found: {flow_path}\", \"exit_code\": 1}}\n"
        )
    );
    let _ = fs::remove_dir_all(temp_dir);
}

#[test]
fn flow_validate_dir_checks_reasoning_controls() {
    let temp_dir = temp_dir("flow-validate-reasoning");
    let flow_path = temp_dir.join("flow");
    for (defaults, execution, valid) in [
        (
            serde_json::json!({"reasoning_summary":"none"}),
            serde_json::json!({}),
            false,
        ),
        (
            serde_json::json!({"service_tier":"priority"}),
            serde_json::json!({}),
            false,
        ),
        (
            serde_json::json!({"reasoning_summary":"concise", "service_tier":"fast"}),
            serde_json::json!({"reasoning_summary":"detailed"}),
            true,
        ),
        (
            serde_json::json!({"reasoning_summary":"concise"}),
            serde_json::json!({"reasoning_summary":"none"}),
            false,
        ),
    ] {
        let source = serde_json::json!({"schema_version":"2", "id":"flow",
            "defaults":defaults,
            "nodes":{
                "start":{"kind":"start", "config":{"kind":"start"}, "routes":{"next":{"to":"work", "description":"Enter the first workflow step."}}},
                "work":{"kind":"agent_task", "config":{"kind":"agent_task", "prompt":"hello"}, "contracts":{"response":"decision_envelope"}, "execution":execution, "routes":{"done":{"to":"end", "description":"The work is complete."}}},
                "end":{"kind":"exit", "config":{"kind":"exit", "result":{"name":"completed", "outcome":"success"}}}
            }
        });
        crate::write_flow_json(&flow_path, source);
        let output = run_with_args_and_env(
            [
                "spark",
                "flow",
                "validate",
                "--dir",
                flow_path.to_str().unwrap(),
            ],
            &BTreeMap::new(),
        );
        assert_eq!(output.exit_code, if valid { 0 } else { 1 });
        let payload: Value = serde_json::from_str(&output.stdout).unwrap();
        assert_eq!(
            payload["status"],
            if valid { "ok" } else { "validation_error" },
            "{payload}"
        );
        assert_eq!(
            payload["diagnostics"].as_array().unwrap().is_empty(),
            valid,
            "{payload}"
        );
        if !valid {
            assert!(
                payload["diagnostics"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|d| d["rule_id"] == "reasoning_controls"),
                "{payload}"
            );
        }
    }
    fs::remove_dir_all(temp_dir).unwrap();
}

#[test]
fn flow_validate_dir_text_renders_diagnostics() {
    let temp_dir = temp_dir("flow-validate-text");
    let flow_path = temp_dir.join("validation-error-flow");
    crate::write_flow_json(&flow_path, validation_error_flow());
    let env = BTreeMap::new();

    let output = run_with_args_and_env(
        [
            "spark",
            "flow",
            "validate",
            "--dir",
            flow_path.to_str().expect("path"),
            "--text",
        ],
        &env,
    );

    assert_eq!(output.exit_code, 1);
    assert_eq!(output.stderr, "");
    assert_eq!(
        output.stdout,
        format!(
            "Name: validation-error-flow\n\
Path: {}\n\
Status: validation_error\n\
Diagnostics: 3\n\
Errors: 3\n\
- ERROR start_node: flow must have exactly one start node, found 0\n\
- ERROR exit_node: flow must have at least one exit node\n\
- ERROR decision_domain: task.md: agent_task steps need at least one route\n",
            fs::canonicalize(&flow_path)
                .expect("canonical path")
                .display()
        )
    );
    let _ = fs::remove_dir_all(temp_dir);
}

#[test]
fn flow_validate_dir_and_flow_are_mutually_exclusive() {
    let env = BTreeMap::new();

    let output = run_with_args_and_env(
        [
            "spark",
            "flow",
            "validate",
            "examples/simple-linear",
            "--dir",
            "local",
        ],
        &env,
    );

    assert_eq!(output.exit_code, 2);
    assert_eq!(output.stdout, "");
    let message = stderr_json(&output)["error"].as_str().unwrap().to_string();
    assert!(message.contains("cannot be used with"), "{message}");
}

#[test]
fn request_plans_resolve_target_order_and_escape_path_segments() {
    let mut env = BTreeMap::new();
    env.insert(
        "SPARK_API_BASE_URL".to_string(),
        "http://127.0.0.1:8010".to_string(),
    );

    let env_plan = request_plan_with_args_env_and_stdin(["spark", "flow", "list"], &env, "")
        .expect("flow list plan");
    assert_eq!(env_plan.method, HttpMethod::Get);
    assert_eq!(env_plan.base_url, "http://127.0.0.1:8010");
    assert_eq!(env_plan.target_source, "env");
    assert_eq!(env_plan.path, "/workspace/api/flows");

    let explicit_plan = request_plan_with_args_env_and_stdin(
        [
            "spark",
            "flow",
            "get",
            "software-development/implement-change-request",
            "--base-url=http://127.0.0.1:8020",
        ],
        &env,
        "",
    )
    .expect("flow get plan");
    assert_eq!(explicit_plan.base_url, "http://127.0.0.1:8020");
    assert_eq!(explicit_plan.target_source, "flag");
    assert_eq!(
        explicit_plan.path,
        "/workspace/api/flows/software-development%2Fimplement-change-request/files"
    );
}

#[test]
fn trigger_commands_execute_http_requests_and_render_text() {
    let env = BTreeMap::new();
    let (list_base_url, list_requests) = serve_once(HttpResponse::json(
        200,
        r#"[{"id":"trigger-123","project_path":"/repo","name":"Nightly","enabled":true,"protected":false,"source_type":"webhook","action":{"flow_name":"ops/run"},"state":{}}]"#,
    ));
    let list_output = run_with_args_and_env(
        [
            "spark",
            "trigger",
            "list",
            "--project",
            "/repo",
            "--base-url",
            list_base_url.as_str(),
        ],
        &env,
    );
    assert_eq!(list_output.exit_code, 0);
    assert_eq!(list_output.stderr, "");
    let list_payload = serde_json::from_str::<Value>(&list_output.stdout).expect("list json");
    assert_eq!(list_payload[0]["id"], "trigger-123");
    let list_request = list_requests
        .recv_timeout(Duration::from_secs(2))
        .expect("list request");
    assert_eq!(list_request.method, "GET");
    assert_eq!(
        list_request.path,
        "/workspace/api/triggers?project_path=%2Frepo"
    );
    assert_eq!(list_request.body, "");

    let (list_text_base_url, list_text_requests) = serve_once(HttpResponse::json(
        200,
        r#"[{"id":"trigger-123","project_path":"/repo","name":"Nightly","enabled":true,"protected":false,"source_type":"webhook","action":{"flow_name":"ops/run"},"state":{}}]"#,
    ));
    let list_text_output = run_with_args_and_env(
        [
            "spark",
            "trigger",
            "list",
            "--text",
            "--base-url",
            list_text_base_url.as_str(),
        ],
        &env,
    );
    assert_eq!(list_text_output.exit_code, 0);
    assert!(list_text_output.stderr.is_empty());
    assert_eq!(
        list_text_output.stdout,
        "trigger-123: Nightly [webhook] -> ops/run\n  project=/repo enabled=true protected=false\n"
    );
    let list_text_request = list_text_requests
        .recv_timeout(Duration::from_secs(2))
        .expect("list request");
    assert_eq!(list_text_request.method, "GET");
    assert_eq!(list_text_request.path, "/workspace/api/triggers");

    let (describe_base_url, describe_requests) = serve_once(HttpResponse::json(
        200,
        r#"{"id":"trigger-123","project_path":"/repo","name":"Nightly","enabled":true,"protected":false,"source_type":"webhook","action":{"flow_name":"ops/run"},"state":{"last_fired_at":null,"last_result":null,"next_run_at":null},"webhook_secret":"secret-123"}"#,
    ));
    let describe_output = run_with_args_and_env(
        [
            "spark",
            "trigger",
            "get",
            "trigger-123",
            "--project",
            "/repo",
            "--text",
            "--base-url",
            describe_base_url.as_str(),
        ],
        &env,
    );
    assert_eq!(describe_output.exit_code, 0);
    assert_eq!(
        describe_output.stdout,
        "ID: trigger-123\n\
Name: Nightly\n\
Project: /repo\n\
Source Type: webhook\n\
Enabled: true\n\
Protected: false\n\
Flow Target: ops/run\n\
Last Fired: (never)\n\
Last Result: (none)\n\
Next Run: (n/a)\n\
Webhook Secret: secret-123\n"
    );
    assert_eq!(
        describe_requests
            .recv_timeout(Duration::from_secs(2))
            .expect("describe request")
            .path,
        "/workspace/api/triggers/trigger-123?project_path=%2Frepo"
    );

    let (conv_list_base_url, _) = serve_once(HttpResponse::json(
        200,
        r#"[{"id":"trigger-conv","project_path":"/repo","name":"Scheduled self-message","enabled":true,"protected":false,"source_type":"schedule","action":{"mode":"conversation","conversation_id":"conv-42","message":"Check back"},"state":{}}]"#,
    ));
    let conv_list_output = run_with_args_and_env(
        [
            "spark",
            "trigger",
            "list",
            "--text",
            "--base-url",
            conv_list_base_url.as_str(),
        ],
        &env,
    );
    assert_eq!(conv_list_output.exit_code, 0);
    assert_eq!(
        conv_list_output.stdout,
        "trigger-conv: Scheduled self-message [schedule] -> conv-42\n  project=/repo enabled=true protected=false\n"
    );

    let (conv_get_base_url, _) = serve_once(HttpResponse::json(
        200,
        r#"{"id":"trigger-conv","project_path":"/repo","name":"Scheduled self-message","enabled":true,"protected":false,"source_type":"schedule","action":{"mode":"conversation","conversation_id":"conv-42","message":"Check back"},"state":{"last_fired_at":null,"last_result":null,"next_run_at":"2030-01-01T10:00:00Z"}}"#,
    ));
    let conv_get_output = run_with_args_and_env(
        [
            "spark",
            "trigger",
            "get",
            "trigger-conv",
            "--project",
            "/repo",
            "--text",
            "--base-url",
            conv_get_base_url.as_str(),
        ],
        &env,
    );
    assert_eq!(conv_get_output.exit_code, 0);
    assert!(
        conv_get_output
            .stdout
            .contains("Conversation Target: conv-42\n"),
        "{}",
        conv_get_output.stdout
    );
    assert!(
        conv_get_output
            .stdout
            .contains("Next Run: 2030-01-01T10:00:00Z\n"),
        "{}",
        conv_get_output.stdout
    );
}

#[test]
fn send_at_validates_inputs_schedules_once_trigger_and_surfaces_arm_failures() {
    let mut env = BTreeMap::from([("SPARK_API_BASE_URL".into(), "http://127.0.0.1:9".into())]);
    // Requires SPARK_CONVERSATION_HANDLE.
    let missing_handle = request_plan_with_args_env_and_stdin(
        [
            "spark",
            "send",
            "--to",
            "self",
            "--at",
            "2030-01-01T10:00:00Z",
            "--message",
            "Ping",
        ],
        &env,
        "",
    )
    .unwrap_err();
    assert_eq!(missing_handle.exit_code, 2);

    env.insert("SPARK_CONVERSATION_HANDLE".into(), "amber-owl".into());
    for bad in [
        "spark send --to blue-fox --at 2030-01-01T10:00:00Z --message Ping",
        "spark send --to self@Desk --at 2030-01-01T10:00:00Z --message Ping",
        "spark send --to self --from amber-owl --at 2030-01-01T10:00:00Z --message Ping",
        "spark send --to self --request req-1 --at 2030-01-01T10:00:00Z --message Ping",
        "spark send --to self --at 2030-01-01 --message Ping",
        "spark send --to self --at 2030-01-01T10:00:00 --message Ping",
        "spark send --to self --at 2029-02-29T10:00:00Z --message Ping",
        "spark send --to self --at 2030-01-01T24:00:00Z --message Ping",
        "spark send --to self --at 2030-01-01T10:00:00+24:00 --message Ping",
        "spark send --to self --at 2030-01-01T10:00:00.Z --message Ping",
        "spark send --to self --at tomorrow --message Ping",
        "spark send --to self --at 2030-01-01T10:00:00Z --message -",
    ] {
        let err =
            request_plan_with_args_env_and_stdin(bad.split_whitespace(), &env, "  \n").unwrap_err();
        assert_eq!(err.exit_code, 2, "{bad}");
    }

    // Rejects remote SPARK_CONVERSATION_HANDLE too.
    let remote_env = BTreeMap::from([
        ("SPARK_API_BASE_URL".into(), "http://127.0.0.1:9".into()),
        ("SPARK_CONVERSATION_HANDLE".into(), "amber-owl@Desk".into()),
    ]);
    let remote_err = request_plan_with_args_env_and_stdin(
        [
            "spark",
            "send",
            "--to",
            "self",
            "--at",
            "2030-01-01T10:00:00Z",
            "--message",
            "Ping",
        ],
        &remote_env,
        "",
    )
    .unwrap_err();
    assert_eq!(remote_err.exit_code, 2);

    // Valid fractional + offset RFC 3339 + stdin message builds the expected plan.
    let planned = request_plan_with_args_env_and_stdin(
        [
            "spark",
            "send",
            "--to",
            "self",
            "--at",
            "2028-02-29T23:59:59.25-05:30",
            "--message",
            "-",
        ],
        &env,
        "Follow up later\n",
    )
    .unwrap();
    assert_eq!(planned.method, HttpMethod::Post);
    assert_eq!(
        planned.path,
        "/workspace/api/conversations/by-handle/amber-owl"
    );
    assert_eq!(
        planned.view,
        View::Conversation(spark_cli::ConversationAction::ScheduleSelfMessage)
    );

    // Happy path: resolves self via by-handle, posts once schedule conversation trigger.
    let conversation_page = serde_json::json!({
        "rows": [{
            "kind": "conversation",
            "id": "conversation-repo-abc",
            "payload": {
                "handle": "amber-owl",
                "project_path": "/repo/app",
                "scope": "workspace"
            }
        }]
    })
    .to_string();
    let armed_trigger = serde_json::json!({
        "id": "trigger-once-1",
        "name": "Scheduled self-message",
        "project_path": "/repo/app",
        "enabled": true,
        "protected": false,
        "source_type": "schedule",
        "source": { "kind": "once", "run_at": "2030-01-01T10:00:00Z" },
        "action": {
            "mode": "conversation",
            "conversation_id": "conversation-repo-abc",
            "message": "Secret reminder text"
        },
        "state": { "enabled": true, "next_run_at": "2030-01-01T10:00:00Z" }
    })
    .to_string();
    let (base_url, requests) = serve_sequence(vec![
        HttpResponse::json(200, conversation_page.clone()),
        HttpResponse::json(200, armed_trigger),
    ]);
    let output = run_with_args_and_env(
        [
            "spark",
            "send",
            "--to",
            "self",
            "--at",
            "2030-01-01T10:00:00Z",
            "--message",
            "Secret reminder text",
            "--base-url",
            base_url.as_str(),
        ],
        &env,
    );
    assert_eq!(output.exit_code, 0, "{}", output.stderr);
    let created: Value = serde_json::from_str(&output.stdout).expect("trigger json");
    assert_eq!(created["id"], "trigger-once-1");
    assert_eq!(created["enabled"], true);

    let first = requests.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(first.method, "GET");
    assert_eq!(
        first.path,
        "/workspace/api/conversations/by-handle/amber-owl"
    );
    let second = requests.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(second.method, "POST");
    assert_eq!(second.path, "/workspace/api/triggers");
    let sent_body: Value = serde_json::from_str(&second.body).unwrap();
    assert_eq!(sent_body["project_path"], "/repo/app");
    assert_eq!(sent_body["enabled"], true);
    assert_eq!(sent_body["source_type"], "schedule");
    assert_eq!(
        sent_body["source"],
        serde_json::json!({"kind": "once", "run_at": "2030-01-01T10:00:00Z"})
    );
    assert_eq!(
        sent_body["action"],
        serde_json::json!({
            "mode": "conversation",
            "conversation_id": "conversation-repo-abc",
            "message": "Secret reminder text"
        })
    );
    let trigger_name = sent_body["name"].as_str().unwrap();
    assert!(!trigger_name.is_empty());
    assert!(!trigger_name.contains("Secret reminder text"));
    assert!(!trigger_name.contains("amber-owl"));
    assert!(!trigger_name.contains("conversation-repo-abc"));

    // Failure to arm surfaces both the trigger id and activation_error with nonzero exit.
    let unarmed_trigger = serde_json::json!({
        "id": "trigger-unarmed-2",
        "name": "Scheduled self-message",
        "project_path": "/repo/app",
        "enabled": false,
        "source_type": "schedule",
        "source": { "kind": "once", "run_at": "2030-01-01T10:00:00Z" },
        "action": { "mode": "conversation", "conversation_id": "conversation-repo-abc", "message": "Ping" },
        "state": { "enabled": false, "activation_error": "Choose an existing conversation in this trigger's project." }
    })
    .to_string();
    let (fail_base_url, _) = serve_sequence(vec![
        HttpResponse::json(200, conversation_page),
        HttpResponse::json(200, unarmed_trigger),
    ]);
    let failed = run_with_args_and_env(
        [
            "spark",
            "send",
            "--to",
            "self",
            "--at",
            "2030-01-01T10:00:00Z",
            "--message",
            "Ping",
            "--base-url",
            fail_base_url.as_str(),
        ],
        &env,
    );
    assert_eq!(failed.exit_code, 1);
    assert!(failed.stdout.is_empty());
    assert!(
        failed.stderr.contains("trigger-unarmed-2"),
        "{}",
        failed.stderr
    );
    assert!(
        failed
            .stderr
            .contains("Choose an existing conversation in this trigger's project."),
        "{}",
        failed.stderr
    );

    // Non-ordinary conversations (mission/role/non-workspace scope) are rejected before POST /triggers.
    for (id, scope) in [
        ("mission-1", "workspace"),
        ("role-ops", "workspace"),
        ("conversation-run-1", "run"),
    ] {
        let non_ordinary = serde_json::json!({
            "rows": [{
                "kind": "conversation",
                "id": id,
                "payload": { "handle": "amber-owl", "project_path": "/repo/app", "scope": scope }
            }]
        })
        .to_string();
        let (base_url, requests) = serve_once(HttpResponse::json(200, non_ordinary));
        let rejected = run_with_args_and_env(
            [
                "spark",
                "send",
                "--to",
                "self",
                "--at",
                "2030-01-01T10:00:00Z",
                "--message",
                "Ping",
                "--base-url",
                base_url.as_str(),
            ],
            &env,
        );
        assert_eq!(rejected.exit_code, 1, "{id}/{scope}");
        assert!(rejected.stdout.is_empty(), "{id}/{scope}");
        assert!(
            rejected.stderr.contains("ordinary local conversation"),
            "{id}/{scope}: {}",
            rejected.stderr
        );
        let req = requests.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(req.method, "GET");
        assert!(requests.try_recv().is_err());
    }
}

#[test]
fn trigger_create_update_delete_use_payloads_and_percent_encoded_ids() {
    let env = BTreeMap::new();
    let temp_dir = temp_dir("trigger-command-payloads");
    let payload_path = temp_dir.join("trigger.json");
    fs::write(
        &payload_path,
        r#"{"name":"Nightly","source_type":"webhook","action":{"flow_name":"ops/run"},"source":{}}"#,
    )
    .expect("write trigger payload");

    let (create_base_url, create_requests) = serve_once(HttpResponse::json(
        200,
        r#"{"id":"trigger-123","name":"Nightly"}"#,
    ));
    let create_output = run_with_args_and_env(
        [
            "spark",
            "trigger",
            "create",
            "--project",
            "/repo",
            "--json",
            payload_path.to_str().expect("payload path"),
            "--base-url",
            create_base_url.as_str(),
        ],
        &env,
    );
    assert_eq!(create_output.exit_code, 0);
    assert_eq!(create_output.stderr, "");
    let create_request = create_requests
        .recv_timeout(Duration::from_secs(2))
        .expect("create request");
    assert_eq!(create_request.method, "POST");
    assert_eq!(create_request.path, "/workspace/api/triggers");
    assert_eq!(
        serde_json::from_str::<Value>(&create_request.body).expect("create body"),
        serde_json::json!({
            "project_path": "/repo",
            "name": "Nightly",
            "source_type": "webhook",
            "action": {"flow_name": "ops/run"},
            "source": {}
        })
    );

    let update_path = temp_dir.join("trigger-update.json");
    fs::write(
        &update_path,
        r#"{"name":"Nightly updated","regenerate_webhook_secret":true}"#,
    )
    .expect("write trigger update");
    let (update_base_url, update_requests) = serve_once(HttpResponse::json(
        200,
        r#"{"id":"trigger/custom","name":"Nightly updated","webhook_secret":"new-secret"}"#,
    ));
    let update_output = run_with_args_and_env(
        [
            "spark",
            "trigger",
            "update",
            "trigger/custom",
            "--project",
            "/repo",
            "--json",
            update_path.to_str().expect("update path"),
            "--base-url",
            update_base_url.as_str(),
        ],
        &env,
    );
    assert_eq!(update_output.exit_code, 0);
    let update_request = update_requests
        .recv_timeout(Duration::from_secs(2))
        .expect("update request");
    assert_eq!(update_request.method, "PATCH");
    assert_eq!(
        update_request.path,
        "/workspace/api/triggers/trigger%2Fcustom?project_path=%2Frepo"
    );
    assert_eq!(
        serde_json::from_str::<Value>(&update_request.body).expect("update body"),
        serde_json::json!({"name": "Nightly updated", "regenerate_webhook_secret": true})
    );

    let (delete_base_url, delete_requests) = serve_once(HttpResponse::json(
        200,
        r#"{"id":"trigger/custom","status":"deleted"}"#,
    ));
    let delete_output = run_with_args_and_env(
        [
            "spark",
            "trigger",
            "delete",
            "trigger/custom",
            "--project",
            "/repo",
            "--expected-revision",
            "revision-1",
            "--base-url",
            delete_base_url.as_str(),
        ],
        &env,
    );
    assert_eq!(delete_output.exit_code, 0);
    // A delete no longer takes a change message.
    assert_eq!(
        run_with_args_and_env(
            [
                "spark",
                "trigger",
                "delete",
                "trigger/custom",
                "--project",
                "/repo",
                "--expected-revision",
                "revision-1",
                "--message",
                "Retire it",
            ],
            &env,
        )
        .exit_code,
        spark_cli::EXIT_USAGE_ERROR
    );
    let delete_request = delete_requests
        .recv_timeout(Duration::from_secs(2))
        .expect("delete request");
    assert_eq!(delete_request.method, "DELETE");
    assert_eq!(
        delete_request.path,
        "/workspace/api/triggers/trigger%2Fcustom?project_path=%2Frepo&expected_revision=revision-1"
    );

    let _ = fs::remove_dir_all(temp_dir);
}

#[test]
fn run_start_goal_reads_stdin_and_only_one_flag_may_read_it() {
    let env = BTreeMap::new();
    let args = [
        "spark",
        "run",
        "start",
        "--project",
        "/tmp/project",
        "--flow",
        "test",
        "--summary",
        "Summary",
        "--goal",
        "-",
        "--base-url",
        "http://localhost:8000",
    ];

    let plan = request_plan_with_args_env_and_stdin(args, &env, "Goal text\n").unwrap();
    assert_eq!(plan.path, "/workspace/api/runs/launch");
    assert_eq!(plan.body.unwrap()["goal"], "Goal text");

    let output = run_with_args_env_and_stdin(
        args.into_iter().chain(["--context", "-"]),
        &env,
        "Goal text\n",
    );
    assert_eq!(output.exit_code, 2, "{output:?}");
    assert_eq!(output.stdout, "");
    assert_eq!(
        stderr_json(&output)["error"],
        "--goal and --context both read stdin (-); pass one of them inline or as a file."
    );
}

#[derive(Debug, Clone)]
struct HttpResponse {
    status: u16,
    content_type: &'static str,
    body: String,
}

impl HttpResponse {
    fn json(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            content_type: "application/json",
            body: body.into(),
        }
    }

    fn text(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            content_type: "text/plain; charset=utf-8",
            body: body.into(),
        }
    }

    fn sse(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            content_type: "text/event-stream",
            body: body.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CapturedRequest {
    method: String,
    path: String,
    body: String,
}

fn serve_once(response: HttpResponse) -> (String, mpsc::Receiver<CapturedRequest>) {
    serve_sequence(vec![response])
}

fn serve_sequence(responses: Vec<HttpResponse>) -> (String, mpsc::Receiver<CapturedRequest>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind test server");
    let base_url = format!("http://{}", listener.local_addr().expect("local addr"));
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        for response in responses {
            let Ok((mut stream, _addr)) = listener.accept() else {
                return;
            };
            let request = read_http_request(&mut stream);
            let _ = sender.send(request);
            let reason = match response.status {
                200 => "OK",
                400 => "Bad Request",
                404 => "Not Found",
                415 => "Unsupported Media Type",
                422 => "Unprocessable Entity",
                500 => "Internal Server Error",
                _ => "OK",
            };
            let wire_response = format!(
                "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                response.status,
                reason,
                response.content_type,
                response.body.as_bytes().len(),
                response.body
            );
            let _ = stream.write_all(wire_response.as_bytes());
        }
    });
    (base_url, receiver)
}

fn read_http_request(stream: &mut TcpStream) -> CapturedRequest {
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("set read timeout");
    let mut bytes = Vec::new();
    let mut buffer = [0_u8; 1024];
    loop {
        let count = match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => count,
            Err(_) => break,
        };
        bytes.extend_from_slice(&buffer[..count]);
        if let Some(header_end) = header_end(&bytes) {
            let headers = String::from_utf8_lossy(&bytes[..header_end]);
            let content_length = content_length(&headers);
            if bytes.len() >= header_end + 4 + content_length {
                break;
            }
        }
    }
    let header_end = header_end(&bytes).unwrap_or(bytes.len());
    let headers = String::from_utf8_lossy(&bytes[..header_end]);
    let mut request_line = headers
        .lines()
        .next()
        .unwrap_or_default()
        .split_whitespace();
    let method = request_line.next().unwrap_or_default().to_string();
    let path = request_line.next().unwrap_or_default().to_string();
    let body_start = (header_end + 4).min(bytes.len());
    let body = String::from_utf8_lossy(&bytes[body_start..]).into_owned();
    CapturedRequest { method, path, body }
}

fn header_end(bytes: &[u8]) -> Option<usize> {
    bytes.windows(4).position(|window| window == b"\r\n\r\n")
}

fn content_length(headers: &str) -> usize {
    headers
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0)
}

fn temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_nanos();
    let path =
        std::env::temp_dir().join(format!("spark-cli-{label}-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&path).expect("create temp dir");
    path
}

fn validation_error_flow() -> Value {
    serde_json::json!({
        "schema_version": "2",
        "id": "workflow",
        "title": "Workflow",
        "nodes": {
            "task": {
                "kind": "agent_task",
                "label": "Task",
                "config": {"kind": "agent_task", "prompt": "No start or done"},
                "contracts": {"response": "decision_envelope"},
            },
        },
    })
}

#[test]
fn mission_stdin_uses_structured_json_and_run_request_rejects_task_flags() {
    let env = BTreeMap::new();
    let plan = request_plan_with_args_env_and_stdin(
        [
            "spark",
            "mission",
            "update",
            "mission-123",
            "--project",
            "/project",
            "--json",
            "-",
            "--base-url",
            "http://localhost:8000",
        ],
        &env,
        r#"{"revision":4,"fields":{"description":"One\nTwo"},"note":"Evidence"}"#,
    )
    .unwrap();
    assert_eq!(plan.method, HttpMethod::Patch);
    assert_eq!(plan.body.unwrap()["fields"]["description"], "One\nTwo");
    for flag in ["--task-id", "--task-stage"] {
        assert!(request_plan_with_args_env_and_stdin(
            [
                "spark",
                "run",
                "start",
                "--conversation",
                "amber-anchor",
                "--flow",
                "ops/test",
                "--summary",
                "Work",
                flag,
                "removed",
                "--base-url",
                "http://localhost:8000"
            ],
            &env,
            ""
        )
        .is_err());
    }
}

#[test]
fn mission_commands_use_project_scope_and_minimal_payloads() {
    let env = BTreeMap::new();
    for command in ["list", "get", "create", "update"] {
        let mut args = vec![
            "spark",
            "mission",
            command,
            "--project",
            "/my project",
            "--base-url",
            "http://localhost:8000",
        ];
        if matches!(command, "get" | "update") {
            args.insert(3, "mission-123");
        }
        if matches!(command, "create" | "update") {
            args.extend(["--json", "-"]);
        }
        let payload = if command == "update" {
            r#"{"revision":2,"fields":{"archived":true}}"#
        } else {
            r#"{"fields":{"title":"Title only"}}"#
        };
        let plan = request_plan_with_args_env_and_stdin(args, &env, payload).unwrap();
        assert!(plan.path.ends_with("?project_path=%2Fmy%20project"));
        if matches!(command, "get" | "list") {
            assert_eq!(plan.method, HttpMethod::Get);
            assert!(plan.body.is_none());
        } else {
            let body = plan.body.unwrap();
            assert_eq!(body["actor"], "assistant");
            assert!(body.get("conversation_id").is_none());
            assert!(body.get("note").is_none());
            if command == "create" {
                assert_eq!(body["fields"], serde_json::json!({"title":"Title only"}));
            }
        }
    }
    let scoped = |command: &str, extra: &[&'static str]| {
        let mut args = vec![
            "spark",
            "mission",
            command,
            "mission-1",
            "--project",
            "/p",
            "--base-url",
            "http://localhost:8000",
        ];
        args.extend_from_slice(extra);
        request_plan_with_args_env_and_stdin(args, &env, "").unwrap()
    };
    let start = scoped("start", &[]);
    assert_eq!(start.method, HttpMethod::Post);
    assert_eq!(
        start.path,
        "/workspace/api/missions/mission-1/start?project_path=%2Fp"
    );
    let waiting = scoped("wait", &["--reason", "Review pending"]);
    assert_eq!(waiting.method, HttpMethod::Post);
    assert_eq!(
        waiting.path,
        "/workspace/api/missions/mission-1/wait?project_path=%2Fp"
    );
    assert_eq!(waiting.body.unwrap()["reason"], "Review pending");
    let close = scoped("close", &["--status", "done", "--reason", "Shipped"]);
    assert_eq!(close.method, HttpMethod::Post);
    assert_eq!(
        close.path,
        "/workspace/api/missions/mission-1/close?project_path=%2Fp"
    );
    assert_eq!(
        close.body.unwrap(),
        serde_json::json!({"status":"done","reason":"Shipped","actor":"assistant"})
    );
    for invalid in [
        &["--status", "finished", "--reason", "x"][..],
        &["--status", "done"][..],
    ] {
        let mut args = vec![
            "spark",
            "mission",
            "close",
            "mission-1",
            "--project",
            "/p",
            "--base-url",
            "http://localhost:8000",
        ];
        args.extend_from_slice(invalid);
        assert!(request_plan_with_args_env_and_stdin(args, &env, "").is_err());
    }
    for removed in ["events", "pause", "resume", "send"] {
        assert!(request_plan_with_args_env_and_stdin(
            ["spark", "mission", removed, "mission-1", "--project", "/p"],
            &env,
            ""
        )
        .is_err());
    }
    assert!(request_plan_with_args_env_and_stdin(
        ["spark", "task", "list", "--project", "/p"],
        &env,
        ""
    )
    .is_err());
}

#[test]
fn settings_commands_encode_scopes_and_read_json_stdin() {
    let env = BTreeMap::new();
    let plan = request_plan_with_args_env_and_stdin(
        [
            "spark",
            "settings",
            "get",
            "--base-url",
            "http://127.0.0.1:9876",
            "--project",
            "/tmp/a & b",
            "--conversation-id",
            "chat/1",
        ],
        &env,
        "",
    )
    .unwrap();
    assert_eq!(
        plan.path,
        "/workspace/api/settings?project_path=%2Ftmp%2Fa%20%26%20b&conversation_id=chat%2F1"
    );
    assert_eq!(plan.method, HttpMethod::Get);

    let payload = serde_json::json!({
        "expected_revision": "rev-1",
        "section": "runtime",
        "value": {"runs_dir": "/chosen"}
    });
    let stdin = payload.to_string();
    for (command, method, path) in [
        ("set", HttpMethod::Patch, "/workspace/api/settings"),
        (
            "validate",
            HttpMethod::Post,
            "/workspace/api/settings/validate",
        ),
    ] {
        let plan = request_plan_with_args_env_and_stdin(
            [
                "spark",
                "settings",
                command,
                "--base-url",
                "http://127.0.0.1:9876",
                "--json",
                "-",
            ],
            &env,
            &stdin,
        )
        .unwrap();
        assert_eq!(plan.method, method);
        assert_eq!(plan.path, path);
        assert_eq!(plan.body.as_ref(), Some(&payload));
    }
}

#[test]
fn run_questions_and_answers_use_existing_routes_and_owning_run() {
    let env = BTreeMap::new();
    let (base, requests) = serve_once(HttpResponse::json(
        200,
        r#"{"questions":[{"run_id":"child","question_id":"q1"}]}"#,
    ));
    let output = run_with_args_and_env(
        ["spark", "run", "questions", "root", "--base-url", &base],
        &env,
    );
    assert_eq!(output.exit_code, 0);
    assert!(output.stdout.contains("child"));
    assert_eq!(
        requests.recv_timeout(Duration::from_secs(2)).unwrap().path,
        "/attractor/pipelines/root/questions"
    );
    for (flag, value, note) in [
        ("--option", "approve", None),
        (
            "--text",
            "Use the existing design",
            Some("Checked the spec"),
        ),
    ] {
        let (base, requests) = serve_once(HttpResponse::json(200, r#"{"ok":true}"#));
        let mut args = vec![
            "spark",
            "run",
            "answer",
            "child",
            "--question",
            "q1",
            flag,
            value,
            "--base-url",
            &base,
        ];
        if let Some(note) = note {
            args.extend(["--note", note]);
        }
        let output = run_with_args_and_env(args, &env);
        assert_eq!(output.exit_code, 0, "{}", output.stderr);
        let request = requests.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(
            request.path,
            "/attractor/pipelines/child/questions/q1/answer"
        );
        let mut expected = serde_json::json!({"selected_value": value});
        if let Some(note) = note {
            expected["note"] = Value::from(note);
        }
        assert_eq!(
            serde_json::from_str::<Value>(&request.body).unwrap(),
            expected
        );
    }
    for args in [
        vec![],
        vec!["--option", "a", "--text", "b"],
        vec!["--option", "a", "--form", r#"{"action":"decline"}"#],
        vec!["--text", "b", "--form", r#"{"action":"decline"}"#],
    ] {
        let mut command = vec!["spark", "run", "answer", "child", "--question", "q1"];
        command.extend(args);
        assert_eq!(run_with_args_and_env(command, &env).exit_code, 2);
    }
}

#[test]
fn run_answer_form_sends_reply_resolves_descendants_and_surfaces_validation_errors() {
    let env = BTreeMap::new();

    // Direct --question with --form and --note sends form reply (no selected_value).
    let (base, requests) = serve_once(HttpResponse::json(200, r#"{"status":"accepted"}"#));
    let output = run_with_args_and_env(
        [
            "spark",
            "run",
            "answer",
            "child",
            "--question",
            "q-form",
            "--form",
            r#"{"action":"accept","content":{"branch":"main","count":2}}"#,
            "--note",
            "Verified branch",
            "--base-url",
            &base,
        ],
        &env,
    );
    assert_eq!(output.exit_code, 0, "{}", output.stderr);
    let request = requests.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(request.method, "POST");
    assert_eq!(
        request.path,
        "/attractor/pipelines/child/questions/q-form/answer"
    );
    assert_eq!(
        serde_json::from_str::<Value>(&request.body).unwrap(),
        serde_json::json!({
            "form": {"action": "accept", "content": {"branch": "main", "count": 2}},
            "note": "Verified branch"
        })
    );

    // Without --question, --form resolves the single open descendant question.
    let (base, requests) = serve_sequence(vec![
        HttpResponse::json(
            200,
            r#"{"questions":[{"run_id":"child-run","question_id":"q-form-2"}]}"#,
        ),
        HttpResponse::json(
            200,
            r#"{"status":"accepted","pipeline_id":"child-run","question_id":"q-form-2"}"#,
        ),
    ]);
    let resolved = run_with_args_and_env(
        [
            "spark",
            "run",
            "answer",
            "root-run",
            "--form",
            r#"{"action":"decline"}"#,
            "--base-url",
            &base,
        ],
        &env,
    );
    assert_eq!(resolved.exit_code, 0, "{}", resolved.stderr);
    let get_req = requests.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(get_req.method, "GET");
    assert_eq!(get_req.path, "/attractor/pipelines/root-run/questions");
    let post_req = requests.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(post_req.method, "POST");
    assert_eq!(
        post_req.path,
        "/attractor/pipelines/child-run/questions/q-form-2/answer"
    );
    assert_eq!(
        serde_json::from_str::<Value>(&post_req.body).unwrap(),
        serde_json::json!({"form": {"action": "decline"}})
    );

    // Server validation error for a bad form reply is reported like other answer errors.
    let (base, _) = serve_once(HttpResponse::json(
        400,
        r#"{"detail":"Missing required field: branch"}"#,
    ));
    let invalid = run_with_args_and_env(
        [
            "spark",
            "run",
            "answer",
            "child",
            "--question",
            "q-form",
            "--form",
            r#"{"action":"accept","content":{}}"#,
            "--base-url",
            &base,
        ],
        &env,
    );
    assert_eq!(invalid.exit_code, 1);
    assert!(
        stderr_json(&invalid)["error"]
            .as_str()
            .unwrap()
            .contains("Missing required field: branch"),
        "{}",
        invalid.stderr
    );
}

#[test]
fn a_leading_base_url_keeps_each_commands_error_guidance() {
    let env = BTreeMap::new();
    let error = |args: &[&str]| {
        let output = run_with_args_and_env(
            [&["spark", "--base-url", "http://127.0.0.1:9"][..], args].concat(),
            &env,
        );
        assert_eq!(output.exit_code, 2, "{args:?}: {output:?}");
        stderr_json(&output)["error"].as_str().unwrap().to_string()
    };

    let unknown = error(&["run", "bogus"]);
    assert!(
        unknown.contains(
            "valid subcommands: start, list, get, cancel, retry, continue, events, journal, context, artifacts, questions, answer"
        ),
        "{unknown}"
    );
    let missing = error(&["run", "cancel"]);
    assert!(
        missing.contains("<RUN_ID>: Run id, from spark run list"),
        "{missing}"
    );
}

#[test]
fn mission_create_takes_a_project_or_a_conversation_not_both() {
    // No target is configured: a usage error proves the check runs before
    // the target is resolved or any request is sent.
    let env = BTreeMap::new();
    let output = run_with_args_and_env(
        [
            "spark",
            "mission",
            "create",
            "--project",
            "/repo",
            "--conversation",
            "amber-otter",
            "--json",
            "{}",
        ],
        &env,
    );

    assert_eq!(output.exit_code, 2, "{output:?}");
    let message = stderr_json(&output)["error"].as_str().unwrap().to_string();
    assert!(
        message.contains("'--project <PATH>' cannot be used with '--conversation <HANDLE>'"),
        "{message}"
    );
}

#[test]
fn ambient_project_path_defaults_on_local_commands_and_skips_remote_or_all_projects() {
    let env = BTreeMap::from([
        (
            "SPARK_API_BASE_URL".to_string(),
            "http://127.0.0.1:8010".to_string(),
        ),
        (
            spark_common::project::PROJECT_PATH_ENV.to_string(),
            "/repo/ambient".to_string(),
        ),
        (
            spark_common::project::MISSION_ID_ENV.to_string(),
            "mission-ambient".to_string(),
        ),
    ]);
    let plan = |args: &[&str]| {
        request_plan_with_args_env_and_stdin(args.iter().copied(), &env, "{}").expect("plan")
    };
    let encoded = "%2Frepo%2Fambient";

    // Local project-scoped commands inherit SPARK_PROJECT_PATH.
    assert_eq!(
        plan(&["spark", "flow", "list"]).path,
        format!("/workspace/api/flows?project_path={encoded}")
    );
    assert_eq!(
        plan(&["spark", "flow", "get", "team/work"]).path,
        format!("/workspace/api/flows/team%2Fwork/files?project_path={encoded}")
    );
    assert_eq!(
        plan(&["spark", "flow", "validate", "team/work"]).path,
        format!("/workspace/api/flows/team%2Fwork/validate?project_path={encoded}")
    );
    assert_eq!(
        plan(&["spark", "run", "list"]).path,
        format!("/attractor/runs?project_path={encoded}")
    );
    assert_eq!(
        plan(&["spark", "mission", "list"]).path,
        format!("/workspace/api/missions?project_path={encoded}")
    );
    assert_eq!(
        plan(&["spark", "mission", "get"]).path,
        format!("/workspace/api/missions/mission-ambient?project_path={encoded}")
    );
    assert_eq!(
        plan(&["spark", "mission", "update", "--json", "{}"]).path,
        format!("/workspace/api/missions/mission-ambient?project_path={encoded}")
    );
    assert_eq!(
        plan(&["spark", "mission", "start"]).path,
        format!("/workspace/api/missions/mission-ambient/start?project_path={encoded}")
    );
    assert_eq!(
        plan(&["spark", "mission", "wait", "--reason", "Waiting"]).path,
        format!("/workspace/api/missions/mission-ambient/wait?project_path={encoded}")
    );
    assert_eq!(
        plan(&["spark", "mission", "close", "--status", "done", "--reason", "Shipped"]).path,
        format!("/workspace/api/missions/mission-ambient/close?project_path={encoded}")
    );
    // Explicit MISSION_ID overrides SPARK_MISSION_ID.
    assert_eq!(
        plan(&["spark", "mission", "get", "mission-explicit"]).path,
        format!("/workspace/api/missions/mission-explicit?project_path={encoded}")
    );
    assert_eq!(
        plan(&["spark", "role", "list"]).path,
        format!("/workspace/api/roles?project_path={encoded}")
    );
    assert_eq!(
        plan(&["spark", "role", "start", "reviewer"]).path,
        format!("/workspace/api/roles/reviewer/start?project_path={encoded}")
    );
    assert_eq!(
        plan(&["spark", "role", "stop", "reviewer"]).path,
        format!("/workspace/api/roles/reviewer/stop?project_path={encoded}")
    );
    assert_eq!(
        plan(&["spark", "model-profile", "list"]).path,
        format!("/workspace/api/model-profiles?project_path={encoded}")
    );
    assert_eq!(
        plan(&["spark", "model-profile", "get", "review"]).path,
        format!("/workspace/api/model-profiles/review?project_path={encoded}")
    );
    assert_eq!(
        plan(&["spark", "playbook", "list"]).path,
        format!("/workspace/api/playbooks?project_path={encoded}")
    );
    assert_eq!(
        plan(&["spark", "playbook", "get", "triage"]).path,
        format!("/workspace/api/playbooks/triage?project_path={encoded}")
    );
    assert_eq!(
        plan(&["spark", "trigger", "list"]).path,
        format!("/workspace/api/triggers?project_path={encoded}")
    );
    assert_eq!(
        plan(&["spark", "trigger", "get", "trg-1"]).path,
        format!("/workspace/api/triggers/trg-1?project_path={encoded}")
    );
    let created_trigger = plan(&["spark", "trigger", "create", "--json", "{}"]);
    assert_eq!(created_trigger.path, "/workspace/api/triggers");
    assert_eq!(
        created_trigger.body.unwrap()["project_path"],
        "/repo/ambient"
    );
    assert_eq!(
        plan(&["spark", "trigger", "update", "trg-1", "--json", "{}"]).path,
        format!("/workspace/api/triggers/trg-1?project_path={encoded}")
    );
    assert_eq!(
        plan(&[
            "spark",
            "trigger",
            "delete",
            "trg-1",
            "--expected-revision",
            "3"
        ])
        .path,
        format!("/workspace/api/triggers/trg-1?project_path={encoded}&expected_revision=3")
    );
    assert_eq!(
        plan(&["spark", "settings", "get"]).path,
        "/workspace/api/settings"
    );
    assert_eq!(
        plan(&["spark", "settings", "get", "--conversation-id", "c-1"]).path,
        format!("/workspace/api/settings?project_path={encoded}&conversation_id=c-1")
    );

    // Remote linked environments must not inherit local SPARK_PROJECT_PATH.
    assert_eq!(
        plan(&["spark", "flow", "list", "--environment", "env-1"]).path,
        "/workspace/api/environments/links/env-1/flows"
    );
    assert_eq!(
        plan(&[
            "spark",
            "flow",
            "get",
            "team/work",
            "--environment",
            "env-1"
        ])
        .path,
        "/workspace/api/environments/links/env-1/flows/team%2Fwork/files"
    );
    assert_eq!(
        plan(&[
            "spark",
            "flow",
            "list",
            "--environment",
            "env-1",
            "--project",
            "/remote/repo"
        ])
        .path,
        "/workspace/api/environments/links/env-1/flows?project_path=%2Fremote%2Frepo"
    );

    // --all-projects opts out of SPARK_PROJECT_PATH and conflicts with --project.
    assert_eq!(
        plan(&["spark", "run", "list", "--all-projects"]).path,
        "/attractor/runs"
    );
    assert_eq!(
        plan(&["spark", "trigger", "list", "--all-projects"]).path,
        "/workspace/api/triggers"
    );
    assert_eq!(
        plan(&["spark", "mission", "list", "--all-projects"]).path,
        "/workspace/api/missions"
    );
    for command in [
        &["spark", "run", "list", "--all-projects", "--project", "/p"][..],
        &[
            "spark",
            "trigger",
            "list",
            "--all-projects",
            "--project",
            "/p",
        ][..],
        &[
            "spark",
            "mission",
            "list",
            "--all-projects",
            "--project",
            "/p",
        ][..],
    ] {
        let err = request_plan_with_args_env_and_stdin(command.iter().copied(), &env, "")
            .expect_err("all-projects conflicts with project");
        assert_eq!(err.exit_code, 2, "{command:?}: {err:?}");
    }

    // Missing MISSION_ID or --project without ambient env produces a clear usage error naming both.
    let empty_env = BTreeMap::from([(
        "SPARK_API_BASE_URL".to_string(),
        "http://127.0.0.1:8010".to_string(),
    )]);
    let missing_mission_id = request_plan_with_args_env_and_stdin(
        ["spark", "mission", "get", "--project", "/p"],
        &empty_env,
        "",
    )
    .expect_err("mission get without id");
    assert_eq!(missing_mission_id.exit_code, 2);
    let msg = stderr_json(&missing_mission_id)["error"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        msg.contains("<MISSION_ID>") && msg.contains("SPARK_MISSION_ID"),
        "{msg}"
    );

    for args in [
        &["spark", "mission", "get", "m-1"][..],
        &["spark", "role", "list"][..],
        &["spark", "trigger", "get", "t-1"][..],
    ] {
        let missing_project =
            request_plan_with_args_env_and_stdin(args.iter().copied(), &empty_env, "")
                .expect_err("missing project");
        assert_eq!(missing_project.exit_code, 2, "{args:?}");
        let msg = stderr_json(&missing_project)["error"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(
            msg.contains("--project <PATH>") && msg.contains("SPARK_PROJECT_PATH"),
            "{args:?}: {msg}"
        );
    }
    // Unscoped mission list without env or flags lists across all projects.
    assert_eq!(
        request_plan_with_args_env_and_stdin(["spark", "mission", "list"], &empty_env, "")
            .expect("unscoped mission list")
            .path,
        "/workspace/api/missions"
    );
}

#[test]
fn local_and_remote_launches_handle_simultaneous_session_env() {
    let both_env = BTreeMap::from([
        (
            "SPARK_API_BASE_URL".to_string(),
            "http://127.0.0.1:8010".to_string(),
        ),
        (
            spark_common::project::CONVERSATION_HANDLE_ENV.to_string(),
            "amber-owl".to_string(),
        ),
        (
            spark_common::project::PROJECT_PATH_ENV.to_string(),
            "/repo/ambient".to_string(),
        ),
        (
            spark_common::project::RUN_ID_ENV.to_string(),
            "run-ambient".to_string(),
        ),
    ]);
    let flow_only_env = BTreeMap::from([
        (
            "SPARK_API_BASE_URL".to_string(),
            "http://127.0.0.1:8010".to_string(),
        ),
        (
            spark_common::project::PROJECT_PATH_ENV.to_string(),
            "/repo/ambient".to_string(),
        ),
        (
            spark_common::project::RUN_ID_ENV.to_string(),
            "run-ambient".to_string(),
        ),
    ]);

    // run start with both SPARK_CONVERSATION_HANDLE and SPARK_PROJECT_PATH defaults to conversation.
    let owned = request_plan_with_args_env_and_stdin(
        ["spark", "run", "start", "--flow", "f", "--summary", "s"],
        &both_env,
        "",
    )
    .expect("owned run start");
    assert_eq!(
        owned.path,
        "/workspace/api/conversations/by-handle/amber-owl/flow-run-requests"
    );
    assert!(owned.body.unwrap().get("project_path").is_none());

    // --detached starts an unowned run using SPARK_PROJECT_PATH (or explicit --project).
    let detached = request_plan_with_args_env_and_stdin(
        [
            "spark",
            "run",
            "start",
            "--detached",
            "--flow",
            "f",
            "--summary",
            "s",
        ],
        &both_env,
        "",
    )
    .expect("detached run start");
    assert_eq!(detached.path, "/workspace/api/runs/launch");
    assert_eq!(detached.body.unwrap()["project_path"], "/repo/ambient");

    let detached_explicit = request_plan_with_args_env_and_stdin(
        [
            "spark",
            "run",
            "start",
            "--detached",
            "--project",
            "/repo/other",
            "--flow",
            "f",
            "--summary",
            "s",
        ],
        &both_env,
        "",
    )
    .expect("detached explicit project");
    assert_eq!(detached_explicit.path, "/workspace/api/runs/launch");
    assert_eq!(
        detached_explicit.body.unwrap()["project_path"],
        "/repo/other"
    );

    // Explicit --project without --conversation stays detached.
    let explicit_project = request_plan_with_args_env_and_stdin(
        [
            "spark",
            "run",
            "start",
            "--project",
            "/repo/other",
            "--flow",
            "f",
            "--summary",
            "s",
        ],
        &both_env,
        "",
    )
    .expect("explicit project run start");
    assert_eq!(explicit_project.path, "/workspace/api/runs/launch");
    assert_eq!(
        explicit_project.body.unwrap()["project_path"],
        "/repo/other"
    );

    // Only SPARK_PROJECT_PATH (flow agent without conversation) launches in that project.
    let flow_node_start = request_plan_with_args_env_and_stdin(
        ["spark", "run", "start", "--flow", "f", "--summary", "s"],
        &flow_only_env,
        "",
    )
    .expect("flow node run start");
    assert_eq!(flow_node_start.path, "/workspace/api/runs/launch");
    assert_eq!(
        flow_node_start.body.unwrap()["project_path"],
        "/repo/ambient"
    );

    // Conflicts: --detached + --conversation, and --conversation + --project.
    for invalid in [
        &[
            "spark",
            "run",
            "start",
            "--detached",
            "--conversation",
            "amber-owl",
            "--flow",
            "f",
            "--summary",
            "s",
        ][..],
        &[
            "spark",
            "run",
            "start",
            "--conversation",
            "amber-owl",
            "--project",
            "/repo/other",
            "--flow",
            "f",
            "--summary",
            "s",
        ][..],
    ] {
        let err = request_plan_with_args_env_and_stdin(invalid.iter().copied(), &both_env, "")
            .expect_err("conflicting run start flags");
        assert_eq!(err.exit_code, 2, "{invalid:?}");
    }

    // run continue defaults to SPARK_CONVERSATION_HANDLE without leaking SPARK_PROJECT_PATH.
    let cont_owned = request_plan_with_args_env_and_stdin(
        ["spark", "run", "continue", "run-1", "--from", "step"],
        &both_env,
        "",
    )
    .expect("continue owned");
    let cont_owned_body = cont_owned.body.unwrap();
    assert_eq!(cont_owned_body["conversation_handle"], "amber-owl");
    assert!(cont_owned_body.get("project_path").is_none());

    // run continue --detached omits both conversation_handle and project_path.
    let cont_detached = request_plan_with_args_env_and_stdin(
        [
            "spark",
            "run",
            "continue",
            "run-1",
            "--from",
            "step",
            "--detached",
        ],
        &both_env,
        "",
    )
    .expect("continue detached");
    let cont_detached_body = cont_detached.body.unwrap();
    assert!(cont_detached_body.get("conversation_handle").is_none());
    assert!(cont_detached_body.get("project_path").is_none());

    // run continue --project overrides project and detaches from SPARK_CONVERSATION_HANDLE.
    let cont_project = request_plan_with_args_env_and_stdin(
        [
            "spark",
            "run",
            "continue",
            "run-1",
            "--from",
            "step",
            "--project",
            "/repo/other",
        ],
        &both_env,
        "",
    )
    .expect("continue explicit project");
    let cont_project_body = cont_project.body.unwrap();
    assert!(cont_project_body.get("conversation_handle").is_none());
    assert_eq!(cont_project_body["project_path"], "/repo/other");

    // run continue --detached conflicts with --conversation.
    let cont_conflict = request_plan_with_args_env_and_stdin(
        [
            "spark",
            "run",
            "continue",
            "run-1",
            "--from",
            "step",
            "--detached",
            "--conversation",
            "amber-owl",
        ],
        &both_env,
        "",
    )
    .expect_err("continue detached conflict");
    assert_eq!(cont_conflict.exit_code, 2);

    // mission create with both conversation and project env prefers conversation without leaking project_path.
    let mission_from_conv = request_plan_with_args_env_and_stdin(
        ["spark", "mission", "create", "--json", "{}"],
        &both_env,
        "",
    )
    .expect("mission create from conv");
    assert_eq!(
        mission_from_conv.path,
        "/workspace/api/missions?conversation_handle=amber-owl"
    );
    let mission_from_proj = request_plan_with_args_env_and_stdin(
        ["spark", "mission", "create", "--json", "{}"],
        &flow_only_env,
        "",
    )
    .expect("mission create from project env");
    assert_eq!(
        mission_from_proj.path,
        "/workspace/api/missions?project_path=%2Frepo%2Fambient"
    );

    for args in [
        vec![
            "spark",
            "run",
            "start",
            "--flow",
            "ops/check",
            "--summary",
            "Check",
        ],
        vec!["spark", "mission", "create", "--title", "Check"],
    ] {
        let mut remote = args;
        remote.extend(["--environment", "mac"]);
        assert!(request_plan_with_args_env_and_stdin(remote.clone(), &both_env, "").is_err());
        remote.extend(["--project", "/remote/p"]);
        let plan = request_plan_with_args_env_and_stdin(remote, &both_env, "").unwrap();
        assert_eq!(plan.environment.as_deref(), Some("mac"));
        assert!(
            plan.path.contains("conversation_handle=amber-owl"),
            "{}",
            plan.path
        );
        assert!(plan.path.contains("project_path=%2Fremote%2Fp"));
    }
}

#[test]
fn conversation_list_and_read_routes_flags_and_text_rendering() {
    let ambient = BTreeMap::from([
        (
            "SPARK_API_BASE_URL".to_string(),
            "http://127.0.0.1:9".to_string(),
        ),
        (
            spark_common::project::PROJECT_PATH_ENV.to_string(),
            "/repo/ambient".to_string(),
        ),
    ]);

    // Defaults --project from SPARK_PROJECT_PATH; --all-projects omits it; flags conflict.
    let list_default =
        request_plan_with_args_env_and_stdin(["spark", "conversation", "list"], &ambient, "")
            .unwrap();
    assert_eq!(list_default.method, HttpMethod::Get);
    assert_eq!(
        list_default.path,
        "/workspace/api/projects/conversations?project_path=%2Frepo%2Fambient"
    );

    let list_all = request_plan_with_args_env_and_stdin(
        ["spark", "conversation", "list", "--all-projects"],
        &ambient,
        "",
    )
    .unwrap();
    assert_eq!(list_all.path, "/workspace/api/projects/conversations");

    let conflict = request_plan_with_args_env_and_stdin(
        [
            "spark",
            "conversation",
            "list",
            "--project",
            "/repo/x",
            "--all-projects",
        ],
        &ambient,
        "",
    )
    .expect_err("project and all-projects must conflict");
    assert_eq!(conflict.exit_code, 2);

    // conversation list --text rendering
    let (base, requests) = serve_once(HttpResponse::json(
        200,
        serde_json::json!({
            "rows": [
                {
                    "kind": "conversation",
                    "id": "c-1",
                    "deleted": false,
                    "payload": {
                        "handle": "amber-owl",
                        "title": "Fix CLI",
                        "running": true,
                        "needs_attention": true,
                        "updated_at": "2026-01-01T00:00:05Z"
                    }
                },
                {
                    "kind": "conversation",
                    "id": "c-2",
                    "deleted": false,
                    "payload": {
                        "handle": "calm-fox",
                        "title": "Idle thread",
                        "running": false,
                        "needs_attention": false,
                        "updated_at": "2026-01-01T00:00:01Z"
                    }
                }
            ]
        })
        .to_string(),
    ));
    let output = run_with_args_and_env(
        [
            "spark",
            "conversation",
            "list",
            "--all-projects",
            "--text",
            "--base-url",
            &base,
        ],
        &ambient,
    );
    assert_eq!(output.exit_code, 0, "{}", output.stderr);
    assert_eq!(
        requests.recv_timeout(Duration::from_secs(2)).unwrap().path,
        "/workspace/api/projects/conversations"
    );
    assert!(
        output
            .stdout
            .contains("amber-owl: Fix CLI [running, needs_attention] (2026-01-01T00:00:05Z)"),
        "{}",
        output.stdout
    );
    assert!(
        output
            .stdout
            .contains("calm-fox: Idle thread (2026-01-01T00:00:01Z)"),
        "{}",
        output.stdout
    );

    // conversation read routing + --text rendering
    let read_plan = request_plan_with_args_env_and_stdin(
        [
            "spark",
            "conversation",
            "read",
            "amber-owl",
            "--last",
            "10",
            "--before",
            "cur-1",
        ],
        &ambient,
        "",
    )
    .unwrap();
    assert_eq!(read_plan.method, HttpMethod::Get);
    assert_eq!(
        read_plan.path,
        "/workspace/api/conversations/by-handle/amber-owl?limit=10&before=cur-1"
    );

    let (base, requests) = serve_once(HttpResponse::json(
        200,
        serde_json::json!({
            "conversation_id": "c-1",
            "rows": [
                {
                    "kind": "conversation",
                    "id": "c-1",
                    "deleted": false,
                    "payload": {"handle": "amber-owl", "title": "Fix CLI"}
                },
                {
                    "kind": "turn",
                    "id": "t-0",
                    "position": "0",
                    "deleted": false,
                    "payload": {
                        "id": "t-0",
                        "role": "user",
                        "kind": "message",
                        "content": "Check status",
                        "timestamp": "2026-01-01T00:00:00Z",
                        "status": "complete"
                    }
                },
                {
                    "kind": "turn",
                    "id": "t-1",
                    "position": "1",
                    "deleted": false,
                    "payload": {
                        "id": "t-1",
                        "role": "assistant",
                        "kind": "message",
                        "content": "",
                        "timestamp": "2026-01-01T00:00:01Z",
                        "status": "complete"
                    }
                },
                {
                    "kind": "segment",
                    "id": "s-1",
                    "turn_id": "t-1",
                    "order": "1",
                    "deleted": false,
                    "payload": {
                        "kind": "tool_call",
                        "status": "complete",
                        "tool_call": {
                            "title": "Run tests",
                            "status": "completed",
                            "output": format!("first line\n{}tail-marker", "x".repeat(200))
                        }
                    }
                },
                {
                    "kind": "segment",
                    "id": "s-2",
                    "turn_id": "t-1",
                    "order": "2",
                    "deleted": false,
                    "payload": {
                        "kind": "assistant_message",
                        "status": "complete",
                        "content": "Everything is green."
                    }
                }
            ],
            "older_cursor": "cursor-older"
        })
        .to_string(),
    ));
    let output = run_with_args_and_env(
        [
            "spark",
            "conversation",
            "read",
            "amber-owl",
            "--last",
            "5",
            "--text",
            "--base-url",
            &base,
        ],
        &ambient,
    );
    assert_eq!(output.exit_code, 0, "{}", output.stderr);
    assert_eq!(
        requests.recv_timeout(Duration::from_secs(2)).unwrap().path,
        "/workspace/api/conversations/by-handle/amber-owl?limit=5"
    );
    assert!(
        output.stdout.contains("Conversation: amber-owl — Fix CLI"),
        "{}",
        output.stdout
    );
    assert!(
        output
            .stdout
            .contains("[#0 2026-01-01T00:00:00Z] user (message):"),
        "{}",
        output.stdout
    );
    assert!(output.stdout.contains("Check status"), "{}", output.stdout);
    assert!(
        output
            .stdout
            .contains("[#1 2026-01-01T00:00:01Z] assistant (message):"),
        "{}",
        output.stdout
    );
    assert!(
        output.stdout.contains("[tool_call: Run tests (completed)]"),
        "{}",
        output.stdout
    );
    // Tool output is a one-line preview, never the whole payload.
    assert!(
        output.stdout.contains("    output: first line xxx"),
        "{}",
        output.stdout
    );
    assert!(!output.stdout.contains("tail-marker"), "{}", output.stdout);
    assert!(
        output.stdout.contains("Everything is green."),
        "{}",
        output.stdout
    );
    assert!(
        output.stdout.contains("--before cursor-older"),
        "{}",
        output.stdout
    );

    // 404 exits with EXIT_NOT_FOUND (3)
    let (base, _) = serve_once(HttpResponse::json(
        404,
        r#"{"detail":"Unknown conversation handle: missing"}"#,
    ));
    let missing = run_with_args_and_env(
        [
            "spark",
            "conversation",
            "read",
            "missing",
            "--base-url",
            &base,
        ],
        &ambient,
    );
    assert_eq!(missing.exit_code, 3);
    assert!(stderr_json(&missing)["error"]
        .as_str()
        .unwrap()
        .contains("Unknown conversation handle"));
}

#[test]
fn models_and_project_list_routes_and_text_rendering() {
    let ambient = BTreeMap::from([
        (
            "SPARK_API_BASE_URL".to_string(),
            "http://127.0.0.1:9".to_string(),
        ),
        (
            spark_common::project::PROJECT_PATH_ENV.to_string(),
            "/repo/ambient".to_string(),
        ),
    ]);

    let models_plan =
        request_plan_with_args_env_and_stdin(["spark", "models", "--refresh"], &ambient, "")
            .unwrap();
    assert_eq!(models_plan.method, HttpMethod::Get);
    assert_eq!(
        models_plan.path,
        "/workspace/api/projects/chat-models?project_path=%2Frepo%2Fambient&refresh=true"
    );

    let (base, _) = serve_once(HttpResponse::json(
        200,
        serde_json::json!({
            "providers": {
                "codex": {"status": "available", "label": "Codex", "setup_status": "ready"},
                "acp:goose": {"status": "unavailable", "label": "Goose", "error": "not installed"}
            },
            "models": [
                {
                    "provider": "codex",
                    "id": "gpt-5.4",
                    "display": "GPT-5.4",
                    "is_default": true,
                    "supported_reasoning_efforts": ["low", "medium", "high"],
                    "default_reasoning_effort": "medium"
                }
            ]
        })
        .to_string(),
    ));
    let output =
        run_with_args_and_env(["spark", "models", "--text", "--base-url", &base], &ambient);
    assert_eq!(output.exit_code, 0, "{}", output.stderr);
    assert!(output.stdout.contains("Providers:"), "{}", output.stdout);
    assert!(
        output.stdout.contains("codex (Codex): available [ready]"),
        "{}",
        output.stdout
    );
    assert!(
        output
            .stdout
            .contains("acp:goose (Goose): unavailable — not installed"),
        "{}",
        output.stdout
    );
    assert!(output.stdout.contains("Models:"), "{}", output.stdout);
    assert!(
        output
            .stdout
            .contains("codex / gpt-5.4 (GPT-5.4) [default] (efforts: low, medium*, high)"),
        "{}",
        output.stdout
    );

    let project_plan =
        request_plan_with_args_env_and_stdin(["spark", "project", "list"], &ambient, "").unwrap();
    assert_eq!(project_plan.method, HttpMethod::Get);
    assert_eq!(project_plan.path, "/workspace/api/projects");

    let (base, _) = serve_once(HttpResponse::json(
        200,
        serde_json::json!([
            {
                "project_id": "p-home",
                "project_path": "/Users/test",
                "display_name": "Home",
                "is_default": true,
                "is_favorite": false,
                "folder_exists": true
            },
            {
                "project_id": "p-app",
                "project_path": "/repo/app",
                "display_name": "app",
                "is_default": false,
                "is_favorite": true,
                "folder_exists": true
            }
        ])
        .to_string(),
    ));
    let output = run_with_args_and_env(
        ["spark", "project", "list", "--text", "--base-url", &base],
        &ambient,
    );
    assert_eq!(output.exit_code, 0, "{}", output.stderr);
    assert!(
        output.stdout.contains("Home: /Users/test [default]"),
        "{}",
        output.stdout
    );
    assert!(
        output.stdout.contains("app: /repo/app [favorite]"),
        "{}",
        output.stdout
    );
}

#[test]
fn settings_get_accepts_conversation_handle_without_auto_defaulting_from_env() {
    let env = BTreeMap::from([
        (
            "SPARK_API_BASE_URL".to_string(),
            "http://127.0.0.1:9".to_string(),
        ),
        (
            spark_common::project::PROJECT_PATH_ENV.to_string(),
            "/repo/ambient".to_string(),
        ),
        (
            spark_common::project::CONVERSATION_HANDLE_ENV.to_string(),
            "amber-owl".to_string(),
        ),
    ]);

    // Without flags, settings get reads workspace scope and does NOT use SPARK_CONVERSATION_HANDLE or SPARK_PROJECT_PATH.
    let default_plan =
        request_plan_with_args_env_and_stdin(["spark", "settings", "get"], &env, "").unwrap();
    assert_eq!(default_plan.path, "/workspace/api/settings");

    // Explicit --conversation sends conversation_handle without ambient project_path.
    let by_handle = request_plan_with_args_env_and_stdin(
        ["spark", "settings", "get", "--conversation", "bright-lynx"],
        &env,
        "",
    )
    .unwrap();
    assert_eq!(
        by_handle.path,
        "/workspace/api/settings?conversation_handle=bright-lynx"
    );

    // Conflicts with --conversation-id and --client.
    for extra in [["--conversation-id", "c-1"], ["--client", "web-1"]] {
        let mut args = vec!["spark", "settings", "get", "--conversation", "bright-lynx"];
        args.extend(extra);
        let err = request_plan_with_args_env_and_stdin(args, &env, "")
            .expect_err("conflicting scope flags must fail");
        assert_eq!(err.exit_code, 2);
    }
}

#[test]
fn settings_get_workspace_ignores_ambient_project_and_excludes_other_scopes() {
    let env = BTreeMap::from([
        (
            "SPARK_API_BASE_URL".to_string(),
            "http://127.0.0.1:9".to_string(),
        ),
        (
            spark_common::project::PROJECT_PATH_ENV.to_string(),
            "/repo/ambient".to_string(),
        ),
    ]);
    let workspace =
        request_plan_with_args_env_and_stdin(["spark", "settings", "get", "--workspace"], &env, "")
            .unwrap();
    assert_eq!(workspace.path, "/workspace/api/settings");

    for extra in [
        ["--project", "/repo/other"],
        ["--conversation", "bright-lynx"],
        ["--conversation-id", "c-1"],
        ["--client", "web-1"],
    ] {
        let mut args = vec!["spark", "settings", "get", "--workspace"];
        args.extend(extra);
        let err = request_plan_with_args_env_and_stdin(args, &env, "")
            .expect_err("--workspace conflicts with every other scope flag");
        assert_eq!(err.exit_code, 2, "{extra:?}: {}", err.stderr);
    }
}

#[test]
fn run_inspection_subcommands_and_optional_question_answer_contracts() {
    let env = BTreeMap::from([(
        "SPARK_API_BASE_URL".to_string(),
        "http://127.0.0.1:9".to_string(),
    )]);

    // run journal
    let journal = request_plan_with_args_env_and_stdin(
        [
            "spark", "run", "journal", "run-1", "--limit", "25", "--before", "100",
        ],
        &env,
        "",
    )
    .unwrap();
    assert_eq!(journal.method, HttpMethod::Get);
    assert_eq!(
        journal.path,
        "/attractor/pipelines/run-1/journal?limit=25&before_sequence=100"
    );

    // run context
    let context =
        request_plan_with_args_env_and_stdin(["spark", "run", "context", "run-1"], &env, "")
            .unwrap();
    assert_eq!(context.method, HttpMethod::Get);
    assert_eq!(context.path, "/attractor/pipelines/run-1/context");

    // run artifacts (list and encoded file path)
    let artifacts_list =
        request_plan_with_args_env_and_stdin(["spark", "run", "artifacts", "run-1"], &env, "")
            .unwrap();
    assert_eq!(artifacts_list.method, HttpMethod::Get);
    assert_eq!(artifacts_list.path, "/attractor/pipelines/run-1/artifacts");

    let artifact_file = request_plan_with_args_env_and_stdin(
        [
            "spark",
            "run",
            "artifacts",
            "run-1",
            "artifacts/notes (draft)#1.txt",
        ],
        &env,
        "",
    )
    .unwrap();
    assert_eq!(artifact_file.method, HttpMethod::Get);
    assert_eq!(
        artifact_file.path,
        "/attractor/pipelines/run-1/artifacts/artifacts/notes%20%28draft%29%231.txt"
    );

    // Reading a plain-text artifact prints its raw content without requiring JSON.
    let (base, requests) = serve_once(HttpResponse::text(200, "hello artifact\nline 2\n"));
    let output = run_with_args_and_env(
        [
            "spark",
            "run",
            "artifacts",
            "run-1",
            "artifacts/notes (draft).txt",
            "--base-url",
            &base,
        ],
        &env,
    );
    assert_eq!(output.exit_code, 0, "{}", output.stderr);
    assert_eq!(output.stdout, "hello artifact\nline 2\n");
    assert_eq!(
        requests.recv_timeout(Duration::from_secs(2)).unwrap().path,
        "/attractor/pipelines/run-1/artifacts/artifacts/notes%20%28draft%29.txt"
    );

    // Non-text artifact (415) still reports a JSON error.
    let (base, _) = serve_once(HttpResponse::json(
        415,
        r#"{"detail":"Artifact is not viewable as text"}"#,
    ));
    let binary = run_with_args_and_env(
        [
            "spark",
            "run",
            "artifacts",
            "run-1",
            "artifacts/image.png",
            "--base-url",
            &base,
        ],
        &env,
    );
    assert_eq!(binary.exit_code, 1);
    assert!(stderr_json(&binary)["error"]
        .as_str()
        .unwrap()
        .contains("not viewable as text"));

    // run answer without --question: resolves single open question on owning child run.
    let (base, requests) = serve_sequence(vec![
        HttpResponse::json(
            200,
            r#"{"questions":[{"run_id":"child-run","question_id":"q-42"}]}"#,
        ),
        HttpResponse::json(
            200,
            r#"{"status":"accepted","pipeline_id":"child-run","question_id":"q-42"}"#,
        ),
    ]);
    let answered = run_with_args_and_env(
        [
            "spark",
            "run",
            "answer",
            "root-run",
            "--option",
            "approve",
            "--note",
            "LGTM",
            "--base-url",
            &base,
        ],
        &env,
    );
    assert_eq!(answered.exit_code, 0, "{}", answered.stderr);
    let get_req = requests.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(get_req.method, "GET");
    assert_eq!(get_req.path, "/attractor/pipelines/root-run/questions");
    let post_req = requests.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(post_req.method, "POST");
    assert_eq!(
        post_req.path,
        "/attractor/pipelines/child-run/questions/q-42/answer"
    );
    assert_eq!(
        serde_json::from_str::<Value>(&post_req.body).unwrap(),
        serde_json::json!({"selected_value": "approve", "note": "LGTM"})
    );

    // 0 open questions -> clear JSON error, no POST.
    let (base, requests) = serve_once(HttpResponse::json(200, r#"{"questions":[]}"#));
    let none_open = run_with_args_and_env(
        [
            "spark",
            "run",
            "answer",
            "root-run",
            "--option",
            "approve",
            "--base-url",
            &base,
        ],
        &env,
    );
    assert_eq!(none_open.exit_code, 1);
    assert!(stderr_json(&none_open)["error"]
        .as_str()
        .unwrap()
        .contains("no open questions"));
    let _ = requests.recv_timeout(Duration::from_secs(2)).unwrap();

    // >1 open questions -> clear JSON error naming the open questions, no POST.
    let (base, _) = serve_once(HttpResponse::json(
        200,
        r#"{"questions":[{"run_id":"root-run","question_id":"q-1"},{"run_id":"child-run","question_id":"q-2"}]}"#,
    ));
    let multi_open = run_with_args_and_env(
        [
            "spark",
            "run",
            "answer",
            "root-run",
            "--option",
            "approve",
            "--base-url",
            &base,
        ],
        &env,
    );
    assert_eq!(multi_open.exit_code, 1);
    let err = stderr_json(&multi_open)["error"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(err.contains("2 open questions"), "{err}");
    assert!(err.contains("q-1"), "{err}");
    assert!(err.contains("q-2 (run child-run)"), "{err}");

    // With --question supplied, keeps the direct POST plan.
    let direct = request_plan_with_args_env_and_stdin(
        [
            "spark",
            "run",
            "answer",
            "root-run",
            "--question",
            "q-1",
            "--option",
            "approve",
        ],
        &env,
        "",
    )
    .unwrap();
    assert_eq!(direct.method, HttpMethod::Post);
    assert_eq!(
        direct.path,
        "/attractor/pipelines/root-run/questions/q-1/answer"
    );
}

#[test]
fn mission_create_ergonomic_flags_stdin_and_start_behavior() {
    let env = BTreeMap::from([
        (
            "SPARK_API_BASE_URL".to_string(),
            "http://127.0.0.1:8010".to_string(),
        ),
        (
            spark_common::project::PROJECT_PATH_ENV.to_string(),
            "/repo/project".to_string(),
        ),
    ]);

    // Direct flags construct the same {"fields": {...}, "actor": "assistant"} body.
    let plan = request_plan_with_args_env_and_stdin(
        [
            "spark",
            "mission",
            "create",
            "--title",
            "Ship v2",
            "--description",
            "Prepare the release",
            "--playbook",
            "ops/release",
        ],
        &env,
        "",
    )
    .expect("mission create flags plan");
    assert_eq!(plan.method, HttpMethod::Post);
    assert_eq!(
        plan.path,
        "/workspace/api/missions?project_path=%2Frepo%2Fproject"
    );
    assert_eq!(
        plan.body.expect("body"),
        serde_json::json!({
            "fields": {
                "title": "Ship v2",
                "description": "Prepare the release",
                "playbook": "ops/release",
            },
            "actor": "assistant",
        })
    );

    // `--description -` reads description from stdin via RuntimeStdin.
    let stdin_plan = request_plan_with_args_env_and_stdin(
        [
            "spark",
            "mission",
            "create",
            "--title",
            "Ship v2",
            "--description",
            "-",
        ],
        &env,
        "Line 1\nLine 2\n",
    )
    .expect("mission create stdin description");
    assert_eq!(
        stdin_plan.body.expect("body"),
        serde_json::json!({
            "fields": {
                "title": "Ship v2",
                "description": "Line 1\nLine 2",
            },
            "actor": "assistant",
        })
    );

    // Requires either `--json` or `--title`, and direct flags conflict with `--json`.
    for bad_args in [
        vec!["spark", "mission", "create"],
        vec!["spark", "mission", "create", "--description", "Only desc"],
        vec![
            "spark",
            "mission",
            "create",
            "--json",
            r#"{"fields":{"title":"A"}}"#,
            "--title",
            "B",
        ],
        vec![
            "spark",
            "mission",
            "create",
            "--json",
            r#"{"fields":{"title":"A"}}"#,
            "--description",
            "Desc",
        ],
        vec![
            "spark",
            "mission",
            "create",
            "--json",
            r#"{"fields":{"title":"A"}}"#,
            "--playbook",
            "release",
        ],
    ] {
        let output = run_with_args_and_env(bad_args.clone(), &env);
        assert_eq!(output.exit_code, 2, "{bad_args:?}: {output:?}");
    }

    // `--start` with `--title`: creates then starts using returned id and project_path.
    let (base, requests) = serve_sequence(vec![
        HttpResponse::json(
            200,
            r#"{"id":"mission-42","project_path":"/repo/my project","status":"draft"}"#,
        ),
        HttpResponse::json(
            200,
            r#"{"id":"mission-42","project_path":"/repo/my project","status":"running"}"#,
        ),
    ]);
    let started = run_with_args_and_env(
        [
            "spark",
            "mission",
            "create",
            "--title",
            "Ship v2",
            "--start",
            "--base-url",
            &base,
        ],
        &env,
    );
    assert_eq!(started.exit_code, 0, "{}", started.stderr);
    assert_eq!(
        serde_json::from_str::<Value>(&started.stdout).expect("started json")["status"],
        "running"
    );
    let create_req = requests
        .recv_timeout(Duration::from_secs(2))
        .expect("create");
    assert_eq!(create_req.method, "POST");
    assert_eq!(
        create_req.path,
        "/workspace/api/missions?project_path=%2Frepo%2Fproject"
    );
    let start_req = requests
        .recv_timeout(Duration::from_secs(2))
        .expect("start");
    assert_eq!(start_req.method, "POST");
    assert_eq!(
        start_req.path,
        "/workspace/api/missions/mission-42/start?project_path=%2Frepo%2Fmy%20project"
    );
    assert_eq!(
        serde_json::from_str::<Value>(&start_req.body).expect("start body"),
        serde_json::json!({})
    );

    // `--start` also works with `--json`.
    let (base, requests) = serve_sequence(vec![
        HttpResponse::json(
            200,
            r#"{"id":"mission-99","project_path":"/repo/project","status":"draft"}"#,
        ),
        HttpResponse::json(
            200,
            r#"{"id":"mission-99","project_path":"/repo/project","status":"running"}"#,
        ),
    ]);
    let started_json = run_with_args_and_env(
        [
            "spark",
            "mission",
            "create",
            "--json",
            r#"{"fields":{"title":"Via JSON"}}"#,
            "--start",
            "--base-url",
            &base,
        ],
        &env,
    );
    assert_eq!(started_json.exit_code, 0, "{}", started_json.stderr);
    assert_eq!(
        serde_json::from_str::<Value>(&started_json.stdout).expect("started json")["id"],
        "mission-99"
    );
    let _ = requests
        .recv_timeout(Duration::from_secs(2))
        .expect("create");
    let start_req = requests
        .recv_timeout(Duration::from_secs(2))
        .expect("start");
    assert_eq!(
        start_req.path,
        "/workspace/api/missions/mission-99/start?project_path=%2Frepo%2Fproject"
    );

    // Partial failure: create succeeds, start fails -> error names created mission ID.
    let (base, _) = serve_sequence(vec![
        HttpResponse::json(
            200,
            r#"{"id":"mission-partial-7","project_path":"/repo/project","status":"draft"}"#,
        ),
        HttpResponse::json(409, r#"{"detail":"Mission cannot start right now"}"#),
    ]);
    let partial = run_with_args_and_env(
        [
            "spark",
            "mission",
            "create",
            "--title",
            "Ship v2",
            "--start",
            "--base-url",
            &base,
        ],
        &env,
    );
    assert_eq!(partial.exit_code, 1, "{partial:?}");
    let err = stderr_json(&partial);
    assert_eq!(err["status_code"], 409);
    let message = err["error"].as_str().expect("error text");
    assert!(message.contains("mission-partial-7"), "{message}");
    assert!(
        message.contains("Mission cannot start right now"),
        "{message}"
    );
    assert!(
        message.contains("spark mission start mission-partial-7"),
        "{message}"
    );
}

#[test]
fn remote_mission_start_failure_keeps_the_created_id_and_destination() {
    let (base, requests) = serve_sequence(vec![
        HttpResponse::json(
            200,
            r#"{"links":[{"environment_id":"env-b","label":"Desk"}]}"#,
        ),
        HttpResponse::json(
            200,
            r#"{"id":"mission-42","project_path":"/repo b","status":"draft"}"#,
        ),
        HttpResponse::json(503, r#"{"detail":"Could not confirm acceptance"}"#),
    ]);
    let env = BTreeMap::from([
        ("SPARK_PROJECT_PATH".into(), "/local".into()),
        ("SPARK_CONVERSATION_HANDLE".into(), "amber-fox".into()),
    ]);
    let output = run_with_args_and_env(
        [
            "spark",
            "--base-url",
            &base,
            "mission",
            "create",
            "--title",
            "Check",
            "--start",
            "--environment",
            "Desk",
            "--project",
            "/repo b",
        ],
        &env,
    );
    assert_ne!(output.exit_code, 0);
    let err = stderr_json(&output);
    let message = err["error"].as_str().unwrap();
    assert!(
        message.contains(r#"spark mission get mission-42 --environment env-b --project "/repo b""#),
        "{message}"
    );
    for (method,path) in [
        ("GET", "/workspace/api/environments/links"),
        ("POST", "/workspace/api/environments/links/env-b/missions?conversation_handle=amber-fox&project_path=%2Frepo%20b"),
        ("POST", "/workspace/api/environments/links/env-b/missions/mission-42/start?project_path=%2Frepo%20b")
    ] {
        let request = requests.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(request.method,method);
        assert_eq!(request.path,path);
    }
}

#[test]
fn local_and_remote_run_input_parsing_merging_stdin_and_collisions() {
    let env = BTreeMap::from([(
        "SPARK_API_BASE_URL".to_string(),
        "http://127.0.0.1:8010".to_string(),
    )]);

    // Repeatable `--input`, splitting on first `=`, merged with `--context`, plus stdin `-`.
    let plan = request_plan_with_args_env_and_stdin(
        [
            "spark",
            "run",
            "start",
            "--project",
            "/tmp/project",
            "--flow",
            "software-development/focused-change",
            "--summary",
            "Fix bug",
            "--context",
            r#"{"context.request.constraints":["No breaking changes"]}"#,
            "--input",
            "context.request.objective=-",
            "--input",
            "context.request.validation_command=FOO=1 cargo test",
        ],
        &env,
        "Fix login timeout\n",
    )
    .expect("run start with --input");
    assert_eq!(
        plan.body.expect("body")["launch_context"],
        serde_json::json!({
            "context.request.constraints": ["No breaking changes"],
            "context.request.objective": "Fix login timeout",
            "context.request.validation_command": "FOO=1 cargo test",
        })
    );

    // Remote run start supports `--input` and merges with `--context`.
    let remote_plan = request_plan_with_args_env_and_stdin(
        [
            "spark",
            "run",
            "start",
            "--environment",
            "env-1",
            "--project",
            "/remote/repo",
            "--flow",
            "software-development/focused-change",
            "--summary",
            "Remote fix",
            "--context",
            r#"{"context.request.validation_command":"cargo test"}"#,
            "--input",
            "context.request.objective=-",
        ],
        &env,
        "Fix remote bug\n",
    )
    .expect("remote flow with --input");
    assert_eq!(
        remote_plan.body.expect("body")["launch_context"],
        serde_json::json!({
            "context.request.objective": "Fix remote bug",
            "context.request.validation_command": "cargo test",
        })
    );

    // Usage errors: missing `=`, blank key, duplicate in `--input`, collision with `--context`,
    // and multiple stdin readers.
    for (extra, stdin_text, expected_needle) in [
        (
            vec!["--input", "context.request.objective"],
            "",
            "expected KEY=VALUE",
        ),
        (
            vec!["--input", "  =value"],
            "",
            "key before '=' must not be empty",
        ),
        (
            vec!["--input", "context.a=1", "--input", "context.a=2"],
            "",
            "Duplicate launch input key 'context.a'",
        ),
        (
            vec![
                "--context",
                r#"{"context.a":"1"}"#,
                "--input",
                "context.a=2",
            ],
            "",
            "Duplicate launch input key 'context.a'",
        ),
        (
            vec!["--goal", "-", "--input", "context.a=-"],
            "hello",
            "both read stdin (-)",
        ),
        (
            vec!["--context", "-", "--input", "context.a=-"],
            "{}",
            "both read stdin (-)",
        ),
        (
            vec!["--input", "context.a=-", "--input", "context.b=-"],
            "hello",
            "both read stdin (-)",
        ),
    ] {
        let args = [
            "spark",
            "run",
            "start",
            "--project",
            "/tmp/project",
            "--flow",
            "test",
            "--summary",
            "Launch",
        ]
        .into_iter()
        .chain(extra);
        let output = run_with_args_env_and_stdin(args, &env, stdin_text);
        assert_eq!(output.exit_code, 2, "{expected_needle}: {output:?}");
        let message = stderr_json(&output)["error"]
            .as_str()
            .expect("error message")
            .to_string();
        assert!(
            message.contains(expected_needle),
            "expected {expected_needle:?} in {message:?}"
        );
    }
}

#[test]
fn run_steer_transcript_result_and_checkpoint_default_to_spark_run_id() {
    let env = BTreeMap::from([
        (
            "SPARK_API_BASE_URL".to_string(),
            "http://127.0.0.1:9".to_string(),
        ),
        (
            spark_common::project::RUN_ID_ENV.to_string(),
            "run-env".to_string(),
        ),
    ]);
    let plan = |args: &[&str], env: &BTreeMap<String, String>| {
        request_plan_with_args_env_and_stdin([&["spark", "run"], args].concat(), env, "")
    };
    let steer = plan(
        &[
            "steer",
            "--message",
            "-stop now",
            "--node",
            "impl",
            "--target-run",
            "run-child",
        ],
        &env,
    )
    .unwrap();
    assert_eq!(
        (steer.method, steer.path.as_str()),
        (HttpMethod::Post, "/attractor/pipelines/run-env/steer")
    );
    assert_eq!(steer.view, View::RunSteer);
    assert_eq!(
        steer.body,
        Some(serde_json::json!({
            "message": "-stop now",
            "target_node_id": "impl",
            "target_run_id": "run-child"
        }))
    );
    // Rejected steer exits nonzero while printing the full JSON response.
    let (base, _) = serve_once(HttpResponse::json(
        200,
        serde_json::json!({
            "status": "rejected",
            "delivery_mode": "none",
            "reason": "no live agent session"
        })
        .to_string(),
    ));
    let rejected = run_with_args_and_env(
        [
            "spark",
            "run",
            "steer",
            "run-1",
            "--message",
            "stop",
            "--base-url",
            &base,
        ],
        &BTreeMap::new(),
    );
    assert_eq!(rejected.exit_code, 1, "{}", rejected.stdout);
    let rejected_json: Value = serde_json::from_str(&rejected.stdout).unwrap();
    assert_eq!(rejected_json["status"], "rejected");
    assert_eq!(rejected_json["reason"], "no live agent session");

    // A synthesized response turn whose first segment has role "system" still renders as assistant.
    let (base, _) = serve_once(HttpResponse::json(
        200,
        serde_json::json!({
            "run_id": "run-1",
            "node_id": "implement",
            "stage_index": 1,
            "attempt": 0,
            "rows": [
                {"kind": "turn", "id": "response", "position": "1", "deleted": false,
                    "payload": {"id": "response", "role": "assistant", "kind": "message", "status": "complete"}},
                {"kind": "segment", "id": "seg-1", "turn_id": "response", "order": "1", "deleted": false,
                    "payload": {
                        "id": "seg-1", "turn_id": "response", "order": 1,
                        "kind": "agent_event", "role": "system", "status": "complete"
                    }},
                {"kind": "segment", "id": "seg-2", "turn_id": "response", "order": "2", "deleted": false,
                    "payload": {
                        "id": "seg-2", "turn_id": "response", "order": 2,
                        "kind": "assistant_message", "role": "assistant", "status": "complete",
                        "content": "Implemented."
                    }}
            ]
        })
        .to_string(),
    ));
    let rendered = run_with_args_and_env(
        [
            "spark",
            "run",
            "transcript",
            "run-1",
            "--node",
            "implement",
            "--stage",
            "1",
            "--attempt",
            "0",
            "--text",
            "--base-url",
            &base,
        ],
        &BTreeMap::new(),
    );
    assert_eq!(rendered.exit_code, 0, "{}", rendered.stderr);
    assert!(
        rendered.stdout.contains("assistant (message):\n"),
        "{}",
        rendered.stdout
    );
    assert!(
        !rendered.stdout.contains("system (message):"),
        "{}",
        rendered.stdout
    );
    let transcript = plan(
        &[
            "transcript",
            "run-1",
            "--node",
            "a/b",
            "--stage",
            "3",
            "--attempt",
            "2",
            "--text",
        ],
        &env,
    )
    .unwrap();
    assert_eq!(
        (transcript.method, transcript.path.as_str()),
        (
            HttpMethod::Get,
            "/attractor/pipelines/run-1/executions/a%2Fb/3-2/transcript"
        )
    );
    assert_eq!(transcript.view, View::RunTranscriptText);
    for (args, path, view) in [
        (&["get"][..], "/attractor/pipelines/run-env", View::Json),
        (
            &["journal", "--limit", "25", "--before", "100"][..],
            "/attractor/pipelines/run-env/journal?limit=25&before_sequence=100",
            View::Json,
        ),
        (
            &["context"][..],
            "/attractor/pipelines/run-env/context",
            View::Json,
        ),
        (
            &["artifacts"][..],
            "/attractor/pipelines/run-env/artifacts",
            View::Json,
        ),
        (
            &["artifacts", "run-1"][..],
            "/attractor/pipelines/run-1/artifacts",
            View::Json,
        ),
        (
            &["artifacts", "run-1", "logs/out.txt"][..],
            "/attractor/pipelines/run-1/artifacts/logs/out.txt",
            View::RawText,
        ),
        (
            &["result"][..],
            "/attractor/pipelines/run-env/result",
            View::Json,
        ),
        (
            &["checkpoint"][..],
            "/attractor/pipelines/run-env/checkpoint",
            View::Json,
        ),
    ] {
        let read = plan(args, &env).unwrap();
        assert_eq!(
            (read.method, read.path.as_str(), read.view),
            (HttpMethod::Get, path, view),
            "{args:?}"
        );
    }

    let no_run = BTreeMap::from([(
        "SPARK_API_BASE_URL".to_string(),
        "http://127.0.0.1:9".to_string(),
    )]);
    for leaf in [
        "get",
        "journal",
        "context",
        "artifacts",
        "steer",
        "transcript",
        "result",
        "checkpoint",
    ] {
        let args: &[&str] = match leaf {
            "steer" => &["steer", "--message", "hi"],
            "transcript" => &[
                "transcript",
                "--node",
                "n",
                "--stage",
                "1",
                "--attempt",
                "1",
            ],
            _ => &[leaf],
        };
        let error = plan(args, &no_run).expect_err("needs a run id");
        assert_eq!(error.exit_code, 2, "{leaf}");
        assert!(
            stderr_json(&error)["error"]
                .as_str()
                .unwrap()
                .contains("SPARK_RUN_ID"),
            "{leaf}: {}",
            error.stderr
        );
    }
    let error = plan(
        &["transcript", "run-1", "--node", "n", "--stage", "1"],
        &env,
    )
    .expect_err("needs an attempt");
    assert_eq!(error.exit_code, 2);

    // --text views
    let (base, _) = serve_sequence(vec![
        HttpResponse::json(
            200,
            serde_json::json!({
                "generation": "gen-1",
                "watermark": "4",
                "conversation_id": "exec-0123456789abcdef0123456789abcdef",
                "project_path": "/Repo/X",
                "run_id": "run-1", "node_id": "implement", "stage_index": 3, "attempt": 1,
                "rows": [
                    {"kind": "conversation", "conversation_id": "exec-0123456789abcdef0123456789abcdef",
                        "id": "exec-0123456789abcdef0123456789abcdef", "revision": "1", "deleted": false,
                        "payload": {"scope": "run_node", "project_path": "/Repo/X", "handle": null, "title": ""}},
                    {"kind": "turn", "conversation_id": "exec-0123456789abcdef0123456789abcdef",
                        "id": "prompt", "revision": "1", "deleted": false, "position": "0",
                        "payload": {"id": "prompt", "role": "user", "kind": "message", "content": "Run the tests.", "status": "complete"}},
                    {"kind": "turn", "conversation_id": "exec-0123456789abcdef0123456789abcdef",
                        "id": "response", "revision": "4", "deleted": false, "position": "1",
                        "payload": {"id": "response", "role": "assistant", "kind": "message", "content": "Tests pass.", "status": "complete"}},
                    {"kind": "segment", "conversation_id": "exec-0123456789abcdef0123456789abcdef",
                        "id": "segment-tool-call-1", "turn_id": "response", "order": "0", "revision": "3", "deleted": false,
                        "payload": {"id": "segment-tool-call-1", "turn_id": "response", "order": 0, "kind": "tool_call",
                        "role": "assistant", "status": "complete",
                        "tool_call": {"id": "call-1", "kind": "command_execution", "status": "completed", "command": "cargo test", "output": "ok"}}},
                    {"kind": "segment", "conversation_id": "exec-0123456789abcdef0123456789abcdef",
                        "id": "segment-assistant-a-final-response", "turn_id": "response", "order": "1", "revision": "4", "deleted": false,
                        "payload": {"id": "segment-assistant-a-final-response", "turn_id": "response", "order": 1, "kind": "assistant_message",
                        "role": "assistant", "status": "complete", "content": "Tests pass."}}
                ]
            })
            .to_string(),
        ),
        HttpResponse::json(
            200,
            r##"{"run_id":"run-1","status":"failed","state":"ready","error":"node failed","body_markdown":"# Summary\nIt broke."}"##,
        ),
    ]);
    let output = run_with_args_and_env(
        [
            "spark",
            "run",
            "transcript",
            "run-1",
            "--node",
            "implement",
            "--stage",
            "3",
            "--attempt",
            "1",
            "--text",
            "--base-url",
            &base,
        ],
        &env,
    );
    assert_eq!(output.exit_code, 0, "{}", output.stderr);
    assert_eq!(
        output.stdout,
        "Run run-1 node implement (stage 3, attempt 1)\n\n\
         [#0] user (message):\nRun the tests.\n\n\
         [#1] assistant (message):\n  [command: $ cargo test (completed)]\n    output: ok\nTests pass.\n"
    );
    let output = run_with_args_and_env(
        [
            "spark",
            "run",
            "result",
            "run-1",
            "--text",
            "--base-url",
            &base,
        ],
        &env,
    );
    assert_eq!(output.exit_code, 0, "{}", output.stderr);
    assert_eq!(
        output.stdout,
        "Run run-1: failed (result ready)\n[error: node failed]\n\n# Summary\nIt broke.\n"
    );
}

#[test]
fn conversation_commands_plan_their_requests_and_defaults() {
    let env = BTreeMap::from([
        (
            "SPARK_API_BASE_URL".to_string(),
            "http://127.0.0.1:9".to_string(),
        ),
        (
            spark_common::project::PROJECT_PATH_ENV.to_string(),
            "/Repo/X".to_string(),
        ),
        (
            spark_common::project::CONVERSATION_HANDLE_ENV.to_string(),
            "amber-owl".to_string(),
        ),
    ]);
    let plan = |args: &[&str], env: &BTreeMap<String, String>| {
        request_plan_with_args_env_and_stdin([&["spark", "conversation"], args].concat(), env, "")
    };

    let no_handle_in_project = BTreeMap::from([
        (
            "SPARK_API_BASE_URL".to_string(),
            "http://127.0.0.1:9".to_string(),
        ),
        (
            spark_common::project::PROJECT_PATH_ENV.to_string(),
            "/Repo/X".to_string(),
        ),
    ]);

    // Inside a session (SPARK_CONVERSATION_HANDLE set), `create --message`
    // defaults `--from` to the session handle and routes to POST /conversations.
    let peer_create = plan(
        &[
            "create",
            "--message",
            "Hi",
            "--provider",
            "Codex",
            "--model",
            "m",
            "--effort",
            "high",
            "--mode",
            "plan",
        ],
        &env,
    )
    .unwrap();
    assert_eq!(peer_create.method, HttpMethod::Post);
    assert_eq!(peer_create.path, "/workspace/api/conversations");
    assert_eq!(
        peer_create.body,
        Some(serde_json::json!({
            "message": "Hi",
            "from_conversation_handle": "amber-owl",
            "project_path": "/Repo/X",
            "provider": "codex",
            "model": "m",
            "reasoning_effort": "high",
            "chat_mode": "plan",
        }))
    );

    // Explicit `--from` works outside a session and overrides ambient env.
    let explicit_peer = plan(
        &["create", "--message", "Hi", "--from", "calm-fox"],
        &no_handle_in_project,
    )
    .unwrap();
    assert_eq!(explicit_peer.method, HttpMethod::Post);
    assert_eq!(explicit_peer.path, "/workspace/api/conversations");
    assert_eq!(
        explicit_peer.body,
        Some(serde_json::json!({
            "message": "Hi",
            "from_conversation_handle": "calm-fox",
            "project_path": "/Repo/X",
        }))
    );

    // Omitting `--message` creates an idle conversation even with ambient SPARK_CONVERSATION_HANDLE.
    let idle_create = plan(
        &[
            "create",
            "--provider",
            "Codex",
            "--model",
            "m",
            "--effort",
            "high",
            "--mode",
            "plan",
        ],
        &env,
    )
    .unwrap();
    assert_eq!(idle_create.method, HttpMethod::Post);
    assert_eq!(idle_create.path, "/workspace/api/conversations");
    assert_eq!(
        idle_create.body,
        Some(serde_json::json!({
            "project_path": "/Repo/X",
            "provider": "codex",
            "model": "m",
            "reasoning_effort": "high",
            "chat_mode": "plan",
        }))
    );

    // `--message -` reads from stdin and rejects empty/whitespace-only stdin.
    let stdin_create = request_plan_with_args_env_and_stdin(
        ["spark", "conversation", "create", "--message", "-"],
        &env,
        "First line\nSecond line\n",
    )
    .unwrap();
    assert_eq!(stdin_create.path, "/workspace/api/conversations");
    assert_eq!(
        stdin_create.body,
        Some(serde_json::json!({
            "project_path": "/Repo/X",
            "message": "First line\nSecond line",
            "from_conversation_handle": "amber-owl",
        }))
    );
    for blank in ["", " \n\t "] {
        let err = request_plan_with_args_env_and_stdin(
            ["spark", "conversation", "create", "--message", "-"],
            &env,
            blank,
        )
        .expect_err("blank stdin must fail");
        assert_eq!(err.exit_code, 2, "{blank:?}: {}", err.stderr);
        assert!(
            stderr_json(&err)["error"]
                .as_str()
                .unwrap()
                .contains("--message from stdin"),
            "{}",
            err.stderr
        );
    }

    // Outside a session (or with `--detached`), `create --message` keeps the
    // human turn path `/workspace/api/conversations/{id}/turns`.
    let create = plan(
        &[
            "create",
            "--message",
            "Hi",
            "--provider",
            "Codex",
            "--model",
            "m",
            "--effort",
            "high",
            "--mode",
            "plan",
        ],
        &no_handle_in_project,
    )
    .unwrap();
    assert_eq!(create.method, HttpMethod::Post);
    let id = create
        .path
        .strip_prefix("/workspace/api/conversations/conversation-repo-x-")
        .and_then(|rest| rest.strip_suffix("/turns"))
        .unwrap_or_else(|| panic!("{}", create.path));
    assert!(
        id.len() == 32 && id.chars().all(|ch| ch.is_ascii_hexdigit()),
        "{id}"
    );
    assert_eq!(
        create.body,
        Some(serde_json::json!({
            "message": "Hi", "project_path": "/Repo/X", "provider": "codex", "model": "m",
            "reasoning_effort": "high", "chat_mode": "plan",
        }))
    );
    let detached = plan(&["create", "--detached", "--message", "Hi"], &env).unwrap();
    assert!(
        detached.path.ends_with("/turns"),
        "detached create must use /turns: {}",
        detached.path
    );
    assert_eq!(
        detached.body,
        Some(serde_json::json!({
            "message": "Hi",
            "project_path": "/Repo/X",
        }))
    );
    let aliased_create = plan(
        &["create", "--message", "Hi", "--reasoning-effort", "medium"],
        &no_handle_in_project,
    )
    .unwrap();
    assert_eq!(
        aliased_create.body,
        Some(serde_json::json!({
            "message": "Hi",
            "project_path": "/Repo/X",
            "reasoning_effort": "medium",
        }))
    );
    let other = plan(&["create", "--message", "Hi"], &no_handle_in_project).unwrap();
    assert_ne!(
        other.path, create.path,
        "each create names a new conversation"
    );

    // settings reads by handle, defaulting to SPARK_CONVERSATION_HANDLE, and
    // updates through the handle's conversation.
    let shown = plan(&["settings"], &env).unwrap();
    assert_eq!(
        (shown.method, shown.path.as_str(), shown.body),
        (
            HttpMethod::Get,
            "/workspace/api/conversations/by-handle/amber-owl",
            None
        )
    );
    assert_eq!(shown.view, View::Conversation(ConversationAction::Settings));
    let update = plan(
        &[
            "settings",
            "calm-fox",
            "--model",
            "m2",
            "--mode",
            "chat",
            "--reasoning-effort",
            "low",
        ],
        &env,
    )
    .unwrap();
    assert_eq!(
        (update.method, update.path.as_str()),
        (
            HttpMethod::Put,
            "/workspace/api/conversations/by-handle/calm-fox"
        )
    );
    assert_eq!(
        update.view,
        View::Conversation(ConversationAction::Settings)
    );
    assert_eq!(
        update.body,
        Some(serde_json::json!({
            "model": "m2",
            "chat_mode": "chat",
            "reasoning_effort": "low",
        }))
    );
    let empty_patch = plan(&["settings", "amber-owl", "--json", "{}"], &env).unwrap_err();
    assert_eq!(empty_patch.exit_code, 2, "{}", empty_patch.stderr);

    for (args, method, action) in [
        (
            &["interrupt", "h"][..],
            HttpMethod::Post,
            ConversationAction::Interrupt,
        ),
        (
            &["retry", "h", "--turn", "t-9"],
            HttpMethod::Post,
            ConversationAction::Retry {
                turn_id: Some("t-9".to_string()),
            },
        ),
        (
            &["delete", "h"],
            HttpMethod::Delete,
            ConversationAction::Delete,
        ),
        (
            &["answer", "h", "--text", "-later"],
            HttpMethod::Post,
            ConversationAction::Answer {
                request_id: None,
                value: Some("-later".to_string()),
            },
        ),
    ] {
        let planned = plan(args, &env).unwrap();
        assert_eq!(planned.method, method, "{args:?}");
        assert_eq!(
            planned.path, "/workspace/api/conversations/by-handle/h",
            "{args:?}"
        );
        assert_eq!(planned.view, View::Conversation(action), "{args:?}");
    }

    let no_handle = BTreeMap::from([(
        "SPARK_API_BASE_URL".to_string(),
        "http://127.0.0.1:9".to_string(),
    )]);
    let error = plan(&["settings"], &no_handle).expect_err("needs a handle");
    assert!(stderr_json(&error)["error"]
        .as_str()
        .unwrap()
        .contains("SPARK_CONVERSATION_HANDLE"));
    for args in [
        &["interrupt"][..],
        &["delete"],
        &["create", "--from", "amber-owl"],
        &[
            "create",
            "--from",
            "amber-owl",
            "--detached",
            "--message",
            "Hi",
        ],
        &["answer", "h"],
        &["answer", "h", "--option", "a", "--text", "b"],
        &["settings", "h", "--json", "{}", "--model", "m"],
        &["create", "--message", "Hi", "--mode", "loud"],
    ] {
        let error = plan(args, &env).expect_err("usage error");
        assert_eq!(error.exit_code, 2, "{args:?}: {}", error.stderr);
    }
}

/// A by-handle read page for conversation `c/1` in `/repo`.
fn conversation_page(rows: Vec<Value>) -> HttpResponse {
    let mut all = vec![serde_json::json!({
        "kind": "conversation", "id": "c/1", "deleted": false,
        "payload": {"handle": "amber-owl", "project_path": "/repo",
            "settings": {"models": {"revision": "7"}}}
    })];
    all.extend(rows);
    HttpResponse::json(200, serde_json::json!({ "rows": all }).to_string())
}

fn turn_row(id: &str, position: &str, status: &str) -> Value {
    serde_json::json!({
        "kind": "turn", "id": id, "position": position, "deleted": false,
        "payload": {"id": id, "role": "assistant", "status": status}
    })
}

fn request_row(request_id: &str, status: &str, questions: &[&str]) -> Value {
    serde_json::json!({
        "kind": "segment", "id": format!("seg-{request_id}"), "turn_id": "t-1", "deleted": false,
        "payload": {"kind": "request_user_input", "request_user_input": {
            "request_id": request_id, "status": status,
            "questions": questions.iter().map(|id| serde_json::json!({"id": id})).collect::<Vec<_>>(),
        }}
    })
}

#[test]
fn conversation_commands_resolve_the_handle_then_act_on_its_conversation() {
    let env = BTreeMap::new();
    let run = |args: &[&str], responses: Vec<HttpResponse>| {
        let count = responses.len();
        let (base, requests) = serve_sequence(responses);
        let output = run_with_args_and_env(
            [&["spark", "conversation"], args, &["--base-url", &base]].concat(),
            &env,
        );
        let requests = (0..count)
            .filter_map(|_| requests.recv_timeout(Duration::from_secs(2)).ok())
            .map(|request| {
                let body = serde_json::from_str::<Value>(&request.body).unwrap_or(Value::Null);
                (request.method, request.path, body)
            })
            .collect::<Vec<_>>();
        (output, requests)
    };
    let acked = || HttpResponse::json(200, r#"{"ok":true}"#);
    let read = (
        "GET".to_string(),
        "/workspace/api/conversations/by-handle/amber-owl".to_string(),
        Value::Null,
    );

    // retry defaults to the latest failed assistant turn.
    let (output, requests) = run(
        &["retry", "amber-owl"],
        vec![
            conversation_page(vec![
                turn_row("t-1", "1", "failed"),
                turn_row("t-3", "3", "failed"),
                turn_row("t-4", "4", "complete"),
            ]),
            acked(),
        ],
    );
    assert_eq!(output.exit_code, 0, "{}", output.stderr);
    assert_eq!(
        requests,
        [
            read.clone(),
            (
                "POST".to_string(),
                "/workspace/api/conversations/c%2F1/turns/t-3/retry".to_string(),
                serde_json::json!({"project_path": "/repo"}),
            )
        ]
    );

    // retry reads older pages until one has a failed turn; --turn reads one.
    let (output, requests) = run(
        &["retry", "amber-owl"],
        vec![
            HttpResponse::json(
                200,
                serde_json::json!({"rows": [
                    {"kind": "conversation", "id": "c/1", "deleted": false,
                        "payload": {"handle": "amber-owl", "project_path": "/repo"}},
                    turn_row("t-9", "9", "complete")
                ], "older_cursor": "cur/1"})
                .to_string(),
            ),
            conversation_page(vec![
                turn_row("t-2", "2", "failed"),
                turn_row("t-5", "5", "failed"),
            ]),
            acked(),
        ],
    );
    assert_eq!(output.exit_code, 0, "{}", output.stderr);
    assert_eq!(
        requests,
        [
            read.clone(),
            (
                "GET".to_string(),
                "/workspace/api/conversations/by-handle/amber-owl?before=cur%2F1".to_string(),
                Value::Null,
            ),
            (
                "POST".to_string(),
                "/workspace/api/conversations/c%2F1/turns/t-5/retry".to_string(),
                serde_json::json!({"project_path": "/repo"}),
            )
        ]
    );
    let (output, requests) = run(
        &["retry", "amber-owl", "--turn", "t-1"],
        vec![conversation_page(vec![]), acked()],
    );
    assert_eq!(output.exit_code, 0, "{}", output.stderr);
    assert_eq!(
        requests[1].1,
        "/workspace/api/conversations/c%2F1/turns/t-1/retry"
    );

    // settings without changes prints them with the chat mode, from one read.
    let (output, requests) = run(
        &["settings", "amber-owl"],
        vec![HttpResponse::json(
            200,
            serde_json::json!({"rows": [{"kind": "conversation", "id": "c/1", "deleted": false,
                "payload": {"handle": "amber-owl", "project_path": "/repo",
                    "metadata": {"chat_mode": "plan"},
                    "settings": {"models": {"revision": "7"}},
                    "effective": {"model": "m"}}}]})
            .to_string(),
        )],
    );
    assert_eq!(output.exit_code, 0, "{}", output.stderr);
    assert_eq!(requests, [read.clone()]);
    assert_eq!(
        serde_json::from_str::<Value>(&output.stdout).unwrap(),
        serde_json::json!({
            "conversation_id": "c/1", "handle": "amber-owl", "project_path": "/repo",
            "chat_mode": "plan", "settings": {"models": {"revision": "7"}},
            "effective": {"model": "m"},
        })
    );

    // interrupt, delete and settings send the conversation's id and project.
    for (args, method, path, body) in [
        (
            &["interrupt", "amber-owl"][..],
            "POST",
            "/workspace/api/conversations/c%2F1/interrupt",
            serde_json::json!({"project_path": "/repo"}),
        ),
        (
            &["delete", "amber-owl"],
            "DELETE",
            "/workspace/api/conversations/c%2F1?project_path=%2Frepo",
            Value::Null,
        ),
        (
            &["settings", "amber-owl", "--effort", "low"],
            "PUT",
            "/workspace/api/conversations/c%2F1/settings",
            serde_json::json!({"project_path": "/repo", "reasoning_effort": "low", "expected_revision": "7"}),
        ),
        (
            &[
                "settings",
                "amber-owl",
                "--json",
                r#"{"expected_revision":"6","model":"m"}"#,
            ],
            "PUT",
            "/workspace/api/conversations/c%2F1/settings",
            serde_json::json!({"project_path": "/repo", "model": "m", "expected_revision": "6"}),
        ),
    ] {
        let (output, requests) = run(args, vec![conversation_page(vec![]), acked()]);
        assert_eq!(output.exit_code, 0, "{args:?}: {}", output.stderr);
        assert_eq!(output.stdout, "{\n  \"ok\": true\n}\n", "{args:?}");
        assert_eq!(
            requests,
            [read.clone(), (method.to_string(), path.to_string(), body)],
            "{args:?}"
        );
    }

    // answer picks the only pending request and its only question.
    let (output, requests) = run(
        &["answer", "amber-owl", "--option", "Approve"],
        vec![
            conversation_page(vec![
                request_row("r-0", "answered", &["q0"]),
                request_row("r-1", "pending", &["q1"]),
            ]),
            acked(),
        ],
    );
    assert_eq!(output.exit_code, 0, "{}", output.stderr);
    assert_eq!(
        requests[1],
        (
            "POST".to_string(),
            "/workspace/api/conversations/c%2F1/request-user-input/r-1/answer".to_string(),
            serde_json::json!({"project_path": "/repo", "answers": {"q1": "Approve"}}),
        )
    );
    // Answers look back through older pages: --request until it is found,
    // else until the only pending request is established.
    let paged = |rows: Vec<Value>| {
        let mut all = vec![
            serde_json::json!({"kind": "conversation", "id": "c/1", "deleted": false,
            "payload": {"handle": "amber-owl", "project_path": "/repo"}}),
        ];
        all.extend(rows);
        HttpResponse::json(
            200,
            serde_json::json!({"rows": all, "older_cursor": "cur-1"}).to_string(),
        )
    };
    let older = (
        "GET".to_string(),
        "/workspace/api/conversations/by-handle/amber-owl?before=cur-1".to_string(),
        Value::Null,
    );
    let (output, requests) = run(
        &["answer", "amber-owl", "--request", "r-old", "--text", "yes"],
        vec![
            paged(vec![request_row("r-new", "pending", &["q9"])]),
            conversation_page(vec![request_row("r-old", "pending", &["q1"])]),
            acked(),
        ],
    );
    assert_eq!(output.exit_code, 0, "{}", output.stderr);
    assert_eq!(
        requests,
        [
            read.clone(),
            older.clone(),
            (
                "POST".to_string(),
                "/workspace/api/conversations/c%2F1/request-user-input/r-old/answer".to_string(),
                serde_json::json!({"project_path": "/repo", "answers": {"q1": "yes"}}),
            )
        ]
    );
    // When --request and --answers are both supplied, no backward page walk is needed.
    let (output, requests) = run(
        &[
            "answer",
            "amber-owl",
            "--request",
            "r-old",
            "--answers",
            r#"{"q1":"yes"}"#,
        ],
        vec![paged(vec![]), acked()],
    );
    assert_eq!(output.exit_code, 0, "{}", output.stderr);
    assert_eq!(
        requests,
        [
            read.clone(),
            (
                "POST".to_string(),
                "/workspace/api/conversations/c%2F1/request-user-input/r-old/answer".to_string(),
                serde_json::json!({"project_path": "/repo", "answers": {"q1": "yes"}}),
            )
        ]
    );
    // Active pending requests are pinned on page 1, so a sole pending request there stops after 1 GET.
    let (output, requests) = run(
        &["answer", "amber-owl", "--option", "Approve"],
        vec![paged(vec![request_row("r-1", "pending", &["q1"])]), acked()],
    );
    assert_eq!(output.exit_code, 0, "{}", output.stderr);
    assert_eq!(
        requests,
        [
            read.clone(),
            (
                "POST".to_string(),
                "/workspace/api/conversations/c%2F1/request-user-input/r-1/answer".to_string(),
                serde_json::json!({"project_path": "/repo", "answers": {"q1": "Approve"}}),
            )
        ]
    );
    // When page 1 has no pending request, answer walks back until one appears (and deduplicates pinned repeats).
    let (output, requests) = run(
        &["answer", "amber-owl", "--text", "yes"],
        vec![
            paged(vec![request_row("r-0", "answered", &["q0"])]),
            conversation_page(vec![
                request_row("r-1", "pending", &["q1"]),
                request_row("r-1", "pending", &["q1"]),
            ]),
            acked(),
        ],
    );
    assert_eq!(output.exit_code, 0, "{}", output.stderr);
    assert_eq!(
        requests,
        [
            read.clone(),
            older.clone(),
            (
                "POST".to_string(),
                "/workspace/api/conversations/c%2F1/request-user-input/r-1/answer".to_string(),
                serde_json::json!({"project_path": "/repo", "answers": {"q1": "yes"}}),
            )
        ]
    );
    // Using --text/--option against a form request points the caller to --form instead of `--answers '{}'`.
    let form_row = serde_json::json!({
        "kind": "segment",
        "id": "seg-form-1",
        "turn_id": "t-1",
        "order": "1",
        "deleted": false,
        "payload": {
            "kind": "request_user_input",
            "status": "complete",
            "request_user_input": {
                "request_id": "r-form",
                "status": "pending",
                "questions": [],
                "form": {"schema": {"type": "object"}}
            }
        }
    });
    let (output, requests) = run(
        &["answer", "amber-owl", "--text", "yes"],
        vec![conversation_page(vec![form_row])],
    );
    assert_eq!(output.exit_code, 1, "{}", output.stdout);
    assert_eq!(requests, [read.clone()]);
    assert!(
        output
            .stderr
            .contains("Request r-form is a form; answer it with --form"),
        "{}",
        output.stderr
    );

    // Ambiguity and absence fail after the read, sending nothing more.
    for (args, rows, expected) in [
        (
            &["retry", "amber-owl"][..],
            vec![turn_row("t-1", "1", "complete")],
            "has no failed turn to retry",
        ),
        (
            &["answer", "amber-owl", "--text", "x"],
            vec![request_row("r-0", "answered", &["q0"])],
            "has no pending request",
        ),
        (
            &["answer", "amber-owl", "--request", "r-9", "--text", "x"],
            vec![request_row("r-1", "pending", &["q1"])],
            "has no request r-9",
        ),
        (
            &["answer", "amber-owl", "--text", "x"],
            vec![
                request_row("r-1", "pending", &["q1"]),
                request_row("r-2", "pending", &["q2"]),
            ],
            "2 pending requests (r-1, r-2); pass --request",
        ),
        (
            &["answer", "amber-owl", "--text", "x"],
            vec![request_row("r-1", "pending", &["q1", "q2"])],
            r#"asks 2 questions (q1, q2); answer every one with --answers '{"q1":"...","q2":"..."}'."#,
        ),
    ] {
        let (output, requests) = run(args, vec![conversation_page(rows)]);
        assert_eq!(output.exit_code, 1, "{args:?}");
        assert!(
            stderr_json(&output)["error"]
                .as_str()
                .unwrap()
                .contains(expected),
            "{args:?}: {}",
            output.stderr
        );
        assert_eq!(requests, [read.clone()], "{args:?}");
    }

    // An unknown handle is the read's 404.
    let (output, requests) = run(
        &["interrupt", "amber-owl"],
        vec![HttpResponse::json(
            404,
            r#"{"detail":"Unknown conversation handle: amber-owl"}"#,
        )],
    );
    assert_eq!(output.exit_code, 3, "{}", output.stderr);
    assert_eq!(requests.len(), 1);
}

#[test]
fn conversation_read_text_shows_tools_subagents_reasoning_and_user_input() {
    let segment = |id: &str, order: &str, payload: Value| serde_json::json!({"kind": "segment", "id": id, "turn_id": "t-1", "order": order, "deleted": false, "payload": payload});
    let diff = "--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1 +1,2 @@\n+one\n+two\n-three\n";
    let (base, _) = serve_once(HttpResponse::json(
        200,
        serde_json::json!({"rows": [
            {"kind": "conversation", "id": "c-1", "deleted": false, "payload": {"handle": "amber-owl"}},
            {"kind": "turn", "id": "t-1", "position": "1", "deleted": false,
                "payload": {"id": "t-1", "role": "assistant", "status": "complete"}},
            segment("s-1", "1", serde_json::json!({"kind": "reasoning", "status": "complete",
                "content": "Thinking about\n\nthe plan"})),
            segment("s-2", "2", serde_json::json!({"kind": "tool_call", "status": "complete", "tool_call": {
                "id": "call-cmd", "kind": "command_execution", "status": "failed", "title": "Run",
                "command": "cargo test -p x", "output": "error: \u{1b}[31mboom\u{1b}]0;pwned\u{7}", "output_truncated": true}})),
            segment("s-3", "3", serde_json::json!({"kind": "tool_call", "tool_call": {
                "id": "call-edit", "kind": "file_change", "status": "completed",
                "file_paths": ["src/a.rs", "src/b.rs"],
                "file_changes": [
                    {"path": "src/a.rs", "kind": "update", "diff": diff},
                    {"path": "src/b.rs", "kind": "add", "diff": "+x\n"}
                ]}})),
            segment("s-4", "4", serde_json::json!({"kind": "tool_call", "tool_call": {
                "id": "call-agent", "kind": "subagent", "status": "running", "title": "Find callers",
                "subagent_type": "Explore", "prompt": "Look for callers\nof foo", "tool_uses": 4,
                "model": "small", "summary": "Found 3 callers", "output": "foo is called from a.rs, b.rs and c.rs",
                "file_paths": []}})),
            segment("s-5", "5", serde_json::json!({"kind": "tool_call", "parent_call_id": "call-agent",
                "tool_call": {"id": "call-rg", "kind": "command_execution", "status": "completed",
                "command": "rg foo", "file_paths": [], "parent_call_id": "call-agent"}})),
            segment("s-6", "6", serde_json::json!({"kind": "assistant_message", "parent_call_id": "call-agent",
                "content": "Sub-agent says hi\nSecond line past 120 chars: aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"})),
            segment("s-7", "7", serde_json::json!({"kind": "request_user_input", "status": "complete",
                "request_user_input": {"request_id": "r-1", "status": "answered",
                    "questions": [
                        {"id": "q1", "header": "Branch", "question": "Which branch?",
                            "options": [{"label": "main"}, {"label": "dev"}], "allow_other": true},
                        {"id": "q2", "header": "Token", "question": "Token?", "options": [], "is_secret": true}
                    ],
                    "answers": {"q1": "dev", "q2": "s3cret"}}})),
            segment("s-8", "8", serde_json::json!({"kind": "tool_call", "tool_call": {
                "id": "call-acp", "kind": "dynamic_tool", "status": "completed", "title": "Edit config",
                "file_paths": ["cfg.toml", "notes.md"],
                "file_changes": [
                    {"path": "cfg.toml", "diff": "@@ -1 +1 @@\n-a = 1\n+a = 2\n"},
                    {"path": "notes.md", "kind": "update", "diff": "+x\n", "truncated": true}
                ]}})),
            segment("s-9", "9", serde_json::json!({"kind": "tool_call", "tool_call": {
                "id": "call-quoted", "kind": "command_execution", "status": "completed",
                "command": "printf '%s\n' 'a  b'\necho done", "file_paths": []}})),
            segment("s-10", "10", serde_json::json!({"kind": "tool_call", "tool_call": {
                "id": "call-signs", "kind": "file_change", "status": "completed",
                "file_paths": ["md.md", "img.png"],
                "file_changes": [{"path": "md.md", "diff": "+++ heading\n--- rule\n-old\n"}]}})),
            segment("s-peer", "11", serde_json::json!({
                "kind": "peer_message",
                "request": {"id": "request-1", "status": "open", "version": 1},
                "status": "complete",
                "content": "Please review the auth diff.\nFocus on refresh expiry.",
                "recipient": {
                    "conversation_id": "conv-reviewer",
                    "conversation_handle": "reviewer",
                    "project_path": "/repo",
                    "conversation_kind": "role",
                    "title": "Code Reviewer",
                    "label": "standing role reviewer",
                    "provider": "anthropic",
                    "model": "claude-sonnet-4-6"
                }
            })),
            segment("s-reference", "12", serde_json::json!({
                "kind":"peer_message","status":"complete","content":"See also the notes.",
                "recipient":{"conversation_handle":"reviewer"},"request_id":"request-1"
            })),
            segment("s-remote", "13", serde_json::json!({
                "kind":"peer_message","status":"complete","content":"Hello",
                "recipient":{"conversation_handle":"amber-fox","environment_id":"env-b"}
            })),
            segment("s-11", "14", serde_json::json!({"kind": "assistant_message", "content": "All done."})),
            {"kind": "turn", "id": "t-2", "position": "2", "deleted": false,
                "payload": {"id": "t-2", "role": "assistant", "status": "failed", "error": "boom"}}
        ]})
        .to_string(),
    ));
    let output = run_with_args_and_env(
        [
            "spark",
            "conversation",
            "read",
            "amber-owl",
            "--text",
            "--base-url",
            &base,
        ],
        &BTreeMap::new(),
    );
    assert_eq!(output.exit_code, 0, "{}", output.stderr);
    // Terminal escapes in provider output print as inert text.
    assert!(!output.stdout.contains(['\u{1b}', '\u{7}']));
    assert_eq!(
        output.stdout,
        "Conversation: amber-owl\n\
         \n\
         [#1] assistant (message):\n\
         \x20 [reasoning: Thinking about the plan]\n\
         \x20 [command: $ cargo test -p x (failed)]\n\
         \x20   output: error: \\u{1b}[31mboom\\u{1b}]0;pwned\\u{7} (truncated)\n\
         \x20 [file_change: 2 files: src/a.rs (update, +2 -1), src/b.rs (add, +1 -0) (completed)]\n\
         \x20 [sub-agent Explore: Find callers (running)]\n\
         \x20   prompt: Look for callers of foo\n\
         \x20   4 tool uses, model small\n\
         \x20   summary: Found 3 callers\n\
         \x20   output: foo is called from a.rs, b.rs and c.rs\n\
         \x20   ↳ Find callers: [command: $ rg foo (completed)]\n\
         \x20   ↳ Find callers: Sub-agent says hi\n\
         \x20     Second line past 120 chars: aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n\
         \x20 [request_user_input: r-1 (answered)]\n\
         \x20   q1: Branch — Which branch? [options: main, dev, other]\n\
         \x20     answer: dev\n\
         \x20   q2: Token — Token?\n\
         \x20     answer: (secret)\n\
         \x20 [tool_call: Edit config (completed)]\n\
         \x20   files: 2 files: cfg.toml (+1 -1), notes.md (update, diff truncated)\n\
         \x20 [command: $ printf '%s\\n' 'a  b'\\necho done (completed)]\n\
         \x20 [file_change: 2 files: md.md (+1 -2), img.png (completed)]\n\
         \x20 [peer_message: sent to Code Reviewer (reviewer, role, anthropic/claude-sonnet-4-6, request-1 open)]\n\
         \x20   Please review the auth diff.\n\
         \x20   Focus on refresh expiry.\n\
         \x20 [peer_message: sent to reviewer (about request-1)]\n\
         \x20   See also the notes.\n\
         \x20 [peer_message: sent to amber-fox@env-b]\n\
         \x20   Hello\n\
         All done.\n\
         \n\
         [#2] assistant (message) [failed] (turn t-2):\n\
         \x20 [error: boom]\n"
    );
}

#[test]
fn inbox_trigger_issues_usage_connection_project_and_role_commands_plan_their_requests() {
    let ambient = BTreeMap::from([
        (
            "SPARK_API_BASE_URL".to_string(),
            "http://127.0.0.1:9".to_string(),
        ),
        (
            spark_common::project::PROJECT_PATH_ENV.to_string(),
            "/repo/ambient".to_string(),
        ),
    ]);
    let bare = BTreeMap::from([(
        "SPARK_API_BASE_URL".to_string(),
        "http://127.0.0.1:9".to_string(),
    )]);
    let plan = |args: &[&str], env: &BTreeMap<String, String>| {
        let mut argv = vec!["spark"];
        argv.extend_from_slice(args);
        request_plan_with_args_env_and_stdin(argv, env, "")
    };
    let route = |args: &[&str]| {
        let plan = plan(args, &ambient).unwrap_or_else(|error| panic!("{args:?}: {error:?}"));
        (plan.method, plan.path, plan.body, plan.view)
    };
    let usage_error = |args: &[&str], env: &BTreeMap<String, String>| {
        let output = plan(args, env).expect_err("usage error");
        assert_eq!(output.exit_code, 2, "{args:?}: {}", output.stderr);
        output.stderr
    };

    // The inbox is every project's unless --project names one.
    assert_eq!(
        route(&["inbox"]),
        (
            HttpMethod::Get,
            "/workspace/api/attention".to_string(),
            None,
            View::Inbox {
                project: None,
                text: false
            }
        )
    );
    assert_eq!(
        route(&["inbox", "--project", "/repo/app", "--text"]).3,
        View::Inbox {
            project: Some("/repo/app".to_string()),
            text: true
        }
    );

    assert_eq!(
        route(&["trigger", "issues", "--text"]),
        (
            HttpMethod::Get,
            "/workspace/api/trigger-issues?project_path=%2Frepo%2Fambient".to_string(),
            None,
            View::TriggerIssuesText
        )
    );
    assert_eq!(
        route(&["trigger", "issues", "--all-projects"]).1,
        "/workspace/api/trigger-issues"
    );

    let providers = |names: &[&str], endpoint, text| View::Providers {
        providers: names.iter().map(|name| name.to_string()).collect(),
        endpoint,
        text,
    };
    assert_eq!(
        route(&["usage"]),
        (
            HttpMethod::Get,
            "/workspace/api".to_string(),
            None,
            providers(&["claude", "codex", "antigravity"], "usage", false)
        )
    );
    assert_eq!(
        route(&["usage", "--provider", "codex", "--text"]).3,
        providers(&["codex"], "usage", true)
    );
    assert_eq!(
        route(&["connection"]).3,
        providers(&["claude", "codex"], "connection", false)
    );
    usage_error(&["connection", "--provider", "antigravity"], &ambient);

    assert_eq!(
        route(&["project", "register", "/repo/app"]),
        (
            HttpMethod::Post,
            "/workspace/api/projects/register".to_string(),
            Some(serde_json::json!({"project_path": "/repo/app"})),
            View::Json
        )
    );
    // Deleting and registering never fall back to SPARK_PROJECT_PATH.
    usage_error(&["project", "delete"], &ambient);
    usage_error(&["project", "register"], &ambient);
    // The server judges a path by its own OS's rules, so the CLI passes a
    // Windows server's paths through from a client on any OS.
    for (path, encoded) in [
        (r"C:\Work\app", "C%3A%5CWork%5Capp"),
        ("D:/work/app", "D%3A%2Fwork%2Fapp"),
        (r"\\host\share\app", "%5C%5Chost%5Cshare%5Capp"),
    ] {
        assert_eq!(
            route(&["project", "delete", path]).1,
            format!("/workspace/api/projects?project_path={encoded}")
        );
        assert_eq!(
            route(&["project", "metadata", path]).1,
            format!("/workspace/api/projects/metadata?directory={encoded}")
        );
    }
    assert_eq!(
        route(&["project", "delete", "/repo/a b"]),
        (
            HttpMethod::Delete,
            "/workspace/api/projects?project_path=%2Frepo%2Fa%20b".to_string(),
            None,
            View::Json
        )
    );
    assert_eq!(
        route(&["project", "metadata", "--text"]),
        (
            HttpMethod::Get,
            "/workspace/api/projects/metadata?directory=%2Frepo%2Fambient".to_string(),
            None,
            View::ProjectMetadataText
        )
    );
    assert_eq!(
        route(&["project", "metadata", "/repo/app"]).1,
        "/workspace/api/projects/metadata?directory=%2Frepo%2Fapp"
    );
    assert!(usage_error(&["project", "metadata"], &bare).contains("SPARK_PROJECT_PATH"));
    assert_eq!(
        route(&["project", "state", "/repo/app", "--favorite", "false"]),
        (
            HttpMethod::Patch,
            "/workspace/api/projects/state".to_string(),
            Some(serde_json::json!({"project_path": "/repo/app", "is_favorite": false})),
            View::Json
        )
    );
    usage_error(&["project", "state", "/repo/app"], &ambient);
    usage_error(
        &["project", "state", "/repo/app", "--favorite", "maybe"],
        &ambient,
    );

    assert_eq!(
        route(&["role", "get", "coordinator", "--text"]),
        (
            HttpMethod::Get,
            "/workspace/api/roles/coordinator/file?project_path=%2Frepo%2Fambient".to_string(),
            None,
            View::RoleFileText
        )
    );
    assert_eq!(
        route(&["role", "memory", "coordinator"]),
        (
            HttpMethod::Get,
            "/workspace/api/roles/coordinator/memory?project_path=%2Frepo%2Fambient".to_string(),
            None,
            View::Json
        )
    );
    assert_eq!(
        route(&[
            "role",
            "memory",
            "coordinator",
            "--project",
            "/repo/app",
            "--file",
            "notes/a b.md",
            "--text"
        ])
        .1,
        "/workspace/api/roles/coordinator/memory?project_path=%2Frepo%2Fapp&file=notes%2Fa%20b.md"
    );
    assert!(usage_error(&["role", "get", "coordinator"], &bare).contains("SPARK_PROJECT_PATH"));
    assert!(usage_error(&["role", "memory", "coordinator"], &bare).contains("SPARK_PROJECT_PATH"));
}

#[test]
fn inbox_trigger_issues_usage_connection_project_and_role_text_views() {
    let env = BTreeMap::new();
    let run = |args: &[&str], base: &str| {
        let mut argv = vec!["spark"];
        argv.extend_from_slice(args);
        argv.extend_from_slice(&["--base-url", base]);
        run_with_args_and_env(argv, &env)
    };
    let ok = |output: spark_cli::CommandOutput| {
        assert_eq!(output.exit_code, 0, "{}", output.stderr);
        assert_eq!(output.stderr, "");
        output.stdout
    };

    // The inbox keeps only --project's items, and escapes their text.
    let attention = serde_json::json!({"items": [
        {"kind": "run_gate", "id": "run-1:q1", "run_id": "run-1", "title": "Ship \u{1b}[31mit",
         "flow_name": "team/ship", "question": "Approve?", "project_path": "/repo/app",
         "updated_at": "2026-11-30T10:00:00Z"},
        {"kind": "chat_question", "id": "req-1", "title": "Planning", "question": "Which branch?",
         "project_path": "/repo/other", "conversation_id": "c-1",
         "conversation_handle": "amber-owl", "updated_at": "2026-11-30T09:00:00Z"},
        {"kind": "mission", "id": "m-1", "mission_id": "m-1", "title": "Release",
         "project_path": "/repo/app", "updated_at": "2026-11-30T08:00:00Z"},
        {"kind": "flow_run_request", "id": "frr-1", "title": "Run checks",
         "project_path": "/repo/app", "conversation_id": "c-2",
         "conversation_handle": "brisk-fox", "updated_at": "2026-11-30T07:00:00Z"},
        {"kind": "user_request", "id": "request-1", "title": "Release check",
         "question": "Approve \u{1b}[31mdeploy?", "project_path": "/repo/app",
         "conversation_id": "c-3", "conversation_handle": "amber-owl",
         "updated_at": "2026-11-30T06:30:00Z"},
        {"kind": "user_request", "id": "request-2", "title": "Ship v2",
         "question": "Which branch?", "project_path": "/repo/app",
         "mission_id": "m-2", "conversation_id": "m-2",
         "conversation_handle": "quiet-lark", "updated_at": "2026-11-30T06:00:00Z"}
    ]})
    .to_string();
    let (base, requests) = serve_once(HttpResponse::json(200, attention.clone()));
    assert_eq!(
        ok(run(&["inbox", "--project", "/repo/app", "--text"], &base)),
        "[run_gate] Ship \\u{1b}[31mit: Approve?\n  run run-1 (team/ship), question q1 in /repo/app at 2026-11-30T10:00:00Z\n\
         [mission] Release\n  mission m-1 in /repo/app at 2026-11-30T08:00:00Z\n\
         [flow_run_request] Run checks\n  conversation brisk-fox, request frr-1 in /repo/app at 2026-11-30T07:00:00Z\n\
         [user_request] Release check: Approve \\u{1b}[31mdeploy?\n  conversation amber-owl, request request-1 in /repo/app at 2026-11-30T06:30:00Z\n\
         [user_request] Ship v2: Which branch?\n  mission m-2, conversation quiet-lark, request request-2 in /repo/app at 2026-11-30T06:00:00Z\n"
    );
    assert_eq!(
        requests.recv_timeout(Duration::from_secs(2)).unwrap().path,
        "/workspace/api/attention"
    );
    let (base, _) = serve_once(HttpResponse::json(200, attention.clone()));
    let all: Value = serde_json::from_str(&ok(run(&["inbox"], &base))).unwrap();
    assert_eq!(all["items"].as_array().unwrap().len(), 6);
    let (base, _) = serve_once(HttpResponse::json(200, attention.clone()));
    let other: Value =
        serde_json::from_str(&ok(run(&["inbox", "--project", "/repo/other"], &base))).unwrap();
    assert_eq!(other["items"].as_array().unwrap().len(), 1);
    assert_eq!(other["items"][0]["conversation_handle"], "amber-owl");
    let (base, _) = serve_once(HttpResponse::json(200, attention));
    assert_eq!(
        ok(run(&["inbox", "--project", "/repo/other", "--text"], &base)),
        "[chat_question] Planning: Which branch?\n  conversation amber-owl, request req-1 in /repo/other at 2026-11-30T09:00:00Z\n"
    );
    // --project is a key the server gave, in the server's syntax.
    let (base, _) = serve_once(HttpResponse::json(
        200,
        serde_json::json!({"items": [
            {"kind": "mission", "id": "m-9", "mission_id": "m-9", "title": "Windows",
             "project_path": r"C:\Work\app", "updated_at": "2026-11-30T06:00:00Z"}
        ]})
        .to_string(),
    ));
    let windows: Value =
        serde_json::from_str(&ok(run(&["inbox", "--project", r"C:\Work\app"], &base))).unwrap();
    assert_eq!(windows["items"][0]["mission_id"], "m-9", "{windows}");

    // A path copied from the server's inbox matches as the server spells it,
    // even when a symlink here resolves it to another spelling.
    #[cfg(unix)]
    {
        let root = temp_dir("inbox-symlink");
        fs::create_dir_all(root.join("real/app")).unwrap();
        std::os::unix::fs::symlink(root.join("real"), root.join("link")).unwrap();
        let served = root.join("link/app").to_string_lossy().into_owned();
        let local = spark_common::project::normalize_project_path(&served)
            .unwrap()
            .unwrap();
        assert_ne!(
            local.to_string_lossy(),
            served,
            "the symlink must respell it"
        );
        // Both spellings are server projects; --project selects exactly one.
        let both = serde_json::json!({"items": [
            {"kind": "mission", "id": "m-2", "mission_id": "m-2", "title": "Linked",
             "project_path": served, "updated_at": "2026-11-30T06:00:00Z"},
            {"kind": "mission", "id": "m-3", "mission_id": "m-3", "title": "Real",
             "project_path": local, "updated_at": "2026-11-30T05:00:00Z"}
        ]})
        .to_string();
        for (project, mission) in [
            (served.clone(), "m-2"),
            (local.to_string_lossy().into_owned(), "m-3"),
        ] {
            let (base, _) = serve_once(HttpResponse::json(200, both.clone()));
            let selected: Value =
                serde_json::from_str(&ok(run(&["inbox", "--project", &project], &base))).unwrap();
            assert_eq!(selected["items"].as_array().unwrap().len(), 1, "{selected}");
            assert_eq!(selected["items"][0]["mission_id"], mission, "{selected}");
        }
        fs::remove_dir_all(&root).unwrap();
    }
    let (base, _) = serve_once(HttpResponse::json(200, r#"{"items":[]}"#));
    assert_eq!(
        ok(run(&["inbox", "--text"], &base)),
        "Nothing is waiting on you.\n"
    );

    let (base, _) = serve_once(HttpResponse::json(
        200,
        r#"[{"project_path":"/repo/app","trigger_id":"nightly","error":"invalid source"},{"project_path":"/repo/app","trigger_id":null,"error":"unreadable"}]"#,
    ));
    assert_eq!(
        ok(run(
            &["trigger", "issues", "--all-projects", "--text"],
            &base
        )),
        "/repo/app: nightly: invalid source\n/repo/app: (unknown trigger): unreadable\n"
    );

    // One provider's failure is its entry's error; the others still print.
    let usage = || {
        serve_sequence(vec![
            HttpResponse::json(
                200,
                r#"{"windows":[{"label":"5h","used_percent":42.4,"resets_at":"2026-12-01T00:00:00Z"},{"label":"weekly","used_percent":3,"resets_at":null}]}"#,
            ),
            HttpResponse::json(503, r#"{"detail":"Codex is not signed in."}"#),
            HttpResponse::json(200, r#"{"registered":false,"windows":[]}"#),
        ])
    };
    let (base, requests) = usage();
    assert_eq!(
        ok(run(&["usage", "--text"], &base)),
        "claude:\n  - 5h: 42% used, resets 2026-12-01T00:00:00Z\n  - weekly: 3% used\n\
         codex: error: Codex is not signed in.\n\
         antigravity: not registered\n"
    );
    let paths = (0..3)
        .map(|_| requests.recv_timeout(Duration::from_secs(2)).unwrap().path)
        .collect::<Vec<_>>();
    assert_eq!(
        paths,
        [
            "/workspace/api/claude/usage",
            "/workspace/api/codex/usage",
            "/workspace/api/antigravity/usage"
        ]
    );
    let (base, _) = usage();
    let summary: Value = serde_json::from_str(&ok(run(&["usage"], &base))).unwrap();
    assert_eq!(summary["claude"]["windows"][0]["label"], "5h");
    assert_eq!(
        summary["codex"],
        serde_json::json!({"error": "Codex is not signed in.", "status_code": 503})
    );
    assert_eq!(summary["antigravity"]["registered"], false);
    // When every provider read fails, the command fails, and its summary
    // and error still name each provider's failure.
    let (base, _) = serve_once(HttpResponse::json(
        503,
        r#"{"detail":"Codex is not signed in."}"#,
    ));
    let failed = run(&["usage", "--provider", "codex"], &base);
    assert_eq!(failed.exit_code, 1, "{}", failed.stdout);
    assert_eq!(
        serde_json::from_str::<Value>(&failed.stdout).unwrap(),
        serde_json::json!({"codex": {"error": "Codex is not signed in.", "status_code": 503}})
    );
    let error = stderr_json(&failed);
    assert_eq!(error["error"], "codex: Codex is not signed in.");
    assert_eq!(error["status_code"], 503);
    let all_fail = || {
        serve_sequence(vec![
            HttpResponse::json(503, r#"{"detail":"Claude Code is not signed in."}"#),
            HttpResponse::json(404, r#"{"detail":"Codex is not installed."}"#),
        ])
    };
    let (base, _) = all_fail();
    let failed = run(&["connection"], &base);
    assert_eq!(failed.exit_code, 1, "{}", failed.stderr);
    assert_eq!(
        serde_json::from_str::<Value>(&failed.stdout).unwrap(),
        serde_json::json!({
            "claude": {"error": "Claude Code is not signed in.", "status_code": 503},
            "codex": {"error": "Codex is not installed.", "status_code": 404}
        })
    );
    let error = stderr_json(&failed);
    assert_eq!(
        error["error"],
        "claude: Claude Code is not signed in.; codex: Codex is not installed."
    );
    // The providers disagree on a status, so none is reported.
    assert!(error.get("status_code").is_none(), "{error}");
    let (base, _) = all_fail();
    let failed = run(&["connection", "--text"], &base);
    assert_eq!(failed.exit_code, 1, "{}", failed.stderr);
    assert_eq!(
        failed.stdout,
        "claude: error: Claude Code is not signed in.\ncodex: error: Codex is not installed.\n"
    );
    assert_eq!(
        stderr_json(&failed)["error"],
        "claude: Claude Code is not signed in.; codex: Codex is not installed."
    );

    let (base, requests) = serve_sequence(vec![
        HttpResponse::json(
            200,
            r#"{"status":"connected","account":{"kind":"subscription","email":"dev@example.com","plan":"max"},"login_url":null,"message":null}"#,
        ),
        HttpResponse::json(
            200,
            r#"{"status":"disconnected","account":null,"login_url":null,"user_code":null,"message":"Sign in\u001b[2J required"}"#,
        ),
    ]);
    assert_eq!(
        ok(run(&["connection", "--text"], &base)),
        "claude: connected (dev@example.com, max, subscription)\n\
         codex: disconnected — Sign in\\u{1b}[2J required\n"
    );
    assert_eq!(
        requests.recv_timeout(Duration::from_secs(2)).unwrap().path,
        "/workspace/api/claude/connection"
    );

    let (base, _) = serve_once(HttpResponse::json(
        200,
        r#"{"name":"app","directory":"/repo/app","branch":"main","commit":null}"#,
    ));
    assert_eq!(
        ok(run(&["project", "metadata", "/repo/app", "--text"], &base)),
        "Name: app\nDirectory: /repo/app\nBranch: main\nCommit: (none)\n"
    );

    let (base, _) = serve_once(HttpResponse::json(
        200,
        r#"{"kind":"role","name":"coordinator","layer":"project_copy","path":"roles/coordinator.md","files":[{"name":"coordinator.md","content":"---\nstanding: true\n---\nCoordinate\u001b]0;x\u0007."}],"bundled_diff":""}"#,
    ));
    assert_eq!(
        ok(run(
            &["role", "get", "coordinator", "--project", "/repo/app", "--text"],
            &base
        )),
        "Layer: project_copy\nPath: roles/coordinator.md\n\n==> coordinator.md <==\n---\nstanding: true\n---\nCoordinate\\u{1b}]0;x\\u{7}.\n"
    );
    let (base, _) = serve_once(HttpResponse::json(
        200,
        r#"{"role":"coordinator","files":["index.md","log.md"]}"#,
    ));
    assert_eq!(
        ok(run(
            &[
                "role",
                "memory",
                "coordinator",
                "--project",
                "/repo/app",
                "--text"
            ],
            &base
        )),
        "index.md\nlog.md\n"
    );
    let (base, _) = serve_once(HttpResponse::json(
        200,
        r#"{"role":"coordinator","files":[]}"#,
    ));
    assert_eq!(
        ok(run(
            &[
                "role",
                "memory",
                "coordinator",
                "--project",
                "/repo/app",
                "--text"
            ],
            &base
        )),
        "No memory files.\n"
    );
    let (base, _) = serve_once(HttpResponse::json(
        200,
        r##"{"role":"coordinator","file":"index.md","content":"# Index"}"##,
    ));
    assert_eq!(
        ok(run(
            &[
                "role",
                "memory",
                "coordinator",
                "--project",
                "/repo/app",
                "--file",
                "index.md",
                "--text"
            ],
            &base
        )),
        "# Index\n"
    );
}

#[test]
fn environment_sharing_invite_and_link_invite_commands_route_and_enforce_exclusivity() {
    let env = BTreeMap::from([(
        "SPARK_API_BASE_URL".to_string(),
        "http://127.0.0.1:8010".to_string(),
    )]);

    let show =
        request_plan_with_args_env_and_stdin(["spark", "environment", "sharing", "show"], &env, "")
            .expect("sharing show plan");
    assert_eq!(show.method, HttpMethod::Get);
    assert_eq!(show.path, "/environment/sharing");
    assert_eq!(show.body, None);

    let enable = request_plan_with_args_env_and_stdin(
        ["spark", "environment", "sharing", "enable"],
        &env,
        "",
    )
    .expect("sharing enable plan");
    assert_eq!(enable.method, HttpMethod::Put);
    assert_eq!(enable.path, "/environment/sharing");
    assert_eq!(
        enable.body,
        Some(serde_json::json!({"enabled": true, "confirmed": true}))
    );

    let disable = request_plan_with_args_env_and_stdin(
        ["spark", "environment", "sharing", "disable"],
        &env,
        "",
    )
    .expect("sharing disable plan");
    assert_eq!(disable.method, HttpMethod::Put);
    assert_eq!(disable.path, "/environment/sharing");
    assert_eq!(disable.body, Some(serde_json::json!({"enabled": false})));

    let invite = request_plan_with_args_env_and_stdin(
        ["spark", "environment", "invite", "--label", "Laptop"],
        &env,
        "",
    )
    .expect("invite plan");
    assert_eq!(invite.method, HttpMethod::Post);
    assert_eq!(invite.path, "/environment/invites");
    assert_eq!(invite.body, Some(serde_json::json!({"label": "Laptop"})));

    let link_invite = request_plan_with_args_env_and_stdin(
        [
            "spark",
            "environment",
            "link",
            "add",
            "--invite",
            "spark-invite-v1:eyJ2IjoxfQ",
            "--label",
            "Studio",
        ],
        &env,
        "",
    )
    .expect("link add --invite plan");
    assert_eq!(link_invite.method, HttpMethod::Post);
    assert_eq!(link_invite.path, "/workspace/api/environments/links");
    assert_eq!(
        link_invite.body,
        Some(serde_json::json!({
            "invite": "spark-invite-v1:eyJ2IjoxfQ",
            "label": "Studio"
        }))
    );

    // --invite is mutually exclusive with manual linking flags and never echoes the invite value.
    let secret_invite = "spark-invite-v1:secret-do-not-echo-payload";
    for conflicting in [
        vec![
            "spark",
            "environment",
            "link",
            "add",
            "--invite",
            secret_invite,
            "--origin",
            "https://192.168.1.10:8443",
        ],
        vec![
            "spark",
            "environment",
            "link",
            "add",
            "--invite",
            secret_invite,
            "--expected-id",
            "env-b",
        ],
        vec![
            "spark",
            "environment",
            "link",
            "add",
            "--invite",
            secret_invite,
            "--code",
            "abc",
        ],
    ] {
        let err = request_plan_with_args_env_and_stdin(conflicting, &env, "")
            .expect_err("conflicting invite + manual args must fail");
        assert_eq!(err.exit_code, 2);
        assert!(!err.stderr.contains(secret_invite), "{}", err.stderr);
    }

    // --invite - reads the invite from stdin, trims surrounding whitespace, and rejects empty stdin.
    let stdin_invite = request_plan_with_args_env_and_stdin(
        ["spark", "environment", "link", "add", "--invite", "-"],
        &env,
        "  spark-invite-v1:eyJ2IjoxfQ \n",
    )
    .expect("link add --invite - plan");
    assert_eq!(stdin_invite.method, HttpMethod::Post);
    assert_eq!(stdin_invite.path, "/workspace/api/environments/links");
    assert_eq!(
        stdin_invite.body,
        Some(serde_json::json!({
            "invite": "spark-invite-v1:eyJ2IjoxfQ"
        }))
    );

    for empty_stdin in ["", "   \n\t  "] {
        let err = request_plan_with_args_env_and_stdin(
            ["spark", "environment", "link", "add", "--invite", "-"],
            &env,
            empty_stdin,
        )
        .expect_err("empty stdin for --invite - must fail");
        assert_eq!(err.exit_code, 2);
        assert!(err.stderr.contains("--invite"), "{}", err.stderr);
    }
}

#[test]
fn remote_sessions_use_local_send_create_and_resolved_read_proxy() {
    let env = BTreeMap::from([
        ("SPARK_API_BASE_URL".into(), "http://127.0.0.1:9".into()),
        ("SPARK_PROJECT_PATH".into(), "/local".into()),
        ("SPARK_CONVERSATION_HANDLE".into(), "amber-fox".into()),
    ]);
    let plan = |args: &[&str]| request_plan_with_args_env_and_stdin(args, &env, "");
    let send = plan(&["spark", "send", "--to", "blue-fox@Desk", "--message", "hi"]).unwrap();
    assert_eq!(
        send.path,
        "/workspace/api/conversations/by-handle/blue-fox%40Desk/messages"
    );
    let create = plan(&[
        "spark",
        "conversation",
        "create",
        "--environment",
        "Desk",
        "--message",
        "hi",
    ])
    .unwrap();
    assert_eq!(create.path, "/workspace/api/conversations");
    assert_eq!(
        create.body.unwrap(),
        serde_json::json!({"environment":"Desk","message":"hi","from_conversation_handle":"amber-fox"})
    );
    let detached = plan(&[
        "spark",
        "conversation",
        "create",
        "--environment",
        "Desk",
        "--message",
        "hi",
        "--detached",
    ])
    .unwrap();
    assert_eq!(
        detached.body.unwrap(),
        serde_json::json!({"environment":"Desk","message":"hi","detached":true})
    );
    assert!(plan(&["spark", "role", "list", "--environment", "Desk"]).is_err());
    for handle in ["@desk", "blue-fox@", "blue-fox@a@b", "invalid@a"] {
        assert!(plan(&["spark", "conversation", "read", handle]).is_err());
    }
    let rows =
        r#"{"rows":[{"kind":"conversation","payload":{"handle":"blue-fox","title":"Chat"}}]}"#;
    for (args, path, payload) in [
        (
            vec!["conversation", "list", "--environment", "desk", "--text"],
            "projects/conversations",
            rows,
        ),
        (
            vec!["conversation", "read", "blue-fox@env"],
            "conversations/by-handle/blue-fox",
            rows,
        ),
        (
            vec![
                "conversation",
                "read",
                "blue-fox",
                "--environment",
                "Desk",
                "--last",
                "3",
            ],
            "conversations/by-handle/blue-fox?limit=3",
            rows,
        ),
        (
            vec![
                "role",
                "list",
                "--environment",
                "Desk",
                "--project",
                "/peer",
            ],
            "roles?project_path=%2Fpeer",
            r#"{"roles":[{"conversation_handle":"blue-fox"}]}"#,
        ),
        (
            vec!["mission", "list", "--environment", "Desk"],
            "missions",
            r#"{"missions":[{"conversation_handle":"blue-fox"}]}"#,
        ),
    ] {
        let (base, requests) = serve_sequence(vec![
            HttpResponse::json(
                200,
                r#"{"links":[{"environment_id":"env-b","label":"Desk"}]}"#,
            ),
            HttpResponse::json(200, payload),
        ]);
        let output =
            run_with_args_and_env([&["spark", "--base-url", &base][..], &args].concat(), &env);
        assert_eq!(output.exit_code, 0, "{}", output.stderr);
        assert!(
            output.stdout.contains("blue-fox@env-b"),
            "{}",
            output.stdout
        );
        assert_eq!(
            requests.recv().unwrap().path,
            "/workspace/api/environments/links"
        );
        assert_eq!(
            requests.recv().unwrap().path,
            format!("/workspace/api/environments/links/env-b/proxy/workspace/api/{path}")
        );
    }
}
