use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::error::{Result, SparkCommonError};
use crate::paths::{
    detect_project_root, ensure_directory, expand_tilde_with_env, normalize_path_with_env,
    tilde_rest, Environment, ProcessEnvironment,
};

pub const ENV_HOME_DIR: &str = "SPARK_HOME";
pub const ENV_UI_DIR: &str = "SPARK_UI_DIR";
pub const ENV_PROJECT_ROOTS: &str = "SPARK_PROJECT_ROOTS";

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectionSettings {
    pub server_host: Option<String>,
    pub server_port: Option<u16>,
    pub client_api_base_url: Option<String>,
}

impl ConnectionSettings {
    pub fn validate(&self) -> Result<()> {
        if self.server_host.as_ref().is_some_and(|host| {
            host.is_empty()
                || host != host.trim()
                || host.chars().any(char::is_whitespace)
                || (host.parse::<std::net::IpAddr>().is_err()
                    && !host
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'.'))
        }) {
            return Err(SparkCommonError::SettingsValidation(
                "server_host must be an IP address or hostname.".into(),
            ));
        }
        if let Some(value) = &self.client_api_base_url {
            let valid = url::Url::parse(value).ok().is_some_and(|url| {
                matches!(url.scheme(), "http" | "https")
                    && url.host_str().is_some()
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none()
            });
            if !valid {
                return Err(SparkCommonError::SettingsValidation("client_api_base_url must be an HTTP(S) URL without credentials, query or fragment.".into()));
            }
        }
        Ok(())
    }

    pub fn resolve(
        &self,
        env: &impl Environment,
        host: Option<&str>,
        port: Option<u16>,
    ) -> Result<Self> {
        self.validate()?;
        let environment_port = env.get_var("SPARK_PORT");
        let server_port = match port {
            Some(port) => port,
            None => match environment_port.filter(|value| !value.is_empty()) {
                Some(value) => value.parse().map_err(|_| {
                    SparkCommonError::SettingsValidation(
                        "SPARK_PORT must be an integer from 0 to 65535.".into(),
                    )
                })?,
                None => self.server_port.unwrap_or(8000),
            },
        };
        let resolved = Self {
            server_host: Some(
                host.map(str::to_owned)
                    .or_else(|| env.get_var("SPARK_HOST").filter(|value| !value.is_empty()))
                    .or_else(|| self.server_host.clone())
                    .unwrap_or_else(|| "127.0.0.1".into()),
            ),
            server_port: Some(server_port),
            client_api_base_url: Some(
                env.get_var("SPARK_API_BASE_URL")
                    .filter(|value| !value.trim().is_empty())
                    .or_else(|| self.client_api_base_url.clone())
                    .unwrap_or_else(|| "http://127.0.0.1:8000".into()),
            ),
        };
        resolved.validate()?;
        Ok(resolved)
    }
}

/// Client identifiers are document names, never paths or credentials.
pub fn validate_client_id(id: &str) -> Result<()> {
    if id.is_empty()
        || id.len() > 80
        || !id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    {
        return Err(SparkCommonError::SettingsValidation(
            "client_id must contain 1–80 ASCII letters, digits, underscores or hyphens.".into(),
        ));
    }
    Ok(())
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EditorMode {
    Files,
    /// Also any unknown stored mode, such as the old `raw`.
    #[default]
    #[serde(other)]
    Structured,
}

/// Reusable presentation choices only; drafts and selected records stay in session state.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientPreferences {
    pub flow_edge_ports: Option<
        std::collections::BTreeMap<String, std::collections::BTreeMap<String, LayoutEdgePorts>>,
    >,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chat_project_order: Option<Vec<String>>,
    pub run_presentation: Option<RunPresentation>,
    pub editor_mode: Option<EditorMode>,
    pub editor_sidebar_width: Option<u16>,
    pub home_sidebar_primary_split_ratio: Option<f64>,
    pub show_advanced_controls: Option<bool>,
    pub expand_child_flows: Option<bool>,
    pub graph_settings_open: Option<bool>,
    pub show_thinking: Option<bool>,
    pub runs_scope: Option<PresentationScope>,
    pub triggers_scope: Option<PresentationScope>,
    pub appearance: Option<Appearance>,
    pub flow_node_positions: Option<
        std::collections::BTreeMap<String, std::collections::BTreeMap<String, LayoutPosition>>,
    >,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LayoutSide {
    Top,
    Right,
    Bottom,
    Left,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LayoutEdgePorts {
    pub source_side: LayoutSide,
    pub target_side: LayoutSide,
    pub source_slot: u32,
    pub target_slot: u32,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunPresentation {
    pub sort: Option<String>,
    pub activity_mode: Option<String>,
    pub inspector_tab: Option<String>,
    pub timeline_category: Option<String>,
    pub timeline_severity: Option<String>,
    pub graph_height: Option<u16>,
}

impl RunPresentation {
    pub fn validate(&self) -> Result<()> {
        for (value, allowed) in [
            (&self.sort, &["newest", "oldest"][..]),
            (&self.activity_mode, &["all", "transcript", "events"][..]),
            (
                &self.inspector_tab,
                &["activity", "result", "details", "context", "artifacts"][..],
            ),
            (
                &self.timeline_category,
                &[
                    "all",
                    "lifecycle",
                    "stage",
                    "parallel",
                    "interview",
                    "checkpoint",
                    "log",
                    "runtime",
                    "state",
                    "metadata",
                    "other",
                ][..],
            ),
            (
                &self.timeline_severity,
                &["all", "info", "warning", "error"][..],
            ),
        ] {
            if value
                .as_ref()
                .is_some_and(|value| !allowed.contains(&value.as_str()))
            {
                return Err(SparkCommonError::SettingsValidation(
                    "Invalid run presentation choice.".into(),
                ));
            }
        }
        if self
            .graph_height
            .is_some_and(|height| !(280..=960).contains(&height))
        {
            return Err(SparkCommonError::SettingsValidation(
                "Run graph height must be between 280 and 960 pixels.".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LayoutPosition {
    pub x: f64,
    pub y: f64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PresentationScope {
    Active,
    All,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Appearance {
    #[default]
    System,
    Light,
    Dark,
}

impl ClientPreferences {
    pub fn validate(&self) -> Result<()> {
        if let Some(run) = &self.run_presentation {
            run.validate()?;
        }
        if self.flow_node_positions.as_ref().is_some_and(|layouts| {
            layouts
                .values()
                .flat_map(|nodes| nodes.values())
                .any(|position| !position.x.is_finite() || !position.y.is_finite())
        }) {
            return Err(SparkCommonError::SettingsValidation(
                "Layout coordinates must be finite.".into(),
            ));
        }
        if self
            .home_sidebar_primary_split_ratio
            .is_some_and(|ratio| !ratio.is_finite() || !(0.0..=1.0).contains(&ratio))
        {
            return Err(SparkCommonError::SettingsValidation(
                "home_sidebar_primary_split_ratio must be between 0 and 1.".into(),
            ));
        }
        if self
            .editor_sidebar_width
            .is_some_and(|width| !(256..=560).contains(&width))
        {
            return Err(SparkCommonError::SettingsValidation(
                "editor_sidebar_width must be between 256 and 560 pixels.".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopSettings {
    #[serde(default)]
    pub remote_access_enabled: bool,
}

/// Authored runtime choices; bootstrap home and derived directories are not settings.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeSettings {
    pub runs_dir: Option<PathBuf>,
    pub ui_dir: Option<PathBuf>,
    #[serde(default)]
    pub project_roots: Vec<PathBuf>,
}

const PROJECT_ROOTS_ABSOLUTE: &str = "Runtime project_roots must contain absolute paths.";

impl RuntimeSettings {
    /// Checks what needs no environment, so stored settings read the same
    /// anywhere. `validate_with_env` also checks where `~` roots resolve.
    pub fn validate(&self) -> Result<()> {
        if [&self.runs_dir, &self.ui_dir]
            .into_iter()
            .flatten()
            .chain(self.project_roots.iter())
            .any(|path| path.as_os_str().is_empty())
        {
            return Err(SparkCommonError::SettingsValidation(
                "Runtime paths must be nonempty or omitted.".into(),
            ));
        }
        if self
            .project_roots
            .iter()
            .any(|path| !path.is_absolute() && tilde_rest(path).is_none())
        {
            return Err(SparkCommonError::SettingsValidation(
                PROJECT_ROOTS_ABSOLUTE.into(),
            ));
        }
        Ok(())
    }

    /// `validate`, plus every project root must be absolute once `~` expands
    /// with `env`'s home.
    pub fn validate_with_env(&self, env: &impl Environment) -> Result<()> {
        self.validate()?;
        if self
            .project_roots
            .iter()
            .any(|root| !expand_tilde_with_env(root, env).is_absolute())
        {
            return Err(SparkCommonError::SettingsValidation(
                PROJECT_ROOTS_ABSOLUTE.into(),
            ));
        }
        Ok(())
    }
}

/// Refusal message when work requires a model and none is selected at any scope.
pub const NO_MODEL_SELECTED_ERROR: &str = "No model is selected. Choose a model in Settings.";

/// Refusal message when model fields are set without a provider or LLM profile at any scope.
pub const NO_HARNESS_SELECTED_ERROR: &str =
    "No harness is selected. Choose a provider or LLM profile in Settings.";

/// A scope overrides the whole selection, including provider-default omissions.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelSettings {
    pub provider: Option<String>,
    pub llm_profile: Option<String>,
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
    pub thinking: Option<String>,
    #[serde(default, deserialize_with = "deserialize_thinking_budget")]
    pub thinking_budget_tokens: Option<u64>,
    pub reasoning_mode: Option<String>,
    pub reasoning_summary: Option<String>,
    /// Exact ACP session config selections beyond model and effort, by
    /// config ID, for the `acp:<id>` provider they were chosen from.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub session_config: BTreeMap<String, String>,
}

/// Use with `serde(default, deserialize_with)` on nullable patch fields.
/// Serde's ordinary nested Option treats an explicit null as an omission.
pub fn deserialize_nullable_patch<'de, D, T>(
    deserializer: D,
) -> std::result::Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

pub fn deserialize_thinking_budget<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<u64>, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    if value.is_null() {
        return Ok(None);
    }
    value
        .as_u64()
        .filter(|v| *v >= 1024)
        .map(Some)
        .ok_or_else(|| {
            serde::de::Error::custom("thinking_budget_tokens must be an integer of at least 1024")
        })
}

pub fn validate_reasoning_control_fields(
    thinking: Option<&str>,
    budget: Option<u64>,
    mode: Option<&str>,
    summary: Option<&str>,
) -> std::result::Result<(), String> {
    for (field, value, allowed) in [
        ("thinking", thinking, &["adaptive", "off", "budget"][..]),
        ("reasoning_mode", mode, &["standard", "pro"][..]),
        (
            "reasoning_summary",
            summary,
            &["auto", "concise", "detailed"][..],
        ),
    ] {
        if value.is_some_and(|value| !allowed.contains(&value)) {
            return Err(format!("{field} must be one of: {}", allowed.join(", ")));
        }
    }
    if budget.is_some_and(|budget| budget < 1024) {
        return Err("thinking_budget_tokens must be an integer of at least 1024".into());
    }
    Ok(())
}

pub fn validate_reasoning_controls(
    thinking: Option<&str>,
    budget: Option<u64>,
    mode: Option<&str>,
    summary: Option<&str>,
) -> std::result::Result<(), String> {
    validate_reasoning_control_fields(thinking, budget, mode, summary)?;
    if thinking == Some("budget") {
        if !budget.is_some_and(|budget| budget >= 1024) {
            return Err("thinking_budget_tokens must be an integer of at least 1024 when thinking is budget".into());
        }
    } else if budget.is_some() {
        return Err("thinking_budget_tokens must be null unless thinking is budget".into());
    }
    Ok(())
}

impl ModelSettings {
    /// Extracts any known `ModelSettings` fields from a JSON object, ignoring unrelated keys.
    pub fn from_json_fields(value: &serde_json::Value) -> Self {
        let text = |key: &str| {
            value
                .get(key)
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
        };
        let session_config = value
            .get("session_config")
            .and_then(serde_json::Value::as_object)
            .map(|map| {
                map.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                    .collect()
            })
            .unwrap_or_default();
        Self {
            provider: text("provider"),
            llm_profile: text("llm_profile"),
            model: text("model"),
            reasoning_effort: text("reasoning_effort"),
            thinking: text("thinking"),
            thinking_budget_tokens: value
                .get("thinking_budget_tokens")
                .and_then(serde_json::Value::as_u64),
            reasoning_mode: text("reasoning_mode"),
            reasoning_summary: text("reasoning_summary"),
            session_config,
        }
    }

    /// Whether any model field other than `provider` or `llm_profile` is set.
    pub fn has_non_harness_fields(&self) -> bool {
        let Self {
            provider: _,
            llm_profile: _,
            model,
            reasoning_effort,
            thinking,
            thinking_budget_tokens,
            reasoning_mode,
            reasoning_summary,
            session_config,
        } = self;
        let present =
            |value: &Option<String>| value.as_deref().is_some_and(|v| !v.trim().is_empty());
        present(model)
            || present(reasoning_effort)
            || present(thinking)
            || thinking_budget_tokens.is_some()
            || present(reasoning_mode)
            || present(reasoning_summary)
            || !session_config.is_empty()
    }

    /// Refusal wording when no harness is selected at any scope: names the
    /// missing harness if any model field is set, else the missing model selection.
    pub fn missing_harness_or_model_error(&self) -> &'static str {
        if self.has_non_harness_fields() {
            NO_HARNESS_SELECTED_ERROR
        } else {
            NO_MODEL_SELECTED_ERROR
        }
    }

    pub fn validate(&self) -> Result<()> {
        validate_reasoning_controls(
            self.thinking.as_deref(),
            self.thinking_budget_tokens,
            self.reasoning_mode.as_deref(),
            self.reasoning_summary.as_deref(),
        )
        .map_err(SparkCommonError::SettingsValidation)?;
        if self.provider.is_some() == self.llm_profile.is_some() {
            return Err(SparkCommonError::SettingsValidation(
                "Select exactly one provider or LLM profile.".into(),
            ));
        }
        for value in [
            &self.provider,
            &self.llm_profile,
            &self.model,
            &self.reasoning_effort,
        ]
        .into_iter()
        .flatten()
        {
            if value.trim().is_empty() {
                return Err(SparkCommonError::SettingsValidation(
                    "Model selection fields must be nonempty or omitted.".into(),
                ));
            }
        }
        if let Some(provider) = self.provider.as_deref() {
            crate::agent_settings::HarnessIdentity::parse(provider)
                .map_err(SparkCommonError::SettingsValidation)?;
        }
        if !self.session_config.is_empty()
            && !self
                .provider
                .as_deref()
                .is_some_and(crate::agent_settings::HarnessIdentity::is_acp)
        {
            return Err(SparkCommonError::SettingsValidation(
                "Session controls apply only to an ACP harness provider (acp:<id>).".into(),
            ));
        }
        if self
            .session_config
            .iter()
            .any(|(id, value)| id.trim().is_empty() || value.trim().is_empty())
        {
            return Err(SparkCommonError::SettingsValidation(
                "Session control IDs and values must be nonempty.".into(),
            ));
        }
        if self.llm_profile.as_deref().is_some_and(|profile| {
            profile
                .trim()
                .to_ascii_lowercase()
                .starts_with(crate::agent_settings::ACP_SELECTOR_PREFIX)
        }) {
            return Err(SparkCommonError::SettingsValidation(
                "The acp: namespace names ACP harnesses, not LLM profiles.".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelSettingsSource {
    Workspace,
    Project,
    /// A standing role's file.
    Role,
    Conversation,
}

pub fn resolve_model_settings<'a>(
    workspace: &'a ModelSettings,
    project: Option<&'a ModelSettings>,
    conversation: Option<&'a ModelSettings>,
) -> Result<(&'a ModelSettings, ModelSettingsSource)> {
    workspace.validate()?;
    if let Some(project) = project {
        project.validate()?;
    }
    if let Some(conversation) = conversation {
        conversation.validate()?;
    }
    Ok(if let Some(conversation) = conversation {
        (conversation, ModelSettingsSource::Conversation)
    } else if let Some(project) = project {
        (project, ModelSettingsSource::Project)
    } else {
        (workspace, ModelSettingsSource::Workspace)
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SparkSettings {
    pub startup_sources: BTreeMap<String, String>,
    pub connections: ConnectionSettings,
    pub providers: crate::provider_settings::ProviderConnections,
    pub agents: crate::agent_settings::SessionConfig,
    pub project_root: PathBuf,
    pub data_dir: PathBuf,
    pub config_dir: PathBuf,
    pub runtime_dir: PathBuf,
    /// An explicitly configured external runs root; `None` keeps each
    /// project's runs in its private storage. See [`Self::runs_root`].
    pub runs_dir: Option<PathBuf>,
    pub ui_dir: Option<PathBuf>,
    pub project_roots: Vec<PathBuf>,
}

impl SparkSettings {
    /// The bundled flow, role and playbook library (`flows/`, `roles/`,
    /// `playbooks/`), rewritten
    /// from the packaged assets on every start.
    pub fn bundled_dir(&self) -> PathBuf {
        self.data_dir.join("bundled")
    }

    pub fn runs_root(&self) -> crate::project::RunsRoot {
        match &self.runs_dir {
            Some(root) => crate::project::RunsRoot::External(root.clone()),
            None => crate::project::RunsRoot::Home(self.data_dir.clone()),
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SettingsOverrides {
    pub data_dir: Option<PathBuf>,
    pub runs_dir: Option<PathBuf>,
    pub ui_dir: Option<PathBuf>,
}

pub fn resolve_settings(overrides: &SettingsOverrides) -> Result<SparkSettings> {
    resolve_settings_with_env(overrides, &ProcessEnvironment)
}

pub fn resolve_settings_with_env(
    overrides: &SettingsOverrides,
    env: &impl Environment,
) -> Result<SparkSettings> {
    resolve_settings_with_persisted(overrides, env, &RuntimeSettings::default())
}

pub fn resolve_settings_with_persisted(
    overrides: &SettingsOverrides,
    env: &impl Environment,
    persisted: &RuntimeSettings,
) -> Result<SparkSettings> {
    persisted.validate_with_env(env)?;
    let project_root = detect_project_root();
    let data_dir = match overrides.data_dir.as_ref() {
        Some(value) => normalize_path_with_env(value, env)?,
        None => resolve_data_dir(env)?,
    };
    let config_dir = data_dir.join("config");
    let runtime_dir = data_dir.join("runtime");
    let runs_dir = coalesce_optional_path(
        overrides.runs_dir.as_ref(),
        None,
        persisted.runs_dir.as_ref(),
        env,
    )?;
    let ui_dir = coalesce_optional_path(
        overrides.ui_dir.as_ref(),
        env.get_var(ENV_UI_DIR).as_deref(),
        persisted.ui_dir.as_ref(),
        env,
    )?;
    let project_roots = match env.get_var(ENV_PROJECT_ROOTS) {
        Some(value) => parse_project_roots(Some(&value), env)?,
        None => persisted
            .project_roots
            .iter()
            .map(|root| normalize_path_with_env(root, env))
            .collect::<Result<Vec<_>>>()?,
    };

    let startup_sources = [
        (
            "runtime.runs_dir",
            overrides.runs_dir.is_some(),
            "",
            persisted.runs_dir.is_some(),
        ),
        (
            "runtime.ui_dir",
            overrides.ui_dir.is_some(),
            ENV_UI_DIR,
            persisted.ui_dir.is_some(),
        ),
        (
            "runtime.project_roots",
            false,
            ENV_PROJECT_ROOTS,
            !persisted.project_roots.is_empty(),
        ),
    ]
    .into_iter()
    .map(|(key, cli, variable, stored)| {
        let source = if variable == ENV_PROJECT_ROOTS && env.get_var(variable).is_some() {
            format!("environment: {variable}")
        } else {
            setting_source(cli, env, variable, stored)
        };
        (key.into(), source)
    })
    .collect();
    Ok(SparkSettings {
        startup_sources,
        connections: ConnectionSettings::default(),
        providers: Default::default(),
        agents: Default::default(),
        project_root,
        data_dir,
        config_dir,
        runtime_dir,
        runs_dir,
        ui_dir,
        project_roots,
    })
}

pub fn validate_settings(settings: &SparkSettings) -> Result<()> {
    ensure_directory(&settings.config_dir, "config")?;
    ensure_directory(&settings.runtime_dir, "runtime")?;
    if let Some(runs_dir) = settings.runs_dir.as_deref() {
        ensure_directory(runs_dir, "runs")?;
    }
    if let Some(ui_dir) = settings.ui_dir.as_deref() {
        if !ui_dir.join("index.html").exists() {
            return Err(SparkCommonError::InvalidUiDirectory(ui_dir.to_path_buf()));
        }
    }
    Ok(())
}

/// Absolute entries of a `PATH`-style list, expanding `~` with `env`'s home.
pub fn parse_project_roots(value: Option<&str>, env: &impl Environment) -> Result<Vec<PathBuf>> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    if value.is_empty() {
        return Ok(Vec::new());
    }

    let roots = std::env::split_paths(value)
        .filter_map(|entry| {
            let text = entry.to_string_lossy().trim().to_string();
            if text.is_empty() {
                None
            } else {
                Some(PathBuf::from(text))
            }
        })
        .filter(|entry| expand_tilde_with_env(entry, env).is_absolute())
        .map(|entry| normalize_path_with_env(entry, env))
        .collect::<Result<Vec<_>>>()?;
    Ok(roots)
}

/// The one data directory rule for every Spark process: `$SPARK_HOME`, else
/// `~/.spark`, with `~` from `env`.
pub fn resolve_data_dir(env: &impl Environment) -> Result<PathBuf> {
    let value = env
        .get_var(ENV_HOME_DIR)
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "~/.spark".into());
    normalize_path_with_env(value, env)
}

fn coalesce_optional_path(
    cli_value: Option<&PathBuf>,
    env_value: Option<&str>,
    default_value: Option<&PathBuf>,
    env: &impl Environment,
) -> Result<Option<PathBuf>> {
    if let Some(value) = cli_value {
        return normalize_path_with_env(value, env).map(Some);
    }
    if let Some(value) = env_value.filter(|value| !value.is_empty()) {
        return normalize_path_with_env(value, env).map(Some);
    }
    default_value
        .map(|value| normalize_path_with_env(value, env))
        .transpose()
}

/// Non-secret resolved settings captured for an execution; profiles accompany this in their domain snapshots.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecutionConfiguration {
    #[serde(default)]
    pub runtime: RuntimeSettings,
    #[serde(default)]
    pub config_dir: PathBuf,
    pub providers: crate::provider_settings::ProviderConnections,
    pub agents: crate::agent_settings::SessionConfig,
    /// ACP registrations left out of `agents` because they cannot be used,
    /// by ID. Never captured.
    #[serde(skip)]
    pub misconfigured_acp_harnesses:
        std::collections::BTreeMap<String, crate::agent_settings::MisconfiguredHarness>,
}

impl ExecutionConfiguration {
    pub fn retain_startup_settings(&mut self, settings: &SparkSettings) {
        self.config_dir = settings.config_dir.clone();
        self.runtime = RuntimeSettings {
            runs_dir: settings.runs_dir.clone(),
            ui_dir: settings.ui_dir.clone(),
            project_roots: settings.project_roots.clone(),
        };
        self.agents
            .native
            .retain_startup_paths(&settings.agents.native);
    }
}

/// Provenance contains names only, never environment values.
pub fn setting_source(cli: bool, env: &impl Environment, variable: &str, stored: bool) -> String {
    if cli {
        "CLI override".into()
    } else if !variable.is_empty()
        && env
            .get_var(variable)
            .is_some_and(|value| !value.trim().is_empty())
    {
        format!("environment: {variable}")
    } else if stored {
        "stored".into()
    } else {
        "built-in default".into()
    }
}
