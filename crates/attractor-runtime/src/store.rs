use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use attractor_core::{
    CheckpointState, FlowDefinition, RawRuntimeEvent, RunManifest, RunRecord, RunResult,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use spark_common::project::{normalize_project_path, RunsRoot};
use spark_common::settings::SparkSettings;
use spark_storage::conversation::{ReadTransaction, STATE_DATABASE_FILE_NAME};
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
use crate::journals::{journal_entries_from_events, journal_entry_from_event};
use crate::paths::{validate_relative_path, validate_run_id, RunRootPaths};
use crate::records::{
    mark_record_cancel_requested, mark_record_canceled, mark_record_running_after_wait,
    mark_record_waiting, normalize_record, normalize_record_for_write, normalize_run_status,
};
use crate::results::{
    build_run_result, read_materialized_run_result, write_run_result, ResultSummaryAttempt,
};
use crate::usage::{estimate_model_cost, RunUsageAccumulator, TokenUsageBreakdown};
use crate::workflow_log;

#[derive(Clone)]
pub struct RunStore {
    runs_root: RunsRoot,
    db_home: PathBuf,
    database: Arc<OnceLock<Arc<StateDatabase>>>,
}

impl std::fmt::Debug for RunStore {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RunStore")
            .field("runs_root", &self.runs_root)
            .field("db_home", &self.db_home)
            .finish()
    }
}

/// The run manifest beside `flow-definition.json`: every file the run used.
pub const FLOW_FILES_MANIFEST: &str = "files.json";

/// Maximum run artifact size read into memory (50 MiB).
pub const MAX_ARTIFACT_READ_BYTES: u64 = 50 * 1024 * 1024;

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

/// Direct child metadata for pipeline detail responses without loading child
/// event payloads.
#[derive(Debug, Clone)]
pub struct ChildRunMeta {
    pub paths: RunRootPaths,
    pub record: Option<RunRecord>,
    pub checkpoint: Option<CheckpointState>,
    pub event_count: usize,
}

/// One newest-first page of journal entries from `run_events`.
#[derive(Debug, Clone)]
pub struct JournalPage {
    pub entries: Vec<attractor_core::JournalEntry>,
    pub has_older: bool,
}

/// Pending `human_gate` events for one non-terminal run in a subtree.
#[derive(Debug, Clone)]
pub struct PendingSubtreeGates {
    pub paths: RunRootPaths,
    pub status: String,
    pub events: Vec<RawRuntimeEvent>,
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
        }
    }

    /// Reconstruct a store using the exact `runs_root` and `db_home` recorded
    /// on an existing `RunRootPaths`.
    pub fn for_paths(paths: &RunRootPaths) -> Self {
        Self {
            runs_root: paths.runs_root.clone(),
            db_home: paths.db_home.clone(),
            database: Arc::new(OnceLock::new()),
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
        let (committed, ()) = database.write_run::<_, RuntimeStorageError>(|tx| {
            tx.insert_run(&row)?;
            tx.put_checkpoint(&record.run_id, &checkpoint_value)?;
            for event in init_events {
                append_event_in_tx(tx, &paths.run_id, event)?;
            }
            apply_run_write_notice_hook(&database, tx, None, &record, &row, None)?;
            Ok(())
        })?;
        if let Some(revision) = committed {
            if is_stopped_status(&row.status) {
                evict_cached_run_usage(&database, &row.run_id);
            }
            crate::signals::notify_run_status(
                database.generation(),
                &row.run_id,
                revision,
                &row.status,
            );
        }
        Ok(paths)
    }

    /// Subscribes to the live in-process stop/cancel signal for `run_id`,
    /// initializing it once from the current database status so an already
    /// stopped or canceled run starts signaled immediately.
    pub fn subscribe_stop_signal(&self, run_id: &str) -> Result<crate::signals::RunStopSignal> {
        let run_id = validate_run_id(run_id)?;
        let database = self.database()?;
        let signal = crate::signals::register_signal(&database, &run_id);
        let (watermark, status) =
            database.read(|tx| Ok((tx.watermark(), tx.run_status(&run_id)?)))?;
        signal.apply_snapshot(watermark, status.as_deref());
        Ok(signal)
    }

    #[doc(hidden)]
    pub fn has_active_stop_signal(&self, run_id: &str) -> Result<bool> {
        let run_id = validate_run_id(run_id)?;
        let database = self.database()?;
        Ok(crate::signals::has_live_signal(
            database.generation(),
            &run_id,
        ))
    }

    pub fn find_run_root(&self, run_id: &str) -> Result<Option<RunRootPaths>> {
        let run_id = validate_run_id(run_id)?;
        let database = self.database()?;
        let row = database.read(|tx| tx.get_run(&run_id))?;
        row.as_ref()
            .map(|row| self.paths_from_stored_row(row))
            .transpose()
    }

    pub fn run_exists(&self, run_id: &str) -> Result<bool> {
        let run_id = validate_run_id(run_id)?;
        let database = self.database()?;
        Ok(database.read(|tx| tx.run_exists(&run_id))?)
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

    /// Point read of `run_id` (rehydrating `launch_context` and checkpoint)
    /// with rolled-up parent usage overlaid. Stopped trees never scan
    /// `run_events`.
    pub fn read_run_meta_with_usage(&self, run_id: &str) -> Result<Option<RunMeta>> {
        let run_id = validate_run_id(run_id)?;
        let database = self.database()?;
        let data = database.read(|tx| {
            let Some(row) = tx.get_run(&run_id)? else {
                return Ok(None);
            };
            let checkpoint = tx.run_checkpoint(&run_id)?;
            let active_roots = active_root_set(tx)?;
            let mut per_run_cache = HashMap::new();
            let mut subtree_cache = HashMap::new();
            let usage = resolve_row_usage_in_tx(
                &database,
                tx,
                &row,
                &active_roots,
                &mut per_run_cache,
                &mut subtree_cache,
            )?;
            Ok(Some((row, checkpoint, usage)))
        })?;
        let Some((row, checkpoint, usage)) = data else {
            return Ok(None);
        };
        let paths = self.paths_from_stored_row(&row)?;
        let record = record_with_resolved_usage(&row, usage)?;
        let checkpoint = checkpoint.map(checkpoint_from_value).transpose()?;
        Ok(Some(RunMeta {
            paths,
            record: Some(record),
            checkpoint,
        }))
    }

    /// Point read of `run_id`'s record with rolled-up parent usage overlaid.
    /// Stopped trees never scan `run_events`.
    pub fn read_run_record_with_usage(&self, run_id: &str) -> Result<Option<RunRecord>> {
        let run_id = validate_run_id(run_id)?;
        let database = self.database()?;
        let data = database.read(|tx| {
            let Some(row) = tx.get_run(&run_id)? else {
                return Ok(None);
            };
            let active_roots = active_root_set(tx)?;
            let mut per_run_cache = HashMap::new();
            let mut subtree_cache = HashMap::new();
            let usage = resolve_row_usage_in_tx(
                &database,
                tx,
                &row,
                &active_roots,
                &mut per_run_cache,
                &mut subtree_cache,
            )?;
            Ok(Some((row, usage)))
        })?;
        data.map(|(row, usage)| record_with_resolved_usage(&row, usage))
            .transpose()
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

    /// Lists run records with rolled-up parent usage overlaid, ordered by
    /// `(sort_key DESC, run_id ASC)`, optionally filtered by normalized
    /// `project_path` or `working_directory`. Omits `launch_context` and
    /// performs zero `run_events` scans on stopped trees.
    pub fn list_run_records_with_usage_for_project(
        &self,
        normalized_project_path: Option<&str>,
    ) -> Result<Vec<RunRecord>> {
        self.list_run_records_with_usage_and_watermark(normalized_project_path)
            .map(|(_, records)| records)
    }

    /// Atomically snapshots matching run records (with rolled-up parent usage
    /// overlaid) and the database watermark inside one read transaction.
    pub fn list_run_records_with_usage_and_watermark(
        &self,
        normalized_project_path: Option<&str>,
    ) -> Result<(i64, Vec<RunRecord>)> {
        let database = self.database()?;
        let (watermark, items) = database.read(|tx| {
            let watermark = tx.watermark();
            let rows = match normalized_project_path {
                Some(project_path) => tx.list_runs_for_project(project_path)?,
                None => tx.list_runs()?,
            };
            let active_roots = active_root_set(tx)?;
            let mut per_run_cache = HashMap::new();
            let mut subtree_cache = HashMap::new();
            let mut resolved = Vec::with_capacity(rows.len());
            for row in rows {
                let usage = resolve_row_usage_in_tx(
                    &database,
                    tx,
                    &row,
                    &active_roots,
                    &mut per_run_cache,
                    &mut subtree_cache,
                )?;
                resolved.push((row, usage));
            }
            Ok((watermark, resolved))
        })?;
        let records = items
            .into_iter()
            .map(|(row, usage)| record_with_resolved_usage(&row, usage))
            .collect::<Result<Vec<_>>>()?;
        Ok((watermark, records))
    }

    /// Reads runs with `since_revision < revision <= watermark` via
    /// `INDEXED BY runs_revision`, overlaying persisted or live rolled-up
    /// parent usage, and returning the new watermark in one snapshot.
    pub fn list_changed_run_records_with_usage(
        &self,
        since_revision: i64,
        normalized_project_path: Option<&str>,
    ) -> Result<(i64, Vec<RunRecord>)> {
        let database = self.database()?;
        let (watermark, items) = database.read(|tx| {
            let watermark = tx.watermark();
            if watermark <= since_revision {
                return Ok((watermark, Vec::new()));
            }
            let rows = tx.runs_changed_since(since_revision, normalized_project_path)?;
            if rows.is_empty() {
                return Ok((watermark, Vec::new()));
            }
            let active_roots = active_root_set(tx)?;
            let mut per_run_cache = HashMap::new();
            let mut subtree_cache = HashMap::new();
            let mut resolved = Vec::with_capacity(rows.len());
            for row in rows {
                let usage = resolve_row_usage_in_tx(
                    &database,
                    tx,
                    &row,
                    &active_roots,
                    &mut per_run_cache,
                    &mut subtree_cache,
                )?;
                resolved.push((row, usage));
            }
            Ok((watermark, resolved))
        })?;
        let records = items
            .into_iter()
            .map(|(row, usage)| record_with_resolved_usage(&row, usage))
            .collect::<Result<Vec<_>>>()?;
        Ok((watermark, records))
    }

    /// Currently waiting runs (`status = 'waiting'`) via `runs_active`,
    /// omitting `launch_context`.
    pub fn list_waiting_run_records(&self) -> Result<Vec<RunRecord>> {
        let database = self.database()?;
        let rows = database.read(|tx| tx.list_waiting_runs())?;
        rows.iter().map(record_from_stored_row).collect()
    }

    /// Active run trees plus failed runs eligible for startup recovery
    /// (restart-marked or mid-retry-preparation), along with their lineage
    /// parents and the set of failed seed run IDs. Never loads unrelated
    /// historical terminal runs.
    pub fn list_recovery_candidate_runs(&self) -> Result<(Vec<RunRecord>, HashSet<String>)> {
        let database = self.database()?;
        let (rows, failed_seeds) = database.read(|tx| tx.list_recovery_candidate_runs())?;
        let records = rows
            .iter()
            .map(record_from_stored_row)
            .collect::<Result<Vec<_>>>()?;
        Ok((records, failed_seeds))
    }

    /// Every run sharing `root_run_id` via `runs_root`, omitting `launch_context`.
    pub fn list_runs_by_root(&self, root_run_id: &str) -> Result<Vec<RunRecord>> {
        let database = self.database()?;
        let rows = database.read(|tx| tx.list_runs_by_root(root_run_id))?;
        rows.iter().map(record_from_stored_row).collect()
    }

    /// Run IDs in the full run tree containing `run_id` (via `runs_root`).
    /// Returns an empty list when `run_id` does not exist.
    pub fn list_tree_run_ids(&self, run_id: &str) -> Result<Vec<String>> {
        let run_id = validate_run_id(run_id)?;
        let database = self.database()?;
        Ok(database.read(|tx| {
            let Some(row) = tx.get_run(&run_id)? else {
                return Ok(Vec::new());
            };
            let tree = tx.list_runs_by_root(&row.root_run_id)?;
            Ok(tree.into_iter().map(|entry| entry.run_id).collect())
        })?)
    }

    /// Run IDs in the subtree rooted at `run_id`, with `run_id` first when present.
    pub fn list_subtree_run_ids(&self, run_id: &str) -> Result<Vec<String>> {
        let run_id = validate_run_id(run_id)?;
        let database = self.database()?;
        let mut ids: Vec<String> = database.read(|tx| {
            Ok(tx
                .list_subtree_runs(&run_id)?
                .into_iter()
                .map(|row| row.run_id)
                .collect())
        })?;
        if let Some(pos) = ids.iter().position(|id| id == &run_id) {
            if pos != 0 {
                let root = ids.remove(pos);
                ids.insert(0, root);
            }
        }
        Ok(ids)
    }

    pub fn list_direct_children(&self, parent_run_id: &str) -> Result<Vec<RunRecord>> {
        let database = self.database()?;
        let rows = database.read(|tx| tx.list_direct_children(parent_run_id))?;
        rows.iter().map(record_from_stored_row).collect()
    }

    /// Direct children of `parent_run_id` with checkpoints, `COUNT(*)` event
    /// counts, and rolled-up usage, without loading full child event logs.
    pub fn list_child_run_metas(&self, parent_run_id: &str) -> Result<Vec<ChildRunMeta>> {
        let database = self.database()?;
        let items = database.read(|tx| {
            let rows = tx.list_direct_children(parent_run_id)?;
            let active_roots = active_root_set(tx)?;
            let mut per_run_cache = HashMap::new();
            let mut subtree_cache = HashMap::new();
            let mut result = Vec::with_capacity(rows.len());
            for row in rows {
                let checkpoint = tx.run_checkpoint(&row.run_id)?;
                let event_count = tx.count_run_events(&row.run_id)?;
                let usage = resolve_row_usage_in_tx(
                    &database,
                    tx,
                    &row,
                    &active_roots,
                    &mut per_run_cache,
                    &mut subtree_cache,
                )?;
                result.push((row, checkpoint, event_count, usage));
            }
            Ok(result)
        })?;
        let mut children = Vec::with_capacity(items.len());
        for (row, checkpoint, event_count, usage) in items {
            let paths = self.paths_from_stored_row(&row)?;
            let record = record_with_resolved_usage(&row, usage)?;
            let checkpoint = checkpoint.map(checkpoint_from_value).transpose()?;
            children.push(ChildRunMeta {
                paths,
                record: Some(record),
                checkpoint,
                event_count: usize::try_from(event_count).unwrap_or(0),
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
        let database = self.database()?;
        let (committed, status) = database.write_run::<_, RuntimeStorageError>(|tx| {
            let prev_status = tx.run_status(&normalized.run_id)?;
            let stop_usage = refresh_record_for_stop_in_tx(
                &database,
                tx,
                prev_status.as_deref(),
                &mut normalized,
            )?;
            let row = stored_run_row_for_write(paths, &normalized)?;
            if prev_status.is_some() {
                tx.write_run_record(&row)?;
            } else {
                tx.insert_run(&row)?;
            }
            apply_run_write_notice_hook(
                &database,
                tx,
                prev_status.as_deref(),
                &normalized,
                &row,
                stop_usage,
            )?;
            Ok(row.status)
        })?;
        if let Some(revision) = committed {
            if is_stopped_status(&status) {
                evict_cached_run_usage(&database, &normalized.run_id);
            }
            crate::signals::notify_run_status(
                database.generation(),
                &normalized.run_id,
                revision,
                &status,
            );
        }
        Ok(())
    }

    pub fn update_run_record<F>(&self, run_id: &str, update: F) -> Result<Option<RunRecord>>
    where
        F: FnOnce(&mut RunRecord),
    {
        let run_id = validate_run_id(run_id)?;
        let database = self.database()?;
        let (committed, updated) = database.write_run::<_, RuntimeStorageError>(|tx| {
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
            let stop_usage =
                refresh_record_for_stop_in_tx(&database, tx, Some(&prev_status), &mut record)?;
            let row = stored_run_row_for_write(&paths, &record)?;
            tx.write_run_record(&row)?;
            apply_run_write_notice_hook(
                &database,
                tx,
                Some(&prev_status),
                &record,
                &row,
                stop_usage,
            )?;
            Ok(Some(record))
        })?;
        if let (Some(revision), Some(record)) = (committed, updated.as_ref()) {
            if is_stopped_status(&record.status) {
                evict_cached_run_usage(&database, &record.run_id);
            }
            crate::signals::notify_run_status(
                database.generation(),
                &record.run_id,
                revision,
                &record.status,
            );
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
        let database = self.database()?;
        let (committed, (outcome, status, usage_updates)) = database
            .write_run::<_, RuntimeStorageError>(|tx| {
                let prev_status = tx.run_status(&normalized.run_id)?;
                if honor_cancel
                    && prev_status.as_deref().map(normalize_run_status).as_deref()
                        == Some("cancel_requested")
                {
                    return Ok((
                        FinalizeRunResult::CancelRequested,
                        normalized.status.clone(),
                        Vec::new(),
                    ));
                }
                let stop_usage = refresh_record_for_stop_in_tx(
                    &database,
                    tx,
                    prev_status.as_deref(),
                    &mut normalized,
                )?;
                let row = stored_run_row_for_write(paths, &normalized)?;
                if prev_status.is_some() {
                    tx.write_run_record(&row)?;
                } else {
                    tx.insert_run(&row)?;
                }
                let mut updates = Vec::new();
                for event in events {
                    let (_, usage_update) = append_event_in_tx(tx, &paths.run_id, event)?;
                    if let Some(update) = usage_update {
                        updates.push(update);
                    }
                }
                apply_run_write_notice_hook(
                    &database,
                    tx,
                    prev_status.as_deref(),
                    &normalized,
                    &row,
                    stop_usage,
                )?;
                Ok((FinalizeRunResult::Finalized, row.status, updates))
            })?;
        if let Some(revision) = committed {
            if is_stopped_status(&status) {
                evict_cached_run_usage(&database, &normalized.run_id);
            } else {
                for update in usage_updates {
                    apply_cached_usage_append(&database, update);
                }
            }
            crate::signals::notify_run_status(
                database.generation(),
                &normalized.run_id,
                revision,
                &status,
            );
        }
        Ok(outcome)
    }

    /// Atomically transition an active run into `cancel_requested` and append
    /// its `CancelRequested` + `runtime` events.
    pub fn request_cancel_atomic(&self, run_id: &str) -> Result<CancelRequestResult> {
        let run_id = validate_run_id(run_id)?;
        let database = self.database()?;
        let (committed, outcome) = database.write_run::<_, RuntimeStorageError>(|tx| {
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
            apply_run_write_notice_hook(&database, tx, Some(&prev_status), &record, &row, None)?;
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
        if let Some(revision) = committed {
            crate::signals::notify_run_status(
                database.generation(),
                &run_id,
                revision,
                "cancel_requested",
            );
        }
        Ok(outcome)
    }

    /// Atomically mark a run `cancel_requested` prior to settling orphaned work.
    pub fn mark_cancel_requested_atomic(&self, run_id: &str) -> Result<Option<RunRootPaths>> {
        let run_id = validate_run_id(run_id)?;
        let database = self.database()?;
        let (committed, paths) = database.write_run::<_, RuntimeStorageError>(|tx| {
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
            apply_run_write_notice_hook(&database, tx, Some(&prev_status), &record, &row, None)?;
            Ok(Some(paths))
        })?;
        if let Some(revision) = committed {
            crate::signals::notify_run_status(
                database.generation(),
                &run_id,
                revision,
                "cancel_requested",
            );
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
        let (committed, paths) = database.write_run::<_, RuntimeStorageError>(|tx| {
            let Some(existing) = tx.get_run(&run_id)? else {
                return Ok(None);
            };
            let mut record = record_from_stored_row(&existing)?;
            let prev_status = normalize_run_status(&record.status);
            let paths = self.paths_from_stored_row(&existing)?;
            mark_record_canceled(&mut record, last_error);
            normalize_record_for_write(&mut record);
            let stop_usage =
                refresh_record_for_stop_in_tx(&database, tx, Some(&prev_status), &mut record)?;
            let row = stored_run_row_for_write(&paths, &record)?;
            tx.write_run_record(&row)?;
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
            apply_run_write_notice_hook(
                &database,
                tx,
                Some(&prev_status),
                &record,
                &row,
                stop_usage,
            )?;
            Ok(Some(paths))
        })?;
        if let Some(revision) = committed {
            evict_cached_run_usage(&database, &run_id);
            crate::signals::notify_run_status(database.generation(), &run_id, revision, "canceled");
        }
        Ok(paths)
    }

    /// Atomically transition a run between `waiting` and `running` while
    /// refusing to clobber `cancel_requested`, `canceled`, `completed`, or
    /// `failed` states.
    pub fn transition_wait_status(&self, paths: &RunRootPaths, waiting: bool) -> Result<bool> {
        let database = self.database()?;
        let (committed, updated) = database.write_run::<_, RuntimeStorageError>(|tx| {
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
            apply_run_write_notice_hook(&database, tx, Some(&prev_status), &record, &row, None)?;
            Ok(true)
        })?;
        if let Some(revision) = committed {
            crate::signals::notify_run_status(
                database.generation(),
                &paths.run_id,
                revision,
                if waiting { "waiting" } else { "running" },
            );
        }
        Ok(updated)
    }

    pub fn append_event(
        &self,
        paths: &RunRootPaths,
        event: RawRuntimeEvent,
    ) -> Result<RawRuntimeEvent> {
        let database = self.database()?;
        let (committed, (event, usage_update)) =
            database.write_run::<_, RuntimeStorageError>(|tx| {
                append_event_in_tx(tx, &paths.run_id, event)
            })?;
        if committed.is_some() {
            if let Some(update) = usage_update {
                apply_cached_usage_append(&database, update);
            }
        }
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

    /// Paginated newest-first journal slice for `run_id`, checking `runs`
    /// existence first (`Ok(None)` when unknown).
    pub fn read_journal_page(
        &self,
        run_id: &str,
        before_sequence: Option<u64>,
        limit: usize,
    ) -> Result<Option<JournalPage>> {
        let run_id = validate_run_id(run_id)?;
        let before_seq = before_sequence.map(|seq| i64::try_from(seq).unwrap_or(i64::MAX));
        let fetch_limit = limit.saturating_add(1);
        let database = self.database()?;
        let rows = database.read(|tx| {
            if !tx.run_exists(&run_id)? {
                return Ok(None);
            }
            Ok(Some(tx.events_before(&run_id, before_seq, fetch_limit)?))
        })?;
        let Some(mut rows) = rows else {
            return Ok(None);
        };
        let has_older = rows.len() > limit;
        rows.truncate(limit);
        let entries = rows
            .into_iter()
            .filter_map(|row| journal_entry_from_event(&stored_event_to_raw(row)))
            .collect();
        Ok(Some(JournalPage { entries, has_older }))
    }

    /// Ascending journal entries strictly after `after_sequence`, checking
    /// `runs` existence first (`Ok(None)` when unknown).
    pub fn read_journal_after(
        &self,
        run_id: &str,
        after_sequence: u64,
    ) -> Result<Option<Vec<attractor_core::JournalEntry>>> {
        let run_id = validate_run_id(run_id)?;
        let after_seq = i64::try_from(after_sequence).unwrap_or(i64::MAX);
        let database = self.database()?;
        let rows = database.read(|tx| {
            if !tx.run_exists(&run_id)? {
                return Ok(None);
            }
            Ok(Some(tx.events_after(&run_id, after_seq)?))
        })?;
        let Some(rows) = rows else {
            return Ok(None);
        };
        Ok(Some(
            rows.into_iter()
                .filter_map(|row| journal_entry_from_event(&stored_event_to_raw(row)))
                .collect(),
        ))
    }

    /// `CodergenAdapter` journal entries for `run_id`, in ascending sequence order.
    pub fn read_codergen_journal_entries(
        &self,
        run_id: &str,
    ) -> Result<Vec<attractor_core::JournalEntry>> {
        let run_id = validate_run_id(run_id)?;
        let database = self.database()?;
        let rows = database.read(|tx| tx.codergen_adapter_events(&run_id))?;
        Ok(rows
            .into_iter()
            .filter_map(|row| journal_entry_from_event(&stored_event_to_raw(row)))
            .collect())
    }

    /// Incremental per-run usage projection backed by the in-process active
    /// `RunUsageAccumulator` cache (lazily seeded on cold read, caught up
    /// incrementally on direct SQLite inserts, and $O(1)$ on cache hits).
    pub fn read_run_usage_breakdown(
        &self,
        run_id: &str,
        fallback_model: &str,
    ) -> Result<Option<TokenUsageBreakdown>> {
        let run_id = validate_run_id(run_id)?;
        let database = self.database()?;
        Ok(database.read(|tx| {
            let cache_entry = tx
                .run_status(&run_id)?
                .is_none_or(|status| !is_stopped_status(&normalize_run_status(&status)));
            resolve_single_run_usage_cached(
                &database,
                &run_id,
                fallback_model,
                cache_entry,
                |id| tx.latest_codergen_adapter_seq(id),
                |id, after| tx.codergen_adapter_events_after(id, after),
                |id| tx.codergen_adapter_events(id),
            )
        })?)
    }

    /// Pending `human_gate` events across `run_id`'s subtree (ordered with
    /// `run_id` first), skipping terminal runs and returning `Ok(None)` when
    /// `run_id` does not exist.
    pub fn read_subtree_pending_gates(
        &self,
        run_id: &str,
    ) -> Result<Option<Vec<PendingSubtreeGates>>> {
        let run_id = validate_run_id(run_id)?;
        let database = self.database()?;
        let data = database.read(|tx| {
            let mut subtree = tx.list_subtree_runs(&run_id)?;
            if subtree.is_empty() {
                return Ok(None);
            }
            if let Some(pos) = subtree.iter().position(|row| row.run_id == run_id) {
                if pos != 0 {
                    let root = subtree.remove(pos);
                    subtree.insert(0, root);
                }
            }
            let mut pending = Vec::new();
            for row in subtree {
                let status = normalize_run_status(&row.status);
                if is_terminal_status(&status) {
                    continue;
                }
                let events = tx.pending_human_gates(&row.run_id)?;
                if !events.is_empty() {
                    pending.push((row, status, events));
                }
            }
            Ok(Some(pending))
        })?;
        let Some(items) = data else {
            return Ok(None);
        };
        items
            .into_iter()
            .map(|(row, status, events)| {
                let paths = self.paths_from_stored_row(&row)?;
                let events = events.into_iter().map(stored_event_to_raw).collect();
                Ok(PendingSubtreeGates {
                    paths,
                    status,
                    events,
                })
            })
            .collect::<Result<Vec<_>>>()
            .map(Some)
    }

    /// Chronologically ordered (`ORDER BY seq ASC`) stage lifecycle events for
    /// each run in `run_ids` whose persisted status is `"running"`.
    pub fn running_stage_events(
        &self,
        run_ids: &[String],
    ) -> Result<Vec<(RunRootPaths, Vec<RawRuntimeEvent>)>> {
        let database = self.database()?;
        let items = database.read(|tx| {
            let mut active = Vec::new();
            for run_id in run_ids {
                let Some(status) = tx.run_status(run_id)? else {
                    continue;
                };
                if normalize_run_status(&status) != "running" {
                    continue;
                }
                let Some(row) = tx.get_run(run_id)? else {
                    continue;
                };
                let events = tx.stage_events(run_id)?;
                active.push((row, events));
            }
            Ok(active)
        })?;
        items
            .into_iter()
            .map(|(row, events)| {
                let paths = self.paths_from_stored_row(&row)?;
                let events = events.into_iter().map(stored_event_to_raw).collect();
                Ok((paths, events))
            })
            .collect()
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
        let relative_display = relative.to_string_lossy().replace('\\', "/");
        if !canonical_artifact.starts_with(&canonical_run_root) {
            return Err(RuntimeStorageError::UnsafeArtifactPath {
                path: relative_display,
                reason: "resolved path must stay within the run root".to_string(),
            });
        }
        let file = fs::File::open(&canonical_artifact)
            .map_err(|source| RuntimeStorageError::io("read artifact", &absolute_path, source))?;
        let file_size = file
            .metadata()
            .map_err(|source| RuntimeStorageError::io("stat artifact", &absolute_path, source))?
            .len();
        if file_size > MAX_ARTIFACT_READ_BYTES {
            return Err(RuntimeStorageError::ArtifactTooLarge {
                path: relative_display,
                size_bytes: file_size,
                max_bytes: MAX_ARTIFACT_READ_BYTES,
            });
        }
        let mut content = Vec::new();
        file.take(MAX_ARTIFACT_READ_BYTES + 1)
            .read_to_end(&mut content)
            .map_err(|source| RuntimeStorageError::io("read artifact", &absolute_path, source))?;
        if content.len() as u64 > MAX_ARTIFACT_READ_BYTES {
            return Err(RuntimeStorageError::ArtifactTooLarge {
                path: relative_display,
                size_bytes: content.len() as u64,
                max_bytes: MAX_ARTIFACT_READ_BYTES,
            });
        }
        Ok(Some(RunArtifactFile {
            relative_path: relative_display,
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

#[derive(Debug, Clone)]
struct CachedRunUsage {
    generation: String,
    fallback_model: String,
    last_seq: i64,
    accumulator: RunUsageAccumulator,
}

type RunUsageCacheKey = (PathBuf, String);

fn run_usage_cache() -> &'static Mutex<HashMap<RunUsageCacheKey, CachedRunUsage>> {
    static CACHE: OnceLock<Mutex<HashMap<RunUsageCacheKey, CachedRunUsage>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

struct CachedUsageAppend {
    run_id: String,
    prev_seq: i64,
    new_seq: i64,
    fallback_model: String,
    entry: attractor_core::JournalEntry,
}

fn apply_cached_usage_append(database: &StateDatabase, update: CachedUsageAppend) {
    let key = (database.path().to_path_buf(), update.run_id);
    let generation = database.generation();
    let mut cache = run_usage_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    match cache.get_mut(&key) {
        Some(existing)
            if existing.generation == generation
                && existing.fallback_model == update.fallback_model
                && existing.last_seq == update.prev_seq =>
        {
            existing.accumulator.apply_entry(&update.entry);
            existing.last_seq = update.new_seq;
        }
        _ if update.prev_seq == 0 => {
            let mut accumulator = RunUsageAccumulator::new(&update.fallback_model);
            accumulator.apply_entry(&update.entry);
            cache.insert(
                key,
                CachedRunUsage {
                    generation: generation.to_string(),
                    fallback_model: update.fallback_model,
                    last_seq: update.new_seq,
                    accumulator,
                },
            );
        }
        Some(_) => {
            // Gap or out-of-order commit notification: drop so the next read
            // re-seeds cleanly against SQLite state.
            cache.remove(&key);
        }
        None => {}
    }
}

fn evict_cached_run_usage(database: &StateDatabase, run_id: &str) {
    let mut cache = run_usage_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    cache.remove(&(database.path().to_path_buf(), run_id.to_string()));
}

fn resolve_single_run_usage_cached(
    database: &StateDatabase,
    run_id: &str,
    fallback_model: &str,
    cache_entry: bool,
    mut latest_seq_fn: impl FnMut(&str) -> spark_storage::Result<i64>,
    mut events_after_fn: impl FnMut(&str, i64) -> spark_storage::Result<Vec<StoredRunEventRow>>,
    mut all_events_fn: impl FnMut(&str) -> spark_storage::Result<Vec<StoredRunEventRow>>,
) -> spark_storage::Result<Option<TokenUsageBreakdown>> {
    let db_latest_seq = latest_seq_fn(run_id)?;
    let key = (database.path().to_path_buf(), run_id.to_string());
    let generation = database.generation();
    if db_latest_seq == 0 {
        if cache_entry {
            let mut cache = run_usage_cache()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            cache.remove(&key);
        }
        return Ok(None);
    }

    enum Lookup {
        Hit(Option<TokenUsageBreakdown>),
        CatchUp {
            from_seq: i64,
            accumulator: RunUsageAccumulator,
        },
        Miss,
    }

    let lookup = {
        let cache = run_usage_cache()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match cache.get(&key) {
            Some(cached)
                if cached.generation == generation && cached.fallback_model == fallback_model =>
            {
                if cached.last_seq == db_latest_seq {
                    Lookup::Hit(cached.accumulator.breakdown())
                } else if cached.last_seq < db_latest_seq {
                    Lookup::CatchUp {
                        from_seq: cached.last_seq,
                        accumulator: cached.accumulator.clone(),
                    }
                } else {
                    Lookup::Miss
                }
            }
            _ => Lookup::Miss,
        }
    };

    let (accumulator, final_seq) = match lookup {
        Lookup::Hit(breakdown) => return Ok(breakdown),
        Lookup::CatchUp {
            from_seq,
            mut accumulator,
        } => {
            let delta = events_after_fn(run_id, from_seq)?;
            let mut applied_seq = from_seq;
            for event in delta {
                applied_seq = applied_seq.max(event.seq);
                if let Some(entry) = journal_entry_from_event(&stored_event_to_raw(event)) {
                    accumulator.apply_entry(&entry);
                }
            }
            (accumulator, applied_seq.max(db_latest_seq))
        }
        Lookup::Miss => {
            let events = all_events_fn(run_id)?;
            let mut accumulator = RunUsageAccumulator::new(fallback_model);
            let mut applied_seq = 0;
            for event in events {
                applied_seq = applied_seq.max(event.seq);
                if let Some(entry) = journal_entry_from_event(&stored_event_to_raw(event)) {
                    accumulator.apply_entry(&entry);
                }
            }
            (accumulator, applied_seq.max(db_latest_seq))
        }
    };

    let breakdown = accumulator.breakdown();
    if cache_entry {
        let mut cache = run_usage_cache()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let should_store = cache.get(&key).is_none_or(|existing| {
            existing.generation != generation
                || existing.fallback_model != fallback_model
                || existing.last_seq < final_seq
        });
        if should_store {
            cache.insert(
                key,
                CachedRunUsage {
                    generation: generation.to_string(),
                    fallback_model: fallback_model.to_string(),
                    last_seq: final_seq,
                    accumulator,
                },
            );
        }
    }
    Ok(breakdown)
}

/// Refreshes a run's own persisted usage fields from the cached incremental
/// accumulator whenever it transitions into a stopped status, so callers that
/// stop a run directly (e.g. `fail_recovery`, `finish_launch_failure`,
/// cancellation, or tests) never persist a stale or missing breakdown into
/// `record_json` or ancestor `subtree_usage_json` rollups.
///
/// Returns `Some(breakdown)` when the transition entered a stopped status (even
/// if `breakdown` itself is `None`), so `apply_run_write_notice_hook` can reuse
/// the resolved value without re-querying.
fn refresh_record_for_stop_in_tx(
    database: &StateDatabase,
    tx: &RunWriteTransaction<'_>,
    prev_status: Option<&str>,
    record: &mut RunRecord,
) -> spark_storage::Result<Option<Option<TokenUsageBreakdown>>> {
    let entered_stopped = is_stopped_status(&record.status)
        && prev_status.map(normalize_run_status).as_deref() != Some(record.status.as_str());
    if !entered_stopped {
        return Ok(None);
    }
    let breakdown = resolve_single_run_usage_cached(
        database,
        &record.run_id,
        &record.model,
        false,
        |id| tx.latest_codergen_adapter_seq(id),
        |id, after| tx.codergen_adapter_events_after(id, after),
        |id| tx.codergen_adapter_events(id),
    )?;
    if let Some(breakdown) = breakdown.as_ref() {
        apply_usage_breakdown(record, breakdown);
    }
    Ok(Some(breakdown))
}

fn apply_run_write_notice_hook(
    database: &StateDatabase,
    tx: &mut RunWriteTransaction<'_>,
    prev_status: Option<&str>,
    record: &RunRecord,
    row: &StoredRunRow,
    stopped_own_usage: Option<Option<TokenUsageBreakdown>>,
) -> Result<()> {
    let prev_normalized = prev_status.map(normalize_run_status);
    let new_status = row.status.as_str();
    if prev_status.is_none() && row.parent_run_id.is_none() {
        let milestone = workflow_log::started_milestone(record);
        let value = serde_json::to_value(&milestone).map_err(|source| {
            RuntimeStorageError::json(PathBuf::from(STATE_DATABASE_FILE_NAME), source)
        })?;
        tx.insert_workflow_milestone(&milestone.id, value)?;
    }
    let entered_stopped =
        is_stopped_status(new_status) && prev_normalized.as_deref() != Some(new_status);
    if entered_stopped {
        let mut per_run_cache = HashMap::new();
        let own_usage = match stopped_own_usage {
            Some(resolved) => resolved,
            None => resolve_single_run_usage_cached(
                database,
                &row.run_id,
                &record.model,
                false,
                |id| tx.latest_codergen_adapter_seq(id),
                |id, after| tx.codergen_adapter_events_after(id, after),
                |id| tx.codergen_adapter_events(id),
            )?,
        };
        per_run_cache.insert(row.run_id.clone(), own_usage);
        let mut subtree_cache = HashMap::new();
        let own_subtree = tx.list_subtree_runs(&row.run_id)?;
        if own_subtree.len() > 1 {
            let usage = compute_subtree_breakdown_cached(
                database,
                &row.run_id,
                &own_subtree,
                true,
                &mut per_run_cache,
                &mut subtree_cache,
                |id| tx.latest_codergen_adapter_seq(id),
                |id, after| tx.codergen_adapter_events_after(id, after),
                |id| tx.codergen_adapter_events(id),
            )?
            .map(|breakdown| subtree_usage_value(&breakdown));
            tx.set_subtree_usage(&row.run_id, usage.as_ref())?;
        }
        if row.parent_run_id.is_some() {
            for ancestor_id in tx.ancestor_run_ids(&row.run_id)? {
                let ancestor_subtree = tx.list_subtree_runs(&ancestor_id)?;
                let usage = compute_subtree_breakdown_cached(
                    database,
                    &ancestor_id,
                    &ancestor_subtree,
                    true,
                    &mut per_run_cache,
                    &mut subtree_cache,
                    |id| tx.latest_codergen_adapter_seq(id),
                    |id, after| tx.codergen_adapter_events_after(id, after),
                    |id| tx.codergen_adapter_events(id),
                )?
                .map(|breakdown| subtree_usage_value(&breakdown));
                tx.set_subtree_usage(&ancestor_id, usage.as_ref())?;
            }
        }
        if let Some(owner) = tx.run_owner(&row.run_id)? {
            if owner.owner_conversation_id.is_some() {
                tx.record_inbox_run(owner.root_run_id);
            }
        }
        if is_terminal_status(new_status) {
            if row.parent_run_id.is_none() {
                if let Some(milestone) = workflow_log::terminal_milestone(record, new_status) {
                    let value = serde_json::to_value(&milestone).map_err(|source| {
                        RuntimeStorageError::json(PathBuf::from(STATE_DATABASE_FILE_NAME), source)
                    })?;
                    tx.insert_workflow_milestone(&milestone.id, value)?;
                }
            }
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
) -> Result<(RawRuntimeEvent, Option<CachedUsageAppend>)> {
    normalize_event_for_write(run_id, &mut event);
    let is_codergen = event.event_type == "CodergenAdapter";
    let prev_codergen_seq = if is_codergen {
        tx.latest_codergen_adapter_seq(&event.run_id)?
    } else {
        0
    };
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

    let mut usage_update = None;
    if is_codergen {
        if let Some((status, fallback_model)) = tx.run_status_and_model(&event.run_id)? {
            if !is_stopped_status(&normalize_run_status(&status)) {
                tx.bump_run_and_ancestors_revision(&event.run_id)?;
                if let Some(entry) = journal_entry_from_event(&event) {
                    usage_update = Some(CachedUsageAppend {
                        run_id: event.run_id.clone(),
                        prev_seq: prev_codergen_seq,
                        new_seq: stored.seq,
                        fallback_model,
                        entry,
                    });
                }
            }
        }
    }

    if matches!(
        event.event_type.as_str(),
        "human_gate" | "HumanInterventionRequested" | "ChildInterventionRequested"
    ) {
        if let Some(entry) = journal_entry_from_event(&event) {
            if entry.source_scope != "child"
                && entry
                    .question_id
                    .as_deref()
                    .is_some_and(|value| !value.is_empty())
            {
                if let Some(run_row) = tx.get_run(&event.run_id)? {
                    if run_row.parent_run_id.is_none() {
                        let record = record_from_stored_row(&run_row)?;
                        if let Some(milestone) = workflow_log::waiting_milestone(&record, &entry) {
                            let value = serde_json::to_value(&milestone).map_err(|source| {
                                RuntimeStorageError::json(
                                    PathBuf::from(STATE_DATABASE_FILE_NAME),
                                    source,
                                )
                            })?;
                            tx.insert_workflow_milestone(&milestone.id, value)?;
                        }
                    }
                }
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

    Ok((event, usage_update))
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

enum ResolvedUsage {
    None,
    Persisted(Value),
    Live(TokenUsageBreakdown),
}

fn active_root_set(tx: &ReadTransaction<'_>) -> spark_storage::Result<HashSet<String>> {
    Ok(tx.active_root_run_ids()?.into_iter().collect())
}

fn resolve_row_usage_in_tx(
    database: &StateDatabase,
    tx: &ReadTransaction<'_>,
    row: &StoredRunRow,
    active_roots: &HashSet<String>,
    per_run_cache: &mut HashMap<String, Option<TokenUsageBreakdown>>,
    subtree_cache: &mut HashMap<String, Option<TokenUsageBreakdown>>,
) -> spark_storage::Result<ResolvedUsage> {
    if active_roots.contains(&row.root_run_id) {
        if let Some(cached) = subtree_cache.get(&row.run_id) {
            return Ok(cached
                .clone()
                .map_or(ResolvedUsage::None, ResolvedUsage::Live));
        }
        let subtree = tx.list_subtree_runs(&row.run_id)?;
        let breakdown = compute_subtree_breakdown_cached(
            database,
            &row.run_id,
            &subtree,
            false,
            per_run_cache,
            subtree_cache,
            |id| tx.latest_codergen_adapter_seq(id),
            |id, after| tx.codergen_adapter_events_after(id, after),
            |id| tx.codergen_adapter_events(id),
        )?;
        Ok(breakdown.map_or(ResolvedUsage::None, ResolvedUsage::Live))
    } else if let Some(subtree_usage) = row.subtree_usage_json.clone() {
        Ok(ResolvedUsage::Persisted(subtree_usage))
    } else {
        Ok(ResolvedUsage::None)
    }
}

#[allow(clippy::too_many_arguments)]
fn compute_subtree_breakdown_cached(
    database: &StateDatabase,
    root_run_id: &str,
    subtree: &[StoredRunRow],
    recompute_root: bool,
    per_run_cache: &mut HashMap<String, Option<TokenUsageBreakdown>>,
    subtree_cache: &mut HashMap<String, Option<TokenUsageBreakdown>>,
    mut latest_seq_fn: impl FnMut(&str) -> spark_storage::Result<i64>,
    mut events_after_fn: impl FnMut(&str, i64) -> spark_storage::Result<Vec<StoredRunEventRow>>,
    mut all_events_fn: impl FnMut(&str) -> spark_storage::Result<Vec<StoredRunEventRow>>,
) -> spark_storage::Result<Option<TokenUsageBreakdown>> {
    let mut index_by_id: HashMap<&str, usize> = HashMap::with_capacity(subtree.len());
    for (idx, row) in subtree.iter().enumerate() {
        index_by_id.insert(row.run_id.as_str(), idx);
    }
    let Some(&root_idx) = index_by_id.get(root_run_id) else {
        return Ok(None);
    };

    let mut children: Vec<Vec<usize>> = vec![Vec::new(); subtree.len()];
    for (idx, row) in subtree.iter().enumerate() {
        if idx == root_idx {
            continue;
        }
        if let Some(parent_id) = row.parent_run_id.as_deref() {
            if let Some(&parent_idx) = index_by_id.get(parent_id) {
                if parent_idx != idx {
                    children[parent_idx].push(idx);
                }
            }
        }
    }

    let is_stopped: Vec<bool> = subtree
        .iter()
        .map(|row| is_stopped_status(&normalize_run_status(&row.status)))
        .collect();
    let mut all_stopped: Vec<Option<bool>> = vec![None; subtree.len()];
    let mut visiting = vec![false; subtree.len()];

    fn compute_all_stopped(
        idx: usize,
        children: &[Vec<usize>],
        is_stopped: &[bool],
        all_stopped: &mut [Option<bool>],
        visiting: &mut [bool],
    ) -> bool {
        if let Some(val) = all_stopped[idx] {
            return val;
        }
        if visiting[idx] {
            return false;
        }
        visiting[idx] = true;
        let mut stopped = is_stopped[idx];
        if stopped {
            for &child in &children[idx] {
                if !compute_all_stopped(child, children, is_stopped, all_stopped, visiting) {
                    stopped = false;
                    break;
                }
            }
        }
        visiting[idx] = false;
        all_stopped[idx] = Some(stopped);
        stopped
    }

    for idx in 0..subtree.len() {
        compute_all_stopped(idx, &children, &is_stopped, &mut all_stopped, &mut visiting);
    }

    let mut visited = vec![false; subtree.len()];

    #[allow(clippy::too_many_arguments)]
    fn resolve_own(
        database: &StateDatabase,
        row: &StoredRunRow,
        stopped: bool,
        per_run_cache: &mut HashMap<String, Option<TokenUsageBreakdown>>,
        latest_seq_fn: &mut impl FnMut(&str) -> spark_storage::Result<i64>,
        events_after_fn: &mut impl FnMut(&str, i64) -> spark_storage::Result<Vec<StoredRunEventRow>>,
        all_events_fn: &mut impl FnMut(&str) -> spark_storage::Result<Vec<StoredRunEventRow>>,
    ) -> spark_storage::Result<Option<TokenUsageBreakdown>> {
        if let Some(cached) = per_run_cache.get(&row.run_id) {
            return Ok(cached.clone());
        }
        let breakdown = if stopped {
            if let Some(stored) = row
                .record_json
                .get("token_usage_breakdown")
                .filter(|value| !value.is_null())
            {
                TokenUsageBreakdown::from_value(stored)
            } else {
                let fallback_model = row
                    .record_json
                    .get("model")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                resolve_single_run_usage_cached(
                    database,
                    &row.run_id,
                    fallback_model,
                    false,
                    &mut *latest_seq_fn,
                    &mut *events_after_fn,
                    &mut *all_events_fn,
                )?
            }
        } else {
            let fallback_model = row
                .record_json
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or_default();
            resolve_single_run_usage_cached(
                database,
                &row.run_id,
                fallback_model,
                true,
                &mut *latest_seq_fn,
                &mut *events_after_fn,
                &mut *all_events_fn,
            )?
        };
        per_run_cache.insert(row.run_id.clone(), breakdown.clone());
        Ok(breakdown)
    }

    #[allow(clippy::too_many_arguments)]
    fn mark_descendants_visited(idx: usize, children: &[Vec<usize>], visited: &mut [bool]) {
        for &child in &children[idx] {
            if !visited[child] {
                visited[child] = true;
                mark_descendants_visited(child, children, visited);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_node(
        idx: usize,
        root_idx: usize,
        recompute_root: bool,
        database: &StateDatabase,
        subtree: &[StoredRunRow],
        children: &[Vec<usize>],
        is_stopped: &[bool],
        all_stopped: &[Option<bool>],
        visited: &mut [bool],
        per_run_cache: &mut HashMap<String, Option<TokenUsageBreakdown>>,
        subtree_cache: &mut HashMap<String, Option<TokenUsageBreakdown>>,
        latest_seq_fn: &mut impl FnMut(&str) -> spark_storage::Result<i64>,
        events_after_fn: &mut impl FnMut(&str, i64) -> spark_storage::Result<Vec<StoredRunEventRow>>,
        all_events_fn: &mut impl FnMut(&str) -> spark_storage::Result<Vec<StoredRunEventRow>>,
    ) -> spark_storage::Result<Option<TokenUsageBreakdown>> {
        if visited[idx] {
            return Ok(None);
        }
        visited[idx] = true;
        let row = &subtree[idx];
        let allow_short_circuit = !recompute_root || idx != root_idx;
        if allow_short_circuit {
            if let Some(cached) = subtree_cache.get(&row.run_id) {
                mark_descendants_visited(idx, children, visited);
                return Ok(cached.clone());
            }
            if all_stopped[idx] == Some(true) {
                if let Some(persisted) = row.subtree_usage_json.as_ref() {
                    let breakdown = TokenUsageBreakdown::from_subtree_usage(persisted);
                    subtree_cache.insert(row.run_id.clone(), breakdown.clone());
                    mark_descendants_visited(idx, children, visited);
                    return Ok(breakdown);
                }
            }
        }

        let mut combined = TokenUsageBreakdown::default();
        if let Some(own) = resolve_own(
            database,
            row,
            is_stopped[idx],
            per_run_cache,
            latest_seq_fn,
            events_after_fn,
            all_events_fn,
        )? {
            combined.merge(&own);
        }
        for &child in &children[idx] {
            if let Some(child_usage) = resolve_node(
                child,
                root_idx,
                recompute_root,
                database,
                subtree,
                children,
                is_stopped,
                all_stopped,
                visited,
                per_run_cache,
                subtree_cache,
                latest_seq_fn,
                events_after_fn,
                all_events_fn,
            )? {
                combined.merge(&child_usage);
            }
        }
        let result = combined.has_any_usage().then_some(combined);
        subtree_cache.insert(row.run_id.clone(), result.clone());
        Ok(result)
    }

    let mut combined = resolve_node(
        root_idx,
        root_idx,
        recompute_root,
        database,
        subtree,
        &children,
        &is_stopped,
        &all_stopped,
        &mut visited,
        per_run_cache,
        subtree_cache,
        &mut latest_seq_fn,
        &mut events_after_fn,
        &mut all_events_fn,
    )?
    .unwrap_or_default();

    // Defensive: if any row in `subtree` had a detached parent_run_id (corrupt
    // lineage) and wasn't reached from `root_idx`, fold its own usage in so
    // results match a flat scan.
    for (idx, row) in subtree.iter().enumerate() {
        if !visited[idx] {
            if let Some(own) = resolve_own(
                database,
                row,
                is_stopped[idx],
                per_run_cache,
                &mut latest_seq_fn,
                &mut events_after_fn,
                &mut all_events_fn,
            )? {
                combined.merge(&own);
            }
        }
    }

    let result = combined.has_any_usage().then_some(combined);
    subtree_cache.insert(root_run_id.to_string(), result.clone());
    Ok(result)
}

fn subtree_usage_value(breakdown: &TokenUsageBreakdown) -> Value {
    json!({
        "token_usage": breakdown.totals.total_tokens,
        "token_usage_breakdown": breakdown.to_value(),
        "estimated_model_cost": estimate_model_cost(breakdown),
    })
}

fn apply_usage_breakdown(record: &mut RunRecord, breakdown: &TokenUsageBreakdown) {
    record.token_usage = Some(breakdown.totals.total_tokens);
    record.token_usage_breakdown = Some(breakdown.to_value());
    record.estimated_model_cost = estimate_model_cost(breakdown);
}

fn overlay_subtree_usage(record: &mut RunRecord, subtree_usage: &Value) {
    if let Some(tokens) = subtree_usage.get("token_usage").and_then(Value::as_u64) {
        record.token_usage = Some(tokens);
    }
    if let Some(breakdown) = subtree_usage
        .get("token_usage_breakdown")
        .filter(|value| !value.is_null())
    {
        record.token_usage_breakdown = Some(breakdown.clone());
    }
    if let Some(cost) = subtree_usage
        .get("estimated_model_cost")
        .filter(|value| !value.is_null())
    {
        record.estimated_model_cost = Some(cost.clone());
    }
}

fn record_with_resolved_usage(row: &StoredRunRow, usage: ResolvedUsage) -> Result<RunRecord> {
    let mut record = record_from_stored_row(row)?;
    match usage {
        ResolvedUsage::None => {}
        ResolvedUsage::Persisted(value) => overlay_subtree_usage(&mut record, &value),
        ResolvedUsage::Live(breakdown) => apply_usage_breakdown(&mut record, &breakdown),
    }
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
