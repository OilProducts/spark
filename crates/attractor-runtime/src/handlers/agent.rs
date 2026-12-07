//! Agent (codergen) nodes: backend setup, named session leases, and direct
//! in-process transcript projection onto SQLite `run_node` conversations.

use std::collections::BTreeMap;
use std::fs;
use std::sync::{Arc, Mutex};

use attractor_core::{FailureKind, Outcome};
use serde_json::{json, Value};
use spark_agent_adapter::codergen::CodergenStreamEvent;
use spark_common::debug::{agent_trace_enabled, AGENT_TRACE_FILE_NAME};
use spark_common::events::{
    TurnStreamChannel, TurnStreamEvent, TurnStreamEventKind, TurnStreamSource,
};
use spark_common::segments::event_parent_call_id;
use spark_storage::append_jsonl;
use spark_storage::conversation::ExecutionOutcome;

use super::transcript::ExecutionTranscript;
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
/// usage-bearing codergen events projected into `run_events`.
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
                let (transcript, storage_project_path) = ExecutionTranscript::start(
                    store.clone(),
                    conversation_id.clone(),
                    &project_path,
                    &runtime.prompt,
                    execution_settings,
                    self.transient_event_publisher.clone(),
                )
                .map_err(RuntimeNodeError::runtime)?;
                (
                    Some(Arc::new(Mutex::new(transcript))),
                    Some(store),
                    Some(storage_project_path),
                )
            } else {
                (None, None, None)
            };

        let text_only = runtime
            .node
            .contracts
            .as_ref()
            .and_then(|contracts| contracts.runtime_mode.as_deref())
            .is_some_and(|mode| mode.trim().to_ascii_lowercase().replace('-', "_") == "text_only");
        let is_result_summary = runtime.node_id == crate::executor::RESULT_SUMMARY_NODE_ID;
        let allow_questions = runtime.run_paths.is_some() && !text_only && !is_result_summary;
        let wait_clock = spark_agent_adapter::HumanWaitClock::new();
        let (clarification_scope, clarification_scope_guard) =
            crate::clarification::ClarificationScope::new();
        let turn_project_path = {
            let trimmed = agent_workdir.to_string_lossy().trim().to_string();
            if trimmed.is_empty() {
                ".".to_string()
            } else {
                trimmed
            }
        };
        let mut codergen = if let Some(factory) = self.codergen_backend_factory.as_ref() {
            RuntimeCodergen::with_boxed_backend(
                runtime.handler_graph.clone(),
                runtime.logs_root.clone(),
                {
                    let mut backend = factory();
                    if runtime.run_paths.is_some() || runtime.cancel.is_some() {
                        let check_runtime = runtime.clone();
                        let scope = clarification_scope.clone();
                        let cancel_store = runtime
                            .run_paths
                            .as_ref()
                            .map(crate::store::RunStore::for_paths);
                        backend.set_cancel_check(Arc::new(move || {
                            if check_runtime.stop_requested() {
                                return true;
                            }
                            if scope.has_active() {
                                if let (Some(paths), Some(store)) =
                                    (check_runtime.run_paths.as_ref(), cancel_store.as_ref())
                                {
                                    if let Ok(Some(status)) = store.run_status(&paths.run_id) {
                                        let status = crate::records::normalize_run_status(&status);
                                        if !matches!(status.as_str(), "waiting" | "running") {
                                            check_runtime
                                                .interrupted
                                                .store(true, std::sync::atomic::Ordering::SeqCst);
                                            return true;
                                        }
                                    }
                                }
                            }
                            false
                        }));
                    }
                    backend.set_allow_questions(allow_questions);
                    if is_result_summary {
                        backend.set_allow_intervention(false);
                    }
                    backend.set_human_wait_clock(wait_clock.clone());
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
        .with_conversation_store(conversation_store.clone(), storage_project_path.clone());

        let live_sink_error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

        let trace_enabled = runtime
            .context
            .get("internal.execution_configuration_snapshot")
            .and_then(|value| value["agents"]["native"]["agent_trace"].as_bool())
            .unwrap_or_else(agent_trace_enabled);
        let trace_path = execution_root
            .as_ref()
            .filter(|_| trace_enabled)
            .map(|root| root.join(AGENT_TRACE_FILE_NAME));
        let has_event_destination =
            transcript.is_some() || runtime.run_paths.is_some() || trace_path.is_some();
        let live_sink = has_event_destination.then(|| {
            let run_id = runtime.run_id.clone();
            let node_id = runtime.node_id.clone();
            let runner = self.clone();
            let sink_error = Arc::clone(&live_sink_error);
            let trace_path = trace_path.clone();
            let transcript = transcript.clone();
            let sink_runtime = runtime.clone();
            let settings_provider = settings_provider.clone();
            let settings_model = settings_model.clone();
            let clarification_scope = clarification_scope.clone();
            let wait_clock = wait_clock.clone();
            let turn_project_path = turn_project_path.clone();
            let conversation_id = conversation_id.clone();
            let conversation_store = conversation_store.clone();
            let storage_project_path = storage_project_path.clone();
            Arc::new(move |event: CodergenStreamEvent| {
                write_agent_trace_event(trace_path.as_deref(), &event);
                if let CodergenStreamEvent::TurnEvent(turn_event) = &event {
                    if let Some(transcript) = &transcript {
                        transcript
                            .lock()
                            .unwrap_or_else(|poison| poison.into_inner())
                            .ingest(turn_event.clone());
                    }
                    if allow_questions
                        && turn_event.kind == TurnStreamEventKind::RequestUserInputRequested
                    {
                        if let Err(error) = handle_agent_clarification_event(
                            &runner,
                            &sink_runtime,
                            turn_event,
                            &clarification_scope,
                            &wait_clock,
                            &turn_project_path,
                            &conversation_id,
                            &settings_provider,
                            &conversation_store,
                            &storage_project_path,
                        ) {
                            record_sink_error(&sink_error, error);
                            spark_agent_adapter::AgentTurnBackend::interrupt_turn(
                                &spark_agent_adapter::RustLlmAgentTurnBackend::new(),
                                &turn_project_path,
                                &conversation_id,
                            );
                        }
                    }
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
        drop(clarification_scope_guard);
        let execution = match execution {
            Ok(execution) => execution,
            Err(error) => {
                if let Some(transcript) = &transcript {
                    transcript
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner())
                        .finish(ExecutionOutcome::Failed {
                            message: error.to_string(),
                            error_code: None,
                            details: None,
                        });
                }
                return Err(RuntimeNodeError::runtime(error.to_string()));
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
            if let Some(transcript) = &transcript {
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
                transcript
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner())
                    .ingest(synthetic);
            }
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
        if let Some(transcript) = &transcript {
            let mut guard = transcript
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            guard.finish(finished_outcome);
            if let Some(error) = guard.take_error() {
                return Err(RuntimeNodeError::runtime(error));
            }
        }
        if let Some(error) = live_sink_error
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .take()
        {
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

#[allow(clippy::too_many_arguments)]
fn handle_agent_clarification_event(
    runner: &RuntimeHandlerRunner,
    runtime: &HandlerRuntime,
    turn_event: &TurnStreamEvent,
    clarification_scope: &crate::clarification::ClarificationScope,
    wait_clock: &spark_agent_adapter::HumanWaitClock,
    turn_project_path: &str,
    conversation_id: &str,
    provider: &str,
    conversation_store: &Option<Arc<spark_storage::ConversationStore>>,
    storage_project_path: &Option<String>,
) -> std::result::Result<(), String> {
    let Some(paths) = runtime.run_paths.as_ref() else {
        return Ok(());
    };
    let Some(payload) = turn_event.request_user_input.as_ref() else {
        return Ok(());
    };
    let agent_request_id = payload
        .get("request_id")
        .or_else(|| payload.get("requestId"))
        .or_else(|| payload.get("itemId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .or_else(|| {
            turn_event
                .source
                .item_id
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
        })
        .map(str::to_string);

    let expired = turn_event.status.as_deref() == Some("expired")
        || payload.get("status").and_then(Value::as_str) == Some("expired");
    if expired {
        if let Some(request_id) = agent_request_id.as_deref() {
            if clarification_scope.expire_by_agent_request_id(request_id)
                && !crate::clarification::has_active_for_run(paths)
            {
                let _ = runner.write_gate_run_status(
                    paths,
                    &runtime.run_id,
                    super::human::GateRunStatus::Running,
                );
            }
        }
        return Ok(());
    }

    let agent_request_id = agent_request_id.ok_or("Clarification requires a request ID")?;

    // A harness form is one atomic question whose reply is typed.
    let form = payload.get("form").filter(|form| form.is_object()).cloned();
    let form_question;
    let questions = match &form {
        Some(form) => {
            spark_common::forms::check_schema(&form["schema"])?;
            let message = form["message"].as_str().filter(|m| !m.trim().is_empty());
            form_question =
                [json!({"id": "form", "question": message.unwrap_or("Fill in the form.")})];
            &form_question[..]
        }
        None => payload
            .get("questions")
            .and_then(Value::as_array)
            .filter(|questions| !questions.is_empty())
            .ok_or("Clarification requires questions")?,
    };
    let mut ids = std::collections::BTreeSet::new();
    for question in questions {
        let id = question
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.trim().is_empty())
            .ok_or("Question requires an ID")?;
        if !ids.insert(id) {
            return Err("Duplicate question ID".into());
        }
        if question
            .get("question")
            .and_then(Value::as_str)
            .is_none_or(|s| s.trim().is_empty())
        {
            return Err("Question requires a prompt".into());
        }
    }

    let clarification_id = format!("{:032x}", rand::random::<u128>());
    let question_ids: Vec<(String, String)> = questions
        .iter()
        .enumerate()
        .map(|(index, question)| {
            let original_id = question["id"].as_str().unwrap().to_string();
            let question_id = format!("clarification-{clarification_id}-{index}");
            (question_id, original_id)
        })
        .collect();

    let mut metadata = BTreeMap::new();
    if let Some(thread_id) = turn_event
        .source
        .app_thread_id
        .as_deref()
        .or_else(|| payload.get("threadId").and_then(Value::as_str))
        .or_else(|| payload.get("thread_id").and_then(Value::as_str))
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        metadata.insert(
            "spark.runtime.codex_app_server.thread_id".to_string(),
            json!(thread_id),
        );
    }
    if let Some(turn_id) = turn_event
        .source
        .app_turn_id
        .as_deref()
        .or_else(|| payload.get("turnId").and_then(Value::as_str))
        .or_else(|| payload.get("turn_id").and_then(Value::as_str))
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        metadata.insert(
            "spark.runtime.codex_app_server.turn_id".to_string(),
            json!(turn_id),
        );
    }

    let wait_guard = wait_clock.pause();
    let active = crate::clarification::ActiveClarification::register(
        clarification_id.clone(),
        paths,
        crate::clarification::ClarificationDelivery {
            run_id: runtime.run_id.clone(),
            turn_project_path: turn_project_path.to_string(),
            conversation_id: conversation_id.to_string(),
            agent_request_id: agent_request_id.clone(),
            provider: provider.to_string(),
            metadata,
            is_form: form.is_some(),
            question_ids: question_ids.clone(),
            conversation_store: conversation_store.clone(),
            storage_project_path: storage_project_path.clone(),
        },
        Some(wait_guard),
    );
    if !clarification_scope.track(active) {
        return Ok(());
    }

    let emit_result: std::result::Result<(), String> = (|| {
        runner
            .write_gate_run_status(paths, &runtime.run_id, super::human::GateRunStatus::Waiting)
            .map_err(|e| e.message)?;
        for ((question_id, original_id), question) in question_ids.iter().zip(questions.iter()) {
            let options = question
                .get("options")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|option| {
                    json!({
                        "label": option["label"],
                        "value": option["label"],
                        "description": option["description"]
                    })
                })
                .collect();
            let mut event = crate::events::human_gate_pending_event(
                &runtime.run_id,
                question_id,
                &runtime.node_id,
                "",
                question["question"].as_str().unwrap(),
                None,
                options,
            );
            event.payload.extend(BTreeMap::from([
                ("origin".into(), json!("agent_clarification")),
                ("clarification_id".into(), json!(clarification_id)),
                ("agent_request_id".into(), json!(agent_request_id)),
                ("agent_question_id".into(), json!(original_id)),
                ("stage_index".into(), json!(runtime.stage_index)),
                ("attempt".into(), json!(runtime.attempt)),
                (
                    "question_type".into(),
                    json!(if form.is_some() { "FORM" } else { "FREEFORM" }),
                ),
            ]));
            if question
                .get("is_secret")
                .or_else(|| question.get("isSecret"))
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                event.payload.insert("is_secret".into(), json!(true));
            }
            if let Some(form) = &form {
                event.payload.insert("form".into(), form.clone());
            }
            runner.emit(runtime, event).map_err(|e| e.to_string())?;
        }
        Ok(())
    })();

    if let Err(error) = emit_result {
        clarification_scope.remove_by_id(&clarification_id);
        return Err(error);
    }
    Ok(())
}
