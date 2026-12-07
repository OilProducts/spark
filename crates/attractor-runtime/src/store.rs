use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use attractor_core::{
    CheckpointState, FlowDefinition, RawRuntimeEvent, RunManifest, RunRecord, RunResult,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use spark_common::project::{normalize_project_path, RunsRoot};
use spark_common::settings::SparkSettings;
use spark_storage::conversation::STATE_DATABASE_FILE_NAME;
use spark_storage::{
    write_json_atomic, write_text_atomic, JsonWriteOptions, RunWriteTransaction, StateDatabase,
    StoredRunEventRow, StoredRunOwner, StoredRunRow,
};

use crate::artifacts::{ensure_run_layout, list_artifacts, write_node_artifacts, NodeArtifacts};
use crate::checkpoints::normalize_checkpoint_for_write;
use crate::error::{Result, RuntimeStorageError};
use crate::events::{
    cancel_requested_event, lifecycle_event, normalize_event_for_write,
    run_metadata_event_with_graph_paths, runtime_status_event,
};
use crate::journals::journal_entries_from_events;
use crate::paths::{validate_relative_path, validate_run_id, RunRootPaths};
use crate::records::{
    mark_record_cancel_requested, mark_record_canceled, mark_record_running_after_wait,
    mark_record_waiting, normalize_record, normalize_record_for_write, normalize_run_status,
};
use crate::results::{
    build_run_result, read_materialized_run_result, write_run_result, ResultSummaryAttempt,
};

/// Notified with the run id after every durable run mutation (journal append,
/// checkpoint save, record write) so a live layer can publish incrementally.
pub type RunEventObserver = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Clone)]
pub struct RunStore {
    runs_root: RunsRoot,
    db_home: PathBuf,
    database: Arc<OnceLock<Arc<StateDatabase>>>,
    run_event_observer: Option<RunEventObserver>,
}

impl std::fmt::Debug for RunStore {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RunStore")
            .field("runs_root", &self.runs_root)
            .field("db_home", &self.db_home)
            .field("run_event_observer", &self.run_event_observer.is_some())
            .finish()
    }
}

/// The run manifest beside `flow-definition.json`: every file the run used.
pub const FLOW_FILES_MANIFEST: &str = "files.json";

#[derive(Debug, Clone, Default)]
pub struct CreateRunRequest {
    pub record: RunRecord,
    pub checkpoint: Option<CheckpointState>,
    pub manifest: Option<RunManifest>,
    pub flow_definition_json: Option<String>,
    /// Every file the run's flow was assembled from, written as
    /// `artifacts/flow/files.json`.
    pub flow_files: Option<attractor_dsl::FlowManifest>,
}

#[derive(Debug, Clone)]
pub struct RunBundle {
    pub paths: RunRootPaths,
    pub record: Option<RunRecord>,
    pub checkpoint: Option<CheckpointState>,
    pub raw_events: Vec<RawRuntimeEvent>,
    pub journal: Vec<attractor_core::JournalEntry>,
}

/// Everything about a run except its event log. Reading a `RunMeta` never
/// touches `run_events`, so it stays cheap no matter how long the run has
/// been streaming; use it wherever the caller needs only identity, status,
/// or resume state.
#[derive(Debug, Clone)]
pub struct RunMeta {
    pub paths: RunRootPaths,
    pub record: Option<RunRecord>,
    pub checkpoint: Option<CheckpointState>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunArtifactFile {
    pub relative_path: String,
    pub absolute_path: PathBuf,
    pub content: Vec<u8>,
}

/// Result of an atomic run finalizer that may defer to a concurrent cancel request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinalizeRunResult {
    Finalized,
    CancelRequested,
}

/// Result of an atomic `request_cancel` transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelRequestResult {
    Requested,
    Ignored,
    NotFound,
}

/// Ownership metadata resolved from a run's tree root alongside its root paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRunOwner {
    pub owner_conversation_id: Option<String>,
    pub root_paths: RunRootPaths,
}

/// Deterministic conversation ID for one workflow node execution's `run_node`
/// transcript in `state.sqlite3`.
pub fn execution_conversation_id(
    run_id: &str,
    node_id: &str,
    stage_index: u64,
    attempt: u64,
) -> String {
    let digest =
        Sha256::digest(format!("{run_id}\0{node_id}\0{stage_index}\0{attempt}").as_bytes());
    let mut out = String::with_capacity(5 + 32);
    out.push_str("exec-");
    for byte in &digest[..16] {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// One independently stored node attempt.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeExecution {
    pub run_id: String,
    pub node_id: String,
    pub stage_index: u64,
    pub attempt: u64,
    pub conversation_id: String,
    pub status: Value,
}

impl RunStore {
    pub fn for_settings(settings: &SparkSettings) -> Self {
        Self {
            runs_root: settings.runs_root(),
            db_home: settings.data_dir.clone(),
            database: Arc::new(OnceLock::new()),
            run_event_observer: None,
        }
    }

    /// A store backed by `<home_dir>/state.sqlite3` with default project run
    /// layout under `<home_dir>/projects/<project-id>/runs/<run-id>`.
    pub fn for_home(home_dir: impl Into<PathBuf>) -> Self {
        let home_dir = home_dir.into();
        Self {
            runs_root: RunsRoot::Home(home_dir.clone()),
            db_home: home_dir,
            database: Arc::new(OnceLock::new()),
            run_event_observer: None,
        }
    }

    /// Reconstruct a store using the exact `runs_root` and `db_home` recorded
    /// on an existing `RunRootPaths`.
    pub fn for_paths(paths: &RunRootPaths) -> Self {
        Self {
            runs_root: paths.runs_root.clone(),
            db_home: paths.db_home.clone(),
            database: Arc::new(OnceLock::new()),
            run_event_observer: None,
        }
    }

    /// A standalone store over an external runs root:
    /// `<runs_dir>/<project-id>/<run-id>`, isolated in `<runs_dir>/state.sqlite3`.
    pub fn for_runs_dir(runs_dir: impl Into<PathBuf>) -> Self {
        let runs_dir = runs_dir.into();
        Self {
            runs_root: RunsRoot::External(runs_dir.clone()),
            db_home: runs_dir,
            database: Arc::new(OnceLock::new()),
            run_event_observer: None,
        }
    }

    pub fn runs_root(&self) -> &RunsRoot {
        &self.runs_root
    }

    pub fn db_home(&self) -> &Path {
        &self.db_home
    }

    pub fn database(&self) -> Result<Arc<StateDatabase>> {
        if let Some(database) = self.database.get() {
            return Ok(Arc::clone(database));
        }
        let database = StateDatabase::open_shared(&self.db_home)?;
        let _ = self.database.set(Arc::clone(&database));
        Ok(self.database.get().map(Arc::clone).unwrap_or(database))
    }

    pub fn with_run_event_observer(mut self, observer: RunEventObserver) -> Self {
        self.run_event_observer = Some(observer);
        self
    }

    pub fn run_event_observer(&self) -> Option<RunEventObserver> {
        self.run_event_observer.clone()
    }

    fn notify_run_event(&self, run_id: &str) {
        if let Some(observer) = &self.run_event_observer {
            observer(run_id);
        }
    }

    pub fn run_root(&self, project_path: &str, run_id: &str) -> Result<RunRootPaths> {
        RunRootPaths::new(
            self.runs_root.clone(),
            self.db_home.clone(),
            project_path,
            run_id,
        )
    }

    fn paths_from_parts(&self, project_id: &str, run_id: &str) -> Result<RunRootPaths> {
        let root = self.runs_root.project_runs_dir(project_id).join(run_id);
        RunRootPaths::from_existing_root(
            self.runs_root.clone(),
            self.db_home.clone(),
            project_id,
            run_id,
            root,
        )
    }

    fn paths_from_stored_row(&self, row: &StoredRunRow) -> Result<RunRootPaths> {
        self.paths_from_parts(&row.project_id, &row.run_id)
    }

    pub fn list_node_executions(&self, paths: &RunRootPaths) -> Result<Vec<NodeExecution>> {
        let mut executions = Vec::new();
        let logs = paths.logs_dir();
        let nodes = match fs::read_dir(&logs) {
            Ok(entries) => entries,
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(executions),
            Err(source) => {
                return Err(RuntimeStorageError::io(
                    "read execution nodes",
                    logs,
                    source,
                ))
            }
        };
        for node in nodes {
            let node = node
                .map_err(|source| RuntimeStorageError::io("read execution node", &logs, source))?;
            if !node.path().is_dir() {
                continue;
            }
            let Some(node_id) = node.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let root = node.path().join("executions");
            let attempts = match fs::read_dir(&root) {
                Ok(entries) => entries,
                Err(source) if source.kind() == std::io::ErrorKind::NotFound => continue,
                Err(source) => {
                    return Err(RuntimeStorageError::io(
                        "read node executions",
                        root,
                        source,
                    ))
                }
            };
            for attempt_entry in attempts {
                let attempt_entry = attempt_entry.map_err(|source| {
                    RuntimeStorageError::io("read node execution", &root, source)
                })?;
                if !attempt_entry.path().is_dir() {
                    continue;
                }
                let name = attempt_entry.file_name().to_string_lossy().to_string();
                let Some((stage, attempt)) = name.split_once('-') else {
                    continue;
                };
                let (Ok(stage_index), Ok(attempt)) = (stage.parse(), attempt.parse()) else {
                    continue;
                };
                let status_path = attempt_entry.path().join("status.json");
                let status = match fs::read_to_string(&status_path) {
                    Ok(text) => serde_json::from_str(&text).unwrap_or(Value::Null),
                    Err(source) if source.kind() == std::io::ErrorKind::NotFound => Value::Null,
                    Err(source) => {
                        return Err(RuntimeStorageError::io(
                            "read execution status",
                            status_path,
                            source,
                        ))
                    }
                };
                executions.push(NodeExecution {
                    run_id: paths.run_id.clone(),
                    node_id: node_id.clone(),
                    stage_index,
                    attempt,
                    conversation_id: execution_conversation_id(
                        &paths.run_id,
                        &node_id,
                        stage_index,
                        attempt,
                    ),
                    status,
                });
            }
        }
        executions.sort_by_key(|item| (item.stage_index, item.attempt, item.node_id.clone()));
        Ok(executions)
    }

    pub fn node_execution_root(
        &self,
        paths: &RunRootPaths,
        node_id: &str,
        stage_index: u64,
        attempt: u64,
    ) -> Result<PathBuf> {
        Ok(paths
            .logs_dir()
            .join(validate_relative_path(node_id)?)
            .join("executions")
            .join(format!("{stage_index}-{attempt}")))
    }

    pub fn create_run(&self, request: CreateRunRequest) -> Result<RunRootPaths> {
        let mut record = request.record;
        if let Some(definition_json) = request.flow_definition_json.as_deref() {
            record.effective_flow_hash =
                Some(format!("{:x}", Sha256::digest(definition_json.as_bytes())));
        }
        let project_path = if record.project_path.trim().is_empty() {
            record.working_directory.clone()
        } else {
            record.project_path.clone()
        };
        let paths = self.run_root(&project_path, &record.run_id)?;
        fs::create_dir_all(&paths.root)
            .map_err(|source| RuntimeStorageError::io("create run root", &paths.root, source))?;
        ensure_run_layout(&paths)?;
        if record.root_run_id.is_none() {
            record.root_run_id = Some(record.run_id.clone());
        }
        normalize_record_for_write(&mut record);

        let checkpoint = normalize_checkpoint_for_write(
            &request
                .checkpoint
                .unwrap_or_else(|| CheckpointState::new("")),
        );

        let manifest = request.manifest.unwrap_or_else(|| RunManifest {
            goal: String::new(),
            graph_id: record.flow_name.clone(),
            start_node: checkpoint.current_node.clone(),
            started_at: record.started_at.clone(),
            extra: Default::default(),
        });
        write_json_atomic(
            paths.manifest_json(),
            &manifest,
            JsonWriteOptions::default(),
        )?;

        if let Some(definition_json) = request.flow_definition_json.as_deref() {
            let flow_dir = paths.artifacts_dir().join("flow");
            fs::create_dir_all(&flow_dir).map_err(|source| {
                RuntimeStorageError::io("create flow artifacts", &flow_dir, source)
            })?;
            write_text_atomic(flow_dir.join("flow-definition.json"), definition_json)?;
        }
        if let Some(files) = request.flow_files.as_ref() {
            let flow_dir = paths.artifacts_dir().join("flow");
            fs::create_dir_all(&flow_dir).map_err(|source| {
                RuntimeStorageError::io("create flow artifacts", &flow_dir, source)
            })?;
            write_json_atomic(
                flow_dir.join(FLOW_FILES_MANIFEST),
                files,
                JsonWriteOptions::default(),
            )?;
        }
        write_run_result(&paths, &RunResult::pending(&record.run_id, &record.status))?;

        let row = stored_run_row_for_write(&paths, &record)?;
        let checkpoint_value = serde_json::to_value(&checkpoint).map_err(|source| {
            RuntimeStorageError::json(PathBuf::from(STATE_DATABASE_FILE_NAME), source)
        })?;
        let init_events = [
            lifecycle_event(&record.run_id, "INITIALIZE"),
            runtime_status_event(
                &record.run_id,
                &record.status,
                record.outcome.clone(),
                record.outcome_reason_code.clone(),
                record.outcome_reason_message.clone(),
                none_if_empty(&record.last_error),
            ),
            run_metadata_event_with_graph_paths(&record, &paths),
        ];

        let database = self.database()?;
        database.write_run::<_, RuntimeStorageError>(|tx| {
            tx.insert_run(&row)?;
            apply_run_write_notice_hook(tx, None, &record, &row)?;
            tx.put_checkpoint(&record.run_id, &checkpoint_value)?;
            for event in init_events {
                append_event_in_tx(tx, &paths.run_id, event)?;
            }
            Ok(())
        })?;
        self.notify_run_event(&record.run_id);
        Ok(paths)
    }

    pub fn find_run_root(&self, run_id: &str) -> Result<Option<RunRootPaths>> {
        let run_id = validate_run_id(run_id)?;
        let database = self.database()?;
        let row = database.read(|tx| tx.get_run(&run_id))?;
        row.as_ref()
            .map(|row| self.paths_from_stored_row(row))
            .transpose()
    }

    pub fn run_status(&self, run_id: &str) -> Result<Option<String>> {
        let run_id = validate_run_id(run_id)?;
        let database = self.database()?;
        Ok(database.read(|tx| tx.run_status(&run_id))?)
    }

    pub fn run_owner(&self, run_id: &str) -> Result<Option<ResolvedRunOwner>> {
        let run_id = validate_run_id(run_id)?;
        let database = self.database()?;
        let Some(StoredRunOwner {
            owner_conversation_id,
            root_run_id,
            project_id,
        }) = database.read(|tx| tx.run_owner(&run_id))?
        else {
            return Ok(None);
        };
        let root_paths = self.paths_from_parts(&project_id, &root_run_id)?;
        Ok(Some(ResolvedRunOwner {
            owner_conversation_id,
            root_paths,
        }))
    }

    pub fn list_owned_root_runs(&self) -> Result<Vec<(String, RunRecord)>> {
        let database = self.database()?;
        let rows = database.read(|tx| tx.list_owned_root_runs())?;
        rows.into_iter()
            .filter_map(|row| {
                let owner = row.owner_conversation_id.clone()?;
                Some(record_from_stored_row(&row).map(|record| (owner, record)))
            })
            .collect()
    }

    pub fn read_run_bundle(&self, run_id: &str) -> Result<Option<RunBundle>> {
        let run_id = validate_run_id(run_id)?;
        let database = self.database()?;
        let data = database.read(|tx| {
            let Some(row) = tx.get_run(&run_id)? else {
                return Ok(None);
            };
            let checkpoint = tx.run_checkpoint(&run_id)?;
            let events = tx.all_run_events(&run_id)?;
            Ok(Some((row, checkpoint, events)))
        })?;
        let Some((row, checkpoint, events)) = data else {
            return Ok(None);
        };
        let paths = self.paths_from_stored_row(&row)?;
        let record = record_from_stored_row(&row)?;
        let checkpoint = checkpoint.map(checkpoint_from_value).transpose()?;
        let raw_events = events
            .into_iter()
            .map(stored_event_to_raw)
            .collect::<Vec<_>>();
        let journal = journal_entries_from_events(&raw_events);
        Ok(Some(RunBundle {
            paths,
            record: Some(record),
            checkpoint,
            raw_events,
            journal,
        }))
    }

    pub fn read_run_meta(&self, run_id: &str) -> Result<Option<RunMeta>> {
        let run_id = validate_run_id(run_id)?;
        let database = self.database()?;
        let data = database.read(|tx| {
            let Some(row) = tx.get_run(&run_id)? else {
                return Ok(None);
            };
            let checkpoint = tx.run_checkpoint(&run_id)?;
            Ok(Some((row, checkpoint)))
        })?;
        let Some((row, checkpoint)) = data else {
            return Ok(None);
        };
        let paths = self.paths_from_stored_row(&row)?;
        let record = record_from_stored_row(&row)?;
        let checkpoint = checkpoint.map(checkpoint_from_value).transpose()?;
        Ok(Some(RunMeta {
            paths,
            record: Some(record),
            checkpoint,
        }))
    }

    pub fn list_run_bundles(&self) -> Result<Vec<RunBundle>> {
        let database = self.database()?;
        let items = database.read(|tx| {
            let rows = tx.list_runs()?;
            let mut result = Vec::with_capacity(rows.len());
            for row in rows {
                let checkpoint = tx.run_checkpoint(&row.run_id)?;
                let events = tx.all_run_events(&row.run_id)?;
                result.push((row, checkpoint, events));
            }
            Ok(result)
        })?;
        let mut bundles = Vec::with_capacity(items.len());
        for (row, checkpoint, events) in items {
            let paths = self.paths_from_stored_row(&row)?;
            let record = record_from_stored_row(&row)?;
            let checkpoint = checkpoint.map(checkpoint_from_value).transpose()?;
            let raw_events = events
                .into_iter()
                .map(stored_event_to_raw)
                .collect::<Vec<_>>();
            let journal = journal_entries_from_events(&raw_events);
            bundles.push(RunBundle {
                paths,
                record: Some(record),
                checkpoint,
                raw_events,
                journal,
            });
        }
        Ok(bundles)
    }

    /// Metadata for every run, ordered by `(sort_key DESC, run_id ASC)`,
    /// omitting `launch_context` and never reading checkpoints or events.
    pub fn list_run_metas(&self) -> Result<Vec<RunMeta>> {
        let database = self.database()?;
        let rows = database.read(|tx| tx.list_runs())?;
        rows.into_iter()
            .map(|row| {
                let paths = self.paths_from_stored_row(&row)?;
                let record = record_from_stored_row(&row)?;
                Ok(RunMeta {
                    paths,
                    record: Some(record),
                    checkpoint: None,
                })
            })
            .collect()
    }

    pub fn list_run_records(&self) -> Result<Vec<RunRecord>> {
        self.list_run_records_for_project(None)
    }

    /// Lists run records ordered by `(sort_key DESC, run_id ASC)`, optionally
    /// filtered by a normalized project path matching `project_path` or
    /// `working_directory`. Omits `launch_context`.
    pub fn list_run_records_for_project(
        &self,
        normalized_project_path: Option<&str>,
    ) -> Result<Vec<RunRecord>> {
        let database = self.database()?;
        let rows = database.read(|tx| match normalized_project_path {
            Some(project_path) => tx.list_runs_for_project(project_path),
            None => tx.list_runs(),
        })?;
        rows.iter().map(record_from_stored_row).collect()
    }

    pub fn list_direct_children(&self, parent_run_id: &str) -> Result<Vec<RunRecord>> {
        let database = self.database()?;
        let rows = database.read(|tx| tx.list_direct_children(parent_run_id))?;
        rows.iter().map(record_from_stored_row).collect()
    }

    pub fn list_child_run_bundles(&self, parent_run_id: &str) -> Result<Vec<RunBundle>> {
        let database = self.database()?;
        let items = database.read(|tx| {
            let rows = tx.list_direct_children(parent_run_id)?;
            let mut result = Vec::with_capacity(rows.len());
            for row in rows {
                let checkpoint = tx.run_checkpoint(&row.run_id)?;
                let events = tx.all_run_events(&row.run_id)?;
                result.push((row, checkpoint, events));
            }
            Ok(result)
        })?;
        let mut children = Vec::with_capacity(items.len());
        for (row, checkpoint, events) in items {
            let paths = self.paths_from_stored_row(&row)?;
            let record = record_from_stored_row(&row)?;
            let checkpoint = checkpoint.map(checkpoint_from_value).transpose()?;
            let raw_events = events
                .into_iter()
                .map(stored_event_to_raw)
                .collect::<Vec<_>>();
            let journal = journal_entries_from_events(&raw_events);
            children.push(RunBundle {
                paths,
                record: Some(record),
                checkpoint,
                raw_events,
                journal,
            });
        }
        children.sort_by(|left, right| {
            let left_index = left
                .record
                .as_ref()
                .and_then(|record| record.child_invocation_index)
                .unwrap_or(0);
            let right_index = right
                .record
                .as_ref()
                .and_then(|record| record.child_invocation_index)
                .unwrap_or(0);
            left_index
                .cmp(&right_index)
                .then_with(|| left.paths.run_id.cmp(&right.paths.run_id))
        });
        Ok(children)
    }

    pub fn next_child_invocation_index(
        &self,
        parent_run_id: &str,
        parent_node_id: &str,
    ) -> Result<u64> {
        let database = self.database()?;
        let next =
            database.read(|tx| tx.next_child_invocation_index(parent_run_id, parent_node_id))?;
        Ok(u64::try_from(next).unwrap_or(1))
    }

    pub fn read_run_record(&self, paths: &RunRootPaths) -> Result<Option<RunRecord>> {
        let database = self.database()?;
        let row = database.read(|tx| tx.get_run(&paths.run_id))?;
        row.as_ref().map(record_from_stored_row).transpose()
    }

    pub fn write_run_record(&self, paths: &RunRootPaths, record: &RunRecord) -> Result<()> {
        let mut normalized = record.clone();
        if normalized.run_id.trim().is_empty() {
            normalized.run_id = paths.run_id.clone();
        }
        if normalized
            .root_run_id
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .is_empty()
        {
            normalized.root_run_id = Some(normalized.run_id.clone());
        }
        normalize_record_for_write(&mut normalized);
        let row = stored_run_row_for_write(paths, &normalized)?;
        let database = self.database()?;
        database.write_run::<_, RuntimeStorageError>(|tx| {
            let prev_status = tx.run_status(&row.run_id)?;
            if prev_status.is_some() {
                tx.write_run_record(&row)?;
            } else {
                tx.insert_run(&row)?;
            }
            apply_run_write_notice_hook(tx, prev_status.as_deref(), &normalized, &row)?;
            Ok(())
        })?;
        self.notify_run_event(&paths.run_id);
        Ok(())
    }

    pub fn update_run_record<F>(&self, run_id: &str, update: F) -> Result<Option<RunRecord>>
    where
        F: FnOnce(&mut RunRecord),
    {
        let run_id = validate_run_id(run_id)?;
        let database = self.database()?;
        let (_, updated) = database.write_run::<_, RuntimeStorageError>(|tx| {
            let Some(existing) = tx.get_run(&run_id)? else {
                return Ok(None);
            };
            let prev_status = existing.status.clone();
            let paths = self.paths_from_stored_row(&existing)?;
            let mut record = record_from_stored_row(&existing)?;
            update(&mut record);
            if record.run_id.trim().is_empty() {
                record.run_id = run_id.clone();
            }
            if record
                .root_run_id
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .is_empty()
            {
                record.root_run_id = Some(record.run_id.clone());
            }
            normalize_record_for_write(&mut record);
            let row = stored_run_row_for_write(&paths, &record)?;
            tx.write_run_record(&row)?;
            apply_run_write_notice_hook(tx, Some(&prev_status), &record, &row)?;
            Ok(Some(record))
        })?;
        if updated.is_some() {
            self.notify_run_event(&run_id);
        }
        Ok(updated)
    }

    /// Atomically finalize a run record together with its terminal/paused events
    /// in one `BEGIN IMMEDIATE` transaction. When `honor_cancel` is true and the
    /// persisted status is `cancel_requested`, rolls back with zero writes and
    /// returns `FinalizeRunResult::CancelRequested`.
    pub fn finalize_run_with_events(
        &self,
        paths: &RunRootPaths,
        honor_cancel: bool,
        record: &RunRecord,
        events: Vec<RawRuntimeEvent>,
    ) -> Result<FinalizeRunResult> {
        let mut normalized = record.clone();
        if normalized.run_id.trim().is_empty() {
            normalized.run_id = paths.run_id.clone();
        }
        if normalized
            .root_run_id
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .is_empty()
        {
            normalized.root_run_id = Some(normalized.run_id.clone());
        }
        normalize_record_for_write(&mut normalized);
        let row = stored_run_row_for_write(paths, &normalized)?;
        let database = self.database()?;
        let (_, outcome) = database.write_run::<_, RuntimeStorageError>(|tx| {
            let prev_status = tx.run_status(&row.run_id)?;
            if honor_cancel
                && prev_status.as_deref().map(normalize_run_status).as_deref()
                    == Some("cancel_requested")
            {
                return Ok(FinalizeRunResult::CancelRequested);
            }
            if prev_status.is_some() {
                tx.write_run_record(&row)?;
            } else {
                tx.insert_run(&row)?;
            }
            apply_run_write_notice_hook(tx, prev_status.as_deref(), &normalized, &row)?;
            for event in events {
                append_event_in_tx(tx, &paths.run_id, event)?;
            }
            Ok(FinalizeRunResult::Finalized)
        })?;
        if outcome == FinalizeRunResult::Finalized {
            self.notify_run_event(&paths.run_id);
        }
        Ok(outcome)
    }

    /// Atomically transition an active run into `cancel_requested` and append
    /// its `CancelRequested` + `runtime` events.
    pub fn request_cancel_atomic(&self, run_id: &str) -> Result<CancelRequestResult> {
        let run_id = validate_run_id(run_id)?;
        let database = self.database()?;
        let (_, outcome) = database.write_run::<_, RuntimeStorageError>(|tx| {
            let Some(existing) = tx.get_run(&run_id)? else {
                return Ok(CancelRequestResult::NotFound);
            };
            let mut record = record_from_stored_row(&existing)?;
            let prev_status = normalize_run_status(&record.status);
            if !matches!(
                prev_status.as_str(),
                "queued" | "running" | "waiting" | "cancel_requested"
            ) {
                return Ok(CancelRequestResult::Ignored);
            }
            let paths = self.paths_from_stored_row(&existing)?;
            mark_record_cancel_requested(&mut record);
            normalize_record_for_write(&mut record);
            let row = stored_run_row_for_write(&paths, &record)?;
            tx.write_run_record(&row)?;
            apply_run_write_notice_hook(tx, Some(&prev_status), &record, &row)?;
            append_event_in_tx(tx, &run_id, cancel_requested_event(&run_id))?;
            append_event_in_tx(
                tx,
                &run_id,
                runtime_status_event(
                    &run_id,
                    "cancel_requested",
                    None,
                    None,
                    None,
                    Some("cancel_requested_by_user".to_string()),
                ),
            )?;
            Ok(CancelRequestResult::Requested)
        })?;
        if outcome == CancelRequestResult::Requested {
            self.notify_run_event(&run_id);
        }
        Ok(outcome)
    }

    /// Atomically mark a run `cancel_requested` prior to settling orphaned work.
    pub fn mark_cancel_requested_atomic(&self, run_id: &str) -> Result<Option<RunRootPaths>> {
        let run_id = validate_run_id(run_id)?;
        let database = self.database()?;
        let (_, paths) = database.write_run::<_, RuntimeStorageError>(|tx| {
            let Some(existing) = tx.get_run(&run_id)? else {
                return Ok(None);
            };
            let mut record = record_from_stored_row(&existing)?;
            let prev_status = normalize_run_status(&record.status);
            let paths = self.paths_from_stored_row(&existing)?;
            mark_record_cancel_requested(&mut record);
            normalize_record_for_write(&mut record);
            let row = stored_run_row_for_write(&paths, &record)?;
            tx.write_run_record(&row)?;
            apply_run_write_notice_hook(tx, Some(&prev_status), &record, &row)?;
            Ok(Some(paths))
        })?;
        if paths.is_some() {
            self.notify_run_event(&run_id);
        }
        Ok(paths)
    }

    /// Atomically finalize a run as `canceled` and append its `runtime` event.
    pub fn finalize_canceled_atomic(
        &self,
        run_id: &str,
        last_error: &str,
    ) -> Result<Option<RunRootPaths>> {
        let run_id = validate_run_id(run_id)?;
        let database = self.database()?;
        let (_, paths) = database.write_run::<_, RuntimeStorageError>(|tx| {
            let Some(existing) = tx.get_run(&run_id)? else {
                return Ok(None);
            };
            let mut record = record_from_stored_row(&existing)?;
            let prev_status = normalize_run_status(&record.status);
            let paths = self.paths_from_stored_row(&existing)?;
            mark_record_canceled(&mut record, last_error);
            normalize_record_for_write(&mut record);
            let row = stored_run_row_for_write(&paths, &record)?;
            tx.write_run_record(&row)?;
            apply_run_write_notice_hook(tx, Some(&prev_status), &record, &row)?;
            append_event_in_tx(
                tx,
                &run_id,
                runtime_status_event(
                    &run_id,
                    "canceled",
                    None,
                    None,
                    None,
                    Some(last_error.to_string()),
                ),
            )?;
            Ok(Some(paths))
        })?;
        if paths.is_some() {
            self.notify_run_event(&run_id);
        }
        Ok(paths)
    }

    /// Atomically transition a run between `waiting` and `running` while
    /// refusing to clobber `cancel_requested`, `canceled`, `completed`, or
    /// `failed` states.
    pub fn transition_wait_status(&self, paths: &RunRootPaths, waiting: bool) -> Result<bool> {
        let database = self.database()?;
        let (_, updated) = database.write_run::<_, RuntimeStorageError>(|tx| {
            let Some(existing) = tx.get_run(&paths.run_id)? else {
                return Ok(false);
            };
            let mut record = record_from_stored_row(&existing)?;
            let prev_status = normalize_run_status(&record.status);
            if matches!(
                prev_status.as_str(),
                "cancel_requested" | "canceled" | "completed" | "failed"
            ) {
                return Ok(false);
            }
            if waiting {
                mark_record_waiting(&mut record);
            } else {
                mark_record_running_after_wait(&mut record);
            }
            normalize_record_for_write(&mut record);
            let row = stored_run_row_for_write(paths, &record)?;
            tx.write_run_record(&row)?;
            apply_run_write_notice_hook(tx, Some(&prev_status), &record, &row)?;
            Ok(true)
        })?;
        if updated {
            self.notify_run_event(&paths.run_id);
        }
        Ok(updated)
    }

    pub fn append_event(
        &self,
        paths: &RunRootPaths,
        event: RawRuntimeEvent,
    ) -> Result<RawRuntimeEvent> {
        let database = self.database()?;
        let (_, event) = database.write_run::<_, RuntimeStorageError>(|tx| {
            append_event_in_tx(tx, &paths.run_id, event)
        })?;
        self.notify_run_event(&paths.run_id);
        Ok(event)
    }

    pub fn read_raw_events(&self, paths: &RunRootPaths) -> Result<Vec<RawRuntimeEvent>> {
        let database = self.database()?;
        let rows = database.read(|tx| tx.all_run_events(&paths.run_id))?;
        Ok(rows.into_iter().map(stored_event_to_raw).collect())
    }

    pub fn latest_event(&self, run_id: &str) -> Result<Option<RawRuntimeEvent>> {
        let run_id = validate_run_id(run_id)?;
        let database = self.database()?;
        let row = database.read(|tx| tx.latest_event(&run_id))?;
        Ok(row.map(stored_event_to_raw))
    }

    pub fn interview_completed_events_after(
        &self,
        run_id: &str,
        after_seq: u64,
    ) -> Result<Vec<RawRuntimeEvent>> {
        let run_id = validate_run_id(run_id)?;
        let after_seq = i64::try_from(after_seq).unwrap_or(i64::MAX);
        let database = self.database()?;
        let rows = database.read(|tx| tx.interview_completed_events_after(&run_id, after_seq))?;
        Ok(rows.into_iter().map(stored_event_to_raw).collect())
    }

    pub fn clarification_events(&self, run_id: &str) -> Result<Vec<RawRuntimeEvent>> {
        let run_id = validate_run_id(run_id)?;
        let database = self.database()?;
        let rows = database.read(|tx| tx.human_gate_and_interview_events(&run_id))?;
        Ok(rows.into_iter().map(stored_event_to_raw).collect())
    }

    pub fn read_journal(&self, paths: &RunRootPaths) -> Result<Vec<attractor_core::JournalEntry>> {
        Ok(journal_entries_from_events(&self.read_raw_events(paths)?))
    }

    pub fn save_checkpoint(
        &self,
        paths: &RunRootPaths,
        checkpoint: &CheckpointState,
    ) -> Result<()> {
        let normalized = normalize_checkpoint_for_write(checkpoint);
        let value = serde_json::to_value(&normalized).map_err(|source| {
            RuntimeStorageError::json(PathBuf::from(STATE_DATABASE_FILE_NAME), source)
        })?;
        let database = self.database()?;
        database.write_run::<_, RuntimeStorageError>(|tx| {
            tx.put_checkpoint(&paths.run_id, &value)?;
            Ok(())
        })?;
        self.notify_run_event(&paths.run_id);
        Ok(())
    }

    pub fn read_checkpoint(&self, paths: &RunRootPaths) -> Result<Option<CheckpointState>> {
        let database = self.database()?;
        let value = database.read(|tx| tx.run_checkpoint(&paths.run_id))?;
        value.map(checkpoint_from_value).transpose()
    }

    pub fn write_node_artifacts(
        &self,
        paths: &RunRootPaths,
        node_id: &str,
        stage_index: u64,
        attempt: u64,
        artifacts: &NodeArtifacts,
    ) -> Result<PathBuf> {
        write_node_artifacts(paths, node_id, stage_index, attempt, artifacts)
    }

    pub fn list_artifacts(
        &self,
        paths: &RunRootPaths,
    ) -> Result<Vec<attractor_core::ArtifactInfo>> {
        list_artifacts(paths)
    }

    pub fn read_artifact(
        &self,
        paths: &RunRootPaths,
        relative_path: &str,
    ) -> Result<Option<RunArtifactFile>> {
        let relative = validate_relative_path(relative_path)?;
        let absolute_path = paths.root.join(&relative);
        let metadata = match fs::metadata(&absolute_path) {
            Ok(metadata) => metadata,
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(source) => {
                return Err(RuntimeStorageError::io(
                    "stat artifact",
                    &absolute_path,
                    source,
                ));
            }
        };
        if !metadata.is_file() {
            return Ok(None);
        }
        let canonical_run_root = fs::canonicalize(&paths.root).map_err(|source| {
            RuntimeStorageError::io("canonicalize run root", &paths.root, source)
        })?;
        let canonical_artifact = fs::canonicalize(&absolute_path).map_err(|source| {
            RuntimeStorageError::io("canonicalize artifact", &absolute_path, source)
        })?;
        if !canonical_artifact.starts_with(&canonical_run_root) {
            return Err(RuntimeStorageError::UnsafeArtifactPath {
                path: relative.to_string_lossy().replace('\\', "/"),
                reason: "resolved path must stay within the run root".to_string(),
            });
        }
        let content = fs::read(&canonical_artifact)
            .map_err(|source| RuntimeStorageError::io("read artifact", &absolute_path, source))?;
        Ok(Some(RunArtifactFile {
            relative_path: relative.to_string_lossy().replace('\\', "/"),
            absolute_path,
            content,
        }))
    }

    /// The run's flow snapshot (`artifacts/flow/flow-definition.json`),
    /// validated and normalized; None when the run has none.
    pub fn read_graph_source(&self, paths: &RunRootPaths) -> Result<Option<FlowDefinition>> {
        let path = paths
            .artifacts_dir()
            .join("flow")
            .join("flow-definition.json");
        if !path.is_file() {
            return Ok(None);
        }
        let text = fs::read_to_string(&path)
            .map_err(|source| RuntimeStorageError::io("read flow definition", &path, source))?;
        let flow = serde_json::from_str::<FlowDefinition>(&text)
            .map_err(|source| RuntimeStorageError::Json { path, source })?;
        attractor_dsl::validated_flow(flow)
            .map(Some)
            .map_err(|error| RuntimeStorageError::InvalidRuntimeGraph {
                reason: error.to_string(),
            })
    }

    pub fn materialize_result(
        &self,
        paths: &RunRootPaths,
        run_id: &str,
        status: &str,
        flow: &FlowDefinition,
        checkpoint: &CheckpointState,
        summary: Option<ResultSummaryAttempt>,
    ) -> Result<RunResult> {
        let result = build_run_result(paths, run_id, status, flow, checkpoint, summary)?;
        self.write_result(paths, &result)?;
        Ok(result)
    }

    pub fn write_result(&self, paths: &RunRootPaths, result: &RunResult) -> Result<()> {
        write_run_result(paths, result)?;
        let database = self.database()?;
        database.write_run::<_, RuntimeStorageError>(|tx| {
            if tx.bump_run_revision(&paths.run_id)? {
                tx.record_terminal_run(&paths.run_id);
                if let Some(owner) = tx.run_owner(&paths.run_id)? {
                    if owner.owner_conversation_id.is_some() {
                        tx.record_inbox_run(owner.root_run_id);
                    }
                }
            }
            Ok(())
        })?;
        // Terminal consumers wait for the result, which lands after the final event.
        self.notify_run_event(&paths.run_id);
        Ok(())
    }

    pub fn read_result(&self, paths: &RunRootPaths) -> Result<Option<RunResult>> {
        read_materialized_run_result(paths)
    }
}

pub(crate) fn is_stopped_status(status: &str) -> bool {
    matches!(
        status,
        "completed" | "failed" | "validation_error" | "canceled" | "paused"
    )
}

fn is_terminal_status(status: &str) -> bool {
    matches!(
        status,
        "completed" | "failed" | "validation_error" | "canceled"
    )
}

fn apply_run_write_notice_hook(
    tx: &mut RunWriteTransaction<'_>,
    prev_status: Option<&str>,
    record: &RunRecord,
    row: &StoredRunRow,
) -> Result<()> {
    let prev_normalized = prev_status.map(normalize_run_status);
    let new_status = row.status.as_str();
    let entered_stopped =
        is_stopped_status(new_status) && prev_normalized.as_deref() != Some(new_status);
    if entered_stopped {
        if let Some(parent_run_id) = row.parent_run_id.as_deref() {
            tx.bump_run_and_ancestors_revision(parent_run_id)?;
        }
        if let Some(owner) = tx.run_owner(&row.run_id)? {
            if owner.owner_conversation_id.is_some() {
                tx.record_inbox_run(owner.root_run_id);
            }
        }
        if is_terminal_status(new_status) {
            tx.record_terminal_run(&row.run_id);
        }
    }

    let entered_recovery_wait = new_status == "waiting"
        && record.outcome_reason_code.as_deref() == Some("recovery_decision_required");
    let resumed_from_wait_or_pause =
        matches!(prev_normalized.as_deref(), Some("waiting" | "paused")) && new_status == "running";
    if entered_recovery_wait || resumed_from_wait_or_pause {
        if let Some(owner) = tx.run_owner(&row.run_id)? {
            if owner.owner_conversation_id.is_some() {
                tx.record_inbox_run(owner.root_run_id);
            }
        }
    }
    Ok(())
}

fn append_event_in_tx(
    tx: &mut RunWriteTransaction<'_>,
    run_id: &str,
    mut event: RawRuntimeEvent,
) -> Result<RawRuntimeEvent> {
    normalize_event_for_write(run_id, &mut event);
    let payload = Value::Object(
        event
            .payload
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
    );
    let stored = tx.append_event(
        &event.run_id,
        &event.event_type,
        &event.emitted_at,
        &payload,
    )?;
    event.sequence = u64::try_from(stored.seq).ok();

    if event.event_type == "CodergenAdapter" {
        if let Some(status) = tx.run_status(&event.run_id)? {
            if !is_stopped_status(&normalize_run_status(&status)) {
                tx.bump_run_and_ancestors_revision(&event.run_id)?;
            }
        }
    }

    if matches!(
        event.event_type.as_str(),
        "human_gate" | "InterviewCompleted" | "RecoveryDecisionRequired"
    ) {
        if let Some(owner) = tx.run_owner(&event.run_id)? {
            if owner.owner_conversation_id.is_some() {
                tx.record_inbox_run(owner.root_run_id);
            }
        }
    }

    Ok(event)
}

fn stored_run_row_for_write(paths: &RunRootPaths, record: &RunRecord) -> Result<StoredRunRow> {
    let record_json = serde_json::to_value(record).map_err(|source| {
        RuntimeStorageError::json(PathBuf::from(STATE_DATABASE_FILE_NAME), source)
    })?;
    if !record_json.is_object() {
        return Err(RuntimeStorageError::UnsafeArtifactPath {
            path: STATE_DATABASE_FILE_NAME.to_string(),
            reason: "run record must serialize to a JSON object".to_string(),
        });
    }
    let run_id = if record.run_id.trim().is_empty() {
        paths.run_id.clone()
    } else {
        record.run_id.clone()
    };
    let root_run_id = record
        .root_run_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(&run_id)
        .to_string();
    Ok(StoredRunRow {
        run_id,
        project_id: paths.project_id.clone(),
        project_path: normalize_stored_path(&record.project_path),
        working_directory: normalize_stored_path(&record.working_directory),
        owner_conversation_id: extract_owner_conversation_id(record),
        title: record.title.clone(),
        status: record.status.clone(),
        parent_run_id: none_if_empty_opt(record.parent_run_id.as_deref()),
        parent_node_id: none_if_empty_opt(record.parent_node_id.as_deref()),
        root_run_id,
        child_invocation_index: record
            .child_invocation_index
            .and_then(|value| i64::try_from(value).ok()),
        sort_key: record_sort_key(record),
        revision: 0,
        record_json,
        subtree_usage_json: None,
    })
}

fn record_from_stored_row(row: &StoredRunRow) -> Result<RunRecord> {
    let mut record: RunRecord =
        serde_json::from_value(row.record_json.clone()).map_err(|source| {
            RuntimeStorageError::json(PathBuf::from(STATE_DATABASE_FILE_NAME), source)
        })?;
    normalize_record(&mut record);
    Ok(record)
}

fn checkpoint_from_value(value: Value) -> Result<CheckpointState> {
    serde_json::from_value(value).map_err(|source| {
        RuntimeStorageError::json(PathBuf::from(STATE_DATABASE_FILE_NAME), source)
    })
}

pub(crate) fn stored_event_to_raw(row: StoredRunEventRow) -> RawRuntimeEvent {
    let payload = match row.payload {
        Value::Object(map) => map.into_iter().collect(),
        _ => BTreeMap::new(),
    };
    RawRuntimeEvent {
        sequence: u64::try_from(row.seq).ok(),
        event_type: row.event_type,
        run_id: row.run_id,
        emitted_at: row.emitted_at,
        payload,
    }
}

fn normalize_stored_path(raw: &str) -> String {
    normalize_project_path(raw)
        .ok()
        .flatten()
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn extract_owner_conversation_id(record: &RunRecord) -> Option<String> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct OwnerContext {
        conversation_id: String,
    }
    let owner = record.launch_context.as_ref()?.get("context.spark_owner")?;
    serde_json::from_value::<OwnerContext>(owner.clone())
        .ok()
        .map(|owner| owner.conversation_id)
}

fn none_if_empty(value: &str) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn none_if_empty_opt(value: Option<&str>) -> Option<String> {
    value.and_then(none_if_empty)
}

fn record_sort_key(record: &RunRecord) -> String {
    let started_at = record.started_at.trim();
    if !started_at.is_empty() {
        started_at.to_string()
    } else {
        record
            .ended_at
            .as_deref()
            .unwrap_or_default()
            .trim()
            .to_string()
    }
}
