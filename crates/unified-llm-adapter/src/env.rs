use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::native::anthropic::normalize_anthropic_base_url;
use crate::native::gemini::normalize_gemini_base_url;
use crate::native::openai::normalize_openai_base_url;
use crate::native::openai_compatible::{normalize_compatible_base_url, OPENROUTER_BASE_URL};

/// The process environment's variables whose name and value are UTF-8;
/// [`std::env::vars`] panics on any other, such as a non-UTF-8 `HOME`.
pub(crate) fn utf8_process_env() -> BTreeMap<String, String> {
    std::env::vars_os()
        .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
        .collect()
}

pub const PROVIDER_REGISTRATION_ORDER: [&str; 6] = [
    "openai",
    "anthropic",
    "gemini",
    "openrouter",
    "litellm",
    "openai_compatible",
];

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(default)]
    pub options: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderEnvironment {
    #[serde(default)]
    pub providers: BTreeMap<String, ProviderConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_provider: Option<String>,
}

impl ProviderEnvironment {
    pub fn from_process_env(explicit_default: Option<&str>) -> Self {
        Self::from_env_map(&utf8_process_env(), explicit_default)
    }

    pub fn from_env_map(env: &BTreeMap<String, String>, explicit_default: Option<&str>) -> Self {
        let mut providers = BTreeMap::new();

        if let Some(api_key) = env_value(env, "OPENAI_API_KEY") {
            let mut options = BTreeMap::new();
            insert_if_present(&mut options, env, "OPENAI_ORG_ID", "organization");
            insert_if_present(&mut options, env, "OPENAI_PROJECT_ID", "project");
            providers.insert(
                "openai".to_string(),
                ProviderConfig {
                    provider: "openai".to_string(),
                    api_key: Some(api_key),
                    base_url: Some(normalize_openai_base_url(
                        env_value(env, "OPENAI_BASE_URL").as_deref(),
                    )),
                    options,
                },
            );
        }

        if let Some(api_key) = env_value(env, "ANTHROPIC_API_KEY") {
            providers.insert(
                "anthropic".to_string(),
                ProviderConfig {
                    provider: "anthropic".to_string(),
                    api_key: Some(api_key),
                    base_url: env_value(env, "ANTHROPIC_BASE_URL")
                        .map(|url| normalize_anthropic_base_url(Some(&url))),
                    options: BTreeMap::new(),
                },
            );
        }

        let gemini_api_key =
            env_value(env, "GEMINI_API_KEY").or_else(|| env_value(env, "GOOGLE_API_KEY"));
        if let Some(api_key) = gemini_api_key {
            providers.insert(
                "gemini".to_string(),
                ProviderConfig {
                    provider: "gemini".to_string(),
                    api_key: Some(api_key),
                    base_url: Some(normalize_gemini_base_url(
                        env_value(env, "GEMINI_BASE_URL").as_deref(),
                    )),
                    options: BTreeMap::new(),
                },
            );
        }

        if let Some(api_key) = env_value(env, "OPENROUTER_API_KEY") {
            let mut options = BTreeMap::new();
            insert_if_present(&mut options, env, "OPENROUTER_HTTP_REFERER", "HTTP-Referer");
            insert_if_present(&mut options, env, "OPENROUTER_TITLE", "X-Title");
            providers.insert(
                "openrouter".to_string(),
                ProviderConfig {
                    provider: "openrouter".to_string(),
                    api_key: Some(api_key),
                    base_url: Some(normalize_compatible_base_url(Some(
                        env_value(env, "OPENROUTER_BASE_URL")
                            .as_deref()
                            .unwrap_or(OPENROUTER_BASE_URL),
                    ))),
                    options,
                },
            );
        }

        if let Some(base_url) = env_value(env, "LITELLM_BASE_URL") {
            providers.insert(
                "litellm".to_string(),
                ProviderConfig {
                    provider: "litellm".to_string(),
                    api_key: env_value(env, "LITELLM_API_KEY"),
                    base_url: Some(normalize_compatible_base_url(Some(&base_url))),
                    options: BTreeMap::new(),
                },
            );
        }

        if let Some(base_url) = env_value(env, "OPENAI_COMPATIBLE_BASE_URL") {
            let mut options = BTreeMap::new();
            options.insert("require_api_key".to_string(), "false".to_string());
            providers.insert(
                "openai_compatible".to_string(),
                ProviderConfig {
                    provider: "openai_compatible".to_string(),
                    api_key: env_value(env, "OPENAI_COMPATIBLE_API_KEY"),
                    base_url: Some(normalize_compatible_base_url(Some(&base_url))),
                    options,
                },
            );
        }

        let default_provider = explicit_default.map(normalize_provider).or_else(|| {
            PROVIDER_REGISTRATION_ORDER
                .into_iter()
                .find(|provider| providers.contains_key(*provider))
                .map(str::to_string)
        });

        Self {
            providers,
            default_provider,
        }
    }
}

fn env_value(env: &BTreeMap<String, String>, key: &str) -> Option<String> {
    env.get(key)
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn insert_if_present(
    options: &mut BTreeMap<String, String>,
    env: &BTreeMap<String, String>,
    key: &str,
    option_key: &str,
) {
    if let Some(value) = env_value(env, key) {
        options.insert(option_key.to_string(), value);
    }
}

fn normalize_provider(provider: &str) -> String {
    provider.trim().to_lowercase()
}
