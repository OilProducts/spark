//! Run-event publication: turns run journal progress into live envelopes,
//! coalescing observer notifications and handing terminal runs to triggers
//! and conversation inboxes.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use serde_json::Value;
use spark_common::settings::SparkSettings;
use spark_workspace::live::{
    full_run_usage_accumulator, run_live_publication, run_upsert_envelope_with_usage,
    trigger_upsert_envelope,
};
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

/// Publishes orchestration envelopes and independently owned execution
/// transcript upserts. Returns the run journal's newest local sequence.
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
    live_hub.publish_execution_transcripts(settings, run_id);
    for envelope in spark_workspace::live::node_thinking_envelopes(settings, run_id) {
        live_hub.publish(envelope);
    }
    // ponytail: re-projects every execution's usage per publish; accumulate
    // incrementally per execution cursor if long runs make this slow.
    let breakdown = full_run_usage_accumulator(settings, run_id)
        .ok()
        .and_then(|usage| usage.breakdown());
    if let Ok(Some(envelope)) = run_upsert_envelope_with_usage(settings, run_id, breakdown.as_ref())
    {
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
    if spark_workspace::live::run_is_terminal(settings, run_id) {
        live_hub.forget_run_thinking(run_id);
    }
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
            providers: Default::default(),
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

    fn append_execution_usage(paths: &attractor_runtime::RunRootPaths, event: RawRuntimeEvent) {
        let root = paths.logs_dir().join("work/executions/1-0");
        fs::create_dir_all(&root).expect("execution root");
        fs::write(root.join("status.json"), r#"{"outcome":"running"}"#).expect("status");
        let event_type = event.payload["adapter_event_type"].clone();
        let mut payload = event.payload["payload"].clone();
        payload["node_id"] = event.payload["node_id"].clone();
        spark_storage::ActivityRepository::new(root)
            .append_event(json!({"event_type": event_type, "payload": payload}), "now")
            .expect("execution usage");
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
        let history = fs::read(paths.events_jsonl()).unwrap();
        // Publication errors and empty journals must not erase the previous cursor.
        for contents in [b"invalid json\n".as_slice(), b"".as_slice()] {
            fs::write(paths.events_jsonl(), contents).unwrap();
            assert!(run_live_publication(&settings, "failed-live", None)
                .ok()
                .flatten()
                .and_then(|publication| publication.latest_sequence)
                .is_none());
            sender.send("failed-live".into()).unwrap();
            assert_eq!(batch(&receiver).await, 0);
            fs::write(paths.events_jsonl(), &history).unwrap();
            sender.send("failed-live".into()).unwrap();
            assert_eq!(
                batch(&receiver).await,
                0,
                "publication failure must preserve cursor"
            );
        }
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

        append_execution_usage(
            &paths,
            event("live-usage", "work", "codex_app_server_session_event", 10),
        );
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
        append_execution_usage(
            &paths,
            event("live-usage", "work", "codex_app_server_session_event", 20),
        );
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
}
