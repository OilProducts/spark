//! What is waiting on a human across chats.

use serde_json::{json, Value};

use crate::errors::WorkspaceResult;

use super::WorkspaceConversationService;

impl WorkspaceConversationService {
    pub fn pending_attention(&self) -> WorkspaceResult<Vec<Value>> {
        let mut items = Vec::new();
        let repository = self.repository();
        let requests = repository.pending_user_requests()?;
        for request in requests {
            items.push(json!({
                "kind": "user_request", "id": request.id, "title": request.requester_handle,
                "conversation_id": request.requester, "conversation_handle": request.requester_handle,
                "question": request.message,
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
            let questions = repository.pending_questions(&conversation_id)?;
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
