use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::{json, Map, Value};
use spark_common::events::{TurnStreamEvent, TurnStreamEventKind, TurnStreamSource};
use tokio::sync::Notify;

use super::json::{metadata_string, non_empty, object_text};
use super::CODEX_APP_SERVER_BACKEND;
use crate::agent::{AgentRequestUserInputAnswerRequest, AgentThreadResumeFailure, AgentTurnOutput};

#[derive(Debug)]
pub(super) struct PendingRequestUserInputResponse {
    pub(super) jsonrpc_request_id: Value,
    pub(super) pending: Arc<PendingRequestUserInput>,
}

impl Drop for PendingRequestUserInputResponse {
    fn drop(&mut self) {
        unregister_request_user_input(&self.pending);
    }
}

#[derive(Debug)]
pub(super) struct PendingRequestUserInput {
    pub(super) request_id: String,
    pub(super) app_thread_id: Option<String>,
    pub(super) app_turn_id: Option<String>,
    turn_scope: Option<(String, String)>,
    aliases: Vec<String>,
    state: Mutex<PendingRequestUserInputState>,
    /// The asking client's worker, woken once an answer is stored.
    wake: Arc<Notify>,
}

#[derive(Debug, Default)]
struct PendingRequestUserInputState {
    answers: Option<BTreeMap<String, String>>,
}

impl PendingRequestUserInput {
    pub(super) fn take_answers(&self) -> Option<BTreeMap<String, String>> {
        self.state.lock().ok()?.answers.take()
    }

    pub(super) fn deliver_answers(&self, answers: BTreeMap<String, String>) {
        if let Ok(mut state) = self.state.lock() {
            state.answers = Some(answers);
        }
        self.wake.notify_one();
    }
}

fn request_user_input_registry() -> &'static Mutex<BTreeMap<String, Arc<PendingRequestUserInput>>> {
    static REGISTRY: OnceLock<Mutex<BTreeMap<String, Arc<PendingRequestUserInput>>>> =
        OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(BTreeMap::new()))
}

pub(super) fn register_request_user_input_response(
    message: &Value,
    turn_scope: Option<(String, String)>,
    wake: Arc<Notify>,
) -> PendingRequestUserInputResponse {
    let params = message
        .get("params")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let jsonrpc_request_id = message.get("id").cloned().unwrap_or(Value::Null);
    let request_id = request_user_input_request_id(&params)
        .or_else(|| {
            jsonrpc_request_id
                .as_str()
                .and_then(non_empty)
                .map(str::to_string)
        })
        .or_else(|| jsonrpc_request_id.as_u64().map(|id| id.to_string()))
        .unwrap_or_else(|| "request-user-input".to_string());
    let app_thread_id = object_text(&params, &["threadId", "thread_id"]);
    let app_turn_id = object_text(&params, &["turnId", "turn_id"]);
    let aliases = request_user_input_aliases(&request_id, &params);
    let pending = Arc::new(PendingRequestUserInput {
        request_id,
        app_thread_id,
        app_turn_id,
        turn_scope,
        aliases,
        state: Mutex::new(PendingRequestUserInputState::default()),
        wake,
    });
    if let Ok(mut registry) = request_user_input_registry().lock() {
        for key in request_user_input_registry_keys(&pending) {
            registry.insert(key, Arc::clone(&pending));
        }
    }
    PendingRequestUserInputResponse {
        jsonrpc_request_id,
        pending,
    }
}

fn unregister_request_user_input(pending: &Arc<PendingRequestUserInput>) {
    if let Ok(mut registry) = request_user_input_registry().lock() {
        registry.retain(|_, value| !Arc::ptr_eq(value, pending));
    }
}

fn request_user_input_request_id(params: &Map<String, Value>) -> Option<String> {
    params
        .get("request_id")
        .or_else(|| params.get("requestId"))
        .or_else(|| params.get("itemId"))
        .and_then(Value::as_str)
        .and_then(non_empty)
        .map(str::to_string)
}

fn request_user_input_aliases(request_id: &str, params: &Map<String, Value>) -> Vec<String> {
    let mut aliases = Vec::new();
    push_unique_non_empty(&mut aliases, request_id);
    if let Some(item_id) = params
        .get("itemId")
        .and_then(Value::as_str)
        .and_then(non_empty)
    {
        push_unique_non_empty(&mut aliases, item_id);
    }
    if let Some(questions) = params.get("questions").and_then(Value::as_array) {
        for question in questions {
            if let Some(id) = question
                .get("id")
                .and_then(Value::as_str)
                .and_then(non_empty)
            {
                push_unique_non_empty(&mut aliases, id);
            }
        }
    }
    aliases
}

fn push_unique_non_empty(values: &mut Vec<String>, value: &str) {
    let Some(value) = non_empty(value) else {
        return;
    };
    if !values.iter().any(|existing| existing == &value) {
        values.push(value.to_string());
    }
}

fn request_user_input_registry_keys(pending: &PendingRequestUserInput) -> Vec<String> {
    let mut keys = Vec::new();
    for alias in &pending.aliases {
        if let Some((project_path, conversation_id)) = &pending.turn_scope {
            keys.push(turn_scoped_request_user_input_key(
                project_path,
                conversation_id,
                alias,
            ));
        }
        keys.push(scoped_request_user_input_key(
            pending.app_thread_id.as_deref(),
            pending.app_turn_id.as_deref(),
            alias,
        ));
        keys.push(alias_request_user_input_key(alias));
    }
    keys
}

fn turn_scoped_request_user_input_key(
    project_path: &str,
    conversation_id: &str,
    alias: &str,
) -> String {
    format!("turn\u{0}{project_path}\u{0}{conversation_id}\u{0}{alias}")
}

fn scoped_request_user_input_key(
    app_thread_id: Option<&str>,
    app_turn_id: Option<&str>,
    alias: &str,
) -> String {
    format!(
        "{}\u{0}{}\u{0}{}",
        app_thread_id.unwrap_or(""),
        app_turn_id.unwrap_or(""),
        alias
    )
}

fn alias_request_user_input_key(alias: &str) -> String {
    format!("\u{0}\u{0}{alias}")
}

pub(super) fn find_pending_request_user_input(
    request: &AgentRequestUserInputAnswerRequest,
) -> Option<Arc<PendingRequestUserInput>> {
    let alias = non_empty(&request.request_id)?;
    let app_thread_id = metadata_string(
        &request.metadata,
        &[
            "spark.runtime.codex_app_server.thread_id",
            "codex_app_server.thread_id",
            "codex_thread_id",
        ],
    );
    let app_turn_id = metadata_string(
        &request.metadata,
        &[
            "spark.runtime.codex_app_server.turn_id",
            "codex_app_server.turn_id",
            "codex_turn_id",
        ],
    )
    .or_else(|| non_empty(&request.assistant_turn_id).map(str::to_string));
    let mut keys = Vec::with_capacity(3);
    if let (Some(project_path), Some(conversation_id)) = (
        non_empty(&request.project_path),
        non_empty(&request.conversation_id),
    ) {
        keys.push(turn_scoped_request_user_input_key(
            project_path,
            conversation_id,
            alias,
        ));
    }
    keys.push(scoped_request_user_input_key(
        app_thread_id.as_deref(),
        app_turn_id.as_deref(),
        alias,
    ));
    keys.push(alias_request_user_input_key(alias));
    let registry = request_user_input_registry().lock().ok()?;
    keys.iter().find_map(|key| registry.get(key).cloned())
}

pub(super) fn request_user_input_response_payload(answers: &BTreeMap<String, String>) -> Value {
    let answers = answers
        .iter()
        .map(|(question_id, answer)| {
            (
                question_id.clone(),
                json!({
                    "answers": [answer],
                }),
            )
        })
        .collect::<Map<_, _>>();
    json!({ "answers": answers })
}

pub(super) fn request_user_input_answer_payload(
    request: &AgentRequestUserInputAnswerRequest,
) -> Result<BTreeMap<String, String>, AgentThreadResumeFailure> {
    let request_id = non_empty(&request.request_id).ok_or_else(|| {
        request_user_input_resume_failure(
            "request-user-input answer could not resume because the request id is empty.",
            "request_user_input_missing_request_id",
            json!({}),
        )
    })?;
    let answers = normalize_request_user_input_answer_map(&request.answers);
    if answers.is_empty() {
        return Err(request_user_input_resume_failure(
            "request-user-input answer could not resume because no answers were supplied.",
            "request_user_input_missing_answers",
            json!({ "request_id": request_id }),
        ));
    }
    if let Some(payload_id) = request
        .request_user_input
        .as_ref()
        .and_then(request_user_input_payload_request_id)
    {
        if payload_id != request_id {
            return Err(request_user_input_resume_failure(
                "request-user-input answer could not resume because the persisted request id does not match the answer request.",
                "request_user_input_id_mismatch",
                json!({
                    "request_id": request_id,
                    "payload_request_id": payload_id,
                }),
            ));
        }
    }
    if matches!(
        request
            .request_user_input
            .as_ref()
            .and_then(request_user_input_payload_status)
            .as_deref(),
        Some("expired")
    ) {
        return Err(request_user_input_resume_failure(
            "request-user-input answer could not resume because the persisted request is no longer pending.",
            "request_user_input_not_pending",
            json!({ "request_id": request_id }),
        ));
    }
    Ok(answers)
}

fn normalize_request_user_input_answer_map(
    answers: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    answers
        .iter()
        .filter_map(|(key, value)| {
            let key = non_empty(key)?;
            let value = non_empty(value)?;
            Some((key.to_string(), value.to_string()))
        })
        .collect()
}

fn request_user_input_payload_request_id(payload: &Value) -> Option<String> {
    let object = payload.as_object()?;
    object
        .get("request_id")
        .or_else(|| object.get("requestId"))
        .or_else(|| object.get("itemId"))
        .and_then(Value::as_str)
        .and_then(non_empty)
        .map(str::to_string)
}

fn request_user_input_payload_status(payload: &Value) -> Option<String> {
    payload
        .as_object()?
        .get("status")
        .and_then(Value::as_str)
        .and_then(non_empty)
        .map(|status| status.to_ascii_lowercase())
}

fn request_user_input_resume_failure(
    message: impl Into<String>,
    error_code: impl Into<String>,
    details: Value,
) -> AgentThreadResumeFailure {
    AgentThreadResumeFailure {
        message: message.into(),
        error_code: Some(error_code.into()),
        details: Some(details),
    }
}

pub(super) fn request_user_input_resume_failure_output(
    request_id: &str,
    failure: AgentThreadResumeFailure,
) -> AgentTurnOutput {
    AgentTurnOutput {
        events: vec![TurnStreamEvent {
            kind: TurnStreamEventKind::Error,
            channel: None,
            source: TurnStreamSource {
                backend: Some(CODEX_APP_SERVER_BACKEND.to_string()),
                item_id: non_empty(request_id).map(str::to_string),
                raw_kind: Some("request_user_input_resume_failure".to_string()),
                ..TurnStreamSource::default()
            },
            content_delta: None,
            message: Some(failure.message.clone()),
            tool_call: None,
            request_user_input: None,
            token_usage: None,
            error: Some(failure.message.clone()),
            error_code: failure.error_code.clone(),
            details: failure.details.clone(),
            phase: Some("request_user_input_answer".to_string()),
            status: Some("failed".to_string()),
        }],
        thread_resume_failure: Some(failure),
        ..AgentTurnOutput::default()
    }
}
