//! The live event stream: its initial state, conversation scope catch-up,
//! and the SSE frames that follow.

use std::convert::Infallible;
use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::http::{header, HeaderValue};
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use spark_common::settings::SparkSettings;
use spark_storage::ConversationStore;
use spark_workspace::conversations::WorkspaceConversationService;
use spark_workspace::live::{
    conversation_changes_envelope, conversation_window_envelope, conversations_changes_envelope,
    conversations_snapshot_envelope, initial_live_envelopes, lagged_resync_envelopes,
    validate_live_query, LiveEnvelope, RawLiveQuery,
};
use spark_workspace::WorkspaceError;
use tokio::time::{self, Duration};

use super::extract::optional_query_payload;
use crate::live_hub::{Received, WorkspaceLiveHub};
use crate::{HttpAppState, WorkspaceApiError};

pub(super) fn router() -> Router<HttpAppState> {
    Router::new().route("/live/events", get(workspace_live_events))
}

/// A subscriber's SQLite-backed scopes and their catch-up cursors. A scope
/// whose cursor is `None` was reset and waits for the browser to reconnect.
struct LiveScopes {
    conversation: Option<(String, String, Option<i64>)>,
    summaries: Option<(Option<String>, Option<i64>)>,
}

impl LiveScopes {
    fn has_any(&self) -> bool {
        self.conversation.is_some() || self.summaries.is_some()
    }
}

/// Initialize a subscriber's SQLite-backed scopes after it subscribed: each
/// scope reads its initial rows and cursor atomically inside one snapshot.
fn initialize_live_scopes(
    service: &WorkspaceConversationService,
    query: &spark_workspace::live::LiveQuery,
) -> Result<(Vec<LiveEnvelope>, LiveScopes), WorkspaceError> {
    let mut envelopes = Vec::new();
    let mut scopes = LiveScopes {
        conversation: None,
        summaries: None,
    };
    if let Some(conversation_id) = query.conversation_id.clone() {
        let project_path = query.conversation_project_path.clone().ok_or_else(|| {
            WorkspaceError::Validation(
                "conversation_project_path is required when conversation_id is provided."
                    .to_string(),
            )
        })?;
        let (envelope, cursor) = match &query.conversation_cursor {
            None => {
                let (envelope, watermark) =
                    conversation_window_envelope(service, &conversation_id, &project_path)?;
                (envelope, Some(watermark))
            }
            Some((generation, since)) => conversation_changes_envelope(
                service,
                &conversation_id,
                &project_path,
                generation,
                *since,
            )?,
        };
        envelopes.push(envelope);
        scopes.conversation = Some((conversation_id, project_path, cursor));
    }
    if query.include_conversations {
        let project_path = query.conversations_project_path.clone();
        let (envelope, cursor) = match &query.conversations_cursor {
            None => {
                let (envelope, watermark) =
                    conversations_snapshot_envelope(service, project_path.as_deref())?;
                (envelope, Some(watermark))
            }
            Some((generation, since)) => conversations_changes_envelope(
                service,
                project_path.as_deref(),
                generation,
                *since,
            )?,
        };
        envelopes.push(envelope);
        scopes.summaries = Some((project_path, cursor));
    }
    Ok((envelopes, scopes))
}

/// The rows each live scope's subscriber has not seen yet, from its last
/// emitted cursor: after a wakeup, an overflow, or a heartbeat that finds
/// the database ahead of the cursor. Notifications are wakeups; this read is
/// the truth. An empty batch still advances a filtered scope's watermark.
fn catch_up_live_scopes(
    service: &WorkspaceConversationService,
    scopes: &mut LiveScopes,
) -> Result<Vec<LiveEnvelope>, WorkspaceError> {
    let generation = service.store().database().generation().to_string();
    catch_up_scopes(
        scopes,
        |conversation_id, project_path, since| {
            conversation_changes_envelope(
                service,
                conversation_id,
                project_path,
                &generation,
                since,
            )
        },
        |project_path, since| {
            conversations_changes_envelope(service, project_path, &generation, since)
        },
    )
}

/// One conversation scope's catch-up read: its envelope and next cursor (`None` after a reset).
type ScopeCatchUp = Result<(LiveEnvelope, Option<i64>), WorkspaceError>;

/// Read every scope's catch-up first, then advance the cursors together:
/// a failed read leaves every cursor where it was, so a retry delivers
/// whatever an earlier scope had read but could not send.
fn catch_up_scopes(
    scopes: &mut LiveScopes,
    conversation: impl FnOnce(&str, &str, i64) -> ScopeCatchUp,
    summaries: impl FnOnce(Option<&str>, i64) -> ScopeCatchUp,
) -> Result<Vec<LiveEnvelope>, WorkspaceError> {
    let mut envelopes = Vec::new();
    let conversation_next = match &scopes.conversation {
        Some((conversation_id, project_path, Some(since))) => {
            let (envelope, next) = conversation(conversation_id, project_path, *since)?;
            if next != Some(*since) {
                envelopes.push(envelope);
            }
            Some(next)
        }
        _ => None,
    };
    let summaries_next = match &scopes.summaries {
        Some((project_path, Some(since))) => {
            let (envelope, next) = summaries(project_path.as_deref(), *since)?;
            if next != Some(*since) {
                envelopes.push(envelope);
            }
            Some(next)
        }
        _ => None,
    };
    if let (Some(next), Some((_, _, cursor))) = (conversation_next, scopes.conversation.as_mut()) {
        *cursor = next;
    }
    if let (Some(next), Some((_, cursor))) = (summaries_next, scopes.summaries.as_mut()) {
        *cursor = next;
    }
    Ok(envelopes)
}

#[cfg(test)]
mod catch_up_tests {
    use super::*;
    use serde_json::Value;

    fn envelope(event_type: &str) -> LiveEnvelope {
        LiveEnvelope {
            event_type: event_type.to_string(),
            project_path: None,
            resource: spark_workspace::LiveResource {
                kind: "conversation".into(),
                id: None,
            },
            cursor: None,
            payload: Value::Null,
            reason: None,
        }
    }

    fn scopes() -> LiveScopes {
        LiveScopes {
            conversation: Some(("chat".into(), "/p".into(), Some(5))),
            summaries: Some((None, Some(5))),
        }
    }

    /// One scope read succeeds and a later scope read fails: no cursor moves,
    /// and the retry still delivers the earlier scope's rows or its reset.
    #[test]
    fn a_failed_scope_read_keeps_every_cursor_for_the_retry() {
        for (event_type, next) in [
            ("conversation.changes", Some(9)),
            ("conversation.reset", None),
        ] {
            let mut scopes = scopes();
            let failed = catch_up_scopes(
                &mut scopes,
                |_, _, _| Ok((envelope(event_type), next)),
                |_, _| Err(WorkspaceError::Internal("database busy".into())),
            );
            assert!(failed.is_err());
            assert_eq!(scopes.conversation.as_ref().unwrap().2, Some(5));
            assert_eq!(scopes.summaries.as_ref().unwrap().1, Some(5));
            let retried = catch_up_scopes(
                &mut scopes,
                |_, _, since| {
                    assert_eq!(since, 5);
                    Ok((envelope(event_type), next))
                },
                |_, since| Ok((envelope("conversations.changes"), Some(since))),
            )
            .unwrap();
            let types: Vec<&str> = retried
                .iter()
                .map(|envelope| envelope.event_type.as_str())
                .collect();
            assert_eq!(types, [event_type]);
            assert_eq!(scopes.conversation.as_ref().unwrap().2, next);
            assert_eq!(scopes.summaries.as_ref().unwrap().1, Some(5));
        }
    }
}

pub(crate) async fn workspace_live_events(
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    State(live_hub): State<Arc<WorkspaceLiveHub>>,
    payload: Result<Query<RawLiveQuery>, QueryRejection>,
) -> Result<Response, WorkspaceApiError> {
    let raw_query = optional_query_payload(payload)?;
    let query = crate::run_blocking_result(move || validate_live_query(raw_query)).await?;
    // Subscribe before reading initial state: a commit in between wakes this
    // subscriber, and its catch-up selects only rows after the initial
    // watermark, so nothing is missed or applied twice.
    let subscriber =
        live_query_subscribes(&query).then(|| live_hub.subscribe_with(Some(query.clone())));
    let service = WorkspaceConversationService::new((*settings).clone(), store.clone());
    // Read after subscribing, so a change from here on also arrives as a frame.
    let active_thinking = live_hub.active_thinking_envelopes(&query);
    let segment_frames = live_hub.segment_frame_envelopes(&query);
    let (initial, scopes) = {
        let (settings, service, query) = (settings.clone(), service.clone(), query.clone());
        tokio::task::spawn_blocking(move || {
            let (mut envelopes, scopes) = initialize_live_scopes(&service, &query)?;
            envelopes.extend(initial_live_envelopes(&settings, service.store(), &query)?);
            envelopes.extend(active_thinking);
            envelopes.extend(segment_frames);
            Ok::<_, WorkspaceError>((envelopes, scopes))
        })
        .await
        .map_err(|error| {
            WorkspaceError::Internal(format!("live initialization failed: {error}"))
        })??
    };
    let has_initial = !initial.is_empty();
    let stream = async_stream::stream! {
        let mut scopes = scopes;
        for envelope in initial {
            yield Ok::<Bytes, Infallible>(sse_data_frame(&envelope));
        }

        let mut interval = time::interval(Duration::from_secs(15));
        interval.tick().await;
        if !has_initial {
            yield Ok::<Bytes, Infallible>(Bytes::from_static(b": keepalive\n\n"));
        }

        loop {
            let Some(subscriber) = subscriber.as_ref() else {
                interval.tick().await;
                yield Ok::<Bytes, Infallible>(Bytes::from_static(b": keepalive\n\n"));
                continue;
            };
            let (catch_up, replay) = tokio::select! {
                received = subscriber.recv() => match received {
                    Received::Frame(frame) => {
                        yield Ok::<Bytes, Infallible>(sse_data_frame_json(&frame.json));
                        (false, Vec::new())
                    }
                    Received::Lagged(_) => {
                        // This subscriber's queue overflowed: other resources
                        // refetch, conversation scopes catch up from rows, and
                        // open segments' latest frames follow those rows.
                        for envelope in lagged_resync_envelopes(&query) {
                            yield Ok::<Bytes, Infallible>(sse_data_frame(&envelope));
                        }
                        (true, live_hub.segment_frame_envelopes(&query))
                    }
                    Received::SegmentReplay => (false, live_hub.segment_frame_envelopes(&query)),
                    Received::Changed => (true, Vec::new()),
                },
                _ = interval.tick() => {
                    yield Ok::<Bytes, Infallible>(Bytes::from_static(b": keepalive\n\n"));
                    // Closes a commit-to-notification gap.
                    (true, Vec::new())
                }
            };
            if catch_up && scopes.has_any() {
                let service = service.clone();
                let caught_up = tokio::task::spawn_blocking(move || {
                    let envelopes = catch_up_live_scopes(&service, &mut scopes);
                    (scopes, envelopes)
                })
                .await;
                let Ok((returned, envelopes)) = caught_up else {
                    break;
                };
                scopes = returned;
                match envelopes {
                    Ok(envelopes) => {
                        for envelope in envelopes {
                            yield Ok::<Bytes, Infallible>(sse_data_frame(&envelope));
                        }
                    }
                    // A failed read retries at the next wakeup or heartbeat.
                    Err(error) => eprintln!("Live scope catch-up failed: {error}"),
                }
            }
            for envelope in replay {
                yield Ok::<Bytes, Infallible>(sse_data_frame(&envelope));
            }
        }
    };
    let mut response = Response::new(Body::from_stream(stream));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream; charset=utf-8"),
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    response
        .headers_mut()
        .insert(header::CONNECTION, HeaderValue::from_static("keep-alive"));
    Ok(response)
}

fn sse_data_frame_json(payload: &str) -> Bytes {
    let mut out = Vec::with_capacity("data: ".len() + payload.len() + "\n\n".len());
    out.extend_from_slice(b"data: ");
    out.extend_from_slice(payload.as_bytes());
    out.extend_from_slice(b"\n\n");
    Bytes::from(out)
}

fn sse_data_frame(envelope: &spark_workspace::live::LiveEnvelope) -> Bytes {
    let payload = serde_json::to_string(envelope)
        .expect("serializing Workspace live envelope for SSE cannot fail");
    sse_data_frame_json(&payload)
}

fn live_query_subscribes(query: &spark_workspace::live::LiveQuery) -> bool {
    query.include_settings
        || query.include_projects
        || query.include_peers
        || query.conversation_id.is_some()
        || query.include_triggers
        || query.include_conversations
}
