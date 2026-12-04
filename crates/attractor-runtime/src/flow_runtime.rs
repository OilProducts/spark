use std::collections::BTreeMap;

pub use attractor_core::node_attrs_for_handler;
use attractor_core::{
    dot_value_to_json, ContextMap, DotAttribute, DotGraph, FlowDefinition, FlowNode, NodeConfig,
    NodeId, NodeKind, RoutingEdge,
};
use serde_json::{json, Value};

use crate::error::{Result, RuntimeStorageError};
use crate::handlers::{
    HANDLER_CODERGEN, HANDLER_EXIT, HANDLER_FAN_IN, HANDLER_MANAGER_LOOP, HANDLER_MAP,
    HANDLER_PARALLEL, HANDLER_START, HANDLER_SWITCH, HANDLER_TOOL, HANDLER_WAIT_HUMAN,
};

pub fn resolve_start_node(flow: &FlowDefinition) -> Result<String> {
    let starts = flow
        .nodes
        .iter()
        .filter(|(_, node)| node.kind == NodeKind::Start)
        .map(|(node_id, _)| node_id.clone())
        .collect::<Vec<_>>();
    match starts.as_slice() {
        [start] => Ok(start.clone()),
        [] => Err(RuntimeStorageError::InvalidRuntimeGraph {
            reason: "No start node found; expected kind=start".to_string(),
        }),
        _ => Err(RuntimeStorageError::InvalidRuntimeGraph {
            reason: format!("Ambiguous start nodes: {}", sorted_join(starts)),
        }),
    }
}

pub fn is_exit_node(flow: &FlowDefinition, node_id: &str) -> bool {
    flow.nodes
        .get(node_id)
        .is_some_and(|node| node.kind == NodeKind::Exit)
}

/// The node's declared routes, in decision order.
pub fn outgoing_routing_edges(flow: &FlowDefinition, node_id: &str) -> Result<Vec<RoutingEdge>> {
    let Some(node) = flow.nodes.get(node_id) else {
        return Ok(Vec::new());
    };
    node.routes
        .iter()
        .map(|(decision, route)| {
            let mut edge = RoutingEdge::new(
                NodeId::try_from(node_id).map_err(RuntimeStorageError::from)?,
                NodeId::try_from(route.to.as_str()).map_err(RuntimeStorageError::from)?,
            );
            edge.decision = decision.clone();
            edge.description = route.description.clone();
            edge.label = route.label.clone();
            edge.attributes = route.extensions.clone();
            Ok(edge)
        })
        .collect()
}

pub fn flow_context_seed(flow: &FlowDefinition) -> ContextMap {
    let mut seeded = ContextMap::new();
    seeded.insert(
        "graph.schema_version".to_string(),
        json!(flow.schema_version),
    );
    seeded.insert("graph.id".to_string(), json!(flow.id));
    seeded.insert("graph.label".to_string(), json!(flow.title));
    seeded.insert("graph.spark.title".to_string(), json!(flow.title));
    seeded.insert(
        "graph.spark.description".to_string(),
        json!(flow.description),
    );
    seeded.insert("graph.goal".to_string(), json!(flow.goal));
    seeded.insert(
        "graph.default_max_retries".to_string(),
        json!(flow.defaults.max_retries.unwrap_or(0)),
    );
    for (key, value) in &flow.metadata {
        seeded.insert(format!("graph.{key}"), value.clone());
    }
    for (key, value) in &flow.extensions {
        seeded.insert(format!("graph.{key}"), value.clone());
    }
    seeded
}

pub fn node_prompt(node: &FlowNode) -> String {
    match node.config.as_ref() {
        Some(NodeConfig::AgentTask { prompt }) | Some(NodeConfig::HumanGate { prompt }) => {
            prompt.trim().to_string()
        }
        _ => String::new(),
    }
}

pub fn handler_type_for_node(node: &FlowNode) -> &'static str {
    match node.kind {
        NodeKind::Start => HANDLER_START,
        NodeKind::Exit => HANDLER_EXIT,
        NodeKind::AgentTask => HANDLER_CODERGEN,
        NodeKind::HumanGate => HANDLER_WAIT_HUMAN,
        NodeKind::Switch => HANDLER_SWITCH,
        NodeKind::Parallel => HANDLER_PARALLEL,
        NodeKind::FanIn => HANDLER_FAN_IN,
        NodeKind::Tool => HANDLER_TOOL,
        NodeKind::Subflow => HANDLER_MANAGER_LOOP,
        NodeKind::Map => HANDLER_MAP,
    }
}

/// The flow as a handler graph: its runtime DOT projection with the flow's
/// default reasoning controls copied onto nodes that do not set them.
pub fn flow_graph_for_handler_compat(flow: &FlowDefinition) -> DotGraph {
    let mut graph = flow.to_runtime_dot_graph();
    attractor_dsl::GraphTransform::apply(&attractor_dsl::ReasoningDefaultsTransform, &mut graph);
    graph
}

/// The flow's metadata (or extension) `key`, as authored.
pub fn flow_attr<'a>(flow: &'a FlowDefinition, key: &str) -> Option<&'a Value> {
    flow.metadata.get(key).or_else(|| flow.extensions.get(key))
}

/// The flow's metadata (or extension) `key` as trimmed, non-empty scalar text.
pub fn flow_attr_text(flow: &FlowDefinition, key: &str) -> Option<String> {
    match flow_attr(flow, key)? {
        Value::String(value) => Some(value.trim().to_string()),
        value @ (Value::Number(_) | Value::Bool(_)) => Some(value.to_string()),
        _ => None,
    }
    .filter(|value| !value.is_empty())
}

fn sorted_join(mut values: Vec<String>) -> String {
    values.sort();
    values.join(", ")
}

pub fn handler_attr_json(attrs: &BTreeMap<String, DotAttribute>, key: &str) -> Option<Value> {
    attrs.get(key).map(|attr| dot_value_to_json(&attr.value))
}
