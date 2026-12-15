//! `mission create --start`: create a mission, then start it.

use serde_json::json;

use crate::client::{failure_output, request_json, Failure, Tokens};
use crate::output::{failure, success_json, CommandOutput};
use crate::plan::{encode, query};
use crate::{http_status_exit_code, ApiRequestPlan, HttpMethod, View, EXIT_GENERAL_FAILURE};

/// Creates a mission, then starts it immediately using its returned `id` and
/// `project_path`. If create succeeds and start fails, names the created
/// mission ID so the caller can start it without creating a duplicate.
pub(crate) fn create_and_start_mission(plan: &ApiRequestPlan, token: &Tokens) -> CommandOutput {
    let created = match request_json(plan, token) {
        Ok(created) => created,
        Err(error) => return failure_output(plan, error, token),
    };
    let Some(mission_id) = created["id"]
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return failure(
            format!(
                "The server answered with JSON this command cannot read (missing mission id): {}",
                created.to_string().chars().take(200).collect::<String>()
            ),
            EXIT_GENERAL_FAILURE,
            None,
            Some((&plan.base_url, plan.target_source)),
        );
    };
    let Some(project_path) = created["project_path"]
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return failure(
            format!(
                "Created mission {mission_id}, but the server response omitted project_path so it could not be started automatically. Check the created mission before trying again."
            ),
            EXIT_GENERAL_FAILURE,
            None,
            Some((&plan.base_url, plan.target_source)),
        );
    };
    let start_plan = ApiRequestPlan {
        method: HttpMethod::Post,
        path: format!(
            "/workspace/api/missions/{}/start{}",
            encode(mission_id),
            query(&[("project_path", Some(project_path.to_string()))])
        ),
        body: Some(json!({})),
        view: View::Json,
        hint: None,
        ..plan.clone()
    };
    match request_json(&start_plan, token) {
        Ok(started) => success_json(&started),
        Err(error) => {
            let target = Some((start_plan.base_url.as_str(), start_plan.target_source));
            let (status, message) = match error {
                Failure::Transport(message) => (None, message),
                Failure::Http(status, message) => (Some(status), message),
            };
            let detail = match &plan.environment {
                Some(env) => format!(
                    "Created mission {mission_id} on {env}, but could not confirm its start ({message}). Check `spark mission get {mission_id} --environment {env} --project {project_path:?}` before trying again."
                ),
                None => format!(
                    "Created mission {mission_id}, but failed to start it: {message}. Start it without creating a duplicate via `spark mission start {mission_id}`."
                ),
            };
            failure(
                detail,
                status.map_or(EXIT_GENERAL_FAILURE, http_status_exit_code),
                status,
                target,
            )
        }
    }
}
