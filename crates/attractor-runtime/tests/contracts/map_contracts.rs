use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use attractor_core::{
    ContextMap, ExitOutcome, ExitResult, FailureKind, FlowDefinition, FlowNode, FlowRoute,
    IndexMap, MapFailurePolicy, NodeConfig, NodeContracts, NodeKind, Outcome, OutcomeStatus,
    RunRecord, RUNTIME_LAUNCH_MODEL_KEY, RUNTIME_LAUNCH_PROVIDER_KEY,
    RUNTIME_LAUNCH_REASONING_EFFORT_KEY,
};
use attractor_runtime::{
    ChildRunResult, CreateRunRequest, ExecuteRunRequest, ExecutionStart, NodeExecutionRequest,
    NodeExecutor, PipelineExecutor, RunRootPaths, RunStore, RuntimeControls, RuntimeHandlerRunner,
    HANDLER_CODERGEN,
};
use serde_json::{json, Value};

fn route(to: &str) -> FlowRoute {
    FlowRoute {
        to: to.to_string(),
        description: format!("Continue to {to}."),
        ..FlowRoute::default()
    }
}

fn routes(entries: &[(&str, &str)]) -> IndexMap<String, FlowRoute> {
    entries
        .iter()
        .map(|(decision, to)| (decision.to_string(), route(to)))
        .collect()
}

fn start_node(to: &str) -> FlowNode {
    FlowNode {
        kind: NodeKind::Start,
        config: Some(NodeConfig::Start {}),
        routes: routes(&[("next", to)]),
        ..FlowNode::default()
    }
}

fn exit_node(name: &str, outcome: ExitOutcome) -> FlowNode {
    FlowNode {
        kind: NodeKind::Exit,
        config: Some(NodeConfig::Exit {
            result: ExitResult {
                name: name.to_string(),
                outcome,
            },
            result_summary: Some(false),
            result_summary_prompt: None,
        }),
        ..FlowNode::default()
    }
}

fn flow_of(id: &str, nodes: Vec<(&str, FlowNode)>) -> FlowDefinition {
    FlowDefinition {
        schema_version: "2".to_string(),
        id: id.to_string(),
        title: id.to_string(),
        nodes: nodes
            .into_iter()
            .map(|(node_id, node)| (node_id.to_string(), node))
            .collect(),
        ..FlowDefinition::default()
    }
}

fn write_bundled_flow(bundled_root: &Path, name: &str, source: Value) {
    let flow: FlowDefinition = serde_json::from_value(source).expect("flow json");
    let flow = attractor_dsl::validated_flow(flow).expect("valid flow");
    attractor_dsl::write_flow_dir(&bundled_root.join("flows").join(name), &flow)
        .expect("write bundled flow");
}

fn worker_child_flow_json(id: &str) -> Value {
    json!({
        "schema_version": "2",
        "id": id,
        "title": "Item Worker",
        "nodes": {
            "start": {
                "kind": "start",
                "routes": { "next": { "to": "work", "description": "Begin." } }
            },
            "work": {
                "kind": "agent_task",
                "config": { "kind": "agent_task", "prompt": "Process item." },
                "contracts": {
                    "response": "decision_envelope",
                    "writes_context": ["context.out", "context.seen_deps", "context.seen_index"]
                },
                "routes": {
                    "done": { "to": "done", "description": "Item succeeded." },
                    "fail": { "to": "failed_exit", "description": "Item failed." }
                }
            },
            "done": {
                "kind": "exit",
                "config": {
                    "kind": "exit",
                    "result": { "name": "completed", "outcome": "success" }
                }
            },
            "failed_exit": {
                "kind": "exit",
                "config": {
                    "kind": "exit",
                    "result": { "name": "item_failed", "outcome": "failure" }
                }
            }
        }
    })
}

fn create_parent_run(store: &RunStore, run_id: &str, workdir: &Path) -> RunRootPaths {
    let mut record = RunRecord::new(run_id.to_string(), workdir.to_string_lossy().to_string());
    record.status = "running".to_string();
    record.root_run_id = Some(run_id.to_string());
    record.execution_profile_id = Some("local".to_string());
    store
        .create_run(CreateRunRequest {
            record,
            ..CreateRunRequest::default()
        })
        .expect("create parent run")
}

fn base_parent_context(bundled_root: &Path, workdir: &Path, items: Value) -> ContextMap {
    ContextMap::from([
        ("context.items".to_string(), items),
        (
            "internal.bundled_root".to_string(),
            json!(bundled_root.to_string_lossy().to_string()),
        ),
        (
            "internal.run_workdir".to_string(),
            json!(workdir.to_string_lossy().to_string()),
        ),
        (RUNTIME_LAUNCH_PROVIDER_KEY.to_string(), json!("codex")),
        (RUNTIME_LAUNCH_MODEL_KEY.to_string(), json!("gpt-5.4")),
        (
            RUNTIME_LAUNCH_REASONING_EFFORT_KEY.to_string(),
            json!("medium"),
        ),
    ])
}

fn node_request(
    flow: &FlowDefinition,
    node_id: &str,
    context: ContextMap,
    run_paths: Option<RunRootPaths>,
    run_workdir: &Path,
    run_id: &str,
    stage_index: u64,
    attempt: u64,
) -> NodeExecutionRequest {
    let node = flow.nodes.get(node_id).cloned().expect("node");
    NodeExecutionRequest {
        node_id: node_id.to_string(),
        stage_index,
        attempt,
        context,
        prompt: String::new(),
        node: node.clone(),
        node_attrs: attractor_runtime::flow_runtime::node_attrs_for_handler(node_id, &node),
        flow: flow.clone(),
        outgoing_edges: attractor_runtime::flow_runtime::outgoing_routing_edges(flow, node_id)
            .expect("edges"),
        run_paths,
        run_workdir: run_workdir.to_path_buf(),
        project_path: run_workdir.to_string_lossy().into_owned(),
        run_id: run_id.to_string(),
        agent_settings: BTreeMap::new(),
    }
}

fn child_cancel_requested(runtime: &attractor_runtime::HandlerRuntime) -> bool {
    runtime.run_paths.as_ref().is_some_and(|paths| {
        RunStore::for_runs_root(paths.runs_root.clone())
            .read_run_record(paths)
            .ok()
            .flatten()
            .is_some_and(|record| matches!(record.status.as_str(), "cancel_requested" | "canceled"))
    })
}

fn map_node_with(config: NodeConfig, route_entries: &[(&str, &str)], outputs_to: &str) -> FlowNode {
    FlowNode {
        kind: NodeKind::Map,
        config: Some(config),
        contracts: Some(NodeContracts {
            writes_context: vec![outputs_to.to_string()],
            ..NodeContracts::default()
        }),
        routes: routes(route_entries),
        ..FlowNode::default()
    }
}

#[test]
fn map_empty_array_routes_to_empty_when_declared_and_falls_back_to_done() {
    let temp = tempfile::tempdir().expect("tempdir");
    let launched = Arc::new(AtomicUsize::new(0));
    let launched_clone = launched.clone();

    let make_runner = || {
        let count = launched_clone.clone();
        RuntimeHandlerRunner::new().with_child_run_launcher(move |request| {
            count.fetch_add(1, Ordering::SeqCst);
            ChildRunResult {
                run_id: request.child_run_id,
                status: "completed".to_string(),
                outcome: Some("success".to_string()),
                ..ChildRunResult::default()
            }
        })
    };

    let config = NodeConfig::Map {
        flow_ref: "workers/item".to_string(),
        items_from: "context.items".to_string(),
        max_parallel: None,
        id_field: None,
        depends_on_field: None,
        execution_field: None,
        on_item_failure: MapFailurePolicy::FailFast,
        input_map: BTreeMap::new(),
        output_map: BTreeMap::new(),
        outputs_to: "context.results".to_string(),
    };

    // With explicit `empty` route
    let flow_with_empty = flow_of(
        "map-empty-explicit",
        vec![(
            "fan",
            map_node_with(
                config.clone(),
                &[("done", "done"), ("empty", "no_items")],
                "context.results",
            ),
        )],
    );
    let mut runner = make_runner();
    let outcome = runner
        .execute(node_request(
            &flow_with_empty,
            "fan",
            ContextMap::from([("context.items".to_string(), json!([]))]),
            None,
            temp.path(),
            "run-empty-1",
            1,
            0,
        ))
        .expect("outcome");
    assert_eq!(outcome.status, OutcomeStatus::Completed);
    assert_eq!(outcome.decision, "empty");
    assert_eq!(
        outcome.context_updates.get("context.results"),
        Some(&json!([]))
    );

    // Without `empty` route -> falls back to `done`
    let flow_without_empty = flow_of(
        "map-empty-fallback",
        vec![(
            "fan",
            map_node_with(config.clone(), &[("done", "done")], "context.results"),
        )],
    );
    let mut runner = make_runner();
    let outcome = runner
        .execute(node_request(
            &flow_without_empty,
            "fan",
            ContextMap::from([("context.items".to_string(), json!([]))]),
            None,
            temp.path(),
            "run-empty-2",
            1,
            0,
        ))
        .expect("outcome");
    assert_eq!(outcome.status, OutcomeStatus::Completed);
    assert_eq!(outcome.decision, "done");
    assert_eq!(
        outcome.context_updates.get("context.results"),
        Some(&json!([]))
    );
    assert_eq!(launched.load(Ordering::SeqCst), 0);

    // Non-array `items_from` -> clear non-retryable runtime error
    let mut runner = make_runner();
    let outcome = runner
        .execute(node_request(
            &flow_without_empty,
            "fan",
            ContextMap::from([("context.items".to_string(), json!({"not": "array"}))]),
            None,
            temp.path(),
            "run-bad-items",
            1,
            0,
        ))
        .expect("outcome");
    assert_eq!(outcome.status, OutcomeStatus::Error);
    assert_eq!(outcome.retryable, Some(false));
    assert_eq!(outcome.failure_kind, Some(FailureKind::Runtime));
    assert!(
        outcome.failure_reason.contains("JSON array"),
        "{}",
        outcome.failure_reason
    );
}

#[test]
fn map_sequential_max_parallel_one_preserves_order_and_input_output_mapping() {
    let temp = tempfile::tempdir().expect("tempdir");
    write_bundled_flow(temp.path(), "workers/item", worker_child_flow_json("item"));

    let flow = flow_of(
        "map-seq",
        vec![(
            "fan",
            map_node_with(
                NodeConfig::Map {
                    flow_ref: "workers/item".to_string(),
                    items_from: "context.items".to_string(),
                    max_parallel: Some(1),
                    id_field: None,
                    depends_on_field: None,
                    execution_field: None,
                    on_item_failure: MapFailurePolicy::FailFast,
                    input_map: BTreeMap::from([
                        ("context.raw".to_string(), "item".to_string()),
                        ("context.name".to_string(), "item.meta.name".to_string()),
                        ("context.opt".to_string(), "item.meta.optional".to_string()),
                        ("context.idx".to_string(), "index".to_string()),
                        ("context.shared".to_string(), "context.prefix".to_string()),
                    ]),
                    output_map: BTreeMap::from([(
                        "context.out".to_string(),
                        "summary".to_string(),
                    )]),
                    outputs_to: "context.results".to_string(),
                },
                &[("done", "done")],
                "context.results",
            ),
        )],
    );

    let active = Arc::new(AtomicUsize::new(0));
    let max_seen = Arc::new(AtomicUsize::new(0));
    let launch_order = Arc::new(Mutex::new(Vec::<usize>::new()));

    let active_c = active.clone();
    let max_seen_c = max_seen.clone();
    let launch_order_c = launch_order.clone();

    let mut runner = RuntimeHandlerRunner::new().with_child_run_launcher(move |request| {
        let now = active_c.fetch_add(1, Ordering::SeqCst) + 1;
        max_seen_c.fetch_max(now, Ordering::SeqCst);
        let idx = request
            .resolved_inputs
            .get("context.idx")
            .and_then(Value::as_u64)
            .expect("index") as usize;
        launch_order_c.lock().expect("lock").push(idx);
        let name = request
            .resolved_inputs
            .get("context.name")
            .and_then(Value::as_str)
            .expect("nested name");
        let shared = request
            .resolved_inputs
            .get("context.shared")
            .and_then(Value::as_str)
            .expect("parent context");
        assert!(
            request.resolved_inputs.contains_key("context.raw"),
            "whole item mapped"
        );
        // Item 1 lacks meta.optional; parent's stale context.opt must not bleed through.
        if idx == 1 {
            assert!(!request.resolved_inputs.contains_key("context.opt"));
            assert!(!request.parent_context.contains_key("context.opt"));
        } else {
            assert_eq!(
                request.resolved_inputs.get("context.opt"),
                Some(&json!("yes"))
            );
        }
        assert_eq!(request.child_invocation_index, Some(idx as u64 + 1));
        thread::sleep(Duration::from_millis(10));
        active_c.fetch_sub(1, Ordering::SeqCst);
        ChildRunResult {
            run_id: request.child_run_id,
            status: "completed".to_string(),
            outcome: Some("success".to_string()),
            context: ContextMap::from([(
                "context.out".to_string(),
                json!(format!("{shared}:{idx}:{name}")),
            )]),
            ..ChildRunResult::default()
        }
    });

    let mut context = base_parent_context(
        temp.path(),
        temp.path(),
        json!([
            {"meta": {"name": "alpha", "optional": "yes"}},
            {"meta": {"name": "beta"}},
            {"meta": {"name": "gamma", "optional": "yes"}}
        ]),
    );
    context.insert("context.prefix".to_string(), json!("p"));
    context.insert("context.opt".to_string(), json!("stale-parent"));

    let outcome = runner
        .execute(node_request(
            &flow,
            "fan",
            context,
            None,
            temp.path(),
            "run-seq",
            1,
            0,
        ))
        .expect("outcome");

    assert_eq!(outcome.status, OutcomeStatus::Completed, "{outcome:?}");
    assert_eq!(outcome.decision, "done");
    assert_eq!(max_seen.load(Ordering::SeqCst), 1);
    assert_eq!(*launch_order.lock().expect("lock"), vec![0, 1, 2]);

    let results = outcome
        .context_updates
        .get("context.results")
        .and_then(Value::as_array)
        .expect("results array");
    assert_eq!(results.len(), 3);
    assert_eq!(results[0]["index"], json!(0));
    assert_eq!(results[0]["status"], json!("completed"));
    assert_eq!(results[0]["outcome"], json!("success"));
    assert_eq!(results[0]["outputs"]["summary"], json!("p:0:alpha"));
    assert!(results[0]["run_id"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(results[0].get("id").is_none());
    assert_eq!(results[1]["outputs"]["summary"], json!("p:1:beta"));
    assert_eq!(results[2]["outputs"]["summary"], json!("p:2:gamma"));
}

#[test]
fn map_parallel_bounds_concurrency_preserves_order_and_assigns_unique_invocation_indices() {
    let temp = tempfile::tempdir().expect("tempdir");
    write_bundled_flow(temp.path(), "workers/item", worker_child_flow_json("item"));
    let store = RunStore::for_runs_dir(temp.path().join("runs"));
    let parent_paths = create_parent_run(&store, "parent-par", temp.path());

    let flow = flow_of(
        "map-par",
        vec![(
            "fan",
            map_node_with(
                NodeConfig::Map {
                    flow_ref: "workers/item".to_string(),
                    items_from: "context.items".to_string(),
                    max_parallel: Some(2),
                    id_field: None,
                    depends_on_field: None,
                    execution_field: None,
                    on_item_failure: MapFailurePolicy::FailFast,
                    input_map: BTreeMap::from([
                        ("context.item".to_string(), "item".to_string()),
                        ("context.idx".to_string(), "index".to_string()),
                    ]),
                    output_map: BTreeMap::from([("context.out".to_string(), "value".to_string())]),
                    outputs_to: "context.results".to_string(),
                },
                &[("done", "done")],
                "context.results",
            ),
        )],
    );

    let active = Arc::new(AtomicUsize::new(0));
    let max_seen = Arc::new(AtomicUsize::new(0));
    let barrier = Arc::new(Barrier::new(2));

    let active_c = active.clone();
    let max_seen_c = max_seen.clone();
    let barrier_c = barrier.clone();

    let mut runner = RuntimeHandlerRunner::new();
    runner.register_thread_safe_handler_fn(HANDLER_CODERGEN, move |runtime| {
        let now = active_c.fetch_add(1, Ordering::SeqCst) + 1;
        max_seen_c.fetch_max(now, Ordering::SeqCst);
        let idx = runtime
            .context
            .get("context.idx")
            .and_then(Value::as_u64)
            .expect("idx");
        if idx < 2 {
            // Proves items 0 and 1 run truly concurrently under max_parallel = 2.
            barrier_c.wait();
        }
        // Make item 0 finish slower than items 1..4 to verify output ordering.
        if idx == 0 {
            thread::sleep(Duration::from_millis(60));
        } else {
            thread::sleep(Duration::from_millis(5));
        }
        active_c.fetch_sub(1, Ordering::SeqCst);
        let item = runtime
            .context
            .get("context.item")
            .cloned()
            .unwrap_or(Value::Null);
        Ok(Outcome {
            context_updates: ContextMap::from([(
                "context.out".to_string(),
                json!(format!("{idx}:{}", item.as_str().unwrap_or(""))),
            )]),
            ..Outcome::completed("done")
        })
    });

    let outcome = runner
        .execute(node_request(
            &flow,
            "fan",
            base_parent_context(temp.path(), temp.path(), json!(["a", "b", "c", "d", "e"])),
            Some(parent_paths),
            temp.path(),
            "parent-par",
            1,
            0,
        ))
        .expect("outcome");

    assert_eq!(outcome.status, OutcomeStatus::Completed, "{outcome:?}");
    assert_eq!(outcome.decision, "done");
    assert_eq!(max_seen.load(Ordering::SeqCst), 2);

    let results = outcome
        .context_updates
        .get("context.results")
        .and_then(Value::as_array)
        .expect("results");
    let values: Vec<&str> = results
        .iter()
        .map(|r| r["outputs"]["value"].as_str().expect("val"))
        .collect();
    assert_eq!(values, vec!["0:a", "1:b", "2:c", "3:d", "4:e"]);

    // Verify every real child run received a distinct deterministic 1-based invocation index.
    let mut indices: Vec<u64> = store
        .list_child_run_bundles("parent-par")
        .expect("children")
        .into_iter()
        .filter_map(|bundle| bundle.record?.child_invocation_index)
        .collect();
    indices.sort();
    assert_eq!(indices, vec![1, 2, 3, 4, 5]);
}

#[test]
fn map_dag_schedules_by_dependencies_forwards_dependency_outputs_and_skips_downstream_on_failure() {
    let temp = tempfile::tempdir().expect("tempdir");
    write_bundled_flow(temp.path(), "workers/item", worker_child_flow_json("item"));

    // Diamond DAG listed out of topological order: d depends on c, c depends on a & b.
    let dag_config = NodeConfig::Map {
        flow_ref: "workers/item".to_string(),
        items_from: "context.items".to_string(),
        max_parallel: Some(2),
        id_field: Some("id".to_string()),
        depends_on_field: Some("deps".to_string()),
        execution_field: None,
        on_item_failure: MapFailurePolicy::Continue,
        input_map: BTreeMap::from([
            ("context.id".to_string(), "item.id".to_string()),
            (
                "context.deps_out".to_string(),
                "dependency_outputs".to_string(),
            ),
        ]),
        output_map: BTreeMap::from([("context.out".to_string(), "val".to_string())]),
        outputs_to: "context.results".to_string(),
    };
    let flow = flow_of(
        "map-dag",
        vec![(
            "fan",
            map_node_with(
                dag_config.clone(),
                &[
                    ("done", "done"),
                    ("partial", "partial"),
                    ("failed", "failed"),
                ],
                "context.results",
            ),
        )],
    );

    let finish_order = Arc::new(Mutex::new(Vec::<String>::new()));
    let finish_order_c = finish_order.clone();
    let seen_deps = Arc::new(Mutex::new(BTreeMap::<String, Value>::new()));
    let seen_deps_c = seen_deps.clone();

    let mut runner = RuntimeHandlerRunner::new().with_child_run_launcher(move |request| {
        let id = request
            .resolved_inputs
            .get("context.id")
            .and_then(Value::as_str)
            .expect("id")
            .to_string();
        let deps = request
            .resolved_inputs
            .get("context.deps_out")
            .cloned()
            .expect("dependency_outputs");
        seen_deps_c.lock().expect("lock").insert(id.clone(), deps);
        thread::sleep(Duration::from_millis(10));
        finish_order_c.lock().expect("lock").push(id.clone());
        ChildRunResult {
            run_id: request.child_run_id,
            status: "completed".to_string(),
            outcome: Some("success".to_string()),
            context: ContextMap::from([("context.out".to_string(), json!(format!("out-{id}")))]),
            ..ChildRunResult::default()
        }
    });

    let items = json!([
        {"id": "d", "deps": ["c"]},
        {"id": "c", "deps": ["a", "b"]},
        {"id": "a"},
        {"id": "b", "deps": null}
    ]);
    let outcome = runner
        .execute(node_request(
            &flow,
            "fan",
            base_parent_context(temp.path(), temp.path(), items),
            None,
            temp.path(),
            "run-dag-ok",
            1,
            0,
        ))
        .expect("outcome");
    assert_eq!(outcome.status, OutcomeStatus::Completed, "{outcome:?}");
    assert_eq!(outcome.decision, "done");

    let order = finish_order.lock().expect("lock").clone();
    let pos = |id: &str| order.iter().position(|x| x == id).expect(id);
    assert!(pos("a") < pos("c"));
    assert!(pos("b") < pos("c"));
    assert!(pos("c") < pos("d"));

    let deps_map = seen_deps.lock().expect("lock");
    assert_eq!(deps_map["a"], json!({}));
    assert_eq!(deps_map["b"], json!({}));
    assert_eq!(
        deps_map["c"],
        json!({"a": {"val": "out-a"}, "b": {"val": "out-b"}})
    );
    assert_eq!(deps_map["d"], json!({"c": {"val": "out-c"}}));

    // Outputs preserve original items_from order: [d, c, a, b].
    let results = outcome
        .context_updates
        .get("context.results")
        .and_then(Value::as_array)
        .expect("results");
    let ids: Vec<&str> = results
        .iter()
        .map(|r| r["id"].as_str().expect("id"))
        .collect();
    assert_eq!(ids, vec!["d", "c", "a", "b"]);

    // Now fail `a` under `continue`: `b` (depends on a) and `c` (depends on b) are skipped; `indep` completes!
    let launched_ids = Arc::new(Mutex::new(Vec::<String>::new()));
    let launched_ids_c = launched_ids.clone();
    let mut runner = RuntimeHandlerRunner::new().with_child_run_launcher(move |request| {
        let id = request
            .resolved_inputs
            .get("context.id")
            .and_then(Value::as_str)
            .expect("id")
            .to_string();
        launched_ids_c.lock().expect("lock").push(id.clone());
        if id == "a" {
            ChildRunResult {
                run_id: request.child_run_id,
                status: "completed".to_string(),
                outcome: Some("failure".to_string()),
                outcome_reason_message: Some("boom".to_string()),
                ..ChildRunResult::default()
            }
        } else {
            ChildRunResult {
                run_id: request.child_run_id,
                status: "completed".to_string(),
                outcome: Some("success".to_string()),
                context: ContextMap::from([("context.out".to_string(), json!("ok"))]),
                ..ChildRunResult::default()
            }
        }
    });

    let outcome = runner
        .execute(node_request(
            &flow,
            "fan",
            base_parent_context(
                temp.path(),
                temp.path(),
                json!([
                    {"id": "a", "deps": []},
                    {"id": "b", "deps": ["a"]},
                    {"id": "c", "deps": ["b"]},
                    {"id": "indep", "deps": []}
                ]),
            ),
            None,
            temp.path(),
            "run-dag-skip",
            1,
            0,
        ))
        .expect("outcome");
    assert_eq!(outcome.status, OutcomeStatus::Completed, "{outcome:?}");
    assert_eq!(outcome.decision, "partial");

    let mut ran = launched_ids.lock().expect("lock").clone();
    ran.sort();
    assert_eq!(ran, vec!["a", "indep"]);

    let results = outcome
        .context_updates
        .get("context.results")
        .and_then(Value::as_array)
        .expect("results");
    assert_eq!(results[0]["status"], json!("failed"));
    assert_eq!(results[0]["outcome"], json!("failure"));
    assert_eq!(results[1]["status"], json!("skipped"));
    assert!(results[1].get("run_id").is_none());
    assert_eq!(results[2]["status"], json!("skipped"));
    assert!(results[2].get("run_id").is_none());
    assert_eq!(results[3]["status"], json!("completed"));
}

#[test]
fn map_dag_rejects_cycles_duplicates_unknown_deps_and_invalid_ids_before_launching() {
    let temp = tempfile::tempdir().expect("tempdir");
    write_bundled_flow(temp.path(), "workers/item", worker_child_flow_json("item"));

    let flow = flow_of(
        "map-dag-validate",
        vec![(
            "fan",
            map_node_with(
                NodeConfig::Map {
                    flow_ref: "workers/item".to_string(),
                    items_from: "context.items".to_string(),
                    max_parallel: None,
                    id_field: Some("id".to_string()),
                    depends_on_field: Some("deps".to_string()),
                    execution_field: None,
                    on_item_failure: MapFailurePolicy::FailFast,
                    input_map: BTreeMap::new(),
                    output_map: BTreeMap::new(),
                    outputs_to: "context.results".to_string(),
                },
                &[("done", "done")],
                "context.results",
            ),
        )],
    );

    let cases: &[(&str, Value, &str)] = &[
        (
            "cycle",
            json!([{"id": "a", "deps": ["b"]}, {"id": "b", "deps": ["a"]}]),
            "cycle",
        ),
        ("self-cycle", json!([{"id": "a", "deps": ["a"]}]), "cycle"),
        (
            "unknown-dep",
            json!([{"id": "a", "deps": ["missing"]}]),
            "unknown item id",
        ),
        (
            "duplicate-id",
            json!([{"id": "a"}, {"id": "a"}]),
            "duplicate item id",
        ),
        ("missing-id", json!([{"name": "no-id"}]), "id_field"),
        ("blank-id", json!([{"id": "   "}]), "blank"),
        ("non-object", json!(["bare-string"]), "must be an object"),
        (
            "bad-deps-type",
            json!([{"id": "a", "deps": "not-array"}]),
            "array of strings",
        ),
    ];

    for (label, items, expected_substr) in cases {
        let launched = Arc::new(AtomicUsize::new(0));
        let launched_c = launched.clone();
        let mut runner = RuntimeHandlerRunner::new().with_child_run_launcher(move |request| {
            launched_c.fetch_add(1, Ordering::SeqCst);
            ChildRunResult {
                run_id: request.child_run_id,
                status: "completed".to_string(),
                outcome: Some("success".to_string()),
                ..ChildRunResult::default()
            }
        });
        let outcome = runner
            .execute(node_request(
                &flow,
                "fan",
                base_parent_context(temp.path(), temp.path(), items.clone()),
                None,
                temp.path(),
                &format!("run-invalid-{label}"),
                1,
                0,
            ))
            .expect("outcome");
        assert_eq!(outcome.status, OutcomeStatus::Error, "case {label}");
        assert_eq!(outcome.retryable, Some(false), "case {label}");
        assert_eq!(
            launched.load(Ordering::SeqCst),
            0,
            "case {label} launched child"
        );
        assert!(
            outcome.failure_reason.contains(expected_substr),
            "case {label}: expected '{expected_substr}' in '{}'",
            outcome.failure_reason
        );
    }
}

#[test]
fn map_fail_fast_cancels_in_flight_sibling_stops_scheduling_and_honors_failed_route() {
    let temp = tempfile::tempdir().expect("tempdir");
    write_bundled_flow(temp.path(), "workers/item", worker_child_flow_json("item"));
    let store = RunStore::for_runs_dir(temp.path().join("runs"));
    let parent_paths = create_parent_run(&store, "parent-ff", temp.path());

    let make_flow = |with_failed_route: bool| {
        let routes_list: &[(&str, &str)] = if with_failed_route {
            &[("done", "done"), ("failed", "failed")]
        } else {
            &[("done", "done")]
        };
        flow_of(
            "map-ff",
            vec![(
                "fan",
                map_node_with(
                    NodeConfig::Map {
                        flow_ref: "workers/item".to_string(),
                        items_from: "context.items".to_string(),
                        max_parallel: Some(2),
                        id_field: None,
                        depends_on_field: None,
                        execution_field: None,
                        on_item_failure: MapFailurePolicy::FailFast,
                        input_map: BTreeMap::from([(
                            "context.idx".to_string(),
                            "index".to_string(),
                        )]),
                        output_map: BTreeMap::new(),
                        outputs_to: "context.results".to_string(),
                    },
                    routes_list,
                    "context.results",
                ),
            )],
        )
    };

    let barrier = Arc::new(Barrier::new(2));
    let launched = Arc::new(Mutex::new(Vec::<u64>::new()));
    let sibling_saw_cancel = Arc::new(AtomicUsize::new(0));

    let barrier_c = barrier.clone();
    let launched_c = launched.clone();
    let sibling_saw_cancel_c = sibling_saw_cancel.clone();

    let mut runner = RuntimeHandlerRunner::new();
    runner.register_thread_safe_handler_fn(HANDLER_CODERGEN, move |runtime| {
        let idx = runtime
            .context
            .get("context.idx")
            .and_then(Value::as_u64)
            .expect("idx");
        launched_c.lock().expect("lock").push(idx);
        if idx < 2 {
            barrier_c.wait();
        }
        if idx == 0 {
            return Ok(Outcome::completed("fail"));
        }
        // Item 1 waits for cancellation from fail_fast.
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if child_cancel_requested(&runtime) {
                sibling_saw_cancel_c.fetch_add(1, Ordering::SeqCst);
                return Ok(Outcome::error(
                    FailureKind::Runtime,
                    "aborted_by_user",
                    Some(false),
                ));
            }
            thread::sleep(Duration::from_millis(10));
        }
        Ok(Outcome::completed("done"))
    });

    // With `failed` route declared -> routes to `failed`
    let outcome = runner
        .execute(node_request(
            &make_flow(true),
            "fan",
            base_parent_context(temp.path(), temp.path(), json!([0, 1, 2, 3])),
            Some(parent_paths),
            temp.path(),
            "parent-ff",
            1,
            0,
        ))
        .expect("outcome");

    assert_eq!(outcome.status, OutcomeStatus::Completed, "{outcome:?}");
    assert_eq!(outcome.decision, "failed");
    assert_eq!(sibling_saw_cancel.load(Ordering::SeqCst), 1);

    let mut ran = launched.lock().expect("lock").clone();
    ran.sort();
    assert_eq!(ran, vec![0, 1], "items 2 and 3 must never be scheduled");

    let results = outcome
        .context_updates
        .get("context.results")
        .and_then(Value::as_array)
        .expect("results");
    assert_eq!(results.len(), 4);
    assert_eq!(results[0]["status"], json!("failed"));
    assert_eq!(results[1]["status"], json!("canceled"));
    assert_eq!(results[2]["status"], json!("skipped"));
    assert_eq!(results[3]["status"], json!("skipped"));

    // Without `failed` route -> returns Outcome::error while still writing outputs_to
    let mut mock_runner =
        RuntimeHandlerRunner::new().with_child_run_launcher(|request| ChildRunResult {
            run_id: request.child_run_id,
            status: "failed".to_string(),
            failure_reason: "worker error".to_string(),
            ..ChildRunResult::default()
        });
    let outcome = mock_runner
        .execute(node_request(
            &make_flow(false),
            "fan",
            base_parent_context(temp.path(), temp.path(), json!([0, 1])),
            None,
            temp.path(),
            "parent-ff-no-route",
            1,
            0,
        ))
        .expect("outcome");
    assert_eq!(outcome.status, OutcomeStatus::Error);
    assert_eq!(outcome.retryable, Some(false));
    assert!(outcome.context_updates.contains_key("context.results"));
}

#[test]
fn map_continue_routing_covers_partial_failed_and_error_fallbacks() {
    let temp = tempfile::tempdir().expect("tempdir");
    write_bundled_flow(temp.path(), "workers/item", worker_child_flow_json("item"));

    let config = NodeConfig::Map {
        flow_ref: "workers/item".to_string(),
        items_from: "context.items".to_string(),
        max_parallel: Some(1),
        id_field: None,
        depends_on_field: None,
        execution_field: None,
        on_item_failure: MapFailurePolicy::Continue,
        input_map: BTreeMap::from([("context.fail".to_string(), "item".to_string())]),
        output_map: BTreeMap::new(),
        outputs_to: "context.results".to_string(),
    };

    let make_runner = || {
        RuntimeHandlerRunner::new().with_child_run_launcher(|request| {
            let should_fail = request
                .resolved_inputs
                .get("context.fail")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if should_fail {
                ChildRunResult {
                    run_id: request.child_run_id,
                    status: "failed".to_string(),
                    failure_reason: "item failed".to_string(),
                    ..ChildRunResult::default()
                }
            } else {
                ChildRunResult {
                    run_id: request.child_run_id,
                    status: "completed".to_string(),
                    outcome: Some("success".to_string()),
                    ..ChildRunResult::default()
                }
            }
        })
    };

    // 1. Some succeed, no `partial` route -> routes to `done`
    let flow_done_only = flow_of(
        "c1",
        vec![(
            "fan",
            map_node_with(config.clone(), &[("done", "done")], "context.results"),
        )],
    );
    let outcome = make_runner()
        .execute(node_request(
            &flow_done_only,
            "fan",
            base_parent_context(temp.path(), temp.path(), json!([false, true])),
            None,
            temp.path(),
            "r1",
            1,
            0,
        ))
        .expect("outcome");
    assert_eq!(outcome.status, OutcomeStatus::Completed);
    assert_eq!(outcome.decision, "done");

    // 2. All fail, `failed` route declared -> routes to `failed`
    let flow_all_routes = flow_of(
        "c2",
        vec![(
            "fan",
            map_node_with(
                config.clone(),
                &[
                    ("done", "done"),
                    ("partial", "partial"),
                    ("failed", "failed"),
                ],
                "context.results",
            ),
        )],
    );
    let outcome = make_runner()
        .execute(node_request(
            &flow_all_routes,
            "fan",
            base_parent_context(temp.path(), temp.path(), json!([true, true])),
            None,
            temp.path(),
            "r2",
            1,
            0,
        ))
        .expect("outcome");
    assert_eq!(outcome.status, OutcomeStatus::Completed);
    assert_eq!(outcome.decision, "failed");

    // 3. All fail, only `partial` declared -> routes to `partial`
    let flow_partial_only = flow_of(
        "c3",
        vec![(
            "fan",
            map_node_with(
                config.clone(),
                &[("done", "done"), ("partial", "partial")],
                "context.results",
            ),
        )],
    );
    let outcome = make_runner()
        .execute(node_request(
            &flow_partial_only,
            "fan",
            base_parent_context(temp.path(), temp.path(), json!([true, true])),
            None,
            temp.path(),
            "r3",
            1,
            0,
        ))
        .expect("outcome");
    assert_eq!(outcome.status, OutcomeStatus::Completed);
    assert_eq!(outcome.decision, "partial");

    // 4. All fail, neither `failed` nor `partial` declared -> Outcome::error
    let outcome = make_runner()
        .execute(node_request(
            &flow_done_only,
            "fan",
            base_parent_context(temp.path(), temp.path(), json!([true, true])),
            None,
            temp.path(),
            "r4",
            1,
            0,
        ))
        .expect("outcome");
    assert_eq!(outcome.status, OutcomeStatus::Error);
    assert!(outcome.context_updates.contains_key("context.results"));
}

#[test]
fn map_execution_field_overrides_child_launch_settings_and_node_overrides() {
    let temp = tempfile::tempdir().expect("tempdir");
    write_bundled_flow(temp.path(), "workers/item", worker_child_flow_json("item"));
    let store = RunStore::for_runs_dir(temp.path().join("runs"));
    let parent_paths = create_parent_run(&store, "parent-exec", temp.path());

    let flow = flow_of(
        "map-exec",
        vec![(
            "fan",
            map_node_with(
                NodeConfig::Map {
                    flow_ref: "workers/item".to_string(),
                    items_from: "context.items".to_string(),
                    max_parallel: Some(1),
                    id_field: Some("id".to_string()),
                    depends_on_field: None,
                    execution_field: Some("exec".to_string()),
                    on_item_failure: MapFailurePolicy::FailFast,
                    input_map: BTreeMap::from([("context.id".to_string(), "item.id".to_string())]),
                    output_map: BTreeMap::new(),
                    outputs_to: "context.results".to_string(),
                },
                &[("done", "done")],
                "context.results",
            ),
        )],
    );

    let mut runner = RuntimeHandlerRunner::new();
    runner.register_static_handler(HANDLER_CODERGEN, Outcome::completed("done"));

    let items = json!([
        {
            "id": "overridden",
            "exec": {
                "llm_provider": "claude-code",
                "llm_model": "claude-opus-4-6",
                "reasoning_effort": "high",
                "reasoning_summary": "detailed",
                "service_tier": "fast",
                "session_config": { "mode": "strict" },
                "node_overrides": {
                    "work": {
                        "llm_model": "claude-sonnet-4-6",
                        "reasoning_effort": "low"
                    }
                }
            }
        },
        {
            "id": "inherited",
            "exec": null
        }
    ]);

    let outcome = runner
        .execute(node_request(
            &flow,
            "fan",
            base_parent_context(temp.path(), temp.path(), items),
            Some(parent_paths),
            temp.path(),
            "parent-exec",
            1,
            0,
        ))
        .expect("outcome");
    assert_eq!(outcome.status, OutcomeStatus::Completed, "{outcome:?}");

    let results = outcome
        .context_updates
        .get("context.results")
        .and_then(Value::as_array)
        .expect("results");
    let run0_id = results[0]["run_id"].as_str().expect("run0");
    let run1_id = results[1]["run_id"].as_str().expect("run1");

    let rec0 = store
        .read_run_bundle(run0_id)
        .expect("read")
        .expect("bundle")
        .record
        .expect("record");
    assert_eq!(rec0.llm_provider, "claude-code");
    assert_eq!(rec0.model, "claude-opus-4-6");
    assert_eq!(rec0.reasoning_effort.as_deref(), Some("high"));
    assert_eq!(rec0.reasoning_summary.as_deref(), Some("detailed"));
    assert_eq!(rec0.service_tier.as_deref(), Some("fast"));
    assert_eq!(
        rec0.run_settings
            .as_ref()
            .expect("run_settings")
            .session_config
            .get("mode")
            .map(String::as_str),
        Some("strict")
    );
    assert_eq!(
        rec0.agent_settings["work"].model.as_deref(),
        Some("claude-sonnet-4-6")
    );
    assert_eq!(
        rec0.agent_settings["work"].reasoning_effort.as_deref(),
        Some("low")
    );
    assert_eq!(
        rec0.node_overrides["work"].llm_model.as_deref(),
        Some("claude-sonnet-4-6")
    );

    let rec1 = store
        .read_run_bundle(run1_id)
        .expect("read")
        .expect("bundle")
        .record
        .expect("record");
    assert_eq!(rec1.llm_provider, "codex");
    assert_eq!(rec1.model, "gpt-5.4");
    assert_eq!(rec1.reasoning_effort.as_deref(), Some("medium"));
    assert!(rec1.node_overrides.is_empty());

    // Invalid execution_field shapes are rejected before launching any child.
    for (bad_exec, expected) in [
        (json!("not-an-object"), "must be an object or null"),
        (json!({"unknown_key": "x"}), "unknown field"),
        (json!({"llm_model": "   "}), "must not be blank"),
    ] {
        let outcome = runner
            .execute(node_request(
                &flow,
                "fan",
                base_parent_context(
                    temp.path(),
                    temp.path(),
                    json!([{"id": "bad", "exec": bad_exec}]),
                ),
                None,
                temp.path(),
                "parent-exec-bad",
                1,
                0,
            ))
            .expect("outcome");
        assert_eq!(outcome.status, OutcomeStatus::Error);
        assert!(
            outcome.failure_reason.contains(expected),
            "expected '{expected}' in '{}'",
            outcome.failure_reason
        );
    }
}

#[test]
fn map_parent_cancellation_propagates_to_active_children() {
    let temp = tempfile::tempdir().expect("tempdir");
    write_bundled_flow(temp.path(), "workers/item", worker_child_flow_json("item"));
    let store = RunStore::for_runs_dir(temp.path().join("runs"));
    let parent_paths = create_parent_run(&store, "parent-cancel", temp.path());

    let flow = flow_of(
        "map-cancel",
        vec![
            ("start", start_node("fan")),
            (
                "fan",
                map_node_with(
                    NodeConfig::Map {
                        flow_ref: "workers/item".to_string(),
                        items_from: "context.items".to_string(),
                        max_parallel: Some(2),
                        id_field: None,
                        depends_on_field: None,
                        execution_field: None,
                        on_item_failure: MapFailurePolicy::Continue,
                        input_map: BTreeMap::from([(
                            "context.idx".to_string(),
                            "index".to_string(),
                        )]),
                        output_map: BTreeMap::new(),
                        outputs_to: "context.results".to_string(),
                    },
                    &[("done", "done")],
                    "context.results",
                ),
            ),
            ("done", exit_node("completed", ExitOutcome::Success)),
        ],
    );

    let entered = Arc::new(AtomicUsize::new(0));
    let canceled_children = Arc::new(AtomicUsize::new(0));
    let entered_c = entered.clone();
    let canceled_children_c = canceled_children.clone();

    let mut runner = RuntimeHandlerRunner::new();
    runner.register_thread_safe_handler_fn(HANDLER_CODERGEN, move |runtime| {
        entered_c.fetch_add(1, Ordering::SeqCst);
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if child_cancel_requested(&runtime) {
                canceled_children_c.fetch_add(1, Ordering::SeqCst);
                return Ok(Outcome::error(
                    FailureKind::Runtime,
                    "aborted_by_user",
                    Some(false),
                ));
            }
            thread::sleep(Duration::from_millis(10));
        }
        Ok(Outcome::completed("done"))
    });

    let cancel_store = store.clone();
    let cancel_entered = entered.clone();
    let cancel_thread = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        while cancel_entered.load(Ordering::SeqCst) < 2 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        RuntimeControls::new(cancel_store)
            .request_cancel("parent-cancel")
            .expect("request parent cancel");
    });

    let outcome = runner
        .execute(node_request(
            &flow,
            "fan",
            base_parent_context(temp.path(), temp.path(), json!([0, 1, 2, 3])),
            Some(parent_paths),
            temp.path(),
            "parent-cancel",
            1,
            0,
        ))
        .expect("outcome");
    cancel_thread.join().expect("cancel thread");

    assert_eq!(outcome.status, OutcomeStatus::Error);
    assert!(
        outcome.failure_reason.contains("cancellation"),
        "{}",
        outcome.failure_reason
    );
    assert_eq!(
        entered.load(Ordering::SeqCst),
        2,
        "items 2 and 3 not started"
    );
    assert_eq!(canceled_children.load(Ordering::SeqCst), 2);

    let results = outcome
        .context_updates
        .get("context.results")
        .and_then(Value::as_array)
        .expect("results");
    assert_eq!(results.len(), 4);
    assert!(results.iter().all(|r| r["status"] == json!("canceled")));
}

#[test]
fn map_crash_resume_reuses_settled_items_and_forwards_persisted_dependency_outputs() {
    let temp = tempfile::tempdir().expect("tempdir");
    write_bundled_flow(temp.path(), "workers/item", worker_child_flow_json("item"));
    let store = RunStore::for_runs_dir(temp.path().join("runs"));
    let parent_paths = create_parent_run(&store, "parent-resume", temp.path());

    // Simulate a crash after item 0 (`a`) settled on disk at stage 1, attempt 0.
    let items_dir = parent_paths
        .logs_dir()
        .join("fan")
        .join("executions")
        .join("1-0")
        .join("items");
    fs::create_dir_all(&items_dir).expect("items dir");
    fs::write(
        items_dir.join("0.json"),
        serde_json::to_vec_pretty(&json!({
            "index": 0,
            "id": "a",
            "status": "completed",
            "outcome": "success",
            "run_id": "prior-child-a",
            "outputs": { "val": "from-before-crash" }
        }))
        .expect("serialize"),
    )
    .expect("write settled item 0");

    let flow = flow_of(
        "map-resume",
        vec![(
            "fan",
            map_node_with(
                NodeConfig::Map {
                    flow_ref: "workers/item".to_string(),
                    items_from: "context.items".to_string(),
                    max_parallel: Some(2),
                    id_field: Some("id".to_string()),
                    depends_on_field: Some("deps".to_string()),
                    execution_field: None,
                    on_item_failure: MapFailurePolicy::FailFast,
                    input_map: BTreeMap::from([
                        ("context.id".to_string(), "item.id".to_string()),
                        (
                            "context.deps_out".to_string(),
                            "dependency_outputs".to_string(),
                        ),
                    ]),
                    output_map: BTreeMap::from([("context.out".to_string(), "val".to_string())]),
                    outputs_to: "context.results".to_string(),
                },
                &[("done", "done")],
                "context.results",
            ),
        )],
    );

    let launched = Arc::new(Mutex::new(Vec::<String>::new()));
    let launched_c = launched.clone();
    let mut runner = RuntimeHandlerRunner::new().with_child_run_launcher(move |request| {
        let id = request
            .resolved_inputs
            .get("context.id")
            .and_then(Value::as_str)
            .expect("id")
            .to_string();
        launched_c.lock().expect("lock").push(id.clone());
        let dep_val = request
            .resolved_inputs
            .get("context.deps_out")
            .and_then(|v| v.get("a"))
            .and_then(|v| v.get("val"))
            .and_then(Value::as_str)
            .unwrap_or("none");
        ChildRunResult {
            run_id: request.child_run_id,
            status: "completed".to_string(),
            outcome: Some("success".to_string()),
            context: ContextMap::from([(
                "context.out".to_string(),
                json!(format!("{id}<-{dep_val}")),
            )]),
            ..ChildRunResult::default()
        }
    });

    let outcome = runner
        .execute(node_request(
            &flow,
            "fan",
            base_parent_context(
                temp.path(),
                temp.path(),
                json!([
                    {"id": "a", "deps": []},
                    {"id": "b", "deps": ["a"]},
                    {"id": "c", "deps": []}
                ]),
            ),
            Some(parent_paths.clone()),
            temp.path(),
            "parent-resume",
            1,
            0,
        ))
        .expect("outcome");

    assert_eq!(outcome.status, OutcomeStatus::Completed, "{outcome:?}");
    assert_eq!(outcome.decision, "done");

    let mut ran = launched.lock().expect("lock").clone();
    ran.sort();
    assert_eq!(ran, vec!["b", "c"], "settled item 'a' must not relaunch");

    let results = outcome
        .context_updates
        .get("context.results")
        .and_then(Value::as_array)
        .expect("results");
    assert_eq!(results[0]["run_id"], json!("prior-child-a"));
    assert_eq!(results[0]["outputs"]["val"], json!("from-before-crash"));
    assert_eq!(results[1]["outputs"]["val"], json!("b<-from-before-crash"));
    assert_eq!(results[2]["outputs"]["val"], json!("c<-none"));
    assert!(items_dir.join("1.json").exists());
    assert!(items_dir.join("2.json").exists());
}

#[test]
fn map_controls_retry_target_accepts_failed_map_parent_and_map_child() {
    let temp = tempfile::tempdir().expect("tempdir");
    write_bundled_flow(temp.path(), "workers/item", worker_child_flow_json("item"));
    let store = RunStore::for_runs_dir(temp.path().join("runs"));

    let mut parent_flow = flow_of(
        "map-retry-parent",
        vec![
            ("start", start_node("fan")),
            (
                "fan",
                map_node_with(
                    NodeConfig::Map {
                        flow_ref: "workers/item".to_string(),
                        items_from: "context.items".to_string(),
                        max_parallel: Some(1),
                        id_field: None,
                        depends_on_field: None,
                        execution_field: None,
                        on_item_failure: MapFailurePolicy::FailFast,
                        input_map: BTreeMap::from([(
                            "context.idx".to_string(),
                            "index".to_string(),
                        )]),
                        output_map: BTreeMap::new(),
                        outputs_to: "context.results".to_string(),
                    },
                    &[("done", "done")],
                    "context.results",
                ),
            ),
            ("done", exit_node("completed", ExitOutcome::Success)),
        ],
    );
    parent_flow.inputs.push(attractor_core::FlowInput {
        key: "context.items".to_string(),
        label: "Items".to_string(),
        r#type: "json".to_string(),
        multiline: false,
        description: "Items to map".to_string(),
        required: true,
        default: None,
    });

    let mut runner = RuntimeHandlerRunner::new();
    runner.register_thread_safe_handler_fn(HANDLER_CODERGEN, move |runtime| {
        let idx = runtime
            .context
            .get("context.idx")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if idx == 1 {
            Ok(Outcome::error(
                FailureKind::Runtime,
                "simulated item 1 failure",
                Some(false),
            ))
        } else {
            Ok(Outcome::completed("done"))
        }
    });

    let mut record = RunRecord::new(
        "parent-retry".to_string(),
        temp.path().to_string_lossy().to_string(),
    );
    record.execution_profile_id = Some("local".to_string());
    let result = PipelineExecutor::new(runner)
        .execute(ExecuteRunRequest {
            store: store.clone(),
            record,
            flow: parent_flow.clone(),
            flow_definition_json: Some(parent_flow.to_canonical_json_string()),
            launch_context: attractor_core::LaunchContext::empty(),
            runtime_context: base_parent_context(temp.path(), temp.path(), json!([0, 1])),
            max_steps: None,
            start: ExecutionStart::Fresh,
        })
        .expect("execute parent");
    assert_eq!(result.status, "failed");

    let controls = RuntimeControls::new(store.clone());
    // Parent at failed map node validates cleanly without retry_ambiguous_child.
    let parent_target = controls
        .retry_target("parent-retry")
        .expect("parent retry target");
    assert_eq!(parent_target.run_id, "parent-retry");
    assert_eq!(parent_target.node_id, "fan");
    assert!(parent_target.child.is_none());

    // Direct retry target on a failed child of a map node validates parent_node_id = Map.
    let failed_child = store
        .list_child_run_bundles("parent-retry")
        .expect("children")
        .into_iter()
        .find(|b| b.record.as_ref().is_some_and(|r| r.status == "failed"))
        .expect("failed child");
    let child_target = controls
        .retry_target(&failed_child.paths.run_id)
        .expect("child retry target");
    assert_eq!(child_target.run_id, failed_child.paths.run_id);
}

#[test]
fn map_item_flat_execution_beats_child_role_while_node_execution_and_node_overrides_win() {
    let temp = tempfile::tempdir().expect("tempdir");
    // Install a bundled role with its own provider/model execution config.
    let roles_dir = temp.path().join("roles");
    std::fs::create_dir_all(&roles_dir).expect("roles dir");
    std::fs::write(
        roles_dir.join("drafter.md"),
        "---\ntype: Role\nexecution:\n  llm_provider: codex\n  llm_model: role-model\n  reasoning_effort: low\n---\n\nYou are a drafter.\n",
    )
    .expect("write role");

    // Child flow with three agent_task nodes:
    // - `role_only`: declares role `drafter` (no node.execution)
    // - `node_exec`: declares role `drafter` AND node.execution
    // - `overridden`: declares role `drafter` AND node.execution, plus targeted by item node_overrides
    let child_flow = json!({
        "schema_version": "2",
        "id": "role_worker",
        "title": "Role Worker",
        "inputs": [
            { "key": "context.id", "type": "string", "required": false }
        ],
        "nodes": {
            "start": {
                "kind": "start",
                "routes": { "next": { "to": "role_only", "description": "Begin." } }
            },
            "role_only": {
                "kind": "agent_task",
                "role": "drafter",
                "config": { "kind": "agent_task", "prompt": "Draft with role." },
                "contracts": { "response": "decision_envelope" },
                "routes": { "done": { "to": "node_exec", "description": "Next." } }
            },
            "node_exec": {
                "kind": "agent_task",
                "role": "drafter",
                "execution": {
                    "llm_provider": "claude-code",
                    "llm_model": "node-exec-model"
                },
                "config": { "kind": "agent_task", "prompt": "Node exec." },
                "contracts": { "response": "decision_envelope" },
                "routes": { "done": { "to": "overridden", "description": "Next." } }
            },
            "overridden": {
                "kind": "agent_task",
                "role": "drafter",
                "execution": {
                    "llm_provider": "claude-code",
                    "llm_model": "node-exec-model"
                },
                "config": { "kind": "agent_task", "prompt": "Overridden." },
                "contracts": { "response": "decision_envelope" },
                "routes": { "done": { "to": "done", "description": "Done." } }
            },
            "done": {
                "kind": "exit",
                "config": {
                    "kind": "exit",
                    "result": { "name": "completed", "outcome": "success" }
                }
            }
        }
    });
    write_bundled_flow(temp.path(), "workers/role_item", child_flow);

    let store = RunStore::for_runs_dir(temp.path().join("runs"));
    let parent_paths = create_parent_run(&store, "parent-map-role", temp.path());

    let flow = flow_of(
        "map-role-precedence",
        vec![(
            "fan",
            map_node_with(
                NodeConfig::Map {
                    flow_ref: "workers/role_item".to_string(),
                    items_from: "context.items".to_string(),
                    max_parallel: Some(1),
                    id_field: Some("id".to_string()),
                    depends_on_field: None,
                    execution_field: Some("exec".to_string()),
                    on_item_failure: MapFailurePolicy::FailFast,
                    input_map: BTreeMap::from([("context.id".to_string(), "item.id".to_string())]),
                    output_map: BTreeMap::new(),
                    outputs_to: "context.results".to_string(),
                },
                &[("done", "done")],
                "context.results",
            ),
        )],
    );

    let mut runner = RuntimeHandlerRunner::new();
    runner.register_static_handler(HANDLER_CODERGEN, Outcome::completed("done"));

    let items = json!([
        {
            "id": "with-flat-exec",
            "exec": {
                "llm_provider": "claude-code",
                "llm_model": "map-item-model",
                "reasoning_effort": "high",
                "node_overrides": {
                    "overridden": {
                        "llm_provider": "codex",
                        "llm_model": "override-model",
                        "reasoning_effort": "medium"
                    }
                }
            }
        },
        {
            "id": "without-flat-exec",
            "exec": null
        }
    ]);

    let outcome = runner
        .execute(node_request(
            &flow,
            "fan",
            base_parent_context(temp.path(), temp.path(), items),
            Some(parent_paths),
            temp.path(),
            "parent-map-role",
            1,
            0,
        ))
        .expect("outcome");
    assert_eq!(outcome.status, OutcomeStatus::Completed, "{outcome:?}");

    let results = outcome
        .context_updates
        .get("context.results")
        .and_then(Value::as_array)
        .expect("results");
    let run_flat_id = results[0]["run_id"].as_str().expect("run_flat");
    let run_no_flat_id = results[1]["run_id"].as_str().expect("run_no_flat");

    // Item 0: map_item_execution beats role; node.execution beats map_item_execution;
    // node_overrides beats both.
    let rec_flat = store
        .read_run_bundle(run_flat_id)
        .expect("read")
        .expect("bundle")
        .record
        .expect("record");
    assert_eq!(rec_flat.agent_settings["role_only"].provider, "claude-code");
    assert_eq!(
        rec_flat.agent_settings["role_only"].model.as_deref(),
        Some("map-item-model")
    );
    assert_eq!(
        rec_flat.agent_settings["role_only"]
            .reasoning_effort
            .as_deref(),
        Some("high")
    );
    assert_eq!(rec_flat.agent_settings["node_exec"].provider, "claude-code");
    assert_eq!(
        rec_flat.agent_settings["node_exec"].model.as_deref(),
        Some("node-exec-model")
    );
    assert_eq!(rec_flat.agent_settings["overridden"].provider, "codex");
    assert_eq!(
        rec_flat.agent_settings["overridden"].model.as_deref(),
        Some("override-model")
    );

    // Item 1 (no flat execution override): normal role > launch_request precedence holds.
    let rec_no_flat = store
        .read_run_bundle(run_no_flat_id)
        .expect("read")
        .expect("bundle")
        .record
        .expect("record");
    assert_eq!(rec_no_flat.agent_settings["role_only"].provider, "codex");
    assert_eq!(
        rec_no_flat.agent_settings["role_only"].model.as_deref(),
        Some("role-model")
    );
    assert_eq!(
        rec_no_flat.agent_settings["role_only"]
            .reasoning_effort
            .as_deref(),
        Some("low")
    );
    // And verify top-level launch_record still keeps role > launch_request unchanged.
    let loaded = attractor_dsl::load_flow(
        &attractor_dsl::FlowRoots::new(temp.path().to_path_buf(), None),
        "workers/role_item",
    )
    .expect("load flow");
    let mut top_record = RunRecord::new("top-level", temp.path().to_string_lossy());
    let top_context = base_parent_context(temp.path(), temp.path(), json!([]));
    attractor_runtime::agent_settings::launch_record(
        &mut top_record,
        &loaded.flow,
        BTreeMap::new(),
        loaded.roles,
        &top_context,
    )
    .expect("top-level launch");
    assert_eq!(top_record.agent_settings["role_only"].provider, "codex");
    assert_eq!(
        top_record.agent_settings["role_only"].model.as_deref(),
        Some("role-model")
    );
}
