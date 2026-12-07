//! In-process projection of workflow agent-node transcripts onto SQLite
//! `run_node` conversations via [`ExecutionState`].

use std::sync::Arc;

use serde_json::Value;
use spark_common::events::TurnStreamEvent;
use spark_storage::conversation::{ExecutionOutcome, ExecutionState};
use spark_storage::{ConversationRepository, ConversationStore};

use super::runner::TransientEventPublisher;

/// Drives one agent-node execution's transcript directly in SQLite `run_node`
/// storage. Records the first persistence error so the node can fail cleanly
/// after settling.
pub(super) struct ExecutionTranscript {
    state: Option<ExecutionState>,
    error: Option<String>,
}

impl ExecutionTranscript {
    /// Resolves `project_path`, starts the SQLite execution transcript, and
    /// returns the active transcript along with its normalized storage path.
    pub(super) fn start(
        store: Arc<ConversationStore>,
        conversation_id: String,
        project_path: &str,
        prompt: &str,
        execution_settings: Value,
        transient_event_publisher: Option<TransientEventPublisher>,
    ) -> std::result::Result<(Self, String), String> {
        let repository = ConversationRepository::new(store);
        let project_path = repository
            .project_paths(project_path)
            .map_err(|error| error.to_string())?
            .project_path;
        let revision = repository
            .start_execution_transcript(&conversation_id, &project_path, prompt, execution_settings)
            .map_err(|error| error.to_string())?;
        let progress = transient_event_publisher.map(|publisher| {
            let conversation_id = conversation_id.clone();
            let project_path = project_path.clone();
            Arc::new(move |payload: Value| {
                publisher(&conversation_id, &project_path, payload);
            }) as Arc<dyn Fn(Value) + Send + Sync>
        });
        let mut state = ExecutionState::new(
            repository,
            conversation_id,
            project_path.clone(),
            "response",
            progress,
        );
        state.set_base_revision(revision);
        Ok((
            Self {
                state: Some(state),
                error: None,
            },
            project_path,
        ))
    }

    pub(super) fn ingest(&mut self, event: TurnStreamEvent) {
        if self.error.is_some() {
            return;
        }
        if let Some(state) = self.state.as_mut() {
            if let Err(error) = state.ingest(event) {
                self.record_error(error.to_string());
            }
        }
    }

    pub(super) fn finish(&mut self, outcome: ExecutionOutcome) {
        let Some(mut state) = self.state.take() else {
            return;
        };
        if self.error.is_some() {
            return;
        }
        if let Err(error) = state.settle(outcome) {
            self.record_error(error.to_string());
        }
    }

    pub(super) fn take_error(&mut self) -> Option<String> {
        self.error.take()
    }

    fn record_error(&mut self, message: impl Into<String>) {
        self.error.get_or_insert_with(|| message.into());
    }
}
