use attractor_core::{DotAttribute, DotGraph, DotNode};

const KNOWN_HANDLER_TYPES: &[&str] = &[
    "start",
    "exit",
    "codergen",
    "wait.human",
    "switch",
    "parallel",
    "parallel.fan_in",
    "tool",
    "stack.manager_loop",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagnosticSeverity {
    Error,
    Warning,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub rule_id: String,
    pub severity: DiagnosticSeverity,
    pub message: String,
    pub node_id: Option<String>,
}

impl Diagnostic {
    fn new(
        rule_id: &str,
        severity: DiagnosticSeverity,
        message: impl Into<String>,
        node_id: Option<&String>,
    ) -> Self {
        Self {
            rule_id: rule_id.to_string(),
            severity,
            message: message.into(),
            node_id: node_id.cloned(),
        }
    }
}

/// The runtime graph's reasoning-control checks, which flow validation
/// enforces, plus the `prompt_on_llm_nodes` warning.
// ponytail: `prompt_on_llm_nodes` is reported nowhere; it stays only because
// spark-cli's warning-only flow contract asserts it. Drop both together.
pub fn validate_graph(graph: &DotGraph) -> Vec<Diagnostic> {
    let mut diagnostics = validate_prompt_on_llm_nodes(graph);
    let resolved = crate::transforms::apply_graph_transforms(graph);
    // Validate every declaration even when overridden, then check resolved combinations.
    for (id, attrs, resolved_controls) in std::iter::once((None, &graph.graph_attrs, false))
        .chain(
            graph
                .nodes
                .iter()
                .map(|(id, node)| (Some(id), &node.attrs, false)),
        )
        .chain(
            resolved
                .nodes
                .iter()
                .map(|(id, node)| (Some(id), &node.attrs, true)),
        )
    {
        let text = |key| attrs.get(key).map(attr_text);
        let thinking = text("thinking");
        let budget = text("thinking_budget_tokens");
        let mode = text("reasoning_mode");
        let summary = text("reasoning_summary");
        let tier = text("service_tier");
        let result = if budget.as_ref().is_some_and(|v| v.parse::<u64>().is_err()) {
            Err("thinking_budget_tokens must be an integer of at least 1024".into())
        } else {
            let validate = if resolved_controls {
                spark_common::settings::validate_reasoning_controls
            } else {
                spark_common::settings::validate_reasoning_control_fields
            };
            validate(
                thinking.as_deref(),
                budget.and_then(|v| v.parse().ok()),
                mode.as_deref(),
                summary.as_deref(),
                tier.as_deref(),
            )
        };
        if let Err(message) = result {
            diagnostics.push(Diagnostic::new(
                "reasoning_controls",
                DiagnosticSeverity::Error,
                message,
                id,
            ));
        }
    }
    diagnostics
}

fn validate_prompt_on_llm_nodes(graph: &DotGraph) -> Vec<Diagnostic> {
    let mut nodes = graph.nodes.values().collect::<Vec<_>>();
    nodes.sort_by(|left, right| {
        left.declaration_order
            .cmp(&right.declaration_order)
            .then_with(|| left.node_id.cmp(&right.node_id))
    });
    nodes
        .into_iter()
        .filter(|node| {
            resolves_to_codergen(node)
                && !has_authored_non_empty_attr(node, "prompt")
                && !has_authored_non_empty_attr(node, "label")
        })
        .map(|node| {
            Diagnostic::new(
                "prompt_on_llm_nodes",
                DiagnosticSeverity::Warning,
                format!(
                    "node '{}' resolves to codergen and should define a non-empty prompt or label",
                    node.node_id
                ),
                Some(&node.node_id),
            )
        })
        .collect()
}

fn attr_text(attr: &DotAttribute) -> String {
    attr.value.to_string()
}

fn has_authored_non_empty_attr(node: &DotNode, key: &str) -> bool {
    node.explicit_attr_keys.contains(key)
        && node
            .attrs
            .get(key)
            .is_some_and(|attr| !attr_text(attr).trim().is_empty())
}

fn resolves_to_codergen(node: &DotNode) -> bool {
    if let Some(attr) = node.attrs.get("type") {
        let explicit = attr_text(attr).trim().to_string();
        if !explicit.is_empty() && KNOWN_HANDLER_TYPES.contains(&explicit.as_str()) {
            return explicit == "codergen";
        }
    }
    if let Some(attr) = node.attrs.get("shape") {
        if let Some(mapped) = shape_handler_type(attr_text(attr).trim()) {
            return mapped == "codergen";
        }
    }
    true
}

fn shape_handler_type(shape: &str) -> Option<&'static str> {
    match shape {
        "Mdiamond" => Some("start"),
        "Msquare" => Some("exit"),
        "box" => Some("codergen"),
        "hexagon" => Some("wait.human"),
        "diamond" => Some("conditional"),
        "component" => Some("parallel"),
        "tripleoctagon" => Some("parallel.fan_in"),
        "parallelogram" => Some("tool"),
        "house" => Some("stack.manager_loop"),
        _ => None,
    }
}
