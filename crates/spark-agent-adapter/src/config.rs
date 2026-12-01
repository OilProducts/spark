pub use spark_common::agent_settings::SessionConfig;

pub fn captured_session_config(
    metadata: &std::collections::BTreeMap<String, serde_json::Value>,
) -> Result<Option<SessionConfig>, String> {
    let Some(configuration) = metadata
        .get("spark.execution.settings")
        .and_then(|value| value.get("configuration"))
    else {
        return Ok(None);
    };
    let config: SessionConfig = serde_json::from_value(configuration["agents"].clone())
        .map_err(|_| "Invalid captured agent configuration.".to_string())?;
    config
        .validate()
        .map_err(|_| "Invalid captured agent configuration.".to_string())?;
    Ok(Some(config))
}

/// A resolved model setting for a turn: a flow node's
/// `spark.execution.reasoning`, else a conversation's captured model settings.
pub(crate) fn execution_setting<'a>(
    metadata: &'a std::collections::BTreeMap<String, serde_json::Value>,
    key: &str,
) -> Option<&'a str> {
    metadata
        .get("spark.execution.reasoning")
        .or_else(|| {
            metadata
                .get("spark.execution.settings")
                .and_then(|value| value.get("model_settings"))
        })
        .and_then(|value| value[key].as_str())
}

pub fn capture_native_binaries(config: &mut SessionConfig) {
    config.native.codex_binary.get_or_insert_with(|| {
        crate::codex_app_server::codex_executable()
            .to_string_lossy()
            .into_owned()
    });
    config.native.claude_binary.get_or_insert_with(|| {
        crate::claude_code::claude_code_executable()
            .to_string_lossy()
            .into_owned()
    });
}

/// Nearest existing directory for probing an ACP harness: prefers `preferred`,
/// then `fallback`, then the user's home directory, then the current directory.
pub fn existing_work_area(
    preferred: Option<&std::path::Path>,
    fallback: Option<&std::path::Path>,
) -> std::path::PathBuf {
    for candidate in [preferred, fallback].into_iter().flatten() {
        if candidate.as_os_str().is_empty() {
            continue;
        }
        let mut current = Some(candidate);
        while let Some(path) = current {
            if path.is_dir() {
                return path.to_path_buf();
            }
            current = path.parent();
        }
    }
    spark_common::paths::user_home_dir()
        .filter(|path| path.is_dir())
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| std::path::PathBuf::from("."))
}

pub fn validate_model_settings(
    settings: &spark_common::settings::SparkSettings,
    value: &spark_common::settings::ModelSettings,
) -> Result<(), String> {
    validate_model_settings_in_work_area(settings, None, value)
}

/// [`validate_model_settings`] with the work area an ACP harness probe uses
/// when `value` selects an ACP harness without a model.
pub fn validate_model_settings_in_work_area(
    settings: &spark_common::settings::SparkSettings,
    work_area: Option<&std::path::Path>,
    value: &spark_common::settings::ModelSettings,
) -> Result<(), String> {
    // An unloadable profile section fails only a selection that needs it.
    let profiles = match value.llm_profile {
        Some(_) => unified_llm_adapter::load_llm_profiles(&settings.config_dir).unwrap_or_default(),
        None => Default::default(),
    };
    validate_model_settings_with_profiles_in_work_area(settings, work_area, &profiles, value)
}

/// [`validate_model_settings_in_work_area`] against already-loaded profile contents.
pub fn validate_model_settings_with_profiles_in_work_area(
    settings: &spark_common::settings::SparkSettings,
    work_area: Option<&std::path::Path>,
    profiles: &std::collections::BTreeMap<String, unified_llm_adapter::LlmProfile>,
    value: &spark_common::settings::ModelSettings,
) -> Result<(), String> {
    validate_model_settings_with_profiles(profiles, value)?;
    let needs_acp_probe = value.model.is_none()
        || value
            .model
            .as_deref()
            .is_some_and(spark_common::agent_settings::is_acp_harness_default_model);
    if needs_acp_probe {
        if let Some(provider) = value.provider.as_deref() {
            if let Ok(Some(spark_common::agent_settings::HarnessIdentity::Acp(harness_id))) =
                spark_common::agent_settings::HarnessIdentity::parse(provider)
            {
                let configuration = spark_storage::settings::read_execution_configuration(
                    &settings.config_dir,
                    &spark_common::paths::ProcessEnvironment,
                )
                .map_err(|error| error.to_string())?;
                if let Some(misconfigured) =
                    configuration.misconfigured_acp_harnesses.get(&harness_id)
                {
                    return Err(format!(
                        "ACP harness 'acp:{harness_id}' is misconfigured: {}",
                        misconfigured.error
                    ));
                }
                let harness = configuration
                    .agents
                    .acp_harnesses
                    .get(&harness_id)
                    .ok_or_else(|| format!("ACP harness 'acp:{harness_id}' is not registered."))?;
                let home = spark_common::paths::user_home_dir();
                let cwd = existing_work_area(
                    work_area,
                    home.as_deref().or(Some(settings.project_root.as_path())),
                );
                let discovery = crate::acp::discover_cached(
                    &harness_id,
                    harness,
                    configuration.agents.environment_inheritance,
                    &cwd,
                );
                if discovery.setup_status != "ready" {
                    return Err(crate::acp::probe_error(&harness_id, &discovery));
                }
                if discovery.offers_model_selection() {
                    return Err(format!("Provider {provider} requires an explicit model."));
                }
            }
        }
    }
    Ok(())
}

/// `validate_model_settings` against already-loaded profile contents.
pub fn validate_model_settings_with_profiles(
    profiles: &std::collections::BTreeMap<String, unified_llm_adapter::LlmProfile>,
    value: &spark_common::settings::ModelSettings,
) -> Result<(), String> {
    value.validate().map_err(|error| error.to_string())?;
    if let Some(provider) = value.provider.as_deref() {
        let normalized = validate_provider(provider)?;
        if normalized != provider {
            return Err("Use the canonical provider identifier.".into());
        }
        // The catalog describes the unified LLM adapter's API models; harnesses
        // discover their own models, which may share ids.
        if let Some(model) = value.model.as_deref().filter(|_| {
            !matches!(
                spark_common::agent_settings::HarnessIdentity::parse(provider),
                Ok(Some(_))
            )
        }) {
            let models = unified_llm_adapter::list_models(None);
            if models.iter().any(|entry| entry.id == model)
                && !models
                    .iter()
                    .any(|entry| entry.id == model && entry.provider == provider)
            {
                return Err("The model belongs to a different provider.".into());
            }
        }
        let is_harness_default = value
            .model
            .as_deref()
            .is_some_and(spark_common::agent_settings::is_acp_harness_default_model);
        if !spark_common::agent_settings::HarnessIdentity::is_acp(provider)
            && (value.model.is_none() || is_harness_default)
        {
            return Err(format!("Provider {provider} requires an explicit model."));
        }
    } else if value
        .model
        .as_deref()
        .is_some_and(spark_common::agent_settings::is_acp_harness_default_model)
    {
        return Err(format!(
            "Model '{}' is only valid for an ACP harness that offers no model choice.",
            spark_common::agent_settings::ACP_HARNESS_DEFAULT_MODEL
        ));
    }
    if let Some(profile_id) = value.llm_profile.as_deref() {
        let profile = profiles.get(profile_id.trim()).ok_or_else(|| {
            "Unable to load the selected LLM profile; check [llm_profiles] in spark.toml."
                .to_string()
        })?;
        validate_profile_model(profile, value.model.as_deref())?;
    }
    if let Some(effort) = value.reasoning_effort.as_deref() {
        validate_reasoning_effort(effort, value.provider.as_deref())?;
    }
    Ok(())
}

pub fn validate_provider(value: &str) -> Result<String, String> {
    if let Some(harness @ spark_common::agent_settings::HarnessIdentity::Acp(_)) =
        spark_common::agent_settings::HarnessIdentity::parse(value)?
    {
        return Ok(harness.selector());
    }
    let normalized = value.trim().to_lowercase();
    match normalized.as_str() {
        "codex" | "claude-code" | "openai" | "anthropic" | "gemini" | "openrouter" | "litellm"
        | "openai_compatible" => Ok(normalized),
        _ => Err(
            "Provider must be acp:<harness id> or one of: codex, claude-code, openai, anthropic, gemini, openrouter, litellm, openai_compatible."
                .to_string(),
        ),
    }
}

/// Native and API efforts are canonically lowercase; an ACP harness's effort
/// IDs are opaque, so they are kept exactly.
pub fn validate_reasoning_effort(value: &str, provider: Option<&str>) -> Result<String, String> {
    let value = value.trim();
    let normalized = value.to_ascii_lowercase();
    let acp = provider.is_some_and(spark_common::agent_settings::HarnessIdentity::is_acp);
    Ok(
        if !acp && matches!(normalized.as_str(), "low" | "medium" | "high" | "xhigh") {
            normalized
        } else {
            value.to_string()
        },
    )
}

/// Resolve persisted defaults and apply the same domain validation used by settings edits.
/// On error, returns the level whose settings failed alongside the error message.
pub fn read_project_model_defaults(
    settings: &spark_common::settings::SparkSettings,
    project_path: &str,
) -> Result<
    Option<(
        spark_common::settings::ModelSettings,
        spark_common::settings::ModelSettingsSource,
    )>,
    (spark_common::settings::ModelSettingsSource, String),
> {
    let defaults = spark_storage::settings::read_project_model_defaults(settings, project_path)
        .map_err(|(source, error)| (source, error.to_string()))?;
    if let Some((ref group, source)) = defaults {
        validate_model_settings_in_work_area(
            settings,
            Some(std::path::Path::new(project_path)),
            group,
        )
        .map_err(|error| (source, error))?;
    }
    Ok(defaults)
}

/// Validate a selection against either stored or candidate profile contents.
pub fn validate_profile_model(
    profile: &unified_llm_adapter::LlmProfile,
    model: Option<&str>,
) -> Result<(), String> {
    if model.is_some_and(|model| !profile.models.iter().any(|entry| entry == model)) {
        return Err("Select a model supported by the LLM profile.".into());
    }
    if model.is_none() && profile.default_model.is_none() {
        return Err("The LLM profile has no default model; select a model.".into());
    }
    Ok(())
}
