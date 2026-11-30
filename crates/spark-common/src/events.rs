use std::fmt;
use std::str::FromStr;

use serde::de::{self, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use crate::error::{Result, SparkCommonError};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TurnStreamEventKind {
    ContentDelta,
    ContentCompleted,
    ToolCallStarted,
    ToolCallUpdated,
    ToolCallCompleted,
    ToolCallFailed,
    TokenUsageUpdated,
    RequestUserInputRequested,
    ContextCompactionStarted,
    ContextCompactionCompleted,
    /// Transient: live clients only, never in a turn's recorded events.
    ThinkingProgress,
    TurnCompleted,
    Error,
    Other(String),
}

impl TurnStreamEventKind {
    pub fn as_str(&self) -> &str {
        match self {
            Self::ContentDelta => "content_delta",
            Self::ContentCompleted => "content_completed",
            Self::ToolCallStarted => "tool_call_started",
            Self::ToolCallUpdated => "tool_call_updated",
            Self::ToolCallCompleted => "tool_call_completed",
            Self::ToolCallFailed => "tool_call_failed",
            Self::TokenUsageUpdated => "token_usage_updated",
            Self::RequestUserInputRequested => "request_user_input_requested",
            Self::ContextCompactionStarted => "context_compaction_started",
            Self::ContextCompactionCompleted => "context_compaction_completed",
            Self::ThinkingProgress => "thinking_progress",
            Self::TurnCompleted => "turn_completed",
            Self::Error => "error",
            Self::Other(value) => value.as_str(),
        }
    }

    pub fn requires_channel(&self) -> bool {
        matches!(self, Self::ContentDelta | Self::ContentCompleted)
    }
}

impl FromStr for TurnStreamEventKind {
    type Err = std::convert::Infallible;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        Ok(match value {
            "content_delta" => Self::ContentDelta,
            "content_completed" => Self::ContentCompleted,
            "tool_call_started" => Self::ToolCallStarted,
            "tool_call_updated" => Self::ToolCallUpdated,
            "tool_call_completed" => Self::ToolCallCompleted,
            "tool_call_failed" => Self::ToolCallFailed,
            "token_usage_updated" => Self::TokenUsageUpdated,
            "request_user_input_requested" => Self::RequestUserInputRequested,
            "context_compaction_started" => Self::ContextCompactionStarted,
            "context_compaction_completed" => Self::ContextCompactionCompleted,
            "thinking_progress" => Self::ThinkingProgress,
            "turn_completed" => Self::TurnCompleted,
            "error" => Self::Error,
            other => Self::Other(other.to_string()),
        })
    }
}

impl Serialize for TurnStreamEventKind {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for TurnStreamEventKind {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Ok(Self::from_str(&value).expect("infallible turn stream kind parser"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TurnStreamChannel {
    Assistant,
    Reasoning,
    Plan,
    Other(String),
}

impl TurnStreamChannel {
    pub fn as_str(&self) -> &str {
        match self {
            Self::Assistant => "assistant",
            Self::Reasoning => "reasoning",
            Self::Plan => "plan",
            Self::Other(value) => value.as_str(),
        }
    }
}

impl FromStr for TurnStreamChannel {
    type Err = std::convert::Infallible;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        Ok(match value {
            "assistant" => Self::Assistant,
            "reasoning" => Self::Reasoning,
            "plan" => Self::Plan,
            other => Self::Other(other.to_string()),
        })
    }
}

impl Serialize for TurnStreamChannel {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for TurnStreamChannel {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Ok(Self::from_str(&value).expect("infallible turn stream channel parser"))
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnStreamSource {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary_index: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_kind: Option<String>,
    /// The subagent call this event's agent runs under; absent for the turn's
    /// own agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_call_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TurnStreamEvent {
    pub kind: TurnStreamEventKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<TurnStreamChannel>,
    #[serde(default)]
    pub source: TurnStreamSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_delta: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_user_input: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_usage: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
}

impl TurnStreamEvent {
    pub fn new(kind: TurnStreamEventKind) -> Result<Self> {
        let event = Self {
            kind,
            channel: None,
            source: TurnStreamSource::default(),
            content_delta: None,
            message: None,
            tool_call: None,
            request_user_input: None,
            token_usage: None,
            error: None,
            error_code: None,
            details: None,
            phase: None,
            status: None,
        };
        event.validate()?;
        Ok(event)
    }

    /// A harness's report that a turn is thinking (`active`) or has stopped,
    /// with its running token estimate when the harness gives one.
    pub fn thinking_progress(active: bool, estimated_tokens: Option<u64>) -> Self {
        let mut event = Self::content_delta(TurnStreamChannel::Reasoning, "");
        event.kind = TurnStreamEventKind::ThinkingProgress;
        event.channel = None;
        event.content_delta = None;
        event.message = None;
        event.status = Some(if active { "active" } else { "ended" }.to_string());
        event.details =
            estimated_tokens.map(|tokens| serde_json::json!({"estimated_tokens": tokens}));
        event
    }

    /// `(active, estimated_tokens)` of a `thinking_progress` event.
    pub fn thinking_state(&self) -> Option<(bool, Option<u64>)> {
        (self.kind == TurnStreamEventKind::ThinkingProgress).then(|| {
            (
                self.status.as_deref() == Some("active"),
                self.details
                    .as_ref()
                    .and_then(|details| details["estimated_tokens"].as_u64()),
            )
        })
    }

    pub fn content_delta(channel: TurnStreamChannel, content: impl Into<String>) -> Self {
        let content = content.into();
        Self {
            kind: TurnStreamEventKind::ContentDelta,
            channel: Some(channel),
            source: TurnStreamSource::default(),
            content_delta: Some(content.clone()),
            message: Some(content),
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

    pub fn validate(&self) -> Result<()> {
        if self.kind.requires_channel() && self.channel.is_none() {
            return Err(SparkCommonError::EventValidation(
                "content TurnStreamEvent values must set channel".to_string(),
            ));
        }
        Ok(())
    }
}

impl<'de> Deserialize<'de> for TurnStreamEvent {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        enum Field {
            Kind,
            Channel,
            Source,
            ContentDelta,
            Message,
            ToolCall,
            RequestUserInput,
            TokenUsage,
            Error,
            ErrorCode,
            Details,
            Phase,
            Status,
        }

        impl<'de> Deserialize<'de> for Field {
            fn deserialize<D>(deserializer: D) -> std::result::Result<Field, D::Error>
            where
                D: Deserializer<'de>,
            {
                struct FieldVisitor;

                impl Visitor<'_> for FieldVisitor {
                    type Value = Field;

                    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                        formatter.write_str("turn stream event field")
                    }

                    fn visit_str<E>(self, value: &str) -> std::result::Result<Field, E>
                    where
                        E: de::Error,
                    {
                        match value {
                            "kind" => Ok(Field::Kind),
                            "channel" => Ok(Field::Channel),
                            "source" => Ok(Field::Source),
                            "content_delta" => Ok(Field::ContentDelta),
                            "message" => Ok(Field::Message),
                            "tool_call" => Ok(Field::ToolCall),
                            "request_user_input" => Ok(Field::RequestUserInput),
                            "token_usage" => Ok(Field::TokenUsage),
                            "error" => Ok(Field::Error),
                            "error_code" => Ok(Field::ErrorCode),
                            "details" => Ok(Field::Details),
                            "phase" => Ok(Field::Phase),
                            "status" => Ok(Field::Status),
                            _ => Err(de::Error::unknown_field(value, FIELDS)),
                        }
                    }
                }

                deserializer.deserialize_identifier(FieldVisitor)
            }
        }

        struct EventVisitor;

        impl<'de> Visitor<'de> for EventVisitor {
            type Value = TurnStreamEvent;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("turn stream event object")
            }

            fn visit_map<V>(self, mut map: V) -> std::result::Result<Self::Value, V::Error>
            where
                V: MapAccess<'de>,
            {
                let mut kind = None;
                let mut channel = None;
                let mut source = None;
                let mut content_delta = None;
                let mut message = None;
                let mut tool_call = None;
                let mut request_user_input = None;
                let mut token_usage = None;
                let mut error = None;
                let mut error_code = None;
                let mut details = None;
                let mut phase = None;
                let mut status = None;

                while let Some(key) = map.next_key()? {
                    match key {
                        Field::Kind => kind = Some(map.next_value()?),
                        Field::Channel => channel = Some(map.next_value()?),
                        Field::Source => source = Some(map.next_value()?),
                        Field::ContentDelta => content_delta = Some(map.next_value()?),
                        Field::Message => message = Some(map.next_value()?),
                        Field::ToolCall => tool_call = Some(map.next_value()?),
                        Field::RequestUserInput => request_user_input = Some(map.next_value()?),
                        Field::TokenUsage => token_usage = Some(map.next_value()?),
                        Field::Error => error = Some(map.next_value()?),
                        Field::ErrorCode => error_code = Some(map.next_value()?),
                        Field::Details => details = Some(map.next_value()?),
                        Field::Phase => phase = Some(map.next_value()?),
                        Field::Status => status = Some(map.next_value()?),
                    }
                }

                let event = TurnStreamEvent {
                    kind: kind.ok_or_else(|| de::Error::missing_field("kind"))?,
                    channel: channel.unwrap_or(None),
                    source: source.unwrap_or_default(),
                    content_delta: content_delta.unwrap_or(None),
                    message: message.unwrap_or(None),
                    tool_call: tool_call.unwrap_or(None),
                    request_user_input: request_user_input.unwrap_or(None),
                    token_usage: token_usage.unwrap_or(None),
                    error: error.unwrap_or(None),
                    error_code: error_code.unwrap_or(None),
                    details: details.unwrap_or(None),
                    phase: phase.unwrap_or(None),
                    status: status.unwrap_or(None),
                };
                event.validate().map_err(de::Error::custom)?;
                Ok(event)
            }
        }

        const FIELDS: &[&str] = &[
            "kind",
            "channel",
            "source",
            "content_delta",
            "message",
            "tool_call",
            "request_user_input",
            "token_usage",
            "error",
            "error_code",
            "details",
            "phase",
            "status",
        ];
        deserializer.deserialize_struct("TurnStreamEvent", FIELDS, EventVisitor)
    }
}
