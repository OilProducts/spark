//! Startup recovery of run trees orphaned by an earlier process.

use attractor_core::RecoveryPolicy;
use attractor_runtime::{RunStore, RuntimeControls};
use serde_json::{json, Value};

use super::AttractorApiService;
use crate::run_registry::{live_run_registry, run_has_live_executor, LiveRunGuard};

impl AttractorApiService {
    /// Re-arms orphaned run trees from validated durable checkpoints. Pending
    /// explicit retry preparation is completed idempotently before resuming;
    /// ordinary recovery reuses valid outcomes and preserves gates and pauses.
    /// Live executors retain ownership, and cancellation remains authoritative.
    pub fn recover_interrupted_runs(&self) -> Value {
        let store = self.observed_store();
        let mut resumed: Vec<String> = Vec::new();
        let mut canceled: Vec<String> = Vec::new();
        let mut interrupted: Vec<String> = Vec::new();
        let mut failed: Vec<Value> = Vec::new();
        let mut records = match store.list_run_records() {
            Ok(records) => records,
            Err(error) => return json!({"error": error.to_string()}),
        };
        records.sort_by(|left, right| {
            (
                &left.parent_run_id,
                &left.parent_node_id,
                &left.started_at,
                &left.run_id,
            )
                .cmp(&(
                    &right.parent_run_id,
                    &right.parent_node_id,
                    &right.started_at,
                    &right.run_id,
                ))
        });
        let by_id = records
            .iter()
            .map(|r| (r.run_id.clone(), r))
            .collect::<std::collections::HashMap<_, _>>();
        let mut invocations = std::collections::HashSet::new();
        let mut lineage_failures = std::collections::HashSet::new();

        // Check the durable generic lineage before any executor
        // is attached. This prevents recovery from guessing at ownership.
        for record in &records {
            if record.parent_run_id.as_deref().is_none_or(str::is_empty)
                && (record
                    .parent_node_id
                    .as_deref()
                    .is_some_and(|id| !id.trim().is_empty())
                    || record.child_invocation_index.is_some())
            {
                self.fail_recovery(
                    &store,
                    &record.run_id,
                    "recovery_missing_lineage",
                    "parent node or invocation index exists without a parent run",
                );
                lineage_failures.insert(record.run_id.clone());
                failed.push(json!({"run_id": record.run_id, "code": "recovery_missing_lineage"}));
                continue;
            }
            let Some(parent_id) = record
                .parent_run_id
                .as_deref()
                .filter(|id| !id.trim().is_empty())
            else {
                continue;
            };
            let Some(parent) = by_id.get(parent_id).copied() else {
                self.fail_recovery(
                    &store,
                    &record.run_id,
                    "recovery_missing_lineage",
                    "parent run is missing",
                );
                lineage_failures.insert(record.run_id.clone());
                failed.push(json!({"run_id": record.run_id, "code": "recovery_missing_lineage"}));
                continue;
            };
            if lineage_failures.contains(parent_id) {
                continue;
            }
            let Some(node_id) = record
                .parent_node_id
                .as_deref()
                .filter(|id| !id.trim().is_empty())
            else {
                self.fail_recovery(
                    &store,
                    &record.run_id,
                    "recovery_missing_lineage",
                    "parent node is missing",
                );
                lineage_failures.insert(record.run_id.clone());
                failed.push(json!({"run_id": record.run_id, "code": "recovery_missing_lineage"}));
                interrupted.push(record.run_id.clone());
                continue;
            };
            let Some(index) = record.child_invocation_index else {
                self.fail_recovery(
                    &store,
                    &record.run_id,
                    "recovery_missing_lineage",
                    "child invocation index is missing",
                );
                lineage_failures.insert(record.run_id.clone());
                failed.push(json!({"run_id": record.run_id, "code": "recovery_missing_lineage"}));
                continue;
            };
            if index == 0
                || !invocations.insert((parent_id.to_string(), node_id.to_string(), index))
            {
                self.fail_recovery(
                    &store,
                    parent_id,
                    "recovery_ambiguous_child_invocation",
                    "ambiguous child invocation lineage",
                );
                lineage_failures.insert(parent_id.to_string());
                failed.push(
                    json!({"run_id": parent_id, "code": "recovery_ambiguous_child_invocation"}),
                );
                for child in records.iter().filter(|child| {
                    child.parent_run_id.as_deref() == Some(parent_id)
                        && child.parent_node_id.as_deref() == Some(node_id)
                        && child.child_invocation_index.unwrap_or(0) == index
                }) {
                    self.fail_recovery(
                        &store,
                        &child.run_id,
                        "recovery_ambiguous_child_invocation",
                        "ambiguous child invocation lineage",
                    );
                    lineage_failures.insert(child.run_id.clone());
                }
                continue;
            }
            let expected_root = parent.root_run_id.as_deref().unwrap_or(&parent.run_id);
            if record.root_run_id.as_deref() != Some(expected_root) {
                self.fail_recovery(
                    &store,
                    &record.run_id,
                    "recovery_corrupt_lineage",
                    "child root lineage does not match its parent",
                );
                lineage_failures.insert(record.run_id.clone());
                failed.push(json!({"run_id": record.run_id, "code": "recovery_corrupt_lineage"}));
                continue;
            }
            if record
                .execution_profile_id
                .as_deref()
                .is_none_or(str::is_empty)
            {
                self.fail_recovery(
                    &store,
                    &record.run_id,
                    "recovery_unrecoverable_placement",
                    "child run record has no execution profile id",
                );
                lineage_failures.insert(record.run_id.clone());
                failed.push(
                    json!({"run_id": record.run_id, "code": "recovery_unrecoverable_placement"}),
                );
            }
        }

        for record in records {
            let run_id = record.run_id.as_str();
            if record.status == attractor_core::RUN_STATUS_UNREADABLE {
                failed.push(json!({"run_id": run_id, "error": record.last_error}));
                continue;
            }
            // Lineage repair updates durable records while `records` remains an
            // intentionally stable snapshot. Never let that stale snapshot
            // restart a run we just made terminal.
            if lineage_failures.contains(run_id) {
                continue;
            }
            if run_has_live_executor(run_id) {
                continue;
            }
            let parent_run_id = record
                .parent_run_id
                .as_deref()
                .filter(|id| !id.trim().is_empty());
            let is_child = parent_run_id.is_some();
            // Manager-launched children execute inside their parent's thread
            // and never enter the live-executor registry themselves; a child
            // whose parent is live is not orphaned.
            if parent_run_id.is_some_and(run_has_live_executor) {
                continue;
            }
            let saved_retry = store
                .read_run_meta(run_id)
                .ok()
                .flatten()
                .and_then(|b| b.checkpoint)
                .and_then(|c| {
                    attractor_runtime::retry::saved_retry_request(&c.context)
                        .ok()
                        .flatten()
                });
            // Inherited requests remain owned by the manager. A distinct request
            // on a child is a direct Retry and must survive a failed parent.
            let direct_child_retry = is_child
                && !matches!(
                    record.status.as_str(),
                    "canceled" | "cancel_requested" | "completed"
                )
                && saved_retry.as_ref().is_some_and(|request| {
                    store
                        .read_run_meta(parent_run_id.unwrap())
                        .ok()
                        .flatten()
                        .and_then(|b| b.checkpoint)
                        .and_then(|c| {
                            attractor_runtime::retry::saved_retry_request(&c.context)
                                .ok()
                                .flatten()
                        })
                        .is_none_or(|parent_request| parent_request.id != request.id)
                });
            let mut recovery_live = None;
            if direct_child_retry {
                if (self.runtime_handler_runner_factory.as_ref())()
                    .child_run_launcher()
                    .is_some()
                {
                    continue;
                }
                // Reserve the tree before preparation, and transfer ownership to
                // the ordinary resume thread just as the Retry route does.
                let mut live = live_run_registry().lock().expect("live run registry");
                let tree = match store.list_run_records() {
                    Ok(tree) => tree,
                    Err(error) => {
                        failed.push(json!({"run_id": run_id, "error": error.to_string()}));
                        continue;
                    }
                };
                let root = record.root_run_id.as_deref().unwrap_or(run_id);
                if tree.iter().any(|r| {
                    r.root_run_id.as_deref().unwrap_or(&r.run_id) == root
                        && live.contains(&r.run_id)
                }) {
                    continue;
                }
                if let Err(error) = RuntimeControls::new(store.clone()).retry_target(run_id) {
                    failed.push(json!({"run_id": run_id, "error": error.to_string()}));
                    continue;
                }
                live.insert(run_id.to_string());
                recovery_live = Some(LiveRunGuard(run_id.to_string()));
            }
            if let Some(request) = saved_retry.filter(|r| r.preparing) {
                if request.target.run_id != run_id {
                    failed.push(json!({"run_id":run_id, "error":"retry_request_target_mismatch"}));
                    continue;
                }
                if !matches!(record.status.as_str(), "canceled" | "cancel_requested") {
                    if let Err(error) = attractor_runtime::RuntimeControls::new(store.clone())
                        .apply_retry_request(&request)
                    {
                        failed.push(json!({"run_id": run_id, "error": error.to_string()}));
                        continue;
                    }
                }
            }
            let status = store
                .read_run_meta(run_id)
                .ok()
                .flatten()
                .and_then(|b| b.record)
                .map(|r| attractor_runtime::normalize_run_status(&r.status))
                .unwrap_or_else(|| attractor_runtime::normalize_run_status(&record.status));
            let restart_marked = status == "failed"
                && record.outcome.is_none()
                && record.ended_at.is_none()
                && record.last_error.to_ascii_lowercase().contains("restart");
            match status.as_str() {
                "waiting" | "running" if !is_child || direct_child_retry => {
                    match self.recover_root(&store, run_id, recovery_live) {
                        Ok(()) => resumed.push(run_id.to_string()),
                        Err(error) => {
                            self.fail_recovery(
                                &store,
                                run_id,
                                "recovery_unrecoverable_placement",
                                &error,
                            );
                            failed.push(json!({"run_id": run_id, "error": error}));
                            interrupted.push(run_id.to_string());
                        }
                    }
                }
                "failed" if !is_child && restart_marked => {
                    match self.recover_root(&store, run_id, None) {
                        Ok(()) => resumed.push(run_id.to_string()),
                        Err(error) => failed.push(json!({"run_id": run_id, "error": error})),
                    }
                }
                "cancel_requested" => {
                    // A failed settlement stays cancel_requested for the next
                    // recovery or cancel to redo.
                    match RuntimeControls::new(store.clone()).mark_canceled(
                        run_id,
                        "canceled with no executor attached (interrupted by an earlier restart)",
                    ) {
                        Ok(_) => canceled.push(run_id.to_string()),
                        Err(error) => {
                            failed.push(json!({"run_id": run_id, "error": error.to_string()}))
                        }
                    }
                }
                _ => {}
            }
        }
        json!({
            "resumed": resumed,
            "canceled": canceled,
            "failed": failed,
            "interrupted": interrupted,
        })
    }

    fn recover_root(
        &self,
        store: &RunStore,
        run_id: &str,
        live: Option<LiveRunGuard>,
    ) -> std::result::Result<(), String> {
        let bundle = store
            .read_run_meta(run_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("Unknown pipeline: {run_id}"))?;
        let checkpoint = bundle
            .checkpoint
            .as_ref()
            .ok_or_else(|| "checkpoint unavailable".to_string())?;
        let flow = store
            .read_graph_source(&bundle.paths)
            .map_err(|e| format!("captured flow does not load: {e}"))?
            .ok_or_else(|| "captured flow unavailable".to_string())?;
        let attempt = attractor_runtime::retry::execution_attempt(
            &checkpoint.context,
            &checkpoint.current_node,
            checkpoint
                .retry_counts
                .get(&checkpoint.current_node)
                .copied()
                .unwrap_or(0),
        )
        .map_err(|e| e.to_string())?;
        // An interrupted pause node inside a fork's branch needs the same
        // explicit decision as a root node.
        let branch_node = attractor_runtime::fork_branch_requiring_recovery_decision(
            &bundle.paths,
            &flow,
            &checkpoint.current_node,
            checkpoint.completed_nodes.len() as u64,
            attempt,
        );
        let pause = branch_node.is_some()
            || flow
                .nodes
                .get(&checkpoint.current_node)
                .and_then(|node| node.runtime.as_ref())
                .is_some_and(|runtime| runtime.recovery_policy == RecoveryPolicy::Pause);
        let durable_response = attractor_runtime::durable_outcome(
            store,
            &bundle.paths,
            &checkpoint.current_node,
            flow.nodes
                .get(&checkpoint.current_node)
                .ok_or_else(|| "checkpoint node unavailable".to_string())?,
            checkpoint.completed_nodes.len() as u64,
            attempt,
        )
        .is_some();
        let pending_node = branch_node.unwrap_or_else(|| checkpoint.current_node.clone());
        if pause
            && !durable_response
            && !attractor_runtime::retry::retry_authorizes_checkpoint(
                &checkpoint.context,
                run_id,
                &checkpoint.current_node,
                checkpoint.completed_nodes.len() as u64,
            )
            && bundle
                .record
                .as_ref()
                .and_then(|r| r.outcome_reason_code.as_deref())
                != Some("recovery_retry_approved")
        {
            store
                .update_run_record(run_id, |record| {
                    record.status = "waiting".to_string();
                    record.outcome_reason_code = Some("recovery_decision_required".to_string());
                    record.outcome_reason_message = Some(format!(
                        "Explicit retry is required to rerun node '{pending_node}'."
                    ));
                    record.ended_at = None;
                })
                .map_err(|e| e.to_string())?;
            store
                .append_event(
                    &bundle.paths,
                    attractor_runtime::recovery_decision_required_event(run_id, &pending_node),
                )
                .map_err(|e| e.to_string())?;
            return Ok(());
        }
        if bundle
            .record
            .as_ref()
            .and_then(|record| record.outcome_reason_code.as_deref())
            == Some("recovery_retry_approved")
        {
            store
                .update_run_record(run_id, |record| {
                    record.outcome_reason_code = None;
                    record.outcome_reason_message = None;
                })
                .map_err(|error| error.to_string())?;
        }
        self.spawn_prepared_resume(run_id, flow, live)
    }

    fn fail_recovery(&self, store: &RunStore, run_id: &str, code: &str, message: &str) {
        if store
            .read_run_meta(run_id)
            .ok()
            .flatten()
            .and_then(|bundle| bundle.record)
            .is_some_and(|record| {
                record.status == "failed"
                    && record.outcome_reason_code.as_deref() == Some(code)
                    && record.ended_at.is_some()
            })
        {
            return;
        }
        let diagnostic = format!("interrupted by an earlier restart; {message}");
        let _ = store.update_run_record(run_id, |record| {
            record.status = "failed".to_string();
            record.outcome = Some("failure".to_string());
            record.outcome_reason_code = Some(code.to_string());
            record.outcome_reason_message = Some(diagnostic.clone());
            record.last_error = diagnostic.clone();
            record.ended_at = Some(attractor_runtime::utc_timestamp());
        });
        if let Ok(Some(paths)) = store.find_run_root(run_id) {
            let result = attractor_runtime::failed_run_result(run_id, &diagnostic, None);
            let _ = store.write_result(&paths, &result);
        }
    }
}
