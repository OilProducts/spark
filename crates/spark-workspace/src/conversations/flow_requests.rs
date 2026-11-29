//! Agent flow-run requests and their review.

use serde_json::Value;
use spark_common::segments::non_empty_string;
use spark_storage::conversation::{
    ArtifactChange, ArtifactCollection, ArtifactOutcome, FlowRequestApproval,
};

use crate::errors::{WorkspaceError, WorkspaceResult};
use crate::projects::normalize_project_path_or_400;

use super::launch::{changed_artifacts, ensure_flow_exists, launch_effort};
use super::types::{
    FlowRunRequestCreateByHandleRequest, FlowRunRequestReviewRequest, MutationAck, RunLaunchRequest,
};
use super::WorkspaceConversationService;

impl WorkspaceConversationService {
    /// An agent's flow launch from its conversation: runs immediately, and a
    /// mission's or standing role's conversation launches through its owner.
    pub fn create_flow_run_request_by_handle(
        &self,
        conversation_handle: &str,
        request: FlowRunRequestCreateByHandleRequest,
    ) -> WorkspaceResult<Value> {
        let handle_match = self
            .repository()
            .find_conversation_by_handle(conversation_handle)?
            .ok_or_else(|| {
                WorkspaceError::NotFound(format!(
                    "Unknown conversation handle: {conversation_handle}. Verify the handle shown in the thread UI and try again."
                ))
            })?;
        ensure_flow_exists(
            &self.settings,
            Some(&handle_match.project_path),
            &request.flow_name,
        )?;
        let launch = RunLaunchRequest {
            flow_name: request.flow_name,
            summary: request.summary,
            conversation_handle: Some(conversation_handle.to_string()),
            project_path: None,
            goal: request.goal,
            launch_context: request.launch_context,
            model: request.model,
            llm_provider: request.llm_provider,
            llm_profile: request.llm_profile,
            reasoning_effort: request.reasoning_effort,
            execution_profile_id: request.execution_profile_id,
            node_overrides: request.node_overrides,
            run_id: None,
        };
        let (project, conversation) = (&handle_match.project_path, &handle_match.conversation_id);
        let missions = crate::missions::WorkspaceMissionService::new(
            self.settings.clone(),
            self.store.clone(),
        );
        let roles =
            crate::roles::WorkspaceRoleService::new(self.settings.clone(), self.store.clone());
        let response = if let Some(mission) = missions.conversation_mission(project, conversation) {
            missions.launch(project, &mission.id, launch, |launch| {
                self.start_workspace_run(launch)
            })?
        } else if let Some(role) = roles.conversation_role(project, conversation) {
            roles.launch(project, &role.name, launch, |launch| {
                self.start_workspace_run(launch)
            })?
        } else {
            self.start_workspace_run(launch)?
        };
        let _ = crate::inbox::process_conversation(&self.settings, &self.store, conversation);
        Ok(response)
    }

    pub fn review_flow_run_request(
        &self,
        conversation_id: &str,
        request_id: &str,
        request: FlowRunRequestReviewRequest,
    ) -> WorkspaceResult<MutationAck> {
        let since = self.watermark()?;
        self.apply_flow_run_request_review(conversation_id, request_id, request)?;
        self.mutation_ack_since(conversation_id, since)
    }

    fn apply_flow_run_request_review(
        &self,
        conversation_id: &str,
        request_id: &str,
        request: FlowRunRequestReviewRequest,
    ) -> WorkspaceResult<()> {
        let project_path = normalize_project_path_or_400(&request.project_path)?;
        let disposition = normalize_review_disposition(
            &request.disposition,
            "Flow run request disposition must be approved or rejected.",
        )?;
        let review_message = non_empty_string(&request.message)
            .ok_or_else(|| WorkspaceError::Validation("Review message is required.".to_string()))?;
        let repository = self.repository();
        if repository
            .read_head(conversation_id, Some(&project_path))?
            .is_none()
        {
            return Err(WorkspaceError::Validation(
                "Conversation not found for project.".to_string(),
            ));
        }
        let reviewed = |outcome: ArtifactOutcome| {
            changed_artifacts(
                outcome,
                "Unknown flow run request.",
                "Flow run request is not reviewable in status",
                "",
            )
        };
        if disposition == "rejected" {
            reviewed(
                repository
                    .change_artifacts(
                        conversation_id,
                        &project_path,
                        vec![ArtifactChange::RejectFlowRequest {
                            request_id: request_id.to_string(),
                            message: review_message,
                        }],
                        Some(format!("Rejected flow run request {request_id}.")),
                    )?
                    .1,
            )?;
            return Ok(());
        }

        let current = repository
            .read_artifact(
                conversation_id,
                ArtifactCollection::FlowRunRequests,
                request_id,
            )?
            .ok_or_else(|| WorkspaceError::Validation("Unknown flow run request.".to_string()))?;
        let approved_flow_name = request
            .flow_name
            .as_deref()
            .and_then(non_empty_string)
            .unwrap_or_else(|| {
                current["flow_name"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string()
            });
        ensure_flow_exists(&self.settings, Some(&project_path), &approved_flow_name)?;
        let lowercase = |value: Option<&String>| {
            value.map(|value| non_empty_string(value).map(|value| value.to_lowercase()))
        };
        let text = |value: Option<&String>| value.map(|value| non_empty_string(value));
        let provider = request
            .llm_provider
            .as_deref()
            .or_else(|| current["llm_provider"].as_str());
        let approval = FlowRequestApproval {
            flow_name: approved_flow_name.clone(),
            model: request
                .model
                .as_deref()
                .and_then(non_empty_string)
                .map(Some),
            llm_provider: lowercase(request.llm_provider.as_ref()),
            llm_profile: text(request.llm_profile.as_ref()),
            reasoning_effort: request
                .reasoning_effort
                .as_ref()
                .map(|value| non_empty_string(value).map(|value| launch_effort(provider, value))),
            execution_profile_id: text(request.execution_profile_id.as_ref()),
        };
        let approved = reviewed(
            repository
                .change_artifacts(
                    conversation_id,
                    &project_path,
                    vec![ArtifactChange::ApproveFlowRequest {
                        request_id: request_id.to_string(),
                        message: review_message,
                        approval,
                    }],
                    Some(format!("Approved flow run request {request_id}.")),
                )?
                .1,
        )?;
        let launch_artifact = approved.into_iter().next().unwrap_or_default();
        let result = self.launch_workspace_flow(
            conversation_id,
            &project_path,
            &approved_flow_name,
            &launch_artifact,
        );
        let message = match &result {
            Ok(run_id) => format!(
                "Launched flow run request {request_id} as run {run_id} using {approved_flow_name}."
            ),
            Err(error) => format!("Flow run request {request_id} failed to launch: {error}"),
        };
        // A decision made while the launch ran keeps its state, and the
        // result is then not recorded, except a started run, which a
        // rejection cannot stop.
        repository.change_artifacts(
            conversation_id,
            &project_path,
            vec![ArtifactChange::LaunchResult {
                collection: ArtifactCollection::FlowRunRequests,
                artifact_id: request_id.to_string(),
                result,
            }],
            Some(message),
        )?;
        let _ = crate::inbox::process_conversation(&self.settings, &self.store, conversation_id);
        Ok(())
    }
}

fn normalize_review_disposition(value: &str, message: &str) -> WorkspaceResult<String> {
    let normalized = value.trim().to_lowercase();
    if matches!(normalized.as_str(), "approved" | "rejected") {
        Ok(normalized)
    } else {
        Err(WorkspaceError::Validation(message.to_string()))
    }
}
