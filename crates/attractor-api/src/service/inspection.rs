//! Read-only pipeline routes: detail, checkpoint, context, result,
//! journal, events, executions and graph preview.

use attractor_runtime::{RunBundle, RunStore, RuntimeControls};
use serde_json::{json, Value};

use super::{run_flow_project, AttractorApiService};
use crate::preview::child_preview_map;
use crate::runtime_control::{runtime_error_response, RuntimeControlService};
use crate::types::RuntimeRouteResponse;

impl AttractorApiService {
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
        let bundle = match store.read_run_meta(pipeline_id) {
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
        if matches!(status.as_str(), "queued" | "running" | "cancel_requested") {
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
        let bundle = match store.read_run_meta(pipeline_id) {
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
        let bundle = match store.read_run_meta(pipeline_id) {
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
        let Some(after_sequence) = after_sequence else {
            return match store.read_run_meta(pipeline_id) {
                Ok(Some(_)) => RuntimeRouteResponse::event_stream(200, ""),
                Ok(None) => RuntimeRouteResponse::json(404, json!({"detail": "Unknown pipeline"})),
                Err(error) => RuntimeRouteResponse::json(500, json!({"detail": error.to_string()})),
            };
        };
        let bundle = match store.read_run_bundle(pipeline_id) {
            Ok(Some(bundle)) => bundle,
            Ok(None) => {
                return RuntimeRouteResponse::json(404, json!({"detail": "Unknown pipeline"}))
            }
            Err(error) => {
                return RuntimeRouteResponse::json(500, json!({"detail": error.to_string()}))
            }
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

    pub fn get_pipeline_graph_preview(
        &self,
        pipeline_id: &str,
        expand_children: bool,
    ) -> RuntimeRouteResponse {
        let store = RunStore::for_settings(&self.settings);
        let bundle = match store.read_run_meta(pipeline_id) {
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
            attractor_dsl::flow_preview_payload(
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
                ("provider".to_string(), json!("")),
                ("llm_provider".to_string(), json!("")),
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

fn is_terminal_status(status: &str) -> bool {
    matches!(
        status,
        "completed" | "failed" | "validation_error" | "paused" | "canceled"
    )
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
