//! Managed Codex login. Spark never reads or writes OAuth tokens.

use super::worker::Ended;
use super::{CodexAppServerClient, CodexAppServerError};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use spark_common::agent_settings::NativeAgentSettings;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub const AUTH_REQUIRED_MESSAGE: &str =
    "Your Codex connection needs sign-in. Reconnect Codex, then retry your message or run.";

pub fn requires_login(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    if message.trim() == "unauthorized" || message.trim_end().ends_with(": unauthorized") {
        return true;
    }
    [
        "codex connection needs sign-in",
        "refresh token was already used",
        "refresh token has expired",
        "refresh token has been invalidated",
        "refresh token is invalid",
        "refresh_token_reused",
        "refresh_token_expired",
        "refresh_token_invalidated",
        "access token has expired",
        "access token could not be refreshed",
        "not logged in",
        "authentication required",
        "please log in",
        "please login",
        "please sign in",
    ]
    .iter()
    .any(|pattern| message.contains(pattern))
}

pub(super) fn normalize_auth_error(message: String) -> String {
    if requires_login(&message) {
        AUTH_REQUIRED_MESSAGE.to_string()
    } else {
        message
    }
}

pub(super) fn error_message(error: &Value) -> Option<String> {
    if error
        .get("codexErrorInfo")
        .or_else(|| error.pointer("/data/codexErrorInfo"))
        .and_then(Value::as_str)
        == Some("unauthorized")
    {
        return Some(AUTH_REQUIRED_MESSAGE.into());
    }
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|message| !message.is_empty());
    let details = error
        .get("additionalDetails")
        .or_else(|| error.pointer("/data/additionalDetails"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|details| !details.is_empty());
    // A sign-in failure's message stays as sent, so it still normalizes.
    match (message, details) {
        (Some(message), Some(details))
            if !requires_login(message) && !message.contains(details) =>
        {
            Some(format!("{message} ({details})"))
        }
        (None, Some(details)) => Some(details.to_owned()),
        (message, _) => message.map(str::to_owned),
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodexLoginMethod {
    Browser,
    Device,
}

#[derive(Clone, Debug, Serialize)]
pub struct CodexAccount {
    pub kind: String,
    pub email: Option<String>,
    pub plan: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct CodexConnectionStatus {
    pub status: &'static str,
    pub account: Option<CodexAccount>,
    pub login_url: Option<String>,
    pub user_code: Option<String>,
    pub message: Option<String>,
}

impl CodexConnectionStatus {
    fn disconnected(message: Option<String>) -> Self {
        Self {
            status: "disconnected",
            account: None,
            login_url: None,
            user_code: None,
            message,
        }
    }
}

/// One pending sign-in per Spark server. Codex persists the result in the same
/// runtime home used by turns; the temporary login process has no thread state.
#[derive(Default)]
pub struct CodexConnection {
    pending: Option<PendingLogin>,
}

struct PendingLogin {
    /// The settings it was started with.
    native: NativeAgentSettings,
    status: Arc<Mutex<CodexConnectionStatus>>,
    cancelled: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Drop for PendingLogin {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl CodexConnection {
    /// Ends a sign-in started with another program than `native`'s, which
    /// would sign that one in instead.
    fn end_stale(&mut self, native: &NativeAgentSettings) {
        let key = |native: &NativeAgentSettings| {
            [
                &native.codex_binary,
                &native.codex_runtime_root,
                &native.codex_seed_dir,
            ]
            .map(Option::clone)
        };
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| key(&pending.native) != key(native))
        {
            self.pending = None;
        }
    }

    pub fn status(
        &mut self,
        working_dir: &Path,
        native: &NativeAgentSettings,
    ) -> Result<CodexConnectionStatus, CodexAppServerError> {
        self.end_stale(native);
        if let Some(pending) = &self.pending {
            let status = pending.status.lock().map_err(|_| state_error())?.clone();
            if status.status != "pending" {
                self.pending = None;
            }
            return Ok(status);
        }
        let mut client = CodexAppServerClient::connect_with_settings(
            working_dir.to_path_buf(),
            None,
            Some(native),
            Default::default(),
            None,
            super::client::CodexQuestions::Deny,
            None,
        )?;
        match client.read_account(true) {
            Err(error) if requires_login(&error.message) => Ok(
                CodexConnectionStatus::disconnected(Some(AUTH_REQUIRED_MESSAGE.into())),
            ),
            result => result,
        }
    }

    pub fn start_login(
        &mut self,
        working_dir: &Path,
        native: &NativeAgentSettings,
        method: CodexLoginMethod,
    ) -> Result<CodexConnectionStatus, CodexAppServerError> {
        self.start_login_with_completion(working_dir, native, method, |_| {})
    }

    pub fn start_login_with_completion(
        &mut self,
        working_dir: &Path,
        native: &NativeAgentSettings,
        method: CodexLoginMethod,
        completed: impl FnOnce(&CodexConnectionStatus) + Send + 'static,
    ) -> Result<CodexConnectionStatus, CodexAppServerError> {
        self.end_stale(native);
        if let Some(pending) = &self.pending {
            let status = pending.status.lock().map_err(|_| state_error())?.clone();
            if status.status == "pending" {
                return Ok(status);
            }
        }
        self.pending = None;
        // No trace sink: login URLs and account details never enter run logs.
        let mut client = CodexAppServerClient::connect_with_settings(
            working_dir.to_path_buf(),
            None,
            Some(native),
            Default::default(),
            None,
            super::client::CodexQuestions::Deny,
            None,
        )?;
        let result = client.account_request(
            "account/login/start",
            json!({
                "type": match method {
                    CodexLoginMethod::Browser => "chatgpt",
                    CodexLoginMethod::Device => "chatgptDeviceCode",
                },
            }),
        )?;
        let login_id = required_string(&result, "loginId")?;
        let (login_url, user_code) = match method {
            CodexLoginMethod::Browser => (required_string(&result, "authUrl")?, None),
            CodexLoginMethod::Device => (
                required_string(&result, "verificationUrl")?,
                Some(required_string(&result, "userCode")?),
            ),
        };
        let status = CodexConnectionStatus {
            status: "pending",
            account: None,
            login_url: Some(login_url),
            user_code,
            message: None,
        };
        let shared_status = Arc::new(Mutex::new(status.clone()));
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_status = Arc::clone(&shared_status);
        let worker_cancelled = Arc::clone(&cancelled);
        let worker = thread::spawn(move || {
            let result =
                client.wait_for_login(&login_id, &worker_cancelled, Duration::from_secs(600));
            let status = result
                .unwrap_or_else(|error| CodexConnectionStatus::disconnected(Some(error.message)));
            completed(&status);
            if let Ok(mut current) = worker_status.lock() {
                *current = status;
            }
        });
        self.pending = Some(PendingLogin {
            native: native.clone(),
            status: shared_status,
            cancelled,
            worker: Some(worker),
        });
        Ok(status)
    }

    pub fn cancel_login(&mut self) -> CodexConnectionStatus {
        self.pending = None;
        CodexConnectionStatus::disconnected(Some(
            "Sign-in cancelled. Existing credentials were kept.".into(),
        ))
    }
}

/// The signed-in account's plan limits, from `account/rateLimits/read`.
pub fn read_usage(
    working_dir: &Path,
    native: &NativeAgentSettings,
) -> Result<Vec<crate::UsageWindow>, CodexAppServerError> {
    let mut client = CodexAppServerClient::connect_with_settings(
        working_dir.to_path_buf(),
        None,
        Some(native),
        Default::default(),
        None,
        super::client::CodexQuestions::Deny,
        None,
    )?;
    let result = client
        .account_request("account/rateLimits/read", json!({}))
        .map_err(|error| CodexAppServerError::runtime(normalize_auth_error(error.message)))?;
    usage_windows(&result)
}

fn usage_windows(result: &Value) -> Result<Vec<crate::UsageWindow>, CodexAppServerError> {
    let invalid = || CodexAppServerError::runtime("Codex returned invalid usage limits.");
    // Each limit (Codex itself, or a model with its own budget) has up to two windows.
    let limits: Vec<&Value> = match result.get("rateLimitsByLimitId") {
        Some(Value::Object(by_id)) => by_id.values().collect(),
        _ => vec![result.get("rateLimits").ok_or_else(invalid)?],
    };
    let mut windows = Vec::new();
    for limit in limits {
        let name = limit.get("limitName").and_then(Value::as_str);
        for window in ["primary", "secondary"].map(|key| limit.get(key)) {
            let Some(window) = window.filter(|window| !window.is_null()) else {
                continue;
            };
            let used_percent = window
                .get("usedPercent")
                .and_then(Value::as_f64)
                .ok_or_else(invalid)?;
            let span = match window.get("windowDurationMins").and_then(Value::as_u64) {
                Some(10080) => "Weekly".to_string(),
                Some(minutes) if minutes % 1440 == 0 => format!("{}-day", minutes / 1440),
                Some(minutes) if minutes % 60 == 0 => format!("{}-hour", minutes / 60),
                Some(minutes) => format!("{minutes}-minute"),
                None => "Limit".to_string(),
            };
            let resets_at = window
                .get("resetsAt")
                .and_then(Value::as_i64)
                .map(|seconds| {
                    time::OffsetDateTime::from_unix_timestamp(seconds)
                        .ok()
                        .and_then(|at| {
                            at.format(&time::format_description::well_known::Rfc3339)
                                .ok()
                        })
                        .ok_or_else(invalid)
                })
                .transpose()?;
            windows.push(crate::UsageWindow {
                label: name.map_or(span.clone(), |name| format!("{span} · {name}")),
                used_percent,
                resets_at,
            });
        }
    }
    Ok(windows)
}

impl CodexAppServerClient {
    fn account_request(
        &mut self,
        method: &str,
        params: Value,
    ) -> Result<Value, CodexAppServerError> {
        let response = self.send_request(method, Some(params))?;
        if response.get("error").is_some() {
            return Err(super::error::rpc_error(
                "Codex connection failed",
                &response,
            ));
        }
        response
            .get("result")
            .filter(|value| value.is_object())
            .cloned()
            .ok_or_else(|| {
                CodexAppServerError::runtime("Codex returned an invalid account response.")
            })
    }

    fn read_account(
        &mut self,
        refresh: bool,
    ) -> Result<CodexConnectionStatus, CodexAppServerError> {
        let result = self.account_request("account/read", json!({"refreshToken": refresh}))?;
        let requires_auth = result
            .get("requiresOpenaiAuth")
            .and_then(Value::as_bool)
            .ok_or_else(|| {
                CodexAppServerError::runtime("Codex did not report authentication requirements.")
            })?;
        let account = match result.get("account") {
            Some(Value::Null) => None,
            Some(account) if account.is_object() => Some(CodexAccount {
                kind: required_string(account, "type")?,
                email: account
                    .get("email")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                plan: account
                    .get("planType")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            }),
            _ => {
                return Err(CodexAppServerError::runtime(
                    "Codex did not report an account.",
                ))
            }
        };
        Ok(CodexConnectionStatus {
            status: if account.is_some() || !requires_auth {
                "connected"
            } else {
                "disconnected"
            },
            account,
            login_url: None,
            user_code: None,
            message: None,
        })
    }

    fn wait_for_login(
        &mut self,
        login_id: &str,
        cancelled: &AtomicBool,
        timeout: Duration,
    ) -> Result<CodexConnectionStatus, CodexAppServerError> {
        let started = Instant::now();
        loop {
            if cancelled.load(Ordering::Relaxed) || started.elapsed() >= timeout {
                let _ = self.account_request("account/login/cancel", json!({"loginId": login_id}));
                return Ok(CodexConnectionStatus::disconnected(Some(
                    if cancelled.load(Ordering::Relaxed) {
                        "Sign-in cancelled."
                    } else {
                        "Sign-in timed out. Please connect again."
                    }
                    .into(),
                )));
            }
            let message = match self.next_message(Duration::from_millis(100)) {
                Ok(message) => message,
                Err(Ended::Failed(error)) => return Err(error),
                Err(_) => {
                    return Err(CodexAppServerError::runtime(
                        "Codex exited before sign-in completed. Please connect again.",
                    ))
                }
            };
            if let Some(message) = message {
                if message.get("method").and_then(Value::as_str) != Some("account/login/completed")
                    || message.pointer("/params/loginId").and_then(Value::as_str) != Some(login_id)
                {
                    continue;
                }
                if message.pointer("/params/success").and_then(Value::as_bool) == Some(true) {
                    return self.read_account(false);
                }
                return Ok(CodexConnectionStatus::disconnected(Some(
                    message
                        .pointer("/params/error")
                        .and_then(Value::as_str)
                        .unwrap_or("Codex sign-in failed. Please try again.")
                        .to_string(),
                )));
            }
        }
    }
}

fn required_string(value: &Value, key: &str) -> Result<String, CodexAppServerError> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            CodexAppServerError::runtime(format!("Codex account response is missing {key}."))
        })
}

fn state_error() -> CodexAppServerError {
    CodexAppServerError::runtime(
        "Codex connection state is unavailable. Restart Spark and try again.",
    )
}
