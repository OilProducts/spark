//! What is waiting on a human across runs, missions and chats.

use serde_json::{json, Value};
use spark_storage::ProjectRegistry;

use crate::errors::WorkspaceResult;

use super::WorkspaceConversationService;

impl WorkspaceConversationService {
    /// Everything currently waiting on a human, across surfaces: runs parked
    /// at a gate, missions, chat questions and agent flow-run requests.
    /// Derived entirely from state the runtime already records.
    pub fn pending_attention(&self) -> WorkspaceResult<Vec<Value>> {
        let mut items = Vec::new();
        let runs_response = self.runtime_api_service().list_runs();
        if let Some(runs) = runs_response.body.get("runs").and_then(Value::as_array) {
            for run in runs {
                let status = run.get("status").and_then(Value::as_str).unwrap_or("");
                if status != "waiting" {
                    continue;
                }
                let run_id = run.get("run_id").and_then(Value::as_str).unwrap_or("");
                let questions = self.runtime_api_service().list_pipeline_questions(run_id);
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
                            "title": question["prompt"], "flow_name": run["flow_name"],
                            "project_path": run["project_path"],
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
                items.push(json!({
                    "kind": "run_gate",
                    "id": gate_id,
                    "run_id": run_id,
                    // A run named at launch goes by its name; the flow is said beside it.
                    "title": run
                        .get("title")
                        .filter(|title| title.as_str().is_some_and(|title| !title.trim().is_empty()))
                        .or_else(|| run.get("flow_name"))
                        .cloned()
                        .unwrap_or_default(),
                    "flow_name": run.get("flow_name").cloned().unwrap_or_default(),
                    // What the gate asks, so runs of one flow read apart.
                    "question": question.map_or(&Value::Null, |question| &question["prompt"]),
                    "project_path": run.get("project_path").cloned().unwrap_or_default(),
                    // When the gate asked, so a later gate on the same run is newer.
                    "updated_at": question.map_or(&run["started_at"], |question| &question["asked_at"]),
                }));
            }
        }
        let missions = crate::missions::WorkspaceMissionService::new(
            self.settings.clone(),
            self.store.clone(),
        );
        // A mission's conversation asks through its mission.
        let mut mission_ids = std::collections::HashSet::new();
        for project in
            ProjectRegistry::new(self.settings.data_dir.clone()).list_project_records()?
        {
            for mission in missions.list(&project.project_path).unwrap_or_default() {
                mission_ids.insert(mission.id.clone());
                if !mission.fields.archived
                    && mission.status == crate::missions::MissionStatus::NeedsYou
                {
                    items.push(json!({
                        "kind": "mission", "id": mission.id, "mission_id": mission.id,
                        "title": mission.fields.title,
                        "project_path": project.project_path, "updated_at": mission.updated_at,
                    }));
                }
            }
        }
        // Only conversations whose summary row says they need attention are opened.
        let repository = self.repository();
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
            let Ok(Some(snapshot)) = repository.read_head(&conversation_id, Some(&project_path))
            else {
                continue;
            };
            let handle = snapshot
                .get("conversation_handle")
                .cloned()
                .unwrap_or_default();
            // A chat whose assistant waits on an answer: one item per question asked.
            let questions = if mission_ids.contains(&conversation_id) {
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
