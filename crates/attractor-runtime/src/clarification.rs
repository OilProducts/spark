//! In-process liveness and delivery registry for agent-node clarifications.
//! Active entries vanish automatically when their owning node execution ends
//! or the host process exits; durable history lives in the run journal.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::Value;

use crate::{RunRootPaths, RunStore};

/// Routing and storage details needed to deliver a completed clarification
/// directly to the waiting in-process harness turn and reflect it in SQLite.
pub struct ClarificationDelivery {
    pub run_id: String,
    pub turn_project_path: String,
    pub conversation_id: String,
    pub agent_request_id: String,
    pub provider: String,
    pub metadata: BTreeMap<String, Value>,
    pub is_form: bool,
    /// Expected `(question_id, agent_question_id)` pairs for this request.
    pub question_ids: Vec<(String, String)>,
    pub conversation_store: Option<Arc<spark_storage::ConversationStore>>,
    pub storage_project_path: Option<String>,
}

struct ClarificationState {
    active: bool,
    paths: RunRootPaths,
    agent_request_id: Option<String>,
    delivery: Option<ClarificationDelivery>,
    answers: BTreeMap<String, String>,
    wait_guard: Option<spark_agent_adapter::HumanWait>,
}

struct ClarificationSlot {
    lock: Mutex<ClarificationState>,
}

type Registry = Mutex<HashMap<String, Arc<ClarificationSlot>>>;

fn registry() -> &'static Registry {
    static REGISTRY: OnceLock<Registry> = OnceLock::new();
    REGISTRY.get_or_init(Mutex::default)
}

fn remove_from_registry(id: &str, slot: &Arc<ClarificationSlot>) {
    let mut entries = registry().lock().unwrap_or_else(|p| p.into_inner());
    if entries
        .get(id)
        .is_some_and(|existing| Arc::ptr_eq(existing, slot))
    {
        entries.remove(id);
    }
}

/// Live in-process handle for one pending clarification request. Dropping it
/// clears liveness and resumes any paused node timeout clock.
pub struct ActiveClarification {
    pub id: String,
    slot: Arc<ClarificationSlot>,
}

impl ActiveClarification {
    /// Registers a standalone in-process active clarification lease without a
    /// live harness target (used by API and delegation tests).
    pub fn new(paths: &RunRootPaths) -> Result<Self, String> {
        let id = format!("{:032x}", rand::random::<u128>());
        Ok(Self::insert(id, paths.clone(), None, None))
    }

    /// Registers an active clarification bound to a live harness turn and an
    /// optional timeout-pause guard.
    pub fn register(
        id: String,
        paths: &RunRootPaths,
        delivery: ClarificationDelivery,
        wait_guard: Option<spark_agent_adapter::HumanWait>,
    ) -> Self {
        Self::insert(id, paths.clone(), Some(delivery), wait_guard)
    }

    fn insert(
        id: String,
        paths: RunRootPaths,
        delivery: Option<ClarificationDelivery>,
        wait_guard: Option<spark_agent_adapter::HumanWait>,
    ) -> Self {
        let agent_request_id = delivery.as_ref().map(|d| d.agent_request_id.clone());
        let slot = Arc::new(ClarificationSlot {
            lock: Mutex::new(ClarificationState {
                active: true,
                paths,
                agent_request_id,
                delivery,
                answers: BTreeMap::new(),
                wait_guard,
            }),
        });
        registry()
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(id.clone(), Arc::clone(&slot));
        Self { id, slot }
    }

    fn is_live(&self) -> bool {
        self.slot
            .lock
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .active
    }

    fn matches_agent_request_id(&self, agent_request_id: &str) -> bool {
        self.slot
            .lock
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .agent_request_id
            .as_deref()
            == Some(agent_request_id)
    }
}

impl Drop for ActiveClarification {
    fn drop(&mut self) {
        {
            let mut state = self.slot.lock.lock().unwrap_or_else(|p| p.into_inner());
            state.active = false;
            state.delivery = None;
            drop(state.wait_guard.take());
        }
        remove_from_registry(&self.id, &self.slot);
    }
}

struct ScopeState {
    closed: bool,
    entries: Vec<ActiveClarification>,
}

/// Cloneable handle for tracking active clarifications created during one
/// agent-node execution. Dropping its paired [`ClarificationScopeGuard`]
/// deactivates every remaining entry immediately.
#[derive(Clone)]
pub(crate) struct ClarificationScope {
    state: Arc<Mutex<ScopeState>>,
}

/// Execution-scoped guard that clears all tracked clarifications on drop.
pub(crate) struct ClarificationScopeGuard {
    state: Arc<Mutex<ScopeState>>,
}

impl ClarificationScope {
    pub(crate) fn new() -> (Self, ClarificationScopeGuard) {
        let state = Arc::new(Mutex::new(ScopeState {
            closed: false,
            entries: Vec::new(),
        }));
        (
            Self {
                state: Arc::clone(&state),
            },
            ClarificationScopeGuard { state },
        )
    }

    /// Attaches an active clarification to this execution scope. Returns
    /// `false` (and immediately drops `entry`) if the scope has already closed.
    pub(crate) fn track(&self, entry: ActiveClarification) -> bool {
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if guard.closed {
            drop(guard);
            drop(entry);
            return false;
        }
        guard.entries.retain(ActiveClarification::is_live);
        guard.entries.push(entry);
        true
    }

    pub(crate) fn has_active(&self) -> bool {
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        guard.entries.retain(ActiveClarification::is_live);
        !guard.entries.is_empty()
    }

    /// Deactivates and removes the tracked clarification with `clarification_id`.
    pub(crate) fn remove_by_id(&self, clarification_id: &str) {
        let removed = {
            let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            let mut removed = Vec::new();
            let mut idx = 0;
            while idx < guard.entries.len() {
                if guard.entries[idx].id == clarification_id {
                    removed.push(guard.entries.swap_remove(idx));
                } else {
                    idx += 1;
                }
            }
            removed
        };
        drop(removed);
    }

    /// Deactivates and removes any tracked clarification matching
    /// `agent_request_id` (e.g. when ACP expires a form). Returns `true` if
    /// one was active and removed.
    pub(crate) fn expire_by_agent_request_id(&self, agent_request_id: &str) -> bool {
        let removed = {
            let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            let mut removed = Vec::new();
            let mut idx = 0;
            while idx < guard.entries.len() {
                if guard.entries[idx].matches_agent_request_id(agent_request_id) {
                    removed.push(guard.entries.swap_remove(idx));
                } else {
                    idx += 1;
                }
            }
            removed
        };
        let was_active = removed.iter().any(ActiveClarification::is_live);
        drop(removed);
        was_active
    }
}

impl Drop for ClarificationScopeGuard {
    fn drop(&mut self) {
        let drained = {
            let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            guard.closed = true;
            std::mem::take(&mut guard.entries)
        };
        drop(drained);
    }
}

pub fn is_active(paths: &RunRootPaths, question: &Value) -> bool {
    let Some(id) = question.get("clarification_id").and_then(Value::as_str) else {
        return false;
    };
    let slot = {
        let entries = registry().lock().unwrap_or_else(|p| p.into_inner());
        entries.get(id).cloned()
    };
    let Some(slot) = slot else {
        return false;
    };
    let state = slot.lock.lock().unwrap_or_else(|p| p.into_inner());
    state.active && state.paths.root == paths.root
}

/// Whether any live clarification remains active on `paths`.
pub fn has_active_for_run(paths: &RunRootPaths) -> bool {
    let slots: Vec<Arc<ClarificationSlot>> = {
        let entries = registry().lock().unwrap_or_else(|p| p.into_inner());
        entries.values().cloned().collect()
    };
    slots.into_iter().any(|slot| {
        let state = slot.lock.lock().unwrap_or_else(|p| p.into_inner());
        state.active && state.paths.root == paths.root
    })
}

/// Serialize submissions per clarification, verify liveness and journal state
/// under the in-process lock, append `InterviewCompleted`, and — once all
/// sub-questions for the request have answers (or immediately for a form) —
/// update the SQLite `run_node` transcript, restore run status if idle,
/// resume the node timeout clock, and wake the live harness in-process.
pub fn accept_answer(
    store: &RunStore,
    paths: &RunRootPaths,
    question: &Value,
    event: attractor_core::RawRuntimeEvent,
) -> Result<(), String> {
    let id = question
        .get("clarification_id")
        .and_then(Value::as_str)
        .ok_or("Missing clarification identity")?;
    let slot = {
        let entries = registry().lock().unwrap_or_else(|p| p.into_inner());
        entries.get(id).cloned()
    }
    .ok_or("Clarification is no longer active")?;

    let ready_to_deliver = {
        let mut state = slot.lock.lock().unwrap_or_else(|p| p.into_inner());
        if !state.active || state.paths.root != paths.root {
            return Err("Clarification is no longer active".into());
        }
        let status = crate::read_run_record(paths)
            .map_err(|e| e.to_string())?
            .map(|r| crate::records::normalize_run_status(&r.status))
            .unwrap_or_default();
        if !matches!(status.as_str(), "running" | "waiting") {
            return Err("Run is not accepting answers".into());
        }
        let events = crate::read_raw_events(paths).map_err(|e| e.to_string())?;
        if events.iter().any(|e| {
            e.event_type == "InterviewCompleted"
                && e.payload.get("question_id") == question.get("question_id")
        }) {
            return Err("Question already answered".into());
        }
        let form_reply = event
            .payload
            .get("form_reply")
            .cloned()
            .map(serde_json::from_value::<spark_common::forms::FormReply>)
            .transpose()
            .map_err(|e| e.to_string())?;
        if state.delivery.as_ref().is_some_and(|d| d.is_form) && form_reply.is_none() {
            return Err("Missing form reply".into());
        }
        let answer_text = event
            .payload
            .get("answer")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let agent_question_id = question
            .get("agent_question_id")
            .and_then(Value::as_str)
            .map(str::to_string);

        store
            .append_event(paths, event)
            .map(|_| ())
            .map_err(|e| e.to_string())?;

        if let Some(is_form) = state.delivery.as_ref().map(|d| d.is_form) {
            if is_form {
                let reply = form_reply.expect("checked above");
                state.active = false;
                let delivery = state.delivery.take().expect("delivery checked above");
                let wait_guard = state.wait_guard.take();
                Some((delivery, wait_guard, BTreeMap::new(), Some(reply)))
            } else {
                if let Some(original_id) = agent_question_id {
                    state.answers.insert(original_id, answer_text);
                }
                let all_answered = state
                    .delivery
                    .as_ref()
                    .expect("delivery checked above")
                    .question_ids
                    .iter()
                    .all(|(_, original_id)| state.answers.contains_key(original_id));
                if all_answered {
                    state.active = false;
                    let delivery = state.delivery.take().expect("delivery checked above");
                    let wait_guard = state.wait_guard.take();
                    let answers = std::mem::take(&mut state.answers);
                    Some((delivery, wait_guard, answers, None))
                } else {
                    None
                }
            }
        } else {
            None
        }
    };

    if let Some((delivery, wait_guard, answers, form_reply)) = ready_to_deliver {
        remove_from_registry(id, &slot);

        // Reflect answered state on the node's SQLite transcript conversation
        // before waking the harness so the transcript UI updates cleanly.
        if let (Some(conversation_store), Some(storage_project_path)) = (
            delivery.conversation_store.as_ref(),
            delivery.storage_project_path.as_deref(),
        ) {
            let repository =
                spark_storage::ConversationRepository::new(Arc::clone(conversation_store));
            if let Err(error) = repository.answer_run_node_question(
                &delivery.conversation_id,
                storage_project_path,
                &delivery.agent_request_id,
                &answers,
                form_reply.as_ref(),
            ) {
                eprintln!(
                    "failed to record clarification answer on run_node transcript ({}): {error}",
                    delivery.conversation_id
                );
            }
        }

        // Restore run status before waking the harness so a subsequent round
        // of questions from the resumed turn cannot race with this transition.
        if !has_active_for_run(paths) {
            if let Err(error) = restore_run_running_after_wait(store, paths) {
                eprintln!(
                    "failed to restore run {} to running after clarification: {error}",
                    delivery.run_id
                );
            }
        }

        // Resume the node timeout clock before waking the harness.
        drop(wait_guard);

        // Wake Codex, Claude Code, or ACP immediately in-process.
        let answer_request = spark_agent_adapter::AgentRequestUserInputAnswerRequest {
            conversation_id: delivery.conversation_id.clone(),
            project_path: delivery.turn_project_path.clone(),
            request_id: delivery.agent_request_id.clone(),
            assistant_turn_id: "response".to_string(),
            answers,
            form: form_reply,
            request_user_input: None,
            history: Vec::new(),
            provider: Some(delivery.provider.clone()),
            model: None,
            reasoning_effort: None,
            chat_mode: Some("agent".to_string()),
            metadata: delivery.metadata.clone(),
        };
        match spark_agent_adapter::AgentTurnBackend::answer_request_user_input(
            &spark_agent_adapter::RustLlmAgentTurnBackend::new(),
            answer_request,
        ) {
            Ok(output) if output.thread_resume_failure.is_none() => {}
            Ok(output) => {
                eprintln!(
                    "live harness did not accept clarification answer for {}: {:?}",
                    delivery.agent_request_id, output.thread_resume_failure
                );
            }
            Err(error) => {
                eprintln!(
                    "failed to deliver clarification answer for {}: {error:?}",
                    delivery.agent_request_id
                );
            }
        }
    }

    Ok(())
}

fn restore_run_running_after_wait(store: &RunStore, paths: &RunRootPaths) -> Result<(), String> {
    let _lock = crate::records::lock_run_record(paths).map_err(|e| e.to_string())?;
    let Some(mut record) = crate::records::read_run_record(paths).map_err(|e| e.to_string())?
    else {
        return Ok(());
    };
    let current = crate::records::normalize_run_status(&record.status);
    if matches!(
        current.as_str(),
        "cancel_requested" | "canceled" | "completed" | "failed"
    ) {
        return Ok(());
    }
    crate::records::mark_record_running_after_wait(&mut record);
    store
        .write_run_record(paths, &record)
        .map_err(|e| e.to_string())
}

/// The run owner's answers to agents' questions, oldest first, read from the
/// run's journal. Only the question and answer records are read, never the
/// asking agent's transcript, so isolated nodes see the amendment and nothing
/// else. A form's answer is its structured reply; the labels and descriptions
/// of the fields and choices it answered come from the asked form's schema, as
/// question data. Selected FREEFORM option descriptions come from the asked
/// question's options, also as question data. Secret-marked questions
/// (`is_secret` / `isSecret`) are excluded from replay, and forms cannot ask
/// for secrets (`spark_common::forms::check_schema`). Unanswered questions
/// have no answer record and so never appear.
pub fn owner_answers(
    paths: &RunRootPaths,
) -> Result<Vec<spark_agent_adapter::OwnerClarification>, String> {
    let events = crate::read_raw_events(paths).map_err(|e| e.to_string())?;
    let clarification = |event: &&attractor_core::RawRuntimeEvent, kind: &str| {
        event.event_type == kind
            && event.payload.get("origin").and_then(Value::as_str) == Some("agent_clarification")
    };
    let is_secret = |payload: &std::collections::BTreeMap<String, Value>| {
        payload
            .get("is_secret")
            .or_else(|| payload.get("isSecret"))
            .and_then(Value::as_bool)
            .unwrap_or(false)
    };
    let asked_by_id = events
        .iter()
        .filter(|event| clarification(event, "human_gate"))
        .filter_map(|event| Some((event.payload.get("question_id")?.as_str()?, &event.payload)))
        .collect::<std::collections::HashMap<_, _>>();
    let mut answers = Vec::new();
    for event in events
        .iter()
        .filter(|event| clarification(event, "InterviewCompleted"))
    {
        let asked = event
            .payload
            .get("question_id")
            .and_then(Value::as_str)
            .and_then(|id| asked_by_id.get(id))
            .copied();
        if is_secret(&event.payload) || asked.is_some_and(is_secret) {
            continue;
        }
        let text = |key: &str| {
            let value = event.payload.get(key).and_then(Value::as_str);
            value.unwrap_or_default().trim().to_string()
        };
        let reply = event.payload.get("form_reply");
        let answer_text = text("answer");
        let form_fields = match (reply, asked.and_then(|payload| payload.get("form"))) {
            (Some(reply), Some(form)) => spark_common::forms::reply_labels(
                &form["schema"],
                &serde_json::from_value(reply.clone()).map_err(|e| e.to_string())?,
            ),
            _ => Default::default(),
        };
        let selected_option_description = if reply.is_none() {
            asked
                .and_then(|payload| payload.get("options"))
                .and_then(Value::as_array)
                .and_then(|options| {
                    options.iter().find_map(|option| {
                        let matches_value = option
                            .get("value")
                            .and_then(Value::as_str)
                            .is_some_and(|v| v.trim() == answer_text);
                        let matches_label = option
                            .get("label")
                            .and_then(Value::as_str)
                            .is_some_and(|l| l.trim() == answer_text);
                        (matches_value || matches_label)
                            .then(|| {
                                option
                                    .get("description")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|desc| !desc.is_empty())
                                    .map(str::to_string)
                            })
                            .flatten()
                    })
                })
                .unwrap_or_default()
        } else {
            String::new()
        };
        answers.push(spark_agent_adapter::OwnerClarification {
            question: text("question"),
            selected_option_description,
            form_fields,
            answer: reply.cloned().unwrap_or_else(|| Value::String(answer_text)),
            note: text("note"),
        });
    }
    Ok(answers)
}
