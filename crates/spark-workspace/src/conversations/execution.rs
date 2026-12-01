//! Running accepted turns against the agent backend and recording their output.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use spark_agent_adapter::{AgentError, AgentTurnEventSink, AgentTurnOutput, AgentTurnRequest};
use spark_common::agent_settings::HarnessIdentity;
use spark_common::debug::{codex_jsonrpc_trace_enabled, CODEX_JSONRPC_TRACE_PATH_METADATA_KEY};
use spark_common::events::{TurnStreamEvent, TurnStreamEventKind};
use spark_common::segments::{append_bounded_tool_output, non_empty_string};
use spark_storage::conversation::operations::growth_item_segment_id;
use spark_storage::conversation::{
    ConversationCommit, EventOutcome, ExecutionOutcome, TransientStreamBody, TransientStreamEvent,
};
use spark_storage::{ConversationRepository, StorageError};

use crate::errors::{WorkspaceError, WorkspaceResult};
use crate::projects::normalize_project_path_or_400;

use super::history::agent_history_from_snapshot;
use super::snapshot::snapshot_revision;
use super::turns::conversation_turn_lock;
use super::types::{ConversationTurnRequest, PreparedConversationTurn};
use super::WorkspaceConversationService;

impl WorkspaceConversationService {
    /// The provider request for a started turn, built after its acceptance
    /// committed: the frame, the history before its user turn (excluding the
    /// pending assistant turn, with the user message as the prompt exactly
    /// once) and the resumable provider session.
    pub fn prepare_agent_turn_request(
        &self,
        prepared: &PreparedConversationTurn,
    ) -> WorkspaceResult<AgentTurnRequest> {
        let repository = self.repository();
        let (conversation_id, project_path) = (
            prepared.conversation_id.as_str(),
            prepared.project_path.as_str(),
        );
        let instructions =
            self.conversation_frame(project_path, conversation_id, &prepared.conversation_handle)?;
        let instructions_sha256 = spark_common::project::sha256_hex(instructions.as_bytes());
        // The explicit history consumer: read once, after acceptance.
        let snapshot = repository
            .read_snapshot(conversation_id, Some(project_path))?
            .ok_or_else(|| {
                WorkspaceError::NotFound(format!("Conversation {conversation_id} was deleted."))
            })?;
        // Queued messages are not complete, so they are not history yet.
        let history = agent_history_from_snapshot(
            &repository,
            &snapshot,
            &[&prepared.user_turn_id, &prepared.assistant_turn_id],
        )?;
        let turns = snapshot["turns"].as_array().cloned().unwrap_or_default();
        // Providers that resume a thread keep its first instructions, so a change is announced once.
        let instructions_changed = turns
            .iter()
            .rev()
            .find_map(|turn| turn["instructions_sha256"].as_str())
            .is_some_and(|previous| previous != instructions_sha256);
        repository.record_request_inputs(
            conversation_id,
            project_path,
            &prepared.assistant_turn_id,
            &instructions_sha256,
        )?;
        let resume = resume_runtime_session(&repository, conversation_id, project_path, prepared);

        let mut metadata = BTreeMap::from([
            (
                "spark.workspace.user_turn_id".to_string(),
                json!(prepared.user_turn_id.clone()),
            ),
            (
                "spark.workspace.assistant_turn_id".to_string(),
                json!(prepared.assistant_turn_id.clone()),
            ),
        ]);
        metadata.insert(
            "spark.execution.settings".into(),
            prepared.execution_settings.clone(),
        );
        if !prepared.attachments.is_empty() {
            metadata.insert(
                spark_agent_adapter::AGENT_ATTACHMENTS_METADATA_KEY.to_string(),
                json!(prepared.attachments),
            );
        }
        if let Some((thread_id, resume)) = resume {
            metadata.extend(resume);
            // The resumed session's cumulative usage, which the next turn subtracts.
            let model_usage = turns
                .iter()
                .rev()
                .filter(|turn| turn["app_thread_id"].as_str() == Some(thread_id.as_str()))
                .find_map(|turn| turn["token_usage"].get("model_usage"));
            if let Some(model_usage) = model_usage {
                metadata.insert(
                    spark_agent_adapter::MODEL_USAGE_SNAPSHOT_METADATA_KEY.to_string(),
                    model_usage.clone(),
                );
            }
        }
        if metadata["spark.execution.settings"]["configuration"]["agents"]["native"]
            ["codex_jsonrpc_trace"]
            .as_bool()
            .unwrap_or_else(codex_jsonrpc_trace_enabled)
        {
            if let Some(trace_path) = repository
                .conversation_codex_jsonrpc_trace_path(conversation_id, Some(project_path))?
            {
                metadata.insert(
                    CODEX_JSONRPC_TRACE_PATH_METADATA_KEY.to_string(),
                    json!(trace_path.to_string_lossy().to_string()),
                );
            }
        }
        metadata.insert(
            spark_agent_adapter::AGENT_INSTRUCTIONS_METADATA_KEY.to_string(),
            json!(instructions),
        );
        self.attach_conversation_session_metadata(
            &mut metadata,
            project_path,
            conversation_id,
            &prepared.conversation_handle,
        );
        let mut prompt = prepared.prompt.clone();
        // ACP handles instruction-change notices in `acp.rs` when resuming with
        // in-prompt instructions; other ACP modes start fresh on change.
        let acp = matches!(
            HarnessIdentity::parse(&prepared.provider),
            Ok(Some(HarnessIdentity::Acp(_)))
        );
        if instructions_changed && !acp {
            prompt = format!("Your instructions changed since your last turn; the system instructions now in effect replace the earlier ones.\n\n{prompt}");
        }
        Ok(AgentTurnRequest {
            conversation_id: conversation_id.to_string(),
            project_path: project_path.to_string(),
            prompt,
            history,
            provider: Some(prepared.provider.clone()),
            model: prepared.model.clone(),
            llm_profile: prepared.llm_profile.clone(),
            reasoning_effort: prepared.reasoning_effort.clone(),
            chat_mode: Some(prepared.chat_mode.clone()),
            metadata,
        })
    }

    pub fn ingest_agent_turn_output(
        &self,
        conversation_id: &str,
        project_path: &str,
        assistant_turn_id: &str,
        chat_mode: &str,
        output: AgentTurnOutput,
    ) -> WorkspaceResult<Value> {
        let _ = chat_mode;
        let project_path = normalize_project_path_or_400(project_path)?;
        self.ingest_agent_turn_output_inner(
            conversation_id,
            &project_path,
            assistant_turn_id,
            output,
            None,
        )?;
        self.get_snapshot(conversation_id, Some(&project_path))
    }

    /// Records a returned call's events, none of which were recorded yet,
    /// then how it returned, on the execution `assistant_turn_id` owns.
    /// `continued_question` names the question whose answer the call continued.
    pub(super) fn ingest_agent_turn_output_inner(
        &self,
        conversation_id: &str,
        project_path: &str,
        assistant_turn_id: &str,
        mut output: AgentTurnOutput,
        continued_question: Option<String>,
    ) -> WorkspaceResult<()> {
        let mut execution = ExecutionState::new(
            self.repository(),
            conversation_id,
            project_path,
            assistant_turn_id,
            None,
        );
        for event in std::mem::take(&mut output.events) {
            execution.ingest(event)?;
        }
        self.settle_execution(&mut execution, Ok(output), continued_question)
    }

    /// Records how an execution's call returned, with the text it holds;
    /// a settled execution's first reply titles the conversation.
    fn settle_execution(
        &self,
        execution: &mut ExecutionState,
        output: Result<AgentTurnOutput, AgentError>,
        continued_question: Option<String>,
    ) -> WorkspaceResult<()> {
        let outcome = match output {
            Ok(output) => ExecutionOutcome::Returned {
                final_text: output.final_assistant_text,
                token_usage: output.token_usage,
                token_usage_breakdown: output.token_usage_breakdown,
                app_thread_id: output.app_thread_id,
                app_turn_id: output.app_turn_id,
                thread_resume_failure: output
                    .thread_resume_failure
                    .map(|failure| (failure.message, failure.error_code, failure.details)),
                continued_question,
            },
            Err(error) => ExecutionOutcome::Failed {
                message: non_empty_string(&error.message)
                    .unwrap_or_else(|| "Agent turn failed.".to_string()),
                error_code: None,
                details: error.raw,
            },
        };
        let repository = self.repository();
        let settlement = repository.settle_execution(
            &execution.conversation_id,
            &execution.project_path,
            &execution.assistant_turn_id,
            outcome,
            &execution.held(),
        )?;
        execution.committed(settlement.commit.as_ref(), &settlement.ended);
        if settlement.settled {
            if let Some(head) =
                repository.read_head(&execution.conversation_id, Some(&execution.project_path))?
            {
                self.spawn_title_generation(&head);
            }
        }
        Ok(())
    }

    pub fn execute_turn(
        &self,
        conversation_id: &str,
        request: ConversationTurnRequest,
    ) -> WorkspaceResult<Value> {
        self.execute_turn_with_progress_payloads(conversation_id, request, |_| {})
    }

    /// Starts and completes a turn synchronously, then returns the
    /// conversation's full snapshot: an explicit history consumer for
    /// callers that wait for the result, never the HTTP send path.
    pub fn execute_turn_with_progress_payloads<F>(
        &self,
        conversation_id: &str,
        request: ConversationTurnRequest,
        progress: F,
    ) -> WorkspaceResult<Value>
    where
        F: Fn(Value) + Send + Sync + 'static,
    {
        let project_path = request.project_path.clone();
        let (prepared, _) = self.start_turn(conversation_id, request)?;
        let project_path = if project_path.trim().is_empty() {
            prepared.project_path.clone()
        } else {
            project_path
        };
        let result = self.complete_started_turn_with_progress_payloads(prepared, progress);
        let snapshot = self.get_snapshot(conversation_id, Some(&project_path));
        result.and(snapshot)
    }

    /// Runs a started turn, then each message queued behind it, in order.
    /// Returns the last turn's result. `progress` receives transient stream
    /// deltas; committed changes reach live clients as revisions.
    pub fn complete_started_turn_with_progress_payloads<F>(
        &self,
        prepared: PreparedConversationTurn,
        progress: F,
    ) -> WorkspaceResult<()>
    where
        F: Fn(Value) + Send + Sync + 'static,
    {
        // A harness that stops mid-thought never reports the end of its thinking.
        let open_thinking = Arc::new(Mutex::new(None::<Value>));
        let progress: Arc<dyn Fn(Value) + Send + Sync> = {
            let open_thinking = open_thinking.clone();
            Arc::new(move |payload: Value| {
                if payload["delta_kind"] == "thinking" {
                    *open_thinking.lock().unwrap_or_else(|p| p.into_inner()) =
                        (payload["active"] == true).then(|| payload.clone());
                }
                progress(payload);
            })
        };
        let end_thinking = || {
            let open = open_thinking
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .take();
            if let Some(mut last) = open {
                last["active"] = json!(false);
                progress(last);
            }
        };
        let (conversation_id, project_path) = (
            prepared.conversation_id.clone(),
            prepared.project_path.clone(),
        );
        let mut result = self.run_started_turn(prepared, progress.clone());
        end_thinking();
        loop {
            let next = match self.start_queued_turn(&conversation_id, &project_path) {
                Ok(Some((next, _))) => next,
                // A storage failure leaves the rest queued, visible as queued.
                Ok(None) | Err(_) => break,
            };
            result = self.run_started_turn(next, progress.clone());
            end_thinking();
        }
        // Catch an ACP post-settle wakeup that arrived while the previous turn
        // was still settling.
        while self
            .agent_turn_backend
            .has_pending_acp_continuation(&project_path, &conversation_id)
        {
            match self.run_acp_continuation_with_progress(
                &conversation_id,
                &project_path,
                progress.clone(),
            ) {
                Ok(true) => end_thinking(),
                Ok(false) | Err(_) => break,
            }
            while let Ok(Some((next, _))) = self.start_queued_turn(&conversation_id, &project_path)
            {
                result = self.run_started_turn(next, progress.clone());
                end_thinking();
            }
        }
        // Events that arrived meanwhile, or wait behind a live delivery the
        // turn did not take, go out now.
        let _ = crate::inbox::process_conversation(&self.settings, &self.store, &conversation_id);
        result
    }

    /// Runs an unsolicited post-`end_turn` continuation from a parked ACP
    /// session, then drains any queued turns or inbox events that arrived
    /// while it ran.
    pub fn run_acp_continuation<F>(
        &self,
        conversation_id: &str,
        project_path: &str,
        progress: F,
    ) -> WorkspaceResult<bool>
    where
        F: Fn(Value) + Send + Sync + 'static,
    {
        let progress: Arc<dyn Fn(Value) + Send + Sync> = Arc::new(progress);
        let ran = self.run_acp_continuation_with_progress(
            conversation_id,
            project_path,
            progress.clone(),
        )?;
        if !ran {
            return Ok(false);
        }
        loop {
            if let Ok(Some((next, _))) = self.start_queued_turn(conversation_id, project_path) {
                let _ = self.run_started_turn(next, progress.clone());
                continue;
            }
            if self
                .agent_turn_backend
                .has_pending_acp_continuation(project_path, conversation_id)
                && matches!(
                    self.run_acp_continuation_with_progress(
                        conversation_id,
                        project_path,
                        progress.clone(),
                    ),
                    Ok(true)
                )
            {
                continue;
            }
            break;
        }
        let _ = crate::inbox::process_conversation(&self.settings, &self.store, conversation_id);
        Ok(true)
    }

    fn run_acp_continuation_with_progress(
        &self,
        conversation_id: &str,
        project_path: &str,
        progress: Arc<dyn Fn(Value) + Send + Sync>,
    ) -> WorkspaceResult<bool> {
        let repository = self.repository();
        let assistant_turn_id = format!("turn-{}", uuid::Uuid::new_v4().simple());
        let commit = {
            let lock = conversation_turn_lock(conversation_id);
            let _lock = lock.lock().unwrap();
            repository.start_continuation_turn(conversation_id, project_path, &assistant_turn_id)?
        };
        let Some(commit) = commit else {
            return Ok(false);
        };
        let mut execution = ExecutionState::new(
            repository.clone(),
            conversation_id,
            project_path,
            &assistant_turn_id,
            Some(progress),
        );
        execution.base_revision = commit.revision;
        let stop: Arc<dyn Fn() + Send + Sync> = {
            let backend = self.agent_turn_backend.clone();
            let (project_path, conversation_id) =
                (project_path.to_string(), conversation_id.to_string());
            Arc::new(move || {
                let (backend, project_path, conversation_id) = (
                    backend.clone(),
                    project_path.clone(),
                    conversation_id.clone(),
                );
                std::thread::spawn(move || backend.interrupt_turn(&project_path, &conversation_id));
            })
        };
        let execution = Arc::new(Mutex::new(execution));
        let sink_error = Arc::new(Mutex::new(None::<StorageError>));
        let sink: AgentTurnEventSink = {
            let (execution, sink_error) = (execution.clone(), sink_error.clone());
            Arc::new(move |event| {
                let mut stored = sink_error.lock().unwrap_or_else(|p| p.into_inner());
                if stored.is_some() {
                    return;
                }
                let ingested = execution
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .ingest(event);
                if let Err(error) = ingested {
                    *stored = Some(error);
                    stop();
                }
            })
        };
        let output =
            self.agent_turn_backend
                .run_acp_continuation(project_path, conversation_id, Some(sink));
        let sink_error = sink_error.lock().unwrap_or_else(|p| p.into_inner()).take();
        let mut execution = execution.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(error) = sink_error {
            let _ = self.settle_execution(
                &mut execution,
                Err(AgentError {
                    message: format!("Spark could not record this turn's progress: {error}"),
                    retryable: true,
                    raw: None,
                }),
                None,
            );
            return Err(error.into());
        }
        let outcome = match output {
            Ok(Some(output)) => Ok(AgentTurnOutput {
                events: Vec::new(),
                ..output
            }),
            Ok(None) => Ok(AgentTurnOutput::default()),
            Err(error) => Err(error),
        };
        self.settle_execution(&mut execution, outcome, None)?;
        Ok(true)
    }

    fn run_started_turn(
        &self,
        prepared: PreparedConversationTurn,
        progress: Arc<dyn Fn(Value) + Send + Sync>,
    ) -> WorkspaceResult<()> {
        let repository = self.repository();
        let mut execution = ExecutionState::new(
            repository.clone(),
            &prepared.conversation_id,
            &prepared.project_path,
            &prepared.assistant_turn_id,
            Some(progress),
        );
        // History, frame and prompt are prepared only now, after acceptance;
        // a failure settles the accepted turn as visibly failed.
        let request = match self.prepare_agent_turn_request(&prepared) {
            Ok(request) => request,
            Err(error) => {
                let _ = self.settle_execution(
                    &mut execution,
                    Err(AgentError {
                        message: error.to_string(),
                        retryable: true,
                        raw: None,
                    }),
                    None,
                );
                return Err(error);
            }
        };
        // A conversation deleted after its turn was prepared starts no
        // provider work.
        let Some(head) =
            repository.read_head(&prepared.conversation_id, Some(&prepared.project_path))?
        else {
            return Err(WorkspaceError::NotFound(format!(
                "Conversation {} was deleted.",
                prepared.conversation_id
            )));
        };
        execution.base_revision = snapshot_revision(&head);
        // When an event cannot be recorded (the conversation was deleted
        // meanwhile, say), the provider is stopped.
        let stop: Arc<dyn Fn() + Send + Sync> = {
            let backend = self.agent_turn_backend.clone();
            let (project_path, conversation_id) = (
                prepared.project_path.clone(),
                prepared.conversation_id.clone(),
            );
            Arc::new(move || {
                let (backend, project_path, conversation_id) = (
                    backend.clone(),
                    project_path.clone(),
                    conversation_id.clone(),
                );
                std::thread::spawn(move || backend.interrupt_turn(&project_path, &conversation_id));
            })
        };
        let execution = Arc::new(Mutex::new(execution));
        let sink_error = Arc::new(Mutex::new(None::<StorageError>));
        let sink: AgentTurnEventSink = {
            let (execution, sink_error) = (execution.clone(), sink_error.clone());
            Arc::new(move |event| {
                let mut stored = sink_error.lock().unwrap_or_else(|p| p.into_inner());
                if stored.is_some() {
                    return;
                }
                let ingested = execution
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .ingest(event);
                if let Err(error) = ingested {
                    *stored = Some(error);
                    stop();
                }
            })
        };
        let output = self
            .agent_turn_backend
            .run_turn_with_event_sink(request, Some(sink));
        // The sink's lock order: its error, then the execution.
        let sink_error = sink_error.lock().unwrap_or_else(|p| p.into_inner()).take();
        let mut execution = execution.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(error) = sink_error {
            // Settled as failed with the text it holds; what the provider did
            // after the failure is not recorded.
            let _ = self.settle_execution(
                &mut execution,
                Err(AgentError {
                    message: format!("Spark could not record this turn's progress: {error}"),
                    retryable: true,
                    raw: None,
                }),
                None,
            );
            return Err(error.into());
        }
        // The sink recorded every event as it happened.
        self.settle_execution(
            &mut execution,
            output.map(|output| AgentTurnOutput {
                events: Vec::new(),
                ..output
            }),
            None,
        )
    }

    pub fn interrupt_turn(
        &self,
        conversation_id: &str,
        project_path: &str,
    ) -> WorkspaceResult<bool> {
        let project_path = normalize_project_path_or_400(project_path)?;
        if self
            .repository()
            .conversation_project_path(conversation_id)?
            != Some(project_path.clone())
        {
            return Err(WorkspaceError::NotFound(format!(
                "Unknown conversation: {conversation_id}"
            )));
        }
        Ok(self
            .agent_turn_backend
            .interrupt_turn(&project_path, conversation_id))
    }

    /// Interrupts whatever provider work runs for the conversation, even
    /// when the conversation itself was already deleted.
    pub fn stop_execution(&self, conversation_id: &str, project_path: &str) -> bool {
        let interrupted = self
            .agent_turn_backend
            .interrupt_turn(project_path, conversation_id);
        self.agent_turn_backend
            .close_session(project_path, conversation_id);
        interrupted
    }

    /// Startup recovery: settles every execution, delivery and queued
    /// message a previous process left unsettled, found through indexed
    /// queries. The home lock makes this server the only one for its home.
    pub fn settle_orphaned_turns(&self) -> WorkspaceResult<()> {
        let repository = self.repository();
        for (conversation_id, project_path) in repository.unsettled_conversations()? {
            // A stopped role's held messages wait for it to start again.
            let fail_queued = !self.role_stopped(&project_path, &conversation_id);
            let _ = repository.recover_interrupted(&conversation_id, &project_path, fail_queued);
        }
        Ok(())
    }
}

/// One running execution's growing text, held in memory by the item segment
/// its growth events name: (open segment id, text so far). Everything else an
/// event changes commits at once; held text is stored when its segment ends,
/// on every end path.
struct ExecutionState {
    repository: ConversationRepository,
    conversation_id: String,
    project_path: String,
    assistant_turn_id: String,
    held: BTreeMap<String, (String, String)>,
    /// Monotonic sequence for the transient frames this execution publishes.
    stream_sequence: u64,
    /// Latest committed revision the frames build on.
    base_revision: i64,
    progress: Option<Arc<dyn Fn(Value) + Send + Sync>>,
}

impl ExecutionState {
    fn new(
        repository: ConversationRepository,
        conversation_id: &str,
        project_path: &str,
        assistant_turn_id: &str,
        progress: Option<Arc<dyn Fn(Value) + Send + Sync>>,
    ) -> Self {
        Self {
            repository,
            conversation_id: conversation_id.to_string(),
            project_path: project_path.to_string(),
            assistant_turn_id: assistant_turn_id.to_string(),
            held: BTreeMap::new(),
            stream_sequence: 0,
            base_revision: 0,
            progress,
        }
    }

    /// Held text by open segment id.
    fn held(&self) -> BTreeMap<String, String> {
        self.held.values().cloned().collect()
    }

    /// Notes a commit and drops the text of segments it ended.
    fn committed(&mut self, commit: Option<&ConversationCommit>, ended: &[String]) {
        if let Some(commit) = commit {
            self.base_revision = commit.revision;
        }
        self.held
            .retain(|_, (segment_id, _)| !ended.contains(segment_id));
    }

    fn record(&mut self, event: &TurnStreamEvent) -> spark_storage::Result<EventOutcome> {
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

    fn ingest(&mut self, event: TurnStreamEvent) -> spark_storage::Result<()> {
        if let Some((active, estimated_tokens)) = event.thinking_state() {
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
            let Some(opened) = self.record(&event)?.opened else {
                return Ok(());
            };
            self.held.insert(item.clone(), opened);
        }
        let Some(delta) = event.content_delta.as_deref() else {
            return Ok(());
        };
        let (segment_id, text) = self.held.get_mut(&item).expect("held above");
        if event.kind == TurnStreamEventKind::ToolCallUpdated {
            append_bounded_tool_output(text, delta);
        } else {
            text.push_str(delta);
        }
        let body = TransientStreamBody::SegmentText {
            segment_id: segment_id.clone(),
            text: text.clone(),
        };
        self.publish(body);
        Ok(())
    }

    fn publish(&mut self, body: TransientStreamBody) {
        let Some(progress) = self.progress.as_ref() else {
            return;
        };
        self.stream_sequence += 1;
        progress(
            TransientStreamEvent {
                conversation_id: self.conversation_id.clone(),
                turn_id: self.assistant_turn_id.clone(),
                stream_sequence: self.stream_sequence,
                base_revision: self.base_revision,
                body,
            }
            .wire_payload(),
        );
    }
}

/// The session the conversation's runtime session lets this turn continue,
/// if the turn's harness owns it and its resume never failed: its id and
/// the metadata that harness resumes from. Direct providers keep none.
fn resume_runtime_session(
    repository: &ConversationRepository,
    conversation_id: &str,
    project_path: &str,
    prepared: &PreparedConversationTurn,
) -> Option<(String, BTreeMap<String, Value>)> {
    let identity = HarnessIdentity::parse(&prepared.provider).ok().flatten()?;
    let session = repository
        .read_runtime_session(conversation_id, Some(project_path))
        .ok()
        .flatten()
        .filter(|session| !session.resume_failed && session.provider == identity.session_owner())?;
    let thread_id = session.thread_id?;
    let resume = match identity {
        HarnessIdentity::Codex => BTreeMap::from([(
            "spark.runtime.codex_app_server.thread_id".to_string(),
            json!(thread_id),
        )]),
        HarnessIdentity::ClaudeCode => BTreeMap::from([(
            "spark.runtime.claude_code.session_id".to_string(),
            json!(thread_id),
        )]),
        HarnessIdentity::Acp(harness) => spark_agent_adapter::acp::AcpSessionRecord {
            harness,
            session_id: thread_id.clone(),
            cwd: session.cwd?,
            configuration_generation: session.configuration_generation?,
            instructions_sha256: session.instructions_sha256,
        }
        .to_metadata(),
    };
    Some((thread_id, resume))
}
