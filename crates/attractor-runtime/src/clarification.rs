//! Durable questions use a process-held lock as their live-session boundary.
//! Locks vanish on executor death; journal history deliberately does not.
use std::fs::{File, OpenOptions};

use serde_json::Value;

use crate::{RunRootPaths, RunStore};

pub struct ActiveClarification {
    pub id: String,
    lease: File,
    paths: RunRootPaths,
}

fn open_lock(paths: &RunRootPaths, id: &str, suffix: &str) -> Result<File, String> {
    if id.len() != 32 || !id.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err("Invalid clarification identity".into());
    }
    let directory = paths.root.join("clarifications");
    std::fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(directory.join(format!("{id}.{suffix}")))
        .map_err(|e| e.to_string())
}

impl ActiveClarification {
    pub fn new(paths: &RunRootPaths) -> Result<Self, String> {
        let id = format!("{:032x}", rand::random::<u128>());
        let lease = open_lock(paths, &id, "active")?;
        lease.lock().map_err(|e| e.to_string())?;
        Ok(Self {
            id,
            lease,
            paths: paths.clone(),
        })
    }
}

impl Drop for ActiveClarification {
    fn drop(&mut self) {
        // Finish any accepted submission before invalidating the request.
        if let Ok(lock) = open_lock(&self.paths, &self.id, "answers") {
            if lock.lock().is_ok() {
                let _ = self.lease.unlock();
            }
        }
    }
}

pub fn is_active(paths: &RunRootPaths, question: &Value) -> bool {
    let Some(id) = question.get("clarification_id").and_then(Value::as_str) else {
        return false;
    };
    let Ok(file) = open_lock(paths, id, "active") else {
        return false;
    };
    matches!(file.try_lock(), Err(std::fs::TryLockError::WouldBlock))
}

/// Serialize submissions, then recheck the journal under the lock. An accepted
/// answer is immutable even across concurrent HTTP requests and processes.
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
    let lock = open_lock(paths, id, "answers")?;
    lock.lock().map_err(|e| e.to_string())?;
    if !is_active(paths, question) {
        return Err("Clarification is no longer active".into());
    }
    let status = crate::read_run_record(paths)
        .map_err(|e| e.to_string())?
        .map(|r| r.status)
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
    store
        .append_event(paths, event)
        .map(|_| ())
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
