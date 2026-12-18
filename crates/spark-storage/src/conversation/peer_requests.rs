//! A request is the opening message and the highest version across both inboxes.
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use spark_common::iso_now;

use super::{operations::insert_inbox_event, NewInboxEvent};
use crate::{ConversationRepository, Result, StorageError};

#[derive(Debug, Serialize)]
pub struct PeerRequest {
    pub id: String,
    pub requester: String,
    pub requester_handle: Option<String>,
    pub requester_project_path: String,
    /// No conversation ID for the human owner. Even "user" can be a real conversation ID.
    pub assignee: Option<String>,
    pub assignee_handle: Option<String>,
    pub assignee_project_path: Option<String>,
    pub message: String,
    pub status: String,
    pub update: Option<String>,
    pub updated_at: String,
    pub version: i64,
}

impl ConversationRepository {
    pub fn peer_requests(
        &self,
        conversation_id: Option<&str>,
        include_closed: bool,
    ) -> Result<Vec<PeerRequest>> {
        self.store().database().read(|read| {
            requests(
                read.connection(),
                conversation_id,
                None,
                include_closed,
                false,
            )
        })
    }

    pub fn pending_user_requests(&self) -> Result<Vec<PeerRequest>> {
        self.store()
            .database()
            .read(|read| requests(read.connection(), None, None, false, true))
    }

    pub fn peer_request(&self, id: &str) -> Result<Option<PeerRequest>> {
        self.store()
            .database()
            .read(|read| Ok(requests(read.connection(), None, Some(id), true, false)?.pop()))
    }

    /// Compare and append under the inbox writer lock. Return exactly the version
    /// stored, or None if the request or either endpoint is no longer available.
    pub fn append_peer_request(
        &self,
        recipient: &str,
        event: NewInboxEvent,
        expected_version: i64,
    ) -> Result<Option<PeerRequest>> {
        let meta = &event.payload["request"];
        let (Some(id), Some(status), Some(version), Some(message)) = (
            meta["id"].as_str(),
            meta["status"].as_str(),
            meta["version"].as_i64(),
            event.payload["message"].as_str(),
        ) else {
            return Err(StorageError::InvalidConversationInput {
                reason: "Missing peer request fields.".into(),
            });
        };
        let human = event.kind != "thread.message";
        let valid_route = match event.kind.as_str() {
            "thread.message" => {
                event.source != recipient && event.payload["sender"]["environment_id"].is_null()
            }
            "user.request" => event.source == recipient && matches!(status, "open" | "withdrawn"),
            "user.response" => event.source == "user" && status == "resolved",
            _ => false,
        };
        if !valid_route
            || id.is_empty()
            || version < 1
            || version - 1 != expected_version
            || (version == 1 && status != "open")
        {
            return Ok(None);
        }
        let result = self.write_inbox_event(recipient, &event, |connection| {
            // Creation must also reject a reused closed ID. Updates require an open request.
            let participant = (expected_version > 0).then_some(recipient);
            let current = requests(connection, participant, Some(id), expected_version == 0, false)?.pop();
            let request = match current {
                None if expected_version == 0 => {
                    let peers = connection
                        .query_row(
                            "SELECT s.handle, s.project_path, r.handle, r.project_path
                             FROM conversations s, conversations r
                             WHERE s.id = ?1 AND s.deleted = 0 AND s.scope = 'workspace' AND r.id = ?2",
                            params![event.source, recipient],
                            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                        )
                        .optional()?;
                    let Some((requester_handle, requester_project_path, assignee_handle, assignee_project_path)) = peers else {
                        return Ok(None);
                    };
                    PeerRequest {
                        id: id.into(),
                        requester: event.source.clone(),
                        requester_handle,
                        requester_project_path,
                        assignee: (!human).then(|| recipient.into()),
                        assignee_handle: if human { Some("user".into()) } else { assignee_handle },
                        assignee_project_path: (!human).then_some(assignee_project_path),
                        message: message.into(),
                        status: status.into(),
                        update: None,
                        updated_at: iso_now(),
                        version,
                    }
                }
                Some(mut current) if current.version == expected_version => {
                    let valid = match (current.assignee.as_deref(), status) {
                        (None, "resolved" | "withdrawn") => human && current.requester == recipient,
                        (Some(peer), "resolved") => !human && event.source == peer && current.requester == recipient,
                        (Some(peer), "withdrawn") => !human && event.source == current.requester && peer == recipient,
                        _ => false,
                    };
                    if !valid {
                        return Ok(None);
                    }
                    current.status = status.into();
                    current.update = Some(message.into());
                    current.version = version;
                    current.updated_at = iso_now();
                    current
                }
                _ => return Ok(None),
            };
            let seq = insert_inbox_event(connection, recipient, &event, &request.updated_at)?;
            // The owner reads these directly through attention. Only a reply
            // belongs in a future agent turn. Never acknowledge earlier messages.
            if event.kind == "user.request" {
                connection.execute(
                    "UPDATE inbox_events SET delivered_at = at WHERE conversation_id = ?1 AND seq = ?2",
                    params![recipient, seq],
                )?;
            }
            Ok(seq.map(|_| request))
        });
        match result {
            Err(StorageError::ConversationCommitRejected {
                conversation_id, ..
            }) if conversation_id == recipient => Ok(None),
            other => other,
        }
    }
}

// Materialize just the request keys. Read message bodies only at the two ends.
fn requests(
    connection: &Connection,
    conversation_id: Option<&str>,
    id: Option<&str>,
    include_closed: bool,
    user_only: bool,
) -> Result<Vec<PeerRequest>> {
    let mut statement = connection.prepare_cached(
        r#"WITH events AS MATERIALIZED (
               SELECT e.conversation_id, e.seq, json_extract(e.payload, '$.request.id') AS id,
                      json_extract(e.payload, '$.request.version') AS version
               FROM inbox_events e
               WHERE ((NOT ?4 AND e.kind = 'thread.message' AND e.source <> e.conversation_id)
                      OR e.kind IN ('user.request','user.response'))
                 AND (?1 IS NULL OR (e.kind = 'thread.message' AND e.source = ?1) OR e.conversation_id = ?1)
                 AND instr(e.payload, '"request"') > 0
                 AND (?2 IS NULL OR json_extract(e.payload, '$.request.id') = ?2)
                 AND json_extract(e.payload, '$.sender.environment_id') IS NULL
           ), latest AS (
               SELECT id, max(version) AS version FROM events GROUP BY id
           )
           SELECT l.id, s.id, s.handle,
                  CASE WHEN o.kind = 'thread.message' THEN r.id END,
                  CASE WHEN o.kind = 'thread.message' THEN r.handle ELSE 'user' END,
                  json_extract(o.payload, '$.message'),
                  CASE json_extract(u.payload, '$.request.status')
                      WHEN 'requested' THEN 'open'
                      WHEN 'accepted' THEN 'open'
                      WHEN 'progress' THEN 'open'
                      WHEN 'question' THEN 'open'
                      WHEN 'answer' THEN 'open'
                      WHEN 'completed' THEN 'resolved'
                      WHEN 'failed' THEN 'resolved'
                      WHEN 'canceled' THEN 'withdrawn'
                      ELSE json_extract(u.payload, '$.request.status')
                  END AS request_status,
                  CASE WHEN l.version > 1 THEN json_extract(u.payload, '$.message') END,
                  u.at, l.version, s.project_path,
                  CASE WHEN o.kind = 'thread.message' THEN r.project_path END
           FROM latest l
           JOIN events first ON first.id = l.id AND first.version = 1
           JOIN events last ON last.id = l.id AND last.version = l.version
           JOIN inbox_events o ON o.conversation_id = first.conversation_id AND o.seq = first.seq
           JOIN inbox_events u ON u.conversation_id = last.conversation_id AND u.seq = last.seq
           JOIN conversations s ON s.id = o.source AND s.deleted = 0 AND s.scope = 'workspace'
           JOIN conversations r ON r.id = o.conversation_id AND r.deleted = 0 AND r.scope = 'workspace'
           WHERE ?3 OR request_status = 'open'
           ORDER BY u.at DESC, l.id"#,
    )?;
    let rows = statement.query_map(
        params![conversation_id, id, include_closed, user_only],
        |row| {
            Ok(PeerRequest {
                id: row.get(0)?,
                requester: row.get(1)?,
                requester_handle: row.get(2)?,
                assignee: row.get(3)?,
                assignee_handle: row.get(4)?,
                message: row.get(5)?,
                status: row.get(6)?,
                update: row.get(7)?,
                updated_at: row.get(8)?,
                version: row.get(9)?,
                requester_project_path: row.get(10)?,
                assignee_project_path: row.get(11)?,
            })
        },
    )?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}
