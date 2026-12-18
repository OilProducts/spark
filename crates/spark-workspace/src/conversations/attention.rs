//! What is waiting on a human across runs, missions and chats.

use serde_json::{json, Value};
use spark_storage::ProjectRegistry;

use crate::errors::WorkspaceResult;
use crate::missions::MissionStatus;

use super::WorkspaceConversationService;

impl WorkspaceConversationService {
    /// Everything currently waiting on a human, across surfaces: runs parked
    /// at a gate, missions, chat questions and agent flow-run requests.
    /// Derived entirely from state the runtime already records.
    pub fn pending_attention(&self) -> WorkspaceResult<Vec<Value>> {
        let mut items = Vec::new();
        let run_store = attractor_runtime::RunStore::for_settings(&self.settings);
        let waiting_runs = run_store
            .list_waiting_run_records()
            .map_err(|error| crate::WorkspaceError::Internal(error.to_string()))?;
        let runtime_api = self.runtime_api_service();
        for run in waiting_runs {
            let run_id = run.run_id.as_str();
            let questions = runtime_api.list_pipeline_questions(run_id);
            let mut pending = questions
                .body
                .get("questions")
                .and_then(Value::as_array)
                .into_iter()
                .flatten();
            let clarifications: Vec<_> = pending
                .clone()
                .filter(|question| {
                    question["origin"] == "agent_clarification" && question["run_id"] == run_id
                })
                .collect();
            if !clarifications.is_empty() {
                for question in clarifications {
                    let gate_id = format!(
                        "{run_id}:{}",
                        question["question_id"].as_str().unwrap_or("")
                    );
                    items.push(json!({
                        "kind": "run_gate", "id": gate_id, "run_id": run_id,
                        "title": question["prompt"], "flow_name": run.flow_name,
                        "project_path": run.project_path,
                        "updated_at": question["asked_at"],
                    }));
                }
                continue;
            }
            // Question ids are run-local, so the run id and the pending
            // question's id together name this gate: a later gate on the
            // same run is a new item, and runs at the same gate stay apart.
            let question = pending.find(|question| question["question_id"].is_string());
            let question_id = question
                .and_then(|question| question["question_id"].as_str())
                .unwrap_or("");
            let gate_id = format!("{run_id}:{question_id}");
            let title = run
                .title
                .as_deref()
                .filter(|title| !title.trim().is_empty())
                .unwrap_or(run.flow_name.as_str());
            items.push(json!({
                "kind": "run_gate",
                "id": gate_id,
                "run_id": run_id,
                // A run named at launch goes by its name; the flow is said beside it.
                "title": title,
                "flow_name": run.flow_name,
                // What the gate asks, so runs of one flow read apart.
                "question": question.map_or(&Value::Null, |question| &question["prompt"]),
                "project_path": run.project_path,
                // When the gate asked, so a later gate on the same run is newer.
                "updated_at": question.map_or_else(
                    || json!(run.started_at),
                    |question| question["asked_at"].clone(),
                ),
            }));
        }
        let missions = crate::missions::WorkspaceMissionService::new(
            self.settings.clone(),
            self.store.clone(),
        );
        let repository = self.repository();
        let requests = repository.pending_user_requests()?;
        let asking: std::collections::HashSet<_> =
            requests.iter().map(|r| r.requester.as_str()).collect();
        let mut mission_status = std::collections::HashMap::new();
        for project in
            ProjectRegistry::new(self.settings.data_dir.clone()).list_project_records()?
        {
            for mission in missions.list(&project.project_path).map_err(|error| {
                crate::WorkspaceError::ServiceUnavailable(format!(
                    "Could not check missions in {}: {error}",
                    project.project_path
                ))
            })? {
                mission_status.insert(mission.id.clone(), mission.status);
                if !mission.fields.archived
                    && mission.status == MissionStatus::NeedsYou
                    // A specific request replaces only the idle mission reminder.
                    && (!asking.contains(mission.id.as_str())
                        || mission.inbox.in_flight() > 0
                        || !repository.pending_questions(&mission.id)?.is_empty())
                {
                    items.push(json!({
                        "kind": "mission", "id": mission.id, "mission_id": mission.id,
                        "title": mission.fields.title,
                        "project_path": project.project_path, "updated_at": mission.updated_at,
                    }));
                }
            }
        }
        for request in requests {
            let mission_id = match mission_status.get(&request.requester) {
                Some(MissionStatus::Closed) => continue,
                Some(_) => Some(&request.requester),
                None => None,
            };
            items.push(json!({
                "kind": "user_request", "id": request.id, "title": request.requester_handle,
                "conversation_id": request.requester, "conversation_handle": request.requester_handle,
                "mission_id": mission_id, "question": request.message,
                "project_path": request.requester_project_path, "updated_at": request.updated_at,
            }));
        }
        // Only conversations whose summary row says they need attention are opened.
        for row in repository.attention_summaries()? {
            let conversation_id = row.id.clone();
            let Some(project_path) = row
                .payload
                .as_ref()
                .and_then(|payload| payload["project_path"].as_str())
                .map(str::to_string)
            else {
                continue;
            };
            // A concurrent deletion is benign. A failed read must never look like a quiet Inbox.
            let Some(snapshot) = repository.read_head(&conversation_id, Some(&project_path))?
            else {
                continue;
            };
            let handle = snapshot
                .get("conversation_handle")
                .cloned()
                .unwrap_or_default();
            // A chat whose assistant waits on an answer: one item per question asked.
            let questions = if mission_status.contains_key(&conversation_id) {
                Vec::new()
            } else {
                repository.pending_questions(&conversation_id)?
            };
            for segment in questions {
                let request = &segment["request_user_input"];
                items.push(json!({
                    "kind": "chat_question",
                    "id": request["request_id"],
                    "title": row.payload.as_ref().map_or(&Value::Null, |payload| &payload["title"]),
                    "question": request["questions"][0]["question"],
                    "project_path": project_path,
                    "conversation_id": conversation_id,
                    "conversation_handle": handle,
                    "updated_at": segment["updated_at"],
                }));
            }
            let requests = snapshot["flow_run_requests"]
                .as_array()
                .into_iter()
                .flatten();
            for request in requests.filter(|request| request["status"] == "pending") {
                items.push(json!({
                    "kind": "flow_run_request",
                    "id": request.get("id").cloned().unwrap_or_default(),
                    "title": request.get("summary").cloned().unwrap_or_default(),
                    "project_path": project_path,
                    "conversation_id": conversation_id,
                    "conversation_handle": handle,
                    "updated_at": request
                        .get("updated_at")
                        .or_else(|| request.get("created_at"))
                        .cloned()
                        .unwrap_or_default(),
                }));
            }
        }
        items.sort_by(|left, right| {
            right
                .get("updated_at")
                .and_then(Value::as_str)
                .unwrap_or("")
                .cmp(left.get("updated_at").and_then(Value::as_str).unwrap_or(""))
        });
        Ok(items)
    }
}
