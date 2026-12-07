use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use attractor_core::{
    ExitOutcome, ExitResult, FailureKind, FlowDefinition, FlowNode, FlowRoute, IndexMap,
    LaunchContext, NodeConfig, NodeKind, Outcome, RunRecord,
};
use attractor_runtime::{
    prepare_fresh_run, ExecuteRunRequest, ExecutionStart, PipelineExecutor, RunStore,
    RuntimeHandlerRunner, HANDLER_CODERGEN,
};

const CANNED_SUMMARY: &str = "## Result\n\nBuilt the thing; no deviations.";

#[derive(Debug, Clone, Default)]
struct ObservedSummaryCall {
    prompt: String,
    workdir: PathBuf,
    node_id: String,
}

fn summary_exit(result_summary: Option<bool>, prompt: Option<&str>) -> FlowNode {
    FlowNode {
        kind: NodeKind::Exit,
        config: Some(NodeConfig::Exit {
            result: ExitResult {
                name: "completed".to_string(),
                outcome: ExitOutcome::Success,
            },
            result_summary,
            result_summary_prompt: prompt.map(str::to_string),
        }),
        ..FlowNode::default()
    }
}

fn tool_node(command: &str) -> FlowNode {
    FlowNode {
        kind: NodeKind::Tool,
        config: Some(NodeConfig::Tool {
            command: command.to_string(),
            env_map: BTreeMap::new(),
            output_map: BTreeMap::new(),
            exit_codes: BTreeMap::from([("0".to_string(), "done".to_string())]),
            decision_field: None,
        }),
        routes: routes("done", "done"),
        ..FlowNode::default()
    }
}

fn routes(decision: &str, to: &str) -> IndexMap<String, FlowRoute> {
    IndexMap::from([(
        decision.to_string(),
        FlowRoute {
            to: to.to_string(),
            description: format!("Continue to {to}."),
            ..FlowRoute::default()
        },
    )])
}

fn flow_with_exit(command: &str, exit: FlowNode) -> FlowDefinition {
    FlowDefinition {
        schema_version: "2".to_string(),
        id: "summary-contract".to_string(),
        title: "Summary Contract".to_string(),
        nodes: [
            (
                "start".to_string(),
                FlowNode {
                    kind: NodeKind::Start,
                    config: Some(NodeConfig::Start {}),
                    routes: routes("next", "work"),
                    ..FlowNode::default()
                },
            ),
            ("work".to_string(), tool_node(command)),
            ("done".to_string(), exit),
        ]
        .into_iter()
        .collect(),
        ..FlowDefinition::default()
    }
}

fn execute_flow(
    runs_dir: &std::path::Path,
    workdir: &std::path::Path,
    run_id: &str,
    flow: FlowDefinition,
) -> (String, Arc<Mutex<Vec<ObservedSummaryCall>>>, RunStore) {
    let observed = Arc::new(Mutex::new(Vec::<ObservedSummaryCall>::new()));
    let recorder = Arc::clone(&observed);
    let mut runner = RuntimeHandlerRunner::new();
    runner.register_thread_safe_handler_fn(HANDLER_CODERGEN, move |runtime| {
        recorder
            .lock()
            .expect("record call")
            .push(ObservedSummaryCall {
                prompt: runtime.prompt.clone(),
                workdir: runtime.run_workdir.clone(),
                node_id: runtime.node_id.clone(),
            });
        Ok(Outcome {
            raw_response_text: CANNED_SUMMARY.to_string(),
            ..Outcome::completed("")
        })
    });
    let store = RunStore::for_runs_dir(runs_dir.to_path_buf());
    let mut record = RunRecord::new(run_id, workdir.to_string_lossy());
    record.flow_name = flow.title.clone();
    let launch_context = LaunchContext::empty();
    let runtime_context = attractor_core::ContextMap::from([(
        "internal.run_workdir".to_string(),
        serde_json::json!(workdir.to_string_lossy().to_string()),
    )]);
    let paths = prepare_fresh_run(
        &store,
        &record,
        &flow,
        None,
        None,
        &launch_context,
        &runtime_context,
    )
    .expect("prepare run");
    let mut executor = PipelineExecutor::new(runner);
    let result = executor
        .execute(ExecuteRunRequest {
            store: store.clone(),
            record,
            flow,
            flow_definition_json: None,
            launch_context,
            runtime_context,
            max_steps: None,
            start: ExecutionStart::Prepared {
                paths: paths.clone(),
            },
        })
        .expect("execute run");
    (result.status, observed, store)
}

fn read_result(store: &RunStore, run_id: &str) -> attractor_core::RunResult {
    let bundle = store
        .read_run_bundle(run_id)
        .expect("read bundle")
        .expect("bundle exists");
    store
        .read_result(&bundle.paths)
        .expect("read result")
        .expect("result exists")
}

#[test]
fn opted_in_exit_summarizes_completed_run_from_run_directory() {
    let temp = tempfile::tempdir().expect("tempdir");
    let workdir = temp.path().join("project");
    std::fs::create_dir_all(&workdir).expect("workdir");
    let (status, observed, store) = execute_flow(
        &temp.path().join("runs"),
        &workdir,
        "run-summary-ok",
        flow_with_exit("printf worked", summary_exit(Some(true), None)),
    );
    assert_eq!(status, "completed");

    let calls = observed.lock().expect("calls").clone();
    assert_eq!(calls.len(), 1, "exactly one summarizer execution");
    assert_eq!(calls[0].node_id, "result_summary");
    assert!(
        calls[0].prompt.contains("recorded artifacts"),
        "{}",
        calls[0].prompt
    );
    for expected in [
        "spark run get",
        "spark run checkpoint",
        "spark run journal",
        "spark run transcript",
        "SPARK_RUN_ID",
        "logs/",
        "artifacts/",
    ] {
        assert!(
            calls[0].prompt.contains(expected),
            "default summary prompt missing {expected}: {}",
            calls[0].prompt
        );
    }
    for removed in ["run.json", "checkpoint.json", "events.jsonl"] {
        assert!(
            !calls[0].prompt.contains(removed),
            "default summary prompt still mentions {removed}: {}",
            calls[0].prompt
        );
    }
    let run_root = calls[0].workdir.clone();
    assert!(
        run_root.ends_with("run-summary-ok"),
        "summarizer must run inside the run directory: {}",
        run_root.display()
    );
    assert!(
        run_root.join("manifest.json").exists() && run_root.join("logs").is_dir(),
        "run directory holds the manifest and per-node logs the summarizer reads"
    );
    assert!(!run_root.join("events.jsonl").exists());

    let result = read_result(&store, "run-summary-ok");
    assert_eq!(result.state, "ready");
    assert_eq!(result.display_mode.as_deref(), Some("summary"));
    assert_eq!(result.body_markdown.trim(), CANNED_SUMMARY);
    assert!(result.summary_enabled);
}

#[test]
fn opted_in_exit_summarizes_failed_run_and_preserves_failure_reason() {
    let temp = tempfile::tempdir().expect("tempdir");
    let workdir = temp.path().join("project");
    std::fs::create_dir_all(&workdir).expect("workdir");
    let (status, observed, store) = execute_flow(
        &temp.path().join("runs"),
        &workdir,
        "run-summary-fail",
        flow_with_exit(
            "echo boom-reason >&2; exit 1",
            summary_exit(Some(true), Some("Explain what blocked this run.")),
        ),
    );
    assert_eq!(status, "failed");

    let calls = observed.lock().expect("calls").clone();
    assert_eq!(
        calls.len(),
        1,
        "failed runs summarize through the opted-in exit"
    );
    assert_eq!(calls[0].prompt, "Explain what blocked this run.");

    let result = read_result(&store, "run-summary-fail");
    assert_eq!(result.status, "failed");
    assert_eq!(result.state, "ready");
    assert_eq!(result.display_mode.as_deref(), Some("summary"));
    assert_eq!(result.body_markdown.trim(), CANNED_SUMMARY);
    // An unmapped exit code is an execution error carrying its evidence.
    assert!(
        result.error.as_deref().is_some_and(|error| error
            .starts_with("tool exited with unmapped code 1")
            && error.contains("boom-reason")),
        "{:?}",
        result.error
    );
}

#[test]
fn exit_without_opt_in_keeps_source_artifact_result() {
    let temp = tempfile::tempdir().expect("tempdir");
    let workdir = temp.path().join("project");
    std::fs::create_dir_all(&workdir).expect("workdir");
    let (status, observed, store) = execute_flow(
        &temp.path().join("runs"),
        &workdir,
        "run-summary-off",
        flow_with_exit("printf plain-output", summary_exit(Some(false), None)),
    );
    assert_eq!(status, "completed");
    assert!(
        observed.lock().expect("calls").is_empty(),
        "no summarizer execution without opt-in"
    );

    let result = read_result(&store, "run-summary-off");
    assert_eq!(result.display_mode.as_deref(), Some("raw"));
    assert_eq!(result.source_node_id.as_deref(), Some("work"));
    assert!(!result.summary_enabled);
}

#[test]
fn summarizer_failure_falls_back_and_records_the_error() {
    let temp = tempfile::tempdir().expect("tempdir");
    let workdir = temp.path().join("project");
    std::fs::create_dir_all(&workdir).expect("workdir");
    let store = RunStore::for_runs_dir(temp.path().join("runs"));
    let mut runner = RuntimeHandlerRunner::new();
    runner.register_thread_safe_handler_fn(HANDLER_CODERGEN, |_runtime| {
        Ok(Outcome::error(
            FailureKind::Runtime,
            "summarizer backend unavailable",
            Some(false),
        ))
    });
    let flow = flow_with_exit("printf still-here", summary_exit(Some(true), None));
    let mut record = RunRecord::new("run-summary-broken", workdir.to_string_lossy());
    record.flow_name = flow.title.clone();
    let launch_context = LaunchContext::empty();
    let runtime_context = attractor_core::ContextMap::from([(
        "internal.run_workdir".to_string(),
        serde_json::json!(workdir.to_string_lossy().to_string()),
    )]);
    let paths = prepare_fresh_run(
        &store,
        &record,
        &flow,
        None,
        None,
        &launch_context,
        &runtime_context,
    )
    .expect("prepare run");
    let status = PipelineExecutor::new(runner)
        .execute(ExecuteRunRequest {
            store: store.clone(),
            record,
            flow,
            flow_definition_json: None,
            launch_context,
            runtime_context,
            max_steps: None,
            start: ExecutionStart::Prepared { paths },
        })
        .expect("execute run")
        .status;
    assert_eq!(status, "completed", "summary failure must not fail the run");

    let result = read_result(&store, "run-summary-broken");
    assert_eq!(result.display_mode.as_deref(), Some("raw"));
    assert_eq!(result.body_markdown.trim(), "still-here");
    assert!(result.summary_enabled);
    assert_eq!(
        result.summary_error.as_deref(),
        Some("summarizer backend unavailable")
    );
}

#[test]
fn summarizer_resolves_through_the_real_codergen_graph_lookup() {
    // The stubbed-handler tests bypass RuntimeCodergen's node lookup, which
    // rejected the synthetic summary node in production; the default runner's
    // simulation backend exercises that lookup for real.
    let temp = tempfile::tempdir().expect("tempdir");
    let workdir = temp.path().join("project");
    std::fs::create_dir_all(&workdir).expect("workdir");
    let store = RunStore::for_runs_dir(temp.path().join("runs"));
    let flow = flow_with_exit("printf worked", summary_exit(Some(true), None));
    let mut record = RunRecord::new("run-summary-lookup", workdir.to_string_lossy());
    record.flow_name = flow.title.clone();
    let launch_model_context = attractor_core::ContextMap::from([
        (
            attractor_core::RUNTIME_LAUNCH_PROVIDER_KEY.to_string(),
            serde_json::json!("codex"),
        ),
        (
            attractor_core::RUNTIME_LAUNCH_MODEL_KEY.to_string(),
            serde_json::json!("test-model"),
        ),
    ]);
    attractor_runtime::agent_settings::launch_record(
        &mut record,
        &flow,
        Default::default(),
        Default::default(),
        &launch_model_context,
    )
    .expect("launch");
    let launch_context = LaunchContext::empty();
    let runtime_context = attractor_core::ContextMap::from([(
        "internal.run_workdir".to_string(),
        serde_json::json!(workdir.to_string_lossy().to_string()),
    )]);
    let paths = prepare_fresh_run(
        &store,
        &record,
        &flow,
        None,
        None,
        &launch_context,
        &runtime_context,
    )
    .expect("prepare run");
    let status = PipelineExecutor::new(RuntimeHandlerRunner::new())
        .execute(ExecuteRunRequest {
            store: store.clone(),
            record,
            flow,
            flow_definition_json: None,
            launch_context,
            runtime_context,
            max_steps: None,
            start: ExecutionStart::Prepared { paths },
        })
        .expect("execute run")
        .status;
    assert_eq!(status, "completed");

    let result = read_result(&store, "run-summary-lookup");
    assert_eq!(
        result.summary_error, None,
        "the synthetic node must resolve through the flow graph"
    );
    assert_eq!(result.display_mode.as_deref(), Some("summary"));
    assert_eq!(
        result.body_markdown.trim(),
        "Stage completed: result_summary",
        "the simulation backend's summary output becomes the result body"
    );
}

#[test]
fn execution_finalizes_before_return_on_every_exit_without_replacing_outcome() {
    use attractor_runtime::{
        ExecutionControlAction, NodeExecutionRequest, NodeExecutor, RuntimeNodeError,
    };
    struct Executor {
        mode: &'static str,
        finalized: Arc<Mutex<usize>>,
    }
    impl NodeExecutor for Executor {
        fn execute(&mut self, request: NodeExecutionRequest) -> Result<Outcome, RuntimeNodeError> {
            match self.mode {
                "failure" => Err(RuntimeNodeError::terminal("original failure")),
                "runtime" => Err(RuntimeNodeError::runtime("original runtime error")),
                _ if request.node_id == "start" => Ok(Outcome::completed("next")),
                _ => Ok(Outcome::completed("done")),
            }
        }
        fn finalize(&mut self) {
            *self.finalized.lock().unwrap() += 1;
        }
        fn take_cleanup_error(&mut self) -> Option<String> {
            (*self.finalized.lock().unwrap() > 0).then(|| "cleanup failed".into())
        }
    }
    for mode in [
        "success",
        "failure",
        "runtime",
        "cancel",
        "step_limit",
        "invalid",
    ] {
        let temp = tempfile::tempdir().unwrap();
        let store = RunStore::for_runs_dir(temp.path().join("runs"));
        let finalized = Arc::new(Mutex::new(0));
        let mut polls = 0;
        let mut executor = PipelineExecutor::with_control(
            Executor {
                mode,
                finalized: finalized.clone(),
            },
            move || {
                polls += 1;
                (polls == 2 && mode == "cancel").then_some(ExecutionControlAction::Cancel)
            },
        );
        let mut flow = flow_with_exit("true", summary_exit(Some(false), None));
        if mode == "invalid" {
            flow.nodes.clear();
        }
        let mut record = RunRecord::new(mode, temp.path().to_string_lossy());
        record.provider = "codex".to_string();
        record.llm_provider = "codex".to_string();
        record.model = "test-model".to_string();
        let result = executor.execute(ExecuteRunRequest {
            store: store.clone(),
            record,
            flow,
            flow_definition_json: None,
            launch_context: LaunchContext::empty(),
            runtime_context: Default::default(),
            max_steps: (mode == "step_limit").then_some(1),
            start: ExecutionStart::Fresh,
        });
        assert_eq!(*finalized.lock().unwrap(), 1, "{mode}");
        if mode == "invalid" {
            assert!(result.is_err());
            continue;
        }
        let result = result.unwrap();
        let expected = match mode {
            "success" => "completed",
            "cancel" => "canceled",
            "step_limit" => "paused",
            _ => "failed",
        };
        assert_eq!(result.status, expected, "{mode}");
        if mode == "failure" || mode == "runtime" {
            assert!(result.failure_reason.contains("original"), "{result:?}");
        }
        let meta = store.read_run_meta(mode).unwrap().unwrap();
        assert_eq!(
            meta.record.unwrap().cleanup_error.as_deref(),
            Some("cleanup failed")
        );
        assert_eq!(
            store
                .read_raw_events(&meta.paths)
                .unwrap()
                .iter()
                .filter(|e| e.event_type == "cleanup_error")
                .count(),
            1
        );
    }
}

#[test]
fn root_runs_default_result_summary_on_and_child_runs_default_off() {
    let temp = tempfile::tempdir().expect("tempdir");
    let workdir = temp.path().join("project");
    std::fs::create_dir_all(&workdir).expect("workdir");

    // 1. Root run with omitted result_summary (None) summarizes on completion.
    let (status, observed, store) = execute_flow(
        &temp.path().join("runs"),
        &workdir,
        "root-default-ok",
        flow_with_exit("printf worked", summary_exit(None, None)),
    );
    assert_eq!(status, "completed");
    assert_eq!(observed.lock().unwrap().len(), 1);
    let result = read_result(&store, "root-default-ok");
    assert_eq!(result.display_mode.as_deref(), Some("summary"));
    assert!(result.summary_enabled);

    // 2. Root run with omitted result_summary (None) summarizes on unhandled failure.
    let (status, observed, store) = execute_flow(
        &temp.path().join("runs"),
        &workdir,
        "root-default-fail",
        flow_with_exit("echo boom >&2; exit 1", summary_exit(None, None)),
    );
    assert_eq!(status, "failed");
    assert_eq!(observed.lock().unwrap().len(), 1);
    let result = read_result(&store, "root-default-fail");
    assert_eq!(result.display_mode.as_deref(), Some("summary"));
    assert!(result.summary_enabled);

    // 3. Root run on unhandled failure skips summarization when every exit sets Some(false).
    let (status, observed, store) = execute_flow(
        &temp.path().join("runs"),
        &workdir,
        "root-disabled-fail",
        flow_with_exit("echo boom >&2; exit 1", summary_exit(Some(false), None)),
    );
    assert_eq!(status, "failed");
    assert!(observed.lock().unwrap().is_empty());
    let result = read_result(&store, "root-disabled-fail");
    assert!(!result.summary_enabled);
    assert_eq!(result.display_mode, None);

    // 4. Child run (parent_run_id set) with omitted result_summary (None) skips summarization,
    //    and explicit Some(true) enables it on a child run.
    for (run_id, exit_flag, expect_summary, via_context_only) in [
        ("child-default-off", None, false, false),
        ("child-context-default-off", None, false, true),
        ("child-explicit-on", Some(true), true, false),
    ] {
        let observed = Arc::new(Mutex::new(Vec::<ObservedSummaryCall>::new()));
        let recorder = Arc::clone(&observed);
        let mut runner = RuntimeHandlerRunner::new();
        runner.register_thread_safe_handler_fn(HANDLER_CODERGEN, move |runtime| {
            recorder
                .lock()
                .expect("record call")
                .push(ObservedSummaryCall {
                    prompt: runtime.prompt.clone(),
                    workdir: runtime.run_workdir.clone(),
                    node_id: runtime.node_id.clone(),
                });
            Ok(Outcome {
                raw_response_text: CANNED_SUMMARY.to_string(),
                ..Outcome::completed("")
            })
        });
        let store = RunStore::for_runs_dir(temp.path().join("runs"));
        let flow = flow_with_exit("printf child-output", summary_exit(exit_flag, None));
        let mut record = RunRecord::new(run_id, workdir.to_string_lossy());
        record.flow_name = flow.title.clone();
        let runtime_context = attractor_core::ContextMap::from([(
            "internal.run_workdir".to_string(),
            serde_json::json!(workdir.to_string_lossy().to_string()),
        )]);
        if via_context_only {
            record.root_run_id = Some("root-owner".to_string());
        } else {
            record.parent_run_id = Some("root-owner".to_string());
            record.root_run_id = Some("root-owner".to_string());
        }
        let launch_context = LaunchContext::empty();
        let paths = prepare_fresh_run(
            &store,
            &record,
            &flow,
            None,
            None,
            &launch_context,
            &runtime_context,
        )
        .expect("prepare child run");
        let status = PipelineExecutor::new(runner)
            .execute(ExecuteRunRequest {
                store: store.clone(),
                record,
                flow,
                flow_definition_json: None,
                launch_context,
                runtime_context,
                max_steps: None,
                start: ExecutionStart::Prepared { paths },
            })
            .expect("execute child run")
            .status;
        assert_eq!(status, "completed");
        assert_eq!(
            observed.lock().unwrap().len(),
            usize::from(expect_summary),
            "{run_id}"
        );
        let result = read_result(&store, run_id);
        assert_eq!(result.summary_enabled, expect_summary, "{run_id}");
    }
}
