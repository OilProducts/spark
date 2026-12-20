//! The request a command sends and how its response is printed, plus the
//! query and path encoding its paths use.

use std::fmt::Write as _;

use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpMethod {
    Get,
    Post,
    Patch,
    Put,
    Delete,
}

/// The request a command sends, and how its response is printed.
#[derive(Debug, Clone, PartialEq)]
pub struct ApiRequestPlan {
    pub method: HttpMethod,
    /// Resolve this read against the local server’s links before sending it.
    pub environment: Option<String>,
    pub base_url: String,
    /// Where `base_url` came from: `flag`, `env`, `saved` or
    /// `default`.
    pub target_source: &'static str,
    pub path: String,
    pub body: Option<Value>,
    pub view: View,
}

/// How a command prints its response.
#[derive(Debug, Clone, PartialEq)]
pub enum View {
    /// The server payload, pretty-printed.
    Json,
    ConversationListText,
    ConversationReadText,
    ModelsText,
    ProjectListText,
    TriggerListText,
    TriggerText,
    TriggerIssuesText,
    ProjectMetadataText,
    BoardListText,
    BoardReadText,
    BoardPostText,
    BoardReplyText {
        topic_id: i64,
    },
    BoardStatusText,
    BoardJoinText,
    BoardLeaveText,
    /// The attention items in `project` (every project's when `None`).
    Inbox {
        project: Option<String>,
        text: bool,
    },
    /// `<path>/<provider>/<endpoint>` for each provider, keyed by provider.
    /// A provider's failure is kept as its entry's error; the command fails
    /// only when every provider does.
    Providers {
        providers: Vec<String>,
        endpoint: &'static str,
        text: bool,
    },
    /// Reads the conversation at `path` by handle, then sends the action to
    /// its conversation id and project with the plan's body.
    Conversation(ConversationAction),
}

/// What a conversation command does once its handle is resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConversationAction {
    Interrupt,
    /// Retries this failed turn, else the latest failed one in its history.
    Retry {
        turn_id: Option<String>,
    },
    Delete,
    /// Updates the conversation's settings with the plan's body, or without
    /// one prints them with the chat mode.
    Settings,
    /// Answers this request, else the only pending one. With `value`, the
    /// body's answers are `{question: value}` for the request's only
    /// question; the server needs every question answered.
    Answer {
        request_id: Option<String>,
        value: Option<String>,
    },
    /// Creates an enabled one-shot schedule trigger delivering a message back
    /// to this ordinary local conversation.
    ScheduleSelfMessage,
    /// Sets or clears the conversation's custom instructions via
    /// `PUT /workspace/api/conversations/{conversation_id}/instructions`.
    Instructions,
    /// Follows a project board topic from the current ordinary local
    /// conversation via an enabled `board_reply` trigger.
    FollowBoardTopic {
        topic_id: i64,
        expected_project: Option<String>,
        text: bool,
    },
}

/// `?key=value&...` for the pairs that have a value.
pub(crate) fn query(pairs: &[(&str, Option<String>)]) -> String {
    let mut query = String::new();
    for (key, value) in pairs {
        if let Some(value) = value {
            query.push(if query.is_empty() { '?' } else { '&' });
            let _ = write!(query, "{key}={}", encode(value));
        }
    }
    query
}

pub(crate) fn encode(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(*byte as char);
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}
