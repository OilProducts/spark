//! A request is a sequence of peer messages. Only an explicit update changes
//! who owes a reply. Reading a message or finishing a turn changes nothing.
use super::{invalid, resolve_sender, send_local};
use crate::{WorkspaceError, WorkspaceResult};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use spark_common::settings::SparkSettings;
use spark_storage::{ConversationRepository, ConversationStore};
use std::sync::Arc;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestPost {
    conversation_handle: String,
    message: String,
    to: Option<String>,
    status: Option<String>,
}

#[derive(Serialize)]
pub(super) struct RequestStamp {
    id: String,
    status: String,
    pub(super) version: i64,
}

pub fn post_request(
    settings: &SparkSettings,
    store: &Arc<ConversationStore>,
    authenticated_id: Option<&str>,
    id: Option<String>,
    post: RequestPost,
) -> WorkspaceResult<Value> {
    let sender = resolve_sender(store, &post.conversation_handle, authenticated_id)?;
    let message = post.message.trim();
    if message.is_empty() {
        return Err(invalid("Message is required"));
    }
    let (recipient, stamp) = match (id, post.to, post.status) {
        (None, Some(to), None) => {
            if to.contains('@') {
                return Err(invalid("Requests support only local conversations."));
            }
            let recipient = resolve_sender(store, &to, None)?;
            if recipient.conversation_id == sender.conversation_id {
                return Err(invalid("Choose another conversation for this request."));
            }
            // Drafts can start later, while closed missions never drain their inbox again.
            let missions =
                crate::missions::WorkspaceMissionService::new(settings.clone(), store.clone());
            for peer in [&sender, &recipient] {
                if missions
                    .conversation_mission(&peer.project_path, &peer.conversation_id)
                    .is_some_and(|mission| mission.closed.is_some())
                {
                    return Err(WorkspaceError::Conflict(
                        "Closed missions cannot take new requests.".into(),
                    ));
                }
            }
            (
                recipient,
                RequestStamp {
                    id: format!("request-{}", uuid::Uuid::new_v4()),
                    status: "requested".into(),
                    version: 1,
                },
            )
        }
        (Some(id), None, Some(status)) => {
            let repo = ConversationRepository::new(store.clone());
            let current = repo
                .peer_request(&id)?
                .ok_or_else(|| WorkspaceError::NotFound("Unknown request.".into()))?;
            let (actor, target, handle) = match status.as_str() {
                "answer" | "canceled" => (
                    &current.requester,
                    &current.assignee,
                    current.assignee_handle,
                ),
                "accepted" | "progress" | "question" | "completed" | "failed" => (
                    &current.assignee,
                    &current.requester,
                    current.requester_handle,
                ),
                _ => return Err(invalid("Unknown request status.")),
            };
            if sender.conversation_id != *actor {
                return Err(WorkspaceError::Forbidden(
                    "This conversation cannot send that request update.".into(),
                ));
            }
            let allowed = match current.status.as_str() {
                "completed" | "failed" | "canceled" => false,
                "question" => matches!(status.as_str(), "answer" | "canceled" | "failed"),
                _ => status != "answer" && (status != "accepted" || current.status == "requested"),
            };
            if !allowed {
                return Err(WorkspaceError::Conflict(format!(
                    "Cannot change a request from {} to {status}.",
                    current.status
                )));
            }
            let recipient = repo
                .find_conversation_by_handle(handle.as_deref().unwrap_or_default())?
                .filter(|peer| peer.conversation_id == *target)
                .ok_or_else(|| {
                    WorkspaceError::Conflict("The other participant is unavailable.".into())
                })?;
            (
                recipient,
                RequestStamp {
                    id,
                    status,
                    version: current.version + 1,
                },
            )
        }
        (None, ..) => return Err(invalid("Creating a request requires to and no status.")),
        (Some(_), ..) => return Err(invalid("Updating a request requires status and no to.")),
    };
    send_local(settings, store, sender, recipient, message, Some(stamp))
}
