use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use attractor_api::{AttractorApiService, PipelineStartRequest};
use attractor_core::{
    CheckpointState, ContextMap, FailureKind, Outcome, RunRecord, RUNTIME_LAUNCH_MODEL_KEY,
    RUNTIME_LAUNCH_PROVIDER_KEY,
};
use attractor_runtime::{CreateRunRequest, RunStore, RuntimeHandlerRunner, HANDLER_CODERGEN};
use serde_json::{json, Value};
use spark_common::settings::SparkSettings;

fn settings(root: &Path) -> SparkSettings {
    let settings = SparkSettings {
        startup_sources: Default::default(),
        connections: Default::default(),
        agents: Default::default(),
        project_root: root.join("project"),
        data_dir: root.join("spark-home"),
        config_dir: root.join("spark-home/config"),
        runtime_dir: root.join("spark-home/runtime"),
        runs_dir: None,
        ui_dir: None,
        project_roots: Vec::new(),
    };
    fs::create_dir_all(&settings.config_dir).expect("config dir");
    fs::write(
        settings.config_dir.join("spark.toml"),
        "[models]\nprovider = \"codex\"\nmodel = \"gpt-5.4\"\n",
    )
    .expect("spark.toml");
    settings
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

fn worker_flow() -> Value {
    json!({
        "schema_version": "2",
        "id": "map_api_worker",
        "title": "Map API Worker",
        "nodes": {
            "start": {
                "kind": "start",
                "routes": { "next": { "to": "work", "description": "Begin." } }
            },
            "work": {
                "kind": "agent_task",
                "config": { "kind": "agent_task", "prompt": "Work on item." },
                "contracts": {
                    "response": "decision_envelope",
                    "writes_context": ["context.result"]
                },
                "routes": {
                    "done": { "to": "done", "description": "Done." }
                }
            },
            "done": {
                "kind": "exit",
                "config": {
                    "kind": "exit",
                    "result": { "name": "completed", "outcome": "success" }
                }
            }
        }
    })
}

fn parent_map_flow(worker_ref: &str, max_parallel: u64, with_dag: bool) -> Value {
    let mut map_config = json!({
        "kind": "map",
        "flow_ref": worker_ref,
        "items_from": "context.items",
        "max_parallel": max_parallel,
        "execution_field": "exec",
        "on_item_failure": "fail_fast",
        "input_map": {
            "context.title": "item.title",
            "context.idx": "index"
        },
        "output_map": {
            "context.result": "summary"
        },
        "outputs_to": "context.map_results"
    });
    if with_dag {
        map_config["id_field"] = json!("id");
        map_config["depends_on_field"] = json!("depends_on");
        map_config["input_map"]["context.deps"] = json!("dependency_outputs");
    }
    json!({
        "schema_version": "2",
        "id": if with_dag { "map_api_parent_dag" } else { "map_api_parent" },
        "title": "Map API Parent",
        "inputs": [
            {
                "key": "context.items",
                "type": "json",
                "required": true,
                "description": "Items to process."
            }
        ],
        "nodes": {
            "start": {
                "kind": "start",
                "routes": { "next": { "to": "fan", "description": "Run map." } }
            },
            "fan": {
                "kind": "map",
                "config": map_config,
                "contracts": {
                    "reads_context": ["context.items"],
                    "writes_context": ["context.map_results"]
                },
                "routes": {
                    "done": { "to": "done", "description": "All items completed." }
                }
            },
            "done": {
                "kind": "exit",
                "config": {
                    "kind": "exit",
                    "result": { "name": "completed", "outcome": "success" },
                    "result_summary": false
                }
            }
        }
    })
}

fn wait_for_status(store: &RunStore, run_id: &str, target_statuses: &[&str]) -> RunRecord {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(record) = store
            .read_run_bundle(run_id)
            .expect("read run")
            .and_then(|b| b.record)
        {
            if target_statuses.contains(&record.status.as_str()) {
                return record;
            }
        }
        assert!(
            Instant::now() < deadline,
            "run {run_id} never reached one of {target_statuses:?}"
        );
        thread::sleep(Duration::from_millis(15));
    }
}

#[test]
fn api_start_pipeline_executes_map_dag_and_applies_per_item_execution_overrides() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project dir");

    let worker_name = crate::install_flow(&settings, worker_flow());
    let worker_ref = worker_name.rsplit('/').next().expect("sibling name");
    let parent_name = crate::install_flow(&settings, parent_map_flow(worker_ref, 2, true));

    let service = AttractorApiService::new_with_runtime_handler_runner_factory(
        settings.clone(),
        Arc::new(|| {
            let mut runner = RuntimeHandlerRunner::new();
            runner.register_thread_safe_handler_fn(HANDLER_CODERGEN, |runtime| {
                let title = runtime
                    .context
                    .get("context.title")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                let dep_summary = runtime
                    .context
                    .get("context.deps")
                    .and_then(|v| v.get("first"))
                    .and_then(|v| v.get("summary"))
                    .and_then(Value::as_str)
                    .unwrap_or("root");
                Ok(Outcome {
                    context_updates: ContextMap::from([(
                        "context.result".to_string(),
                        json!(format!("{title}:{dep_summary}")),
                    )]),
                    ..Outcome::completed("done")
                })
            });
            runner
        }),
    );

    let response = service.start_pipeline(PipelineStartRequest {
        wait: Some(true),
        run_id: Some("run-api-map-dag".to_string()),
        flow_name: Some(parent_name),
        working_directory: project_path.to_string_lossy().to_string(),
        llm_provider: Some("codex".to_string()),
        model: Some("gpt-5.4".to_string()),
        launch_context: Some(ContextMap::from([(
            "context.items".to_string(),
            json!([
                {
                    "id": "second",
                    "title": "Step 2",
                    "depends_on": ["first"],
                    "exec": {
                        "llm_provider": "claude-code",
                        "llm_model": "claude-opus-4-6",
                        "node_overrides": {
                            "work": { "llm_model": "claude-sonnet-4-6" }
                        }
                    }
                },
                {
                    "id": "first",
                    "title": "Step 1",
                    "depends_on": []
                }
            ]),
        )])),
        ..PipelineStartRequest::default()
    });
    assert_eq!(response.status_code, 200, "{response:?}");
    assert_eq!(
        response.body["terminal_status"],
        json!("completed"),
        "{response:?}"
    );

    let store = RunStore::for_settings(&settings);
    let parent_bundle = store
        .read_run_bundle("run-api-map-dag")
        .expect("read parent")
        .expect("parent exists");
    let checkpoint = parent_bundle.checkpoint.expect("checkpoint");
    let results = checkpoint
        .context
        .get("context.map_results")
        .and_then(Value::as_array)
        .expect("map_results");
    assert_eq!(results.len(), 2);
    assert_eq!(results[0]["id"], json!("second"));
    assert_eq!(
        results[0]["outputs"]["summary"],
        json!("Step 2:Step 1:root")
    );
    assert_eq!(results[1]["id"], json!("first"));
    assert_eq!(results[1]["outputs"]["summary"], json!("Step 1:root"));

    let second_run_id = results[0]["run_id"].as_str().expect("second run_id");
    let first_run_id = results[1]["run_id"].as_str().expect("first run_id");

    let second_record = store
        .read_run_bundle(second_run_id)
        .expect("read")
        .expect("bundle")
        .record
        .expect("record");
    assert_eq!(
        second_record.parent_run_id.as_deref(),
        Some("run-api-map-dag")
    );
    assert_eq!(second_record.parent_node_id.as_deref(), Some("fan"));
    assert_eq!(second_record.llm_provider, "claude-code");
    assert_eq!(second_record.model, "claude-opus-4-6");
    assert_eq!(
        second_record.agent_settings["work"].model.as_deref(),
        Some("claude-sonnet-4-6")
    );

    let first_record = store
        .read_run_bundle(first_run_id)
        .expect("read")
        .expect("bundle")
        .record
        .expect("record");
    assert_eq!(first_record.llm_provider, "codex");
    assert_eq!(first_record.model, "gpt-5.4");
    assert_ne!(
        first_record.child_invocation_index,
        second_record.child_invocation_index
    );
}

#[test]
fn api_cancel_pipeline_propagates_to_active_map_children() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project dir");

    let worker_name = crate::install_flow(&settings, worker_flow());
    let worker_ref = worker_name.rsplit('/').next().expect("sibling name");
    let parent_name = crate::install_flow(&settings, parent_map_flow(worker_ref, 2, false));

    let entered = Arc::new(AtomicUsize::new(0));
    let entered_c = entered.clone();
    let service = AttractorApiService::new_with_runtime_handler_runner_factory(
        settings.clone(),
        Arc::new(move || {
            let entered = entered_c.clone();
            let mut runner = RuntimeHandlerRunner::new();
            runner.register_thread_safe_handler_fn(HANDLER_CODERGEN, move |runtime| {
                entered.fetch_add(1, Ordering::SeqCst);
                let deadline = Instant::now() + Duration::from_secs(10);
                while Instant::now() < deadline {
                    if child_cancel_requested(&runtime) {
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
            runner
        }),
    );

    let start = service.start_pipeline(PipelineStartRequest {
        wait: Some(false),
        run_id: Some("run-api-map-cancel".to_string()),
        flow_name: Some(parent_name),
        working_directory: project_path.to_string_lossy().to_string(),
        llm_provider: Some("codex".to_string()),
        model: Some("gpt-5.4".to_string()),
        launch_context: Some(ContextMap::from([(
            "context.items".to_string(),
            json!([
                {"title": "one"},
                {"title": "two"},
                {"title": "three"}
            ]),
        )])),
        ..PipelineStartRequest::default()
    });
    assert_eq!(start.status_code, 200, "{start:?}");
    assert_eq!(start.body["status"], json!("started"), "{start:?}");

    let deadline = Instant::now() + Duration::from_secs(5);
    while entered.load(Ordering::SeqCst) < 2 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(entered.load(Ordering::SeqCst), 2);

    let cancel = service.cancel_pipeline_route("run-api-map-cancel");
    assert_eq!(cancel.status_code, 200, "{cancel:?}");

    let store = RunStore::for_settings(&settings);
    let parent_record = wait_for_status(&store, "run-api-map-cancel", &["canceled"]);
    assert_eq!(parent_record.status, "canceled");

    let children = store
        .list_child_run_bundles("run-api-map-cancel")
        .expect("children");
    assert_eq!(children.len(), 2, "item 3 must never be launched");
    for child in children {
        let record = child.record.expect("child record");
        assert_eq!(record.status, "canceled", "{record:?}");
    }
}

#[test]
fn api_retry_and_recovery_work_cleanly_for_map_nodes() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project dir");

    let worker_name = crate::install_flow(&settings, worker_flow());
    let worker_ref = worker_name.rsplit('/').next().expect("sibling name");
    let parent_name = crate::install_flow(&settings, parent_map_flow(worker_ref, 1, false));

    // 1. Retry a failed map run via the API retry route.
    let should_fail = Arc::new(AtomicBool::new(true));
    let should_fail_c = should_fail.clone();
    let service = AttractorApiService::new_with_runtime_handler_runner_factory(
        settings.clone(),
        Arc::new(move || {
            let should_fail = should_fail_c.clone();
            let mut runner = RuntimeHandlerRunner::new();
            runner.register_thread_safe_handler_fn(HANDLER_CODERGEN, move |runtime| {
                let idx = runtime
                    .context
                    .get("context.idx")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                if should_fail.load(Ordering::SeqCst) && idx == 1 {
                    return Ok(Outcome::error(
                        FailureKind::Runtime,
                        "transient failure",
                        Some(false),
                    ));
                }
                Ok(Outcome {
                    context_updates: ContextMap::from([(
                        "context.result".to_string(),
                        json!(format!("ok-{idx}")),
                    )]),
                    ..Outcome::completed("done")
                })
            });
            runner
        }),
    );

    let start = service.start_pipeline(PipelineStartRequest {
        wait: Some(true),
        run_id: Some("run-api-map-retry".to_string()),
        flow_name: Some(parent_name.clone()),
        working_directory: project_path.to_string_lossy().to_string(),
        llm_provider: Some("codex".to_string()),
        model: Some("gpt-5.4".to_string()),
        launch_context: Some(ContextMap::from([(
            "context.items".to_string(),
            json!([{"title": "a"}, {"title": "b"}]),
        )])),
        ..PipelineStartRequest::default()
    });
    assert_eq!(start.status_code, 200, "{start:?}");
    assert_eq!(start.body["terminal_status"], json!("failed"), "{start:?}");

    should_fail.store(false, Ordering::SeqCst);
    let retry = service.retry_pipeline_route("run-api-map-retry");
    assert_eq!(retry.status_code, 200, "{retry:?}");
    assert_eq!(retry.body["status"], json!("started"));

    let store = RunStore::for_settings(&settings);
    let retried = wait_for_status(&store, "run-api-map-retry", &["completed"]);
    assert_eq!(retried.status, "completed");

    // 2. Startup recovery resumes a crashed map run without rerunning already-settled items.
    let crashed_run_id = "run-api-map-recover";
    let parent_flow_json = parent_map_flow(worker_ref, 1, false);
    let mut crashed_record = RunRecord::new(
        crashed_run_id.to_string(),
        project_path.to_string_lossy().to_string(),
    );
    crashed_record.flow_name = parent_name.clone();
    crashed_record.status = "running".to_string();
    crashed_record.root_run_id = Some(crashed_run_id.to_string());
    crashed_record.execution_profile_id = Some("native".to_string());
    let crashed_paths = store
        .create_run(CreateRunRequest {
            record: crashed_record,
            checkpoint: Some(CheckpointState {
                timestamp: "2026-12-04T00:00:00Z".to_string(),
                current_node: "fan".to_string(),
                completed_nodes: vec!["start".to_string()],
                context: ContextMap::from([
                    (
                        "context.items".to_string(),
                        json!([{"title": "settled"}, {"title": "remaining"}]),
                    ),
                    ("internal.flow_name".to_string(), json!(parent_name)),
                    (
                        "internal.bundled_root".to_string(),
                        json!(settings.bundled_dir().to_string_lossy().to_string()),
                    ),
                    (
                        "internal.run_workdir".to_string(),
                        json!(project_path.to_string_lossy().to_string()),
                    ),
                    (RUNTIME_LAUNCH_PROVIDER_KEY.to_string(), json!("codex")),
                    (RUNTIME_LAUNCH_MODEL_KEY.to_string(), json!("gpt-5.4")),
                ]),
                retry_counts: Default::default(),
                visit_counts: [("start".to_string(), 1), ("fan".to_string(), 1)]
                    .into_iter()
                    .collect(),
                logs: Vec::new(),
            }),
            flow_definition_json: Some(parent_flow_json.to_string()),
            ..CreateRunRequest::default()
        })
        .expect("create crashed run");

    let items_dir = crashed_paths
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
            "status": "completed",
            "outcome": "success",
            "run_id": "settled-child-0",
            "outputs": { "summary": "already-done" }
        }))
        .expect("serialize"),
    )
    .expect("write settled item");

    let executed_titles = Arc::new(Mutex::new(Vec::<String>::new()));
    let executed_titles_c = executed_titles.clone();
    let recovery_service = AttractorApiService::new_with_runtime_handler_runner_factory(
        settings.clone(),
        Arc::new(move || {
            let titles = executed_titles_c.clone();
            let mut runner = RuntimeHandlerRunner::new();
            runner.register_thread_safe_handler_fn(HANDLER_CODERGEN, move |runtime| {
                let title = runtime
                    .context
                    .get("context.title")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                titles.lock().expect("lock").push(title.clone());
                Ok(Outcome {
                    context_updates: ContextMap::from([(
                        "context.result".to_string(),
                        json!(format!("recovered:{title}")),
                    )]),
                    ..Outcome::completed("done")
                })
            });
            runner
        }),
    );

    let report = recovery_service.recover_interrupted_runs();
    assert_eq!(report["resumed"], json!([crashed_run_id]), "{report}");

    let recovered = wait_for_status(&store, crashed_run_id, &["completed"]);
    assert_eq!(recovered.status, "completed");
    assert_eq!(
        *executed_titles.lock().expect("lock"),
        vec!["remaining".to_string()]
    );

    let checkpoint = store
        .read_run_bundle(crashed_run_id)
        .expect("read")
        .expect("bundle")
        .checkpoint
        .expect("checkpoint");
    let results = checkpoint.context["context.map_results"]
        .as_array()
        .expect("map_results");
    assert_eq!(results[0]["outputs"]["summary"], json!("already-done"));
    assert_eq!(
        results[1]["outputs"]["summary"],
        json!("recovered:remaining")
    );
}
