//! Shared live execution projector for workspace turns and workflow agent-node
//! executions.
//!
//! Growing text (assistant, reasoning, plan, streamed tool output) is held in
//! memory by item segment while its segment is open and published as transient
//! stream deltas; every other event commits immediately, and held text flushes
//! into SQLite whenever its segment closes or the execution settles. Active
//! thinking state is tracked here and cleared on settle and on `Drop`.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::Value;
use spark_common::events::{TurnStreamEvent, TurnStreamEventKind};
use spark_common::segments::append_bounded_tool_output;

use crate::error::Result;
use crate::ConversationRepository;

use super::commit::ConversationCommit;
use super::operations::{growth_item_segment_id, EventOutcome, ExecutionOutcome, Settlement};
use super::transient::{TransientStreamBody, TransientStreamEvent};

/// Open segment state held in memory while a segment grows.
struct HeldSegment {
    segment_id: String,
    text: String,
    last_stream_sequence: Option<u64>,
}

/// One running execution's growing text, held in memory by the item segment
/// its growth events name. Everything else an event changes commits at once;
/// held text is stored when its segment ends, on every end path.
pub struct ExecutionState {
    repository: ConversationRepository,
    conversation_id: String,
    project_path: String,
    assistant_turn_id: String,
    held: BTreeMap<String, HeldSegment>,
    /// Monotonic sequence for the transient frames this execution publishes.
    stream_sequence: u64,
    /// Latest committed revision the frames build on.
    base_revision: i64,
    /// Estimated tokens of an active thinking frame that has not ended yet.
    open_thinking: Option<Option<u64>>,
    progress: Option<Arc<dyn Fn(Value) + Send + Sync>>,
}

impl ExecutionState {
    pub fn new(
        repository: ConversationRepository,
        conversation_id: impl Into<String>,
        project_path: impl Into<String>,
        assistant_turn_id: impl Into<String>,
        progress: Option<Arc<dyn Fn(Value) + Send + Sync>>,
    ) -> Self {
        Self {
            repository,
            conversation_id: conversation_id.into(),
            project_path: project_path.into(),
            assistant_turn_id: assistant_turn_id.into(),
            held: BTreeMap::new(),
            stream_sequence: 0,
            base_revision: 0,
            open_thinking: None,
            progress,
        }
    }

    pub fn conversation_id(&self) -> &str {
        &self.conversation_id
    }

    pub fn project_path(&self) -> &str {
        &self.project_path
    }

    pub fn assistant_turn_id(&self) -> &str {
        &self.assistant_turn_id
    }

    pub fn set_base_revision(&mut self, revision: i64) {
        self.base_revision = revision;
    }

    /// Held text by open segment id.
    pub fn held(&self) -> BTreeMap<String, String> {
        self.held
            .values()
            .map(|held| (held.segment_id.clone(), held.text.clone()))
            .collect()
    }

    /// Notes a commit and drops the text of segments it ended.
    pub fn committed(&mut self, commit: Option<&ConversationCommit>, ended: &[String]) {
        if let Some(commit) = commit {
            self.base_revision = commit.revision;
        }
        self.held
            .retain(|_, held| !ended.contains(&held.segment_id));
    }

    /// Clears any active thinking frame so live clients never see stuck
    /// thinking after a harness stops mid-thought.
    pub fn end_thinking(&mut self) {
        if let Some(estimated_tokens) = self.open_thinking.take() {
            self.publish(TransientStreamBody::Thinking {
                active: false,
                estimated_tokens,
            });
        }
    }

    pub fn ingest(&mut self, event: TurnStreamEvent) -> Result<()> {
        if let Some((active, estimated_tokens)) = event.thinking_state() {
            self.open_thinking = active.then_some(estimated_tokens);
            // Live clients only: nothing is recorded for it.
            self.publish(TransientStreamBody::Thinking {
                active,
                estimated_tokens,
            });
            return Ok(());
        }
        let Some(item) = growth_item_segment_id(&self.assistant_turn_id, &event) else {
            self.record(&event)?;
            return Ok(());
        };
        if !self.held.contains_key(&item) {
            // Its segment opens, and commits, with what it holds so far.
            let Some((segment_id, text)) = self.record(&event)?.opened else {
                return Ok(());
            };
            self.held.insert(
                item.clone(),
                HeldSegment {
                    segment_id,
                    text,
                    last_stream_sequence: None,
                },
            );
        }
        let Some(delta) = event.content_delta.as_deref() else {
            return Ok(());
        };
        let body = {
            let held = self.held.get_mut(&item).expect("held above");
            if event.kind == TurnStreamEventKind::ToolCallUpdated {
                append_bounded_tool_output(&mut held.text, delta);
                TransientStreamBody::SegmentText {
                    segment_id: held.segment_id.clone(),
                    text: held.text.clone(),
                }
            } else {
                let had_committed_prefix =
                    held.last_stream_sequence.is_none() && !held.text.is_empty();
                held.text.push_str(delta);
                if had_committed_prefix {
                    TransientStreamBody::SegmentText {
                        segment_id: held.segment_id.clone(),
                        text: held.text.clone(),
                    }
                } else {
                    TransientStreamBody::SegmentDelta {
                        segment_id: held.segment_id.clone(),
                        delta: delta.to_string(),
                        prev_stream_sequence: held.last_stream_sequence,
                    }
                }
            }
        };
        if let Some(sequence) = self.publish(body) {
            if let Some(held) = self.held.get_mut(&item) {
                held.last_stream_sequence = Some(sequence);
            }
        }
        Ok(())
    }

    /// Commits how the execution returned with all held text, drops ended
    /// segments, and clears any active thinking state.
    pub fn settle(&mut self, outcome: ExecutionOutcome) -> Result<Settlement> {
        let result = self.repository.settle_execution(
            &self.conversation_id,
            &self.project_path,
            &self.assistant_turn_id,
            outcome,
            &self.held(),
        );
        match result {
            Ok(settlement) => {
                self.committed(settlement.commit.as_ref(), &settlement.ended);
                self.end_thinking();
                Ok(settlement)
            }
            Err(error) => {
                self.end_thinking();
                Err(error)
            }
        }
    }

    fn record(&mut self, event: &TurnStreamEvent) -> Result<EventOutcome> {
        let outcome = self.repository.record_provider_event(
            &self.conversation_id,
            &self.project_path,
            &self.assistant_turn_id,
            event,
            &self.held(),
        )?;
        self.committed(outcome.commit.as_ref(), &outcome.ended);
        Ok(outcome)
    }

    fn publish(&mut self, body: TransientStreamBody) -> Option<u64> {
        let progress = self.progress.as_ref()?;
        self.stream_sequence += 1;
        let sequence = self.stream_sequence;
        progress(
            TransientStreamEvent {
                conversation_id: self.conversation_id.clone(),
                turn_id: self.assistant_turn_id.clone(),
                stream_sequence: sequence,
                base_revision: self.base_revision,
                body,
            }
            .wire_payload(),
        );
        Some(sequence)
    }
}

impl Drop for ExecutionState {
    fn drop(&mut self) {
        self.end_thinking();
    }
}
