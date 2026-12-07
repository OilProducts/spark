use std::collections::BTreeMap;
use std::env;

use serde_json::Value;

use super::client::CodexAppServerClient;
use super::error::CodexAppServerError;
use super::json::non_empty;
use super::LOG_TARGET;

/// A model the local codex install can actually serve, per `model/list`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct CodexModelMetadata {
    pub id: String,
    pub display: String,
    pub is_default: bool,
    pub supported_reasoning_efforts: Vec<String>,
    pub default_reasoning_effort: Option<String>,
    /// Service tiers beyond the implicit Standard, as Spark names them.
    pub supported_service_tiers: Vec<String>,
}

/// Ask the local codex app-server which models it serves. Spawns a short
/// lived app-server process; callers cache the result.
pub fn list_available_codex_models() -> Result<Vec<CodexModelMetadata>, CodexAppServerError> {
    list_available_codex_models_with_settings(None)
}

pub fn list_available_codex_models_with_settings(
    native: Option<&spark_common::agent_settings::NativeAgentSettings>,
) -> Result<Vec<CodexModelMetadata>, CodexAppServerError> {
    let working_dir = env::current_dir().unwrap_or_else(|_| env::temp_dir());
    let mut client = CodexAppServerClient::connect_with_settings(
        working_dir,
        None,
        native,
        BTreeMap::new(),
        None,
        super::client::CodexQuestions::Deny,
        None,
    )
    .map_err(log_model_discovery_error)?;
    let result = client
        .list_models()
        .map_err(|error| log_model_discovery_error(error))?;
    Ok(codex_models_from_list_result(&result))
}

fn log_model_discovery_error(error: CodexAppServerError) -> CodexAppServerError {
    tracing::warn!(
        target: LOG_TARGET,
        error = %error,
        details = ?error.details,
        "Codex model discovery failed"
    );
    error
}

/// Parse a `model/list` result across the payload dialects codex has used:
/// entries under `data` or `models`, camelCase or snake_case fields, and
/// reasoning efforts as plain strings or `{reasoningEffort, description}`
/// objects.
pub fn codex_models_from_list_result(result: &Value) -> Vec<CodexModelMetadata> {
    let entries = result
        .get("data")
        .and_then(Value::as_array)
        .or_else(|| result.get("models").and_then(Value::as_array));
    let Some(entries) = entries else {
        return Vec::new();
    };
    let mut models = Vec::new();
    for entry in entries {
        let Some(id) = first_string(entry, &["id", "model", "name"]) else {
            continue;
        };
        let display = first_string(
            entry,
            &["display", "displayName", "display_name", "label", "name"],
        )
        .unwrap_or_else(|| id.clone());
        let is_default = entry
            .get("isDefault")
            .or_else(|| entry.get("is_default"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let reasoning = entry.get("reasoning").cloned().unwrap_or(Value::Null);
        let efforts_value = first_value(
            entry,
            &[
                "supportedReasoningEfforts",
                "supported_reasoning_efforts",
                "reasoningEfforts",
                "reasoning_efforts",
            ],
        )
        .or_else(|| {
            first_value(
                &reasoning,
                &["supportedEfforts", "supported_efforts", "efforts"],
            )
        });
        let supported_reasoning_efforts = efforts_value
            .as_ref()
            .and_then(|value| value.as_array())
            .map(|items| {
                let mut efforts = Vec::new();
                for item in items {
                    let Some(effort) = reasoning_effort_from_value(item) else {
                        continue;
                    };
                    if !efforts.contains(&effort) {
                        efforts.push(effort);
                    }
                }
                efforts
            })
            .unwrap_or_default();
        let default_reasoning_effort = first_value(
            entry,
            &[
                "defaultReasoningEffort",
                "default_reasoning_effort",
                "reasoningEffort",
                "reasoning_effort",
            ],
        )
        .or_else(|| first_value(&reasoning, &["defaultEffort", "default_effort", "default"]))
        .as_ref()
        .and_then(reasoning_effort_from_value);
        models.push(CodexModelMetadata {
            id,
            display,
            is_default,
            supported_reasoning_efforts,
            default_reasoning_effort,
            supported_service_tiers: service_tiers_from_entry(entry),
        });
    }
    models
}

/// A model's `serviceTiers` (`{id}` entries), else its `additionalSpeedTiers`,
/// as Spark's tier names: Codex's `priority` is Fast; Standard is implicit
/// and unrecognized tiers are dropped.
fn service_tiers_from_entry(entry: &Value) -> Vec<String> {
    let items = first_value(
        entry,
        &[
            "serviceTiers",
            "service_tiers",
            "additionalSpeedTiers",
            "additional_speed_tiers",
        ],
    );
    let mut tiers = Vec::new();
    for item in items
        .as_ref()
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let id = item
            .get("id")
            .unwrap_or(item)
            .as_str()
            .map(|id| id.trim().to_ascii_lowercase());
        let tier = match id.as_deref() {
            Some("priority" | "fast") => "fast",
            Some(tier @ ("ultrafast" | "flex")) => tier,
            _ => continue,
        };
        if !tiers.iter().any(|known| known == tier) {
            tiers.push(tier.to_string());
        }
    }
    tiers
}

fn first_string(value: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        value
            .get(*key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_string)
    })
}

fn first_value(value: &Value, keys: &[&str]) -> Option<Value> {
    keys.iter().find_map(|key| value.get(*key).cloned())
}

fn reasoning_effort_from_value(value: &Value) -> Option<String> {
    let text = match value {
        Value::String(text) => Some(text.as_str()),
        Value::Object(_) => value
            .get("reasoningEffort")
            .or_else(|| value.get("reasoning_effort"))
            .or_else(|| value.get("effort"))
            .or_else(|| value.get("id"))
            .or_else(|| value.get("value"))
            .and_then(Value::as_str),
        _ => None,
    }?;
    let normalized = text.trim().to_lowercase();
    (!normalized.is_empty()).then_some(normalized)
}

pub(super) fn model_id_from_model_list_entry(entry: &Value) -> Option<String> {
    entry
        .get("id")
        .or_else(|| entry.get("model"))
        .and_then(Value::as_str)
        .and_then(non_empty)
        .map(str::to_string)
}
