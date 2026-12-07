//! Forks and joins: running a fork's branches to settlement, saving each
//! branch's progress, and settling or pausing branches on recovery.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;

use attractor_core::{
    AttractorContext, BranchTerminal, ContextMap, FailureKind, FlowDefinition, NodeConfig, Outcome,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::runner::run_record_cancel_requested;
use super::{HandlerRuntime, RuntimeHandlerRunner};
use crate::context::{clear_runtime_retry_context, seed_builtin_context};
use crate::events::{
    parallel_branch_completed_event, parallel_branch_node_completed_event,
    parallel_branch_node_started_event, parallel_branch_started_event, parallel_completed_event,
    parallel_started_event,
};
use crate::executor::{
    outcome_from_node_error, panic_payload_message, NodeExecutionRequest, RuntimeNodeError,
};
use crate::paths::RunRootPaths;
use crate::retry::{retry_policy_for_outcome, should_retry_attempt};
use crate::routing::{
    is_exit_node, mark_unavailable_routes, outgoing_routing_edges, route_clears_context,
    select_transition, stage_failure_reason,
};

struct BranchCompletion {
    record: Value,
}

impl RuntimeHandlerRunner {
    /// Runs a fork's declared branches and settles every one before
    /// returning. Each branch ends completed (at the paired join), with a
    /// terminal result (a failure exit), with an execution error, or
    /// canceled by the fork. Records persist as they settle, and each
    /// unsettled branch saves its progress around every invocation, so a
    /// resumed fork never reruns a settled branch or an accepted invocation.
    pub(super) fn execute_parallel(
        &self,
        runtime: HandlerRuntime,
    ) -> std::result::Result<Outcome, RuntimeNodeError> {
        let Some(NodeConfig::Parallel {
            branches,
            join,
            max_parallel,
            tolerate_branch_execution_errors: tolerate,
        }) = runtime.node.config.clone()
        else {
            return Ok(Outcome::error(
                FailureKind::Runtime,
                "parallel node has no parallel config",
                Some(false),
            ));
        };
        let state_dir = runtime.run_paths.as_ref().map(|paths| {
            paths
                .logs_dir()
                .join(&runtime.node_id)
                .join("executions")
                .join(format!("{}-{}", runtime.stage_index, runtime.attempt))
                .join("branches")
        });
        let mut records = branches
            .iter()
            .enumerate()
            .map(|(index, _)| {
                state_dir
                    .as_ref()
                    .and_then(|dir| fs::read_to_string(dir.join(format!("{index}.json"))).ok())
                    .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            })
            .collect::<Vec<_>>();
        // A fork stopped before this entry settles what it left behind: its
        // children have no executor any more, and each unsettled branch keeps
        // its saved evidence but runs nothing. A user's cancel counts too: it
        // can land after the resume's own check of the record.
        let stopped = run_cancel_requested(&runtime)
            || records
                .iter()
                .flatten()
                .any(|record| record_stops_fork(record, tolerate));
        if let Some(paths) = runtime.run_paths.as_ref().filter(|_| stopped) {
            crate::controls::RuntimeControls::new(crate::RunStore::for_runs_root(
                paths.runs_root.clone(),
            ))
            .cancel_orphaned_children(&runtime.run_id, None, "aborted_by_user")
            .map_err(|error| RuntimeNodeError::runtime(error.to_string()))?;
        }
        let cancel = Arc::new(AtomicBool::new(stopped));
        self.emit(
            &runtime,
            parallel_started_event(&runtime.run_id, &runtime.node_id, branches.len()),
        )
        .map_err(|error| RuntimeNodeError::runtime(error.to_string()))?;

        let started = |index: usize| {
            state_dir
                .as_ref()
                .is_some_and(|dir| branch_progress_path(dir, index).exists())
        };
        let pending = (0..branches.len())
            .filter(|index| records[*index].is_none() && (!stopped || started(*index)))
            .collect::<Vec<_>>();
        let max_parallel = (max_parallel.unwrap_or(4) as usize).clamp(1, branches.len().max(1));
        let (tx, rx) = mpsc::channel::<(usize, BranchCompletion)>();
        thread::scope(|scope| -> std::result::Result<(), RuntimeNodeError> {
            let mut next = 0_usize;
            let mut in_flight = 0_usize;
            let launch = |index: usize| {
                let tx = tx.clone();
                let runtime = &runtime;
                let entry = branches[index].clone();
                let join = join.clone();
                let cancel = cancel.clone();
                let progress = state_dir
                    .as_ref()
                    .map(|dir| branch_progress_path(dir, index));
                scope.spawn(move || {
                    let _ = self.emit(
                        runtime,
                        parallel_branch_started_event(
                            &runtime.run_id,
                            &runtime.node_id,
                            &entry,
                            index,
                        ),
                    );
                    let record = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        self.execute_branch(
                            runtime,
                            &entry,
                            index,
                            &join,
                            &cancel,
                            progress.as_deref(),
                        )
                    }))
                    .unwrap_or_else(|payload| {
                        branch_error_record(
                            &entry,
                            index,
                            &entry,
                            FailureKind::Runtime,
                            &panic_payload_message(payload),
                            1,
                        )
                    });
                    let _ = tx.send((index, BranchCompletion { record }));
                });
            };
            while in_flight < max_parallel && next < pending.len() {
                launch(pending[next]);
                next += 1;
                in_flight += 1;
            }
            while in_flight > 0 {
                let (index, completion) = rx.recv().map_err(|_| {
                    RuntimeNodeError::runtime("parallel branch worker disconnected")
                })?;
                in_flight -= 1;
                let record = completion.record;
                // Persist first: a terminal result or fatal error is durable
                // before the fork cancels its siblings.
                if let Some(dir) = state_dir.as_ref() {
                    write_branch_record(dir, index, &record).map_err(|error| {
                        // Settle the siblings before failing the fork.
                        cancel.store(true, Ordering::SeqCst);
                        RuntimeNodeError::terminal(error.to_string())
                    })?;
                }
                if record_stops_fork(&record, tolerate) {
                    cancel.store(true, Ordering::SeqCst);
                }
                let _ = self.emit(
                    &runtime,
                    parallel_branch_completed_event(
                        &runtime.run_id,
                        &runtime.node_id,
                        &branches[index],
                        index,
                        record_status(&record),
                    ),
                );
                records[index] = Some(record);
                while !cancel.load(Ordering::SeqCst)
                    && in_flight < max_parallel
                    && next < pending.len()
                {
                    launch(pending[next]);
                    next += 1;
                    in_flight += 1;
                }
            }
            Ok(())
        })?;

        let mut results = records
            .into_iter()
            .enumerate()
            .map(|(index, record)| {
                record.unwrap_or_else(|| {
                    // An unstarted branch on resume may still have a child left
                    // running from before the interruption; cancel it before
                    // recording the branch as canceled.
                    if let Some(saved) = state_dir
                        .as_ref()
                        .and_then(|dir| read_branch_progress(&branch_progress_path(dir, index)))
                    {
                        if let Some(paths) = runtime.run_paths.as_ref() {
                            let _ = crate::controls::RuntimeControls::new(
                                crate::RunStore::for_runs_root(paths.runs_root.clone()),
                            )
                            .cancel_orphaned_children(
                                &runtime.run_id,
                                Some(&saved.current),
                                "aborted_by_user",
                            );
                        }
                    }
                    json!({
                        "id": branches[index],
                        "index": index,
                        "status": "canceled",
                        "started": false,
                        "context": {},
                    })
                })
            })
            .collect::<Vec<_>>();
        let sessions = take_branch_sessions(&runtime.context, &mut results);
        let completed = results
            .iter()
            .filter(|record| record_status(record) == "completed")
            .count();
        self.emit(
            &runtime,
            parallel_completed_event(
                &runtime.run_id,
                &runtime.node_id,
                completed,
                results.len() - completed,
                results
                    .iter()
                    .filter(|record| record_status(record) == "canceled")
                    .count(),
            ),
        )
        .map_err(|error| RuntimeNodeError::runtime(error.to_string()))?;

        let mut context_updates =
            ContextMap::from([("parallel.results".to_string(), json!(results))]);
        if let Some(sessions) = sessions {
            context_updates.insert(crate::context::RUNTIME_SESSIONS_KEY.to_string(), sessions);
        }
        // After settlement: a fatal error wins over a failure exit, which
        // wins over completion; the lowest branch index decides ties.
        if let Some(record) = results
            .iter()
            .find(|record| record_status(record) == "error" && !record_tolerated(record, tolerate))
        {
            let error = &record["error"];
            let kind = serde_json::from_value::<FailureKind>(error["kind"].clone())
                .unwrap_or(FailureKind::Runtime);
            return Ok(Outcome {
                context_updates,
                ..Outcome::error(
                    kind,
                    format!(
                        "branch {} (index {}) failed at {}: {}",
                        object_string(record, "id"),
                        record["index"],
                        object_string(error, "node"),
                        object_string(error, "reason")
                    ),
                    Some(false),
                )
            });
        }
        if let Some(record) = results
            .iter()
            .find(|record| record_status(record) == "terminal_result")
        {
            let terminal = serde_json::from_value::<BranchTerminal>(record["terminal"].clone())
                .map_err(|error| RuntimeNodeError::terminal(error.to_string()))?;
            return Ok(Outcome {
                context_updates,
                notes: format!("branch {} reached {}", terminal.branch, terminal.exit_id),
                terminal: Some(terminal),
                ..Outcome::completed("")
            });
        }
        // The user's cancel stopped branches: the fork ends as the cancel stopped
        // it, as a stopped tool does, so it is never recorded as completed.
        if completed < results.len() && run_cancel_requested(&runtime) {
            return Ok(Outcome {
                context_updates,
                ..Outcome::error(
                    FailureKind::Runtime,
                    "parallel fan-out stopped by cancellation",
                    Some(false),
                )
            });
        }
        Ok(Outcome {
            context_updates,
            notes: format!("{completed} of {} branches completed", results.len()),
            ..Outcome::completed("")
        })
    }

    /// One branch invocation with the root's rules: the same retry policy,
    /// exact dispatch and visit limits (counted per branch). It stops at its
    /// fork's join or at a failure exit and never executes either.
    fn execute_branch(
        &self,
        runtime: &HandlerRuntime,
        entry: &str,
        index: usize,
        join: &str,
        cancel: &Arc<AtomicBool>,
        progress_path: Option<&Path>,
    ) -> Value {
        let flow = &runtime.flow;
        let saved = progress_path.and_then(read_branch_progress);
        let mut values = crate::flow_runtime::flow_context_seed(flow);
        values.extend(runtime.context.clone());
        // ponytail: a branch can't read an earlier fork's results, because its
        // record would nest them. Pass them explicitly if a flow ever needs them.
        values.remove("parallel.results");
        let mut context = match AttractorContext::from_map(values)
            .map_err(crate::error::RuntimeStorageError::from)
            .and_then(|mut context| {
                seed_builtin_context(&mut context, entry)?;
                clear_runtime_retry_context(&mut context)?;
                Ok(context)
            }) {
            Ok(context) => context,
            Err(error) => {
                return branch_error_record(
                    entry,
                    index,
                    entry,
                    FailureKind::Runtime,
                    &error.to_string(),
                    0,
                )
            }
        };
        let mut current = entry.to_string();
        let mut visits = BTreeMap::from([(current.clone(), 1u64)]);
        let mut retries = BTreeMap::<String, u64>::new();
        let mut trace = vec![current.clone()];
        let mut decisions = Vec::<Value>::new();
        let mut steps = 0_u64;
        let mut invocations = 0_u64;
        let mut last: Option<(String, String, String)> = None;
        // A resumed fork continues each unsettled branch where it stopped:
        // the same context, position, budgets and, for an invocation that
        // completed before the interruption, its accepted result.
        let mut accepted = None;
        if let Some(saved) = saved {
            match AttractorContext::from_map(saved.context) {
                Ok(restored) => context = restored,
                Err(error) => {
                    return branch_error_record(
                        entry,
                        index,
                        &saved.current,
                        FailureKind::Runtime,
                        &error.to_string(),
                        0,
                    )
                }
            }
            current = saved.current;
            visits = saved.visits;
            retries = saved.retries;
            trace = saved.trace;
            decisions = saved.decisions;
            steps = saved.steps;
            invocations = saved.invocations;
            last = saved.last;
            accepted = saved.accepted;
        }
        macro_rules! save_progress {
            ($started:expr, $accepted:expr) => {{
                let progress = BranchProgress {
                    context: context.snapshot(),
                    current: current.clone(),
                    visits: visits.clone(),
                    retries: retries.clone(),
                    trace: trace.clone(),
                    decisions: decisions.clone(),
                    steps,
                    invocations,
                    last: last.clone(),
                    started: $started,
                    accepted: $accepted,
                };
                match progress_path.map(|path| write_branch_progress(path, &progress)) {
                    Some(Err(error)) => Err(error),
                    _ => Ok(()),
                }
            }};
        }
        macro_rules! record {
            ($status:expr, $extra:expr $(,)?) => {{
                let mut record = json!({
                    "id": entry,
                    "index": index,
                    "status": $status,
                    "started": true,
                    "context": context.snapshot(),
                    "route_trace": trace,
                    "decisions": decisions,
                    "visits": visits,
                    "fork_attempt": runtime.attempt,
                    "notes": last.as_ref().map(|(_, _, notes): &(String, String, String)| notes.clone()).unwrap_or_default(),
                });
                if let (Some(record), Value::Object(extra)) = (record.as_object_mut(), $extra) {
                    record.extend(extra);
                }
                record
            }};
        }
        loop {
            if let Some((status, extra)) =
                branch_boundary(flow, &current, join, &last, entry, index)
            {
                return record!(status, extra);
            }
            // An accepted result goes first: it decided this branch's next step
            // before the stop, and consuming it runs nothing.
            if accepted.is_none()
                && (cancel.load(Ordering::SeqCst) || run_cancel_requested(runtime))
            {
                // A child that failed on its own before this stop stays the
                // branch's error, though a crash kept the branch from seeing it.
                // Any other unfinished child here is one an earlier executor
                // left, which no invocation adopts now: it settles first.
                return match runtime.run_paths.as_ref().map_or(Ok(None), |paths| {
                    crate::manager_loop::recorded_child_failure(paths, &current)
                }) {
                    Ok(None) => match runtime.run_paths.as_ref().map_or(Ok(()), |paths| {
                        crate::controls::RuntimeControls::new(crate::RunStore::for_runs_root(
                            paths.runs_root.clone(),
                        ))
                        .cancel_orphaned_children(
                            &runtime.run_id,
                            Some(&current),
                            "aborted_by_user",
                        )
                    }) {
                        Ok(()) => record!("canceled", json!({"canceled_at": current})),
                        Err(error) => record!(
                            "error",
                            error_value(&current, FailureKind::Runtime, &error.to_string(), 0)
                        ),
                    },
                    Ok(Some((kind, reason))) => {
                        let attempts = retries.get(&current).copied().unwrap_or(0) + 1;
                        record!("error", error_value(&current, kind, &reason, attempts))
                    }
                    Err(error) => record!(
                        "error",
                        error_value(&current, FailureKind::Runtime, &error.to_string(), 0)
                    ),
                };
            }
            let Some(node) = flow.nodes.get(&current).cloned() else {
                return record!(
                    "error",
                    error_value(
                        &current,
                        FailureKind::Routing,
                        &format!("unknown node {current}"),
                        0
                    )
                );
            };
            // Every branch invocation has its own execution directory: the
            // fork invocation's stage, then the branch's invocation number
            // (under the fork's attempt). An interrupted invocation keeps
            // its number on resume.
            // ponytail: one million invocations per branch per fork attempt.
            let attempt = runtime.attempt * BRANCH_INVOCATIONS_PER_ATTEMPT + invocations;
            // Replaying an accepted result runs nothing: its events name the
            // finished invocation, which the saved progress already counted.
            let event_attempt = if accepted.is_some() {
                let Some(finished) = invocations.checked_sub(1) else {
                    return record!(
                        "error",
                        error_value(
                            &current,
                            FailureKind::Runtime,
                            "accepted branch progress has no finished invocation",
                            0
                        )
                    );
                };
                runtime.attempt * BRANCH_INVOCATIONS_PER_ATTEMPT + finished
            } else {
                attempt
            };
            let _ = context.set("current_node", json!(current.clone()));
            let outgoing_edges = outgoing_routing_edges(flow, &current).unwrap_or_default();
            let mut request_context = context.snapshot();
            mark_unavailable_routes(&mut request_context, flow, &outgoing_edges, &visits);
            let request = NodeExecutionRequest {
                node_id: current.clone(),
                stage_index: runtime.stage_index,
                attempt,
                context: request_context,
                prompt: crate::flow_runtime::node_prompt(&node),
                node: node.clone(),
                node_attrs: crate::flow_runtime::node_attrs_for_handler(&current, &node),
                flow: flow.clone(),
                outgoing_edges,
                run_paths: runtime.run_paths.clone(),
                run_workdir: runtime.run_workdir.clone(),
                project_path: runtime.project_path.clone(),
                run_id: runtime.run_id.clone(),
                agent_settings: runtime.agent_settings.clone(),
            };
            let _ = self.emit(
                runtime,
                parallel_branch_node_started_event(
                    &runtime.run_id,
                    &runtime.node_id,
                    entry,
                    index,
                    &current,
                    runtime.stage_index,
                    event_attempt,
                ),
            );
            // An invocation accepted before an interruption is never run
            // again; its context updates are already in the saved context.
            let mut interrupted = Arc::new(AtomicBool::new(false));
            let (raw, already_applied) = match accepted.take() {
                Some(outcome) => (outcome, true),
                None => {
                    if let Err(error) = save_progress!(Some(current.clone()), None) {
                        return record!(
                            "error",
                            error_value(&current, FailureKind::Runtime, &error, 0)
                        );
                    }
                    let mut node_runtime = HandlerRuntime::from_request(request);
                    node_runtime.cancel = Some(cancel.clone());
                    interrupted = node_runtime.interrupted.clone();
                    let raw = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        self.execute_runtime(node_runtime)
                    })) {
                        Ok(Ok(outcome)) => outcome,
                        Ok(Err(error)) => outcome_from_node_error(error),
                        Err(payload) => outcome_from_node_error(RuntimeNodeError::terminal(
                            panic_payload_message(payload),
                        )),
                    };
                    invocations += 1;
                    (raw, false)
                }
            };
            let _ = self.emit(
                runtime,
                parallel_branch_node_completed_event(
                    &runtime.run_id,
                    &runtime.node_id,
                    entry,
                    index,
                    &current,
                    runtime.stage_index,
                    event_attempt,
                    raw.status.to_string(),
                ),
            );
            let outcome = if already_applied {
                raw
            } else {
                match crate::context::apply_outcome_context_updates(
                    &current,
                    &node,
                    &mut context,
                    &raw,
                ) {
                    Ok(outcome) => outcome,
                    Err(error) => {
                        outcome_from_node_error(RuntimeNodeError::terminal(error.to_string()))
                    }
                }
            };
            if outcome.is_error() {
                // An invocation the fork's or the user's cancellation actually
                // interrupted is canceled, with the interruption as evidence.
                // Any other error, of any kind, is the branch's own and keeps
                // its kind, reason and precedence.
                let kind = outcome.error_kind().unwrap_or(FailureKind::Runtime);
                if interrupted.load(Ordering::SeqCst) {
                    return record!(
                        "canceled",
                        json!({
                            "canceled_at": current,
                            "interruption": stage_failure_reason(&outcome),
                        })
                    );
                }
                // A stop ends the branch's retries, not its own error: the
                // error stays a recorded error rather than a cancellation.
                let retries_so_far = retries.get(&current).copied().unwrap_or(0);
                let policy = retry_policy_for_outcome(flow, &current, &outcome);
                if should_retry_attempt(&outcome, retries_so_far, &policy)
                    && !cancel.load(Ordering::SeqCst)
                    && !run_cancel_requested(runtime)
                {
                    retries.insert(current.clone(), retries_so_far + 1);
                    if let Err(error) = save_progress!(None, None) {
                        return record!(
                            "error",
                            error_value(&current, FailureKind::Runtime, &error, 0)
                        );
                    }
                    continue;
                }
                return record!(
                    "error",
                    error_value(
                        &current,
                        kind,
                        &stage_failure_reason(&outcome),
                        retries_so_far + 1
                    ),
                );
            }
            if !already_applied {
                // The accepted result is durable before its transition.
                let stored = Outcome {
                    context_updates: ContextMap::new(),
                    raw_response_text: String::new(),
                    ..outcome.clone()
                };
                if let Err(error) = save_progress!(Some(current.clone()), Some(stored)) {
                    return record!(
                        "error",
                        error_value(&current, FailureKind::Runtime, &error, 0)
                    );
                }
            }
            retries.remove(&current);
            steps += 1;
            let transition = match select_transition(flow, &current, &outcome, &visits) {
                Ok(transition) => transition,
                Err(reason) => {
                    return record!(
                        "error",
                        error_value(&current, FailureKind::Routing, &reason, 1)
                    )
                }
            };
            for key in route_clears_context(flow, &transition) {
                context.remove(key);
            }
            record_transition(
                transition,
                &outcome.notes,
                &mut current,
                &mut visits,
                &mut trace,
                &mut decisions,
                &mut last,
            );
            if let Err(error) = save_progress!(None, None) {
                return record!(
                    "error",
                    error_value(&current, FailureKind::Runtime, &error, 0)
                );
            }
        }
    }

    /// A join is a structural barrier: the fork already settled every
    /// branch, so it continues with `next`.
    pub(super) fn execute_fan_in(
        &self,
        runtime: HandlerRuntime,
    ) -> std::result::Result<Outcome, RuntimeNodeError> {
        let results = runtime
            .context
            .get("parallel.results")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let completed = results
            .iter()
            .filter(|record| record_status(record) == "completed")
            .count();
        Ok(Outcome {
            notes: format!(
                "{completed} of {} branches completed; see parallel.results",
                results.len()
            ),
            ..Outcome::completed(attractor_core::NEXT_DECISION)
        })
    }
}

/// Removes the runtime's session handles from each branch payload, which
/// agents can read, and returns the parent's sessions with every entry a
/// branch started or continued, or `None` when no branch changed one.
// ponytail: branches updating the same session race; last completed wins.
fn take_branch_sessions(parent: &ContextMap, results: &mut [Value]) -> Option<Value> {
    let key = crate::context::RUNTIME_SESSIONS_KEY;
    let before = parent.get(key).cloned().unwrap_or_else(|| json!({}));
    let mut merged = before.clone();
    for result in results.iter_mut() {
        let Some(branch) = result
            .get_mut("context")
            .and_then(Value::as_object_mut)
            .and_then(|context| context.remove(key))
        else {
            continue;
        };
        for (section, entries) in branch.as_object().into_iter().flatten() {
            for (name, handle) in entries.as_object().into_iter().flatten() {
                if before.get(section).and_then(|s| s.get(name)) != Some(handle) {
                    merged[section][name] = handle.clone();
                }
            }
        }
    }
    (merged != before).then_some(merged)
}

const BRANCH_INVOCATIONS_PER_ATTEMPT: u64 = 1_000_000;

/// An unsettled branch's position, saved in its fork's execution directory
/// before and after every invocation and transition.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct BranchProgress {
    context: ContextMap,
    current: String,
    visits: BTreeMap<String, u64>,
    retries: BTreeMap<String, u64>,
    trace: Vec<String>,
    decisions: Vec<Value>,
    steps: u64,
    /// Invocations this branch finished, retries included; numbers the
    /// next invocation's execution identity.
    #[serde(default)]
    invocations: u64,
    last: Option<(String, String, String)>,
    /// The node whose invocation began and has not been accepted yet.
    #[serde(default)]
    started: Option<String>,
    /// That node's accepted result, saved before its transition.
    #[serde(default)]
    accepted: Option<Outcome>,
}

fn branch_progress_path(dir: &Path, index: usize) -> PathBuf {
    dir.join(format!("{index}.progress.json"))
}

fn read_branch_progress(path: &Path) -> Option<BranchProgress> {
    serde_json::from_str(&fs::read_to_string(path).ok()?).ok()
}

fn write_branch_progress(
    path: &Path,
    progress: &BranchProgress,
) -> std::result::Result<(), String> {
    spark_storage::write_json_atomic(path, progress, spark_storage::JsonWriteOptions::default())
        .map_err(|error| format!("could not save branch progress: {error}"))
}

/// Publishes through a rename from a fixed temp path: a crash leaves no record
/// or the whole one.
// ponytail: not `spark_storage::write_json_atomic`, whose temp name is random; the
// crash-recovery contracts hold publication at the boundary with a FIFO here.
fn write_branch_record(dir: &Path, index: usize, record: &Value) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    let path = dir.join(format!("{index}.json"));
    let temp = path.with_extension("json.tmp");
    fs::write(&temp, serde_json::to_vec_pretty(record).unwrap_or_default())?;
    fs::rename(&temp, path)
}

/// Settles the branches of a run with no executor left: each branch that had
/// started and has no record gets one from its saved progress. Any
/// failure is returned, so the caller publishes nothing and can redo this.
pub(crate) fn cancel_unsettled_branches(paths: &RunRootPaths) -> std::io::Result<()> {
    let store = crate::RunStore::for_runs_root(paths.runs_root.clone());
    let children = |dir: PathBuf| -> std::io::Result<Vec<PathBuf>> {
        match fs::read_dir(dir) {
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                Ok(Vec::new())
            }
            entries => entries?
                .map(|entry| entry.map(|entry| entry.path()))
                .collect(),
        }
    };
    for node in children(paths.logs_dir())? {
        for execution in children(node.join("executions"))? {
            let dir = execution.join("branches");
            for path in children(dir.clone())? {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                let Some(index) = name
                    .strip_suffix(".progress.json")
                    .and_then(|index| index.parse::<usize>().ok())
                else {
                    continue;
                };
                if dir.join(format!("{index}.json")).exists() {
                    continue;
                }
                let mut progress: BranchProgress =
                    serde_json::from_str(&fs::read_to_string(&path)?).map_err(|error| {
                        std::io::Error::other(format!("{}: {error}", path.display()))
                    })?;
                let flow = store
                    .read_graph_source(paths)
                    .map_err(|error| std::io::Error::other(error.to_string()))?
                    .ok_or_else(|| {
                        std::io::Error::other("the run's flow definition is unavailable")
                    })?;
                let fork = node.file_name().unwrap_or_default().to_string_lossy();
                let Some(NodeConfig::Parallel { join, .. }) = flow
                    .nodes
                    .get(fork.as_ref())
                    .and_then(|node| node.config.as_ref())
                else {
                    return Err(std::io::Error::other(format!(
                        "{fork} is not a fork of the run's flow"
                    )));
                };
                let entry = progress.trace.first().cloned().unwrap_or_default();
                // An accepted result decided the branch's next step, as it would
                // have live: a route it cannot take is its own routing error.
                let mut routing_failure = None;
                if let Some(outcome) = progress.accepted.take() {
                    match select_transition(&flow, &progress.current, &outcome, &progress.visits) {
                        Ok(transition) => {
                            for key in route_clears_context(&flow, &transition) {
                                progress.context.remove(key);
                            }
                            record_transition(
                                transition,
                                &outcome.notes,
                                &mut progress.current,
                                &mut progress.visits,
                                &mut progress.trace,
                                &mut progress.decisions,
                                &mut progress.last,
                            );
                        }
                        Err(reason) => routing_failure = Some(reason),
                    }
                }
                // A branch that reached its join or an exit has ended, whatever
                // came after. A child that failed on its own stays this branch's
                // error. Only the run as a whole is canceled.
                let boundary = branch_boundary(
                    &flow,
                    &progress.current,
                    join,
                    &progress.last,
                    &entry,
                    index,
                );
                let (status, extra) = match (routing_failure, boundary) {
                    (Some(reason), _) => (
                        "error",
                        error_value(&progress.current, FailureKind::Routing, &reason, 1),
                    ),
                    (None, Some(boundary)) => boundary,
                    (None, None) => {
                        match crate::manager_loop::recorded_child_failure(paths, &progress.current)
                            .map_err(|error| std::io::Error::other(error.to_string()))?
                        {
                            Some((kind, reason)) => {
                                let attempts = progress
                                    .retries
                                    .get(&progress.current)
                                    .copied()
                                    .unwrap_or(0)
                                    + 1;
                                (
                                    "error",
                                    error_value(&progress.current, kind, &reason, attempts),
                                )
                            }
                            None => ("canceled", json!({"canceled_at": progress.current})),
                        }
                    }
                };
                let mut record = json!({
                    "id": entry,
                    "index": index,
                    "status": status,
                    "started": true,
                    "context": progress.context,
                    "route_trace": progress.trace,
                    "decisions": progress.decisions,
                    "visits": progress.visits,
                    "notes": progress.last.as_ref().map(|(_, _, notes)| notes.clone()).unwrap_or_default(),
                });
                if let (Some(fields), Value::Object(extra)) = (record.as_object_mut(), extra) {
                    fields.extend(extra);
                }
                write_branch_record(&dir, index, &record)?;
            }
        }
    }
    Ok(())
}

/// The branch node of the fork at `fork_id` (stage/attempt) whose invocation
/// was interrupted before it was accepted and whose `recovery_policy` is
/// `pause`: resuming would rerun it, so recovery needs an explicit decision,
/// as for a root node.
pub fn fork_branch_requiring_recovery_decision(
    paths: &RunRootPaths,
    flow: &FlowDefinition,
    fork_id: &str,
    stage_index: u64,
    attempt: u64,
) -> Option<String> {
    let Some(NodeConfig::Parallel { branches, .. }) = flow.nodes.get(fork_id)?.config.as_ref()
    else {
        return None;
    };
    let dir = paths
        .logs_dir()
        .join(fork_id)
        .join("executions")
        .join(format!("{stage_index}-{attempt}"))
        .join("branches");
    (0..branches.len()).find_map(|index| {
        if dir.join(format!("{index}.json")).exists() {
            return None;
        }
        let progress = read_branch_progress(&branch_progress_path(&dir, index))?;
        let node = progress.started.filter(|_| progress.accepted.is_none())?;
        flow.nodes
            .get(&node)?
            .runtime
            .as_ref()
            .is_some_and(|runtime| runtime.recovery_policy == attractor_core::RecoveryPolicy::Pause)
            .then_some(node)
    })
}

/// Whether the user asked to cancel the run this branch belongs to.
fn run_cancel_requested(runtime: &HandlerRuntime) -> bool {
    runtime
        .run_paths
        .as_ref()
        .is_some_and(run_record_cancel_requested)
}

fn record_status(record: &Value) -> &str {
    record
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// An execution error a tolerant fork keeps.
fn record_tolerated(record: &Value, tolerate: bool) -> bool {
    tolerate && record["error"]["tolerable"].as_bool() == Some(true)
}

/// A settled branch that stops the fork launching more work.
fn record_stops_fork(record: &Value, tolerate: bool) -> bool {
    match record_status(record) {
        "terminal_result" => true,
        "error" => !record_tolerated(record, tolerate),
        _ => false,
    }
}

/// Moves a branch along a selected transition.
fn record_transition(
    transition: crate::routing::Transition,
    notes: &str,
    current: &mut String,
    visits: &mut BTreeMap<String, u64>,
    trace: &mut Vec<String>,
    decisions: &mut Vec<Value>,
    last: &mut Option<(String, String, String)>,
) {
    decisions.push(json!({
        "node": current,
        "decision": transition.decision,
        "target": transition.target,
    }));
    *last = Some((
        current.clone(),
        transition.decision.clone(),
        notes.to_string(),
    ));
    *visits.entry(transition.target.clone()).or_default() += 1;
    trace.push(transition.target.clone());
    *current = transition.target;
}

/// How a branch standing at `current` has ended, if it has: at its join, or at
/// an exit. Decided by where it stands alone, so a stop cannot change it, and
/// settling a branch from its saved progress reaches the same answer.
fn branch_boundary(
    flow: &FlowDefinition,
    current: &str,
    join: &str,
    last: &Option<(String, String, String)>,
    entry: &str,
    index: usize,
) -> Option<(&'static str, Value)> {
    if current == join {
        return Some(("completed", json!({})));
    }
    if !is_exit_node(flow, current) {
        return None;
    }
    // Validation forbids success exits in branches; a branch can never end its
    // owner successfully before the join.
    let error = |reason: &str| {
        Some((
            "error",
            error_value(current, FailureKind::Routing, reason, 0),
        ))
    };
    let Some(result) = flow.exit_result(current).cloned() else {
        return error("exit declares no result");
    };
    if result.outcome == attractor_core::ExitOutcome::Success {
        return error(&format!(
            "branch reached success exit {current} before its join"
        ));
    }
    let (node, decision, notes) = last.clone().unwrap_or_default();
    let terminal = BranchTerminal {
        exit_id: current.to_string(),
        result,
        branch: entry.to_string(),
        branch_index: index,
        node,
        decision,
        notes,
    };
    Some(("terminal_result", json!({ "terminal": terminal })))
}

fn error_value(node: &str, kind: FailureKind, reason: &str, attempts: u64) -> Value {
    json!({
        "error": {
            "node": node,
            "kind": kind,
            "tolerable": kind.is_tolerable(),
            "reason": reason,
            "attempts": attempts,
        }
    })
}

fn branch_error_record(
    entry: &str,
    index: usize,
    node: &str,
    kind: FailureKind,
    reason: &str,
    attempts: u64,
) -> Value {
    let mut record = json!({
        "id": entry,
        "index": index,
        "status": "error",
        "started": true,
        "context": {},
    });
    record["error"] = error_value(node, kind, reason, attempts)["error"].clone();
    record
}

fn object_string(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(|value| match value {
            Value::String(text) => Some(text.clone()),
            Value::Number(number) => Some(number.to_string()),
            Value::Bool(value) => Some(value.to_string()),
            _ => None,
        })
        .unwrap_or_default()
}
