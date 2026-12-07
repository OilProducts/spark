//! Non-reentrant async side effects triggered by run commits: terminal flow
//! trigger dispatch and owning-conversation inbox delivery, plus trigger
//! upsert publication.

use std::collections::BTreeSet;
use std::sync::Arc;

use spark_common::settings::SparkSettings;
use spark_workspace::live::trigger_upsert_envelope;
use spark_workspace::WorkspaceTriggerService;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::live_hub::WorkspaceLiveHub;

pub(crate) struct RunSideEffectBatch {
    pub(crate) terminal_run_ids: Vec<String>,
    pub(crate) inbox_run_ids: Vec<String>,
}

/// Consumes `(terminal_run_ids, inbox_run_ids)` forwarded from
/// `StateDatabase`'s `CommitListener` outside the database mutex.
///
/// Holds `Arc<WorkspaceLiveHub>` (`Weak<ConversationStore>`) rather than a
/// strong `Arc<ConversationStore>`, so it never creates a reference cycle
/// that would keep `server.lock` open after the app drops.
pub(crate) struct RunSideEffectTask {
    cancellation: CancellationToken,
    handle: JoinHandle<()>,
}

impl RunSideEffectTask {
    /// Spawns the async side-effect consumer and returns its channel sender.
    /// Without a tokio runtime (pure-sync callers) returns `None`.
    pub(crate) fn spawn(
        settings: Arc<SparkSettings>,
        live_hub: Arc<WorkspaceLiveHub>,
    ) -> Option<(mpsc::UnboundedSender<RunSideEffectBatch>, Arc<Self>)> {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return None;
        };
        let (sender, receiver) = mpsc::unbounded_channel();
        let cancellation = CancellationToken::new();
        let task_cancellation = cancellation.clone();
        let handle = handle.spawn(run_side_effect_loop(
            settings,
            live_hub,
            receiver,
            task_cancellation,
        ));
        Some((
            sender,
            Arc::new(Self {
                cancellation,
                handle,
            }),
        ))
    }
}

impl Drop for RunSideEffectTask {
    fn drop(&mut self) {
        self.cancellation.cancel();
        self.handle.abort();
    }
}

async fn run_side_effect_loop(
    settings: Arc<SparkSettings>,
    live_hub: Arc<WorkspaceLiveHub>,
    mut receiver: mpsc::UnboundedReceiver<RunSideEffectBatch>,
    cancellation: CancellationToken,
) {
    loop {
        let first = tokio::select! {
            _ = cancellation.cancelled() => return,
            received = receiver.recv() => received,
        };
        let Some(first) = first else {
            return;
        };
        let mut terminal_run_ids = BTreeSet::new();
        let mut inbox_run_ids = BTreeSet::new();
        terminal_run_ids.extend(first.terminal_run_ids);
        inbox_run_ids.extend(first.inbox_run_ids);
        while let Ok(more) = receiver.try_recv() {
            terminal_run_ids.extend(more.terminal_run_ids);
            inbox_run_ids.extend(more.inbox_run_ids);
        }
        let Some(store) = live_hub.conversation_store() else {
            return;
        };
        let settings = settings.clone();
        let live_hub = live_hub.clone();
        let _ = tokio::task::spawn_blocking(move || {
            for run_id in terminal_run_ids {
                let service = WorkspaceTriggerService::new((*settings).clone(), store.clone());
                if let Ok(outcomes) = service.emit_terminal_flow_event_for_run(&run_id) {
                    publish_trigger_upserts(&live_hub, outcomes);
                }
            }
            for root_run_id in inbox_run_ids {
                let _ = spark_workspace::inbox::deliver_run_events(&settings, &store, &root_run_id);
            }
        })
        .await;
    }
}

/// Publishes `trigger.upsert` live envelopes for activated triggers. Run
/// creation and progress reach subscribers through `CommitNotice` catch-up.
pub(crate) fn publish_trigger_upserts(
    live_hub: &WorkspaceLiveHub,
    outcomes: Vec<spark_workspace::TriggerActivationOutcome>,
) {
    for outcome in outcomes {
        if let Ok(value) = serde_json::to_value(&outcome.trigger) {
            live_hub.publish(trigger_upsert_envelope(&value));
        }
    }
}
