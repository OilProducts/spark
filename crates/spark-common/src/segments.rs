//! Provider-neutral projection of [`TurnStreamEvent`]s into transcript
//! segments — the shared shape rendered for both conversation turns and run
//! nodes. The projection mutates only a top-level `"segments"` array on the
//! supplied container and threads timestamps in from the caller, so replaying
//! identical events with identical timestamps is deterministic (chat passes
//! wall-clock; run journals pass each event's `emitted_at`).

use serde_json::{json, Map, Value};

use crate::events::{TurnStreamChannel, TurnStreamEvent, TurnStreamEventKind};

pub fn find_segment<'a>(snapshot: &'a Value, segment_id: &str) -> Option<&'a Value> {
    snapshot
        .get("segments")
        .and_then(Value::as_array)?
        .iter()
        .find(|segment| segment.get("id").and_then(Value::as_str) == Some(segment_id))
}

pub fn upsert_segment(snapshot: &mut Value, segment: Value) {
    let segment_id = segment.get("id").and_then(Value::as_str).unwrap_or("");
    if segment_id.is_empty() {
        return;
    }
    if let Some(segments) = snapshot
        .as_object_mut()
        .and_then(|object| object.get_mut("segments"))
        .and_then(Value::as_array_mut)
    {
        if let Some(existing) = segments
            .iter_mut()
            .find(|candidate| candidate.get("id").and_then(Value::as_str) == Some(segment_id))
        {
            *existing = segment;
        } else {
            segments.push(segment);
        }
    } else if let Some(object) = snapshot.as_object_mut() {
        object.insert("segments".to_string(), json!([segment]));
    }
}

pub fn next_turn_segment_order(snapshot: &Value, turn_id: &str) -> i64 {
    snapshot
        .get("segments")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|segment| segment.get("turn_id").and_then(Value::as_str) == Some(turn_id))
        .filter_map(|segment| segment.get("order").and_then(Value::as_i64))
        .max()
        .unwrap_or(0)
        + 1
}

pub fn set_value(target: &mut Value, key: &str, value: Value) {
    if let Some(object) = target.as_object_mut() {
        object.insert(key.to_string(), value);
    }
}

pub fn set_string_value(target: &mut Value, key: &str, value: &str) {
    set_value(target, key, json!(value));
}

pub fn remove_key(target: &mut Value, key: &str) {
    if let Some(object) = target.as_object_mut() {
        object.remove(key);
    }
}

pub fn non_empty_string(value: &str) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

pub fn truncate_utf8(value: &str, byte_limit: usize) -> (String, bool) {
    if value.len() <= byte_limit {
        return (value.to_string(), false);
    }
    let mut end = 0;
    for (index, ch) in value.char_indices() {
        let next = index + ch.len_utf8();
        if next > byte_limit {
            break;
        }
        end = next;
    }
    (value[..end].to_string(), true)
}

pub fn normalize_assistant_text(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn event_text(event: &TurnStreamEvent) -> Option<String> {
    event
        .content_delta
        .as_deref()
        .and_then(non_empty_string)
        .or_else(|| event.message.as_deref().and_then(non_empty_string))
}

/// Where a projection reads and writes segments: a transcript container
/// holding a top-level `"segments"` array (run nodes, tests), or a
/// conversation store's current rows. Reads see every earlier write.
pub trait SegmentStore {
    fn segment(&self, segment_id: &str) -> Option<Value>;
    /// One past the highest order among the turn's segments.
    fn next_segment_order(&self, turn_id: &str) -> i64;
    /// The turn's user message segment with the highest order.
    fn latest_user_message(&self, turn_id: &str) -> Option<Value>;
    /// An item's own segment and every `-after-` continuation of it.
    fn item_parts(&self, item_segment_id: &str) -> Vec<Value>;
    /// The turn's content: the fallback text of a completion without any.
    fn turn_content(&self, turn_id: &str) -> Option<String>;
    fn put_segment(&mut self, segment: Value);
}

impl SegmentStore for Value {
    fn segment(&self, segment_id: &str) -> Option<Value> {
        find_segment(self, segment_id).cloned()
    }

    fn next_segment_order(&self, turn_id: &str) -> i64 {
        next_turn_segment_order(self, turn_id)
    }

    fn latest_user_message(&self, turn_id: &str) -> Option<Value> {
        self.get("segments")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|segment| {
                segment.get("turn_id").and_then(Value::as_str) == Some(turn_id)
                    && segment.get("kind").and_then(Value::as_str) == Some("user_message")
            })
            .max_by_key(|segment| segment.get("order").and_then(Value::as_i64).unwrap_or(0))
            .cloned()
    }

    fn item_parts(&self, item_segment_id: &str) -> Vec<Value> {
        let continuation_prefix = format!("{item_segment_id}-after-");
        self.get("segments")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|segment| {
                segment
                    .get("id")
                    .and_then(Value::as_str)
                    .is_some_and(|id| id == item_segment_id || id.starts_with(&continuation_prefix))
            })
            .cloned()
            .collect()
    }

    // Containers without a "turns" array (run-node projections) have none.
    fn turn_content(&self, turn_id: &str) -> Option<String> {
        self.get("turns")
            .and_then(Value::as_array)?
            .iter()
            .find(|turn| turn.get("id").and_then(Value::as_str) == Some(turn_id))?
            .get("content")
            .and_then(Value::as_str)
            .map(str::to_string)
    }

    fn put_segment(&mut self, segment: Value) {
        upsert_segment(self, segment);
    }
}

pub fn materialize_segment_for_event<S: SegmentStore + ?Sized>(
    snapshot: &mut S,
    assistant_turn_id: &str,
    event: &TurnStreamEvent,
    now: &str,
    provider_sequence: Option<u64>,
) -> Option<Value> {
    match &event.kind {
        TurnStreamEventKind::ContentDelta
            if event.channel == Some(TurnStreamChannel::Reasoning) =>
        {
            let segment_id = continued_segment_id(
                snapshot,
                assistant_turn_id,
                &reasoning_segment_id(assistant_turn_id, event),
            );
            let mut segment = snapshot.segment(&segment_id).unwrap_or_else(|| {
                segment_shell(
                    &segment_id,
                    assistant_turn_id,
                    snapshot.next_segment_order(assistant_turn_id),
                    "reasoning",
                    "assistant",
                    "streaming",
                    now,
                    build_segment_source(event, None),
                )
            });
            stamp_parent_call_id(&mut segment, event);
            append_segment_content(&mut segment, event.content_delta.as_deref().unwrap_or(""));
            set_string_value(&mut segment, "status", "streaming");
            set_string_value(&mut segment, "updated_at", now);
            snapshot.put_segment(segment.clone());
            Some(segment)
        }
        TurnStreamEventKind::ContentDelta
            if event.channel == Some(TurnStreamChannel::Assistant) =>
        {
            let segment_id = continued_segment_id(
                snapshot,
                assistant_turn_id,
                &assistant_segment_id(assistant_turn_id, event),
            );
            let mut segment = snapshot.segment(&segment_id).unwrap_or_else(|| {
                let mut segment = segment_shell(
                    &segment_id,
                    assistant_turn_id,
                    snapshot.next_segment_order(assistant_turn_id),
                    "assistant_message",
                    "assistant",
                    "streaming",
                    now,
                    build_segment_source(event, None),
                );
                if let Some(phase) = normalized_assistant_phase(event.phase.as_deref()) {
                    set_string_value(&mut segment, "phase", &phase);
                }
                segment
            });
            stamp_parent_call_id(&mut segment, event);
            append_segment_content(&mut segment, event.content_delta.as_deref().unwrap_or(""));
            set_string_value(&mut segment, "status", "streaming");
            set_string_value(&mut segment, "updated_at", now);
            remove_key(&mut segment, "error");
            remove_key(&mut segment, "error_code");
            remove_key(&mut segment, "details");
            if let Some(phase) = normalized_assistant_phase(event.phase.as_deref()) {
                set_string_value(&mut segment, "phase", &phase);
            }
            snapshot.put_segment(segment.clone());
            Some(segment)
        }
        TurnStreamEventKind::ContentDelta if event.channel == Some(TurnStreamChannel::Plan) => {
            let segment_id = plan_segment_id(assistant_turn_id, event);
            let mut segment = snapshot.segment(&segment_id).unwrap_or_else(|| {
                segment_shell(
                    &segment_id,
                    assistant_turn_id,
                    snapshot.next_segment_order(assistant_turn_id),
                    "plan",
                    "assistant",
                    "streaming",
                    now,
                    build_segment_source(event, None),
                )
            });
            stamp_parent_call_id(&mut segment, event);
            append_segment_content(&mut segment, event.content_delta.as_deref().unwrap_or(""));
            set_string_value(&mut segment, "status", "streaming");
            set_string_value(&mut segment, "updated_at", now);
            remove_key(&mut segment, "error");
            snapshot.put_segment(segment.clone());
            Some(segment)
        }
        TurnStreamEventKind::ContentCompleted
            if event.channel == Some(TurnStreamChannel::Assistant) =>
        {
            let (segment_id, text) = continued_completed_text(
                snapshot,
                assistant_turn_id,
                &assistant_segment_id(assistant_turn_id, event),
                event_text(event),
            );
            let mut segment = snapshot.segment(&segment_id).unwrap_or_else(|| {
                segment_shell(
                    &segment_id,
                    assistant_turn_id,
                    snapshot.next_segment_order(assistant_turn_id),
                    "assistant_message",
                    "assistant",
                    "complete",
                    now,
                    build_segment_source(event, None),
                )
            });
            stamp_parent_call_id(&mut segment, event);
            if let Some(text) = text {
                set_string_value(&mut segment, "content", &text);
            } else if let Some(turn_content) = event_parent_call_id(event)
                .is_none()
                .then(|| snapshot.turn_content(assistant_turn_id))
                .flatten()
                .as_deref()
                .and_then(non_empty_string)
            {
                set_string_value(&mut segment, "content", &turn_content);
            }
            set_string_value(&mut segment, "status", "complete");
            set_string_value(&mut segment, "updated_at", now);
            set_string_value(&mut segment, "completed_at", now);
            remove_key(&mut segment, "error");
            remove_key(&mut segment, "error_code");
            remove_key(&mut segment, "details");
            if let Some(phase) = normalized_assistant_phase(event.phase.as_deref()) {
                set_string_value(&mut segment, "phase", &phase);
            }
            snapshot.put_segment(segment.clone());
            Some(segment)
        }
        TurnStreamEventKind::ContentCompleted
            if event.channel == Some(TurnStreamChannel::Reasoning) =>
        {
            let (segment_id, text) = continued_completed_text(
                snapshot,
                assistant_turn_id,
                &reasoning_segment_id(assistant_turn_id, event),
                event_text(event),
            );
            let mut segment = snapshot.segment(&segment_id).unwrap_or_else(|| {
                segment_shell(
                    &segment_id,
                    assistant_turn_id,
                    snapshot.next_segment_order(assistant_turn_id),
                    "reasoning",
                    "assistant",
                    "complete",
                    now,
                    build_segment_source(event, None),
                )
            });
            stamp_parent_call_id(&mut segment, event);
            if let Some(text) = text {
                set_string_value(&mut segment, "content", &text);
            }
            set_string_value(&mut segment, "status", "complete");
            set_string_value(&mut segment, "updated_at", now);
            set_string_value(&mut segment, "completed_at", now);
            snapshot.put_segment(segment.clone());
            Some(segment)
        }
        TurnStreamEventKind::ContentCompleted if event.channel == Some(TurnStreamChannel::Plan) => {
            let segment_id = plan_segment_id(assistant_turn_id, event);
            let mut segment = snapshot.segment(&segment_id).unwrap_or_else(|| {
                segment_shell(
                    &segment_id,
                    assistant_turn_id,
                    snapshot.next_segment_order(assistant_turn_id),
                    "plan",
                    "assistant",
                    "complete",
                    now,
                    build_segment_source(event, None),
                )
            });
            stamp_parent_call_id(&mut segment, event);
            if let Some(text) = event_text(event) {
                set_string_value(&mut segment, "content", &text);
            }
            set_string_value(&mut segment, "status", "complete");
            set_string_value(&mut segment, "updated_at", now);
            set_string_value(&mut segment, "completed_at", now);
            remove_key(&mut segment, "error");
            snapshot.put_segment(segment.clone());
            Some(segment)
        }
        TurnStreamEventKind::ContextCompactionStarted
        | TurnStreamEventKind::ContextCompactionCompleted => {
            let complete = event.kind == TurnStreamEventKind::ContextCompactionCompleted;
            let segment_id = context_compaction_segment_id(assistant_turn_id, event);
            let mut segment = snapshot.segment(&segment_id).unwrap_or_else(|| {
                segment_shell(
                    &segment_id,
                    assistant_turn_id,
                    snapshot.next_segment_order(assistant_turn_id),
                    "context_compaction",
                    "system",
                    if complete { "complete" } else { "running" },
                    now,
                    build_segment_source(event, None),
                )
            });
            // The backend may say how much the compaction freed.
            let content = match event.message.as_deref().and_then(non_empty_string) {
                Some(message) if complete => message,
                _ if complete => "Context compacted to continue the turn.".to_string(),
                _ => "Compacting conversation context...".to_string(),
            };
            set_string_value(&mut segment, "content", &content);
            set_string_value(
                &mut segment,
                "status",
                if complete { "complete" } else { "running" },
            );
            set_string_value(&mut segment, "updated_at", now);
            if complete {
                set_string_value(&mut segment, "completed_at", now);
            }
            remove_key(&mut segment, "error");
            snapshot.put_segment(segment.clone());
            Some(segment)
        }
        TurnStreamEventKind::RequestUserInputRequested => {
            let request = event
                .request_user_input
                .as_ref()
                .and_then(normalize_request_user_input_payload)?;
            let segment_id = request_user_input_segment_id(assistant_turn_id, event, &request);
            let mut segment = snapshot.segment(&segment_id).unwrap_or_else(|| {
                segment_shell(
                    &segment_id,
                    assistant_turn_id,
                    snapshot.next_segment_order(assistant_turn_id),
                    "request_user_input",
                    "system",
                    "pending",
                    now,
                    build_segment_source(event, None),
                )
            });
            if segment.get("status").and_then(Value::as_str) == Some("complete") {
                return None;
            }
            set_string_value(&mut segment, "status", "pending");
            set_string_value(&mut segment, "updated_at", now);
            set_string_value(
                &mut segment,
                "content",
                &request_user_input_segment_content(&request),
            );
            remove_key(&mut segment, "completed_at");
            remove_key(&mut segment, "error");
            set_value(&mut segment, "request_user_input", Value::Object(request));
            snapshot.put_segment(segment.clone());
            Some(segment)
        }
        TurnStreamEventKind::Other(kind) if is_model_tool_call_kind(kind) => {
            let tool_call = normalize_tool_call_payload(event.tool_call.as_ref()?);
            let segment_id = model_tool_segment_id(assistant_turn_id, event, &tool_call);
            let status = model_tool_call_status(kind, &tool_call);
            let mut segment = snapshot.segment(&segment_id).unwrap_or_else(|| {
                segment_shell(
                    &segment_id,
                    assistant_turn_id,
                    snapshot.next_segment_order(assistant_turn_id),
                    "model_tool_call",
                    "assistant",
                    &status,
                    now,
                    build_segment_source(event, tool_call_id(&tool_call).as_deref()),
                )
            });
            set_string_value(&mut segment, "status", &status);
            set_string_value(&mut segment, "updated_at", now);
            set_value(
                &mut segment,
                "source",
                build_segment_source(event, tool_call_id(&tool_call).as_deref()),
            );
            set_value(&mut segment, "tool_call", tool_call);
            stamp_parent_call_id(&mut segment, event);
            if status == "complete" || status == "failed" {
                set_string_value(&mut segment, "completed_at", now);
            }
            snapshot.put_segment(segment.clone());
            Some(segment)
        }
        TurnStreamEventKind::ToolCallUpdated if event.tool_call.is_none() => {
            let item_id = event.source.item_id.as_deref().and_then(non_empty_string)?;
            let segment_id = tool_segment_id(assistant_turn_id, event, &json!({ "id": item_id }));
            let mut segment = snapshot.segment(&segment_id)?;
            append_tool_call_output(&mut segment, event.content_delta.as_deref().unwrap_or(""));
            stamp_parent_call_id(&mut segment, event);
            set_string_value(&mut segment, "status", "running");
            remove_key(&mut segment, "completed_at");
            set_string_value(&mut segment, "updated_at", now);
            set_value(
                &mut segment,
                "source",
                build_segment_source(event, Some(&item_id)),
            );
            snapshot.put_segment(segment.clone());
            Some(segment)
        }
        TurnStreamEventKind::ToolCallStarted
        | TurnStreamEventKind::ToolCallUpdated
        | TurnStreamEventKind::ToolCallCompleted
        | TurnStreamEventKind::ToolCallFailed => {
            let tool_call = normalize_tool_call_payload(event.tool_call.as_ref()?);
            let segment_id = tool_segment_id(assistant_turn_id, event, &tool_call);
            let status = tool_call_status(event, &tool_call);
            let mut segment = snapshot.segment(&segment_id).unwrap_or_else(|| {
                segment_shell(
                    &segment_id,
                    assistant_turn_id,
                    snapshot.next_segment_order(assistant_turn_id),
                    "tool_call",
                    "system",
                    &status,
                    now,
                    build_segment_source(event, tool_call_id(&tool_call).as_deref()),
                )
            });
            set_string_value(&mut segment, "status", &status);
            set_string_value(&mut segment, "updated_at", now);
            set_value(&mut segment, "tool_call", tool_call);
            // After the payload replaces the segment's call, so the call
            // keeps the subagent it runs under.
            stamp_parent_call_id(&mut segment, event);
            if status == "running" {
                remove_key(&mut segment, "completed_at");
            } else {
                set_string_value(&mut segment, "completed_at", now);
            }
            snapshot.put_segment(segment.clone());
            Some(segment)
        }
        TurnStreamEventKind::TurnCompleted => {
            let segment_id = agent_event_segment_id(assistant_turn_id, event, provider_sequence);
            let mut segment = snapshot.segment(&segment_id).unwrap_or_else(|| {
                agent_event_segment_shell(
                    &segment_id,
                    assistant_turn_id,
                    snapshot.next_segment_order(assistant_turn_id),
                    "processing",
                    "complete",
                    now,
                    event,
                )
            });
            if let Some(status) = event.status.as_deref().and_then(non_empty_string) {
                set_string_value(&mut segment, "event_status", &status);
            }
            if let Some(phase) = event.phase.as_deref().and_then(non_empty_string) {
                set_string_value(&mut segment, "phase", &phase);
            }
            snapshot.put_segment(segment.clone());
            Some(segment)
        }
        // A user message delivered into the running turn, shown where it was
        // sent; the turn's later output follows it.
        TurnStreamEventKind::Other(kind) if kind == "user_message_delivered" => {
            let message_id = event.source.item_id.as_deref()?;
            let segment_id = format!("segment-user-message-{message_id}");
            // A turn's output replays its events; the message keeps its place.
            if let Some(segment) = snapshot.segment(&segment_id) {
                return Some(segment);
            }
            let mut segment = segment_shell(
                &segment_id,
                assistant_turn_id,
                snapshot.next_segment_order(assistant_turn_id),
                "user_message",
                "user",
                "complete",
                now,
                build_segment_source(event, None),
            );
            set_string_value(
                &mut segment,
                "content",
                event.message.as_deref().unwrap_or(""),
            );
            snapshot.put_segment(segment.clone());
            Some(segment)
        }
        TurnStreamEventKind::Other(kind) if kind == "user_message_not_delivered" => {
            let message_id = event.source.item_id.as_deref()?;
            let mut segment = snapshot.segment(&format!("segment-user-message-{message_id}"))?;
            set_string_value(&mut segment, "status", "failed");
            set_string_value(
                &mut segment,
                "error",
                event.message.as_deref().unwrap_or(""),
            );
            set_string_value(&mut segment, "updated_at", now);
            snapshot.put_segment(segment.clone());
            Some(segment)
        }
        TurnStreamEventKind::Other(kind) if is_agent_event_kind(kind) => {
            let segment_id = agent_event_segment_id(assistant_turn_id, event, provider_sequence);
            let (category, status) = match kind.as_str() {
                "session_start" => ("lifecycle", "running"),
                "session_end" => ("lifecycle", "complete"),
                "warning" => ("warning", "complete"),
                _ => ("session", "complete"),
            };
            let mut segment = snapshot.segment(&segment_id).unwrap_or_else(|| {
                agent_event_segment_shell(
                    &segment_id,
                    assistant_turn_id,
                    snapshot.next_segment_order(assistant_turn_id),
                    category,
                    status,
                    now,
                    event,
                )
            });
            if let Some(event_status) = event.status.as_deref().and_then(non_empty_string) {
                set_string_value(&mut segment, "event_status", &event_status);
            }
            snapshot.put_segment(segment.clone());
            Some(segment)
        }
        TurnStreamEventKind::Error => {
            let segment_id = assistant_segment_id(assistant_turn_id, event);
            let mut segment = snapshot.segment(&segment_id).unwrap_or_else(|| {
                segment_shell(
                    &segment_id,
                    assistant_turn_id,
                    snapshot.next_segment_order(assistant_turn_id),
                    "assistant_message",
                    "assistant",
                    "failed",
                    now,
                    build_segment_source(event, None),
                )
            });
            let message = event
                .error
                .clone()
                .or_else(|| event.message.clone())
                .unwrap_or_else(|| "Conversation turn failed.".to_string());
            stamp_parent_call_id(&mut segment, event);
            // The error goes in `error`; text streamed before it stays.
            if let Some(text) = event.content_delta.as_deref().and_then(non_empty_string) {
                set_string_value(&mut segment, "content", &text);
            }
            set_string_value(&mut segment, "status", "failed");
            set_string_value(&mut segment, "error", &message);
            if let Some(error_code) = event.error_code.as_deref().and_then(non_empty_string) {
                set_string_value(&mut segment, "error_code", &error_code);
            }
            if let Some(details) = event.details.as_ref() {
                set_value(&mut segment, "details", details.clone());
            }
            set_string_value(&mut segment, "updated_at", now);
            set_string_value(&mut segment, "completed_at", now);
            if let Some(phase) = normalized_assistant_phase(event.phase.as_deref()) {
                set_string_value(&mut segment, "phase", &phase);
            }
            snapshot.put_segment(segment.clone());
            Some(segment)
        }
        _ => None,
    }
}

/// Whether a segment is still transient: streaming, running or pending.
pub fn is_open_segment_status(status: &str) -> bool {
    matches!(status, "streaming" | "running" | "pending")
}

/// Finalize one still-transient segment at a turn boundary: complete
/// (tools yielded) or failed (tools missing their completion). Returns
/// whether it changed.
pub fn finalize_segment(segment: &mut Value, successful: bool, now: &str) -> bool {
    let status = segment.get("status").and_then(Value::as_str).unwrap_or("");
    if !is_open_segment_status(status) {
        return false;
    }
    let is_tool = matches!(
        segment.get("kind").and_then(Value::as_str),
        Some("tool_call" | "model_tool_call")
    );
    if successful {
        set_string_value(segment, "status", "complete");
        if is_tool {
            set_string_value(segment, "completion_reason", "turn_boundary_yield");
            if let Some(tool) = segment.get_mut("tool_call") {
                set_string_value(tool, "status", "yielded");
                set_string_value(tool, "completion_reason", "turn_boundary_yield");
            }
        }
    } else {
        set_string_value(segment, "status", "failed");
        if is_tool {
            set_string_value(segment, "error_code", "tool_completion_missing");
            if let Some(tool) = segment.get_mut("tool_call") {
                set_string_value(tool, "status", "failed");
                set_string_value(tool, "error_code", "tool_completion_missing");
            }
        }
    }
    set_string_value(segment, "updated_at", now);
    set_string_value(segment, "completed_at", now);
    true
}

/// Streamed output kept on a running tool segment, the size of the durable
/// transcript's inline preview. Each delta republishes its whole segment, so
/// an unbounded copy makes large outputs cost quadratic memory; the
/// completion event carries the full output.
// ponytail: a command yielded at a turn boundary keeps only this prefix in the
// transcript; no complete raw output is archived anywhere else.
pub const LIVE_TOOL_OUTPUT_LIMIT_BYTES: usize = 8 * 1024;

/// Appends streamed tool output to `output`, keeping only its bounded prefix.
pub fn append_bounded_tool_output(output: &mut String, delta: &str) {
    // A capped prefix ends within one UTF-8 character (4 bytes) of the limit;
    // appending past that would splice a later delta onto a cut one.
    if output.len() + 4 > LIVE_TOOL_OUTPUT_LIMIT_BYTES {
        return;
    }
    let (bounded, _) = truncate_utf8(&format!("{output}{delta}"), LIVE_TOOL_OUTPUT_LIMIT_BYTES);
    *output = bounded;
}

fn append_tool_call_output(segment: &mut Value, delta: &str) {
    let Some(tool_call) = segment
        .as_object_mut()
        .and_then(|segment| segment.get_mut("tool_call"))
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    let mut output = tool_call
        .get("output")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    append_bounded_tool_output(&mut output, delta);
    tool_call.insert("output".to_string(), json!(output));
}

pub fn is_agent_event_kind(kind: &str) -> bool {
    matches!(kind, "session_start" | "session_end" | "warning")
}

pub fn agent_event_segment_shell(
    segment_id: &str,
    assistant_turn_id: &str,
    order: i64,
    category: &str,
    status: &str,
    timestamp: &str,
    event: &TurnStreamEvent,
) -> Value {
    let mut segment = segment_shell(
        segment_id,
        assistant_turn_id,
        order,
        "agent_event",
        "system",
        status,
        timestamp,
        build_segment_source(event, None),
    );
    let event_kind = event
        .source
        .raw_kind
        .as_deref()
        .and_then(non_empty_string)
        .unwrap_or_else(|| event.kind.as_str().to_string());
    set_string_value(&mut segment, "event_kind", &event_kind);
    set_string_value(&mut segment, "category", category);
    if let Some(message) = event.message.as_deref().and_then(non_empty_string) {
        set_string_value(&mut segment, "content", &message);
        set_string_value(&mut segment, "message", &message);
    } else {
        set_string_value(&mut segment, "content", &event_kind);
    }
    if let Some(details) = event.details.as_ref() {
        set_value(&mut segment, "details", details.clone());
    }
    set_string_value(&mut segment, "updated_at", timestamp);
    set_string_value(&mut segment, "completed_at", timestamp);
    segment
}

/// Output for an item that was already streaming when a user message was
/// delivered continues in a segment after that message, so the transcript
/// keeps the order things happened in. A subagent's item is not split: the
/// message goes to the turn's own agent, not the subagent.
pub fn continued_segment_id<S: SegmentStore + ?Sized>(
    snapshot: &S,
    turn_id: &str,
    item_segment_id: &str,
) -> String {
    let order = |segment: &Value| segment.get("order").and_then(Value::as_i64).unwrap_or(0);
    let Some(item) = snapshot
        .segment(item_segment_id)
        .filter(|item| !is_subagent_segment(item))
    else {
        return item_segment_id.to_string();
    };
    match snapshot.latest_user_message(turn_id) {
        Some(message) if order(&message) > order(&item) => format!(
            "{item_segment_id}-after-{}",
            message.get("id").and_then(Value::as_str).unwrap_or("")
        ),
        _ => item_segment_id.to_string(),
    }
}

/// Where an item's full completed text goes, and what of it to write: an
/// item split by a delivered message completes with only the text its
/// earlier parts do not show, or completes its last part when they show it
/// all.
fn continued_completed_text<S: SegmentStore + ?Sized>(
    snapshot: &S,
    turn_id: &str,
    item_segment_id: &str,
    text: Option<String>,
) -> (String, Option<String>) {
    let segment_id = continued_segment_id(snapshot, turn_id, item_segment_id);
    if segment_id == item_segment_id {
        return (segment_id, text);
    }
    let mut parts = snapshot
        .item_parts(item_segment_id)
        .into_iter()
        .filter(|segment| segment.get("id").and_then(Value::as_str) != Some(segment_id.as_str()))
        .collect::<Vec<_>>();
    parts.sort_by_key(|segment| segment.get("order").and_then(Value::as_i64));
    let shown = parts
        .iter()
        .filter_map(|segment| segment.get("content").and_then(Value::as_str))
        .collect::<String>();
    let Some(rest) = text
        .as_deref()
        .and_then(|text| text.strip_prefix(shown.trim()))
    else {
        return (segment_id, text);
    };
    if let Some(rest) = non_empty_string(rest) {
        return (segment_id, Some(rest));
    }
    let last = parts.last().expect("a split item has an earlier part");
    (
        last.get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        last.get("content")
            .and_then(Value::as_str)
            .map(str::to_string),
    )
}

#[allow(clippy::too_many_arguments)]
pub fn segment_shell(
    segment_id: &str,
    turn_id: &str,
    order: i64,
    kind: &str,
    role: &str,
    status: &str,
    timestamp: &str,
    source: Value,
) -> Value {
    json!({
        "id": segment_id,
        "turn_id": turn_id,
        "order": order,
        "kind": kind,
        "role": role,
        "status": status,
        "timestamp": timestamp,
        "updated_at": timestamp,
        "content": "",
        "source": source,
    })
}

pub fn append_segment_content(segment: &mut Value, delta: &str) {
    if delta.is_empty() {
        return;
    }
    let mut content = segment
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    content.push_str(delta);
    set_string_value(segment, "content", &content);
}

pub fn build_segment_source(event: &TurnStreamEvent, call_id: Option<&str>) -> Value {
    let mut source = Map::new();
    if let Some(value) = event
        .source
        .backend
        .as_ref()
        .and_then(|value| non_empty_string(value))
    {
        source.insert("backend".to_string(), json!(value));
    }
    if let Some(value) = event
        .source
        .session_id
        .as_ref()
        .and_then(|value| non_empty_string(value))
    {
        source.insert("session_id".to_string(), json!(value));
    }
    if let Some(value) = event
        .source
        .app_thread_id
        .as_ref()
        .and_then(|value| non_empty_string(value))
    {
        source.insert("app_thread_id".to_string(), json!(value));
    }
    if let Some(value) = event
        .source
        .app_turn_id
        .as_ref()
        .and_then(|value| non_empty_string(value))
    {
        source.insert("app_turn_id".to_string(), json!(value));
    }
    if let Some(value) = event
        .source
        .item_id
        .as_ref()
        .and_then(|value| non_empty_string(value))
    {
        source.insert("item_id".to_string(), json!(value));
    }
    if let Some(value) = event.source.summary_index {
        source.insert("summary_index".to_string(), json!(value));
    }
    if let Some(value) = event
        .source
        .response_id
        .as_ref()
        .and_then(|value| non_empty_string(value))
    {
        source.insert("response_id".to_string(), json!(value));
    }
    if let Some(value) = event
        .source
        .raw_kind
        .as_ref()
        .and_then(|value| non_empty_string(value))
    {
        source.insert("raw_kind".to_string(), json!(value));
    }
    if let Some(value) = call_id.and_then(non_empty_string) {
        source.insert("call_id".to_string(), json!(value));
    }
    Value::Object(source)
}

/// The subagent call an event's agent runs under, from its source or its
/// tool call; None for the turn's own agent.
pub fn event_parent_call_id(event: &TurnStreamEvent) -> Option<String> {
    event
        .source
        .parent_call_id
        .as_deref()
        .and_then(non_empty_string)
        .or_else(|| {
            event
                .tool_call
                .as_ref()?
                .get("parent_call_id")?
                .as_str()
                .and_then(non_empty_string)
        })
}

/// Marks a segment as a subagent's, so the turn's own reply never reads it.
/// A segment already marked stays its subagent's when a later event omits it.
fn stamp_parent_call_id(segment: &mut Value, event: &TurnStreamEvent) {
    let Some(parent_call_id) = event_parent_call_id(event).or_else(|| {
        segment
            .get("parent_call_id")
            .and_then(Value::as_str)
            .and_then(non_empty_string)
    }) else {
        return;
    };
    set_string_value(segment, "parent_call_id", &parent_call_id);
    if let Some(tool_call) = segment.get_mut("tool_call").and_then(Value::as_object_mut) {
        if tool_call
            .get("parent_call_id")
            .and_then(Value::as_str)
            .and_then(non_empty_string)
            .is_none()
        {
            tool_call.insert("parent_call_id".to_string(), Value::String(parent_call_id));
        }
    }
}

/// Whether a segment is a subagent's rather than the turn's own agent's.
pub fn is_subagent_segment(segment: &Value) -> bool {
    segment
        .get("parent_call_id")
        .and_then(Value::as_str)
        .is_some_and(|id| !id.trim().is_empty())
}

/// A subagent's text segment id, in its own `segment-subagent-` namespace so
/// no turn item id can alias it; the parent call id is length-prefixed so
/// two calls' ids never run into each other.
fn subagent_segment_id(kind: &str, turn_id: &str, event: &TurnStreamEvent) -> Option<String> {
    let parent_call_id = event_parent_call_id(event)?;
    let scope = event
        .source
        .app_turn_id
        .as_deref()
        .and_then(non_empty_string)
        .unwrap_or_else(|| turn_id.to_string());
    let item_id = event
        .source
        .item_id
        .as_deref()
        .and_then(non_empty_string)
        .unwrap_or_else(|| kind.to_string());
    Some(format!(
        "segment-subagent-{}-{parent_call_id}-{kind}-{scope}-{item_id}",
        parent_call_id.len()
    ))
}

pub fn reasoning_segment_id(turn_id: &str, event: &TurnStreamEvent) -> String {
    let summary_index = event.source.summary_index.unwrap_or(0);
    if let Some(id) = subagent_segment_id("reasoning", turn_id, event) {
        return format!("{id}-{summary_index}");
    }
    let app_turn_id = event
        .source
        .app_turn_id
        .as_deref()
        .and_then(non_empty_string)
        .unwrap_or_else(|| turn_id.to_string());
    let item_id = event
        .source
        .item_id
        .as_deref()
        .and_then(non_empty_string)
        .unwrap_or_else(|| "reasoning".to_string());
    format!("segment-reasoning-{app_turn_id}-{item_id}-{summary_index}")
}

pub fn assistant_segment_id(turn_id: &str, event: &TurnStreamEvent) -> String {
    if let Some(id) = subagent_segment_id("assistant", turn_id, event) {
        return id;
    }
    match (
        event
            .source
            .app_turn_id
            .as_deref()
            .and_then(non_empty_string),
        event.source.item_id.as_deref().and_then(non_empty_string),
    ) {
        (Some(app_turn_id), Some(item_id)) => {
            format!("segment-assistant-{app_turn_id}-{item_id}")
        }
        _ => format!("segment-assistant-{turn_id}"),
    }
}

pub fn plan_segment_id(turn_id: &str, event: &TurnStreamEvent) -> String {
    if let Some(id) = subagent_segment_id("plan", turn_id, event) {
        return id;
    }
    match (
        event
            .source
            .app_turn_id
            .as_deref()
            .and_then(non_empty_string),
        event.source.item_id.as_deref().and_then(non_empty_string),
    ) {
        (Some(app_turn_id), Some(item_id)) => {
            format!("segment-plan-{app_turn_id}-{item_id}")
        }
        _ => format!("segment-plan-{turn_id}"),
    }
}

/// Lifecycle event kinds that occur at most once per turn; their segment
/// identity needs no discriminator beyond the turn scope and kind, so any
/// replay converges on the same segment.
const SINGLETON_LIFECYCLE_EVENT_KINDS: &[&str] = &[
    "turn_completed",
    "turn_failed",
    "turn_started",
    "session_start",
    "session_end",
    "session_configured",
];

pub fn is_singleton_lifecycle_event_kind(kind: &str) -> bool {
    SINGLETON_LIFECYCLE_EVENT_KINDS.contains(&kind)
}

/// Identity is derived only from durable provider facts: app turn + item id
/// when item-backed, app turn + kind for once-per-turn lifecycle events, and
/// the appended provider-event sequence for repeatable itemless events. The
/// mutable order counter must never leak into identity — an id minted from it
/// can never dedupe on replay.
pub fn agent_event_segment_id(
    turn_id: &str,
    event: &TurnStreamEvent,
    provider_sequence: Option<u64>,
) -> String {
    let kind = event
        .source
        .raw_kind
        .as_deref()
        .and_then(non_empty_string)
        .unwrap_or_else(|| event.kind.as_str().to_string());
    let scope = event
        .source
        .app_turn_id
        .as_deref()
        .and_then(non_empty_string)
        .unwrap_or_else(|| turn_id.to_string());
    if let Some(item_id) = event.source.item_id.as_deref().and_then(non_empty_string) {
        return format!("segment-agent-event-{scope}-{kind}-{item_id}");
    }
    if is_singleton_lifecycle_event_kind(&kind) {
        return format!("segment-agent-event-{scope}-{kind}");
    }
    match provider_sequence {
        Some(sequence) => format!("segment-agent-event-{scope}-{kind}-seq{sequence}"),
        None => format!("segment-agent-event-{scope}-{kind}"),
    }
}

pub fn context_compaction_segment_id(turn_id: &str, event: &TurnStreamEvent) -> String {
    let app_turn_id = event
        .source
        .app_turn_id
        .as_deref()
        .and_then(non_empty_string)
        .unwrap_or_else(|| turn_id.to_string());
    format!("segment-context-compaction-{app_turn_id}")
}

pub fn tool_segment_id(turn_id: &str, event: &TurnStreamEvent, tool_call: &Value) -> String {
    let app_turn_id = event
        .source
        .app_turn_id
        .as_deref()
        .and_then(non_empty_string)
        .unwrap_or_else(|| turn_id.to_string());
    let call_id = tool_call_id(tool_call)
        .or_else(|| event.source.item_id.as_deref().and_then(non_empty_string))
        .unwrap_or_else(|| "tool".to_string());
    format!("segment-tool-{app_turn_id}-{call_id}")
}

pub fn model_tool_segment_id(turn_id: &str, event: &TurnStreamEvent, tool_call: &Value) -> String {
    let app_turn_id = event
        .source
        .app_turn_id
        .as_deref()
        .and_then(non_empty_string)
        .unwrap_or_else(|| turn_id.to_string());
    let call_id = tool_call_id(tool_call)
        .or_else(|| event.source.item_id.as_deref().and_then(non_empty_string))
        .unwrap_or_else(|| "model-tool".to_string());
    format!("segment-model-tool-{app_turn_id}-{call_id}")
}

pub fn request_user_input_segment_id(
    turn_id: &str,
    event: &TurnStreamEvent,
    request: &Map<String, Value>,
) -> String {
    let app_turn_id = event
        .source
        .app_turn_id
        .as_deref()
        .and_then(non_empty_string)
        .unwrap_or_else(|| turn_id.to_string());
    let request_id = request
        .get("request_id")
        .and_then(Value::as_str)
        .and_then(non_empty_string)
        .or_else(|| event.source.item_id.as_deref().and_then(non_empty_string))
        .unwrap_or_else(|| "request".to_string());
    format!("segment-request-user-input-{app_turn_id}-{request_id}")
}

/// Canonicalizes a tool-call payload for display. rust_llm payloads already
/// carry `title`/`kind`/`file_paths` and pass through untouched; raw codex
/// app-server items (`type`/`command`/`aggregatedOutput`) gain the canonical
/// display fields without losing any raw keys.
pub fn normalize_tool_call_payload(raw: &Value) -> Value {
    let Some(object) = raw.as_object() else {
        return raw.clone();
    };
    if object.contains_key("title") {
        let Some(normalized) = object
            .get("status")
            .and_then(Value::as_str)
            .and_then(normalized_tool_payload_status)
        else {
            return raw.clone();
        };
        let mut out = object.clone();
        out.insert("status".to_string(), json!(normalized));
        return Value::Object(out);
    }
    let mut out = object.clone();
    let item_type = object
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !out.contains_key("kind") {
        let kind = match item_type {
            "commandExecution" => "command_execution",
            "fileChange" => "file_change",
            _ => "dynamic_tool",
        };
        out.insert("kind".to_string(), json!(kind));
    }
    let command = object
        .get("command")
        .and_then(Value::as_str)
        .and_then(non_empty_string);
    let title = command
        .as_deref()
        .and_then(|command| command.lines().next())
        .map(str::trim)
        .and_then(non_empty_string)
        .or_else(|| {
            object
                .get("name")
                .and_then(Value::as_str)
                .and_then(non_empty_string)
        })
        .or_else(|| non_empty_string(item_type))
        .unwrap_or_else(|| "Tool call".to_string());
    out.insert("title".to_string(), json!(title));
    if !out.contains_key("output") {
        if let Some(output) = object
            .get("aggregatedOutput")
            .and_then(Value::as_str)
            .and_then(non_empty_string)
        {
            out.insert("output".to_string(), json!(output));
        }
    }
    if !out.contains_key("file_paths") {
        let paths: Vec<String> = object
            .get("changes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|change| {
                change
                    .get("path")
                    .and_then(Value::as_str)
                    .and_then(non_empty_string)
                    .or_else(|| change.as_str().and_then(non_empty_string))
            })
            .collect();
        out.insert("file_paths".to_string(), json!(paths));
    }
    if let Some(normalized) = object
        .get("status")
        .and_then(Value::as_str)
        .and_then(normalized_tool_payload_status)
    {
        out.insert("status".to_string(), json!(normalized));
    }
    Value::Object(out)
}

fn normalized_tool_payload_status(status: &str) -> Option<&'static str> {
    match status {
        "in_progress" | "inProgress" | "started" | "pending" => Some("running"),
        "declined" | "errored" => Some("failed"),
        _ => None,
    }
}

pub fn tool_call_id(tool_call: &Value) -> Option<String> {
    tool_call
        .get("id")
        .and_then(Value::as_str)
        .and_then(non_empty_string)
}

pub fn tool_call_status(event: &TurnStreamEvent, tool_call: &Value) -> String {
    let raw_status = tool_call
        .get("status")
        .and_then(Value::as_str)
        .and_then(non_empty_string)
        .or_else(|| event.status.as_deref().and_then(non_empty_string));
    if let Some(raw_status) = raw_status {
        return match raw_status.as_str() {
            "started" | "updated" | "pending" | "streaming" | "in_progress" | "inProgress" => {
                "running".to_string()
            }
            "completed" => "complete".to_string(),
            other => other.to_string(),
        };
    }
    match &event.kind {
        TurnStreamEventKind::ToolCallStarted | TurnStreamEventKind::ToolCallUpdated => {
            "running".to_string()
        }
        TurnStreamEventKind::ToolCallFailed => "failed".to_string(),
        _ => "complete".to_string(),
    }
}

pub fn is_model_tool_call_kind(kind: &str) -> bool {
    matches!(
        kind,
        "model_tool_call_start" | "model_tool_call_delta" | "model_tool_call_end"
    )
}

pub fn model_tool_call_status(kind: &str, tool_call: &Value) -> String {
    let raw_status = tool_call
        .get("status")
        .and_then(Value::as_str)
        .and_then(non_empty_string);
    if let Some(raw_status) = raw_status {
        return match raw_status.as_str() {
            "completed" | "complete" => "complete".to_string(),
            "failed" => "failed".to_string(),
            _ => "running".to_string(),
        };
    }
    match kind {
        "model_tool_call_end" => "complete".to_string(),
        _ => "running".to_string(),
    }
}

pub fn normalized_assistant_phase(phase: Option<&str>) -> Option<String> {
    phase.and_then(non_empty_string).map(|value| {
        value
            .trim()
            .to_lowercase()
            .replace('-', "_")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join("_")
    })
}

pub fn normalize_request_user_input_payload(payload: &Value) -> Option<Map<String, Value>> {
    let object = payload.as_object()?;
    let request_id = object
        .get("request_id")
        .or_else(|| object.get("itemId"))
        .and_then(Value::as_str)
        .and_then(non_empty_string)?;
    let raw_questions = object.get("questions").and_then(Value::as_array)?;
    let mut questions = Vec::new();
    for (index, raw_question) in raw_questions.iter().enumerate() {
        let Some(question) = raw_question.as_object() else {
            continue;
        };
        let prompt = question
            .get("question")
            .and_then(Value::as_str)
            .and_then(non_empty_string);
        let Some(prompt) = prompt else {
            continue;
        };
        let options = question
            .get("options")
            .and_then(Value::as_array)
            .map(|options| {
                options
                    .iter()
                    .filter_map(|option| {
                        let option = option.as_object()?;
                        let label = option
                            .get("label")
                            .and_then(Value::as_str)
                            .and_then(non_empty_string)?;
                        let mut output = Map::new();
                        output.insert("label".to_string(), json!(label));
                        if let Some(description) = option
                            .get("description")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                        {
                            output.insert("description".to_string(), json!(description));
                        }
                        Some(Value::Object(output))
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let question_type = question
            .get("question_type")
            .and_then(Value::as_str)
            .and_then(non_empty_string)
            .unwrap_or_else(|| {
                if options.is_empty() {
                    "FREEFORM".to_string()
                } else {
                    "MULTIPLE_CHOICE".to_string()
                }
            });
        questions.push(json!({
            "id": question
                .get("id")
                .and_then(Value::as_str)
                .and_then(non_empty_string)
                .unwrap_or_else(|| format!("question-{}", index + 1)),
            "header": question
                .get("header")
                .and_then(Value::as_str)
                .and_then(non_empty_string)
                .unwrap_or_else(|| format!("Question {}", index + 1)),
            "question": prompt,
            "question_type": question_type,
            "options": options,
            "allow_other": question
                .get("allow_other")
                .or_else(|| question.get("isOther"))
                .and_then(Value::as_bool)
                .unwrap_or(false),
            "is_secret": question
                .get("is_secret")
                .or_else(|| question.get("isSecret"))
                .and_then(Value::as_bool)
                .unwrap_or(false),
        }));
    }
    // A form question carries its form, and its reply once answered, as asked.
    let form = object.get("form").filter(|form| form.is_object());
    if questions.is_empty() && form.is_none() {
        return None;
    }
    let answers = object
        .get("answers")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut output = Map::new();
    output.insert("request_id".to_string(), json!(request_id));
    output.insert(
        "status".to_string(),
        json!(normalize_request_user_input_status(
            object.get("status").and_then(Value::as_str)
        )),
    );
    output.insert("questions".to_string(), Value::Array(questions));
    output.insert("answers".to_string(), Value::Object(answers));
    if let Some(form) = form {
        output.insert("form".to_string(), form.clone());
        if let Some(reply) = object.get("reply").filter(|reply| reply.is_object()) {
            output.insert("reply".to_string(), reply.clone());
        }
    }
    for key in ["app_thread_id", "app_turn_id"] {
        if let Some(value) = object
            .get(key)
            .and_then(Value::as_str)
            .and_then(non_empty_string)
        {
            output.insert(key.to_string(), json!(value));
        }
    }
    if let Some(submitted_at) = object.get("submitted_at").and_then(Value::as_str) {
        output.insert("submitted_at".to_string(), json!(submitted_at));
    }
    Some(output)
}

pub fn normalize_request_user_input_status(status: Option<&str>) -> &'static str {
    match status {
        Some("answered") => "answered",
        Some("expired") => "expired",
        _ => "pending",
    }
}

pub fn request_user_input_segment_content(request: &Map<String, Value>) -> String {
    match request.get("status").and_then(Value::as_str) {
        Some("answered" | "expired") => request_user_input_answer_summary(request),
        _ => request_user_input_prompt_summary(request),
    }
}

pub fn request_user_input_prompt_summary(request: &Map<String, Value>) -> String {
    if let Some(message) = request
        .get("form")
        .and_then(|form| form["message"].as_str())
        .map(normalize_assistant_text)
        .filter(|message| !message.is_empty())
    {
        return message;
    }
    let prompts = request
        .get("questions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|question| {
            question
                .get("question")
                .and_then(Value::as_str)
                .map(normalize_assistant_text)
                .filter(|value| !value.is_empty())
        })
        .collect::<Vec<_>>();
    match prompts.len() {
        0 => "User input requested.".to_string(),
        1 => prompts[0].clone(),
        count => format!("{count} questions need user input."),
    }
}

pub fn request_user_input_answer_summary(request: &Map<String, Value>) -> String {
    if let (Some(form), Some(reply)) = (
        request.get("form"),
        request.get("reply").and_then(|reply| {
            serde_json::from_value::<crate::forms::FormReply>(reply.clone()).ok()
        }),
    ) {
        return crate::forms::reply_summary(&form["schema"], &reply);
    }
    let answers = request
        .get("answers")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let lines = request
        .get("questions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|question| {
            let prompt = question
                .get("question")
                .and_then(Value::as_str)
                .map(normalize_assistant_text)
                .unwrap_or_default();
            let question_id = question.get("id").and_then(Value::as_str)?;
            let answer = answers
                .get(question_id)
                .and_then(Value::as_str)
                .map(normalize_assistant_text)
                .unwrap_or_default();
            (!prompt.is_empty() && !answer.is_empty())
                .then(|| format!("{prompt}\nAnswer: {answer}"))
        })
        .collect::<Vec<_>>();
    if lines.is_empty() {
        request_user_input_prompt_summary(request)
    } else {
        lines.join("\n\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assistant_delta(text: &str, item_id: Option<&str>) -> TurnStreamEvent {
        let mut event = TurnStreamEvent::content_delta(TurnStreamChannel::Assistant, text);
        event.source.item_id = item_id.map(str::to_string);
        event
    }

    fn completed_content(channel: TurnStreamChannel, text: &str, item_id: &str) -> TurnStreamEvent {
        let mut event = TurnStreamEvent::content_delta(channel, text);
        event.kind = TurnStreamEventKind::ContentCompleted;
        event.source.item_id = Some(item_id.to_string());
        event
    }

    fn command_started(item_id: &str) -> TurnStreamEvent {
        TurnStreamEvent {
            kind: TurnStreamEventKind::ToolCallStarted,
            channel: None,
            source: crate::events::TurnStreamSource {
                item_id: Some(item_id.to_string()),
                raw_kind: Some("tool_item_started".to_string()),
                ..crate::events::TurnStreamSource::default()
            },
            content_delta: None,
            message: None,
            tool_call: Some(json!({
                "id": item_id,
                "kind": "command_execution",
                "status": "running",
                "title": "Run command",
                "command": "cargo test",
                "output": Value::Null,
                "file_paths": [],
            })),
            request_user_input: None,
            token_usage: None,
            error: None,
            error_code: None,
            details: None,
            phase: None,
            status: None,
        }
    }

    fn command_output_delta(item_id: &str, delta: &str) -> TurnStreamEvent {
        TurnStreamEvent {
            kind: TurnStreamEventKind::ToolCallUpdated,
            channel: None,
            source: crate::events::TurnStreamSource {
                item_id: Some(item_id.to_string()),
                raw_kind: Some("command_output_delta".to_string()),
                ..crate::events::TurnStreamSource::default()
            },
            content_delta: Some(delta.to_string()),
            message: Some(delta.to_string()),
            tool_call: None,
            request_user_input: None,
            token_usage: None,
            error: None,
            error_code: None,
            details: None,
            phase: None,
            status: None,
        }
    }

    #[test]
    fn replaying_identical_events_and_timestamps_is_deterministic() {
        let events = vec![
            assistant_delta("Hello", None),
            assistant_delta(" world", None),
        ];
        let project = || {
            let mut container = serde_json::json!({});
            for (index, event) in events.iter().enumerate() {
                let now = format!("2026-07-08T10:00:{:02}Z", index);
                materialize_segment_for_event(&mut container, "turn-1", event, &now, None);
            }
            container
        };
        assert_eq!(project(), project());
    }

    #[test]
    fn segment_orders_are_scoped_per_turn_id() {
        let mut container = serde_json::json!({});
        materialize_segment_for_event(
            &mut container,
            "turn-a",
            &assistant_delta("a", Some("item-a")),
            "2026-07-08T10:00:00Z",
            None,
        );
        materialize_segment_for_event(
            &mut container,
            "turn-b",
            &assistant_delta("b", Some("item-b")),
            "2026-07-08T10:00:01Z",
            None,
        );
        let segments = container["segments"].as_array().expect("segments");
        assert_eq!(segments.len(), 2);
        // Each turn gets its own order counter starting at 1.
        assert_eq!(segments[0]["order"], 1);
        assert_eq!(segments[1]["order"], 1);
    }

    #[test]
    fn canonical_turn_content_uses_item_ids_and_preserves_stream_order() {
        let mut container = serde_json::json!({});
        let mut events = [
            completed_content(TurnStreamChannel::Assistant, "Inspecting.", "block-1"),
            command_started("tool-1"),
            completed_content(TurnStreamChannel::Assistant, "Testing.", "block-2"),
        ];
        events[0].source.app_turn_id = Some("app-turn".to_string());
        events[2].source.app_turn_id = Some("app-turn".to_string());
        for (index, event) in events.iter().enumerate() {
            materialize_segment_for_event(
                &mut container,
                "turn-1",
                event,
                &format!("2026-07-08T10:00:0{index}Z"),
                None,
            );
        }

        let segments = container["segments"].as_array().expect("segments");
        assert_eq!(
            segments
                .iter()
                .map(|segment| (
                    segment["id"].as_str().unwrap(),
                    segment["order"].as_u64().unwrap()
                ))
                .collect::<Vec<_>>(),
            vec![
                ("segment-assistant-app-turn-block-1", 1),
                ("segment-tool-turn-1-tool-1", 2),
                ("segment-assistant-app-turn-block-2", 3),
            ]
        );
        assert_eq!(segments[0]["content"], "Inspecting.");
    }

    #[test]
    fn completion_is_authoritative_and_final_answer_promotes_in_place() {
        let mut container = serde_json::json!({});
        let mut delta = assistant_delta("Dra", Some("block-1"));
        delta.source.app_turn_id = Some("app-turn".to_string());
        delta.phase = Some("commentary".to_string());
        let mut completed = completed_content(TurnStreamChannel::Assistant, "Draft.", "block-1");
        completed.source.app_turn_id = Some("app-turn".to_string());
        completed.phase = Some("commentary".to_string());
        let mut final_answer =
            completed_content(TurnStreamChannel::Assistant, "Final answer.", "block-1");
        final_answer.source.app_turn_id = Some("app-turn".to_string());
        final_answer.phase = Some("final_answer".to_string());

        for event in [delta, completed, final_answer] {
            materialize_segment_for_event(
                &mut container,
                "turn-1",
                &event,
                "2026-07-08T10:00:00Z",
                None,
            );
        }

        let segments = container["segments"].as_array().expect("segments");
        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0]["content"], "Final answer.");
        assert_eq!(segments[0]["phase"], "final_answer");
    }

    #[test]
    fn distinct_thinking_item_ids_create_distinct_reasoning_segments() {
        let mut container = serde_json::json!({});
        for (index, event) in [
            completed_content(TurnStreamChannel::Reasoning, "First thought", "block-1"),
            completed_content(TurnStreamChannel::Reasoning, "Second thought", "block-2"),
        ]
        .iter()
        .enumerate()
        {
            materialize_segment_for_event(
                &mut container,
                "turn-1",
                event,
                &format!("2026-07-08T10:00:0{index}Z"),
                None,
            );
        }
        assert_eq!(container["segments"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn command_output_deltas_update_started_tool_segments_without_full_tool_payload() {
        let mut container = serde_json::json!({});
        materialize_segment_for_event(
            &mut container,
            "turn-1",
            &command_started("cmd-1"),
            "2026-07-08T10:00:00Z",
            None,
        );
        let delta_segment = materialize_segment_for_event(
            &mut container,
            "turn-1",
            &command_output_delta("cmd-1", "running output\n"),
            "2026-07-08T10:00:01Z",
            None,
        )
        .expect("delta updates existing command segment");

        assert_eq!(delta_segment["kind"], "tool_call");
        assert_eq!(delta_segment["status"], "running");
        assert_eq!(delta_segment["tool_call"]["command"], "cargo test");
        assert_eq!(delta_segment["tool_call"]["output"], "running output\n");
        assert_eq!(delta_segment["source"]["raw_kind"], "command_output_delta");

        let segments = container["segments"].as_array().expect("segments");
        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0]["tool_call"]["output"], "running output\n");
    }

    #[test]
    fn command_output_deltas_stop_growing_the_segment_at_the_preview_limit() {
        let mut container = serde_json::json!({});
        materialize_segment_for_event(
            &mut container,
            "turn-1",
            &command_started("cmd-1"),
            "2026-07-08T10:00:00Z",
            None,
        );
        // 3-byte characters, so the limit falls inside one.
        let chunk = "€".repeat(1000);
        for _ in 0..10 {
            materialize_segment_for_event(
                &mut container,
                "turn-1",
                &command_output_delta("cmd-1", &chunk),
                "2026-07-08T10:00:01Z",
                None,
            );
        }
        materialize_segment_for_event(
            &mut container,
            "turn-1",
            &command_output_delta("cmd-1", "x"),
            "2026-07-08T10:00:02Z",
            None,
        );

        let output = container["segments"][0]["tool_call"]["output"]
            .as_str()
            .expect("output");
        assert!(output.len() <= LIVE_TOOL_OUTPUT_LIMIT_BYTES);
        assert!(output.len() + 4 > LIVE_TOOL_OUTPUT_LIMIT_BYTES);
        assert!(chunk.repeat(10).starts_with(output));
    }

    /// Applies [`finalize_segment`] to every segment, returning those it changed.
    fn finalize_turn(snapshot: &mut Value, successful: bool, now: &str) -> Vec<Value> {
        snapshot["segments"]
            .as_array_mut()
            .into_iter()
            .flatten()
            .filter_map(|segment| {
                finalize_segment(segment, successful, now).then(|| segment.clone())
            })
            .collect()
    }

    #[test]
    fn turn_boundary_yields_unmatched_tools_without_losing_output_and_is_idempotent() {
        let mut container = serde_json::json!({});
        materialize_segment_for_event(
            &mut container,
            "turn-1",
            &command_started("cmd-1"),
            "2026-07-08T10:00:00Z",
            None,
        );
        materialize_segment_for_event(
            &mut container,
            "turn-1",
            &command_output_delta("cmd-1", "captured"),
            "2026-07-08T10:00:01Z",
            None,
        );

        let changed = finalize_turn(&mut container, true, "2026-07-08T10:00:02Z");
        assert_eq!(changed.len(), 1);
        assert_eq!(changed[0]["status"], "complete");
        assert_eq!(changed[0]["tool_call"]["status"], "yielded");
        assert_eq!(changed[0]["tool_call"]["output"], "captured");
        assert_eq!(
            changed[0]["tool_call"]["completion_reason"],
            "turn_boundary_yield"
        );
        assert!(finalize_turn(&mut container, true, "2026-07-08T10:00:02Z").is_empty());
    }

    fn turn_completed_event(app_turn_id: Option<&str>) -> TurnStreamEvent {
        TurnStreamEvent {
            kind: TurnStreamEventKind::TurnCompleted,
            channel: None,
            source: crate::events::TurnStreamSource {
                app_turn_id: app_turn_id.map(str::to_string),
                raw_kind: Some("turn_completed".to_string()),
                ..crate::events::TurnStreamSource::default()
            },
            content_delta: None,
            message: None,
            tool_call: None,
            request_user_input: None,
            token_usage: None,
            error: None,
            error_code: None,
            details: None,
            phase: None,
            status: Some("completed".to_string()),
        }
    }

    fn warning_event() -> TurnStreamEvent {
        TurnStreamEvent {
            kind: TurnStreamEventKind::Other("warning".to_string()),
            channel: None,
            source: crate::events::TurnStreamSource {
                raw_kind: Some("warning".to_string()),
                ..crate::events::TurnStreamSource::default()
            },
            content_delta: None,
            message: Some("careful".to_string()),
            tool_call: None,
            request_user_input: None,
            token_usage: None,
            error: None,
            error_code: None,
            details: None,
            phase: None,
            status: None,
        }
    }

    #[test]
    fn turn_completed_replay_converges_on_one_stable_lifecycle_segment() {
        let mut container = serde_json::json!({});
        let event = turn_completed_event(Some("app-turn"));
        let first = materialize_segment_for_event(
            &mut container,
            "turn-1",
            &event,
            "2026-07-08T10:00:00Z",
            Some(41),
        )
        .expect("first");
        let second = materialize_segment_for_event(
            &mut container,
            "turn-1",
            &event,
            "2026-07-08T10:00:05Z",
            Some(77),
        )
        .expect("replay");
        assert_eq!(first["id"], "segment-agent-event-app-turn-turn_completed");
        assert_eq!(first["id"], second["id"]);
        assert_eq!(second["order"], first["order"]);
        assert_eq!(container["segments"].as_array().expect("segments").len(), 1);
    }

    #[test]
    fn repeatable_itemless_events_derive_identity_from_provider_sequence() {
        let mut container = serde_json::json!({});
        let first = materialize_segment_for_event(
            &mut container,
            "turn-1",
            &warning_event(),
            "2026-07-08T10:00:00Z",
            Some(7),
        )
        .expect("first warning");
        let second = materialize_segment_for_event(
            &mut container,
            "turn-1",
            &warning_event(),
            "2026-07-08T10:00:01Z",
            Some(9),
        )
        .expect("second warning");
        assert_eq!(first["id"], "segment-agent-event-turn-1-warning-seq7");
        assert_eq!(second["id"], "segment-agent-event-turn-1-warning-seq9");
        // Replaying the same durable event converges instead of duplicating.
        materialize_segment_for_event(
            &mut container,
            "turn-1",
            &warning_event(),
            "2026-07-08T10:00:02Z",
            Some(7),
        )
        .expect("replay");
        assert_eq!(container["segments"].as_array().expect("segments").len(), 2);
    }

    #[test]
    fn failed_turn_finalization_marks_unmatched_starts_with_missing_completion() {
        let mut container = serde_json::json!({});
        materialize_segment_for_event(
            &mut container,
            "turn-1",
            &command_started("cmd-1"),
            "2026-07-08T10:00:00Z",
            None,
        );
        let changed = finalize_turn(&mut container, false, "2026-07-08T10:00:02Z");
        assert_eq!(changed.len(), 1);
        assert_eq!(changed[0]["status"], "failed");
        assert_eq!(changed[0]["error_code"], "tool_completion_missing");
        assert_eq!(changed[0]["tool_call"]["status"], "failed");
        assert_eq!(
            changed[0]["tool_call"]["error_code"],
            "tool_completion_missing"
        );
    }

    #[test]
    fn in_progress_tool_calls_normalize_to_running_and_finalize_on_failure() {
        let mut container = serde_json::json!({});
        let mut started = command_started("acp-1");
        started.status = Some("in_progress".to_string());
        if let Some(tool_call) = started.tool_call.as_mut() {
            set_string_value(tool_call, "title", "cargo test");
            set_string_value(tool_call, "status", "in_progress");
        }
        let segment = materialize_segment_for_event(
            &mut container,
            "turn-1",
            &started,
            "2026-07-08T10:00:00Z",
            None,
        )
        .expect("materialized");
        assert_eq!(segment["status"], "running");
        assert_eq!(segment["tool_call"]["status"], "running");
        assert!(segment.get("completed_at").is_none());

        let changed = finalize_turn(&mut container, false, "2026-07-08T10:00:02Z");
        assert_eq!(changed.len(), 1);
        assert_eq!(changed[0]["status"], "failed");
        assert_eq!(changed[0]["tool_call"]["status"], "failed");
        assert_eq!(changed[0]["error_code"], "tool_completion_missing");
    }

    #[test]
    fn normal_terminal_tools_are_untouched_by_finalization() {
        let mut container = serde_json::json!({});
        materialize_segment_for_event(
            &mut container,
            "turn-1",
            &command_started("cmd-1"),
            "2026-07-08T10:00:00Z",
            None,
        );
        let mut completed = command_started("cmd-1");
        completed.kind = TurnStreamEventKind::ToolCallCompleted;
        completed.source.raw_kind = Some("tool_item_completed".to_string());
        if let Some(tool_call) = completed.tool_call.as_mut() {
            set_string_value(tool_call, "status", "completed");
        }
        materialize_segment_for_event(
            &mut container,
            "turn-1",
            &completed,
            "2026-07-08T10:00:01Z",
            None,
        );
        assert!(finalize_turn(&mut container, true, "2026-07-08T10:00:02Z").is_empty());
        let segment = &container["segments"][0];
        assert_eq!(segment["tool_call"]["status"], "completed");
        assert!(segment["tool_call"].get("completion_reason").is_none());
    }
}
