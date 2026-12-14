//! The contract between a parent run's node and the child runs it launches,
//! watches and steers.

use std::collections::BTreeMap;
use std::path::PathBuf;

use attractor_core::{ContextMap, FailureKind, FlowDefinition};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChildRunRequest {
    pub child_run_id: String,
    pub child_flow: FlowDefinition,
    /// Per-node model defaults for the child.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub child_node_defaults: BTreeMap<String, attractor_core::ExecutionConfig>,
    pub child_flow_name: String,
    /// The child's flow name, resolved from its `flow_ref`.
    pub child_flow_ref: String,
    pub child_workdir: PathBuf,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub input_map: BTreeMap<String, String>,
    /// Pre-resolved child context inputs (used by `map` for `item`, `item.<path>`,
    /// `index`, `dependency_outputs`, and parent `context.*` mappings).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub resolved_inputs: ContextMap,
    #[serde(default)]
    pub parent_context: ContextMap,
    pub parent_run_id: String,
    pub parent_node_id: String,
    pub root_run_id: String,
    /// Per-item flat execution override from a `type: map` node's
    /// `execution_field`, resolved above child model defaults and below `node.execution`
    /// and `node_overrides`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub map_item_execution: Option<attractor_core::ExecutionConfig>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub node_overrides: BTreeMap<String, attractor_core::ExecutionConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_invocation_index: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChildRunResult {
    pub run_id: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome_reason_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome_reason_message: Option<String>,
    #[serde(default)]
    pub current_node: String,
    #[serde(default)]
    pub completed_nodes: Vec<String>,
    #[serde(default)]
    pub route_trace: Vec<String>,
    #[serde(default)]
    pub failure_reason: String,
    /// A failed child's error class, from its run record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_kind: Option<FailureKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_count: Option<u64>,
    #[serde(default)]
    pub retry_counts: BTreeMap<String, u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_count: Option<usize>,
    #[serde(default)]
    pub checkpoint_timestamp: String,
    #[serde(default)]
    pub latest_event_at: String,
    #[serde(default)]
    pub started_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<String>,
    /// The child's context at its last checkpoint, for `output_map` and the
    /// sessions it hands back.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub context: ContextMap,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChildInterventionRequest {
    pub child_run_id: String,
    pub message: String,
    pub parent_run_id: String,
    pub parent_node_id: String,
    pub root_run_id: String,
    #[serde(default)]
    pub reason: String,
    #[serde(default = "default_manager_loop_source")]
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cycle: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_node_id: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChildInterventionResult {
    pub run_id: String,
    pub status: String,
    #[serde(default)]
    pub delivery_mode: String,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_node_id: Option<String>,
}

fn default_manager_loop_source() -> String {
    "manager_loop".to_string()
}

pub(super) fn adapter_intervention_request_from_runtime(
    request: ChildInterventionRequest,
) -> spark_agent_adapter::CodergenChildInterventionRequest {
    spark_agent_adapter::CodergenChildInterventionRequest {
        child_run_id: request.child_run_id,
        message: request.message,
        parent_run_id: request.parent_run_id,
        parent_node_id: request.parent_node_id,
        root_run_id: request.root_run_id,
        reason: request.reason,
        source: request.source,
        cycle: request.cycle,
        target_node_id: request.target_node_id,
        provider: None,
        model: None,
        reasoning_effort: None,
    }
}

pub(super) fn adapter_intervention_result_to_runtime(
    result: spark_agent_adapter::CodergenChildInterventionResult,
) -> ChildInterventionResult {
    ChildInterventionResult {
        run_id: result.run_id,
        status: result.status,
        delivery_mode: result.delivery_mode,
        reason: result.reason,
        message: result.message,
        target_node_id: result.target_node_id,
    }
}
