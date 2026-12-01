use serde_json::Value;

use super::auth;

#[derive(Debug, Clone, PartialEq)]
pub struct CodexAppServerError {
    pub message: String,
    pub retryable: bool,
    pub details: Option<Value>,
    pub artifact: bool,
}

impl CodexAppServerError {
    pub(super) fn configuration(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            retryable: false,
            details: None,
            artifact: false,
        }
    }

    pub(super) fn runtime(message: impl Into<String>) -> Self {
        let message = message.into();
        Self {
            message: auth::normalize_auth_error(message),
            retryable: false,
            details: None,
            artifact: false,
        }
    }

    pub(super) fn artifact(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            retryable: false,
            details: None,
            artifact: true,
        }
    }

    pub(super) fn with_details(mut self, details: Value) -> Self {
        self.details = Some(details);
        self
    }
}

impl std::fmt::Display for CodexAppServerError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for CodexAppServerError {}

pub(super) fn connection_lost() -> CodexAppServerError {
    CodexAppServerError::runtime("codex app-server connection worker stopped")
}

pub(super) fn overloaded(queue: &str) -> CodexAppServerError {
    CodexAppServerError::runtime(format!("codex app-server overloaded: {queue} is full"))
}

pub(super) fn rpc_error(prefix: &str, response: &Value) -> CodexAppServerError {
    let message = response
        .get("error")
        .and_then(auth::error_message)
        .filter(|message| !message.trim().is_empty())
        .map(|message| format!("{prefix}: {message}"))
        .unwrap_or_else(|| prefix.to_string());
    CodexAppServerError::runtime(message).with_details(response.clone())
}

/// Whether a failure is Codex refusing a thread's saved reasoning, which only
/// a fresh thread recovers from. It may be named by `codexErrorInfo`, an
/// error code, the message or `additionalDetails`, in either spelling.
pub(super) fn invalid_encrypted_content(error: &CodexAppServerError) -> bool {
    let details = error.details.as_ref().map(Value::to_string);
    let text = format!("{} {}", error.message, details.unwrap_or_default());
    text.to_ascii_lowercase()
        .replace('_', "")
        .contains("invalidencryptedcontent")
}
