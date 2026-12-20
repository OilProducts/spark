use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha1::{Digest, Sha1};
use spark_common::project::definitions_dir;
use spark_common::segments::non_empty_string;
use spark_common::settings::SparkSettings;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;
use toml::Value as TomlValue;

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

use crate::conversation::{StateDatabase, STATE_DATABASE_FILE_NAME};
use crate::error::{Result, StorageError};
use crate::ProjectRegistry;

const SOURCE_SCHEDULE: &str = "schedule";
const SOURCE_POLL: &str = "poll";
const SOURCE_WEBHOOK: &str = "webhook";
const SOURCE_BOARD_REPLY: &str = "board_reply";
const SOURCE_FLOW_EVENT: &str = "flow_event";
const POLL_HEADERS: &str = "headers";
const ACTION_MODE_STATIC: &str = "static";
const WEEKDAY_ORDER: &[&str] = &["mon", "tue", "wed", "thu", "fri", "sat", "sun"];
const RETIRED_SOURCE: &str =
    "Flow events have been retired. Delete this trigger and create a schedule, poll or webhook instead.";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TriggerAction {
    #[serde(default = "default_trigger_action_mode")]
    pub mode: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub flow_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Read-only target from a legacy role definition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    pub static_context: Map<String, Value>,
}

impl TriggerAction {
    /// Old definitions are readable, but their targets never become chat bindings.
    pub fn retired_error(&self) -> Option<&'static str> {
        matches!(self.mode.as_str(), ACTION_MODE_STATIC | "role" | "mission").then_some(
            "This trigger target has been retired. Choose a conversation before activating this trigger.",
        )
    }

    /// The effective action payload for both authorization and update validation.
    pub fn merged_payload(&self, patch: Option<&Map<String, Value>>) -> Map<String, Value> {
        let Value::Object(mut fields) = serde_json::json!(self) else {
            unreachable!("TriggerAction serializes as an object")
        };
        if let Some(patch) = patch {
            fields.extend(patch.clone());
        }
        fields
    }
}

fn default_trigger_action_mode() -> String {
    ACTION_MODE_STATIC.to_string()
}

/// A trigger's definition, read from `<org>/triggers/<id>.toml` in the org
/// repo of the project it belongs to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TriggerDefinition {
    #[serde(skip)]
    pub revision: String,
    /// The project whose org holds the definition; derived, never stored.
    #[serde(skip)]
    pub project_path: String,
    pub id: String,
    pub name: String,
    pub protected: bool,
    pub source_type: String,
    pub action: TriggerAction,
    pub source: Map<String, Value>,
    pub created_at: String,
    pub updated_at: String,
}

impl TriggerDefinition {
    pub fn retired_error(&self) -> Option<&'static str> {
        let reason = if self.source_type == SOURCE_FLOW_EVENT {
            RETIRED_SOURCE
        } else {
            self.action.retired_error()?
        };
        Some(if self.protected {
            "This protected trigger has been retired. Update or remove its project definition."
        } else {
            reason
        })
    }
}

/// A trigger's private activation state, in the state database. A missing
/// row means inactive; only an explicit activation arms a trigger, for the
/// definition content its `fingerprint` names.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TriggerState {
    #[serde(default)]
    pub enabled: bool,
    /// [`definition_fingerprint`] of the definition the activation validated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
    /// Read-only binding from a legacy mission activation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission_id: Option<String>,
    /// A chat and its optional reminder are local to this installation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_message: Option<String>,
    /// Private activation token, host (absent for local) and last delivered reply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub board_generation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub board_binding: Option<crate::BoardBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub board_cursor: Option<i64>,
    /// Why the last activation attempt left the trigger inactive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activation_error: Option<String>,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub last_fired_at: Option<String>,
    #[serde(default)]
    pub last_result: Option<String>,
    #[serde(default)]
    pub next_run_at: Option<String>,
    #[serde(default)]
    pub recent_history: Vec<TriggerStateHistoryEntry>,
    /// Webhook credentials live only here, never in a git repository.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_hash: Option<String>,
    /// A poll source's request headers, which may carry credentials, so
    /// they bind here and never enter the shared definition.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub poll_headers: Map<String, Value>,
    /// Retain historical delivery keys when saving a disarmed legacy trigger.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub flow_event_deliveries: Vec<String>,
}

pub const BOARD_CHANGED: &str =
    "The project board changed. Check the topic and enable this follow again.";

/// Called in the transaction that changes the board, including during a remote activation.
/// Pre-join releases had no board marker, so identify legacy local follows by definition.
pub(crate) fn disarm_board_follows(db: &Connection, project: &str) -> Result<()> {
    let definitions = TriggerDefinitionRepository {
        project_path: project.into(),
        lock_dir: PathBuf::new(), // read only
    };
    let mut query = db.prepare(
        "SELECT trigger_id, json_extract(state, '$.board_generation') IS NOT NULL
         FROM trigger_activations JOIN projects USING(project_id)
         WHERE project_path=?1 AND json_valid(state)
         AND (json_extract(state, '$.enabled') OR json_extract(state, '$.board_generation') IS NOT NULL)"
    )?;
    let rows = query
        .query_map([project], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, marked) in rows {
        if marked
            || matches!(definitions.get(&id), Ok(Some(d)) if d.source_type == SOURCE_BOARD_REPLY)
        {
            db.execute(
                "UPDATE trigger_activations SET state=json_set(json_remove(state, '$.board_generation'),
                 '$.enabled', json('false'), '$.activation_error', ?3)
                 WHERE project_id=(SELECT project_id FROM projects WHERE project_path=?1) AND trigger_id=?2",
                params![project, id, BOARD_CHANGED],
            )?;
        }
    }
    Ok(())
}

impl TriggerState {
    /// Armed for exactly this definition's operational content.
    pub fn is_active_for(&self, definition: &TriggerDefinition) -> bool {
        self.enabled
            && definition.retired_error().is_none()
            && self.fingerprint.as_deref() == Some(&definition_fingerprint(definition))
    }

    fn disarm(&mut self, definition: &TriggerDefinition) {
        self.enabled = false;
        self.board_generation = None;
        let reason = definition.retired_error().unwrap_or(DEFINITION_CHANGED);
        self.activation_error = Some(reason.into());
    }

    /// `definition` with this state's private bindings applied.
    pub fn bind(&self, mut definition: TriggerDefinition) -> TriggerDefinition {
        if definition.action.mode == "mission" {
            definition.action.mission_id = self.mission_id.clone();
        } else if definition.action.mode == "conversation" {
            definition.action.conversation_id = self.conversation_id.clone();
            definition.action.message = self.conversation_message.clone();
        }
        if definition.source_type == SOURCE_POLL {
            definition.source.insert(
                POLL_HEADERS.into(),
                Value::Object(self.poll_headers.clone()),
            );
        }
        definition
    }
}

/// Why an active trigger whose operational content changed was disarmed.
pub const DEFINITION_CHANGED: &str =
    "The definition's source or action changed; activate it again.";

/// Identifies the source and action, excluding descriptive fields and private bindings.
pub fn definition_fingerprint(definition: &TriggerDefinition) -> String {
    let action = TriggerAction {
        mission_id: None,
        conversation_id: None,
        message: None,
        ..definition.action.clone()
    };
    let mut source = definition.source.clone();
    source.remove(POLL_HEADERS);
    let mut content = serde_json::json!({
        "source_type": definition.source_type,
        "source": source,
        "action": action,
    });
    // Sorted, so the fingerprint doesn't depend on map order (serde_json keeps insertion order).
    content.sort_all_objects();
    format!("{:x}", Sha1::digest(content.to_string().as_bytes()))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TriggerStateHistoryEntry {
    pub timestamp: String,
    pub status: String,
    pub message: String,
    #[serde(default)]
    pub run_id: Option<String>,
}

/// One project's trigger definitions, under its `.spark/definitions`.
/// Reads never create directories there. Locks live under Spark's data
/// directory.
#[derive(Debug, Clone)]
pub struct TriggerDefinitionRepository {
    project_path: String,
    lock_dir: PathBuf,
}

thread_local! {
    static DEFINITION_FILE_READS: Cell<usize> = const { Cell::new(0) };
}

#[doc(hidden)]
pub fn reset_definition_read_count() {
    DEFINITION_FILE_READS.with(|reads| reads.set(0));
}

#[doc(hidden)]
pub fn definition_read_count() -> usize {
    DEFINITION_FILE_READS.with(Cell::get)
}

impl TriggerDefinitionRepository {
    pub fn project_path(&self) -> &str {
        &self.project_path
    }

    pub fn root_dir(&self) -> PathBuf {
        definitions_dir(Path::new(&self.project_path)).join("triggers")
    }

    pub fn definition_path(&self, trigger_id: &str) -> Result<PathBuf> {
        let id = validate_trigger_id(trigger_id)?;
        Ok(self.root_dir().join(format!("{id}.toml")))
    }

    /// The readable definitions; [`TriggerRepositories::reconcile_project`]
    /// reports the others.
    pub fn list(&self) -> Result<Vec<TriggerDefinition>> {
        let mut definitions = Vec::new();
        for trigger_id in self.definition_names()? {
            if let Ok(Some(definition)) = self.get(&trigger_id) {
                definitions.push(definition);
            }
        }
        Ok(definitions)
    }

    /// The stems of the `.toml` files among the definitions, sorted,
    /// without parsing them. A missing directory holds none; any other
    /// listing failure is an error, never an empty listing.
    pub fn definition_names(&self) -> Result<Vec<String>> {
        let root = self.root_dir();
        let entries = match fs::read_dir(&root) {
            Ok(entries) => entries,
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => return Err(StorageError::io("list trigger definitions", &root, source)),
        };
        let mut names = Vec::new();
        for entry in entries {
            let path = entry
                .map_err(|source| StorageError::io("list trigger definitions", &root, source))?
                .path();
            if path.extension().and_then(|value| value.to_str()) != Some("toml") {
                continue;
            }
            if let Some(stem) = path.file_stem().and_then(|value| value.to_str()) {
                names.push(stem.to_string());
            }
        }
        names.sort();
        Ok(names)
    }

    /// Whether the definition's file exists; an unreadable answer is an error.
    pub fn definition_present(&self, trigger_id: &str) -> Result<bool> {
        let path = self.definition_path(trigger_id)?;
        match fs::symlink_metadata(&path) {
            Ok(_) => Ok(true),
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(source) => Err(StorageError::io("read trigger definition", &path, source)),
        }
    }

    pub fn get(&self, trigger_id: &str) -> Result<Option<TriggerDefinition>> {
        let path = self.definition_path(trigger_id)?;
        let text = match fs::read_to_string(&path) {
            Ok(text) => {
                DEFINITION_FILE_READS.with(|reads| reads.set(reads.get().saturating_add(1)));
                text
            }
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(source) => return Err(StorageError::io("read trigger definition", &path, source)),
        };
        let payload = text
            .parse::<TomlValue>()
            .map_err(|source| StorageError::TomlRead {
                path: path.clone(),
                source,
            })?;
        let table = payload
            .as_table()
            .ok_or_else(|| invalid_trigger(&path, "Trigger definition must be a TOML table."))?;
        let mut definition = parse_trigger_definition(trigger_id, table, &path)?;
        definition.revision = format!("{:x}", Sha1::digest(text.as_bytes()));
        definition.project_path = self.project_path.clone();
        Ok(Some(definition))
    }

    /// Writes the definition and returns its new revision.
    pub fn put(&self, definition: &TriggerDefinition) -> Result<String> {
        let path = self.definition_path(&definition.id)?;
        let _lock = self.lock(&definition.id)?;
        let current = crate::settings::read_settings_document(&path)?;
        let expected = if definition.revision.is_empty() {
            "absent"
        } else {
            &definition.revision
        };
        if current.revision != expected {
            return Err(StorageError::SettingsConflict { path });
        }
        let payload: toml::Table = toml::from_str(&trigger_definition_toml(definition))
            .map_err(|_| invalid_trigger(&path, "Invalid trigger TOML."))?;
        // Written as normalized, which drops anything the file never holds,
        // such as webhook credentials and poll headers.
        let normalized = parse_trigger_definition(&definition.id, &payload, &path)?;
        if let Some(error) = normalized.retired_error() {
            return Err(invalid_trigger(&path, error));
        }
        let text = trigger_definition_toml(&normalized);
        fs::create_dir_all(self.root_dir())
            .map_err(|source| StorageError::io("create trigger directory", &path, source))?;
        crate::atomic::write_atomic(&path, text.as_bytes())?;
        Ok(format!("{:x}", Sha1::digest(text.as_bytes())))
    }

    /// Deletes the definition.
    pub fn delete(&self, trigger_id: &str, expected_revision: &str) -> Result<()> {
        let path = self.definition_path(trigger_id)?;
        let _lock = self.lock(trigger_id)?;
        let current = crate::settings::read_settings_document(&path)?;
        if current.revision != expected_revision {
            return Err(StorageError::SettingsConflict { path });
        }
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(source) => Err(StorageError::io("delete trigger definition", &path, source)),
        }
    }

    fn lock(&self, trigger_id: &str) -> Result<fs::File> {
        let id = validate_trigger_id(trigger_id)?;
        crate::settings::lock_document(&self.lock_dir.join(format!("{id}.toml")))
    }
}

/// One project's trigger activation rows.
#[derive(Debug, Clone)]
pub struct TriggerRuntimeStateRepository {
    home: PathBuf,
    project_id: String,
}

impl TriggerRuntimeStateRepository {
    fn database(&self) -> Result<Arc<StateDatabase>> {
        StateDatabase::open_shared(&self.home)
    }

    fn read_in(&self, connection: &Connection, trigger_id: &str) -> Result<Option<TriggerState>> {
        let id = validate_trigger_id(trigger_id)?;
        let mut statement = connection.prepare_cached(
            "SELECT state FROM trigger_activations WHERE project_id = ?1 AND trigger_id = ?2",
        )?;
        let text: Option<String> = statement
            .query_row(params![self.project_id, id], |row| row.get(0))
            .optional()?;
        text.map(|text| self.parse(&text)).transpose()
    }

    /// Malformed private state is an error, never an inactive default.
    fn parse(&self, text: &str) -> Result<TriggerState> {
        serde_json::from_str(text).map_err(|source| StorageError::JsonRead {
            path: self.home.join(STATE_DATABASE_FILE_NAME),
            source,
        })
    }

    fn write_in(
        &self,
        connection: &Connection,
        trigger_id: &str,
        state: &TriggerState,
    ) -> Result<()> {
        let text = serde_json::to_string(state).map_err(|source| StorageError::JsonWrite {
            path: self.home.join(STATE_DATABASE_FILE_NAME),
            source,
        })?;
        connection.execute(
            "INSERT INTO trigger_activations (project_id, trigger_id, state) VALUES (?1, ?2, ?3) \
             ON CONFLICT DO UPDATE SET state = excluded.state",
            params![self.project_id, trigger_id, text],
        )?;
        Ok(())
    }

    /// Commit the delivery cursor inside append_inbox_event_with. Neither a stale
    /// page nor a stale private target may deliver to a newer activation.
    pub fn update_board_in(
        &self,
        db: &Connection,
        definition: &TriggerDefinition,
        expected: &TriggerState,
        update: impl FnOnce(&mut TriggerState),
    ) -> Result<Option<TriggerState>> {
        let Some(mut state) = self.read_in(db, &definition.id)? else {
            return Ok(None);
        };
        // Concurrent local posts may legitimately have recorded other history.
        if !state.is_active_for(definition)
            || state.board_generation != expected.board_generation
            || state.board_binding != expected.board_binding
            || state.board_cursor != expected.board_cursor
            || state.conversation_id != expected.conversation_id
            || state.conversation_message != expected.conversation_message
            || state.board_binding
                != crate::conversation::board_binding_in(db, &definition.project_path)?
        {
            return Ok(None);
        }
        update(&mut state);
        if state.board_cursor != expected.board_cursor {
            self.write_in(db, &definition.id, &state)?;
        }
        Ok(Some(state))
    }

    /// Also check legacy local definitions that were unreadable during a join.
    pub fn load_for(&self, definition: &TriggerDefinition) -> Result<TriggerState> {
        if definition.source_type != SOURCE_BOARD_REPLY {
            return self.load(&definition.id);
        }
        self.database()?.read(|read| {
            let mut state = self
                .read_in(read.connection(), &definition.id)?
                .unwrap_or_default();
            if state.enabled
                && state.board_binding != read.board_binding(&definition.project_path)?
            {
                state.enabled = false;
                state.activation_error = Some(BOARD_CHANGED.into());
            }
            Ok(state)
        })
    }

    /// The stored state, or `None` when the trigger has no activation row.
    pub fn get(&self, trigger_id: &str) -> Result<Option<TriggerState>> {
        self.database()?
            .read_connection(|connection| self.read_in(connection, trigger_id))
    }

    /// The stored state; a trigger without a row is inactive.
    pub fn load(&self, trigger_id: &str) -> Result<TriggerState> {
        Ok(self.get(trigger_id)?.unwrap_or_default())
    }

    /// Replaces the whole state. Writers that change part of it use
    /// [`Self::update`], so they never save a stale snapshot.
    pub fn save(&self, trigger_id: &str, state: &TriggerState) -> Result<()> {
        self.update(trigger_id, |current| *current = state.clone())
            .map(|_| ())
    }

    /// Reads, changes and writes the state (creating the row) in one
    /// immediate transaction, so concurrent writers serialize.
    pub fn update<F>(&self, trigger_id: &str, update: F) -> Result<TriggerState>
    where
        F: FnOnce(&mut TriggerState),
    {
        self.transact(trigger_id, true, update)
            .map(Option::unwrap_or_default)
    }

    /// [`Self::update`] of an existing row only: claims and outcomes, which
    /// must never recreate an activation removed meanwhile.
    pub fn update_existing<F>(&self, trigger_id: &str, update: F) -> Result<Option<TriggerState>>
    where
        F: FnOnce(&mut TriggerState),
    {
        self.transact(trigger_id, false, update)
    }

    fn transact<F>(&self, trigger_id: &str, create: bool, update: F) -> Result<Option<TriggerState>>
    where
        F: FnOnce(&mut TriggerState),
    {
        let id = validate_trigger_id(trigger_id)?;
        self.database()?.write_connection(|connection| {
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            // Project removal deletes existing rows in its own transaction, so
            // only a new row needs the registration check.
            let (existed, mut state) = match self.read_in(&tx, id)? {
                Some(state) => (true, state),
                None if create => {
                    crate::workspace_projects::require_registered(&tx, &self.project_id)?;
                    (false, TriggerState::default())
                }
                None => return Ok(None),
            };
            let before = state.clone();
            update(&mut state);
            if !existed || state != before {
                self.write_in(&tx, id, &state)?;
                tx.commit()?;
            }
            Ok(Some(state))
        })
    }

    /// Deletes the activation, its credentials and its delivery claims.
    pub fn delete(&self, trigger_id: &str) -> Result<()> {
        let id = validate_trigger_id(trigger_id)?;
        self.database()?.write_connection(|connection| {
            connection.execute(
                "DELETE FROM trigger_activations WHERE project_id = ?1 AND trigger_id = ?2",
                params![self.project_id, id],
            )?;
            Ok(())
        })
    }
}

/// A definition that cannot run, or a project whose definitions could not
/// be listed. Neither is evidence that anything was removed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TriggerIssue {
    pub project_path: String,
    pub trigger_id: Option<String>,
    pub error: String,
}

/// One reconciliation pass: the readable definitions, and what could not
/// be read.
#[derive(Debug, Clone, Default)]
pub struct TriggerReconciliation {
    pub definitions: Vec<TriggerDefinition>,
    pub issues: Vec<TriggerIssue>,
}

/// Triggers across projects: each project's definitions under
/// `.spark/definitions` and their activation rows in the state database.
#[derive(Debug, Clone)]
pub struct TriggerRepositories {
    data_dir: PathBuf,
}

impl TriggerRepositories {
    pub fn new(_config_dir: impl Into<PathBuf>, data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
        }
    }

    pub fn from_settings(settings: &SparkSettings) -> Self {
        Self::new(settings.config_dir.clone(), settings.data_dir.clone())
    }

    pub fn definitions(&self, project_path: &str) -> Result<TriggerDefinitionRepository> {
        let paths = ProjectRegistry::new(self.data_dir.clone()).project_paths(project_path)?;
        Ok(TriggerDefinitionRepository {
            project_path: paths.project_path,
            // Revision locks of the authored definitions. Kept outside the
            // project root that removal deletes, so a definition write racing
            // a removal neither blocks its cleanup nor recreates the root.
            lock_dir: self.data_dir.join("locks/triggers").join(&paths.project_id),
        })
    }

    pub fn runtime_state(&self, project_path: &str) -> Result<TriggerRuntimeStateRepository> {
        let paths = ProjectRegistry::new(self.data_dir.clone()).project_paths(project_path)?;
        Ok(TriggerRuntimeStateRepository {
            home: self.data_dir.clone(),
            project_id: paths.project_id,
        })
    }

    /// Every registered project's readable trigger definitions.
    pub fn list_all(&self) -> Result<Vec<TriggerDefinition>> {
        let mut definitions = Vec::new();
        for project in ProjectRegistry::new(self.data_dir.clone()).list_project_records()? {
            definitions.extend(self.definitions(&project.project_path)?.list()?);
        }
        Ok(definitions)
    }

    /// Only live followers of joined projects can hold back a shared page.
    pub fn remote_board_follows(&self) -> Result<Vec<(TriggerDefinition, TriggerState, String)>> {
        let rows = StateDatabase::open_shared(&self.data_dir)?.read_connection(|db| {
            let mut query = db.prepare(
                "SELECT p.project_path, t.trigger_id, c.handle, t.state FROM board_bindings b
                 JOIN projects p ON p.project_path=b.local_project_path
                 JOIN trigger_activations t ON t.project_id=p.project_id
                 JOIN conversations c ON c.id=json_extract(t.state,'$.conversation_id')
                 WHERE json_valid(t.state) AND json_extract(t.state,'$.enabled')
                 AND json_extract(t.state,'$.board_binding.environment_id')=b.environment_id
                 AND json_extract(t.state,'$.board_binding.project_path')=b.project_path
                 AND c.project_path=p.project_path AND c.scope='workspace' AND c.deleted=0
                 AND c.handle IS NOT NULL ORDER BY p.project_path, t.trigger_id",
            )?;
            let rows = query
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })?;
        let mut follows = Vec::new();
        for (project, id, handle, raw) in rows {
            // Definition errors are reported by the normal reconciliation loop.
            let Ok(Some(definition)) = self.definitions(&project)?.get(&id) else {
                continue;
            };
            let state = self.runtime_state(&project)?.parse(&raw)?;
            if definition.source_type == SOURCE_BOARD_REPLY
                && state.is_active_for(&definition)
                && state.board_binding.is_some()
                && state.board_cursor.is_some()
            {
                follows.push((definition, state, handle));
            }
        }
        Ok(follows)
    }

    /// The project and trigger whose webhook key is `webhook_key`.
    pub fn find_webhook_key(&self, webhook_key: &str) -> Result<Option<(String, String)>> {
        StateDatabase::open_shared(&self.data_dir)?.read_connection(|connection| {
            let mut statement = connection.prepare_cached(
                "SELECT p.project_path, t.trigger_id FROM trigger_activations t \
                 JOIN projects p ON p.project_id = t.project_id \
                 WHERE json_valid(t.state) AND json_extract(t.state, '$.webhook_key') = ?1",
            )?;
            Ok(statement
                .query_row([webhook_key], |row| Ok((row.get(0)?, row.get(1)?)))
                .optional()?)
        })
    }

    /// Reconciles every registered project; see [`Self::reconcile_project`].
    pub fn reconcile(&self) -> Result<TriggerReconciliation> {
        let mut all = TriggerReconciliation::default();
        for project in ProjectRegistry::new(self.data_dir.clone()).list_project_records()? {
            let project = self.reconcile_project(&project.project_path)?;
            all.definitions.extend(project.definitions);
            all.issues.extend(project.issues);
        }
        Ok(all)
    }

    /// Compares a project's definition files with its activation rows. A
    /// successful listing without a definition's file deletes its row
    /// (activation, credentials and delivery claims); an active row whose
    /// definition's operational content changed is deactivated. An
    /// unavailable project or unlistable directory changes nothing, and an
    /// unreadable or invalid definition is reported, keeping its row.
    pub fn reconcile_project(&self, project_path: &str) -> Result<TriggerReconciliation> {
        let repository = self.definitions(project_path)?;
        let result = Self::scan(&repository);
        if result.issues.iter().any(|issue| issue.trigger_id.is_none()) {
            return Ok(result);
        }
        self.reconcile_rows(&repository, result)
    }

    /// The definitions that cannot run in `project_path`, or in every
    /// registered project, and the projects whose definitions could not be
    /// listed. Reads only.
    pub fn issues(&self, project_path: Option<&str>) -> Result<Vec<TriggerIssue>> {
        let projects = match project_path {
            Some(path) => vec![path.to_string()],
            None => ProjectRegistry::new(self.data_dir.clone())
                .list_project_records()?
                .into_iter()
                .map(|project| project.project_path)
                .collect(),
        };
        let mut issues = Vec::new();
        for project in projects {
            issues.extend(Self::scan(&self.definitions(&project)?).issues);
        }
        Ok(issues)
    }

    /// Reads a project's definitions, reporting what cannot be read.
    fn scan(repository: &TriggerDefinitionRepository) -> TriggerReconciliation {
        let project_path = repository.project_path.clone();
        let issue = |trigger_id: Option<&str>, error: String| TriggerIssue {
            project_path: project_path.clone(),
            trigger_id: trigger_id.map(str::to_string),
            error,
        };
        let mut result = TriggerReconciliation::default();
        if !Path::new(&project_path).is_dir() {
            result
                .issues
                .push(issue(None, "Project folder is unavailable.".into()));
            return result;
        }
        let names = match repository.definition_names() {
            Ok(names) => names,
            Err(error) => {
                result.issues.push(issue(None, error.to_string()));
                return result;
            }
        };
        for name in &names {
            match repository.get(name) {
                Ok(Some(definition)) => result.definitions.push(definition),
                Ok(None) => {}
                Err(error) => result.issues.push(issue(Some(name), error.to_string())),
            }
        }
        result
    }

    /// Deletes the rows of definitions confirmed removed and deactivates
    /// rows whose definition's operational content changed.
    fn reconcile_rows(
        &self,
        repository: &TriggerDefinitionRepository,
        mut result: TriggerReconciliation,
    ) -> Result<TriggerReconciliation> {
        let project_path = repository.project_path.clone();
        let issue = |trigger_id: Option<&str>, error: String| TriggerIssue {
            project_path: project_path.clone(),
            trigger_id: trigger_id.map(str::to_string),
            error,
        };
        let states = self.runtime_state(&project_path)?;
        let stored_rows: Vec<(String, String)> =
            states.database()?.read_connection(|connection| {
                let mut statement = connection.prepare_cached(
                    "SELECT trigger_id, state FROM trigger_activations WHERE project_id = ?1",
                )?;
                let rows = statement
                    .query_map([&states.project_id], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            })?;
        if stored_rows.is_empty() {
            return Ok(result);
        }

        let scanned_defs: HashMap<&str, usize> = result
            .definitions
            .iter()
            .enumerate()
            .map(|(index, definition)| (definition.id.as_str(), index))
            .collect();
        let scanned_issues: HashSet<String> = result
            .issues
            .iter()
            .filter_map(|issue| issue.trigger_id.clone())
            .collect();

        let mut maybe_removed = Vec::new();
        let mut to_deactivate: Vec<(String, usize)> = Vec::new();
        for (trigger_id, raw_state) in &stored_rows {
            if let Some(&def_index) = scanned_defs.get(trigger_id.as_str()) {
                // Malformed state is that trigger's error, never an inactive default.
                match states.parse(raw_state) {
                    Ok(state) => {
                        if state.enabled && !state.is_active_for(&result.definitions[def_index]) {
                            to_deactivate.push((trigger_id.clone(), def_index));
                        }
                    }
                    Err(error) => {
                        result
                            .issues
                            .push(issue(Some(trigger_id), error.to_string()));
                    }
                }
            } else if !scanned_issues.contains(trigger_id.as_str()) {
                maybe_removed.push(trigger_id.clone());
            }
        }

        if maybe_removed.is_empty() && to_deactivate.is_empty() {
            return Ok(result);
        }

        states.database()?.write_connection(|connection| {
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut wrote = false;
            for trigger_id in maybe_removed {
                // Rechecked under the write lock: a definition written after the
                // listing, before its row, exists by now.
                let present = match validate_trigger_id(&trigger_id) {
                    Ok(_) => repository.definition_present(&trigger_id),
                    Err(_) => Ok(false),
                };
                match present {
                    Ok(false) => {
                        let deleted = tx.execute(
                            "DELETE FROM trigger_activations WHERE project_id = ?1 AND trigger_id = ?2",
                            params![states.project_id, trigger_id],
                        )?;
                        wrote |= deleted > 0;
                    }
                    Ok(true) => {
                        if let Ok(Some(definition)) = repository.get(&trigger_id) {
                            match states.read_in(&tx, &trigger_id) {
                                Ok(Some(mut state))
                                    if state.enabled && !state.is_active_for(&definition) =>
                                {
                                    state.disarm(&definition);
                                    states.write_in(&tx, &trigger_id, &state)?;
                                    wrote = true;
                                }
                                Ok(_) => {}
                                Err(error) => {
                                    result
                                        .issues
                                        .push(issue(Some(&trigger_id), error.to_string()));
                                }
                            }
                        }
                    }
                    Err(error) => {
                        result
                            .issues
                            .push(issue(Some(&trigger_id), error.to_string()));
                    }
                }
            }
            for (trigger_id, def_index) in to_deactivate {
                // Re-read the definition under the write lock only for this rare
                // deactivation candidate: an API edit + re-activation between
                // `scan()` and here may have already written and armed a newer
                // definition, which must not be disarmed against the stale scan.
                let Ok(Some(definition)) = repository.get(&trigger_id) else {
                    continue;
                };
                result.definitions[def_index] = definition;
                let definition = &result.definitions[def_index];
                match states.read_in(&tx, &trigger_id) {
                    Ok(Some(mut state)) if state.enabled && !state.is_active_for(definition) => {
                        state.disarm(definition);
                        states.write_in(&tx, &trigger_id, &state)?;
                        wrote = true;
                    }
                    Ok(_) => {}
                    Err(error) => {
                        result
                            .issues
                            .push(issue(Some(&trigger_id), error.to_string()));
                    }
                }
            }
            if wrote {
                tx.commit()?;
            }
            Ok(result)
        })
    }
}

pub fn normalize_trigger_action_payload(payload: &Map<String, Value>) -> Result<TriggerAction> {
    let path = Path::new("trigger definition");
    if !payload.contains_key("mode") && !payload.contains_key("flow_name") {
        return Err(invalid_trigger(
            path,
            "Trigger action mode must be conversation.",
        ));
    }
    let action = normalize_trigger_action_payload_at(payload, path)?;
    if let Some(error) = action.retired_error() {
        return Err(invalid_trigger(path, error));
    }
    Ok(action)
}

pub fn normalize_trigger_source_payload(
    source_type: &str,
    payload: &Map<String, Value>,
) -> Result<Map<String, Value>> {
    normalize_trigger_source_payload_at(source_type, payload, Path::new("trigger definition"))
}

fn parse_trigger_definition(
    trigger_id: &str,
    payload: &toml::map::Map<String, TomlValue>,
    path: &Path,
) -> Result<TriggerDefinition> {
    let action_payload = payload
        .get("action")
        .and_then(|value| value.as_table())
        .ok_or_else(|| {
            invalid_trigger(
                path,
                "Trigger definition must include [action] and [source] sections.",
            )
        })?;
    let source_payload = payload
        .get("source")
        .and_then(|value| value.as_table())
        .ok_or_else(|| {
            invalid_trigger(
                path,
                "Trigger definition must include [action] and [source] sections.",
            )
        })?;
    let mut action =
        normalize_trigger_action_payload_at(&parse_action_payload(action_payload), path)?;
    // Only the activation row can bind a private target or reminder.
    action.conversation_id = None;
    action.message = None;
    let source_type = toml_scalar_to_string(payload.get("source_type"))
        .trim()
        .to_string();
    let mut source = parse_source(source_payload, path)?;
    if source_type == SOURCE_FLOW_EVENT {
        source.retain(|key, _| matches!(key.as_str(), "flow_name" | "statuses"));
    } else {
        source = normalize_trigger_source_payload_at(&source_type, &source, path)?;
    }
    // Nor does it hold poll headers, which may be credentials.
    source.remove(POLL_HEADERS);
    Ok(TriggerDefinition {
        revision: String::new(),
        project_path: String::new(),
        id: trigger_id.to_string(),
        name: toml_scalar_to_string(payload.get("name"))
            .trim()
            .to_string(),
        protected: payload
            .get("protected")
            .and_then(|value| value.as_bool())
            .unwrap_or(false),
        source_type,
        action,
        source,
        created_at: toml_scalar_to_string(payload.get("created_at")),
        updated_at: toml_scalar_to_string(payload.get("updated_at")),
    })
}

fn parse_action_payload(payload: &toml::map::Map<String, TomlValue>) -> Map<String, Value> {
    payload
        .iter()
        .map(|(key, value)| (key.clone(), toml_value_to_json(value)))
        .collect()
}

fn parse_source(
    payload: &toml::map::Map<String, TomlValue>,
    path: &Path,
) -> Result<Map<String, Value>> {
    let mut source = Map::new();
    for (key, value) in payload {
        if let Some(json_key) = key.strip_suffix("_json") {
            if let Some(text) = value.as_str() {
                let parsed = serde_json::from_str::<Value>(text).map_err(|_| {
                    invalid_trigger(path, format!("Invalid JSON value for source.{key}"))
                })?;
                source.insert(json_key.to_string(), parsed);
                continue;
            }
        }
        source.insert(key.clone(), toml_value_to_json(value));
    }
    Ok(source)
}

fn normalize_trigger_action_payload_at(
    payload: &Map<String, Value>,
    path: &Path,
) -> Result<TriggerAction> {
    let mode = payload
        .get("mode")
        .and_then(|value| value.as_str())
        .unwrap_or(ACTION_MODE_STATIC)
        .trim()
        .to_ascii_lowercase();
    if !matches!(
        mode.as_str(),
        ACTION_MODE_STATIC | "mission" | "role" | "conversation"
    ) {
        return Err(invalid_trigger(
            path,
            "Trigger action mode must be conversation.",
        ));
    }
    let flow_name = payload
        .get("flow_name")
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .trim()
        .to_string();
    if mode == ACTION_MODE_STATIC && flow_name.is_empty() {
        return Err(invalid_trigger(
            path,
            "Trigger action requires a flow_name.",
        ));
    }
    let role = payload
        .get("role")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|role| !role.is_empty())
        .map(str::to_string)
        .filter(|_| mode == "role");
    let chat_field = |key: &str| match payload.get(key) {
        _ if mode != "conversation" => Ok(None),
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(non_empty_string(text)),
        _ => Err(invalid_trigger(
            path,
            format!("Trigger action {key} must be a string."),
        )),
    };
    let conversation_id = chat_field("conversation_id")?;
    let message = chat_field("message")?;
    let flow_name = if mode != ACTION_MODE_STATIC {
        String::new()
    } else {
        flow_name
    };
    let static_context = match payload.get("static_context") {
        Some(Value::Object(object)) => object.clone(),
        Some(Value::Null) | None => match payload
            .get("static_context_json")
            .and_then(|value| value.as_str())
        {
            Some(text) => serde_json::from_str::<Value>(text)
                .ok()
                .and_then(|value| value.as_object().cloned())
                .ok_or_else(|| {
                    invalid_trigger(
                        path,
                        "Trigger action static_context_json must be valid JSON.",
                    )
                })?,
            None => Map::new(),
        },
        Some(_) => {
            return Err(invalid_trigger(
                path,
                "Trigger action static_context must be a JSON object.",
            ))
        }
    };
    Ok(TriggerAction {
        mode,
        mission_id: None,
        conversation_id,
        message,
        role,
        flow_name,
        static_context,
    })
}

fn normalize_trigger_source_payload_at(
    source_type: &str,
    payload: &Map<String, Value>,
    path: &Path,
) -> Result<Map<String, Value>> {
    match source_type.trim() {
        SOURCE_SCHEDULE => normalize_schedule_source(payload, path),
        SOURCE_POLL => normalize_poll_source(payload, path),
        SOURCE_BOARD_REPLY => {
            let topic_id = coerce_positive_int(payload.get("topic_id"), "topic_id", path)?;
            Ok(Map::from_iter([("topic_id".into(), topic_id.into())]))
        }
        // Webhook credentials live in runtime state, not the definition.
        SOURCE_WEBHOOK => Ok(Map::new()),
        SOURCE_FLOW_EVENT => Err(invalid_trigger(path, RETIRED_SOURCE)),
        other => Err(invalid_trigger(
            path,
            format!("Unsupported trigger source type: {other}"),
        )),
    }
}

fn normalize_schedule_source(
    payload: &Map<String, Value>,
    path: &Path,
) -> Result<Map<String, Value>> {
    let kind = payload
        .get("kind")
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if !["once", "interval", "weekly"].contains(&kind.as_str()) {
        return Err(invalid_trigger(
            path,
            "Schedule triggers require kind=once|interval|weekly.",
        ));
    }
    let mut source = Map::new();
    source.insert("kind".to_string(), Value::String(kind.clone()));
    match kind.as_str() {
        "once" => {
            let run_at = payload
                .get("run_at")
                .and_then(|value| value.as_str())
                .unwrap_or_default()
                .trim();
            if run_at.is_empty() {
                return Err(invalid_trigger(
                    path,
                    "One-shot schedule triggers require run_at.",
                ));
            }
            if OffsetDateTime::parse(run_at, &Rfc3339).is_err() {
                return Err(invalid_trigger(
                    path,
                    "One-shot schedule run_at must be an RFC 3339 timestamp with an offset or Z, such as 2030-01-01T10:00:00Z.",
                ));
            }
            source.insert("run_at".to_string(), Value::String(run_at.to_string()));
        }
        "interval" => {
            source.insert(
                "interval_seconds".to_string(),
                Value::from(coerce_positive_int(
                    payload.get("interval_seconds"),
                    "interval_seconds",
                    path,
                )?),
            );
        }
        "weekly" => {
            let raw_weekdays = payload
                .get("weekdays")
                .and_then(|value| value.as_array())
                .cloned()
                .unwrap_or_default();
            let mut weekdays = raw_weekdays
                .iter()
                .map(|value| json_value_text(value).trim().to_ascii_lowercase())
                .collect::<Vec<_>>();
            if weekdays.is_empty()
                || weekdays
                    .iter()
                    .any(|weekday| !WEEKDAY_ORDER.contains(&weekday.as_str()))
            {
                return Err(invalid_trigger(
                    path,
                    "Weekly schedule triggers require weekdays using mon..sun.",
                ));
            }
            weekdays.sort_by_key(|weekday| {
                WEEKDAY_ORDER
                    .iter()
                    .position(|candidate| *candidate == weekday)
                    .unwrap_or(usize::MAX)
            });
            weekdays.dedup();
            source.insert(
                "weekdays".to_string(),
                Value::Array(weekdays.into_iter().map(Value::String).collect()),
            );
            source.insert(
                "hour".to_string(),
                Value::from(coerce_int_range(payload.get("hour"), "hour", 0, 23, path)?),
            );
            source.insert(
                "minute".to_string(),
                Value::from(coerce_int_range(
                    payload.get("minute"),
                    "minute",
                    0,
                    59,
                    path,
                )?),
            );
            // An IANA time zone for the days and time; without one they are UTC.
            match payload.get("timezone") {
                None | Some(Value::Null) => {}
                Some(Value::String(name)) if jiff::tz::TimeZone::get(name.trim()).is_ok() => {
                    source.insert(
                        "timezone".to_string(),
                        Value::String(name.trim().to_string()),
                    );
                }
                Some(other) => {
                    return Err(invalid_trigger(
                        path,
                        format!(
                            "Unknown time zone: {}. Use a name such as America/New_York.",
                            json_value_text(other)
                        ),
                    ))
                }
            }
        }
        _ => {}
    }
    Ok(source)
}

fn normalize_poll_source(payload: &Map<String, Value>, path: &Path) -> Result<Map<String, Value>> {
    let url = payload
        .get("url")
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .trim()
        .to_string();
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err(invalid_trigger(
            path,
            "Poll triggers require an http(s) url.",
        ));
    }
    let interval_seconds =
        coerce_positive_int(payload.get("interval_seconds"), "interval_seconds", path)?;
    let items_path = payload
        .get("items_path")
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .trim()
        .to_string();
    let item_id_path = payload
        .get("item_id_path")
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .trim()
        .to_string();
    if items_path.is_empty() || item_id_path.is_empty() {
        return Err(invalid_trigger(
            path,
            "Poll triggers require items_path and item_id_path.",
        ));
    }
    let headers = payload
        .get("headers")
        .and_then(|value| value.as_object())
        .map(|object| {
            object
                .iter()
                .map(|(key, value)| (key.clone(), Value::String(json_value_text(value))))
                .collect()
        })
        .unwrap_or_else(Map::new);
    Ok(Map::from_iter([
        ("url".to_string(), Value::String(url)),
        (
            "interval_seconds".to_string(),
            Value::from(interval_seconds),
        ),
        ("items_path".to_string(), Value::String(items_path)),
        ("item_id_path".to_string(), Value::String(item_id_path)),
        ("headers".to_string(), Value::Object(headers)),
    ]))
}

fn coerce_positive_int(value: Option<&Value>, field_name: &str, path: &Path) -> Result<i64> {
    let number = coerce_int(value, field_name, path)?;
    if number <= 0 {
        return Err(invalid_trigger(
            path,
            format!("{field_name} must be greater than zero."),
        ));
    }
    Ok(number)
}

fn coerce_int_range(
    value: Option<&Value>,
    field_name: &str,
    minimum: i64,
    maximum: i64,
    path: &Path,
) -> Result<i64> {
    let number = coerce_int(value, field_name, path)?;
    if number < minimum || number > maximum {
        return Err(invalid_trigger(
            path,
            format!("{field_name} must be between {minimum} and {maximum}."),
        ));
    }
    Ok(number)
}

fn coerce_int(value: Option<&Value>, field_name: &str, path: &Path) -> Result<i64> {
    match value {
        Some(Value::Number(number)) => number
            .as_i64()
            .ok_or_else(|| invalid_trigger(path, format!("{field_name} must be an integer."))),
        _ => Err(invalid_trigger(
            path,
            format!("{field_name} must be an integer."),
        )),
    }
}

fn trigger_definition_toml(definition: &TriggerDefinition) -> String {
    let mut lines = vec![
        format!("id = {}", toml_string(&definition.id)),
        format!("name = {}", toml_string(&definition.name)),
        format!("protected = {}", toml_bool(definition.protected)),
        format!("source_type = {}", toml_string(&definition.source_type)),
        format!("created_at = {}", toml_string(&definition.created_at)),
        format!("updated_at = {}", toml_string(&definition.updated_at)),
        String::new(),
        "[action]".to_string(),
    ];
    lines.push(format!("mode = {}", toml_string(&definition.action.mode)));
    if !definition.action.static_context.is_empty() {
        lines.push(format!(
            "static_context_json = {}",
            toml_string(&Value::Object(definition.action.static_context.clone()).to_string())
        ));
    }
    lines.push(String::new());
    lines.push("[source]".to_string());
    let mut source_keys = definition.source.keys().cloned().collect::<Vec<_>>();
    source_keys.sort();
    for key in source_keys {
        let Some(value) = definition.source.get(&key) else {
            continue;
        };
        if value.is_null() {
            continue;
        }
        lines.extend(toml_source_line(&key, value));
    }
    lines.push(String::new());
    lines.join("\n")
}

fn toml_source_line(key: &str, value: &Value) -> Vec<String> {
    match value {
        Value::Bool(value) => vec![format!("{key} = {}", toml_bool(*value))],
        Value::Number(value) => vec![format!("{key} = {value}")],
        Value::Array(values) => vec![format!(
            "{key} = [{}]",
            values
                .iter()
                .map(|value| toml_string(&json_value_text(value)))
                .collect::<Vec<_>>()
                .join(", ")
        )],
        Value::Object(_) => vec![format!("{key}_json = {}", toml_string(&value.to_string()))],
        Value::String(value) => vec![format!("{key} = {}", toml_string(value))],
        Value::Null => Vec::new(),
    }
}

fn toml_value_to_json(value: &TomlValue) -> Value {
    match value {
        TomlValue::String(value) => Value::String(value.clone()),
        TomlValue::Integer(value) => Value::from(*value),
        TomlValue::Float(value) => Value::from(*value),
        TomlValue::Boolean(value) => Value::from(*value),
        TomlValue::Datetime(value) => Value::String(value.to_string()),
        TomlValue::Array(values) => Value::Array(values.iter().map(toml_value_to_json).collect()),
        TomlValue::Table(values) => Value::Object(
            values
                .iter()
                .map(|(key, value)| (key.clone(), toml_value_to_json(value)))
                .collect(),
        ),
    }
}

fn toml_scalar_to_string(value: Option<&TomlValue>) -> String {
    match value {
        Some(TomlValue::String(value)) => value.clone(),
        Some(TomlValue::Integer(value)) => value.to_string(),
        Some(TomlValue::Float(value)) => value.to_string(),
        Some(TomlValue::Boolean(value)) => value.to_string(),
        Some(TomlValue::Datetime(value)) => value.to_string(),
        Some(_) | None => String::new(),
    }
}

/// A string as itself; any other value as its JSON text.
fn json_value_text(value: &Value) -> String {
    match value {
        Value::String(value) => value.clone(),
        value => value.to_string(),
    }
}

fn toml_string(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

fn toml_bool(value: bool) -> &'static str {
    if value {
        "true"
    } else {
        "false"
    }
}

fn validate_trigger_id(trigger_id: &str) -> Result<&str> {
    let id = trigger_id.trim();
    if id.is_empty()
        || id.contains('/')
        || id.contains('\\')
        || id == "."
        || id == ".."
        || id.contains("..")
    {
        return Err(StorageError::InvalidRepositoryPath {
            path: PathBuf::from(trigger_id),
            reason: "Trigger id must be a file name.".to_string(),
        });
    }
    Ok(id)
}

fn invalid_trigger(path: &Path, reason: impl Into<String>) -> StorageError {
    StorageError::InvalidRepositoryPath {
        path: path.to_path_buf(),
        reason: reason.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconcile_rows_rereads_deactivation_candidate_and_preserves_concurrent_activation() {
        let temp = tempfile::tempdir().expect("tempdir");
        let home = temp.path().join("spark-home");
        let project = temp.path().join("project");
        std::fs::create_dir_all(&project).expect("project dir");
        let project = project
            .canonicalize()
            .expect("canonical")
            .to_string_lossy()
            .into_owned();
        ProjectRegistry::new(home.clone())
            .ensure_project_paths(&project)
            .expect("register");
        let repos = TriggerRepositories::new(home.join("config"), home.clone());
        let defs = repos.definitions(&project).expect("defs");

        let mut d1 = TriggerDefinition {
            revision: String::new(),
            project_path: project.clone(),
            id: "trigger-race".to_string(),
            name: "Race".to_string(),
            protected: false,
            source_type: SOURCE_WEBHOOK.to_string(),
            action: TriggerAction {
                mode: "conversation".into(),
                flow_name: String::new(),
                mission_id: None,
                conversation_id: None,
                message: None,
                role: None,
                static_context: Map::new(),
            },
            source: Map::new(),
            created_at: "2026-06-22T16:16:08Z".to_string(),
            updated_at: "2026-06-22T16:16:08Z".to_string(),
        };
        d1.revision = defs.put(&d1).expect("put d1");
        let stale_scan = TriggerRepositories::scan(&defs);
        assert_eq!(stale_scan.definitions[0].source_type, SOURCE_WEBHOOK);

        // Concurrent API edit + activation updates both the TOML file and the
        // activation row to D2 before reconcile_rows inspects stored_rows.
        let mut d2 = defs.get("trigger-race").unwrap().unwrap();
        d2.source_type = SOURCE_SCHEDULE.into();
        d2.source =
            serde_json::from_value(serde_json::json!({"kind":"interval","interval_seconds":120}))
                .unwrap();
        d2.revision = defs.put(&d2).expect("put d2");
        let loaded_d2 = defs.get("trigger-race").unwrap().unwrap();
        let states = repos.runtime_state(&project).expect("states");
        states
            .update("trigger-race", |state| {
                state.enabled = true;
                state.fingerprint = Some(definition_fingerprint(&loaded_d2));
                state.activation_error = None;
            })
            .expect("activate d2");

        let reconciled = repos
            .reconcile_rows(&defs, stale_scan)
            .expect("reconcile_rows");
        assert_eq!(reconciled.definitions[0].source_type, SOURCE_SCHEDULE);
        let state = states.load("trigger-race").expect("load state");
        assert!(
            state.enabled,
            "reconcile_rows must not disarm a trigger concurrently edited and re-activated to D2"
        );
        assert_eq!(state.activation_error, None);
    }
}
