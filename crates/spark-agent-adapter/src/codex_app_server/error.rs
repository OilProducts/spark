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

/// Whether Codex's own error refuses a thread's saved reasoning, which
/// only a fresh thread recovers from: named by its code,
/// `invalid_encrypted_content` in either spelling (in `codexErrorInfo`, an
/// error code, the message or `additionalDetails`), or by the API's message
/// alone, as Codex 0.169.0 forwards it: "The encrypted content for item …
/// could not be verified."
pub(super) fn invalid_encrypted_content(codex_error: &Value) -> bool {
    let text = codex_error.to_string().to_ascii_lowercase();
    text.replace('_', "").contains("invalidencryptedcontent")
        || (text.contains("encrypted content") && text.contains("could not be verified"))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::invalid_encrypted_content;

    #[test]
    fn invalid_encrypted_content_is_read_from_any_part_of_codex_error() {
        for error in [
            json!({"message": "The encrypted content for item rs_1 could not be verified."}),
            json!({"message": "Bad request", "additionalDetails": "{\"code\":\"invalid_encrypted_content\"}"}),
            json!({"message": "Bad request", "codexErrorInfo": "invalidEncryptedContent"}),
            json!({"error": {"code": "invalid_encrypted_content", "message": "x"}}),
        ] {
            assert!(invalid_encrypted_content(&error), "{error}");
        }
        for error in [
            json!({"message": "stream disconnected"}),
            json!({"message": "Encrypted content too large"}),
            json!(null),
        ] {
            assert!(!invalid_encrypted_content(&error), "{error}");
        }
    }
}
