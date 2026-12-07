//! Human questions: a run tree's pending gates and clarifications, and their answers.

use attractor_core::RawRuntimeEvent;
use attractor_runtime::{PendingSubtreeGates, RunStore};
use serde_json::{json, Value};

use super::AttractorApiService;
use crate::types::{validation_error_response, HumanAnswerRequest, RuntimeRouteResponse};

impl AttractorApiService {
    pub fn list_pipeline_questions(&self, pipeline_id: &str) -> RuntimeRouteResponse {
        let store = RunStore::for_settings(&self.settings);
        match store.read_subtree_pending_gates(pipeline_id) {
            Ok(Some(entries)) => {
                let questions = entries
                    .iter()
                    .flat_map(pending_pipeline_questions)
                    .collect::<Vec<_>>();
                RuntimeRouteResponse::json(200, json!({"questions": questions}))
            }
            Ok(None) => RuntimeRouteResponse::json(404, json!({"detail": "Unknown pipeline"})),
            Err(error) => RuntimeRouteResponse::json(500, json!({"detail": error.to_string()})),
        }
    }

    pub fn answer_pipeline_question(
        &self,
        pipeline_id: &str,
        question_id: &str,
        request: HumanAnswerRequest,
    ) -> RuntimeRouteResponse {
        // Observed store: answering must notify the live publisher so the
        // waiting gate resumes and subscribers see run.question_answered.
        let store = self.observed_store();
        let entries = match store.read_subtree_pending_gates(pipeline_id) {
            Ok(Some(entries)) => entries,
            Ok(None) => {
                return RuntimeRouteResponse::json(404, json!({"detail": "Unknown pipeline"}));
            }
            Err(error) => {
                return RuntimeRouteResponse::json(500, json!({"detail": error.to_string()}));
            }
        };
        let mut own_match = None;
        let mut descendant_matches = Vec::new();
        for entry in entries {
            let matched = pending_pipeline_questions(&entry)
                .into_iter()
                .find(|question| {
                    question.get("question_id").and_then(Value::as_str) == Some(question_id)
                });
            if let Some(question) = matched {
                if entry.paths.run_id == pipeline_id {
                    own_match = Some((entry.paths, question));
                    break;
                }
                descendant_matches.push((entry.paths, question));
            }
        }
        let (target_paths, question) = if let Some(found) = own_match {
            found
        } else {
            match descendant_matches.len() {
                0 => {
                    return RuntimeRouteResponse::json(
                        404,
                        json!({"detail": "Unknown question for pipeline"}),
                    );
                }
                1 => descendant_matches
                    .pop()
                    .expect("single descendant question match"),
                _ => {
                    let owners = descendant_matches
                        .iter()
                        .map(|(paths, _)| paths.run_id.as_str())
                        .collect::<Vec<_>>()
                        .join(", ");
                    return RuntimeRouteResponse::json(
                        409,
                        json!({
                            "detail": format!(
                                "Question {question_id} is pending on multiple descendant runs ({owners}); answer on the owning pipeline_id directly."
                            )
                        }),
                    );
                }
            }
        };
        let owning_pipeline_id = target_paths.run_id.as_str();
        let answer = match (question.get("form"), &request.form) {
            (Some(form), Some(reply)) => {
                if let Err(error) = spark_common::forms::check_reply(&form["schema"], reply) {
                    return validation_error_response(error);
                }
                spark_common::forms::reply_summary(&form["schema"], reply)
            }
            (Some(_), None) => {
                return validation_error_response("This question is a form: reply with an action.");
            }
            (None, Some(_)) => {
                return validation_error_response(
                    "This question takes an answer, not a form reply.",
                );
            }
            (None, None) => request.selected_value.trim().to_string(),
        };
        let answer = answer.as_str();
        if answer.is_empty() {
            return validation_error_response("selected_value is required.");
        }
        // A gate's choices are its declared decisions: an answer naming none
        // of them is rejected and the gate keeps waiting.
        if question.get("origin").and_then(Value::as_str) != Some("agent_clarification") {
            let options = question
                .get("options")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            // Only a declared decision ID is an answer; labels and keys are display.
            let declared = options
                .iter()
                .any(|option| option.get("value").and_then(Value::as_str) == Some(answer));
            if !options.is_empty() && !declared {
                return validation_error_response(format!(
                    "{answer:?} is not one of this gate's choices."
                ));
            }
        }
        let note = Some(request.note.trim().to_string()).filter(|note| !note.is_empty());
        let mut event = attractor_runtime::human_gate_answered_event(
            owning_pipeline_id,
            question_id,
            question
                .get("node_id")
                .and_then(Value::as_str)
                .map(str::to_string),
            question
                .get("flow_name")
                .and_then(Value::as_str)
                .map(str::to_string),
            question
                .get("prompt")
                .and_then(Value::as_str)
                .map(str::to_string),
            answer.to_string(),
            note,
        );
        if let Some(reply) = &request.form {
            event.payload.insert("form_reply".to_string(), json!(reply));
        }
        if question.get("origin").and_then(Value::as_str) == Some("agent_clarification") {
            for key in [
                "origin",
                "clarification_id",
                "agent_request_id",
                "agent_question_id",
                "stage_index",
                "attempt",
            ] {
                if let Some(value) = question.get(key) {
                    event.payload.insert(key.to_string(), value.clone());
                }
            }
        }
        let result = if question.get("origin").and_then(Value::as_str)
            == Some("agent_clarification")
        {
            attractor_runtime::clarification::accept_answer(&store, &target_paths, &question, event)
        } else {
            store
                .append_event(&target_paths, event)
                .map(|_| ())
                .map_err(|e| e.to_string())
        };
        if let Err(error) = result {
            return RuntimeRouteResponse::json(409, json!({"detail": error}));
        }
        RuntimeRouteResponse::json(
            200,
            json!({"status": "accepted", "pipeline_id": owning_pipeline_id, "question_id": question_id}),
        )
    }
}

fn pending_pipeline_questions(entry: &PendingSubtreeGates) -> Vec<Value> {
    entry
        .events
        .iter()
        .filter_map(|event| pending_question_payload(event, &entry.paths.run_id))
        .filter(|question| {
            question.get("origin").and_then(Value::as_str) != Some("agent_clarification")
                || (matches!(entry.status.as_str(), "waiting" | "running")
                    && attractor_runtime::clarification::is_active(&entry.paths, question))
        })
        .collect()
}

fn pending_question_payload(event: &RawRuntimeEvent, pipeline_id: &str) -> Option<Value> {
    let question_id = event_payload_string(event, "question_id")?;
    let run_id = event_payload_string(event, "run_id").unwrap_or_else(|| event.run_id.clone());
    if run_id != pipeline_id {
        return None;
    }
    let node_id = event_payload_string(event, "node_id")
        .or_else(|| event_payload_string(event, "stage"))
        .unwrap_or_default();
    let flow_name = event_payload_string(event, "flow_name").unwrap_or_default();
    let prompt = event_payload_string(event, "prompt")
        .or_else(|| event_payload_string(event, "question"))
        .unwrap_or_default();
    let options = event
        .payload
        .get("options")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut payload = json!({
        "question_id": question_id,
        "run_id": run_id,
        "node_id": node_id,
        "flow_name": flow_name,
        "prompt": prompt,
        "options": options,
        "asked_at": event.emitted_at,
    });
    for key in [
        "origin",
        "clarification_id",
        "question_type",
        "form",
        "agent_request_id",
        "agent_question_id",
        "stage_index",
        "attempt",
    ] {
        if let Some(value) = event.payload.get(key) {
            payload[key] = value.clone();
        }
    }
    Some(payload)
}

fn event_payload_string(event: &RawRuntimeEvent, key: &str) -> Option<String> {
    event
        .payload
        .get(key)
        .and_then(value_to_string)
        .filter(|value| !value.is_empty())
}

fn value_to_string(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(value) => Some(value.trim().to_string()),
        Value::Bool(value) => Some(value.to_string()),
        Value::Number(value) => Some(value.to_string()),
        _ => None,
    }
}
