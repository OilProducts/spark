//! The loops an app runs beside its routes: due trigger sources and the
//! delegation follower.

use std::sync::{Arc, Mutex};

use spark_common::settings::SparkSettings;
use spark_workspace::WorkspaceTriggerService;
use tokio::task::JoinHandle;
use tokio::time::{self, Duration};
use tokio_util::sync::CancellationToken;

use crate::live_hub::WorkspaceLiveHub;
use crate::run_side_effects::publish_trigger_upserts;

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
) {
    let mut interval = time::interval(Duration::from_secs(1));
    interval.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
    // Each tick logs the trigger issues the previous tick did not report.
    let mut reported = Vec::new();
    loop {
        tokio::select! {
            _ = cancellation.cancelled() => break,
            _ = interval.tick() => {
                let Some(store) = live_hub.conversation_store() else {
                    break;
                };
                // Move `store` into the blocking task so this suspended future
                // never holds `server.lock` across `.await` after `app` drops.
                let prepare_settings = (*settings).clone();
                let Ok(Ok(tick)) = tokio::task::spawn_blocking(move || {
                    WorkspaceTriggerService::new(prepare_settings, store)
                        .prepare_due_trigger_sources()
                })
                .await
                else {
                    continue;
                };
                let mut outcomes = tick.outcomes;
                let issues = tick.issues;
                for due in tick.due_polls {
                    let Some(store) = live_hub.conversation_store() else {
                        break;
                    };
                    let payload = WorkspaceTriggerService::new((*settings).clone(), store)
                        .fetch_due_poll(&due)
                        .await;
                    let Some(store) = live_hub.conversation_store() else {
                        break;
                    };
                    let finish_settings = (*settings).clone();
                    if let Ok(Ok(poll_outcomes)) = tokio::task::spawn_blocking(move || {
                        WorkspaceTriggerService::new(finish_settings, store)
                            .finish_due_poll(due, payload)
                    })
                    .await
                    {
                        outcomes.extend(poll_outcomes);
                    }
                }
                publish_trigger_upserts(&live_hub, outcomes);
                log_trigger_issues(&issues, &reported);
                reported = issues;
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
