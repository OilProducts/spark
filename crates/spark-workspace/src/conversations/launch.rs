//! Launching workspace flow runs, from the API, triggers and approved requests.

use spark_common::iso_now;
use std::collections::BTreeMap;

use attractor_api::{NodeOverride, PipelineStartRequest, RuntimeRouteResponse};
use serde_json::{json, Map, Value};
use spark_common::agent_settings::HarnessIdentity;
use spark_common::segments::{non_empty_string, remove_key, set_string_value, set_value};
use spark_common::settings::SparkSettings;
use spark_storage::conversation::{ArtifactChange, ArtifactCollection, ArtifactOutcome};
use spark_triggers::TriggerActivationRequest;

use crate::errors::{WorkspaceError, WorkspaceResult};
use crate::projects::normalize_project_path_or_400;

use super::paths::normalize_or_raw_project_path;
use super::types::RunLaunchRequest;
use super::WorkspaceConversationService;

impl WorkspaceConversationService {
    /// Launches a flow, owned by the conversation its handle names, if any,
    /// and delivers whatever the run already reported.
    pub fn launch_workspace_run(&self, request: RunLaunchRequest) -> WorkspaceResult<Value> {
        let response = self.start_workspace_run(request)?;
        if let Some(conversation_id) = response["conversation_id"].as_str() {
            let _ =
                crate::inbox::process_conversation(&self.settings, &self.store, conversation_id);
        }
        Ok(response)
    }

    /// The checks `launch_workspace_run` makes of a launch into
    /// `project_path` before it starts anything.
    pub(crate) fn validate_run_launch(&self, request: &RunLaunchRequest) -> WorkspaceResult<()> {
        let payload = normalize_run_launch_request_payload(request.clone())?;
        ensure_flow_exists(
            &self.settings,
            request.project_path.as_deref(),
            &payload.flow_name,
        )
    }

    /// `launch_workspace_run` without delivery, for launches under a mission
    /// or role lock.
    pub(crate) fn start_workspace_run(&self, request: RunLaunchRequest) -> WorkspaceResult<Value> {
        let conversation_handle = request
            .conversation_handle
            .as_deref()
            .and_then(non_empty_string);
        let explicit_project_path = request
            .project_path
            .as_deref()
            .and_then(non_empty_string)
            .map(|value| normalize_project_path_or_400(&value))
            .transpose()?;
        let run_id = request.run_id.clone();
        let payload = normalize_run_launch_request_payload(request)?;

        let repository = self.repository();
        let mut launch_artifact: Option<FlowLaunchArtifactCreated> = None;
        let project_path = if let Some(handle) = conversation_handle.as_deref() {
            let handle_match = repository
                .find_conversation_by_handle(handle)?
                .ok_or_else(|| {
                    WorkspaceError::NotFound(format!(
                        "Unknown conversation handle: {handle}. Verify the handle shown in the thread UI and try again."
                    ))
                })?;
            if let Some(explicit_project_path) = explicit_project_path.as_deref() {
                if explicit_project_path
                    != normalize_or_raw_project_path(&handle_match.project_path)
                {
                    return Err(WorkspaceError::Validation(
                        "Explicit --project path does not match the project bound to the conversation handle."
                            .to_string(),
                    ));
                }
            }
            ensure_flow_exists(
                &self.settings,
                Some(&handle_match.project_path),
                &payload.flow_name,
            )?;
            launch_artifact = Some(self.create_flow_launch_artifact(
                &handle_match.conversation_id,
                &handle_match.project_path,
                &handle_match.conversation_handle,
                &payload,
            )?);
            handle_match.project_path
        } else {
            let project_path = explicit_project_path.ok_or_else(|| {
                WorkspaceError::Validation(
                    "Project path is required when conversation_handle is omitted.".to_string(),
                )
            })?;
            ensure_flow_exists(&self.settings, Some(&project_path), &payload.flow_name)?;
            project_path
        };

        let mut artifact_value = flow_launch_artifact_payload(&payload, &project_path);
        if let Some(run_id) = run_id {
            artifact_value["run_id"] = json!(run_id);
        }
        let owner = launch_artifact
            .as_ref()
            .map(|artifact| artifact.conversation_id.as_str());
        let launch_response = self.start_workspace_flow_route_response(
            &project_path,
            Some(&project_path),
            &payload.flow_name,
            &artifact_value,
            owner,
        );
        let outcome = flow_start_outcome_from_response(&launch_response);
        if let (Some(owner), Ok(outcome)) = (owner, outcome.as_ref()) {
            self.register_launch(owner, &outcome.run_id, &payload.flow_name, &payload.summary);
        }
        if let Some(artifact) = launch_artifact.as_ref() {
            self.note_flow_launch_result(artifact, &payload.flow_name, outcome.as_ref())?;
        }
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(error) => {
                return Err(if launch_response.status_code >= 400 {
                    runtime_response_workspace_error(launch_response, "Flow launch failed")
                } else {
                    WorkspaceError::Internal(error.detail)
                });
            }
        };

        let mut response = serde_json::Map::from_iter([
            ("ok".to_string(), json!(true)),
            ("status".to_string(), json!(outcome.status.as_str())),
            ("flow_name".to_string(), json!(payload.flow_name)),
            ("project_path".to_string(), json!(project_path)),
        ]);
        response.insert("run_id".to_string(), json!(outcome.run_id));
        if let Some(handle) = conversation_handle {
            response.insert("conversation_handle".to_string(), json!(handle));
        }
        if let Some(artifact) = launch_artifact {
            response.insert(
                "conversation_id".to_string(),
                json!(artifact.conversation_id),
            );
            response.insert("flow_launch_id".to_string(), json!(artifact.flow_launch_id));
            response.insert("segment_id".to_string(), json!(artifact.segment_id));
            response.insert("turn_id".to_string(), json!(artifact.turn_id));
        }
        Ok(Value::Object(response))
    }

    pub fn launch_trigger_flow(
        &self,
        request: TriggerActivationRequest,
    ) -> WorkspaceResult<String> {
        let flow_name = request.action.flow_name.clone();
        // The run's project and working directory are the trigger's project.
        let working_directory = request.project_path.clone();
        let flow = read_flow(&self.settings, Some(&working_directory), &flow_name)?;
        let summary = format!(
            "The trigger “{}” started {flow_name}.",
            request.trigger_name
        );
        // The trigger's data supplies the flow's launch inputs by their keys,
        // as the launch form does; a required one it lacks stops the launch.
        let inputs = trigger_launch_inputs(&flow, &request.action.static_context)?;
        let launch_context = Value::Object(
            inputs
                .into_iter()
                .chain([
                    (
                        "context.trigger_static".to_string(),
                        Value::Object(request.action.static_context.clone()),
                    ),
                    (
                        "context.trigger_payload".to_string(),
                        request.source_payload,
                    ),
                    (
                        "context.spark_trigger".to_string(),
                        json!({
                            "trigger_id": request.trigger_id,
                            "trigger_name": request.trigger_name,
                            "source_type": request.source_type,
                        }),
                    ),
                ])
                .collect(),
        );
        // A trigger's runs are named after it, so they read as its runs in run lists.
        let artifact = json!({
            "flow_name": flow_name.clone(),
            "title": request.trigger_name,
            "summary": summary,
            "project_path": working_directory.clone(),
            "launch_context": launch_context,
            "execution_profile_id": request.action.execution_profile_id,
        });
        let response = self.start_workspace_flow_route_response(
            &working_directory,
            Some(&working_directory),
            &flow_name,
            &artifact,
            None,
        );
        flow_start_outcome_from_response(&response)
            .map(|outcome| outcome.run_id)
            .map_err(|failure| WorkspaceError::Internal(failure.detail))
    }

    fn create_flow_launch_artifact(
        &self,
        conversation_id: &str,
        project_path: &str,
        conversation_handle: &str,
        payload: &NormalizedFlowRunRequestPayload,
    ) -> WorkspaceResult<FlowLaunchArtifactCreated> {
        self.require_conversation_in_project(conversation_id, project_path)?;
        let now = iso_now();
        let flow_launch_id = random_artifact_id("flow-launch");
        let mut launch = json!({
            "id": flow_launch_id.clone(),
            "created_at": now.clone(),
            "updated_at": now,
            "flow_name": payload.flow_name.clone(),
            "summary": payload.summary.clone(),
            "project_path": project_path,
            "conversation_id": conversation_id,
            "status": "pending",
        });
        copy_payload_options_to_artifact(&mut launch, payload);
        let created = changed_artifacts(
            self.repository()
                .change_artifacts(
                    conversation_id,
                    project_path,
                    vec![ArtifactChange::Create {
                        collection: ArtifactCollection::FlowLaunches,
                        artifact: launch,
                        owner: None,
                        anchor_kind: "flow_launch".to_string(),
                    }],
                    Some(format!(
                        "Created flow launch {flow_launch_id} for {}.",
                        payload.flow_name
                    )),
                )?
                .1,
            "",
            "",
            "Conversation has no assistant turn that can own a flow launch.",
        )?;
        Ok(FlowLaunchArtifactCreated {
            conversation_id: conversation_id.to_string(),
            project_path: project_path.to_string(),
            conversation_handle: conversation_handle.to_string(),
            segment_id: format!("segment-artifact-{flow_launch_id}"),
            flow_launch_id,
            turn_id: created[0]["source_turn_id"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
        })
    }

    fn note_flow_launch_result(
        &self,
        artifact: &FlowLaunchArtifactCreated,
        flow_name: &str,
        outcome: Result<&WorkspaceFlowStartOutcome, &WorkspaceFlowStartFailure>,
    ) -> WorkspaceResult<()> {
        let message = match outcome {
            Ok(outcome) => format!(
                "Launched flow launch {} as run {} using {flow_name}.",
                artifact.flow_launch_id, outcome.run_id
            ),
            Err(error) => format!(
                "Flow launch {} failed to launch: {}",
                artifact.flow_launch_id, error.detail
            ),
        };
        changed_artifacts(
            self.repository()
                .change_artifacts(
                    &artifact.conversation_id,
                    &artifact.project_path,
                    vec![ArtifactChange::LaunchResult {
                        collection: ArtifactCollection::FlowLaunches,
                        artifact_id: artifact.flow_launch_id.clone(),
                        result: outcome
                            .map(|outcome| outcome.run_id.clone())
                            .map_err(|error| error.detail.clone()),
                    }],
                    Some(message),
                )?
                .1,
            "Unknown flow launch.",
            "Flow launch already has its result in status",
            "",
        )?;
        Ok(())
    }

    /// Starts `flow_name` in `working_directory`, resolving it through
    /// `project_path`'s definitions (none: bundled only).
    /// The run is owned by the `owner` conversation, and by no other, whatever
    /// the artifact's launch context says.
    fn start_workspace_flow_route_response(
        &self,
        working_directory: &str,
        project_path: Option<&str>,
        flow_name: &str,
        artifact: &Value,
        owner: Option<&str>,
    ) -> RuntimeRouteResponse {
        let launch_context = crate::inbox::owned_launch_context(
            artifact
                .get("launch_context")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default(),
            owner,
        );
        let execution_profile_id = artifact
            .get("execution_profile_id")
            .and_then(Value::as_str)
            .and_then(non_empty_string);
        // A malformed value fails the launch rather than dropping the overrides.
        let node_overrides = match serde_json::from_value(
            artifact.get("node_overrides").cloned().unwrap_or_default(),
        ) {
            Ok(node_overrides) => node_overrides,
            Err(error) => {
                return RuntimeRouteResponse::json(
                    200,
                    json!({"status": "validation_error", "error": format!("Invalid node_overrides: {error}")}),
                )
            }
        };
        let response = self
            .runtime_api_service()
            .start_pipeline(PipelineStartRequest {
                run_id: artifact
                    .get("run_id")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                flow_name: Some(flow_name.to_string()),
                working_directory: working_directory.to_string(),
                project_path: project_path.map(str::to_string),
                model: artifact
                    .get("model")
                    .and_then(Value::as_str)
                    .and_then(non_empty_string),
                llm_provider: artifact
                    .get("llm_provider")
                    .and_then(Value::as_str)
                    .and_then(non_empty_string),
                llm_profile: artifact
                    .get("llm_profile")
                    .and_then(Value::as_str)
                    .and_then(non_empty_string),
                reasoning_effort: artifact
                    .get("reasoning_effort")
                    .and_then(Value::as_str)
                    .and_then(non_empty_string),
                execution_profile_id,
                goal: artifact
                    .get("goal")
                    .and_then(Value::as_str)
                    .and_then(non_empty_string),
                launch_context: Some(launch_context.into_iter().collect()),
                node_overrides,
                title: artifact
                    .get("title")
                    .and_then(Value::as_str)
                    .and_then(non_empty_string),
                ..PipelineStartRequest::default()
            });
        if let Ok(outcome) = flow_start_outcome_from_response(&response) {
            let request = artifact
                .get("summary")
                .and_then(Value::as_str)
                .and_then(non_empty_string);
            self.spawn_run_title_generation(outcome.run_id, request);
        }
        response
    }

    /// Launches an approved request of `conversation_id`'s, owned by it.
    pub(crate) fn launch_workspace_flow(
        &self,
        conversation_id: &str,
        project_path: &str,
        flow_name: &str,
        artifact: &Value,
    ) -> Result<String, String> {
        let response = self.start_workspace_flow_route_response(
            project_path,
            Some(project_path),
            flow_name,
            artifact,
            Some(conversation_id),
        );
        let run_id = flow_start_outcome_from_response(&response)
            .map(|outcome| outcome.run_id)
            .map_err(|failure| failure.detail)?;
        let summary = artifact["summary"].as_str().unwrap_or_default();
        self.register_launch(conversation_id, &run_id, flow_name, summary);
        Ok(run_id)
    }

    /// Adds a launched run to its owner's roster. The run already reports
    /// through its owner context, so a failure here is only logged.
    fn register_launch(&self, conversation_id: &str, run_id: &str, flow_name: &str, summary: &str) {
        if let Err(error) = crate::inbox::register_launch(
            &self.settings,
            &self.store,
            conversation_id,
            run_id,
            flow_name,
            summary,
        ) {
            eprintln!(
                "Run {run_id} could not join the roster of conversation {conversation_id}: {error}"
            );
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
struct NormalizedFlowRunRequestPayload {
    flow_name: String,
    summary: String,
    goal: Option<String>,
    launch_context: Option<BTreeMap<String, Value>>,
    model: Option<String>,
    llm_provider: Option<String>,
    llm_profile: Option<String>,
    reasoning_effort: Option<String>,
    execution_profile_id: Option<String>,
    node_overrides: Option<BTreeMap<String, NodeOverride>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FlowLaunchArtifactCreated {
    conversation_id: String,
    project_path: String,
    conversation_handle: String,
    flow_launch_id: String,
    segment_id: String,
    turn_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WorkspaceFlowStartOutcome {
    run_id: String,
    status: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WorkspaceFlowStartFailure {
    status: String,
    detail: String,
}

fn normalize_run_launch_request_payload(
    request: RunLaunchRequest,
) -> WorkspaceResult<NormalizedFlowRunRequestPayload> {
    normalize_flow_run_payload_fields(
        &request.flow_name,
        &request.summary,
        request.goal.as_deref(),
        request.launch_context.as_ref(),
        request.model.as_deref(),
        request.llm_provider.as_deref(),
        request.llm_profile.as_deref(),
        request.reasoning_effort.as_deref(),
        request.execution_profile_id.as_deref(),
        request.node_overrides,
        "spark run start",
    )
}

fn normalize_flow_run_payload_fields(
    flow_name: &str,
    summary: &str,
    goal: Option<&str>,
    launch_context: Option<&Value>,
    model: Option<&str>,
    llm_provider: Option<&str>,
    llm_profile: Option<&str>,
    reasoning_effort: Option<&str>,
    execution_profile_id: Option<&str>,
    node_overrides: Option<BTreeMap<String, NodeOverride>>,
    source_name: &str,
) -> WorkspaceResult<NormalizedFlowRunRequestPayload> {
    let flow_name = non_empty_string(flow_name).ok_or_else(|| {
        WorkspaceError::Validation(format!("{source_name} requires a non-empty flow_name."))
    })?;
    let summary = non_empty_string(summary).ok_or_else(|| {
        WorkspaceError::Validation(format!("{source_name} requires a non-empty summary."))
    })?;
    Ok(NormalizedFlowRunRequestPayload {
        flow_name,
        summary,
        goal: goal.and_then(non_empty_string),
        launch_context: normalize_launch_context_value(launch_context, source_name)?,
        model: model.and_then(non_empty_string),
        llm_provider: llm_provider
            .and_then(non_empty_string)
            .map(|value| value.to_lowercase()),
        llm_profile: llm_profile.and_then(non_empty_string),
        reasoning_effort: reasoning_effort
            .and_then(non_empty_string)
            .map(|value| launch_effort(llm_provider, value)),
        execution_profile_id: execution_profile_id.and_then(non_empty_string),
        node_overrides: node_overrides.filter(|overrides| !overrides.is_empty()),
    })
}

/// A flow launch's effort as its provider takes it: lowercase, except an ACP
/// harness's opaque ID, or one whose provider the launch resolves later.
pub(super) fn launch_effort(provider: Option<&str>, effort: String) -> String {
    match provider {
        Some(provider) if !provider.trim().is_empty() && !HarnessIdentity::is_acp(provider) => {
            effort.to_lowercase()
        }
        _ => effort,
    }
}

fn copy_payload_options_to_artifact(target: &mut Value, payload: &NormalizedFlowRunRequestPayload) {
    set_optional_artifact_string(target, "goal", payload.goal.as_deref());
    if let Some(launch_context) = payload.launch_context.as_ref() {
        set_value(
            target,
            "launch_context",
            Value::Object(Map::from_iter(
                launch_context
                    .iter()
                    .map(|(key, value)| (key.clone(), value.clone())),
            )),
        );
    } else {
        remove_key(target, "launch_context");
    }
    set_optional_artifact_string(target, "model", payload.model.as_deref());
    set_optional_artifact_string(target, "llm_provider", payload.llm_provider.as_deref());
    set_optional_artifact_string(target, "llm_profile", payload.llm_profile.as_deref());
    set_optional_artifact_string(
        target,
        "reasoning_effort",
        payload.reasoning_effort.as_deref(),
    );
    set_optional_artifact_string(
        target,
        "execution_profile_id",
        payload.execution_profile_id.as_deref(),
    );
    match payload.node_overrides.as_ref() {
        Some(node_overrides) => set_value(target, "node_overrides", json!(node_overrides)),
        None => remove_key(target, "node_overrides"),
    }
}

fn flow_launch_artifact_payload(
    payload: &NormalizedFlowRunRequestPayload,
    project_path: &str,
) -> Value {
    let mut artifact = json!({
        "flow_name": payload.flow_name,
        "summary": payload.summary,
        "project_path": project_path,
    });
    copy_payload_options_to_artifact(&mut artifact, payload);
    artifact
}

fn flow_start_outcome_from_response(
    response: &RuntimeRouteResponse,
) -> Result<WorkspaceFlowStartOutcome, WorkspaceFlowStartFailure> {
    if response.status_code >= 400 {
        return Err(WorkspaceFlowStartFailure {
            status: "failed".to_string(),
            detail: runtime_response_detail(response, "Flow launch failed")
                .unwrap_or_else(|| "Flow launch failed.".to_string()),
        });
    }
    let status = response
        .body
        .get("status")
        .and_then(Value::as_str)
        .and_then(non_empty_string)
        .unwrap_or_else(|| "failed".to_string());
    if !matches!(status.as_str(), "started" | "queued") {
        return Err(WorkspaceFlowStartFailure {
            status,
            detail: runtime_response_detail(response, "Flow run could not be started")
                .unwrap_or_else(|| "Flow run could not be started.".to_string()),
        });
    }
    let Some(run_id) = response
        .body
        .get("run_id")
        .and_then(Value::as_str)
        .and_then(non_empty_string)
    else {
        return Err(WorkspaceFlowStartFailure {
            status,
            detail: "Flow run did not return a run id.".to_string(),
        });
    };
    Ok(WorkspaceFlowStartOutcome { run_id, status })
}

pub(super) fn runtime_response_detail(
    response: &RuntimeRouteResponse,
    fallback: &str,
) -> Option<String> {
    response
        .body
        .get("detail")
        .and_then(|detail| {
            detail.as_str().map(str::to_string).or_else(|| {
                detail
                    .get("error")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
        })
        .or_else(|| {
            response
                .body
                .get("error")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .or_else(|| {
            if fallback.is_empty() {
                None
            } else {
                Some(fallback.to_string())
            }
        })
}

pub(super) fn runtime_response_workspace_error(
    response: RuntimeRouteResponse,
    fallback: &str,
) -> WorkspaceError {
    let detail =
        runtime_response_detail(&response, fallback).unwrap_or_else(|| fallback.to_string());
    match response.status_code {
        400 | 422 => WorkspaceError::Validation(detail),
        403 => WorkspaceError::Forbidden(detail),
        404 => WorkspaceError::NotFound(detail),
        409 => WorkspaceError::Conflict(detail),
        503 => WorkspaceError::ServiceUnavailable(detail),
        _ => WorkspaceError::Internal(detail),
    }
}

/// An update to one artifact: each field is set, or removed when `None`.
/// `from` lists the statuses it may change from; empty allows any.
/// The artifacts a change wrote, or why it was refused.
pub(super) fn changed_artifacts(
    outcome: ArtifactOutcome,
    unknown: &str,
    not_allowed: &str,
    no_owner: &str,
) -> WorkspaceResult<Vec<Value>> {
    let message = match outcome {
        ArtifactOutcome::Changed(artifacts) => return Ok(artifacts),
        ArtifactOutcome::Unknown { .. } => unknown.to_string(),
        ArtifactOutcome::NotAllowed { status, .. } => format!("{not_allowed} '{status}'."),
        ArtifactOutcome::NoOwner => no_owner.to_string(),
    };
    Err(WorkspaceError::Validation(message))
}

fn set_optional_artifact_string(target: &mut Value, key: &str, value: Option<&str>) {
    if let Some(value) = value.and_then(non_empty_string) {
        set_string_value(target, key, &value);
    } else {
        remove_key(target, key);
    }
}

pub(super) fn ensure_flow_exists(
    settings: &SparkSettings,
    project_path: Option<&str>,
    flow_name: &str,
) -> WorkspaceResult<()> {
    read_flow(settings, project_path, flow_name).map(|_| ())
}

fn read_flow(
    settings: &SparkSettings,
    project_path: Option<&str>,
    flow_name: &str,
) -> WorkspaceResult<attractor_core::FlowDefinition> {
    let flow_name = non_empty_string(flow_name)
        .ok_or_else(|| WorkspaceError::Validation("Flow name is required.".to_string()))?;
    match attractor_api::flow_roots(settings, project_path).read_named_flow_source(&flow_name) {
        Ok(source) => Ok(source.flow),
        Err(error) if error.status_code() == 404 => Err(WorkspaceError::NotFound(format!(
            "Unknown flow: {flow_name}"
        ))),
        Err(error) if error.status_code() == 400 => {
            Err(WorkspaceError::Validation(error.detail().to_string()))
        }
        Err(error) => Err(WorkspaceError::Internal(error.detail().to_string())),
    }
}

/// The flow's launch inputs a trigger's data sets, by input key. Fails naming
/// each required input the data leaves unset, so no run starts without it.
fn trigger_launch_inputs(
    flow: &attractor_core::FlowDefinition,
    static_context: &Map<String, Value>,
) -> WorkspaceResult<Map<String, Value>> {
    let mut inputs = Map::new();
    let mut missing = Vec::new();
    for input in &flow.inputs {
        let value = static_context
            .get(&input.key)
            .or(input.default.as_ref())
            .filter(|value| {
                !value.is_null() && value.as_str().is_none_or(|text| !text.trim().is_empty())
            });
        if let Some(value) = value {
            inputs.insert(input.key.clone(), value.clone());
        } else if input.required {
            missing.push(match non_empty_string(&input.label) {
                Some(label) if label != input.key => format!("{label} ({})", input.key),
                _ => input.key.clone(),
            });
        }
    }
    if missing.is_empty() {
        return Ok(inputs);
    }
    let title = non_empty_string(&flow.title).unwrap_or_else(|| flow.id.clone());
    Err(WorkspaceError::Validation(format!(
        "{title} needs {} to start. Set it on the trigger, under What each run needs.",
        missing.join(", ")
    )))
}

fn normalize_launch_context_value(
    value: Option<&Value>,
    source_name: &str,
) -> WorkspaceResult<Option<BTreeMap<String, Value>>> {
    let Some(value) = value else {
        return Ok(None);
    };
    let Some(object) = value.as_object() else {
        return Err(WorkspaceError::Validation(format!(
            "{source_name} launch_context must be an object."
        )));
    };
    if object.is_empty() {
        return Ok(None);
    }
    let mut normalized = BTreeMap::new();
    for (key, entry) in object {
        if !key.starts_with("context.") {
            return Err(WorkspaceError::Validation(format!(
                "{source_name} launch_context key must use the context.* namespace: {key}"
            )));
        }
        normalized.insert(key.clone(), entry.clone());
    }
    Ok(Some(normalized))
}

pub(super) fn random_artifact_id(prefix: &str) -> String {
    let hex = uuid::Uuid::new_v4().simple().to_string();
    format!("{prefix}-{}", &hex[..12])
}
