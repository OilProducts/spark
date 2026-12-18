use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

fn spark_bin() -> &'static str {
    env!("CARGO_BIN_EXE_spark")
}

#[test]
fn process_source_checkout_default_target_guard_remains_exit_one() {
    let output = Command::new(spark_bin())
        .args(["project", "list"])
        .env_clear()
        .output()
        .expect("run spark");

    assert_eq!(output.status.code(), Some(1));
    assert_eq!(String::from_utf8(output.stdout).expect("stdout utf8"), "");
    let stderr = String::from_utf8(output.stderr).expect("stderr utf8");
    assert!(stderr.starts_with(
        "{\"ok\": false, \"error\": \"Refusing to use default API target http://127.0.0.1:8000 from a source checkout"
    ));
    assert!(stderr.contains("before `spark project list`"));
}

#[test]
fn process_trigger_stdin_payload_errors_before_server_dispatch() {
    let mut child = Command::new(spark_bin())
        .args([
            "trigger",
            "create",
            "--project",
            "/repo",
            "--json",
            "-",
            "--base-url",
            "http://127.0.0.1:8010",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn spark");

    child
        .stdin
        .as_mut()
        .expect("stdin")
        .write_all(b"[]")
        .expect("write stdin");
    let output = child.wait_with_output().expect("wait spark");

    assert_eq!(output.status.code(), Some(1));
    assert_eq!(String::from_utf8(output.stdout).expect("stdout utf8"), "");
    assert_eq!(
        String::from_utf8(output.stderr).expect("stderr utf8"),
        "{\"ok\": false, \"error\": \"--json must be a JSON object.\", \"exit_code\": 1}\n"
    );
}

#[test]
fn process_api_token_is_sent_as_a_bearer_only_when_set() {
    for token in [Some("secret"), Some("  "), None] {
        for (args, response) in [
            (&["project", "list"][..], HttpResponse::json(200, r#"[]"#)),
            (
                &["conversation", "list"][..],
                HttpResponse::json(200, r#"{"rows":[]}"#),
            ),
        ] {
            let (base_url, requests) = serve_once(response);
            let mut command = Command::new(spark_bin());
            command
                .args(args)
                .args(["--base-url", base_url.as_str()])
                .env_clear();
            if let Some(token) = token {
                command.env("SPARK_API_TOKEN", token);
            }
            let output = command.output().expect("run spark");
            assert_eq!(output.status.code(), Some(0), "{args:?}: {output:?}");
            let request = requests
                .recv_timeout(Duration::from_secs(2))
                .expect("request");
            let expected = (token == Some("secret")).then(|| "Bearer secret".to_string());
            assert_eq!(request.authorization, expected, "{args:?} {token:?}");
        }
    }
}

/// `spark project list` with only `env`, at `--base-url` when given.
fn get_projects(base_url: Option<&str>, env: &[(&str, &str)]) -> std::process::Output {
    let mut command = Command::new(spark_bin());
    command
        .args(["project", "list"])
        .env_clear()
        .envs(env.iter().copied());
    if let Some(base_url) = base_url {
        command.args(["--base-url", base_url]);
    }
    command.output().expect("run spark")
}

fn projects_found() -> HttpResponse {
    HttpResponse::json(200, r#"[]"#)
}

#[test]
fn only_unmanaged_local_commands_read_the_owner_file() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("runtime/owner.token");
    std::fs::create_dir(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "local-secret").unwrap();
    let home_env = ("SPARK_HOME", home.path().to_str().unwrap());
    let (url, requests) = serve_once(projects_found());
    assert!(get_projects(Some(&url), &[home_env]).status.success());
    assert_eq!(
        requests.recv().unwrap().authorization.as_deref(),
        Some("Bearer local-secret")
    );

    // An attempted read would fail even if the command discarded the credential.
    std::fs::write(&path, [0xff]).unwrap();
    for (key, value) in [
        ("SPARK_RUN_ID", "run"),
        ("SPARK_CONVERSATION_HANDLE", "amber-anchor"),
        ("SPARK_AGENT_API_TOKEN", ""),
        ("SPARK_AGENT_API_ORIGIN", ""),
        ("SPARK_AGENT_LOOPBACK_URL", ""),
        ("SPARK_API_TOKEN", ""),
    ] {
        let (url, requests) = serve_once(projects_found());
        assert!(
            get_projects(Some(&url), &[home_env, (key, value)])
                .status
                .success(),
            "{key}"
        );
        assert_eq!(requests.recv().unwrap().authorization, None);
    }
}

#[test]
fn process_automatic_bearer_goes_only_to_its_pinned_origin() {
    // The pinned origin, with `{port}` the target's; the automatic and manual
    // bearers; and the one the target receives.
    for (origin, automatic, manual, received) in [
        ("http://127.0.0.1:{port}", "auto", "manual", "auto"),
        ("http://127.0.0.1:{port}/", "auto", "", "auto"),
        ("http://localhost:{port}", "auto", "manual", "manual"),
        ("https://127.0.0.1:{port}", "auto", "manual", "manual"),
        ("http://127.0.0.1:1", "auto", "manual", "manual"),
        ("http://localhost:{port}", "auto", "", ""),
    ] {
        for flag in [true, false] {
            let (target, requests) = serve_once(projects_found());
            let port = target.rsplit(':').next().expect("port");
            let origin = origin.replace("{port}", port);
            // The flag wins over a different environment target.
            let env_target: &str = if flag { "http://127.0.0.1:1" } else { &target };
            let output = get_projects(
                flag.then_some(target.as_str()),
                &[
                    ("SPARK_API_BASE_URL", env_target),
                    ("SPARK_AGENT_API_ORIGIN", &origin),
                    ("SPARK_AGENT_API_TOKEN", automatic),
                    ("SPARK_API_TOKEN", manual),
                ],
            );
            assert_eq!(output.status.code(), Some(0), "{origin} {output:?}");
            let request = requests
                .recv_timeout(Duration::from_secs(2))
                .expect("request");
            let expected = (!received.is_empty()).then(|| format!("Bearer {received}"));
            assert_eq!(
                request.authorization, expected,
                "{origin} {automatic:?} {manual:?} flag={flag}"
            );
        }
    }
}

#[test]
fn process_managed_requests_fail_on_a_redirect_without_following_it() {
    let elsewhere = TcpListener::bind("127.0.0.1:0").expect("bind");
    let location = format!("http://{}/elsewhere", elsewhere.local_addr().expect("addr"));
    let (target, requests) = serve_once(HttpResponse::redirect(&location));
    let output = get_projects(
        Some(target.as_str()),
        &[
            ("SPARK_AGENT_API_TOKEN", "auto-secret"),
            ("SPARK_AGENT_API_ORIGIN", &target),
        ],
    );
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8(output.stderr).expect("stderr utf8");
    assert!(stderr.contains("does not follow redirects"), "{stderr}");
    assert!(stderr.contains("\"status_code\": 302"), "{stderr}");
    assert!(!stderr.contains("auto-secret"), "{stderr}");
    let request = requests
        .recv_timeout(Duration::from_secs(2))
        .expect("request");
    assert_eq!(request.authorization.as_deref(), Some("Bearer auto-secret"));
    assert_no_pending_connection(&elsewhere);
}

#[test]
fn process_managed_requests_skip_the_proxy_a_manual_bearer_uses() {
    let (proxy, proxied) = serve_once(projects_found());
    let proxy_env = [
        ("HTTP_PROXY", proxy.as_str()),
        ("http_proxy", proxy.as_str()),
        ("NO_PROXY", ""),
        ("no_proxy", ""),
    ];
    let with_proxy =
        |env: &[(&'static str, &str)]| get_projects(None, &[&proxy_env[..], env].concat());

    let (target, requests) = serve_once(projects_found());
    let output = with_proxy(&[
        ("SPARK_API_BASE_URL", &target),
        ("SPARK_AGENT_API_ORIGIN", &target),
        ("SPARK_AGENT_API_TOKEN", "auto"),
    ]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let request = requests
        .recv_timeout(Duration::from_secs(2))
        .expect("direct");
    assert_eq!(request.authorization.as_deref(), Some("Bearer auto"));

    assert!(
        proxied.try_recv().is_err(),
        "a managed request used the proxy"
    );

    let output = with_proxy(&[
        ("SPARK_API_BASE_URL", "http://127.0.0.1:1"),
        ("SPARK_AGENT_API_ORIGIN", &target),
        ("SPARK_AGENT_API_TOKEN", "auto"),
        ("SPARK_API_TOKEN", "manual"),
    ]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let request = proxied
        .recv_timeout(Duration::from_secs(2))
        .expect("proxied");
    assert_eq!(request.path, "http://127.0.0.1:1/workspace/api/projects");
    assert_eq!(request.authorization.as_deref(), Some("Bearer manual"));
}

#[test]
fn process_managed_agent_missing_credentials_never_calls_loopback() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let target = format!("http://{}", listener.local_addr().unwrap());
    for (origin, token, companion) in [
        (target.as_str(), "", ""),
        (target.as_str(), " ", target.as_str()),
        ("http://192.0.2.1:8000", "", target.as_str()),
        ("invalid", "secret", ""),
    ] {
        for flag in [None, Some(target.as_str())] {
            let output = get_projects(
                flag,
                &[
                    ("SPARK_API_BASE_URL", origin),
                    ("SPARK_AGENT_API_ORIGIN", origin),
                    ("SPARK_AGENT_API_TOKEN", token),
                    ("SPARK_AGENT_LOOPBACK_URL", companion),
                ],
            );
            assert_eq!(output.status.code(), Some(1));
            assert!(String::from_utf8_lossy(&output.stderr).contains("SPARK_AGENT_API_TOKEN"));
        }
    }
    assert_no_pending_connection(&listener);
}

fn conversation_lookup_reply() -> String {
    let body = r#"{"rows":[{"kind":"conversation","id":"c-1","payload":{"handle":"amber-owl","project_path":"/repo"}}]}"#;
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    )
}

#[test]
fn process_answer_by_request_id_with_a_lost_response_is_reported_unknown_and_not_resent() {
    let command = [
        "conversation",
        "answer",
        "amber-owl",
        "--request",
        "req-1",
        "--answers",
        r#"{"q1":"yes"}"#,
    ];
    let path = "/workspace/api/conversations/c-1/request-user-input/req-1/answer";
    let check_command = "spark conversation read amber-owl --text";
    // Closes without responding, or sends a success or error status and
    // drops the body.
    let replies: [&[u8]; 3] = [
        b"",
        b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\r\n{\"ans",
        b"HTTP/1.1 502 Bad Gateway\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\r\n{\"det",
    ];
    for reply in replies {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind test server");
        let base_url = format!("http://{}", listener.local_addr().expect("local addr"));
        let lookup_reply = conversation_lookup_reply();
        let server = thread::spawn(move || {
            let (mut stream, _addr) = listener.accept().expect("accept lookup");
            let _lookup = read_http_request(&mut stream);
            stream
                .write_all(lookup_reply.as_bytes())
                .expect("write lookup");
            drop(stream);

            let (mut stream, _addr) = listener.accept().expect("accept answer");
            let request = read_http_request(&mut stream);
            stream.write_all(reply).expect("write reply");
            drop(stream);
            (listener, request)
        });

        let output = Command::new(spark_bin())
            .args(command)
            .args(["--base-url", base_url.as_str()])
            .env_clear()
            .output()
            .expect("run spark");

        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let stderr = String::from_utf8(output.stderr).expect("stderr utf8");
        assert!(stderr.contains("outcome is unknown"), "{stderr}");
        assert!(stderr.contains("it was not resent"), "{stderr}");
        assert!(stderr.contains(check_command), "{stderr}");
        let (listener, request) = server.join().expect("server");
        assert_eq!(request.method, "POST");
        assert_eq!(request.path, path);
        assert_eq!(
            serde_json::from_str::<Value>(&request.body).expect("request JSON"),
            serde_json::json!({"project_path": "/repo", "answers": {"q1": "yes"}})
        );
        assert_no_pending_connection(&listener);
    }
}

#[test]
fn process_answer_by_request_id_does_not_follow_a_redirect() {
    let command = [
        "conversation",
        "answer",
        "amber-owl",
        "--request",
        "req-1",
        "--answers",
        r#"{"q1":"yes"}"#,
    ];
    let check_command = "spark conversation read amber-owl --text";
    for status in ["307 Temporary Redirect", "308 Permanent Redirect"] {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind test server");
        let base_url = format!("http://{}", listener.local_addr().expect("local addr"));
        let lookup_reply = conversation_lookup_reply();
        // Following would POST the answer again, to this same server.
        let reply = format!(
            "HTTP/1.1 {status}\r\nLocation: {base_url}/again\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        let server = thread::spawn(move || {
            let (mut stream, _addr) = listener.accept().expect("accept lookup");
            let _lookup = read_http_request(&mut stream);
            stream
                .write_all(lookup_reply.as_bytes())
                .expect("write lookup");
            drop(stream);

            let (mut stream, _addr) = listener.accept().expect("accept answer");
            let request = read_http_request(&mut stream);
            stream.write_all(reply.as_bytes()).expect("write reply");
            drop(stream);
            (listener, request)
        });

        let output = Command::new(spark_bin())
            .args(command)
            .args(["--base-url", base_url.as_str()])
            .env_clear()
            .output()
            .expect("run spark");

        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let stderr = String::from_utf8(output.stderr).expect("stderr utf8");
        assert!(stderr.contains(status), "{stderr}");
        assert!(stderr.contains("does not follow redirects"), "{stderr}");
        assert!(stderr.contains("it was not resent"), "{stderr}");
        assert!(stderr.contains(check_command), "{stderr}");
        let (listener, request) = server.join().expect("server");
        assert_eq!(request.method, "POST");
        assert_no_pending_connection(&listener);
    }
}

#[test]
fn process_answer_by_request_id_reports_a_complete_rejection_as_usual() {
    let command = [
        "conversation",
        "answer",
        "amber-owl",
        "--request",
        "req-1",
        "--answers",
        r#"{"q1":"yes"}"#,
    ];
    let (base_url, requests) = serve_sequence(vec![
        HttpResponse::json(
            200,
            r#"{"rows":[{"kind":"conversation","id":"c-1","payload":{"handle":"amber-owl","project_path":"/repo"}}]}"#,
        ),
        HttpResponse::json(409, r#"{"detail":"Question q1 is already answered."}"#),
    ]);
    let output = Command::new(spark_bin())
        .args(command)
        .args(["--base-url", base_url.as_str()])
        .env_clear()
        .output()
        .expect("run spark");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8(output.stderr).expect("stderr utf8");
    assert!(
        stderr.contains("Question q1 is already answered."),
        "{stderr}"
    );
    assert!(!stderr.contains("outcome is unknown"), "{stderr}");
    requests
        .recv_timeout(Duration::from_secs(2))
        .expect("lookup");
    requests
        .recv_timeout(Duration::from_secs(2))
        .expect("answer");
}

#[test]
fn process_environment_show_and_discovery_hit_expected_routes() {
    let cases: &[(&[&str], &str, &str)] = &[
        (
            &["environment", "show"],
            "/environment",
            r#"{"environment_id":"env-a","display_name":"A","protocol_version":2}"#,
        ),
        (
            &["environment", "link", "projects", "env-b"],
            "/workspace/api/environments/links/env-b/projects",
            r#"{"projects":[]}"#,
        ),
    ];

    for &(args, expected_path, body) in cases {
        let (base_url, requests) = serve_once(HttpResponse::json(200, body));
        let output = Command::new(spark_bin())
            .args(args)
            .args(["--base-url", base_url.as_str()])
            .env_clear()
            .output()
            .expect("run spark");
        assert_eq!(output.status.code(), Some(0), "{args:?}: {output:?}");
        let request = requests
            .recv_timeout(Duration::from_secs(2))
            .expect("request");
        assert_eq!(request.method, "GET", "{args:?}");
        assert_eq!(request.path, expected_path, "{args:?}");
    }
}

#[test]
fn process_discovery_views_exit_nonzero_on_a_success_they_cannot_read() {
    let plain = || HttpResponse {
        status: 200,
        content_type: "text/plain",
        body: "all good".into(),
    };
    let cases: &[(&[&str], HttpResponse, &str)] = &[
        (
            &["project", "list", "--text"],
            plain(),
            "body that is not JSON",
        ),
        (
            &["project", "list", "--text"],
            HttpResponse::json(200, "null"),
            "JSON this command cannot read: null",
        ),
        (
            &["conversation", "list", "--text"],
            HttpResponse::json(200, r#"{"conversations":[]}"#),
            "JSON this command cannot read",
        ),
        (&["inbox", "--text"], plain(), "body that is not JSON"),
        (
            &["models", "--text"],
            HttpResponse::json(200, "null"),
            "JSON this command cannot read",
        ),
    ];
    for (args, response, says) in cases {
        let (base_url, _requests) = serve_once(response.clone());
        let output = Command::new(spark_bin())
            .args(*args)
            .args(["--base-url", base_url.as_str()])
            .env_clear()
            .output()
            .expect("run spark");
        assert_eq!(output.status.code(), Some(1), "{args:?}: {output:?}");
        assert!(output.stdout.is_empty(), "{args:?}: {output:?}");
        let error = stderr_error(&output);
        assert!(error.contains(says), "{args:?}: {error}");
    }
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

    /// A 302 whose body is its `Location`.
    fn redirect(location: &str) -> Self {
        Self {
            status: 302,
            content_type: "text/plain",
            body: location.to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CapturedRequest {
    method: String,
    path: String,
    body: String,
    authorization: Option<String>,
}

fn serve_once(response: HttpResponse) -> (String, mpsc::Receiver<CapturedRequest>) {
    serve_sequence(vec![response])
}

/// Answers one connection per response, in order.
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
                404 => "Not Found",
                _ => "OK",
            };
            let location = if response.status == 302 {
                format!("Location: {}\r\n", response.body)
            } else {
                String::new()
            };
            let wire_response = format!(
                "HTTP/1.1 {} {}\r\n{location}Content-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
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

/// Fails if a client connected to `listener` and was never accepted.
fn assert_no_pending_connection(listener: &TcpListener) {
    listener.set_nonblocking(true).expect("nonblocking");
    assert_eq!(
        listener.accept().map(|_| ()).map_err(|error| error.kind()),
        Err(std::io::ErrorKind::WouldBlock),
        "the CLI sent another request"
    );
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
    let authorization = header_value(&headers, "authorization").map(str::to_string);
    CapturedRequest {
        method,
        path,
        body,
        authorization,
    }
}

fn header_end(bytes: &[u8]) -> Option<usize> {
    bytes.windows(4).position(|window| window == b"\r\n\r\n")
}

fn header_value<'a>(headers: &'a str, name: &str) -> Option<&'a str> {
    headers.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.eq_ignore_ascii_case(name).then(|| value.trim())
    })
}

fn content_length(headers: &str) -> usize {
    header_value(headers, "content-length")
        .and_then(|value| value.parse().ok())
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
fn installed_cli_reads_persisted_target_and_preserves_explicit_target_precedence() {
    // Hard-link beside the build so no writable copy exists for a concurrent
    // spawn to inherit (exec would hit ETXTBSY), even with TMPDIR on another mount.
    let temp = tempfile::tempdir_in(std::path::Path::new(spark_bin()).parent().unwrap()).unwrap();
    let bin = temp.path().join("package/bin/spark");
    fs::create_dir_all(bin.parent().unwrap()).unwrap();
    fs::hard_link(spark_bin(), &bin).unwrap();
    let home = temp.path().join("home");
    fs::create_dir_all(home.join("config")).unwrap();
    for source in ["persisted", "environment", "flag"] {
        let (target, requests) = serve_once(HttpResponse::json(200, r#"{"preferences":{}}"#));
        let persisted = if source == "persisted" {
            &target
        } else {
            "http://127.0.0.1:1"
        };
        fs::write(
            home.join("config/spark.toml"),
            format!("[connections]\nclient_api_base_url = '{persisted}'\n"),
        )
        .unwrap();
        let mut command = Command::new(&bin);
        command
            .args(["settings", "get"])
            .env_clear()
            .env("SPARK_HOME", &home);
        if source == "environment" {
            command.env("SPARK_API_BASE_URL", format!(" {target} "));
        }
        if source == "flag" {
            command.env("SPARK_API_BASE_URL", "http://127.0.0.1:1");
            command.args(["--base-url", target.as_str()]);
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            requests.recv_timeout(Duration::from_secs(2)).unwrap().path,
            "/workspace/api/settings"
        );
    }
    // The source binary must still require an explicit target even with a saved one.
    let rejected = Command::new(spark_bin())
        .args(["settings", "get"])
        .env_clear()
        .env("SPARK_HOME", &home)
        .output()
        .unwrap();
    assert!(!rejected.status.success());
    assert!(
        String::from_utf8_lossy(&rejected.stderr).contains("Refusing to use default API target")
    );
}

/// Runs spark with `stdin` on its standard input.
fn spark_with_stdin(args: &[&str], stdin: &str) -> std::process::Output {
    let mut child = Command::new(spark_bin())
        .args(args)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn spark");
    // A command that never reads stdin may exit before this write lands.
    let _ = child
        .stdin
        .take()
        .expect("stdin")
        .write_all(stdin.as_bytes());
    child.wait_with_output().expect("wait spark")
}

fn stderr_error(output: &std::process::Output) -> String {
    let error: Value = serde_json::from_slice(&output.stderr).expect("stderr json");
    error["error"].as_str().expect("error text").to_string()
}

#[test]
fn process_json_flags_take_inline_json_a_file_or_stdin() {
    let input = r#"{"k":{"v":1}}"#;
    let file = temp_dir("json-input").join("input.json");
    fs::write(&file, input).expect("write input");
    let file = file.to_str().expect("utf8 path");
    let cases: [(&[&str], &str, &str); 3] = [
        (&["trigger", "create", "--project", "/repo"], "--json", "/k"),
        (&["settings", "validate"], "--json", "/k"),
        (&["settings", "set"], "--json", "/k"),
    ];
    for (command, flag, pointer) in cases {
        for value in [input, file, "-"] {
            let (base_url, requests) = serve_once(HttpResponse::json(200, "{}"));
            let output = spark_with_stdin(
                &[command, &[flag, value, "--base-url", &base_url]].concat(),
                input,
            );
            assert_eq!(output.status.code(), Some(0), "{flag} {value}: {output:?}");
            let request = requests
                .recv_timeout(Duration::from_secs(2))
                .expect("request");
            let body: Value = serde_json::from_str(&request.body).expect("request JSON");
            assert_eq!(
                body.pointer(pointer),
                Some(&serde_json::json!({"v": 1})),
                "{flag} {value}: {body}"
            );
        }
    }
}
