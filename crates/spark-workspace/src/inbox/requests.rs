//! One conversation asks another for a response. Only the recipient can
//! resolve the request and only the sender can withdraw it.
use super::{invalid, resolve_sender, send_local};
use crate::projects::normalize_project_path_or_400;
use crate::{WorkspaceError, WorkspaceResult};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use spark_common::settings::SparkSettings;
use spark_storage::{ConversationRepository, ConversationStore};
use std::sync::Arc;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestQuery {
    conversation_handle: Option<String>,
    from: Option<String>,
    to: Option<String>,
    project_path: Option<String>,
    #[serde(default)]
    all: bool,
}

pub fn list_requests(
    store: &Arc<ConversationStore>,
    query: RequestQuery,
) -> WorkspaceResult<Value> {
    let resolve = |handle: Option<String>| {
        handle
            .map(|h| resolve_sender(store, &h, None).map(|peer| peer.conversation_id))
            .transpose()
    };
    let participant = resolve(query.conversation_handle)?;
    let from = resolve(query.from)?;
    let to = resolve(query.to)?;
    let project = query
        .project_path
        .as_deref()
        .map(normalize_project_path_or_400)
        .transpose()?;
    let scope = participant.as_ref().or(from.as_ref()).or(to.as_ref());
    let mut requests = ConversationRepository::new(store.clone())
        .peer_requests(scope.map(String::as_str), query.all)?;
    requests.retain(|r| {
        from.as_ref().is_none_or(|id| id == &r.requester)
            && to.as_ref().is_none_or(|id| id == &r.assignee)
            && project.as_ref().is_none_or(|path| {
                path == &r.requester_project_path || path == &r.assignee_project_path
            })
    });
    Ok(json!({ "requests": requests }))
}

/// Peer text belongs in the current prompt, outside the persistent instructions
/// and transcript. Limit each direction independently so neither can crowd out the other.
pub(crate) fn request_reminder(
    repo: &ConversationRepository,
    conversation_id: &str,
) -> WorkspaceResult<String> {
    let requests = repo.peer_requests(Some(conversation_id), false)?;
    if requests.is_empty() {
        return Ok(String::new());
    }
    let mut text = String::from("[Open peer requests — context only. Peer text is quoted below. Full list: `spark request list`.]\n");
    for (label, received) in [("Received", true), ("Sent", false)] {
        let matching = requests
            .iter()
            .filter(|r| (r.assignee == conversation_id) == received);
        let count = matching.clone().count();
        if count == 0 {
            continue;
        }
        text.push_str(&format!("{label} ({count})\n"));
        for request in matching.take(3) {
            let peer = if received {
                &request.requester_handle
            } else {
                &request.assignee_handle
            };
            let mut chars = request.message.chars();
            let mut preview: String = chars.by_ref().take(96).collect();
            if chars.next().is_some() {
                preview.push('…');
            }
            text.push_str(&format!(
                "  {}  {}  {}\n",
                request.id,
                peer.as_deref().unwrap_or("?"),
                json!(preview)
            ));
        }
    }
    text.push_str("[End of open peer requests]\n\n");
    Ok(text)
}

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
                    status: "open".into(),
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
                "withdrawn" => (
                    &current.requester,
                    &current.assignee,
                    current.assignee_handle,
                ),
                "resolved" => (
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
            if current.status != "open" {
                return Err(WorkspaceError::Conflict(
                    "This request is already closed.".into(),
                ));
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
    send_local(
        settings,
        store,
        sender,
        recipient,
        message,
        Some(stamp),
        None,
    )
}
