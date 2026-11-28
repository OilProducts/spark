use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use serde_json::{json, Value};

#[test]
fn serve_binary_process_exposes_product_shell_and_mount_boundaries() {
    let temp = tempfile::tempdir().expect("tempdir");
    let ui_dir = temp.path().join("ui");
    let assets_dir = ui_dir.join("assets");
    fs::create_dir_all(&assets_dir).expect("assets");
    fs::write(
        ui_dir.join("index.html"),
        "<!doctype html><div id=\"root\">process ui</div>\n",
    )
    .expect("index");
    fs::write(
        assets_dir.join("compat-app.js"),
        "window.__sparkProcessAsset = true;\n",
    )
    .expect("script");
    fs::write(
        assets_dir.join("spark-app-icon.png"),
        b"spark-process-favicon\n",
    )
    .expect("favicon");

    let server = RunningServer::start(temp.path(), &ui_dir);

    let index = http_get(server.port, "/");
    assert_eq!(index.status, 200);
    assert_eq!(
        index.header("content-type"),
        Some("text/html; charset=utf-8")
    );
    assert_eq!(
        index.body_text(),
        "<!doctype html><div id=\"root\">process ui</div>\n"
    );

    let script = http_get(server.port, "/assets/compat-app.js");
    assert_eq!(script.status, 200);
    assert_eq!(
        script.header("content-type"),
        Some("text/javascript; charset=utf-8")
    );
    assert_eq!(script.body_text(), "window.__sparkProcessAsset = true;\n");

    let favicon = http_get(server.port, "/favicon.ico");
    assert_eq!(favicon.status, 200);
    assert_eq!(favicon.header("content-type"), Some("image/png"));
    assert_eq!(favicon.body, b"spark-process-favicon\n");

    let workspace_base = http_get(server.port, "/workspace");
    let expected_workspace_location = format!("http://127.0.0.1:{}/workspace/", server.port);
    assert_eq!(workspace_base.status, 307);
    assert_eq!(
        workspace_base.header("location"),
        Some(expected_workspace_location.as_str())
    );
    assert!(workspace_base.header("content-type").is_none());
    assert!(workspace_base.body.is_empty());

    // A Host that does not name the listener gets no tokenless redirect.
    let foreign_host =
        try_http_get_with_host(server.port, "/workspace", "testserver").expect("HTTP response");
    assert_eq!(foreign_host.status, 401);
    assert!(foreign_host.header("location").is_none());

    let workspace_slash = http_get(server.port, "/workspace/");
    assert_eq!(workspace_slash.status, 404);
    assert_eq!(
        workspace_slash.header("content-type"),
        Some("application/json")
    );
    assert_eq!(workspace_slash.body_text(), r#"{"detail":"Not Found"}"#);

    let attractor_base = http_get(server.port, "/attractor");
    let expected_attractor_location = format!("http://127.0.0.1:{}/attractor/", server.port);
    assert_eq!(attractor_base.status, 307);
    assert_eq!(
        attractor_base.header("location"),
        Some(expected_attractor_location.as_str())
    );
    assert!(attractor_base.header("content-type").is_none());
    assert!(attractor_base.body.is_empty());

    let attractor_slash = http_get(server.port, "/attractor/");
    assert_eq!(attractor_slash.status, 404);
    assert_eq!(
        attractor_slash.header("content-type"),
        Some("application/json")
    );
    assert_eq!(attractor_slash.body_text(), r#"{"detail":"Not Found"}"#);

    let api_missing = http_get(server.port, "/workspace/api/missing");
    assert_eq!(api_missing.status, 404);
    assert_eq!(api_missing.header("content-type"), Some("application/json"));
    assert_eq!(api_missing.body_text(), r#"{"detail":"Not Found"}"#);
    assert!(!api_missing.body_text().contains("process ui"));
}

/// A specific non-loopback bind serves the public shell there and requires a
/// bearer on protected routes, even from this machine. The printed loopback
/// companion serves the owner without one, at the same port when it is free.
/// The local agents' token is replaced on each such start and cleared when
/// the server starts on loopback.
#[test]
fn a_specific_non_loopback_bind_serves_the_owner_on_a_loopback_companion() {
    let Some(ip) = local_non_loopback_ip() else {
        eprintln!("skipped: this machine has no non-loopback address");
        return;
    };
    let temp = tempfile::tempdir().expect("tempdir");
    let ui_dir = temp.path().join("ui");
    fs::create_dir_all(&ui_dir).expect("ui");
    fs::write(ui_dir.join("index.html"), "companion ui\n").expect("index");
    let data_dir = temp.path().join("spark-home");
    let agent_token = || {
        let database = rusqlite::Connection::open(data_dir.join("state.sqlite3")).expect("state");
        let token: Vec<String> = database
            .prepare("SELECT token_sha256 FROM peer_tokens WHERE token_id = 'spark-agent'")
            .expect("query")
            .query_map([], |row| row.get(0))
            .expect("rows")
            .collect::<Result<_, _>>()
            .expect("token");
        token
    };

    let (mut server, lines) = serve_on(temp.path(), &ui_dir, &ip.to_string(), 0);
    let agent_url = startup_url(&lines, "Spark agent base URL ");
    let local_ui = startup_url(&lines, "Spark local UI ");
    let primary = agent_url
        .trim_start_matches("http://")
        .parse()
        .expect("primary");
    let companion: SocketAddr = local_ui
        .trim_start_matches("http://")
        .parse()
        .expect("companion");
    assert_eq!(
        agent_url,
        format!("http://{}", SocketAddr::new(ip, companion.port()))
    );
    assert!(companion.ip().is_loopback());

    let shell = http_to(primary, "GET", "/", None);
    assert_eq!(
        (shell.status, shell.body_text()),
        (200, "companion ui\n".to_string())
    );
    let descriptor = http_to(primary, "GET", "/environment", None);
    let environment_id = serde_json::from_slice::<Value>(&descriptor.body).expect("descriptor")
        ["environment_id"]
        .clone();
    let protected = http_to(primary, "GET", "/workspace/api/projects", None);
    assert_eq!(protected.status, 401);
    assert_eq!(
        http_to(companion, "GET", "/workspace/api/projects", None).status,
        200
    );
    let code = http_to(
        companion,
        "POST",
        "/workspace/api/environment/pairing-codes",
        Some("{}"),
    );
    assert_eq!(code.status, 200);
    let code: Value = serde_json::from_slice(&code.body).expect("code");
    assert_eq!(code["environment_id"], environment_id);
    let first = agent_token();
    assert_eq!(first.len(), 1);
    server.kill().expect("stop");
    server.wait().expect("reap");

    // With the loopback port taken, the companion takes a free one, and
    // only a Host naming that port is the owner's.
    let taken = std::net::TcpListener::bind((companion.ip(), 0)).expect("occupy");
    let port = taken.local_addr().expect("taken").port();
    let (mut server, lines) = serve_on(temp.path(), &ui_dir, &ip.to_string(), port);
    let companion: SocketAddr = startup_url(&lines, "Spark local UI ")
        .trim_start_matches("http://")
        .parse()
        .expect("companion");
    assert_ne!(companion.port(), port);
    assert_eq!(
        http_to(companion, "GET", "/workspace/api/projects", None).status,
        200
    );
    let stale_host = format!("{}:{port}", companion.ip());
    let stale = http_with_host(
        companion,
        "GET",
        "/workspace/api/projects",
        &stale_host,
        None,
    );
    assert_eq!(stale.status, 401);
    let second = agent_token();
    assert_eq!(second.len(), 1);
    assert_ne!(second, first);
    server.kill().expect("stop");
    server.wait().expect("reap");
    drop(taken);

    let (mut server, lines) = serve_on(temp.path(), &ui_dir, "127.0.0.1", 0);
    assert!(lines
        .iter()
        .all(|line| !line.starts_with("Spark local UI ")));
    assert_eq!(agent_token(), Vec::<String>::new());
    server.kill().expect("stop");
    server.wait().expect("reap");
}

/// The address this machine would send from, if it has a route off-host;
/// connecting a UDP socket sends nothing.
fn local_non_loopback_ip() -> Option<std::net::IpAddr> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_loopback() && !ip.is_unspecified()).then_some(ip)
}

/// Starts `serve` on `host:port` and returns its startup lines, through the
/// one saying it is listening.
fn serve_on(root: &Path, ui_dir: &Path, host: &str, port: u16) -> (Child, Vec<String>) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_spark-server"))
        .env("HOME", root)
        .args([
            "serve",
            "--host",
            host,
            "--port",
            &port.to_string(),
            "--data-dir",
        ])
        .arg(root.join("spark-home"))
        .arg("--ui-dir")
        .arg(ui_dir)
        .current_dir(repo_root())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn spark-server serve");
    let stdout = BufReader::new(child.stdout.take().expect("server stdout"));
    let (sender, started) = mpsc::channel();
    thread::spawn(move || {
        let mut lines = Vec::new();
        for line in stdout.lines().map_while(Result::ok) {
            let listening = line.starts_with("Spark server listening");
            lines.push(line);
            if listening {
                let _ = sender.send(lines);
                return;
            }
        }
    });
    match started.recv_timeout(Duration::from_secs(180)) {
        Ok(lines) => (child, lines),
        Err(error) => {
            let _ = child.kill();
            let mut stderr = String::new();
            if let Some(mut stream) = child.stderr.take() {
                let _ = stream.read_to_string(&mut stderr);
            }
            panic!("spark-server did not start on {host}:{port} ({error}): {stderr}");
        }
    }
}

fn startup_url(lines: &[String], prefix: &str) -> String {
    lines
        .iter()
        .find_map(|line| line.strip_prefix(prefix))
        .unwrap_or_else(|| panic!("no {prefix:?} line in {lines:?}"))
        .to_string()
}

fn http_to(address: SocketAddr, method: &str, path: &str, body: Option<&str>) -> HttpResponse {
    http_with_host(address, method, path, &address.to_string(), body)
}

fn http_with_host(
    address: SocketAddr,
    method: &str,
    path: &str,
    host: &str,
    body: Option<&str>,
) -> HttpResponse {
    let mut stream = TcpStream::connect(address).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(60)))
        .expect("read timeout");
    let body = body.unwrap_or_default();
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .expect("request");
    let mut bytes = Vec::new();
    stream.read_to_end(&mut bytes).expect("response");
    parse_http_response(&bytes).expect("http response")
}

/// Help prints and exits: it never writes to the Spark home it inherited,
/// and never reaches a command's own side effects.
#[test]
fn subcommand_help_writes_nothing() {
    for (args, usage) in [
        (vec!["serve", "--help"], "usage: spark-server serve"),
        (vec!["serve", "-h"], "usage: spark-server serve"),
        (vec!["init", "--help"], "usage: spark-server init"),
        (
            vec!["service", "install", "--help"],
            "usage: spark-server service",
        ),
    ] {
        let temp = tempfile::tempdir().expect("tempdir");
        let spark_home = temp.path().join("spark-home");
        let output = Command::new(env!("CARGO_BIN_EXE_spark-server"))
            .args(&args)
            .env("HOME", temp.path())
            .env("SPARK_HOME", &spark_home)
            .current_dir(temp.path())
            .output()
            .expect("run spark-server");
        assert_eq!(output.status.code(), Some(0), "{args:?}");
        let stdout = String::from_utf8(output.stdout).expect("stdout utf8");
        assert!(stdout.starts_with(usage), "{args:?}: {stdout}");
        let written = fs::read_dir(temp.path())
            .expect("list temp")
            .map(|entry| entry.expect("entry").path())
            .collect::<Vec<_>>();
        assert_eq!(written, Vec::<PathBuf>::new(), "{args:?} wrote files");
    }
}

/// One server per Spark home: a second process on the same home fails
/// before serving, an independent home is unaffected, and the home opens
/// again once its server is gone.
#[test]
fn a_second_serve_process_on_one_home_exits_before_serving() {
    let temp = tempfile::tempdir().expect("tempdir");
    let other = tempfile::tempdir().expect("other home");
    let ui_dir = temp.path().join("ui");
    fs::create_dir_all(&ui_dir).expect("ui dir");
    fs::write(ui_dir.join("index.html"), "<!doctype html>\n").expect("ui index");
    let first = RunningServer::start(temp.path(), &ui_dir);

    let mut second = Command::new(env!("CARGO_BIN_EXE_spark-server"))
        .env("HOME", temp.path())
        .args([
            "serve",
            "--host",
            "127.0.0.1",
            "--port",
            "0",
            "--data-dir",
            &temp.path().join("spark-home").to_string_lossy(),
            "--ui-dir",
            &ui_dir.to_string_lossy(),
        ])
        .current_dir(repo_root())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn second server");
    let status = (0..3600)
        .find_map(|_| {
            let status = second.try_wait().expect("poll second server");
            if status.is_none() {
                thread::sleep(Duration::from_millis(50));
            }
            status
        })
        .unwrap_or_else(|| {
            let _ = second.kill();
            panic!("the second server kept running");
        });
    let mut stderr = String::new();
    second
        .stderr
        .take()
        .expect("stderr")
        .read_to_string(&mut stderr)
        .expect("read stderr");
    assert!(!status.success());
    assert!(
        stderr.contains("Unable to initialize Spark server")
            && stderr.contains("Another Spark server"),
        "{stderr}"
    );
    // It exited without ever announcing an address to serve on.
    let mut stdout = String::new();
    second
        .stdout
        .take()
        .expect("stdout")
        .read_to_string(&mut stdout)
        .expect("read stdout");
    assert_eq!(stdout, "");
    assert_eq!(http_get(first.port, "/").status, 200);

    let independent = RunningServer::start(other.path(), &ui_dir);
    assert_eq!(http_get(independent.port, "/").status, 200);

    drop(first);
    let restarted = RunningServer::start(temp.path(), &ui_dir);
    assert_eq!(http_get(restarted.port, "/").status, 200);
}

#[test]
fn serve_binary_recovers_a_recursive_run_tree_after_process_kill() {
    let temp = tempfile::tempdir().expect("tempdir");
    let ui_dir = temp.path().join("ui");
    let project_dir = temp.path().join("project");
    // Serve rewrites the bundled library, so the flows live in the project's org.
    let flows_dir = spark_common::project::definitions_dir(&project_dir).join("flows");
    fs::create_dir_all(&ui_dir).expect("ui dir");
    fs::create_dir_all(&project_dir).expect("project dir");
    fs::write(ui_dir.join("index.html"), "<!doctype html>\n").expect("ui index");
    write_flow(&flows_dir, "root", nested_flow("root", "branch", "child"));
    write_flow(&flows_dir, "child", nested_flow("child", "branch", "leaf"));
    write_flow(&flows_dir, "leaf", gate_flow());

    let mut server = RunningServer::start(temp.path(), &ui_dir);
    let launch = http_json(
        server.port,
        "POST",
        "/attractor/pipelines",
        &json!({
            "run_id": "process-tree-root",
            "flow_name": "root",
            "llm_provider": "codex",
            "model": "test-model",
            "working_directory": project_dir,
            "project_path": project_dir,
        }),
    );
    assert_eq!(launch.status, 200, "{}", launch.body_text());

    let data_dir = temp.path().join("spark-home");
    let before = wait_for_tree(&data_dir, |records| {
        records.len() == 3 && records.iter().any(|record| record["status"] == "waiting")
    });
    let before_ids = lineage_ids(&before);
    assert_eq!(before_ids.len(), 3, "expected root, child, and grandchild");

    server.stop();
    server = RunningServer::start(temp.path(), &ui_dir);

    let recovered = wait_for_tree(&data_dir, |records| {
        records.len() == 3 && records.iter().any(|record| record["status"] == "waiting")
    });
    assert_eq!(
        lineage_ids(&recovered),
        before_ids,
        "recovery must be in place"
    );
    let leaf_id = recovered
        .iter()
        .find(|record| {
            record["parent_run_id"].as_str().is_some_and(|parent| {
                recovered.iter().any(|candidate| {
                    candidate["run_id"] == parent && candidate["parent_run_id"].is_string()
                })
            })
        })
        .and_then(|record| record["run_id"].as_str())
        .expect("grandchild run id");
    let questions = http_get(
        server.port,
        &format!("/attractor/pipelines/{leaf_id}/questions"),
    );
    let questions: Value = serde_json::from_slice(&questions.body).expect("questions json");
    let question_id = questions["questions"][0]["question_id"]
        .as_str()
        .expect("pending question");
    let answer = http_json(
        server.port,
        "POST",
        &format!("/attractor/pipelines/{leaf_id}/questions/{question_id}/answer"),
        &json!({"selected_value": "finish"}),
    );
    assert_eq!(answer.status, 200, "{}", answer.body_text());

    let completed = wait_for_tree(&data_dir, |records| {
        records.len() == 3 && records.iter().all(|record| record["status"] == "completed")
    });
    assert_eq!(lineage_ids(&completed), before_ids);
    assert!(
        completed
            .iter()
            .all(|record| record["outcome"] == "success"
                && record["outcome_reason_code"] == "completed"),
        "{completed:?}"
    );
}

#[test]
fn serve_gives_codex_and_claude_code_agents_homes_under_its_data_directory() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = spark_common::paths::canonicalize_clean(temp.path()).expect("canonical tempdir");
    let ui_dir = root.join("ui");
    let home = root.join("home");
    let dumps = root.join("agent-env");
    for dir in [&ui_dir, &home, &dumps] {
        fs::create_dir_all(dir).expect("dir");
    }
    fs::write(ui_dir.join("index.html"), "<!doctype html>\n").expect("ui index");
    // Each fake agent records the environment Spark launched it with, then exits.
    // cmd reads a script in the console's code page, so the Windows one names
    // its dump by its own directory, `%~dp0`, rather than by a path written in
    // it, and `cmd /U` writes the values as UTF-16, keeping a home such as
    // `C:\Users\René` exact.
    #[cfg(windows)]
    let fake = |name: &str| {
        let path = root.join(format!("{name}.cmd"));
        fs::write(
            &path,
            format!("@echo off\r\ncmd /U /C set > \"%~dp0agent-env\\{name}\"\r\n"),
        )
        .expect("fake agent");
        path
    };
    #[cfg(unix)]
    let fake = |name: &str| {
        use std::os::unix::fs::PermissionsExt;
        let path = root.join(name);
        fs::write(
            &path,
            format!("#!/bin/sh\nenv > '{}'\n", dumps.join(name).display()),
        )
        .expect("fake agent");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod");
        path
    };
    let (codex, claude) = (fake("codex"), fake("claude"));
    let server = RunningServer::start_with(&root, &ui_dir, |command| {
        command
            .env("HOME", &home)
            .env_remove("SPARK_HOME")
            .env_remove("SPARK_CLAUDE_CODE_CONFIG_DIR")
            .env_remove("ATTRACTOR_CODEX_RUNTIME_ROOT")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_DATA_HOME")
            .env("SPARK_CODEX_APP_SERVER_BIN", &codex)
            .env("SPARK_CLAUDE_CODE_BIN", &claude);
    });

    // Model discovery launches both agents, in the background: listed until
    // neither is still being checked.
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while String::from_utf8_lossy(
        &http_get(server.port, "/workspace/api/projects/chat-models").body,
    )
    .contains(r#""status":"checking""#)
    {
        assert!(
            std::time::Instant::now() < deadline,
            "the agents' checks ended"
        );
        thread::sleep(Duration::from_millis(50));
    }

    let data_dir = root.join("spark-home");
    let agent_env = |name: &str| -> BTreeMap<String, String> {
        let dump = fs::read(dumps.join(name))
            .unwrap_or_else(|error| panic!("{name} was not launched: {error}"));
        #[cfg(windows)]
        let dump = String::from_utf16(
            &dump
                .chunks_exact(2)
                .map(|unit| u16::from_le_bytes([unit[0], unit[1]]))
                .collect::<Vec<_>>(),
        );
        #[cfg(unix)]
        let dump = String::from_utf8(dump);
        dump.expect("environment dump text")
            .lines()
            .filter_map(|line| line.split_once('='))
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    };
    let codex_env = agent_env("codex");
    let data_dir_text = data_dir.to_string_lossy().into_owned();
    assert_eq!(codex_env.get("SPARK_HOME"), Some(&data_dir_text));
    // Windows tools find the home through USERPROFILE.
    for home in ["HOME", "USERPROFILE"] {
        assert_eq!(
            codex_env.get(home).map(PathBuf::from),
            Some(data_dir.join("runtime/codex")),
            "{home}"
        );
    }
    let claude_env = agent_env("claude");
    assert_eq!(claude_env.get("SPARK_HOME"), Some(&data_dir_text));
    assert_eq!(
        claude_env.get("CLAUDE_CONFIG_DIR").map(PathBuf::from),
        Some(data_dir.join("runtime/claude"))
    );
}

fn write_flow(flows_dir: &Path, name: &str, flow: Value) {
    attractor_dsl::write_flow_dir(
        &flows_dir.join(name),
        &attractor_dsl::validated_flow(serde_json::from_value(flow).expect("flow JSON"))
            .expect("valid flow"),
    )
    .expect("write flow");
}

fn nested_flow(id: &str, node: &str, child: &str) -> Value {
    json!({
        "schema_version": "2",
        "id": id,
        "nodes": {
            "start": {
                "kind": "start",
                "config": {"kind": "start"},
                "routes": {"next": {"to": node, "description": "Enter the first workflow step."}}
            },
            node: {
                "kind": "subflow",
                "config": {"kind": "subflow", "flow_ref": child, "results": {"completed": "child_completed"}},
                "manager": {"poll_interval": "10ms", "max_cycles": 10000},
                "routes": {"child_completed": {"to": "done", "description": "The child flow completed."}}
            },
            "done": {
                "kind": "exit",
                "config": {"kind": "exit", "result": {"name": "completed", "outcome": "success"}}
            }
        }
    })
}

fn gate_flow() -> Value {
    json!({
        "schema_version": "2",
        "id": "leaf",
        "nodes": {
            "start": {
                "kind": "start",
                "config": {"kind": "start"},
                "routes": {"next": {"to": "hold", "description": "Enter the first workflow step."}}
            },
            "hold": {
                "kind": "human_gate",
                "config": {"kind": "human_gate", "prompt": "Continue?"},
                "routes": {"finish": {"to": "done", "label": "Finish", "description": "The operator chose to finish."}}
            },
            "done": {
                "kind": "exit",
                "config": {"kind": "exit", "result": {"name": "completed", "outcome": "success"}}
            }
        }
    })
}

fn wait_for_tree(data_dir: &Path, ready: impl Fn(&[Value]) -> bool) -> Vec<Value> {
    for _ in 0..3600 {
        let records = run_records(data_dir);
        if ready(&records) {
            return records;
        }
        thread::sleep(Duration::from_millis(50));
    }
    panic!(
        "run tree did not reach expected state: {:?}",
        run_records(data_dir)
    );
}

fn run_records(data_dir: &Path) -> Vec<Value> {
    let Ok(projects) = fs::read_dir(data_dir.join("projects")) else {
        return Vec::new();
    };
    projects
        .flatten()
        .flat_map(|project| {
            fs::read_dir(project.path().join("runs"))
                .into_iter()
                .flatten()
                .flatten()
        })
        .filter_map(|run| fs::read(run.path().join("run.json")).ok())
        .filter_map(|bytes| serde_json::from_slice(&bytes).ok())
        .collect()
}

fn lineage_ids(records: &[Value]) -> BTreeMap<String, Option<String>> {
    records
        .iter()
        .map(|record| {
            (
                record["run_id"].as_str().expect("run id").to_string(),
                record["parent_run_id"].as_str().map(str::to_string),
            )
        })
        .collect()
}

struct RunningServer {
    child: Child,
    port: u16,
}

impl RunningServer {
    fn start(root: &Path, ui_dir: &Path) -> Self {
        Self::start_with(root, ui_dir, |_| {})
    }

    fn start_with(root: &Path, ui_dir: &Path, configure: impl FnOnce(&mut Command)) -> Self {
        let data_dir = root.join("spark-home");
        let data_dir_text = data_dir.to_string_lossy().into_owned();
        let ui_dir_text = ui_dir.to_string_lossy().into_owned();
        let mut command = Command::new(env!("CARGO_BIN_EXE_spark-server"));
        // The Home project is HOME; keep it in the test root.
        command.env("HOME", root);
        configure(&mut command);
        let mut child = command
            .args([
                "serve",
                "--host",
                "127.0.0.1",
                "--port",
                "0",
                "--data-dir",
                data_dir_text.as_str(),
                "--ui-dir",
                ui_dir_text.as_str(),
            ])
            .current_dir(repo_root())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn spark-server serve");

        // The server binds a free port and prints it once it can serve.
        let stdout = BufReader::new(child.stdout.take().expect("server stdout"));
        let (address, printed) = mpsc::channel();
        thread::spawn(move || {
            for line in stdout.lines().map_while(Result::ok) {
                if let Some(port) = line.rsplit(':').next().and_then(|port| port.parse().ok()) {
                    let _ = address.send(port);
                }
            }
        });
        match printed.recv_timeout(Duration::from_secs(180)) {
            Ok(port) => Self { child, port },
            Err(error) => {
                let _ = child.kill();
                let status = child.wait().expect("reap spark-server");
                let mut stderr = String::new();
                if let Some(mut stream) = child.stderr.take() {
                    let _ = stream.read_to_string(&mut stderr);
                }
                panic!("spark-server did not start ({error}, {status}): {stderr}");
            }
        }
    }

    fn stop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Debug)]
struct HttpResponse {
    status: u16,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

impl HttpResponse {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }

    fn body_text(&self) -> String {
        String::from_utf8(self.body.clone()).expect("utf-8 response body")
    }
}

fn http_get(port: u16, path: &str) -> HttpResponse {
    try_http_get_with_host(port, path, &format!("127.0.0.1:{port}")).expect("http response")
}

fn http_json(port: u16, method: &str, path: &str, body: &Value) -> HttpResponse {
    let body = serde_json::to_vec(body).expect("json body");
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(60)))
        .expect("read timeout");
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .expect("request headers");
    stream.write_all(&body).expect("request body");
    let mut bytes = Vec::new();
    stream.read_to_end(&mut bytes).expect("response");
    parse_http_response(&bytes).expect("http response")
}

fn try_http_get_with_host(port: u16, path: &str, host: &str) -> std::io::Result<HttpResponse> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(Duration::from_secs(60)))?;
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
    )?;

    let mut bytes = Vec::new();
    stream.read_to_end(&mut bytes)?;
    parse_http_response(&bytes)
}

fn parse_http_response(bytes: &[u8]) -> std::io::Result<HttpResponse> {
    let Some(header_end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "HTTP response did not include a header terminator",
        ));
    };
    let header_text = String::from_utf8_lossy(&bytes[..header_end]);
    let mut lines = header_text.lines();
    let status = lines
        .next()
        .expect("status line")
        .split_whitespace()
        .nth(1)
        .expect("status code")
        .parse::<u16>()
        .expect("numeric status");
    let headers = lines
        .filter_map(|line| {
            let (name, value) = line.split_once(':')?;
            Some((name.trim().to_ascii_lowercase(), value.trim().to_string()))
        })
        .collect::<BTreeMap<_, _>>();
    let raw_body = &bytes[header_end + 4..];
    let body = if headers
        .get("transfer-encoding")
        .is_some_and(|value| value.to_ascii_lowercase().contains("chunked"))
    {
        decode_chunked_body(raw_body)
    } else {
        raw_body.to_vec()
    };

    Ok(HttpResponse {
        status,
        headers,
        body,
    })
}

fn decode_chunked_body(raw_body: &[u8]) -> Vec<u8> {
    let mut decoded = Vec::new();
    let mut cursor = 0;
    while cursor < raw_body.len() {
        let Some(line_end) = raw_body[cursor..]
            .windows(2)
            .position(|window| window == b"\r\n")
            .map(|offset| cursor + offset)
        else {
            break;
        };
        let size_text = String::from_utf8_lossy(&raw_body[cursor..line_end]);
        let size = usize::from_str_radix(size_text.split(';').next().unwrap_or("").trim(), 16)
            .expect("chunk size");
        cursor = line_end + 2;
        if size == 0 {
            break;
        }
        decoded.extend_from_slice(&raw_body[cursor..cursor + size]);
        cursor += size + 2;
    }
    decoded
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates dir")
        .parent()
        .expect("repo root")
        .to_path_buf()
}
