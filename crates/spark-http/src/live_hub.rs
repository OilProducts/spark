//! The in-process live transport behind `/workspace/api/live/events`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::json;
use spark_workspace::live::LiveEnvelope;

/// Notifications a subscriber's queue holds before it overflows.
const SUBSCRIBER_QUEUE_ENVELOPES: usize = 256;
/// Serialized bytes a subscriber's queue holds before it overflows.
const SUBSCRIBER_QUEUE_BYTES: usize = 2 * 1024 * 1024;

/// An open segment's accumulated text, kept in memory for late-join or
/// post-lag replay as a single synthesized `segment_text` frame.
struct OpenSegmentFrame {
    project_path: Option<String>,
    conversation_id: String,
    turn_id: String,
    segment_id: String,
    stream_sequence: u64,
    base_revision: i64,
    text: String,
}

impl OpenSegmentFrame {
    fn matches_query(&self, query: &spark_workspace::live::LiveQuery) -> bool {
        let Some(expected_id) = query.conversation_id.as_deref() else {
            return false;
        };
        if expected_id != self.conversation_id {
            return false;
        }
        match query.conversation_project_path.as_deref() {
            Some(expected) => self.project_path.as_deref() == Some(expected),
            None => true,
        }
    }

    fn to_envelope(&self) -> LiveEnvelope {
        let event = spark_storage::conversation::TransientStreamEvent {
            conversation_id: self.conversation_id.clone(),
            turn_id: self.turn_id.clone(),
            stream_sequence: self.stream_sequence,
            base_revision: self.base_revision,
            body: spark_storage::conversation::TransientStreamBody::SegmentText {
                segment_id: self.segment_id.clone(),
                text: self.text.clone(),
            },
        };
        LiveEnvelope {
            event_type: "conversation.stream_delta".to_string(),
            project_path: self.project_path.clone(),
            resource: spark_workspace::LiveResource {
                kind: "conversation".to_string(),
                id: Some(self.conversation_id.clone()),
            },
            cursor: Some(spark_workspace::live::LiveCursor {
                kind: "conversation_stream_sequence".to_string(),
                value: self.stream_sequence as i64,
            }),
            payload: event.wire_payload(),
            reason: None,
        }
    }
}

/// A pre-serialized live envelope shared across every matching subscriber.
#[derive(Debug, Clone)]
pub(crate) struct QueuedFrame {
    pub(crate) event_type: Arc<str>,
    pub(crate) json: Arc<str>,
}

/// The app's live transport: one bounded, filtered queue per subscriber, so a
/// slow subscriber overflows alone. It carries the app's conversation store so
/// run-event publication can hand terminal runs to their owning
/// conversations without opening another.
pub(crate) struct WorkspaceLiveHub {
    subscribers: Mutex<Vec<std::sync::Weak<LiveSubscriber>>>,
    /// Thinking in progress and when it began, for clients that subscribe
    /// meanwhile. In memory only, keyed by resource kind and id.
    active_thinking: Mutex<HashMap<(String, String), (std::time::Instant, LiveEnvelope)>>,
    /// The latest accumulated text of each open segment, keyed by
    /// conversation, owning turn and segment, for clients that subscribe or
    /// lag meanwhile. Display-only and in memory; commit notices retire the
    /// frames of segments that closed and executions that settled.
    segment_frames: Mutex<HashMap<(String, String, String), OpenSegmentFrame>>,
    /// Not owned: background tasks and installed runtimes hold the hub, and
    /// must not keep the home locked after the app is dropped.
    conversation_store: std::sync::Weak<spark_storage::ConversationStore>,
}

/// What a subscriber reads next.
#[derive(Debug)]
pub(crate) enum Received {
    Frame(QueuedFrame),
    /// The queue overflowed and these many queued notifications were dropped;
    /// the subscriber resynchronizes from durable state.
    Lagged(#[cfg_attr(not(test), allow(dead_code))] u64),
    /// Committed conversation rows changed in its scopes: a wakeup to read
    /// them, not the rows themselves.
    Changed,
}

/// One subscriber's queue. Publication never blocks: a full queue drops a
/// transient token frame first, and otherwise drains itself and raises the
/// out-of-band overflow count, which no queued item can displace.
pub(crate) struct LiveSubscriber {
    /// `None` receives every envelope.
    query: Option<spark_workspace::live::LiveQuery>,
    queue: Mutex<(std::collections::VecDeque<QueuedFrame>, usize)>,
    lagged: std::sync::atomic::AtomicU64,
    changed: std::sync::atomic::AtomicBool,
    notify: tokio::sync::Notify,
}

impl LiveSubscriber {
    fn push(&self, frame: QueuedFrame) {
        let is_transient = |event_type: &str| event_type == "conversation.stream_delta";
        let transient = is_transient(&frame.event_type);
        let bytes = frame.json.len();
        {
            let mut queue = self
                .queue
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let full = |queue: &(std::collections::VecDeque<QueuedFrame>, usize)| {
                queue.0.len() >= SUBSCRIBER_QUEUE_ENVELOPES
                    || queue.1 + bytes > SUBSCRIBER_QUEUE_BYTES
            };
            while full(&queue) {
                if transient {
                    return;
                }
                let Some(index) = queue
                    .0
                    .iter()
                    .position(|queued| is_transient(&queued.event_type))
                else {
                    let dropped = queue.0.len() as u64 + 1;
                    queue.0.clear();
                    queue.1 = 0;
                    self.lagged
                        .fetch_add(dropped, std::sync::atomic::Ordering::SeqCst);
                    drop(queue);
                    self.notify.notify_one();
                    return;
                };
                if let Some(dropped) = queue.0.remove(index) {
                    queue.1 -= dropped.json.len();
                }
            }
            queue.0.push_back(frame);
            queue.1 += bytes;
        }
        self.notify.notify_one();
    }

    fn wake_changed(&self) {
        self.changed
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.notify.notify_one();
    }

    pub(crate) fn try_recv(&self) -> Option<Received> {
        let lagged = self.lagged.swap(0, std::sync::atomic::Ordering::SeqCst);
        if lagged > 0 {
            return Some(Received::Lagged(lagged));
        }
        let next = {
            let mut queue = self
                .queue
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let next = queue.0.pop_front();
            if let Some(frame) = &next {
                queue.1 -= frame.json.len();
            }
            next
        };
        if let Some(frame) = next {
            return Some(Received::Frame(frame));
        }
        self.changed
            .swap(false, std::sync::atomic::Ordering::SeqCst)
            .then_some(Received::Changed)
    }

    pub(crate) async fn recv(&self) -> Received {
        loop {
            let notified = self.notify.notified();
            if let Some(received) = self.try_recv() {
                return received;
            }
            notified.await;
        }
    }
}

impl WorkspaceLiveHub {
    pub(crate) fn new(conversation_store: &Arc<spark_storage::ConversationStore>) -> Self {
        Self {
            subscribers: Mutex::new(Vec::new()),
            active_thinking: Mutex::new(HashMap::new()),
            segment_frames: Mutex::new(HashMap::new()),
            conversation_store: Arc::downgrade(conversation_store),
        }
    }

    pub(crate) fn conversation_store(&self) -> Option<Arc<spark_storage::ConversationStore>> {
        self.conversation_store.upgrade()
    }

    /// A queue receiving every envelope.
    #[cfg(test)]
    pub(crate) fn subscribe(&self) -> Arc<LiveSubscriber> {
        self.subscribe_with(None)
    }

    /// A queue receiving the envelopes and conversation wakeups `query` follows.
    pub(crate) fn subscribe_with(
        &self,
        query: Option<spark_workspace::live::LiveQuery>,
    ) -> Arc<LiveSubscriber> {
        let subscriber = Arc::new(LiveSubscriber {
            query,
            queue: Mutex::new((std::collections::VecDeque::new(), 0)),
            lagged: Default::default(),
            changed: Default::default(),
            notify: tokio::sync::Notify::new(),
        });
        let mut subscribers = self
            .subscribers
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        subscribers.retain(|subscriber| subscriber.strong_count() > 0);
        subscribers.push(Arc::downgrade(&subscriber));
        subscriber
    }

    fn live_subscribers(&self) -> Vec<Arc<LiveSubscriber>> {
        self.subscribers
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .iter()
            .filter_map(std::sync::Weak::upgrade)
            .collect()
    }

    /// Wake the subscribers whose conversation scopes a committed write
    /// touched. They read the changed rows from the database themselves.
    pub(crate) fn notify_commit(&self, notice: &spark_storage::conversation::CommitNotice) {
        if !notice.closed_segments.is_empty() || !notice.settled_executions.is_empty() {
            // Retired before the wakeup, so a catch-up that reads the closed
            // row never replays its frame.
            self.segment_frames
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .retain(|(conversation, turn, segment), _| {
                    !notice
                        .closed_segments
                        .iter()
                        .any(|(closed, _, id)| closed == conversation && id == segment)
                        && !notice
                            .settled_executions
                            .iter()
                            .any(|(settled, owner)| settled == conversation && owner == turn)
                });
        }
        if notice.projects_changed {
            self.publish_projects_change();
        }
        if notice.conversations.is_empty()
            && notice.runs.is_empty()
            && !notice.runs_overview_changed
            && !notice.workflow_log_changed
        {
            return;
        }
        for subscriber in self.live_subscribers() {
            let Some(query) = subscriber.query.as_ref() else {
                continue;
            };
            let conversation_relevant = notice.conversations.iter().any(|(id, project_path)| {
                query.conversation_id.as_deref() == Some(id.as_str())
                    || (query.include_conversations
                        && query
                            .conversations_project_path
                            .as_deref()
                            .is_none_or(|filter| filter == project_path))
            });
            let run_relevant = query.run_id.as_deref().is_some_and(|run_id| {
                notice
                    .runs
                    .iter()
                    .any(|(touched_id, _, _)| touched_id == run_id)
            });
            let overview_relevant = query.include_runs_overview
                && notice.runs_overview_changed
                && match query.runs_project_path.as_deref() {
                    None => true,
                    Some(filter) => {
                        notice
                            .runs
                            .iter()
                            .any(|(_, project_path, working_directory)| {
                                project_path == filter || working_directory == filter
                            })
                    }
                };
            let workflow_log_relevant = query.include_workflow_log && notice.workflow_log_changed;
            if conversation_relevant || run_relevant || overview_relevant || workflow_log_relevant {
                subscriber.wake_changed();
            }
        }
    }

    pub(crate) fn publish_settings_change(
        &self,
        scope: &str,
        section: &str,
        project_path: Option<String>,
        revision: serde_json::Value,
    ) {
        if scope == "workspace" {
            spark_workspace::models::invalidate_model_discovery(section);
        }
        self.publish(LiveEnvelope {
            event_type: "settings.changed".into(),
            project_path,
            resource: spark_workspace::LiveResource {
                kind: "settings".into(),
                id: Some(scope.into()),
            },
            cursor: None,
            reason: None,
            payload: serde_json::json!({"scope": scope, "section": section, "revision": revision}),
        });
    }

    pub(crate) fn publish_projects_change(&self) {
        self.publish(LiveEnvelope {
            event_type: "projects.changed".into(),
            project_path: None,
            resource: spark_workspace::LiveResource {
                kind: "projects".into(),
                id: None,
            },
            cursor: None,
            reason: None,
            payload: json!({}),
        });
    }

    pub(crate) fn publish(&self, envelope: LiveEnvelope) {
        self.track_thinking(&envelope);
        self.track_segment_frame(&envelope);
        let mut frame: Option<QueuedFrame> = None;
        for subscriber in self.live_subscribers() {
            let matches = subscriber.query.as_ref().is_none_or(|query| {
                spark_workspace::live::envelope_matches_query(&envelope, query)
            });
            if matches {
                let queued = frame.get_or_insert_with(|| {
                    let json: Arc<str> = serde_json::to_string(&envelope)
                        .expect("serializing Workspace live envelope for SSE cannot fail")
                        .into();
                    QueuedFrame {
                        event_type: Arc::from(envelope.event_type.as_str()),
                        json,
                    }
                });
                subscriber.push(queued.clone());
            }
        }
    }

    fn track_thinking(&self, envelope: &LiveEnvelope) {
        if envelope.event_type != "conversation.stream_delta"
            || envelope.payload["delta_kind"] != "thinking"
        {
            return;
        }
        let Some(id) = envelope.resource.id.clone() else {
            return;
        };
        let key = (envelope.resource.kind.clone(), id);
        let mut active = self
            .active_thinking
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if envelope.payload["active"] == true {
            let started = active
                .get(&key)
                .map_or_else(std::time::Instant::now, |(started, _)| *started);
            active.insert(key, (started, envelope.clone()));
        } else {
            active.remove(&key);
        }
    }

    fn track_segment_frame(&self, envelope: &LiveEnvelope) {
        if envelope.event_type != "conversation.stream_delta" {
            return;
        }
        let payload = &envelope.payload;
        let delta_kind = payload["delta_kind"].as_str();
        if !matches!(delta_kind, Some("segment_text" | "segment_delta")) {
            return;
        }
        let (Some(conversation), Some(turn), Some(segment), Some(sequence)) = (
            envelope.resource.id.as_deref(),
            payload["turn_id"].as_str(),
            payload["segment_id"].as_str(),
            payload["stream_sequence"].as_u64(),
        ) else {
            return;
        };
        let base_revision = payload["base_revision"].as_i64().unwrap_or(0);
        let mut frames = self
            .segment_frames
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let key = (
            conversation.to_string(),
            turn.to_string(),
            segment.to_string(),
        );
        match delta_kind {
            Some("segment_text") => {
                let Some(text) = payload["text"].as_str() else {
                    return;
                };
                if frames
                    .get(&key)
                    .is_none_or(|kept| kept.stream_sequence < sequence)
                {
                    frames.insert(
                        key,
                        OpenSegmentFrame {
                            project_path: envelope.project_path.clone(),
                            conversation_id: conversation.to_string(),
                            turn_id: turn.to_string(),
                            segment_id: segment.to_string(),
                            stream_sequence: sequence,
                            base_revision,
                            text: text.to_string(),
                        },
                    );
                }
            }
            Some("segment_delta") => {
                let Some(delta) = payload["delta"].as_str() else {
                    return;
                };
                let prev_sequence = payload["prev_stream_sequence"].as_u64();
                match frames.get_mut(&key) {
                    Some(kept) => {
                        if sequence <= kept.stream_sequence {
                            return;
                        }
                        if prev_sequence == Some(kept.stream_sequence) {
                            kept.text.push_str(delta);
                            kept.stream_sequence = sequence;
                            kept.base_revision = base_revision;
                            kept.project_path = envelope.project_path.clone();
                        } else if prev_sequence.is_none() {
                            kept.text.clear();
                            kept.text.push_str(delta);
                            kept.stream_sequence = sequence;
                            kept.base_revision = base_revision;
                            kept.project_path = envelope.project_path.clone();
                        }
                    }
                    None if prev_sequence.is_none() => {
                        frames.insert(
                            key,
                            OpenSegmentFrame {
                                project_path: envelope.project_path.clone(),
                                conversation_id: conversation.to_string(),
                                turn_id: turn.to_string(),
                                segment_id: segment.to_string(),
                                stream_sequence: sequence,
                                base_revision,
                                text: delta.to_string(),
                            },
                        );
                    }
                    None => {}
                }
            }
            _ => {}
        }
    }

    /// The latest frames of the open segments `query` covers, in sequence
    /// order, synthesized as full `segment_text` frames. Sent after a
    /// committed baseline, whose closed rows fence any that closed meanwhile.
    pub(crate) fn segment_frame_envelopes(
        &self,
        query: &spark_workspace::live::LiveQuery,
    ) -> Vec<LiveEnvelope> {
        let frames = self
            .segment_frames
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let mut matching: Vec<&OpenSegmentFrame> = frames
            .values()
            .filter(|frame| frame.matches_query(query))
            .collect();
        matching.sort_by_key(|frame| frame.stream_sequence);
        matching
            .into_iter()
            .map(OpenSegmentFrame::to_envelope)
            .collect()
    }

    /// The thinking in progress that `query` covers, with how long it has run,
    /// so a client that just subscribed shows what it missed the start of.
    /// Thinking that already ended is simply absent.
    pub(crate) fn active_thinking_envelopes(
        &self,
        query: &spark_workspace::live::LiveQuery,
    ) -> Vec<LiveEnvelope> {
        self.active_thinking
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .values()
            .filter(|(_, envelope)| spark_workspace::live::envelope_matches_query(envelope, query))
            .map(|(started, envelope)| {
                let mut envelope = envelope.clone();
                envelope.payload["elapsed_ms"] = json!(started.elapsed().as_millis() as u64);
                envelope
            })
            .collect()
    }
}

#[cfg(test)]
mod live_queue_tests {
    use super::*;
    use axum::extract::State;
    use axum::http::header;
    use serde_json::Value;
    use spark_common::settings::SparkSettings;
    use tokio::time::Duration;

    use crate::app::build_app_with_live_hub;
    use crate::{workspace, ListenerAddr};

    fn envelope(event_type: &str) -> LiveEnvelope {
        LiveEnvelope {
            event_type: event_type.to_string(),
            project_path: None,
            resource: spark_workspace::LiveResource {
                kind: "conversation".to_string(),
                id: Some("chat".to_string()),
            },
            cursor: None,
            payload: json!({}),
            reason: None,
        }
    }

    fn hub() -> (tempfile::TempDir, WorkspaceLiveHub) {
        let temp = tempfile::tempdir().unwrap();
        let store = spark_storage::ConversationStore::open(temp.path()).unwrap();
        let hub = WorkspaceLiveHub::new(&store);
        (temp, hub)
    }

    fn query(raw: spark_workspace::live::RawLiveQuery) -> spark_workspace::live::LiveQuery {
        spark_workspace::live::validate_live_query(raw).unwrap()
    }

    fn chat_thinking(conversation: &str, active: bool) -> LiveEnvelope {
        spark_workspace::live::conversation_event_envelope(
            conversation,
            "/p",
            json!({"delta_kind": "thinking", "turn_id": "t", "active": active}),
        )
    }

    /// A chat reopened mid-thought gets its thinking back, however silent, with
    /// its true start; thinking that ended while it was away does not return.
    #[test]
    fn subscribing_restores_only_the_thinking_still_in_progress() {
        let (_temp, hub) = hub();
        let chat = query(spark_workspace::live::RawLiveQuery {
            conversation_id: Some("chat".to_string()),
            conversation_project_path: Some("/p".to_string()),
            ..Default::default()
        });
        hub.publish(chat_thinking("chat", true));
        hub.publish(chat_thinking("other", true));
        std::thread::sleep(Duration::from_millis(5));
        hub.publish(chat_thinking("chat", true));

        let restored = hub.active_thinking_envelopes(&chat);
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].resource.id.as_deref(), Some("chat"));
        assert_eq!(restored[0].event_type, "conversation.stream_delta");
        assert!(restored[0].payload["elapsed_ms"].as_u64().unwrap() >= 5);

        hub.publish(chat_thinking("chat", false));
        assert!(hub.active_thinking_envelopes(&chat).is_empty());
    }

    /// The stream's opening frames carry the restored thinking, and no more than that.
    #[tokio::test]
    async fn the_live_stream_opens_with_the_thinking_still_in_progress() {
        use futures_util::StreamExt;
        let temp = tempfile::tempdir().unwrap();
        let settings = Arc::new(live_lag_settings(temp.path()));
        let store = spark_storage::ConversationStore::open(temp.path()).unwrap();
        let hub = Arc::new(WorkspaceLiveHub::new(&store));
        let opening = |store: Arc<spark_storage::ConversationStore>| {
            let (settings, hub) = (settings.clone(), hub.clone());
            async move {
                let response = workspace::workspace_live_events(
                    State(settings),
                    State(store),
                    State(hub),
                    Ok(axum::extract::Query(spark_workspace::live::RawLiveQuery {
                        conversation_id: Some("chat".to_string()),
                        conversation_project_path: Some("/p".to_string()),
                        ..Default::default()
                    })),
                )
                .await
                .map_err(|_| "live events failed")
                .unwrap();
                let mut body = response.into_body().into_data_stream();
                let mut frames = String::new();
                while let Ok(Some(Ok(frame))) =
                    tokio::time::timeout(Duration::from_millis(300), body.next()).await
                {
                    frames.push_str(&String::from_utf8_lossy(&frame));
                }
                frames
            }
        };

        hub.publish(chat_thinking("chat", true));
        let frames = opening(store.clone()).await;
        assert!(frames.contains("\"delta_kind\":\"thinking\""), "{frames}");
        assert!(frames.contains("elapsed_ms"), "{frames}");

        hub.publish(chat_thinking("chat", false));
        let frames = opening(store.clone()).await;
        assert!(!frames.contains("\"delta_kind\":\"thinking\""), "{frames}");
    }

    fn segment_frame(
        conversation: &str,
        project_path: &str,
        (turn, segment): (&str, &str),
        sequence: u64,
        text: &str,
    ) -> LiveEnvelope {
        spark_workspace::live::conversation_event_envelope(
            conversation,
            project_path,
            json!({"type": "stream_delta", "delta_kind": "segment_text",
                "conversation_id": conversation, "turn_id": turn, "segment_id": segment,
                "stream_sequence": sequence, "base_revision": 1, "text": text}),
        )
    }

    fn notice(
        closed: &[(&str, &str, &str)],
        settled: &[(&str, &str)],
    ) -> spark_storage::conversation::CommitNotice {
        spark_storage::conversation::CommitNotice {
            revision: 1,
            conversations: Vec::new(),
            closed_segments: closed
                .iter()
                .map(|(c, t, s)| (c.to_string(), t.to_string(), s.to_string()))
                .collect(),
            settled_executions: settled
                .iter()
                .map(|(c, t)| (c.to_string(), t.to_string()))
                .collect(),
            projects_changed: false,
            ..Default::default()
        }
    }

    /// The hub keeps each open segment's latest frame for its query, in
    /// sequence order, until a commit ends the segment or settles or removes
    /// its execution. Other commits, a question-only return among them, keep it.
    #[test]
    fn open_segment_frames_replay_until_their_segment_ends_or_execution_settles() {
        let (_temp, hub) = hub();
        let chat = query(spark_workspace::live::RawLiveQuery {
            conversation_id: Some("chat".to_string()),
            conversation_project_path: Some("/p".to_string()),
            ..Default::default()
        });
        let texts = |hub: &WorkspaceLiveHub| -> Vec<String> {
            hub.segment_frame_envelopes(&chat)
                .iter()
                .map(|envelope| envelope.payload["text"].as_str().unwrap().to_string())
                .collect()
        };
        hub.publish(segment_frame("chat", "/p", ("t", "a"), 1, "He"));
        hub.publish(segment_frame("chat", "/p", ("t", "b"), 2, "Th"));
        hub.publish(segment_frame("chat", "/p", ("t", "a"), 3, "Hello"));
        hub.publish(segment_frame("chat", "/p", ("t", "a"), 1, "He"));
        hub.publish(segment_frame("other", "/p", ("t", "a"), 4, "Elsewhere"));
        assert_eq!(texts(&hub), ["Th", "Hello"]);

        hub.notify_commit(&notice(&[], &[]));
        hub.notify_commit(&notice(&[("other", "t", "b")], &[("other", "t")]));
        assert_eq!(texts(&hub), ["Th", "Hello"]);
        hub.notify_commit(&notice(&[("chat", "t", "a")], &[]));
        assert_eq!(texts(&hub), ["Th"]);
        hub.notify_commit(&notice(&[], &[("chat", "t")]));
        assert!(texts(&hub).is_empty());
    }

    /// A quiet open segment's text reaches a new stream right after its
    /// committed rows, and a stream that lagged again after its catch-up,
    /// with no further provider delta.
    #[tokio::test]
    async fn new_and_lagged_streams_replay_quiet_open_text_after_their_rows() {
        use futures_util::StreamExt;
        let temp = tempfile::tempdir().unwrap();
        let settings = Arc::new(live_lag_settings(temp.path()));
        let project = spark_storage::ProjectRegistry::new(temp.path())
            .ensure_project_paths(&temp.path().join("project").to_string_lossy())
            .unwrap()
            .project_path;
        let store = spark_storage::ConversationStore::open(temp.path()).unwrap();
        let hub = Arc::new(WorkspaceLiveHub::new(&store));
        let repository = spark_storage::ConversationRepository::new(store.clone());
        let (_, accepted) = repository
            .accept_message(
                "chat",
                &project,
                spark_storage::conversation::MessageInput {
                    admission: spark_storage::conversation::Admission::Start,
                    user_turn_id: "turn-user".to_string(),
                    content: "Hello".to_string(),
                    attachments: None,
                    client_request_sha256: None,
                    expected_settings_revision: 0,
                    settings: Default::default(),
                    held: false,
                    assistant_turn_id: "turn-assistant".to_string(),
                    execution_settings: json!({}),
                },
            )
            .unwrap();
        assert!(matches!(
            accepted,
            spark_storage::conversation::Accepted::Started { .. }
        ));
        let (segment, _) = repository
            .record_provider_event(
                "chat",
                &project,
                "turn-assistant",
                &serde_json::from_value(json!({"kind": "content_delta",
                    "channel": "assistant", "content_delta": "Quiet",
                    "source": {"item_id": "item-1"}}))
                .unwrap(),
                &Default::default(),
            )
            .unwrap()
            .opened
            .unwrap();
        hub.publish(segment_frame(
            "chat",
            &project,
            ("turn-assistant", &segment),
            1,
            "Quiet text",
        ));

        let response = workspace::workspace_live_events(
            State(settings),
            State(store),
            State(hub.clone()),
            Ok(axum::extract::Query(spark_workspace::live::RawLiveQuery {
                conversation_id: Some("chat".to_string()),
                conversation_project_path: Some(project.clone()),
                include_settings: Some("true".to_string()),
                ..Default::default()
            })),
        )
        .await
        .map_err(|_| "live events failed")
        .unwrap();
        let mut stream = response.into_body().into_data_stream();
        let mut frames = Vec::<Value>::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        let mut until = async |frames: &mut Vec<Value>, done: &dyn Fn(&Value) -> bool| loop {
            let frame = tokio::time::timeout_at(deadline, stream.next())
                .await
                .unwrap_or_else(|_| panic!("no such frame in {frames:?}"))
                .unwrap()
                .unwrap();
            let frame = String::from_utf8(frame.to_vec()).unwrap();
            let Some(data) = frame.strip_prefix("data: ") else {
                continue;
            };
            let frame: Value = serde_json::from_str(data.trim()).unwrap();
            frames.push(frame.clone());
            if done(&frame) {
                return frames.len() - 1;
            }
        };
        let replayed = |frame: &Value| frame["payload"]["text"] == "Quiet text";

        let replay = until(&mut frames, &replayed).await;
        let rows = frames
            .iter()
            .position(|frame| frame["resource"]["kind"] == "conversation")
            .unwrap();
        assert!(rows < replay, "{frames:?}");
        // The committed rows hold the open segment, not its text.
        assert!(
            !frames[rows].to_string().contains("Quiet"),
            "{}",
            frames[rows]
        );

        for _ in 0..=SUBSCRIBER_QUEUE_ENVELOPES {
            hub.publish_settings_change("workspace", "agents", None, json!("1"));
        }
        let resync = until(&mut frames, &|frame| frame["type"] == "resync_required").await;
        let replay = until(&mut frames, &replayed).await;
        assert!(resync < replay);
        assert_eq!(frames[replay]["payload"]["segment_id"], segment.as_str());
    }

    /// One slow tab overflows alone: its queue drains and it is told to
    /// resynchronize, while a tab that keeps up loses nothing.
    #[test]
    fn a_slow_subscriber_overflows_alone() {
        let (_temp, hub) = hub();
        let slow = hub.subscribe();
        let fast = hub.subscribe();
        let total = SUBSCRIBER_QUEUE_ENVELOPES + 10;
        let mut fast_received = 0;
        for _ in 0..total {
            hub.publish(envelope("run.journal_entry"));
            while let Some(Received::Frame(_)) = fast.try_recv() {
                fast_received += 1;
            }
        }
        assert_eq!(fast_received, total);
        let mut lagged = 0;
        let mut received = 0;
        while let Some(item) = slow.try_recv() {
            match item {
                Received::Lagged(count) => lagged += count,
                Received::Frame(_) => received += 1,
                Received::Changed => {}
            }
        }
        assert!(lagged > 0);
        // The overflow signal comes first and no frame is both dropped and kept.
        assert_eq!(lagged as usize + received, total);
    }

    /// End to end through the live route: a stream whose queue overflowed
    /// loses no summary change. With commit notices silenced, only the lag
    /// itself can make it catch up, and it does so straight after its resync.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_lagged_stream_catches_up_on_every_summary_change() {
        use futures_util::StreamExt;
        use tower::ServiceExt;

        let temp = tempfile::tempdir().unwrap();
        // The Home project is HOME; nothing else in this binary reads it.
        std::env::set_var("HOME", temp.path());
        let settings = live_lag_settings(temp.path());
        let project = temp.path().join("project").to_string_lossy().into_owned();
        let backend =
            spark_workspace::WorkspaceConversationService::default_agent_turn_backend(&settings);
        let (app, hub) = build_app_with_live_hub(
            settings,
            attractor_api::default_runtime_handler_runner_factory(),
            backend,
        )
        .unwrap();
        let store = hub.conversation_store().unwrap();
        let repository = spark_storage::ConversationRepository::new(store.clone());
        let commit = |id: &str| repository.touch_conversation(id, &project).unwrap();
        commit("chat-before");
        store.set_commit_listener(Arc::new(|_| {}));

        let uri = format!(
            "/workspace/api/live/events?include_settings=true&include_conversations=true&conversations_project_path={}",
            project.replace('/', "%2F")
        );
        // A direct loopback client of the listener, as a served app sees it.
        let listener = std::net::SocketAddr::from(([127, 0, 0, 1], 8000));
        let response = app
            .oneshot(
                axum::http::Request::builder()
                    .uri(uri)
                    .header(header::HOST, listener.to_string())
                    .extension(ListenerAddr(listener))
                    .extension(axum::extract::ConnectInfo(std::net::SocketAddr::from((
                        [127, 0, 0, 1],
                        40000,
                    ))))
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        // Unread: its initial state is taken, and its heartbeat has not started.
        let mut stream = response.into_body().into_data_stream();
        commit("chat-during-the-lag");
        for _ in 0..=SUBSCRIBER_QUEUE_ENVELOPES {
            hub.publish_settings_change("workspace", "agents", None, json!("1"));
        }

        let mut next_frame = async || -> Value {
            let frame = tokio::time::timeout(Duration::from_secs(120), stream.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let frame = String::from_utf8(frame.to_vec()).unwrap();
            let data = frame
                .strip_prefix("data: ")
                .unwrap_or_else(|| panic!("not an event: {frame}"));
            serde_json::from_str(data.trim()).unwrap()
        };
        let snapshot = next_frame().await;
        assert_eq!(snapshot["type"], "conversations.snapshot", "{snapshot}");
        let ids = |envelope: &Value| -> Vec<String> {
            envelope["payload"]["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row["id"].as_str().unwrap().to_string())
                .collect()
        };
        assert!(
            ids(&snapshot).contains(&"chat-before".to_string()),
            "{snapshot}"
        );
        assert!(
            !ids(&snapshot).contains(&"chat-during-the-lag".to_string()),
            "{snapshot}"
        );
        let resync = next_frame().await;
        assert_eq!(resync["type"], "resync_required", "{resync}");
        let changes = next_frame().await;
        assert_eq!(changes["type"], "conversations.changes", "{changes}");
        assert_eq!(ids(&changes), ["chat-during-the-lag"]);
    }

    fn live_lag_settings(root: &std::path::Path) -> SparkSettings {
        let data = root.join("data");
        std::fs::create_dir_all(root.join("project")).unwrap();
        SparkSettings {
            startup_sources: Default::default(),
            connections: Default::default(),
            agents: Default::default(),
            project_root: root.to_path_buf(),
            data_dir: data.clone(),
            config_dir: data.join("config"),
            runtime_dir: data.join("runtime"),
            runs_dir: None,
            ui_dir: None,
            project_roots: vec![root.to_path_buf()],
        }
    }

    /// A full queue drops transient token frames before durable ones, and
    /// drops an incoming token frame rather than overflowing.
    #[test]
    fn transient_frames_are_dropped_first() {
        let (_temp, hub) = hub();
        let subscriber = hub.subscribe();
        for _ in 0..SUBSCRIBER_QUEUE_ENVELOPES {
            hub.publish(envelope("conversation.stream_delta"));
        }
        hub.publish(envelope("conversation.stream_delta"));
        hub.publish(envelope("run.upsert"));
        let mut types = Vec::new();
        while let Some(item) = subscriber.try_recv() {
            match item {
                Received::Frame(frame) => types.push(frame.event_type.to_string()),
                other => panic!("unexpected {other:?}"),
            }
        }
        assert_eq!(types.len(), SUBSCRIBER_QUEUE_ENVELOPES);
        assert_eq!(types.last().map(String::as_str), Some("run.upsert"));
    }

    /// Commit wakeups are out of band: they coalesce, survive a full queue,
    /// and reach only subscribers whose scopes the commit touched.
    #[test]
    fn commit_wakeups_coalesce_and_follow_scopes() {
        let (_temp, hub) = hub();
        let query = |raw: spark_workspace::live::RawLiveQuery| {
            Some(spark_workspace::live::validate_live_query(raw).unwrap())
        };
        let chat = hub.subscribe_with(query(spark_workspace::live::RawLiveQuery {
            conversation_id: Some("chat".into()),
            conversation_project_path: Some("/p".into()),
            include_runs_overview: Some("true".into()),
            ..Default::default()
        }));
        let other_project = hub.subscribe_with(query(spark_workspace::live::RawLiveQuery {
            include_conversations: Some("true".into()),
            conversations_project_path: Some("/q".into()),
            ..Default::default()
        }));
        for _ in 0..SUBSCRIBER_QUEUE_ENVELOPES + 5 {
            hub.publish(LiveEnvelope {
                resource: spark_workspace::LiveResource {
                    kind: "runs_overview".into(),
                    id: None,
                },
                ..envelope("run.upsert")
            });
        }
        for revision in 1..=3 {
            hub.notify_commit(&spark_storage::conversation::CommitNotice {
                revision,
                conversations: vec![("chat".into(), "/p".into())],
                ..Default::default()
            });
        }
        let mut changed = 0;
        let mut lagged = false;
        while let Some(item) = chat.try_recv() {
            match item {
                Received::Changed => changed += 1,
                Received::Lagged(_) => lagged = true,
                Received::Frame(_) => {}
            }
        }
        assert!(lagged);
        assert_eq!(changed, 1);
        assert!(other_project.try_recv().is_none());
    }

    /// Run, runs_overview (including working_directory filter), and
    /// workflow_log commit notices wake only matching subscribers.
    #[test]
    fn commit_wakeups_match_run_overview_and_workflow_log_scopes() {
        let (_temp, hub) = hub();
        let query = |raw: spark_workspace::live::RawLiveQuery| {
            Some(spark_workspace::live::validate_live_query(raw).unwrap())
        };
        let run_sub = hub.subscribe_with(query(spark_workspace::live::RawLiveQuery {
            run_id: Some("run-target".into()),
            ..Default::default()
        }));
        let overview_all = hub.subscribe_with(query(spark_workspace::live::RawLiveQuery {
            include_runs_overview: Some("true".into()),
            ..Default::default()
        }));
        let overview_proj_a = hub.subscribe_with(query(spark_workspace::live::RawLiveQuery {
            include_runs_overview: Some("true".into()),
            runs_project_path: Some("/proj-a".into()),
            ..Default::default()
        }));
        let overview_proj_b = hub.subscribe_with(query(spark_workspace::live::RawLiveQuery {
            include_runs_overview: Some("true".into()),
            runs_project_path: Some("/proj-b".into()),
            ..Default::default()
        }));
        let workflow_log_sub = hub.subscribe_with(query(spark_workspace::live::RawLiveQuery {
            include_workflow_log: Some("true".into()),
            ..Default::default()
        }));

        // Run event only (runs_overview_changed = false): wakes only run_sub.
        hub.notify_commit(&spark_storage::conversation::CommitNotice {
            revision: 1,
            runs: vec![("run-target".into(), "/proj-a".into(), "/worktree-b".into())],
            ..Default::default()
        });
        assert!(matches!(run_sub.try_recv(), Some(Received::Changed)));
        assert!(overview_all.try_recv().is_none());
        assert!(overview_proj_a.try_recv().is_none());
        assert!(overview_proj_b.try_recv().is_none());
        assert!(workflow_log_sub.try_recv().is_none());

        // Overview + workflow_log notice where working_directory matches /proj-b.
        hub.notify_commit(&spark_storage::conversation::CommitNotice {
            revision: 2,
            runs: vec![("run-other".into(), "/proj-c".into(), "/proj-b".into())],
            runs_overview_changed: true,
            workflow_log_changed: true,
            ..Default::default()
        });
        assert!(run_sub.try_recv().is_none());
        assert!(matches!(overview_all.try_recv(), Some(Received::Changed)));
        assert!(overview_proj_a.try_recv().is_none());
        assert!(matches!(
            overview_proj_b.try_recv(),
            Some(Received::Changed)
        ));
        assert!(matches!(
            workflow_log_sub.try_recv(),
            Some(Received::Changed)
        ));
    }

    fn segment_delta_frame(
        conversation: &str,
        project_path: &str,
        (turn, segment): (&str, &str),
        sequence: u64,
        prev_sequence: Option<u64>,
        delta: &str,
    ) -> LiveEnvelope {
        let mut payload = json!({
            "type": "stream_delta",
            "delta_kind": "segment_delta",
            "conversation_id": conversation,
            "turn_id": turn,
            "segment_id": segment,
            "stream_sequence": sequence,
            "base_revision": 1,
            "delta": delta,
        });
        if let Some(prev) = prev_sequence {
            payload["prev_stream_sequence"] = json!(prev);
        }
        spark_workspace::live::conversation_event_envelope(conversation, project_path, payload)
    }

    /// SegmentDelta frames accumulate in place on the hub and synthesize a
    /// single SegmentText frame for late-join replay, ignoring duplicates and
    /// gapped frames.
    #[test]
    fn segment_delta_frames_accumulate_and_synthesize_segment_text_for_late_join() {
        let (_temp, hub) = hub();
        let chat = query(spark_workspace::live::RawLiveQuery {
            conversation_id: Some("chat".to_string()),
            conversation_project_path: Some("/p".to_string()),
            ..Default::default()
        });
        // Orphan delta without baseline is ignored.
        hub.publish(segment_delta_frame(
            "chat",
            "/p",
            ("t", "a"),
            2,
            Some(1),
            "orphan",
        ));
        assert!(hub.segment_frame_envelopes(&chat).is_empty());

        hub.publish(segment_delta_frame(
            "chat",
            "/p",
            ("t", "a"),
            1,
            None,
            "Hel",
        ));
        hub.publish(segment_delta_frame(
            "chat",
            "/p",
            ("t", "a"),
            2,
            Some(1),
            "lo",
        ));
        // Duplicate and gapped deltas do not corrupt accumulated text.
        hub.publish(segment_delta_frame(
            "chat",
            "/p",
            ("t", "a"),
            2,
            Some(1),
            "lo",
        ));
        hub.publish(segment_delta_frame(
            "chat",
            "/p",
            ("t", "a"),
            4,
            Some(3),
            "gap",
        ));
        hub.publish(segment_delta_frame(
            "chat",
            "/p",
            ("t", "a"),
            3,
            Some(2),
            "!",
        ));

        let replayed = hub.segment_frame_envelopes(&chat);
        assert_eq!(replayed.len(), 1);
        assert_eq!(replayed[0].payload["delta_kind"], "segment_text");
        assert_eq!(replayed[0].payload["segment_id"], "a");
        assert_eq!(replayed[0].payload["text"], "Hello!");
        assert_eq!(replayed[0].payload["stream_sequence"], 3);

        hub.notify_commit(&notice(&[("chat", "t", "a")], &[]));
        assert!(hub.segment_frame_envelopes(&chat).is_empty());
    }

    /// Publishing an envelope pre-serializes JSON once and shares the same
    /// `Arc<str>` payload across every matching subscriber.
    #[test]
    fn publish_pre_serializes_once_and_shares_arc_json_across_subscribers() {
        let (_temp, hub) = hub();
        let sub_a = hub.subscribe();
        let sub_b = hub.subscribe();

        let env = segment_delta_frame("chat", "/p", ("t", "a"), 1, None, "hello");
        hub.publish(env.clone());

        let frame_a = match sub_a.try_recv() {
            Some(Received::Frame(frame)) => frame,
            other => panic!("expected frame for sub_a, got {other:?}"),
        };
        let frame_b = match sub_b.try_recv() {
            Some(Received::Frame(frame)) => frame,
            other => panic!("expected frame for sub_b, got {other:?}"),
        };
        assert!(Arc::ptr_eq(&frame_a.json, &frame_b.json));
        assert!(Arc::ptr_eq(&frame_a.event_type, &frame_b.event_type));
        let parsed: LiveEnvelope = serde_json::from_str(&frame_a.json).unwrap();
        assert_eq!(parsed, env);
    }
}
