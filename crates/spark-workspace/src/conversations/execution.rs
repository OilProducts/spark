//! Running accepted turns against the agent backend and recording their output.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use spark_agent_adapter::{
    AgentError, AgentTurnEventSink, AgentTurnOutput, AgentTurnRequest, LazyHistoryLoader,
};
use spark_common::agent_settings::HarnessIdentity;
use spark_common::debug::{codex_jsonrpc_trace_enabled, CODEX_JSONRPC_TRACE_PATH_METADATA_KEY};
use spark_common::segments::non_empty_string;
use spark_storage::conversation::{ExecutionOutcome, ExecutionState};
use spark_storage::{ConversationRepository, StorageError};

use crate::errors::{WorkspaceError, WorkspaceResult};
use crate::projects::normalize_project_path_or_400;

use super::history::provider_history_from_snapshot;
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
        self.prepare_agent_turn_request_inner(prepared)
            .map(|(request, _)| request)
    }

    fn prepare_agent_turn_request_inner(
        &self,
        prepared: &PreparedConversationTurn,
    ) -> WorkspaceResult<(AgentTurnRequest, bool)> {
        let repository = self.repository();
        let (conversation_id, project_path) = (
            prepared.conversation_id.as_str(),
            prepared.project_path.as_str(),
        );
        let resume = resume_runtime_session(&repository, conversation_id, project_path, prepared);
        let request_context = repository
            .read_turn_request_context(
                conversation_id,
                Some(project_path),
                resume.as_ref().map(|(thread_id, _)| thread_id.as_str()),
            )?
            .ok_or_else(|| {
                WorkspaceError::NotFound(format!("Conversation {conversation_id} was deleted."))
            })?;
        let instructions = super::frame::conversation_frame(
            &self.settings,
            project_path,
            &prepared.conversation_handle,
            request_context.instructions.as_deref(),
        );
        let instructions_sha256 = spark_common::project::sha256_hex(instructions.as_bytes());
        // Providers that resume a thread keep its first instructions, so a change is announced once.
        let instructions_changed = request_context
            .latest_instructions_sha256
            .as_deref()
            .is_some_and(|previous| previous != instructions_sha256);
        // Resumed provider sessions already hold earlier turns and attachments,
        // so skip the full snapshot + attachment-resolution loop unless starting
        // a fresh thread (including after a tombstoned `thread_resume_failure`).
        let deferred_history = resume.is_some();
        let history = if deferred_history {
            Vec::new()
        } else {
            let snapshot = repository
                .read_snapshot(conversation_id, Some(project_path))?
                .ok_or_else(|| {
                    WorkspaceError::NotFound(format!("Conversation {conversation_id} was deleted."))
                })?;
            // Queued messages are not complete, so they are not history yet.
            provider_history_from_snapshot(
                &repository,
                &snapshot,
                &[&prepared.user_turn_id, &prepared.assistant_turn_id],
            )?
        };
        repository.record_request_inputs(
            conversation_id,
            project_path,
            &prepared.assistant_turn_id,
            &instructions_sha256,
            prepared.execution_settings["compact"] != true
                && history.first().is_some_and(|turn| turn.requires_replay()),
        )?;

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
        if let Some((_thread_id, resume)) = resume {
            metadata.extend(resume);
            // The resumed session's cumulative usage, which the next turn subtracts.
            if let Some(model_usage) = request_context.latest_model_usage {
                metadata.insert(
                    spark_agent_adapter::MODEL_USAGE_SNAPSHOT_METADATA_KEY.to_string(),
                    model_usage,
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
            &prepared.conversation_handle,
        );
        let mut prompt = crate::inbox::request_reminder(&repository, conversation_id)?;
        prompt.push_str(&prepared.prompt);
        // ACP handles instruction-change notices in `acp.rs` when resuming with
        // in-prompt instructions; other ACP modes start fresh on change.
        let acp = matches!(
            HarnessIdentity::parse(&prepared.provider),
            Ok(Some(HarnessIdentity::Acp(_)))
        );
        if instructions_changed && !acp {
            prompt = format!("Your instructions changed since your last turn; the system instructions now in effect replace the earlier ones.\n\n{prompt}");
        }
        Ok((
            AgentTurnRequest {
                conversation_id: conversation_id.to_string(),
                project_path: project_path.to_string(),
                prompt,
                history,
                provider: Some(prepared.provider.clone()),
                model: prepared.model.clone(),
                reasoning_effort: prepared.reasoning_effort.clone(),
                chat_mode: Some(prepared.chat_mode.clone()),
                metadata,
            },
            deferred_history,
        ))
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
        let settlement = execution.settle(outcome)?;
        if settlement.settled {
            if let Some(head) =
                repository.read_head(execution.conversation_id(), Some(execution.project_path()))?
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
        let progress: Arc<dyn Fn(Value) + Send + Sync> = Arc::new(progress);
        let (conversation_id, project_path) = (
            prepared.conversation_id.clone(),
            prepared.project_path.clone(),
        );
        let mut result = self.run_started_turn(prepared, progress.clone());
        loop {
            let next = match self.start_queued_turn(&conversation_id, &project_path) {
                Ok(Some((next, _))) => next,
                // A storage failure leaves the rest queued, visible as queued.
                Ok(None) | Err(_) => break,
            };
            result = self.run_started_turn(next, progress.clone());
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
                Ok(true) => {}
                Ok(false) | Err(_) => break,
            }
            while let Ok(Some((next, _))) = self.start_queued_turn(&conversation_id, &project_path)
            {
                result = self.run_started_turn(next, progress.clone());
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
        execution.set_base_revision(commit.revision);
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
        let (request, deferred_history) = match self.prepare_agent_turn_request_inner(&prepared) {
            Ok(pair) => pair,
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
        execution.set_base_revision(snapshot_revision(&head));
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
        let history_loader: Option<LazyHistoryLoader> = if deferred_history {
            let repository = repository.clone();
            let conversation_id = prepared.conversation_id.clone();
            let project_path = prepared.project_path.clone();
            let user_turn_id = prepared.user_turn_id.clone();
            let assistant_turn_id = prepared.assistant_turn_id.clone();
            Some(Arc::new(move || {
                let snapshot = repository
                    .read_snapshot(&conversation_id, Some(&project_path))
                    .map_err(|error| AgentError {
                        message: error.to_string(),
                        retryable: true,
                        raw: None,
                    })?
                    .ok_or_else(|| AgentError {
                        message: format!("Conversation {conversation_id} was deleted."),
                        retryable: false,
                        raw: None,
                    })?;
                provider_history_from_snapshot(
                    &repository,
                    &snapshot,
                    &[user_turn_id.as_str(), assistant_turn_id.as_str()],
                )
                .map_err(|error| AgentError {
                    message: error.to_string(),
                    retryable: false,
                    raw: None,
                })
            }))
        } else {
            None
        };
        let output = self
            .agent_turn_backend
            .run_turn_with_event_sink_and_history_loader(request, Some(sink), history_loader);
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
        self.repository()
            .interrupt_compaction(conversation_id, &project_path)?;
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
            repository.recover_interrupted(&conversation_id, &project_path, true)?;
        }
        Ok(())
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
    // A resumed thread may only contain the tail since a provider switch
    // or bounded replay. Summarize the full stored history instead.
    if prepared.execution_settings["compact"] == true {
        return None;
    }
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
