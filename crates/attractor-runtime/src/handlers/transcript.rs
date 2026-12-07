//! Host-side driver for workflow agent-node transcripts in SQLite `run_node`
//! conversations.
//!
//! Both native nodes and containerized workers emit uniform
//! [`EXEC_TRANSCRIPT_EVENT_TYPE`] runtime events (`started`, `stream_event`,
//! `finished`). Native nodes feed them directly into a local
//! [`ExecutionTranscriptDriver`]; container workers stream them over stdout to
//! a host-side driver so the host remains the sole SQLite writer.

use std::collections::HashMap;
use std::sync::Arc;

use attractor_core::RawRuntimeEvent;
use serde_json::{json, Value};
use spark_common::events::TurnStreamEvent;
use spark_storage::conversation::{ExecutionOutcome, ExecutionState};
use spark_storage::{ConversationRepository, ConversationStore};

use super::runner::TransientEventPublisher;
use crate::store::execution_conversation_id;

/// Runtime event type carrying a workflow agent-node execution's transcript
/// lifecycle (`started`, `stream_event`, `finished`).
pub const EXEC_TRANSCRIPT_EVENT_TYPE: &str = "ExecutionTranscript";

/// Builds the `started` [`EXEC_TRANSCRIPT_EVENT_TYPE`] event for one execution.
pub fn execution_transcript_started_event(
    run_id: &str,
    node_id: &str,
    stage_index: u64,
    attempt: u64,
    prompt: &str,
    execution_settings: Value,
) -> RawRuntimeEvent {
    let mut event = RawRuntimeEvent::new(EXEC_TRANSCRIPT_EVENT_TYPE, run_id);
    event.payload = [
        ("kind".to_string(), json!("started")),
        ("node_id".to_string(), json!(node_id)),
        ("stage_index".to_string(), json!(stage_index)),
        ("attempt".to_string(), json!(attempt)),
        ("prompt".to_string(), json!(prompt)),
        ("execution_settings".to_string(), execution_settings),
    ]
    .into_iter()
    .collect();
    event
}

/// Builds a `stream_event` [`EXEC_TRANSCRIPT_EVENT_TYPE`] event carrying one
/// live [`TurnStreamEvent`].
pub fn execution_transcript_stream_event(
    run_id: &str,
    node_id: &str,
    stage_index: u64,
    attempt: u64,
    stream_event: &TurnStreamEvent,
) -> RawRuntimeEvent {
    let mut event = RawRuntimeEvent::new(EXEC_TRANSCRIPT_EVENT_TYPE, run_id);
    event.payload = [
        ("kind".to_string(), json!("stream_event")),
        ("node_id".to_string(), json!(node_id)),
        ("stage_index".to_string(), json!(stage_index)),
        ("attempt".to_string(), json!(attempt)),
        (
            "event".to_string(),
            serde_json::to_value(stream_event).unwrap_or(Value::Null),
        ),
    ]
    .into_iter()
    .collect();
    event
}

/// Builds the `finished` [`EXEC_TRANSCRIPT_EVENT_TYPE`] event carrying the
/// serialized [`ExecutionOutcome`].
pub fn execution_transcript_finished_event(
    run_id: &str,
    node_id: &str,
    stage_index: u64,
    attempt: u64,
    outcome: &ExecutionOutcome,
) -> RawRuntimeEvent {
    let mut event = RawRuntimeEvent::new(EXEC_TRANSCRIPT_EVENT_TYPE, run_id);
    event.payload = [
        ("kind".to_string(), json!("finished")),
        ("node_id".to_string(), json!(node_id)),
        ("stage_index".to_string(), json!(stage_index)),
        ("attempt".to_string(), json!(attempt)),
        (
            "outcome".to_string(),
            serde_json::to_value(outcome).unwrap_or(Value::Null),
        ),
    ]
    .into_iter()
    .collect();
    event
}

struct ActiveExecution {
    state: ExecutionState,
    /// Number of overlapping starts sharing `(node_id, stage_index, attempt)`,
    /// e.g. parallel branches executing a shared node at the same attempt key.
    active_count: usize,
}

/// Consumes [`EXEC_TRANSCRIPT_EVENT_TYPE`] events for one run and projects them
/// into SQLite `run_node` conversations via [`ExecutionState`].
pub struct ExecutionTranscriptDriver {
    repository: ConversationRepository,
    run_id: String,
    project_path: String,
    transient_event_publisher: Option<TransientEventPublisher>,
    executions: HashMap<(String, u64, u64), ActiveExecution>,
    error: Option<String>,
}

impl ExecutionTranscriptDriver {
    pub fn new(
        store: Arc<ConversationStore>,
        run_id: impl Into<String>,
        project_path: impl AsRef<str>,
        transient_event_publisher: Option<TransientEventPublisher>,
    ) -> Self {
        let repository = ConversationRepository::new(store);
        let (project_path, error) = match repository.project_paths(project_path.as_ref()) {
            Ok(paths) => (paths.project_path, None),
            Err(error) => (String::new(), Some(error.to_string())),
        };
        Self {
            repository,
            run_id: run_id.into(),
            project_path,
            transient_event_publisher,
            executions: HashMap::new(),
            error,
        }
    }

    pub(crate) fn project_path(&self) -> &str {
        &self.project_path
    }

    pub fn handle_event(&mut self, event: &RawRuntimeEvent) {
        if event.event_type != EXEC_TRANSCRIPT_EVENT_TYPE || self.error.is_some() {
            return;
        }
        let Some(node_id) = event.payload.get("node_id").and_then(Value::as_str) else {
            self.record_error("ExecutionTranscript event missing node_id");
            return;
        };
        let Some(stage_index) = event.payload.get("stage_index").and_then(Value::as_u64) else {
            self.record_error("ExecutionTranscript event missing stage_index");
            return;
        };
        let Some(attempt) = event.payload.get("attempt").and_then(Value::as_u64) else {
            self.record_error("ExecutionTranscript event missing attempt");
            return;
        };
        let key = (node_id.to_string(), stage_index, attempt);
        match event.payload.get("kind").and_then(Value::as_str) {
            Some("started") => {
                // Parallel branches sharing a node at the same `(stage_index, attempt)`
                // collide on the deterministic key; share the open execution rather
                // than failing either branch.
                if let Some(active) = self.executions.get_mut(&key) {
                    active.active_count += 1;
                    return;
                }
                let prompt = event
                    .payload
                    .get("prompt")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let execution_settings = event
                    .payload
                    .get("execution_settings")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let conversation_id =
                    execution_conversation_id(&self.run_id, node_id, stage_index, attempt);
                let revision = match self.repository.start_execution_transcript(
                    &conversation_id,
                    &self.project_path,
                    prompt,
                    execution_settings,
                ) {
                    Ok(revision) => revision,
                    Err(error) => {
                        self.record_error(error.to_string());
                        return;
                    }
                };
                let progress = self.transient_event_publisher.as_ref().map(|publisher| {
                    let publisher = Arc::clone(publisher);
                    let conversation_id = conversation_id.clone();
                    let project_path = self.project_path.clone();
                    Arc::new(move |payload: Value| {
                        publisher(&conversation_id, &project_path, payload);
                    }) as Arc<dyn Fn(Value) + Send + Sync>
                });
                let mut state = ExecutionState::new(
                    self.repository.clone(),
                    conversation_id,
                    self.project_path.clone(),
                    "response",
                    progress,
                );
                state.set_base_revision(revision);
                self.executions.insert(
                    key,
                    ActiveExecution {
                        state,
                        active_count: 1,
                    },
                );
            }
            Some("stream_event") => {
                let Some(active) = self.executions.get_mut(&key) else {
                    return;
                };
                let Some(raw) = event.payload.get("event") else {
                    self.record_error("ExecutionTranscript stream_event missing event");
                    return;
                };
                let stream_event = match serde_json::from_value::<TurnStreamEvent>(raw.clone()) {
                    Ok(stream_event) => stream_event,
                    Err(error) => {
                        self.record_error(format!(
                            "invalid ExecutionTranscript stream_event: {error}"
                        ));
                        return;
                    }
                };
                if let Err(error) = active.state.ingest(stream_event) {
                    self.record_error(error.to_string());
                }
            }
            Some("finished") => {
                let Some(active) = self.executions.get_mut(&key) else {
                    return;
                };
                if active.active_count > 1 {
                    active.active_count -= 1;
                    return;
                }
                let Some(mut active) = self.executions.remove(&key) else {
                    return;
                };
                let Some(raw) = event.payload.get("outcome") else {
                    self.record_error("ExecutionTranscript finished event missing outcome");
                    return;
                };
                let outcome = match serde_json::from_value::<ExecutionOutcome>(raw.clone()) {
                    Ok(outcome) => outcome,
                    Err(error) => {
                        self.record_error(format!(
                            "invalid ExecutionTranscript finished outcome: {error}"
                        ));
                        return;
                    }
                };
                if let Err(error) = active.state.settle(outcome) {
                    self.record_error(error.to_string());
                }
            }
            other => {
                self.record_error(format!("unknown ExecutionTranscript kind: {other:?}"));
            }
        }
    }

    /// Settles every still-open execution as failed with `message` (for worker
    /// exit, crash, or protocol errors). Drops open states even after an
    /// earlier storage error so active thinking frames are always cleared.
    pub fn fail_remaining(&mut self, message: &str) {
        let remaining = std::mem::take(&mut self.executions);
        if self.error.is_some() {
            return;
        }
        for (_, mut active) in remaining {
            if let Err(error) = active.state.settle(ExecutionOutcome::Failed {
                message: message.to_string(),
                error_code: None,
                details: None,
            }) {
                self.record_error(error.to_string());
            }
        }
    }

    /// Returns and clears the first persistence or protocol error observed by
    /// this driver.
    pub fn take_error(&mut self) -> Option<String> {
        self.error.take()
    }

    fn record_error(&mut self, message: impl Into<String>) {
        self.error.get_or_insert_with(|| message.into());
    }
}
