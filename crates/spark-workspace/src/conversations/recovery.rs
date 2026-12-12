//! Retrying and continuing workspace runs.

use spark_common::iso_now;

use attractor_api::ContinuePipelineRequest;
use serde_json::{json, Map, Value};
use spark_common::segments::non_empty_string;
use spark_storage::conversation::{ArtifactChange, ArtifactCollection};
use spark_storage::ConversationHandleMatch;

use crate::errors::{WorkspaceError, WorkspaceResult};
use crate::projects::normalize_project_path_or_400;

use super::launch::{
    changed_artifacts, random_artifact_id, runtime_response_detail,
    runtime_response_workspace_error,
};
use super::paths::normalize_or_raw_project_path;
use super::types::{RunContinueRequest, RunRetryRequest};
use super::WorkspaceConversationService;

impl WorkspaceConversationService {
    pub fn retry_workspace_run(
        &self,
        run_id: &str,
        request: RunRetryRequest,
    ) -> WorkspaceResult<Value> {
        self.admit_recovery(run_id, true, || self.retry_run(run_id, request))
    }

    fn retry_run(&self, run_id: &str, request: RunRetryRequest) -> WorkspaceResult<Value> {
        let source_run_id = non_empty_string(run_id)
            .ok_or_else(|| WorkspaceError::Validation("Run id is required.".to_string()))?;
        let (selection, _project_override) =
            self.resolve_run_conversation(request.conversation_handle.as_deref(), None)?;
        let recovery = if let Some(selection) = selection.as_ref() {
            Some(self.create_run_recovery_artifact(
                selection,
                json!({
                    "operation": "retry",
                    "source_run_id": source_run_id,
                    "result_run_id": source_run_id,
                    "status": "pending",
                }),
            )?)
        } else {
            None
        };

        let route_response = self
            .runtime_api_service()
            .retry_pipeline_route(&source_run_id);
        if route_response.status_code >= 400 {
            if let (Some(selection), Some(recovery)) = (selection.as_ref(), recovery.as_ref()) {
                self.note_run_recovery_result(
                    selection,
                    recovery,
                    &source_run_id,
                    "failed",
                    runtime_response_detail(&route_response, "Retry failed").as_deref(),
                )?;
            }
            return Err(runtime_response_workspace_error(
                route_response,
                "Retry failed",
            ));
        }

        let status = route_response
            .body
            .get("status")
            .and_then(Value::as_str)
            .and_then(non_empty_string)
            .unwrap_or_else(|| "started".to_string());
        let result_run_id = route_response
            .body
            .get("run_id")
            .and_then(Value::as_str)
            .and_then(non_empty_string)
            .unwrap_or_else(|| source_run_id.clone());
        let recovery_error = route_response
            .body
            .get("error")
            .and_then(Value::as_str)
            .and_then(non_empty_string);
        let recovery_status = if status == "validation_error" {
            "failed"
        } else {
            status.as_str()
        };
        if let (Some(selection), Some(recovery)) = (selection.as_ref(), recovery.as_ref()) {
            self.note_run_recovery_result(
                selection,
                recovery,
                &result_run_id,
                recovery_status,
                recovery_error.as_deref(),
            )?;
        }

        let mut response = recovery_response_base(
            status != "validation_error" && recovery_error.is_none(),
            "retry",
            &source_run_id,
            &result_run_id,
            &status,
        );
        if let Some(selection) = selection.as_ref() {
            response.insert(
                "conversation_handle".to_string(),
                json!(selection.conversation_handle),
            );
            response.insert(
                "conversation_id".to_string(),
                json!(selection.conversation_id),
            );
        }
        if let Some(recovery) = recovery.as_ref() {
            response.insert(
                "run_recovery_id".to_string(),
                json!(recovery.run_recovery_id),
            );
            response.insert("segment_id".to_string(), json!(recovery.segment_id));
            response.insert("turn_id".to_string(), json!(recovery.turn_id));
        }
        if let Some(error) = recovery_error {
            response.insert("error".to_string(), json!(error));
        }
        Ok(Value::Object(response))
    }

    pub fn continue_workspace_run(
        &self,
        run_id: &str,
        request: RunContinueRequest,
    ) -> WorkspaceResult<Value> {
        self.admit_recovery(run_id, false, || self.continue_run(run_id, request))
    }

    fn continue_run(&self, run_id: &str, request: RunContinueRequest) -> WorkspaceResult<Value> {
        let source_run_id = non_empty_string(run_id)
            .ok_or_else(|| WorkspaceError::Validation("Run id is required.".to_string()))?;
        let mode = request.flow_source_mode.trim().to_lowercase();
        if !matches!(mode.as_str(), "snapshot" | "flow_name") {
            return Err(WorkspaceError::Validation(
                "flow_source_mode must be either snapshot or flow_name.".to_string(),
            ));
        }
        let start_node = non_empty_string(&request.start_node)
            .ok_or_else(|| WorkspaceError::Validation("start_node is required.".to_string()))?;
        let flow_name = request.flow_name.as_deref().and_then(non_empty_string);
        let flow_name = if mode == "flow_name" {
            Some(flow_name.ok_or_else(|| {
                WorkspaceError::Validation(
                    "flow_name is required when flow_source_mode is flow_name.".to_string(),
                )
            })?)
        } else {
            None
        };
        let model = request.model.as_deref().and_then(non_empty_string);
        let llm_provider = request.llm_provider.as_deref().and_then(non_empty_string);
        let reasoning_effort = request
            .reasoning_effort
            .as_deref()
            .and_then(non_empty_string);
        let (selection, project_override) = self.resolve_run_conversation(
            request.conversation_handle.as_deref(),
            request.project_path.as_deref(),
        )?;
        let recovery = if let Some(selection) = selection.as_ref() {
            Some(self.create_run_recovery_artifact(
                selection,
                json!({
                    "operation": "continue",
                    "source_run_id": source_run_id,
                    "result_run_id": "",
                    "status": "pending",
                    "start_node": start_node.clone(),
                    "flow_source_mode": mode.clone(),
                    "flow_name": flow_name.clone(),
                    "model": model.clone(),
                    "llm_provider": llm_provider.clone(),
                    "reasoning_effort": reasoning_effort.clone(),
                }),
            )?)
        } else {
            None
        };

        let route_response = self.runtime_api_service().continue_pipeline_route(
            &source_run_id,
            ContinuePipelineRequest {
                start_node: start_node.clone(),
                flow_source_mode: mode.clone(),
                flow_name: flow_name.clone(),
                project_path: project_override.clone(),
                working_directory: project_override.clone(),
                model,
                llm_provider,
                reasoning_effort,
            },
        );
        if route_response.status_code >= 400 {
            if let (Some(selection), Some(recovery)) = (selection.as_ref(), recovery.as_ref()) {
                self.note_run_recovery_result(
                    selection,
                    recovery,
                    "",
                    "failed",
                    runtime_response_detail(&route_response, "Continue failed").as_deref(),
                )?;
            }
            return Err(runtime_response_workspace_error(
                route_response,
                "Continue failed",
            ));
        }

        let status = route_response
            .body
            .get("status")
            .and_then(Value::as_str)
            .and_then(non_empty_string)
            .unwrap_or_else(|| "started".to_string());
        let result_run_id = route_response
            .body
            .get("run_id")
            .and_then(Value::as_str)
            .and_then(non_empty_string)
            .unwrap_or_default();
        let recovery_error = route_response
            .body
            .get("error")
            .and_then(Value::as_str)
            .and_then(non_empty_string);
        let recovery_status = if status == "validation_error" || recovery_error.is_some() {
            "failed"
        } else {
            status.as_str()
        };
        if let (Some(selection), Some(recovery)) = (selection.as_ref(), recovery.as_ref()) {
            self.note_run_recovery_result(
                selection,
                recovery,
                &result_run_id,
                recovery_status,
                recovery_error.as_deref(),
            )?;
        }

        let mut response = recovery_response_base(
            status != "validation_error" && recovery_error.is_none(),
            "continue",
            &source_run_id,
            &result_run_id,
            &status,
        );
        response.insert("start_node".to_string(), json!(start_node));
        response.insert("flow_source_mode".to_string(), json!(mode));
        response.insert("continued_from_run_id".to_string(), json!(source_run_id));
        if let Some(flow_name) = flow_name {
            response.insert("flow_name".to_string(), json!(flow_name));
        }
        if let Some(selection) = selection.as_ref() {
            response.insert(
                "conversation_handle".to_string(),
                json!(selection.conversation_handle),
            );
            response.insert(
                "conversation_id".to_string(),
                json!(selection.conversation_id),
            );
        }
        if let Some(recovery) = recovery.as_ref() {
            response.insert(
                "run_recovery_id".to_string(),
                json!(recovery.run_recovery_id),
            );
            response.insert("segment_id".to_string(), json!(recovery.segment_id));
            response.insert("turn_id".to_string(), json!(recovery.turn_id));
        }
        if let Some(error) = recovery_error {
            response.insert("error".to_string(), json!(error));
        }
        Ok(Value::Object(response))
    }

    fn admit_recovery(
        &self,
        source: &str,
        retry: bool,
        resume: impl FnOnce() -> WorkspaceResult<Value>,
    ) -> WorkspaceResult<Value> {
        let Some(owner) = crate::inbox::run_owner(&self.settings, source.trim())? else {
            return resume();
        };
        let id = &owner.conversation_id;
        let result = crate::inbox::admit_launch(
            &self.settings,
            &self.store,
            Some(id),
            retry.then_some(owner.paths.run_id.as_str()),
            || {
                let result = resume()?;
                if result["ok"] == true {
                    let run = if retry {
                        &owner.paths.run_id
                    } else {
                        result["run_id"].as_str().unwrap_or_default()
                    };
                    let record = attractor_api::RunStore::for_settings(&self.settings)
                        .read_run_meta(run)
                        .map_err(|e| WorkspaceError::Internal(e.to_string()))?
                        .and_then(|meta| meta.record)
                        .ok_or_else(|| {
                            WorkspaceError::Internal(format!("Missing recovered run {run}"))
                        })?;
                    self.register_launch(
                        id,
                        run,
                        &record.flow_name,
                        record.title.as_deref().unwrap_or_default(),
                    );
                }
                Ok(result)
            },
        )?;
        let _ = crate::inbox::process_conversation(&self.settings, &self.store, id);
        Ok(result)
    }

    pub(super) fn resolve_run_conversation(
        &self,
        conversation_handle: Option<&str>,
        explicit_project_path: Option<&str>,
    ) -> WorkspaceResult<(Option<ConversationHandleMatch>, Option<String>)> {
        let explicit_project_path = explicit_project_path
            .and_then(non_empty_string)
            .map(|value| normalize_project_path_or_400(&value))
            .transpose()?;
        let Some(handle) = conversation_handle.and_then(non_empty_string) else {
            return Ok((None, explicit_project_path));
        };
        let handle_match = self
            .repository()
            .find_conversation_by_handle(&handle)?
            .ok_or_else(|| {
                WorkspaceError::NotFound(format!(
                    "Unknown conversation handle: {handle}. Verify the handle shown in the thread UI and try again."
                ))
            })?;
        if let Some(explicit_project_path) = explicit_project_path.as_deref() {
            if explicit_project_path != normalize_or_raw_project_path(&handle_match.project_path) {
                return Err(WorkspaceError::Validation(
                    "Explicit --project path does not match the project bound to the conversation handle."
                        .to_string(),
                ));
            }
        }
        Ok((Some(handle_match), explicit_project_path))
    }

    fn create_run_recovery_artifact(
        &self,
        selection: &ConversationHandleMatch,
        payload: Value,
    ) -> WorkspaceResult<RunRecoveryArtifactCreated> {
        self.require_conversation_in_project(&selection.conversation_id, &selection.project_path)?;
        let now = iso_now();
        let run_recovery_id = random_artifact_id("run-recovery");
        let mut record = payload.as_object().cloned().unwrap_or_default();
        record.insert("id".to_string(), json!(run_recovery_id.clone()));
        record.insert("created_at".to_string(), json!(now.clone()));
        record.insert("updated_at".to_string(), json!(now));
        record.insert("project_path".to_string(), json!(selection.project_path));
        record.insert(
            "conversation_id".to_string(),
            json!(selection.conversation_id),
        );
        let created = changed_artifacts(
            self.repository()
                .change_artifacts(
                    &selection.conversation_id,
                    &selection.project_path,
                    vec![ArtifactChange::Create {
                        collection: ArtifactCollection::RunRecoveries,
                        artifact: Value::Object(record),
                        owner: None,
                        anchor_kind: "run_recovery".to_string(),
                    }],
                    Some(format!("Created run recovery {run_recovery_id}.")),
                )?
                .1,
            "",
            "",
            "Conversation has no assistant turn that can own a run recovery.",
        )?;
        Ok(RunRecoveryArtifactCreated {
            segment_id: format!("segment-artifact-{run_recovery_id}"),
            run_recovery_id,
            turn_id: created[0]["source_turn_id"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
        })
    }

    fn note_run_recovery_result(
        &self,
        selection: &ConversationHandleMatch,
        recovery: &RunRecoveryArtifactCreated,
        result_run_id: &str,
        status: &str,
        recovery_error: Option<&str>,
    ) -> WorkspaceResult<()> {
        changed_artifacts(
            self.repository()
                .change_artifacts(
                    &selection.conversation_id,
                    &selection.project_path,
                    vec![ArtifactChange::RecoveryResult {
                        recovery_id: recovery.run_recovery_id.clone(),
                        status: status.to_string(),
                        result_run_id: result_run_id.to_string(),
                        error: recovery_error.and_then(non_empty_string),
                    }],
                    Some(format!(
                        "Updated run recovery {} to {status}.",
                        recovery.run_recovery_id
                    )),
                )?
                .1,
            "Unknown run recovery.",
            "Run recovery already has its result in status",
            "",
        )?;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RunRecoveryArtifactCreated {
    run_recovery_id: String,
    segment_id: String,
    turn_id: String,
}

fn recovery_response_base(
    ok: bool,
    operation: &str,
    source_run_id: &str,
    result_run_id: &str,
    status: &str,
) -> Map<String, Value> {
    Map::from_iter([
        ("ok".to_string(), json!(ok)),
        ("operation".to_string(), json!(operation)),
        ("source_run_id".to_string(), json!(source_run_id)),
        ("run_id".to_string(), json!(result_run_id)),
        ("status".to_string(), json!(status)),
    ])
}
