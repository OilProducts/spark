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
fn unknown_flag_argument_is_a_json_usage_error() {
    let env = BTreeMap::new();
    let output = run_with_args_and_env(
        [
            "spark",
            "conversation",
            "create",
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
    assert!(
        message.contains("Usage: spark conversation create"),
        "{message}"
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
                "conversation",
                "read",
                "amber-owl",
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
            "conversation",
            "read",
            "amber-owl",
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
    // A dropped ephemeral port can be claimed by another test's HTTP server.
    // Binding port zero always allocates a different port.
    let base_url = "http://127.0.0.1:0";
    let output = run_with_args_and_env(["spark", "project", "list", "--base-url", base_url], &env);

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
fn send_messages_a_conversation_by_handle_and_retired_domains_fail() {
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
    for (domain, removed) in [
        ("role", &["spark", "role", "list", "--project", "/p"][..]),
        (
            "mission",
            &["spark", "mission", "list", "--project", "/p"][..],
        ),
        ("playbook", &["spark", "playbook", "list"][..]),
        ("flow", &["spark", "flow", "list"][..]),
        ("run", &["spark", "run", "list"][..]),
        ("model-profile", &["spark", "model-profile", "list"][..]),
    ] {
        let output = run_with_args_and_env(removed.iter().copied(), &env);
        assert_eq!(output.exit_code, 2, "{output:?}");
        assert!(
            stderr_json(&output)["error"]
                .as_str()
                .unwrap()
                .contains(&format!("unrecognized subcommand '{domain}'")),
            "{}",
            output.stderr
        );
    }
}

#[test]
fn request_plans_resolve_target_order_and_escape_path_segments() {
    let mut env = BTreeMap::new();
    env.insert(
        "SPARK_API_BASE_URL".to_string(),
        "http://127.0.0.1:8010".to_string(),
    );

    let env_plan = request_plan_with_args_env_and_stdin(["spark", "project", "list"], &env, "")
        .expect("project list plan");
    assert_eq!(env_plan.method, HttpMethod::Get);
    assert_eq!(env_plan.base_url, "http://127.0.0.1:8010");
    assert_eq!(env_plan.target_source, "env");
    assert_eq!(env_plan.path, "/workspace/api/projects");

    let explicit_plan = request_plan_with_args_env_and_stdin(
        [
            "spark",
            "trigger",
            "get",
            "team/nightly check",
            "--project",
            "/repo/app",
            "--base-url=http://127.0.0.1:8020",
        ],
        &env,
        "",
    )
    .expect("trigger get plan");
    assert_eq!(explicit_plan.base_url, "http://127.0.0.1:8020");
    assert_eq!(explicit_plan.target_source, "flag");
    assert_eq!(
        explicit_plan.path,
        "/workspace/api/triggers/team%2Fnightly%20check?project_path=%2Frepo%2Fapp"
    );
}

#[test]
fn trigger_commands_execute_http_requests_and_render_text() {
    let env = BTreeMap::new();
    let (list_base_url, list_requests) = serve_once(HttpResponse::json(
        200,
        r#"[{"id":"trigger-123","project_path":"/repo","name":"Nightly","enabled":true,"protected":false,"source_type":"webhook","action":{"mode":"conversation","conversation_id":"conv-1","message":"Check"},"state":{}}]"#,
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
        r#"[{"id":"trigger-123","project_path":"/repo","name":"Nightly","enabled":true,"protected":false,"source_type":"webhook","action":{"mode":"conversation","conversation_id":"conv-1","message":"Check"},"state":{}}]"#,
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
        "trigger-123: Nightly [webhook] -> conv-1\n  project=/repo enabled=true protected=false\n"
    );
    let list_text_request = list_text_requests
        .recv_timeout(Duration::from_secs(2))
        .expect("list request");
    assert_eq!(list_text_request.method, "GET");
    assert_eq!(list_text_request.path, "/workspace/api/triggers");

    let (describe_base_url, describe_requests) = serve_once(HttpResponse::json(
        200,
        r#"{"id":"trigger-123","project_path":"/repo","name":"Nightly","enabled":true,"protected":false,"source_type":"webhook","action":{"mode":"conversation","conversation_id":"conv-1","message":"Check"},"state":{"last_fired_at":null,"last_result":null,"next_run_at":null},"webhook_secret":"secret-123"}"#,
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
Conversation Target: conv-1\n\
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

    // Migrated chats retain legacy ID prefixes; do not infer kind from prefix.
    for id in ["mission-1", "role-ops"] {
        let migrated_page = serde_json::json!({
            "rows": [{
                "kind": "conversation",
                "id": id,
                "payload": { "handle": "amber-owl", "project_path": "/repo/app", "scope": "workspace" }
            }]
        })
        .to_string();
        let armed = serde_json::json!({
            "id": format!("trigger-{id}"),
            "name": "Scheduled self-message",
            "project_path": "/repo/app",
            "enabled": true,
            "source_type": "schedule",
            "source": { "kind": "once", "run_at": "2030-01-01T10:00:00Z" },
            "action": { "mode": "conversation", "conversation_id": id, "message": "Ping" },
            "state": { "enabled": true, "next_run_at": "2030-01-01T10:00:00Z" }
        })
        .to_string();
        let (base_url, requests) = serve_sequence(vec![
            HttpResponse::json(200, migrated_page),
            HttpResponse::json(200, armed),
        ]);
        let ok = run_with_args_and_env(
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
        assert_eq!(ok.exit_code, 0, "{id}: {}", ok.stderr);
        let _ = requests.recv_timeout(Duration::from_secs(2)).unwrap();
        let post = requests.recv_timeout(Duration::from_secs(2)).unwrap();
        let body: Value = serde_json::from_str(&post.body).unwrap();
        assert_eq!(body["action"]["conversation_id"], id);
    }

    // Non-workspace scope conversations are rejected before POST /triggers.
    let non_ordinary = serde_json::json!({
        "rows": [{
            "kind": "conversation",
            "id": "conversation-run-1",
            "payload": { "handle": "amber-owl", "project_path": "/repo/app", "scope": "run" }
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
    assert_eq!(rejected.exit_code, 1);
    assert!(rejected.stdout.is_empty());
    assert!(
        rejected.stderr.contains("ordinary local conversation"),
        "{}",
        rejected.stderr
    );
    let req = requests.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(req.method, "GET");
    assert!(requests.try_recv().is_err());
}

#[test]
fn trigger_create_update_delete_use_payloads_and_percent_encoded_ids() {
    let env = BTreeMap::new();
    let temp_dir = temp_dir("trigger-command-payloads");
    let payload_path = temp_dir.join("trigger.json");
    fs::write(
        &payload_path,
        r#"{"name":"Nightly","source_type":"webhook","action":{"mode":"conversation","conversation_id":"conv-1","message":"Ping"},"source":{}}"#,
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
            "action": {"mode": "conversation", "conversation_id": "conv-1", "message": "Ping"},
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

    let unknown = error(&["conversation", "bogus"]);
    assert!(
        unknown.contains(
            "valid subcommands: list, read, create, interrupt, retry, delete, settings, answer, instructions"
        ),
        "{unknown}"
    );
    let missing = error(&["conversation", "delete"]);
    assert!(
        missing.contains("<HANDLE>: Conversation handle, from spark conversation list"),
        "{missing}"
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
    ]);
    let plan = |args: &[&str]| {
        request_plan_with_args_env_and_stdin(args.iter().copied(), &env, "{}").expect("plan")
    };
    let encoded = "%2Frepo%2Fambient";

    // Local project-scoped commands inherit SPARK_PROJECT_PATH.
    assert_eq!(
        plan(&["spark", "conversation", "list"]).path,
        format!("/workspace/api/projects/conversations?project_path={encoded}")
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
    let remote_list = plan(&["spark", "conversation", "list", "--environment", "env-1"]);
    assert_eq!(remote_list.environment.as_deref(), Some("env-1"));
    assert_eq!(remote_list.path, "/workspace/api/projects/conversations");
    let remote_project = plan(&[
        "spark",
        "conversation",
        "list",
        "--environment",
        "env-1",
        "--project",
        "/remote/repo",
    ]);
    assert_eq!(remote_project.environment.as_deref(), Some("env-1"));
    assert_eq!(
        remote_project.path,
        "/workspace/api/projects/conversations?project_path=%2Fremote%2Frepo"
    );

    // --all-projects opts out of SPARK_PROJECT_PATH and conflicts with --project.
    assert_eq!(
        plan(&["spark", "conversation", "list", "--all-projects"]).path,
        "/workspace/api/projects/conversations"
    );
    assert_eq!(
        plan(&["spark", "trigger", "list", "--all-projects"]).path,
        "/workspace/api/triggers"
    );
    for command in [
        &[
            "spark",
            "conversation",
            "list",
            "--all-projects",
            "--project",
            "/p",
        ][..],
        &[
            "spark",
            "trigger",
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

    // Missing --project without ambient env produces a clear usage error naming both.
    let empty_env = BTreeMap::from([(
        "SPARK_API_BASE_URL".to_string(),
        "http://127.0.0.1:8010".to_string(),
    )]);
    let missing_project =
        request_plan_with_args_env_and_stdin(["spark", "trigger", "get", "t-1"], &empty_env, "")
            .expect_err("missing project");
    assert_eq!(missing_project.exit_code, 2);
    let msg = stderr_json(&missing_project)["error"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        msg.contains("--project <PATH>") && msg.contains("SPARK_PROJECT_PATH"),
        "{msg}"
    );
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
fn inbox_trigger_issues_usage_connection_and_project_commands_plan_their_requests() {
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
}

#[test]
fn inbox_trigger_issues_usage_connection_and_project_text_views() {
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
        {"kind": "chat_question", "id": "req-1", "title": "Planning", "question": "Which branch?",
         "project_path": "/repo/other", "conversation_id": "c-1",
         "conversation_handle": "amber-owl", "updated_at": "2026-11-30T09:00:00Z"},
        {"kind": "user_request", "id": "request-1", "title": "Release check",
         "question": "Approve \u{1b}[31mdeploy?", "project_path": "/repo/app",
         "conversation_id": "c-3", "conversation_handle": "amber-owl",
         "updated_at": "2026-11-30T06:30:00Z"},
        {"kind": "user_request", "id": "request-2", "title": "Ship v2",
         "question": "Which branch?", "project_path": "/repo/app",
         "conversation_id": "c-4", "conversation_handle": "quiet-lark",
         "updated_at": "2026-11-30T06:00:00Z"}
    ]})
    .to_string();
    let (base, requests) = serve_once(HttpResponse::json(200, attention.clone()));
    assert_eq!(
        ok(run(&["inbox", "--project", "/repo/app", "--text"], &base)),
        "[user_request] Release check: Approve \\u{1b}[31mdeploy?\n  conversation amber-owl, request request-1 in /repo/app at 2026-11-30T06:30:00Z\n\
         [user_request] Ship v2: Which branch?\n  conversation quiet-lark, request request-2 in /repo/app at 2026-11-30T06:00:00Z\n"
    );
    assert_eq!(
        requests.recv_timeout(Duration::from_secs(2)).unwrap().path,
        "/workspace/api/attention"
    );
    let (base, _) = serve_once(HttpResponse::json(200, attention.clone()));
    let all: Value = serde_json::from_str(&ok(run(&["inbox"], &base))).unwrap();
    assert_eq!(all["items"].as_array().unwrap().len(), 3);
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
            {"kind": "user_request", "id": "req-9", "title": "Windows",
             "question": "Approve?", "conversation_handle": "amber-owl",
             "project_path": r"C:\Work\app", "updated_at": "2026-11-30T06:00:00Z"}
        ]})
        .to_string(),
    ));
    let windows: Value =
        serde_json::from_str(&ok(run(&["inbox", "--project", r"C:\Work\app"], &base))).unwrap();
    assert_eq!(windows["items"][0]["id"], "req-9", "{windows}");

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
            {"kind": "user_request", "id": "req-2", "title": "Linked",
             "project_path": served, "updated_at": "2026-11-30T06:00:00Z"},
            {"kind": "user_request", "id": "req-3", "title": "Real",
             "project_path": local, "updated_at": "2026-11-30T05:00:00Z"}
        ]})
        .to_string();
        for (project, item_id) in [
            (served.clone(), "req-2"),
            (local.to_string_lossy().into_owned(), "req-3"),
        ] {
            let (base, _) = serve_once(HttpResponse::json(200, both.clone()));
            let selected: Value =
                serde_json::from_str(&ok(run(&["inbox", "--project", &project], &base))).unwrap();
            assert_eq!(selected["items"].as_array().unwrap().len(), 1, "{selected}");
            assert_eq!(selected["items"][0]["id"], item_id, "{selected}");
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

#[test]
fn conversation_instructions_resolves_handle_and_puts_or_clears_instructions() {
    let env = BTreeMap::from([("SPARK_API_BASE_URL".into(), "http://127.0.0.1:9".into())]);

    // Validation: requires --message or --clear (mutually exclusive), local handle only, non-blank stdin.
    for bad in [
        "spark conversation instructions amber-owl",
        "spark conversation instructions amber-owl --message Hi --clear",
        "spark conversation instructions amber-owl@Desk --message Hi",
        "spark conversation instructions amber-owl@Desk --clear",
        "spark conversation instructions amber-owl --environment Desk --clear",
        "spark conversation instructions amber-owl --message -",
    ] {
        let err =
            request_plan_with_args_env_and_stdin(bad.split_whitespace(), &env, "  \n").unwrap_err();
        assert_eq!(err.exit_code, 2, "{bad}");
    }

    let planned = request_plan_with_args_env_and_stdin(
        [
            "spark",
            "conversation",
            "instructions",
            "amber-owl",
            "--message",
            "-",
        ],
        &env,
        "Be concise.\n",
    )
    .unwrap();
    assert_eq!(planned.method, HttpMethod::Put);
    assert_eq!(
        planned.path,
        "/workspace/api/conversations/by-handle/amber-owl"
    );
    assert_eq!(
        planned.view,
        View::Conversation(spark_cli::ConversationAction::Instructions)
    );
    assert_eq!(
        planned.body.unwrap(),
        serde_json::json!({"instructions": "Be concise."})
    );

    let clear_plan = request_plan_with_args_env_and_stdin(
        [
            "spark",
            "conversation",
            "instructions",
            "amber-owl",
            "--clear",
        ],
        &env,
        "",
    )
    .unwrap();
    assert_eq!(clear_plan.method, HttpMethod::Put);
    assert_eq!(
        clear_plan.body.unwrap(),
        serde_json::json!({"instructions": ""})
    );

    // Roundtrip: resolves handle first, then PUT /workspace/api/conversations/{id}/instructions
    // with exact body {"instructions": ...} (including for migrated legacy-prefixed IDs).
    for (conversation_id, args, stdin, expected_instructions) in [
        (
            "conversation-repo-abc",
            vec![
                "spark",
                "conversation",
                "instructions",
                "amber-owl",
                "--message",
                "Focus on safety.",
            ],
            "",
            "Focus on safety.",
        ),
        (
            "mission-legacy-1",
            vec![
                "spark",
                "conversation",
                "instructions",
                "amber-owl",
                "--message",
                "-",
            ],
            "Line 1\nLine 2\n",
            "Line 1\nLine 2",
        ),
        (
            "role-legacy-2",
            vec![
                "spark",
                "conversation",
                "instructions",
                "amber-owl",
                "--clear",
            ],
            "",
            "",
        ),
    ] {
        let page = serde_json::json!({
            "rows": [{
                "kind": "conversation",
                "id": conversation_id,
                "payload": {
                    "handle": "amber-owl",
                    "project_path": "/repo/app",
                    "scope": "workspace"
                }
            }]
        })
        .to_string();
        let updated = serde_json::json!({
            "conversation_id": conversation_id,
            "instructions": expected_instructions
        })
        .to_string();
        let (base_url, requests) = serve_sequence(vec![
            HttpResponse::json(200, page),
            HttpResponse::json(200, updated),
        ]);
        let mut argv = args;
        argv.extend(["--base-url", base_url.as_str()]);
        let output = run_with_args_env_and_stdin(argv, &BTreeMap::new(), stdin);
        assert_eq!(output.exit_code, 0, "{conversation_id}: {}", output.stderr);
        let first = requests.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(first.method, "GET");
        assert_eq!(
            first.path,
            "/workspace/api/conversations/by-handle/amber-owl"
        );
        let second = requests.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(second.method, "PUT");
        assert_eq!(
            second.path,
            format!("/workspace/api/conversations/{conversation_id}/instructions")
        );
        let sent: Value = serde_json::from_str(&second.body).unwrap();
        assert_eq!(
            sent,
            serde_json::json!({"instructions": expected_instructions})
        );
    }

    // Non-owner 403 rejection from the server is surfaced cleanly.
    let page = serde_json::json!({
        "rows": [{
            "kind": "conversation",
            "id": "conversation-repo-abc",
            "payload": { "handle": "amber-owl", "project_path": "/repo/app" }
        }]
    })
    .to_string();
    let (base_url, _) = serve_sequence(vec![
        HttpResponse::json(200, page),
        HttpResponse::json(403, r#"{"detail":"Local owner only."}"#),
    ]);
    let forbidden = run_with_args_and_env(
        [
            "spark",
            "conversation",
            "instructions",
            "amber-owl",
            "--clear",
            "--base-url",
            base_url.as_str(),
        ],
        &BTreeMap::new(),
    );
    assert_eq!(forbidden.exit_code, 1);
    assert_eq!(stderr_json(&forbidden)["status_code"], 403);
    assert!(forbidden.stderr.contains("Local owner only."));
}

#[test]
fn board_commands_plan_validate_and_render_json_and_text() {
    let env = BTreeMap::from([
        ("SPARK_API_BASE_URL".into(), "http://127.0.0.1:9".into()),
        ("SPARK_PROJECT_PATH".into(), "/repo/app".into()),
        ("SPARK_CONVERSATION_HANDLE".into(), "amber-owl".into()),
    ]);
    let no_project = BTreeMap::from([("SPARK_API_BASE_URL".into(), "http://127.0.0.1:9".into())]);

    // Project defaults from SPARK_PROJECT_PATH, or requires --project when unset.
    for cmd in [
        &["spark", "board", "list"][..],
        &["spark", "board", "search", "release"][..],
        &["spark", "board", "read", "5"][..],
        &[
            "spark",
            "board",
            "post",
            "--subject",
            "Hi",
            "--message",
            "Body",
        ][..],
        &["spark", "board", "reply", "5", "--message", "Body"][..],
    ] {
        let err = request_plan_with_args_env_and_stdin(cmd, &no_project, "").unwrap_err();
        assert_eq!(err.exit_code, 2, "{cmd:?}");
        assert!(err.stderr.contains("--project"), "{}", err.stderr);
    }

    // Usage validation: page sizes, positive IDs, cursor exclusivity, length caps, follow env.
    let long_161 = "a".repeat(161);
    let huge_msg = "b".repeat(16 * 1024 + 1);
    for (args, stdin) in [
        (vec!["spark", "board", "list", "--limit", "0"], ""),
        (vec!["spark", "board", "list", "--limit", "101"], ""),
        (vec!["spark", "board", "list", "--before", "0"], ""),
        (vec!["spark", "board", "search", long_161.as_str()], ""),
        (vec!["spark", "board", "read", "0"], ""),
        (vec!["spark", "board", "read", "abc"], ""),
        (vec!["spark", "board", "read", "5", "--last", "0"], ""),
        (vec!["spark", "board", "read", "5", "--last", "101"], ""),
        (
            vec![
                "spark", "board", "read", "5", "--before", "10", "--after", "2",
            ],
            "",
        ),
        (
            vec![
                "spark",
                "board",
                "post",
                "--subject",
                long_161.as_str(),
                "--message",
                "hi",
            ],
            "",
        ),
        (
            vec![
                "spark",
                "board",
                "post",
                "--subject",
                "line1\nline2",
                "--message",
                "hi",
            ],
            "",
        ),
        (
            vec![
                "spark",
                "board",
                "post",
                "--subject",
                "ok",
                "--message",
                huge_msg.as_str(),
            ],
            "",
        ),
        (
            vec![
                "spark",
                "board",
                "post",
                "--subject",
                "ok",
                "--message",
                "-",
            ],
            "   \n",
        ),
        (
            vec![
                "spark",
                "board",
                "reply",
                "5",
                "--message",
                huge_msg.as_str(),
            ],
            "",
        ),
        (vec!["spark", "board", "reply", "5", "--message", "-"], ""),
    ] {
        let err = request_plan_with_args_env_and_stdin(args.clone(), &env, stdin).unwrap_err();
        assert_eq!(err.exit_code, 2, "{args:?}: {}", err.stderr);
    }

    let missing_handle =
        request_plan_with_args_env_and_stdin(["spark", "board", "follow", "5"], &no_project, "")
            .unwrap_err();
    assert_eq!(missing_handle.exit_code, 2);
    assert!(missing_handle.stderr.contains("SPARK_CONVERSATION_HANDLE"));

    let remote_env = BTreeMap::from([
        ("SPARK_API_BASE_URL".into(), "http://127.0.0.1:9".into()),
        ("SPARK_CONVERSATION_HANDLE".into(), "amber-owl@Desk".into()),
    ]);
    let remote_follow =
        request_plan_with_args_env_and_stdin(["spark", "board", "follow", "5"], &remote_env, "")
            .unwrap_err();
    assert_eq!(remote_follow.exit_code, 2);

    // Exact request plans for list, search, read, post, reply (including stdin `-`).
    let list_plan = request_plan_with_args_env_and_stdin(
        ["spark", "board", "list", "--limit", "10", "--before", "42"],
        &env,
        "",
    )
    .unwrap();
    assert_eq!(list_plan.method, HttpMethod::Get);
    assert_eq!(
        list_plan.path,
        "/workspace/api/board?project_path=%2Frepo%2Fapp&limit=10&before=42"
    );

    let search_plan = request_plan_with_args_env_and_stdin(
        ["spark", "board", "search", "release notes", "--limit", "5"],
        &env,
        "",
    )
    .unwrap();
    assert_eq!(search_plan.method, HttpMethod::Get);
    assert_eq!(
        search_plan.path,
        "/workspace/api/board?project_path=%2Frepo%2Fapp&q=release%20notes&limit=5"
    );

    let read_plan = request_plan_with_args_env_and_stdin(
        [
            "spark", "board", "read", "12", "--last", "15", "--after", "14",
        ],
        &env,
        "",
    )
    .unwrap();
    assert_eq!(read_plan.method, HttpMethod::Get);
    assert_eq!(
        read_plan.path,
        "/workspace/api/board/12?project_path=%2Frepo%2Fapp&last=15&after=14"
    );

    let post_plan = request_plan_with_args_env_and_stdin(
        [
            "spark",
            "board",
            "post",
            "--subject",
            "Release checklist",
            "--message",
            "-",
        ],
        &env,
        "First line\nSecond line\n",
    )
    .unwrap();
    assert_eq!(post_plan.method, HttpMethod::Post);
    assert_eq!(post_plan.path, "/workspace/api/board");
    assert_eq!(
        post_plan.body,
        Some(serde_json::json!({
            "project_path": "/repo/app",
            "subject": "Release checklist",
            "message": "First line\nSecond line"
        }))
    );

    let reply_plan = request_plan_with_args_env_and_stdin(
        ["spark", "board", "reply", "12", "--message", "-"],
        &env,
        "Looks good!\n",
    )
    .unwrap();
    assert_eq!(reply_plan.method, HttpMethod::Post);
    assert_eq!(reply_plan.path, "/workspace/api/board/12/replies");
    assert_eq!(
        reply_plan.body,
        Some(serde_json::json!({
            "project_path": "/repo/app",
            "message": "Looks good!"
        }))
    );

    // End-to-end text rendering + control-character escaping for list, read, post, reply.
    let (base, _) = serve_sequence(vec![
        HttpResponse::json(200, r#"{"topics":[],"has_more":false}"#),
        HttpResponse::json(
            200,
            r#"{"topics":[{"id":10,"subject":"Plan\u001b[31m","author":"amber-owl","created_at":"2026-12-19T10:00:00Z","updated_at":"2026-12-19T11:00:00Z","reply_count":1,"last_id":14}],"has_more":true}"#,
        ),
        HttpResponse::json(
            200,
            r#"{"topic":{"id":10,"subject":"Plan","author":"user","created_at":"2026-12-19T10:00:00Z","updated_at":"2026-12-19T11:00:00Z","reply_count":1,"last_id":14},"message":"Opening\u001b[2J text","replies":[{"id":14,"author":"amber-owl","created_at":"2026-12-19T11:00:00Z","message":"Reply body"}],"has_more":true}"#,
        ),
        HttpResponse::json(200, r#"{"id":15}"#),
        HttpResponse::json(
            200,
            r#"{"id":16,"notification_errors":["trigger-1: failed\u001b[31m"]}"#,
        ),
    ]);
    let run_board = |args: &[&str]| {
        run_with_args_and_env(
            [&["spark", "--base-url", base.as_str()][..], args].concat(),
            &env,
        )
    };
    let empty_list = run_board(&["board", "list", "--text"]);
    assert_eq!(empty_list.exit_code, 0, "{}", empty_list.stderr);
    assert_eq!(empty_list.stdout, "No board topics found.\n");

    let list_text = run_board(&["board", "list", "--text"]);
    assert_eq!(list_text.exit_code, 0, "{}", list_text.stderr);
    assert!(list_text.stdout.contains("#10 Plan\\u{1b}[31m"));
    assert!(list_text
        .stdout
        .contains("by amber-owl | 1 reply | updated 2026-12-19T11:00:00Z | last_id 14"));
    assert!(list_text
        .stdout
        .contains("More topics available; pass --before 14 for older topics."));

    let read_text = run_board(&["board", "read", "10", "--text"]);
    assert_eq!(read_text.exit_code, 0, "{}", read_text.stderr);
    assert!(read_text.stdout.contains("#10 Plan\n"));
    assert!(read_text.stdout.contains("Opening\\u{1b}[2J text"));
    assert!(read_text
        .stdout
        .contains("[#14 2026-12-19T11:00:00Z] amber-owl:\nReply body"));
    assert!(read_text
        .stdout
        .contains("pass --before 14 for older or --after 14 for newer."));

    let post_text = run_board(&[
        "board",
        "post",
        "--subject",
        "New",
        "--message",
        "Body",
        "--text",
    ]);
    assert_eq!(post_text.exit_code, 0, "{}", post_text.stderr);
    assert_eq!(post_text.stdout, "Posted topic #15.\n");

    let reply_text = run_board(&["board", "reply", "15", "--message", "Hi", "--text"]);
    assert_eq!(reply_text.exit_code, 0, "{}", reply_text.stderr);
    assert!(reply_text
        .stdout
        .contains("Posted reply #16 to topic #15.\n"));
    assert!(reply_text
        .stdout
        .contains("Notification errors:\n  - trigger-1: failed\\u{1b}[31m\n"));
}

#[test]
fn board_follow_creates_reuses_reenables_and_reports_activation_errors() {
    let env = BTreeMap::from([("SPARK_CONVERSATION_HANDLE".into(), "amber-owl".into())]);
    let conv_page = serde_json::json!({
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

    // 1. Fresh follow creates an enabled board_reply trigger and prints unfollow guidance.
    let created = serde_json::json!({
        "id": "trigger-112233445566",
        "revision": "rev-1",
        "name": "Follow board topic #42",
        "project_path": "/repo/app",
        "enabled": true,
        "source_type": "board_reply",
        "source": {"topic_id": 42},
        "action": {"mode": "conversation", "conversation_id": "conversation-repo-abc"},
        "state": {}
    })
    .to_string();
    let (base, requests) = serve_sequence(vec![
        HttpResponse::json(200, conv_page.clone()),
        HttpResponse::json(200, "[]"),
        HttpResponse::json(200, created.clone()),
    ]);
    let out = run_with_args_and_env(
        [
            "spark",
            "--base-url",
            base.as_str(),
            "board",
            "follow",
            "42",
        ],
        &env,
    );
    assert_eq!(out.exit_code, 0, "{}", out.stderr);
    let json_out: Value = serde_json::from_str(&out.stdout).unwrap();
    assert_eq!(json_out["topic_id"], 42);
    assert_eq!(json_out["trigger_id"], "trigger-112233445566");
    assert_eq!(json_out["revision"], "rev-1");
    assert_eq!(json_out["already_following"], false);
    assert_eq!(
        json_out["unfollow_command"],
        "spark trigger delete trigger-112233445566 --expected-revision rev-1"
    );
    let r1 = requests.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(r1.method, "GET");
    assert_eq!(r1.path, "/workspace/api/conversations/by-handle/amber-owl");
    let r2 = requests.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(r2.method, "GET");
    assert_eq!(
        r2.path,
        "/workspace/api/triggers?project_path=%2Frepo%2Fapp"
    );
    let r3 = requests.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(r3.method, "POST");
    assert_eq!(r3.path, "/workspace/api/triggers");
    let posted: Value = serde_json::from_str(&r3.body).unwrap();
    assert_eq!(posted["project_path"], "/repo/app");
    assert_eq!(posted["enabled"], true);
    assert_eq!(posted["source_type"], "board_reply");
    assert_eq!(posted["source"], serde_json::json!({"topic_id": 42}));
    assert_eq!(
        posted["action"],
        serde_json::json!({
            "mode": "conversation",
            "conversation_id": "conversation-repo-abc"
        })
    );
    assert!(!posted["name"].as_str().unwrap().contains("amber-owl"));

    // 2. Repeat follow reuses existing enabled trigger without POST or PATCH.
    let (base, requests) = serve_sequence(vec![
        HttpResponse::json(200, conv_page.clone()),
        HttpResponse::json(200, format!("[{created}]")),
    ]);
    let repeat = run_with_args_and_env(
        [
            "spark",
            "--base-url",
            base.as_str(),
            "board",
            "follow",
            "42",
            "--text",
        ],
        &env,
    );
    assert_eq!(repeat.exit_code, 0, "{}", repeat.stderr);
    assert_eq!(
        repeat.stdout,
        "Already following board topic #42 via trigger trigger-112233445566.\n\
         Unfollow with: spark trigger delete trigger-112233445566 --expected-revision rev-1\n"
    );
    let _ = requests.recv_timeout(Duration::from_secs(2)).unwrap();
    let _ = requests.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(requests.try_recv().is_err());

    // 3. Existing disabled match is re-enabled via PATCH instead of creating a duplicate.
    let disabled = serde_json::json!({
        "id": "trigger-112233445566",
        "revision": "rev-2",
        "name": "Follow board topic #42",
        "project_path": "/repo/app",
        "enabled": false,
        "source_type": "board_reply",
        "source": {"topic_id": 42},
        "action": {"mode": "conversation", "conversation_id": "conversation-repo-abc"},
        "state": {}
    })
    .to_string();
    let reenabled = serde_json::json!({
        "id": "trigger-112233445566",
        "revision": "rev-2",
        "name": "Follow board topic #42",
        "project_path": "/repo/app",
        "enabled": true,
        "source_type": "board_reply",
        "source": {"topic_id": 42},
        "action": {"mode": "conversation", "conversation_id": "conversation-repo-abc"},
        "state": {}
    })
    .to_string();
    let (base, requests) = serve_sequence(vec![
        HttpResponse::json(200, conv_page.clone()),
        HttpResponse::json(200, format!("[{disabled}]")),
        HttpResponse::json(200, reenabled),
    ]);
    let patch_out = run_with_args_and_env(
        [
            "spark",
            "--base-url",
            base.as_str(),
            "board",
            "follow",
            "42",
            "--text",
        ],
        &env,
    );
    assert_eq!(patch_out.exit_code, 0, "{}", patch_out.stderr);
    assert_eq!(
        patch_out.stdout,
        "Following board topic #42 via trigger trigger-112233445566.\n\
         Unfollow with: spark trigger delete trigger-112233445566 --expected-revision rev-2\n"
    );
    let _ = requests.recv_timeout(Duration::from_secs(2)).unwrap();
    let _ = requests.recv_timeout(Duration::from_secs(2)).unwrap();
    let r3 = requests.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(r3.method, "PATCH");
    assert_eq!(
        r3.path,
        "/workspace/api/triggers/trigger-112233445566?project_path=%2Frepo%2Fapp"
    );
    assert_eq!(
        serde_json::from_str::<Value>(&r3.body).unwrap(),
        serde_json::json!({"expected_revision": "rev-2", "enabled": true})
    );

    // 3b. Disabled custom trigger (with action.message) is NOT auto-reenabled; returns diagnostic.
    let disabled_custom = serde_json::json!({
        "id": "trigger-custom123456",
        "revision": "rev-custom",
        "name": "Custom board watcher",
        "project_path": "/repo/app",
        "enabled": false,
        "source_type": "board_reply",
        "source": {"topic_id": 42},
        "action": {
            "mode": "conversation",
            "conversation_id": "conversation-repo-abc",
            "message": "Run full release checklist on every reply."
        },
        "state": {}
    })
    .to_string();
    let (base, requests) = serve_sequence(vec![
        HttpResponse::json(200, conv_page.clone()),
        HttpResponse::json(200, format!("[{disabled_custom}]")),
    ]);
    let custom_err = run_with_args_and_env(
        [
            "spark",
            "--base-url",
            base.as_str(),
            "board",
            "follow",
            "42",
        ],
        &env,
    );
    assert_eq!(custom_err.exit_code, 1);
    assert!(custom_err.stderr.contains("trigger-custom123456"));
    assert!(custom_err.stderr.contains("action.message"));
    assert!(!custom_err.stderr.contains("trigger delete"));
    let _ = requests.recv_timeout(Duration::from_secs(2)).unwrap();
    let _ = requests.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(requests.try_recv().is_err());

    // A custom trigger already listening should be disabled, preserving the message.
    let mut active_custom: Value = serde_json::from_str(&disabled_custom).unwrap();
    active_custom["enabled"] = Value::Bool(true);
    let (base, _) = serve_sequence(vec![
        HttpResponse::json(200, conv_page.clone()),
        HttpResponse::json(200, format!("[{active_custom}]")),
    ]);
    let active = run_with_args_and_env(
        ["spark", "--base-url", &base, "board", "follow", "42"],
        &env,
    );
    let result: Value = serde_json::from_str(&active.stdout).unwrap();
    assert_eq!(result["already_following"], true);
    let update = result["unfollow_command"]
        .as_str()
        .unwrap()
        .strip_prefix("spark trigger update trigger-custom123456 --json '")
        .unwrap()
        .strip_suffix('\'')
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(update).unwrap(),
        serde_json::json!({"enabled":false,"expected_revision":"rev-custom"})
    );

    // 4. Activation failure exits 1 naming the trigger ID and activation_error.
    let failed_arm = serde_json::json!({
        "id": "trigger-999999999999",
        "revision": "rev-1",
        "name": "Follow board topic #999",
        "project_path": "/repo/app",
        "enabled": false,
        "source_type": "board_reply",
        "source": {"topic_id": 999},
        "action": {"mode": "conversation", "conversation_id": "conversation-repo-abc"},
        "state": {"activation_error": "Board topic #999 was not found."}
    })
    .to_string();
    let (base, _) = serve_sequence(vec![
        HttpResponse::json(200, conv_page.clone()),
        HttpResponse::json(200, "[]"),
        HttpResponse::json(200, failed_arm),
    ]);
    let failed = run_with_args_and_env(
        [
            "spark",
            "--base-url",
            base.as_str(),
            "board",
            "follow",
            "999",
        ],
        &env,
    );
    assert_eq!(failed.exit_code, 1);
    assert!(failed.stderr.contains("trigger-999999999999"));
    assert!(failed.stderr.contains("Board topic #999 was not found."));

    // 5. Rejects mismatched explicit --project and non-workspace scope.
    let (base, _) = serve_sequence(vec![HttpResponse::json(200, conv_page)]);
    let mismatch = run_with_args_and_env(
        [
            "spark",
            "--base-url",
            base.as_str(),
            "board",
            "follow",
            "42",
            "--project",
            "/repo/other",
        ],
        &env,
    );
    assert_eq!(mismatch.exit_code, 1);
    assert!(mismatch.stderr.contains("/repo/app"));

    // 6. Trigger text detail shows Board Topic for board_reply triggers.
    let (base, _) = serve_sequence(vec![HttpResponse::json(200, created)]);
    let trigger_detail = run_with_args_and_env(
        [
            "spark",
            "--base-url",
            base.as_str(),
            "trigger",
            "get",
            "trigger-112233445566",
            "--project",
            "/repo/app",
            "--text",
        ],
        &BTreeMap::new(),
    );
    assert_eq!(trigger_detail.exit_code, 0, "{}", trigger_detail.stderr);
    assert!(trigger_detail.stdout.contains("Source Type: board_reply\n"));
    assert!(trigger_detail.stdout.contains("Board Topic: #42\n"));

    // 7. Old-board safety: a disarmed plain follow (enabled: false + activation_error)
    // is NOT treated as already following; follow PATCHes enabled: true to re-arm on the
    // current board, and surfaces failure if the topic is missing there.
    let disarmed_old_board = serde_json::json!({
        "id": "trigger-oldboard1234",
        "revision": "rev-old",
        "name": "Follow board topic #42",
        "project_path": "/repo/app",
        "enabled": false,
        "source_type": "board_reply",
        "source": {"topic_id": 42},
        "action": {"mode": "conversation", "conversation_id": "conversation-repo-abc"},
        "state": {"activation_error": "Board mapping changed; re-enable to follow on the current board."}
    })
    .to_string();
    let rearmed_new_board = serde_json::json!({
        "id": "trigger-oldboard1234",
        "revision": "rev-old",
        "name": "Follow board topic #42",
        "project_path": "/repo/app",
        "enabled": true,
        "source_type": "board_reply",
        "source": {"topic_id": 42},
        "action": {"mode": "conversation", "conversation_id": "conversation-repo-abc"},
        "state": {}
    })
    .to_string();
    let conv_page = serde_json::json!({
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
    let (base, requests) = serve_sequence(vec![
        HttpResponse::json(200, conv_page.clone()),
        HttpResponse::json(200, format!("[{disarmed_old_board}]")),
        HttpResponse::json(200, rearmed_new_board),
    ]);
    let rearmed = run_with_args_and_env(
        [
            "spark",
            "--base-url",
            base.as_str(),
            "board",
            "follow",
            "42",
        ],
        &env,
    );
    assert_eq!(rearmed.exit_code, 0, "{}", rearmed.stderr);
    let rearmed_json: Value = serde_json::from_str(&rearmed.stdout).unwrap();
    assert_eq!(rearmed_json["already_following"], false);
    assert_eq!(rearmed_json["trigger_id"], "trigger-oldboard1234");
    let _ = requests.recv_timeout(Duration::from_secs(2)).unwrap();
    let _ = requests.recv_timeout(Duration::from_secs(2)).unwrap();
    let patch_req = requests.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(patch_req.method, "PATCH");
    assert_eq!(
        patch_req.path,
        "/workspace/api/triggers/trigger-oldboard1234?project_path=%2Frepo%2Fapp"
    );
    assert_eq!(
        serde_json::from_str::<Value>(&patch_req.body).unwrap(),
        serde_json::json!({"expected_revision": "rev-old", "enabled": true})
    );

    let failed_rearm = serde_json::json!({
        "id": "trigger-oldboard1234",
        "revision": "rev-old",
        "name": "Follow board topic #42",
        "project_path": "/repo/app",
        "enabled": false,
        "source_type": "board_reply",
        "source": {"topic_id": 42},
        "action": {"mode": "conversation", "conversation_id": "conversation-repo-abc"},
        "state": {"activation_error": "Board topic #42 was not found on the joined board."}
    })
    .to_string();
    let (base, _) = serve_sequence(vec![
        HttpResponse::json(200, conv_page),
        HttpResponse::json(200, format!("[{disarmed_old_board}]")),
        HttpResponse::json(200, failed_rearm),
    ]);
    let failed_rearm_out = run_with_args_and_env(
        [
            "spark",
            "--base-url",
            base.as_str(),
            "board",
            "follow",
            "42",
        ],
        &env,
    );
    assert_eq!(failed_rearm_out.exit_code, 1);
    assert!(failed_rearm_out.stderr.contains("trigger-oldboard1234"));
    assert!(failed_rearm_out
        .stderr
        .contains("Board topic #42 was not found on the joined board."));
}

#[test]
fn board_shared_binding_and_client_post_id_plans_and_text_views() {
    let no_project = BTreeMap::from([("SPARK_API_BASE_URL".into(), "http://127.0.0.1:9".into())]);
    let env = BTreeMap::from([
        ("SPARK_API_BASE_URL".into(), "http://127.0.0.1:9".into()),
        ("SPARK_PROJECT_PATH".into(), "/repo/local".into()),
    ]);

    // Missing project fails with usage error for join, leave, status.
    for args in [
        vec!["spark", "board", "join", "remote@mac"],
        vec!["spark", "board", "leave"],
        vec!["spark", "board", "status"],
    ] {
        let err = request_plan_with_args_env_and_stdin(args.clone(), &no_project, "").unwrap_err();
        assert_eq!(err.exit_code, 2, "{args:?}: {}", err.stderr);
    }

    // Invalid join targets and --environment bypass flags fail with usage error.
    for target in ["missing-at", "@mac", "proj@", "   @mac", "proj@   ", "@"] {
        let args = ["spark", "board", "join", target];
        let err = request_plan_with_args_env_and_stdin(args, &env, "").unwrap_err();
        assert_eq!(err.exit_code, 2, "{args:?}: {}", err.stderr);
    }
    let post = &[
        "spark",
        "board",
        "post",
        "--subject",
        "Hi",
        "--message",
        "Body",
    ][..];
    let reply = &["spark", "board", "reply", "1", "--message", "Body"][..];
    for command in [post, reply] {
        for key in ["bad id", "bad/id", "bad@id", "café", &"a".repeat(129)] {
            let args = [command, &["--client-post-id", key]].concat();
            let err = request_plan_with_args_env_and_stdin(args, &env, "").unwrap_err();
            assert_eq!(err.exit_code, 2, "{key}: {}", err.stderr);
        }
    }
    for command in [
        post,
        reply,
        &["spark", "board", "list"],
        &["spark", "board", "read", "1"],
        &["spark", "board", "status"],
        &["spark", "board", "leave"],
    ] {
        let args = [command, &["--environment", "mac"]].concat();
        let err = request_plan_with_args_env_and_stdin(args, &env, "").unwrap_err();
        assert_eq!(err.exit_code, 2, "{command:?}: {}", err.stderr);
    }

    // `spark board join` splits from the right and keeps remote project & selector untouched,
    // while normalizing explicit `--project .` locally.
    let join_plan = request_plan_with_args_env_and_stdin(
        [
            "spark",
            "board",
            "join",
            "/Users/alice@corp/my-repo@Office Mac",
            "--project",
            ".",
        ],
        &no_project,
        "",
    )
    .unwrap();
    assert_eq!(join_plan.method, HttpMethod::Put);
    assert_eq!(join_plan.path, "/workspace/api/board/binding");
    assert_eq!(
        join_plan.body,
        Some(serde_json::json!({
            "project_path": std::env::current_dir().unwrap().to_string_lossy(),
            "environment": "Office Mac",
            "project": "/Users/alice@corp/my-repo",
        }))
    );

    // Remote project name or relative-looking string is sent untouched.
    let join_name_plan = request_plan_with_args_env_and_stdin(
        ["spark", "board", "join", "spark-app@env-1234"],
        &env,
        "",
    )
    .unwrap();
    assert_eq!(
        join_name_plan.body,
        Some(serde_json::json!({
            "project_path": "/repo/local",
            "environment": "env-1234",
            "project": "spark-app",
        }))
    );

    let leave_plan =
        request_plan_with_args_env_and_stdin(["spark", "board", "leave"], &env, "").unwrap();
    assert_eq!(leave_plan.method, HttpMethod::Delete);
    assert_eq!(
        leave_plan.path,
        "/workspace/api/board/binding?project_path=%2Frepo%2Flocal"
    );
    assert_eq!(leave_plan.body, None);

    let status_plan =
        request_plan_with_args_env_and_stdin(["spark", "board", "status"], &env, "").unwrap();
    assert_eq!(status_plan.method, HttpMethod::Get);
    assert_eq!(
        status_plan.path,
        "/workspace/api/board/binding?project_path=%2Frepo%2Flocal"
    );
    assert_eq!(status_plan.body, None);

    // Valid `--client-post-id` (128 ASCII alnum/./-/_) is forwarded on post & reply.
    let max_id = format!("post_1.2-{}", "z".repeat(119));
    assert_eq!(max_id.len(), 128);
    let post_idempotent = request_plan_with_args_env_and_stdin(
        [
            "spark",
            "board",
            "post",
            "--subject",
            "Retryable",
            "--message",
            "Body",
            "--client-post-id",
            max_id.as_str(),
        ],
        &env,
        "",
    )
    .unwrap();
    assert_eq!(
        post_idempotent.body,
        Some(serde_json::json!({
            "project_path": "/repo/local",
            "subject": "Retryable",
            "message": "Body",
            "client_post_id": max_id,
        }))
    );

    let reply_idempotent = request_plan_with_args_env_and_stdin(
        [
            "spark",
            "board",
            "reply",
            "12",
            "--message",
            "Retry reply",
            "--client-post-id",
            "reply.retry_01-a",
            "--board-key",
            "host:/apps/shared",
        ],
        &env,
        "",
    )
    .unwrap();
    assert_eq!(
        reply_idempotent.body,
        Some(serde_json::json!({
            "project_path": "/repo/local",
            "message": "Retry reply",
            "client_post_id": "reply.retry_01-a",
            "board_key": "host:/apps/shared",
        }))
    );

    // End-to-end HTTP + `--text` rendering for join, status, leave, joined list/read, and duplicate replays.
    let (base, requests) = serve_sequence(vec![
        HttpResponse::json(
            200,
            r#"{"binding":{"environment_id":"env-host-1","project_path":"/srv/app\u001b[31m"},"can_post":true,"board_key":"remote:env-host-1:/srv/app"}"#,
        ),
        HttpResponse::json(
            200,
            r#"{"binding":{"environment_id":"env-host-1","project_path":"/srv/app"},"can_post":true,"board_key":"remote:env-host-1:/srv/app"}"#,
        ),
        HttpResponse::json(
            200,
            r#"{"binding":null,"can_post":true,"board_key":"local:/repo/local"}"#,
        ),
        HttpResponse::json(
            200,
            r#"{"binding":null,"can_post":true,"board_key":"local:/repo/local"}"#,
        ),
        HttpResponse::json(
            200,
            r#"{"topics":[],"has_more":false,"binding":{"environment_id":"env-host-1","project_path":"/srv/app"},"can_post":false,"board_key":"remote:env-host-1:/srv/app"}"#,
        ),
        HttpResponse::json(
            200,
            r#"{"topics":[{"id":10,"subject":"Shared plan","author":"amber-owl@env-host-1","created_at":"2026-12-19T10:00:00Z","updated_at":"2026-12-19T11:00:00Z","reply_count":1,"last_id":14}],"has_more":false,"binding":{"environment_id":"env-host-1","project_path":"/srv/app"},"can_post":true,"board_key":"remote:env-host-1:/srv/app"}"#,
        ),
        HttpResponse::json(
            200,
            r#"{"topic":{"id":10,"subject":"Shared plan","author":"user@env-host-1","created_at":"2026-12-19T10:00:00Z","updated_at":"2026-12-19T11:00:00Z","reply_count":1,"last_id":14},"message":"Opening","replies":[{"id":14,"author":"amber-owl@env-peer-2","created_at":"2026-12-19T11:00:00Z","message":"Reply"}],"has_more":false,"binding":{"environment_id":"env-host-1","project_path":"/srv/app"},"can_post":true,"board_key":"remote:env-host-1:/srv/app"}"#,
        ),
        HttpResponse::json(200, r#"{"id":15,"duplicate":true}"#),
        HttpResponse::json(
            200,
            r#"{"id":16,"notification_errors":[],"duplicate":true}"#,
        ),
    ]);
    let run_board = |args: &[&str]| {
        run_with_args_and_env(
            [&["spark", "--base-url", base.as_str()][..], args].concat(),
            &env,
        )
    };

    let joined = run_board(&["board", "join", "app@mac", "--text"]);
    assert_eq!(joined.exit_code, 0, "{}", joined.stderr);
    assert_eq!(
        joined.stdout,
        "Joined shared board /srv/app\\u{1b}[31m@env-host-1. Check topic IDs and re-enable any board follows.\n"
    );
    let join_req = requests.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(join_req.method, "PUT");
    assert_eq!(join_req.path, "/workspace/api/board/binding");

    let status_shared = run_board(&["board", "status", "--text"]);
    assert_eq!(status_shared.exit_code, 0, "{}", status_shared.stderr);
    assert_eq!(
        status_shared.stdout,
        "Board: shared (/srv/app@env-host-1)\nCan Post: true\nBoard Key: remote:env-host-1:/srv/app\n"
    );
    let _ = requests.recv_timeout(Duration::from_secs(2)).unwrap();

    let left = run_board(&["board", "leave", "--text"]);
    assert_eq!(left.exit_code, 0, "{}", left.stderr);
    assert_eq!(
        left.stdout,
        "Returned to the local board. Check topic IDs and re-enable any board follows.\n"
    );
    let leave_req = requests.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(leave_req.method, "DELETE");
    assert_eq!(
        leave_req.path,
        "/workspace/api/board/binding?project_path=%2Frepo%2Flocal"
    );

    let status_local = run_board(&["board", "status", "--text"]);
    assert_eq!(status_local.exit_code, 0, "{}", status_local.stderr);
    assert_eq!(
        status_local.stdout,
        "Board: local\nCan Post: true\nBoard Key: local:/repo/local\n"
    );
    let _ = requests.recv_timeout(Duration::from_secs(2)).unwrap();

    let empty_joined_list = run_board(&["board", "list", "--text"]);
    assert_eq!(
        empty_joined_list.exit_code, 0,
        "{}",
        empty_joined_list.stderr
    );
    assert_eq!(
        empty_joined_list.stdout,
        "Shared board: /srv/app@env-host-1 (read-only)\nNo board topics found.\n"
    );
    let _ = requests.recv_timeout(Duration::from_secs(2)).unwrap();

    let joined_list = run_board(&["board", "list", "--text"]);
    assert_eq!(joined_list.exit_code, 0, "{}", joined_list.stderr);
    assert!(joined_list
        .stdout
        .starts_with("Shared board: /srv/app@env-host-1\n#10 Shared plan\n"));
    assert!(joined_list.stdout.contains("by amber-owl@env-host-1"));
    let _ = requests.recv_timeout(Duration::from_secs(2)).unwrap();

    let joined_read = run_board(&["board", "read", "10", "--text"]);
    assert_eq!(joined_read.exit_code, 0, "{}", joined_read.stderr);
    assert!(joined_read
        .stdout
        .starts_with("Shared board: /srv/app@env-host-1\n#10 Shared plan\n"));
    assert!(joined_read.stdout.contains("by user@env-host-1"));
    assert!(joined_read.stdout.contains("amber-owl@env-peer-2:"));
    let _ = requests.recv_timeout(Duration::from_secs(2)).unwrap();

    let dup_post = run_board(&[
        "board",
        "post",
        "--subject",
        "Retryable",
        "--message",
        "Body",
        "--client-post-id",
        "post-1",
        "--text",
    ]);
    assert_eq!(dup_post.exit_code, 0, "{}", dup_post.stderr);
    assert_eq!(
        dup_post.stdout,
        "Topic #15 already posted (duplicate retry).\n"
    );
    let _ = requests.recv_timeout(Duration::from_secs(2)).unwrap();

    let dup_reply = run_board(&[
        "board",
        "reply",
        "15",
        "--message",
        "Body",
        "--client-post-id",
        "reply-1",
        "--text",
    ]);
    assert_eq!(dup_reply.exit_code, 0, "{}", dup_reply.stderr);
    assert_eq!(
        dup_reply.stdout,
        "Reply #16 to topic #15 already posted (duplicate retry).\n"
    );
}
