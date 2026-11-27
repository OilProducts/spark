use std::collections::BTreeMap;
use std::io;
use std::sync::{Arc, Mutex};

use attractor_core::{OutcomeStatus, RawRuntimeEvent, RunRecord};
use attractor_execution::{
    run_worker_node_from_reader_writer, CommandResult, CommandSpec, ContainerCommandRunner,
    ContainerizedNodeExecutor, EventFrame, ExecutionMode, ExecutionProfile,
    ExecutionProfileSelection, ResultFrame, RunRootMetadata, WorkerFrame, WorkerNodeRequest,
};
use attractor_runtime::{
    CreateRunRequest, NodeExecutionRequest, NodeExecutor, RunStore, RuntimeHandlerRunner,
    HANDLER_CODERGEN,
};
use serde_json::json;

#[derive(Clone)]
struct StreamingFake {
    frames: Vec<String>,
    exit_code: i32,
    stderr: String,
    io_failure: bool,
    delivered: Arc<Mutex<usize>>,
    after_first_line: Option<Arc<dyn Fn() + Send + Sync>>,
    expected_identity: Option<(u64, u64)>,
}

impl ContainerCommandRunner for StreamingFake {
    fn command_exists(&self, _: &str) -> bool {
        true
    }

    fn run(&mut self, spec: CommandSpec) -> io::Result<CommandResult> {
        Ok(CommandResult {
            exit_code: 0,
            stdout: if spec.args.first().map(String::as_str) == Some("run") {
                "container-id\n".into()
            } else {
                String::new()
            },
            stderr: String::new(),
        })
    }

    fn run_streaming(
        &mut self,
        spec: CommandSpec,
        callback: &mut dyn FnMut(&str),
    ) -> io::Result<CommandResult> {
        if self.io_failure {
            return Err(io::Error::other("stream broke"));
        }
        if let Some(expected) = self.expected_identity {
            let request: attractor_execution::WorkerNodeRequest =
                serde_json::from_str(spec.stdin.trim()).unwrap();
            assert_eq!((request.stage_index, request.attempt), expected);
        }
        let mut stdout = String::new();
        for frame in &self.frames {
            callback(frame);
            *self.delivered.lock().unwrap() += 1;
            if *self.delivered.lock().unwrap() == 1 {
                if let Some(after_first_line) = &self.after_first_line {
                    after_first_line();
                }
            }
            stdout.push_str(frame);
            stdout.push('\n');
        }
        Ok(CommandResult {
            exit_code: self.exit_code,
            stdout,
            stderr: self.stderr.clone(),
        })
    }
}

fn event(kind: &str, run_id: &str, sequence: u64) -> String {
    serde_json::to_string(&WorkerFrame::Event(EventFrame {
        event: RawRuntimeEvent {
            sequence: Some(sequence),
            event_type: kind.into(),
            run_id: run_id.into(),
            emitted_at: "2026-07-22T12:00:00Z".into(),
            payload: BTreeMap::from([("node_id".into(), json!("task"))]),
        },
    }))
    .unwrap()
}

fn result() -> String {
    serde_json::to_string(&WorkerFrame::Result(ResultFrame {
        outcome: json!({
            "status": "completed", "decision": "done",
            "context_updates": {}, "failure_reason": "", "notes": "",
            "retryable": false, "raw_response_text": "ok"
        }),
        context: Default::default(),
    }))
    .unwrap()
}

fn fixture(
    frames: Vec<String>,
) -> (
    tempfile::TempDir,
    ContainerizedNodeExecutor,
    NodeExecutionRequest,
    Arc<Mutex<usize>>,
    Arc<Mutex<Vec<String>>>,
) {
    let temp = tempfile::tempdir().unwrap();
    let run_id = "stream-run";
    let store = RunStore::for_runs_dir(temp.path().join("runs"));
    let paths = store
        .create_run(CreateRunRequest {
            record: RunRecord::new(run_id, temp.path().to_string_lossy()),
            checkpoint: None,
            manifest: None,
            flow_definition_json: None,
            flow_files: None,
        })
        .unwrap();
    let flow = attractor_dsl::validated_flow(
        serde_json::from_value(json!({
            "schema_version": "2",
            "id": "stream",
            "nodes": {
                "task": {
                    "kind": "start",
                    "config": { "kind": "start" },
                    "routes": { "next": { "to": "done", "description": "Enter the first workflow step." } }
                },
                "done": {
                    "kind": "exit",
                    "config": { "kind": "exit", "result": { "name": "completed", "outcome": "success" } }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let delivered = Arc::new(Mutex::new(0));
    let notifications = Arc::new(Mutex::new(Vec::new()));
    let observer_notifications = notifications.clone();
    let runner = RuntimeHandlerRunner::new().with_run_event_observer(Arc::new(move |run_id| {
        observer_notifications
            .lock()
            .unwrap()
            .push(run_id.to_string());
    }));
    let profile = ExecutionProfile {
        id: "container".into(),
        label: "Container".into(),
        mode: ExecutionMode::LocalContainer,
        enabled: true,
        image: Some("worker:test".into()),
        capabilities: vec![],
        metadata: BTreeMap::new(),
    };
    let executor = ContainerizedNodeExecutor::new(
        ExecutionProfileSelection {
            profile,
            selected_profile_id: "container".into(),
            selection_source: "test".into(),
        },
        runner,
    )
    .with_command_runner(StreamingFake {
        frames,
        exit_code: 0,
        stderr: String::new(),
        io_failure: false,
        delivered: delivered.clone(),
        after_first_line: None,
        expected_identity: None,
    });
    let node = flow.nodes["task"].clone();
    let request = NodeExecutionRequest {
        node_id: "task".into(),
        stage_index: 0,
        attempt: 0,
        context: Default::default(),
        prompt: String::new(),
        node_attrs: attractor_runtime::flow_runtime::node_attrs_for_handler("task", &node),
        node,
        flow,
        outgoing_edges: vec![],
        run_paths: Some(paths),
        run_workdir: temp.path().into(),
        run_id: run_id.into(),
        agent_settings: [("task".to_string(), Default::default())].into(),
    };
    (temp, executor, request, delivered, notifications)
}

#[test]
fn streams_canonical_events_to_host_once_in_order_before_exit_and_notifies() {
    let frames = vec![
        event("first", "worker-run", 41),
        event("second", "worker-run", 42),
        result(),
    ];
    let (_temp, mut executor, request, delivered, notifications) = fixture(frames.clone());
    let paths = request.run_paths.clone().unwrap();
    let live_observed = Arc::new(Mutex::new(false));
    let live_observed_from_runner = live_observed.clone();
    let live_notifications = notifications.clone();
    let live_paths = paths.clone();
    let initial_event_count = attractor_runtime::read_raw_events(&paths).unwrap().len();
    executor = executor.with_command_runner(StreamingFake {
        frames,
        exit_code: 0,
        stderr: String::new(),
        io_failure: false,
        delivered: delivered.clone(),
        after_first_line: Some(Arc::new(move || {
            let persisted = attractor_runtime::read_raw_events(&live_paths).unwrap();
            assert_eq!(persisted.len(), initial_event_count);
            assert_eq!(&*live_notifications.lock().unwrap(), &["stream-run"]);
            *live_observed_from_runner.lock().unwrap() = true;
        })),
        expected_identity: Some((7, 2)),
    });
    let mut request = request;
    request.stage_index = 7;
    request.attempt = 2;
    let outcome = executor.execute(request).unwrap();
    assert_eq!(outcome.status, OutcomeStatus::Completed);
    assert_eq!(*delivered.lock().unwrap(), 3);
    assert!(*live_observed.lock().unwrap());
    assert_eq!(
        attractor_runtime::read_raw_events(&paths).unwrap().len(),
        initial_event_count
    );
    assert_eq!(
        &*notifications.lock().unwrap(),
        &["stream-run", "stream-run"]
    );
}

/// Records every container command spec, answering like [`StreamingFake`].
struct Recording(StreamingFake, Arc<Mutex<Vec<CommandSpec>>>);

impl ContainerCommandRunner for Recording {
    fn command_exists(&self, name: &str) -> bool {
        self.0.command_exists(name)
    }

    fn run(&mut self, spec: CommandSpec) -> io::Result<CommandResult> {
        self.1.lock().unwrap().push(spec.clone());
        self.0.run(spec)
    }

    fn run_streaming(
        &mut self,
        spec: CommandSpec,
        callback: &mut dyn FnMut(&str),
    ) -> io::Result<CommandResult> {
        self.0.run_streaming(spec, callback)
    }
}

#[test]
fn containers_mount_the_project_work_dir_at_its_own_path_or_refuse_to_start() {
    let (temp, _, mut request, _, _) = fixture(vec![]);
    let work = temp.path().join("projects/project-id/work");
    request.context.insert(
        attractor_runtime::PROJECT_WORK_DIR_KEY.into(),
        json!(work.to_string_lossy()),
    );
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let execute = |mounts: Vec<String>| {
        let profile = ExecutionProfile {
            id: "container".into(),
            label: "Container".into(),
            mode: ExecutionMode::LocalContainer,
            enabled: true,
            image: Some("worker:test".into()),
            capabilities: vec![],
            metadata: BTreeMap::from([("container.mounts".into(), json!(mounts))]),
        };
        ContainerizedNodeExecutor::new(
            ExecutionProfileSelection {
                profile,
                selected_profile_id: "container".into(),
                selection_source: "test".into(),
            },
            RuntimeHandlerRunner::new(),
        )
        .with_command_runner(Recording(
            StreamingFake {
                frames: vec![result()],
                exit_code: 0,
                stderr: String::new(),
                io_failure: false,
                delivered: Arc::new(Mutex::new(0)),
                after_first_line: None,
                expected_identity: None,
            },
            recorded.clone(),
        ))
        .execute(request.clone())
    };
    let started = || {
        recorded
            .lock()
            .unwrap()
            .iter()
            .find(|spec| spec.args.first().map(String::as_str) == Some("run"))
            .cloned()
    };

    let missing = execute(vec![]).unwrap_err();
    assert!(
        missing.message.contains("is not an existing directory"),
        "{}",
        missing.message
    );
    assert!(started().is_none());

    std::fs::create_dir_all(&work).unwrap();
    let invalid = execute(vec!["not-a-mount".into()]).unwrap_err();
    assert!(invalid.message.contains("must be host:container"));
    assert!(started().is_none());

    let shadowing = format!(
        "{}:{}",
        temp.path().display(),
        work.join("checkouts").display()
    );
    let conflict = execute(vec![shadowing]).unwrap_err();
    assert!(
        conflict
            .message
            .contains("conflicts with the project work directory"),
        "{}",
        conflict.message
    );
    assert!(started().is_none());

    let extra_mount = format!("{}:/other:ro", temp.path().display());
    let outcome = execute(vec![extra_mount.clone()]).unwrap();
    assert_eq!(outcome.status, OutcomeStatus::Completed);
    let run_spec = started().expect("container started");
    let run = &run_spec.args;
    let mount = format!(
        "{}:{}:rw",
        work.canonicalize().unwrap().display(),
        work.display()
    );
    assert!(
        run.windows(2)
            .any(|pair| pair[0] == "-v" && pair[1] == mount),
        "{run:?}"
    );
    assert!(
        run.windows(2)
            .any(|pair| pair[0] == "-v" && pair[1] == extra_mount),
        "{run:?}"
    );
    for (key, expected) in [
        (
            spark_common::project::PROJECT_PATH_ENV,
            request.run_workdir.to_string_lossy().to_string(),
        ),
        (
            spark_common::project::PROJECT_WORK_DIR_ENV,
            work.to_string_lossy().to_string(),
        ),
        (spark_common::project::RUN_ID_ENV, request.run_id.clone()),
    ] {
        assert!(
            run.windows(2).any(|pair| pair[0] == "-e" && pair[1] == key),
            "missing -e {key} in {run:?}"
        );
        assert_eq!(
            run_spec.env.get(key).map(String::as_str),
            Some(expected.as_str()),
            "env {key}"
        );
    }
}

#[test]
fn rejects_every_invalid_stream_shape_with_diagnostics() {
    let cases = [
        (vec!["not-json".into()], "invalid worker protocol frame"),
        (vec![result(), result()], "after its result"),
        (
            vec![result(), event("late", "stream-run", 1)],
            "after its result",
        ),
        (vec![], "without a result payload"),
        (
            vec![serde_json::to_string(&WorkerFrame::HumanGateRequest(
                attractor_execution::HumanGateRequestFrame {
                    question: attractor_runtime::HumanQuestion {
                        text: "?".into(),
                        stage: "task".into(),
                        options: vec![],
                    },
                },
            ))
            .unwrap()],
            "unexpected worker protocol frame",
        ),
    ];
    for (frames, expected) in cases {
        let (_temp, mut executor, request, _, _) = fixture(frames);
        let error = executor.execute(request).unwrap_err();
        assert!(error.message.contains(expected), "{}", error.message);
    }
}

#[test]
fn reports_streaming_and_nonzero_exit_failures() {
    let (_temp, mut executor, request, _, _) = fixture(vec![]);
    executor = executor.with_command_runner(StreamingFake {
        frames: vec![],
        exit_code: 0,
        stderr: String::new(),
        io_failure: true,
        delivered: Arc::new(Mutex::new(0)),
        after_first_line: None,
        expected_identity: None,
    });
    assert!(executor
        .execute(request)
        .unwrap_err()
        .message
        .contains("stream broke"));

    let (_temp, mut executor, request, _, _) = fixture(vec![result()]);
    executor = executor.with_command_runner(StreamingFake {
        frames: vec![result()],
        exit_code: 17,
        stderr: "worker exploded".into(),
        io_failure: false,
        delivered: Arc::new(Mutex::new(0)),
        after_first_line: None,
        expected_identity: None,
    });
    let error = executor.execute(request).unwrap_err();
    assert!(error.message.contains("exit code 17") && error.message.contains("worker exploded"));
}

#[test]
fn worker_protocol_preserves_repeated_visit_and_retry_execution_identity() {
    let temp = tempfile::tempdir().unwrap();
    let run_id = "worker-identity";
    let store = RunStore::for_runs_dir(temp.path().join("runs"));
    let paths = store
        .create_run(CreateRunRequest {
            record: RunRecord::new(run_id, temp.path().to_string_lossy()),
            checkpoint: None,
            manifest: None,
            flow_definition_json: None,
            flow_files: None,
        })
        .unwrap();
    let flow = attractor_dsl::validated_flow(
        serde_json::from_value(json!({
            "schema_version": "2",
            "id": "worker-identity",
            "nodes": {
                "start": {
                    "kind": "start",
                    "config": { "kind": "start" },
                    "routes": { "next": { "to": "task", "description": "Enter the first workflow step." } }
                },
                "task": {
                    "kind": "agent_task",
                    "config": { "kind": "agent_task", "prompt": "" },
                    "contracts": { "response": "decision_envelope" },
                    "routes": { "done": { "to": "done", "description": "The task is complete." } }
                },
                "done": {
                    "kind": "exit",
                    "config": { "kind": "exit", "result": { "name": "completed", "outcome": "success" } }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    for (stage_index, attempt) in [(3, 0), (3, 1), (4, 0)] {
        let request = WorkerNodeRequest {
            run_id: run_id.into(),
            flow: flow.clone(),
            node_id: "task".into(),
            stage_index,
            attempt,
            prompt: String::new(),
            context: Default::default(),
            context_logs: Vec::new(),
            logs_root: Some(paths.logs_dir()),
            working_dir: temp.path().into(),
            backend_name: None,
            agent_settings: [("task".to_string(), Default::default())].into(),
            config_dir: None,
            run_root: Some(RunRootMetadata {
                runs_root: paths.runs_root.clone(),
                project_id: paths.project_id.clone(),
                root: paths.root.clone(),
            }),
        };
        let mut runner = RuntimeHandlerRunner::new();
        runner.register_thread_safe_handler_fn(HANDLER_CODERGEN, |runtime| {
            let root = runtime
                .run_paths
                .as_ref()
                .unwrap()
                .logs_dir()
                .join(&runtime.node_id)
                .join("executions")
                .join(format!("{}-{}", runtime.stage_index, runtime.attempt));
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(
                root.join("events.jsonl"),
                "{\"type\":\"provider_detail\"}\n",
            )
            .unwrap();
            Ok(attractor_core::Outcome::completed("done"))
        });
        let input = serde_json::to_vec(&request).unwrap();
        assert_eq!(
            run_worker_node_from_reader_writer(input.as_slice(), Vec::new(), runner),
            0
        );
    }

    for identity in ["3-0", "3-1", "4-0"] {
        let events = paths
            .logs_dir()
            .join("task/executions")
            .join(identity)
            .join("events.jsonl");
        assert!(events.is_file(), "missing {}", events.display());
    }
    assert!(attractor_runtime::read_raw_events(&paths)
        .unwrap()
        .iter()
        .all(|event| event.event_type != "CodergenAdapter"));
}

#[test]
fn finalization_records_both_removal_failure_types_and_never_retries() {
    struct RemovalFailure {
        launch_error: bool,
        removals: Arc<Mutex<usize>>,
    }
    impl ContainerCommandRunner for RemovalFailure {
        fn command_exists(&self, _: &str) -> bool {
            true
        }
        fn run(&mut self, spec: CommandSpec) -> io::Result<CommandResult> {
            if spec.args[0] == "rm" {
                *self.removals.lock().unwrap() += 1;
                if self.launch_error {
                    return Err(io::Error::other("removal launch failed"));
                }
                return Ok(CommandResult {
                    exit_code: 1,
                    stdout: String::new(),
                    stderr: "removal failed".into(),
                });
            }
            Ok(CommandResult {
                exit_code: 0,
                stdout: if spec.args[0] == "run" {
                    "container-id".into()
                } else {
                    String::new()
                },
                stderr: String::new(),
            })
        }
        fn run_streaming(
            &mut self,
            _: CommandSpec,
            callback: &mut dyn FnMut(&str),
        ) -> io::Result<CommandResult> {
            callback(&result());
            Ok(CommandResult {
                exit_code: 0,
                stdout: result(),
                stderr: String::new(),
            })
        }
    }
    for launch_error in [false, true] {
        let (_temp, executor, request, _, _) = fixture(vec![]);
        let removals = Arc::new(Mutex::new(0));
        let mut executor = executor
            .keep_container_open()
            .with_command_runner(RemovalFailure {
                launch_error,
                removals: removals.clone(),
            });
        assert_eq!(
            executor.execute(request).unwrap().status,
            OutcomeStatus::Completed
        );
        assert_eq!(*removals.lock().unwrap(), 0);
        executor.finalize();
        assert!(executor.take_cleanup_error().unwrap().contains("removal"));
        executor.finalize();
        drop(executor);
        assert_eq!(*removals.lock().unwrap(), 1);
    }
}

/// Asks one question, or the form it holds, through the flow clarification
/// handler and answers with what it receives, as an agent backend inside a
/// worker would.
struct AskingBackend(
    Option<spark_agent_adapter::codergen::ClarificationHandler>,
    Option<serde_json::Value>,
);

impl spark_agent_adapter::CodergenBackend for AskingBackend {
    fn set_clarification_handler(
        &mut self,
        handler: spark_agent_adapter::codergen::ClarificationHandler,
    ) {
        self.0 = Some(handler);
    }

    fn run(
        &mut self,
        _: spark_agent_adapter::CodergenBackendRequest,
    ) -> Result<spark_agent_adapter::CodergenBackendOutput, spark_agent_adapter::CodergenError>
    {
        let handler = self
            .0
            .as_ref()
            .expect("worker sets a clarification handler");
        if let Some(form) = &self.1 {
            let mut poll = handler(json!({"agent_request_id": "f1", "form": form}))
                .map_err(spark_agent_adapter::CodergenError::Backend)?;
            let reply = loop {
                match poll().map_err(spark_agent_adapter::CodergenError::Backend)? {
                    Some(spark_agent_adapter::codergen::ClarificationReply::Form(reply)) => {
                        break reply
                    }
                    Some(other) => panic!("a form answered with {other:?}"),
                    None => std::thread::sleep(std::time::Duration::from_millis(25)),
                }
            };
            return Ok(spark_agent_adapter::CodergenBackendOutput {
                response: spark_agent_adapter::CodergenBackendResponse::Text(
                    json!({"decision": "done", "notes": json!(reply).to_string()}).to_string(),
                ),
                events: Vec::new(),
                usage: None,
                resume_metadata: Default::default(),
            });
        }
        let mut poll = handler(json!({"agent_request_id": "q1", "questions": [
            {"id": "question-1", "question": "Which audience?", "options": []}
        ]}))
        .map_err(spark_agent_adapter::CodergenError::Backend)?;
        let answers = loop {
            if let Some(answers) =
                spark_agent_adapter::codergen::ClarificationReply::polled_answers(poll())
                    .map_err(spark_agent_adapter::CodergenError::Backend)?
            {
                break answers;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        };
        Ok(spark_agent_adapter::CodergenBackendOutput {
            response: spark_agent_adapter::CodergenBackendResponse::Text(
                serde_json::json!({
                    "decision": "done",
                    "notes": format!("Audience: {}", answers["question-1"]),
                })
                .to_string(),
            ),
            events: Vec::new(),
            usage: None,
            resume_metadata: Default::default(),
        })
    }
}

#[test]
fn worker_clarification_reaches_the_host_journal_and_reads_its_answer() {
    let (question, result) = worker_clarification(None, |run_id, question| {
        attractor_runtime::human_gate_answered_event(
            run_id,
            question["question_id"].as_str().unwrap(),
            Some("task".into()),
            None,
            None,
            "Developers",
            None,
        )
    });
    assert_eq!(question["question_type"], "FREEFORM");
    assert_eq!(result.outcome["notes"], "Audience: Developers");
}

#[test]
fn worker_form_clarification_is_one_gate_whose_typed_reply_reaches_the_agent() {
    let form = json!({"harness": "acp:fake", "harness_label": "Fake", "message": "Pick.",
        "schema": {"type": "object", "properties": {"count": {"type": "integer"}},
            "required": ["count"]}});
    let reply = json!({"action": "accept", "content": {"count": 0}});
    let (question, result) = worker_clarification(Some(form.clone()), |run_id, question| {
        let mut answer = attractor_runtime::human_gate_answered_event(
            run_id,
            question["question_id"].as_str().unwrap(),
            Some("task".into()),
            None,
            None,
            "Accepted.\ncount: 0",
            None,
        );
        answer.payload.insert("form_reply".into(), reply.clone());
        answer
    });
    assert_eq!(question["question_type"], "FORM");
    assert_eq!(question["form"], form);
    assert_eq!(question["prompt"], "Pick.");
    assert_eq!(question["agent_request_id"], "f1");
    assert_eq!(
        result.outcome["notes"],
        reply.to_string(),
        "typed, not stringified"
    );
}

/// Runs a worker node whose agent asks one clarification, `form` if given,
/// and answers its single host gate with `answer`. Returns the gate as asked
/// and the node's result.
fn worker_clarification(
    form: Option<serde_json::Value>,
    answer: impl FnOnce(&str, &serde_json::Value) -> RawRuntimeEvent,
) -> (serde_json::Value, ResultFrame) {
    let temp = tempfile::tempdir().unwrap();
    let run_id = "worker-clarify";
    let store = RunStore::for_runs_dir(temp.path().join("runs"));
    let mut record = RunRecord::new(run_id, temp.path().to_string_lossy());
    record.status = "running".into();
    let paths = store
        .create_run(CreateRunRequest {
            record,
            ..Default::default()
        })
        .unwrap();
    let flow = attractor_dsl::validated_flow(
        serde_json::from_value(json!({
            "schema_version": "2",
            "id": "worker-clarify",
            "nodes": {
                "start": {
                    "kind": "start",
                    "config": { "kind": "start" },
                    "routes": { "next": { "to": "task", "description": "Enter the first workflow step." } }
                },
                "task": {
                    "kind": "agent_task",
                    "config": {
                        "kind": "agent_task",
                        "prompt": "Pick an audience"
                    },
                    "contracts": { "response": "decision_envelope" },
                    "routes": { "done": { "to": "done", "description": "The audience is chosen." } }
                },
                "done": {
                    "kind": "exit",
                    "config": { "kind": "exit", "result": { "name": "completed", "outcome": "success" } }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let request = WorkerNodeRequest {
        run_id: run_id.into(),
        flow,
        node_id: "task".into(),
        stage_index: 1,
        attempt: 0,
        prompt: "Pick an audience".into(),
        context: Default::default(),
        context_logs: Vec::new(),
        logs_root: Some(paths.logs_dir()),
        working_dir: temp.path().into(),
        backend_name: None,
        agent_settings: [("task".to_string(), Default::default())].into(),
        config_dir: None,
        run_root: Some(RunRootMetadata {
            runs_root: paths.runs_root.clone(),
            project_id: paths.project_id.clone(),
            root: paths.root.clone(),
        }),
    };
    let input = serde_json::to_vec(&request).unwrap();
    let frames = SharedFrames::default();
    let worker_frames = frames.clone();
    let worker = std::thread::spawn(move || {
        let runner = RuntimeHandlerRunner::new()
            .with_codergen_backend_factory(move || Box::new(AskingBackend(None, form.clone())));
        run_worker_node_from_reader_writer(input.as_slice(), worker_frames, runner)
    });

    // The host reads questions from its own journal, not the worker's frames.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    let question = loop {
        if let Some(event) = attractor_runtime::read_raw_events(&paths)
            .unwrap()
            .into_iter()
            .find(|event| event.event_type == "human_gate")
        {
            break event;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no human_gate in host journal"
        );
        std::thread::sleep(std::time::Duration::from_millis(25));
    };
    assert_eq!(question.payload["origin"], "agent_clarification");
    assert_eq!(
        store.read_run_record(&paths).unwrap().unwrap().status,
        "waiting"
    );
    let question = json!(question.payload);
    let mut answer = answer(run_id, &question);
    answer.payload.insert(
        "clarification_id".into(),
        question["clarification_id"].clone(),
    );
    attractor_runtime::clarification::accept_answer(&store, &paths, &question, answer).unwrap();

    assert_eq!(worker.join().unwrap(), 0);
    let output = String::from_utf8(frames.0.lock().unwrap().clone()).unwrap();
    let frames = output
        .lines()
        .map(|line| serde_json::from_str::<WorkerFrame>(line).unwrap())
        .collect::<Vec<_>>();
    assert!(frames.iter().any(|frame| matches!(
        frame,
        WorkerFrame::Event(EventFrame { event }) if event.event_type == "human_gate"
    )));
    let Some(WorkerFrame::Result(result)) = frames.last() else {
        panic!("worker ended without a result: {output}");
    };
    assert_eq!(result.outcome["status"], "completed", "{output}");
    assert_eq!(result.outcome["decision"], "done", "{output}");
    assert_eq!(
        store.read_run_record(&paths).unwrap().unwrap().status,
        "running"
    );
    let gates = attractor_runtime::read_raw_events(&paths)
        .unwrap()
        .into_iter()
        .filter(|event| event.event_type == "human_gate")
        .count();
    assert_eq!(gates, 1, "one clarification, one gate");
    (question, result.clone())
}

#[derive(Clone, Default)]
struct SharedFrames(Arc<Mutex<Vec<u8>>>);

impl io::Write for SharedFrames {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
