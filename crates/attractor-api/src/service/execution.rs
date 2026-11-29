//! Executing prepared runs on detached threads, and recording launch failures.

use attractor_core::{ContextMap, FlowDefinition, LaunchContext, RunRecord};
use attractor_runtime::{ExecuteRunRequest, ExecutionStart, PipelineExecutor, RunStore};
use serde_json::Value;

use super::AttractorApiService;
use crate::run_registry::{acquire_execution_lock, release_execution_lock, LiveRunGuard};
use crate::types::RuntimeRouteResponse;

impl AttractorApiService {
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

    /// Resume a run in a detached thread from its persisted record and checkpoint.
    pub(super) fn spawn_prepared_resume(
        &self,
        run_id: &str,
        flow: FlowDefinition,
        live: Option<LiveRunGuard>,
    ) -> std::result::Result<(), String> {
        let store = self.observed_store();
        let bundle = store
            .read_run_meta(run_id)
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
    pub(super) fn execute_prepared_route_response(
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

    pub(super) fn finish_launch_failure(store: &RunStore, run_id: &str, error: &str) {
        let Ok(Some(bundle)) = store.read_run_meta(run_id) else {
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
    pub(super) fn spawn_detached_execution(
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
}
