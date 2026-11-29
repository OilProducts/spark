//! Pipeline launch: resolving a flow, its inputs and settings into a
//! prepared run.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use attractor_core::{
    ContextMap, ExecutionConfig, FlowDefinition, LaunchContext, NodeKind, RunRecord,
};
use attractor_dsl::{load_flow, FlowRoots, FlowSourceError};
use attractor_runtime::{ExecuteRunRequest, ExecutionStart, PipelineExecutor, RunStore};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::AttractorApiService;
use crate::run_registry::{
    acquire_execution_lock, release_execution_lock, resolve_execution_lock, LiveRunGuard,
};
use crate::types::{
    absolutize_path, trimmed_option, validation_error_response, NodeOverride, PipelineStartRequest,
    RuntimeRouteResponse,
};

/// A launch-given run name is kept to a line's length.
const RUN_TITLE_MAX_CHARS: usize = 120;

impl AttractorApiService {
    /// One read of the installation document and of `project_path`'s private
    /// row, with the model settings and LLM profiles a launch there resolves
    /// from, as the context entries it captures. Every model/execution default
    /// writer holds the profile-reference lock, so holding it here keeps the
    /// row unchanged across both reads and the pair is one state of the
    /// installation and the project.
    pub(super) fn launch_settings(
        &self,
        project_path: &str,
    ) -> Result<
        (
            spark_storage::settings::SettingsDocument,
            spark_storage::ProjectSettings,
            ContextMap,
        ),
        String,
    > {
        let (core, project_settings) = {
            let _references =
                spark_storage::settings::lock_profile_references(&self.settings.config_dir)
                    .map_err(|error| error.to_string())?;
            let core = spark_storage::settings::read_settings_document(
                &self.settings.config_dir.join("spark.toml"),
            )
            .map_err(|error| error.to_string())?;
            let project_settings = spark_storage::ProjectRegistry::new(&self.settings.data_dir)
                .project_settings(project_path)
                .map_err(|error| error.to_string())?;
            (core, project_settings)
        };
        // The launch validates the defaults only if it inherits them.
        let defaults = spark_storage::settings::project_model_defaults(
            &self.settings,
            &core,
            &project_settings,
        )
        .map_err(|(_, error)| error.to_string())?;
        let profiles = unified_llm_adapter::profiles::parse_llm_profiles(&core.values)
            .map_err(|_| "Invalid LLM profiles; check [llm_profiles] in spark.toml.".to_string())?;
        let mut captured = ContextMap::from([(
            attractor_runtime::agent_settings::LLM_PROFILES_SNAPSHOT_KEY.into(),
            json!(profiles),
        )]);
        if let Some((defaults, defaults_source)) = defaults {
            captured.insert(
                attractor_runtime::agent_settings::MODEL_DEFAULTS_SNAPSHOT_KEY.into(),
                json!({"group": defaults, "source": defaults_source}),
            );
        }
        Ok((core, project_settings, captured))
    }

    /// The execution configuration a launch from `core` captures, with native
    /// binaries pinned for a native-mode run and ACP environments redacted.
    pub(super) fn execution_configuration_snapshot(
        &self,
        core: &spark_storage::settings::SettingsDocument,
        native: bool,
    ) -> Result<Value, String> {
        let mut configuration = spark_storage::settings::execution_configuration(
            &self.settings.config_dir,
            core,
            &spark_common::paths::ProcessEnvironment,
        )
        .map_err(|error| error.to_string())?;
        configuration.retain_startup_settings(&self.settings);
        if native {
            spark_agent_adapter::config::capture_native_binaries(&mut configuration.agents);
        }
        configuration.agents.redact_acp_env();
        Ok(json!(configuration))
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
        let node_overrides =
            match node_override_layers(&flow, &request.node_overrides.unwrap_or_default()) {
                Ok(overrides) => overrides,
                Err(error) => return validation_error_response(error),
            };
        let flow = flow.normalize();
        let flow_definition_json = flow.to_canonical_json_string();

        let requested_context = request.launch_context.unwrap_or_default();
        let launch_context = match LaunchContext::new(requested_context.clone()) {
            Ok(launch_context) => launch_context,
            Err(error) => return validation_error_response(error.to_string()),
        };
        if let Err(error) = validate_required_flow_inputs(
            &flow,
            &flow_name,
            launch_context.values(),
            &requested_context,
        ) {
            return validation_error_response(error);
        }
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
        let (core, project_settings, captured_settings) = match self.launch_settings(&project_path)
        {
            Ok(settings) => settings,
            Err(error) => return validation_error_response(error),
        };
        let diagnostic_payloads = attractor_dsl::flow_diagnostics_payload(&flow.diagnostics());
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
        let configuration = match self.execution_configuration_snapshot(
            &core,
            execution_selection.profile.mode.as_str() == "native",
        ) {
            Ok(configuration) => configuration,
            Err(error) => return validation_error_response(&error),
        };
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
        runtime_context.extend(captured_settings);
        // The launch request: its fields, else a caller's launch_context keys.
        for (key, value) in [
            (
                unified_llm_adapter::RUNTIME_LAUNCH_MODEL_KEY,
                &request.model,
            ),
            (
                unified_llm_adapter::RUNTIME_LAUNCH_PROVIDER_KEY,
                &request.llm_provider,
            ),
            (
                unified_llm_adapter::RUNTIME_LAUNCH_PROFILE_KEY,
                &request.llm_profile,
            ),
            (
                unified_llm_adapter::RUNTIME_LAUNCH_REASONING_EFFORT_KEY,
                &request.reasoning_effort,
            ),
        ] {
            if let Some(value) = trimmed_option(value.as_deref()) {
                runtime_context.insert(key.to_string(), json!(value));
            }
        }
        runtime_context.insert(
            "internal.execution_configuration_snapshot".into(),
            configuration,
        );
        runtime_context.insert(
            "internal.run_workdir".to_string(),
            json!(working_directory.clone()),
        );
        let run = match attractor_runtime::agent_settings::launch_record(
            &mut record,
            &flow,
            node_overrides,
            loaded.roles,
            &runtime_context,
        ) {
            Ok(run) => run,
            Err(error) => return validation_error_response(error),
        };
        runtime_context.insert(
            "internal.execution_profile_snapshot".into(),
            json!(execution_selection),
        );
        runtime_context.extend(execution_metadata.as_context_updates());
        runtime_context.insert("internal.run_id".to_string(), json!(run_id.clone()));
        runtime_context.insert("internal.root_run_id".to_string(), json!(run_id.clone()));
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
        let display_model = record.model.clone();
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
            .read_run_meta(&run_id)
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
                &run.provider,
                run.llm_profile.as_deref(),
                run.reasoning_effort.as_deref(),
                execution_metadata_value,
                diagnostic_payloads,
                error_payloads,
                graph_paths,
                terminal_status,
            ),
        )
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

/// The launch-time override layer of each named `agent_task` node.
fn node_override_layers(
    flow: &FlowDefinition,
    overrides: &BTreeMap<String, NodeOverride>,
) -> Result<BTreeMap<String, ExecutionConfig>, String> {
    let mut layers = BTreeMap::new();
    for (node_id, patch) in overrides {
        let Some(node) = flow.nodes.get(node_id) else {
            return Err(format!("node_overrides names unknown node '{node_id}'"));
        };
        if node.kind != NodeKind::AgentTask {
            return Err(format!(
                "node_overrides target '{node_id}' is {}; only agent_task nodes can be overridden",
                node.kind.as_str()
            ));
        }
        // Resolution skips blanks, which would fall through to a lower layer.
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
        layers.insert(
            node_id.clone(),
            ExecutionConfig {
                llm_model: patch.llm_model.clone(),
                llm_provider: patch.llm_provider.clone(),
                llm_profile: patch.llm_profile.clone(),
                reasoning_effort: patch.reasoning_effort.clone(),
                ..ExecutionConfig::default()
            },
        );
    }
    Ok(layers)
}

/// Checks every declared flow input with `required: true` and no `default`.
/// Refuses the launch if neither `launch_context` nor the incoming runtime
/// context supplies a non-null, non-blank value, naming each missing input's
/// key, type, and description.
fn validate_required_flow_inputs(
    flow: &FlowDefinition,
    flow_name: &str,
    launch_context: &ContextMap,
    runtime_context: &ContextMap,
) -> Result<(), String> {
    let mut missing = Vec::new();
    for input in &flow.inputs {
        if !input.required || input.default.is_some() {
            continue;
        }
        let supplied = launch_context
            .get(&input.key)
            .or_else(|| runtime_context.get(&input.key))
            .is_some_and(|value| {
                !value.is_null() && value.as_str().is_none_or(|text| !text.trim().is_empty())
            });
        if !supplied {
            let kind = input.r#type.trim();
            let kind = if kind.is_empty() { "string" } else { kind };
            let description = input.description.trim();
            if description.is_empty() {
                missing.push(format!("{} ({kind})", input.key));
            } else {
                missing.push(format!("{} ({kind}): {description}", input.key));
            }
        }
    }
    if missing.is_empty() {
        return Ok(());
    }
    Err(format!(
        "Flow '{flow_name}' is missing required launch input(s): {} — supply them with --input <key>=<value> or --context.",
        missing.join("; ")
    ))
}

fn flow_definition_validation_response(error: FlowSourceError) -> RuntimeRouteResponse {
    RuntimeRouteResponse::json(200, attractor_dsl::flow_validation_error_payload(&error))
}

fn generated_run_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    format!("run-{nanos:x}")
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

fn graph_artifact_paths(paths: &attractor_runtime::RunRootPaths) -> Value {
    let flow_dir = paths.artifacts_dir().join("flow");
    let definition_path = flow_dir.join("flow-definition.json");
    let files_path = flow_dir.join(attractor_runtime::FLOW_FILES_MANIFEST);
    json!({
        "flow_definition_path": definition_path.exists().then(|| definition_path.to_string_lossy().to_string()),
        "flow_files_path": files_path.exists().then(|| files_path.to_string_lossy().to_string()),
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
