//! The loops an app runs beside its routes: due trigger sources and the
//! delegation follower.

use std::sync::{Arc, Mutex};

use spark_common::settings::SparkSettings;
use spark_workspace::WorkspaceTriggerService;
use tokio::task::JoinHandle;
use tokio::time::{self, Duration};
use tokio_util::sync::CancellationToken;

use crate::live_hub::WorkspaceLiveHub;
use crate::run_events::publish_trigger_activation_outcomes;
use crate::state::RunEventObserverHandle;

/// The trigger source loop and, beside it, the delegation follower.
pub(crate) struct TriggerSourceLoop {
    cancellation: CancellationToken,
    handle: JoinHandle<()>,
    follower: JoinHandle<()>,
}

impl TriggerSourceLoop {
    pub(crate) fn spawn(
        settings: Arc<SparkSettings>,
        live_hub: Arc<WorkspaceLiveHub>,
        run_event_observer: RunEventObserverHandle,
    ) -> Option<Arc<Self>> {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return None;
        };
        let cancellation = CancellationToken::new();
        let task_cancellation = cancellation.clone();
        let follower = handle.spawn(run_delegation_follower(
            settings.clone(),
            live_hub.clone(),
            cancellation.clone(),
        ));
        let handle = handle.spawn(run_trigger_source_loop(
            settings,
            live_hub,
            task_cancellation,
            run_event_observer,
        ));
        Some(Arc::new(Self {
            cancellation,
            handle,
            follower,
        }))
    }
}

impl Drop for TriggerSourceLoop {
    fn drop(&mut self) {
        self.cancellation.cancel();
        self.handle.abort();
        self.follower.abort();
    }
}

pub(crate) fn log_trigger_issues(
    issues: &[spark_storage::TriggerIssue],
    reported: &[spark_storage::TriggerIssue],
) {
    for issue in issues.iter().filter(|issue| !reported.contains(issue)) {
        eprintln!(
            "Trigger {} in {} cannot run: {}",
            issue.trigger_id.as_deref().unwrap_or("definitions"),
            issue.project_path,
            issue.error
        );
    }
}

async fn run_trigger_source_loop(
    settings: Arc<SparkSettings>,
    live_hub: Arc<WorkspaceLiveHub>,
    cancellation: CancellationToken,
    run_event_observer: RunEventObserverHandle,
) {
    let mut interval = time::interval(Duration::from_secs(1));
    // Each tick logs the trigger issues the previous tick did not report.
    let mut reported = Vec::new();
    loop {
        tokio::select! {
            _ = cancellation.cancelled() => break,
            _ = interval.tick() => {
                let Some(store) = live_hub.conversation_store() else {
                    break;
                };
                let mut service = WorkspaceTriggerService::new((*settings).clone(), store);
                if let Some(observer) = &run_event_observer.0 {
                    service = service.with_run_event_observer(observer.clone());
                }
                if let Ok((outcomes, issues)) = service.process_due_trigger_sources().await {
                    publish_trigger_activation_outcomes(&settings, &live_hub, outcomes);
                    log_trigger_issues(&issues, &reported);
                    reported = issues;
                }
            }
        }
    }
}

/// Follows this environment's open delegations every few seconds.
async fn run_delegation_follower(
    settings: Arc<SparkSettings>,
    live_hub: Arc<WorkspaceLiveHub>,
    cancellation: CancellationToken,
) {
    let mut interval = time::interval(spark_workspace::delegations::FOLLOW_INTERVAL);
    interval.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
    let follower = Arc::new(Mutex::new(spark_workspace::delegations::Follower::default()));
    loop {
        tokio::select! {
            _ = cancellation.cancelled() => break,
            _ = interval.tick() => {
                let Some(store) = live_hub.conversation_store() else {
                    break;
                };
                let (settings, follower) = (settings.clone(), follower.clone());
                let _ = tokio::task::spawn_blocking(move || {
                    follower
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner())
                        .tick(&settings, &store);
                })
                .await;
            }
        }
    }
}
