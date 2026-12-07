//! Agent (codergen) nodes: backend setup, named session leases, and uniform
//! `ExecutionTranscript` event emission onto SQLite `run_node` conversations
//! (directly on the host, or over stdout frames from a container worker).

use std::collections::BTreeMap;
use std::fs;
use std::sync::{Arc, Mutex};

use attractor_core::{FailureKind, Outcome, RawRuntimeEvent};
use serde_json::{json, Value};
use spark_agent_adapter::codergen::CodergenStreamEvent;
use spark_common::debug::{agent_trace_enabled, AGENT_TRACE_FILE_NAME};
use spark_common::events::{
    TurnStreamChannel, TurnStreamEvent, TurnStreamEventKind, TurnStreamSource,
};
use spark_common::segments::event_parent_call_id;
use spark_storage::append_jsonl;
use spark_storage::conversation::ExecutionOutcome;

use super::transcript::{
    execution_transcript_finished_event, execution_transcript_started_event,
    execution_transcript_stream_event, ExecutionTranscriptDriver,
};
use super::{HandlerRuntime, RuntimeHandlerRunner};
use crate::codergen::{codergen_outcome, RuntimeCodergen};
use crate::executor::RuntimeNodeError;

/// Sessions held by running nodes, by run id and session name, so two
/// nodes never drive one provider session at once.
static SESSIONS_IN_USE: Mutex<BTreeMap<(String, String), String>> = Mutex::new(BTreeMap::new());

struct SessionLease((String, String));

impl SessionLease {
    /// Holds `name` for `node_id`, or names the node already holding it.
    fn acquire(run_id: &str, name: &str, node_id: &str) -> std::result::Result<Self, String> {
        let key = (run_id.to_string(), name.to_string());
        let mut in_use = SESSIONS_IN_USE
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if let Some(holder) = in_use.get(&key) {
            return Err(holder.clone());
        }
        in_use.insert(key.clone(), node_id.to_string());
        Ok(Self(key))
    }
}

impl Drop for SessionLease {
    fn drop(&mut self) {
        SESSIONS_IN_USE
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .remove(&self.0);
    }
}

fn write_agent_trace_event(trace_path: Option<&std::path::Path>, event: &CodergenStreamEvent) {
    let Some(trace_path) = trace_path else {
        return;
    };
    if let Some(parent) = trace_path.parent() {
        if let Err(error) = fs::create_dir_all(parent) {
            eprintln!("failed to create agent trace directory: {error}");
            return;
        }
    }
    if let Err(error) = append_jsonl(trace_path, event) {
        eprintln!("failed to append agent trace event: {error}");
    }
}

/// Stripped `{ node_id, model, provider, token_usage }` journal entry for the
/// usage-bearing codergen events projected into run-level `events.jsonl`.
fn usage_journal_entry(
    node_id: &str,
    default_provider: &str,
    default_model: Option<&str>,
    event: &CodergenStreamEvent,
) -> Option<(&'static str, Value)> {
    let (event_type, provider, model, token_usage) = match event {
        CodergenStreamEvent::TurnEvent(turn_event) => {
            let token_usage = turn_event
                .token_usage
                .as_ref()
                .filter(|value| !value.is_null())?;
            let event_type = crate::usage::session_usage_event_type(default_provider)?;
            (event_type, default_provider, default_model, token_usage)
        }
        CodergenStreamEvent::RequestCompleted {
            provider,
            model,
            token_usage,
        } => {
            let is_acp = spark_common::agent_settings::HarnessIdentity::is_acp(provider);
            let has_usage = token_usage.as_ref().is_some_and(|value| !value.is_null());
            if !is_acp && !has_usage {
                return None;
            }
            let event_type = crate::usage::completed_usage_event_type(provider);
            (
                event_type,
                provider.as_str(),
                model.as_deref(),
                token_usage.as_ref().unwrap_or(&Value::Null),
            )
        }
        CodergenStreamEvent::ContinuityReset { .. } => return None,
    };
    let mut stripped = serde_json::Map::from_iter([
        ("node_id".to_string(), json!(node_id)),
        ("provider".to_string(), json!(provider)),
        ("token_usage".to_string(), token_usage.clone()),
    ]);
    if let Some(model) = model {
        stripped.insert("model".to_string(), json!(model));
    }
    Some((event_type, Value::Object(stripped)))
}

fn record_sink_error(slot: &Mutex<Option<String>>, message: String) {
    let mut guard = slot.lock().unwrap_or_else(|poison| poison.into_inner());
    if guard.is_none() {
        *guard = Some(message);
    }
}

#[derive(Clone)]
enum TranscriptTarget {
    Local(Arc<Mutex<ExecutionTranscriptDriver>>),
    External(Arc<dyn Fn(RawRuntimeEvent) -> crate::Result<()> + Send + Sync>),
    None,
}

impl TranscriptTarget {
    fn emit(&self, event: RawRuntimeEvent, sink_error: &Mutex<Option<String>>) {
        match self {
            Self::Local(driver) => {
                driver
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner())
                    .handle_event(&event);
            }
            Self::External(sink) => {
                if let Err(error) = sink(event) {
                    record_sink_error(sink_error, error.to_string());
                }
            }
            Self::None => {}
        }
    }

    fn take_error(&self, sink_error: &Mutex<Option<String>>) -> Option<String> {
        if let Self::Local(driver) = self {
            if let Some(error) = driver
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .take_error()
            {
                return Some(error);
            }
        }
        sink_error
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .take()
    }
}

impl RuntimeHandlerRunner {
    pub(super) fn execute_codergen(
        &self,
        runtime: HandlerRuntime,
    ) -> std::result::Result<Outcome, RuntimeNodeError> {
        let execution_root = runtime.run_paths.as_ref().map(|paths| {
            paths
                .logs_dir()
                .join(&runtime.node_id)
                .join("executions")
                .join(format!("{}-{}", runtime.stage_index, runtime.attempt))
        });
        let root_run_id = runtime
            .context
            .get("internal.root_run_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(runtime.run_id.as_str())
            .to_string();
        let workdir_key = runtime
            .node
            .runtime
            .as_ref()
            .and_then(|config| config.workdir_from.as_deref())
            .map(str::trim)
            .filter(|key| !key.is_empty());
        let agent_workdir = match workdir_key {
            Some(key) => match crate::manager_loop::resolve_context_workdir(
                &runtime.context,
                &runtime.run_workdir,
                key,
                "runtime.workdir_from",
            ) {
                Ok(path) => path,
                Err(reason) => {
                    return Ok(Outcome::error(FailureKind::Runtime, reason, Some(false)));
                }
            },
            None => runtime.run_workdir.clone(),
        };
        let session_name = runtime
            .node
            .runtime
            .as_ref()
            .and_then(|config| config.session.clone());
        let _session_lease = match session_name.as_deref() {
            Some(name) => match SessionLease::acquire(&runtime.run_id, name, &runtime.node_id) {
                Ok(lease) => Some(lease),
                Err(holder) => {
                    return Ok(Outcome::error(
                        FailureKind::Runtime,
                        format!("session '{name}' is already in use by running node '{holder}'"),
                        Some(false),
                    ));
                }
            },
            None => None,
        };
        // A child run's sessions belong to its parent's subflow node.
        let session_scope = runtime
            .context
            .get("internal.parent_node_id")
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .unwrap_or("run")
            .to_string();
        let session = session_name
            .clone()
            .map(|name| spark_agent_adapter::CodergenSession {
                handle: crate::context::session_entry(&runtime.context, "named", &name)
                    .and_then(|value| serde_json::from_value(value).ok()),
                history_path: runtime.run_paths.as_ref().map(|paths| {
                    paths
                        .root
                        .join("sessions")
                        .join(&session_scope)
                        .join(format!("{name}.json"))
                }),
                name,
            });
        let owner_clarifications = match runtime.run_paths.as_ref() {
            Some(paths) => {
                crate::clarification::owner_answers(paths).map_err(RuntimeNodeError::runtime)?
            }
            None => Vec::new(),
        };
        let Some(settings) = runtime.agent_settings.get(&runtime.node_id).cloned() else {
            return Ok(Outcome::error(
                FailureKind::Runtime,
                format!(
                    "node '{}' has no agent settings: its run resolved none at launch",
                    runtime.node_id
                ),
                Some(false),
            ));
        };
        let execution_settings = serde_json::to_value(&settings).unwrap_or_else(|_| json!({}));
        let settings_provider = settings.provider.clone();
        let settings_model = settings.model.clone();
        let conversation_id = crate::store::execution_conversation_id(
            &runtime.run_id,
            &runtime.node_id,
            runtime.stage_index,
            runtime.attempt,
        );
        let (transcript, conversation_store, storage_project_path) =
            if let Some(store) = self.conversation_store.clone() {
                let project_path = if runtime.project_path.trim().is_empty() {
                    runtime.run_workdir.to_string_lossy().into_owned()
                } else {
                    runtime.project_path.clone()
                };
                let driver = ExecutionTranscriptDriver::new(
                    store.clone(),
                    runtime.run_id.clone(),
                    &project_path,
                    self.transient_event_publisher.clone(),
                );
                let storage_project_path =
                    (!driver.project_path().is_empty()).then(|| driver.project_path().to_string());
                (
                    TranscriptTarget::Local(Arc::new(Mutex::new(driver))),
                    Some(store),
                    storage_project_path,
                )
            } else if let Some(sink) = self.external_event_sink.clone() {
                (TranscriptTarget::External(sink), None, None)
            } else {
                (TranscriptTarget::None, None, None)
            };

        let clarification_interrupted = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut codergen = if let Some(factory) = self.codergen_backend_factory.as_ref() {
            RuntimeCodergen::with_boxed_backend(
                runtime.handler_graph.clone(),
                runtime.logs_root.clone(),
                {
                    let mut backend = factory();
                    let text_only = runtime
                        .node
                        .contracts
                        .as_ref()
                        .and_then(|contracts| contracts.runtime_mode.as_deref())
                        .is_some_and(|mode| {
                            mode.trim().to_ascii_lowercase().replace('-', "_") == "text_only"
                        });
                    if runtime.run_paths.is_some() || runtime.cancel.is_some() {
                        let check_runtime = runtime.clone();
                        backend.set_cancel_check(Arc::new(move || check_runtime.stop_requested()));
                    }
                    if runtime.run_paths.is_some() && !text_only {
                        let runner = self.clone();
                        let question_runtime = runtime.clone();
                        let interrupted = clarification_interrupted.clone();
                        backend.set_clarification_handler(Arc::new(move |params| {
                            runner.start_agent_clarification(
                                &question_runtime,
                                params,
                                interrupted.clone(),
                            )
                        }));
                    }
                    backend
                },
            )
        } else {
            RuntimeCodergen::simulation(runtime.handler_graph.clone(), runtime.logs_root.clone())
        }
        .with_agent_settings(settings)
        .with_runtime_context(Some(agent_workdir), {
            let run_id = runtime
                .context
                .get("internal.run_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or(runtime.run_id.as_str())
                .to_string();
            let run_workdir = runtime.run_workdir.to_string_lossy().to_string();
            let mut metadata = BTreeMap::from([
                (
                    spark_agent_adapter::RUN_ID_METADATA_KEY.to_string(),
                    json!(run_id),
                ),
                ("spark.runtime.root_run_id".to_string(), json!(root_run_id)),
                (
                    "spark.runtime.conversation_id".to_string(),
                    json!(conversation_id),
                ),
                (
                    "spark.runtime.run_workdir".to_string(),
                    json!(run_workdir.clone()),
                ),
            ]);
            if !run_workdir.trim().is_empty() {
                metadata.insert(
                    spark_agent_adapter::PROJECT_PATH_METADATA_KEY.to_string(),
                    json!(run_workdir),
                );
            }
            if let Some(configuration) = runtime
                .context
                .get("internal.execution_configuration_snapshot")
            {
                metadata.insert(
                    "spark.execution.settings".into(),
                    json!({"configuration": configuration}),
                );
            }
            if let Some(root) = execution_root.as_ref() {
                metadata.insert("spark.runtime.execution_root".to_string(), json!(root));
            }
            if let Some(work) = runtime.context.get(crate::PROJECT_WORK_DIR_KEY) {
                metadata.insert(
                    spark_agent_adapter::PROJECT_WORK_DIR_METADATA_KEY.to_string(),
                    work.clone(),
                );
            }
            metadata
        })
        .with_session(session)
        .with_owner_clarifications(owner_clarifications)
        .with_conversation_store(conversation_store, storage_project_path);

        let live_sink_error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        transcript.emit(
            execution_transcript_started_event(
                &runtime.run_id,
                &runtime.node_id,
                runtime.stage_index,
                runtime.attempt,
                &runtime.prompt,
                execution_settings,
            ),
            &live_sink_error,
        );
        if let Some(error) = transcript.take_error(&live_sink_error) {
            return Err(RuntimeNodeError::runtime(error));
        }

        let trace_enabled = runtime
            .context
            .get("internal.execution_configuration_snapshot")
            .and_then(|value| value["agents"]["native"]["agent_trace"].as_bool())
            .unwrap_or_else(agent_trace_enabled);
        let trace_path = execution_root
            .as_ref()
            .filter(|_| trace_enabled)
            .map(|root| root.join(AGENT_TRACE_FILE_NAME));
        let has_event_destination = !matches!(transcript, TranscriptTarget::None)
            || runtime.run_paths.is_some()
            || trace_path.is_some();
        let live_sink = has_event_destination.then(|| {
            let run_id = runtime.run_id.clone();
            let node_id = runtime.node_id.clone();
            let stage_index = runtime.stage_index;
            let attempt = runtime.attempt;
            let runner = self.clone();
            let sink_error = Arc::clone(&live_sink_error);
            let trace_path = trace_path.clone();
            let transcript = transcript.clone();
            let sink_runtime = runtime.clone();
            let settings_provider = settings_provider.clone();
            let settings_model = settings_model.clone();
            Arc::new(move |event: CodergenStreamEvent| {
                write_agent_trace_event(trace_path.as_deref(), &event);
                if let CodergenStreamEvent::TurnEvent(turn_event) = &event {
                    transcript.emit(
                        execution_transcript_stream_event(
                            &run_id,
                            &node_id,
                            stage_index,
                            attempt,
                            turn_event,
                        ),
                        &sink_error,
                    );
                }
                if let Some((event_type, payload)) = usage_journal_entry(
                    &node_id,
                    &settings_provider,
                    settings_model.as_deref(),
                    &event,
                ) {
                    if let Err(error) = runner.emit(
                        &sink_runtime,
                        crate::events::codergen_adapter_event(
                            &run_id, &node_id, event_type, payload,
                        ),
                    ) {
                        record_sink_error(&sink_error, error.to_string());
                    }
                }
            }) as spark_agent_adapter::CodergenEventSink
        });

        let execution =
            codergen.execute_with_event_sink(&runtime.node_id, runtime.context.clone(), live_sink);
        let execution = match execution {
            Ok(execution) => execution,
            Err(error) => {
                transcript.emit(
                    execution_transcript_finished_event(
                        &runtime.run_id,
                        &runtime.node_id,
                        runtime.stage_index,
                        runtime.attempt,
                        &ExecutionOutcome::Failed {
                            message: error.to_string(),
                            error_code: None,
                            details: None,
                        },
                    ),
                    &live_sink_error,
                );
                return Err(
                    if clarification_interrupted.load(std::sync::atomic::Ordering::Relaxed) {
                        RuntimeNodeError::terminal(error.to_string())
                    } else {
                        RuntimeNodeError::runtime(error.to_string())
                    },
                );
            }
        };

        // Text-only completions never stream an assistant content event, so the
        // final response text would otherwise be invisible to the execution
        // transcript. Emit one synthetic completion for those. A subagent's
        // text is not the node's.
        let streamed_assistant_content = execution.events.iter().any(|event| {
            matches!(
                event,
                CodergenStreamEvent::TurnEvent(turn_event)
                    if matches!(
                        turn_event.kind,
                        TurnStreamEventKind::ContentDelta | TurnStreamEventKind::ContentCompleted
                    ) && turn_event.channel == Some(TurnStreamChannel::Assistant)
                        && event_parent_call_id(turn_event).is_none()
            )
        });
        if !streamed_assistant_content && !execution.response_text.trim().is_empty() {
            let synthetic = TurnStreamEvent {
                kind: TurnStreamEventKind::ContentCompleted,
                channel: Some(TurnStreamChannel::Assistant),
                source: TurnStreamSource {
                    app_turn_id: Some(format!("{:032x}", rand::random::<u128>())),
                    item_id: Some("final-response".to_string()),
                    ..TurnStreamSource::default()
                },
                content_delta: None,
                message: Some(execution.response_text.clone()),
                tool_call: None,
                request_user_input: None,
                token_usage: None,
                error: None,
                error_code: None,
                details: None,
                phase: Some("final_answer".to_string()),
                status: Some("complete".to_string()),
            };
            transcript.emit(
                execution_transcript_stream_event(
                    &runtime.run_id,
                    &runtime.node_id,
                    runtime.stage_index,
                    runtime.attempt,
                    &synthetic,
                ),
                &live_sink_error,
            );
        }

        let finished_outcome = if execution.outcome.is_error() {
            ExecutionOutcome::Failed {
                message: if execution.outcome.failure_reason.trim().is_empty() {
                    "Agent execution failed.".to_string()
                } else {
                    execution.outcome.failure_reason.clone()
                },
                error_code: None,
                details: None,
            }
        } else {
            let thread_resume_failure =
                execution.events.iter().rev().find_map(|event| match event {
                    CodergenStreamEvent::ContinuityReset { failure, .. } => Some((
                        failure.message.clone(),
                        failure.error_code.clone(),
                        failure.details.clone(),
                    )),
                    _ => None,
                });
            ExecutionOutcome::Returned {
                final_text: (!execution.response_text.trim().is_empty())
                    .then(|| execution.response_text.clone()),
                token_usage: execution
                    .usage
                    .as_ref()
                    .and_then(|usage| serde_json::to_value(usage).ok()),
                token_usage_breakdown: None,
                app_thread_id: None,
                app_turn_id: None,
                thread_resume_failure,
                continued_question: None,
            }
        };
        transcript.emit(
            execution_transcript_finished_event(
                &runtime.run_id,
                &runtime.node_id,
                runtime.stage_index,
                runtime.attempt,
                &finished_outcome,
            ),
            &live_sink_error,
        );
        if let Some(error) = transcript.take_error(&live_sink_error) {
            return Err(RuntimeNodeError::runtime(error));
        }

        let handle = execution.session.clone();
        let mut outcome = codergen_outcome(execution);
        if let Some((name, handle)) = session_name.zip(handle) {
            outcome.context_updates.insert(
                crate::context::RUNTIME_SESSIONS_KEY.to_string(),
                crate::context::sessions_with_entry(
                    &runtime.context,
                    "named",
                    &name,
                    serde_json::to_value(handle).unwrap_or_default(),
                ),
            );
        }
        Ok(outcome)
    }
}
