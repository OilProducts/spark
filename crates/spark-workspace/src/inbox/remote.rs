//! Single-hop peer delivery. Only the authenticated token identifies the sending home.
use super::{invalid, peer_identity, process_conversation};
use crate::conversations::{
    ConversationCreateResponse, CreateConversationRequest, WorkspaceConversationService,
};
use crate::{WorkspaceError, WorkspaceResult};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use spark_common::settings::SparkSettings;
use spark_storage::conversation::NewInboxEvent;
use spark_storage::environment::{EnvironmentLink, EnvironmentRepository};
use spark_storage::{
    normalize_conversation_handle, ConversationHandleMatch, ConversationRepository,
    ConversationStore,
};
use std::sync::Arc;

#[derive(Clone)]
pub struct RemotePeer {
    pub environment_id: String,
    pub label: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Sender {
    conversation_id: String,
    conversation_handle: String,
    project_path: String,
    conversation_kind: String,
    label: Option<String>,
    title: Option<String>,
    provider: Option<String>,
    model: Option<String>,
    environment_label: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteMessage {
    sender: Sender,
    message: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteCreate {
    created_by_conversation_id: Option<String>,
    created_by_run_id: Option<String>,
    sender: Option<Sender>,
    #[serde(flatten)]
    request: CreateConversationRequest,
}

impl RemotePeer {
    fn reverse_link(&self, settings: &SparkSettings) -> WorkspaceResult<Option<EnvironmentLink>> {
        Ok(EnvironmentRepository::new(&settings.data_dir)
            .link(&self.environment_id)?
            .map(|(link, _)| link))
    }

    fn event(
        &self,
        request: RemoteMessage,
        reverse: Option<&EnvironmentLink>,
    ) -> WorkspaceResult<NewInboxEvent> {
        let RemoteMessage {
            mut sender,
            message,
        } = request;
        let message = message.trim();
        let handle = normalize_conversation_handle(&sender.conversation_handle);
        if message.is_empty()
            || message.len() > 1024 * 1024
            || handle.is_empty()
            || handle.len() > 256
            || sender.conversation_id.trim().is_empty()
            || sender.conversation_id.len() > 4096
            || sender.project_path.trim().is_empty()
            || sender.project_path.len() > 4096
            || !matches!(
                sender.conversation_kind.as_str(),
                "chat" | "mission" | "role"
            )
            || [
                &sender.label,
                &sender.title,
                &sender.provider,
                &sender.model,
                &sender.environment_label,
            ]
            .into_iter()
            .flatten()
            .any(|s| s.len() > 512 || s.chars().any(char::is_control))
            || [
                &sender.conversation_id,
                &sender.project_path,
                &sender.conversation_handle,
            ]
            .into_iter()
            .any(|s| s.chars().any(char::is_control))
        {
            return Err(invalid("Invalid remote sender or message."));
        }
        let id = &self.environment_id;
        sender.conversation_handle = format!("{handle}@{id}");
        let label = [
            reverse.map(|l| l.label.as_str()),
            Some(&self.label),
            sender.environment_label.as_deref(),
        ]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|s| !s.is_empty())
        .unwrap_or(id);
        sender.environment_label = Some(label.to_owned());
        let mut sender = json!(sender);
        sender["environment_id"] = json!(id);
        Ok(NewInboxEvent {
            id: format!("event-{}", uuid::Uuid::new_v4()),
            kind: "thread.message".into(),
            source: format!("{handle}@{id}"),
            payload: json!({"sender": sender, "message": message, "can_reply": reverse.is_some()}),
        })
    }

    pub fn receive(
        &self,
        settings: &SparkSettings,
        store: &Arc<ConversationStore>,
        to: &str,
        request: RemoteMessage,
    ) -> WorkspaceResult<Value> {
        let reverse = self.reverse_link(settings)?;
        let event = self.event(request, reverse.as_ref())?;
        let recipient = recipient(settings, store, to)?;
        let id = recipient["conversation_id"].as_str().unwrap();
        if ConversationRepository::new(store.clone())
            .append_inbox_event(id, event)?
            .is_none()
        {
            return Err(WorkspaceError::Internal("Message was not stored.".into()));
        }
        let _ = process_conversation(settings, store, id);
        Ok(json!({
            "ok": true,
            "recipient": recipient,
            "can_reply": reverse.is_some(),
            "conversation_id": id,
            "conversation_handle": recipient["conversation_handle"],
            "environment_id": store.environment_id(),
            "environment_label": spark_common::machine_display_name(),
        }))
    }

    pub fn create(
        &self,
        settings: &SparkSettings,
        store: &Arc<ConversationStore>,
        payload: RemoteCreate,
    ) -> WorkspaceResult<ConversationCreateResponse> {
        let RemoteCreate {
            sender,
            mut request,
            created_by_conversation_id,
            created_by_run_id,
        } = payload;
        if let Some(id) = created_by_conversation_id
            .as_ref()
            .or(created_by_run_id.as_ref())
        {
            if id.trim().is_empty()
                || id.len() > 4096
                || id.chars().any(char::is_control)
                || request.detached
                || (created_by_run_id.is_some()
                    && (created_by_conversation_id.is_some() || request.message.is_some()))
                || sender.as_ref().is_some_and(|s| s.conversation_id != *id)
            {
                return Err(invalid("Invalid remote creator."));
            }
            request.created_by_conversation_id = created_by_conversation_id;
            request.created_by_run_id = created_by_run_id;
            // Remote IDs belong to the authenticated peer, never the local lineage.
            request.created_by_environment_id = Some(self.environment_id.clone());
        }
        if request.environment.is_some() || request.from_conversation_handle.is_some() {
            return Err(invalid(
                "Remote creation cannot forward or use a local sender.",
            ));
        }
        let reverse = self.reverse_link(settings)?;
        let event = match (sender, request.detached, request.message.as_ref()) {
            (Some(sender), false, Some(_)) => Some(self.event(
                RemoteMessage {
                    sender,
                    message: request.message.take().unwrap(),
                },
                reverse.as_ref(),
            )?),
            (None, false, None) | (None, true, Some(_)) => None,
            _ => {
                return Err(invalid(
                    "Expected idle creation or a message with either sender or detached.",
                ))
            }
        };
        let service = WorkspaceConversationService::new(settings.clone(), store.clone());
        let mut created = service.create_local(request, event, None)?;
        created.recipient = Some(recipient(settings, store, &created.conversation_handle)?);
        created.environment_id = Some(store.environment_id().into());
        created.environment_label = Some(spark_common::machine_display_name().into());
        created.can_reply = Some(reverse.is_some());
        Ok(created)
    }
}

fn recipient(
    settings: &SparkSettings,
    store: &Arc<ConversationStore>,
    to: &str,
) -> WorkspaceResult<Value> {
    if normalize_conversation_handle(to).is_empty() {
        return Err(invalid("Expected a bare destination handle."));
    }
    let peer = ConversationRepository::new(store.clone())
        .find_conversation_by_handle(to)?
        .ok_or_else(|| WorkspaceError::NotFound(format!("Unknown conversation handle: {to}")))?;
    let mut identity = peer_identity(settings, store, &peer)?;
    identity["environment_id"] = json!(store.environment_id());
    identity["environment_label"] = json!(spark_common::machine_display_name());
    Ok(identity)
}

pub(crate) fn post_remote<T: serde::de::DeserializeOwned>(
    settings: &SparkSettings,
    store: &Arc<ConversationStore>,
    link: &EnvironmentLink,
    mut body: Value,
    sender: Option<&ConversationHandleMatch>,
    to: Option<&str>,
) -> WorkspaceResult<T> {
    let path = match to {
        Some(handle) => format!(
            "/workspace/api/conversations/by-handle/{}/messages/remote",
            crate::environments::encode(handle)
        ),
        None => "/workspace/api/conversations/remote".to_owned(),
    };
    if let Some(sender) = sender {
        let mut identity = peer_identity(settings, store, sender)?;
        identity["environment_label"] = json!(spark_common::machine_display_name());
        body["sender"] = identity;
    }
    let id = &link.environment_id;
    let mut accepted = crate::environments::linked_request(settings, id, &path, Some(&body))?;
    let handle =
        normalize_conversation_handle(accepted["conversation_handle"].as_str().unwrap_or_default());
    if handle.is_empty()
        || to.is_some_and(|to| to != handle)
        || accepted["environment_id"] != *id
        || !accepted["can_reply"].is_boolean()
        || accepted["conversation_id"]
            .as_str()
            .is_none_or(str::is_empty)
        || accepted["recipient"]["conversation_id"] != accepted["conversation_id"]
        || accepted["recipient"]["conversation_handle"] != handle
        || accepted["recipient"]["environment_id"] != *id
        || (to.is_some() && accepted["ok"] != true)
        || (to.is_none() && body["message"].is_string() && accepted["message_accepted"] != true)
    {
        return Err(WorkspaceError::ServiceUnavailable(
            "Invalid remote acceptance.".into(),
        ));
    }
    let address = format!("{handle}@{id}");
    accepted["conversation_handle"] = json!(address);
    accepted["environment_label"] = json!(link.label);
    let mut recipient = accepted
        .as_object_mut()
        .unwrap()
        .remove("recipient")
        .unwrap();
    let result = serde_json::from_value(accepted).map_err(|error| {
        WorkspaceError::ServiceUnavailable(format!("Invalid remote acceptance: {error}"))
    })?;
    recipient["conversation_handle"] = json!(address);
    recipient["environment_label"] = json!(link.label);
    if let Some(sender) = sender {
        ConversationRepository::new(store.clone())
            .record_outgoing_peer_message(
                &sender.conversation_id,
                &sender.project_path,
                recipient,
                body["message"].as_str().unwrap().trim(),
                None,
                None,
            )
            .map_err(|e| {
                WorkspaceError::Internal(format!(
                    "Message accepted remotely but recording it locally failed: {e}"
                ))
            })?;
    }
    Ok(result)
}
