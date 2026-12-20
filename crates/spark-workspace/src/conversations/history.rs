//! Agent history built from a conversation's persisted turns.

use std::collections::HashMap;

use serde_json::{json, Value};
use spark_agent_adapter::{AssistantTurn, HistoryTurn, UserTurn};
use spark_common::segments::{is_subagent_segment, non_empty_string};
use spark_storage::ConversationRepository;
use time::OffsetDateTime;

use crate::errors::{WorkspaceError, WorkspaceResult};

use super::snapshot::snapshot_project_path;

/// Only provider requests start at the last successful checkpoint. A fork
/// still copies the full conversation, and the stored transcript never changes.
pub(super) fn provider_history_from_snapshot(
    repository: &ConversationRepository,
    snapshot: &Value,
    excluded_turn_ids: &[&str],
) -> WorkspaceResult<Vec<HistoryTurn>> {
    let turns = snapshot["turns"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let start = turns
        .iter()
        .rposition(|turn| turn["checkpoint"] == true)
        .unwrap_or(0);
    history_from_turns(
        repository,
        snapshot,
        &turns[start..],
        excluded_turn_ids,
        |message, _| message,
    )
}

/// A turn can expand into several messages. Carry checkpoint markers through
/// conversion instead of assuming source and destination positions match.
pub(super) fn fork_messages_from_snapshot(
    repository: &ConversationRepository,
    snapshot: &Value,
) -> WorkspaceResult<Vec<Value>> {
    let turns = snapshot["turns"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    history_from_turns(repository, snapshot, turns, &[], |message, checkpoint| {
        let mut value = json!(message);
        if checkpoint {
            value["checkpoint"] = json!(true);
        }
        value
    })
}

/// Text history plus each user turn's attachments, resolved from storage so
/// they survive provider restarts and provider switches. A referenced
/// attachment that is missing or unreadable is an error, never dropped.
fn history_from_turns<T>(
    repository: &ConversationRepository,
    snapshot: &Value,
    turns: &[Value],
    excluded_turn_ids: &[&str],
    map_message: impl Fn(HistoryTurn, bool) -> T,
) -> WorkspaceResult<Vec<T>> {
    let conversation_id = snapshot["conversation_id"].as_str().unwrap_or_default();
    let project_path = snapshot_project_path(snapshot).unwrap_or_default();
    // Index the history-bearing segments by turn once, so each turn reads its
    // own instead of scanning every segment.
    let mut turn_segments: HashMap<&str, Vec<&Value>> = HashMap::new();
    for segment in snapshot["segments"].as_array().into_iter().flatten() {
        if let Some(turn_id) = segment["turn_id"].as_str() {
            // A subagent's text is its own, never the turn's reply.
            if segment["status"] == "complete"
                && !is_subagent_segment(segment)
                && matches!(
                    segment["kind"].as_str(),
                    Some("assistant_message" | "plan" | "user_message")
                )
            {
                turn_segments.entry(turn_id).or_default().push(segment);
            }
        }
    }
    let mut history = Vec::new();
    for turn in turns {
        if let Some(split) = delivered_message_history(&turn_segments, turn, excluded_turn_ids) {
            history.extend(split.into_iter().map(|message| map_message(message, false)));
            continue;
        }
        let Some(mut history_turn) =
            agent_history_turn_from_persisted_turn(turn, excluded_turn_ids)
        else {
            continue;
        };
        if let HistoryTurn::User(user_turn) = &mut history_turn {
            for id in crate::attachments::turn_attachment_ids(turn) {
                let attachment = crate::attachments::resolve_attachment(
                    repository,
                    conversation_id,
                    &project_path,
                    &id,
                )?
                .ok_or_else(|| {
                    WorkspaceError::Conflict(format!(
                        "Attachment {id} from an earlier message is missing or unreadable, so the conversation history cannot be sent."
                    ))
                })?;
                user_turn.attachments.push(attachment);
            }
        }
        history.push(map_message(history_turn, turn["checkpoint"] == true));
    }
    Ok(history)
}

/// An assistant turn that took messages mid-turn, as its finished output
/// and those messages in the order they happened, so a backend that reads
/// history sees them too. A message the turn never used is left out. None
/// when the turn took no message.
fn delivered_message_history(
    turn_segments: &HashMap<&str, Vec<&Value>>,
    turn: &Value,
    excluded_turn_ids: &[&str],
) -> Option<Vec<HistoryTurn>> {
    let turn_id = turn["id"].as_str()?;
    if turn["role"] != "assistant" || excluded_turn_ids.contains(&turn_id) {
        return None;
    }
    let mut segments = turn_segments.get(turn_id)?.clone();
    if !segments
        .iter()
        .any(|segment| segment["kind"] == "user_message")
    {
        return None;
    }
    segments.sort_by_key(|segment| segment["order"].as_i64());
    let timestamp = history_turn_timestamp(turn);
    let mut history = Vec::new();
    let mut said = Vec::new();
    let flush = |history: &mut Vec<HistoryTurn>, said: &mut Vec<&str>| {
        if !said.is_empty() {
            let mut assistant_turn = AssistantTurn::new(said.join("\n\n"));
            assistant_turn.timestamp = timestamp;
            history.push(HistoryTurn::Assistant(assistant_turn));
            said.clear();
        }
    };
    for segment in segments {
        let content = segment["content"].as_str().unwrap_or_default();
        if segment["kind"] == "user_message" {
            flush(&mut history, &mut said);
            let mut user_turn = UserTurn::new(content);
            user_turn.timestamp = timestamp;
            history.push(HistoryTurn::User(user_turn));
        } else if !content.trim().is_empty() {
            said.push(content);
        }
    }
    flush(&mut history, &mut said);
    Some(history)
}

fn agent_history_turn_from_persisted_turn(
    turn: &Value,
    excluded_turn_ids: &[&str],
) -> Option<HistoryTurn> {
    if turn
        .get("id")
        .and_then(Value::as_str)
        .map(|turn_id| excluded_turn_ids.contains(&turn_id))
        .unwrap_or(false)
    {
        return None;
    }
    let kind = turn
        .get("kind")
        .and_then(Value::as_str)
        .and_then(non_empty_string)
        .unwrap_or_else(|| "message".to_string());
    if !kind.eq_ignore_ascii_case("message") {
        return None;
    }
    let status = turn
        .get("status")
        .and_then(Value::as_str)
        .and_then(non_empty_string)
        .unwrap_or_else(|| "complete".to_string());
    if !status.eq_ignore_ascii_case("complete") {
        return None;
    }
    // An attachment-only user turn has no text but still belongs in history.
    let content = turn
        .get("content")
        .and_then(Value::as_str)
        .and_then(non_empty_string)
        .or_else(|| {
            (turn["role"] == "user" && !crate::attachments::turn_attachment_ids(turn).is_empty())
                .then(String::new)
        })?;
    let timestamp = history_turn_timestamp(turn);
    match turn.get("role").and_then(Value::as_str) {
        Some(role) if role.eq_ignore_ascii_case("user") => {
            let mut user_turn = UserTurn::new(content);
            user_turn.timestamp = timestamp;
            user_turn.replay = turn["forked"] == true;
            Some(HistoryTurn::User(user_turn))
        }
        Some(role) if role.eq_ignore_ascii_case("assistant") => {
            let mut assistant_turn = AssistantTurn::new(content);
            assistant_turn.timestamp = timestamp;
            assistant_turn.replay = turn["checkpoint"] == true || turn["forked"] == true;
            Some(HistoryTurn::Assistant(assistant_turn))
        }
        _ => None,
    }
}

fn history_turn_timestamp(turn: &Value) -> OffsetDateTime {
    turn.get("timestamp")
        .and_then(Value::as_str)
        .and_then(|timestamp| {
            OffsetDateTime::parse(timestamp, &time::format_description::well_known::Rfc3339).ok()
        })
        .unwrap_or_else(OffsetDateTime::now_utc)
}
