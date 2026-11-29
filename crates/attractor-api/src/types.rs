//! Request and response types of the route surface, and the normalization
//! of their fields.

use std::collections::BTreeMap;
use std::path::PathBuf;

use attractor_core::{ContextMap, ExecutionConfig, FlowDefinition, RunExecutionLock};
use attractor_dsl::{FlowFileText, FlowRoots};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Previews `flow` (JSON), or, without one, the saved flow `flow_name`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PreviewRequest {
    #[serde(default)]
    pub flow: Option<FlowDefinition>,
    #[serde(default)]
    pub flow_name: Option<String>,
    #[serde(default)]
    pub expand_children: bool,
    /// The project whose org flows child previews resolve through.
    #[serde(default)]
    pub project_path: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PreviewServiceConfig {
    pub roots: Option<FlowRoots>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PreviewRouteResponse {
    pub status_code: u16,
    pub content_type: String,
    pub body: Value,
}

impl PreviewRouteResponse {
    pub fn json(status_code: u16, body: Value) -> Self {
        Self {
            status_code,
            content_type: "application/json".to_string(),
            body,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuntimeRouteResponse {
    pub status_code: u16,
    pub content_type: String,
    pub body: Value,
    /// A download's `Content-Disposition` and the file's exact bytes, which
    /// `body` cannot carry.
    #[serde(skip)]
    pub download: Option<(String, Vec<u8>)>,
}

impl RuntimeRouteResponse {
    pub fn json(status_code: u16, body: Value) -> Self {
        Self {
            status_code,
            content_type: "application/json".to_string(),
            body,
            download: None,
        }
    }

    pub fn event_stream(status_code: u16, body: impl Into<String>) -> Self {
        Self {
            status_code,
            content_type: "text/event-stream".to_string(),
            body: Value::String(body.into()),
            download: None,
        }
    }

    pub fn file(
        status_code: u16,
        content_type: impl Into<String>,
        body: impl Into<String>,
    ) -> Self {
        Self {
            status_code,
            content_type: content_type.into(),
            body: Value::String(body.into()),
            download: None,
        }
    }

    pub fn with_not_found_detail(mut self, detail: &str) -> Self {
        if self.status_code == 404 && self.body.get("detail").is_some() {
            self.body = json!({"detail": detail});
        }
        self
    }

    pub fn with_content_type(mut self, content_type: &str) -> Self {
        if self.status_code == 200 {
            self.content_type = content_type.to_string();
        }
        self
    }
}

/// Saves either `flow` (the structured editor) or `files` (the file view:
/// edited and new files of the flow, written exactly as sent, and
/// `deleted_files`); never both.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SaveFlowRequest {
    pub name: String,
    #[serde(default)]
    pub flow: Option<FlowDefinition>,
    #[serde(default)]
    pub files: Option<Vec<FlowFileText>>,
    /// Node files the file view removes; only with `files`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deleted_files: Vec<String>,
    /// The project whose definitions the save writes into.
    #[serde(default)]
    pub project_path: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ContinuePipelineRequest {
    pub start_node: String,
    pub flow_source_mode: String,
    #[serde(default)]
    pub flow_name: Option<String>,
    /// The project whose org flows `flow_name` resolves through.
    #[serde(default)]
    pub project_path: Option<String>,
    #[serde(default)]
    pub working_directory: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub llm_provider: Option<String>,
    #[serde(default)]
    pub llm_profile: Option<String>,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
}

/// Launch-time selection for one node; supplied fields beat the node's own and its role's.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PipelineStartRequest {
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default = "default_working_directory")]
    pub working_directory: String,
    /// The project whose org flows and roles resolve before the bundled
    /// library; none means bundled only. Separate from `working_directory`,
    /// since run worktrees do not contain the org.
    #[serde(default)]
    pub project_path: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub llm_provider: Option<String>,
    #[serde(default)]
    pub llm_profile: Option<String>,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    #[serde(default)]
    pub execution_profile_id: Option<String>,
    #[serde(default)]
    pub flow_name: Option<String>,
    #[serde(default)]
    pub goal: Option<String>,
    /// A name for the run given at launch; it stands in for a generated title.
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub launch_context: Option<ContextMap>,
    /// Per-node execution selections keyed by exact node id.
    #[serde(default)]
    pub node_overrides: Option<BTreeMap<String, NodeOverride>>,
    #[serde(default)]
    pub spec_id: Option<String>,
    #[serde(default)]
    pub plan_id: Option<String>,
    /// When true, execute the pipeline inline and only respond at a terminal
    /// state (the pre-detached behavior). Defaults to detached execution.
    #[serde(default)]
    pub wait: Option<bool>,
}

impl Default for PipelineStartRequest {
    fn default() -> Self {
        Self {
            run_id: None,
            working_directory: default_working_directory(),
            project_path: None,
            model: None,
            llm_provider: None,
            llm_profile: None,
            reasoning_effort: None,
            execution_profile_id: None,
            flow_name: None,
            goal: None,
            title: None,
            launch_context: None,
            node_overrides: None,
            spec_id: None,
            plan_id: None,
            wait: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PipelineSteerRequest {
    pub message: String,
    #[serde(default)]
    pub target_run_id: Option<String>,
    #[serde(default)]
    pub target_node_id: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PipelineMetadataUpdateRequest {
    #[serde(default)]
    pub spec_id: Option<String>,
    #[serde(default)]
    pub plan_id: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HumanAnswerRequest {
    #[serde(default)]
    pub selected_value: String,
    /// Optional free-text note carried alongside the selected route; surfaced
    /// to downstream nodes as the `human.gate.note` context value.
    #[serde(default)]
    pub note: String,
    /// A form question's typed reply, which replaces `selected_value`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub form: Option<spark_common::forms::FormReply>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedContinueFlow {
    pub flow: FlowDefinition,
    #[serde(default)]
    pub flow_definition_json: Option<String>,
    #[serde(default)]
    pub flow_files: Option<attractor_dsl::FlowManifest>,
    #[serde(default)]
    pub flow_name: Option<String>,
    #[serde(default)]
    pub execution_lock: Option<RunExecutionLock>,
    /// The work area of a project the run moves to; none keeps the source's.
    #[serde(default)]
    pub project_work_dir: Option<String>,
    /// The launch's per-node overrides.
    #[serde(default)]
    pub node_overrides: BTreeMap<String, ExecutionConfig>,
    /// The flow's role settings, by node.
    #[serde(default)]
    pub roles: BTreeMap<String, ExecutionConfig>,
    /// The new run's project's model settings and LLM profiles, as captured
    /// context entries.
    #[serde(default)]
    pub captured_settings: ContextMap,
}

fn default_working_directory() -> String {
    "./workspace".to_string()
}

pub(crate) fn validation_error_response(error: impl Into<String>) -> RuntimeRouteResponse {
    RuntimeRouteResponse::json(
        200,
        json!({"status": "validation_error", "error": error.into()}),
    )
}

pub(crate) fn trimmed_option(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

pub(crate) fn absolutize_path(value: &str) -> String {
    let raw = value.trim();
    let path = if raw.is_empty() {
        PathBuf::from(default_working_directory())
    } else {
        PathBuf::from(raw)
    };
    let absolute = if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    normalize_path_string(absolute)
}

fn normalize_path_string(path: PathBuf) -> String {
    path.components()
        .collect::<PathBuf>()
        .to_string_lossy()
        .to_string()
}
