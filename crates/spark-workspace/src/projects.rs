use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use spark_common::paths::{expand_tilde, normalize_path, resolve_runtime_workspace_path};
use spark_common::project::{normalize_project_path, run_git};
use spark_common::settings::SparkSettings;
use spark_storage::{DeletedProjectRecord, ProjectRecord, ProjectRecordUpdate, ProjectRegistry};

use crate::conversations::{ConversationSummary, WorkspaceConversationService};
use crate::errors::{WorkspaceError, WorkspaceResult};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectRegistrationRequest {
    pub project_path: String,
    #[serde(default)]
    pub execution_profile_id: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectStateUpdate {
    pub expected_revision: Option<String>,
    pub project_path: String,
    pub last_accessed_at: Option<Option<String>>,
    pub is_favorite: Option<bool>,
    pub active_conversation_id: Option<Option<String>>,
    pub execution_profile_id: Option<Option<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectMetadata {
    pub name: String,
    pub directory: String,
    pub branch: Option<String>,
    pub commit: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowseEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowseResponse {
    pub current_path: String,
    pub parent_path: Option<String>,
    pub roots: Vec<String>,
    pub entries: Vec<BrowseEntry>,
}

#[derive(Debug, Clone)]
pub struct WorkspaceProjectService {
    settings: SparkSettings,
}

impl WorkspaceProjectService {
    pub fn new(settings: SparkSettings) -> Self {
        Self { settings }
    }

    pub fn settings(&self) -> &SparkSettings {
        &self.settings
    }

    pub fn list_projects(&self) -> WorkspaceResult<Vec<ProjectRecord>> {
        self.registry().list_project_records().map_err(Into::into)
    }

    /// Startup: registers the user's home folder as the default Home project.
    pub fn ensure_home_project(&self) -> WorkspaceResult<ProjectRecord> {
        let home = service_home_dir().map_err(WorkspaceError::Validation)?;
        // Project paths are stored as text, and a lossy home would register
        // another folder. The run owner chose this error over storing non-UTF-8
        // paths (Batch 2 review), which would change storage and API types.
        let home = home.to_str().ok_or_else(|| {
            WorkspaceError::Validation(format!(
                "The home folder {} is not valid UTF-8, so it can't be the Home project.",
                home.display()
            ))
        })?;
        let home = normalize_project_path_or_400(home)?;
        self.registry()
            .ensure_home_project(&home)
            .map_err(Into::into)
    }

    /// Registers a project under its lifecycle gate. A deletion of the same
    /// path still awaiting cleanup finishes first, so nothing new lands in its
    /// old directory, and a concurrent deletion runs wholly before or after.
    pub fn register_project(
        &self,
        store: &spark_storage::ConversationStore,
        request: ProjectRegistrationRequest,
    ) -> WorkspaceResult<ProjectRecord> {
        let _references =
            spark_storage::settings::lock_profile_references(&self.settings.config_dir)?;
        let project_path = rooted_project_path_or_400(&request.project_path)?;
        store.register_project(&project_path, || {
            let registry = self.registry();
            if request.execution_profile_id.is_some()
                && registry.read_project_record(&project_path)?.is_some()
            {
                return Err(WorkspaceError::Validation("Use the project settings update with expected_revision to change an existing execution profile.".into()));
            }
            let execution_profile_id = self
                .validate_project_execution_profile_id(request.execution_profile_id.as_deref())?;
            if !Path::new(&project_path).is_dir() {
                return Err(WorkspaceError::Validation(format!(
                    "Project directory not found: {project_path}"
                )));
            }
            registry
                .register_project_with_execution_profile(
                    &project_path,
                    execution_profile_id.as_deref(),
                )
                .map_err(Into::into)
        })
    }

    /// Updates a registered project's state under its lifecycle gate. An
    /// unregistered or deleted project is unknown: state updates never
    /// register one.
    pub fn update_project_state(
        &self,
        store: &spark_storage::ConversationStore,
        request: ProjectStateUpdate,
    ) -> WorkspaceResult<ProjectRecord> {
        let _references =
            spark_storage::settings::lock_profile_references(&self.settings.config_dir)?;
        let project_path = rooted_project_path_or_400(&request.project_path)?;
        let execution_profile_id = match request.execution_profile_id {
            Some(value) => Some(self.validate_project_execution_profile_id(value.as_deref())?),
            None => None,
        };
        if execution_profile_id.is_some() && request.expected_revision.is_none() {
            return Err(WorkspaceError::Validation(
                "expected_revision is required to change project execution settings.".into(),
            ));
        }
        if execution_profile_id.is_some()
            && self
                .registry()
                .read_project_record(&project_path)?
                .is_none()
        {
            return Err(WorkspaceError::NotFound(
                "Register the project before editing its defaults.".into(),
            ));
        }
        store.update_project(&project_path, || {
            if self
                .registry()
                .read_project_record(&project_path)?
                .is_none()
            {
                return Err(WorkspaceError::NotFound(
                    "Unknown project. Register it first.".into(),
                ));
            }
            self.registry()
                .update_project_record(
                    &project_path,
                    ProjectRecordUpdate {
                        expected_revision: request.expected_revision,
                        last_accessed_at: request.last_accessed_at,
                        is_favorite: request.is_favorite,
                        active_conversation_id: request.active_conversation_id,
                        execution_profile_id,
                        ..ProjectRecordUpdate::default()
                    },
                )
                .map_err(Into::into)
        })
    }

    /// Deletes a project through the app's conversation store: its running
    /// turns are interrupted, its private records are tombstoned with a
    /// durable cleanup marker, and its conversation files are removed only
    /// after that commit is checkpointed. Memory, work, run files and
    /// running pipelines are left alone. A failed cleanup keeps the marker
    /// and is reported; deleting again retries it.
    pub fn delete_project(
        &self,
        conversations: &WorkspaceConversationService,
        project_path: &str,
    ) -> WorkspaceResult<DeletedProjectRecord> {
        let project_path = rooted_project_path_or_400(project_path)?;
        let store = conversations.store();
        if let Some(pending) = store.pending_project_deletion(&project_path)? {
            store.finish_project_deletion(&project_path)?;
            return Ok(pending);
        }
        let deleted =
            self.registry()
                .deletable_project(&project_path)
                .map_err(|error| match error {
                    spark_storage::StorageError::InvalidRepositoryPath { reason, .. }
                        if reason == "Unknown project." =>
                    {
                        WorkspaceError::NotFound(reason)
                    }
                    other => other.into(),
                })?;
        store.delete_project(&deleted, &|conversation_id| {
            conversations.stop_execution(conversation_id, &project_path);
        })?;
        Ok(deleted)
    }

    /// One project's conversations, or every project's when `project_path` is
    /// `None`, from the app store's summary rows.
    pub fn list_project_conversations(
        &self,
        conversations: &WorkspaceConversationService,
        project_path: Option<&str>,
    ) -> WorkspaceResult<Vec<ConversationSummary>> {
        let Some(project_path) = project_path else {
            let mut summaries = Vec::new();
            for project in self.list_projects()? {
                summaries.extend(conversations.list_project_conversations(&project.project_path)?);
            }
            summaries.sort_by(|left, right| {
                right
                    .updated_at
                    .cmp(&left.updated_at)
                    .then_with(|| left.conversation_id.cmp(&right.conversation_id))
            });
            return Ok(summaries);
        };
        conversations.list_project_conversations(project_path)
    }

    pub fn project_metadata(&self, directory: &str) -> WorkspaceResult<ProjectMetadata> {
        let normalized_path = normalize_project_directory(directory)?;
        let runtime_path = resolve_runtime_workspace_path(normalized_path.to_string_lossy())
            .map_err(|error| WorkspaceError::Validation(error.to_string()))?;
        let runtime_path = PathBuf::from(runtime_path);
        Ok(ProjectMetadata {
            name: normalized_path
                .file_name()
                .and_then(|value| value.to_str())
                .filter(|value| !value.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| normalized_path.to_string_lossy().into_owned()),
            directory: normalized_path.to_string_lossy().into_owned(),
            branch: run_git(&runtime_path, &["rev-parse", "--abbrev-ref", "HEAD"])
                .ok()
                .filter(|text| !text.is_empty()),
            commit: run_git(&runtime_path, &["rev-parse", "HEAD"])
                .ok()
                .filter(|text| !text.is_empty()),
        })
    }

    pub fn browse_project_directories(
        &self,
        path: Option<&str>,
    ) -> WorkspaceResult<BrowseResponse> {
        let current_path = self.normalize_browse_path(path)?;
        if !current_path.exists() {
            return Err(WorkspaceError::NotFound(format!(
                "Browse path does not exist: {}",
                current_path.display()
            )));
        }
        if !current_path.is_dir() {
            return Err(WorkspaceError::Validation(format!(
                "Browse path is not a directory: {}",
                current_path.display()
            )));
        }

        let read_dir = fs::read_dir(&current_path).map_err(|source| {
            if source.kind() == std::io::ErrorKind::PermissionDenied {
                WorkspaceError::Forbidden(format!(
                    "Browse path is not accessible: {}",
                    current_path.display()
                ))
            } else {
                WorkspaceError::Internal(format!(
                    "Unable to read browse path {}: {source}",
                    current_path.display()
                ))
            }
        })?;
        let mut entries = Vec::new();
        for entry in read_dir {
            let entry = entry.map_err(|source| {
                WorkspaceError::Internal(format!(
                    "Unable to read browse path {}: {source}",
                    current_path.display()
                ))
            })?;
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let normalized = normalize_path(&path)
                .map_err(|error| WorkspaceError::Validation(error.to_string()))?;
            entries.push(BrowseEntry {
                name,
                path: normalized.to_string_lossy().into_owned(),
                is_dir: true,
            });
        }
        entries.sort_by(|left, right| {
            left.name
                .to_lowercase()
                .cmp(&right.name.to_lowercase())
                .then_with(|| left.name.cmp(&right.name))
        });
        let parent_path = current_path
            .parent()
            .filter(|parent| *parent != current_path)
            .map(|parent| parent.to_string_lossy().into_owned());
        Ok(BrowseResponse {
            current_path: current_path.to_string_lossy().into_owned(),
            parent_path,
            roots: self
                .settings
                .project_roots
                .iter()
                .map(|root| root.to_string_lossy().into_owned())
                .collect(),
            entries,
        })
    }

    /// The chooser's models, with ACP harnesses probed in the project, or in
    /// the Home project without one.
    pub fn chat_models(
        &self,
        project_path: Option<&str>,
        refresh: bool,
        finished: &crate::models::CheckFinished,
    ) -> WorkspaceResult<Value> {
        crate::models::chat_models(&self.settings, &work_area(project_path)?, refresh, finished)
    }

    /// Signs in to ACP harness `id` with one of the methods it offered, in
    /// the project or the Home project, as [`Self::chat_models`] checks it.
    pub fn acp_sign_in(
        &self,
        project_path: Option<&str>,
        id: &str,
        method_id: &str,
    ) -> WorkspaceResult<Value> {
        crate::models::acp_sign_in(&self.settings, &work_area(project_path)?, id, method_id)
    }

    fn registry(&self) -> ProjectRegistry {
        ProjectRegistry::new(self.settings.data_dir.clone())
    }

    fn normalize_browse_path(&self, requested_path: Option<&str>) -> WorkspaceResult<PathBuf> {
        let Some(requested_path) = requested_path else {
            if let Some(root) = self.settings.project_roots.first() {
                return Ok(root.clone());
            }
            return service_home_dir()
                .map_err(|message| WorkspaceError::Validation(message))
                .and_then(|path| {
                    normalize_path(path)
                        .map_err(|error| WorkspaceError::Validation(error.to_string()))
                });
        };
        let trimmed = requested_path.trim();
        if trimmed.is_empty() {
            return Err(WorkspaceError::Validation(
                "Browse path is required.".to_string(),
            ));
        }
        let expanded = expand_tilde(Path::new(trimmed));
        if !expanded.is_absolute() {
            return Err(WorkspaceError::Validation(
                "Browse path must be absolute.".to_string(),
            ));
        }
        let normalized = normalize_path(expanded)
            .map_err(|error| WorkspaceError::Validation(error.to_string()))?;
        if !normalized.is_absolute() {
            return Err(WorkspaceError::Validation(
                "Browse path must be absolute.".to_string(),
            ));
        }
        Ok(normalized)
    }

    pub(crate) fn validate_project_execution_profile_id(
        &self,
        execution_profile_id: Option<&str>,
    ) -> WorkspaceResult<Option<String>> {
        let normalized_profile_id = execution_profile_id.unwrap_or("").trim().to_string();
        if normalized_profile_id.is_empty() {
            return Ok(None);
        }
        let execution_placement = attractor_api::execution_placement_settings(&self.settings).body;
        if execution_placement
            .get("validation_errors")
            .and_then(Value::as_array)
            .map(|errors| !errors.is_empty())
            .unwrap_or(false)
        {
            return Err(WorkspaceError::Validation(
                "Execution profile settings are invalid; fix [execution_profiles] in spark.toml before selecting a project default."
                    .to_string(),
            ));
        }
        let Some(profiles) = execution_placement
            .get("profiles")
            .and_then(Value::as_array)
        else {
            return Err(WorkspaceError::Validation(
                "Execution profile settings did not return a profile list.".to_string(),
            ));
        };
        let profile = profiles.iter().find(|profile| {
            profile
                .get("id")
                .and_then(Value::as_str)
                .map(|id| id.trim() == normalized_profile_id)
                .unwrap_or(false)
        });
        let Some(profile) = profile else {
            return Err(WorkspaceError::Validation(format!(
                "Unknown execution profile: {normalized_profile_id}"
            )));
        };
        if profile.get("enabled").and_then(Value::as_bool) != Some(true) {
            return Err(WorkspaceError::Validation(format!(
                "Execution profile is disabled: {normalized_profile_id}"
            )));
        }
        Ok(Some(normalized_profile_id))
    }
}

pub(crate) fn normalize_project_path_or_400(project_path: &str) -> WorkspaceResult<String> {
    let path = normalize_project_path(project_path)
        .map_err(|error| WorkspaceError::Validation(error.to_string()))?
        .ok_or_else(|| WorkspaceError::Validation("Project path is required.".to_string()))?;
    // Project paths are stored as text, so a folder that is not UTF-8, as a
    // UTF-8 symlink can resolve to, is reported: a lossy spelling names another.
    path.into_os_string().into_string().map_err(|path| {
        WorkspaceError::Validation(format!(
            "The project folder {} is not valid UTF-8.",
            Path::new(&path).display()
        ))
    })
}

/// [`normalize_project_path_or_400`] for a path that changes a registration.
/// A path without a root would resolve against this server's working
/// directory, which no client controls or sees, so it is refused by this
/// server's own path rules rather than any client's.
fn rooted_project_path_or_400(project_path: &str) -> WorkspaceResult<String> {
    let trimmed = project_path.trim();
    if !trimmed.is_empty() && !expand_tilde(Path::new(trimmed)).has_root() {
        return Err(WorkspaceError::Validation(format!(
            "Project path must be absolute: {trimmed}"
        )));
    }
    normalize_project_path_or_400(project_path)
}

fn normalize_project_directory(directory: &str) -> WorkspaceResult<PathBuf> {
    let requested_path = directory.trim();
    if requested_path.is_empty() {
        return Err(WorkspaceError::Validation(
            "Project directory path is required.".to_string(),
        ));
    }
    let expanded = expand_tilde(Path::new(requested_path));
    if !expanded.is_absolute() {
        return Err(WorkspaceError::Validation(
            "Project directory path must be absolute.".to_string(),
        ));
    }
    normalize_path(expanded).map_err(|error| WorkspaceError::Validation(error.to_string()))
}

fn service_home_dir() -> std::result::Result<PathBuf, String> {
    spark_common::paths::user_home_dir()
        .ok_or_else(|| "HOME or USERPROFILE is not set.".to_string())
}

fn work_area(project_path: Option<&str>) -> WorkspaceResult<PathBuf> {
    match project_path {
        Some(project_path) => Ok(PathBuf::from(normalize_project_path_or_400(project_path)?)),
        None => service_home_dir().map_err(WorkspaceError::Validation),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    /// Runs in child processes: HOME is process-wide. Project paths are stored
    /// as text, so a home folder that is not UTF-8, itself or behind a UTF-8
    /// symlink, is reported by name. It is never reported as unset, and never
    /// registered or routed to under a lossy spelling that names another folder.
    #[test]
    fn a_non_utf8_home_is_kept_and_never_registered_lossily() {
        const EXPECTED_HOME: &str = "SPARK_NON_UTF8_HOME_PROJECT_TEST";
        let Some(expected) = std::env::var_os(EXPECTED_HOME) else {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().canonicalize().unwrap();
            let folder = root.join(OsStr::from_bytes(b"home-\xff"));
            // Some filesystems refuse the name; a symlink still resolves to it.
            let _ = std::fs::create_dir(&folder);
            let link = root.join("home-link");
            std::os::unix::fs::symlink(&folder, &link).unwrap();
            for home in [&folder, &link] {
                let output = std::process::Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "projects::tests::a_non_utf8_home_is_kept_and_never_registered_lossily",
                        "--nocapture",
                    ])
                    .env_clear()
                    .env(EXPECTED_HOME, &folder)
                    .env("HOME", home)
                    .env("SPARK_HOME", root.join("spark-home"))
                    .output()
                    .unwrap();
                let stdout = String::from_utf8_lossy(&output.stdout);
                assert!(
                    output.status.success() && stdout.contains("1 passed"),
                    "HOME={}\n{stdout}\n{}",
                    home.display(),
                    String::from_utf8_lossy(&output.stderr)
                );
            }
            return;
        };
        let home = service_home_dir().unwrap();
        assert_eq!(normalize_path(&home).unwrap(), PathBuf::from(&expected));
        assert_eq!(work_area(None).unwrap(), home);
        let data_dir = PathBuf::from(std::env::var_os("SPARK_HOME").unwrap());
        let settings = SparkSettings {
            startup_sources: Default::default(),
            connections: Default::default(),
            providers: Default::default(),
            agents: Default::default(),
            project_root: data_dir.join("source"),
            data_dir: data_dir.clone(),
            config_dir: data_dir.join("config"),
            runtime_dir: data_dir.join("runtime"),
            runs_dir: None,
            ui_dir: None,
            project_roots: Vec::new(),
        };
        let service = WorkspaceProjectService::new(settings.clone());
        assert_eq!(service.normalize_browse_path(None).unwrap(), expected);
        let error = service.ensure_home_project().unwrap_err().to_string();
        assert!(error.contains("not valid UTF-8"), "{error}");
        // A new chat with no project would go to the Home project.
        let store = spark_storage::ConversationStore::open(&data_dir).unwrap();
        let chats = WorkspaceConversationService::new(settings, store);
        let error = chats
            .bound_chat_project_path("new-chat", "")
            .unwrap_err()
            .to_string();
        assert!(error.contains("not valid UTF-8"), "{error}");
        assert!(service.list_projects().unwrap().is_empty());
    }
}
