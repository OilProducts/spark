use attractor_core::{DotAttribute, DotGraph, DotValue, DotValueType};

const REASONING_DEFAULT_PROPERTIES: [&str; 5] = [
    "thinking",
    "thinking_budget_tokens",
    "reasoning_mode",
    "reasoning_summary",
    "service_tier",
];

pub trait GraphTransform: std::fmt::Debug + Send + Sync {
    fn apply(&self, graph: &mut DotGraph);
}

#[derive(Debug, Default)]
pub struct TransformPipeline {
    transforms: Vec<Box<dyn GraphTransform>>,
}

impl TransformPipeline {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register<T>(&mut self, transform: T)
    where
        T: GraphTransform + 'static,
    {
        self.transforms.push(Box::new(transform));
    }

    pub fn apply(&self, graph: &DotGraph) -> DotGraph {
        let mut transformed = graph.clone();
        for transform in &self.transforms {
            transform.apply(&mut transformed);
        }
        transformed
    }
}

pub fn build_transform_pipeline() -> TransformPipeline {
    let mut pipeline = TransformPipeline::new();
    pipeline.register(GoalVariableTransform);
    pipeline.register(ReasoningDefaultsTransform);
    pipeline
}

pub fn apply_graph_transforms(graph: &DotGraph) -> DotGraph {
    build_transform_pipeline().apply(graph)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GoalVariableTransform;

impl GraphTransform for GoalVariableTransform {
    fn apply(&self, graph: &mut DotGraph) {
        let goal = graph.goal();
        for node in graph.nodes.values_mut() {
            let Some(prompt_attr) = node.attrs.get("prompt") else {
                continue;
            };
            let DotValue::String(prompt) = &prompt_attr.value else {
                continue;
            };
            let expanded = prompt.replace("$goal", &goal);
            if expanded == *prompt {
                continue;
            }
            let line = prompt_attr.line;
            node.attrs.insert(
                "prompt".to_string(),
                DotAttribute {
                    key: "prompt".to_string(),
                    value: DotValue::String(expanded),
                    value_type: DotValueType::String,
                    line,
                },
            );
        }
    }
}

/// Copies the flow's default reasoning controls onto nodes that do not set them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReasoningDefaultsTransform;

impl GraphTransform for ReasoningDefaultsTransform {
    fn apply(&self, graph: &mut DotGraph) {
        for node in graph.nodes.values_mut() {
            for property in REASONING_DEFAULT_PROPERTIES {
                if node.explicit_attr_keys.contains(property) {
                    continue;
                }
                // A node's own non-budget thinking choice drops an inherited budget.
                if property == "thinking_budget_tokens"
                    && node.explicit_attr_keys.contains("thinking")
                    && node
                        .attrs
                        .get("thinking")
                        .is_some_and(|v| dot_value_text(&v.value) != "budget")
                {
                    node.attrs.remove(property);
                    continue;
                }
                let Some(attr) = graph.graph_attrs.get(property) else {
                    continue;
                };
                let value = dot_value_text(&attr.value).trim().to_string();
                if value.is_empty() {
                    continue;
                }
                node.attrs.insert(
                    property.to_string(),
                    DotAttribute {
                        key: property.to_string(),
                        value: DotValue::String(value),
                        value_type: DotValueType::String,
                        line: attr.line,
                    },
                );
            }
        }
    }
}

fn dot_value_text(value: &DotValue) -> String {
    match value {
        DotValue::Null => String::new(),
        DotValue::String(value) => value.clone(),
        DotValue::Integer(value) => value.to_string(),
        DotValue::Float(value) => value.to_string(),
        DotValue::Boolean(true) => "true".to_string(),
        DotValue::Boolean(false) => "false".to_string(),
    }
}
