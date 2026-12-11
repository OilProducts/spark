//! The request a command sends and how its response is printed, plus the
//! query and path encoding its paths use.

use std::fmt::Write as _;
use std::time::Duration;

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
    /// Where `base_url` came from: `flag`, `env`, `companion`, `saved` or
    /// `default`.
    pub target_source: &'static str,
    pub path: String,
    pub body: Option<Value>,
    pub view: View,
    pub hint: Option<Hint>,
}

/// How a command prints its response.
#[derive(Debug, Clone, PartialEq)]
pub enum View {
    /// The server payload, pretty-printed.
    Json,
    /// Raw text response body (e.g. an artifact file).
    RawText,
    FlowListText,
    FlowFilesText,
    /// Only the inputs `flow.md` declares.
    FlowInputs,
    ConversationListText,
    ConversationReadText,
    ModelsText,
    ProjectListText,
    TriggerListText,
    TriggerText,
    TriggerIssuesText,
    ProjectMetadataText,
    RoleFileText,
    RoleMemoryText,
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
    /// A validation report, exiting 1 when it records an error.
    Validation {
        text: bool,
    },
    /// The run's event stream, one line per event.
    Events {
        run_id: String,
        after: Option<u64>,
        text: bool,
        until_done: bool,
    },
    /// Polls `<path>/wait` until the delegation seals or the timeout passes.
    DelegationWait {
        timeout: Option<Duration>,
    },
    /// Sends the answer once; a lost response is reported, never resent,
    /// naming `check_command` to see whether the question closed.
    AnswerOnce {
        check_command: String,
    },
    /// Reads the delegation at `path`, then answers its only open question once.
    AnswerOpenQuestion,
    /// Reads open questions for `run_id`, then answers its only open question once.
    AnswerOpenRunQuestion {
        run_id: String,
    },
    /// Creates a mission, then immediately starts it using the created id and project_path.
    MissionCreateAndStart,
    /// A node execution's transcript records as readable turns.
    RunTranscriptText,
    RunResultText,
    /// A steer response, exiting 1 when the server reports `"status": "rejected"`.
    RunSteer,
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
}

/// What a failed request adds to its error to name the next step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hint {
    /// A 404 for this flow lists the flows whose names end in it, from the
    /// project, else the conversation's project.
    Flow {
        name: String,
        project: Option<String>,
        conversation: Option<String>,
    },
    /// A 409 retry of a run that did not fail names `run continue`.
    Retry { run_id: String },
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

/// Percent-encodes each path segment while preserving `/` separators.
pub(crate) fn encode_path_segments(path: &str) -> String {
    path.split('/').map(encode).collect::<Vec<_>>().join("/")
}
