//! Human input: `wait.human` gates, the interviewer that answers them, and
//! agent clarification questions, all answered through the run journal.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::Ordering;
use std::sync::Arc;

use attractor_core::{ContextMap, FailureKind, Outcome};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{HandlerRuntime, RuntimeHandlerRunner};
use crate::events::{interview_completed_event, interview_started_event};
use crate::executor::RuntimeNodeError;
use crate::paths::RunRootPaths;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HumanOption {
    pub label: String,
    pub value: String,
    pub key: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HumanQuestion {
    pub text: String,
    pub stage: String,
    pub options: Vec<HumanOption>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HumanAnswer {
    #[serde(default)]
    pub value: String,
    #[serde(default)]
    pub selected_values: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_option: Option<HumanOption>,
    #[serde(default)]
    pub text: String,
    /// Free-text note the human attached to their selection; propagated to
    /// downstream nodes as `human.gate.note`, never used for route matching.
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub skipped: bool,
}

impl HumanAnswer {
    pub fn selected(value: impl Into<String>) -> Self {
        Self {
            selected_values: vec![value.into()],
            ..Self::default()
        }
    }

    pub fn skipped() -> Self {
        Self {
            value: "skipped".to_string(),
            skipped: true,
            ..Self::default()
        }
    }
}

pub trait Interviewer {
    fn ask(&mut self, question: HumanQuestion) -> HumanAnswer;
}

#[derive(Debug, Clone, Default)]
pub struct QueueInterviewer {
    answers: VecDeque<HumanAnswer>,
}

impl QueueInterviewer {
    pub fn new(answers: impl IntoIterator<Item = HumanAnswer>) -> Self {
        Self {
            answers: answers.into_iter().collect(),
        }
    }
}

impl Interviewer for QueueInterviewer {
    fn ask(&mut self, _question: HumanQuestion) -> HumanAnswer {
        self.answers
            .pop_front()
            .unwrap_or_else(HumanAnswer::skipped)
    }
}

impl RuntimeHandlerRunner {
    pub(super) fn start_agent_clarification(
        &self,
        runtime: &HandlerRuntime,
        params: Value,
        interrupted: Arc<std::sync::atomic::AtomicBool>,
    ) -> std::result::Result<spark_agent_adapter::codergen::ClarificationPoll, String> {
        use spark_agent_adapter::codergen::ClarificationReply;
        let paths = runtime
            .run_paths
            .clone()
            .ok_or("Clarification requires run storage")?;
        // A harness form is one atomic question whose reply is typed.
        let form = params.get("form").filter(|form| form.is_object()).cloned();
        let form_question;
        let questions = match &form {
            Some(form) => {
                spark_common::forms::check_schema(&form["schema"])?;
                let message = form["message"].as_str().filter(|m| !m.trim().is_empty());
                form_question =
                    [json!({"id": "form", "question": message.unwrap_or("Fill in the form.")})];
                &form_question[..]
            }
            None => params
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
        let active = crate::clarification::ActiveClarification::new(&paths)?;
        let mut question_ids = Vec::new();
        self.write_gate_run_status(&paths, &runtime.run_id, GateRunStatus::Waiting)
            .map_err(|e| e.message)?;
        for (index, question) in questions.iter().enumerate() {
            let original_id = question["id"].as_str().unwrap().to_string();
            let question_id = format!("clarification-{}-{index}", active.id);
            let options = question.get("options").and_then(Value::as_array).into_iter().flatten()
                .map(|option| json!({"label": option["label"], "value": option["label"], "description": option["description"]})).collect();
            let mut event = crate::events::human_gate_pending_event(
                &runtime.run_id,
                &question_id,
                &runtime.node_id,
                "",
                question["question"].as_str().unwrap(),
                None,
                options,
            );
            event.payload.extend(BTreeMap::from([
                ("origin".into(), json!("agent_clarification")),
                ("clarification_id".into(), json!(active.id)),
                (
                    "agent_request_id".into(),
                    params["agent_request_id"].clone(),
                ),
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
            self.emit(runtime, event).map_err(|e| e.to_string())?;
            question_ids.push((question_id, original_id));
        }
        let runner = self.clone();
        let runtime = runtime.clone();
        Ok(Box::new(move || {
            let _keep_alive = &active;
            let status = crate::records::read_run_record(&paths)
                .map_err(|e| e.to_string())?
                .map(|r| crate::records::normalize_run_status(&r.status))
                .unwrap_or_default();
            if !matches!(status.as_str(), "waiting" | "running") {
                interrupted.store(true, std::sync::atomic::Ordering::Relaxed);
                return Err(format!("Run {status} while waiting for clarification"));
            }
            let events = crate::events::read_raw_events(&paths).map_err(|e| e.to_string())?;
            let reply = if form.is_some() {
                let Some(reply) = events.iter().find_map(|event| {
                    (event.event_type == "InterviewCompleted"
                        && event.payload.get("question_id").and_then(Value::as_str)
                            == Some(question_ids[0].0.as_str()))
                    .then(|| event.payload.get("form_reply").cloned())
                    .flatten()
                }) else {
                    return Ok(None);
                };
                ClarificationReply::Form(serde_json::from_value(reply).map_err(|e| e.to_string())?)
            } else {
                let answers: BTreeMap<String, String> = question_ids
                    .iter()
                    .filter_map(|(id, original)| {
                        gate_answer_in(events.iter(), id)
                            .map(|(answer, _)| (original.clone(), answer))
                    })
                    .collect();
                if answers.len() != question_ids.len() {
                    return Ok(None);
                }
                ClarificationReply::Answers(answers)
            };
            let still_waiting = events.iter().any(|event| {
                event.event_type == "human_gate"
                    && event.payload.get("origin").and_then(Value::as_str)
                        == Some("agent_clarification")
                    && event
                        .payload
                        .get("question_id")
                        .and_then(Value::as_str)
                        .is_some_and(|id| gate_answer_in(events.iter(), id).is_none())
                    && crate::clarification::is_active(&paths, &json!(event.payload))
            });
            if !still_waiting {
                runner
                    .write_gate_run_status(&paths, &runtime.run_id, GateRunStatus::Running)
                    .map_err(|e| e.message)?;
            }
            Ok(Some(reply))
        }))
    }

    pub(super) fn execute_human(
        &self,
        runtime: HandlerRuntime,
    ) -> std::result::Result<Outcome, RuntimeNodeError> {
        // The choices are the gate's declared decisions; labels are display.
        let choices = runtime
            .outgoing_edges
            .iter()
            .map(|edge| {
                let label = edge.display_label().to_string();
                Choice {
                    key: parse_accelerator_key(&label),
                    label,
                    decision: edge.decision.clone(),
                }
            })
            .collect::<Vec<_>>();
        let question_text = if runtime.prompt.trim().is_empty() {
            "Choose next route".to_string()
        } else {
            runtime.prompt.clone()
        };
        let details = human_gate_details(&runtime);
        let question = HumanQuestion {
            text: question_text.clone(),
            stage: runtime.node_id.clone(),
            options: choices.iter().map(Choice::option).collect(),
        };

        self.emit(
            &runtime,
            interview_started_event(&runtime.run_id, &runtime.node_id, &question_text),
        )
        .map_err(|error| RuntimeNodeError::runtime(error.to_string()))?;
        let answer = self
            .interviewer
            .lock()
            .map_err(|_| RuntimeNodeError::runtime("interviewer lock poisoned"))?
            .ask(question);
        let mut selected = select_choice(&answer, &choices).map(|choice| (choice, answer.note));
        // Absent, skipped or invalid answers leave the gate waiting.
        if selected.is_none() && self.human_gate_blocking && runtime.run_paths.is_some() {
            match self.wait_for_human_gate_answer(&runtime, &question_text, details, &choices)? {
                HumanGateWaitResult::Answered(choice, note) => selected = Some((choice, note)),
                HumanGateWaitResult::Interrupted(outcome) => return Ok(outcome),
            }
        }
        let Some((selected, note)) = selected else {
            // Nothing can deliver an answer to this gate: an execution
            // error, never a decision.
            return Ok(Outcome::error(
                FailureKind::Runtime,
                "human gate received no valid answer and cannot wait for one",
                Some(false),
            ));
        };
        self.emit_transcript_event(
            &runtime,
            interview_completed_event(
                &runtime.run_id,
                &runtime.node_id,
                &question_text,
                selected.label.clone(),
                "accepted",
            ),
        )
        .map_err(|error| RuntimeNodeError::runtime(error.to_string()))?;
        // Always write the note key so a note from an earlier gate cannot
        // leak past a later gate answered without one.
        let note = note.trim();
        let context_updates = ContextMap::from([
            ("human.gate.selected".to_string(), json!(selected.decision)),
            ("human.gate.label".to_string(), json!(selected.label)),
            ("human.gate.note".to_string(), json!(note)),
        ]);
        // The gate's response is the answer, so a result read from it says what was chosen.
        let raw_response_text = if note.is_empty() {
            selected.label.clone()
        } else {
            format!("{}\n\n{note}", selected.label)
        };
        Ok(Outcome {
            context_updates,
            notes: note.to_string(),
            raw_response_text,
            ..Outcome::completed(selected.decision)
        })
    }

    /// Publishes the pending question, marks the run `waiting`, and polls the
    /// journal until the answer route records an InterviewCompleted for this
    /// question — or a persisted cancel request interrupts the wait.
    fn wait_for_human_gate_answer(
        &self,
        runtime: &HandlerRuntime,
        question_text: &str,
        details: Option<String>,
        choices: &[Choice],
    ) -> std::result::Result<HumanGateWaitResult, RuntimeNodeError> {
        let paths = runtime
            .run_paths
            .clone()
            .ok_or_else(|| RuntimeNodeError::runtime("human gate wait requires run paths"))?;
        let question_id = format!("{}-{}", runtime.node_id, runtime.stage_index);
        let flow_name = crate::records::read_run_record(&paths)
            .ok()
            .flatten()
            .map(|record| record.flow_name)
            .unwrap_or_default();
        let options = choices
            .iter()
            .map(|choice| json!(choice.option()))
            .collect::<Vec<_>>();
        self.emit(
            runtime,
            crate::events::human_gate_pending_event(
                &runtime.run_id,
                &question_id,
                &runtime.node_id,
                &flow_name,
                question_text,
                details,
                options,
            ),
        )
        .map_err(|error| RuntimeNodeError::runtime(error.to_string()))?;
        self.write_gate_run_status(&paths, &runtime.run_id, GateRunStatus::Waiting)?;

        // Incremental answer scan: the first pass reads the whole journal
        // (a resumed gate may find its answer already recorded); afterwards
        // each 250 ms poll parses only bytes appended since the last poll,
        // so an unanswered gate costs nothing while it blocks — and gates
        // block until answered, by design.
        let mut scan_offset: Option<u64> = None;
        loop {
            // Answers naming no declared decision are rejected and skipped;
            // the gate keeps waiting.
            let answer = match scan_offset {
                None => {
                    scan_offset = Some(events_length(&paths));
                    crate::events::read_raw_events(&paths)
                        .ok()
                        .and_then(|events| {
                            valid_gate_answer(events.iter().rev(), &question_id, choices)
                        })
                }
                Some(offset) => match crate::events::read_raw_events_after(&paths, offset) {
                    Ok(Some((appended, consumed))) => {
                        scan_offset = Some(consumed);
                        valid_gate_answer(appended.iter(), &question_id, choices)
                    }
                    // Shrunk or unreadable log: rescan from scratch next poll.
                    _ => {
                        scan_offset = None;
                        None
                    }
                },
            };
            if let Some((choice, note)) = answer {
                self.write_gate_run_status(&paths, &runtime.run_id, GateRunStatus::Running)?;
                return Ok(HumanGateWaitResult::Answered(choice, note));
            }
            if runtime.canceled_by_owner() {
                runtime.interrupted.store(true, Ordering::SeqCst);
                return Ok(HumanGateWaitResult::Interrupted(Outcome::error(
                    FailureKind::Runtime,
                    "Branch canceled by its fork while waiting for human input",
                    Some(false),
                )));
            }
            let status = crate::records::read_run_record(&paths)
                .ok()
                .flatten()
                .map(|record| crate::records::normalize_run_status(&record.status))
                .unwrap_or_default();
            if matches!(status.as_str(), "cancel_requested" | "canceled") {
                // Fail non-retryably; the executor's post-stage control
                // poll then finalizes the run as canceled.
                runtime.interrupted.store(true, Ordering::SeqCst);
                return Ok(HumanGateWaitResult::Interrupted(Outcome::error(
                    FailureKind::Runtime,
                    "Run cancel requested while waiting for human input",
                    Some(false),
                )));
            }
            std::thread::sleep(std::time::Duration::from_millis(
                HUMAN_GATE_POLL_INTERVAL_MS,
            ));
        }
    }

    fn write_gate_run_status(
        &self,
        paths: &RunRootPaths,
        run_id: &str,
        status: GateRunStatus,
    ) -> std::result::Result<(), RuntimeNodeError> {
        let _lock = crate::records::lock_run_record(paths)
            .map_err(|error| RuntimeNodeError::runtime(error.to_string()))?;
        let Some(mut record) = crate::records::read_run_record(paths)
            .map_err(|error| RuntimeNodeError::runtime(error.to_string()))?
        else {
            return Ok(());
        };
        // Never clobber an in-flight control request or an ended run with a
        // gate transition.
        let current = crate::records::normalize_run_status(&record.status);
        if matches!(
            current.as_str(),
            "cancel_requested" | "canceled" | "completed" | "failed"
        ) {
            return Ok(());
        }
        match status {
            GateRunStatus::Waiting => crate::records::mark_record_waiting(&mut record),
            GateRunStatus::Running => crate::records::mark_record_running_after_wait(&mut record),
        }
        crate::records::write_run_record(paths, &record)
            .map_err(|error| RuntimeNodeError::runtime(error.to_string()))?;
        if let Some(observer) = &self.run_event_observer {
            observer(run_id);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Choice {
    key: String,
    label: String,
    decision: String,
}

impl Choice {
    /// The published option: its value is the decision ID.
    fn option(&self) -> HumanOption {
        HumanOption {
            label: self.label.clone(),
            value: self.decision.clone(),
            key: self.key.clone(),
        }
    }
}

/// Presents what the reviewer is deciding on: the user-space context the
/// immediately preceding node produced, recorded by the runtime for every
/// node. Generic — no flow declarations involved.
fn human_gate_details(runtime: &HandlerRuntime) -> Option<String> {
    let updates = runtime
        .context
        .get(crate::context::RUNTIME_LAST_NODE_UPDATES_KEY)
        .and_then(Value::as_object)?;
    let sections = updates
        .iter()
        .filter_map(|(key, value)| {
            let text = match value {
                Value::String(text) => text.clone(),
                Value::Null => return None,
                other => serde_json::to_string_pretty(other).ok()?,
            };
            let text = text.trim().to_string();
            if text.is_empty() {
                return None;
            }
            let heading = key.strip_prefix("context.").unwrap_or(key);
            Some(format!("### {heading}\n\n{text}"))
        })
        .collect::<Vec<_>>();
    (!sections.is_empty()).then(|| sections.join("\n\n"))
}

const HUMAN_GATE_POLL_INTERVAL_MS: u64 = 250;

enum HumanGateWaitResult {
    Answered(Choice, String),
    Interrupted(Outcome),
}

enum GateRunStatus {
    Waiting,
    Running,
}

fn events_length(paths: &RunRootPaths) -> u64 {
    std::fs::metadata(paths.events_jsonl())
        .map(|metadata| metadata.len())
        .unwrap_or(0)
}

/// The first answer to `question_id` in `events` that names a declared choice.
fn valid_gate_answer<'a>(
    events: impl Iterator<Item = &'a attractor_core::RawRuntimeEvent>,
    question_id: &str,
    choices: &[Choice],
) -> Option<(Choice, String)> {
    let mut events = events;
    std::iter::from_fn(|| gate_answer_in(&mut events, question_id)).find_map(|(answer, note)| {
        select_choice(&HumanAnswer::selected(answer), choices).map(|choice| (choice, note))
    })
}

/// Latest-first scan for a completed answer to `question_id`; callers pass
/// events in the priority order they want (full history newest-first, or an
/// appended batch in arrival order).
fn gate_answer_in<'a>(
    events: impl Iterator<Item = &'a attractor_core::RawRuntimeEvent>,
    question_id: &str,
) -> Option<(String, String)> {
    let mut events = events;
    events.find_map(|event| {
        if event.event_type != "InterviewCompleted" {
            return None;
        }
        if event.payload.get("question_id").and_then(Value::as_str) != Some(question_id) {
            return None;
        }
        let answer = event
            .payload
            .get("answer")
            .and_then(Value::as_str)
            .map(str::to_string)?;
        let note = event
            .payload
            .get("note")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string();
        Some((answer, note))
    })
}

/// The declared decision an answer names. Only exact decision IDs count:
/// labels and accelerator keys are display, translated to the decision by
/// the UI before submission, so a label can never capture another decision.
fn select_choice(answer: &HumanAnswer, choices: &[Choice]) -> Option<Choice> {
    let mut tokens = answer
        .selected_values
        .iter()
        .filter_map(|value| trimmed_nonempty(value))
        .collect::<Vec<_>>();
    if let Some(option) = &answer.selected_option {
        tokens.extend(trimmed_nonempty(&option.value));
    }
    tokens.extend(trimmed_nonempty(&answer.text));
    tokens.extend(trimmed_nonempty(&answer.value));
    tokens
        .iter()
        .find_map(|token| choices.iter().find(|choice| choice.decision == *token))
        .cloned()
}

fn trimmed_nonempty(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_string())
}

fn parse_accelerator_key(label: &str) -> String {
    let text = label.trim();
    if text.is_empty() {
        return String::new();
    }
    if text.starts_with('[') {
        if let Some(index) = text.find(']') {
            let inside = text[1..index].trim();
            if let Some(ch) = inside.chars().next() {
                return ch.to_ascii_uppercase().to_string();
            }
        }
    }
    let chars = text.chars().collect::<Vec<_>>();
    if chars.len() >= 2 && chars[0].is_ascii_alphanumeric() && chars[1] == ')' {
        return chars[0].to_ascii_uppercase().to_string();
    }
    if chars.len() >= 3 && chars[0].is_ascii_alphanumeric() {
        let mut index = 1;
        while index < chars.len() && chars[index] == ' ' {
            index += 1;
        }
        if index < chars.len() && chars[index] == '-' {
            return chars[0].to_ascii_uppercase().to_string();
        }
    }
    text.chars()
        .next()
        .map(|ch| ch.to_ascii_uppercase().to_string())
        .unwrap_or_default()
}
