use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use spark_common::project::normalize_project_path;
use spark_common::settings::SparkSettings;
use spark_storage::ConversationStore;
use std::sync::Arc;

use spark_storage::conversation::{
    CatchUp, ChangeBatch, ChangeScope, EntityKind, EntityRow, PageCursor, PageRead, ResetReason,
    TurnPage,
};

use crate::conversations::{MutationAck, TurnAcceptance, WorkspaceConversationService};
use crate::triggers::WorkspaceTriggerService;
use crate::{WorkspaceError, WorkspaceResult};

#[derive(Debug, Clone, Default, Deserialize)]
pub struct RawLiveQuery {
    pub project_path: Option<String>,
    pub conversation_id: Option<String>,
    pub conversation_project_path: Option<String>,
    pub conversation_revision: Option<String>,
    pub conversation_generation: Option<String>,
    pub include_triggers: Option<String>,
    pub triggers_project_path: Option<String>,
    pub include_settings: Option<String>,
    pub include_projects: Option<String>,
    pub include_peers: Option<String>,
    pub include_conversations: Option<String>,
    pub conversations_project_path: Option<String>,
    pub conversations_generation: Option<String>,
    pub conversations_revision: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveQuery {
    pub project_path: Option<String>,
    pub conversation_id: Option<String>,
    pub conversation_project_path: Option<String>,
    /// Catch-up cursor (generation, revision R) for the conversation scope.
    pub conversation_cursor: Option<(String, i64)>,
    pub include_triggers: bool,
    pub triggers_project_path: Option<String>,
    pub include_settings: bool,
    pub include_projects: bool,
    pub include_peers: bool,
    /// Thread-list summaries, of one project or of every project.
    pub include_conversations: bool,
    pub conversations_project_path: Option<String>,
    /// Catch-up cursor (generation, revision R) for the summary scope.
    pub conversations_cursor: Option<(String, i64)>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LiveResource {
    pub kind: String,
    pub id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LiveCursor {
    pub kind: String,
    pub value: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LiveEnvelope {
    #[serde(rename = "type")]
    pub event_type: String,
    pub project_path: Option<String>,
    pub resource: LiveResource,
    pub cursor: Option<LiveCursor>,
    pub payload: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

pub fn validate_live_query(raw: RawLiveQuery) -> WorkspaceResult<LiveQuery> {
    let project_path = normalize_project_path_opt(raw.project_path.as_deref())?;
    let conversation_id = trimmed(raw.conversation_id.as_deref());
    let conversation_project_path =
        normalize_project_path_opt(raw.conversation_project_path.as_deref())?;
    let conversation_cursor = live_cursor(
        raw.conversation_generation.as_deref(),
        raw.conversation_revision.as_deref(),
        "conversation",
    )?;
    let conversations_cursor = live_cursor(
        raw.conversations_generation.as_deref(),
        raw.conversations_revision.as_deref(),
        "conversations",
    )?;
    let include_triggers = parse_bool(raw.include_triggers.as_deref());
    let triggers_project_path = normalize_project_path_opt(raw.triggers_project_path.as_deref())?;

    let conversation_project_path = if conversation_id.is_some() {
        match conversation_project_path.or_else(|| project_path.clone()) {
            Some(project_path) => Some(project_path),
            None => {
                return Err(WorkspaceError::Validation(
                    "conversation_project_path is required when conversation_id is provided."
                        .to_string(),
                ))
            }
        }
    } else {
        conversation_project_path
    };

    let triggers_project_path = if include_triggers && triggers_project_path.is_none() {
        if conversation_id.is_none() {
            project_path.clone()
        } else {
            None
        }
    } else {
        triggers_project_path
    };

    Ok(LiveQuery {
        project_path,
        conversation_id,
        conversation_project_path,
        conversation_cursor,
        include_triggers,
        triggers_project_path,
        include_settings: parse_bool(raw.include_settings.as_deref()),
        include_projects: parse_bool(raw.include_projects.as_deref()),
        include_peers: parse_bool(raw.include_peers.as_deref()),
        include_conversations: parse_bool(raw.include_conversations.as_deref()),
        conversations_project_path: normalize_project_path_opt(
            raw.conversations_project_path.as_deref(),
        )?,
        conversations_cursor,
    })
}

/// A scope's catch-up cursor: its generation and revision come together.
fn live_cursor(
    generation: Option<&str>,
    revision: Option<&str>,
    scope: &str,
) -> WorkspaceResult<Option<(String, i64)>> {
    let revision = parse_non_negative_i64(revision, &format!("{scope}_revision"))?;
    match (trimmed(generation), revision) {
        (Some(generation), Some(revision)) => Ok(Some((generation, revision))),
        (None, None) => Ok(None),
        _ => Err(WorkspaceError::Validation(format!(
            "{scope}_generation and {scope}_revision must be sent together."
        ))),
    }
}

pub fn initial_live_envelopes(
    settings: &SparkSettings,
    store: &Arc<ConversationStore>,
    query: &LiveQuery,
) -> WorkspaceResult<Vec<LiveEnvelope>> {
    // SQLite-backed scopes (conversation, summaries) initialize atomically
    // with their cursors in the stream after subscribing; only non-SQLite
    // snapshots live here.
    let mut envelopes = Vec::new();
    // Peer changes have no cursor. Invalidate after subscribing on every connection.
    if query.include_peers {
        envelopes.push(peers_changed_envelope(true));
    }
    if query.include_triggers {
        envelopes.push(trigger_snapshot_envelope(
            settings,
            store,
            query.triggers_project_path.as_deref(),
        )?);
    }
    Ok(envelopes)
}

pub fn peers_changed_envelope(attention_changed: bool) -> LiveEnvelope {
    LiveEnvelope {
        event_type: "peers.changed".into(),
        project_path: None,
        resource: LiveResource {
            kind: "peers".into(),
            id: None,
        },
        cursor: None,
        payload: json!({"attention_changed": attention_changed}),
        reason: None,
    }
}

pub fn trigger_upsert_envelope(trigger: &Value) -> LiveEnvelope {
    let trigger_id = trigger
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let project_path = trigger_project_path(trigger);
    // The one-time webhook secret belongs only in the direct write response.
    let mut payload = json!({"type":"trigger_upsert", "trigger":trigger});
    if let Some(row) = payload["trigger"].as_object_mut() {
        row.remove("webhook_secret");
    }
    LiveEnvelope {
        event_type: "trigger.upsert".to_string(),
        project_path,
        resource: LiveResource {
            kind: "trigger".to_string(),
            id: Some(trigger_id),
        },
        cursor: None,
        payload,
        reason: None,
    }
}

pub fn trigger_delete_envelope(deleted: &Value, project_path: Option<String>) -> LiveEnvelope {
    let trigger_id = deleted
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    LiveEnvelope {
        event_type: "trigger.delete".to_string(),
        project_path,
        resource: LiveResource {
            kind: "trigger".to_string(),
            id: Some(trigger_id),
        },
        cursor: None,
        payload: json!({
            "type": "trigger_deleted",
            "trigger": deleted,
        }),
        reason: None,
    }
}

pub fn envelope_matches_query(envelope: &LiveEnvelope, query: &LiveQuery) -> bool {
    match envelope.resource.kind.as_str() {
        "settings" => query.include_settings,
        "projects" => query.include_projects,
        "peers" => query.include_peers,
        "conversation" => {
            let Some(expected_id) = query.conversation_id.as_deref() else {
                return false;
            };
            if envelope.resource.id.as_deref() != Some(expected_id) {
                return false;
            }
            match query.conversation_project_path.as_deref() {
                Some(expected) => envelope.project_path.as_deref() == Some(expected),
                None => true,
            }
        }
        "trigger" => {
            if !query.include_triggers {
                return false;
            }
            match query.triggers_project_path.as_deref() {
                Some(expected) => envelope.project_path.as_deref() == Some(expected),
                None => true,
            }
        }
        _ => false,
    }
}

/// A transient stream delta as a live envelope: stream-local, carrying a
/// stream-sequence cursor instead of a committed revision, never journaled.
pub fn conversation_event_envelope(
    conversation_id: &str,
    project_path: &str,
    event: Value,
) -> LiveEnvelope {
    let stream_sequence = event
        .get("stream_sequence")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    LiveEnvelope {
        event_type: "conversation.stream_delta".to_string(),
        project_path: Some(project_path.to_string()),
        resource: LiveResource {
            kind: "conversation".to_string(),
            id: Some(conversation_id.to_string()),
        },
        cursor: Some(LiveCursor {
            kind: "conversation_stream_sequence".to_string(),
            value: stream_sequence,
        }),
        payload: event,
        reason: None,
    }
}

fn trigger_snapshot_envelope(
    settings: &SparkSettings,
    store: &Arc<ConversationStore>,
    project_path: Option<&str>,
) -> WorkspaceResult<LiveEnvelope> {
    let triggers = WorkspaceTriggerService::new(settings.clone(), store.clone())
        .list_triggers(project_path)?;
    Ok(LiveEnvelope {
        event_type: "trigger.snapshot".to_string(),
        project_path: project_path.map(str::to_string),
        resource: LiveResource {
            kind: "trigger".to_string(),
            id: None,
        },
        cursor: None,
        payload: json!({ "triggers": triggers }),
        reason: None,
    })
}

/// Envelopes telling a subscriber that the broadcast ring overwrote frames it
/// had not read yet: one `resync_required` per resource the query follows, so
/// the client refetches durable state instead of rendering a gapped stream.
pub fn lagged_resync_envelopes(query: &LiveQuery) -> Vec<LiveEnvelope> {
    const REASON: &str = "live event stream lagged behind the publisher and dropped frames";
    let mut envelopes = Vec::new();
    if query.include_settings {
        envelopes.push(resync_required(
            "settings",
            Some("workspace".into()),
            None,
            REASON,
        ));
    }
    if query.include_projects {
        envelopes.push(resync_required("projects", None, None, REASON));
    }
    if query.include_peers {
        envelopes.push(resync_required("peers", None, None, REASON));
    }
    if query.include_triggers {
        envelopes.push(resync_required(
            "trigger",
            None,
            query.triggers_project_path.clone(),
            REASON,
        ));
    }
    envelopes
}

fn resync_required(
    kind: &str,
    id: Option<String>,
    project_path: Option<String>,
    reason: &str,
) -> LiveEnvelope {
    LiveEnvelope {
        event_type: "resync_required".to_string(),
        project_path,
        resource: LiveResource {
            kind: kind.to_string(),
            id,
        },
        cursor: None,
        payload: json!({ "reason": reason }),
        reason: Some(reason.to_string()),
    }
}

fn trigger_project_path(trigger: &Value) -> Option<String> {
    trigger
        .get("project_path")
        .and_then(Value::as_str)
        .and_then(|value| normalize_project_path_opt(Some(value)).ok().flatten())
}

fn normalize_project_path_opt(value: Option<&str>) -> WorkspaceResult<Option<String>> {
    let Some(value) = trimmed(value) else {
        return Ok(None);
    };
    normalize_project_path(value)
        .map_err(|error| WorkspaceError::Validation(error.to_string()))
        .map(|path| path.map(|path| path.to_string_lossy().into_owned()))
}

fn parse_non_negative_i64(value: Option<&str>, field: &str) -> WorkspaceResult<Option<i64>> {
    let Some(value) = trimmed(value) else {
        return Ok(None);
    };
    let parsed = value.parse::<i64>().map_err(|_| {
        WorkspaceError::Validation(format!("{field} must be a non-negative integer."))
    })?;
    if parsed < 0 {
        return Err(WorkspaceError::Validation(format!(
            "{field} must be a non-negative integer."
        )));
    }
    Ok(Some(parsed))
}

fn parse_bool(value: Option<&str>) -> bool {
    matches!(
        trimmed(value).as_deref(),
        Some("true" | "True" | "1" | "yes" | "on")
    )
}

fn trimmed(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

// Conversation rows on the wire: revisions, positions and orders are
// canonical decimal strings, since JSON numbers cannot hold every SQLite
// integer. Envelopes for conversation scopes carry `cursor: null`; their
// payload watermark is authoritative.

/// Turns in a window when the browser does not ask for a size.
pub const DEFAULT_PAGE_LIMIT: usize = 50;
/// The largest window a browser may ask for.
pub const MAX_PAGE_LIMIT: usize = 100;
const MAX_PAGE_CURSOR_BYTES: usize = 2048;

pub fn row_wire(row: &EntityRow) -> Value {
    let mut wire = json!({
        "kind": row.kind,
        "conversation_id": row.conversation_id,
        "id": row.id,
        "revision": row.revision.to_string(),
        "deleted": row.deleted,
        "payload": row.payload,
    });
    if let Some(collection) = &row.collection {
        wire["collection"] = json!(collection);
    }
    if let Some(turn_id) = &row.turn_id {
        wire["turn_id"] = json!(turn_id);
    }
    if let Some(position) = row.position {
        wire["position"] = json!(position.to_string());
    }
    if let Some(order) = row.order {
        wire["order"] = json!(order.to_string());
    }
    wire
}

pub fn batch_wire(generation: &str, batch: &ChangeBatch) -> Value {
    json!({
        "generation": generation,
        "from_revision": batch.from_revision.to_string(),
        "watermark": batch.watermark.to_string(),
        "rows": batch.rows.iter().map(row_wire).collect::<Vec<_>>(),
    })
}

pub fn reset_wire(code: &str, reason: ResetReason, generation: &str, watermark: i64) -> Value {
    json!({
        "code": code,
        "reason": reason,
        "generation": generation,
        "watermark": watermark.to_string(),
    })
}

/// A settings, answer or review result for the browser, its conversation
/// row decorated with the model-settings view.
pub fn mutation_ack_wire(
    service: &WorkspaceConversationService,
    ack: MutationAck,
) -> WorkspaceResult<Value> {
    let generation = service.store().database().generation().to_string();
    let changes = decorated_batch(service, ack.changes)?;
    Ok(json!({
        "generation": generation,
        "revision": ack.revision.to_string(),
        "changes": batch_wire(&generation, &changes),
    }))
}

/// A send's acceptance for the browser. `client_turn_id` repeats the
/// browser's id under the name it sent.
pub fn acceptance_wire(
    service: &WorkspaceConversationService,
    acceptance: TurnAcceptance,
) -> WorkspaceResult<Value> {
    let generation = service.store().database().generation().to_string();
    let changes = decorated_batch(service, acceptance.changes)?;
    Ok(json!({
        "generation": generation,
        "revision": acceptance.revision.to_string(),
        "user_turn_id": acceptance.user_turn_id,
        "client_turn_id": acceptance.user_turn_id,
        "assistant_turn_id": acceptance.assistant_turn_id,
        "status": acceptance.status,
        "changes": batch_wire(&generation, &changes),
    }))
}

fn decorated_batch(
    service: &WorkspaceConversationService,
    mut batch: ChangeBatch,
) -> WorkspaceResult<ChangeBatch> {
    for row in &mut batch.rows {
        if row.kind == EntityKind::Conversation {
            service.decorate_conversation_row(row)?;
        }
    }
    Ok(batch)
}

/// Why a conversation read did not return its rows.
pub enum ConversationReadOutcome {
    /// The rows, as wire JSON.
    Rows(Value),
    /// A `Reset` the browser answers by reloading the scope.
    Reset(Value),
}

/// `GET /conversations/{id}`: the newest window, or the window older than
/// `before`. Unknown and deleted conversations are not found.
pub fn read_conversation_page(
    settings: &SparkSettings,
    store: &Arc<ConversationStore>,
    conversation_id: &str,
    project_path: &str,
    limit: usize,
    before: Option<&str>,
) -> WorkspaceResult<ConversationReadOutcome> {
    let service = WorkspaceConversationService::new(settings.clone(), store.clone());
    let project_path = conversation_scope_project(store, conversation_id, project_path)?;
    let database = store.database();
    let generation = database.generation();
    let cursor = match before {
        Some(before) => {
            let (cursor_generation, cursor) = decode_page_cursor(before, conversation_id)?;
            if cursor_generation != generation {
                let watermark = database.read(|read| Ok(read.watermark()))?;
                return Ok(ConversationReadOutcome::Reset(reset_wire(
                    "window_reset",
                    ResetReason::GenerationChanged,
                    generation,
                    watermark,
                )));
            }
            Some(cursor)
        }
        None => None,
    };
    let (watermark, page) = database.read(|read| {
        Ok((
            read.watermark(),
            read.page(conversation_id, limit, cursor.as_ref())?,
        ))
    })?;
    match page {
        PageRead::Page(page) => {
            if page
                .conversation
                .payload
                .as_ref()
                .and_then(|payload| payload["project_path"].as_str())
                != Some(project_path.as_str())
            {
                return Err(WorkspaceError::NotFound(format!(
                    "Unknown conversation: {conversation_id}"
                )));
            }
            Ok(ConversationReadOutcome::Rows(page_wire(
                &service,
                generation,
                conversation_id,
                page,
            )?))
        }
        PageRead::Missing => Err(WorkspaceError::NotFound(format!(
            "Unknown conversation: {conversation_id}"
        ))),
        PageRead::Reset(reason) => Ok(ConversationReadOutcome::Reset(reset_wire(
            "window_reset",
            reason,
            generation,
            watermark,
        ))),
    }
}

/// `GET /conversations/{id}/changes`: the rows changed after `since`. A
/// deleted conversation still answers with its tombstones.
pub fn read_conversation_changes(
    settings: &SparkSettings,
    store: &Arc<ConversationStore>,
    conversation_id: &str,
    project_path: &str,
    generation: &str,
    since: i64,
) -> WorkspaceResult<ConversationReadOutcome> {
    conversation_scope_project(store, conversation_id, project_path)?;
    let service = WorkspaceConversationService::new(settings.clone(), store.clone());
    let (envelope, _) =
        conversation_changes_envelope(&service, conversation_id, project_path, generation, since)?;
    Ok(if envelope.event_type == "conversation.reset" {
        ConversationReadOutcome::Reset(envelope.payload)
    } else {
        ConversationReadOutcome::Rows(envelope.payload)
    })
}

/// `GET /projects/conversations`: every live summary row of one project, or
/// of every project, at one watermark.
pub fn read_conversation_summaries(
    settings: &SparkSettings,
    store: &Arc<ConversationStore>,
    project_path: Option<&str>,
) -> WorkspaceResult<Value> {
    let service = WorkspaceConversationService::new(settings.clone(), store.clone());
    Ok(conversations_snapshot_envelope(&service, project_path)?
        .0
        .payload)
}

/// The project path of a conversation scope, checked against the
/// conversation's own binding (also for tombstones), never registering it.
fn conversation_scope_project(
    store: &Arc<ConversationStore>,
    conversation_id: &str,
    project_path: &str,
) -> WorkspaceResult<String> {
    let project_path = normalize_project_path_opt(Some(project_path))?
        .ok_or_else(|| WorkspaceError::Validation("project_path is required.".to_string()))?;
    let location = store
        .database()
        .read(|read| read.conversation_location(conversation_id))?;
    if let Some((actual, _)) = location {
        if actual != project_path {
            return Err(WorkspaceError::Validation(
                "Conversation is already bound to a different project path.".to_string(),
            ));
        }
    }
    Ok(project_path)
}

fn page_wire(
    service: &WorkspaceConversationService,
    generation: &str,
    conversation_id: &str,
    page: TurnPage,
) -> WorkspaceResult<Value> {
    let mut conversation = page.conversation;
    service.decorate_conversation_row(&mut conversation)?;
    let mut rows = vec![row_wire(&conversation)];
    rows.extend(page.rows.iter().map(row_wire));
    Ok(json!({
        "generation": generation,
        "watermark": page.watermark.to_string(),
        "conversation_id": conversation_id,
        "rows": rows,
        "turn_ids": page.turn_ids,
        "pinned_turn_ids": page.pinned_turn_ids,
        "pinned_artifact_ids": page
            .pinned_artifact_ids
            .iter()
            .map(|(collection, id)| json!({"collection": collection, "id": id}))
            .collect::<Vec<_>>(),
        "older_cursor": page
            .older_cursor
            .as_ref()
            .map(|cursor| encode_page_cursor(generation, conversation_id, cursor)),
    }))
}

/// An empty window: the conversation has no rows yet (or no longer).
pub fn empty_page_wire(generation: &str, conversation_id: &str, watermark: i64) -> Value {
    json!({
        "generation": generation,
        "watermark": watermark.to_string(),
        "conversation_id": conversation_id,
        "rows": [],
        "turn_ids": [],
        "pinned_turn_ids": [],
        "pinned_artifact_ids": [],
        "older_cursor": null,
    })
}

/// Opaque but not secret: unpadded base64url of the keyset position JSON.
pub fn encode_page_cursor(generation: &str, conversation_id: &str, cursor: &PageCursor) -> String {
    let json = json!({
        "v": 1,
        "generation": generation,
        "conversation_id": conversation_id,
        "opening_revision": cursor.opening_revision.to_string(),
        "before_position": cursor.before_position.to_string(),
        "before_turn_id": cursor.before_turn_id,
    });
    base64url_encode(json.to_string().as_bytes())
}

/// The generation and keyset position of an older-page cursor issued for
/// `conversation_id`; anything else is a validation error.
pub fn decode_page_cursor(
    value: &str,
    conversation_id: &str,
) -> WorkspaceResult<(String, PageCursor)> {
    let invalid = || WorkspaceError::Validation("Invalid conversation page cursor.".to_string());
    if value.len() > MAX_PAGE_CURSOR_BYTES {
        return Err(invalid());
    }
    let bytes = base64url_decode(value).ok_or_else(invalid)?;
    let json: Value = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    let decimal = |key: &str| -> WorkspaceResult<i64> {
        let text = json[key].as_str().ok_or_else(invalid)?;
        if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(invalid());
        }
        text.parse().map_err(|_| invalid())
    };
    if json["v"] != json!(1) || json["conversation_id"] != json!(conversation_id) {
        return Err(invalid());
    }
    let generation = json["generation"].as_str().ok_or_else(invalid)?.to_string();
    let before_turn_id = json["before_turn_id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or_else(invalid)?
        .to_string();
    Ok((
        generation,
        PageCursor {
            opening_revision: decimal("opening_revision")?,
            before_position: decimal("before_position")?,
            before_turn_id,
        },
    ))
}

const BASE64URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

pub(crate) fn base64url_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (index, byte)| {
            n | (u32::from(*byte) << (16 - 8 * index))
        });
        for index in 0..=chunk.len() {
            out.push(BASE64URL[(n >> (18 - 6 * index) & 63) as usize] as char);
        }
    }
    out
}

pub(crate) fn base64url_decode(text: &str) -> Option<Vec<u8>> {
    if text.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    for chunk in text.as_bytes().chunks(4) {
        let mut n = 0u32;
        for (index, byte) in chunk.iter().enumerate() {
            let value = BASE64URL.iter().position(|candidate| candidate == byte)? as u32;
            n |= value << (18 - 6 * index);
        }
        for index in 0..chunk.len() - 1 {
            out.push((n >> (16 - 8 * index)) as u8);
        }
    }
    Some(out)
}

fn conversation_envelope(
    event_type: &str,
    conversation_id: &str,
    project_path: &str,
    payload: Value,
) -> LiveEnvelope {
    LiveEnvelope {
        event_type: event_type.to_string(),
        project_path: Some(project_path.to_string()),
        resource: LiveResource {
            kind: "conversation".to_string(),
            id: Some(conversation_id.to_string()),
        },
        cursor: None,
        payload,
        reason: None,
    }
}

fn conversations_envelope(
    event_type: &str,
    project_path: Option<&str>,
    payload: Value,
) -> LiveEnvelope {
    LiveEnvelope {
        event_type: event_type.to_string(),
        project_path: project_path.map(str::to_string),
        resource: LiveResource {
            kind: "conversations".to_string(),
            id: None,
        },
        cursor: None,
        payload,
        reason: None,
    }
}

/// A single-conversation scope's newest window and its watermark. A
/// conversation without rows gets an empty window.
pub fn conversation_window_envelope(
    service: &WorkspaceConversationService,
    conversation_id: &str,
    project_path: &str,
) -> WorkspaceResult<(LiveEnvelope, i64)> {
    let project_path = conversation_scope_project(service.store(), conversation_id, project_path)?;
    let database = service.store().database();
    let generation = database.generation();
    let (watermark, page) = database.read(|read| {
        Ok((
            read.watermark(),
            // Match the first page in fetchConversationPageValidated. Older pages still load 50.
            read.page(conversation_id, 10, None)?,
        ))
    })?;
    let payload = match page {
        PageRead::Page(page) => page_wire(service, generation, conversation_id, page)?,
        PageRead::Missing | PageRead::Reset(_) => {
            empty_page_wire(generation, conversation_id, watermark)
        }
    };
    Ok((
        conversation_envelope(
            "conversation.window",
            conversation_id,
            &project_path,
            payload,
        ),
        watermark,
    ))
}

/// A single-conversation scope's changed rows after `since`, and the new
/// cursor; a reset ends the scope's cursor (`None`).
pub fn conversation_changes_envelope(
    service: &WorkspaceConversationService,
    conversation_id: &str,
    project_path: &str,
    generation: &str,
    since: i64,
) -> WorkspaceResult<(LiveEnvelope, Option<i64>)> {
    let database = service.store().database();
    let (watermark, catch_up) = database.read(|read| {
        Ok((
            read.watermark(),
            read.changes(
                ChangeScope::Conversation(conversation_id),
                generation,
                since,
            )?,
        ))
    })?;
    Ok(match catch_up {
        CatchUp::Batch(batch) => {
            let watermark = batch.watermark;
            let batch = decorated_batch(service, batch)?;
            (
                conversation_envelope(
                    "conversation.changes",
                    conversation_id,
                    project_path,
                    batch_wire(database.generation(), &batch),
                ),
                Some(watermark),
            )
        }
        CatchUp::Reset(reason) => (
            conversation_envelope(
                "conversation.reset",
                conversation_id,
                project_path,
                reset_wire("resync_required", reason, database.generation(), watermark),
            ),
            None,
        ),
    })
}

/// A summary scope's complete membership at one watermark: every live,
/// listed conversation of the project (or of every project).
pub fn conversations_snapshot_envelope(
    service: &WorkspaceConversationService,
    project_path: Option<&str>,
) -> WorkspaceResult<(LiveEnvelope, i64)> {
    let project_path = normalize_project_path_opt(project_path)?;
    let database = service.store().database();
    let (watermark, rows) = database.read(|read| {
        let rows = read.summaries(project_path.as_deref())?;
        Ok((read.watermark(), rows))
    })?;
    let rows = listed_summary_rows(rows);
    let generation = database.generation();
    let payload = json!({
        "generation": generation,
        "watermark": watermark.to_string(),
        "project_path": project_path,
        "rows": rows.iter().map(row_wire).collect::<Vec<_>>(),
    });
    Ok((
        conversations_envelope("conversations.snapshot", project_path.as_deref(), payload),
        watermark,
    ))
}

/// A summary scope's changed conversation rows after `since`, and the new
/// cursor; a reset ends the scope's cursor (`None`).
pub fn conversations_changes_envelope(
    service: &WorkspaceConversationService,
    project_path: Option<&str>,
    generation: &str,
    since: i64,
) -> WorkspaceResult<(LiveEnvelope, Option<i64>)> {
    let database = service.store().database();
    let (watermark, catch_up) = database.read(|read| {
        let catch_up = read.changes(ChangeScope::Summaries { project_path }, generation, since)?;
        Ok((read.watermark(), catch_up))
    })?;
    Ok(match catch_up {
        CatchUp::Batch(mut batch) => {
            batch.rows = listed_summary_rows(batch.rows);
            (
                conversations_envelope(
                    "conversations.changes",
                    project_path,
                    batch_wire(database.generation(), &batch),
                ),
                Some(batch.watermark),
            )
        }
        CatchUp::Reset(reason) => (
            conversations_envelope(
                "conversations.reset",
                project_path,
                reset_wire("resync_required", reason, database.generation(), watermark),
            ),
            None,
        ),
    })
}

/// A linked graph needs the usual chat summaries, without pinned instructions or settings.
pub fn agent_graph_rows(
    store: &ConversationStore,
    requests: &[spark_storage::conversation::PeerRequest],
) -> WorkspaceResult<Vec<Value>> {
    let waiting: std::collections::HashSet<_> = requests
        .iter()
        .filter(|request| request.assignee.is_none())
        .map(|request| &request.requester)
        .collect();
    let rows = store.database().read(|read| read.summaries(None))?;
    Ok(listed_summary_rows(rows)
        .into_iter()
        .map(|mut row| {
            if let Some(payload) = &mut row.payload {
                if waiting.contains(&row.id) {
                    payload["needs_attention"] = json!(true);
                }
                if let Some(object) = payload.as_object_mut() {
                    object.remove("launched_run_ids");
                }
                if let Some(metadata) = payload["metadata"].as_object_mut() {
                    metadata.retain(|key, _| {
                        matches!(
                            key.as_str(),
                            "created_by_environment_id"
                                | "created_by_conversation_id"
                                | "inbox_paused"
                        )
                    });
                }
            }
            row_wire(&row)
        })
        .collect())
}

/// Pass tombstones through and exclude draft-only conversations.
fn listed_summary_rows(rows: Vec<EntityRow>) -> Vec<EntityRow> {
    rows.into_iter()
        .filter_map(|row| {
            let Some(payload) = row.payload.as_ref() else {
                return Some(row);
            };
            // A conversation with only draft uploads has never been committed.
            if payload["metadata"]["revision"].as_i64().unwrap_or(0) == 0 {
                return None;
            }
            payload["project_path"].as_str()?;
            Some(row)
        })
        .collect()
}
