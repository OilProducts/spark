//! Steering: delivering a human message to a run's live agent session.

use attractor_core::NodeKind;
use attractor_runtime::{human_intervention_requested_event, RunStore};
use serde_json::{json, Value};
use spark_agent_adapter::{
    CodergenChildInterventionRequest, CodergenChildInterventionResult,
    CodergenSessionInterventionBroker,
};

use super::AttractorApiService;
use crate::types::{
    trimmed_option, validation_error_response, PipelineSteerRequest, RuntimeRouteResponse,
};

impl AttractorApiService {
    pub fn steer_pipeline_route(
        &self,
        pipeline_id: &str,
        request: PipelineSteerRequest,
    ) -> RuntimeRouteResponse {
        let message = request.message.trim();
        if message.is_empty() {
            return validation_error_response("message is required.");
        }
        let store = RunStore::for_settings(&self.settings);
        let bundle = match store.read_run_meta(pipeline_id) {
            Ok(Some(bundle)) => bundle,
            Ok(None) => {
                return RuntimeRouteResponse::json(404, json!({"detail": "Unknown pipeline"}))
            }
            Err(error) => {
                return RuntimeRouteResponse::json(500, json!({"detail": error.to_string()}))
            }
        };
        let result = match self.steer_active_agent(&store, pipeline_id, &request, message) {
            Ok(result) => result,
            Err(error) => return RuntimeRouteResponse::json(500, json!({"detail": error})),
        };
        let target_run_id = result.run_id.clone();
        let result = json!(result);
        if let Err(error) = store.append_event(
            &bundle.paths,
            human_intervention_requested_event(
                pipeline_id,
                &target_run_id,
                result["target_node_id"].as_str().map(str::to_string),
                message,
                result["status"].as_str().unwrap_or_default(),
                result["delivery_mode"].as_str().unwrap_or_default(),
                result["reason"].as_str().unwrap_or_default(),
                result.clone(),
            ),
        ) {
            return RuntimeRouteResponse::json(500, json!({"detail": error.to_string()}));
        }
        let mut payload = serde_json::Map::new();
        payload.insert("pipeline_id".to_string(), json!(pipeline_id));
        payload.insert("target_run_id".to_string(), json!(target_run_id));
        if let Some(object) = result.as_object() {
            payload.extend(
                object
                    .iter()
                    .map(|(key, value)| (key.clone(), value.clone())),
            );
        }
        RuntimeRouteResponse::json(200, Value::Object(payload))
    }

    /// Delivers `message` to the one live agent session of the target: the
    /// named run, else this run and its descendant runs, narrowed by node.
    /// Uses the shared intervention broker, as manager-loop steering does.
    fn steer_active_agent(
        &self,
        store: &RunStore,
        pipeline_id: &str,
        request: &PipelineSteerRequest,
        message: &str,
    ) -> std::result::Result<CodergenChildInterventionResult, String> {
        let target_node_id = trimmed_option(request.target_node_id.as_deref());
        let runs = match trimmed_option(request.target_run_id.as_deref()) {
            Some(run_id) => vec![run_id],
            None => run_tree(store, pipeline_id).map_err(|error| error.to_string())?,
        };
        let broker = CodergenSessionInterventionBroker::shared();
        let sessions = broker
            .active_sessions()
            .into_iter()
            .filter(|session| {
                session
                    .child_run_id
                    .as_ref()
                    .is_some_and(|run_id| runs.contains(run_id))
                    && target_node_id
                        .as_ref()
                        .is_none_or(|node_id| &session.node_id == node_id)
            })
            .collect::<Vec<_>>();
        let rejected = |run_id: &str, node_id: Option<String>, reason: &str, message: String| {
            CodergenChildInterventionResult {
                run_id: run_id.to_string(),
                status: "rejected".to_string(),
                delivery_mode: "none".to_string(),
                reason: reason.to_string(),
                message,
                target_node_id: node_id,
            }
        };
        // Every active agent node is a candidate, steerable or not, so an
        // unsupported agent makes the target ambiguous rather than invisible.
        let mut targets = running_agent_nodes(store, &runs)
            .map_err(|error| error.to_string())?
            .into_iter()
            .filter(|(_, node_id)| target_node_id.as_ref().is_none_or(|id| id == node_id))
            .collect::<std::collections::BTreeSet<_>>();
        targets.extend(sessions.iter().map(|session| {
            (
                session.child_run_id.clone().unwrap_or_default(),
                session.node_id.clone(),
            )
        }));
        Ok(match targets.iter().collect::<Vec<_>>().as_slice() {
            [] => rejected(
                runs.first().map(String::as_str).unwrap_or(pipeline_id),
                target_node_id,
                "no_active_agent_node",
                "No agent node is running in this run.".to_string(),
            ),
            [(run_id, node_id)] => match sessions.first() {
                Some(session) => {
                    broker.request_child_intervention(CodergenChildInterventionRequest {
                        child_run_id: run_id.clone(),
                        message: message.to_string(),
                        parent_run_id: pipeline_id.to_string(),
                        parent_node_id: String::new(),
                        root_run_id: session.root_run_id.clone().unwrap_or_default(),
                        reason: String::new(),
                        source: "human".to_string(),
                        cycle: None,
                        target_node_id: Some(node_id.clone()),
                        provider: None,
                        model: None,
                        llm_profile: None,
                        reasoning_effort: None,
                    })
                }
                // ponytail: a container node's session lives in its worker, which
                // has no channel for live messages yet.
                None if store
                    .read_run_meta(run_id)
                    .ok()
                    .flatten()
                    .and_then(|bundle| bundle.record)
                    .is_some_and(|record| record.execution_mode != "native") =>
                {
                    rejected(
                        run_id,
                        Some(node_id.clone()),
                        "container_execution_unsupported",
                        "Steering cannot reach an agent running in a container execution profile."
                            .to_string(),
                    )
                }
                None => rejected(
                    run_id,
                    Some(node_id.clone()),
                    "provider_steering_unsupported",
                    format!("Agent node {node_id} is running, but its provider cannot be steered."),
                ),
            },
            many => rejected(
                pipeline_id,
                target_node_id,
                "ambiguous_target",
                format!(
                    "Several agent nodes are running ({}); choose one to steer.",
                    many.iter()
                        .map(|(run_id, node_id)| format!("{run_id}/{node_id}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ),
        })
    }
}

/// `run_id` followed by every run it launched, transitively.
fn run_tree(store: &RunStore, run_id: &str) -> attractor_runtime::Result<Vec<String>> {
    let mut runs = vec![run_id.to_string()];
    let mut index = 0;
    while index < runs.len() {
        for child in store.list_child_run_bundles(&runs[index])? {
            if !runs.contains(&child.paths.run_id) {
                runs.push(child.paths.run_id);
            }
        }
        index += 1;
    }
    Ok(runs)
}

/// `(run, node)` for each agent node a running run in `runs` has started
/// and not yet finished, per its stage events.
fn running_agent_nodes(
    store: &RunStore,
    runs: &[String],
) -> attractor_runtime::Result<Vec<(String, String)>> {
    let mut active = Vec::new();
    for run_id in runs {
        let Some(bundle) = store.read_run_bundle(run_id)? else {
            continue;
        };
        if bundle
            .record
            .as_ref()
            .is_none_or(|record| record.status != "running")
        {
            continue;
        }
        let Some(flow) = store.read_graph_source(&bundle.paths).ok().flatten() else {
            continue;
        };
        let mut open = std::collections::BTreeSet::new();
        for event in &bundle.raw_events {
            let Some(node_id) = event.payload.get("node_id").and_then(Value::as_str) else {
                continue;
            };
            // Nodes inside a parallel branch report as branch nodes.
            let branch_node = event.payload.get("branch_node_id").and_then(Value::as_str);
            match (event.event_type.as_str(), branch_node) {
                ("StageStarted", _) => open.insert(node_id.to_string()),
                ("StageCompleted" | "StageFailed" | "StageRetrying", _) => open.remove(node_id),
                ("ParallelBranchNodeStarted", Some(node_id)) => open.insert(node_id.to_string()),
                ("ParallelBranchNodeCompleted", Some(node_id)) => open.remove(node_id),
                _ => false,
            };
        }
        active.extend(
            open.into_iter()
                .filter(|node_id| {
                    flow.nodes
                        .get(node_id)
                        .is_some_and(|node| node.kind == NodeKind::AgentTask)
                })
                .map(|node_id| (run_id.clone(), node_id)),
        );
    }
    Ok(active)
}
