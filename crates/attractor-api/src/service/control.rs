//! Continue, retry and cancel routes.

use std::collections::BTreeMap;
use std::fs;

use attractor_dsl::load_flow;
use attractor_runtime::RunStore;
use serde_json::{json, Value};

use super::{run_flow_project, AttractorApiService};
use crate::run_registry::{live_run_registry, resolve_execution_lock, LiveRunGuard};
use crate::runtime_control::RuntimeControlService;
use crate::types::{
    absolutize_path, trimmed_option, validation_error_response, ContinuePipelineRequest,
    ResolvedContinueFlow, RuntimeRouteResponse,
};

impl AttractorApiService {
    pub fn continue_pipeline_route(
        &self,
        pipeline_id: &str,
        mut request: ContinuePipelineRequest,
    ) -> RuntimeRouteResponse {
        let store = RunStore::for_settings(&self.settings);
        let source = match store.read_run_meta(pipeline_id) {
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
        let (flow_name, flow, flow_files, project_path, node_overrides, roles) = if mode
            == "snapshot"
        {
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
                // It also keeps the source's override and role layers.
                Ok(Some(flow)) => (
                    flow_name,
                    flow,
                    flow_files,
                    None,
                    source_record
                        .map(|record| record.node_overrides.clone())
                        .unwrap_or_default(),
                    source_record
                        .map(|record| record.role_settings.clone())
                        .unwrap_or_default(),
                ),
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
                Ok(loaded) => (
                    flow_name,
                    loaded.flow,
                    Some(loaded.manifest),
                    project_path,
                    BTreeMap::new(),
                    loaded.roles,
                ),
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
        // A continuation is a new launch: it resolves from its project's
        // current model settings and LLM profiles, and executes with the
        // current execution configuration.
        let captured_settings = match self
            .launch_settings(&absolutize_path(&lock_project))
            .and_then(|(core, _, mut captured)| {
                let native = source_record.is_some_and(|record| record.execution_mode == "native");
                captured.insert(
                    "internal.execution_configuration_snapshot".into(),
                    self.execution_configuration_snapshot(&core, native)?,
                );
                Ok(captured)
            }) {
            Ok(captured) => captured,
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
                node_overrides,
                roles,
                captured_settings,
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
                .read_run_meta(pipeline_id)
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
}
