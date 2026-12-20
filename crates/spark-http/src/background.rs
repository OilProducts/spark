use std::sync::Arc;

use spark_common::settings::SparkSettings;
use spark_workspace::{triggers::BoardPoll, WorkspaceTriggerService};
use tokio::task::JoinHandle;
use tokio::time::{self, Duration};
use tokio_util::sync::CancellationToken;

use crate::live_hub::WorkspaceLiveHub;

pub(crate) struct TriggerSourceLoop {
    cancellation: CancellationToken,
    handle: JoinHandle<()>,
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
        let handle = handle.spawn(async move {
            tokio::join!(
                run_board_loop(
                    settings.clone(),
                    live_hub.clone(),
                    task_cancellation.clone()
                ),
                run_trigger_source_loop(settings, live_hub, task_cancellation)
            );
        });
        Some(Arc::new(Self {
            cancellation,
            handle,
        }))
    }
}

impl Drop for TriggerSourceLoop {
    fn drop(&mut self) {
        self.cancellation.cancel();
        self.handle.abort();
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

// Separate from schedule and HTTP poll ticks. Never retain the conversation
// store (and its server lock) while waiting on a remote host.
async fn run_board_loop(
    settings: Arc<SparkSettings>,
    hub: Arc<WorkspaceLiveHub>,
    cancellation: CancellationToken,
) {
    loop {
        tokio::select! {
            _ = cancellation.cancelled() => return,
            _ = time::sleep(Duration::from_secs(15)) => {}
        }
        let settings = settings.clone();
        let hub = hub.clone();
        let cancellation = cancellation.clone();
        let task = tokio::task::spawn_blocking(move || -> spark_workspace::WorkspaceResult<()> {
            for poll in BoardPoll::pending(&settings)? {
                if cancellation.is_cancelled() {
                    break;
                }
                let page = poll.fetch(&settings);
                if cancellation.is_cancelled() {
                    break;
                }
                let Some(store) = hub.conversation_store() else {
                    break;
                };
                let service = WorkspaceTriggerService::new((*settings).clone(), store);
                match service.finish_board_poll(poll, page) {
                    Ok(outcomes) => publish_trigger_upserts(&hub, outcomes),
                    Err(error) => eprintln!("Board follow delivery failed: {error}"),
                }
            }
            Ok(())
        });
        match task.await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => eprintln!("Board follow failed: {error}"),
            Err(error) => eprintln!("Board follow task failed: {error}"),
        }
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

pub(crate) fn publish_trigger_upserts(
    live_hub: &WorkspaceLiveHub,
    outcomes: Vec<spark_workspace::TriggerActivationOutcome>,
) {
    for outcome in outcomes {
        if let Ok(value) = serde_json::to_value(&outcome.trigger) {
            live_hub.publish(spark_workspace::live::trigger_upsert_envelope(&value));
        }
    }
}
