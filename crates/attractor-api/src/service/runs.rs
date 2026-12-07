//! The runs list and run metadata updates.

use attractor_runtime::RunStore;
use serde_json::{json, Value};
use spark_common::project::normalize_project_path;
use spark_common::settings::SparkSettings;

use super::AttractorApiService;
use crate::types::{trimmed_option, PipelineMetadataUpdateRequest, RuntimeRouteResponse};

impl AttractorApiService {
    pub fn list_runs(&self) -> RuntimeRouteResponse {
        self.list_runs_for_project(None)
    }

    pub fn list_runs_for_project(&self, project_path: Option<&str>) -> RuntimeRouteResponse {
        match list_run_records(&self.settings, project_path) {
            Ok(runs) => RuntimeRouteResponse::json(200, json!({"runs": runs})),
            Err(error) => RuntimeRouteResponse::json(500, json!({"detail": error})),
        }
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
        if let Ok(Some(bundle)) = store.read_run_meta(pipeline_id) {
            let _ = store.append_event(
                &bundle.paths,
                attractor_runtime::run_metadata_event_with_graph_paths(&updated, &bundle.paths),
            );
        }
        RuntimeRouteResponse::json(200, json!(updated))
    }
}

fn list_run_records(
    settings: &SparkSettings,
    project_path_filter: Option<&str>,
) -> Result<Vec<Value>, String> {
    let normalized_filter = match project_path_filter.and_then(|value| trimmed_option(Some(value)))
    {
        Some(path) => normalize_project_path(&path)
            .map_err(|error| error.to_string())?
            .map(|path| path.to_string_lossy().into_owned()),
        None => None,
    };
    let store = RunStore::for_settings(settings);
    let records = store
        .list_run_records_with_usage_for_project(normalized_filter.as_deref())
        .map_err(|error| error.to_string())?;
    records
        .into_iter()
        .map(|record| {
            let mut value = serde_json::to_value(record).map_err(|error| error.to_string())?;
            // Launch inputs can be large; the runs list stays lean and the
            // detail endpoint remains the only place they are exposed.
            if let Some(object) = value.as_object_mut() {
                object.remove("launch_context");
            }
            Ok(value)
        })
        .collect()
}
