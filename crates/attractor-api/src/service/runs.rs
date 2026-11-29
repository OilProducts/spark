//! The runs list and run metadata updates.

use std::fs;

use attractor_runtime::RunStore;
use serde_json::{json, Value};
use spark_common::settings::SparkSettings;

use super::AttractorApiService;
use crate::types::{
    absolutize_path, trimmed_option, PipelineMetadataUpdateRequest, RuntimeRouteResponse,
};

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
        "llm_provider": "",
        "reasoning_effort": null,
        "started_at": "",
    })
}

fn run_sort_key(value: &Value) -> String {
    value
        .get("started_at")
        .or_else(|| value.get("ended_at"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}
