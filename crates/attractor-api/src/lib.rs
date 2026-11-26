#![forbid(unsafe_code)]

//! Minimal Attractor API surface for Rust rewrite compatibility milestones.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use attractor_core::{
    ContextMap, ExecutionConfig, FlowDefinition, FlowDiagnostic, LaunchContext, NodeConfig,
    NodeKind, RawRuntimeEvent, RecoveryPolicy, RunExecutionLock, RunRecord,
};
pub use attractor_dsl::NamedFlowSource;
use attractor_dsl::{
    assemble_flow_files, flow_file_list, flow_ref_name, load_flow, merge_execution,
    resolve_flow_roles, validate_flow_definition, validated_flow, write_flow_dir, write_flow_files,
    FlowFileText, FlowRoots, FlowSourceError, BUNDLED_LAYER, FLOW_FILE,
};
pub use attractor_runtime::RunEventObserver;
use attractor_runtime::{
    human_intervention_requested_event, ContinueRunRequest, ExecuteRunRequest, ExecutionStart,
    PipelineExecutor, RunBundle, RunStore, RuntimeControlError, RuntimeControls,
    RuntimeHandlerRunner,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use spark_agent_adapter::{
    CodergenChildInterventionRequest, CodergenChildInterventionResult,
    CodergenSessionInterventionBroker,
};
use spark_common::settings::SparkSettings;

pub type RuntimeHandlerRunnerFactory = Arc<dyn Fn() -> RuntimeHandlerRunner + Send + Sync>;
pub type ContainerCommandRunnerFactory =
    Arc<dyn Fn() -> Box<dyn attractor_execution::ContainerCommandRunner> + Send + Sync>;

const EXECUTION_LOCK_SCOPE_PROJECT: &str = "project";
const EXECUTION_LOCK_CONFLICT_POLICY_QUEUE: &str = "queue";
const EXECUTION_LOCK_STATE_QUEUED: &str = "queued";
const EXECUTION_LOCK_STATE_HOLDING: &str = "holding";
const EXECUTION_LOCK_STATE_RELEASED: &str = "released";
const EXECUTION_LOCK_QUEUE_POLL_INTERVAL: std::time::Duration =
    std::time::Duration::from_millis(200);

/// Tracks run ids with a live executor in this process. Runs execute as
/// threads, so a restart orphans every non-terminal run: its durable state
/// survives but nothing is advancing it. This registry lets cancellation
/// finalize orphans immediately and lets startup recovery skip live runs.
fn live_run_registry() -> &'static std::sync::Mutex<std::collections::HashSet<String>> {
    static REGISTRY: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> =
        std::sync::OnceLock::new();
    REGISTRY.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()))
}

/// Whether this process is executing `run_id` now.
pub fn run_has_live_executor(run_id: &str) -> bool {
    live_run_registry()
        .lock()
        .map(|live| live.contains(run_id))
        .unwrap_or(false)
}

/// RAII registration: present in the registry exactly while the executor
/// runs, including panics.
struct LiveRunGuard(String);

impl LiveRunGuard {
    fn register(run_id: &str) -> Self {
        if let Ok(mut live) = live_run_registry().lock() {
            live.insert(run_id.to_string());
        }
        Self(run_id.to_string())
    }
}

impl Drop for LiveRunGuard {
    fn drop(&mut self) {
        if let Ok(mut live) = live_run_registry().lock() {
            live.remove(&self.0);
        }
    }
}

/// Process-wide execution-lock table. Runs live as threads in this process,
/// so lock lifetime matches run lifetime; each identity holds a FIFO queue
/// of run ids, with the front entry holding the lock.
struct ExecutionLockRegistry {
    queues: std::sync::Mutex<std::collections::HashMap<String, std::collections::VecDeque<String>>>,
    changed: std::sync::Condvar,
}

fn execution_lock_registry() -> &'static ExecutionLockRegistry {
    static REGISTRY: std::sync::OnceLock<ExecutionLockRegistry> = std::sync::OnceLock::new();
    REGISTRY.get_or_init(|| ExecutionLockRegistry {
        queues: std::sync::Mutex::new(std::collections::HashMap::new()),
        changed: std::sync::Condvar::new(),
    })
}

fn resolve_execution_lock(
    spec: &attractor_core::FlowExecutionLock,
    working_directory: &str,
) -> std::result::Result<RunExecutionLock, String> {
    let scope = spec.scope.trim().to_lowercase();
    if scope != EXECUTION_LOCK_SCOPE_PROJECT {
        return Err(format!("Unsupported execution lock scope: {}", spec.scope));
    }
    let key = spec.key.trim().to_string();
    if key.is_empty() {
        return Err("Execution lock key must not be empty.".to_string());
    }
    let conflict_policy = {
        let policy = spec.conflict_policy.trim().to_lowercase();
        if policy.is_empty() {
            EXECUTION_LOCK_CONFLICT_POLICY_QUEUE.to_string()
        } else if policy == EXECUTION_LOCK_CONFLICT_POLICY_QUEUE {
            policy
        } else {
            return Err(format!(
                "Unsupported execution lock conflict policy: {}",
                spec.conflict_policy
            ));
        }
    };
    let scope_path = spark_common::project::repository_scope_path(working_directory);
    let scope_id = spark_common::project::build_project_id(scope_path.to_string_lossy())
        .map_err(|error| format!("Unable to resolve execution lock identity: {error}"))?;
    Ok(RunExecutionLock {
        identity: format!("{scope}:{scope_id}:{key}"),
        scope,
        key,
        conflict_policy,
        state: EXECUTION_LOCK_STATE_QUEUED.to_string(),
        queue_position: None,
    })
}

/// Blocks until `run_id` holds the lock. Returns false when the run was
/// canceled while waiting; the caller must skip execution.
fn acquire_execution_lock(identity: &str, run_id: &str, store: &RunStore) -> bool {
    let registry = execution_lock_registry();
    let mut queues = registry.queues.lock().expect("execution lock registry");
    queues
        .entry(identity.to_string())
        .or_default()
        .push_back(run_id.to_string());
    let mut recorded_position: Option<u64> = None;
    loop {
        let position = queues
            .get(identity)
            .and_then(|queue| queue.iter().position(|entry| entry == run_id))
            .unwrap_or(0) as u64;
        if position == 0 {
            let _ = store.update_run_record(run_id, |record| {
                record.status = "running".to_string();
                if let Some(lock) = record.execution_lock.as_mut() {
                    lock.state = EXECUTION_LOCK_STATE_HOLDING.to_string();
                    lock.queue_position = None;
                }
            });
            return true;
        }
        if recorded_position != Some(position) {
            recorded_position = Some(position);
            let _ = store.update_run_record(run_id, |record| {
                record.status = EXECUTION_LOCK_STATE_QUEUED.to_string();
                if let Some(lock) = record.execution_lock.as_mut() {
                    lock.state = EXECUTION_LOCK_STATE_QUEUED.to_string();
                    lock.queue_position = Some(position);
                }
            });
        }
        let (guard, _) = registry
            .changed
            .wait_timeout(queues, EXECUTION_LOCK_QUEUE_POLL_INTERVAL)
            .expect("execution lock registry");
        queues = guard;
        let canceled = store
            .read_run_bundle(run_id)
            .ok()
            .flatten()
            .and_then(|bundle| bundle.record)
            .map(|record| {
                matches!(
                    attractor_runtime::normalize_run_status(&record.status).as_str(),
                    "cancel_requested" | "canceled"
                )
            })
            .unwrap_or(false);
        if canceled {
            if let Some(queue) = queues.get_mut(identity) {
                queue.retain(|entry| entry != run_id);
                if queue.is_empty() {
                    queues.remove(identity);
                }
            }
            registry.changed.notify_all();
            drop(queues);
            let controls = RuntimeControls::new(store.clone());
            let _ = controls.mark_canceled(run_id, "canceled while queued");
            let _ = store.update_run_record(run_id, |record| {
                if let Some(lock) = record.execution_lock.as_mut() {
                    lock.state = EXECUTION_LOCK_STATE_RELEASED.to_string();
                    lock.queue_position = None;
                }
            });
            return false;
        }
    }
}

fn release_execution_lock(identity: &str, run_id: &str, store: &RunStore) {
    let registry = execution_lock_registry();
    {
        let mut queues = registry.queues.lock().expect("execution lock registry");
        if let Some(queue) = queues.get_mut(identity) {
            queue.retain(|entry| entry != run_id);
            if queue.is_empty() {
                queues.remove(identity);
            }
        }
    }
    registry.changed.notify_all();
    let _ = store.update_run_record(run_id, |record| {
        if let Some(lock) = record.execution_lock.as_mut() {
            lock.state = EXECUTION_LOCK_STATE_RELEASED.to_string();
            lock.queue_position = None;
        }
    });
}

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

/// A launch-given run name is kept to a line's length.
const RUN_TITLE_MAX_CHARS: usize = 120;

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
}

#[derive(Debug, Clone)]
pub struct RuntimeControlService {
    controls: RuntimeControls,
}

impl RuntimeControlService {
    pub fn new(store: RunStore) -> Self {
        Self {
            controls: RuntimeControls::new(store),
        }
    }

    pub fn from_controls(controls: RuntimeControls) -> Self {
        Self { controls }
    }

    pub fn get_checkpoint(&self, pipeline_id: &str) -> RuntimeRouteResponse {
        match self.controls.get_checkpoint(pipeline_id) {
            Ok(checkpoint) => RuntimeRouteResponse::json(
                200,
                json!({"pipeline_id": pipeline_id, "checkpoint": checkpoint}),
            ),
            Err(error) => runtime_error_response(error, "Checkpoint unavailable"),
        }
    }

    pub fn get_context(&self, pipeline_id: &str) -> RuntimeRouteResponse {
        match self.controls.get_context(pipeline_id) {
            Ok(context) => RuntimeRouteResponse::json(
                200,
                json!({"pipeline_id": pipeline_id, "context": context}),
            ),
            Err(error) => runtime_error_response(error, "Checkpoint unavailable"),
        }
    }

    pub fn continue_pipeline(
        &self,
        pipeline_id: &str,
        request: ContinuePipelineRequest,
        resolved_flow: ResolvedContinueFlow,
    ) -> RuntimeRouteResponse {
        let request = ContinueRunRequest {
            source_run_id: pipeline_id.to_string(),
            start_node: request.start_node,
            flow_source_mode: request.flow_source_mode,
            flow_name: request.flow_name.or(resolved_flow.flow_name),
            new_run_id: None,
            flow: resolved_flow.flow,
            flow_definition_json: resolved_flow.flow_definition_json,
            flow_files: resolved_flow.flow_files,
            project_path: request.project_path,
            working_directory: request.working_directory,
            model: request.model,
            llm_provider: request.llm_provider,
            llm_profile: request.llm_profile,
            reasoning_effort: request.reasoning_effort,
            execution_lock: resolved_flow.execution_lock,
            project_work_dir: resolved_flow.project_work_dir,
        };
        match self.controls.continue_from_snapshot(request) {
            Ok(started) => RuntimeRouteResponse::json(200, json!(started)),
            Err(error) => runtime_error_response(error, "Continue failed"),
        }
    }

    pub fn retry_pipeline(&self, pipeline_id: &str) -> RuntimeRouteResponse {
        // Serialize acceptance with executor registration across the affected tree.
        let live = live_run_registry().lock().expect("live run registry");
        self.retry_pipeline_locked(pipeline_id, &live)
    }

    fn retry_pipeline_locked(
        &self,
        pipeline_id: &str,
        live: &std::collections::HashSet<String>,
    ) -> RuntimeRouteResponse {
        let records = match self.controls.store().list_run_records() {
            Ok(records) => records,
            Err(error) => {
                return runtime_error_response(error.into(), "Retry ownership check failed")
            }
        };
        {
            let root = records
                .iter()
                .find(|r| r.run_id == pipeline_id)
                .map(|r| r.root_run_id.as_deref().unwrap_or(&r.run_id));
            if records.iter().any(|r| {
                Some(r.root_run_id.as_deref().unwrap_or(&r.run_id)) == root
                    && live.contains(&r.run_id)
            }) {
                return RuntimeRouteResponse::json(
                    409,
                    json!({"detail": "Retry conflicts with an active executor in the run tree"}),
                );
            }
        }
        match self.controls.prepare_retry(pipeline_id) {
            Ok(prepared) => RuntimeRouteResponse::json(200, json!(prepared)),
            Err(error) => runtime_error_response(error, "Retry failed"),
        }
    }

    pub fn cancel_pipeline(&self, pipeline_id: &str) -> RuntimeRouteResponse {
        match self.controls.request_cancel(pipeline_id) {
            Ok(status) => {
                // Cancellation is cooperative: a live executor observes the
                // request. An orphaned run (its executor died with a previous
                // process) has no observer, so finalize it right here — but
                // only when the request was actually accepted; terminal runs
                // come back with their status unchanged and stay untouched.
                if status.status == "cancel_requested" && !run_has_live_executor(pipeline_id) {
                    if let Ok(final_status) = self.controls.mark_canceled(
                        pipeline_id,
                        "canceled with no executor attached (interrupted by an earlier restart)",
                    ) {
                        return RuntimeRouteResponse::json(
                            200,
                            json!({
                                "status": final_status.status,
                                "pipeline_id": final_status.pipeline_id,
                            }),
                        );
                    }
                }
                RuntimeRouteResponse::json(
                    200,
                    json!({
                        "status": status.status,
                        "pipeline_id": status.pipeline_id,
                    }),
                )
            }
            Err(error) => runtime_error_response(error, "Cancel failed"),
        }
    }

    pub fn pause_pipeline(&self, pipeline_id: &str) -> RuntimeRouteResponse {
        match self.controls.request_pause(pipeline_id) {
            Ok(status) => RuntimeRouteResponse::json(
                200,
                json!({
                    "status": status.status,
                    "pipeline_id": status.pipeline_id,
                }),
            ),
            Err(error) => runtime_error_response(error, "Pause failed"),
        }
    }

    pub fn get_run_detail(&self, pipeline_id: &str) -> RuntimeRouteResponse {
        let store = self.controls.store();
        match store.read_run_bundle(pipeline_id) {
            Ok(Some(bundle)) => {
                let result_available = bundle.paths.result_json().exists();
                match store.list_child_run_bundles(pipeline_id) {
                    Ok(children) => RuntimeRouteResponse::json(
                        200,
                        json!({
                            "pipeline_id": pipeline_id,
                            "record": bundle.record,
                            "checkpoint": bundle.checkpoint,
                            "result_available": result_available,
                            "raw_events": bundle.raw_events,
                            "journal": bundle.journal,
                            "child_runs": child_run_summaries(&children),
                        }),
                    ),
                    Err(error) => {
                        RuntimeRouteResponse::json(500, json!({"detail": error.to_string()}))
                    }
                }
            }
            Ok(None) => RuntimeRouteResponse::json(404, json!({"detail": "Unknown pipeline"})),
            Err(error) => RuntimeRouteResponse::json(500, json!({"detail": error.to_string()})),
        }
    }

    pub fn get_run_journal(
        &self,
        pipeline_id: &str,
        include_children: bool,
    ) -> RuntimeRouteResponse {
        let store = self.controls.store();
        match store.read_run_bundle(pipeline_id) {
            Ok(Some(bundle)) => {
                let child_journals = if include_children {
                    match store.list_child_run_bundles(pipeline_id) {
                        Ok(children) => child_journal_groups(&children),
                        Err(error) => {
                            return RuntimeRouteResponse::json(
                                500,
                                json!({"detail": error.to_string()}),
                            );
                        }
                    }
                } else {
                    Vec::new()
                };
                RuntimeRouteResponse::json(
                    200,
                    json!({
                        "pipeline_id": pipeline_id,
                        "journal": bundle.journal,
                        "child_journals": child_journals,
                    }),
                )
            }
            Ok(None) => RuntimeRouteResponse::json(404, json!({"detail": "Unknown pipeline"})),
            Err(error) => RuntimeRouteResponse::json(500, json!({"detail": error.to_string()})),
        }
    }

    pub fn get_run_events(
        &self,
        pipeline_id: &str,
        include_children: bool,
    ) -> RuntimeRouteResponse {
        let store = self.controls.store();
        match store.read_run_bundle(pipeline_id) {
            Ok(Some(bundle)) => {
                let child_events = if include_children {
                    match store.list_child_run_bundles(pipeline_id) {
                        Ok(children) => child_event_groups(&children),
                        Err(error) => {
                            return RuntimeRouteResponse::json(
                                500,
                                json!({"detail": error.to_string()}),
                            );
                        }
                    }
                } else {
                    Vec::new()
                };
                RuntimeRouteResponse::json(
                    200,
                    json!({
                        "pipeline_id": pipeline_id,
                        "events": bundle.raw_events,
                        "child_events": child_events,
                    }),
                )
            }
            Ok(None) => RuntimeRouteResponse::json(404, json!({"detail": "Unknown pipeline"})),
            Err(error) => RuntimeRouteResponse::json(500, json!({"detail": error.to_string()})),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ExecutionPlacementService {
    settings: SparkSettings,
}

impl ExecutionPlacementService {
    pub fn new(settings: SparkSettings) -> Self {
        Self { settings }
    }

    pub fn get_execution_placement_settings(&self) -> RuntimeRouteResponse {
        RuntimeRouteResponse::json(
            200,
            attractor_execution::public_execution_placement_settings(&self.settings),
        )
    }
}

pub fn execution_placement_settings(settings: &SparkSettings) -> RuntimeRouteResponse {
    RuntimeRouteResponse::json(
        200,
        attractor_execution::public_execution_placement_settings(settings),
    )
}

#[derive(Clone)]
pub struct AttractorApiService {
    settings: SparkSettings,
    runtime_handler_runner_factory: RuntimeHandlerRunnerFactory,
    container_command_runner_factory: Option<ContainerCommandRunnerFactory>,
    run_event_observer: Option<attractor_runtime::RunEventObserver>,
}

impl AttractorApiService {
    pub fn new(settings: SparkSettings) -> Self {
        Self::new_with_runtime_handler_runner_factory(
            settings,
            default_runtime_handler_runner_factory(),
        )
    }

    pub fn new_with_runtime_handler_runner_factory(
        settings: SparkSettings,
        runtime_handler_runner_factory: RuntimeHandlerRunnerFactory,
    ) -> Self {
        Self {
            settings,
            runtime_handler_runner_factory,
            container_command_runner_factory: None,
            run_event_observer: None,
        }
    }

    pub fn with_container_command_runner_factory(
        mut self,
        factory: ContainerCommandRunnerFactory,
    ) -> Self {
        self.container_command_runner_factory = Some(factory);
        self
    }

    pub fn with_run_event_observer(
        mut self,
        observer: attractor_runtime::RunEventObserver,
    ) -> Self {
        self.run_event_observer = Some(observer);
        self
    }

    fn observed_store(&self) -> RunStore {
        let store = RunStore::for_settings(&self.settings);
        match &self.run_event_observer {
            Some(observer) => store.with_run_event_observer(observer.clone()),
            None => store,
        }
    }

    fn observed_node_executor(
        &self,
        selection: attractor_execution::ExecutionProfileSelection,
    ) -> attractor_execution::ContainerizedNodeExecutor {
        let runner = (self.runtime_handler_runner_factory.as_ref())();
        let runner = match &self.run_event_observer {
            Some(observer) => runner.with_run_event_observer(observer.clone()),
            None => runner,
        };
        let executor = attractor_execution::ContainerizedNodeExecutor::new(selection, runner)
            .keep_container_open();
        match &self.container_command_runner_factory {
            Some(factory) => executor.with_boxed_command_runner(factory()),
            None => executor,
        }
    }

    fn recorded_execution_profile(
        &self,
        record: &RunRecord,
    ) -> std::result::Result<attractor_execution::ExecutionProfileSelection, String> {
        let profile_id = record
            .execution_profile_id
            .as_deref()
            .filter(|id| !id.trim().is_empty())
            .ok_or_else(|| "Run record has no execution profile id.".to_string())?;
        let core = spark_storage::settings::read_settings_document(
            &self
                .settings
                .config_dir
                .join(attractor_execution::EXECUTION_PROFILES_FILENAME),
        )
        .map_err(|error| error.to_string())?;
        let configured = spark_storage::settings::execution_profiles_configured(&core.values);
        let selection = attractor_execution::resolve_execution_profile(
            &core.values,
            configured.then_some(profile_id),
            None,
            None,
        )
        .map_err(|error| error.to_string())?;
        if selection.selected_profile_id != profile_id {
            return Err(format!(
                "Recorded execution profile '{profile_id}' does not exist."
            ));
        }
        if selection.profile.mode.as_str() != record.execution_mode
            || selection.profile.image != record.execution_container_image
        {
            return Err(format!(
                "Execution profile '{profile_id}' no longer matches the run record (recorded mode '{}', image {:?}; configured mode '{}', image {:?}).",
                record.execution_mode,
                record.execution_container_image,
                selection.profile.mode.as_str(),
                selection.profile.image,
            ));
        }
        Ok(selection)
    }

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
            .read_run_bundle(run_id)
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
            .read_run_bundle(run_id)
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

    /// Resume a run in a detached thread from its persisted record and checkpoint.
    fn spawn_prepared_resume(
        &self,
        run_id: &str,
        flow: FlowDefinition,
        live: Option<LiveRunGuard>,
    ) -> std::result::Result<(), String> {
        let store = self.observed_store();
        let bundle = store
            .read_run_bundle(run_id)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| format!("Unknown pipeline: {run_id}"))?;
        let record = bundle
            .record
            .ok_or_else(|| format!("Run record unavailable: {run_id}"))?;
        let checkpoint = bundle
            .checkpoint
            .ok_or_else(|| format!("Checkpoint unavailable: {run_id}"))?;
        let execution_selection = match checkpoint
            .context
            .get("internal.execution_profile_snapshot")
        {
            Some(value) => {
                let selection: attractor_execution::ExecutionProfileSelection =
                    serde_json::from_value(value.clone())
                        .map_err(|_| "Invalid captured execution profile.".to_string())?;
                if Some(selection.selected_profile_id.as_str())
                    != record.execution_profile_id.as_deref()
                    || selection.profile.id != selection.selected_profile_id
                    || selection.profile.mode.as_str() != record.execution_mode
                    || selection.profile.image != record.execution_container_image
                {
                    return Err("Captured execution profile does not match the run record.".into());
                }
                selection
            }
            None => self.recorded_execution_profile(&record)?,
        };
        let lock_identity = record
            .execution_lock
            .as_ref()
            .map(|lock| lock.identity.clone());
        let execute_request = ExecuteRunRequest {
            store: store.clone(),
            record,
            flow,
            flow_definition_json: None,
            launch_context: LaunchContext::empty(),
            runtime_context: ContextMap::default(),
            max_steps: None,
            start: ExecutionStart::Resume {
                paths: bundle.paths.clone(),
                checkpoint,
            },
        };
        self.spawn_detached_execution(
            bundle.paths,
            execute_request,
            lock_identity,
            execution_selection,
            live,
        )
    }

    /// If a continue/retry route prepared a run successfully, execute it
    /// detached; failures to launch are persisted on the record so pollers
    /// and the live stream observe them.
    fn execute_prepared_route_response(
        &self,
        response: &RuntimeRouteResponse,
        flow: FlowDefinition,
    ) {
        if response.status_code >= 400 {
            return;
        }
        if response.body.get("status").and_then(Value::as_str) != Some("started") {
            return;
        }
        let Some(run_id) = response.body.get("run_id").and_then(Value::as_str) else {
            return;
        };
        if let Err(error) = self.spawn_prepared_resume(run_id, flow, None) {
            Self::finish_launch_failure(&self.observed_store(), run_id, &error);
        }
    }

    fn finish_launch_failure(store: &RunStore, run_id: &str, error: &str) {
        let Ok(Some(bundle)) = store.read_run_bundle(run_id) else {
            return;
        };
        let current_node = bundle
            .checkpoint
            .as_ref()
            .map(|checkpoint| checkpoint.current_node.as_str())
            .unwrap_or_default();
        let _ = store.update_run_record(run_id, |record| {
            record.status = "failed".to_string();
            record.outcome = Some("failure".to_string());
            record.outcome_reason_code = Some("launch_failed".to_string());
            record.outcome_reason_message = Some(error.to_string());
            record.last_error = error.to_string();
            record.ended_at = Some(attractor_runtime::utc_timestamp());
        });
        let _ = store.append_event(
            &bundle.paths,
            attractor_runtime::runtime_status_event(
                run_id,
                "failed",
                Some("failure".to_string()),
                Some("launch_failed".to_string()),
                Some(error.to_string()),
                Some(error.to_string()),
            ),
        );
        let _ = store.append_event(
            &bundle.paths,
            attractor_runtime::pipeline_failed_event(run_id, current_node, error, 0),
        );
        let result = attractor_runtime::failed_run_result(run_id, error, None);
        let _ = store.write_result(&bundle.paths, &result);
    }

    /// Runs a prepared pipeline on a dedicated background thread, honoring
    /// persisted cancel/pause requests. Executor failures are recorded on the
    /// run record — the launch response has already been sent by the time
    /// they can occur.
    fn spawn_detached_execution(
        &self,
        paths: attractor_runtime::paths::RunRootPaths,
        execute_request: ExecuteRunRequest,
        lock_identity: Option<String>,
        execution_selection: attractor_execution::ExecutionProfileSelection,
        live: Option<LiveRunGuard>,
    ) -> std::result::Result<(), String> {
        let node_executor = self.observed_node_executor(execution_selection);
        let store = execute_request.store.clone();
        let run_id = paths.run_id.clone();
        let live = live.unwrap_or_else(|| LiveRunGuard::register(&run_id));
        std::thread::Builder::new()
            .name(format!("attractor-run-{run_id}"))
            .spawn(move || {
                let _live = live;
                if let Some(identity) = lock_identity.as_deref() {
                    if !acquire_execution_lock(identity, &run_id, &store) {
                        return;
                    }
                }
                let mut executor = PipelineExecutor::with_control(
                    node_executor,
                    attractor_runtime::disk_execution_control(paths),
                );
                let result = executor.execute(execute_request);
                if let Some(identity) = lock_identity.as_deref() {
                    release_execution_lock(identity, &run_id, &store);
                }
                if let Err(error) = result {
                    let message = error.to_string();
                    Self::finish_launch_failure(&store, &run_id, &message);
                }
            })
            .map(|_handle| ())
            .map_err(|error| format!("Unable to spawn run execution thread: {error}"))
    }

    pub fn get_status(&self) -> RuntimeRouteResponse {
        RuntimeRouteResponse::json(
            200,
            json!({
                "status": "idle",
                "outcome": null,
                "outcome_reason_code": null,
                "outcome_reason_message": null,
                "last_error": "",
                "last_working_directory": "",
                "last_model": "",
                "last_completed_nodes": [],
                "last_flow_name": "",
            }),
        )
    }

    pub fn list_runs(&self) -> RuntimeRouteResponse {
        self.list_runs_for_project(None)
    }

    pub fn list_runs_for_project(&self, project_path: Option<&str>) -> RuntimeRouteResponse {
        match list_run_records(&self.settings, project_path) {
            Ok(runs) => RuntimeRouteResponse::json(200, json!({"runs": runs})),
            Err(error) => RuntimeRouteResponse::json(500, json!({"detail": error})),
        }
    }

    /// The roots flows resolve through for `project_path`: its definitions,
    /// then the bundled library; none means bundled only.
    pub fn flow_roots(&self, project_path: Option<&str>) -> FlowRoots {
        flow_roots(&self.settings, project_path)
    }

    pub fn preview(&self, req: PreviewRequest) -> RuntimeRouteResponse {
        let roots = self.flow_roots(req.project_path.as_deref());
        let response = preview_with_config(req, &PreviewServiceConfig { roots: Some(roots) });
        RuntimeRouteResponse {
            status_code: response.status_code,
            content_type: response.content_type,
            body: response.body,
            download: None,
        }
    }

    pub fn list_flows(&self, project_path: Option<&str>) -> RuntimeRouteResponse {
        match self.flow_roots(project_path).list_flow_names() {
            Ok(names) => RuntimeRouteResponse::json(200, json!(names)),
            Err(error) => flow_source_error_response(error),
        }
    }

    /// A flow's files with their exact text, the flow they assemble into
    /// (authored form: roles referenced, not merged), and its layer. Files
    /// that don't assemble answer 422 with their problems, as a refused save
    /// does.
    pub fn get_flow(&self, name: &str, project_path: Option<&str>) -> RuntimeRouteResponse {
        let loaded = self
            .flow_roots(project_path)
            .resolve_flow(name)
            .and_then(|resolved| {
                let texts = attractor_dsl::read_flow_dir_texts(&resolved.path)?;
                let flow = assemble_flow_files(&texts)?;
                Ok((resolved, texts, flow))
            });
        match loaded {
            Ok((resolved, texts, flow)) => {
                // JSON objects here sort their keys, so each step's routes also
                // come as a list in the order written, the order a gate offers them.
                let route_order = flow
                    .nodes
                    .iter()
                    .filter(|(_, node)| node.routes.len() > 1)
                    .map(|(node_id, node)| {
                        (
                            node_id.clone(),
                            json!(node.routes.keys().collect::<Vec<_>>()),
                        )
                    })
                    .collect::<serde_json::Map<_, _>>();
                RuntimeRouteResponse::json(
                    200,
                    json!({
                        "name": resolved.name,
                        "layer": resolved.layer,
                        "files": flow_file_list(texts),
                        "flow": flow,
                        "route_order": route_order,
                    }),
                )
            }
            Err(error) if error.status_code() == 422 => flow_definition_error_response(error),
            Err(error) => flow_source_error_response(error),
        }
    }

    pub fn save_flow(&self, req: SaveFlowRequest) -> RuntimeRouteResponse {
        let _references =
            match spark_storage::settings::lock_profile_references(&self.settings.config_dir) {
                Ok(lock) => lock,
                Err(error) => {
                    return RuntimeRouteResponse::json(500, json!({"detail": error.to_string()}))
                }
            };
        let Some(project_path) = trimmed_option(req.project_path.as_deref()) else {
            return RuntimeRouteResponse::json(
                400,
                json!({"detail": "project_path is required: saves write into a project's definitions."}),
            );
        };
        let roots = self.flow_roots(Some(&project_path));
        let deleted = req.deleted_files;
        let (flow, files) = match (req.flow, req.files) {
            (Some(flow), None) if deleted.is_empty() => match validated_flow(flow) {
                Ok(flow) => (flow, None),
                Err(error) => return flow_definition_error_response(error),
            },
            (None, Some(files)) => match overlay_flow_files(&roots, &req.name, &files, &deleted) {
                Ok(flow) => (flow, Some(files)),
                Err(error) if error.status_code() == 422 => {
                    return flow_definition_error_response(error)
                }
                Err(error) => return flow_source_error_response(error),
            },
            _ => {
                return RuntimeRouteResponse::json(
                    400,
                    json!({"detail": "A flow save takes exactly one of flow or files, and deleted_files only with files."}),
                )
            }
        };
        // Validate the resolved form, so role-provided profiles are checked too.
        let resolved = match resolve_flow_roles(&flow, &roots) {
            Ok(resolved) => resolved,
            Err(error) => return flow_definition_error_response(error),
        };
        if let Err(error) = attractor_dsl::validate_flow_children(&roots, Some(&req.name), &flow) {
            return flow_definition_error_response(error.into());
        }
        if let Err(error) = spark_storage::settings::validate_profile_references(
            &self.settings.config_dir,
            &json!(resolved),
        ) {
            return RuntimeRouteResponse::json(400, json!({"detail": error.to_string()}));
        }
        save_flow_request(&roots, req.name, |dir| match &files {
            Some(files) => write_flow_files(dir, files, &deleted),
            None => write_flow_dir(dir, &flow).map(|_| ()),
        })
    }

    /// Deletes a project's copy of a flow, which reverts it to the bundled
    /// flow of the same name if there is one. Bundled flows are read-only.
    pub fn delete_flow(&self, name: &str, project_path: Option<&str>) -> RuntimeRouteResponse {
        let roots = self.flow_roots(project_path);
        let resolved = match roots.resolve_flow(name) {
            Ok(resolved) => resolved,
            Err(error) => return flow_source_error_response(error),
        };
        if resolved.layer == BUNDLED_LAYER {
            return RuntimeRouteResponse::json(
                409,
                json!({"detail": format!("{} is a bundled flow; bundled flows cannot be deleted.", resolved.name)}),
            );
        }
        // Only a real directory inside `<definitions>/flows` is deleted: no
        // symlinked flow, and no symlinked namespace or flows root leading out.
        let definitions = roots.org.clone().unwrap_or_default();
        let contained = resolved.path.parent().is_some_and(|parent| {
            match (parent.canonicalize(), definitions.canonicalize()) {
                (Ok(parent), Ok(definitions)) => parent.starts_with(definitions.join("flows")),
                _ => false,
            }
        }) && fs::symlink_metadata(&resolved.path).is_ok_and(|meta| meta.is_dir());
        if !contained {
            return RuntimeRouteResponse::json(
                400,
                json!({"detail": format!("{} leads outside the project's flows.", resolved.name)}),
            );
        }
        // Moving the copy into a fresh directory beside it deletes it at
        // once; removing it from there may then fail without undoing that.
        let parent = resolved.path.parent().unwrap_or(Path::new("."));
        let staging = match stage_for_deletion(parent) {
            Ok(staging) => staging,
            Err(error) => return RuntimeRouteResponse::json(500, json!({"detail": error})),
        };
        if let Err(error) = fs::rename(&resolved.path, staging.join("flow")) {
            let _ = fs::remove_dir(&staging);
            return RuntimeRouteResponse::json(500, json!({"detail": error.to_string()}));
        }
        if let Err(error) = fs::remove_dir_all(&staging) {
            eprintln!(
                "Deleted flow {} is left at {}: {error}",
                resolved.name,
                staging.display()
            );
        }
        RuntimeRouteResponse::json(200, json!({"status": "deleted"}))
    }

    pub fn list_llm_profiles(&self) -> RuntimeRouteResponse {
        let path = self.settings.config_dir.join("spark.toml");
        let document = match spark_storage::settings::read_settings_document(&path) {
            Ok(document) => document,
            Err(error) => {
                return RuntimeRouteResponse::json(400, json!({"detail": error.to_string()}))
            }
        };
        match unified_llm_adapter::profiles::parse_llm_profiles(&document.values) {
            Ok(profiles) => RuntimeRouteResponse::json(
                200,
                json!({"profiles": profiles.values().map(|profile| profile.to_public_value(&unified_llm_adapter::profiles::ProcessLlmProfileEnvironment)).collect::<Vec<_>>(), "revision": document.revision}),
            ),
            Err(error) => RuntimeRouteResponse::json(400, json!({"detail": error.to_string()})),
        }
    }

    pub fn get_execution_placement_settings(&self) -> RuntimeRouteResponse {
        execution_placement_settings(&self.settings)
    }

    pub fn start_pipeline(&self, request: PipelineStartRequest) -> RuntimeRouteResponse {
        let store = self.observed_store();
        let wait_for_terminal = request.wait.unwrap_or(false);
        // Runs start only from the files on disk, project org before bundled.
        let Some(flow_name) = trimmed_option(request.flow_name.as_deref()) else {
            return validation_error_response("flow_name is required.");
        };
        let roots = self.flow_roots(request.project_path.as_deref());
        let loaded = match load_flow(&roots, &flow_name) {
            Ok(loaded) => loaded,
            Err(error) if error.diagnostics().is_empty() => {
                return RuntimeRouteResponse::json(
                    200,
                    json!({
                        "status": if error.status_code() == 400 { "validation_error" } else { "failed" },
                        "error": error.detail(),
                    }),
                );
            }
            Err(error) => return flow_definition_validation_response(error),
        };
        let flow_name = loaded.name;
        let flow_files = loaded.manifest;
        // The manifest hashes the files as read; the goal is injected after.
        let mut flow = loaded.flow;
        if let Some(goal) = trimmed_option(request.goal.as_deref()) {
            flow.goal = goal;
        }
        let node_overrides = request.node_overrides.unwrap_or_default();
        if let Err(error) = apply_node_overrides(&mut flow, &node_overrides) {
            return validation_error_response(error);
        }
        let flow = flow.normalize();
        let flow_definition_json = flow.to_canonical_json_string();

        let requested_context = request.launch_context.unwrap_or_default();
        let launch_context = match LaunchContext::new(requested_context.clone()) {
            Ok(launch_context) => launch_context,
            Err(error) => return validation_error_response(error.to_string()),
        };
        let _start_node = match attractor_runtime::resolve_start_node(&flow) {
            Ok(start_node) => start_node,
            Err(error) => return validation_error_response(error.to_string()),
        };

        let run_id = self.reserve_run_id(&store, request.run_id.as_deref());
        let run_id = match run_id {
            Ok(run_id) => run_id,
            Err(error) => return validation_error_response(error),
        };
        let working_directory = absolutize_path(&request.working_directory);
        // The project the flows resolve through; a run's checkout may sit elsewhere.
        let project_path = trimmed_option(request.project_path.as_deref())
            .map(|path| absolutize_path(&path))
            .unwrap_or_else(|| working_directory.clone());
        let execution_lock = match flow
            .execution_lock
            .as_ref()
            .map(|spec| resolve_execution_lock(spec, &project_path))
            .transpose()
        {
            Ok(lock) => lock,
            Err(error) => return validation_error_response(error),
        };
        // One read of the installation document and of the owning project's
        // private row: everything below resolves from this snapshot. Every
        // model/execution default writer holds the profile-reference lock, so
        // holding it here keeps the row unchanged across both reads and the
        // pair is one state of the installation and the project.
        let (core, project_settings) = {
            let _references =
                match spark_storage::settings::lock_profile_references(&self.settings.config_dir) {
                    Ok(lock) => lock,
                    Err(error) => return validation_error_response(error.to_string()),
                };
            let core = match spark_storage::settings::read_settings_document(
                &self.settings.config_dir.join("spark.toml"),
            ) {
                Ok(core) => core,
                Err(error) => return validation_error_response(error.to_string()),
            };
            match spark_storage::ProjectRegistry::new(&self.settings.data_dir)
                .project_settings(&project_path)
            {
                Ok(project_settings) => (core, project_settings),
                Err(error) => return validation_error_response(error.to_string()),
            }
        };
        let profiles = unified_llm_adapter::profiles::parse_llm_profiles(&core.values);
        let (defaults, defaults_source) = match spark_storage::settings::project_model_defaults(
            &self.settings,
            &core,
            &project_settings,
        )
        .map_err(|error| error.to_string())
        .and_then(|defaults| {
            spark_agent_adapter::config::validate_model_settings_with_profiles(
                profiles.as_ref().unwrap_or(&BTreeMap::new()),
                &defaults.0,
            )
            .map(|_| defaults)
        }) {
            Ok(defaults) => defaults,
            Err(error) => return validation_error_response(error),
        };
        let (mut selected_model, _) =
            resolve_launch_model(&flow, request.model.as_deref(), &requested_context);
        let explicit_provider =
            resolve_launch_provider(&flow, request.llm_provider.as_deref(), &requested_context);
        let explicit_profile =
            resolve_launch_profile(&flow, request.llm_profile.as_deref(), &requested_context);
        // Authored selectors keep their precedence. Only a compatible selector can
        // borrow the inherited group's model; a provider switch starts fresh.
        let use_defaults = explicit_provider
            .as_ref()
            .is_none_or(|provider| Some(provider) == defaults.provider.as_ref())
            && explicit_profile
                .as_ref()
                .is_none_or(|profile| Some(profile) == defaults.llm_profile.as_ref());
        let selected_profile = explicit_profile.or_else(|| {
            (explicit_provider.is_none())
                .then(|| defaults.llm_profile.clone())
                .flatten()
        });
        let has_explicit_provider = explicit_provider.is_some();
        let mut selected_provider = explicit_provider
            .or_else(|| {
                selected_profile
                    .is_none()
                    .then(|| defaults.provider.clone())
                    .flatten()
            })
            .unwrap_or_else(|| "codex".to_string());
        if use_defaults && selected_model.is_none() {
            selected_model = defaults.model.clone();
        }
        let display_model = selected_model
            .clone()
            .unwrap_or_else(|| unified_llm_adapter::DISPLAY_MODEL_PLACEHOLDER.to_string());
        let selected_reasoning_effort = resolve_launch_reasoning_effort(
            &flow,
            request.reasoning_effort.as_deref(),
            &requested_context,
            &selected_provider,
        )
        .or_else(|| {
            use_defaults
                .then(|| defaults.reasoning_effort.clone())
                .flatten()
        });
        let mut configuration = match spark_storage::settings::execution_configuration(
            &self.settings.config_dir,
            &core,
            &spark_common::paths::ProcessEnvironment,
        ) {
            Ok(configuration) => configuration,
            Err(error) => return validation_error_response(&error.to_string()),
        };
        configuration.retain_startup_settings(&self.settings);
        let Ok(profiles) = profiles else {
            return validation_error_response(
                "Invalid LLM profiles; check [llm_profiles] in spark.toml.",
            );
        };
        if defaults.llm_profile.is_some()
            && selected_profile == defaults.llm_profile
            && selected_profile
                .as_ref()
                .is_some_and(|id| !profiles.contains_key(id))
        {
            return validation_error_response("Selected default LLM profile does not exist.");
        }
        if let Some(profile) = selected_profile.as_ref().and_then(|id| profiles.get(id)) {
            if !has_explicit_provider {
                selected_provider = profile.provider.clone();
            }
            if selected_model
                .as_ref()
                .is_some_and(|model| !profile.models.contains(model))
            {
                return validation_error_response("Select a model supported by the LLM profile.");
            }
            if selected_model.is_none() && profile.default_model.is_none() {
                return validation_error_response(
                    "Selected LLM profile requires an explicit model.",
                );
            }
        }
        if !node_overrides.is_empty() {
            if let Err(error) = check_overridden_sessions(
                &flow,
                &node_overrides,
                &selected_provider,
                selected_profile.as_deref(),
                selected_model.as_deref(),
            ) {
                return validation_error_response(error);
            }
            // The authored flow passed load_flow; a new diagnostic comes from a patch.
            if let Err(error) = validate_flow_definition(&flow) {
                return flow_definition_validation_response(error.into());
            }
        }
        let diagnostic_payloads = flow_diagnostics_payload(&flow.diagnostics());
        let error_payloads = diagnostic_payloads.clone();
        let execution_selection = match attractor_execution::resolve_execution_profile(
            &core.values,
            request.execution_profile_id.as_deref(),
            project_settings.execution_profile_id.as_deref(),
            None,
        ) {
            Ok(selection) => selection,
            Err(error) => {
                return RuntimeRouteResponse::json(
                    200,
                    json!({
                        "status": "validation_error",
                        "error": error.to_string(),
                        "diagnostics": diagnostic_payloads,
                        "errors": error_payloads,
                    }),
                );
            }
        };
        if execution_selection.profile.mode.as_str() == "native" {
            spark_agent_adapter::config::capture_native_binaries(&mut configuration.agents);
        }
        let execution_metadata = attractor_execution::build_launch_metadata(&execution_selection);

        let project_work_dir =
            match spark_common::project::project_work_dir(&self.settings.data_dir, &project_path) {
                Ok(path) => path,
                Err(error) => {
                    return RuntimeRouteResponse::json(400, json!({"detail": error.to_string()}))
                }
            };
        let mut record = RunRecord::new(&run_id, &working_directory);
        record.flow_name = flow_name.clone();
        record.flow_title = trimmed_option(Some(flow.title.as_str()));
        record.working_directory = working_directory.clone();
        record.project_path = project_path;
        record.model = display_model.clone();
        record.provider = selected_provider.clone();
        record.llm_provider = selected_provider.clone();
        record.llm_profile = selected_profile.clone();
        record.reasoning_effort = selected_reasoning_effort.clone();
        record.thinking = use_defaults.then(|| defaults.thinking.clone()).flatten();
        record.thinking_budget_tokens = use_defaults
            .then(|| defaults.thinking_budget_tokens.clone())
            .flatten();
        record.reasoning_mode = use_defaults
            .then(|| defaults.reasoning_mode.clone())
            .flatten();
        record.reasoning_summary = use_defaults
            .then(|| defaults.reasoning_summary.clone())
            .flatten();

        record.spec_id = trimmed_option(request.spec_id.as_deref());
        record.plan_id = trimmed_option(request.plan_id.as_deref());
        record.root_run_id = Some(run_id.clone());
        record.launch_context = Some(launch_context.values().clone());
        record.first_launch_input = first_launch_input(&flow.inputs, launch_context.values());
        record.title = trimmed_option(request.title.as_deref())
            .map(|title| title.chars().take(RUN_TITLE_MAX_CHARS).collect());
        record.execution_lock = execution_lock.clone();
        record.effective_flow_hash = Some(format!(
            "{:x}",
            Sha256::digest(flow_definition_json.as_bytes())
        ));
        attractor_execution::apply_launch_metadata_to_record(&mut record, &execution_metadata);

        let mut runtime_context = requested_context;
        runtime_context.insert(
            unified_llm_adapter::RUNTIME_LAUNCH_MODEL_KEY.to_string(),
            json!(selected_model.clone().unwrap_or_default()),
        );
        runtime_context.insert(
            unified_llm_adapter::RUNTIME_LAUNCH_PROVIDER_KEY.to_string(),
            json!(selected_provider.clone()),
        );
        runtime_context.insert(
            unified_llm_adapter::RUNTIME_LAUNCH_PROFILE_KEY.to_string(),
            json!(selected_profile.clone().unwrap_or_default()),
        );
        runtime_context.insert(
            unified_llm_adapter::RUNTIME_LAUNCH_REASONING_EFFORT_KEY.to_string(),
            json!(selected_reasoning_effort.clone().unwrap_or_default()),
        );
        runtime_context.insert(
            "internal.model_defaults_snapshot".into(),
            json!({
                "group": defaults, "source": defaults_source, "reasoning_controls": if use_defaults { json!(defaults) } else { json!({}) },
            }),
        );
        configuration.agents.redact_acp_env();
        runtime_context.insert(
            "internal.execution_configuration_snapshot".into(),
            json!(configuration),
        );
        runtime_context.insert("internal.llm_profiles_snapshot".into(), json!(profiles));
        runtime_context.insert(
            "internal.execution_profile_snapshot".into(),
            json!(execution_selection),
        );
        runtime_context.extend(execution_metadata.as_context_updates());
        runtime_context.insert("internal.run_id".to_string(), json!(run_id.clone()));
        runtime_context.insert("internal.root_run_id".to_string(), json!(run_id.clone()));
        runtime_context.insert(
            "internal.run_workdir".to_string(),
            json!(working_directory.clone()),
        );
        // Flows that inspect other runs (e.g. retrospectives) need the runs
        // root from the runtime, not from ambient environment guesses.
        runtime_context.insert(
            "internal.runs_dir".to_string(),
            json!(self
                .settings
                .runs_root()
                .projects_dir()
                .to_string_lossy()
                .to_string()),
        );
        runtime_context.insert(
            attractor_runtime::PROJECT_WORK_DIR_KEY.to_string(),
            json!(project_work_dir.to_string_lossy().to_string()),
        );
        // Subflow children resolve by name through the same roots.
        runtime_context.insert("internal.flow_name".to_string(), json!(flow_name.clone()));
        flow_roots_context(&roots, &mut runtime_context);

        for directory in [Path::new(&working_directory), project_work_dir.as_path()] {
            if let Err(error) = fs::create_dir_all(directory) {
                return RuntimeRouteResponse::json(500, json!({"detail": error.to_string()}));
            }
        }

        // Create the run on disk before responding: the run_id resolves to a
        // real record (and initial journal) the moment the caller sees it.
        let paths = match attractor_runtime::prepare_fresh_run(
            &store,
            &record,
            &flow,
            Some(flow_definition_json),
            Some(flow_files),
            &launch_context,
            &runtime_context,
        ) {
            Ok(paths) => paths,
            Err(error) => {
                return RuntimeRouteResponse::json(500, json!({"detail": error.to_string()}));
            }
        };
        let execute_request = ExecuteRunRequest {
            store: store.clone(),
            record,
            flow: flow.clone(),
            flow_definition_json: None,
            launch_context,
            runtime_context,
            max_steps: None,
            start: ExecutionStart::Prepared {
                paths: paths.clone(),
            },
        };

        let lock_identity = execution_lock.map(|lock| lock.identity);
        let terminal_status = if wait_for_terminal {
            if let Some(identity) = lock_identity.as_deref() {
                if !acquire_execution_lock(identity, &run_id, &store) {
                    return RuntimeRouteResponse::json(
                        200,
                        json!({"status": "canceled", "run_id": run_id.clone()}),
                    );
                }
            }
            let _live = LiveRunGuard::register(&run_id);
            let mut executor = PipelineExecutor::with_control(
                self.observed_node_executor(execution_selection.clone()),
                attractor_runtime::disk_execution_control(paths.clone()),
            );
            let result = executor.execute(execute_request);
            if let Some(identity) = lock_identity.as_deref() {
                release_execution_lock(identity, &run_id, &store);
            }
            match result {
                Ok(result) => result.status,
                Err(error) => {
                    return RuntimeRouteResponse::json(500, json!({"detail": error.to_string()}));
                }
            }
        } else {
            if let Err(error) = self.spawn_detached_execution(
                paths.clone(),
                execute_request,
                lock_identity.clone(),
                execution_selection.clone(),
                None,
            ) {
                let _ = store.update_run_record(&run_id, |record| {
                    record.status = "failed".to_string();
                    record.outcome = Some("failure".to_string());
                    record.outcome_reason_code = Some("run_launch_failed".to_string());
                    record.outcome_reason_message = Some(error.clone());
                    record.ended_at = Some(attractor_runtime::utc_timestamp());
                    record.last_error = error.clone();
                });
                return RuntimeRouteResponse::json(500, json!({"detail": error}));
            }
            "running".to_string()
        };

        let graph_paths = Some(graph_artifact_paths(&paths));
        let execution_metadata_value =
            serde_json::to_value(&execution_metadata).unwrap_or_else(|_| json!({}));
        let execution_lock_value = store
            .read_run_bundle(&run_id)
            .ok()
            .flatten()
            .and_then(|bundle| bundle.record)
            .and_then(|record| record.execution_lock)
            .and_then(|lock| serde_json::to_value(lock).ok())
            .unwrap_or(Value::Null);
        RuntimeRouteResponse::json(
            200,
            start_response_payload(
                execution_lock_value,
                &run_id,
                &working_directory,
                &display_model,
                &selected_provider,
                selected_profile.as_deref(),
                selected_reasoning_effort.as_deref(),
                execution_metadata_value,
                diagnostic_payloads,
                error_payloads,
                graph_paths,
                terminal_status,
            ),
        )
    }

    pub fn get_pipeline(&self, pipeline_id: &str) -> RuntimeRouteResponse {
        let store = RunStore::for_settings(&self.settings);
        match store.read_run_bundle(pipeline_id) {
            Ok(Some(bundle)) => {
                let children = store
                    .list_child_run_bundles(pipeline_id)
                    .unwrap_or_else(|_| Vec::new());
                RuntimeRouteResponse::json(200, pipeline_detail_payload(&bundle, &children))
            }
            Ok(None) => RuntimeRouteResponse::json(404, json!({"detail": "Unknown pipeline"})),
            Err(error) => RuntimeRouteResponse::json(500, json!({"detail": error.to_string()})),
        }
    }

    pub fn get_pipeline_checkpoint(&self, pipeline_id: &str) -> RuntimeRouteResponse {
        RuntimeControlService::new(RunStore::for_settings(&self.settings))
            .get_checkpoint(pipeline_id)
    }

    pub fn get_pipeline_context(&self, pipeline_id: &str) -> RuntimeRouteResponse {
        let controls = RuntimeControls::new(RunStore::for_settings(&self.settings));
        match controls.get_context(pipeline_id) {
            Ok(context) => RuntimeRouteResponse::json(
                200,
                json!({"pipeline_id": pipeline_id, "context": context}),
            ),
            Err(error) => runtime_error_response(error, "Context unavailable"),
        }
    }

    pub fn get_pipeline_result(&self, pipeline_id: &str) -> RuntimeRouteResponse {
        let store = RunStore::for_settings(&self.settings);
        let bundle = match store.read_run_bundle(pipeline_id) {
            Ok(Some(bundle)) => bundle,
            Ok(None) => {
                return RuntimeRouteResponse::json(404, json!({"detail": "Unknown pipeline"}))
            }
            Err(error) => {
                return RuntimeRouteResponse::json(500, json!({"detail": error.to_string()}))
            }
        };
        let status = bundle
            .record
            .as_ref()
            .map(|record| attractor_runtime::normalize_run_status(&record.status))
            .unwrap_or_else(|| "unknown".to_string());
        if matches!(
            status.as_str(),
            "queued" | "running" | "pause_requested" | "cancel_requested"
        ) {
            return RuntimeRouteResponse::json(
                200,
                json!(attractor_core::RunResult::pending(pipeline_id, status)),
            );
        }
        match store.read_result(&bundle.paths) {
            Ok(Some(result)) if result.state != "pending" || !is_terminal_status(&status) => {
                RuntimeRouteResponse::json(200, json!(result))
            }
            Ok(_) if is_terminal_status(&status) => RuntimeRouteResponse::json(
                200,
                json!(attractor_core::RunResult::unavailable(pipeline_id, status)),
            ),
            Ok(Some(result)) => RuntimeRouteResponse::json(200, json!(result)),
            Ok(None) => RuntimeRouteResponse::json(
                200,
                json!(attractor_core::RunResult::pending(pipeline_id, status)),
            ),
            Err(error) => RuntimeRouteResponse::json(500, json!({"detail": error.to_string()})),
        }
    }

    pub fn list_pipeline_artifacts(&self, pipeline_id: &str) -> RuntimeRouteResponse {
        let store = RunStore::for_settings(&self.settings);
        let bundle = match store.read_run_bundle(pipeline_id) {
            Ok(Some(bundle)) => bundle,
            Ok(None) => {
                return RuntimeRouteResponse::json(404, json!({"detail": "Unknown pipeline"}))
            }
            Err(error) => {
                return RuntimeRouteResponse::json(500, json!({"detail": error.to_string()}))
            }
        };
        match store.list_artifacts(&bundle.paths) {
            Ok(artifacts) => RuntimeRouteResponse::json(
                200,
                json!({"pipeline_id": pipeline_id, "artifacts": artifacts}),
            ),
            Err(error) => RuntimeRouteResponse::json(500, json!({"detail": error.to_string()})),
        }
    }

    /// Reads the run's artifact and hands it to `serve`, or answers why not.
    fn with_pipeline_artifact(
        &self,
        pipeline_id: &str,
        artifact_path: &str,
        serve: impl FnOnce(attractor_runtime::RunArtifactFile) -> RuntimeRouteResponse,
    ) -> RuntimeRouteResponse {
        let store = RunStore::for_settings(&self.settings);
        let bundle = match store.read_run_bundle(pipeline_id) {
            Ok(Some(bundle)) => bundle,
            Ok(None) => {
                return RuntimeRouteResponse::json(404, json!({"detail": "Unknown pipeline"}))
            }
            Err(error) => {
                return RuntimeRouteResponse::json(500, json!({"detail": error.to_string()}))
            }
        };
        match store.read_artifact(&bundle.paths, artifact_path) {
            Ok(Some(file)) => serve(file),
            Ok(None) => RuntimeRouteResponse::json(404, json!({"detail": "Artifact not found"})),
            Err(attractor_runtime::RuntimeStorageError::UnsafeArtifactPath { .. }) => {
                RuntimeRouteResponse::json(400, json!({"detail": "Invalid artifact path"}))
            }
            Err(error) => RuntimeRouteResponse::json(500, json!({"detail": error.to_string()})),
        }
    }

    pub fn get_pipeline_artifact_file(
        &self,
        pipeline_id: &str,
        artifact_path: &str,
    ) -> RuntimeRouteResponse {
        self.with_pipeline_artifact(pipeline_id, artifact_path, |file| {
            let content_type = artifact_media_type(&file.absolute_path);
            // HTML and SVG run script when a browser opens them as documents
            // on Spark's origin, so they are only ever served as downloads.
            if content_type.starts_with("text/html") || content_type.starts_with("image/svg+xml") {
                return artifact_attachment(file);
            }
            // ponytail: previews are text only, so a binary image such as a PNG
            // answers 415 here. The run's owner chose to leave passive images
            // as they were rather than add inline image serving, which the
            // Runs UI does not use (it previews via fetch().text()). Add an
            // image/* bytes path when an inline image viewer needs one.
            match String::from_utf8(file.content) {
                Ok(body) => RuntimeRouteResponse::file(200, content_type, body),
                Err(_) => RuntimeRouteResponse::json(
                    415,
                    json!({"detail": "Artifact is not viewable as text"}),
                ),
            }
        })
    }

    /// The artifact's exact bytes, as a download named after its last
    /// segment with only characters safe inside a quoted header value.
    pub fn download_pipeline_artifact(
        &self,
        pipeline_id: &str,
        artifact_path: &str,
    ) -> RuntimeRouteResponse {
        self.with_pipeline_artifact(pipeline_id, artifact_path, artifact_attachment)
    }

    pub fn get_pipeline_journal(
        &self,
        pipeline_id: &str,
        limit: Option<i64>,
        before_sequence: Option<i64>,
    ) -> RuntimeRouteResponse {
        let limit = match normalize_journal_limit(limit) {
            Ok(limit) => limit,
            Err(detail) => return RuntimeRouteResponse::json(400, json!({"detail": detail})),
        };
        let before_sequence = match normalize_before_sequence(before_sequence) {
            Ok(value) => value,
            Err(detail) => return RuntimeRouteResponse::json(400, json!({"detail": detail})),
        };
        let store = RunStore::for_settings(&self.settings);
        let mut entries = match store.read_run_bundle(pipeline_id) {
            Ok(Some(bundle)) => bundle.journal,
            Ok(None) => {
                return RuntimeRouteResponse::json(404, json!({"detail": "Unknown pipeline"}))
            }
            Err(error) => {
                return RuntimeRouteResponse::json(500, json!({"detail": error.to_string()}))
            }
        };
        entries.sort_by(|left, right| right.sequence.cmp(&left.sequence));
        if let Some(before_sequence) = before_sequence {
            entries.retain(|entry| entry.sequence < before_sequence);
        }
        let has_older = entries.len() > limit;
        entries.truncate(limit);
        let oldest_sequence = entries.last().map(|entry| entry.sequence);
        let newest_sequence = entries.first().map(|entry| entry.sequence);
        RuntimeRouteResponse::json(
            200,
            json!({
                "pipeline_id": pipeline_id,
                "entries": entries,
                "oldest_sequence": oldest_sequence,
                "newest_sequence": newest_sequence,
                "has_older": has_older,
            }),
        )
    }

    pub fn get_pipeline_execution_transcript(
        &self,
        pipeline_id: &str,
        node_id: &str,
        stage_index: u64,
        attempt: u64,
    ) -> RuntimeRouteResponse {
        let store = RunStore::for_settings(&self.settings);
        let bundle = match store.read_run_bundle(pipeline_id) {
            Ok(Some(bundle)) => bundle,
            Ok(None) => {
                return RuntimeRouteResponse::json(404, json!({"detail": "Unknown pipeline"}))
            }
            Err(error) => {
                return RuntimeRouteResponse::json(500, json!({"detail": error.to_string()}))
            }
        };
        match store.read_node_execution_transcript(&bundle.paths, node_id, stage_index, attempt) {
            Ok(Some(records)) => RuntimeRouteResponse::json(
                200,
                json!({"run_id": pipeline_id, "node_id": node_id, "stage_index": stage_index, "attempt": attempt, "records": records}),
            ),
            Ok(None) => RuntimeRouteResponse::json(404, json!({"detail": "Unknown execution"})),
            Err(error) => RuntimeRouteResponse::json(500, json!({"detail": error.to_string()})),
        }
    }

    pub fn get_pipeline_execution_events(
        &self,
        pipeline_id: &str,
        node_id: &str,
        stage_index: u64,
        attempt: u64,
    ) -> RuntimeRouteResponse {
        let store = RunStore::for_settings(&self.settings);
        let bundle = match store.read_run_bundle(pipeline_id) {
            Ok(Some(bundle)) => bundle,
            Ok(None) => {
                return RuntimeRouteResponse::json(404, json!({"detail": "Unknown pipeline"}))
            }
            Err(error) => {
                return RuntimeRouteResponse::json(500, json!({"detail": error.to_string()}))
            }
        };
        match store.read_node_execution_events(&bundle.paths, node_id, stage_index, attempt) {
            Ok(Some(events)) => RuntimeRouteResponse::json(
                200,
                json!({"run_id": pipeline_id, "node_id": node_id, "stage_index": stage_index, "attempt": attempt, "events": events}),
            ),
            Ok(None) => RuntimeRouteResponse::json(404, json!({"detail": "Unknown execution"})),
            Err(error) => RuntimeRouteResponse::json(500, json!({"detail": error.to_string()})),
        }
    }

    pub fn get_pipeline_events(
        &self,
        pipeline_id: &str,
        after_sequence: Option<i64>,
    ) -> RuntimeRouteResponse {
        let after_sequence = match normalize_after_sequence(after_sequence) {
            Ok(value) => value,
            Err(detail) => return RuntimeRouteResponse::json(400, json!({"detail": detail})),
        };
        let store = RunStore::for_settings(&self.settings);
        let bundle = match store.read_run_bundle(pipeline_id) {
            Ok(Some(bundle)) => bundle,
            Ok(None) => {
                return RuntimeRouteResponse::json(404, json!({"detail": "Unknown pipeline"}))
            }
            Err(error) => {
                return RuntimeRouteResponse::json(500, json!({"detail": error.to_string()}))
            }
        };
        let Some(after_sequence) = after_sequence else {
            return RuntimeRouteResponse::event_stream(200, "");
        };
        let mut entries = bundle
            .journal
            .into_iter()
            .filter(|entry| entry.sequence > after_sequence)
            .collect::<Vec<_>>();
        entries.sort_by_key(|entry| entry.sequence);
        let mut stream = String::new();
        for entry in entries {
            let payload = serde_json::to_string(&entry)
                .expect("serializing journal entry for SSE cannot fail");
            stream.push_str("data: ");
            stream.push_str(&payload);
            stream.push_str("\n\n");
        }
        RuntimeRouteResponse::event_stream(200, stream)
    }

    pub fn get_pipeline_graph(&self, pipeline_id: &str) -> RuntimeRouteResponse {
        let _ = pipeline_id;
        RuntimeRouteResponse::json(404, json!({"detail": "Graph visualization unavailable"}))
    }

    pub fn get_pipeline_graph_preview(
        &self,
        pipeline_id: &str,
        expand_children: bool,
    ) -> RuntimeRouteResponse {
        let store = RunStore::for_settings(&self.settings);
        let bundle = match store.read_run_bundle(pipeline_id) {
            Ok(Some(bundle)) => bundle,
            Ok(None) => {
                return RuntimeRouteResponse::json(404, json!({"detail": "Unknown pipeline"}))
            }
            Err(error) => {
                return RuntimeRouteResponse::json(500, json!({"detail": error.to_string()}))
            }
        };
        let flow = match store.read_graph_source(&bundle.paths) {
            Ok(Some(flow)) => flow,
            Ok(None) => {
                return RuntimeRouteResponse::json(
                    404,
                    json!({"detail": "Run graph preview unavailable"}),
                );
            }
            Err(error) => {
                return RuntimeRouteResponse::json(500, json!({"detail": error.to_string()}))
            }
        };
        let flow_name = bundle
            .record
            .as_ref()
            .map(|record| record.flow_name.as_str());
        RuntimeRouteResponse::json(
            200,
            flow_preview_payload(
                &flow,
                child_preview_map(
                    &flow,
                    flow_name,
                    expand_children,
                    Some(&self.flow_roots(run_flow_project(&bundle).as_deref())),
                ),
            ),
        )
    }

    pub fn continue_pipeline_route(
        &self,
        pipeline_id: &str,
        mut request: ContinuePipelineRequest,
    ) -> RuntimeRouteResponse {
        let store = RunStore::for_settings(&self.settings);
        let source = match store.read_run_bundle(pipeline_id) {
            Ok(Some(bundle)) => bundle,
            Ok(None) => {
                return RuntimeRouteResponse::json(404, json!({"detail": "Unknown pipeline"}))
            }
            Err(error) => {
                return RuntimeRouteResponse::json(500, json!({"detail": error.to_string()}))
            }
        };
        if source.checkpoint.is_none() {
            return RuntimeRouteResponse::json(404, json!({"detail": "Checkpoint unavailable"}));
        }
        let source_record = source.record.as_ref();
        let mode = request.flow_source_mode.trim().to_lowercase();
        let (flow_name, flow, flow_files, project_path) = if mode == "snapshot" {
            let flow_name = source_record
                .map(|record| record.flow_name.clone())
                .unwrap_or_default();
            // Snapshot mode reuses the stored resolved source, so it keeps the
            // source run's manifest.
            let flow_files = fs::read(
                source
                    .paths
                    .artifacts_dir()
                    .join("flow")
                    .join(attractor_runtime::FLOW_FILES_MANIFEST),
            )
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok());
            match store.read_graph_source(&source.paths) {
                Ok(Some(flow)) => (flow_name, flow, flow_files, None),
                Ok(None) => {
                    return RuntimeRouteResponse::json(
                        200,
                        json!({"status": "failed", "error": "Run graph preview unavailable"}),
                    );
                }
                Err(error) => {
                    return RuntimeRouteResponse::json(500, json!({"detail": error.to_string()}))
                }
            }
        } else if mode == "flow_name" {
            let Some(flow_name) = trimmed_option(request.flow_name.as_deref()) else {
                return RuntimeRouteResponse::json(
                    200,
                    json!({"status": "validation_error", "error": "flow_name is required when flow_source_mode is flow_name."}),
                );
            };
            // The run's own resolution scope when the request names no project.
            let project_path = request
                .project_path
                .clone()
                .or_else(|| run_flow_project(&source));
            match load_flow(&self.flow_roots(project_path.as_deref()), &flow_name) {
                Ok(loaded) => (flow_name, loaded.flow, Some(loaded.manifest), project_path),
                Err(error) => {
                    return RuntimeRouteResponse::json(
                        200,
                        json!({
                            "status": if error.status_code() == 400 { "validation_error" } else { "failed" },
                            "error": error.detail(),
                        }),
                    );
                }
            }
        } else {
            return RuntimeRouteResponse::json(
                200,
                json!({"status": "validation_error", "error": "flow_source_mode must be either snapshot or flow_name."}),
            );
        };
        // Snapshot keeps the source's roots; flow_name moves to the resolved project.
        request.project_path = project_path;
        // The effective flow's lock, keyed to the new run's project as the runtime records it.
        let lock_project = request
            .project_path
            .clone()
            .or_else(|| source_record.map(|record| record.project_path.clone()))
            .and_then(|path| trimmed_option(Some(&path)))
            .or_else(|| trimmed_option(request.working_directory.as_deref()))
            .or_else(|| {
                source_record.and_then(|record| trimmed_option(Some(&record.working_directory)))
            })
            .unwrap_or_default();
        let execution_lock = match flow
            .execution_lock
            .as_ref()
            .map(|spec| resolve_execution_lock(spec, &absolutize_path(&lock_project)))
            .transpose()
        {
            Ok(lock) => lock,
            Err(error) => return validation_error_response(error),
        };
        // A run moved to another project works in that project's area.
        let project_work_dir = match request
            .project_path
            .as_deref()
            .map(|project| {
                let work =
                    spark_common::project::project_work_dir(&self.settings.data_dir, project)
                        .map_err(|error| error.to_string())?;
                fs::create_dir_all(&work).map_err(|error| error.to_string())?;
                Ok::<_, String>(work.to_string_lossy().into_owned())
            })
            .transpose()
        {
            Ok(work) => work,
            Err(detail) => return RuntimeRouteResponse::json(400, json!({"detail": detail})),
        };
        let response = RuntimeControlService::new(self.observed_store()).continue_pipeline(
            pipeline_id,
            request,
            ResolvedContinueFlow {
                flow: flow.clone(),
                flow_definition_json: Some(flow.to_canonical_json_string()),
                flow_files,
                flow_name: Some(flow_name),
                execution_lock,
                project_work_dir,
            },
        );
        self.execute_prepared_route_response(&response, flow);
        response
    }

    pub fn retry_pipeline_route(&self, pipeline_id: &str) -> RuntimeRouteResponse {
        let store = self.observed_store();
        if (self.runtime_handler_runner_factory.as_ref())()
            .child_run_launcher()
            .is_some()
        {
            if attractor_runtime::RuntimeControls::new(store.clone())
                .retry_target(pipeline_id)
                .ok()
                .is_some_and(|target| {
                    let direct_child = store
                        .read_run_meta(pipeline_id)
                        .ok()
                        .flatten()
                        .and_then(|b| b.record)
                        .is_some_and(|r| r.parent_run_id.is_some());
                    let mut child = target.child.as_deref();
                    let mut failed_child = false;
                    while let Some(target) = child {
                        failed_child |= store
                            .read_run_meta(&target.run_id)
                            .ok()
                            .flatten()
                            .and_then(|b| b.record)
                            .is_some_and(|r| {
                                r.status == "failed"
                                    || r.outcome_reason_code.as_deref()
                                        == Some("recovery_decision_required")
                            });
                        child = target.child.as_deref();
                    }
                    direct_child || failed_child
                })
            {
                return RuntimeRouteResponse::json(
                    409,
                    json!({"detail": "retry_custom_child_launcher: the custom launcher is responsible for linked child execution"}),
                );
            }
        }
        let (response, live) = {
            let mut live = live_run_registry().lock().expect("live run registry");
            let response =
                RuntimeControlService::new(store.clone()).retry_pipeline_locked(pipeline_id, &live);
            let reservation = (response.status_code < 400).then(|| {
                live.insert(pipeline_id.to_string());
                LiveRunGuard(pipeline_id.to_string())
            });
            (response, reservation)
        };
        if response.status_code < 400
            && response.body.get("status").and_then(Value::as_str) == Some("started")
        {
            // Retry re-executes the same run from its adjusted checkpoint; the
            // flow comes from the run's stored source snapshot.
            let flow = store
                .read_run_bundle(pipeline_id)
                .ok()
                .flatten()
                .and_then(|bundle| store.read_graph_source(&bundle.paths).ok().flatten());
            match flow {
                Some(flow) => {
                    if let Err(error) = self.spawn_prepared_resume(pipeline_id, flow, live) {
                        Self::finish_launch_failure(&store, pipeline_id, &error);
                    }
                }
                None => {
                    Self::finish_launch_failure(
                        &store,
                        pipeline_id,
                        "Retry could not load the stored run graph source.",
                    );
                }
            }
        }
        response
    }

    pub fn cancel_pipeline_route(&self, pipeline_id: &str) -> RuntimeRouteResponse {
        RuntimeControlService::new(RunStore::for_settings(&self.settings))
            .cancel_pipeline(pipeline_id)
    }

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
        let bundle = match store.read_run_bundle(pipeline_id) {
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
                    .read_run_bundle(run_id)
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

    pub fn patch_pipeline_metadata(
        &self,
        pipeline_id: &str,
        request: PipelineMetadataUpdateRequest,
    ) -> RuntimeRouteResponse {
        let store = RunStore::for_settings(&self.settings);
        let updated = match store.update_run_record(pipeline_id, |record| {
            if let Some(spec_id) = trimmed_option(request.spec_id.as_deref()) {
                record.spec_id = Some(spec_id);
            }
            if let Some(plan_id) = trimmed_option(request.plan_id.as_deref()) {
                record.plan_id = Some(plan_id);
            }
        }) {
            Ok(Some(record)) => record,
            Ok(None) => {
                return RuntimeRouteResponse::json(404, json!({"detail": "Unknown pipeline"}))
            }
            Err(error) => {
                return RuntimeRouteResponse::json(500, json!({"detail": error.to_string()}))
            }
        };
        if let Ok(Some(bundle)) = store.read_run_bundle(pipeline_id) {
            let _ = store.append_event(
                &bundle.paths,
                attractor_runtime::run_metadata_event_with_graph_paths(&updated, &bundle.paths),
            );
        }
        RuntimeRouteResponse::json(200, json!(updated))
    }

    pub fn list_pipeline_questions(&self, pipeline_id: &str) -> RuntimeRouteResponse {
        let store = RunStore::for_settings(&self.settings);
        match store.read_run_bundle(pipeline_id) {
            Ok(Some(bundle)) => {
                let mut questions = pending_pipeline_questions(&bundle);
                let mut parents = vec![pipeline_id.to_string()];
                let mut visited = std::collections::BTreeSet::new();
                while let Some(parent) = parents.pop() {
                    if !visited.insert(parent.clone()) {
                        continue;
                    }
                    match store.list_child_run_bundles(&parent) {
                        Ok(children) => {
                            for child in children {
                                questions.extend(pending_pipeline_questions(&child));
                                parents.push(child.paths.run_id.clone());
                            }
                        }
                        Err(error) => {
                            return RuntimeRouteResponse::json(
                                500,
                                json!({"detail": error.to_string()}),
                            )
                        }
                    }
                }
                RuntimeRouteResponse::json(200, json!({"questions": questions}))
            }
            Ok(None) => RuntimeRouteResponse::json(404, json!({"detail": "Unknown pipeline"})),
            Err(error) => RuntimeRouteResponse::json(500, json!({"detail": error.to_string()})),
        }
    }

    pub fn answer_pipeline_question(
        &self,
        pipeline_id: &str,
        question_id: &str,
        request: HumanAnswerRequest,
    ) -> RuntimeRouteResponse {
        // Observed store: answering must notify the live publisher so the
        // waiting gate resumes and subscribers see run.question_answered.
        let store = self.observed_store();
        let bundle = match store.read_run_bundle(pipeline_id) {
            Ok(Some(bundle)) => bundle,
            Ok(None) => {
                return RuntimeRouteResponse::json(404, json!({"detail": "Unknown pipeline"}));
            }
            Err(error) => {
                return RuntimeRouteResponse::json(500, json!({"detail": error.to_string()}));
            }
        };
        let question = pending_pipeline_questions(&bundle)
            .into_iter()
            .find(|question| {
                question.get("question_id").and_then(Value::as_str) == Some(question_id)
            });
        let Some(question) = question else {
            return RuntimeRouteResponse::json(
                404,
                json!({"detail": "Unknown question for pipeline"}),
            );
        };
        let answer = match (question.get("form"), &request.form) {
            (Some(form), Some(reply)) => {
                if let Err(error) = spark_common::forms::check_reply(&form["schema"], reply) {
                    return validation_error_response(error);
                }
                spark_common::forms::reply_summary(&form["schema"], reply)
            }
            (Some(_), None) => {
                return validation_error_response("This question is a form: reply with an action.");
            }
            (None, Some(_)) => {
                return validation_error_response(
                    "This question takes an answer, not a form reply.",
                );
            }
            (None, None) => request.selected_value.trim().to_string(),
        };
        let answer = answer.as_str();
        if answer.is_empty() {
            return validation_error_response("selected_value is required.");
        }
        // A gate's choices are its declared decisions: an answer naming none
        // of them is rejected and the gate keeps waiting.
        if question.get("origin").and_then(Value::as_str) != Some("agent_clarification") {
            let options = question
                .get("options")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            // Only a declared decision ID is an answer; labels and keys are display.
            let declared = options
                .iter()
                .any(|option| option.get("value").and_then(Value::as_str) == Some(answer));
            if !options.is_empty() && !declared {
                return validation_error_response(format!(
                    "{answer:?} is not one of this gate's choices."
                ));
            }
        }
        let note = Some(request.note.trim().to_string()).filter(|note| !note.is_empty());
        let mut event = attractor_runtime::human_gate_answered_event(
            pipeline_id,
            question_id,
            question
                .get("node_id")
                .and_then(Value::as_str)
                .map(str::to_string),
            question
                .get("flow_name")
                .and_then(Value::as_str)
                .map(str::to_string),
            question
                .get("prompt")
                .and_then(Value::as_str)
                .map(str::to_string),
            answer.to_string(),
            note,
        );
        if let Some(reply) = &request.form {
            event.payload.insert("form_reply".to_string(), json!(reply));
        }
        if question.get("origin").and_then(Value::as_str) == Some("agent_clarification") {
            for key in [
                "origin",
                "clarification_id",
                "agent_request_id",
                "agent_question_id",
                "stage_index",
                "attempt",
            ] {
                if let Some(value) = question.get(key) {
                    event.payload.insert(key.to_string(), value.clone());
                }
            }
        }
        let result = if question.get("origin").and_then(Value::as_str)
            == Some("agent_clarification")
        {
            attractor_runtime::clarification::accept_answer(&store, &bundle.paths, &question, event)
        } else {
            store
                .append_event(&bundle.paths, event)
                .map(|_| ())
                .map_err(|e| e.to_string())
        };
        if let Err(error) = result {
            return RuntimeRouteResponse::json(409, json!({"detail": error}));
        }
        RuntimeRouteResponse::json(
            200,
            json!({"status": "accepted", "pipeline_id": pipeline_id, "question_id": question_id}),
        )
    }

    pub fn reset(&self) -> RuntimeRouteResponse {
        match RunStore::for_settings(&self.settings).delete_all_runs() {
            Ok(()) => RuntimeRouteResponse::json(200, json!({"status": "reset"})),
            Err(error) => RuntimeRouteResponse::json(500, json!({"detail": error.to_string()})),
        }
    }

    /// Dispatches an in-process request, whose body is JSON.
    pub fn dispatch(&self, method: &str, path: &str, body: &str) -> RuntimeRouteResponse {
        dispatch_attractor_route(self, method, path, body, true)
    }

    fn reserve_run_id(&self, store: &RunStore, requested: Option<&str>) -> Result<String, String> {
        if let Some(requested) = trimmed_option(requested) {
            return match store.find_run_root(&requested) {
                Ok(Some(_)) => Err(format!("Run id already exists: {requested}")),
                Ok(None) => Ok(requested),
                Err(error) => Err(error.to_string()),
            };
        }
        for _ in 0..100 {
            let run_id = generated_run_id();
            match store.find_run_root(&run_id) {
                Ok(Some(_)) => continue,
                Ok(None) => return Ok(run_id),
                Err(error) => return Err(error.to_string()),
            }
        }
        Err("Unable to allocate run id".to_string())
    }
}

pub fn handle_attractor_request(
    method: &str,
    path: &str,
    body: &str,
    settings: SparkSettings,
) -> RuntimeRouteResponse {
    AttractorApiService::new(settings).dispatch(method, path, body)
}

pub fn handle_attractor_request_with_runtime_handler_runner_factory(
    method: &str,
    path: &str,
    body: &str,
    settings: SparkSettings,
    runtime_handler_runner_factory: RuntimeHandlerRunnerFactory,
) -> RuntimeRouteResponse {
    AttractorApiService::new_with_runtime_handler_runner_factory(
        settings,
        runtime_handler_runner_factory,
    )
    .dispatch(method, path, body)
}

/// An HTTP request; `json_body` says whether it declared a JSON media type,
/// which the routes that parse a JSON body require.
pub fn handle_attractor_request_with_options(
    method: &str,
    path: &str,
    body: &str,
    json_body: bool,
    settings: SparkSettings,
    runtime_handler_runner_factory: RuntimeHandlerRunnerFactory,
    run_event_observer: Option<attractor_runtime::RunEventObserver>,
) -> RuntimeRouteResponse {
    let service = AttractorApiService::new_with_runtime_handler_runner_factory(
        settings,
        runtime_handler_runner_factory,
    );
    let service = match run_event_observer {
        Some(observer) => service.with_run_event_observer(observer),
        None => service,
    };
    dispatch_attractor_route(&service, method, path, body, json_body)
}

pub fn default_runtime_handler_runner_factory() -> RuntimeHandlerRunnerFactory {
    Arc::new(RuntimeHandlerRunner::new)
}

pub fn rust_llm_runtime_handler_runner_factory(
    client: unified_llm_adapter::Client,
) -> RuntimeHandlerRunnerFactory {
    Arc::new(move || {
        RuntimeHandlerRunner::new()
            .with_rust_llm_client(client.clone())
            // Real deployments block human gates until answered; the default
            // factory (tests) keeps skip semantics.
            .with_blocking_human_gates()
    })
}

pub fn preview(req: PreviewRequest) -> PreviewRouteResponse {
    preview_with_config(req, &PreviewServiceConfig::default())
}

pub fn preview_with_roots(req: PreviewRequest, roots: &FlowRoots) -> PreviewRouteResponse {
    preview_with_config(
        req,
        &PreviewServiceConfig {
            roots: Some(roots.clone()),
        },
    )
}

pub fn preview_with_config(
    req: PreviewRequest,
    config: &PreviewServiceConfig,
) -> PreviewRouteResponse {
    let flow = match (req.flow, req.flow_name.as_deref(), config.roots.as_ref()) {
        (Some(flow), _, _) => validated_flow(flow),
        (None, Some(name), Some(roots)) => {
            roots.read_named_flow_source(name).map(|source| source.flow)
        }
        (None, Some(_), None) => Err(FlowSourceError::new(
            400,
            "Previewing a saved flow needs flow roots.",
        )),
        (None, None, _) => {
            return PreviewRouteResponse::json(
                400,
                json!({"detail": "A preview takes flow, or flow_name to preview a saved flow."}),
            )
        }
    };
    // Subflows check against their effective children, as at save and launch.
    let flow = match (flow, config.roots.as_ref()) {
        (Ok(flow), Some(roots)) => {
            attractor_dsl::validate_flow_children(roots, req.flow_name.as_deref(), &flow)
                .map(|_| flow)
                .map_err(FlowSourceError::from)
        }
        (flow, _) => flow,
    };
    match flow {
        Ok(flow) => PreviewRouteResponse::json(
            200,
            flow_preview_payload(
                &flow,
                child_preview_map(
                    &flow,
                    req.flow_name.as_deref(),
                    req.expand_children,
                    config.roots.as_ref(),
                ),
            ),
        ),
        Err(error) => PreviewRouteResponse::json(200, flow_definition_validation_payload(&error)),
    }
}

/// The roots flows resolve through for `project_path` (none: bundled only).
pub fn flow_roots(settings: &SparkSettings, project_path: Option<&str>) -> FlowRoots {
    let project = project_path
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(Path::new);
    FlowRoots::new(settings.bundled_dir(), project)
}

/// The project a run's flows resolve through. `record.project_path` is always
/// set (it keys the run's storage), so only a run that started with an org
/// root resolves through it; others stay bundled only.
fn run_flow_project(bundle: &RunBundle) -> Option<String> {
    let record = bundle.record.as_ref()?;
    match &bundle.checkpoint {
        Some(checkpoint) if !checkpoint.context.contains_key("internal.org_root") => None,
        _ => Some(record.project_path.clone()),
    }
}

/// Run context for subflow resolution: the org root (when the run has a
/// project) and the bundled root.
fn flow_roots_context(roots: &FlowRoots, context: &mut ContextMap) {
    if let Some(org) = roots.org.as_ref() {
        context.insert(
            "internal.org_root".to_string(),
            json!(org.to_string_lossy().to_string()),
        );
    }
    context.insert(
        "internal.bundled_root".to_string(),
        json!(roots.bundled.to_string_lossy().to_string()),
    );
}

/// A preview response reporting a flow that failed to load.
pub fn flow_source_error_preview(error: &FlowSourceError) -> PreviewRouteResponse {
    PreviewRouteResponse::json(200, flow_definition_validation_payload(error))
}

pub fn handle_preview_request(
    method: &str,
    path: &str,
    body: &str,
    config: &PreviewServiceConfig,
) -> PreviewRouteResponse {
    if method != "POST" || normalize_attractor_path(path) != "/preview" {
        return PreviewRouteResponse::json(404, json!({"detail": "Not Found"}));
    }
    let req = match serde_json::from_str::<PreviewRequest>(body) {
        Ok(req) => req,
        Err(error) => {
            return PreviewRouteResponse::json(
                400,
                json!({"detail": format!("Invalid preview request JSON: {error}")}),
            );
        }
    };
    preview_with_config(req, config)
}

fn unsupported_media_type() -> RuntimeRouteResponse {
    RuntimeRouteResponse::json(
        415,
        json!({"detail": "Expected Content-Type: application/json."}),
    )
}

fn dispatch_attractor_route(
    service: &AttractorApiService,
    method: &str,
    path: &str,
    body: &str,
    json_body: bool,
) -> RuntimeRouteResponse {
    let method = method.to_ascii_uppercase();
    let (path, query) = split_attractor_path_query(path);
    match (method.as_str(), path.as_str()) {
        ("POST", "/pipelines" | "/preview" | "/api/flows") if !json_body => {
            unsupported_media_type()
        }
        ("GET", "/status") => service.get_status(),
        ("GET", "/runs") => {
            service.list_runs_for_project(query_string(&query, "project_path").as_deref())
        }
        ("POST", "/pipelines") => match serde_json::from_str::<PipelineStartRequest>(body) {
            Ok(mut req) => {
                // Only the workspace sets a run's owner conversation, from the
                // conversation that launches it.
                if let Some(context) = req.launch_context.as_mut() {
                    context.remove("context.spark_owner");
                }
                service.start_pipeline(req)
            }
            Err(error) => RuntimeRouteResponse::json(
                400,
                json!({"detail": format!("Invalid pipeline start request JSON: {error}")}),
            ),
        },
        ("POST", "/reset") => service.reset(),
        ("POST", "/preview") => match serde_json::from_str::<PreviewRequest>(body) {
            Ok(req) => service.preview(req),
            Err(error) => RuntimeRouteResponse::json(
                400,
                json!({"detail": format!("Invalid preview request JSON: {error}")}),
            ),
        },
        ("GET", "/api/flows") => {
            service.list_flows(query_string(&query, "project_path").as_deref())
        }
        ("POST", "/api/flows") => match serde_json::from_str::<SaveFlowRequest>(body) {
            Ok(req) => service.save_flow(req),
            Err(error) => RuntimeRouteResponse::json(
                400,
                json!({"detail": format!("Invalid flow save request JSON: {error}")}),
            ),
        },
        ("GET", "/api/llm-profiles") => service.list_llm_profiles(),
        ("GET", "/api/execution-placement-settings") => service.get_execution_placement_settings(),
        ("GET" | "DELETE", path) if path.starts_with("/api/flows/") => {
            let encoded = path.trim_start_matches("/api/flows/");
            let Ok(flow_name) = percent_decode_path(encoded) else {
                return RuntimeRouteResponse::json(
                    400,
                    json!({"detail": format!("Invalid flow name in path: {encoded}")}),
                );
            };
            let project_path = query_string(&query, "project_path");
            if method == "GET" {
                service.get_flow(&flow_name, project_path.as_deref())
            } else {
                service.delete_flow(&flow_name, project_path.as_deref())
            }
        }
        _ if path.starts_with("/pipelines/") => {
            dispatch_pipeline_route(service, &method, &path, &query, body, json_body)
        }
        _ => RuntimeRouteResponse::json(404, json!({"detail": "Not Found"})),
    }
}

fn normalize_attractor_path(path: &str) -> String {
    let path = path.split('?').next().unwrap_or(path);
    let path = if path == "/attractor" {
        "/"
    } else if let Some(rest) = path.strip_prefix("/attractor/") {
        return format!("/{rest}");
    } else {
        path
    };
    path.to_string()
}

fn split_attractor_path_query(path: &str) -> (String, String) {
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    (normalize_attractor_path(path), query.to_string())
}

fn dispatch_pipeline_route(
    service: &AttractorApiService,
    method: &str,
    path: &str,
    query: &str,
    body: &str,
    json_body: bool,
) -> RuntimeRouteResponse {
    let remainder = path.trim_start_matches("/pipelines/");
    let (pipeline_id, subpath) = remainder.split_once('/').unwrap_or((remainder, ""));
    if pipeline_id.trim().is_empty() {
        return RuntimeRouteResponse::json(404, json!({"detail": "Not Found"}));
    }
    let answer = subpath.starts_with("questions/") && subpath.ends_with("/answer");
    match (method, subpath) {
        ("POST", "continue" | "steer") | ("PATCH", "metadata") if !json_body => {
            unsupported_media_type()
        }
        ("POST", _) if answer && !json_body => unsupported_media_type(),
        ("GET", "") => service.get_pipeline(pipeline_id),
        ("GET", "checkpoint") => service.get_pipeline_checkpoint(pipeline_id),
        ("GET", "context") => service.get_pipeline_context(pipeline_id),
        ("GET", "result") => service.get_pipeline_result(pipeline_id),
        ("GET", "artifacts") => service.list_pipeline_artifacts(pipeline_id),
        ("GET", subpath) if subpath.starts_with("artifacts/") => {
            match percent_decode_path(subpath.strip_prefix("artifacts/").unwrap_or(subpath)) {
                Ok(artifact_path) => match query_string(query, "download").as_deref() {
                    Some("1" | "true") => {
                        service.download_pipeline_artifact(pipeline_id, &artifact_path)
                    }
                    _ => service.get_pipeline_artifact_file(pipeline_id, &artifact_path),
                },
                Err(()) => {
                    RuntimeRouteResponse::json(400, json!({"detail": "Invalid artifact path"}))
                }
            }
        }
        ("GET", "journal") => service.get_pipeline_journal(
            pipeline_id,
            query_i64(query, "limit"),
            query_i64(query, "before_sequence"),
        ),
        ("GET", subpath) if subpath.starts_with("executions/") => {
            let parts = subpath.split('/').collect::<Vec<_>>();
            if parts.len() != 4 {
                RuntimeRouteResponse::json(404, json!({"detail": "Not Found"}))
            } else {
                let node_id = percent_decode_path(parts[1]).ok();
                let identity = parts[2].split_once('-').and_then(|(stage, attempt)| {
                    Some((stage.parse::<u64>().ok()?, attempt.parse::<u64>().ok()?))
                });
                match (node_id, identity, parts[3]) {
                    (Some(node_id), Some((stage_index, attempt)), "transcript") => service
                        .get_pipeline_execution_transcript(
                            pipeline_id,
                            &node_id,
                            stage_index,
                            attempt,
                        ),
                    (Some(node_id), Some((stage_index, attempt)), "events") => service
                        .get_pipeline_execution_events(pipeline_id, &node_id, stage_index, attempt),
                    _ => RuntimeRouteResponse::json(404, json!({"detail": "Not Found"})),
                }
            }
        }
        ("GET", "events") => match query_i64_strict(
            query,
            "after_sequence",
            "after_sequence must be zero or greater",
        ) {
            Ok(after_sequence) => service.get_pipeline_events(pipeline_id, after_sequence),
            Err(detail) => RuntimeRouteResponse::json(400, json!({"detail": detail})),
        },
        ("GET", "graph") => service.get_pipeline_graph(pipeline_id),
        ("GET", "graph-preview") => service.get_pipeline_graph_preview(
            pipeline_id,
            query_bool(query, "expand_children").unwrap_or(false),
        ),
        ("GET", "questions") => service.list_pipeline_questions(pipeline_id),
        ("POST", "continue") => match serde_json::from_str::<ContinuePipelineRequest>(body) {
            Ok(req) => service.continue_pipeline_route(pipeline_id, req),
            Err(error) => RuntimeRouteResponse::json(
                400,
                json!({"detail": format!("Invalid pipeline continue request JSON: {error}")}),
            ),
        },
        ("POST", "retry") => service.retry_pipeline_route(pipeline_id),
        ("POST", "cancel") => service.cancel_pipeline_route(pipeline_id),
        ("POST", "steer") => match serde_json::from_str::<PipelineSteerRequest>(body) {
            Ok(req) => service.steer_pipeline_route(pipeline_id, req),
            Err(error) => RuntimeRouteResponse::json(
                400,
                json!({"detail": format!("Invalid pipeline steer request JSON: {error}")}),
            ),
        },
        ("PATCH", "metadata") => {
            match serde_json::from_str::<PipelineMetadataUpdateRequest>(body) {
                Ok(req) => service.patch_pipeline_metadata(pipeline_id, req),
                Err(error) => RuntimeRouteResponse::json(
                    400,
                    json!({"detail": format!("Invalid pipeline metadata request JSON: {error}")}),
                ),
            }
        }
        ("POST", subpath) if answer => {
            let question_id = subpath
                .trim_start_matches("questions/")
                .trim_end_matches("/answer");
            match serde_json::from_str::<HumanAnswerRequest>(body) {
                Ok(req) => service.answer_pipeline_question(pipeline_id, question_id, req),
                Err(error) => RuntimeRouteResponse::json(
                    400,
                    json!({"detail": format!("Invalid human answer request JSON: {error}")}),
                ),
            }
        }
        _ => RuntimeRouteResponse::json(404, json!({"detail": "Not Found"})),
    }
}

/// Writes the changed files of a flow into the project's definitions.
/// Saving a bundled flow the project lacks first copies it there.
fn save_flow_request(
    roots: &FlowRoots,
    name: String,
    write: impl FnOnce(&Path) -> std::result::Result<(), FlowSourceError>,
) -> RuntimeRouteResponse {
    let name = match attractor_dsl::normalize_flow_name(&name) {
        Ok(name) => name,
        Err(error) => return flow_source_error_response(error),
    };
    let flows_dir = roots
        .org
        .as_ref()
        .expect("roots for a project have an org")
        .join("flows");
    let flow_path = match roots.org_flow_path(&name) {
        Ok(Some(path)) => path,
        Ok(None) => unreachable!("roots for a project have an org"),
        Err(error) => return flow_source_error_response(error),
    };
    // A flow directory holds only its own files: never turn a folder of
    // flows into a flow, or nest a flow inside another.
    let folder_of_flows = !flow_path.join(FLOW_FILE).is_file()
        && fs::read_dir(&flow_path).is_ok_and(|mut entries| entries.next().is_some());
    let inside_flow = flow_path
        .ancestors()
        .skip(1)
        .take_while(|dir| *dir != flows_dir)
        .any(|dir| dir.join(FLOW_FILE).is_file());
    if folder_of_flows || inside_flow {
        return RuntimeRouteResponse::json(
            409,
            json!({"detail": format!("{name} is not a flow directory: it holds other flows or sits inside one.")}),
        );
    }
    // The first save of a bundled flow edits a copy of it.
    if !flow_path.join(FLOW_FILE).is_file() {
        let bundled = FlowRoots::new(roots.bundled.clone(), None)
            .find_flow(&name)
            .ok()
            .flatten();
        if let Some(bundled) = bundled {
            if let Err(error) = copy_flow_files(&bundled.path, &flow_path) {
                return RuntimeRouteResponse::json(500, json!({"detail": error}));
            }
        }
    }
    if let Err(error) = write(&flow_path) {
        return flow_source_error_response(error);
    }
    RuntimeRouteResponse::json(
        200,
        json!({
            "status": "saved",
            "name": name,
        }),
    )
}

/// The flow `files` make when laid over the current files of the flow
/// `name`, less its `deleted` node files. A file the flow lacks is a new
/// node file, named as a plain `<node>.md` in the flow's directory.
fn overlay_flow_files(
    roots: &FlowRoots,
    name: &str,
    files: &[FlowFileText],
    deleted: &[String],
) -> std::result::Result<FlowDefinition, FlowSourceError> {
    let mut texts = attractor_dsl::read_flow_dir_texts(&roots.resolve_flow(name)?.path)?;
    for file in deleted {
        if file == FLOW_FILE || texts.remove(file).is_none() {
            return Err(FlowSourceError::new(
                422,
                format!("{file} is not a node file of flow {name}, so it can't be deleted."),
            ));
        }
    }
    for file in files {
        if let Some(text) = texts.get_mut(&file.name) {
            text.clone_from(&file.content);
            continue;
        }
        let plain = file.name.len() > ".md".len()
            && file.name.ends_with(".md")
            && !file.name.starts_with('.')
            && !file.name.contains(['/', '\\'])
            && !attractor_dsl::RESERVED_FILES.contains(&file.name.as_str());
        if !plain {
            return Err(FlowSourceError::new(
                422,
                format!(
                    "{} can't be a file of flow {name}: name a node file <node>.md, such as review.md.",
                    file.name
                ),
            ));
        }
        // Case-insensitive filesystems would write it over its namesake.
        if texts
            .keys()
            .any(|existing| existing.eq_ignore_ascii_case(&file.name))
        {
            return Err(FlowSourceError::new(
                422,
                format!("Flow {name} already has a file named {}.", file.name),
            ));
        }
        texts.insert(file.name.clone(), file.content.clone());
    }
    assemble_flow_files(&texts)
}

/// A new, empty `.spark-deleting-*` directory in `parent`, on the deleted
/// flow's filesystem and skipped by flow enumeration, kept when its handle
/// drops.
fn stage_for_deletion(parent: &Path) -> std::result::Result<PathBuf, String> {
    tempfile::Builder::new()
        .prefix(".spark-deleting-")
        .tempdir_in(parent)
        .map(tempfile::TempDir::keep)
        .map_err(|error| format!("Unable to stage in {}: {error}", parent.display()))
}

/// Makes `target`'s flow files exactly `source`'s: copies each and removes
/// any other flow file.
fn copy_flow_files(source: &Path, target: &Path) -> std::result::Result<(), String> {
    let texts =
        attractor_dsl::read_flow_dir_texts(source).map_err(|error| error.detail().to_string())?;
    fs::create_dir_all(target).map_err(|error| error.to_string())?;
    for entry in fs::read_dir(target).map_err(|error| error.to_string())? {
        let path = entry.map_err(|error| error.to_string())?.path();
        let file = path.file_name().unwrap_or_default().to_string_lossy();
        if file.ends_with(".md")
            && !texts.contains_key(file.as_ref())
            && !attractor_dsl::RESERVED_FILES.contains(&file.as_ref())
            && path.is_file()
        {
            fs::remove_file(&path).map_err(|error| error.to_string())?;
        }
    }
    texts.into_iter().try_for_each(|(file, text)| {
        fs::write(target.join(file), text).map_err(|error| error.to_string())
    })
}

fn flow_definition_error_response(error: FlowSourceError) -> RuntimeRouteResponse {
    RuntimeRouteResponse::json(
        422,
        json!({
            "detail": flow_definition_validation_payload(&error)
        }),
    )
}

fn flow_source_error_response(error: FlowSourceError) -> RuntimeRouteResponse {
    RuntimeRouteResponse::json(error.status_code(), json!({"detail": error.detail()}))
}

fn default_working_directory() -> String {
    "./workspace".to_string()
}

/// Patches each named `agent_task` node; a supplied field beats the node's own
/// value and its role's, which the loader has already merged into `execution`.
fn apply_node_overrides(
    flow: &mut FlowDefinition,
    overrides: &BTreeMap<String, NodeOverride>,
) -> Result<(), String> {
    for (node_id, patch) in overrides {
        let Some(node) = flow.nodes.get_mut(node_id) else {
            return Err(format!("node_overrides names unknown node '{node_id}'"));
        };
        if node.kind != NodeKind::AgentTask {
            return Err(format!(
                "node_overrides target '{node_id}' is {}; only agent_task nodes can be overridden",
                node.kind.as_str()
            ));
        }
        // The resolvers skip blanks, which would fall through to a lower-precedence value.
        for (field, value) in [
            ("llm_model", &patch.llm_model),
            ("llm_provider", &patch.llm_provider),
            ("llm_profile", &patch.llm_profile),
            ("reasoning_effort", &patch.reasoning_effort),
        ] {
            if value
                .as_deref()
                .is_some_and(|value| value.trim().is_empty())
            {
                return Err(format!(
                    "node_overrides.{node_id}.{field} must not be blank"
                ));
            }
        }
        let patch = ExecutionConfig {
            llm_model: patch.llm_model.clone(),
            llm_provider: patch.llm_provider.clone(),
            llm_profile: patch.llm_profile.clone(),
            reasoning_effort: patch.reasoning_effort.clone(),
            ..ExecutionConfig::default()
        };
        node.execution = merge_execution(Some(patch), node.execution.take());
    }
    Ok(())
}

/// A shared session continues one provider session, so once a member is
/// overridden every member must resolve to the same provider, profile and
/// model settings: the node's value, else the run-wide one, as codergen does.
fn check_overridden_sessions(
    flow: &FlowDefinition,
    overrides: &BTreeMap<String, NodeOverride>,
    provider: &str,
    profile: Option<&str>,
    model: Option<&str>,
) -> Result<(), String> {
    for (session, members) in flow.sessions() {
        if !members.iter().any(|id| overrides.contains_key(id)) {
            continue;
        }
        let settings = members
            .iter()
            .map(|id| {
                let execution = flow.nodes[id].execution.clone().unwrap_or_default();
                let provider = trimmed_option(execution.llm_provider.as_deref())
                    .unwrap_or_else(|| provider.trim().to_string())
                    .to_lowercase();
                let profile = trimmed_option(execution.llm_profile.as_deref())
                    .or_else(|| trimmed_option(profile));
                let model = trimmed_option(execution.llm_model.as_deref())
                    .or_else(|| trimmed_option(model));
                (id, (provider, profile, model))
            })
            .collect::<Vec<_>>();
        if settings.iter().all(|(_, member)| *member == settings[0].1) {
            continue;
        }
        let listed = settings
            .iter()
            .map(|(id, (provider, profile, model))| {
                format!(
                    "{id}={provider}/{}/{}",
                    profile.as_deref().unwrap_or("-"),
                    model.as_deref().unwrap_or("default")
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "session '{session}' members must use the same provider, profile and model: {listed}; set the same values on every member through node_overrides"
        ));
    }
    Ok(())
}

fn validation_error_response(error: impl Into<String>) -> RuntimeRouteResponse {
    RuntimeRouteResponse::json(
        200,
        json!({"status": "validation_error", "error": error.into()}),
    )
}

fn flow_definition_validation_response(error: FlowSourceError) -> RuntimeRouteResponse {
    RuntimeRouteResponse::json(200, flow_definition_validation_payload(&error))
}

fn flow_definition_validation_payload(error: &FlowSourceError) -> Value {
    let diagnostics = if error.diagnostics().is_empty() {
        vec![json!({
            "rule": "flow_definition",
            "rule_id": "flow_definition",
            "severity": "error",
            "message": error.detail(),
            "line": 0,
            "node": null,
            "node_id": null,
            "file": error.file(),
        })]
    } else {
        flow_diagnostics_payload(error.diagnostics())
    };
    json!({
        "status": "validation_error",
        "error": error.detail(),
        "diagnostics": diagnostics,
        "errors": diagnostics,
    })
}

fn trimmed_option(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn generated_run_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    format!("run-{nanos:x}")
}

fn absolutize_path(value: &str) -> String {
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

fn resolve_launch_model(
    flow: &FlowDefinition,
    requested_model: Option<&str>,
    launch_context: &ContextMap,
) -> (Option<String>, String) {
    if let Some(model) = trimmed_real_model(requested_model) {
        return (Some(model.clone()), model);
    }
    if let Some(model) = trimmed_real_model(
        context_value_text(
            launch_context,
            unified_llm_adapter::RUNTIME_LAUNCH_MODEL_KEY,
        )
        .as_deref(),
    ) {
        return (Some(model.clone()), model);
    }
    if let Some(model) = trimmed_real_model(flow.defaults.llm_model.as_deref()) {
        return (Some(model.clone()), model);
    }
    (
        None,
        unified_llm_adapter::DISPLAY_MODEL_PLACEHOLDER.to_string(),
    )
}

fn resolve_launch_provider(
    flow: &FlowDefinition,
    requested_provider: Option<&str>,
    launch_context: &ContextMap,
) -> Option<String> {
    trimmed_option(requested_provider)
        .or_else(|| {
            context_value_text(
                launch_context,
                unified_llm_adapter::RUNTIME_LAUNCH_PROVIDER_KEY,
            )
        })
        .or_else(|| trimmed_option(flow.defaults.llm_provider.as_deref()))
        .map(|provider| provider.to_lowercase())
}

fn resolve_launch_profile(
    flow: &FlowDefinition,
    requested_profile: Option<&str>,
    launch_context: &ContextMap,
) -> Option<String> {
    trimmed_option(requested_profile)
        .or_else(|| {
            context_value_text(
                launch_context,
                unified_llm_adapter::RUNTIME_LAUNCH_PROFILE_KEY,
            )
        })
        .or_else(|| trimmed_option(flow.defaults.llm_profile.as_deref()))
}

fn resolve_launch_reasoning_effort(
    flow: &FlowDefinition,
    requested: Option<&str>,
    launch_context: &ContextMap,
    provider: &str,
) -> Option<String> {
    trimmed_option(requested)
        .or_else(|| {
            context_value_text(
                launch_context,
                unified_llm_adapter::RUNTIME_LAUNCH_REASONING_EFFORT_KEY,
            )
        })
        .or_else(|| trimmed_option(flow.defaults.reasoning_effort.as_deref()))
        .map(|value| {
            if spark_common::agent_settings::HarnessIdentity::is_acp(provider) {
                value
            } else {
                value.to_lowercase()
            }
        })
}

fn context_value_text(context: &ContextMap, key: &str) -> Option<String> {
    let value = context.get(key)?;
    Some(match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        Value::Bool(value) => value.to_string(),
        Value::Number(number) => number.to_string(),
        Value::Array(_) | Value::Object(_) => serde_json::to_string(value).ok()?,
    })
    .and_then(|value| trimmed_option(Some(value.as_str())))
}

fn trimmed_real_model(value: Option<&str>) -> Option<String> {
    trimmed_option(value).filter(|value| !unified_llm_adapter::is_display_model_placeholder(value))
}

fn start_response_payload(
    execution_lock: Value,
    run_id: &str,
    working_directory: &str,
    display_model: &str,
    provider: &str,
    llm_profile: Option<&str>,
    reasoning_effort: Option<&str>,
    execution_metadata: Value,
    diagnostics: Vec<Value>,
    errors: Vec<Value>,
    graph_paths: Option<Value>,
    terminal_status: String,
) -> Value {
    let mut payload = serde_json::Map::new();
    payload.insert("status".to_string(), json!("started"));
    payload.insert("pipeline_id".to_string(), json!(run_id));
    payload.insert("run_id".to_string(), json!(run_id));
    payload.insert("working_directory".to_string(), json!(working_directory));
    payload.insert("model".to_string(), json!(display_model));
    payload.insert("provider".to_string(), json!(provider));
    payload.insert("llm_provider".to_string(), json!(provider));
    payload.insert("llm_profile".to_string(), option_str_json(llm_profile));
    payload.insert(
        "reasoning_effort".to_string(),
        option_str_json(reasoning_effort),
    );
    payload.insert("execution_lock".to_string(), execution_lock);
    if let Some(object) = execution_metadata.as_object() {
        payload.extend(
            object
                .iter()
                .map(|(key, value)| (key.clone(), value.clone())),
        );
    }
    if !payload.contains_key("execution_container_image") {
        payload.insert("execution_container_image".to_string(), Value::Null);
    }
    payload.insert("diagnostics".to_string(), Value::Array(diagnostics));
    payload.insert("errors".to_string(), Value::Array(errors));
    if let Some(paths) = graph_paths.and_then(|value| value.as_object().cloned()) {
        payload.extend(paths);
    } else {
        payload.insert("flow_definition_path".to_string(), Value::Null);
    }
    payload.insert("terminal_status".to_string(), json!(terminal_status));
    Value::Object(payload)
}

fn option_str_json(value: Option<&str>) -> Value {
    value
        .map(|value| Value::String(value.to_string()))
        .unwrap_or(Value::Null)
}

fn flow_preview_payload(flow: &FlowDefinition, child_previews: Value) -> Value {
    let diagnostics = flow.diagnostics();
    let diagnostic_payloads = flow_diagnostics_payload(&diagnostics);
    let nodes = flow
        .nodes
        .iter()
        .map(|(node_id, node)| {
            json!({
                "id": node_id,
                "label": node.label,
                "kind": node.kind,
                "description": node.description,
                "config": node.config,
                "retry": node.retry,
                "execution": node.execution,
                "ui": node.ui,
                "extensions": node.extensions,
            })
        })
        .collect::<Vec<_>>();
    let edges = preview_edges(flow);
    json!({
        "status": if diagnostics.is_empty() { "ok" } else { "validation_error" },
        "flow": flow.to_canonical_json_value(),
        "graph": {
            "id": flow.id,
            "title": flow.title,
            "description": flow.description,
            "goal": flow.goal,
            "nodes": nodes,
            "edges": edges,
            "metadata": flow.metadata,
            "child_previews": child_previews,
        },
        "nodes": nodes,
        "edges": edges,
        "diagnostics": diagnostic_payloads,
        "errors": diagnostic_payloads,
        "child_previews": child_previews,
    })
}

/// Graph-view edges derived from the route maps and fork structure.
fn preview_edges(flow: &FlowDefinition) -> Vec<Value> {
    flow.edges()
        .into_iter()
        .map(|edge| {
            json!({
                "source": edge.from,
                "target": edge.to,
                "from": edge.from,
                "to": edge.to,
                "kind": edge.kind,
                "decision": edge.decision,
                "description": edge.description,
                "label": edge.label,
            })
        })
        .collect()
}

fn child_preview_map(
    flow: &FlowDefinition,
    parent_flow_name: Option<&str>,
    expand_children: bool,
    roots: Option<&FlowRoots>,
) -> Value {
    if !expand_children {
        return json!({});
    }
    let Some(roots) = roots else {
        return json!({});
    };

    let mut previews = serde_json::Map::new();
    for (node_id, node) in &flow.nodes {
        let Some(NodeConfig::Subflow { flow_ref, .. }) = node.config.as_ref() else {
            continue;
        };
        let Some(child_name) = flow_ref_name(parent_flow_name, flow_ref) else {
            continue;
        };
        let Ok(source) = roots.read_named_flow_source(&child_name) else {
            continue;
        };
        previews.insert(
            node_id.clone(),
            json!({
                "flow_name": source.name,
                "flow_path": source.path,
                "flow_label": if source.flow.title.is_empty() { source.name.clone() } else { source.flow.title.clone() },
                "read_only": true,
                "provenance": "derived_child_preview",
                "graph": flow_preview_graph_payload(&source.flow),
            }),
        );
    }
    Value::Object(previews)
}

fn flow_preview_graph_payload(flow: &FlowDefinition) -> Value {
    let nodes = flow
        .nodes
        .iter()
        .map(|(node_id, node)| {
            json!({
                "id": node_id,
                "label": node.label,
                "kind": node.kind,
                "description": node.description,
                "config": node.config,
                "retry": node.retry,
                "execution": node.execution,
                "ui": node.ui,
                "extensions": node.extensions,
            })
        })
        .collect::<Vec<_>>();
    let edges = preview_edges(flow);
    json!({
        "id": flow.id,
        "title": flow.title,
        "description": flow.description,
        "goal": flow.goal,
        "nodes": nodes,
        "edges": edges,
        "metadata": flow.metadata,
        "child_previews": {},
    })
}

fn flow_diagnostics_payload(diagnostics: &[FlowDiagnostic]) -> Vec<Value> {
    diagnostics
        .iter()
        .map(|diagnostic| {
            json!({
                "rule": diagnostic.rule_id,
                "rule_id": diagnostic.rule_id,
                "severity": "error",
                "message": diagnostic.message,
                "line": 0,
                "node": diagnostic.node_id,
                "node_id": diagnostic.node_id,
                "node_label": diagnostic.node_label,
                "edge": diagnostic.edge,
                "decision": diagnostic.decision,
                // A node's problems are in its file.
                "file": diagnostic.node_id.as_ref().map(|node_id| format!("{node_id}.md")),
            })
        })
        .collect()
}

fn graph_artifact_paths(paths: &attractor_runtime::RunRootPaths) -> Value {
    let flow_dir = paths.artifacts_dir().join("flow");
    let definition_path = flow_dir.join("flow-definition.json");
    let files_path = flow_dir.join(attractor_runtime::FLOW_FILES_MANIFEST);
    json!({
        "flow_definition_path": definition_path.exists().then(|| definition_path.to_string_lossy().to_string()),
        "flow_files_path": files_path.exists().then(|| files_path.to_string_lossy().to_string()),
    })
}

fn pipeline_detail_payload(bundle: &RunBundle, children: &[RunBundle]) -> Value {
    let mut payload = bundle
        .record
        .as_ref()
        .and_then(|record| serde_json::to_value(record).ok())
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_else(|| {
            serde_json::Map::from_iter([
                ("run_id".to_string(), json!(bundle.paths.run_id)),
                ("flow_name".to_string(), json!("")),
                ("status".to_string(), json!("unknown")),
                ("outcome".to_string(), Value::Null),
                ("outcome_reason_code".to_string(), Value::Null),
                ("outcome_reason_message".to_string(), Value::Null),
                ("working_directory".to_string(), json!("")),
                ("model".to_string(), json!("")),
                ("provider".to_string(), json!("codex")),
                ("llm_provider".to_string(), json!("codex")),
                ("llm_profile".to_string(), Value::Null),
                ("reasoning_effort".to_string(), Value::Null),
                ("started_at".to_string(), json!("")),
                ("ended_at".to_string(), Value::Null),
                ("last_error".to_string(), json!("")),
            ])
        });
    let current_node = bundle
        .checkpoint
        .as_ref()
        .map(|checkpoint| checkpoint.current_node.clone());
    let completed_nodes = bundle
        .checkpoint
        .as_ref()
        .map(|checkpoint| checkpoint.completed_nodes.clone())
        .unwrap_or_default();
    payload.insert("pipeline_id".to_string(), json!(bundle.paths.run_id));
    payload.insert(
        "run_id".to_string(),
        payload
            .get("run_id")
            .cloned()
            .filter(|value| !value.as_str().unwrap_or_default().is_empty())
            .unwrap_or_else(|| json!(bundle.paths.run_id)),
    );
    payload.insert("current_node".to_string(), json!(current_node));
    payload.insert("completed_nodes".to_string(), json!(completed_nodes));
    payload.insert(
        "progress".to_string(),
        json!({
            "current_node": payload.get("current_node").cloned().unwrap_or(Value::Null),
            "completed_nodes": payload.get("completed_nodes").cloned().unwrap_or_else(|| json!([])),
            "completed_count": payload
                .get("completed_nodes")
                .and_then(Value::as_array)
                .map(Vec::len)
                .unwrap_or(0),
        }),
    );
    payload.insert(
        "result_available".to_string(),
        json!(bundle.paths.result_json().exists()),
    );
    payload.insert(
        "child_runs".to_string(),
        json!(child_run_summaries(children)),
    );
    let executions = RunStore::for_runs_root(bundle.paths.runs_root.clone())
        .list_node_executions(&bundle.paths)
        .unwrap_or_default();
    payload.insert("executions".to_string(), json!(executions));
    Value::Object(payload)
}

fn pending_pipeline_questions(bundle: &RunBundle) -> Vec<Value> {
    // An ended run's unanswered gates stay in its log but can take no answer.
    if bundle.record.as_ref().is_some_and(|record| {
        matches!(
            record.status.as_str(),
            "completed" | "failed" | "canceled" | "validation_error"
        )
    }) {
        return Vec::new();
    }
    let answered = answered_question_ids(&bundle.raw_events);
    bundle
        .raw_events
        .iter()
        .filter(|event| event.event_type == "human_gate")
        .filter(|event| matches!(event.payload.get("answer"), None | Some(Value::Null)))
        .filter_map(|event| pending_question_payload(event, &bundle.paths.run_id))
        .filter(|question| {
            question.get("origin").and_then(Value::as_str) != Some("agent_clarification")
                || (bundle
                    .record
                    .as_ref()
                    .is_some_and(|r| matches!(r.status.as_str(), "waiting" | "running"))
                    && attractor_runtime::clarification::is_active(&bundle.paths, question))
        })
        .filter(|question| {
            question
                .get("question_id")
                .and_then(Value::as_str)
                .is_some_and(|question_id| !answered.iter().any(|answered| answered == question_id))
        })
        .collect()
}

fn answered_question_ids(events: &[RawRuntimeEvent]) -> Vec<String> {
    let mut question_ids = Vec::new();
    for event in events {
        let question_id = event_payload_string(event, "question_id");
        let Some(question_id) = question_id else {
            continue;
        };
        if event.event_type == "InterviewCompleted"
            || (event.event_type == "human_gate"
                && !matches!(event.payload.get("answer"), None | Some(Value::Null)))
        {
            question_ids.push(question_id);
        }
    }
    question_ids
}

fn pending_question_payload(event: &RawRuntimeEvent, pipeline_id: &str) -> Option<Value> {
    let question_id = event_payload_string(event, "question_id")?;
    let run_id = event_payload_string(event, "run_id").unwrap_or_else(|| event.run_id.clone());
    if run_id != pipeline_id {
        return None;
    }
    let node_id = event_payload_string(event, "node_id")
        .or_else(|| event_payload_string(event, "stage"))
        .unwrap_or_default();
    let flow_name = event_payload_string(event, "flow_name").unwrap_or_default();
    let prompt = event_payload_string(event, "prompt")
        .or_else(|| event_payload_string(event, "question"))
        .unwrap_or_default();
    let options = event
        .payload
        .get("options")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut payload = json!({
        "question_id": question_id,
        "run_id": run_id,
        "node_id": node_id,
        "flow_name": flow_name,
        "prompt": prompt,
        "options": options,
        "asked_at": event.emitted_at,
    });
    for key in [
        "origin",
        "clarification_id",
        "question_type",
        "form",
        "agent_request_id",
        "agent_question_id",
        "stage_index",
        "attempt",
    ] {
        if let Some(value) = event.payload.get(key) {
            payload[key] = value.clone();
        }
    }
    Some(payload)
}

fn event_payload_string(event: &RawRuntimeEvent, key: &str) -> Option<String> {
    event
        .payload
        .get(key)
        .and_then(value_to_string)
        .filter(|value| !value.is_empty())
}

fn is_terminal_status(status: &str) -> bool {
    matches!(
        status,
        "completed" | "failed" | "validation_error" | "paused" | "canceled"
    )
}

/// The artifact's exact bytes as an attachment, named after the file storage
/// resolved rather than the path as spelled.
fn artifact_attachment(file: attractor_runtime::RunArtifactFile) -> RuntimeRouteResponse {
    let name = attachment_file_name(
        &file
            .absolute_path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy(),
    );
    RuntimeRouteResponse {
        status_code: 200,
        content_type: artifact_media_type(&file.absolute_path),
        body: Value::Null,
        download: Some((format!("attachment; filename=\"{name}\""), file.content)),
    }
}

/// `name` with only characters safe inside a quoted `Content-Disposition`
/// filename; every other character becomes `_`.
fn attachment_file_name(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn artifact_media_type(path: &Path) -> String {
    match path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "svg" => "image/svg+xml",
        "json" => "application/json",
        "md" => "text/markdown; charset=utf-8",
        "txt" | "log" | "dot" | "yaml" | "yml" => "text/plain; charset=utf-8",
        "html" => "text/html; charset=utf-8",
        "csv" => "text/csv; charset=utf-8",
        _ => "application/octet-stream",
    }
    .to_string()
}

fn normalize_journal_limit(limit: Option<i64>) -> Result<usize, String> {
    match limit {
        None => Ok(100),
        Some(value) if value <= 0 => Err("limit must be greater than zero".to_string()),
        Some(value) => Ok((value as usize).min(250)),
    }
}

fn normalize_before_sequence(value: Option<i64>) -> Result<Option<u64>, String> {
    match value {
        None => Ok(None),
        Some(value) if value <= 0 => Err("before_sequence must be greater than zero".to_string()),
        Some(value) => Ok(Some(value as u64)),
    }
}

fn normalize_after_sequence(value: Option<i64>) -> Result<Option<u64>, String> {
    match value {
        None => Ok(None),
        Some(value) if value < 0 => Err("after_sequence must be zero or greater".to_string()),
        Some(value) => Ok(Some(value as u64)),
    }
}

fn value_to_string(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(value) => Some(value.trim().to_string()),
        Value::Bool(value) => Some(value.to_string()),
        Value::Number(value) => Some(value.to_string()),
        _ => None,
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

fn query_i64(query: &str, key: &str) -> Option<i64> {
    query.split('&').find_map(|part| {
        let (name, value) = part.split_once('=')?;
        (name == key).then(|| value.parse::<i64>().ok()).flatten()
    })
}

fn query_i64_strict(query: &str, key: &str, invalid_detail: &str) -> Result<Option<i64>, String> {
    for part in query.split('&') {
        if part.is_empty() {
            continue;
        }
        let Some((name, value)) = part.split_once('=') else {
            if part == key {
                return Err(invalid_detail.to_string());
            }
            continue;
        };
        if name != key {
            continue;
        }
        return value
            .parse::<i64>()
            .map(Some)
            .map_err(|_| invalid_detail.to_string());
    }
    Ok(None)
}

fn query_bool(query: &str, key: &str) -> Option<bool> {
    query.split('&').find_map(|part| {
        let (name, value) = part.split_once('=')?;
        if name != key {
            return None;
        }
        Some(matches!(
            value.to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ))
    })
}

fn query_string(query: &str, key: &str) -> Option<String> {
    query.split('&').find_map(|part| {
        let (name, value) = part.split_once('=')?;
        if name != key {
            return None;
        }
        percent_decode_path(value).ok()
    })
}

fn percent_decode_path(value: &str) -> Result<String, ()> {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return Err(());
            }
            let high = hex_value(bytes[index + 1]).ok_or(())?;
            let low = hex_value(bytes[index + 2]).ok_or(())?;
            decoded.push((high << 4) | low);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).map_err(|_| ())
}

fn hex_value(value: u8) -> Option<u8> {
    match value {
        b'0'..=b'9' => Some(value - b'0'),
        b'a'..=b'f' => Some(value - b'a' + 10),
        b'A'..=b'F' => Some(value - b'A' + 10),
        _ => None,
    }
}

fn list_run_records(
    settings: &SparkSettings,
    project_path_filter: Option<&str>,
) -> Result<Vec<Value>, String> {
    let runs_root = settings.runs_root();
    let projects_dir = runs_root.projects_dir();
    if !projects_dir.exists() {
        return Ok(Vec::new());
    }
    let project_path_filter = project_path_filter
        .and_then(|value| trimmed_option(Some(value)))
        .map(|value| absolutize_path(&value));
    let mut records = Vec::new();
    for project_entry in fs::read_dir(&projects_dir).map_err(|error| error.to_string())? {
        let project_entry = project_entry.map_err(|error| error.to_string())?;
        let project_path = runs_root.project_runs_dir(&project_entry.file_name().to_string_lossy());
        if !project_path.is_dir() {
            continue;
        }
        for run_entry in fs::read_dir(&project_path).map_err(|error| error.to_string())? {
            let run_entry = run_entry.map_err(|error| error.to_string())?;
            let run_path = run_entry.path();
            if !run_path.is_dir() {
                continue;
            }
            let record_path = run_path.join("run.json");
            if !record_path.exists() {
                if project_path_filter.is_some() {
                    continue;
                }
                records.push(placeholder_run_row(
                    &run_entry.file_name().to_string_lossy(),
                    "unknown",
                ));
                continue;
            }
            let parsed = fs::read_to_string(&record_path)
                .map_err(|error| error.to_string())
                .and_then(|raw| {
                    serde_json::from_str::<Value>(&raw).map_err(|error| error.to_string())
                });
            let mut value = match parsed {
                Ok(value) => value,
                Err(error) => {
                    // No record names its project, so its directory does.
                    let in_project = project_path_filter.as_deref().is_none_or(|filter| {
                        spark_common::project::build_project_id(filter).is_ok_and(|id| {
                            project_entry.file_name().to_string_lossy() == id.as_str()
                        })
                    });
                    if in_project {
                        let mut row = placeholder_run_row(
                            &run_entry.file_name().to_string_lossy(),
                            attractor_core::RUN_STATUS_UNREADABLE,
                        );
                        row["last_error"] = json!(format!("{}: {error}", record_path.display()));
                        records.push(row);
                    }
                    continue;
                }
            };
            // Launch inputs can be large; the runs list stays lean and the
            // detail endpoint remains the only place they are exposed.
            if let Some(object) = value.as_object_mut() {
                object.remove("launch_context");
            }
            if let Some(project_path_filter) = project_path_filter.as_deref() {
                let project_path = value
                    .get("project_path")
                    .and_then(Value::as_str)
                    .and_then(|value| trimmed_option(Some(value)))
                    .map(|value| absolutize_path(&value));
                let working_directory = value
                    .get("working_directory")
                    .and_then(Value::as_str)
                    .and_then(|value| trimmed_option(Some(value)))
                    .map(|value| absolutize_path(&value));
                if project_path.as_deref() != Some(project_path_filter)
                    && working_directory.as_deref() != Some(project_path_filter)
                {
                    continue;
                }
            }
            records.push(value);
        }
    }
    records.sort_by(|left, right| {
        let left_key = run_sort_key(left);
        let right_key = run_sort_key(right);
        right_key.cmp(&left_key)
    });
    Ok(records)
}

/// A runs-list row for a run with no readable record.
fn placeholder_run_row(run_id: &str, status: &str) -> Value {
    json!({
        "run_id": run_id,
        "flow_name": "",
        "status": status,
        "outcome": null,
        "outcome_reason_code": null,
        "outcome_reason_message": null,
        "working_directory": "",
        "model": "",
        "llm_provider": "codex",
        "reasoning_effort": null,
        "started_at": "",
    })
}

/// The first non-empty text launch input, cut to a line, which names a run
/// that has no title: the flow's declared inputs in their order, then any
/// other key.
fn first_launch_input(
    inputs: &[attractor_core::FlowInput],
    launch_context: &attractor_core::ContextMap,
) -> Option<String> {
    let input = inputs
        .iter()
        .filter_map(|input| launch_context.get(&input.key))
        .chain(launch_context.values())
        .filter_map(Value::as_str)
        .map(str::trim)
        .find(|value| !value.is_empty())?;
    Some(input.lines().next()?.chars().take(160).collect())
}

fn run_sort_key(value: &Value) -> String {
    value
        .get("started_at")
        .or_else(|| value.get("ended_at"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn runtime_error_response(
    error: RuntimeControlError,
    checkpoint_detail: &str,
) -> RuntimeRouteResponse {
    match error {
        RuntimeControlError::UnknownPipeline => {
            RuntimeRouteResponse::json(404, json!({"detail": "Unknown pipeline"}))
        }
        RuntimeControlError::CheckpointUnavailable => {
            RuntimeRouteResponse::json(404, json!({"detail": checkpoint_detail}))
        }
        RuntimeControlError::Validation(error) => {
            RuntimeRouteResponse::json(200, json!({"status": "validation_error", "error": error}))
        }
        RuntimeControlError::Conflict(detail) => {
            RuntimeRouteResponse::json(409, json!({"detail": detail}))
        }
        RuntimeControlError::Storage(error) => {
            RuntimeRouteResponse::json(500, json!({"detail": error.to_string()}))
        }
    }
}

fn child_run_summaries(children: &[RunBundle]) -> Vec<Value> {
    children
        .iter()
        .map(|child| {
            let record = child.record.as_ref();
            let executions = RunStore::for_runs_root(child.paths.runs_root.clone())
                .list_node_executions(&child.paths)
                .unwrap_or_default();
            json!({
                "run_id": record.map(|record| record.run_id.clone()).unwrap_or_else(|| child.paths.run_id.clone()),
                "record": child.record,
                "checkpoint": child.checkpoint,
                "journal_count": child.journal.len(),
                "event_count": child.raw_events.len(),
                "executions": executions,
            })
        })
        .collect()
}

fn child_journal_groups(children: &[RunBundle]) -> Vec<Value> {
    children
        .iter()
        .map(|child| {
            let record = child.record.as_ref();
            json!({
                "run_id": record.map(|record| record.run_id.clone()).unwrap_or_else(|| child.paths.run_id.clone()),
                "record": child.record,
                "journal": child.journal,
            })
        })
        .collect()
}

fn child_event_groups(children: &[RunBundle]) -> Vec<Value> {
    children
        .iter()
        .map(|child| {
            let record = child.record.as_ref();
            json!({
                "run_id": record.map(|record| record.run_id.clone()).unwrap_or_else(|| child.paths.run_id.clone()),
                "record": child.record,
                "events": child.raw_events,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    // Runs on every platform: the name is a string, not a file, so it may hold
    // characters some filesystems reject.
    #[test]
    fn attachment_file_name_replaces_quotes_backslashes_and_control_bytes() {
        assert_eq!(
            super::attachment_file_name("my \"capture\";v1\\x\r\n\t\u{0}\u{7f}é.bin"),
            "my__capture__v1_x______.bin"
        );
        assert_eq!(
            super::attachment_file_name("report-v1_final.bin"),
            "report-v1_final.bin"
        );
    }
}
