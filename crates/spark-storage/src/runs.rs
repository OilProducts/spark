//! SQLite storage primitives for workflow runs, launch contexts, checkpoints,
//! ordered per-run events, and transactional workflow milestones.
//!
//! `spark-storage` does not depend on `attractor-core`; this module exposes
//! typed storage rows ([`StoredRunRow`], [`StoredRunEventRow`]) and a public
//! [`RunWriteTransaction`] callback ([`StateDatabase::write_run`]) so higher
//! layers execute domain mutations inside one `BEGIN IMMEDIATE` transaction
//! while `spark-storage` owns SQL, revision/sequence allocation, `run_wakeup`
//! signaling, and commit-order [`CommitNotice`] delivery.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use rusqlite::{params, Connection, OptionalExtension, Row, TransactionBehavior};
use serde_json::Value;

use crate::conversation::{CommitNotice, ReadTransaction, StateDatabase, STATE_DATABASE_FILE_NAME};
use crate::error::{Result, StorageError};

const RUN_BY_ID_WITH_LAUNCH_CONTEXT_SQL: &str = "SELECT r.run_id, r.project_id, r.project_path, \
    r.working_directory, r.owner_conversation_id, r.title, r.status, r.parent_run_id, \
    r.parent_node_id, r.root_run_id, r.child_invocation_index, r.sort_key, r.revision, \
    r.record_json, r.subtree_usage_json, lc.payload \
    FROM runs r LEFT JOIN run_launch_contexts lc ON lc.run_id = r.run_id \
    WHERE r.run_id = ?1";

const RUNS_ALL_LISTING_SQL: &str = "SELECT run_id, project_id, project_path, working_directory, \
    owner_conversation_id, title, status, parent_run_id, parent_node_id, root_run_id, \
    child_invocation_index, sort_key, revision, record_json, subtree_usage_json \
    FROM runs ORDER BY sort_key DESC, run_id ASC";

const RUNS_FOR_PROJECT_SQL: &str = "SELECT run_id, project_id, project_path, working_directory, \
    owner_conversation_id, title, status, parent_run_id, parent_node_id, root_run_id, \
    child_invocation_index, sort_key, revision, record_json, subtree_usage_json \
    FROM runs WHERE project_path = ?1 OR working_directory = ?1 \
    ORDER BY sort_key DESC, run_id ASC";

const RUNS_CHANGES_ALL_SQL: &str = "SELECT run_id, project_id, project_path, working_directory, \
    owner_conversation_id, title, status, parent_run_id, parent_node_id, root_run_id, \
    child_invocation_index, sort_key, revision, record_json, subtree_usage_json \
    FROM runs INDEXED BY runs_revision \
    WHERE revision > ?1 AND revision <= ?2 \
    ORDER BY revision ASC, run_id ASC";

const RUNS_CHANGES_FOR_PROJECT_SQL: &str =
    "SELECT run_id, project_id, project_path, working_directory, \
    owner_conversation_id, title, status, parent_run_id, parent_node_id, root_run_id, \
    child_invocation_index, sort_key, revision, record_json, subtree_usage_json \
    FROM runs INDEXED BY runs_revision \
    WHERE revision > ?1 AND revision <= ?2 \
      AND (project_path = ?3 OR working_directory = ?3) \
    ORDER BY revision ASC, run_id ASC";

const RUN_EVENTS_BEFORE_SQL: &str = "SELECT run_id, seq, event_type, emitted_at, payload \
    FROM run_events WHERE run_id = ?1 AND seq < ?2 ORDER BY seq DESC LIMIT ?3";

const RUN_EVENTS_AFTER_SQL: &str = "SELECT run_id, seq, event_type, emitted_at, payload \
    FROM run_events WHERE run_id = ?1 AND seq > ?2 ORDER BY seq ASC";

const DIRECT_CHILDREN_SQL: &str = "SELECT run_id, project_id, project_path, working_directory, \
    owner_conversation_id, title, status, parent_run_id, parent_node_id, root_run_id, \
    child_invocation_index, sort_key, revision, record_json, subtree_usage_json \
    FROM runs WHERE parent_run_id = ?1 \
    ORDER BY parent_node_id ASC, child_invocation_index ASC";

const NEXT_CHILD_INVOCATION_INDEX_SQL: &str =
    "SELECT coalesce(max(child_invocation_index), 0) + 1 \
    FROM runs WHERE parent_run_id = ?1 AND parent_node_id = ?2";

const RUNS_BY_ROOT_SQL: &str = "SELECT run_id, project_id, project_path, working_directory, \
    owner_conversation_id, title, status, parent_run_id, parent_node_id, root_run_id, \
    child_invocation_index, sort_key, revision, record_json, subtree_usage_json \
    FROM runs WHERE root_run_id = ?1 ORDER BY run_id ASC";

const SUBTREE_RUNS_SQL: &str = "WITH RECURSIVE subtree(run_id) AS ( \
        SELECT run_id FROM runs WHERE run_id = ?1 \
        UNION ALL \
        SELECT c.run_id FROM runs c JOIN subtree s ON c.parent_run_id = s.run_id \
    ) \
    SELECT r.run_id, r.project_id, r.project_path, r.working_directory, r.owner_conversation_id, \
           r.title, r.status, r.parent_run_id, r.parent_node_id, r.root_run_id, \
           r.child_invocation_index, r.sort_key, r.revision, r.record_json, r.subtree_usage_json \
    FROM runs r \
    WHERE r.run_id IN (SELECT run_id FROM subtree) \
    ORDER BY r.run_id ASC";

const ACTIVE_ROOTS_SQL: &str = "SELECT DISTINCT root_run_id FROM runs \
    WHERE status IN ('queued', 'running', 'waiting', 'cancel_requested')";

const ACTIVE_WAITING_SQL: &str = "SELECT run_id, project_id, project_path, working_directory, \
    owner_conversation_id, title, status, parent_run_id, parent_node_id, root_run_id, \
    child_invocation_index, sort_key, revision, record_json, subtree_usage_json \
    FROM runs WHERE status = 'waiting' \
      AND status IN ('queued', 'running', 'waiting', 'cancel_requested') \
    ORDER BY run_id ASC";

const OWNED_ROOT_RUNS_SQL: &str = "SELECT run_id, project_id, project_path, working_directory, \
    owner_conversation_id, title, status, parent_run_id, parent_node_id, root_run_id, \
    child_invocation_index, sort_key, revision, record_json, subtree_usage_json \
    FROM runs WHERE owner_conversation_id IS NOT NULL AND parent_run_id IS NULL";

const RUNS_BY_OWNER_SQL: &str = "SELECT run_id, project_id, project_path, working_directory, \
    owner_conversation_id, title, status, parent_run_id, parent_node_id, root_run_id, \
    child_invocation_index, sort_key, revision, record_json, subtree_usage_json \
    FROM runs WHERE owner_conversation_id = ?1 ORDER BY run_id ASC";

const PENDING_HUMAN_GATES_SQL: &str = "SELECT e.run_id, e.seq, e.event_type, e.emitted_at, e.payload \
    FROM run_events e INDEXED BY run_events_type \
    WHERE e.run_id = ?1 AND e.event_type = 'human_gate' \
      AND json_extract(e.payload, '$.answer') IS NULL \
      AND NOT EXISTS ( \
          SELECT 1 FROM run_events a INDEXED BY run_events_type \
          WHERE a.run_id = e.run_id \
            AND a.event_type IN ('InterviewCompleted', 'human_gate') \
            AND json_extract(a.payload, '$.question_id') = json_extract(e.payload, '$.question_id') \
            AND (a.event_type = 'InterviewCompleted' \
                 OR json_extract(a.payload, '$.answer') IS NOT NULL) \
      ) \
    ORDER BY e.seq ASC";

const CODERGEN_ADAPTER_EVENTS_SQL: &str = "SELECT run_id, seq, event_type, emitted_at, payload \
    FROM run_events INDEXED BY run_events_type \
    WHERE run_id = ?1 AND event_type = 'CodergenAdapter' \
    ORDER BY seq ASC";

const LATEST_CODERGEN_ADAPTER_SEQ_SQL: &str = "SELECT coalesce(max(seq), 0) \
    FROM run_events INDEXED BY run_events_type \
    WHERE run_id = ?1 AND event_type = 'CodergenAdapter'";

const CODERGEN_ADAPTER_EVENTS_AFTER_SQL: &str =
    "SELECT run_id, seq, event_type, emitted_at, payload \
    FROM run_events INDEXED BY run_events_type \
    WHERE run_id = ?1 AND event_type = 'CodergenAdapter' AND seq > ?2 \
    ORDER BY seq ASC";

const ACTIVE_RECOVERY_SEEDS_SQL: &str = "SELECT run_id, root_run_id, parent_run_id FROM runs \
    WHERE status IN ('queued', 'running', 'waiting', 'cancel_requested')";

const FAILED_RECOVERY_SEEDS_SQL: &str = "SELECT r.run_id, r.root_run_id, r.parent_run_id \
    FROM runs r \
    WHERE r.status = 'failed' \
      AND ( \
          (json_extract(r.record_json, '$.ended_at') IS NULL \
           AND json_extract(r.record_json, '$.outcome') IS NULL \
           AND lower(coalesce(json_extract(r.record_json, '$.last_error'), '')) LIKE '%restart%') \
          OR EXISTS ( \
              SELECT 1 FROM run_checkpoints c \
              WHERE c.run_id = r.run_id \
                AND json_extract(c.payload, '$.context.\"internal.retry_request\".preparing') = 1 \
          ) \
      )";

const STAGE_EVENTS_SQL: &str = "SELECT run_id, seq, event_type, emitted_at, payload \
    FROM run_events INDEXED BY run_events_type \
    WHERE run_id = ?1 \
      AND event_type IN ( \
          'StageStarted', \
          'StageCompleted', \
          'StageFailed', \
          'StageRetrying', \
          'ParallelBranchNodeStarted', \
          'ParallelBranchNodeCompleted' \
      ) \
    ORDER BY seq ASC";

const INTERVIEW_COMPLETED_EVENTS_AFTER_SQL: &str =
    "SELECT run_id, seq, event_type, emitted_at, payload \
    FROM run_events INDEXED BY run_events_type \
    WHERE run_id = ?1 AND event_type = 'InterviewCompleted' AND seq > ?2 \
    ORDER BY seq ASC";

const HUMAN_GATE_AND_INTERVIEW_EVENTS_SQL: &str =
    "SELECT run_id, seq, event_type, emitted_at, payload \
    FROM run_events INDEXED BY run_events_type \
    WHERE run_id = ?1 AND event_type IN ('human_gate', 'InterviewCompleted') \
    ORDER BY seq ASC";

/// Named run-store read statements whose `EXPLAIN QUERY PLAN` contract tests
/// inspect.
const RUN_READ_STATEMENTS: &[(&str, &str)] = &[
    ("runs_all_listing", RUNS_ALL_LISTING_SQL),
    ("runs_project_listing", RUNS_FOR_PROJECT_SQL),
    ("runs_changes_all", RUNS_CHANGES_ALL_SQL),
    ("runs_changes_for_project", RUNS_CHANGES_FOR_PROJECT_SQL),
    ("run_events_before", RUN_EVENTS_BEFORE_SQL),
    ("run_events_after", RUN_EVENTS_AFTER_SQL),
    ("direct_children", DIRECT_CHILDREN_SQL),
    (
        "next_child_invocation_index",
        NEXT_CHILD_INVOCATION_INDEX_SQL,
    ),
    ("runs_by_root", RUNS_BY_ROOT_SQL),
    ("subtree_runs", SUBTREE_RUNS_SQL),
    ("active_roots", ACTIVE_ROOTS_SQL),
    ("active_waiting", ACTIVE_WAITING_SQL),
    ("owned_root_runs", OWNED_ROOT_RUNS_SQL),
    ("runs_by_owner", RUNS_BY_OWNER_SQL),
    ("pending_human_gates", PENDING_HUMAN_GATES_SQL),
    ("codergen_adapter_events", CODERGEN_ADAPTER_EVENTS_SQL),
    (
        "latest_codergen_adapter_seq",
        LATEST_CODERGEN_ADAPTER_SEQ_SQL,
    ),
    (
        "codergen_adapter_events_after",
        CODERGEN_ADAPTER_EVENTS_AFTER_SQL,
    ),
    ("stage_events", STAGE_EVENTS_SQL),
    (
        "interview_completed_events_after",
        INTERVIEW_COMPLETED_EVENTS_AFTER_SQL,
    ),
    (
        "human_gate_and_interview_events",
        HUMAN_GATE_AND_INTERVIEW_EVENTS_SQL,
    ),
];

/// One row of the `runs` table (with `title` rehydrated into `record_json`,
/// and `launch_context` rehydrated on point reads only).
#[derive(Debug, Clone, PartialEq)]
pub struct StoredRunRow {
    pub run_id: String,
    pub project_id: String,
    pub project_path: String,
    pub working_directory: String,
    pub owner_conversation_id: Option<String>,
    pub title: Option<String>,
    pub status: String,
    pub parent_run_id: Option<String>,
    pub parent_node_id: Option<String>,
    pub root_run_id: String,
    pub child_invocation_index: Option<i64>,
    pub sort_key: String,
    pub revision: i64,
    pub record_json: Value,
    pub subtree_usage_json: Option<Value>,
}

/// One ordered event row of `run_events`.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredRunEventRow {
    pub run_id: String,
    pub seq: i64,
    pub event_type: String,
    pub emitted_at: String,
    pub payload: Value,
}

/// Ownership metadata resolved from a run's tree root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredRunOwner {
    pub owner_conversation_id: Option<String>,
    pub root_run_id: String,
    pub project_id: String,
}

/// An immediate SQLite write transaction for workflow run mutations, holding
/// one allocated home-global revision and an accumulating [`CommitNotice`].
pub struct RunWriteTransaction<'a> {
    tx: rusqlite::Transaction<'a>,
    revision: i64,
    notice: CommitNotice,
}

impl StateDatabase {
    /// Execute `apply` inside one `BEGIN IMMEDIATE` transaction with one newly
    /// allocated home-global revision.
    ///
    /// When `apply` makes no SQL changes, the transaction rolls back without
    /// consuming a revision or waking listeners, returning `Ok((None, value))`.
    /// On commit, sets the passive-checkpoint dirty flag, delivers any
    /// non-empty [`CommitNotice`] in commit order while holding the connection
    /// lock, and signals `run_wakeup` after releasing the lock.
    pub fn write_run<T, E: From<StorageError>>(
        &self,
        apply: impl FnOnce(&mut RunWriteTransaction<'_>) -> std::result::Result<T, E>,
    ) -> std::result::Result<(Option<i64>, T), E> {
        let (committed, value) = {
            let mut connection = self.lock_connection();
            let tx = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(StorageError::from)?;
            let revision: i64 = tx
                .query_row(
                    "UPDATE store_meta SET next_revision = next_revision + 1 \
                     WHERE singleton = 1 RETURNING next_revision - 1",
                    [],
                    |row| row.get(0),
                )
                .map_err(StorageError::from)?;
            let changes_before = tx.total_changes();
            let mut write = RunWriteTransaction {
                tx,
                revision,
                notice: CommitNotice {
                    revision,
                    ..CommitNotice::default()
                },
            };
            let value = apply(&mut write)?;
            if write.tx.total_changes() == changes_before {
                return Ok((None, value));
            }
            write.tx.commit().map_err(StorageError::from)?;
            self.mark_written_since_checkpoint();
            if write.notice.has_changes() {
                self.notify_commit(&write.notice);
            }
            (Some(revision), value)
        };
        self.signal_run_wakeup();
        Ok((committed, value))
    }

    /// `EXPLAIN QUERY PLAN` details for each named run-store read statement.
    #[doc(hidden)]
    pub fn run_read_query_plans(&self) -> Result<Vec<(&'static str, Vec<String>)>> {
        let connection = self.lock_connection();
        RUN_READ_STATEMENTS
            .iter()
            .map(|(name, sql)| {
                let mut statement = connection.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
                let mut rows = statement.raw_query();
                let mut details = Vec::new();
                while let Some(row) = rows.next()? {
                    details.push(row.get(3)?);
                }
                Ok((*name, details))
            })
            .collect()
    }
}

impl RunWriteTransaction<'_> {
    /// Home-global revision stamped on rows modified by this transaction.
    pub fn revision(&self) -> i64 {
        self.revision
    }

    /// Mutable access to the [`CommitNotice`] delivered when this transaction
    /// commits.
    pub fn notice_mut(&mut self) -> &mut CommitNotice {
        &mut self.notice
    }

    /// Record a touched run `(run_id, project_path, working_directory)` on the
    /// commit notice, deduplicating by `run_id`.
    pub fn record_run_touch(
        &mut self,
        run_id: impl Into<String>,
        project_path: impl Into<String>,
        working_directory: impl Into<String>,
    ) {
        let run_id = run_id.into();
        let project_path = project_path.into();
        let working_directory = working_directory.into();
        if let Some(existing) = self
            .notice
            .runs
            .iter_mut()
            .find(|(existing_id, _, _)| existing_id == &run_id)
        {
            existing.1 = project_path;
            existing.2 = working_directory;
        } else {
            self.notice
                .runs
                .push((run_id, project_path, working_directory));
        }
    }

    /// Mark that `runs_overview` subscribers should catch up.
    pub fn mark_runs_overview_changed(&mut self) {
        self.notice.runs_overview_changed = true;
    }

    /// Mark that `workflow_log` subscribers should catch up.
    pub fn mark_workflow_log_changed(&mut self) {
        self.notice.workflow_log_changed = true;
    }

    /// Record a run transitioning to terminal status or finishing `write_result`.
    pub fn record_terminal_run(&mut self, run_id: impl Into<String>) {
        let run_id = run_id.into();
        if !self.notice.terminal_run_ids.contains(&run_id) {
            self.notice.terminal_run_ids.push(run_id);
        }
    }

    /// Record a root run needing inbox reconciliation.
    pub fn record_inbox_run(&mut self, root_run_id: impl Into<String>) {
        let root_run_id = root_run_id.into();
        if !self.notice.inbox_run_ids.contains(&root_run_id) {
            self.notice.inbox_run_ids.push(root_run_id);
        }
    }

    /// Point read of a run with `launch_context` rehydrated.
    pub fn get_run(&self, run_id: &str) -> Result<Option<StoredRunRow>> {
        get_run(&self.tx, run_id)
    }

    /// Whether a run row exists.
    pub fn run_exists(&self, run_id: &str) -> Result<bool> {
        run_exists(&self.tx, run_id)
    }

    /// Current status column of a run, if present.
    pub fn run_status(&self, run_id: &str) -> Result<Option<String>> {
        run_status(&self.tx, run_id)
    }

    /// Current status column and fallback model of a run, if present.
    pub fn run_status_and_model(&self, run_id: &str) -> Result<Option<(String, String)>> {
        run_status_and_model(&self.tx, run_id)
    }

    /// Root ownership metadata for `run_id`.
    pub fn run_owner(&self, run_id: &str) -> Result<Option<StoredRunOwner>> {
        run_owner(&self.tx, run_id)
    }

    /// Stored checkpoint JSON object for `run_id`.
    pub fn run_checkpoint(&self, run_id: &str) -> Result<Option<Value>> {
        run_checkpoint(&self.tx, run_id)
    }

    /// Every run in the subtree rooted at `run_id` (including `run_id`),
    /// without `launch_context`.
    pub fn list_subtree_runs(&self, run_id: &str) -> Result<Vec<StoredRunRow>> {
        list_subtree_runs(&self.tx, run_id)
    }

    /// Direct children of `parent_run_id`, without `launch_context`.
    pub fn list_direct_children(&self, parent_run_id: &str) -> Result<Vec<StoredRunRow>> {
        list_direct_children(&self.tx, parent_run_id)
    }

    /// Next 1-based `child_invocation_index` for `(parent_run_id, parent_node_id)`.
    pub fn next_child_invocation_index(
        &self,
        parent_run_id: &str,
        parent_node_id: &str,
    ) -> Result<i64> {
        next_child_invocation_index(&self.tx, parent_run_id, parent_node_id)
    }

    /// Ancestor `run_id`s strictly above `run_id`, ordered from immediate
    /// parent up to the root run.
    pub fn ancestor_run_ids(&self, run_id: &str) -> Result<Vec<String>> {
        let mut statement = self.tx.prepare_cached(
            "WITH RECURSIVE ancestors(run_id, parent_run_id, depth) AS ( \
                 SELECT r.run_id, r.parent_run_id, 1 \
                 FROM runs child JOIN runs r ON r.run_id = child.parent_run_id \
                 WHERE child.run_id = ?1 \
                 UNION ALL \
                 SELECT r.run_id, r.parent_run_id, a.depth + 1 \
                 FROM runs r JOIN ancestors a ON r.run_id = a.parent_run_id \
             ) \
             SELECT run_id FROM ancestors ORDER BY depth ASC",
        )?;
        let rows = statement
            .query_map([run_id], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// `CodergenAdapter` events for `run_id`, in ascending sequence order.
    pub fn codergen_adapter_events(&self, run_id: &str) -> Result<Vec<StoredRunEventRow>> {
        codergen_adapter_events(&self.tx, run_id)
    }

    /// Highest `seq` of a `CodergenAdapter` event for `run_id` (`0` if none).
    pub fn latest_codergen_adapter_seq(&self, run_id: &str) -> Result<i64> {
        latest_codergen_adapter_seq(&self.tx, run_id)
    }

    /// `CodergenAdapter` events for `run_id` with `seq > after_seq`, in
    /// ascending sequence order.
    pub fn codergen_adapter_events_after(
        &self,
        run_id: &str,
        after_seq: i64,
    ) -> Result<Vec<StoredRunEventRow>> {
        codergen_adapter_events_after(&self.tx, run_id, after_seq)
    }

    /// Most recent event row for `run_id`, if any.
    pub fn latest_event(&self, run_id: &str) -> Result<Option<StoredRunEventRow>> {
        latest_event(&self.tx, run_id)
    }

    /// Insert a brand-new run row, stripping `title` and `launch_context` from
    /// `runs.record_json` and writing any non-null `launch_context` object
    /// into `run_launch_contexts`.
    pub fn insert_run(&mut self, row: &StoredRunRow) -> Result<()> {
        let (stripped_record, launch_context) = strip_record_fields(&row.record_json);
        let subtree_usage = row.subtree_usage_json.as_ref().map(Value::to_string);
        self.tx.execute(
            "INSERT INTO runs (run_id, project_id, project_path, working_directory, \
             owner_conversation_id, title, status, parent_run_id, parent_node_id, root_run_id, \
             child_invocation_index, sort_key, revision, record_json, subtree_usage_json) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
            params![
                row.run_id,
                row.project_id,
                row.project_path,
                row.working_directory,
                row.owner_conversation_id,
                row.title,
                row.status,
                row.parent_run_id,
                row.parent_node_id,
                row.root_run_id,
                row.child_invocation_index,
                row.sort_key,
                self.revision,
                stripped_record.to_string(),
                subtree_usage,
            ],
        )?;
        if let Some(context) = launch_context {
            self.tx.execute(
                "INSERT INTO run_launch_contexts (run_id, payload) VALUES (?1, ?2)",
                params![row.run_id, context.to_string()],
            )?;
        }
        self.record_run_touch(
            row.run_id.clone(),
            row.project_path.clone(),
            row.working_directory.clone(),
        );
        self.mark_runs_overview_changed();
        Ok(())
    }

    /// Upsert a run row while preserving an existing non-null `title`,
    /// `owner_conversation_id`, `subtree_usage_json`, and `run_launch_contexts`
    /// row. Always strips `title` and `launch_context` from `runs.record_json`.
    pub fn write_run_record(&mut self, row: &StoredRunRow) -> Result<()> {
        let (stripped_record, _) = strip_record_fields(&row.record_json);
        let subtree_usage = row.subtree_usage_json.as_ref().map(Value::to_string);
        self.tx.execute(
            "INSERT INTO runs (run_id, project_id, project_path, working_directory, \
             owner_conversation_id, title, status, parent_run_id, parent_node_id, root_run_id, \
             child_invocation_index, sort_key, revision, record_json, subtree_usage_json) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15) \
             ON CONFLICT (run_id) DO UPDATE SET \
             project_id = excluded.project_id, \
             project_path = excluded.project_path, \
             working_directory = excluded.working_directory, \
             owner_conversation_id = COALESCE(excluded.owner_conversation_id, runs.owner_conversation_id), \
             title = COALESCE(excluded.title, runs.title), \
             status = excluded.status, \
             parent_run_id = excluded.parent_run_id, \
             parent_node_id = excluded.parent_node_id, \
             root_run_id = excluded.root_run_id, \
             child_invocation_index = excluded.child_invocation_index, \
             sort_key = excluded.sort_key, \
             revision = excluded.revision, \
             record_json = excluded.record_json",
            params![
                row.run_id,
                row.project_id,
                row.project_path,
                row.working_directory,
                row.owner_conversation_id,
                row.title,
                row.status,
                row.parent_run_id,
                row.parent_node_id,
                row.root_run_id,
                row.child_invocation_index,
                row.sort_key,
                self.revision,
                stripped_record.to_string(),
                subtree_usage,
            ],
        )?;
        self.record_run_touch(
            row.run_id.clone(),
            row.project_path.clone(),
            row.working_directory.clone(),
        );
        self.mark_runs_overview_changed();
        Ok(())
    }

    /// Persist (or clear) rolled-up `subtree_usage_json` on `run_id` and stamp
    /// this transaction's revision. Returns `true` when the row existed.
    pub fn set_subtree_usage(
        &mut self,
        run_id: &str,
        subtree_usage: Option<&Value>,
    ) -> Result<bool> {
        let encoded = subtree_usage.map(Value::to_string);
        let touched = self
            .tx
            .query_row(
                "UPDATE runs SET subtree_usage_json = ?1, revision = ?2 \
                 WHERE run_id = ?3 \
                 RETURNING project_path, working_directory",
                params![encoded, self.revision, run_id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        if let Some((project_path, working_directory)) = touched {
            self.record_run_touch(run_id, project_path, working_directory);
            self.mark_runs_overview_changed();
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Bump `runs.revision` on `run_id` without modifying `record_json` (for
    /// example after writing `result/result.json` on disk).
    pub fn bump_run_revision(&mut self, run_id: &str) -> Result<bool> {
        let touched = self
            .tx
            .query_row(
                "UPDATE runs SET revision = ?1 WHERE run_id = ?2 \
                 RETURNING project_path, working_directory",
                params![self.revision, run_id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        if let Some((project_path, working_directory)) = touched {
            self.record_run_touch(run_id, project_path, working_directory);
            self.mark_runs_overview_changed();
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Bump `runs.revision` on `run_id` and every ancestor in its
    /// `parent_run_id` chain without modifying `record_json`, adding every
    /// touched run to the commit notice.
    pub fn bump_run_and_ancestors_revision(
        &mut self,
        run_id: &str,
    ) -> Result<Vec<(String, String, String)>> {
        let touched = {
            let mut statement = self.tx.prepare_cached(
                "WITH RECURSIVE ancestors(run_id, parent_run_id) AS ( \
                     SELECT run_id, parent_run_id FROM runs WHERE run_id = ?1 \
                     UNION ALL \
                     SELECT r.run_id, r.parent_run_id \
                     FROM runs r JOIN ancestors a ON r.run_id = a.parent_run_id \
                 ) \
                 UPDATE runs SET revision = ?2 \
                 WHERE run_id IN (SELECT run_id FROM ancestors) \
                 RETURNING run_id, project_path, working_directory",
            )?;
            let rows = statement
                .query_map(params![run_id, self.revision], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        if !touched.is_empty() {
            for (id, project_path, working_directory) in &touched {
                self.record_run_touch(id.clone(), project_path.clone(), working_directory.clone());
            }
            self.mark_runs_overview_changed();
        }
        Ok(touched)
    }

    /// Delete all `run_events` rows for `run_id` (test helper for verifying
    /// reads that must not rescan `run_events`).
    #[doc(hidden)]
    pub fn delete_run_events(&mut self, run_id: &str) -> Result<usize> {
        Ok(self
            .tx
            .execute("DELETE FROM run_events WHERE run_id = ?1", [run_id])?)
    }

    /// Upsert a run's checkpoint JSON object.
    pub fn put_checkpoint(&mut self, run_id: &str, payload: &Value) -> Result<()> {
        self.tx.execute(
            "INSERT INTO run_checkpoints (run_id, payload) VALUES (?1, ?2) \
             ON CONFLICT (run_id) DO UPDATE SET payload = excluded.payload",
            params![run_id, payload.to_string()],
        )?;
        Ok(())
    }

    /// Append one event to `run_events`, atomically allocating the next dense
    /// per-run `seq` (`1..=N`) and recording the run on `CommitNotice.runs`.
    pub fn append_event(
        &mut self,
        run_id: &str,
        event_type: &str,
        emitted_at: &str,
        payload: &Value,
    ) -> Result<StoredRunEventRow> {
        let seq: i64 = self.tx.query_row(
            "SELECT coalesce(max(seq), 0) + 1 FROM run_events WHERE run_id = ?1",
            [run_id],
            |row| row.get(0),
        )?;
        self.tx.execute(
            "INSERT INTO run_events (run_id, seq, event_type, emitted_at, payload) \
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![run_id, seq, event_type, emitted_at, payload.to_string()],
        )?;
        if let Some((project_path, working_directory)) = self
            .tx
            .query_row(
                "SELECT project_path, working_directory FROM runs WHERE run_id = ?1",
                [run_id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?
        {
            self.record_run_touch(run_id, project_path, working_directory);
        }
        Ok(StoredRunEventRow {
            run_id: run_id.to_string(),
            seq,
            event_type: event_type.to_string(),
            emitted_at: emitted_at.to_string(),
            payload: payload.clone(),
        })
    }

    /// Atomically insert a milestone into `workflow_milestones` if
    /// `milestone_id` is not already present, allocating the next dense `seq`
    /// (`0..`), stamping `entry["seq"]`, and setting
    /// `CommitNotice.workflow_log_changed` when inserted.
    pub fn insert_workflow_milestone(
        &mut self,
        milestone_id: &str,
        mut entry: Value,
    ) -> Result<Option<Value>> {
        let seq: i64 = self.tx.query_row(
            "SELECT coalesce(max(seq) + 1, 0) FROM workflow_milestones",
            [],
            |row| row.get(0),
        )?;
        if let Some(object) = entry.as_object_mut() {
            object.insert("seq".to_string(), Value::from(seq));
        }
        let inserted = self.tx.execute(
            "INSERT INTO workflow_milestones (seq, milestone_id, entry) VALUES (?1, ?2, ?3) \
             ON CONFLICT (milestone_id) DO NOTHING",
            params![seq, milestone_id, entry.to_string()],
        )?;
        if inserted == 1 {
            self.mark_workflow_log_changed();
            Ok(Some(entry))
        } else {
            Ok(None)
        }
    }
}

impl ReadTransaction<'_> {
    /// Whether `run_id` exists in `runs`.
    pub fn run_exists(&self, run_id: &str) -> Result<bool> {
        run_exists(self.connection(), run_id)
    }

    /// Point read of `run_id` with `title` and `launch_context` rehydrated.
    pub fn get_run(&self, run_id: &str) -> Result<Option<StoredRunRow>> {
        get_run(self.connection(), run_id)
    }

    /// Current status string of `run_id`, if present.
    pub fn run_status(&self, run_id: &str) -> Result<Option<String>> {
        run_status(self.connection(), run_id)
    }

    /// Owner metadata resolved via `run_id`'s tree root.
    pub fn run_owner(&self, run_id: &str) -> Result<Option<StoredRunOwner>> {
        run_owner(self.connection(), run_id)
    }

    /// Stored checkpoint JSON object for `run_id`.
    pub fn run_checkpoint(&self, run_id: &str) -> Result<Option<Value>> {
        run_checkpoint(self.connection(), run_id)
    }

    /// All runs ordered by `(sort_key DESC, run_id ASC)`, omitting `launch_context`.
    pub fn list_runs(&self) -> Result<Vec<StoredRunRow>> {
        run_rows(self.connection(), RUNS_ALL_LISTING_SQL, [])
    }

    /// Runs matching `normalized_project_path` on `project_path` or
    /// `working_directory`, ordered by `(sort_key DESC, run_id ASC)`, omitting
    /// `launch_context`.
    pub fn list_runs_for_project(
        &self,
        normalized_project_path: &str,
    ) -> Result<Vec<StoredRunRow>> {
        run_rows(
            self.connection(),
            RUNS_FOR_PROJECT_SQL,
            [normalized_project_path],
        )
    }

    /// Runs with `since_revision < revision <= watermark`, optionally filtered
    /// by normalized `project_path` or `working_directory`, ordered by
    /// `(revision ASC, run_id ASC)`.
    pub fn runs_changed_since(
        &self,
        since_revision: i64,
        normalized_project_path: Option<&str>,
    ) -> Result<Vec<StoredRunRow>> {
        match normalized_project_path {
            Some(project_path) => run_rows(
                self.connection(),
                RUNS_CHANGES_FOR_PROJECT_SQL,
                params![since_revision, self.watermark(), project_path],
            ),
            None => run_rows(
                self.connection(),
                RUNS_CHANGES_ALL_SQL,
                params![since_revision, self.watermark()],
            ),
        }
    }

    /// Every run sharing `root_run_id`, omitting `launch_context`.
    pub fn list_runs_by_root(&self, root_run_id: &str) -> Result<Vec<StoredRunRow>> {
        run_rows(self.connection(), RUNS_BY_ROOT_SQL, [root_run_id])
    }

    /// Every run in the subtree rooted at `run_id` (root or non-root),
    /// omitting `launch_context`.
    pub fn list_subtree_runs(&self, run_id: &str) -> Result<Vec<StoredRunRow>> {
        list_subtree_runs(self.connection(), run_id)
    }

    /// Direct children of `parent_run_id`, omitting `launch_context`.
    pub fn list_direct_children(&self, parent_run_id: &str) -> Result<Vec<StoredRunRow>> {
        list_direct_children(self.connection(), parent_run_id)
    }

    /// Next 1-based `child_invocation_index` for `(parent_run_id, parent_node_id)`.
    pub fn next_child_invocation_index(
        &self,
        parent_run_id: &str,
        parent_node_id: &str,
    ) -> Result<i64> {
        next_child_invocation_index(self.connection(), parent_run_id, parent_node_id)
    }

    /// Distinct `root_run_id`s that currently have at least one active run
    /// (`queued`, `running`, `waiting`, or `cancel_requested`).
    pub fn active_root_run_ids(&self) -> Result<Vec<String>> {
        let mut statement = self.connection().prepare_cached(ACTIVE_ROOTS_SQL)?;
        let rows = statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Currently waiting runs (`status = 'waiting'`), omitting `launch_context`.
    pub fn list_waiting_runs(&self) -> Result<Vec<StoredRunRow>> {
        run_rows(self.connection(), ACTIVE_WAITING_SQL, [])
    }

    /// Root runs with a non-null `owner_conversation_id`, omitting `launch_context`.
    pub fn list_owned_root_runs(&self) -> Result<Vec<StoredRunRow>> {
        run_rows(self.connection(), OWNED_ROOT_RUNS_SQL, [])
    }

    /// Runs owned by `owner_conversation_id`, omitting `launch_context`.
    pub fn list_runs_by_owner(&self, owner_conversation_id: &str) -> Result<Vec<StoredRunRow>> {
        run_rows(
            self.connection(),
            RUNS_BY_OWNER_SQL,
            [owner_conversation_id],
        )
    }

    /// Total persisted event count for `run_id`.
    pub fn count_run_events(&self, run_id: &str) -> Result<i64> {
        Ok(self.connection().query_row(
            "SELECT COUNT(*) FROM run_events WHERE run_id = ?1",
            [run_id],
            |row| row.get(0),
        )?)
    }

    /// Most recent event row for `run_id`, if any.
    pub fn latest_event(&self, run_id: &str) -> Result<Option<StoredRunEventRow>> {
        latest_event(self.connection(), run_id)
    }

    /// Up to `limit` events strictly older than `before_seq` (or the newest
    /// `limit` events when `before_seq` is `None`), returned newest-first.
    pub fn events_before(
        &self,
        run_id: &str,
        before_seq: Option<i64>,
        limit: usize,
    ) -> Result<Vec<StoredRunEventRow>> {
        event_rows(
            self.connection(),
            RUN_EVENTS_BEFORE_SQL,
            params![run_id, before_seq.unwrap_or(i64::MAX), limit as i64],
        )
    }

    /// Events with `seq > after_seq`, in ascending sequence order.
    pub fn events_after(&self, run_id: &str, after_seq: i64) -> Result<Vec<StoredRunEventRow>> {
        event_rows(
            self.connection(),
            RUN_EVENTS_AFTER_SQL,
            params![run_id, after_seq],
        )
    }

    /// All persisted events for `run_id`, in ascending sequence order.
    pub fn all_run_events(&self, run_id: &str) -> Result<Vec<StoredRunEventRow>> {
        self.events_after(run_id, 0)
    }

    /// Unanswered `human_gate` events for `run_id`, in ascending sequence order.
    pub fn pending_human_gates(&self, run_id: &str) -> Result<Vec<StoredRunEventRow>> {
        event_rows(self.connection(), PENDING_HUMAN_GATES_SQL, [run_id])
    }

    /// `InterviewCompleted` events for `run_id` with `seq > after_seq`, in
    /// ascending sequence order.
    pub fn interview_completed_events_after(
        &self,
        run_id: &str,
        after_seq: i64,
    ) -> Result<Vec<StoredRunEventRow>> {
        event_rows(
            self.connection(),
            INTERVIEW_COMPLETED_EVENTS_AFTER_SQL,
            params![run_id, after_seq],
        )
    }

    /// `human_gate` and `InterviewCompleted` events for `run_id`, in ascending
    /// sequence order.
    pub fn human_gate_and_interview_events(&self, run_id: &str) -> Result<Vec<StoredRunEventRow>> {
        event_rows(
            self.connection(),
            HUMAN_GATE_AND_INTERVIEW_EVENTS_SQL,
            [run_id],
        )
    }

    /// Active run trees plus any failed runs eligible for startup recovery
    /// (restart-marked or mid-retry-preparation), along with their lineage
    /// parents/trees and the set of failed seed run IDs. Historical terminal
    /// runs outside those trees are never loaded.
    pub fn list_recovery_candidate_runs(&self) -> Result<(Vec<StoredRunRow>, HashSet<String>)> {
        let mut pending_roots: Vec<String> = Vec::new();
        let mut seen_roots: HashSet<String> = HashSet::new();
        let mut failed_seeds: HashSet<String> = HashSet::new();

        {
            let mut stmt = self
                .connection()
                .prepare_cached(ACTIVE_RECOVERY_SEEDS_SQL)?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            })?;
            for entry in rows {
                let (_run_id, root_run_id, _parent_run_id) = entry?;
                if seen_roots.insert(root_run_id.clone()) {
                    pending_roots.push(root_run_id);
                }
            }
        }
        {
            let mut stmt = self
                .connection()
                .prepare_cached(FAILED_RECOVERY_SEEDS_SQL)?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            })?;
            for entry in rows {
                let (run_id, root_run_id, _parent_run_id) = entry?;
                failed_seeds.insert(run_id);
                if seen_roots.insert(root_run_id.clone()) {
                    pending_roots.push(root_run_id);
                }
            }
        }

        let mut rows_by_id: HashMap<String, StoredRunRow> = HashMap::new();
        let mut probed_parents: HashSet<String> = HashSet::new();
        loop {
            while let Some(root_id) = pending_roots.pop() {
                for row in self.list_runs_by_root(&root_id)? {
                    rows_by_id.entry(row.run_id.clone()).or_insert(row);
                }
            }
            let missing_parents: Vec<String> = rows_by_id
                .values()
                .filter_map(|row| row.parent_run_id.as_deref())
                .map(str::trim)
                .filter(|parent_id| {
                    !parent_id.is_empty()
                        && !rows_by_id.contains_key(*parent_id)
                        && !probed_parents.contains(*parent_id)
                })
                .map(str::to_string)
                .collect();
            if missing_parents.is_empty() {
                break;
            }
            for parent_id in missing_parents {
                probed_parents.insert(parent_id.clone());
                let parent_root: Option<String> = self
                    .connection()
                    .query_row(
                        "SELECT root_run_id FROM runs WHERE run_id = ?1",
                        [&parent_id],
                        |row| row.get(0),
                    )
                    .optional()?;
                if let Some(parent_root) = parent_root {
                    if seen_roots.insert(parent_root.clone()) {
                        pending_roots.push(parent_root);
                    }
                }
            }
            if pending_roots.is_empty() {
                break;
            }
        }
        Ok((rows_by_id.into_values().collect(), failed_seeds))
    }

    /// `CodergenAdapter` events for `run_id`, in ascending sequence order.
    pub fn codergen_adapter_events(&self, run_id: &str) -> Result<Vec<StoredRunEventRow>> {
        codergen_adapter_events(self.connection(), run_id)
    }

    /// Highest `seq` of a `CodergenAdapter` event for `run_id` (`0` if none).
    pub fn latest_codergen_adapter_seq(&self, run_id: &str) -> Result<i64> {
        latest_codergen_adapter_seq(self.connection(), run_id)
    }

    /// `CodergenAdapter` events for `run_id` with `seq > after_seq`, in
    /// ascending sequence order.
    pub fn codergen_adapter_events_after(
        &self,
        run_id: &str,
        after_seq: i64,
    ) -> Result<Vec<StoredRunEventRow>> {
        codergen_adapter_events_after(self.connection(), run_id, after_seq)
    }

    /// Stage and parallel-branch lifecycle events for `run_id`, in ascending
    /// sequence order.
    pub fn stage_events(&self, run_id: &str) -> Result<Vec<StoredRunEventRow>> {
        event_rows(self.connection(), STAGE_EVENTS_SQL, [run_id])
    }
}

fn run_exists(connection: &Connection, run_id: &str) -> Result<bool> {
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM runs WHERE run_id = ?1)",
        [run_id],
        |row| row.get(0),
    )?)
}

fn get_run(connection: &Connection, run_id: &str) -> Result<Option<StoredRunRow>> {
    let mut statement = connection.prepare_cached(RUN_BY_ID_WITH_LAUNCH_CONTEXT_SQL)?;
    let row = statement
        .query_row([run_id], |row| decode_run_row(row, true))
        .optional()?;
    Ok(row)
}

fn run_status(connection: &Connection, run_id: &str) -> Result<Option<String>> {
    Ok(connection
        .query_row(
            "SELECT status FROM runs WHERE run_id = ?1",
            [run_id],
            |row| row.get(0),
        )
        .optional()?)
}

fn run_status_and_model(connection: &Connection, run_id: &str) -> Result<Option<(String, String)>> {
    Ok(connection
        .query_row(
            "SELECT status, coalesce(json_extract(record_json, '$.model'), '') \
             FROM runs WHERE run_id = ?1",
            [run_id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()?)
}

fn run_owner(connection: &Connection, run_id: &str) -> Result<Option<StoredRunOwner>> {
    Ok(connection
        .query_row(
            "SELECT root.owner_conversation_id, root.run_id, root.project_id \
             FROM runs r JOIN runs root ON root.run_id = r.root_run_id \
             WHERE r.run_id = ?1",
            [run_id],
            |row| {
                Ok(StoredRunOwner {
                    owner_conversation_id: row.get(0)?,
                    root_run_id: row.get(1)?,
                    project_id: row.get(2)?,
                })
            },
        )
        .optional()?)
}

fn run_checkpoint(connection: &Connection, run_id: &str) -> Result<Option<Value>> {
    let raw: Option<String> = connection
        .query_row(
            "SELECT payload FROM run_checkpoints WHERE run_id = ?1",
            [run_id],
            |row| row.get(0),
        )
        .optional()?;
    raw.as_deref().map(parse_json_text).transpose()
}

fn list_subtree_runs(connection: &Connection, run_id: &str) -> Result<Vec<StoredRunRow>> {
    let is_root: Option<bool> = connection
        .query_row(
            "SELECT root_run_id = run_id FROM runs WHERE run_id = ?1",
            [run_id],
            |row| row.get(0),
        )
        .optional()?;
    match is_root {
        None => Ok(Vec::new()),
        Some(true) => run_rows(connection, RUNS_BY_ROOT_SQL, [run_id]),
        Some(false) => run_rows(connection, SUBTREE_RUNS_SQL, [run_id]),
    }
}

fn list_direct_children(connection: &Connection, parent_run_id: &str) -> Result<Vec<StoredRunRow>> {
    run_rows(connection, DIRECT_CHILDREN_SQL, [parent_run_id])
}

fn next_child_invocation_index(
    connection: &Connection,
    parent_run_id: &str,
    parent_node_id: &str,
) -> Result<i64> {
    Ok(connection.query_row(
        NEXT_CHILD_INVOCATION_INDEX_SQL,
        params![parent_run_id, parent_node_id],
        |row| row.get(0),
    )?)
}

fn latest_event(connection: &Connection, run_id: &str) -> Result<Option<StoredRunEventRow>> {
    let mut statement = connection.prepare_cached(RUN_EVENTS_BEFORE_SQL)?;
    let row = statement
        .query_row(params![run_id, i64::MAX, 1_i64], decode_event_row)
        .optional()?;
    Ok(row)
}

fn codergen_adapter_events(
    connection: &Connection,
    run_id: &str,
) -> Result<Vec<StoredRunEventRow>> {
    event_rows(connection, CODERGEN_ADAPTER_EVENTS_SQL, [run_id])
}

fn latest_codergen_adapter_seq(connection: &Connection, run_id: &str) -> Result<i64> {
    let mut statement = connection.prepare_cached(LATEST_CODERGEN_ADAPTER_SEQ_SQL)?;
    Ok(statement.query_row([run_id], |row| row.get(0))?)
}

fn codergen_adapter_events_after(
    connection: &Connection,
    run_id: &str,
    after_seq: i64,
) -> Result<Vec<StoredRunEventRow>> {
    event_rows(
        connection,
        CODERGEN_ADAPTER_EVENTS_AFTER_SQL,
        params![run_id, after_seq],
    )
}

fn run_rows(
    connection: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> Result<Vec<StoredRunRow>> {
    let mut statement = connection.prepare_cached(sql)?;
    let rows = statement.query_map(params, |row| decode_run_row(row, false))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn event_rows(
    connection: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> Result<Vec<StoredRunEventRow>> {
    let mut statement = connection.prepare_cached(sql)?;
    let rows = statement.query_map(params, decode_event_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn decode_run_row(row: &Row<'_>, with_launch_context: bool) -> rusqlite::Result<StoredRunRow> {
    let title: Option<String> = row.get(5)?;
    let record_text: String = row.get(13)?;
    let subtree_text: Option<String> = row.get(14)?;
    let launch_context_text: Option<String> = if with_launch_context {
        row.get(15)?
    } else {
        None
    };

    let record_json = decode_json_column(&record_text, 13)?;
    let subtree_usage_json = subtree_text
        .as_deref()
        .map(|text| decode_json_column(text, 14))
        .transpose()?;
    let launch_context = launch_context_text
        .as_deref()
        .map(|text| decode_json_column(text, 15))
        .transpose()?;

    Ok(StoredRunRow {
        run_id: row.get(0)?,
        project_id: row.get(1)?,
        project_path: row.get(2)?,
        working_directory: row.get(3)?,
        owner_conversation_id: row.get(4)?,
        record_json: rehydrate_record_json(record_json, title.as_deref(), launch_context),
        title,
        status: row.get(6)?,
        parent_run_id: row.get(7)?,
        parent_node_id: row.get(8)?,
        root_run_id: row.get(9)?,
        child_invocation_index: row.get(10)?,
        sort_key: row.get(11)?,
        revision: row.get(12)?,
        subtree_usage_json,
    })
}

fn decode_event_row(row: &Row<'_>) -> rusqlite::Result<StoredRunEventRow> {
    let payload_text: String = row.get(4)?;
    Ok(StoredRunEventRow {
        run_id: row.get(0)?,
        seq: row.get(1)?,
        event_type: row.get(2)?,
        emitted_at: row.get(3)?,
        payload: decode_json_column(&payload_text, 4)?,
    })
}

fn decode_json_column(text: &str, column: usize) -> rusqlite::Result<Value> {
    serde_json::from_str(text).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            column,
            rusqlite::types::Type::Text,
            Box::new(error),
        )
    })
}

fn parse_json_text(text: &str) -> Result<Value> {
    serde_json::from_str(text).map_err(|source| StorageError::JsonRead {
        path: PathBuf::from(STATE_DATABASE_FILE_NAME),
        source,
    })
}

fn strip_record_fields(record_json: &Value) -> (Value, Option<Value>) {
    let mut cloned = record_json.clone();
    let launch_context = if let Some(object) = cloned.as_object_mut() {
        object.remove("title");
        object.remove("launch_context").filter(Value::is_object)
    } else {
        None
    };
    (cloned, launch_context)
}

fn rehydrate_record_json(
    mut record_json: Value,
    title: Option<&str>,
    launch_context: Option<Value>,
) -> Value {
    if let Some(object) = record_json.as_object_mut() {
        if let Some(title) = title {
            object.insert("title".to_string(), Value::String(title.to_string()));
        }
        if let Some(launch_context) = launch_context {
            object.insert("launch_context".to_string(), launch_context);
        }
    }
    record_json
}
