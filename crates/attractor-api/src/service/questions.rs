//! Human questions: a run tree's pending gates and clarifications, and their answers.

use attractor_core::RawRuntimeEvent;
use attractor_runtime::{RunBundle, RunStore};
use serde_json::{json, Value};

use super::AttractorApiService;
use crate::types::{validation_error_response, HumanAnswerRequest, RuntimeRouteResponse};

impl AttractorApiService {
    pub fn list_pipeline_questions(&self, pipeline_id: &str) -> RuntimeRouteResponse {
        let store = RunStore::for_settings(&self.settings);
        match store.read_run_bundle(pipeline_id) {
            Ok(Some(bundle)) => {
                let mut questions = pending_pipeline_questions(&bundle);
                match collect_descendant_run_bundles(&store, pipeline_id) {
                    Ok(descendants) => {
                        for child in descendants {
                            questions.extend(pending_pipeline_questions(&child));
                        }
                    }
                    Err(error) => {
                        return RuntimeRouteResponse::json(
                            500,
                            json!({"detail": error.to_string()}),
                        )
                    }
                }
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
        let bundle = match store.read_run_bundle(pipeline_id) {
            Ok(Some(bundle)) => bundle,
            Ok(None) => {
                return RuntimeRouteResponse::json(404, json!({"detail": "Unknown pipeline"}));
            }
            Err(error) => {
                return RuntimeRouteResponse::json(500, json!({"detail": error.to_string()}));
            }
        };
        let (target_bundle, question) = if let Some(question) = pending_pipeline_questions(&bundle)
            .into_iter()
            .find(|question| {
                question.get("question_id").and_then(Value::as_str) == Some(question_id)
            }) {
            (bundle, question)
        } else {
            let descendants = match collect_descendant_run_bundles(&store, pipeline_id) {
                Ok(descendants) => descendants,
                Err(error) => {
                    return RuntimeRouteResponse::json(500, json!({"detail": error.to_string()}));
                }
            };
            let mut matches = descendants
                .into_iter()
                .filter_map(|child| {
                    let question =
                        pending_pipeline_questions(&child)
                            .into_iter()
                            .find(|question| {
                                question.get("question_id").and_then(Value::as_str)
                                    == Some(question_id)
                            })?;
                    Some((child, question))
                })
                .collect::<Vec<_>>();
            match matches.len() {
                0 => {
                    return RuntimeRouteResponse::json(
                        404,
                        json!({"detail": "Unknown question for pipeline"}),
                    );
                }
                1 => matches.pop().expect("single descendant question match"),
                _ => {
                    let owners = matches
                        .iter()
                        .map(|(child, _)| child.paths.run_id.as_str())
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
        let owning_pipeline_id = target_bundle.paths.run_id.as_str();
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
        let result =
            if question.get("origin").and_then(Value::as_str) == Some("agent_clarification") {
                attractor_runtime::clarification::accept_answer(
                    &store,
                    &target_bundle.paths,
                    &question,
                    event,
                )
            } else {
                store
                    .append_event(&target_bundle.paths, event)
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

fn collect_descendant_run_bundles(
    store: &RunStore,
    pipeline_id: &str,
) -> std::result::Result<Vec<RunBundle>, attractor_runtime::RuntimeStorageError> {
    let mut descendants = Vec::new();
    let mut parents = vec![pipeline_id.to_string()];
    let mut visited = std::collections::BTreeSet::new();
    while let Some(parent) = parents.pop() {
        if !visited.insert(parent.clone()) {
            continue;
        }
        for child in store.list_child_run_bundles(&parent)? {
            parents.push(child.paths.run_id.clone());
            descendants.push(child);
        }
    }
    Ok(descendants)
}

fn pending_pipeline_questions(bundle: &RunBundle) -> Vec<Value> {
    // An ended run's unanswered gates stay in its log but can take no answer.
    if bundle.record.as_ref().is_some_and(|record| {
        matches!(
            record.status.as_str(),
            "completed" | "failed" | "canceled" | "validation_error"
        )
    }) {
        return Vec::new();
    }
    let answered = answered_question_ids(&bundle.raw_events);
    bundle
        .raw_events
        .iter()
        .filter(|event| event.event_type == "human_gate")
        .filter(|event| matches!(event.payload.get("answer"), None | Some(Value::Null)))
        .filter_map(|event| pending_question_payload(event, &bundle.paths.run_id))
        .filter(|question| {
            question.get("origin").and_then(Value::as_str) != Some("agent_clarification")
                || (bundle
                    .record
                    .as_ref()
                    .is_some_and(|r| matches!(r.status.as_str(), "waiting" | "running"))
                    && attractor_runtime::clarification::is_active(&bundle.paths, question))
        })
        .filter(|question| {
            question
                .get("question_id")
                .and_then(Value::as_str)
                .is_some_and(|question_id| !answered.iter().any(|answered| answered == question_id))
        })
        .collect()
}

fn answered_question_ids(events: &[RawRuntimeEvent]) -> Vec<String> {
    let mut question_ids = Vec::new();
    for event in events {
        let question_id = event_payload_string(event, "question_id");
        let Some(question_id) = question_id else {
            continue;
        };
        if event.event_type == "InterviewCompleted"
            || (event.event_type == "human_gate"
                && !matches!(event.payload.get("answer"), None | Some(Value::Null)))
        {
            question_ids.push(question_id);
        }
    }
    question_ids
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
