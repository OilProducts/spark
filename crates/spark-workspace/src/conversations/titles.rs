//! Utility-generated titles for conversations.

use serde_json::{json, Map, Value};
use spark_common::segments::non_empty_string;

use crate::errors::{WorkspaceError, WorkspaceResult};

use super::snapshot::snapshot_project_path;
use super::WorkspaceConversationService;

impl WorkspaceConversationService {
    /// Titles a conversation in the background after its first completed
    /// turn; the turn does not wait. Live clients get the new title as a
    /// revision of the conversation row.
    pub(super) fn spawn_title_generation(&self, head: &Value) {
        if head["completed_replies"] != json!(1) || has_stored_head_title(head) {
            return;
        }
        let (Some(conversation_id), Some(project_path)) = (
            head["conversation_id"].as_str().map(str::to_string),
            snapshot_project_path(head),
        ) else {
            return;
        };
        let service = self.clone();
        std::thread::spawn(move || {
            // Off or failed: the derived title stays, and no later turn retries.
            let _ = service.generate_conversation_title(&conversation_id, &project_path);
        });
    }

    /// Stores a utility-generated title when the conversation has exactly one
    /// completed turn and no stored title. Returns the new title, or `None`
    /// when utility inference is off or the title was left unchanged.
    pub fn generate_conversation_title(
        &self,
        conversation_id: &str,
        project_path: &str,
    ) -> WorkspaceResult<Option<String>> {
        let repository = self.repository();
        let snapshot = repository
            .read_snapshot(conversation_id, Some(project_path))?
            .ok_or_else(|| {
                WorkspaceError::NotFound(format!("Unknown conversation: {conversation_id}"))
            })?;
        let Some((message, reply)) = first_exchange(&snapshot) else {
            return Ok(None);
        };
        if has_stored_title(&snapshot) {
            return Ok(None);
        }
        let input = format!(
            "First message:\n{}\n\nFirst reply:\n{}",
            truncate_text(&message, TITLE_INPUT_CHARS),
            truncate_text(&reply, TITLE_INPUT_CHARS)
        );
        let Some(text) =
            crate::utility::utility_complete(&self.settings, TITLE_INSTRUCTIONS, &input)?
        else {
            return Ok(None);
        };
        let title = clean_generated_title(&text)?;
        // A title stored during the call wins.
        Ok(repository
            .set_generated_title(conversation_id, project_path, &title)?
            .then_some(title))
    }
}

const TITLE_INSTRUCTIONS: &str = "You name chat threads. Given the first message and reply of a conversation, write a short title of at most six words that says what it is about. Reply with the title only: plain text, no quotes, no trailing punctuation.";

const TITLE_INPUT_CHARS: usize = 2000;

/// The first non-empty line of a utility reply, stripped of quoting and
/// markdown, as a title.
fn clean_generated_title(text: &str) -> WorkspaceResult<String> {
    let title = text
        .lines()
        .map(|line| line.trim().trim_matches(['"', '\'', '`', '*', '#', ' ']))
        .find(|line| !line.is_empty())
        .map(|line| truncate_text(line.trim_end_matches('.'), 64))
        .unwrap_or_default();
    if title.is_empty() {
        return Err(WorkspaceError::ServiceUnavailable(
            "Utility call returned no title.".into(),
        ));
    }
    Ok(title)
}

/// The first user message and reply, when exactly one turn has completed.
fn first_exchange(snapshot: &Value) -> Option<(String, String)> {
    let turns = snapshot.get("turns")?.as_array()?;
    let messages = |role: &'static str| {
        turns.iter().filter(move |turn| {
            turn["role"] == role
                && turn
                    .as_object()
                    .is_some_and(|turn| turn_kind(turn) == "message")
        })
    };
    let mut replies = messages("assistant").filter(|turn| turn["status"] == "complete");
    let reply = replies.next()?["content"].as_str()?.to_string();
    if replies.next().is_some() {
        return None;
    }
    let message = messages("user").next()?["content"].as_str()?.to_string();
    Some((message, reply))
}

/// A title other than the one derived from the first message was stored.
fn has_stored_title(snapshot: &Value) -> bool {
    snapshot["manual_title"] == true
        || snapshot["title"]
            .as_str()
            .and_then(non_empty_string)
            .is_some_and(|title| {
                title != "New thread"
                    && title != derive_conversation_title(snapshot["turns"].as_array())
            })
}

/// `has_stored_title` for a head, which carries the derived title instead
/// of the turns it is derived from.
fn has_stored_head_title(head: &Value) -> bool {
    head["manual_title"] == true
        || head["title"]
            .as_str()
            .and_then(non_empty_string)
            .is_some_and(|title| title != "New thread" && head["derived_title"] != json!(title))
}

pub(super) fn derive_conversation_title(turns: Option<&Vec<Value>>) -> String {
    turns
        .into_iter()
        .flatten()
        .find_map(|turn| {
            let object = turn.as_object()?;
            let kind = turn_kind(object);
            let role = object.get("role").and_then(Value::as_str);
            if kind == "message" && role == Some("user") {
                object
                    .get("content")
                    .and_then(Value::as_str)
                    .map(spark_storage::conversation::title_from_first_message)
            } else {
                None
            }
        })
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "New thread".to_string())
}

fn turn_kind(turn: &Map<String, Value>) -> String {
    turn.get("kind")
        .and_then(Value::as_str)
        .and_then(non_empty_string)
        .unwrap_or_else(|| "message".to_string())
}

fn truncate_text(value: &str, limit: usize) -> String {
    let collapsed = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= limit {
        return collapsed;
    }
    let mut truncated = collapsed
        .chars()
        .take(limit.saturating_sub(1))
        .collect::<String>();
    truncated = truncated.trim_end().to_string();
    truncated.push('\u{2026}');
    truncated
}
