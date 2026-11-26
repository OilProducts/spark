use serde::{Deserialize, Serialize};

use crate::catalog::{list_models, ModelInfo};
use crate::errors::{AdapterError, AdapterErrorKind};

pub const RUNTIME_LAUNCH_MODEL_KEY: &str = "_attractor.runtime.launch_model";
pub const RUNTIME_LAUNCH_PROVIDER_KEY: &str = "_attractor.runtime.launch_provider";
pub const RUNTIME_LAUNCH_PROFILE_KEY: &str = "_attractor.runtime.launch_profile";
pub const RUNTIME_LAUNCH_REASONING_EFFORT_KEY: &str = "_attractor.runtime.launch_reasoning_effort";
pub const DISPLAY_MODEL_PLACEHOLDER: &str = "codex default (config/profile)";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveLlmProfile {
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
}

impl ActiveLlmProfile {
    pub fn new(provider: impl Into<String>, default_model: impl Into<Option<String>>) -> Self {
        Self {
            provider: provider.into(),
            default_model: default_model.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelCapabilities {
    #[serde(default)]
    pub tools: bool,
    #[serde(default)]
    pub vision: bool,
    #[serde(default)]
    pub reasoning: bool,
    #[serde(default)]
    pub structured_output: bool,
}

impl ModelCapabilities {
    pub fn tools() -> Self {
        Self {
            tools: true,
            ..Self::default()
        }
    }

    pub fn vision() -> Self {
        Self {
            vision: true,
            ..Self::default()
        }
    }

    pub fn reasoning() -> Self {
        Self {
            reasoning: true,
            ..Self::default()
        }
    }

    pub fn structured_output() -> Self {
        Self {
            structured_output: true,
            ..Self::default()
        }
    }

    pub fn union(self, other: Self) -> Self {
        Self {
            tools: self.tools || other.tools,
            vision: self.vision || other.vision,
            reasoning: self.reasoning || other.reasoning,
            structured_output: self.structured_output || other.structured_output,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HighLevelLlmResolutionInputs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_profile: Option<ActiveLlmProfile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_default_provider: Option<String>,
    #[serde(default)]
    pub required_capabilities: ModelCapabilities,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedLlmModel {
    pub provider: String,
    pub model: String,
}

pub fn resolve_high_level_provider_and_model(
    inputs: &HighLevelLlmResolutionInputs,
) -> Result<ResolvedLlmModel, AdapterError> {
    let explicit_provider = first_text([inputs.provider.as_deref()]);
    let active_profile_provider = inputs
        .active_profile
        .as_ref()
        .and_then(|profile| first_text([Some(profile.provider.as_str())]));
    let provider = first_text([
        explicit_provider.as_deref(),
        active_profile_provider.as_deref(),
        inputs.client_default_provider.as_deref(),
    ])
    .map(|provider| provider.to_ascii_lowercase())
    .ok_or_else(|| {
        configuration_error("No provider configured; set request.provider, active profile, or Client.default_provider")
    })?;

    let profile_default_model =
        active_profile_default_model_for_provider(inputs.active_profile.as_ref(), &provider);
    let model = first_model_text([inputs.model.as_deref(), profile_default_model.as_deref()])
        .or_else(|| {
            latest_native_model(&provider, inputs.required_capabilities).map(|model| model.id)
        })
        .ok_or_else(|| omitted_model_error(&provider, inputs.required_capabilities))?;

    Ok(ResolvedLlmModel { provider, model })
}

pub fn is_display_model_placeholder(value: &str) -> bool {
    value.trim().eq_ignore_ascii_case(DISPLAY_MODEL_PLACEHOLDER)
}

fn first_text<'a>(values: impl IntoIterator<Item = Option<&'a str>>) -> Option<String> {
    values
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|value| !value.is_empty())
        .map(str::to_string)
}

fn first_model_text<'a>(values: impl IntoIterator<Item = Option<&'a str>>) -> Option<String> {
    values
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|value| !value.is_empty() && !is_display_model_placeholder(value))
        .map(str::to_string)
}

fn active_profile_default_model_for_provider(
    active_profile: Option<&ActiveLlmProfile>,
    provider: &str,
) -> Option<String> {
    let profile = active_profile?;
    let profile_provider = first_text([Some(profile.provider.as_str())])?;
    if profile_provider.to_ascii_lowercase() != provider {
        return None;
    }
    first_text([profile.default_model.as_deref()])
}

fn latest_native_model(provider: &str, capabilities: ModelCapabilities) -> Option<ModelInfo> {
    if !is_native_default_provider(provider) {
        return None;
    }
    list_models(Some(provider))
        .into_iter()
        .find(|model| model_satisfies(model, capabilities))
}

fn model_satisfies(model: &ModelInfo, capabilities: ModelCapabilities) -> bool {
    if capabilities.tools && !model.supports_tools {
        return false;
    }
    if capabilities.vision && !model.supports_vision {
        return false;
    }
    if capabilities.reasoning && model.reasoning_efforts.is_empty() {
        return false;
    }
    if capabilities.structured_output && !model.supports_tools {
        return false;
    }
    true
}

fn omitted_model_error(provider: &str, capabilities: ModelCapabilities) -> AdapterError {
    let detail = if capabilities.tools
        || capabilities.vision
        || capabilities.reasoning
        || capabilities.structured_output
    {
        " with the requested capabilities"
    } else {
        ""
    };
    configuration_error(format!(
        "No model configured for provider {provider:?}{detail}; set request.model or an active profile default_model"
    ))
}

fn is_native_default_provider(provider: &str) -> bool {
    matches!(
        provider.trim().to_ascii_lowercase().as_str(),
        "openai" | "anthropic" | "gemini"
    )
}

fn configuration_error(message: impl Into<String>) -> AdapterError {
    AdapterError::new(AdapterErrorKind::Configuration, message)
}
