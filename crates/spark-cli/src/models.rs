//! `models --text`, and providers' `usage` and `connection`.

use std::fmt::Write as _;

use serde_json::{json, Map, Value};

use crate::client::{inert, request_json, Failure, Tokens};
use crate::output::{failure, success_json, CommandOutput};
use crate::{http_status_exit_code, ApiRequestPlan, EXIT_GENERAL_FAILURE};

pub(crate) fn models_text(payload: &Value) -> String {
    let mut text = String::new();
    if let Some(providers) = payload["providers"].as_object() {
        if !providers.is_empty() {
            writeln!(&mut text, "Providers:").expect("writing to String cannot fail");
            let mut entries = providers.iter().collect::<Vec<_>>();
            entries.sort_by_key(|(name, _)| name.as_str());
            for (name, info) in entries {
                let status = info["status"].as_str().unwrap_or("unknown");
                let label = info["label"]
                    .as_str()
                    .map(str::trim)
                    .filter(|value| !value.is_empty() && *value != name);
                let setup = info["setup_status"]
                    .as_str()
                    .map(str::trim)
                    .filter(|value| !value.is_empty());
                let error = info["error"]
                    .as_str()
                    .map(str::trim)
                    .filter(|value| !value.is_empty());
                write!(&mut text, "- {name}").expect("writing to String cannot fail");
                if let Some(label) = label {
                    write!(&mut text, " ({label})").expect("writing to String cannot fail");
                }
                write!(&mut text, ": {status}").expect("writing to String cannot fail");
                if let Some(setup) = setup {
                    write!(&mut text, " [{setup}]").expect("writing to String cannot fail");
                }
                if let Some(error) = error {
                    write!(&mut text, " — {error}").expect("writing to String cannot fail");
                }
                text.push('\n');
            }
        }
    }

    let models = payload["models"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let (profiles, direct): (Vec<_>, Vec<_>) = models.iter().partition(|model| {
        model["llm_profile"]
            .as_str()
            .is_some_and(|value| !value.trim().is_empty())
    });

    if !direct.is_empty() {
        if !text.is_empty() {
            text.push('\n');
        }
        writeln!(&mut text, "Models:").expect("writing to String cannot fail");
        for model in direct {
            write_model_line(&mut text, model, false);
        }
    }

    if !profiles.is_empty() {
        if !text.is_empty() {
            text.push('\n');
        }
        writeln!(&mut text, "Profiles:").expect("writing to String cannot fail");
        for model in profiles {
            write_model_line(&mut text, model, true);
        }
    }

    if let Some(efforts) = payload["provider_reasoning_efforts"].as_object() {
        let mut entries = efforts
            .iter()
            .filter_map(|(provider, values)| {
                let levels = values
                    .as_array()?
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>();
                (!levels.is_empty()).then_some((provider.as_str(), levels))
            })
            .collect::<Vec<_>>();
        entries.sort_by_key(|(provider, _)| *provider);
        if !entries.is_empty() {
            if !text.is_empty() {
                text.push('\n');
            }
            writeln!(&mut text, "Reasoning efforts by provider:")
                .expect("writing to String cannot fail");
            for (provider, levels) in entries {
                writeln!(&mut text, "- {provider}: {}", levels.join(", "))
                    .expect("writing to String cannot fail");
            }
        }
    }

    if text.is_empty() {
        "No models or providers found.\n".to_string()
    } else {
        text
    }
}

fn write_model_line(text: &mut String, model: &Value, is_profile: bool) {
    let provider = model["provider"].as_str().unwrap_or_default().trim();
    let id = model["id"].as_str().unwrap_or_default().trim();
    let display = model["display"].as_str().unwrap_or_default().trim();
    let is_default = model["is_default"].as_bool().unwrap_or(false);
    let default_effort = model["default_reasoning_effort"]
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let efforts = model["supported_reasoning_efforts"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(|effort| {
                    if default_effort == Some(effort) {
                        format!("{effort}*")
                    } else {
                        effort.to_string()
                    }
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    let shown_id = if id.is_empty() { "(default)" } else { id };
    if is_profile {
        let profile = model["llm_profile"].as_str().unwrap_or_default().trim();
        write!(text, "- {profile} ({provider}) / {shown_id}")
            .expect("writing to String cannot fail");
    } else {
        write!(text, "- {provider} / {shown_id}").expect("writing to String cannot fail");
        if !display.is_empty() && display != id {
            write!(text, " ({display})").expect("writing to String cannot fail");
        }
    }
    if is_default {
        text.push_str(" [default]");
    }
    if !efforts.is_empty() {
        write!(text, " (efforts: {})", efforts.join(", ")).expect("writing to String cannot fail");
    }
    text.push('\n');
}

/// Each provider's `<plan.path>/<provider>/<endpoint>`, keyed by provider. A
/// provider that fails keeps its error in its entry, so one unavailable
/// provider does not hide the others. When all fail, the summary still
/// prints every provider's error and the command fails, naming each.
pub(crate) fn provider_statuses(
    plan: &ApiRequestPlan,
    providers: &[String],
    endpoint: &str,
    text: bool,
    token: &Tokens,
) -> CommandOutput {
    let mut statuses = Map::new();
    let mut failures = Vec::new();
    for provider in providers {
        let request = ApiRequestPlan {
            path: format!("{}/{provider}/{endpoint}", plan.path),
            ..plan.clone()
        };
        let status = match request_json(&request, token) {
            Ok(payload) => payload,
            Err(Failure::Transport(message)) => {
                failures.push((format!("{provider}: {message}"), None));
                json!({ "error": message })
            }
            Err(Failure::Http(status, message)) => {
                failures.push((format!("{provider}: {message}"), Some(status)));
                json!({ "error": message, "status_code": status })
            }
        };
        statuses.insert(provider.clone(), status);
    }
    let output = if text {
        let mut text = String::new();
        for (provider, status) in &statuses {
            let _ = write!(text, "{provider}:");
            if let Some(error) = status["error"].as_str() {
                let _ = writeln!(text, " error: {error}");
            } else if endpoint == "usage" {
                usage_text(&mut text, status);
            } else {
                connection_text(&mut text, status);
            }
        }
        CommandOutput::stdout(0, inert(&text))
    } else {
        success_json(&Value::Object(statuses))
    };
    if failures.is_empty() || failures.len() < providers.len() {
        return output;
    }
    // The status every provider answered, when they agree.
    let status = failures
        .iter()
        .all(|(_, status)| *status == failures[0].1)
        .then_some(failures[0].1)
        .flatten();
    let message = failures
        .into_iter()
        .map(|(message, _)| message)
        .collect::<Vec<_>>()
        .join("; ");
    CommandOutput {
        stdout: output.stdout,
        ..failure(
            message,
            status.map_or(EXIT_GENERAL_FAILURE, http_status_exit_code),
            status,
            Some((&plan.base_url, plan.target_source)),
        )
    }
}

fn usage_text(text: &mut String, usage: &Value) {
    if usage["registered"] == false {
        text.push_str(" not registered\n");
        return;
    }
    let windows = usage["windows"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    match usage["name"].as_str() {
        Some(name) => {
            let _ = writeln!(text, " {name}");
        }
        None if windows.is_empty() => text.push_str(" no usage windows\n"),
        None => text.push('\n'),
    }
    for window in windows {
        let _ = write!(
            text,
            "  - {}: {:.0}% used",
            window["label"].as_str().unwrap_or_default(),
            window["used_percent"].as_f64().unwrap_or_default()
        );
        if let Some(resets_at) = window["resets_at"].as_str() {
            let _ = write!(text, ", resets {resets_at}");
        }
        text.push('\n');
    }
}

fn connection_text(text: &mut String, connection: &Value) {
    let _ = write!(
        text,
        " {}",
        connection["status"].as_str().unwrap_or("unknown")
    );
    let account = ["email", "plan", "kind"]
        .iter()
        .filter_map(|key| connection["account"][key].as_str())
        .collect::<Vec<_>>();
    if !account.is_empty() {
        let _ = write!(text, " ({})", account.join(", "));
    }
    if let Some(message) = connection["message"].as_str() {
        let _ = write!(text, " — {message}");
    }
    if let Some(url) = connection["login_url"].as_str() {
        let _ = write!(text, "; sign in at {url}");
    }
    if let Some(code) = connection["user_code"].as_str() {
        let _ = write!(text, " with code {code}");
    }
    text.push('\n');
}
