//! [`RuntimeControlService`]: checkpoint, continue, retry and cancel over the
//! runtime's controls, answered as routes.

use attractor_runtime::{ContinueRunRequest, RunStore, RuntimeControlError, RuntimeControls};
use serde_json::json;
use spark_common::settings::SparkSettings;

use crate::run_registry::run_has_live_executor;
use crate::types::{ContinuePipelineRequest, ResolvedContinueFlow, RuntimeRouteResponse};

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

    pub fn get_checkpoint(&self, pipeline_id: &str) -> RuntimeRouteResponse {
        match self.controls.get_checkpoint(pipeline_id) {
            Ok(checkpoint) => RuntimeRouteResponse::json(
                200,
                json!({"pipeline_id": pipeline_id, "checkpoint": checkpoint}),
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
            node_overrides: resolved_flow.node_overrides,
            roles: resolved_flow.roles,
            captured_settings: resolved_flow.captured_settings,
        };
        match self.controls.continue_from_snapshot(request) {
            Ok(started) => RuntimeRouteResponse::json(200, json!(started)),
            Err(error) => runtime_error_response(error, "Continue failed"),
        }
    }

    pub(crate) fn retry_pipeline_locked(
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
}

pub fn execution_placement_settings(settings: &SparkSettings) -> RuntimeRouteResponse {
    RuntimeRouteResponse::json(
        200,
        attractor_execution::public_execution_placement_settings(settings),
    )
}

pub(crate) fn runtime_error_response(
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
