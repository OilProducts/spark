use std::fs::{self, File, OpenOptions};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use fs2::FileExt;
use serde::de::DeserializeOwned;
use sha1::{Digest, Sha1};

use crate::{write_atomic, Result, StorageError};

#[derive(Debug, Clone)]
pub struct SettingsDocument {
    pub values: toml::Table,
    pub revision: String,
}

impl SettingsDocument {
    /// Decode without reflecting authored values (which may contain secrets) in errors.
    pub fn section<T: DeserializeOwned>(&self, path: &Path, section: &str) -> Result<Option<T>> {
        self.values
            .get(section)
            .cloned()
            .map(|value| {
                value.try_into().map_err(|error: toml::de::Error| {
                    invalid(
                        path,
                        format!(
                            "Invalid {section} section: {}",
                            field_error(&error.to_string())
                        ),
                    )
                })
            })
            .transpose()
    }
}

/// Re-read on each operation, including changes made outside the application.
pub fn read_settings_document(path: &Path) -> Result<SettingsDocument> {
    let bytes = read_bytes(path)?;
    decode(path, bytes.as_deref())
}

/// The validator checks the complete candidate document before any replacement.
/// All cooperating writers must use this boundary and its stable sidecar lock.
pub fn update_settings_section(
    path: &Path,
    expected_revision: &str,
    section: &str,
    value: Option<toml::Value>,
    validate: impl FnOnce(&toml::Table) -> Result<()>,
) -> Result<SettingsDocument> {
    update_settings_sections(path, expected_revision, [(section, value)], validate)
}

/// Patch related sections of one dedicated document under one revision and lock.
pub fn update_settings_sections<'a>(
    path: &Path,
    expected_revision: &str,
    sections: impl IntoIterator<Item = (&'a str, Option<toml::Value>)>,
    validate: impl FnOnce(&toml::Table) -> Result<()>,
) -> Result<SettingsDocument> {
    let _lock = lock_document(path)?;
    let mut document = read_settings_document(path)?;
    if document.revision != expected_revision {
        return Err(StorageError::SettingsConflict { path: path.into() });
    }
    for (section, value) in sections {
        if section.is_empty() || section == "schema_version" {
            return Err(invalid(
                path,
                "A settings section is required; schema_version is not editable.",
            ));
        }
        match value {
            Some(value) => {
                document.values.insert(section.into(), value);
            }
            None => {
                document.values.remove(section);
            }
        }
    }
    validate(&document.values)?;
    persist(path, &document.values)
}

fn persist(path: &Path, values: &toml::Table) -> Result<SettingsDocument> {
    let text = toml::to_string_pretty(values)
        .map_err(|_| invalid(path, "Settings could not be serialized as TOML."))?;
    write_atomic(path, &text)?;
    decode(path, Some(text.as_bytes()))
}

fn read_bytes(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(StorageError::io("read settings", path, error)),
    }
}

fn decode(path: &Path, bytes: Option<&[u8]>) -> Result<SettingsDocument> {
    let Some(bytes) = bytes else {
        return Ok(SettingsDocument {
            values: toml::Table::new(),
            revision: "absent".into(),
        });
    };
    let text = std::str::from_utf8(bytes).map_err(|_| invalid(path, "Expected UTF-8 TOML."))?;
    let values = toml::from_str(text).map_err(|error: toml::de::Error| {
        let position = error
            .span()
            .map(|span| format!(" near byte {}", span.start))
            .unwrap_or_default();
        invalid(
            path,
            format!("Malformed TOML{position}; check the document syntax."),
        )
    })?;
    if path.file_name().is_some_and(|name| name == "spark.toml") {
        validate_core_version(path, &values)?;
    }
    Ok(SettingsDocument {
        values,
        revision: format!("{:x}", Sha1::digest(bytes)),
    })
}

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut value = path.as_os_str().to_os_string();
    value.push(suffix);
    value.into()
}

/// Serialize profile deletion with reference validation and persistence. Acquire
/// this before any document lock, and retain it until the reference is durable.
/// ponytail: one workspace lock is sufficient for infrequent configuration edits.
pub fn lock_profile_references(config_dir: &Path) -> Result<File> {
    lock_document(&config_dir.join("profile-references"))
}

/// Check authored profile references while holding `lock_profile_references`.
/// Domain validators remain responsible for model compatibility and policies.
pub fn validate_profile_references(config_dir: &Path, value: &serde_json::Value) -> Result<()> {
    let path = config_dir.join("spark.toml");
    validate_profile_references_in(&path, &read_settings_document(&path)?.values, value)
}

fn validate_profile_references_in(
    path: &Path,
    document: &toml::Table,
    value: &serde_json::Value,
) -> Result<()> {
    match value {
        serde_json::Value::Object(fields) => {
            for (key, value) in fields {
                let section = match key.as_str() {
                    "llm_profile" | "_attractor.runtime.launch_profile" => Some("llm_profiles"),
                    "execution_profile_id" => Some("execution_profiles"),
                    _ => None,
                };
                if let (Some(section), Some(id)) = (section, value.as_str()) {
                    let id = id.trim();
                    if id.is_empty()
                        || (section == "execution_profiles"
                            && !execution_profiles_configured(document)
                            && id == "native")
                    {
                        continue;
                    }
                    if !document
                        .get(section)
                        .and_then(toml::Value::as_table)
                        .is_some_and(|profiles| profiles.keys().any(|key| key.trim() == id))
                    {
                        return Err(invalid(
                            path,
                            format!(
                                "Unknown profile reference in {key}; select an existing profile."
                            ),
                        ));
                    }
                } else {
                    validate_profile_references_in(path, document, value)?;
                }
            }
        }
        serde_json::Value::Array(values) => {
            for value in values {
                validate_profile_references_in(path, document, value)?;
            }
        }
        _ => (),
    }
    Ok(())
}

/// Whether the installation document declares execution profiles; without
/// them only the synthesized `native` profile exists.
pub fn execution_profiles_configured(document: &toml::Table) -> bool {
    document.contains_key("execution_profiles") || document.contains_key("execution_defaults")
}

pub(crate) fn lock_document(path: &Path) -> Result<File> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)
            .map_err(|error| StorageError::io("create settings directory", parent, error))?;
    }
    let lock_path = sidecar(path, ".lock");
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|error| StorageError::io("open settings lock", &lock_path, error))?;
    file.lock_exclusive()
        .map_err(|error| StorageError::io("lock settings", &lock_path, error))?;
    Ok(file)
}

fn invalid(path: &Path, reason: impl Into<String>) -> StorageError {
    StorageError::SettingsValidation {
        path: path.into(),
        reason: reason.into(),
    }
}

pub fn client_settings_path(config_dir: &Path, client_id: &str) -> Result<PathBuf> {
    spark_common::settings::validate_client_id(client_id)
        .map_err(|error| invalid(config_dir, error.to_string()))?;
    Ok(config_dir.join("clients").join(format!("{client_id}.toml")))
}

/// Platform bootstrap identity is independent of the server's ephemeral address.
pub fn load_or_create_client_identity(path: &Path) -> Result<String> {
    let _lock = lock_document(path)?;
    if let Some(bytes) = read_bytes(path)? {
        let id = std::str::from_utf8(&bytes)
            .map_err(|_| invalid(path, "Invalid client identity; expected UTF-8."))?;
        spark_common::settings::validate_client_id(id)
            .map_err(|error| invalid(path, error.to_string()))?;
        return Ok(id.to_owned());
    }
    let id = format!("desktop-{:032x}", rand::random::<u128>());
    write_atomic(path, &id)?;
    Ok(id)
}

/// Every bootstrap reads core settings through this boundary before loading
/// persisted runtime choices. A fresh install creates the current document.
pub fn load_core_settings(core: &Path) -> Result<SettingsDocument> {
    let legacy = core.with_file_name("ui-defaults.json");
    if legacy.exists() {
        return Err(invalid(&legacy, "The legacy defaults import was removed; delete this file or move its values into spark.toml."));
    }
    let _lock = lock_document(core)?;
    let document = read_settings_document(core)?;
    if document.revision == "absent" {
        return persist(
            core,
            &toml::Table::from_iter([("schema_version".to_owned(), 1.into())]),
        );
    }
    validate_core_sections(core, &document.values)?;
    Ok(document)
}

pub fn validate_core_sections(path: &Path, values: &toml::Table) -> Result<()> {
    validate_execution_sections(path, values)?;
    let document = SettingsDocument {
        values: values.clone(),
        revision: String::new(),
    };
    document
        .section::<spark_common::settings::ConnectionSettings>(path, "connections")?
        .unwrap_or_default()
        .validate()
        .map_err(|error| invalid(path, error.to_string()))?;
    // Model defaults are validated where they are selected, so a project
    // override still runs when the workspace default is broken.
    if let Some(models) =
        document.section::<spark_common::settings::ModelSettings>(path, "models")?
    {
        models
            .validate()
            .map_err(|error| invalid(path, error.to_string()))?;
    }
    if let Some(utility) =
        document.section::<spark_common::settings::ModelSettings>(path, "utility_models")?
    {
        utility
            .validate()
            .map_err(|error| invalid(path, error.to_string()))?;
    }
    validate_desktop_section(path, values)
}

/// The sections `execution_configuration` reads: providers, agents and runtime.
fn validate_execution_sections(path: &Path, values: &toml::Table) -> Result<()> {
    validate_core_version(path, values)?;
    let document = SettingsDocument {
        values: values.clone(),
        revision: String::new(),
    };
    document
        .section::<spark_common::provider_settings::ProviderConnections>(path, "providers")?
        .unwrap_or_default()
        .validate()
        .map_err(|error| invalid(path, error.to_string()))?;
    agents_section(path, &document)?
        .0
        .validate()
        .map_err(|error| invalid(path, error.to_string()))?;
    let runtime: spark_common::settings::RuntimeSettings =
        document.section(path, "runtime")?.unwrap_or_default();
    runtime
        .validate()
        .map_err(|error| invalid(path, error.to_string()))
}

/// ACP registrations that cannot be used, by ID.
pub type MisconfiguredHarnesses =
    std::collections::BTreeMap<String, spark_common::agent_settings::MisconfiguredHarness>;

/// The agents section with each ACP registration read and checked on its
/// own: one that cannot be read or is invalid is left out and reported, so it
/// stops neither the native harnesses nor the other registrations.
pub fn agents_section(
    path: &Path,
    document: &SettingsDocument,
) -> Result<(
    spark_common::agent_settings::SessionConfig,
    MisconfiguredHarnesses,
)> {
    use spark_common::agent_settings::{validate_harness_id, AcpHarness, MisconfiguredHarness};
    let mut values = document.clone();
    let registrations = values
        .values
        .get_mut("agents")
        .and_then(toml::Value::as_table_mut)
        .and_then(|agents| agents.remove("acp_harnesses"));
    let mut agents: spark_common::agent_settings::SessionConfig =
        values.section(path, "agents")?.unwrap_or_default();
    let mut misconfigured = MisconfiguredHarnesses::new();
    let Some(registrations) = registrations else {
        return Ok((agents, misconfigured));
    };
    let toml::Value::Table(registrations) = registrations else {
        return Err(invalid(
            path,
            "agents.acp_harnesses must be a table of registrations by ID.",
        ));
    };
    for (id, registration) in registrations {
        let name = registration
            .get("name")
            .and_then(toml::Value::as_str)
            .filter(|name| !name.trim().is_empty())
            .unwrap_or(&id)
            .to_string();
        let harness = validate_harness_id(&id).and_then(|()| {
            let harness: AcpHarness = registration
                .try_into()
                .map_err(|error: toml::de::Error| field_error(&error.to_string()))?;
            harness.validate().map(|()| harness)
        });
        match harness {
            Ok(harness) => {
                agents.acp_harnesses.insert(id, harness);
            }
            Err(error) => {
                misconfigured.insert(id, MisconfiguredHarness { name, error });
            }
        }
    }
    Ok((agents, misconfigured))
}

/// Why settings could not be read, from the deserializer's `message`,
/// naming the field but never its value, which may be a secret.
fn field_error(message: &str) -> String {
    let mut lines = message.lines();
    let first = lines.next().unwrap_or_default();
    let field = lines
        .find_map(|line| line.strip_prefix("in `")?.strip_suffix('`'))
        .map_or("A field".to_string(), |field| format!("`{field}`"));
    if ["unknown field", "missing field", "unknown variant"]
        .iter()
        .any(|prefix| first.starts_with(prefix))
    {
        return format!("{first}.");
    }
    match first.strip_prefix("invalid type: ") {
        Some(rest) => {
            let found = rest.split(['"', '`']).next().unwrap_or_default().trim();
            let expected = rest
                .rsplit_once(", expected ")
                .map_or("", |(_, expected)| expected);
            format!("{field} has the wrong type: expected {expected}, found {found}.")
        }
        None => format!("{field} has an invalid value."),
    }
}

pub fn validate_desktop_section(path: &Path, values: &toml::Table) -> Result<()> {
    SettingsDocument {
        values: values.clone(),
        revision: String::new(),
    }
    .section::<spark_common::settings::DesktopSettings>(path, "desktop")?;
    Ok(())
}

pub fn update_desktop_settings(
    path: &Path,
    expected_revision: &str,
    value: &spark_common::settings::DesktopSettings,
) -> Result<SettingsDocument> {
    update_settings_section(
        path,
        expected_revision,
        "desktop",
        Some(toml::Value::try_from(value).map_err(|_| invalid(path, "Invalid Desktop settings."))?),
        |values| validate_core_sections(path, values),
    )
}

/// Validate the core version at every entry point, including non-Desktop reads/writes.
pub fn validate_core_version(path: &Path, values: &toml::Table) -> Result<()> {
    match values.get("schema_version") {
        None | Some(toml::Value::Integer(1)) => Ok(()),
        Some(found) => Err(invalid(
            path,
            format!(
                "Unsupported settings schema_version {found}; expected 1. Use a compatible Spark binary."
            ),
        )),
    }
}

/// Resolve authored defaults at launch time, including edits made since startup.
/// Returns `None` when neither workspace nor project model settings are stored.
/// On error, returns the level whose settings failed alongside the error.
/// Domain callers validate provider/profile compatibility before starting work.
pub fn read_project_model_defaults(
    settings: &spark_common::settings::SparkSettings,
    project_path: &str,
) -> std::result::Result<
    Option<(
        spark_common::settings::ModelSettings,
        spark_common::settings::ModelSettingsSource,
    )>,
    (
        spark_common::settings::ModelSettingsSource,
        crate::StorageError,
    ),
> {
    let project = crate::ProjectRegistry::new(&settings.data_dir)
        .project_settings(project_path)
        .map_err(|error| (spark_common::settings::ModelSettingsSource::Project, error))?;
    stored_project_model_defaults(settings, &project)
}

/// `read_project_model_defaults` for an already-read project row, so a view
/// resolves the same row it shows. Reads `spark.toml` only without a project override.
pub fn stored_project_model_defaults(
    settings: &spark_common::settings::SparkSettings,
    project: &crate::ProjectSettings,
) -> std::result::Result<
    Option<(
        spark_common::settings::ModelSettings,
        spark_common::settings::ModelSettingsSource,
    )>,
    (
        spark_common::settings::ModelSettingsSource,
        crate::StorageError,
    ),
> {
    select_model_defaults(settings, project, |path| {
        read_settings_document(path)?.section(path, "models")
    })
}

/// `read_project_model_defaults` over an already-read installation document
/// and project row, for callers resolving one configuration snapshot.
pub fn project_model_defaults(
    settings: &spark_common::settings::SparkSettings,
    core: &SettingsDocument,
    project: &crate::ProjectSettings,
) -> std::result::Result<
    Option<(
        spark_common::settings::ModelSettings,
        spark_common::settings::ModelSettingsSource,
    )>,
    (
        spark_common::settings::ModelSettingsSource,
        crate::StorageError,
    ),
> {
    select_model_defaults(settings, project, |path| core.section(path, "models"))
}

/// A project override wins outright; `workspace` reads the `[models]`
/// section only when there is none.
fn select_model_defaults(
    settings: &spark_common::settings::SparkSettings,
    project: &crate::ProjectSettings,
    workspace: impl FnOnce(&Path) -> Result<Option<spark_common::settings::ModelSettings>>,
) -> std::result::Result<
    Option<(
        spark_common::settings::ModelSettings,
        spark_common::settings::ModelSettingsSource,
    )>,
    (
        spark_common::settings::ModelSettingsSource,
        crate::StorageError,
    ),
> {
    use spark_common::settings::{ModelSettings, ModelSettingsSource};
    let selected = if let Some(value) = project.model_settings.clone() {
        let database = settings
            .data_dir
            .join(crate::conversation::STATE_DATABASE_FILE_NAME);
        let project: ModelSettings = serde_json::from_value(value).map_err(|_| {
            (
                ModelSettingsSource::Project,
                invalid(
                    &database,
                    "Invalid project model_settings; check field names and types.",
                ),
            )
        })?;
        (project, ModelSettingsSource::Project, database)
    } else {
        let path = settings.config_dir.join("spark.toml");
        match workspace(&path).map_err(|error| (ModelSettingsSource::Workspace, error))? {
            Some(workspace) => (workspace, ModelSettingsSource::Workspace, path),
            None => return Ok(None),
        }
    };
    let (group, source, path) = selected;
    group.validate().map_err(|_| {
        (
            source,
            invalid(
                &path,
                "Invalid model defaults; select exactly one provider or profile and nonempty optional fields.",
            ),
        )
    })?;
    Ok(Some((group, source)))
}

pub use spark_common::settings::ExecutionConfiguration;

pub fn read_execution_configuration(
    config_dir: &Path,
    env: &impl spark_common::paths::Environment,
) -> Result<ExecutionConfiguration> {
    let document = read_settings_document(&config_dir.join("spark.toml"))?;
    execution_configuration(config_dir, &document, env)
}

/// `read_execution_configuration` over an already-read installation document.
pub fn execution_configuration(
    config_dir: &Path,
    document: &SettingsDocument,
    env: &impl spark_common::paths::Environment,
) -> Result<ExecutionConfiguration> {
    let path = config_dir.join("spark.toml");
    validate_execution_sections(&path, &document.values)?;
    let providers: spark_common::provider_settings::ProviderConnections =
        document.section(&path, "providers")?.unwrap_or_default();
    let (mut agents, misconfigured_acp_harnesses) = agents_section(&path, document)?;
    agents.native = agents
        .native
        .resolve(env)
        .map_err(|error| invalid(&path, error.to_string()))?;
    let stored_runtime = document.section(&path, "runtime")?.unwrap_or_default();
    let runtime = spark_common::settings::resolve_settings_with_persisted(
        &spark_common::settings::SettingsOverrides {
            data_dir: config_dir.parent().map(Path::to_path_buf),
            ..Default::default()
        },
        env,
        &stored_runtime,
    )
    .map_err(|error| invalid(&path, error.to_string()))?;
    Ok(ExecutionConfiguration {
        config_dir: config_dir.to_path_buf(),
        runtime: spark_common::settings::RuntimeSettings {
            runs_dir: runtime.runs_dir,
            ui_dir: runtime.ui_dir,
            project_roots: runtime.project_roots,
        },
        providers: providers
            .resolve(env)
            .map_err(|error| invalid(&path, error.to_string()))?,
        agents,
        misconfigured_acp_harnesses,
    })
}

/// Target for a new CLI using this configuration home (an explicit CLI flag wins before this).
pub fn resolve_client_api_base_url(
    config_dir: &Path,
    env: &impl spark_common::paths::Environment,
) -> Result<(String, &'static str)> {
    if let Some(value) = env
        .get_var("SPARK_API_BASE_URL")
        .filter(|value| !value.trim().is_empty())
    {
        return Ok((value.trim().to_owned(), "environment: SPARK_API_BASE_URL"));
    }
    let path = config_dir.join("spark.toml");
    let connections: spark_common::settings::ConnectionSettings = read_settings_document(&path)?
        .section(&path, "connections")?
        .unwrap_or_default();
    connections
        .validate()
        .map_err(|error| invalid(&path, error.to_string()))?;
    Ok(match connections.client_api_base_url {
        Some(value) => (value, "stored"),
        None => (
            spark_common::source_checkout::DEFAULT_API_BASE_URL.into(),
            "built-in default",
        ),
    })
}
