use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Map, Value};
use spark_common::events::{
    TurnStreamChannel, TurnStreamEvent, TurnStreamEventKind, TurnStreamSource,
};

use super::auth;
use super::json::{non_empty, object_text, value_to_string};
use super::tool_calls::{
    agent_states, command_execution_tool_call_payload, extract_command_text,
    file_change_tool_call_payload, status_text, tool_call_payload_from_codex_item,
};
use super::CODEX_APP_SERVER_BACKEND;
use spark_common::segments::{
    append_bounded_tool_output, truncate_utf8, LIVE_TOOL_OUTPUT_LIMIT_BYTES,
};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CodexAppServerTurnState {
    pub agent_chunks: Vec<String>,
    pub plan_chunks: Vec<String>,
    pub command_chunks: Vec<String>,
    command_chunk_bytes: usize,
    pub final_agent_message: Option<String>,
    pub final_plan_message: Option<String>,
    pub last_token_total: Option<u64>,
    pub last_token_usage_payload: Option<Value>,
    pub turn_status: Option<String>,
    pub turn_error: Option<String>,
    pub last_error: Option<String>,
    /// The failed turn's error as Codex reported it.
    pub(super) turn_error_details: Option<Value>,
    reasoning_summary_buffer: String,
    /// The assistant message item of each `agent_chunks` entry.
    agent_chunk_items: Vec<Option<String>>,
    /// Assistant messages streamed and not completed yet.
    agent_messages_in_flight: BTreeSet<String>,
    /// The assistant message streaming since the last one completed, which
    /// is the turn's latest reply.
    pub(super) streaming_agent_item: Option<String>,
    /// The item of `final_agent_message`.
    final_agent_item: Option<String>,
    /// Commands started and not completed yet, as last shown, by item id.
    running_commands: BTreeMap<String, Value>,
    agent_message_phases: BTreeMap<String, String>,
    /// Each subagent's call as last shown, by the agent thread it runs.
    subagents: BTreeMap<String, Value>,
    /// Spawns not yet naming their agent thread, by item id.
    pending_spawns: BTreeMap<String, Value>,
    /// Each subagent thread's own translation, apart from the turn's.
    subagent_threads: BTreeMap<String, CodexAppServerTurnState>,
    /// Notifications from threads no spawn or activity has named yet, with
    /// each message's retained byte estimate.
    held_threads: BTreeMap<String, Vec<(Value, usize)>>,
    /// Retained payload bytes across `held_threads`.
    held_thread_bytes: usize,
}

impl CodexAppServerTurnState {
    pub fn resolved_agent_text(&self) -> String {
        self.latest_reply().1
    }

    /// The turn's latest reply and its item, without replies a retry
    /// abandoned: the message streaming now once it has said something,
    /// else the last completed one.
    pub(super) fn latest_reply(&self) -> (Option<String>, String) {
        if let Some(item) = &self.streaming_agent_item {
            let text = self
                .agent_chunks
                .iter()
                .zip(&self.agent_chunk_items)
                .filter(|(_, id)| id.as_ref() == Some(item))
                .map(|(chunk, _)| chunk.as_str())
                .collect::<String>();
            if let Some(text) = non_empty(&text) {
                return (Some(item.clone()), text.to_string());
            }
        }
        let text = self
            .final_agent_message
            .clone()
            .unwrap_or_else(|| self.agent_chunks.join(""));
        (self.final_agent_item.clone(), text.trim().to_string())
    }

    /// Records the turn's failure, Codex's error and its message as one
    /// unit, and returns the message. The first failure stands, except that
    /// a classified one (refused saved reasoning, sign-in) replaces a generic
    /// one; nothing replaces a classified one.
    fn record_failure(
        &mut self,
        error: Option<&Value>,
        fallback: impl FnOnce() -> String,
    ) -> String {
        fn classified(message: &str, error: Option<&Value>) -> bool {
            auth::requires_login(message)
                || error.is_some_and(super::error::invalid_encrypted_content)
        }
        let error = error.filter(|error| !error.is_null());
        let message = error.and_then(auth::error_message).unwrap_or_else(fallback);
        let replace = match &self.turn_error {
            None => true,
            Some(recorded) => {
                !classified(recorded, self.turn_error_details.as_ref())
                    && classified(&message, error)
            }
        };
        if replace {
            self.turn_error = Some(message.clone());
            self.last_error = Some(message);
            self.turn_error_details = error.cloned();
        }
        self.turn_error.clone().unwrap_or_default()
    }

    pub fn resolved_plan_text(&self) -> String {
        self.final_plan_message
            .clone()
            .unwrap_or_else(|| self.plan_chunks.join(""))
            .trim()
            .to_string()
    }

    pub fn resolved_command_text(&self) -> String {
        self.command_chunks.join("").trim().to_string()
    }

    fn push_command_chunk(&mut self, delta: &str) {
        if self.command_chunk_bytes + 4 > LIVE_TOOL_OUTPUT_LIMIT_BYTES {
            return;
        }
        let remaining = LIVE_TOOL_OUTPUT_LIMIT_BYTES - self.command_chunk_bytes;
        let chunk = if delta.len() <= remaining {
            delta.to_string()
        } else {
            truncate_utf8(delta, remaining).0
        };
        if !chunk.is_empty() {
            self.command_chunk_bytes += chunk.len();
            self.command_chunks.push(chunk);
        }
    }
}

pub fn parse_jsonrpc_line(line: &str) -> Option<Value> {
    serde_json::from_str::<Value>(line)
        .ok()
        .filter(Value::is_object)
}

pub fn process_codex_app_server_message(
    message: &Value,
    state: &mut CodexAppServerTurnState,
) -> Vec<TurnStreamEvent> {
    let Some(method) = message.get("method").and_then(Value::as_str) else {
        return Vec::new();
    };
    let params = message
        .get("params")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut events = Vec::new();
    match method {
        "item/commandExecution/requestApproval" => {
            events.push(
                event(
                    TurnStreamEventKind::ToolCallStarted,
                    "command_approval_requested",
                )
                .content(extract_command_text(&params))
                .tool(command_execution_tool_call_payload(&params, "running"))
                .item_id(object_text(&params, &["itemId"]))
                .build(),
            );
        }
        "item/fileChange/requestApproval" => {
            events.push(
                event(
                    TurnStreamEventKind::ToolCallStarted,
                    "file_change_approval_requested",
                )
                .tool(file_change_tool_call_payload(&params, "running"))
                .item_id(object_text(&params, &["itemId"]))
                .build(),
            );
        }
        "item/tool/requestUserInput" => {
            events.push(
                event(
                    TurnStreamEventKind::RequestUserInputRequested,
                    "request_user_input_requested",
                )
                .request_user_input(Value::Object(params.clone()))
                .item_id(object_text(&params, &["itemId", "requestId", "request_id"]))
                .build(),
            );
        }
        "item/started" => {
            if let Some(item) = params.get("item").and_then(Value::as_object) {
                remember_agent_message_phase(item, state);
                if is_reasoning_item(item) {
                    events.push(codex_thinking_event(true));
                } else if is_context_compaction_item(item) {
                    events.push(
                        event(
                            TurnStreamEventKind::ContextCompactionStarted,
                            "context_compaction_started",
                        )
                        .tool(Value::Object(item.clone()))
                        .item_id(object_text(item, &["id"]))
                        .build(),
                    );
                } else if is_tool_item(item) {
                    events.extend(tool_item_events(item, true, state));
                }
            }
        }
        "item/completed" => {
            if let Some(item) = params.get("item").and_then(Value::as_object) {
                let item_id = object_text(item, &["id"]);
                if let Some(id) = item_id.as_ref().filter(|_| is_agent_message_item(item)) {
                    state.agent_messages_in_flight.remove(id);
                    if state.streaming_agent_item.as_ref() == Some(id) {
                        state.streaming_agent_item = None;
                    }
                }
                if is_reasoning_item(item) {
                    events.push(codex_thinking_event(false));
                    if let Some(text) = reasoning_raw_text_from_item(item) {
                        events.push(
                            event(TurnStreamEventKind::ContentCompleted, "reasoning_completed")
                                .channel(TurnStreamChannel::Reasoning)
                                .content(Some(text))
                                .item_id(item_id.as_deref().map(raw_reasoning_item_id))
                                .build(),
                        );
                    }
                }
                if let Some(text) = extract_agent_message_text_from_item(item) {
                    let phase = remember_agent_message_phase(item, state)
                        .or_else(|| agent_message_phase(item));
                    if let Some(id) = item_id.as_deref() {
                        state.agent_message_phases.remove(id);
                    }
                    // A completed assistant message supersedes any earlier
                    // uncompleted stream (e.g. after a silent WebSocket retry)
                    // and any previously completed items' buffered deltas.
                    state.streaming_agent_item = None;
                    state.final_agent_message = Some(text.clone());
                    state.final_agent_item = item_id.clone();
                    (state.agent_chunks, state.agent_chunk_items) =
                        std::mem::take(&mut state.agent_chunks)
                            .into_iter()
                            .zip(std::mem::take(&mut state.agent_chunk_items))
                            .filter(|(_, id)| {
                                id.as_ref().is_some_and(|id| {
                                    item_id.as_deref() == Some(id.as_str())
                                        || state.agent_messages_in_flight.contains(id)
                                })
                            })
                            .unzip();
                    events.push(
                        event(
                            TurnStreamEventKind::ContentCompleted,
                            "assistant_message_completed",
                        )
                        .channel(TurnStreamChannel::Assistant)
                        .content(Some(text))
                        .tool(Value::Object(item.clone()))
                        .item_id(item_id)
                        .phase(phase)
                        .build(),
                    );
                } else if let Some(text) = extract_plan_text_from_item(item) {
                    state.final_plan_message = Some(text.clone());
                    state.plan_chunks.clear();
                    events.push(
                        event(TurnStreamEventKind::ContentCompleted, "plan_completed")
                            .channel(TurnStreamChannel::Plan)
                            .content(Some(text))
                            .tool(Value::Object(item.clone()))
                            .item_id(item_id)
                            .build(),
                    );
                } else if let Some(parts) = reasoning_summary_parts_from_item(item) {
                    state.reasoning_summary_buffer.clear();
                    for (summary_index, text) in parts.into_iter().enumerate() {
                        events.push(
                            event(TurnStreamEventKind::ContentCompleted, "reasoning_completed")
                                .channel(TurnStreamChannel::Reasoning)
                                .content(Some(text))
                                .item_id(item_id.clone())
                                .summary_index(Some(summary_index as u64))
                                .build(),
                        );
                    }
                } else if is_context_compaction_item(item) {
                    events.push(
                        event(
                            TurnStreamEventKind::ContextCompactionCompleted,
                            "context_compaction_completed",
                        )
                        .tool(Value::Object(item.clone()))
                        .item_id(item_id)
                        .build(),
                    );
                } else if is_tool_item(item) {
                    events.extend(tool_item_events(item, false, state));
                }
            }
        }
        "item/agentMessage/delta" => {
            if let Some(delta) = object_text(&params, &["delta"]) {
                let item_id = object_text(&params, &["itemId"]);
                if let Some(id) = &item_id {
                    state.agent_messages_in_flight.insert(id.clone());
                    state.streaming_agent_item = Some(id.clone());
                }
                state.agent_chunks.push(delta.clone());
                state.agent_chunk_items.push(item_id.clone());
                let phase = item_id
                    .as_deref()
                    .and_then(|id| state.agent_message_phases.get(id).cloned());
                events.push(
                    event(TurnStreamEventKind::ContentDelta, "assistant_delta")
                        .channel(TurnStreamChannel::Assistant)
                        .content(Some(delta))
                        .item_id(item_id)
                        .phase(phase)
                        .build(),
                );
            }
        }
        "item/plan/delta" => {
            if let Some(delta) = object_text(&params, &["delta"]) {
                state.plan_chunks.push(delta.clone());
                events.push(
                    event(TurnStreamEventKind::ContentDelta, "plan_delta")
                        .channel(TurnStreamChannel::Plan)
                        .content(Some(delta))
                        .item_id(object_text(&params, &["itemId"]))
                        .build(),
                );
            }
        }
        "item/reasoning/textDelta" => {
            if let Some(delta) = object_text(&params, &["delta"]) {
                events.push(
                    event(TurnStreamEventKind::ContentDelta, "reasoning_delta")
                        .channel(TurnStreamChannel::Reasoning)
                        .content(Some(delta))
                        .item_id(
                            object_text(&params, &["itemId"])
                                .as_deref()
                                .map(raw_reasoning_item_id),
                        )
                        .build(),
                );
            }
        }
        "item/reasoning/summaryTextDelta" => {
            if let Some(delta) = object_text(&params, &["delta"]) {
                state.reasoning_summary_buffer.push_str(&delta);
                events.push(
                    event(TurnStreamEventKind::ContentDelta, "reasoning_delta")
                        .channel(TurnStreamChannel::Reasoning)
                        .content(Some(delta))
                        .item_id(object_text(&params, &["itemId"]))
                        .summary_index(params.get("summaryIndex").and_then(Value::as_u64))
                        .build(),
                );
            }
        }
        "item/reasoning/summaryPartAdded" => {
            if let Some(part) = params.get("part").and_then(Value::as_object) {
                if let Some(mut text) = object_text(part, &["text", "summaryText", "summary_text"])
                {
                    if !state.reasoning_summary_buffer.is_empty()
                        && text.starts_with(&state.reasoning_summary_buffer)
                    {
                        text = text[state.reasoning_summary_buffer.len()..].to_string();
                    }
                    state.reasoning_summary_buffer.clear();
                    if !text.is_empty() {
                        events.push(
                            event(TurnStreamEventKind::ContentDelta, "reasoning_delta")
                                .channel(TurnStreamChannel::Reasoning)
                                .content(Some(text))
                                .item_id(object_text(&params, &["itemId"]))
                                .summary_index(params.get("summaryIndex").and_then(Value::as_u64))
                                .build(),
                        );
                    }
                }
            }
        }
        "item/commandExecution/outputDelta" => {
            if let Some(delta) = object_text(&params, &["delta"]) {
                state.push_command_chunk(&delta);
                let item_id = object_text(&params, &["itemId"]);
                if let Some(call) = item_id
                    .as_ref()
                    .and_then(|id| state.running_commands.get_mut(id))
                {
                    let mut output = call["output"].as_str().unwrap_or("").to_string();
                    append_bounded_tool_output(&mut output, &delta);
                    call["output"] = json!(output);
                }
                events.push(
                    event(TurnStreamEventKind::ToolCallUpdated, "command_output_delta")
                        .content(Some(delta))
                        .item_id(item_id)
                        .build(),
                );
            }
        }
        "thread/tokenUsage/updated" => {
            if let Some(mut token_usage) = params.get("tokenUsage").cloned() {
                // The latest request's input is what the context holds now.
                if let Some(window) = token_usage["modelContextWindow"].as_u64() {
                    let mut context = json!({"window_tokens": window});
                    if let Some(used) = token_usage
                        .pointer("/last/inputTokens")
                        .and_then(Value::as_u64)
                    {
                        context["used_tokens"] = json!(used);
                    }
                    token_usage["context"] = context;
                }
                state.last_token_usage_payload = Some(token_usage.clone());
                state.last_token_total = token_usage
                    .pointer("/total/totalTokens")
                    .and_then(Value::as_u64);
                events.push(
                    event(
                        TurnStreamEventKind::TokenUsageUpdated,
                        "token_usage_updated",
                    )
                    .token_usage(token_usage)
                    .build(),
                );
            }
        }
        "thread/compacted" => {
            events.push(
                event(
                    TurnStreamEventKind::ContextCompactionCompleted,
                    "thread_compacted",
                )
                .build(),
            );
        }
        "error" => {
            let error = params
                .get("error")
                .and_then(auth::error_message)
                .or_else(|| object_text(&params, &["message"]))
                .unwrap_or_else(|| "codex app-server error".to_string());
            // Codex retries this one itself; the turn goes on, and a reply it
            // was streaming is abandoned for the retry's.
            if params.get("willRetry").and_then(Value::as_bool) == Some(true) {
                let abandoned = std::mem::take(&mut state.agent_messages_in_flight);
                let kept =
                    |id: &Option<String>| id.as_ref().is_some_and(|id| !abandoned.contains(id));
                (state.agent_chunks, state.agent_chunk_items) =
                    std::mem::take(&mut state.agent_chunks)
                        .into_iter()
                        .zip(std::mem::take(&mut state.agent_chunk_items))
                        .filter(|(_, id)| kept(id))
                        .unzip();
                if state
                    .streaming_agent_item
                    .as_ref()
                    .is_some_and(|id| abandoned.contains(id))
                {
                    state.streaming_agent_item = None;
                }
                events.push(
                    event(
                        TurnStreamEventKind::Other("warning".into()),
                        "error_will_retry",
                    )
                    .content(Some(format!("{error}; retrying")))
                    .build(),
                );
                return events;
            }
            state.turn_status = Some("failed".to_string());
            let error = state.record_failure(params.get("error"), || error);
            events.push(
                event(TurnStreamEventKind::Error, "error")
                    .error(error)
                    .build(),
            );
        }
        "turn/completed" => {
            let turn = params
                .get("turn")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            let status = object_text(&turn, &["status"]);
            state.turn_status = status.clone();
            if status
                .as_deref()
                .is_some_and(|status| status != "completed")
            {
                // The error notification said more than the turn's end can.
                state.record_failure(turn.get("error"), || {
                    format!(
                        "turn ended with status '{}'",
                        status.as_deref().unwrap_or("failed")
                    )
                });
            }
            events.push(
                event(TurnStreamEventKind::TurnCompleted, "turn_completed")
                    .status(status)
                    .error_opt(state.turn_error.clone())
                    .build(),
            );
        }
        _ => {}
    }
    events
}

#[derive(Default)]
pub(super) struct EventBuilder {
    kind: Option<TurnStreamEventKind>,
    raw_kind: Option<String>,
    channel: Option<TurnStreamChannel>,
    content_delta: Option<String>,
    tool_call: Option<Value>,
    request_user_input: Option<Value>,
    item_id: Option<String>,
    summary_index: Option<u64>,
    phase: Option<String>,
    status: Option<String>,
    error: Option<String>,
    token_usage: Option<Value>,
}

pub(super) fn event(kind: TurnStreamEventKind, raw_kind: &str) -> EventBuilder {
    EventBuilder {
        kind: Some(kind),
        raw_kind: Some(raw_kind.to_string()),
        ..EventBuilder::default()
    }
}

impl EventBuilder {
    pub(super) fn channel(mut self, channel: TurnStreamChannel) -> Self {
        self.channel = Some(channel);
        self
    }

    pub(super) fn content(mut self, content: Option<String>) -> Self {
        self.content_delta = content;
        self
    }

    fn tool(mut self, tool_call: Value) -> Self {
        self.tool_call = Some(tool_call);
        self
    }

    fn request_user_input(mut self, request_user_input: Value) -> Self {
        self.request_user_input = Some(request_user_input);
        self
    }

    pub(super) fn item_id(mut self, item_id: Option<String>) -> Self {
        self.item_id = item_id;
        self
    }

    fn summary_index(mut self, summary_index: Option<u64>) -> Self {
        self.summary_index = summary_index;
        self
    }

    pub(super) fn phase(mut self, phase: Option<String>) -> Self {
        self.phase = phase;
        self
    }

    fn status(mut self, status: Option<String>) -> Self {
        self.status = status;
        self
    }

    fn error(mut self, error: String) -> Self {
        self.error = Some(auth::normalize_auth_error(error));
        self
    }

    fn error_opt(mut self, error: Option<String>) -> Self {
        self.error = error.map(auth::normalize_auth_error);
        self
    }

    fn token_usage(mut self, token_usage: Value) -> Self {
        self.token_usage = Some(token_usage);
        self
    }

    pub(super) fn build(self) -> TurnStreamEvent {
        let error_code = self
            .error
            .as_deref()
            .filter(|error| auth::requires_login(error))
            .map(|_| "codex_auth_required".to_string());
        TurnStreamEvent {
            kind: self.kind.expect("event kind"),
            channel: self.channel,
            source: TurnStreamSource {
                backend: Some(CODEX_APP_SERVER_BACKEND.to_string()),
                item_id: self.item_id,
                summary_index: self.summary_index,
                raw_kind: self.raw_kind,
                ..TurnStreamSource::default()
            },
            message: self.content_delta.clone().or_else(|| self.error.clone()),
            content_delta: self.content_delta,
            tool_call: self.tool_call,
            request_user_input: self.request_user_input,
            token_usage: self.token_usage,
            error: self.error,
            error_code,
            details: None,
            phase: self.phase,
            status: self.status,
        }
    }
}

pub(super) fn extract_turn_id(message: &Value) -> Option<String> {
    let params = message.get("params")?.as_object()?;
    object_text(params, &["turnId"]).or_else(|| {
        params
            .get("turn")
            .and_then(Value::as_object)
            .and_then(|turn| object_text(turn, &["id"]))
    })
}

fn extract_agent_message_text_from_item(item: &Map<String, Value>) -> Option<String> {
    let item_type = object_text(item, &["type"])?.to_ascii_lowercase();
    if !matches!(item_type.as_str(), "agentmessage" | "agent_message") {
        return None;
    }
    if let Some(content) = item.get("content").and_then(Value::as_array) {
        let text = content
            .iter()
            .filter_map(Value::as_object)
            .filter(|entry| {
                object_text(entry, &["type"])
                    .is_some_and(|entry_type| entry_type.eq_ignore_ascii_case("text"))
            })
            .filter_map(|entry| entry.get("text").map(value_to_string))
            .collect::<Vec<_>>()
            .join("");
        if !text.trim().is_empty() {
            return Some(text.trim().to_string());
        }
    }
    object_text(item, &["text", "message", "contentText", "content_text"])
}

fn extract_plan_text_from_item(item: &Map<String, Value>) -> Option<String> {
    let item_type = object_text(item, &["type"])?
        .to_ascii_lowercase()
        .replace('_', "");
    if !matches!(item_type.as_str(), "plan" | "proposedplan") {
        return None;
    }
    object_text(
        item,
        &[
            "text",
            "planText",
            "plan_text",
            "markdown",
            "contentText",
            "content_text",
        ],
    )
    .or_else(|| {
        let text = item
            .get("content")?
            .as_array()?
            .iter()
            .filter_map(Value::as_object)
            .filter(|entry| {
                object_text(entry, &["type"]).is_some_and(|entry_type| {
                    matches!(
                        entry_type.to_ascii_lowercase().as_str(),
                        "text" | "markdown"
                    )
                })
            })
            .filter_map(|entry| entry.get("text").map(value_to_string))
            .filter_map(|text| non_empty(&text).map(str::to_string))
            .collect::<Vec<_>>()
            .join("\n\n");
        (!text.is_empty()).then_some(text)
    })
}

fn is_reasoning_item(item: &Map<String, Value>) -> bool {
    object_text(item, &["type"]).is_some_and(|kind| kind.eq_ignore_ascii_case("reasoning"))
}

/// Raw reasoning renders apart from the same item's summary parts.
fn raw_reasoning_item_id(item_id: &str) -> String {
    format!("{item_id}:raw")
}

fn reasoning_raw_text_from_item(item: &Map<String, Value>) -> Option<String> {
    let text = item
        .get("content")?
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join("\n\n");
    (!text.trim().is_empty()).then_some(text)
}

fn codex_thinking_event(active: bool) -> TurnStreamEvent {
    let mut event = TurnStreamEvent::thinking_progress(active, None);
    event.source.backend = Some(CODEX_APP_SERVER_BACKEND.to_string());
    event.source.raw_kind = Some(
        if active {
            "item/started"
        } else {
            "item/completed"
        }
        .to_string(),
    );
    event
}

/// Extracts the summary part texts from a completed reasoning item. Returns
/// None for non-reasoning items; reasoning items whose summary is empty yield
/// no completion events.
fn reasoning_summary_parts_from_item(item: &Map<String, Value>) -> Option<Vec<String>> {
    let item_type = object_text(item, &["type"])?.to_ascii_lowercase();
    if item_type != "reasoning" {
        return None;
    }
    let mut parts = item
        .get("summary")
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| match entry {
                    Value::String(text) => Some(text.clone()),
                    Value::Object(part) => {
                        object_text(part, &["text", "summaryText", "summary_text"])
                    }
                    _ => None,
                })
                .filter(|text| !text.trim().is_empty())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if parts.is_empty() {
        if let Some(text) = object_text(item, &["text"]).filter(|text| !text.trim().is_empty()) {
            parts.push(text);
        }
    }
    (!parts.is_empty()).then_some(parts)
}

fn is_tool_item(item: &Map<String, Value>) -> bool {
    object_text(item, &["type"]).is_some_and(|item_type| {
        matches!(
            item_type.as_str(),
            "commandExecution"
                | "fileChange"
                | "collabAgentToolCall"
                | "subAgentActivity"
                | "SubAgentActivity"
                | "mcpToolCall"
                | "dynamicToolCall"
                | "webSearch"
                | "imageView"
        )
    })
}

fn is_agent_message_item(item: &Map<String, Value>) -> bool {
    object_text(item, &["type"]).is_some_and(|item_type| {
        matches!(
            item_type.to_ascii_lowercase().as_str(),
            "agentmessage" | "agent_message"
        )
    })
}

/// A tool item's call as it starts or completes. A completed collab call's
/// agent replies also reach the subagents they came from.
fn tool_item_events(
    item: &Map<String, Value>,
    started: bool,
    state: &mut CodexAppServerTurnState,
) -> Vec<TurnStreamEvent> {
    let item_id = object_text(item, &["id"]);
    let tool_call =
        tool_call_payload_from_codex_item(item, if started { "running" } else { "completed" });
    if tool_call["kind"] == "subagent" {
        return subagent_events(item, tool_call, started, item_id, state);
    }
    if tool_call["kind"] == "command_execution" {
        if let Some(id) = item_id.clone() {
            if started && tool_call["status"] == "running" {
                state.running_commands.insert(id, tool_call.clone());
            } else {
                state.running_commands.remove(&id);
            }
        }
    }
    let mut events = vec![tool_call_event(tool_call, started, item_id)];
    if !started {
        for (thread_id, status, message) in agent_states(item) {
            let Some(subagent) = state.subagents.get_mut(thread_id) else {
                continue;
            };
            let current_status = subagent["status"].as_str().unwrap_or("running").to_string();
            subagent["status"] = json!(status_text(status, &current_status));
            if let Some(message) = message {
                subagent["output"] = json!(message);
            }
            let item_id = Some(thread_id.clone());
            events.push(tool_call_event(subagent.clone(), false, item_id));
        }
    }
    events
}

/// Commands still running as the turn ends, its subagents' at any depth
/// nested under the subagent that ran each, failed: Codex can end a turn
/// without completing one (openai/codex#53488), and Spark stops the
/// app-server, and every command it runs, once the turn has ended. A
/// subagent's own turn ending settles nothing, as its commands can still
/// complete.
pub(super) fn settle_running_commands(state: &mut CodexAppServerTurnState) -> Vec<TurnStreamEvent> {
    let mut events: Vec<_> = std::mem::take(&mut state.running_commands)
        .into_iter()
        .map(|(item_id, mut call)| {
            call["status"] = json!("failed");
            tool_call_event(call, false, Some(item_id))
        })
        .collect();
    for (thread_id, thread) in &mut state.subagent_threads {
        for mut event in settle_running_commands(thread) {
            if event.source.parent_call_id.is_none() {
                event.source.parent_call_id = Some(thread_id.clone());
                if let Some(tool_call) = event.tool_call.as_mut() {
                    tool_call["parent_call_id"] = json!(thread_id);
                }
            }
            events.push(event);
        }
    }
    events
}

/// The event for a call in the state it reports: a started item starts it,
/// a later one updates, completes or fails it.
fn tool_call_event(tool_call: Value, started: bool, item_id: Option<String>) -> TurnStreamEvent {
    let kind = match tool_call["status"].as_str() {
        _ if started => TurnStreamEventKind::ToolCallStarted,
        Some("failed") => TurnStreamEventKind::ToolCallFailed,
        Some("running") => TurnStreamEventKind::ToolCallUpdated,
        _ => TurnStreamEventKind::ToolCallCompleted,
    };
    let raw_kind = if started {
        "tool_item_started"
    } else {
        "tool_item_completed"
    };
    event(kind, raw_kind)
        .tool(tool_call)
        .item_id(item_id)
        .build()
}

/// A subagent's spawn or activity as the one call of the agent thread it
/// runs, whichever arrives first: its id is the thread's. A spawn whose
/// thread is not known yet waits for it. What an activity reported, a spawn
/// only fills in.
fn subagent_events(
    item: &Map<String, Value>,
    tool_call: Value,
    started: bool,
    item_id: Option<String>,
    state: &mut CodexAppServerTurnState,
) -> Vec<TurnStreamEvent> {
    let activity = tool_call.get("agent_thread_id").is_some();
    let threads = match tool_call["agent_thread_id"].as_str() {
        Some(thread_id) => vec![thread_id.to_string()],
        None => item
            .get("receiverThreadIds")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|id| id.as_str().map(str::to_string))
            .collect(),
    };
    let thread_id = match threads.as_slice() {
        [thread_id] => thread_id.clone(),
        [] if tool_call["status"] == "running" => {
            if let Some(item_id) = item_id {
                state.pending_spawns.insert(item_id, tool_call);
            }
            return Vec::new();
        }
        // ponytail: a spawn that ended without an agent, or named several,
        // stays its own call; split one per thread if Codex ever sends that.
        _ => {
            if let Some(item_id) = &item_id {
                state.pending_spawns.remove(item_id);
            }
            return vec![tool_call_event(tool_call, started, item_id)];
        }
    };
    // A spawn completes once its thread launched; the agent runs on until
    // its state says it ended.
    let mut tool_call = tool_call;
    if !activity && tool_call["status"] == "completed" {
        let state = agent_states(item)
            .into_iter()
            .find(|(id, _, _)| **id == thread_id)
            .map_or("running", |(_, status, _)| status);
        tool_call["status"] = json!(status_text(state, "running"));
    }
    // An end the spawn reports stands over the running an activity reported.
    let ended = Some(tool_call["status"].clone())
        .filter(|status| !activity && (status == "completed" || status == "failed"));
    let spawn = item_id
        .as_ref()
        .filter(|_| !activity)
        .and_then(|item_id| state.pending_spawns.remove(item_id));
    let existed = state.subagents.contains_key(&thread_id);
    let mut call = state
        .subagents
        .remove(&thread_id)
        .unwrap_or_else(|| json!({}));
    let prior_terminal = call
        .get("status")
        .filter(|status| *status == "completed" || *status == "failed")
        .cloned();
    let reported = call.get("agent_thread_id").is_some();
    for update in spawn.into_iter().chain([tool_call]) {
        let Value::Object(update) = update else {
            continue;
        };
        for (key, value) in update {
            if activity || !reported || call.get(&key).is_none() {
                call[key] = value;
            }
        }
    }
    if let Some(status) = ended {
        call["status"] = status;
    } else if call["status"] == "running" {
        // Stale spawn acknowledgements or late start activity must not reopen a terminal subagent.
        if let Some(status) = prior_terminal {
            call["status"] = status;
        }
    }
    if call.get("status").is_none() {
        call["status"] = json!("running");
    }
    call["id"] = json!(thread_id);
    state.subagents.insert(thread_id, call.clone());
    let started = started && !existed && call["status"] == "running";
    vec![tool_call_event(call, started, item_id)]
}

/// How many notifications and retained bytes from unidentified threads a turn
/// holds, matching the transport's queue byte budget.
const HELD_THREAD_MESSAGES: usize = 2048;
const HELD_THREAD_BYTES: usize = crate::stdio_transport::LIMITS.queue_bytes;

/// Approximate retained bytes of a JSON value, for bounding buffered messages.
fn json_value_bytes(value: &Value) -> usize {
    match value {
        Value::Null | Value::Bool(_) => 8,
        Value::Number(_) => 16,
        Value::String(text) => text.len().saturating_add(24),
        Value::Array(items) => items.iter().fold(24usize, |sum, item| {
            sum.saturating_add(json_value_bytes(item))
        }),
        Value::Object(entries) => entries.iter().fold(32usize, |sum, (key, val)| {
            sum.saturating_add(key.len())
                .saturating_add(24)
                .saturating_add(json_value_bytes(val))
        }),
    }
}

fn hold_thread_message(
    state: &mut CodexAppServerTurnState,
    thread_id: &str,
    message: &Value,
    max_bytes: usize,
) -> bool {
    let held = state.held_threads.values().map(Vec::len).sum::<usize>();
    let bytes = json_value_bytes(message);
    if held >= HELD_THREAD_MESSAGES || state.held_thread_bytes.saturating_add(bytes) > max_bytes {
        return false;
    }
    state.held_thread_bytes += bytes;
    state
        .held_threads
        .entry(thread_id.to_string())
        .or_default()
        .push((message.clone(), bytes));
    true
}

/// A notification from a subagent's own thread, translated as that
/// subagent's work under its call by the thread that started it, at any
/// depth; None for the turn's own thread. One from a thread not known yet
/// is held until a spawn or activity names it, as a subagent's thread may
/// report before its parent says it started.
pub(super) fn process_subagent_thread_message(
    message: &Value,
    turn_thread_id: &str,
    state: &mut CodexAppServerTurnState,
) -> Option<Vec<TurnStreamEvent>> {
    let thread_id = message.pointer("/params/threadId")?.as_str()?;
    if thread_id == turn_thread_id {
        return None;
    }
    if thread_owner(state, thread_id).is_none() {
        // ponytail: past the bound a never-named thread's output is dropped,
        // as any other thread's always was.
        hold_thread_message(state, thread_id, message, HELD_THREAD_BYTES);
        return Some(Vec::new());
    }
    let mut events = owned_thread_events(message, thread_id, turn_thread_id, state);
    events.extend(release_held_subagent_messages(turn_thread_id, state));
    Some(events)
}

/// The translator whose subagents include `thread_id`, with the thread it
/// translates: the turn's (None), or a subagent thread's, at any depth.
fn thread_owner<'a>(
    state: &'a mut CodexAppServerTurnState,
    thread_id: &str,
) -> Option<(Option<String>, &'a mut CodexAppServerTurnState)> {
    if state.subagents.contains_key(thread_id) {
        return Some((None, state));
    }
    state.subagent_threads.iter_mut().find_map(|(id, thread)| {
        thread_owner(thread, thread_id)
            .map(|(owner, thread)| (owner.or_else(|| Some(id.clone())), thread))
    })
}

/// A named thread's notification, translated by its owner. A subagent's
/// activity toward the turn's thread, itself, or a thread another owns, or
/// whose path is the root's or an ancestor's, is it messaging that agent,
/// not a subagent of its own.
fn owned_thread_events(
    message: &Value,
    thread_id: &str,
    turn_thread_id: &str,
    state: &mut CodexAppServerTurnState,
) -> Vec<TurnStreamEvent> {
    let item = message.pointer("/params/item").unwrap_or(&Value::Null);
    let activity = matches!(
        item["type"].as_str(),
        Some("subAgentActivity" | "SubAgentActivity")
    );
    let field = |keys: [&str; 2]| {
        keys.iter()
            .find_map(|key| item[*key].as_str())
            .filter(|_| activity)
    };
    if let Some(target) = field(["agent_thread_id", "agentThreadId"]) {
        if target == turn_thread_id
            || target == thread_id
            || thread_owner(state, target)
                .is_some_and(|(owner, _)| owner.as_deref() != Some(thread_id))
        {
            return Vec::new();
        }
    }
    let Some((owner_id, owner)) = thread_owner(state, thread_id) else {
        return Vec::new();
    };
    if let Some(path) = field(["agent_path", "agentPath"]) {
        let segments = |path: &str| {
            path.split('/')
                .filter(|segment| !segment.trim().is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>()
        };
        let target = segments(path);
        let own = owner.subagents[thread_id]["agent_path"]
            .as_str()
            .map(segments)
            .unwrap_or_default();
        if target.len() <= 1 || own.starts_with(&target) {
            return Vec::new();
        }
    }
    subagent_thread_events(message, thread_id, owner_id, owner)
}

/// The held output of threads now named, translated by their owners; what
/// it names in turn follows.
pub(super) fn release_held_subagent_messages(
    turn_thread_id: &str,
    state: &mut CodexAppServerTurnState,
) -> Vec<TurnStreamEvent> {
    let mut events = Vec::new();
    loop {
        let held: Vec<String> = state.held_threads.keys().cloned().collect();
        let Some(thread_id) = held
            .into_iter()
            .find(|thread_id| thread_owner(state, thread_id).is_some())
        else {
            return events;
        };
        let messages = state.held_threads.remove(&thread_id).unwrap_or_default();
        let released: usize = messages.iter().map(|(_, bytes)| *bytes).sum();
        state.held_thread_bytes = state.held_thread_bytes.saturating_sub(released);
        for (message, _) in messages {
            events.extend(owned_thread_events(
                &message,
                &thread_id,
                turn_thread_id,
                state,
            ));
        }
    }
}

/// A known subagent thread's notification as its work: its prompt fills
/// the call, which nests under `owner_id`'s when a subagent started it; its
/// text, tool calls and questions nest under it. Its turn's end, errors and
/// usage are not the turn's.
fn subagent_thread_events(
    message: &Value,
    thread_id: &str,
    owner_id: Option<String>,
    state: &mut CodexAppServerTurnState,
) -> Vec<TurnStreamEvent> {
    let mut events = Vec::new();
    if let Some(prompt) = message
        .pointer("/params/item")
        .and_then(Value::as_object)
        .and_then(user_message_text)
    {
        if let Some(call) = state
            .subagents
            .get_mut(thread_id)
            .filter(|call| call.get("prompt").is_none())
        {
            call["prompt"] = json!(prompt);
            let mut event = tool_call_event(call.clone(), false, Some(thread_id.to_string()));
            if let Some(owner_id) = owner_id {
                event.source.parent_call_id = Some(owner_id.clone());
                if let Some(tool_call) = event.tool_call.as_mut() {
                    tool_call["parent_call_id"] = json!(owner_id);
                }
            }
            events.push(event);
        }
    }
    let thread = state
        .subagent_threads
        .entry(thread_id.to_string())
        .or_default();
    events.extend(
        process_codex_app_server_message(message, thread)
            .into_iter()
            .filter(|event| {
                matches!(
                    event.kind,
                    TurnStreamEventKind::ContentDelta
                        | TurnStreamEventKind::ContentCompleted
                        | TurnStreamEventKind::ToolCallStarted
                        | TurnStreamEventKind::ToolCallUpdated
                        | TurnStreamEventKind::ToolCallCompleted
                        | TurnStreamEventKind::ToolCallFailed
                        | TurnStreamEventKind::RequestUserInputRequested
                )
            })
            .map(|mut event| {
                event.source.parent_call_id = Some(thread_id.to_string());
                if let Some(tool_call) = event.tool_call.as_mut().and_then(Value::as_object_mut) {
                    tool_call.insert("parent_call_id".to_string(), json!(thread_id));
                }
                event
            }),
    );
    events
}

/// A user message item's text, such as the prompt a subagent's thread
/// starts with.
fn user_message_text(item: &Map<String, Value>) -> Option<String> {
    let item_type = object_text(item, &["type"])?.to_ascii_lowercase();
    if !matches!(item_type.as_str(), "usermessage" | "user_message") {
        return None;
    }
    let text = item
        .get("content")?
        .as_array()?
        .iter()
        .filter_map(|entry| entry["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    non_empty(&text).map(str::to_string)
}

fn is_context_compaction_item(item: &Map<String, Value>) -> bool {
    object_text(item, &["type"]).is_some_and(|item_type| {
        item_type.to_ascii_lowercase().replace('_', "") == "contextcompaction"
    })
}

fn remember_agent_message_phase(
    item: &Map<String, Value>,
    state: &mut CodexAppServerTurnState,
) -> Option<String> {
    if !is_agent_message_item(item) {
        return None;
    }
    let item_id = object_text(item, &["id"])?;
    let phase = agent_message_phase(item)?;
    state.agent_message_phases.insert(item_id, phase.clone());
    Some(phase)
}

fn agent_message_phase(item: &Map<String, Value>) -> Option<String> {
    object_text(item, &["phase"]).map(|phase| phase.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_thread_buffer_enforces_byte_budget_and_releases_on_replay() {
        let mut state = CodexAppServerTurnState::default();
        let delta = |thread: &str, text: &str| {
            json!({
                "method": "item/agentMessage/delta",
                "params": {"threadId": thread, "turnId": "turn-child", "itemId": "msg-1", "delta": text}
            })
        };
        let first = delta("thread-a", &"a".repeat(200));
        let budget = json_value_bytes(&first) + 32;

        assert!(hold_thread_message(&mut state, "thread-a", &first, budget));
        assert!(!hold_thread_message(
            &mut state,
            "thread-b",
            &delta("thread-b", &"b".repeat(200)),
            budget
        ));
        assert_eq!(state.held_thread_bytes, json_value_bytes(&first));

        // Naming thread-a replays its held message and releases its byte budget.
        let started = json!({
            "method": "item/started",
            "params": {"threadId": "thread-parent", "turnId": "turn-1", "item": {
                "id": "act-1", "type": "subAgentActivity", "kind": "started",
                "agentThreadId": "thread-a", "agentPath": "/root/worker"
            }}
        });
        process_codex_app_server_message(&started, &mut state);
        let replayed = release_held_subagent_messages("thread-parent", &mut state);
        assert_eq!(replayed.len(), 1);
        assert_eq!(state.held_thread_bytes, 0);

        // With the budget released, another thread's message fits again.
        assert!(hold_thread_message(
            &mut state,
            "thread-b",
            &delta("thread-b", &"b".repeat(200)),
            budget
        ));
    }
}
