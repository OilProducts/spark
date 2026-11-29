use std::path::PathBuf;

use attractor_core::{ContextMap, FailureKind, FlowDefinition, Outcome, RawRuntimeEvent};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkerNodeRequest {
    pub run_id: String,
    pub flow: FlowDefinition,
    pub node_id: String,
    pub stage_index: u64,
    pub attempt: u64,
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub context: ContextMap,
    #[serde(default)]
    pub working_dir: PathBuf,
    /// Each agent node's settings, as its run resolved them at launch.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub agent_settings: std::collections::BTreeMap<String, attractor_core::AgentSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_root: Option<RunRootMetadata>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunRootMetadata {
    pub runs_root: spark_common::project::RunsRoot,
    pub project_id: String,
    pub root: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum WorkerFrame {
    #[serde(rename = "result")]
    Result(ResultFrame),
    #[serde(rename = "event")]
    Event(EventFrame),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResultFrame {
    pub outcome: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventFrame {
    pub event: RawRuntimeEvent,
}

/// A worker's node result. The frame is the core `Outcome` itself, so the
/// host reads exactly what the worker's node produced.
pub fn outcome_to_payload(outcome: &Outcome) -> Value {
    serde_json::to_value(outcome).unwrap_or_else(|_| json!({}))
}

pub fn outcome_from_payload(payload: &Value) -> Outcome {
    serde_json::from_value(payload.clone()).unwrap_or_else(|error| {
        Outcome::error(
            FailureKind::Runtime,
            format!("worker returned invalid outcome: {error}"),
            Some(false),
        )
    })
}
