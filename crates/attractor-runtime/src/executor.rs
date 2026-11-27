use std::collections::{BTreeMap, BTreeSet};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use attractor_core::{
    AttractorContext, CheckpointState, ContextMap, DotAttribute, FailureKind, FlowDefinition,
    FlowNode, LaunchContext, Outcome, OutcomeStatus, RoutingEdge, RunManifest, RunRecord,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::artifacts::NodeArtifacts;
use crate::context::{
    apply_outcome_context_updates, checkpoint_from_context, clear_runtime_retry_context,
    initialize_runtime_context, seed_builtin_context, set_runtime_retry_context, CURRENT_NODE_KEY,
};
use crate::error::{Result, RuntimeStorageError};
use crate::events::{
    checkpoint_saved_event, cleanup_error_event, pipeline_completed_event_with_reasons,
    pipeline_failed_event, pipeline_paused_event, pipeline_started_event, runtime_status_event,
    stage_completed_event_with_notes, stage_failed_event, stage_retrying_event,
    stage_started_event, stage_transition_event,
};
use crate::records::{mark_record_canceled, mark_record_paused, write_run_record};
use crate::results::{canceled_run_result, failed_run_result, result_summary_request};
use crate::retry::{retry_policy_for_outcome, should_retry_attempt};
use crate::routing::{
    is_exit_node, mark_unavailable_routes, max_visits, outgoing_routing_edges, resolve_start_node,
    select_transition, stage_failure_reason, VISIT_LIMIT_REACHED,
};
use crate::store::{CreateRunRequest, RunStore};
use crate::terminal::{exit_terminal_outcome, TerminalWorkflowOutcome};

#[derive(Debug, Clone)]
pub struct ExecuteRunRequest {
    pub store: RunStore,
    pub record: RunRecord,
    pub flow: FlowDefinition,
    pub flow_definition_json: Option<String>,
    pub launch_context: LaunchContext,
    pub runtime_context: ContextMap,
    pub max_steps: Option<usize>,
    pub start: ExecutionStart,
}

#[derive(Debug, Clone, Default)]
pub enum ExecutionStart {
    #[default]
    Fresh,
    /// The run root was already created via [`prepare_fresh_run`]; execute from
    /// the start node exactly as `Fresh` would, without re-creating the run.
    Prepared { paths: crate::paths::RunRootPaths },
    Resume {
        paths: crate::paths::RunRootPaths,
        checkpoint: CheckpointState,
    },
    FromCheckpoint {
        start_node: String,
        checkpoint: CheckpointState,
        /// The run manifest (`artifacts/flow/files.json`) of the new run.
        flow_files: Option<attractor_dsl::FlowManifest>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct NodeExecutionRequest {
    pub node_id: String,
    pub stage_index: u64,
    /// Retry attempt for this visit, starting at zero. Together with
    /// `run_id`, `node_id`, and `stage_index` this identifies one execution.
    pub attempt: u64,
    pub context: ContextMap,
    pub prompt: String,
    pub node: FlowNode,
    pub node_attrs: BTreeMap<String, DotAttribute>,
    pub flow: FlowDefinition,
    pub outgoing_edges: Vec<RoutingEdge>,
    pub run_paths: Option<crate::paths::RunRootPaths>,
    pub run_workdir: PathBuf,
    pub run_id: String,
    /// What each agent node of the run executes with, resolved at launch.
    pub agent_settings: BTreeMap<String, attractor_core::AgentSettings>,
}

pub trait NodeExecutor {
    fn execute(
        &mut self,
        request: NodeExecutionRequest,
    ) -> std::result::Result<Outcome, RuntimeNodeError>;

    /// End this execution, releasing any resources before the caller returns.
    fn finalize(&mut self) {}

    fn take_cleanup_error(&mut self) -> Option<String> {
        None
    }
}

impl<F> NodeExecutor for F
where
    F: FnMut(NodeExecutionRequest) -> std::result::Result<Outcome, RuntimeNodeError>,
{
    fn execute(
        &mut self,
        request: NodeExecutionRequest,
    ) -> std::result::Result<Outcome, RuntimeNodeError> {
        self(request)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeNodeError {
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retryable: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_kind: Option<FailureKind>,
}

impl RuntimeNodeError {
    pub fn runtime(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            retryable: Some(true),
            failure_kind: Some(FailureKind::Runtime),
        }
    }

    pub fn terminal(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            retryable: Some(false),
            failure_kind: Some(FailureKind::Runtime),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PipelineExecutionResult {
    pub status: String,
    pub current_node: String,
    #[serde(default)]
    pub completed_nodes: Vec<String>,
    #[serde(default)]
    pub context: ContextMap,
    #[serde(default)]
    pub node_outcomes: BTreeMap<String, Outcome>,
    #[serde(default)]
    pub route_trace: Vec<String>,
    #[serde(default)]
    pub failure_reason: String,
    /// The failed run's error class.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_kind: Option<FailureKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome_reason_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome_reason_message: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutionControlAction {
    Pause,
    Cancel,
}

pub struct PipelineExecutor<E> {
    node_executor: E,
    control: Option<Box<dyn FnMut() -> Option<ExecutionControlAction> + Send>>,
}

impl<E> PipelineExecutor<E>
where
    E: NodeExecutor,
{
    pub fn new(node_executor: E) -> Self {
        Self {
            node_executor,
            control: None,
        }
    }

    pub fn with_control(
        node_executor: E,
        control: impl FnMut() -> Option<ExecutionControlAction> + Send + 'static,
    ) -> Self {
        Self {
            node_executor,
            control: Some(Box::new(control)),
        }
    }

    pub fn execute(&mut self, mut request: ExecuteRunRequest) -> Result<PipelineExecutionResult> {
        let run_id = ensure_run_record_defaults(&mut request.record);
        let store = request.store.clone();
        let result = self.execute_inner(request);
        self.node_executor.finalize();
        if let Some(message) = self.node_executor.take_cleanup_error() {
            // Cleanup diagnostics must never replace the execution's outcome.
            let persisted = (|| -> Result<()> {
                store.update_run_record(&run_id, |record| {
                    record.cleanup_error = Some(message.clone());
                })?;
                if let Some(meta) = store.read_run_meta(&run_id)? {
                    store.append_event(&meta.paths, cleanup_error_event(&run_id, message))?;
                }
                Ok(())
            })();
            if let Err(error) = persisted {
                eprintln!("Could not persist cleanup error for {run_id}: {error}");
            }
        }
        result
    }

    fn execute_inner(&mut self, request: ExecuteRunRequest) -> Result<PipelineExecutionResult> {
        let ExecuteRunRequest {
            store,
            mut record,
            flow,
            flow_definition_json,
            launch_context,
            runtime_context,
            max_steps,
            start,
        } = request;
        let start_node = resolve_start_node(&flow)?;
        let run_id = ensure_run_record_defaults(&mut record);
        let mut context;
        let mut completed_nodes;
        let mut retry_counts;
        let mut visit_counts: BTreeMap<String, u64>;
        let mut node_outcomes = BTreeMap::<String, Outcome>::new();
        let mut status_transitions = BTreeMap::<String, Vec<String>>::new();
        let mut artifact_node_ids = BTreeSet::<String>::new();
        let mut route_trace;
        let mut current_node;

        let (paths, resumed) = match start {
            ExecutionStart::Fresh => {
                let runtime_context =
                    launch_fresh_run(&flow, &mut record, &launch_context, &runtime_context)?;
                let fresh =
                    build_fresh_run_state(&flow, &record, &launch_context, &runtime_context)?;
                context = fresh.context;
                completed_nodes = Vec::new();
                retry_counts = BTreeMap::new();
                visit_counts = fresh.checkpoint.visit_counts.clone();
                current_node = fresh.current_node;
                route_trace = vec![current_node.clone()];
                let paths = store.create_run(CreateRunRequest {
                    record: record.clone(),
                    checkpoint: Some(fresh.checkpoint),
                    manifest: Some(RunManifest {
                        goal: flow.goal.clone(),
                        graph_id: flow.id.clone(),
                        start_node: current_node.clone(),
                        started_at: record.started_at.clone(),
                        extra: BTreeMap::new(),
                    }),
                    flow_definition_json,
                    flow_files: None,
                })?;
                (paths, false)
            }
            ExecutionStart::Prepared { paths } => {
                // The run root was created by prepare_fresh_run with the same
                // fresh state this rebuilds; execution proceeds exactly like
                // Fresh from here (journal parity is contract-tested).
                paths.ensure_exists()?;
                let fresh =
                    build_fresh_run_state(&flow, &record, &launch_context, &runtime_context)?;
                context = fresh.context;
                completed_nodes = Vec::new();
                retry_counts = BTreeMap::new();
                visit_counts = fresh.checkpoint.visit_counts.clone();
                current_node = fresh.current_node;
                route_trace = vec![current_node.clone()];
                (paths, false)
            }
            ExecutionStart::Resume {
                paths,
                mut checkpoint,
            } => {
                paths.ensure_exists()?;
                // A resume means the previous executor is gone. Whatever it
                // left running stops here; a rerun needs a clean slate.
                crate::handlers::stop_orphaned_tools(&paths).map_err(|error| {
                    RuntimeStorageError::InvalidRuntimeGraph {
                        reason: format!("could not stop the previous executor's tools: {error}"),
                    }
                })?;
                if store
                    .read_run_record(&paths)?
                    .is_some_and(|record| record.status == "cancel_requested")
                {
                    crate::controls::RuntimeControls::new(store.clone())
                        .settle_orphaned_work(&paths, &run_id, "aborted_by_user")
                        .map_err(|error| RuntimeStorageError::InvalidRuntimeGraph {
                            reason: error.to_string(),
                        })?;
                }
                if let Some(request) =
                    crate::retry::saved_retry_request(&checkpoint.context)?.filter(|r| r.preparing)
                {
                    if request.target.run_id != run_id {
                        return Err(RuntimeStorageError::InvalidRuntimeGraph {
                            reason: "retry_request_target_mismatch".into(),
                        });
                    }
                    let controls = crate::controls::RuntimeControls::new(store.clone());
                    controls.apply_retry_request(&request).map_err(|e| {
                        RuntimeStorageError::InvalidRuntimeGraph {
                            reason: e.to_string(),
                        }
                    })?;
                    let bundle = store.read_run_meta(&run_id)?.expect("prepared run exists");
                    checkpoint = bundle.checkpoint.expect("prepared checkpoint exists");
                    record = bundle.record.expect("prepared record exists");
                }
                context = context_from_checkpoint(&flow, &checkpoint, &checkpoint.current_node)?;
                // Continuations resume a checkpoint written by a different
                // run, so the restored context still names the source run.
                // Identity keys must always describe the executing run — the
                // invariant child launches already enforce — or children
                // started after the resume are stamped with the source run's
                // id and group under it forever.
                seed_execution_record_context(&mut context, &record)?;
                completed_nodes = checkpoint
                    .completed_nodes
                    .iter()
                    .filter(|node_id| flow.nodes.contains_key(node_id.as_str()))
                    .cloned()
                    .collect();
                retry_counts = checkpoint
                    .retry_counts
                    .iter()
                    .filter(|(node_id, _)| flow.nodes.contains_key(node_id.as_str()))
                    .map(|(node_id, count)| (node_id.clone(), *count))
                    .collect();
                // The checkpoint already counts the visit to its current node.
                visit_counts = checkpoint.visit_counts.clone();
                current_node = if flow.nodes.contains_key(&checkpoint.current_node) {
                    checkpoint.current_node.clone()
                } else {
                    start_node.clone()
                };
                route_trace = vec![current_node.clone()];
                // Only a completion of this visit routes onward; an earlier
                // visit's completion leaves this one pending. A prepared retry
                // names this exact invocation and still needs execution/recovery.
                let completed = completed_visit(&context).filter(|completed| {
                    completed.node == current_node
                        && Some(completed.visit) == visit_counts.get(&current_node).copied()
                });
                if let Some(completed) = completed.filter(|_| {
                    !crate::retry::retry_authorizes_checkpoint(
                        &checkpoint.context,
                        &run_id,
                        &current_node,
                        completed_nodes.len() as u64,
                    )
                }) {
                    // Take the stored result's transition exactly as the
                    // uninterrupted visit would have, without executing the
                    // node again or counting the transition twice.
                    if let Advance::Finished(result) = self.advance(
                        &flow,
                        &completed.outcome,
                        &store,
                        &paths,
                        &run_id,
                        &mut record,
                        &mut current_node,
                        &completed_nodes,
                        &mut context,
                        &retry_counts,
                        &mut visit_counts,
                        &node_outcomes,
                        &mut route_trace,
                        0,
                    )? {
                        return Ok(result);
                    }
                }
                (paths, true)
            }
            ExecutionStart::FromCheckpoint {
                start_node,
                checkpoint,
                flow_files,
            } => {
                if !flow.nodes.contains_key(&start_node) {
                    return Err(RuntimeStorageError::InvalidRuntimeGraph {
                        reason: format!("Unknown runtime node: {start_node}"),
                    });
                }
                context = context_from_checkpoint(&flow, &checkpoint, &start_node)?;
                context.apply_updates(&runtime_context)?;
                seed_execution_record_context(&mut context, &record)?;
                completed_nodes = Vec::new();
                retry_counts = checkpoint.retry_counts.clone();
                // Continue keeps the source run's visits.
                visit_counts = checkpoint.visit_counts.clone();
                current_node = start_node.clone();
                record_visit(&mut visit_counts, &current_node);
                route_trace = vec![current_node.clone()];
                let initial_checkpoint = checkpoint_from_context(
                    &current_node,
                    completed_nodes.clone(),
                    &context,
                    retry_counts.clone(),
                    &visit_counts,
                );
                let paths = store.create_run(CreateRunRequest {
                    record: record.clone(),
                    checkpoint: Some(initial_checkpoint),
                    manifest: Some(RunManifest {
                        goal: flow.goal.clone(),
                        graph_id: flow.id.clone(),
                        start_node: current_node.clone(),
                        started_at: record.started_at.clone(),
                        extra: BTreeMap::new(),
                    }),
                    flow_definition_json,
                    flow_files,
                })?;
                (paths, false)
            }
        };
        store.append_event(
            &paths,
            pipeline_started_event(&run_id, &flow.id, &current_node, resumed),
        )?;
        // The lock was taken after this record was built, and terminal writes
        // persist this copy: it must not put a queued state back on disk.
        if let Some(disk) = store.read_run_record(&paths)? {
            record.execution_lock = disk.execution_lock;
        }
        if !resumed {
            save_checkpoint_event(
                &store,
                &paths,
                &run_id,
                &current_node,
                &completed_nodes,
                &context,
                &retry_counts,
                &visit_counts,
            )?;
        }

        let mut steps = 0usize;
        loop {
            context.set(CURRENT_NODE_KEY, json!(current_node.clone()))?;
            if let Some(action) = self.poll_control() {
                return match action {
                    ExecutionControlAction::Pause => finalize_paused(
                        &store,
                        &paths,
                        &run_id,
                        &mut record,
                        &current_node,
                        &completed_nodes,
                        &context,
                        &retry_counts,
                        &visit_counts,
                        &node_outcomes,
                        &route_trace,
                    ),
                    ExecutionControlAction::Cancel => finalize_canceled(
                        &store,
                        &paths,
                        &run_id,
                        &mut record,
                        &current_node,
                        &completed_nodes,
                        &context,
                        &retry_counts,
                        &visit_counts,
                        &node_outcomes,
                        &route_trace,
                        "aborted_by_user",
                    ),
                };
            }
            // Backstop: routing never selects an exhausted node, so this only
            // fires for an entry that skipped the visit-limit check, such as a
            // continue from an exhausted start node.
            let visit_count = visit_counts.get(&current_node).copied().unwrap_or(0);
            let visit_limit = max_visits(&flow, &current_node);
            if visit_count > visit_limit {
                let reason = format!(
                    "{VISIT_LIMIT_REACHED}: {current_node} entered {visit_count} times, over its {visit_limit} visits"
                );
                save_checkpoint_event(
                    &store,
                    &paths,
                    &run_id,
                    &current_node,
                    &completed_nodes,
                    &context,
                    &retry_counts,
                    &visit_counts,
                )?;
                return finalize_failed(
                    &store,
                    &paths,
                    &run_id,
                    &mut record,
                    &mut self.node_executor,
                    &flow,
                    &current_node,
                    &completed_nodes,
                    &context,
                    &retry_counts,
                    &visit_counts,
                    &node_outcomes,
                    &route_trace,
                    reason,
                    FailureKind::Routing,
                    artifact_node_ids.len(),
                );
            }

            if is_exit_node(&flow, &current_node) {
                write_stage_artifacts(
                    &store,
                    &paths,
                    &current_node,
                    completed_nodes.len() as u64,
                    0,
                    &Outcome::completed(""),
                    &mut status_transitions,
                    &mut artifact_node_ids,
                )?;
                let completed = completed_visit(&context);
                let origin = completed.as_ref().map(|visit| {
                    (
                        visit.node.as_str(),
                        visit.outcome.decision.as_str(),
                        visit.outcome.notes.as_str(),
                    )
                });
                let Some(terminal) = exit_terminal_outcome(&flow, &current_node, origin) else {
                    return Err(RuntimeStorageError::InvalidRuntimeGraph {
                        reason: format!("exit {current_node} declares no result"),
                    });
                };
                return finalize_completed(
                    &store,
                    &paths,
                    &run_id,
                    &mut record,
                    &mut self.node_executor,
                    &flow,
                    &current_node,
                    &completed_nodes,
                    &context,
                    &retry_counts,
                    &visit_counts,
                    &node_outcomes,
                    &route_trace,
                    terminal,
                    artifact_node_ids.len(),
                );
            }

            let node = flow.nodes.get(&current_node).ok_or_else(|| {
                RuntimeStorageError::InvalidRuntimeGraph {
                    reason: format!("Unknown runtime node: {current_node}"),
                }
            })?;
            if context.get("internal.run_id").is_none() {
                context.set("internal.run_id", json!(run_id.clone()))?;
            }
            if context.get("internal.run_workdir").is_none() {
                context.set(
                    "internal.run_workdir",
                    json!(record.working_directory.clone()),
                )?;
            }
            let stage_index = completed_nodes.len() as u64;
            let attempt = crate::retry::execution_attempt(
                &context.snapshot(),
                &current_node,
                retry_counts.get(&current_node).copied().unwrap_or(0),
            )?;
            let prompt = crate::flow_runtime::node_prompt(node);
            store.append_event(
                &paths,
                stage_started_event(&run_id, stage_index, &current_node),
            )?;
            let outgoing_edges = outgoing_routing_edges(&flow, &current_node)?;
            let mut request_context = context.snapshot();
            mark_unavailable_routes(&mut request_context, &flow, &outgoing_edges, &visit_counts);
            let run_workdir = context
                .get("internal.run_workdir")
                .and_then(|value| value.as_str())
                .filter(|value| !value.trim().is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(&record.working_directory));
            let node_attrs = crate::flow_runtime::node_attrs_for_handler(&current_node, node);
            let mut agent_settings = record.agent_settings.clone();
            if flow.nodes.values().any(|node| {
                matches!(
                    node.config.as_ref(),
                    Some(attractor_core::NodeConfig::Exit {
                        result_summary: true,
                        ..
                    })
                )
            }) {
                if let Some(settings) = record.run_settings.clone() {
                    agent_settings
                        .entry(RESULT_SUMMARY_NODE_ID.to_string())
                        .or_insert(settings);
                }
            }
            let execution_request = NodeExecutionRequest {
                node_id: current_node.clone(),
                stage_index,
                attempt,
                context: request_context,
                prompt: prompt.clone(),
                node: node.clone(),
                node_attrs: node_attrs.clone(),
                flow: flow.clone(),
                outgoing_edges,
                run_paths: Some(paths.clone()),
                run_workdir,
                run_id: run_id.clone(),
                agent_settings,
            };

            // A response is written before the checkpoint advances. On
            // recovery, consume that durable accepted response instead of
            // invoking the node a second time in this crash window.
            let durable = if resumed {
                durable_outcome(&store, &paths, &current_node, node, stage_index, attempt)
            } else {
                None
            };
            let raw_outcome = durable.unwrap_or_else(|| {
                match catch_unwind(AssertUnwindSafe(|| {
                    self.node_executor.execute(execution_request)
                })) {
                    Ok(result) => result.unwrap_or_else(outcome_from_node_error),
                    Err(payload) => outcome_from_node_error(RuntimeNodeError::runtime(
                        panic_payload_message(payload),
                    )),
                }
            });
            if let Some(cleanup_error) = self.node_executor.take_cleanup_error() {
                record.cleanup_error = Some(cleanup_error.clone());
                // Merge into the disk record: writing ours back could drop a control request.
                store.update_run_record(&run_id, |disk| {
                    disk.cleanup_error = Some(cleanup_error.clone());
                })?;
                store.append_event(&paths, cleanup_error_event(&run_id, cleanup_error))?;
            }
            // Cancel interrupts the running node; its failure is the cancel,
            // so finalize instead of recording or retrying it.
            if raw_outcome.is_error()
                && matches!(self.poll_control(), Some(ExecutionControlAction::Cancel))
            {
                return finalize_canceled(
                    &store,
                    &paths,
                    &run_id,
                    &mut record,
                    &current_node,
                    &completed_nodes,
                    &context,
                    &retry_counts,
                    &visit_counts,
                    &node_outcomes,
                    &route_trace,
                    "aborted_by_user",
                );
            }
            let outcome =
                apply_outcome_context_updates(&current_node, node, &mut context, &raw_outcome)?;
            node_outcomes.insert(current_node.clone(), outcome.clone());
            write_stage_artifacts(
                &store,
                &paths,
                &current_node,
                stage_index,
                attempt,
                &outcome,
                &mut status_transitions,
                &mut artifact_node_ids,
            )?;

            if outcome.is_error() {
                let policy = retry_policy_for_outcome(&flow, &current_node, &outcome);
                let retries_so_far = retry_counts.get(&current_node).copied().unwrap_or(0);
                let reason = stage_failure_reason(&outcome);
                if should_retry_attempt(&outcome, retries_so_far, &policy) {
                    let next_attempt = retries_so_far.saturating_add(1);
                    retry_counts.insert(current_node.clone(), next_attempt);
                    set_runtime_retry_context(
                        &mut context,
                        &current_node,
                        next_attempt,
                        policy.max_attempts,
                        &reason,
                    )?;
                    store.append_event(
                        &paths,
                        stage_failed_event(
                            &run_id,
                            stage_index,
                            &current_node,
                            reason,
                            true,
                            Some(next_attempt),
                        ),
                    )?;
                    let delay_ms = policy.backoff.delay_for_attempt(next_attempt);
                    store.append_event(
                        &paths,
                        stage_retrying_event(
                            &run_id,
                            stage_index,
                            &current_node,
                            next_attempt,
                            delay_ms,
                        ),
                    )?;
                    save_checkpoint_event(
                        &store,
                        &paths,
                        &run_id,
                        &current_node,
                        &completed_nodes,
                        &context,
                        &retry_counts,
                        &visit_counts,
                    )?;
                    let delay = if delay_ms.is_finite() && delay_ms > 0.0 {
                        Duration::from_secs_f64(delay_ms / 1000.0)
                    } else {
                        Duration::ZERO
                    };
                    sleep_retry_backoff(delay, || self.poll_control().is_some());
                    continue;
                }
                // An execution error never becomes a decision: exhausted or
                // nonretryable, it fails the run with its evidence.
                clear_runtime_retry_context(&mut context)?;
                store.append_event(
                    &paths,
                    stage_failed_event(
                        &run_id,
                        stage_index,
                        &current_node,
                        reason.clone(),
                        false,
                        None,
                    ),
                )?;
                return finalize_failed_unless_canceled(
                    true,
                    &store,
                    &paths,
                    &run_id,
                    &mut record,
                    &mut self.node_executor,
                    &flow,
                    &current_node,
                    &completed_nodes,
                    &context,
                    &retry_counts,
                    &visit_counts,
                    &node_outcomes,
                    &route_trace,
                    reason,
                    outcome.error_kind().unwrap_or(FailureKind::Runtime),
                    artifact_node_ids.len(),
                );
            }

            clear_runtime_retry_context(&mut context)?;
            retry_counts.remove(&current_node);
            store.append_event(
                &paths,
                stage_completed_event_with_notes(
                    &run_id,
                    stage_index,
                    &current_node,
                    &outcome.decision,
                    Some(outcome.notes.as_str()),
                ),
            )?;
            completed_nodes.push(current_node.clone());
            context.set(
                COMPLETED_VISIT_KEY,
                json!(CompletedVisit {
                    node: current_node.clone(),
                    visit: visit_counts.get(&current_node).copied().unwrap_or(0),
                    outcome: Outcome {
                        context_updates: ContextMap::new(),
                        raw_response_text: String::new(),
                        ..outcome.clone()
                    },
                }),
            )?;
            refresh_record_usage(&store, &paths, &mut record);
            // Fold usage into the record on disk without clobbering it: the
            // persisted record doubles as the control channel (cancel/pause
            // requests land in its status), so only the usage fields merge.
            store.update_run_record(&run_id, |disk_record| {
                disk_record.token_usage = record.token_usage;
                disk_record.token_usage_breakdown = record.token_usage_breakdown.clone();
                disk_record.estimated_model_cost = record.estimated_model_cost.clone();
            })?;

            if let Some(action) = self.poll_control() {
                return match action {
                    ExecutionControlAction::Pause => finalize_paused(
                        &store,
                        &paths,
                        &run_id,
                        &mut record,
                        &current_node,
                        &completed_nodes,
                        &context,
                        &retry_counts,
                        &visit_counts,
                        &node_outcomes,
                        &route_trace,
                    ),
                    ExecutionControlAction::Cancel => finalize_canceled(
                        &store,
                        &paths,
                        &run_id,
                        &mut record,
                        &current_node,
                        &completed_nodes,
                        &context,
                        &retry_counts,
                        &visit_counts,
                        &node_outcomes,
                        &route_trace,
                        "aborted_by_user",
                    ),
                };
            }

            match self.advance(
                &flow,
                &outcome,
                &store,
                &paths,
                &run_id,
                &mut record,
                &mut current_node,
                &completed_nodes,
                &mut context,
                &retry_counts,
                &mut visit_counts,
                &node_outcomes,
                &mut route_trace,
                artifact_node_ids.len(),
            )? {
                Advance::Finished(result) => return Ok(result),
                Advance::Moved => {}
            }

            steps += 1;
            if max_steps.is_some_and(|max_steps| steps >= max_steps) {
                return finalize_paused(
                    &store,
                    &paths,
                    &run_id,
                    &mut record,
                    &current_node,
                    &completed_nodes,
                    &context,
                    &retry_counts,
                    &visit_counts,
                    &node_outcomes,
                    &route_trace,
                );
            }
        }
    }

    /// Takes the transition a completed invocation selected, or ends the
    /// run: a branch failure exit finalizes the owner with that exit's
    /// result, and an undeclared decision or exhausted target fails it.
    #[allow(clippy::too_many_arguments)]
    fn advance(
        &mut self,
        flow: &FlowDefinition,
        outcome: &Outcome,
        store: &RunStore,
        paths: &crate::paths::RunRootPaths,
        run_id: &str,
        record: &mut RunRecord,
        current_node: &mut String,
        completed_nodes: &[String],
        context: &mut AttractorContext,
        retry_counts: &BTreeMap<String, u64>,
        visit_counts: &mut BTreeMap<String, u64>,
        node_outcomes: &BTreeMap<String, Outcome>,
        route_trace: &mut Vec<String>,
        artifact_count: usize,
    ) -> Result<Advance> {
        if let Some(terminal) = outcome.terminal.as_ref() {
            route_trace.push(terminal.exit_id.clone());
            *current_node = terminal.exit_id.clone();
            context.set(CURRENT_NODE_KEY, json!(current_node.clone()))?;
            let mut outcome = exit_terminal_outcome(
                flow,
                &terminal.exit_id,
                Some((&terminal.node, &terminal.decision, &terminal.notes)),
            )
            .ok_or_else(|| RuntimeStorageError::InvalidRuntimeGraph {
                reason: format!("exit {} declares no result", terminal.exit_id),
            })?;
            outcome.outcome_reason_message = outcome.outcome_reason_message.map(|message| {
                format!(
                    "branch {} (index {}): {message}",
                    terminal.branch, terminal.branch_index
                )
            });
            return finalize_completed(
                store,
                paths,
                run_id,
                record,
                &mut self.node_executor,
                flow,
                current_node,
                completed_nodes,
                context,
                retry_counts,
                visit_counts,
                node_outcomes,
                route_trace,
                outcome,
                artifact_count,
            )
            .map(Advance::Finished);
        }
        let transition = match select_transition(flow, current_node, outcome, visit_counts) {
            Ok(transition) => transition,
            Err(reason) => {
                return finalize_failed_unless_canceled(
                    true,
                    store,
                    paths,
                    run_id,
                    record,
                    &mut self.node_executor,
                    flow,
                    current_node,
                    completed_nodes,
                    context,
                    retry_counts,
                    visit_counts,
                    node_outcomes,
                    route_trace,
                    reason,
                    FailureKind::Routing,
                    artifact_count,
                )
                .map(Advance::Finished);
            }
        };
        *current_node = transition.target;
        context.set(CURRENT_NODE_KEY, json!(current_node.clone()))?;
        record_visit(visit_counts, current_node);
        route_trace.push(current_node.clone());
        store.append_event(
            paths,
            stage_transition_event(
                run_id,
                completed_nodes.len().saturating_sub(1) as u64,
                &transition.from,
                &transition.decision,
                current_node.as_str(),
                visit_counts
                    .get(current_node.as_str())
                    .copied()
                    .unwrap_or(0),
            ),
        )?;
        save_checkpoint_event(
            store,
            paths,
            run_id,
            current_node,
            completed_nodes,
            context,
            retry_counts,
            visit_counts,
        )?;
        Ok(Advance::Moved)
    }

    fn poll_control(&mut self) -> Option<ExecutionControlAction> {
        self.control.as_mut().and_then(|control| control())
    }
}

fn context_from_checkpoint(
    flow: &FlowDefinition,
    checkpoint: &CheckpointState,
    current_node: &str,
) -> Result<AttractorContext> {
    let mut values = checkpoint.context.clone();
    for (key, value) in crate::flow_runtime::flow_context_seed(flow) {
        values.insert(key, value);
    }
    let mut context = AttractorContext::from_map(values)?;
    for log in &checkpoint.logs {
        context.append_log(log.clone());
    }
    seed_builtin_context(&mut context, current_node)?;
    Ok(context)
}

struct FreshRunState {
    context: AttractorContext,
    checkpoint: CheckpointState,
    current_node: String,
}

/// A run the executor starts itself has no launcher above it: its record's
/// selection is the launch request, and its agent nodes resolve here, once.
/// Returns `runtime_context` with the launch request it resolved from.
fn launch_fresh_run(
    flow: &FlowDefinition,
    record: &mut RunRecord,
    launch_context: &LaunchContext,
    runtime_context: &ContextMap,
) -> Result<ContextMap> {
    use unified_llm_adapter::{
        RUNTIME_LAUNCH_MODEL_KEY, RUNTIME_LAUNCH_PROFILE_KEY, RUNTIME_LAUNCH_PROVIDER_KEY,
        RUNTIME_LAUNCH_REASONING_EFFORT_KEY,
    };
    let mut context = launch_context.values().clone();
    context.extend(runtime_context.clone());
    let mut runtime_context = runtime_context.clone();
    for (key, value) in [
        (RUNTIME_LAUNCH_MODEL_KEY, Some(record.model.as_str())),
        (
            RUNTIME_LAUNCH_PROVIDER_KEY,
            Some(record.llm_provider.as_str()),
        ),
        (RUNTIME_LAUNCH_PROFILE_KEY, record.llm_profile.as_deref()),
        (
            RUNTIME_LAUNCH_REASONING_EFFORT_KEY,
            record.reasoning_effort.as_deref(),
        ),
    ] {
        let given = context
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|value| !value.trim().is_empty());
        if let Some(value) = value.filter(|value| !given && !value.trim().is_empty()) {
            context.insert(key.to_string(), json!(value));
            runtime_context.insert(key.to_string(), json!(value));
        }
    }
    if !context
        .get("internal.run_workdir")
        .and_then(Value::as_str)
        .is_some_and(|value| !value.trim().is_empty())
    {
        if let Some(work_area) = [
            record.project_path.as_str(),
            record.working_directory.as_str(),
        ]
        .into_iter()
        .map(str::trim)
        .find(|path| !path.is_empty())
        {
            context.insert("internal.run_workdir".to_string(), json!(work_area));
        }
    }
    let (run, nodes) =
        crate::agent_settings::resolve_launch(flow, &BTreeMap::new(), &BTreeMap::new(), &context)
            .map_err(|reason| RuntimeStorageError::InvalidRuntimeGraph { reason })?;
    if record.model.trim().is_empty() {
        if let Some(model) = run.model.as_deref() {
            record.model = model.to_string();
        }
    }
    record.run_settings = Some(run);
    record.agent_settings = nodes;
    Ok(runtime_context)
}

fn build_fresh_run_state(
    flow: &FlowDefinition,
    record: &RunRecord,
    launch_context: &LaunchContext,
    runtime_context: &ContextMap,
) -> Result<FreshRunState> {
    let start_node = resolve_start_node(flow)?;
    let mut context = initialize_runtime_context(flow, &start_node, launch_context)?;
    context.apply_updates(runtime_context)?;
    seed_execution_record_context(&mut context, record)?;
    clear_runtime_retry_context(&mut context)?;
    let checkpoint = checkpoint_from_context(
        &start_node,
        Vec::<String>::new(),
        &context,
        BTreeMap::<String, u64>::new(),
        &BTreeMap::from([(start_node.clone(), 1)]),
    );
    Ok(FreshRunState {
        context,
        checkpoint,
        current_node: start_node,
    })
}

/// Creates the run root on disk exactly as an `ExecutionStart::Fresh` run
/// would (record, initial checkpoint, manifest, graph artifacts, initial
/// journal events), without executing any node. Pair with
/// `ExecutionStart::Prepared { paths }` to run the pipeline afterwards —
/// typically on a background thread after the launch response has been sent.
pub fn prepare_fresh_run(
    store: &RunStore,
    record: &RunRecord,
    flow: &FlowDefinition,
    flow_definition_json: Option<String>,
    flow_files: Option<attractor_dsl::FlowManifest>,
    launch_context: &LaunchContext,
    runtime_context: &ContextMap,
) -> Result<crate::paths::RunRootPaths> {
    let mut record = record.clone();
    ensure_run_record_defaults(&mut record);
    let fresh = build_fresh_run_state(flow, &record, launch_context, runtime_context)?;
    let manifest = RunManifest {
        goal: flow.goal.clone(),
        graph_id: flow.id.clone(),
        start_node: fresh.current_node.clone(),
        started_at: record.started_at.clone(),
        extra: BTreeMap::new(),
    };
    store.create_run(CreateRunRequest {
        record,
        checkpoint: Some(fresh.checkpoint),
        manifest: Some(manifest),
        flow_definition_json,
        flow_files,
    })
}

fn seed_execution_record_context(context: &mut AttractorContext, record: &RunRecord) -> Result<()> {
    let execution_mode = if record.execution_mode.trim().is_empty() {
        "native"
    } else {
        record.execution_mode.trim()
    };
    let profile_id = record
        .execution_profile_id
        .as_deref()
        .unwrap_or_default()
        .trim()
        .to_string();
    let container_image = record
        .execution_container_image
        .as_deref()
        .unwrap_or_default()
        .trim()
        .to_string();
    let capabilities = record
        .execution_profile_capabilities
        .clone()
        .unwrap_or_else(|| json!([]));
    for (key, value) in [
        ("execution_mode", json!(execution_mode)),
        ("execution_profile_id", json!(profile_id.clone())),
        ("execution_container_image", json!(container_image.clone())),
        ("execution_profile_capabilities", capabilities.clone()),
        ("_attractor.runtime.execution_mode", json!(execution_mode)),
        ("_attractor.runtime.execution_profile_id", json!(profile_id)),
        (
            "_attractor.runtime.execution_container_image",
            json!(container_image),
        ),
        (
            "_attractor.runtime.execution_profile_capabilities",
            capabilities,
        ),
        ("internal.run_id", json!(record.run_id.clone())),
        (
            "internal.root_run_id",
            json!(record
                .root_run_id
                .clone()
                .unwrap_or_else(|| record.run_id.clone())),
        ),
        (
            "internal.run_workdir",
            json!(record.working_directory.clone()),
        ),
    ] {
        context.set(key, value)?;
    }
    Ok(())
}

fn ensure_run_record_defaults(record: &mut RunRecord) -> String {
    if record.run_id.trim().is_empty() {
        record.run_id = format!(
            "run-{}",
            crate::events::utc_timestamp().replace([':', '.'], "-")
        );
    }
    if record.status.trim().is_empty() {
        record.status = "running".to_string();
    }
    if record.started_at.trim().is_empty() {
        record.started_at = crate::events::utc_timestamp();
    }
    if record.root_run_id.is_none() {
        record.root_run_id = Some(record.run_id.clone());
    }
    record.run_id.clone()
}

/// Refresh usage from independently owned execution activity.
fn refresh_record_usage(
    store: &RunStore,
    paths: &crate::paths::RunRootPaths,
    record: &mut RunRecord,
) {
    let Ok(executions) = store.list_node_executions(paths) else {
        return;
    };
    let mut usage = crate::usage::RunUsageAccumulator::new(&record.model);
    for execution in executions {
        if let Ok(Some(events)) = store.read_node_execution_events(
            paths,
            &execution.node_id,
            execution.stage_index,
            execution.attempt,
        ) {
            usage.apply_activity_events(&events);
        }
    }
    if let Some(breakdown) = usage.breakdown() {
        record.token_usage = Some(breakdown.totals.total_tokens);
        record.estimated_model_cost = crate::usage::estimate_model_cost(&breakdown);
        record.token_usage_breakdown = Some(breakdown.to_value());
    }
}

pub(crate) fn outcome_from_node_error(error: RuntimeNodeError) -> Outcome {
    Outcome::error(
        error.failure_kind.unwrap_or(FailureKind::Runtime),
        error.message,
        error.retryable,
    )
}

pub(crate) fn panic_payload_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        return format!("handler panic: {message}");
    }
    if let Some(message) = payload.downcast_ref::<String>() {
        return format!("handler panic: {message}");
    }
    "handler panic".to_string()
}

#[allow(clippy::too_many_arguments)]
fn write_stage_artifacts(
    store: &RunStore,
    paths: &crate::paths::RunRootPaths,
    node_id: &str,
    stage_index: u64,
    attempt: u64,
    outcome: &Outcome,
    status_transitions: &mut BTreeMap<String, Vec<String>>,
    artifact_node_ids: &mut BTreeSet<String>,
) -> Result<()> {
    artifact_node_ids.insert(node_id.to_string());
    let transitions = status_transitions.entry(node_id.to_string()).or_default();
    transitions.push(outcome.status.as_str().to_string());
    let mut status = json!({
        "status": outcome.status.as_str(),
        "decision": outcome.decision,
        "context_updates": outcome.context_updates,
        "notes": outcome.notes,
        "failure_reason": outcome.failure_reason,
        "status_transitions": transitions,
    });
    if let Some(failure_kind) = outcome.error_kind() {
        status["failure_kind"] = json!(failure_kind.as_str());
        status["tolerable"] = json!(failure_kind.is_tolerable());
    }
    if let Some(retryable) = outcome.retryable {
        status["retryable"] = json!(retryable);
    }
    if let Some(terminal) = outcome.terminal.as_ref() {
        status["terminal"] = json!(terminal);
    }
    store.write_node_artifacts(
        paths,
        node_id,
        stage_index,
        attempt,
        &NodeArtifacts {
            prompt: None,
            response: Some(format!("{}\n", response_text_for_outcome(outcome))),
            status: Some(status),
            under_logs: true,
        },
    )?;
    Ok(())
}

fn response_text_for_outcome(outcome: &Outcome) -> String {
    if !outcome.raw_response_text.is_empty() {
        return outcome.raw_response_text.clone();
    }
    if !outcome.notes.is_empty() {
        return outcome.notes.clone();
    }
    outcome.failure_reason.clone()
}

/// The accepted result a node execution recorded before the checkpoint
/// advanced, if it still satisfies the node's write contract.
pub fn durable_outcome(
    store: &RunStore,
    paths: &crate::paths::RunRootPaths,
    node_id: &str,
    node: &attractor_core::FlowNode,
    stage_index: u64,
    attempt: u64,
) -> Option<Outcome> {
    let root = store
        .node_execution_root(paths, node_id, stage_index, attempt)
        .ok()?;
    #[derive(serde::Deserialize)]
    struct DurableStatus {
        status: OutcomeStatus,
        #[serde(default)]
        decision: String,
        context_updates: attractor_core::ContextMap,
        notes: String,
        #[serde(default)]
        failure_reason: String,
        #[serde(default)]
        retryable: Option<bool>,
        #[serde(default)]
        failure_kind: Option<FailureKind>,
        #[serde(default)]
        terminal: Option<attractor_core::BranchTerminal>,
    }
    let status: DurableStatus =
        serde_json::from_str(&std::fs::read_to_string(root.join("status.json")).ok()?).ok()?;
    let outcome = Outcome {
        status: status.status,
        decision: status.decision,
        context_updates: status.context_updates,
        notes: status.notes,
        failure_reason: status.failure_reason,
        retryable: status.retryable,
        failure_kind: status.failure_kind,
        raw_response_text: std::fs::read_to_string(root.join("response.md")).ok()?,
        terminal: status.terminal,
    };
    crate::context::outcome_satisfies_context_contract_for_node(node_id, node, &outcome)
        .then_some(outcome)
}

/// Context key naming the last node visit that finished executing, so resume
/// can tell a completed checkpointed visit from a pending one.
const COMPLETED_VISIT_KEY: &str = "_attractor.runtime.completed_visit";

/// A finished visit and the result its transition is taken from.
#[derive(Serialize, Deserialize)]
struct CompletedVisit {
    node: String,
    visit: u64,
    outcome: Outcome,
}

fn completed_visit(context: &AttractorContext) -> Option<CompletedVisit> {
    context
        .get(COMPLETED_VISIT_KEY)
        .and_then(|value| serde_json::from_value::<CompletedVisit>(value.clone()).ok())
}

enum Advance {
    Moved,
    Finished(PipelineExecutionResult),
}

/// Counts one routing entry into `node_id`.
fn record_visit(visits: &mut BTreeMap<String, u64>, node_id: &str) {
    *visits.entry(node_id.to_string()).or_default() += 1;
}

#[allow(clippy::too_many_arguments)]
fn save_checkpoint_event(
    store: &RunStore,
    paths: &crate::paths::RunRootPaths,
    run_id: &str,
    current_node: &str,
    completed_nodes: &[String],
    context: &AttractorContext,
    retry_counts: &BTreeMap<String, u64>,
    visit_counts: &BTreeMap<String, u64>,
) -> Result<CheckpointState> {
    let checkpoint = checkpoint_from_context(
        current_node,
        completed_nodes.iter().cloned(),
        context,
        retry_counts
            .iter()
            .map(|(key, value)| (key.clone(), *value)),
        visit_counts,
    );
    store.save_checkpoint(paths, &checkpoint)?;
    store.append_event(
        paths,
        checkpoint_saved_event(run_id, current_node, completed_nodes.to_vec()),
    )?;
    Ok(checkpoint)
}

#[allow(clippy::too_many_arguments)]
const RESULT_SUMMARY_NODE_ID: &str = "result_summary";

/// Runs one synthetic agent execution whose working directory is the run's
/// artifact root, so the summarizer reads the recorded transcripts directly
/// instead of a separately maintained digest. Its prompt/response artifacts
/// land under logs/result_summary/ like any node's.
fn run_result_summary<E: NodeExecutor>(
    node_executor: &mut E,
    prompt: &str,
    flow: &FlowDefinition,
    context: &AttractorContext,
    paths: &crate::paths::RunRootPaths,
    record: &RunRecord,
    run_id: &str,
) -> std::result::Result<String, String> {
    let node = attractor_core::FlowNode {
        kind: attractor_core::NodeKind::AgentTask,
        label: "Result Summary".to_string(),
        config: Some(attractor_core::NodeConfig::AgentTask {
            prompt: prompt.to_string(),
        }),
        ..attractor_core::FlowNode::default()
    };
    let node_attrs = crate::flow_runtime::node_attrs_for_handler(RESULT_SUMMARY_NODE_ID, &node);
    // Agent backends resolve nodes from the flow graph, so the synthetic
    // summary node must exist in the flow this request carries.
    let mut summary_flow = flow.clone();
    summary_flow
        .nodes
        .insert(RESULT_SUMMARY_NODE_ID.to_string(), node.clone());
    let mut summary_context = context.snapshot();
    summary_context.insert(
        "internal.run_workdir".to_string(),
        json!(paths.root.to_string_lossy().to_string()),
    );
    let mut agent_settings = record.agent_settings.clone();
    if let Some(settings) = record.run_settings.clone() {
        agent_settings.insert(RESULT_SUMMARY_NODE_ID.to_string(), settings);
    }
    let request = NodeExecutionRequest {
        node_id: RESULT_SUMMARY_NODE_ID.to_string(),
        stage_index: 0,
        attempt: 0,
        context: summary_context,
        prompt: prompt.to_string(),
        node,
        node_attrs,
        flow: summary_flow,
        outgoing_edges: Vec::new(),
        run_paths: Some(paths.clone()),
        run_workdir: paths.root.clone(),
        run_id: run_id.to_string(),
        agent_settings,
    };
    let outcome = match catch_unwind(AssertUnwindSafe(|| node_executor.execute(request))) {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(error)) => return Err(error.message),
        Err(payload) => return Err(panic_payload_message(payload)),
    };
    if outcome.is_error() {
        return Err(if outcome.failure_reason.trim().is_empty() {
            format!("result summary agent returned {}", outcome.status.as_str())
        } else {
            outcome.failure_reason
        });
    }
    let text = response_text_for_outcome(&outcome).trim().to_string();
    if text.is_empty() {
        return Err("result summary agent returned an empty response".to_string());
    }
    Ok(text)
}

#[allow(clippy::too_many_arguments)]
fn finalize_completed<E: NodeExecutor>(
    store: &RunStore,
    paths: &crate::paths::RunRootPaths,
    run_id: &str,
    record: &mut RunRecord,
    node_executor: &mut E,
    flow: &FlowDefinition,
    current_node: &str,
    completed_nodes: &[String],
    context: &AttractorContext,
    retry_counts: &BTreeMap<String, u64>,
    visit_counts: &BTreeMap<String, u64>,
    node_outcomes: &BTreeMap<String, Outcome>,
    route_trace: &[String],
    terminal: TerminalWorkflowOutcome,
    artifact_count: usize,
) -> Result<PipelineExecutionResult> {
    let TerminalWorkflowOutcome {
        outcome,
        outcome_reason_code,
        outcome_reason_message,
    } = terminal;
    let checkpoint = save_checkpoint_event(
        store,
        paths,
        run_id,
        current_node,
        completed_nodes,
        context,
        retry_counts,
        visit_counts,
    )?;
    // Cancellation is persisted while a node runs; every completion route must honor it.
    // Hold the record lock from this check through the completed write, so a cancel
    // accepted in between cannot be overwritten.
    let lock = crate::records::lock_run_record(paths)?;
    if store
        .read_run_record(paths)?
        .is_some_and(|record| record.status == "cancel_requested")
    {
        drop(lock);
        return finalize_canceled(
            store,
            paths,
            run_id,
            record,
            current_node,
            completed_nodes,
            context,
            retry_counts,
            visit_counts,
            node_outcomes,
            route_trace,
            "aborted_by_user",
        );
    }
    record.status = "completed".to_string();
    record.outcome = Some(outcome);
    record.outcome_reason_code = outcome_reason_code.clone();
    record.outcome_reason_message = outcome_reason_message.clone();
    record.ended_at = Some(crate::events::utc_timestamp());
    record.last_error.clear();
    record.failure_kind = None;
    refresh_record_usage(store, paths, record);
    write_run_record(paths, record)?;
    drop(lock);
    store.append_event(
        paths,
        runtime_status_event(
            run_id,
            &record.status,
            record.outcome.clone(),
            record.outcome_reason_code.clone(),
            record.outcome_reason_message.clone(),
            None,
        ),
    )?;
    store.append_event(
        paths,
        pipeline_completed_event_with_reasons(
            run_id,
            current_node,
            &record.status,
            record.outcome.clone(),
            record.outcome_reason_code.clone(),
            record.outcome_reason_message.clone(),
            artifact_count,
        ),
    )?;
    let summary = result_summary_request(flow, &checkpoint, &record.status).map(|prompt| {
        let attempt =
            run_result_summary(node_executor, &prompt, flow, context, paths, record, run_id);
        (prompt, attempt)
    });
    store.materialize_result(paths, run_id, &record.status, flow, &checkpoint, summary)?;
    Ok(PipelineExecutionResult {
        status: "completed".to_string(),
        current_node: current_node.to_string(),
        completed_nodes: completed_nodes.to_vec(),
        context: context.snapshot(),
        node_outcomes: node_outcomes.clone(),
        route_trace: route_trace.to_vec(),
        failure_reason: String::new(),
        failure_kind: None,
        outcome: record.outcome.clone(),
        outcome_reason_code,
        outcome_reason_message,
    })
}

#[allow(clippy::too_many_arguments)]
fn finalize_failed<E: NodeExecutor>(
    store: &RunStore,
    paths: &crate::paths::RunRootPaths,
    run_id: &str,
    record: &mut RunRecord,
    node_executor: &mut E,
    flow: &FlowDefinition,
    current_node: &str,
    completed_nodes: &[String],
    context: &AttractorContext,
    retry_counts: &BTreeMap<String, u64>,
    visit_counts: &BTreeMap<String, u64>,
    node_outcomes: &BTreeMap<String, Outcome>,
    route_trace: &[String],
    failure_reason: String,
    failure_kind: FailureKind,
    artifact_count: usize,
) -> Result<PipelineExecutionResult> {
    finalize_failed_unless_canceled(
        false,
        store,
        paths,
        run_id,
        record,
        node_executor,
        flow,
        current_node,
        completed_nodes,
        context,
        retry_counts,
        visit_counts,
        node_outcomes,
        route_trace,
        failure_reason,
        failure_kind,
        artifact_count,
    )
}

/// `finalize_failed`, except that with `honor_cancel` a cancellation
/// persisted while the node ran wins, as it does over completion.
#[allow(clippy::too_many_arguments)]
fn finalize_failed_unless_canceled<E: NodeExecutor>(
    honor_cancel: bool,
    store: &RunStore,
    paths: &crate::paths::RunRootPaths,
    run_id: &str,
    record: &mut RunRecord,
    node_executor: &mut E,
    flow: &FlowDefinition,
    current_node: &str,
    completed_nodes: &[String],
    context: &AttractorContext,
    retry_counts: &BTreeMap<String, u64>,
    visit_counts: &BTreeMap<String, u64>,
    node_outcomes: &BTreeMap<String, Outcome>,
    route_trace: &[String],
    failure_reason: String,
    failure_kind: FailureKind,
    artifact_count: usize,
) -> Result<PipelineExecutionResult> {
    let checkpoint = save_checkpoint_event(
        store,
        paths,
        run_id,
        current_node,
        completed_nodes,
        context,
        retry_counts,
        visit_counts,
    )?;
    // Hold the record lock from the check through the failed write, so a
    // cancel accepted in between cannot be overwritten.
    let lock = crate::records::lock_run_record(paths)?;
    if honor_cancel
        && store
            .read_run_record(paths)?
            .is_some_and(|record| record.status == "cancel_requested")
    {
        drop(lock);
        return finalize_canceled(
            store,
            paths,
            run_id,
            record,
            current_node,
            completed_nodes,
            context,
            retry_counts,
            visit_counts,
            node_outcomes,
            route_trace,
            "aborted_by_user",
        );
    }
    record.status = "failed".to_string();
    record.outcome = None;
    record.outcome_reason_code = None;
    record.outcome_reason_message = None;
    record.ended_at = Some(crate::events::utc_timestamp());
    record.last_error = failure_reason.clone();
    record.failure_kind = Some(failure_kind);
    refresh_record_usage(store, paths, record);
    write_run_record(paths, record)?;
    drop(lock);
    store.append_event(
        paths,
        runtime_status_event(
            run_id,
            &record.status,
            None,
            None,
            None,
            Some(failure_reason.clone()),
        ),
    )?;
    store.append_event(
        paths,
        pipeline_failed_event(run_id, current_node, &failure_reason, artifact_count),
    )?;
    let summary = result_summary_request(flow, &checkpoint, &record.status).map(|prompt| {
        let attempt =
            run_result_summary(node_executor, &prompt, flow, context, paths, record, run_id);
        (prompt, attempt)
    });
    store.write_result(paths, &failed_run_result(run_id, &failure_reason, summary))?;
    Ok(PipelineExecutionResult {
        status: "failed".to_string(),
        current_node: current_node.to_string(),
        completed_nodes: completed_nodes.to_vec(),
        context: context.snapshot(),
        node_outcomes: node_outcomes.clone(),
        route_trace: route_trace.to_vec(),
        failure_reason,
        failure_kind: Some(failure_kind),
        outcome: None,
        outcome_reason_code: None,
        outcome_reason_message: None,
    })
}

#[allow(clippy::too_many_arguments)]
fn finalize_paused(
    store: &RunStore,
    paths: &crate::paths::RunRootPaths,
    run_id: &str,
    record: &mut RunRecord,
    current_node: &str,
    completed_nodes: &[String],
    context: &AttractorContext,
    retry_counts: &BTreeMap<String, u64>,
    visit_counts: &BTreeMap<String, u64>,
    node_outcomes: &BTreeMap<String, Outcome>,
    route_trace: &[String],
) -> Result<PipelineExecutionResult> {
    save_checkpoint_event(
        store,
        paths,
        run_id,
        current_node,
        completed_nodes,
        context,
        retry_counts,
        visit_counts,
    )?;
    mark_record_paused(record);
    write_run_record(paths, record)?;
    store.append_event(paths, pipeline_paused_event(run_id, current_node))?;
    store.append_event(
        paths,
        runtime_status_event(run_id, "paused", None, None, None, None),
    )?;
    Ok(PipelineExecutionResult {
        status: "paused".to_string(),
        current_node: current_node.to_string(),
        completed_nodes: completed_nodes.to_vec(),
        context: context.snapshot(),
        node_outcomes: node_outcomes.clone(),
        route_trace: route_trace.to_vec(),
        failure_reason: String::new(),
        failure_kind: None,
        outcome: None,
        outcome_reason_code: None,
        outcome_reason_message: None,
    })
}

#[allow(clippy::too_many_arguments)]
fn sleep_retry_backoff(delay: Duration, mut should_stop: impl FnMut() -> bool) {
    if delay.is_zero() {
        return;
    }
    let deadline = Instant::now() + delay;
    const SLICE: Duration = Duration::from_millis(50);
    while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
        if remaining.is_zero() || should_stop() {
            break;
        }
        std::thread::sleep(remaining.min(SLICE));
    }
}

fn finalize_canceled(
    store: &RunStore,
    paths: &crate::paths::RunRootPaths,
    run_id: &str,
    record: &mut RunRecord,
    current_node: &str,
    completed_nodes: &[String],
    context: &AttractorContext,
    retry_counts: &BTreeMap<String, u64>,
    visit_counts: &BTreeMap<String, u64>,
    node_outcomes: &BTreeMap<String, Outcome>,
    route_trace: &[String],
    last_error: &str,
) -> Result<PipelineExecutionResult> {
    save_checkpoint_event(
        store,
        paths,
        run_id,
        current_node,
        completed_nodes,
        context,
        retry_counts,
        visit_counts,
    )?;
    mark_record_canceled(record, last_error);
    write_run_record(paths, record)?;
    store.append_event(
        paths,
        runtime_status_event(
            run_id,
            "canceled",
            None,
            None,
            None,
            Some(last_error.to_string()),
        ),
    )?;
    store.append_event(
        paths,
        pipeline_failed_event(run_id, current_node, last_error, node_outcomes.len()),
    )?;
    store.write_result(paths, &canceled_run_result(run_id, last_error))?;
    Ok(PipelineExecutionResult {
        status: "canceled".to_string(),
        current_node: current_node.to_string(),
        completed_nodes: completed_nodes.to_vec(),
        context: context.snapshot(),
        node_outcomes: node_outcomes.clone(),
        route_trace: route_trace.to_vec(),
        failure_reason: last_error.to_string(),
        failure_kind: None,
        outcome: None,
        outcome_reason_code: None,
        outcome_reason_message: None,
    })
}
