//! Run-event publication: turns run journal progress into live envelopes,
//! coalescing observer notifications and handing terminal runs to triggers
//! and conversation inboxes.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use serde_json::Value;
use spark_common::settings::SparkSettings;
use spark_workspace::live::{run_live_publication, run_upsert_envelope, trigger_upsert_envelope};
use spark_workspace::WorkspaceTriggerService;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::{self, Duration};
use tokio_util::sync::CancellationToken;

use crate::live_hub::WorkspaceLiveHub;
use crate::state::RunEventObserverHandle;

pub(crate) struct RunEventPublisher {
    cancellation: CancellationToken,
    handle: JoinHandle<()>,
}

impl RunEventPublisher {
    /// Spawns the coalescing publisher and returns the observer that feeds
    /// it. Without a tokio runtime (pure-sync callers) both are inert.
    pub(crate) fn spawn(
        settings: Arc<SparkSettings>,
        live_hub: Arc<WorkspaceLiveHub>,
    ) -> (RunEventObserverHandle, Option<Arc<Self>>) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return (RunEventObserverHandle(None), None);
        };
        let (sender, receiver) = mpsc::unbounded_channel::<String>();
        let observer: attractor_api::RunEventObserver = Arc::new(move |run_id: &str| {
            let _ = sender.send(run_id.to_string());
        });
        let cancellation = CancellationToken::new();
        let task_cancellation = cancellation.clone();
        let handle = handle.spawn(run_event_publisher_loop(
            settings,
            live_hub,
            receiver,
            task_cancellation,
            observer.clone(),
        ));
        (
            RunEventObserverHandle(Some(observer)),
            Some(Arc::new(Self {
                cancellation,
                handle,
            })),
        )
    }
}

impl Drop for RunEventPublisher {
    fn drop(&mut self) {
        self.cancellation.cancel();
        self.handle.abort();
    }
}

/// Drains run-event notifications, coalescing bursts per run (~120ms) before
/// publishing journal deltas, run.upserts, and terminal trigger events
/// through publish_live_run_after.
async fn run_event_publisher_loop(
    settings: Arc<SparkSettings>,
    live_hub: Arc<WorkspaceLiveHub>,
    mut receiver: mpsc::UnboundedReceiver<String>,
    cancellation: CancellationToken,
    run_event_observer: attractor_api::RunEventObserver,
) {
    let mut last_published_sequence: HashMap<String, u64> = HashMap::new();
    loop {
        let first = tokio::select! {
            _ = cancellation.cancelled() => return,
            received = receiver.recv() => received,
        };
        let Some(first) = first else {
            return;
        };
        let mut pending: BTreeSet<String> = BTreeSet::new();
        pending.insert(first);
        // Coalesce the burst: chatty executors notify per journal append.
        tokio::select! {
            _ = cancellation.cancelled() => return,
            _ = time::sleep(Duration::from_millis(120)) => {}
        }
        while let Ok(run_id) = receiver.try_recv() {
            pending.insert(run_id);
        }
        for run_id in pending {
            let before_sequence = last_published_sequence.get(&run_id).copied();
            let publish_settings = settings.clone();
            let publish_hub = live_hub.clone();
            let publish_run_id = run_id.clone();
            let publish_observer = run_event_observer.clone();
            let published_through = tokio::task::spawn_blocking(move || {
                publish_live_run_after_with_observer(
                    &publish_settings,
                    &publish_hub,
                    &publish_run_id,
                    before_sequence,
                    Some(publish_observer),
                )
            })
            .await
            .ok()
            .flatten();
            // ponytail: retain one cursor per observed run until publisher shutdown.
            if let Some(sequence) = published_through {
                last_published_sequence.insert(run_id, sequence);
            }
        }
    }
}

/// Publishes orchestration envelopes for a run. Returns the run journal's
/// newest local sequence.
pub(crate) fn publish_live_run_after(
    settings: &SparkSettings,
    live_hub: &WorkspaceLiveHub,
    run_id: &str,
    before_sequence: Option<u64>,
) -> Option<u64> {
    publish_live_run_after_with_observer(settings, live_hub, run_id, before_sequence, None)
}

fn publish_live_run_after_with_observer(
    settings: &SparkSettings,
    live_hub: &WorkspaceLiveHub,
    run_id: &str,
    before_sequence: Option<u64>,
    run_event_observer: Option<attractor_api::RunEventObserver>,
) -> Option<u64> {
    let publication = run_live_publication(settings, run_id, before_sequence)
        .ok()
        .flatten();
    let (new_run_envelopes, latest_sequence) = match publication {
        Some(publication) => (publication.envelopes, publication.latest_sequence),
        None => (Vec::new(), None),
    };
    for envelope in &new_run_envelopes {
        live_hub.publish(envelope.clone());
    }
    if let Ok(Some(envelope)) = run_upsert_envelope(settings, run_id) {
        live_hub.publish(envelope);
    }
    // Best-effort: workflow log projection must never fail the publish path.
    if let Ok(entries) =
        spark_workspace::project_run_milestones(settings, run_id, &new_run_envelopes)
    {
        for entry in &entries {
            live_hub.publish(spark_workspace::workflow_log_envelope(entry));
        }
    }
    publish_terminal_run_trigger_events(settings, live_hub, run_id, run_event_observer);
    latest_sequence
}

fn publish_terminal_run_trigger_events(
    settings: &SparkSettings,
    live_hub: &WorkspaceLiveHub,
    run_id: &str,
    run_event_observer: Option<attractor_api::RunEventObserver>,
) {
    let Some(store) = live_hub.conversation_store() else {
        return;
    };
    let mut service = WorkspaceTriggerService::new(settings.clone(), store.clone());
    if let Some(observer) = run_event_observer.clone() {
        service = service.with_run_event_observer(observer);
    }
    if let Ok(outcomes) = service.emit_terminal_flow_event_for_run(run_id) {
        publish_trigger_activation_outcomes(settings, live_hub, outcomes);
    }
    // Inbox delivery rides the observed publish path only, so every run a
    // conversation launches is itself observed and reports back.
    if run_event_observer.is_some() {
        let _ = spark_workspace::inbox::deliver_run_events(settings, &store, run_id);
    }
}

pub(crate) fn publish_trigger_activation_outcomes(
    settings: &SparkSettings,
    live_hub: &WorkspaceLiveHub,
    outcomes: Vec<spark_workspace::TriggerActivationOutcome>,
) {
    let mut run_ids = BTreeSet::new();
    for outcome in outcomes {
        if let Ok(value) = serde_json::to_value(&outcome.trigger) {
            live_hub.publish(trigger_upsert_envelope(&value));
        }
        if let Some(run_id) = outcome.run_id {
            run_ids.insert(run_id);
        }
    }
    for run_id in run_ids {
        publish_live_run_after(settings, live_hub, &run_id, None);
    }
}

pub(crate) fn collect_run_ids_from_value(value: &Value, run_ids: &mut BTreeSet<String>) {
    match value {
        Value::Object(object) => {
            for (key, value) in object {
                if matches!(
                    key.as_str(),
                    "run_id" | "pipeline_id" | "source_run_id" | "result_run_id" | "target_run_id"
                ) {
                    if let Some(run_id) = value.as_str().filter(|value| !value.trim().is_empty()) {
                        run_ids.insert(run_id.to_string());
                    }
                }
                collect_run_ids_from_value(value, run_ids);
            }
        }
        Value::Array(values) => {
            for value in values {
                collect_run_ids_from_value(value, run_ids);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod incremental_usage_tests {
    use super::*;
    use attractor_core::{RawRuntimeEvent, RunRecord};
    use attractor_runtime::{CreateRunRequest, RunStore};
    use serde_json::json;
    use spark_workspace::live::latest_run_sequence;
    use std::fs;

    use crate::live_hub::{LiveSubscriber, Received};

    fn test_settings(root: &std::path::Path) -> SparkSettings {
        let data = root.join("data");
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

    fn event(run_id: &str, node: &str, event_type: &str, total: u64) -> RawRuntimeEvent {
        let mut event = RawRuntimeEvent::new("CodergenAdapter", run_id);
        event.payload = serde_json::from_value(json!({
            "node_id": node,
            "adapter_event_type": event_type,
            "payload": {"model": "gpt-5", "token_usage": {"input_tokens": total - 1, "output_tokens": 1}}
        })).expect("payload");
        event
    }

    fn upsert(receiver: &LiveSubscriber) -> Value {
        loop {
            if let Some(Received::Envelope(envelope)) = receiver.try_recv() {
                if envelope.event_type == "run.upsert" {
                    return envelope.payload["run"].clone();
                }
            } else {
                panic!("published envelope");
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn failed_run_notifications_do_not_replay_history() {
        let temp = tempfile::tempdir().unwrap();
        let settings = Arc::new(test_settings(temp.path()));
        let store = RunStore::for_settings(&settings);
        let mut record = RunRecord::new("failed-live", temp.path().to_string_lossy().into_owned());
        record.status = "failed".into();
        let paths = store
            .create_run(CreateRunRequest {
                record,
                ..Default::default()
            })
            .unwrap();
        for _ in 0..300 {
            store
                .append_event(&paths, RawRuntimeEvent::new("Log", "failed-live"))
                .unwrap();
        }
        let hub = Arc::new(WorkspaceLiveHub::new(
            &spark_storage::ConversationStore::open(&settings.data_dir).unwrap(),
        ));
        let receiver = hub.subscribe();
        let (sender, notifications) = mpsc::unbounded_channel();
        let cancellation = CancellationToken::new();
        let task = tokio::spawn(run_event_publisher_loop(
            settings.clone(),
            hub,
            notifications,
            cancellation.clone(),
            Arc::new(|_| {}),
        ));
        // Count dropped queue entries too: the initial history exceeds the live queue.
        async fn batch(receiver: &LiveSubscriber) -> u64 {
            let mut count = 0;
            loop {
                match time::timeout(Duration::from_secs(5), receiver.recv())
                    .await
                    .unwrap()
                {
                    Received::Envelope(envelope) if envelope.event_type == "run.upsert" => {
                        return count
                    }
                    Received::Envelope(envelope) if envelope.event_type == "run.journal_entry" => {
                        count += 1
                    }
                    Received::Lagged(n) => count += n,
                    _ => {}
                }
            }
        }
        sender.send("failed-live".into()).unwrap();
        assert_eq!(
            batch(&receiver).await,
            latest_run_sequence(&settings, "failed-live")
                .unwrap()
                .unwrap()
        );
        for _ in 0..3 {
            sender.send("failed-live".into()).unwrap();
            assert_eq!(
                batch(&receiver).await,
                0,
                "terminal publication must retain publication progress"
            );
        }
        // Empty journals must not erase the previous publication cursor.
        let conn = rusqlite::Connection::open(
            settings
                .data_dir
                .join(spark_storage::conversation::STATE_DATABASE_FILE_NAME),
        )
        .unwrap();
        let saved_rows: Vec<(i64, String, String, String)> = conn
            .prepare(
                "SELECT seq, event_type, emitted_at, payload FROM run_events \
                 WHERE run_id = 'failed-live' ORDER BY seq ASC",
            )
            .unwrap()
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        conn.execute("DELETE FROM run_events WHERE run_id = 'failed-live'", [])
            .unwrap();
        assert!(run_live_publication(&settings, "failed-live", None)
            .ok()
            .flatten()
            .and_then(|publication| publication.latest_sequence)
            .is_none());
        sender.send("failed-live".into()).unwrap();
        assert_eq!(batch(&receiver).await, 0);
        for (seq, event_type, emitted_at, payload) in saved_rows {
            conn.execute(
                "INSERT INTO run_events (run_id, seq, event_type, emitted_at, payload) \
                 VALUES ('failed-live', ?1, ?2, ?3, ?4)",
                rusqlite::params![seq, event_type, emitted_at, payload],
            )
            .unwrap();
        }
        drop(conn);
        sender.send("failed-live".into()).unwrap();
        assert_eq!(
            batch(&receiver).await,
            0,
            "publication failure must preserve cursor"
        );
        store
            .append_event(&paths, RawRuntimeEvent::new("Log", "failed-live"))
            .unwrap();
        sender.send("failed-live".into()).unwrap();
        assert_eq!(batch(&receiver).await, 1);
        sender.send("failed-live".into()).unwrap();
        assert_eq!(batch(&receiver).await, 0);
        cancellation.cancel();
        task.await.unwrap();
    }

    #[test]
    fn real_publisher_overlays_full_usage_projection_without_writing_run_record() {
        let temp = tempfile::tempdir().expect("tempdir");
        let settings = test_settings(temp.path());
        let project = temp.path().join("project");
        fs::create_dir_all(&project).expect("project");
        let store = RunStore::for_settings(&settings);
        let mut record = RunRecord::new("live-usage", project.to_string_lossy().into_owned());
        record.model = "gpt-5".into();
        record.status = "running".into();
        let paths = store
            .create_run(CreateRunRequest {
                record,
                ..Default::default()
            })
            .expect("run");
        let hub = WorkspaceLiveHub::new(
            &spark_storage::ConversationStore::open(&settings.data_dir).unwrap(),
        );
        let receiver = hub.subscribe();

        store
            .append_event(
                &paths,
                event("live-usage", "work", "codex_app_server_session_event", 10),
            )
            .expect("usage event");
        let cursor = publish_live_run_after(&settings, &hub, "live-usage", None);
        let first = upsert(&receiver);
        assert_eq!(first["token_usage"], 10);
        assert_eq!(
            first["token_usage_breakdown"]["by_model"]["gpt-5"]["total_tokens"],
            10
        );
        assert_eq!(first["estimated_model_cost"]["status"], "estimated");
        assert_eq!(
            store.read_run_record(&paths).unwrap().unwrap().token_usage,
            None,
            "live overlay must not write run.json"
        );

        // Re-publishing the same cursor counts no usage twice.
        publish_live_run_after(&settings, &hub, "live-usage", cursor);
        assert_eq!(upsert(&receiver)["token_usage"], 10);
        store
            .append_event(
                &paths,
                event("live-usage", "work", "codex_app_server_session_event", 20),
            )
            .expect("usage event");
        let cursor = publish_live_run_after(&settings, &hub, "live-usage", cursor);
        assert_eq!(upsert(&receiver)["token_usage"], 20);

        // A mid-journal cursor (reconnect/restart) sees the same full projection.
        publish_live_run_after(&settings, &hub, "live-usage", Some(1));
        assert_eq!(upsert(&receiver)["token_usage"], 20);

        store
            .update_run_record("live-usage", |record| {
                record.status = "completed".into();
                record.token_usage = Some(20);
            })
            .expect("terminal");
        publish_live_run_after(&settings, &hub, "live-usage", cursor);
        assert_eq!(
            store.read_run_record(&paths).unwrap().unwrap().token_usage,
            Some(20)
        );
    }

    #[test]
    fn real_publisher_preserves_parent_rollup_usage_live_and_stopped_without_scanning_stopped_events(
    ) {
        let temp = tempfile::tempdir().expect("tempdir");
        let settings = test_settings(temp.path());
        let project = temp.path().join("project");
        fs::create_dir_all(&project).expect("project");
        let store = RunStore::for_settings(&settings);

        let mut parent = RunRecord::new("parent-live", project.to_string_lossy().into_owned());
        parent.model = "gpt-5".into();
        parent.status = "running".into();
        let parent_paths = store
            .create_run(CreateRunRequest {
                record: parent,
                ..Default::default()
            })
            .expect("parent run");

        let mut child = RunRecord::new("child-live", project.to_string_lossy().into_owned());
        child.model = "gpt-5.4".into();
        child.status = "running".into();
        child.parent_run_id = Some("parent-live".into());
        child.parent_node_id = Some("delegate".into());
        child.root_run_id = Some("parent-live".into());
        child.child_invocation_index = Some(1);
        let child_paths = store
            .create_run(CreateRunRequest {
                record: child,
                ..Default::default()
            })
            .expect("child run");

        let hub = WorkspaceLiveHub::new(
            &spark_storage::ConversationStore::open(&settings.data_dir).unwrap(),
        );
        let receiver = hub.subscribe();

        // Both parent and child emit CodergenAdapter events (omitting model on payload so
        // each run uses its own fallback_model).
        let mut parent_event = RawRuntimeEvent::new("CodergenAdapter", "parent-live");
        parent_event.payload = serde_json::from_value(json!({
            "node_id": "plan",
            "adapter_event_type": "codex_app_server_request_completed",
            "payload": {"token_usage": {"input_tokens": 80, "output_tokens": 20}}
        }))
        .expect("parent payload");
        store
            .append_event(&parent_paths, parent_event)
            .expect("parent usage");

        let mut child_event = RawRuntimeEvent::new("CodergenAdapter", "child-live");
        child_event.payload = serde_json::from_value(json!({
            "node_id": "plan",
            "adapter_event_type": "codex_app_server_session_event",
            "payload": {"token_usage": {"input_tokens": 200, "output_tokens": 50}}
        }))
        .expect("child payload");
        store
            .append_event(&child_paths, child_event)
            .expect("child usage");

        // Active tree: publish_live_run_after on parent must emit rolled-up parent + child usage
        // (100 + 250 = 350), not parent-only (100), without mutating parent's record_json.
        let cursor = publish_live_run_after(&settings, &hub, "parent-live", None);
        let active_upsert = upsert(&receiver);
        assert_eq!(active_upsert["run_id"], "parent-live");
        assert_eq!(active_upsert["token_usage"], 350);
        assert_eq!(
            active_upsert["token_usage_breakdown"]["by_model"]["gpt-5"]["total_tokens"],
            100
        );
        assert_eq!(
            active_upsert["token_usage_breakdown"]["by_model"]["gpt-5.4"]["total_tokens"],
            250
        );
        assert_eq!(
            store
                .read_run_record(&parent_paths)
                .unwrap()
                .unwrap()
                .token_usage,
            None,
            "live overlay must not mutate parent record_json"
        );

        // Stop child and parent (parent's record_json stores only its own 100 tokens while
        // subtree_usage_json persists rolled-up 350 tokens).
        store
            .update_run_record("child-live", |record| {
                record.status = "completed".into();
                record.token_usage = Some(250);
            })
            .expect("complete child");
        store
            .update_run_record("parent-live", |record| {
                record.status = "completed".into();
                record.token_usage = Some(100);
            })
            .expect("complete parent");

        // Wipe run_events to prove stopped run.upsert serves persisted subtree_usage_json
        // with zero run_events scans (and does not clobber with parent-only usage).
        let conn = rusqlite::Connection::open(
            settings
                .data_dir
                .join(spark_storage::conversation::STATE_DATABASE_FILE_NAME),
        )
        .expect("open sqlite");
        conn.execute("DELETE FROM run_events", [])
            .expect("wipe run_events");
        drop(conn);

        publish_live_run_after(&settings, &hub, "parent-live", cursor);
        let stopped_upsert = upsert(&receiver);
        assert_eq!(stopped_upsert["run_id"], "parent-live");
        assert_eq!(stopped_upsert["token_usage"], 350);
        assert_eq!(
            stopped_upsert["token_usage_breakdown"]["by_model"]["gpt-5"]["total_tokens"],
            100
        );
        assert_eq!(
            stopped_upsert["token_usage_breakdown"]["by_model"]["gpt-5.4"]["total_tokens"],
            250
        );
        assert_eq!(
            store
                .read_run_record(&parent_paths)
                .unwrap()
                .unwrap()
                .token_usage,
            Some(100),
            "parent record_json must keep only parent own usage"
        );
    }
}
