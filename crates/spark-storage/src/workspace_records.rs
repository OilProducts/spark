//! A project's mission and standing-role records: JSON payload rows in the
//! state database, keyed by project and record ID. Their inboxes live in the
//! conversation tables.
use crate::conversation::{StateDatabase, STATE_DATABASE_FILE_NAME};
use crate::StorageError;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

struct RecordSql {
    read: &'static str,
    list: &'static str,
    write: &'static str,
}

const MISSION_SQL: RecordSql = RecordSql {
    read: "SELECT payload FROM missions WHERE project_id = ?1 AND mission_id = ?2",
    list: "SELECT payload FROM missions WHERE project_id = ?1 ORDER BY mission_id",
    write: "INSERT INTO missions (project_id, mission_id, payload) VALUES (?1, ?2, ?3) \
            ON CONFLICT DO UPDATE SET payload = excluded.payload",
};

const ROLE_SQL: RecordSql = RecordSql {
    read: "SELECT payload FROM standing_roles WHERE project_id = ?1 AND name = ?2",
    list: "SELECT payload FROM standing_roles WHERE project_id = ?1 ORDER BY name",
    write: "INSERT INTO standing_roles (project_id, name, payload) VALUES (?1, ?2, ?3) \
            ON CONFLICT DO UPDATE SET payload = excluded.payload",
};

pub struct RecordRepository {
    home: PathBuf,
    project_id: String,
    table: &'static str,
    sql: &'static RecordSql,
}
impl RecordRepository {
    pub fn missions(home: &Path, project_id: &str) -> Self {
        Self::new(home, project_id, "missions", &MISSION_SQL)
    }
    pub fn roles(home: &Path, project_id: &str) -> Self {
        Self::new(home, project_id, "standing_roles", &ROLE_SQL)
    }
    fn new(home: &Path, project_id: &str, table: &'static str, sql: &'static RecordSql) -> Self {
        Self {
            home: home.to_path_buf(),
            project_id: project_id.to_string(),
            table,
            sql,
        }
    }
    /// Record ids are mission ids and role file names alike.
    fn checked(&self, id: &str) -> Result<(), StorageError> {
        if !crate::conversation::is_safe_segment_file_id(id) {
            return Err(StorageError::InvalidRepositoryPath {
                path: PathBuf::from(id),
                reason: "Invalid record ID".into(),
            });
        }
        Ok(())
    }
    fn database(&self) -> Result<Arc<StateDatabase>, StorageError> {
        StateDatabase::open_shared(&self.home)
    }
    fn read_in(&self, connection: &Connection, id: &str) -> Result<Option<Value>, StorageError> {
        self.checked(id)?;
        let mut statement = connection.prepare_cached(self.sql.read)?;
        let payload: Option<String> = statement
            .query_row(params![self.project_id, id], |row| row.get(0))
            .optional()?;
        payload.map(|text| self.parse(&text)).transpose()
    }
    fn write_in(
        &self,
        connection: &Connection,
        id: &str,
        value: &Value,
    ) -> Result<(), StorageError> {
        self.checked(id)?;
        let mut statement = connection.prepare_cached(self.sql.write)?;
        statement.execute(params![self.project_id, id, value.to_string()])?;
        Ok(())
    }
    /// A stored payload that is not JSON is corruption, never an absent record.
    fn parse(&self, text: &str) -> Result<Value, StorageError> {
        serde_json::from_str(text).map_err(|source| StorageError::JsonRead {
            path: self.home.join(STATE_DATABASE_FILE_NAME),
            source,
        })
    }
    pub fn read(&self, id: &str) -> Result<Option<Value>, StorageError> {
        self.database()?
            .read_connection(|connection| self.read_in(connection, id))
    }
    pub fn list(&self) -> Result<Vec<Value>, StorageError> {
        self.database()?.read_connection(|connection| {
            let mut statement = connection.prepare_cached(self.sql.list)?;
            let payloads = statement
                .query_map([&self.project_id], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            payloads.iter().map(|text| self.parse(text)).collect()
        })
    }
    /// Reads the record, applies `change` and writes a changed result, all
    /// in one immediate transaction, so concurrent writers (in any process)
    /// serialize and a failed change or commit leaves the record as it was.
    /// Only a registered project's records are written.
    pub fn update<E: From<StorageError>>(
        &self,
        id: &str,
        change: impl FnOnce(Option<Value>) -> Result<Value, E>,
    ) -> Result<Value, E> {
        let result: Result<Value, E> = self.database()?.write_connection(|connection| {
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let current = self.read_in(&tx, id)?;
            let next = match change(current.clone()) {
                Ok(next) => next,
                Err(error) => return Ok(Err(error)),
            };
            if current.as_ref() != Some(&next) {
                crate::workspace_projects::require_registered(&tx, &self.project_id)?;
                self.write_in(&tx, id, &next)?;
                tx.commit()?;
            }
            Ok(Ok(next))
        })?;
        result
    }
    pub fn write(&self, id: &str, value: &Value) -> Result<(), StorageError> {
        self.update(id, |_| Ok::<_, StorageError>(value.clone()))
            .map(drop)
    }
    /// The record as read now, for an operation that must not hold a write
    /// transaction (it also writes the conversation tables or runs agent
    /// turns, which use their own connections to the same database).
    pub fn load(&self, id: &str) -> Result<LoadedRecord<'_>, StorageError> {
        Ok(LoadedRecord {
            repo: self,
            id: id.to_string(),
            stored: self.read(id)?,
        })
    }
    /// Runs `work` while holding this process's lock for the project's
    /// records of this kind, so composite operations keep their side
    /// effects in order. Writes still check, in their own transaction, that
    /// no other writer changed the record.
    pub fn locked<T, E: From<StorageError>>(
        &self,
        work: impl FnOnce(&Self) -> Result<T, E>,
    ) -> Result<T, E> {
        // ponytail: one in-process lock per project and kind. Use per-record
        // locks if throughput requires it.
        static LOCKS: OnceLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> = OnceLock::new();
        let key = format!(
            "{}\0{}\0{}",
            self.home.display(),
            self.table,
            self.project_id
        );
        let lock = LOCKS
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .entry(key)
            .or_default()
            .clone();
        let _guard = lock.lock().unwrap_or_else(|poison| poison.into_inner());
        work(self)
    }
}

/// A record read by [`RecordRepository::load`]. Each save is a compare and
/// swap in one immediate transaction: it fails with
/// [`StorageError::RecordChanged`] if another writer changed the record since
/// it was read or last saved here.
pub struct LoadedRecord<'a> {
    repo: &'a RecordRepository,
    id: String,
    stored: Option<Value>,
}
impl LoadedRecord<'_> {
    /// The payload as last read or saved.
    pub fn stored(&self) -> Option<&Value> {
        self.stored.as_ref()
    }
    pub fn save(&mut self, next: &Value) -> Result<(), StorageError> {
        if self.stored.as_ref() == Some(next) {
            return Ok(());
        }
        self.repo.update(&self.id, |current| {
            if current != self.stored {
                return Err(StorageError::RecordChanged {
                    id: self.id.clone(),
                });
            }
            Ok(next.clone())
        })?;
        self.stored = Some(next.clone());
        Ok(())
    }
}
