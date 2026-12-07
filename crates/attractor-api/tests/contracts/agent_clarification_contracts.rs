use attractor_api::{AttractorApiService, PipelineStartRequest};
use serde_json::{json, Value};
use spark_common::settings::SparkSettings;
use std::{
    fs,
    path::Path,
    thread,
    time::{Duration, Instant},
};

/// Agent binaries come from process-wide variables, so scenarios that set
/// them run one at a time.
static AGENT_BIN_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[track_caller]
fn wait(mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(180);
    while !check() {
        assert!(Instant::now() < deadline, "condition timed out");
        thread::sleep(Duration::from_millis(25));
    }
}

fn settings(root: &Path) -> SparkSettings {
    SparkSettings {
        startup_sources: Default::default(),
        connections: Default::default(),
        agents: Default::default(),
        project_root: root.join("project"),
        data_dir: root.join("home"),
        config_dir: root.join("home/config"),
        runtime_dir: root.join("home/runtime"),
        runs_dir: None,
        ui_dir: None,
        project_roots: vec![],
    }
}

/// A Codex app-server that asks two rounds of two questions. Once the first
/// round is flushed, an `exit-agent` file in its project makes it exit 1,
/// standing in for an agent that dies.
const FAKE_CODEX_CLARIFICATION: &str = r#"#!/usr/bin/env python3
import json, sys, os, threading, time
round = 0
cwd = ''
asked = threading.Event()
def send(x):
    print(json.dumps(x), flush=True)
def ask():
    send({'id': 'request-'+str(round), 'method':'item/tool/requestUserInput', 'params':{
      'threadId':'thread', 'turnId':'turn', 'questions':[
        {'id':'choice', 'question':'Which audience?', 'options':[{'label':'Developers','description':'Technical readers'}]},
        {'id':'notes', 'question':'Any constraints?', 'options':[]}]}})
def watch_exit():
    while True:
        if asked.is_set() and os.path.exists(cwd+'/exit-agent'): os._exit(1)
        time.sleep(.05)
threading.Thread(target=watch_exit,daemon=True).start()
while True:
    line=sys.stdin.readline()
    if not line: break
    m=json.loads(line)
    if cwd:
        with open(cwd+'/rpc.jsonl','a') as f: f.write(json.dumps(m)+'\n')
    method=m.get('method')
    if method=='initialize': send({'id':m['id'],'result':{}})
    elif method=='thread/start':
        assert m['params']['config']['features.default_mode_request_user_input'] is True
        cwd=m['params']['cwd']
        send({'id':m['id'],'result':{'thread':{'id':'thread'}}})
    elif method=='turn/start':
        assert m['params']['collaborationMode']['mode']=='default'
        send({'id':m['id'],'result':{'turn':{'id':'turn'}}})
        ask()
        asked.set()
    elif method=='turn/interrupt':
        send({'id':m['id'],'result':{}})
        send({'method':'turn/completed','params':{'threadId':'thread','turn':{'id':'turn','status':'interrupted'}}})
    elif method is None and m.get('id','').startswith('request-'):
        assert m['result']['answers']['choice']['answers']==['Developers']
        assert m['result']['answers']['notes']['answers']==['Keep it short']
        round+=1
        if round==1: ask()
        else:
            send({'method':'item/completed','params':{'threadId':'thread','turnId':'turn','item':{'id':'msg','type':'agentMessage','text':json.dumps({'decision':'done'})}}})
            send({'method':'turn/completed','params':{'threadId':'thread','turn':{'id':'turn','status':'completed'}}})
"#;

#[test]
fn codex_clarification_continues_same_execution_and_keeps_durable_history() {
    clarification_scenario(Duration::from_millis(350));
}

#[test]
#[ignore = "Exercises the real five-minute Codex inactivity threshold"]
fn codex_human_wait_exceeds_inactivity_threshold() {
    clarification_scenario(Duration::from_secs(301));
}

fn clarification_scenario(human_wait: Duration) {
    let _env = AGENT_BIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut first_wait = Some(human_wait);
    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    fs::create_dir_all(&settings.project_root).unwrap();
    let bin = install(temp.path(), "codex", FAKE_CODEX_CLARIFICATION);
    let old_bin = std::env::var_os("SPARK_CODEX_APP_SERVER_BIN");
    let old_runtime = std::env::var_os("ATTRACTOR_CODEX_RUNTIME_ROOT");
    std::env::set_var("SPARK_CODEX_APP_SERVER_BIN", &bin);
    std::env::set_var(
        "ATTRACTOR_CODEX_RUNTIME_ROOT",
        temp.path().join("codex-runtime"),
    );
    let service = AttractorApiService::new_with_runtime_handler_runner_factory(
        settings.clone(),
        attractor_api::harness_runtime_handler_runner_factory(),
    );
    let start_request = PipelineStartRequest {
        run_id: Some("clarify".into()),
        working_directory: settings.project_root.to_string_lossy().into(),
        llm_provider: Some("codex".into()),
        model: Some("test-model".into()),
        flow_name: Some(crate::install_flow(
            &settings,
            json!({
                "schema_version": "2",
                "id": "clarify",
                "nodes": {
                    "start": {
                        "kind": "start",
                        "config": {"kind": "start"},
                        "routes": {
                            "next": {
                                "to": "work",
                                "description": "Enter the first workflow step."
                            }
                        }
                    },
                    "work": {
                        "kind": "agent_task",
                        "config": {
                            "kind": "agent_task",
                            "prompt": "Resolve the intended audience"
                        },
                        "contracts": {"response": "decision_envelope"},
                        "routes": {
                            "done": {"to": "done", "description": "The step is complete."}
                        }
                    },
                    "done": {
                        "kind": "exit",
                        "config": {
                            "kind": "exit",
                            "result": {"name": "completed", "outcome": "success"}
                        }
                    }
                }
            }),
        )),
        ..Default::default()
    };
    let start = service.start_pipeline(start_request.clone());
    assert_eq!(start.status_code, 200, "{}", start.body);
    let mut old_ids = vec![];
    for _ in 0..2 {
        wait(|| {
            let bundle = attractor_runtime::RunStore::for_settings(&settings)
                .read_run_bundle("clarify")
                .unwrap()
                .unwrap();
            if bundle
                .record
                .as_ref()
                .is_some_and(|r| matches!(r.status.as_str(), "failed" | "completed"))
            {
                panic!("Run ended before questions: {:?}", bundle.raw_events);
            }

            service.list_pipeline_questions("clarify").body["questions"]
                .as_array()
                .is_some_and(|q| q.len() == 2)
        });
        // A new service represents a UI reload/disconnect, with no session state.
        let reloaded = AttractorApiService::new(settings.clone());
        let questions = reloaded.list_pipeline_questions("clarify").body["questions"]
            .as_array()
            .unwrap()
            .clone();
        for (index, q) in questions.iter().enumerate() {
            let id = q["question_id"].as_str().unwrap();
            assert!(!old_ids.contains(&id.to_string()));
            old_ids.push(id.to_string());
            assert_eq!(q["origin"], "agent_clarification");
            assert_eq!(q["attempt"], 0);
            let answer = if index == 0 {
                "Developers"
            } else {
                "Keep it short"
            };
            let path = format!("/attractor/pipelines/clarify/questions/{id}/answer");
            assert_eq!(
                reloaded
                    .dispatch("POST", &path, &json!({"selected_value":answer}).to_string())
                    .status_code,
                200
            );
            assert_ne!(
                reloaded
                    .dispatch(
                        "POST",
                        &path,
                        &json!({"selected_value":"overwrite"}).to_string()
                    )
                    .status_code,
                200
            );
            if index == 0 {
                thread::sleep(first_wait.take().unwrap_or(Duration::from_millis(350)));
                assert_eq!(
                    reloaded.list_pipeline_questions("clarify").body["questions"]
                        .as_array()
                        .unwrap()
                        .len(),
                    1
                );
            }
        }
    }
    let store = attractor_runtime::RunStore::for_settings(&settings);
    wait(|| {
        store
            .read_run_bundle("clarify")
            .unwrap()
            .unwrap()
            .record
            .unwrap()
            .status
            == "completed"
    });
    let bundle = store.read_run_bundle("clarify").unwrap().unwrap();
    assert_eq!(
        bundle
            .raw_events
            .iter()
            .filter(|e| e.event_type == "InterviewCompleted")
            .count(),
        4
    );
    assert!(!bundle
        .raw_events
        .iter()
        .any(|e| e.event_type == "StageRetrying"));
    let rpc: Vec<Value> = fs::read_to_string(settings.project_root.join("rpc.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(
        rpc.iter().filter(|m| m["method"] == "turn/start").count(),
        1
    );
    assert_eq!(rpc.iter().filter(|m| m.get("result").is_some()).count(), 2);
    for control in ["cancel", "pause", "exit"] {
        let id = format!("clarify-{control}");
        let project = temp.path().join(&id);
        fs::create_dir_all(&project).unwrap();
        let start = service.start_pipeline(PipelineStartRequest {
            run_id: Some(id.clone()),
            working_directory: project.to_string_lossy().into(),
            ..start_request.clone()
        });
        assert_eq!(start.status_code, 200, "{}", start.body);
        wait(|| {
            service.list_pipeline_questions(&id).body["questions"]
                .as_array()
                .is_some_and(|q| q.len() == 2)
        });
        let questions = service.list_pipeline_questions(&id).body["questions"]
            .as_array()
            .unwrap()
            .clone();
        // Route this active execution as a child, and check the root question API.
        let mut child = store.read_run_bundle(&id).unwrap().unwrap();
        let mut record = child.record.take().unwrap();
        record.parent_run_id = Some("clarify".into());
        record.root_run_id = Some("clarify".into());
        store.write_run_record(&child.paths, &record).unwrap();
        let root_questions = service.list_pipeline_questions("clarify").body["questions"]
            .as_array()
            .unwrap()
            .clone();
        assert!(root_questions.iter().any(|q| q["run_id"] == id));
        let question_id = questions[0]["question_id"].as_str().unwrap();
        let answer_path = format!("/attractor/pipelines/{id}/questions/{question_id}/answer");
        assert_eq!(
            service
                .dispatch("POST", &answer_path, r#"{"selected_value":"Developers"}"#)
                .status_code,
            200
        );
        match control {
            "exit" => fs::write(project.join("exit-agent"), "exit").unwrap(),
            _ => {
                // Persist the same control states the control APIs write.
                record.status = format!("{control}_requested");
                store.write_run_record(&child.paths, &record).unwrap();
            }
        }
        wait(|| {
            let status = store
                .read_run_bundle(&id)
                .unwrap()
                .unwrap()
                .record
                .unwrap()
                .status;
            matches!(status.as_str(), "failed" | "paused" | "canceled")
        });
        assert!(service.list_pipeline_questions(&id).body["questions"]
            .as_array()
            .unwrap()
            .is_empty());
        for q in &questions {
            assert!(!attractor_runtime::clarification::is_active(
                &child.paths,
                q
            ));
            let path = format!(
                "/attractor/pipelines/{id}/questions/{}/answer",
                q["question_id"].as_str().unwrap()
            );
            assert_ne!(
                service
                    .dispatch("POST", &path, r#"{"selected_value":"stale"}"#)
                    .status_code,
                200
            );
        }
        let historical = store.read_run_bundle(&id).unwrap().unwrap();
        // An agent that exits is a runtime failure, retried once; each
        // attempt asks its two questions.
        let attempts = if control == "exit" { 2 } else { 1 };
        assert_eq!(
            historical
                .raw_events
                .iter()
                .filter(|e| e.event_type == "StageRetrying")
                .count(),
            attempts - 1
        );
        assert_eq!(
            historical
                .raw_events
                .iter()
                .filter(|e| e.event_type == "human_gate")
                .count(),
            2 * attempts
        );
        assert_eq!(
            historical
                .raw_events
                .iter()
                .filter(|e| e.event_type == "InterviewCompleted")
                .count(),
            1
        );
    }
    if let Some(value) = old_bin {
        std::env::set_var("SPARK_CODEX_APP_SERVER_BIN", value);
    } else {
        std::env::remove_var("SPARK_CODEX_APP_SERVER_BIN");
    }
    if let Some(value) = old_runtime {
        std::env::set_var("ATTRACTOR_CODEX_RUNTIME_ROOT", value);
    } else {
        std::env::remove_var("ATTRACTOR_CODEX_RUNTIME_ROOT");
    }
}

/// `exit-agent` persists across a retry, so it must not end an attempt before
/// that attempt has asked its questions.
#[test]
fn clarification_fixture_exits_only_after_asking_its_initial_questions() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Child, Command, Stdio};
    struct KillOnDrop(Child);
    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join("exit-agent"), "exit").unwrap();
    let mut agent = KillOnDrop(
        Command::new("python3")
            .args(["-c", FAKE_CODEX_CLARIFICATION])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut stdin = agent.0.stdin.take().unwrap();
    let stdout = agent.0.stdout.take().unwrap();
    let (lines, received) = std::sync::mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let _ = lines.send(line);
        }
    });
    let mut rpc = |request: Value| {
        writeln!(stdin, "{request}").unwrap();
        stdin.flush().unwrap();
    };
    let next = || -> Value {
        let line = received
            .recv_timeout(Duration::from_secs(5))
            .expect("agent output");
        serde_json::from_str(&line).unwrap()
    };

    rpc(json!({"id": 1, "method": "initialize"}));
    assert_eq!(next()["id"], 1);
    rpc(json!({"id": 2, "method": "thread/start", "params": {
        "cwd": temp.path(),
        "config": {"features.default_mode_request_user_input": true},
    }}));
    assert_eq!(next()["id"], 2);

    // Several 50 ms watchdog intervals pass with the marker already present.
    thread::sleep(Duration::from_millis(250));
    assert_eq!(
        agent.0.try_wait().unwrap(),
        None,
        "agent exited before asking"
    );

    rpc(json!({"id": 3, "method": "turn/start", "params": {
        "collaborationMode": {"mode": "default"},
    }}));
    assert_eq!(next()["id"], 3);
    let request = next();
    assert_eq!(request["method"], "item/tool/requestUserInput");
    let questions: Vec<_> = request["params"]["questions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|question| question["id"].as_str().unwrap())
        .collect();
    assert_eq!(questions, ["choice", "notes"]);

    let mut status = None;
    wait(|| {
        status = agent.0.try_wait().unwrap();
        status.is_some()
    });
    assert_eq!(status.unwrap().code(), Some(1));
}

#[test]
fn dead_executor_questions_remain_historical_and_cannot_be_answered() {
    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    let store = attractor_runtime::RunStore::for_settings(&settings);
    let mut record =
        attractor_core::RunRecord::new("orphan", settings.project_root.to_string_lossy());
    record.status = "waiting".into();
    let paths = store
        .create_run(attractor_runtime::CreateRunRequest {
            record,
            ..Default::default()
        })
        .unwrap();
    let active = attractor_runtime::clarification::ActiveClarification::new(&paths).unwrap();
    assert!(
        !paths.root.join("clarifications").exists(),
        "in-process clarifications must not create lock files on disk"
    );
    let identity = active.id.clone();
    for id in ["answered", "pending"] {
        let mut event = attractor_runtime::human_gate_pending_event(
            "orphan",
            id,
            "work",
            "flow",
            "Question?",
            None,
            vec![],
        );
        event
            .payload
            .insert("origin".into(), json!("agent_clarification"));
        event
            .payload
            .insert("clarification_id".into(), json!(identity));
        store.append_event(&paths, event).unwrap();
    }
    let service = AttractorApiService::new(settings.clone());
    assert_eq!(
        service.list_pipeline_questions("orphan").body["questions"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        service
            .dispatch(
                "POST",
                "/attractor/pipelines/orphan/questions/answered/answer",
                r#"{"selected_value":"Accepted before disconnect"}"#
            )
            .status_code,
        200
    );
    drop(active);
    let reloaded = AttractorApiService::new(settings);
    assert!(reloaded.list_pipeline_questions("orphan").body["questions"]
        .as_array()
        .unwrap()
        .is_empty());
    reloaded.recover_interrupted_runs();
    assert_ne!(
        reloaded
            .dispatch(
                "POST",
                "/attractor/pipelines/orphan/questions/pending/answer",
                r#"{"selected_value":"too late"}"#
            )
            .status_code,
        200
    );
    let history = store.read_raw_events(&paths).unwrap();
    assert_eq!(
        history
            .iter()
            .filter(|e| e.event_type == "human_gate")
            .count(),
        2
    );
    assert!(history
        .iter()
        .any(|e| e.payload.get("answer") == Some(&json!("Accepted before disconnect"))));
}

const FAKE_CLAUDE: &str = r#"#!/usr/bin/env python3
import json, sys
DONE = {'decision': 'done'}
def send(x):
    print(json.dumps(x), flush=True)
def read():
    line = sys.stdin.readline()
    return json.loads(line) if line else None
prompt = json.dumps(read())
send({'type':'system','subtype':'init','session_id':'s1','model':'m','tools':[],'capabilities':['interrupt_receipt_v1']})
if 'ASK' in prompt:
    assert 'AskUserQuestion' in prompt
    send({'type':'control_request','request_id':'q1','request':{'subtype':'can_use_tool','tool_name':'AskUserQuestion','input':{'questions':[
        {'question':'Which audience?','header':'Audience','options':[{'label':'Developers','description':'Technical readers'}],'multiSelect':False}]}}})
    answer = read()['response']['response']
    assert answer['behavior'] == 'allow', answer
    assert answer['updatedInput']['answers'] == {'Which audience?': 'Developers'}, answer
    send({'type':'result','subtype':'success','is_error':False,'result':json.dumps(DONE),'structured_output':DONE,'session_id':'s1'})
elif 'STEER' in prompt:
    open('started','w').close()
    m = read()
    assert m['type'] == 'user' and 'priority' not in m, m
    open('steered','w').write(m['message']['content'])
    send({'type':'assistant','session_id':'s1','message':{'role':'assistant','content':[{'type':'text','text':json.dumps(DONE)}]}})
    send({'type':'result','subtype':'success','is_error':False,'result':json.dumps(DONE),'structured_output':DONE,'session_id':'s1','user_message_uuids':[m['uuid']]})
elif 'LONG' in prompt:
    open('started','w').close()
    while True:
        m = read()
        if m is None: sys.exit(1)
        if m.get('type') == 'control_request' and m['request']['subtype'] == 'interrupt':
            send({'type':'control_response','response':{'subtype':'success','request_id':m['request_id'],'response':{'still_queued':[]}}})
            send({'type':'result','subtype':'error_during_execution','is_error':True,'terminal_reason':'aborted_streaming','session_id':'s1'})
            sys.exit(0)
"#;

/// A Claude CLI without `interrupt_receipt_v1`: control closes its stdin and
/// only killing the process stops it.
const FAKE_CLAUDE_WITHOUT_INTERRUPT: &str = r#"#!/usr/bin/env python3
import json, subprocess, sys, time
print(json.dumps({'type':'system','subtype':'init','session_id':'s1','model':'m','tools':[]}), flush=True)
assert 'LONG' in sys.stdin.readline()
# A tool subprocess the agent started; stopping the node must end it too.
open('tool','w').write(str(subprocess.Popen(['sleep','600']).pid))
open('started','w').close()
time.sleep(600)
"#;

const FAKE_CODEX_LONG_TURN: &str = r#"#!/usr/bin/env python3
import json, sys
def send(x):
    print(json.dumps(x), flush=True)
for line in sys.stdin:
    m = json.loads(line)
    method = m.get('method')
    if method == 'initialize': send({'id':m['id'],'result':{}})
    elif method == 'thread/start':
        cwd = m['params']['cwd']
        send({'id':m['id'],'result':{'thread':{'id':'thread'}}})
    elif method == 'turn/start':
        assert 'LONG' in json.dumps(m['params']) or 'STEER' in json.dumps(m['params'])
        send({'id':m['id'],'result':{'turn':{'id':'turn'}}})
        open(cwd+'/started','w').close()
    elif method == 'turn/steer':
        open(cwd+'/steered','w').write(m['params']['input'][0]['text'])
        send({'id':m['id'],'result':{}})
        send({'method':'item/completed','params':{'threadId':'thread','turnId':'turn','item':{'id':'msg','type':'agentMessage','text':json.dumps({'decision':'done'})}}})
        send({'method':'turn/completed','params':{'threadId':'thread','turn':{'id':'turn','status':'completed'}}})
    elif method == 'turn/interrupt':
        send({'id':m['id'],'result':{}})
        send({'method':'turn/completed','params':{'threadId':'thread','turn':{'id':'turn','status':'interrupted'}}})
"#;

/// A Codex app-server whose turn never stops: in a `*-cancel` project it
/// never answers `turn/interrupt`, otherwise it acknowledges the interrupt but
/// never completes the turn. It records its pid in `started`.
const FAKE_CODEX_UNRESPONSIVE: &str = r#"#!/usr/bin/env python3
import json, os, subprocess, sys
def send(x):
    print(json.dumps(x), flush=True)
for line in sys.stdin:
    m = json.loads(line)
    method = m.get('method')
    if method == 'initialize': send({'id':m['id'],'result':{}})
    elif method == 'thread/start':
        cwd = m['params']['cwd']
        send({'id':m['id'],'result':{'thread':{'id':'thread'}}})
    elif method == 'turn/start':
        send({'id':m['id'],'result':{'turn':{'id':'turn'}}})
        # A tool subprocess the agent started; stopping the node must end it too.
        with open(cwd+'/tool','w') as f: f.write(str(subprocess.Popen(['sleep','600']).pid))
        with open(cwd+'/started','w') as f: f.write(str(os.getpid()))
    elif method == 'turn/interrupt' and not cwd.endswith('cancel'):
        send({'id':m['id'],'result':{}})
"#;

fn install(temp: &Path, name: &str, script: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let bin = temp.join(name);
    fs::write(&bin, script).unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
    bin
}

/// Asserts the pid recorded in a project file is gone (allowing for reaping).
fn assert_pid_gone(project: &Path, file: &str) {
    let pid = fs::read_to_string(project.join(file)).unwrap();
    let alive = || {
        std::process::Command::new("kill")
            .args(["-0", &pid])
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success()
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while alive() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(!alive(), "{} {file} {pid} still running", project.display());
}

/// Starts a one-agent-node run in its own project directory.
fn start_node(
    service: &AttractorApiService,
    settings: &SparkSettings,
    temp: &Path,
    id: &str,
    provider: &str,
    prompt: &str,
    runtime: Value,
) -> std::path::PathBuf {
    let project = temp.join(id);
    fs::create_dir_all(&project).unwrap();
    let start = service.start_pipeline(PipelineStartRequest {
        run_id: Some(id.into()),
        working_directory: project.to_string_lossy().into(),
        llm_provider: Some(provider.into()),
        model: Some("test-model".into()),
        flow_name: Some(crate::install_flow(
            settings,
            json!({
                "schema_version": "2",
                "id": id,
                "nodes": {
                    "start": {
                        "kind": "start",
                        "config": {"kind": "start"},
                        "routes": {
                            "next": {
                                "to": "work",
                                "description": "Enter the first workflow step."
                            }
                        }
                    },
                    "work": {
                        "kind": "agent_task",
                        "runtime": runtime,
                        "config": {"kind": "agent_task", "prompt": prompt},
                        "contracts": {"response": "decision_envelope"},
                        "routes": {
                            "done": {"to": "done", "description": "The step is complete."}
                        }
                    },
                    "done": {
                        "kind": "exit",
                        "config": {
                            "kind": "exit",
                            "result": {"name": "completed", "outcome": "success"}
                        }
                    }
                }
            }),
        )),
        ..Default::default()
    });
    assert_eq!(start.status_code, 200, "{}", start.body);
    project
}

fn run_status(settings: &SparkSettings, id: &str) -> String {
    attractor_runtime::RunStore::for_settings(settings)
        .read_run_bundle(id)
        .unwrap()
        .and_then(|bundle| bundle.record)
        .map(|record| record.status)
        .unwrap_or_default()
}

fn stage_failures(settings: &SparkSettings, id: &str) -> Vec<String> {
    let store = attractor_runtime::RunStore::for_settings(settings);
    store
        .read_run_bundle(id)
        .unwrap()
        .unwrap()
        .raw_events
        .iter()
        .filter(|e| e.event_type == "StageFailed")
        .map(|e| e.payload["error"].as_str().unwrap_or_default().to_string())
        .collect()
}

/// Cancel interrupts a node that would otherwise never finish, and a node
/// `timeout` interrupts and fails it.
fn assert_cancel_and_timeout(
    service: &AttractorApiService,
    settings: &SparkSettings,
    temp: &Path,
    provider: &str,
) {
    let id = format!("{provider}-cancel");
    let project = start_node(
        service,
        settings,
        temp,
        &id,
        provider,
        "LONG work",
        json!({}),
    );
    wait(|| project.join("started").exists());
    let path = format!("/attractor/pipelines/{id}/cancel");
    assert_eq!(service.dispatch("POST", &path, "{}").status_code, 200);
    wait(|| run_status(settings, &id) == "canceled");
    assert_eq!(stage_failures(settings, &id), Vec::<String>::new());

    let id = format!("{provider}-timeout");
    start_node(
        service,
        settings,
        temp,
        &id,
        provider,
        "LONG work",
        json!({"timeout": "1s"}),
    );
    wait(|| run_status(settings, &id) == "failed");
    let failures = stage_failures(settings, &id);
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert!(
        failures[0].contains("timed out after 1 seconds"),
        "{failures:?}"
    );
}

#[test]
fn claude_code_node_questions_cancel_and_timeout() {
    let _env = AGENT_BIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    fs::create_dir_all(&settings.project_root).unwrap();
    let bin = install(temp.path(), "claude", FAKE_CLAUDE);
    let old_bin = std::env::var_os("SPARK_CLAUDE_CODE_BIN");
    std::env::set_var("SPARK_CLAUDE_CODE_BIN", &bin);
    let service = AttractorApiService::new_with_runtime_handler_runner_factory(
        settings.clone(),
        attractor_api::harness_runtime_handler_runner_factory(),
    );

    start_node(
        &service,
        &settings,
        temp.path(),
        "claude-ask",
        "claude-code",
        "ASK about the audience",
        json!({}),
    );
    wait(|| {
        assert_ne!(run_status(&settings, "claude-ask"), "failed");
        service.list_pipeline_questions("claude-ask").body["questions"]
            .as_array()
            .is_some_and(|q| q.len() == 1)
    });
    assert_eq!(run_status(&settings, "claude-ask"), "waiting");
    let question = service.list_pipeline_questions("claude-ask").body["questions"][0].clone();
    assert_eq!(question["origin"], "agent_clarification");
    assert_eq!(question["options"][0]["label"], "Developers");
    let path = format!(
        "/attractor/pipelines/claude-ask/questions/{}/answer",
        question["question_id"].as_str().unwrap()
    );
    assert_eq!(
        service
            .dispatch("POST", &path, r#"{"selected_value":"Developers"}"#)
            .status_code,
        200
    );
    wait(|| {
        let status = run_status(&settings, "claude-ask");
        assert_ne!(status, "failed");
        status == "completed"
    });

    assert_cancel_and_timeout(&service, &settings, temp.path(), "claude-code");
    match old_bin {
        Some(value) => std::env::set_var("SPARK_CLAUDE_CODE_BIN", value),
        None => std::env::remove_var("SPARK_CLAUDE_CODE_BIN"),
    }
}

#[test]
fn claude_code_node_without_interrupt_is_terminated_on_cancel_and_timeout() {
    let _env = AGENT_BIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    fs::create_dir_all(&settings.project_root).unwrap();
    let bin = install(temp.path(), "claude", FAKE_CLAUDE_WITHOUT_INTERRUPT);
    let old_bin = std::env::var_os("SPARK_CLAUDE_CODE_BIN");
    std::env::set_var("SPARK_CLAUDE_CODE_BIN", &bin);
    let service = AttractorApiService::new_with_runtime_handler_runner_factory(
        settings.clone(),
        attractor_api::harness_runtime_handler_runner_factory(),
    );
    assert_cancel_and_timeout(&service, &settings, temp.path(), "claude-code");
    for id in ["claude-code-cancel", "claude-code-timeout"] {
        assert_pid_gone(&temp.path().join(id), "tool");
    }
    match old_bin {
        Some(value) => std::env::set_var("SPARK_CLAUDE_CODE_BIN", value),
        None => std::env::remove_var("SPARK_CLAUDE_CODE_BIN"),
    }
}

#[test]
fn codex_node_that_does_not_stop_is_terminated_on_cancel_and_timeout() {
    let _env = AGENT_BIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    fs::create_dir_all(&settings.project_root).unwrap();
    let bin = install(temp.path(), "codex", FAKE_CODEX_UNRESPONSIVE);
    let old_bin = std::env::var_os("SPARK_CODEX_APP_SERVER_BIN");
    let old_runtime = std::env::var_os("ATTRACTOR_CODEX_RUNTIME_ROOT");
    std::env::set_var("SPARK_CODEX_APP_SERVER_BIN", &bin);
    std::env::set_var(
        "ATTRACTOR_CODEX_RUNTIME_ROOT",
        temp.path().join("codex-runtime"),
    );
    let service = AttractorApiService::new_with_runtime_handler_runner_factory(
        settings.clone(),
        attractor_api::harness_runtime_handler_runner_factory(),
    );
    // Ending takes the 10s interrupt grace, then the terminate.
    assert_cancel_and_timeout(&service, &settings, temp.path(), "codex");
    for id in ["codex-cancel", "codex-timeout"] {
        assert_pid_gone(&temp.path().join(id), "started");
        assert_pid_gone(&temp.path().join(id), "tool");
    }
    for (key, value) in [
        ("SPARK_CODEX_APP_SERVER_BIN", old_bin),
        ("ATTRACTOR_CODEX_RUNTIME_ROOT", old_runtime),
    ] {
        match value {
            Some(value) => std::env::set_var(key, value),
            None => std::env::remove_var(key),
        }
    }
}

#[test]
fn codex_node_cancel_and_timeout_interrupt_the_turn() {
    let _env = AGENT_BIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    fs::create_dir_all(&settings.project_root).unwrap();
    let bin = install(temp.path(), "codex", FAKE_CODEX_LONG_TURN);
    let old_bin = std::env::var_os("SPARK_CODEX_APP_SERVER_BIN");
    let old_runtime = std::env::var_os("ATTRACTOR_CODEX_RUNTIME_ROOT");
    std::env::set_var("SPARK_CODEX_APP_SERVER_BIN", &bin);
    std::env::set_var(
        "ATTRACTOR_CODEX_RUNTIME_ROOT",
        temp.path().join("codex-runtime"),
    );
    let service = AttractorApiService::new_with_runtime_handler_runner_factory(
        settings.clone(),
        attractor_api::harness_runtime_handler_runner_factory(),
    );
    assert_cancel_and_timeout(&service, &settings, temp.path(), "codex");
    for (key, value) in [
        ("SPARK_CODEX_APP_SERVER_BIN", old_bin),
        ("ATTRACTOR_CODEX_RUNTIME_ROOT", old_runtime),
    ] {
        match value {
            Some(value) => std::env::set_var(key, value),
            None => std::env::remove_var(key),
        }
    }
}

/// A human steer lands in the running node's turn and journals `delivered`;
/// once the run has ended it is rejected.
fn assert_steer_delivered(
    service: &AttractorApiService,
    settings: &SparkSettings,
    temp: &Path,
    provider: &str,
) {
    let id = format!("{provider}-steer");
    let project = start_node(
        service,
        settings,
        temp,
        &id,
        provider,
        "STEER work",
        json!({}),
    );
    wait(|| project.join("started").exists());
    let path = format!("/attractor/pipelines/{id}/steer");
    let steer = service.dispatch("POST", &path, r#"{"message":"Use the docs."}"#);
    assert_eq!(steer.status_code, 200, "{}", steer.body);
    assert_eq!(steer.body["status"], "delivered", "{}", steer.body);
    assert_eq!(steer.body["delivery_mode"], "live_turn");
    wait(|| run_status(settings, &id) == "completed");
    assert_eq!(
        fs::read_to_string(project.join("steered")).unwrap(),
        "Use the docs."
    );
    let journaled = |status: &str| {
        attractor_runtime::RunStore::for_settings(settings)
            .read_run_bundle(&id)
            .unwrap()
            .unwrap()
            .raw_events
            .iter()
            .any(|event| {
                event.event_type == "HumanInterventionRequested"
                    && event.payload["intervention_status"] == status
            })
    };
    assert!(journaled("delivered"));

    let late = service.dispatch("POST", &path, r#"{"message":"Too late."}"#);
    assert_eq!(late.body["status"], "rejected", "{}", late.body);
    assert_eq!(late.body["reason"], "no_active_agent_node");
    assert!(journaled("rejected"));
}

#[test]
fn human_steer_reaches_a_running_claude_code_node() {
    let _env = AGENT_BIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    fs::create_dir_all(&settings.project_root).unwrap();
    let bin = install(temp.path(), "claude", FAKE_CLAUDE);
    let old_bin = std::env::var_os("SPARK_CLAUDE_CODE_BIN");
    std::env::set_var("SPARK_CLAUDE_CODE_BIN", &bin);
    let service = AttractorApiService::new_with_runtime_handler_runner_factory(
        settings.clone(),
        attractor_api::harness_runtime_handler_runner_factory(),
    );
    assert_steer_delivered(&service, &settings, temp.path(), "claude-code");
    match old_bin {
        Some(value) => std::env::set_var("SPARK_CLAUDE_CODE_BIN", value),
        None => std::env::remove_var("SPARK_CLAUDE_CODE_BIN"),
    }
}

#[test]
fn human_steer_reaches_a_running_codex_node() {
    let _env = AGENT_BIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    fs::create_dir_all(&settings.project_root).unwrap();
    let bin = install(temp.path(), "codex", FAKE_CODEX_LONG_TURN);
    let old_bin = std::env::var_os("SPARK_CODEX_APP_SERVER_BIN");
    let old_runtime = std::env::var_os("ATTRACTOR_CODEX_RUNTIME_ROOT");
    std::env::set_var("SPARK_CODEX_APP_SERVER_BIN", &bin);
    std::env::set_var(
        "ATTRACTOR_CODEX_RUNTIME_ROOT",
        temp.path().join("codex-runtime"),
    );
    let service = AttractorApiService::new_with_runtime_handler_runner_factory(
        settings.clone(),
        attractor_api::harness_runtime_handler_runner_factory(),
    );
    assert_steer_delivered(&service, &settings, temp.path(), "codex");
    for (key, value) in [
        ("SPARK_CODEX_APP_SERVER_BIN", old_bin),
        ("ATTRACTOR_CODEX_RUNTIME_ROOT", old_runtime),
    ] {
        match value {
            Some(value) => std::env::set_var(key, value),
            None => std::env::remove_var(key),
        }
    }
}

#[test]
fn codex_secret_clarification_is_excluded_from_downstream_prompt_while_option_description_reaches_it(
) {
    let _env = AGENT_BIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    fs::create_dir_all(&settings.project_root).unwrap();
    let fake_codex = r#"#!/usr/bin/env python3
import json, sys
cwd = ''
def send(x):
    print(json.dumps(x), flush=True)
while True:
    line = sys.stdin.readline()
    if not line:
        break
    m = json.loads(line)
    if cwd:
        with open(cwd + '/rpc.jsonl', 'a') as f:
            f.write(json.dumps(m) + '\n')
    method = m.get('method')
    if method == 'initialize':
        send({'id': m['id'], 'result': {}})
    elif method == 'thread/start':
        cwd = m['params']['cwd']
        send({'id': m['id'], 'result': {'thread': {'id': 'thread'}}})
    elif method == 'turn/start':
        prompt = ''.join(item.get('text', '') for item in m['params'].get('input', []))
        send({'id': m['id'], 'result': {'turn': {'id': 'turn'}}})
        if 'Ask scope and secret' in prompt:
            send({'id': 'req-1', 'method': 'item/tool/requestUserInput', 'params': {
                'threadId': 'thread', 'turnId': 'turn', 'questions': [
                    {'id': 'scope', 'question': 'Pick scope', 'isSecret': False, 'options': [
                        {'label': 'First', 'description': 'API route only, skip CLI.'},
                        {'label': 'Second', 'description': 'Unselected option.'}]},
                    {'id': 'token', 'question': 'Deploy token?', 'isSecret': True, 'options': []}]}})
        else:
            send({'method': 'item/completed', 'params': {'threadId': 'thread', 'turnId': 'turn',
                'item': {'id': 'msg', 'type': 'agentMessage', 'text': json.dumps({'decision': 'done'})}}})
            send({'method': 'turn/completed', 'params': {'threadId': 'thread', 'turn': {'id': 'turn', 'status': 'completed'}}})
    elif method is None and m.get('id') == 'req-1':
        send({'method': 'item/completed', 'params': {'threadId': 'thread', 'turnId': 'turn',
            'item': {'id': 'msg', 'type': 'agentMessage', 'text': json.dumps({'decision': 'next'})}}})
        send({'method': 'turn/completed', 'params': {'threadId': 'thread', 'turn': {'id': 'turn', 'status': 'completed'}}})
"#;
    let bin = install(temp.path(), "codex", fake_codex);
    let old_bin = std::env::var_os("SPARK_CODEX_APP_SERVER_BIN");
    let old_runtime = std::env::var_os("ATTRACTOR_CODEX_RUNTIME_ROOT");
    std::env::set_var("SPARK_CODEX_APP_SERVER_BIN", &bin);
    std::env::set_var(
        "ATTRACTOR_CODEX_RUNTIME_ROOT",
        temp.path().join("codex-runtime"),
    );
    let service = AttractorApiService::new_with_runtime_handler_runner_factory(
        settings.clone(),
        attractor_api::harness_runtime_handler_runner_factory(),
    );
    let flow = crate::install_flow(
        &settings,
        json!({
            "schema_version": "2",
            "id": "clarify_secret_downstream",
            "nodes": {
                "start": {
                    "kind": "start",
                    "config": {"kind": "start"},
                    "routes": {"next": {"to": "work", "description": "Start work."}}
                },
                "work": {
                    "kind": "agent_task",
                    "config": {"kind": "agent_task", "prompt": "Ask scope and secret"},
                    "contracts": {"response": "decision_envelope"},
                    "routes": {"next": {"to": "review", "description": "Proceed to review."}}
                },
                "review": {
                    "kind": "agent_task",
                    "config": {"kind": "agent_task", "prompt": "Review the work"},
                    "contracts": {"response": "decision_envelope"},
                    "routes": {"done": {"to": "done", "description": "Complete."}}
                },
                "done": {
                    "kind": "exit",
                    "config": {"kind": "exit", "result": {"name": "completed", "outcome": "success"}}
                }
            }
        }),
    );
    let start = service.start_pipeline(PipelineStartRequest {
        run_id: Some("secret-downstream".into()),
        working_directory: settings.project_root.to_string_lossy().into(),
        llm_provider: Some("codex".into()),
        model: Some("test-model".into()),
        flow_name: Some(flow),
        ..Default::default()
    });
    assert_eq!(start.status_code, 200, "{}", start.body);
    wait(|| {
        service.list_pipeline_questions("secret-downstream").body["questions"]
            .as_array()
            .is_some_and(|q| q.len() == 2)
    });
    let questions = service.list_pipeline_questions("secret-downstream").body["questions"]
        .as_array()
        .unwrap()
        .clone();
    for q in &questions {
        let qid = q["question_id"].as_str().unwrap();
        let body = if q["agent_question_id"] == "scope" {
            r#"{"selected_value":"First","note":"Keep CLI out of scope."}"#
        } else {
            r#"{"selected_value":"top-secret-codex-token-999","note":"secret-note-999"}"#
        };
        let path = format!("/attractor/pipelines/secret-downstream/questions/{qid}/answer");
        assert_eq!(service.dispatch("POST", &path, body).status_code, 200);
    }
    wait(|| {
        let status = run_status(&settings, "secret-downstream");
        assert_ne!(
            status,
            "failed",
            "{:?}",
            stage_failures(&settings, "secret-downstream")
        );
        status == "completed"
    });
    let rpc = fs::read_to_string(settings.project_root.join("rpc.jsonl")).unwrap();
    let review_turn = rpc
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|m| {
            m.get("method").and_then(Value::as_str) == Some("turn/start")
                && m["params"]["input"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|item| item.get("text").and_then(Value::as_str))
                    .any(|text| text.contains("Review the work"))
        })
        .expect("downstream review turn/start");
    let review_prompt = review_turn["params"]["input"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("");
    assert!(
        review_prompt.contains("API route only, skip CLI."),
        "{review_prompt}"
    );
    assert!(
        review_prompt.contains("Keep CLI out of scope."),
        "{review_prompt}"
    );
    for secret in [
        "top-secret-codex-token-999",
        "secret-note-999",
        "Deploy token?",
        "Unselected option.",
    ] {
        assert!(
            !review_prompt.contains(secret),
            "{secret} leaked into downstream turn/start: {review_prompt}"
        );
    }
    if let Some(value) = old_bin {
        std::env::set_var("SPARK_CODEX_APP_SERVER_BIN", value);
    } else {
        std::env::remove_var("SPARK_CODEX_APP_SERVER_BIN");
    }
    if let Some(value) = old_runtime {
        std::env::set_var("ATTRACTOR_CODEX_RUNTIME_ROOT", value);
    } else {
        std::env::remove_var("ATTRACTOR_CODEX_RUNTIME_ROOT");
    }
}

#[test]
fn clarification_pauses_node_timeout_rejects_concurrent_answers_and_updates_transcript() {
    use std::sync::{Arc, Barrier};
    let _env = AGENT_BIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    fs::create_dir_all(&settings.project_root).unwrap();
    let bin = install(temp.path(), "claude", FAKE_CLAUDE);
    let old_bin = std::env::var_os("SPARK_CLAUDE_CODE_BIN");
    std::env::set_var("SPARK_CLAUDE_CODE_BIN", &bin);

    let conv_store = spark_storage::ConversationStore::open(settings.data_dir.clone()).unwrap();
    let factory_store = Arc::clone(&conv_store);
    let service = Arc::new(
        AttractorApiService::new_with_runtime_handler_runner_factory(
            settings.clone(),
            Arc::new(move || {
                attractor_runtime::RuntimeHandlerRunner::new()
                    .with_harness_codergen_backend()
                    .with_blocking_human_gates()
                    .with_conversation_store(Arc::clone(&factory_store))
            }),
        ),
    );

    start_node(
        &service,
        &settings,
        temp.path(),
        "claude-timeout-pause",
        "claude-code",
        "ASK about the audience",
        json!({"timeout": "1s"}),
    );
    wait(|| {
        assert_ne!(run_status(&settings, "claude-timeout-pause"), "failed");
        service.list_pipeline_questions("claude-timeout-pause").body["questions"]
            .as_array()
            .is_some_and(|q| q.len() == 1)
    });

    // Wait past the 1s node timeout while the human clarification is open.
    thread::sleep(Duration::from_millis(1250));
    assert_eq!(
        run_status(&settings, "claude-timeout-pause"),
        "waiting",
        "human clarification wait must pause the node timeout clock"
    );

    let question =
        service.list_pipeline_questions("claude-timeout-pause").body["questions"][0].clone();
    let question_id = question["question_id"].as_str().unwrap().to_string();
    let path = format!("/attractor/pipelines/claude-timeout-pause/questions/{question_id}/answer");

    // Race 6 concurrent answers: exactly one must succeed.
    let barrier = Arc::new(Barrier::new(6));
    let handles: Vec<_> = (0..6)
        .map(|_| {
            let service = Arc::clone(&service);
            let barrier = Arc::clone(&barrier);
            let path = path.clone();
            thread::spawn(move || {
                barrier.wait();
                service
                    .dispatch("POST", &path, r#"{"selected_value":"Developers"}"#)
                    .status_code
            })
        })
        .collect();
    let codes: Vec<u16> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(
        codes.iter().filter(|&&code| code == 200).count(),
        1,
        "expected exactly one accepted answer across concurrent requests, got {codes:?}"
    );

    wait(|| {
        let status = run_status(&settings, "claude-timeout-pause");
        assert_ne!(
            status,
            "failed",
            "{:?}",
            stage_failures(&settings, "claude-timeout-pause")
        );
        status == "completed"
    });

    let run_bundle = attractor_runtime::RunStore::for_settings(&settings)
        .read_run_bundle("claude-timeout-pause")
        .unwrap()
        .unwrap();
    assert!(
        !run_bundle.paths.root.join("clarifications").exists(),
        "no clarifications flock directory should be created on disk"
    );

    // SQLite run_node conversation reflects the answered question state.
    let repo = spark_storage::ConversationRepository::new(conv_store);
    let conversation_id = attractor_runtime::execution_conversation_id(
        "claude-timeout-pause",
        "work",
        question["stage_index"].as_u64().unwrap(),
        question["attempt"].as_u64().unwrap(),
    );
    let snapshot = repo
        .read_snapshot(&conversation_id, None)
        .unwrap()
        .expect("run_node snapshot");
    let question_segment = snapshot["segments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|seg| seg["kind"] == "request_user_input")
        .expect("run_node transcript should contain request_user_input segment");
    assert_eq!(question_segment["status"], "complete");
    assert_eq!(question_segment["request_user_input"]["status"], "answered");

    match old_bin {
        Some(value) => std::env::set_var("SPARK_CLAUDE_CODE_BIN", value),
        None => std::env::remove_var("SPARK_CLAUDE_CODE_BIN"),
    }
}

#[test]
fn acp_form_clarification_wakes_in_process_and_records_owner_answer() {
    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    fs::create_dir_all(&settings.project_root).unwrap();
    fs::create_dir_all(&settings.config_dir).unwrap();
    let log_path = temp.path().join("acp.log");
    let script = json!({
        "log": log_path,
        "answers": [json!({"decision": "done"}).to_string()],
        "forms": [{
            "params": {
                "mode": "form",
                "message": "Pick deployment target.",
                "requestedSchema": {
                    "type": "object",
                    "properties": {
                        "target": {
                            "type": "string",
                            "title": "Target",
                            "enum": ["staging", "prod"]
                        }
                    },
                    "required": ["target"]
                }
            }
        }]
    });
    let fake_acp = env!("CARGO_BIN_EXE_attractor-api-fake-acp");
    fs::write(
        settings.config_dir.join("spark.toml"),
        format!(
            "[agents.acp_harnesses.fake]\nname = \"Fake ACP\"\nexecutable = {}\n\
             [agents.acp_harnesses.fake.env]\nSPARK_FAKE_ACP = {}\n",
            serde_json::to_string(fake_acp).unwrap(),
            serde_json::to_string(&script.to_string()).unwrap(),
        ),
    )
    .unwrap();

    let service = AttractorApiService::new_with_runtime_handler_runner_factory(
        settings.clone(),
        attractor_api::harness_runtime_handler_runner_factory(),
    );
    let project = temp.path().join("acp-form-run");
    fs::create_dir_all(&project).unwrap();
    let start = service.start_pipeline(PipelineStartRequest {
        run_id: Some("acp-form-run".into()),
        working_directory: project.to_string_lossy().into(),
        llm_provider: Some("acp:fake".into()),
        model: Some(spark_common::agent_settings::ACP_HARNESS_DEFAULT_MODEL.into()),
        flow_name: Some(crate::install_flow(
            &settings,
            json!({
                "schema_version": "2",
                "id": "acp-form-run",
                "nodes": {
                    "start": {
                        "kind": "start",
                        "config": {"kind": "start"},
                        "routes": {
                            "next": {"to": "work", "description": "Enter the first workflow step."}
                        }
                    },
                    "work": {
                        "kind": "agent_task",
                        "config": {"kind": "agent_task", "prompt": "Ask deployment target"},
                        "contracts": {"response": "decision_envelope"},
                        "routes": {
                            "done": {"to": "done", "description": "The step is complete."}
                        }
                    },
                    "done": {
                        "kind": "exit",
                        "config": {
                            "kind": "exit",
                            "result": {"name": "completed", "outcome": "success"}
                        }
                    }
                }
            }),
        )),
        ..Default::default()
    });
    assert_eq!(start.status_code, 200, "{}", start.body);
    wait(|| {
        let status = run_status(&settings, "acp-form-run");
        assert_ne!(
            status,
            "failed",
            "{:?}",
            stage_failures(&settings, "acp-form-run")
        );
        service.list_pipeline_questions("acp-form-run").body["questions"]
            .as_array()
            .is_some_and(|q| q.len() == 1)
    });
    assert_eq!(run_status(&settings, "acp-form-run"), "waiting");
    let question = service.list_pipeline_questions("acp-form-run").body["questions"][0].clone();
    assert_eq!(question["origin"], "agent_clarification");
    assert_eq!(question["question_type"], "FORM");
    let qid = question["question_id"].as_str().unwrap();
    let path = format!("/attractor/pipelines/acp-form-run/questions/{qid}/answer");
    let answer = service.dispatch(
        "POST",
        &path,
        &json!({"form": {"action": "accept", "content": {"target": "staging"}}}).to_string(),
    );
    assert_eq!(answer.status_code, 200, "{}", answer.body);

    wait(|| {
        let status = run_status(&settings, "acp-form-run");
        assert_ne!(
            status,
            "failed",
            "{:?}",
            stage_failures(&settings, "acp-form-run")
        );
        status == "completed"
    });

    let bundle = attractor_runtime::RunStore::for_settings(&settings)
        .read_run_bundle("acp-form-run")
        .unwrap()
        .unwrap();
    let owner_answers = attractor_runtime::clarification::owner_answers(&bundle.paths).unwrap();
    assert_eq!(owner_answers.len(), 1);
    assert_eq!(owner_answers[0].question, "Pick deployment target.");
    assert_eq!(
        owner_answers[0].answer,
        json!({"action": "accept", "content": {"target": "staging"}})
    );
    assert!(
        !bundle.paths.root.join("clarifications").exists(),
        "no clarifications flock directory should be created on disk"
    );
}
