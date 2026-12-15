//! Two isolated Spark servers with a one-way link and a real owner inbox.
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

const OWNER: &str = "chat-owner";

/// One `spark-server serve` on a fixed port, so a restart keeps its origin.
struct Server {
    root: PathBuf,
    port: u16,
    codex: PathBuf,
    /// An agent that fails at once.
    agent: PathBuf,
    child: Option<Child>,
}

/// The fake Codex app-server: each turn asks two questions, ends once they
/// are answered, and ends interrupted when stopped.
fn fake_codex() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    exe.parent().unwrap().parent().unwrap().join(format!(
        "spark-agent-fake-codex-app-server{}",
        std::env::consts::EXE_SUFFIX
    ))
}

impl Server {
    /// A server whose agents fail at once, or run as `codex`.
    fn new(root: PathBuf, codex: Option<PathBuf>) -> Self {
        fs::create_dir_all(root.join("ui")).unwrap();
        fs::write(root.join("ui/index.html"), "<!doctype html>\n").unwrap();
        let config_dir = root.join("spark-home/config");
        fs::create_dir_all(&config_dir).unwrap();
        fs::write(
            config_dir.join("spark.toml"),
            "[models]\nprovider = \"codex\"\nmodel = \"test-model\"\n",
        )
        .unwrap();
        let agent =
            crate::server_shell_contracts::fake_agent(&root, "agent", "exit 1", "exit /b 1");
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let mut server = Self {
            codex: codex.unwrap_or_else(|| agent.clone()),
            agent,
            root,
            port,
            child: None,
        };
        server.start();
        server
    }
    fn data_dir(&self) -> PathBuf {
        self.root.join("spark-home")
    }
    fn origin(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
    fn start(&mut self) {
        let mut child = Command::new(env!("CARGO_BIN_EXE_spark-server"))
            .env("HOME", &self.root)
            .env_remove("SPARK_HOME")
            .env_remove("SPARK_API_BASE_URL")
            .env("SPARK_CODEX_APP_SERVER_BIN", &self.codex)
            .env(
                "SPARK_FAKE_CODEX_APP_SERVER_MODE",
                "interruptible-questions",
            )
            .env("SPARK_CLAUDE_CODE_BIN", &self.agent)
            .args(["serve", "--host", "127.0.0.1", "--port"])
            .arg(self.port.to_string())
            .arg("--data-dir")
            .arg(self.data_dir())
            .arg("--ui-dir")
            .arg(self.root.join("ui"))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn spark-server");
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let (listening, printed) = mpsc::channel();
        std::thread::spawn(move || {
            for line in stdout.lines().map_while(Result::ok) {
                if line.starts_with("Spark server listening") {
                    let _ = listening.send(());
                }
            }
        });
        if let Err(error) = printed.recv_timeout(Duration::from_secs(180)) {
            let _ = child.kill();
            let mut stderr = String::new();
            let _ = child.stderr.take().unwrap().read_to_string(&mut stderr);
            panic!("spark-server did not start ({error}): {stderr}");
        }
        self.child = Some(child);
    }
    /// Ends the server the hard way, as a crash or power loss would.
    fn kill(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
    fn environment_id(&self) -> String {
        reqwest::blocking::get(format!("{}/environment", self.origin()))
            .unwrap()
            .json::<Value>()
            .unwrap()["environment_id"]
            .as_str()
            .unwrap()
            .to_string()
    }
    fn call(&self, method: &str, path: &str, body: Option<Value>) -> Value {
        let client = reqwest::blocking::Client::new();
        let url = format!("{}/workspace/api{path}", self.origin());
        let request = match method {
            "GET" => client.get(url),
            "DELETE" => client.delete(url),
            _ => client.post(url).json(&body.unwrap_or(json!({}))),
        };
        let response = request
            .bearer_auth(fs::read_to_string(self.data_dir().join("runtime/owner.token")).unwrap())
            .send()
            .expect("request");
        let status = response.status();
        let body: Value = response.json().unwrap_or(Value::Null);
        assert!(status.is_success(), "{method} {path}: {status} {body}");
        body
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.kill();
    }
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(120);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// A flow whose one tool step waits until `release` exists in the project.
fn hold_flow(release: &str) -> Value {
    json!({
        "schema_version": "2",
        "id": release,
        "nodes": {
            "start": {"kind": "start", "config": {"kind": "start"},
                "routes": {"next": {"to": "work", "description": "Start the work."}}},
            "work": {"kind": "tool",
                "config": {"kind": "tool", "command": format!("while [ ! -e {release} ]; do sleep 0.1; done"),
                    "exit_codes": {"0": "done"}},
                "routes": {"done": {"to": "done", "description": "The work finished."}}},
            "done": {"kind": "exit", "config": {"kind": "exit", "result": {"name": "completed", "outcome": "success"}}}
        }
    })
}

fn gate_flow() -> Value {
    json!({
        "schema_version": "2",
        "id": "gate",
        "nodes": {
            "start": {"kind": "start", "config": {"kind": "start"},
                "routes": {"next": {"to": "review", "description": "Ask for approval."}}},
            "review": {"kind": "human_gate", "config": {"kind": "human_gate", "prompt": "Ship it?"},
                "routes": {
                    "approve": {"to": "done", "description": "Ship it.", "label": "Approve"},
                    "reject": {"to": "rejected", "description": "Stop.", "label": "Reject"}}},
            "done": {"kind": "exit", "config": {"kind": "exit", "result": {"name": "completed", "outcome": "success"}}},
            "rejected": {"kind": "exit", "config": {"kind": "exit", "result": {"name": "rejected", "outcome": "failure"}}}
        }
    })
}

struct Pair {
    a: Server,
    b: Server,
    b_id: String,
    b_project: PathBuf,
    handle: String,
}

impl Pair {
    fn new(root: &Path) -> Self {
        // A's owner conversation exists before A starts.
        let a_project = root.join("a/project");
        fs::create_dir_all(&a_project).unwrap();
        {
            let store = spark_storage::ConversationStore::open(root.join("a/spark-home")).unwrap();
            let conversations = spark_storage::ConversationRepository::new(store);
            conversations
                .touch_conversation(OWNER, a_project.to_str().unwrap())
                .unwrap();
        }
        let handle = {
            let store = spark_storage::ConversationStore::open(root.join("a/spark-home")).unwrap();
            spark_storage::ConversationRepository::new(store)
                .find_conversation_handle(OWNER)
                .unwrap()
                .unwrap()
        };
        let b_project = root.join("b/project");
        let flows = b_project.join(".spark/definitions/flows/tests");
        for (name, flow) in [("gate", gate_flow()), ("hold-1", hold_flow("hold-1"))] {
            let flow =
                attractor_dsl::validated_flow(serde_json::from_value(flow).unwrap()).unwrap();
            attractor_dsl::write_flow_dir(&flows.join(name), &flow).unwrap();
        }
        let b = Server::new(root.join("b"), Some(fake_codex()));
        b.call(
            "POST",
            "/projects/register",
            Some(json!({"project_path": b_project})),
        );
        let b_id = b.environment_id();
        let pair = Self {
            a: Server::new(root.join("a"), None),
            b,
            b_id,
            b_project,
            handle,
        };
        pair.link();
        pair
    }
    fn link(&self) {
        let code = self.b.call("POST", "/environment/pairing-codes", None)["code"].clone();
        self.a.call(
            "POST",
            "/environments/links",
            Some(json!({"origin": self.b.origin(), "expected_id": self.b_id, "code": code})),
        );
    }
    fn remote(&self, path: &str) -> String {
        format!("/environments/links/{}{}", self.b_id, path)
    }
    fn launch_path(&self, path: &str) -> String {
        let query = reqwest::Url::parse_with_params(
            "http://localhost",
            [
                ("project_path", self.b_project.to_str().unwrap()),
                ("conversation_handle", self.handle.as_str()),
            ],
        )
        .unwrap();
        format!("{}?{}", self.remote(path), query.query().unwrap())
    }
    fn launch(&self, flow: &str) -> String {
        self.a.call(
            "POST",
            &self.launch_path("/runs/launch"),
            Some(json!({"flow_name":format!("tests/{flow}"),"summary":flow})),
        )["run_id"]
            .as_str()
            .unwrap()
            .to_owned()
    }
    fn event(&self, id: &str, kind: &str) -> Option<Value> {
        let db = rusqlite::Connection::open(self.a.data_dir().join("state.sqlite3")).unwrap();
        let mut stmt=db.prepare("SELECT payload FROM inbox_events WHERE conversation_id=?1 AND source=?2 AND kind=?3").unwrap();
        let events = stmt
            .query_map([OWNER, id, kind], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert!(events.len() <= 1, "{events:?}");
        events.first().map(|v| serde_json::from_str(v).unwrap())
    }
}

#[test]
fn offline_submissions_fail_while_accepted_work_reports_once_after_restart() {
    let temp = tempfile::tempdir().unwrap();
    let root = spark_common::paths::canonicalize_clean(temp.path()).unwrap();
    let mut pair = Pair::new(&root);
    pair.b.kill();
    for (path, body) in [
        (
            "/runs/launch",
            json!({"flow_name":"tests/gate","summary":"offline"}),
        ),
        ("/missions", json!({"fields":{"title":"offline"}})),
    ] {
        let response = reqwest::blocking::Client::new()
            .post(format!(
                "{}/workspace/api{}",
                pair.a.origin(),
                pair.launch_path(path)
            ))
            .bearer_auth(fs::read_to_string(pair.a.data_dir().join("runtime/owner.token")).unwrap())
            .json(&body)
            .send()
            .unwrap();
        assert_eq!(response.status().as_u16(), 503);
        assert!(response.text().unwrap().contains("Cannot connect"));
    }
    pair.b.start();
    let gate = pair.launch("gate");
    wait_for("remote question", || {
        pair.event(&gate, "run.question").is_some()
    });
    let question = pair.event(&gate, "run.question").unwrap();
    assert_eq!(question["environment_id"], pair.b_id);
    let qid = question["report"]["question_id"].as_str().unwrap();
    pair.a.call(
        "POST",
        &pair.remote(&format!(
            "/attractor/pipelines/{gate}/questions/{qid}/answer"
        )),
        Some(json!({"selected_value":"approve"})),
    );
    wait_for("gate completed", || {
        pair.event(&gate, "run.completed").is_some()
    });
    let canceled = pair.launch("hold-1");
    pair.a.call(
        "POST",
        &pair.remote(&format!("/attractor/pipelines/{canceled}/cancel")),
        None,
    );
    wait_for("cancellation", || {
        pair.event(&canceled, "run.canceled").is_some()
    });
    let draft = pair.a.call(
        "POST",
        &pair.launch_path("/missions"),
        Some(json!({"fields":{"title":"Check"}})),
    );
    let id = draft["id"].as_str().unwrap();
    // Reopen the destination home from disk after acceptance, before starting the draft.
    pair.b.kill();
    pair.b.start();
    let project = pair.b_project.to_str().unwrap();
    let query =
        reqwest::Url::parse_with_params("http://localhost", [("project_path", project)]).unwrap();
    let control = |action: &str| format!("/missions/{id}/{action}?{}", query.query().unwrap());
    pair.a.call("POST", &pair.remote(&control("start")), None);
    wait_for("mission question", || {
        pair.event(id, "mission.question").is_some()
    });
    let question = pair.event(id, "mission.question").unwrap();
    let qid = question["report"]["question_id"].as_str().unwrap();
    pair.a.call(
        "POST",
        &pair.remote(&format!(
            "/conversations/{id}/request-user-input/{qid}/answer"
        )),
        Some(json!({"project_path":project,"answers":{"choice":"A","notes":"Nothing else."}})),
    );
    assert!(pair.event(id, "mission.closed").is_none());
    pair.a.kill();
    pair.b.call(
        "POST",
        &control("close"),
        Some(json!({"status":"done","reason":"Verified"})),
    );
    pair.a.start();
    wait_for("mission report", || {
        pair.event(id, "mission.closed").is_some()
    });
    assert_eq!(
        pair.event(id, "mission.closed").unwrap()["report"]["reason"],
        "Verified"
    );
    pair.a.kill();
    pair.a.start();
    assert!(pair.event(id, "mission.closed").is_some());
    assert!(pair.event(&gate, "run.completed").is_some());
    assert!(
        spark_storage::environment::EnvironmentRepository::new(pair.a.data_dir())
            .pending_reports()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        pair.b.call("GET", "/missions", None)["missions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        attractor_runtime::RunStore::for_home(pair.b.data_dir())
            .list_run_records()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn a_mission_tracks_remote_runs_and_child_missions_and_cancels_them_at_the_destination() {
    let temp = tempfile::tempdir().unwrap();
    let root = spark_common::paths::canonicalize_clean(temp.path()).unwrap();
    let mut pair = Pair::new(&root);
    let project = root.join("a/project");
    let query = reqwest::Url::parse_with_params(
        "http://localhost",
        [("project_path", project.to_str().unwrap())],
    )
    .unwrap();
    let query = query.query().unwrap();
    let parent = pair.a.call(
        "POST",
        &format!("/missions?{query}"),
        Some(json!({"fields":{"title":"Parent","description":"Coordinate work"}})),
    );
    pair.handle = parent["conversation_handle"].as_str().unwrap().to_owned();
    let id = parent["id"].as_str().unwrap();
    let path = format!("/missions/{id}?{query}");
    let cancel = format!("/missions/{id}/cancel?{query}");
    pair.a
        .call("POST", &format!("/missions/{id}/start?{query}"), None);
    wait_for("parent idle", || {
        pair.a.call("GET", &path, None)["status"] == "needs_you"
    });
    let run = pair.launch("hold-1");
    let launched = pair.a.call("GET", &path, None);
    assert_eq!(launched["status"], "running");
    assert_eq!(launched["runs"][0]["environment_id"], pair.b_id);
    assert_eq!(launched["runs"][0]["run_id"], run);
    assert_eq!(launched["runs"][0]["summary"], "hold-1");
    let gate = pair.launch("gate");
    wait_for("a question on the origin mission", || {
        let current = pair.a.call("GET", &path, None);
        current["status"] == "needs_you"
            && current["question"]["environment_id"] == pair.b_id
            && current["question"]["root_run_id"] == gate
    });
    let draft = pair.a.call(
        "POST",
        &pair.launch_path("/missions"),
        Some(json!({"fields":{"title":"Child"}})),
    );
    pair.a.kill();
    pair.a.start();
    let current = pair.a.call("GET", &path, None);
    assert_eq!(current["remote_missions"][0]["id"], draft["id"]);
    assert_eq!(current["remote_missions"][0]["title"], "Child");
    assert_eq!(current["runs"].as_array().unwrap().len(), 2);
    pair.a.call("DELETE", &pair.remote(""), None);
    let response = reqwest::blocking::Client::new()
        .post(format!("{}/workspace/api{cancel}", pair.a.origin()))
        .bearer_auth(fs::read_to_string(pair.a.data_dir().join("runtime/owner.token")).unwrap())
        .json(&json!({}))
        .send()
        .unwrap();
    assert_eq!(response.status().as_u16(), 503);
    assert!(response.text().unwrap().contains(&run));
    assert!(pair.a.call("GET", &path, None)["closed"].is_null());
    pair.link();
    assert_eq!(
        pair.a.call("POST", &cancel, None)["closed"]["status"],
        "canceled"
    );
    wait_for("terminal work retained on the closed parent", || {
        let current = pair.a.call("GET", &path, None);
        current["remote_missions"][0]["status"] == "canceled"
            && current["runs"][0]["status"] == "canceled"
            && current["runs"][1]["status"] == "canceled"
    });
}

/// A native flow on A launches a remote run from its tool step with the `spark` CLI, which
/// reaches A although the CLI's saved target is another server.
#[test]
fn a_flow_tool_launches_remote_work_through_its_own_server() {
    let temp = tempfile::tempdir().unwrap();
    let root = spark_common::paths::canonicalize_clean(temp.path()).unwrap();
    let pair = Pair::new(&root);
    let saved = root.join("a/.spark/config");
    fs::create_dir_all(&saved).unwrap();
    fs::write(
        saved.join("spark.toml"),
        format!(
            "[connections]\nclient_api_base_url = \"{}\"\n",
            pair.b.origin()
        ),
    )
    .unwrap();
    let a_project = root.join("a/project");
    let flow = json!({
        "schema_version": "2",
        "id": "handoff",
        "nodes": {
            "start": {"kind": "start", "config": {"kind": "start"},
                "routes": {"next": {"to": "handoff", "description": "Hand the work over."}}},
            "handoff": {"kind": "tool",
                "config": {"kind": "tool",
                    "env_map": {"SPARK_RUN_ID": "internal.run_id"},
                    "command": format!(
                        "spark run start --environment {} --project '{}' --flow tests/hold-1 --summary Handoff",
                        pair.b_id,
                        pair.b_project.display()
                    ),
                    "exit_codes": {"0": "done"}},
                "routes": {"done": {"to": "done", "description": "B has the work."}}},
            "done": {"kind": "exit", "config": {"kind": "exit", "result": {"name": "completed", "outcome": "success"}}}
        }
    });
    attractor_dsl::write_flow_dir(
        &a_project.join(".spark/definitions/flows/tests/handoff"),
        &attractor_dsl::validated_flow(serde_json::from_value(flow).unwrap()).unwrap(),
    )
    .unwrap();
    pair.a.call(
        "POST",
        "/projects/register",
        Some(json!({"project_path": a_project})),
    );
    let launched = reqwest::blocking::Client::new()
        .post(format!("{}/attractor/pipelines", pair.a.origin()))
        .bearer_auth(fs::read_to_string(pair.a.data_dir().join("runtime/owner.token")).unwrap())
        .json(&json!({
            "run_id": "handoff-run",
            "flow_name": "tests/handoff",
            "working_directory": a_project,
            "project_path": a_project,
        }))
        .send()
        .unwrap();
    assert!(
        launched.status().is_success(),
        "{}",
        launched.text().unwrap()
    );

    let runs = attractor_runtime::RunStore::for_home(pair.a.data_dir());
    let mut status = String::new();
    wait_for("the handoff run to end on A", || {
        status = runs
            .list_run_records()
            .unwrap()
            .into_iter()
            .find(|run| run.run_id == "handoff-run")
            .map(|run| run.status)
            .unwrap_or_default();
        ["completed", "failed"].contains(&status.as_str())
    });
    assert_eq!(status, "completed");
    let runs = attractor_runtime::RunStore::for_home(pair.b.data_dir())
        .list_run_records()
        .unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(
        spark_storage::environment::EnvironmentRepository::new(pair.a.data_dir())
            .owns_remote(&pair.b_id, "run", &runs[0].run_id, "run:handoff-run")
            .unwrap(),
        Some(true)
    );
    fs::write(pair.b_project.join("hold-1"), "").unwrap();
}
