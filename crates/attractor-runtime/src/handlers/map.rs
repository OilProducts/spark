//! Dynamic map fan-out: runs one child flow per item in a parent context array,
//! honoring concurrency limits, optional DAG dependencies, per-item execution
//! overrides, crash-resume durability, and cancellation propagation.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use attractor_core::{
    ContextMap, ExecutionConfig, FailureKind, MapFailurePolicy, NodeConfig, Outcome,
    RUNTIME_SESSIONS_KEY,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::child_runs::{ChildRunRequest, ChildRunResult};
use super::{HandlerRuntime, RuntimeHandlerRunner};
use crate::events::{child_run_completed_event, child_run_started_event};
use crate::executor::{panic_payload_message, RuntimeNodeError};
use crate::manager_loop::{
    generated_child_run_id, launch_default_child_run, load_child_flow, resolve_child_workdir_path,
    watch_owner_cancel,
};
use crate::store::RunStore;

const DEFAULT_MAP_MAX_PARALLEL: u64 = 4;
const CANCEL_POLL_INTERVAL: Duration = Duration::from_millis(25);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct MapItemRecord {
    index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    status: String,
    outcome: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    failure_reason: Option<String>,
    #[serde(default)]
    outputs: BTreeMap<String, Value>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ItemExecutionOverride {
    #[serde(default)]
    llm_provider: Option<String>,
    #[serde(default)]
    llm_model: Option<String>,
    #[serde(default)]
    reasoning_effort: Option<String>,
    #[serde(default)]
    reasoning_summary: Option<String>,
    #[serde(default)]
    service_tier: Option<String>,
    #[serde(default)]
    session_config: BTreeMap<String, String>,
    #[serde(default)]
    node_overrides: BTreeMap<String, ExecutionConfig>,
}

#[derive(Debug, Default, Clone)]
struct ParsedExecutionOverride {
    map_item_execution: Option<ExecutionConfig>,
    node_overrides: BTreeMap<String, ExecutionConfig>,
}

struct ValidatedGraph {
    item_ids: Vec<Option<String>>,
    deps: Vec<Vec<usize>>,
}

struct ItemCompletion {
    index: usize,
    child_run_id: String,
    result: ChildRunResult,
}

impl RuntimeHandlerRunner {
    pub(super) fn execute_map(
        &self,
        runtime: HandlerRuntime,
    ) -> std::result::Result<Outcome, RuntimeNodeError> {
        let Some(NodeConfig::Map {
            flow_ref,
            items_from,
            max_parallel,
            id_field,
            depends_on_field,
            execution_field,
            on_item_failure,
            input_map,
            output_map,
            outputs_to,
        }) = runtime.node.config.clone()
        else {
            return Ok(Outcome::error(
                FailureKind::Runtime,
                "map node has no map config",
                Some(false),
            ));
        };

        let items = match runtime.context.get(&items_from) {
            Some(Value::Array(items)) => items.clone(),
            Some(other) => {
                return Ok(Outcome::error(
                    FailureKind::Runtime,
                    format!(
                        "map node '{}' items_from '{}' must be a JSON array, got {}",
                        runtime.node_id,
                        items_from,
                        json_type_name(other)
                    ),
                    Some(false),
                ));
            }
            None => {
                return Ok(Outcome::error(
                    FailureKind::Runtime,
                    format!(
                        "map node '{}' items_from '{}' is missing from context",
                        runtime.node_id, items_from
                    ),
                    Some(false),
                ));
            }
        };

        if items.is_empty() {
            let decision = if runtime.node.routes.contains_key("empty") {
                "empty"
            } else {
                "done"
            };
            return Ok(Outcome {
                context_updates: ContextMap::from([(outputs_to, json!([]))]),
                notes: "0 items".to_string(),
                ..Outcome::completed(decision)
            });
        }

        let graph = match validate_items_graph(
            &runtime.node_id,
            &items,
            id_field.as_deref(),
            depends_on_field.as_deref(),
        ) {
            Ok(graph) => graph,
            Err(reason) => return Ok(Outcome::error(FailureKind::Runtime, reason, Some(false))),
        };

        let item_overrides = match parse_item_execution_overrides(
            &runtime.node_id,
            &items,
            execution_field.as_deref(),
        ) {
            Ok(overrides) => overrides,
            Err(reason) => return Ok(Outcome::error(FailureKind::Runtime, reason, Some(false))),
        };

        let loaded = match load_child_flow(&runtime.context, &flow_ref) {
            Ok(loaded) => loaded,
            Err(reason) => return Ok(Outcome::error(FailureKind::Runtime, reason, Some(false))),
        };

        let parent_run_id = context_non_empty(&runtime.context, "internal.run_id")
            .unwrap_or_else(|| runtime.run_id.clone());
        let root_run_id = context_non_empty(&runtime.context, "internal.root_run_id")
            .unwrap_or_else(|| parent_run_id.clone());
        let child_workdir = resolve_child_workdir_path(&runtime.context, &runtime.run_workdir, "");

        let state_dir = runtime.run_paths.as_ref().map(|paths| {
            paths
                .logs_dir()
                .join(&runtime.node_id)
                .join("executions")
                .join(format!("{}-{}", runtime.stage_index, runtime.attempt))
                .join("items")
        });

        let mut records: Vec<Option<MapItemRecord>> = (0..items.len())
            .map(|index| {
                state_dir
                    .as_ref()
                    .and_then(|dir| read_item_record(dir, index))
            })
            .collect();

        let initially_canceled = runtime.stop_signaled();
        let prior_fail_fast = on_item_failure == MapFailurePolicy::FailFast
            && records
                .iter()
                .flatten()
                .any(|record| record.status != "completed");

        if let Some(paths) = runtime.run_paths.as_ref() {
            if initially_canceled || self.child_run_launcher().is_none() {
                let reason = if initially_canceled {
                    "aborted_by_user"
                } else {
                    "interrupted by restart before settlement"
                };
                crate::controls::RuntimeControls::new(RunStore::for_runs_root(
                    paths.runs_root.clone(),
                ))
                .cancel_orphaned_children(&parent_run_id, Some(&runtime.node_id), reason)
                .map_err(|error| RuntimeNodeError::runtime(error.to_string()))?;
            }
        }

        if on_item_failure == MapFailurePolicy::Continue {
            mark_skipped_dependents(&graph, &mut records, state_dir.as_deref())
                .map_err(|error| RuntimeNodeError::terminal(error.to_string()))?;
        }

        let base_invocation_index: u64 = runtime
            .run_paths
            .as_ref()
            .map(|paths| {
                RunStore::for_runs_root(paths.runs_root.clone())
                    .next_child_invocation_index(&parent_run_id, &runtime.node_id)
            })
            .transpose()
            .map_err(|error| RuntimeNodeError::runtime(error.to_string()))?
            .unwrap_or(1)
            .max(1);

        let max_workers = (max_parallel.unwrap_or(DEFAULT_MAP_MAX_PARALLEL) as usize)
            .clamp(1, items.len().max(1));
        let cancel_all = Arc::new(AtomicBool::new(initially_canceled || prior_fail_fast));
        let watcher_gate = Arc::new((Mutex::new(false), Condvar::new()));

        let mut launched: Vec<bool> = records.iter().map(Option::is_some).collect();
        let (tx, rx) = mpsc::channel::<ItemCompletion>();

        thread::scope(|scope| -> std::result::Result<(), RuntimeNodeError> {
            // Mirror parent/fork cancellation onto `cancel_all` so every worker's
            // `watch_owner_cancel` requests cancellation on its active child once.
            let watcher_cancel = cancel_all.clone();
            let watcher_gate_ref = watcher_gate.clone();
            let watcher_runtime = &runtime;
            scope.spawn(move || {
                let (lock, cvar) = &*watcher_gate_ref;
                loop {
                    if watcher_runtime.stop_signaled() {
                        watcher_cancel.store(true, Ordering::SeqCst);
                        return;
                    }
                    let guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    if *guard {
                        return;
                    }
                    let (guard, _) = cvar
                        .wait_timeout(guard, CANCEL_POLL_INTERVAL)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if *guard {
                        return;
                    }
                }
            });

            let mut in_flight = 0_usize;

            let launch_ready = |in_flight: &mut usize,
                                launched: &mut [bool],
                                records: &[Option<MapItemRecord>]|
             -> std::result::Result<(), RuntimeNodeError> {
                if cancel_all.load(Ordering::SeqCst) || runtime.stop_signaled() {
                    return Ok(());
                }
                let slots = max_workers.saturating_sub(*in_flight);
                if slots == 0 {
                    return Ok(());
                }
                let ready = next_ready_items(items.len(), launched, &graph.deps, records, slots);
                for index in ready {
                    launched[index] = true;
                    let child_run_id = generated_child_run_id();
                    let dependency_outputs = collect_dependency_outputs(&graph, records, index);
                    let (resolved_inputs, child_launch_context) = build_item_child_context(
                        &runtime.context,
                        &input_map,
                        &items[index],
                        index,
                        &dependency_outputs,
                    );
                    self.emit(
                        &runtime,
                        child_run_started_event(
                            &parent_run_id,
                            &child_run_id,
                            &runtime.node_id,
                            &root_run_id,
                            &loaded.flow_name,
                        ),
                    )
                    .map_err(|error| RuntimeNodeError::runtime(error.to_string()))?;

                    let item_override = &item_overrides[index];
                    let request = ChildRunRequest {
                        child_run_id: child_run_id.clone(),
                        child_flow: loaded.flow.clone(),
                        child_roles: loaded.roles.clone(),
                        child_flow_name: loaded.flow_name.clone(),
                        child_flow_ref: loaded.flow_ref.clone(),
                        child_workdir: child_workdir.clone(),
                        input_map: input_map.clone(),
                        resolved_inputs,
                        parent_context: child_launch_context,
                        parent_run_id: parent_run_id.clone(),
                        parent_node_id: runtime.node_id.clone(),
                        root_run_id: root_run_id.clone(),
                        map_item_execution: item_override.map_item_execution.clone(),
                        node_overrides: item_override.node_overrides.clone(),
                        child_invocation_index: Some(base_invocation_index + index as u64),
                    };

                    let tx = tx.clone();
                    let cancel_all = cancel_all.clone();
                    let child_files = loaded.files.clone();
                    let child_workdir = child_workdir.clone();
                    let mut worker_runtime = runtime.clone();
                    worker_runtime.cancel = Some(cancel_all);

                    scope.spawn(move || {
                        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            if let Some(launcher) = self.child_run_launcher() {
                                match worker_runtime.run_paths.as_ref() {
                                    Some(paths) => {
                                        let store =
                                            RunStore::for_runs_root(paths.runs_root.clone());
                                        watch_owner_cancel(
                                            &worker_runtime,
                                            &store,
                                            &child_run_id,
                                            || launcher(request),
                                        )
                                    }
                                    None => launcher(request),
                                }
                            } else {
                                match launch_default_child_run(
                                    self.clone(),
                                    &worker_runtime,
                                    request,
                                    child_files,
                                ) {
                                    Ok(result) => result,
                                    Err(reason) => ChildRunResult {
                                        run_id: child_run_id.clone(),
                                        status: "failed".to_string(),
                                        failure_reason: format!(
                                            "Unable to run child pipeline from {}: {reason}",
                                            child_workdir.display()
                                        ),
                                        ..ChildRunResult::default()
                                    },
                                }
                            }
                        }))
                        .unwrap_or_else(|payload| ChildRunResult {
                            run_id: child_run_id.clone(),
                            status: "failed".to_string(),
                            failure_reason: panic_payload_message(payload),
                            ..ChildRunResult::default()
                        });

                        let _ = tx.send(ItemCompletion {
                            index,
                            child_run_id,
                            result,
                        });
                    });
                    *in_flight += 1;
                }
                Ok(())
            };

            let loop_result: std::result::Result<(), RuntimeNodeError> = (|| {
                launch_ready(&mut in_flight, &mut launched, &records)?;
                while in_flight > 0 {
                    let completion = rx
                        .recv()
                        .map_err(|_| RuntimeNodeError::runtime("map item worker disconnected"))?;
                    in_flight -= 1;

                    let record = build_item_record(
                        completion.index,
                        graph.item_ids[completion.index].clone(),
                        &completion.child_run_id,
                        &completion.result,
                        &output_map,
                    );

                    if let Some(dir) = state_dir.as_ref() {
                        write_item_record(dir, completion.index, &record).map_err(|error| {
                            cancel_all.store(true, Ordering::SeqCst);
                            RuntimeNodeError::terminal(error.to_string())
                        })?;
                    }

                    let reported_run_id = if completion.result.run_id.trim().is_empty() {
                        completion.child_run_id.clone()
                    } else {
                        completion.result.run_id.clone()
                    };
                    let _ = self.emit(
                        &runtime,
                        child_run_completed_event(
                            &parent_run_id,
                            reported_run_id,
                            &runtime.node_id,
                            &root_run_id,
                            &loaded.flow_name,
                            &completion.result.status,
                            completion.result.outcome.clone(),
                            completion.result.outcome_reason_code.clone(),
                            completion.result.outcome_reason_message.clone(),
                            non_empty(completion.result.failure_reason.clone()),
                        ),
                    );

                    let succeeded = record.status == "completed";
                    records[completion.index] = Some(record);

                    if !succeeded {
                        match on_item_failure {
                            MapFailurePolicy::FailFast => {
                                cancel_all.store(true, Ordering::SeqCst);
                            }
                            MapFailurePolicy::Continue => {
                                mark_skipped_dependents(&graph, &mut records, state_dir.as_deref())
                                    .map_err(|error| {
                                        RuntimeNodeError::terminal(error.to_string())
                                    })?;
                            }
                        }
                    }

                    launch_ready(&mut in_flight, &mut launched, &records)?;
                }
                Ok(())
            })();

            let (lock, cvar) = &*watcher_gate;
            if let Ok(mut done) = lock.lock() {
                *done = true;
            }
            cvar.notify_all();
            loop_result
        })?;

        let parent_canceled = runtime.stop_signaled();
        let results: Vec<MapItemRecord> = records
            .into_iter()
            .enumerate()
            .map(|(index, record)| {
                record.unwrap_or_else(|| {
                    if parent_canceled {
                        MapItemRecord {
                            index,
                            id: graph.item_ids[index].clone(),
                            status: "canceled".to_string(),
                            outcome: None,
                            run_id: None,
                            failure_reason: Some("canceled before launch".to_string()),
                            outputs: BTreeMap::new(),
                        }
                    } else {
                        MapItemRecord {
                            index,
                            id: graph.item_ids[index].clone(),
                            status: "skipped".to_string(),
                            outcome: None,
                            run_id: None,
                            failure_reason: Some(
                                "skipped due to fail_fast after earlier item failure".to_string(),
                            ),
                            outputs: BTreeMap::new(),
                        }
                    }
                })
            })
            .collect();

        let total = results.len();
        let completed_count = results
            .iter()
            .filter(|record| record.status == "completed")
            .count();
        let context_updates = ContextMap::from([(outputs_to, json!(results))]);

        if parent_canceled && completed_count < total {
            runtime.interrupted.store(true, Ordering::SeqCst);
            return Ok(Outcome {
                context_updates,
                ..Outcome::error(
                    FailureKind::Runtime,
                    "map execution stopped by cancellation",
                    Some(false),
                )
            });
        }

        if completed_count == total {
            return Ok(Outcome {
                context_updates,
                notes: format!("{completed_count} of {total} items completed"),
                ..Outcome::completed("done")
            });
        }

        let summary = failure_summary(&results, completed_count, total);
        let has_failed_route = runtime.node.routes.contains_key("failed");
        let has_partial_route = runtime.node.routes.contains_key("partial");

        match on_item_failure {
            MapFailurePolicy::FailFast => {
                if has_failed_route {
                    Ok(Outcome {
                        context_updates,
                        notes: summary,
                        ..Outcome::completed("failed")
                    })
                } else {
                    Ok(Outcome {
                        context_updates,
                        ..Outcome::error(FailureKind::Runtime, summary, Some(false))
                    })
                }
            }
            MapFailurePolicy::Continue => {
                if completed_count > 0 {
                    let decision = if has_partial_route { "partial" } else { "done" };
                    Ok(Outcome {
                        context_updates,
                        notes: summary,
                        ..Outcome::completed(decision)
                    })
                } else if has_failed_route {
                    Ok(Outcome {
                        context_updates,
                        notes: summary,
                        ..Outcome::completed("failed")
                    })
                } else if has_partial_route {
                    Ok(Outcome {
                        context_updates,
                        notes: summary,
                        ..Outcome::completed("partial")
                    })
                } else {
                    Ok(Outcome {
                        context_updates,
                        ..Outcome::error(FailureKind::Runtime, summary, Some(false))
                    })
                }
            }
        }
    }
}

fn validate_items_graph(
    node_id: &str,
    items: &[Value],
    id_field: Option<&str>,
    depends_on_field: Option<&str>,
) -> std::result::Result<ValidatedGraph, String> {
    let n = items.len();
    let mut item_ids = vec![None; n];
    let mut id_to_index = BTreeMap::<String, usize>::new();

    if let Some(id_field) = id_field {
        for (index, item) in items.iter().enumerate() {
            let Some(object) = item.as_object() else {
                return Err(format!(
                    "map node '{node_id}' item {index} must be an object when id_field '{id_field}' is set"
                ));
            };
            let Some(Value::String(raw_id)) = object.get(id_field) else {
                return Err(format!(
                    "map node '{node_id}' item {index} must have a non-empty string at id_field '{id_field}'"
                ));
            };
            if raw_id.trim().is_empty() {
                return Err(format!(
                    "map node '{node_id}' item {index} id_field '{id_field}' must not be blank"
                ));
            }
            if let Some(existing) = id_to_index.insert(raw_id.clone(), index) {
                return Err(format!(
                    "map node '{node_id}' duplicate item id '{raw_id}' at indices {existing} and {index}"
                ));
            }
            item_ids[index] = Some(raw_id.clone());
        }
    }

    let mut deps = vec![Vec::new(); n];
    if let Some(deps_field) = depends_on_field {
        if id_field.is_none() {
            return Err(format!(
                "map node '{node_id}' depends_on_field '{deps_field}' requires id_field to be set"
            ));
        }
        let mut dependents = vec![Vec::new(); n];
        let mut in_degree = vec![0_usize; n];
        for (index, item) in items.iter().enumerate() {
            let object = item
                .as_object()
                .expect("validated as object when id_field is set");
            let dep_values = match object.get(deps_field) {
                None | Some(Value::Null) => Vec::new(),
                Some(Value::Array(array)) => {
                    let mut parsed = Vec::with_capacity(array.len());
                    for (dep_pos, dep_val) in array.iter().enumerate() {
                        let Some(dep_id) = dep_val.as_str() else {
                            return Err(format!(
                                "map node '{node_id}' item {index} {deps_field}[{dep_pos}] must be a string"
                            ));
                        };
                        if dep_id.trim().is_empty() {
                            return Err(format!(
                                "map node '{node_id}' item {index} {deps_field}[{dep_pos}] must not be blank"
                            ));
                        }
                        parsed.push(dep_id.to_string());
                    }
                    parsed
                }
                Some(other) => {
                    return Err(format!(
                        "map node '{node_id}' item {index} depends_on_field '{deps_field}' must be an array of strings or null, got {}",
                        json_type_name(other)
                    ));
                }
            };
            let mut seen_deps = BTreeSet::new();
            for dep_id in dep_values {
                let Some(&dep_index) = id_to_index.get(&dep_id) else {
                    return Err(format!(
                        "map node '{node_id}' item '{}' (index {index}) depends on unknown item id '{dep_id}'",
                        item_ids[index].as_deref().unwrap_or("")
                    ));
                };
                if seen_deps.insert(dep_index) {
                    deps[index].push(dep_index);
                    dependents[dep_index].push(index);
                    in_degree[index] += 1;
                }
            }
        }

        // Kahn's topological sort to reject cycles before launching any child.
        let mut queue: VecDeque<usize> = (0..n).filter(|&i| in_degree[i] == 0).collect();
        let mut visited = 0_usize;
        while let Some(current) = queue.pop_front() {
            visited += 1;
            for &dependent in &dependents[current] {
                in_degree[dependent] -= 1;
                if in_degree[dependent] == 0 {
                    queue.push_back(dependent);
                }
            }
        }
        if visited < n {
            let cycle_ids = (0..n)
                .filter(|&i| in_degree[i] > 0)
                .filter_map(|i| item_ids[i].as_deref())
                .collect::<Vec<_>>()
                .join(", ");
            return Err(format!(
                "map node '{node_id}' dependency graph contains a cycle involving: {cycle_ids}"
            ));
        }
    }

    Ok(ValidatedGraph { item_ids, deps })
}

fn parse_item_execution_overrides(
    node_id: &str,
    items: &[Value],
    execution_field: Option<&str>,
) -> std::result::Result<Vec<ParsedExecutionOverride>, String> {
    let Some(exec_field) = execution_field else {
        return Ok(vec![ParsedExecutionOverride::default(); items.len()]);
    };

    let mut parsed_all = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let Some(object) = item.as_object() else {
            parsed_all.push(ParsedExecutionOverride::default());
            continue;
        };
        let Some(raw_exec) = object.get(exec_field) else {
            parsed_all.push(ParsedExecutionOverride::default());
            continue;
        };
        if raw_exec.is_null() {
            parsed_all.push(ParsedExecutionOverride::default());
            continue;
        }
        if !raw_exec.is_object() {
            return Err(format!(
                "map node '{node_id}' item {index} execution_field '{exec_field}' must be an object or null, got {}",
                json_type_name(raw_exec)
            ));
        }
        let parsed: ItemExecutionOverride =
            serde_json::from_value(raw_exec.clone()).map_err(|error| {
                format!(
                    "map node '{node_id}' item {index} invalid execution_field '{exec_field}': {error}"
                )
            })?;
        let launch = ExecutionConfig {
            llm_provider: parsed.llm_provider,
            llm_model: parsed.llm_model,
            reasoning_effort: parsed.reasoning_effort,
            reasoning_summary: parsed.reasoning_summary,
            service_tier: parsed.service_tier,
            session_config: parsed.session_config,
        };
        validate_execution_config(
            &format!("map node '{node_id}' item {index} {exec_field}"),
            &launch,
        )?;
        for (target_node, node_cfg) in &parsed.node_overrides {
            if target_node.trim().is_empty() {
                return Err(format!(
                    "map node '{node_id}' item {index} {exec_field}.node_overrides contains a blank node id"
                ));
            }
            validate_execution_config(
                &format!(
                    "map node '{node_id}' item {index} {exec_field}.node_overrides.{target_node}"
                ),
                node_cfg,
            )?;
        }
        let map_item_execution = (launch != ExecutionConfig::default()).then_some(launch);
        parsed_all.push(ParsedExecutionOverride {
            map_item_execution,
            node_overrides: parsed.node_overrides,
        });
    }
    Ok(parsed_all)
}

fn validate_execution_config(
    label: &str,
    config: &ExecutionConfig,
) -> std::result::Result<(), String> {
    for (field, value) in [
        ("llm_provider", &config.llm_provider),
        ("llm_model", &config.llm_model),
        ("reasoning_effort", &config.reasoning_effort),
        ("reasoning_summary", &config.reasoning_summary),
        ("service_tier", &config.service_tier),
    ] {
        if value.as_deref().is_some_and(|text| text.trim().is_empty()) {
            return Err(format!("{label}.{field} must not be blank"));
        }
    }
    for (key, value) in &config.session_config {
        if key.trim().is_empty() || value.trim().is_empty() {
            return Err(format!(
                "{label}.session_config keys and values must not be blank"
            ));
        }
    }
    Ok(())
}

fn next_ready_items(
    n: usize,
    launched: &[bool],
    deps: &[Vec<usize>],
    records: &[Option<MapItemRecord>],
    limit: usize,
) -> Vec<usize> {
    let mut ready = Vec::new();
    for i in 0..n {
        if ready.len() >= limit {
            break;
        }
        if launched[i] || records[i].is_some() {
            continue;
        }
        if deps[i].iter().all(|&dep| {
            records[dep]
                .as_ref()
                .is_some_and(|r| r.status == "completed")
        }) {
            ready.push(i);
        }
    }
    ready
}

fn mark_skipped_dependents(
    graph: &ValidatedGraph,
    records: &mut [Option<MapItemRecord>],
    state_dir: Option<&Path>,
) -> std::io::Result<()> {
    loop {
        let mut changed = false;
        for index in 0..records.len() {
            if records[index].is_some() {
                continue;
            }
            let failed_dep = graph.deps[index].iter().find_map(|&dep_idx| {
                let dep_record = records[dep_idx].as_ref()?;
                (dep_record.status != "completed").then(|| {
                    (
                        graph.item_ids[dep_idx]
                            .clone()
                            .unwrap_or_else(|| dep_idx.to_string()),
                        dep_record.status.clone(),
                    )
                })
            });
            if let Some((dep_id, dep_status)) = failed_dep {
                let record = MapItemRecord {
                    index,
                    id: graph.item_ids[index].clone(),
                    status: "skipped".to_string(),
                    outcome: None,
                    run_id: None,
                    failure_reason: Some(format!("dependency '{dep_id}' {dep_status}")),
                    outputs: BTreeMap::new(),
                };
                if let Some(dir) = state_dir {
                    write_item_record(dir, index, &record)?;
                }
                records[index] = Some(record);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    Ok(())
}

fn collect_dependency_outputs(
    graph: &ValidatedGraph,
    records: &[Option<MapItemRecord>],
    index: usize,
) -> Value {
    let mut map = serde_json::Map::new();
    for &dep_idx in &graph.deps[index] {
        if let (Some(dep_id), Some(dep_record)) =
            (graph.item_ids[dep_idx].as_ref(), records[dep_idx].as_ref())
        {
            map.insert(dep_id.clone(), json!(dep_record.outputs));
        }
    }
    Value::Object(map)
}

fn build_item_child_context(
    parent_context: &ContextMap,
    input_map: &BTreeMap<String, String>,
    item: &Value,
    index: usize,
    dependency_outputs: &Value,
) -> (ContextMap, ContextMap) {
    let mut child_context = parent_context.clone();
    child_context.remove(RUNTIME_SESSIONS_KEY);
    for key in [
        crate::retry::EXECUTION_BASES_KEY,
        crate::retry::RETRY_REQUEST_KEY,
        crate::context::INTERNAL_PIPELINE_RETRY_RUN_ID_KEY,
    ] {
        child_context.remove(key);
    }

    let mut resolved_inputs = ContextMap::new();
    for (child_key, source) in input_map {
        let resolved =
            resolve_input_source(source, item, index, dependency_outputs, parent_context);
        match resolved {
            Some(value) => {
                resolved_inputs.insert(child_key.clone(), value.clone());
                child_context.insert(child_key.clone(), value);
            }
            None => {
                // Omit missing paths cleanly without leaking an unrelated parent key.
                child_context.remove(child_key);
            }
        }
    }
    (resolved_inputs, child_context)
}

fn resolve_input_source(
    source: &str,
    item: &Value,
    index: usize,
    dependency_outputs: &Value,
    parent_context: &ContextMap,
) -> Option<Value> {
    if source == "item" {
        return Some(item.clone());
    }
    if source == "index" {
        return Some(json!(index));
    }
    if source == "dependency_outputs" {
        return Some(dependency_outputs.clone());
    }
    if let Some(path) = source.strip_prefix("item.") {
        return lookup_dot_path(item, path).cloned();
    }
    parent_context.get(source).cloned()
}

fn lookup_dot_path<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    let mut current = value;
    for segment in path.split('.') {
        current = current.as_object()?.get(segment)?;
    }
    Some(current)
}

fn build_item_record(
    index: usize,
    id: Option<String>,
    launched_run_id: &str,
    child_result: &ChildRunResult,
    output_map: &BTreeMap<String, String>,
) -> MapItemRecord {
    let run_id = if child_result.run_id.trim().is_empty() {
        Some(launched_run_id.to_string())
    } else {
        Some(child_result.run_id.clone())
    };
    let normalized = child_result.status.trim().to_ascii_lowercase();
    let mut outputs = BTreeMap::new();
    for (child_key, field_name) in output_map {
        if let Some(value) = child_result.context.get(child_key) {
            outputs.insert(field_name.clone(), value.clone());
        }
    }

    if normalized == "completed"
        && child_result
            .outcome
            .as_deref()
            .is_none_or(|outcome| outcome.eq_ignore_ascii_case("success"))
    {
        return MapItemRecord {
            index,
            id,
            status: "completed".to_string(),
            outcome: child_result
                .outcome
                .clone()
                .or_else(|| Some("success".to_string())),
            run_id,
            failure_reason: None,
            outputs,
        };
    }

    if matches!(normalized.as_str(), "canceled" | "cancelled" | "aborted") {
        return MapItemRecord {
            index,
            id,
            status: "canceled".to_string(),
            outcome: child_result.outcome.clone(),
            run_id,
            failure_reason: non_empty(child_result.failure_reason.clone()),
            outputs,
        };
    }

    let failure_reason = non_empty(child_result.failure_reason.clone())
        .or_else(|| {
            child_result
                .outcome_reason_message
                .clone()
                .and_then(non_empty)
        })
        .or_else(|| child_result.outcome_reason_code.clone().and_then(non_empty))
        .or_else(|| {
            if normalized == "completed" {
                Some(format!(
                    "child completed with outcome '{}'",
                    child_result.outcome.as_deref().unwrap_or("unknown")
                ))
            } else {
                Some(format!(
                    "child run ended with status '{}'",
                    child_result.status
                ))
            }
        });

    MapItemRecord {
        index,
        id,
        status: "failed".to_string(),
        outcome: child_result.outcome.clone(),
        run_id,
        failure_reason,
        outputs,
    }
}

fn failure_summary(results: &[MapItemRecord], completed: usize, total: usize) -> String {
    let first_issue = results
        .iter()
        .find(|r| r.status == "failed")
        .or_else(|| results.iter().find(|r| r.status != "completed"));
    match first_issue {
        Some(record) => {
            let label = match record.id.as_deref() {
                Some(id) => format!("item '{id}' (index {})", record.index),
                None => format!("item {}", record.index),
            };
            match record.failure_reason.as_deref() {
                Some(reason) => format!(
                    "{completed} of {total} items completed; {label} {}: {reason}",
                    record.status
                ),
                None => format!(
                    "{completed} of {total} items completed; {label} {}",
                    record.status
                ),
            }
        }
        None => format!("{completed} of {total} items completed"),
    }
}

fn read_item_record(dir: &Path, index: usize) -> Option<MapItemRecord> {
    let text = fs::read_to_string(dir.join(format!("{index}.json"))).ok()?;
    serde_json::from_str(&text).ok()
}

fn write_item_record(dir: &Path, index: usize, record: &MapItemRecord) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    let path = dir.join(format!("{index}.json"));
    let temp = path.with_extension("json.tmp");
    fs::write(&temp, serde_json::to_vec_pretty(record).unwrap_or_default())?;
    fs::rename(&temp, path)
}

fn context_non_empty(context: &ContextMap, key: &str) -> Option<String> {
    context
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn non_empty(value: String) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn json_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}
