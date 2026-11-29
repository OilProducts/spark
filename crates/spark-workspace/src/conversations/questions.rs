//! Answering an agent's request-user-input questions.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{json, Map, Value};
use spark_agent_adapter::{AgentRequestUserInputAnswerRequest, AgentTurnOutput};
use spark_common::debug::{codex_jsonrpc_trace_enabled, CODEX_JSONRPC_TRACE_PATH_METADATA_KEY};
use spark_common::events::TurnStreamEventKind;
use spark_common::segments::non_empty_string;
use spark_storage::conversation::Answer;

use crate::errors::{WorkspaceError, WorkspaceResult};
use crate::projects::normalize_project_path_or_400;

use super::backend::agent_turn_backend_error;
use super::history::agent_history_from_snapshot;
use super::model_settings::{normalize_chat_mode, validate_provider};
use super::types::{ConversationRequestUserInputAnswerRequest, MutationAck};
use super::WorkspaceConversationService;

impl WorkspaceConversationService {
    pub fn submit_request_user_input_answer(
        &self,
        conversation_id: &str,
        request_id: &str,
        request: ConversationRequestUserInputAnswerRequest,
    ) -> WorkspaceResult<MutationAck> {
        let since = self.watermark()?;
        self.answer_request_user_input(conversation_id, request_id, request)?;
        self.mutation_ack_since(conversation_id, since)
    }

    fn answer_request_user_input(
        &self,
        conversation_id: &str,
        request_id: &str,
        request: ConversationRequestUserInputAnswerRequest,
    ) -> WorkspaceResult<()> {
        let project_path = normalize_project_path_or_400(&request.project_path)?;
        let lookup_id = non_empty_string(request_id)
            .ok_or_else(|| WorkspaceError::Validation("Request id is required.".to_string()))?;
        if request.answers.is_empty() && request.form.is_none() {
            return Err(WorkspaceError::Validation(
                "Answers are required.".to_string(),
            ));
        }

        let repository = self.repository();
        let unknown =
            || WorkspaceError::NotFound(format!("Unknown conversation input request: {lookup_id}"));
        // The history the answer's continuation needs; the question's own
        // turn is not part of it.
        let snapshot = repository
            .read_snapshot(conversation_id, Some(&project_path))?
            .ok_or_else(unknown)?;
        let answered = match repository
            .answer_question(
                conversation_id,
                &project_path,
                &lookup_id,
                &request.answers,
                request.form.as_ref(),
            )?
            .1
        {
            Answer::Unknown => return Err(unknown()),
            Answer::Unchanged => return Ok(()),
            Answer::Answered(answered) => answered,
        };
        let captured = answered.execution_settings.clone();
        let mut selection = snapshot.clone();
        if let Some(captured) = captured.as_ref() {
            let group = &captured["model_settings"];
            selection["provider"] = group["provider"]
                .as_str()
                .map(|value| json!(value))
                .unwrap_or_else(|| captured["llm_profile"]["provider"].clone());
            selection["model"] = group["model"]
                .as_str()
                .map(|value| json!(value))
                .unwrap_or_else(|| captured["llm_profile"]["default_model"].clone());
            selection["llm_profile"] = group["llm_profile"].clone();
            selection["reasoning_effort"] = group["reasoning_effort"].clone();
            selection["chat_mode"] = captured["chat_mode"].clone();
        }
        let effective_chat_mode = normalize_chat_mode(
            selection
                .get("chat_mode")
                .and_then(Value::as_str)
                .unwrap_or("chat"),
        );
        let effective_provider = selection
            .get("provider")
            .and_then(Value::as_str)
            .and_then(non_empty_string)
            .map(|value| validate_provider(&value))
            .transpose()?
            .ok_or_else(|| {
                WorkspaceError::Validation(spark_common::settings::NO_MODEL_SELECTED_ERROR.into())
            })?;
        let effective_model = selection
            .get("model")
            .and_then(Value::as_str)
            .and_then(non_empty_string);
        let effective_profile = selection
            .get("llm_profile")
            .and_then(Value::as_str)
            .and_then(non_empty_string);
        let effective_reasoning_effort = selection
            .get("reasoning_effort")
            .and_then(Value::as_str)
            .and_then(non_empty_string);
        let history =
            agent_history_from_snapshot(&repository, &snapshot, &[&answered.assistant_turn_id])?;
        let answer_strings = request_user_input_answer_strings(
            answered
                .request
                .get("answers")
                .and_then(Value::as_object)
                .unwrap_or(&Map::new()),
        );
        let answer_trace_path = if captured
            .as_ref()
            .and_then(|value| {
                value["configuration"]["agents"]["native"]["codex_jsonrpc_trace"].as_bool()
            })
            .unwrap_or_else(codex_jsonrpc_trace_enabled)
        {
            repository
                .conversation_codex_jsonrpc_trace_path(conversation_id, Some(&project_path))?
        } else {
            None
        };
        let mut answer_metadata = request_user_input_answer_metadata(
            &answered.segment,
            &answered.request,
            &answered.assistant_turn_id,
            &answered.segment_id,
            &lookup_id,
            &answered.submitted_at,
            answer_trace_path.as_deref(),
        );
        if let Some(captured) = captured {
            answer_metadata.insert("spark.execution.settings".into(), captured);
        }
        self.attach_conversation_session_metadata(
            &mut answer_metadata,
            &project_path,
            conversation_id,
            snapshot["conversation_handle"].as_str().unwrap_or_default(),
        );
        let answer_request = AgentRequestUserInputAnswerRequest {
            conversation_id: conversation_id.to_string(),
            project_path: project_path.clone(),
            request_id: answered.request_id.clone(),
            assistant_turn_id: answered.assistant_turn_id.clone(),
            answers: answer_strings,
            form: request.form,
            request_user_input: Some(Value::Object(answered.request.clone())),
            history,
            provider: Some(effective_provider),
            model: effective_model,
            llm_profile: effective_profile,
            reasoning_effort: effective_reasoning_effort,
            chat_mode: Some(effective_chat_mode),
            metadata: answer_metadata,
        };

        let output = match self
            .agent_turn_backend
            .answer_request_user_input(answer_request)
        {
            Ok(output) if !request_user_input_answer_cannot_resume(&output) => output,
            Ok(_) => {
                repository.expire_question(conversation_id, &project_path, &answered.segment_id)?;
                return Ok(());
            }
            Err(error) => return Err(agent_turn_backend_error(error)),
        };
        // A running execution took the answer; it records what follows.
        if request_user_input_answer_delivered_to_live_request(&output) {
            return Ok(());
        }
        // The answer continued the execution in a new call, on the same turn.
        self.ingest_agent_turn_output_inner(
            conversation_id,
            &project_path,
            &answered.assistant_turn_id,
            output,
            Some(answered.segment_id.clone()),
        )
    }
}

fn request_user_input_answer_metadata(
    segment: &Value,
    request_record: &Map<String, Value>,
    assistant_turn_id: &str,
    segment_id: &str,
    lookup_id: &str,
    submitted_at: &str,
    trace_path: Option<&Path>,
) -> BTreeMap<String, Value> {
    let mut metadata = BTreeMap::from([
        (
            "spark.workspace.assistant_turn_id".to_string(),
            json!(assistant_turn_id),
        ),
        (
            "spark.workspace.request_user_input.segment_id".to_string(),
            json!(segment_id),
        ),
        (
            "spark.workspace.request_user_input.lookup_id".to_string(),
            json!(lookup_id),
        ),
        (
            "spark.workspace.request_user_input.submitted_at".to_string(),
            json!(submitted_at),
        ),
    ]);
    for (source_key, metadata_key) in [
        ("app_thread_id", "spark.runtime.codex_app_server.thread_id"),
        ("app_turn_id", "spark.runtime.codex_app_server.turn_id"),
    ] {
        if let Some(value) = segment
            .get("source")
            .and_then(Value::as_object)
            .and_then(|source| source.get(source_key))
            .or_else(|| request_record.get(source_key))
            .and_then(Value::as_str)
            .and_then(non_empty_string)
        {
            metadata.insert(metadata_key.to_string(), json!(value));
        }
    }
    if let Some(trace_path) = trace_path {
        metadata.insert(
            CODEX_JSONRPC_TRACE_PATH_METADATA_KEY.to_string(),
            json!(trace_path.to_string_lossy().to_string()),
        );
    }
    metadata
}

fn request_user_input_answer_strings(answers: &Map<String, Value>) -> BTreeMap<String, String> {
    answers
        .iter()
        .filter_map(|(key, value)| {
            value
                .as_str()
                .and_then(non_empty_string)
                .map(|answer| (key.clone(), answer))
        })
        .collect()
}

fn request_user_input_answer_cannot_resume(output: &AgentTurnOutput) -> bool {
    output
        .thread_resume_failure
        .as_ref()
        .and_then(|failure| failure.error_code.as_deref())
        .is_some_and(|error_code| error_code.starts_with("request_user_input_"))
        || output.events.iter().any(|event| {
            event.source.raw_kind.as_deref() == Some("request_user_input_resume_failure")
        })
}

fn request_user_input_answer_delivered_to_live_request(output: &AgentTurnOutput) -> bool {
    output.events.iter().any(|event| {
        event.source.raw_kind.as_deref() == Some("request_user_input_answer_delivered")
            || matches!(
                &event.kind,
                TurnStreamEventKind::Other(kind) if kind == "request_user_input_answer_delivered"
            )
    })
}
