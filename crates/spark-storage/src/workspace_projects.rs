use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use spark_common::project::{build_project_id, normalize_project_path};
use time::OffsetDateTime;

use crate::conversation::StateDatabase;
use crate::error::{Result, StorageError};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectPaths {
    pub project_id: String,
    pub project_path: String,
    pub display_name: String,
    pub root: PathBuf,
    pub conversations_dir: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectRecord {
    pub project_id: String,
    pub project_path: String,
    pub display_name: String,
    pub created_at: String,
    pub last_opened_at: String,
    pub last_accessed_at: Option<String>,
    pub is_favorite: bool,
    pub active_conversation_id: Option<String>,
    /// The Home project, rooted at the user's home folder; it can't be removed.
    #[serde(default)]
    pub is_default: bool,
    /// Derived on read: whether the project's folder is still a directory.
    #[serde(default)]
    pub folder_exists: bool,
}

pub const HOME_PROJECT_NAME: &str = "Home";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeletedProjectRecord {
    pub project_id: String,
    pub project_path: String,
    pub display_name: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectRecordUpdate {
    pub display_name: Option<String>,
    pub last_accessed_at: Option<Option<String>>,
    pub is_favorite: Option<bool>,
    pub active_conversation_id: Option<Option<String>>,
}

const READ_PROJECT_SQL: &str = "SELECT project_id, project_path, display_name, created_at, \
    last_opened_at, last_accessed_at, is_favorite, active_conversation_id, is_default \
    FROM projects WHERE project_id = ?1";
const LIST_PROJECTS_SQL: &str = "SELECT project_id, project_path, display_name, created_at, \
    last_opened_at, last_accessed_at, is_favorite, active_conversation_id, is_default \
    FROM projects ORDER BY project_id";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectRegistry {
    home_dir: PathBuf,
}

impl ProjectRegistry {
    pub fn new(home_dir: impl Into<PathBuf>) -> Self {
        Self {
            home_dir: home_dir.into(),
        }
    }

    pub fn home_dir(&self) -> &Path {
        &self.home_dir
    }

    fn database(&self) -> Result<Arc<StateDatabase>> {
        StateDatabase::open_shared(&self.home_dir)
    }

    /// Run `work` in one immediate transaction on the shared writer connection.
    fn write<T>(&self, work: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        self.database()?.write_connection(|connection| {
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let value = work(&tx)?;
            tx.commit()?;
            Ok(value)
        })
    }

    pub fn ensure_project_paths(&self, project_path: &str) -> Result<ProjectPaths> {
        self.ensure_project_paths_with_created(project_path)
            .map(|(paths, _)| paths)
    }

    /// `ensure_project_paths`, also reporting whether a brand-new row was
    /// inserted into `projects`.
    pub(crate) fn ensure_project_paths_with_created(
        &self,
        project_path: &str,
    ) -> Result<(ProjectPaths, bool)> {
        self.database()?
            .write_connection(|connection| self.ensure_project_paths_in(connection, project_path))
    }

    /// `ensure_project_paths` on `connection`, which a caller already inside
    /// a write transaction on the state database passes. Returns whether a
    /// brand-new row was inserted into `projects`.
    pub(crate) fn ensure_project_paths_in(
        &self,
        connection: &Connection,
        project_path: &str,
    ) -> Result<(ProjectPaths, bool)> {
        let project_paths = self.project_paths(project_path)?;
        for directory in [&project_paths.root, &project_paths.conversations_dir] {
            fs::create_dir_all(directory).map_err(|source| {
                StorageError::io("create project directory", directory, source)
            })?;
        }
        let now = iso_now();
        let inserted = connection.execute(
            "INSERT INTO projects (project_id, project_path, display_name, created_at, \
             last_opened_at) VALUES (?1, ?2, ?3, ?4, ?4) ON CONFLICT DO NOTHING",
            params![
                project_paths.project_id,
                project_paths.project_path,
                project_paths.display_name,
                now
            ],
        )?;
        Ok((project_paths, inserted > 0))
    }

    pub fn register_project(&self, project_path: &str) -> Result<ProjectRecord> {
        let project_paths = self.project_paths(project_path)?;
        self.write(|connection| {
            self.ensure_project_paths_in(connection, project_path)?;
            connection.execute(
                "UPDATE projects SET last_opened_at = ?2 WHERE project_id = ?1",
                params![project_paths.project_id, iso_now()],
            )?;
            read_record(connection, &project_paths.project_id)?
                .ok_or_else(|| invalid_project_path(project_path, "Unable to register project."))
        })
    }

    pub fn read_project_record(&self, project_path: &str) -> Result<Option<ProjectRecord>> {
        let project_paths = self.project_paths(project_path)?;
        self.read_project_record_by_id(&project_paths.project_id)
    }

    pub fn read_project_record_by_id(&self, project_id: &str) -> Result<Option<ProjectRecord>> {
        self.database()?
            .read_connection(|connection| read_record(connection, project_id))
    }

    pub fn list_project_records(&self) -> Result<Vec<ProjectRecord>> {
        self.database()?.read_connection(|connection| {
            let mut statement = connection.prepare_cached(LIST_PROJECTS_SQL)?;
            let records = statement
                .query_map([], project_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(records)
        })
    }

    pub fn update_project_record(
        &self,
        project_path: &str,
        update: ProjectRecordUpdate,
    ) -> Result<ProjectRecord> {
        let project_paths = self.project_paths(project_path)?;
        let id = project_paths.project_id.clone();
        self.write(|connection| {
            self.ensure_project_paths_in(connection, project_path)?;
            let mut changes: Vec<(&str, Option<String>)> = Vec::new();
            if let Some(name) = update.display_name.and_then(normalize_optional_string) {
                changes.push(("display_name", Some(name)));
            }
            if let Some(value) = update.last_accessed_at {
                changes.push((
                    "last_accessed_at",
                    value.and_then(normalize_optional_string),
                ));
            }
            if let Some(value) = update.active_conversation_id {
                changes.push((
                    "active_conversation_id",
                    value.and_then(normalize_optional_string),
                ));
            }
            for (column, value) in changes {
                connection.execute(
                    &format!("UPDATE projects SET {column} = ?2 WHERE project_id = ?1"),
                    params![id, value],
                )?;
            }
            if let Some(favorite) = update.is_favorite {
                connection.execute(
                    "UPDATE projects SET is_favorite = ?2 WHERE project_id = ?1",
                    params![id, favorite],
                )?;
            }
            read_record(connection, &id)?
                .ok_or_else(|| invalid_project_path(project_path, "Unable to register project."))
        })
    }

    /// Registers `home_path` as the Home project, named "Home" and marked as
    /// the default, keeping any settings it already has.
    pub fn ensure_home_project(&self, home_path: &str) -> Result<ProjectRecord> {
        let id = self.project_paths(home_path)?.project_id;
        self.write(|connection| {
            self.ensure_project_paths_in(connection, home_path)?;
            connection.execute(
                "UPDATE projects SET is_default = 1, display_name = ?2 WHERE project_id = ?1",
                params![id, HOME_PROJECT_NAME],
            )?;
            read_record(connection, &id)?
                .ok_or_else(|| invalid_project_path(home_path, "Unable to register project."))
        })
    }

    /// The registered, non-Home project at `project_path`, validated for
    /// deletion. Its rows and directory go in a separate step that only the
    /// conversation store runs: rows with the tombstones, the directory once
    /// they are checkpointed ([`crate::ConversationStore::delete_project`]).
    pub fn deletable_project(&self, project_path: &str) -> Result<DeletedProjectRecord> {
        let normalized = normalize_project_path_for_storage(project_path)?
            .ok_or_else(|| invalid_project_path(project_path, "Project path is required."))?;
        let project_id = project_id_for_path(&normalized)?;
        let Some(record) = self
            .read_project_record_by_id(&project_id)?
            .filter(|record| record.project_path == normalized)
        else {
            return Err(invalid_project_path(project_path, "Unknown project."));
        };
        if record.is_default {
            return Err(invalid_project_path(
                project_path,
                "The Home project can't be removed.",
            ));
        }
        Ok(DeletedProjectRecord {
            project_id: record.project_id,
            project_path: record.project_path,
            display_name: record.display_name,
        })
    }

    pub fn project_paths(&self, project_path: &str) -> Result<ProjectPaths> {
        let normalized = normalize_project_path_for_storage(project_path)?
            .ok_or_else(|| invalid_project_path(project_path, "Project path is required."))?;
        let project_id = project_id_for_path(&normalized)?;
        let display_name = display_name_for_path(&normalized);
        Ok(self.paths_for(project_id, normalized, display_name))
    }

    fn paths_for(
        &self,
        project_id: String,
        project_path: String,
        display_name: String,
    ) -> ProjectPaths {
        let root = spark_common::project::project_storage_dir(&self.home_dir, &project_id);
        ProjectPaths {
            project_id,
            project_path,
            display_name,
            conversations_dir: root.join("conversations"),
            root,
        }
    }
}

fn read_record(connection: &Connection, project_id: &str) -> Result<Option<ProjectRecord>> {
    let mut statement = connection.prepare_cached(READ_PROJECT_SQL)?;
    Ok(statement.query_row([project_id], project_row).optional()?)
}

fn project_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ProjectRecord> {
    let project_path: String = row.get(1)?;
    Ok(ProjectRecord {
        project_id: row.get(0)?,
        folder_exists: Path::new(&project_path).is_dir(),
        project_path,
        display_name: row.get(2)?,
        created_at: row.get(3)?,
        last_opened_at: row.get(4)?,
        last_accessed_at: row.get(5)?,
        is_favorite: row.get(6)?,
        active_conversation_id: row.get(7)?,
        is_default: row.get(8)?,
    })
}

/// Fails unless `project_id` is registered. Called inside the write
/// transaction that creates a project's private rows, so a write racing the
/// project's removal either precedes the removal (which deletes it) or fails.
pub(crate) fn require_registered(connection: &Connection, project_id: &str) -> Result<()> {
    let mut statement =
        connection.prepare_cached("SELECT EXISTS(SELECT 1 FROM projects WHERE project_id = ?1)")?;
    let registered: bool = statement.query_row([project_id], |row| row.get(0))?;
    if registered {
        Ok(())
    } else {
        Err(StorageError::ProjectNotRegistered {
            project_id: project_id.to_string(),
        })
    }
}

fn normalize_optional_string(value: String) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn normalize_project_path_for_storage(value: &str) -> Result<Option<String>> {
    normalize_project_path(value)
        .map(|value| value.map(|path| path.to_string_lossy().into_owned()))
        .map_err(|error| invalid_project_path(value, error.to_string()))
}

fn project_id_for_path(value: &str) -> Result<String> {
    build_project_id(value).map_err(|error| invalid_project_path(value, error.to_string()))
}

fn display_name_for_path(value: &str) -> String {
    Path::new(value)
        .file_name()
        .and_then(|value| value.to_str())
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| value.to_string())
}

fn invalid_project_path(path: impl AsRef<str>, reason: impl Into<String>) -> StorageError {
    StorageError::InvalidRepositoryPath {
        path: PathBuf::from(path.as_ref()),
        reason: reason.into(),
    }
}

fn iso_now() -> String {
    let now = OffsetDateTime::now_utc();
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:09}Z",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second(),
        now.nanosecond()
    )
}
