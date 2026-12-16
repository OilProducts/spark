//! The Spark home's SQLite state database: schema, configuration, revision
//! allocation and revision-indexed conversation reads.
//!
//! One database per Spark home holds every conversation entity as a current
//! row plus tombstones, beside the installation's private records (project
//! registry, standing roles, missions, trigger activations, environments and
//! the workflow milestone log), all sharing one [`StateDatabase`] per Spark
//! home with a serialized writer and a bounded pool of read-only WAL
//! connections. Each successful write transaction allocates exactly one
//! home-global revision and stamps every row it changes, so `R < revision <= H`
//! selects the replacement rows a client at cursor `R` needs to reach watermark
//! `H`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, RwLock, Weak};
use std::time::Duration;

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{Result, StorageError};

use super::store::{CommitListener, CommitNotice};

/// File name of the state database inside the Spark home.
pub const STATE_DATABASE_FILE_NAME: &str = "state.sqlite3";
const BASELINE: i64 = 15;
// Append one step per version. The caller owns the transaction and store_meta.
const MIGRATIONS: &[&str] = &[include_str!("migrations/015_to_016.sql")];
/// Schema version written to `store_meta` on both creation and upgrade.
pub const STATE_DATABASE_SCHEMA_VERSION: i64 = BASELINE + MIGRATIONS.len() as i64;
/// Maximum rows returned by one catch-up before a resync is required.
pub const CATCH_UP_MAX_ROWS: usize = 1000;
/// Maximum payload bytes returned by one catch-up before a resync is required.
pub const CATCH_UP_MAX_BYTES: usize = 2 * 1024 * 1024;

const SCHEMA: &str = r#"
CREATE TABLE store_meta (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    schema_version INTEGER NOT NULL,
    generation TEXT NOT NULL CHECK (length(generation) > 0),
    next_revision INTEGER NOT NULL CHECK (next_revision >= 1)
);

CREATE TABLE project_deletions (
    project_path TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    phase TEXT NOT NULL CHECK (phase = 'cleanup_pending'),
    deletion_revision INTEGER NOT NULL CHECK (deletion_revision >= 1),
    response TEXT NOT NULL CHECK (json_valid(response))
);

CREATE TABLE conversations (
    id TEXT PRIMARY KEY CHECK (length(id) > 0),
    project_path TEXT NOT NULL,
    scope TEXT NOT NULL DEFAULT 'workspace' CHECK (scope IN ('workspace', 'run_node')),
    handle TEXT CHECK (handle IS NULL OR length(handle) > 0),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision >= 1),
    deleted INTEGER NOT NULL DEFAULT 0 CHECK (deleted IN (0, 1)),
    title TEXT NOT NULL,
    preview TEXT NOT NULL,
    running INTEGER NOT NULL CHECK (running IN (0, 1)),
    needs_attention INTEGER NOT NULL CHECK (needs_attention IN (0, 1)),
    launched_run_ids TEXT NOT NULL CHECK (json_type(launched_run_ids) = 'array'),
    metadata TEXT NOT NULL CHECK (json_type(metadata) = 'object')
);
CREATE UNIQUE INDEX conversations_live_handle ON conversations(handle) WHERE deleted = 0 AND handle IS NOT NULL;
CREATE INDEX conversations_project_listing ON conversations(project_path, updated_at, id) WHERE deleted = 0 AND scope = 'workspace';
CREATE INDEX conversations_attention_listing ON conversations(needs_attention, updated_at, id) WHERE deleted = 0 AND scope = 'workspace';
CREATE INDEX conversations_revision ON conversations(revision, id) WHERE scope = 'workspace';

CREATE TABLE turns (
    conversation_id TEXT NOT NULL REFERENCES conversations(id),
    turn_id TEXT NOT NULL CHECK (length(turn_id) > 0),
    role TEXT NOT NULL,
    kind TEXT NOT NULL,
    position INTEGER NOT NULL CHECK (position >= 0),
    order_changed_revision INTEGER NOT NULL DEFAULT 0 CHECK (order_changed_revision >= 0),
    status TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision >= 1),
    deleted INTEGER NOT NULL DEFAULT 0 CHECK (deleted IN (0, 1)),
    -- Set once when the execution this assistant turn owns is settled.
    settled INTEGER NOT NULL DEFAULT 0 CHECK (settled IN (0, 1)),
    payload TEXT NOT NULL CHECK (json_type(payload) = 'object'),
    PRIMARY KEY (conversation_id, turn_id)
) WITHOUT ROWID;
CREATE INDEX turns_page ON turns(conversation_id, position, turn_id) WHERE deleted = 0;
CREATE INDEX turns_order_changed ON turns(conversation_id, order_changed_revision);
CREATE INDEX turns_revision ON turns(conversation_id, revision);
CREATE INDEX turns_status ON turns(status, conversation_id) WHERE deleted = 0;
CREATE INDEX turns_kind ON turns(conversation_id, kind, role, position) WHERE deleted = 0;
CREATE INDEX turns_unsettled ON turns(conversation_id) WHERE deleted = 0 AND settled = 0 AND role = 'assistant';

CREATE TABLE segments (
    conversation_id TEXT NOT NULL,
    segment_id TEXT NOT NULL CHECK (length(segment_id) > 0),
    turn_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    sort_order INTEGER NOT NULL,
    status TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision >= 1),
    deleted INTEGER NOT NULL DEFAULT 0 CHECK (deleted IN (0, 1)),
    payload TEXT NOT NULL CHECK (json_type(payload) = 'object'),
    PRIMARY KEY (conversation_id, segment_id),
    FOREIGN KEY (conversation_id, turn_id) REFERENCES turns(conversation_id, turn_id)
) WITHOUT ROWID;
CREATE INDEX segments_page ON segments(conversation_id, turn_id, sort_order, segment_id) WHERE deleted = 0;
CREATE INDEX segments_revision ON segments(conversation_id, revision);
CREATE INDEX segments_status ON segments(status, conversation_id) WHERE deleted = 0;
CREATE INDEX segments_kind ON segments(conversation_id, turn_id, kind, sort_order) WHERE deleted = 0;

CREATE TABLE artifacts (
    conversation_id TEXT NOT NULL REFERENCES conversations(id),
    collection TEXT NOT NULL CHECK (length(collection) > 0),
    artifact_id TEXT NOT NULL CHECK (length(artifact_id) > 0),
    turn_id TEXT,
    -- Insertion order within the collection, fixed at the first insert.
    position INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision >= 1),
    deleted INTEGER NOT NULL DEFAULT 0 CHECK (deleted IN (0, 1)),
    payload TEXT NOT NULL CHECK (json_type(payload) = 'object'),
    PRIMARY KEY (conversation_id, collection, artifact_id),
    FOREIGN KEY (conversation_id, turn_id) REFERENCES turns(conversation_id, turn_id)
) WITHOUT ROWID;
CREATE INDEX artifacts_owner ON artifacts(conversation_id, turn_id, collection, artifact_id) WHERE deleted = 0;
CREATE INDEX artifacts_revision ON artifacts(conversation_id, revision);
CREATE INDEX artifacts_pending ON artifacts(conversation_id, status) WHERE deleted = 0;

CREATE TABLE attachments (
    conversation_id TEXT NOT NULL REFERENCES conversations(id),
    attachment_id TEXT NOT NULL CHECK (length(attachment_id) > 0),
    blob_path TEXT NOT NULL CHECK (length(blob_path) > 0),
    status TEXT NOT NULL CHECK (status IN ('draft', 'attached')),
    updated_at TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision >= 1),
    deleted INTEGER NOT NULL DEFAULT 0 CHECK (deleted IN (0, 1)),
    payload TEXT NOT NULL CHECK (json_type(payload) = 'object'),
    PRIMARY KEY (conversation_id, attachment_id)
) WITHOUT ROWID;
CREATE INDEX attachments_revision ON attachments(conversation_id, revision);

CREATE TABLE blob_references (
    conversation_id TEXT NOT NULL REFERENCES conversations(id),
    owner_kind TEXT NOT NULL CHECK (owner_kind = 'attachment'),
    owner_id TEXT NOT NULL CHECK (length(owner_id) > 0),
    blob_path TEXT NOT NULL CHECK (length(blob_path) > 0),
    revision INTEGER NOT NULL CHECK (revision >= 1),
    deleted INTEGER NOT NULL DEFAULT 0 CHECK (deleted IN (0, 1)),
    PRIMARY KEY (conversation_id, owner_kind, owner_id, blob_path)
) WITHOUT ROWID;
CREATE INDEX blob_references_path ON blob_references(blob_path, deleted);

CREATE TABLE tool_outputs (
    conversation_id TEXT NOT NULL REFERENCES conversations(id),
    segment_id TEXT NOT NULL CHECK (length(segment_id) > 0),
    content TEXT NOT NULL,
    PRIMARY KEY (conversation_id, segment_id)
) WITHOUT ROWID;

CREATE TABLE runtime_sessions (
    conversation_id TEXT NOT NULL REFERENCES conversations(id),
    provider TEXT NOT NULL CHECK (length(provider) > 0),
    revision INTEGER NOT NULL CHECK (revision >= 1),
    deleted INTEGER NOT NULL DEFAULT 0 CHECK (deleted IN (0, 1)),
    payload TEXT NOT NULL CHECK (json_type(payload) = 'object'),
    PRIMARY KEY (conversation_id, provider)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS inbox_events (
    conversation_id TEXT NOT NULL REFERENCES conversations(id),
    seq INTEGER NOT NULL CHECK (seq >= 1),
    event_id TEXT NOT NULL CHECK (length(event_id) > 0),
    at TEXT NOT NULL,
    kind TEXT NOT NULL,
    source TEXT NOT NULL,
    payload TEXT NOT NULL CHECK (json_valid(payload)),
    delivered_at TEXT,
    PRIMARY KEY (conversation_id, seq),
    UNIQUE (conversation_id, event_id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS inbox_events_pending ON inbox_events(conversation_id, seq) WHERE delivered_at IS NULL;
CREATE TABLE IF NOT EXISTS inbox_runs (
    conversation_id TEXT NOT NULL REFERENCES conversations(id),
    run_id TEXT NOT NULL CHECK (length(run_id) > 0),
    flow_name TEXT NOT NULL,
    summary TEXT NOT NULL,
    launched_at TEXT NOT NULL,
    status TEXT NOT NULL,
    PRIMARY KEY (conversation_id, run_id)
) WITHOUT ROWID;

-- Installation-private records. None of them carries a conversation
-- revision; a project's rows go with its registry row on removal.
CREATE TABLE projects (
    project_id TEXT PRIMARY KEY CHECK (length(project_id) > 0),
    project_path TEXT NOT NULL UNIQUE CHECK (length(project_path) > 0),
    display_name TEXT NOT NULL,
    created_at TEXT NOT NULL,
    last_opened_at TEXT NOT NULL,
    last_accessed_at TEXT,
    is_favorite INTEGER NOT NULL DEFAULT 0 CHECK (is_favorite IN (0, 1)),
    is_default INTEGER NOT NULL DEFAULT 0 CHECK (is_default IN (0, 1)),
    active_conversation_id TEXT
) WITHOUT ROWID;
CREATE TABLE standing_roles (
    project_id TEXT NOT NULL,
    name TEXT NOT NULL CHECK (length(name) > 0),
    payload TEXT NOT NULL CHECK (json_type(payload) = 'object'),
    PRIMARY KEY (project_id, name)
) WITHOUT ROWID;
CREATE TABLE missions (
    project_id TEXT NOT NULL,
    mission_id TEXT NOT NULL CHECK (length(mission_id) > 0),
    payload TEXT NOT NULL CHECK (json_type(payload) = 'object'),
    PRIMARY KEY (project_id, mission_id)
) WITHOUT ROWID;
-- A trigger is armed only by its row here; the definition stays project TOML.
CREATE TABLE trigger_activations (
    project_id TEXT NOT NULL,
    trigger_id TEXT NOT NULL CHECK (length(trigger_id) > 0),
    state TEXT NOT NULL,
    PRIMARY KEY (project_id, trigger_id)
) WITHOUT ROWID;
-- Global workflow milestones; not owned by any project.
CREATE TABLE workflow_milestones (
    seq INTEGER PRIMARY KEY CHECK (seq >= 0),
    milestone_id TEXT NOT NULL UNIQUE,
    entry TEXT NOT NULL CHECK (json_type(entry) = 'object')
);
-- Workflow runs, launch contexts, checkpoints and ordered per-run events.
CREATE TABLE runs (
    run_id TEXT PRIMARY KEY CHECK (length(run_id) > 0),
    project_id TEXT NOT NULL CHECK (length(project_id) > 0),
    project_path TEXT NOT NULL,
    working_directory TEXT NOT NULL,
    owner_conversation_id TEXT,
    title TEXT,
    status TEXT NOT NULL,
    parent_run_id TEXT,
    parent_node_id TEXT,
    root_run_id TEXT NOT NULL CHECK (length(root_run_id) > 0),
    child_invocation_index INTEGER,
    sort_key TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision >= 1),
    record_json TEXT NOT NULL CHECK (json_type(record_json) = 'object'),
    subtree_usage_json TEXT CHECK (subtree_usage_json IS NULL OR json_type(subtree_usage_json) = 'object')
);
CREATE INDEX runs_project_listing ON runs(project_path);
CREATE INDEX runs_workdir_listing ON runs(working_directory);
CREATE INDEX runs_all_listing ON runs(sort_key DESC, run_id ASC);
CREATE INDEX runs_revision ON runs(revision, run_id);
CREATE UNIQUE INDEX runs_child_invocation ON runs(parent_run_id, parent_node_id, child_invocation_index)
    WHERE parent_run_id IS NOT NULL;
CREATE INDEX runs_root ON runs(root_run_id, run_id);
CREATE INDEX runs_active ON runs(status, run_id)
    WHERE status IN ('queued', 'running', 'waiting', 'cancel_requested');
CREATE INDEX runs_owner ON runs(owner_conversation_id, run_id)
    WHERE owner_conversation_id IS NOT NULL;

CREATE TABLE run_launch_contexts (
    run_id TEXT PRIMARY KEY REFERENCES runs(run_id) ON DELETE CASCADE,
    payload TEXT NOT NULL CHECK (json_type(payload) = 'object')
);

CREATE TABLE run_checkpoints (
    run_id TEXT PRIMARY KEY REFERENCES runs(run_id) ON DELETE CASCADE,
    payload TEXT NOT NULL CHECK (json_type(payload) = 'object')
);

CREATE TABLE run_events (
    run_id TEXT NOT NULL REFERENCES runs(run_id) ON DELETE CASCADE,
    seq INTEGER NOT NULL CHECK (seq >= 1),
    event_type TEXT NOT NULL CHECK (length(event_type) > 0),
    emitted_at TEXT NOT NULL,
    payload TEXT NOT NULL CHECK (json_type(payload) = 'object'),
    PRIMARY KEY (run_id, seq)
) WITHOUT ROWID;
CREATE INDEX run_events_type ON run_events(run_id, event_type, seq);
-- Environments (see crate::environment): tokens this home issued to peers,
-- its single-use pairing codes, its links to other homes, and the
-- owners of accepted remote work. Secrets are stored only as hashes,
-- except a link's token, which this home presents to its peer.
CREATE TABLE peer_tokens (
    environment_id TEXT,
    token_id TEXT PRIMARY KEY,
    label TEXT NOT NULL,
    token_sha256 TEXT NOT NULL UNIQUE,
    created_at TEXT NOT NULL,
    revoked_at TEXT
) WITHOUT ROWID;
CREATE TABLE pairing_codes (
    code_sha256 TEXT PRIMARY KEY,
    label TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    consumed_at TEXT
) WITHOUT ROWID;
CREATE TABLE environment_sharing (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    lan_sharing_enabled INTEGER NOT NULL DEFAULT 0 CHECK (lan_sharing_enabled IN (0, 1)),
    lan_sharing_port INTEGER CHECK (
        lan_sharing_port IS NULL OR (lan_sharing_port BETWEEN 1 AND 65535)
    )
) WITHOUT ROWID;
CREATE TABLE environment_links (
    environment_id TEXT PRIMARY KEY,
    origin TEXT NOT NULL,
    label TEXT NOT NULL,
    token TEXT NOT NULL,
    cert_sha256 TEXT CHECK (
        cert_sha256 IS NULL OR (length(cert_sha256) = 64 AND cert_sha256 NOT GLOB '*[^0-9a-f]*')
    ),
    created_at TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE remote_owners (
    environment_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('run', 'mission')),
    target_id TEXT NOT NULL,
    project_path TEXT NOT NULL,
    caller TEXT NOT NULL,
    owner_conversation_id TEXT,
    flow_name TEXT NOT NULL,
    summary TEXT NOT NULL,
    launched_at TEXT NOT NULL,
    status TEXT NOT NULL,
    question TEXT,
    rostered INTEGER NOT NULL DEFAULT 1,
    finished INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (environment_id, kind, target_id)
) WITHOUT ROWID;
CREATE INDEX remote_roster ON remote_owners(owner_conversation_id, kind);
"#;

/// Conversation rows carry metadata and summary, never transcript arrays.
/// `preview_role` is whose message the preview is, the latest with text:
/// a reply's preview reads as its Markdown renders, a user's as typed.
macro_rules! conversation_row_select {
    ($filter:literal) => {
        concat!(
            "SELECT 'conversation', id, id, NULL, NULL, NULL, NULL, revision, deleted, \
             CASE WHEN deleted THEN NULL ELSE json_object(\
             'handle', handle, 'scope', scope, 'project_path', project_path, \
             'created_at', created_at, 'updated_at', updated_at, \
             'title', title, 'preview', preview, \
             'preview_role', (SELECT role FROM turns INDEXED BY turns_page \
             WHERE conversation_id = conversations.id AND deleted = 0 AND kind = 'message' \
             AND trim(coalesce(json_extract(payload, '$.content'), ''), char(32, 9, 10, 11, 12, 13)) != '' \
             ORDER BY position DESC, turn_id DESC LIMIT 1), \
             'running', json(iif(running, 'true', 'false')), \
             'needs_attention', json(iif(needs_attention, 'true', 'false')), \
             'launched_run_ids', json(launched_run_ids), 'metadata', json(metadata)) END \
             FROM conversations ",
            $filter
        )
    };
}

const SUMMARIES_FOR_PROJECT_SQL: &str = conversation_row_select!(
    "WHERE project_path = ?1 AND deleted = 0 AND scope = 'workspace' ORDER BY updated_at DESC, id DESC"
);
// ponytail: all-project listing sorts every live conversation; its size is the
// conversation count, never history. Index (updated_at, id) if that grows.
const SUMMARIES_ALL_SQL: &str = conversation_row_select!(
    "WHERE deleted = 0 AND scope = 'workspace' ORDER BY updated_at DESC, id DESC"
);
const ATTENTION_SUMMARIES_SQL: &str = conversation_row_select!(
    "WHERE needs_attention = 1 AND deleted = 0 AND scope = 'workspace' ORDER BY updated_at DESC, id DESC"
);
const LIVE_CONVERSATION_SQL: &str = conversation_row_select!("WHERE id = ?1 AND deleted = 0");
const SUMMARY_CHANGES_SQL: &str = conversation_row_select!(
    "WHERE revision > ?2 AND revision <= ?3 AND scope = 'workspace' AND (?1 IS NULL OR project_path = ?1) LIMIT ?4"
);
const CONVERSATION_CHANGES_SQL: &str = concat!(
    conversation_row_select!("WHERE id = ?1 AND revision > ?2 AND revision <= ?3"),
    " UNION ALL SELECT 'turn', conversation_id, turn_id, NULL, NULL, position, NULL, revision, \
     deleted, CASE WHEN deleted THEN NULL ELSE payload END FROM turns \
     WHERE conversation_id = ?1 AND revision > ?2 AND revision <= ?3",
    " UNION ALL SELECT 'segment', conversation_id, segment_id, NULL, turn_id, NULL, sort_order, \
     revision, deleted, CASE WHEN deleted THEN NULL ELSE payload END FROM segments \
     WHERE conversation_id = ?1 AND revision > ?2 AND revision <= ?3",
    " UNION ALL SELECT 'artifact', conversation_id, artifact_id, collection, turn_id, position, \
     NULL, revision, deleted, CASE WHEN deleted THEN NULL ELSE payload END FROM artifacts \
     WHERE conversation_id = ?1 AND revision > ?2 AND revision <= ?3",
    " UNION ALL SELECT 'attachment', conversation_id, attachment_id, NULL, NULL, NULL, NULL, \
     revision, deleted, CASE WHEN deleted THEN NULL ELSE payload END FROM attachments \
     WHERE conversation_id = ?1 AND revision > ?2 AND revision <= ?3",
    " LIMIT ?4"
);
const ORDER_CHANGED_SQL: &str = "SELECT EXISTS(SELECT 1 FROM turns \
     WHERE conversation_id = ?1 AND order_changed_revision > ?2)";
const PAGE_TURNS_SQL: &str = "SELECT 'turn', conversation_id, turn_id, NULL, NULL, position, \
     NULL, revision, deleted, payload FROM turns \
     WHERE conversation_id = ?1 AND deleted = 0 AND (position, turn_id) < (?2, ?3) \
     ORDER BY position DESC, turn_id DESC LIMIT ?4";
const PAGE_SEGMENTS_SQL: &str = "SELECT 'segment', conversation_id, segment_id, NULL, turn_id, \
     NULL, sort_order, revision, deleted, payload FROM segments \
     WHERE conversation_id = ?1 AND turn_id = ?2 AND deleted = 0 \
     ORDER BY sort_order, segment_id";
// Without statistics the planner prefers the primary key prefix for the
// nullable owner column, which scans every artifact of the conversation.
const PAGE_ARTIFACTS_SQL: &str = "SELECT 'artifact', conversation_id, artifact_id, collection, \
     turn_id, position, NULL, revision, deleted, payload FROM artifacts INDEXED BY artifacts_owner \
     WHERE conversation_id = ?1 AND turn_id = ?2 AND deleted = 0 \
     ORDER BY collection, artifact_id";
/// Active and queued turns, which a window pins even outside its page.
const PINNED_TURNS_SQL: &str = "SELECT 'turn', conversation_id, turn_id, NULL, NULL, position, \
     NULL, revision, deleted, payload FROM turns INDEXED BY turns_status \
     WHERE status IN ('pending', 'streaming', 'queued') AND conversation_id = ?1 AND deleted = 0";
/// Artifacts awaiting review, which a window pins even outside its page.
const PINNED_ARTIFACTS_SQL: &str = "SELECT 'artifact', conversation_id, artifact_id, collection, \
     turn_id, position, NULL, revision, deleted, payload FROM artifacts INDEXED BY artifacts_pending \
     WHERE conversation_id = ?1 AND status = 'pending' AND deleted = 0";
/// Maximum number of idle read-only WAL connections retained in the pool.
const MAX_IDLE_READERS: usize = 8;

/// Named read statements whose query plans contract checks inspect.
const READ_STATEMENTS: &[(&str, &str)] = &[
    ("summaries_for_project", SUMMARIES_FOR_PROJECT_SQL),
    ("attention_summaries", ATTENTION_SUMMARIES_SQL),
    ("summary_changes", SUMMARY_CHANGES_SQL),
    ("conversation_changes", CONVERSATION_CHANGES_SQL),
    ("order_changed", ORDER_CHANGED_SQL),
    ("page_turns", PAGE_TURNS_SQL),
    ("page_segments", PAGE_SEGMENTS_SQL),
    ("page_artifacts", PAGE_ARTIFACTS_SQL),
    ("pinned_turns", PINNED_TURNS_SQL),
    ("pinned_artifacts", PINNED_ARTIFACTS_SQL),
    (
        "inbox_events_pending",
        super::operations::INBOX_EVENTS_PENDING_SQL,
    ),
];

/// Executions, turns and deliveries a previous process may have left
/// unsettled.
const UNSETTLED_CONVERSATIONS_SQL: &str = "SELECT c.id, c.project_path FROM conversations c \
     WHERE c.deleted = 0 AND (EXISTS(SELECT 1 FROM turns t INDEXED BY turns_unsettled \
     WHERE t.conversation_id = c.id AND t.deleted = 0 AND t.settled = 0 \
     AND t.role = 'assistant') OR EXISTS(SELECT 1 FROM turns t INDEXED BY turns_status \
     WHERE t.status IN ('pending', 'streaming', 'queued') AND t.conversation_id = c.id \
     AND t.deleted = 0) OR EXISTS(SELECT 1 FROM segments s INDEXED BY segments_status \
     WHERE s.status = 'delivery_pending' AND s.conversation_id = c.id AND s.deleted = 0)) \
     ORDER BY c.id";

/// Process-local registry of live [`StateDatabase`] handles keyed by normalized
/// database path so conversations and runs share one connection, commit
/// listener, and wakeup condvar per Spark home.
static SHARED_DATABASES: OnceLock<Mutex<HashMap<PathBuf, Weak<StateDatabase>>>> = OnceLock::new();

/// The app-owned SQLite state database for one Spark home.
pub struct StateDatabase {
    path: PathBuf,
    resolved_path: PathBuf,
    generation: String,
    /// Bounded pool of idle read-only WAL connections. Declared before
    /// `connection` so pooled readers close before the writer on drop.
    readers: Mutex<Vec<Connection>>,
    connection: Mutex<Connection>,
    /// Fault injection: results the next cleanup checkpoints report instead
    /// of running.
    injected_checkpoints: Mutex<VecDeque<CheckpointFault>>,
    /// Set by each committed write; cleared by a complete passive checkpoint.
    written_since_checkpoint: AtomicBool,
    /// Installed by the owning store; called after commits while the database
    /// connection mutex is held so notices arrive in commit order.
    commit_listener: RwLock<Option<CommitListener>>,
    /// Monotonic generation incremented after every committed run write so
    /// blocked human-gate waiters wake immediately.
    // ponytail: single global condvar is plenty for local concurrency where at
    // most a handful of human gates block simultaneously and each wakeup is one
    // indexed PK lookup; switch to per-run condvars if concurrent gate counts grow.
    run_wakeup: (Mutex<u64>, Condvar),
}

/// A cleanup checkpoint result to inject in place of the real one.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckpointFault {
    /// Another connection blocked it (`busy=1`).
    Busy,
    /// It returned without copying every WAL frame.
    Incomplete,
    /// It reported no WAL (`log=-1`).
    NoWal,
    /// The checkpoint statement itself failed.
    Error,
}

/// Immutable scope of a conversation row: a workspace thread or a workflow
/// agent-node execution transcript.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConversationScope {
    Workspace,
    RunNode,
}

impl ConversationScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Workspace => "workspace",
            Self::RunNode => "run_node",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "workspace" => Some(Self::Workspace),
            "run_node" => Some(Self::RunNode),
            _ => None,
        }
    }
}

/// Every live row of one conversation, for loading it into memory.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredConversation {
    pub project_path: String,
    pub scope: ConversationScope,
    pub handle: Option<String>,
    /// The conversation row's last-change revision.
    pub revision: i64,
    pub metadata: Value,
    /// Ascending position: (turn id, position, payload).
    pub turns: Vec<(String, i64, Value)>,
    pub segments: Vec<Value>,
    /// (collection, artifact id, position, owner turn, payload), in insertion
    /// order per collection.
    pub artifacts: Vec<(String, String, i64, Option<String>, Value)>,
    /// (attachment id, blob path, status, payload).
    pub attachments: Vec<(String, String, String, Value)>,
}

/// A durable project deletion whose filesystem cleanup has not finished.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectDeletionMarker {
    pub project_path: String,
    pub project_id: String,
    pub response: Value,
}

/// Conversation metadata and summary columns.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ConversationRow {
    pub id: String,
    pub project_path: String,
    pub scope: ConversationScope,
    pub handle: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub title: String,
    pub preview: String,
    pub running: bool,
    pub needs_attention: bool,
    pub launched_run_ids: Vec<String>,
    pub metadata: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TurnRow {
    pub conversation_id: String,
    pub id: String,
    pub role: String,
    pub kind: String,
    pub position: i64,
    pub settled: bool,
    pub status: String,
    pub updated_at: String,
    pub payload: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SegmentRow {
    pub conversation_id: String,
    pub id: String,
    pub turn_id: String,
    pub kind: String,
    pub order: i64,
    pub status: String,
    pub updated_at: String,
    pub payload: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ArtifactRow {
    pub conversation_id: String,
    pub collection: String,
    pub id: String,
    pub turn_id: Option<String>,
    pub status: String,
    pub updated_at: String,
    pub payload: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AttachmentRow {
    pub conversation_id: String,
    pub id: String,
    pub blob_path: String,
    pub status: String,
    pub updated_at: String,
    pub payload: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EntityKind {
    Conversation,
    Turn,
    Segment,
    Artifact,
    Attachment,
}

/// One current entity or tombstone as delivered to readers.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EntityRow {
    pub kind: EntityKind,
    pub conversation_id: String,
    pub id: String,
    pub collection: Option<String>,
    pub turn_id: Option<String>,
    pub position: Option<i64>,
    pub order: Option<i64>,
    pub revision: i64,
    pub deleted: bool,
    /// `None` for tombstones.
    pub payload: Option<Value>,
}

/// Which rows a catch-up covers.
#[derive(Debug, Clone, Copy)]
pub enum ChangeScope<'a> {
    /// The conversation row and all of its children.
    Conversation(&'a str),
    /// Conversation rows only, optionally limited to one project.
    Summaries { project_path: Option<&'a str> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ResetReason {
    OrderChanged,
    GenerationChanged,
    CursorAhead,
    CatchupLimit,
}

/// Every row with `from_revision < revision <= watermark` in the scope.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChangeBatch {
    pub from_revision: i64,
    pub watermark: i64,
    pub rows: Vec<EntityRow>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CatchUp {
    Batch(ChangeBatch),
    Reset(ResetReason),
}

/// Keyset position of the oldest turn already returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageCursor {
    pub opening_revision: i64,
    pub before_position: i64,
    pub before_turn_id: String,
}

/// Newest-first window of live turns, returned in ascending position.
#[derive(Debug, Clone, PartialEq)]
pub struct TurnPage {
    pub watermark: i64,
    pub conversation: EntityRow,
    /// Turns followed by their live segments and owned artifacts, then the
    /// pinned turns (with their segments) and pinned artifacts.
    pub rows: Vec<EntityRow>,
    pub turn_ids: Vec<String>,
    /// Active or queued turns outside the page.
    pub pinned_turn_ids: Vec<String>,
    /// Artifacts awaiting review that no page turn owns: (collection, id).
    pub pinned_artifact_ids: Vec<(String, String)>,
    pub older_cursor: Option<PageCursor>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PageRead {
    Page(TurnPage),
    /// Unknown or deleted conversation.
    Missing,
    Reset(ResetReason),
}

/// A write transaction holding its allocated revision. Dropping it without
/// commit rolls back every change and the revision allocation.
pub(crate) struct WriteTransaction<'a> {
    tx: rusqlite::Transaction<'a>,
    revision: i64,
}

/// A read transaction pinned to one database snapshot.
pub struct ReadTransaction<'a> {
    tx: rusqlite::Transaction<'a>,
    generation: &'a str,
    watermark: i64,
}

impl StateDatabase {
    /// Open or create `$SPARK_HOME/state.sqlite3`.
    pub fn open(spark_home: impl AsRef<Path>) -> Result<Self> {
        let path = spark_home.as_ref().join(STATE_DATABASE_FILE_NAME);
        let (connection, resolved_path) = open_state_database_with_path(spark_home.as_ref(), None)?;
        Self::from_connection(path, resolved_path, connection)
    }

    /// Open or reuse the process-shared [`StateDatabase`] for `spark_home`.
    ///
    /// Cache hits normalize the database path without calling
    /// `prepare_private_files`; misses hold the registry lock across open and
    /// registration so concurrent first-time openers share one handle.
    pub fn open_shared(spark_home: impl AsRef<Path>) -> Result<Arc<Self>> {
        Self::open_shared_with_lock(spark_home.as_ref(), None)
    }

    pub(super) fn open_shared_with_lock(
        spark_home: &Path,
        home_lock: Option<&std::fs::File>,
    ) -> Result<Arc<Self>> {
        let db_path = spark_home.join(STATE_DATABASE_FILE_NAME);
        let normalized =
            spark_common::paths::normalize_path(&db_path).unwrap_or_else(|_| db_path.clone());

        let registry = SHARED_DATABASES.get_or_init(|| Mutex::new(HashMap::new()));
        let mut map = registry.lock().unwrap_or_else(|poison| poison.into_inner());

        if let Some(existing) = map.get(&normalized).and_then(Weak::upgrade) {
            return Ok(existing);
        }

        let (connection, resolved_path) = open_state_database_with_path(spark_home, home_lock)?;
        let resolved_key = spark_common::paths::normalize_path(&resolved_path)
            .unwrap_or_else(|_| resolved_path.clone());

        if resolved_key != normalized {
            if let Some(existing) = map.get(&resolved_key).and_then(Weak::upgrade) {
                map.insert(normalized, Arc::downgrade(&existing));
                return Ok(existing);
            }
        }

        let database = Arc::new(Self::from_connection(
            resolved_path.clone(),
            resolved_path,
            connection,
        )?);
        map.retain(|_, weak| weak.strong_count() > 0);
        map.insert(resolved_key.clone(), Arc::downgrade(&database));
        if normalized != resolved_key {
            map.insert(normalized, Arc::downgrade(&database));
        }
        Ok(database)
    }

    fn from_connection(
        path: PathBuf,
        resolved_path: PathBuf,
        connection: Connection,
    ) -> Result<Self> {
        let generation = connection.query_row(
            "SELECT generation FROM store_meta WHERE singleton = 1",
            [],
            |row| row.get(0),
        )?;

        Ok(Self {
            path,
            resolved_path,
            generation,
            readers: Mutex::new(Vec::new()),
            connection: Mutex::new(connection),
            injected_checkpoints: Mutex::new(VecDeque::new()),
            written_since_checkpoint: AtomicBool::new(false),
            commit_listener: RwLock::new(None),
            run_wakeup: (Mutex::new(0), Condvar::new()),
        })
    }

    /// Install the commit listener, replacing any earlier one. It runs while
    /// the database connection mutex is held, so it must not reenter the
    /// database or store.
    pub fn set_commit_listener(&self, listener: CommitListener) {
        *self
            .commit_listener
            .write()
            .unwrap_or_else(|poison| poison.into_inner()) = Some(listener);
    }

    /// Wake live subscribers about a committed write. Called while the
    /// database is serialized so notices arrive in commit order; the listener
    /// must not block or reenter the database.
    pub fn notify_commit(&self, notice: &CommitNotice) {
        let listener = self
            .commit_listener
            .read()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone();
        if let Some(listener) = listener {
            listener(notice);
        }
    }

    /// Snapshot the monotonic run-wakeup generation before reading run state.
    pub fn run_wakeup_generation(&self) -> u64 {
        *self
            .run_wakeup
            .0
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// Block until a run commit advances past `seen_generation` or `timeout`
    /// elapses, returning the observed generation.
    pub fn wait_for_run_change(&self, seen_generation: u64, timeout: Duration) -> u64 {
        let (lock, condvar) = &self.run_wakeup;
        let guard = lock.lock().unwrap_or_else(|poison| poison.into_inner());
        if *guard != seen_generation {
            return *guard;
        }
        let (guard, _) = condvar
            .wait_timeout_while(guard, timeout, |current| *current == seen_generation)
            .unwrap_or_else(|poison| poison.into_inner());
        *guard
    }

    pub(crate) fn signal_run_wakeup(&self) {
        let (lock, condvar) = &self.run_wakeup;
        let mut generation = lock.lock().unwrap_or_else(|poison| poison.into_inner());
        *generation = generation.wrapping_add(1);
        condvar.notify_all();
    }

    pub(crate) fn mark_written_since_checkpoint(&self) {
        self.written_since_checkpoint.store(true, Ordering::SeqCst);
    }

    pub(crate) fn lock_connection(&self) -> MutexGuard<'_, Connection> {
        self.lock()
    }

    /// Read the newest `limit` workflow milestones (oldest first) and the
    /// current highest `seq` (`-1` when empty) in one snapshot.
    pub fn workflow_milestones_tail(&self, limit: usize) -> Result<(i64, Vec<Value>)> {
        self.read(|read| read.workflow_milestones_tail(limit))
    }

    /// Read workflow milestones with `seq > after_seq` in ascending order,
    /// returning `(last_seq, entries)`.
    pub fn workflow_milestones_after(&self, after_seq: i64) -> Result<(i64, Vec<Value>)> {
        self.read(|read| read.workflow_milestones_after(after_seq))
    }

    /// The destructive-cleanup barrier. Holding the writer connection, so no
    /// write can install a reference meanwhile, run a FULL checkpoint and
    /// require it to be complete before `check` rechecks rows and decides what
    /// may be removed. A NORMAL commit alone never authorizes deleting
    /// previously referenced bytes; any busy, error or incomplete result defers
    /// cleanup with files intact. Callers perform filesystem deletion after
    /// `after_checkpoint` returns and releases the writer lock.
    pub fn after_checkpoint<T>(
        &self,
        check: impl FnOnce(&CheckpointedView<'_>) -> Result<T>,
    ) -> Result<T> {
        let connection = self.lock();
        let injected = self
            .injected_checkpoints
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .pop_front();
        let result = match injected {
            None => query_checkpoint(&connection, "FULL"),
            Some(CheckpointFault::Busy) => Ok((1, 4, 2)),
            Some(CheckpointFault::Incomplete) => Ok((0, 4, 2)),
            Some(CheckpointFault::NoWal) => Ok((0, -1, -1)),
            Some(CheckpointFault::Error) => Err(StorageError::ConversationDatabase(
                rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_IOERR),
                    Some("injected checkpoint failure".to_string()),
                ),
            )),
        };
        result
            .and_then(|result| require_complete("FULL", result))
            .map_err(|error| StorageError::CleanupDeferred {
                reason: error.to_string(),
            })?;
        check(&CheckpointedView {
            connection: &connection,
        })
    }

    /// Fault injection: the next cleanup checkpoints report `faults`, in
    /// order, instead of running.
    #[doc(hidden)]
    pub fn fail_next_checkpoints(&self, faults: impl IntoIterator<Item = CheckpointFault>) {
        self.injected_checkpoints
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .extend(faults);
    }

    /// Measurement only: switch this connection's `synchronous` setting
    /// (`NORMAL` or `FULL`) to compare durability costs on one workload.
    #[doc(hidden)]
    pub fn set_synchronous(&self, mode: &str) -> Result<()> {
        if !matches!(mode, "NORMAL" | "FULL") {
            return Err(StorageError::InvalidConversationState {
                path: self.path.clone(),
                reason: format!("unsupported synchronous mode {mode}"),
            });
        }
        self.lock().pragma_update(None, "synchronous", mode)?;
        Ok(())
    }

    /// Measurement only: run a passive checkpoint and return its raw
    /// `(busy, wal frames, checkpointed frames)` result.
    #[doc(hidden)]
    pub fn passive_checkpoint_frames(&self) -> Result<(i64, i64, i64)> {
        query_checkpoint(&self.lock(), "PASSIVE")
    }

    /// Statements that change only cleanup bookkeeping, outside revisions.
    pub(crate) fn remove_project_deletion(&self, project_path: &str) -> Result<()> {
        self.lock().execute(
            "DELETE FROM project_deletions WHERE project_path = ?1",
            [project_path],
        )?;
        Ok(())
    }

    /// The periodic passive checkpoint: `Ok(false)` when nothing was written
    /// since the last complete one. A failed or incomplete checkpoint keeps
    /// the pending flag, so the next call retries it.
    pub fn checkpoint_if_written(&self) -> Result<bool> {
        let connection = self.lock();
        if !self.written_since_checkpoint.load(Ordering::SeqCst) {
            return Ok(false);
        }
        checkpoint(&connection, "PASSIVE")?;
        self.written_since_checkpoint.store(false, Ordering::SeqCst);
        Ok(true)
    }

    /// Whether a write awaits the periodic passive checkpoint.
    #[doc(hidden)]
    pub fn checkpoint_pending(&self) -> bool {
        self.written_since_checkpoint.load(Ordering::SeqCst)
    }

    /// Truncating checkpoint once writers have stopped.
    pub fn checkpoint_on_shutdown(&self) -> Result<()> {
        let connection = self.lock();
        self.readers
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clear();
        checkpoint(&connection, "TRUNCATE")
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Random UUID assigned when this database was created.
    pub fn generation(&self) -> &str {
        &self.generation
    }

    /// Current `PRAGMA data_version` of the serialized writer connection.
    /// SQLite increments this only when a *different* connection (such as
    /// another process) commits a write to the database; writes through this
    /// `StateDatabase` never change it. When `try_only` is true, returns
    /// `None` if the writer mutex is currently held.
    pub fn external_data_version(&self, try_only: bool) -> Option<i64> {
        let guard = if try_only {
            self.connection.try_lock().ok()?
        } else {
            self.lock()
        };
        guard
            .pragma_query_value(None, "data_version", |row| row.get::<_, i64>(0))
            .ok()
    }

    /// Run `apply` in one immediate transaction with one newly allocated
    /// revision. An error from `apply` or the commit rolls everything back,
    /// including the revision allocation. Low-level unit tests only:
    /// conversation state changes go through the typed operations.
    #[cfg(test)]
    pub(crate) fn write<T>(
        &self,
        apply: impl FnOnce(&WriteTransaction<'_>) -> Result<T>,
    ) -> Result<(i64, T)> {
        let mut connection = self.lock();
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let revision = tx.query_row(
            "UPDATE store_meta SET next_revision = next_revision + 1 \
             WHERE singleton = 1 RETURNING next_revision - 1",
            [],
            |row| row.get(0),
        )?;
        let write = WriteTransaction { tx, revision };
        let value = apply(&write)?;
        write.tx.commit()?;
        self.written_since_checkpoint.store(true, Ordering::SeqCst);
        Ok((revision, value))
    }

    /// `write` for an operation that may change nothing: when `apply`
    /// changed no row the transaction rolls back, allocating no revision.
    /// `publish` runs after the commit while the connection is still held,
    /// so notices of successive commits are published in commit order.
    pub(crate) fn write_if_changed<T>(
        &self,
        apply: impl FnOnce(&WriteTransaction<'_>) -> Result<T>,
        publish: impl FnOnce(i64, &T),
    ) -> Result<(Option<i64>, T)> {
        let mut connection = self.lock();
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let revision = tx.query_row(
            "UPDATE store_meta SET next_revision = next_revision + 1 \
             WHERE singleton = 1 RETURNING next_revision - 1",
            [],
            |row| row.get(0),
        )?;
        let changes_before = tx.total_changes();
        let write = WriteTransaction { tx, revision };
        let value = apply(&write)?;
        if write.tx.total_changes() == changes_before {
            return Ok((None, value));
        }
        write.tx.commit()?;
        self.written_since_checkpoint.store(true, Ordering::SeqCst);
        publish(revision, &value);
        Ok((Some(revision), value))
    }

    /// Run `apply` on a live conversation's inbox rows in one immediate
    /// transaction. Inbox rows are no transcript change, so no revision is
    /// allocated; a missing or deleted conversation is rejected. The caller
    /// holds the conversation's project gate.
    pub(crate) fn write_inbox<T>(
        &self,
        conversation_id: &str,
        apply: impl FnOnce(&Connection) -> Result<T>,
    ) -> Result<T> {
        let mut connection = self.lock();
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_live(&tx, conversation_id)?;
        let scope: String = tx.query_row(
            "SELECT scope FROM conversations WHERE id = ?1",
            [conversation_id],
            |row| row.get(0),
        )?;
        if scope != ConversationScope::Workspace.as_str() {
            return Err(StorageError::ConversationCommitRejected {
                conversation_id: conversation_id.to_string(),
                reason: "Conversation belongs to a workflow run node, not a workspace thread."
                    .to_string(),
            });
        }
        let changes_before = tx.total_changes();
        let value = apply(&tx)?;
        if tx.total_changes() != changes_before {
            tx.commit()?;
            self.written_since_checkpoint.store(true, Ordering::SeqCst);
        }
        Ok(value)
    }

    /// Run `read` against one coherent WAL snapshot and its watermark without
    /// contending with the writer, checkpoints, or other concurrent readers.
    pub fn read<T>(&self, read: impl FnOnce(&ReadTransaction<'_>) -> Result<T>) -> Result<T> {
        let mut reader = self.checkout_reader()?;
        let tx = reader
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Deferred)?;
        // The first read starts the snapshot every later statement sees.
        let watermark = tx.query_row(
            "SELECT next_revision - 1 FROM store_meta WHERE singleton = 1",
            [],
            |row| row.get(0),
        )?;
        let snapshot = ReadTransaction {
            tx,
            generation: &self.generation,
            watermark,
        };
        read(&snapshot)
    }

    /// Run `f` against a pooled read-only WAL connection without contending
    /// with the writer, checkpoints, or other concurrent readers.
    pub fn read_connection<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let reader = self.checkout_reader()?;
        f(reader.connection())
    }

    /// Run `f` against the shared serialized writer connection, marking the
    /// database dirty for the periodic passive checkpoint if `total_changes()`
    /// increased.
    pub fn write_connection<T>(&self, f: impl FnOnce(&mut Connection) -> Result<T>) -> Result<T> {
        let mut connection = self.lock();
        let changes_before = connection.total_changes();
        let result = f(&mut connection);
        if connection.total_changes() != changes_before {
            self.mark_written_since_checkpoint();
        }
        result
    }

    /// Current value of a connection pragma, for configuration checks.
    #[doc(hidden)]
    pub fn pragma(&self, name: &str) -> Result<String> {
        let value: rusqlite::types::Value = self
            .lock()
            .pragma_query_value(None, name, |row| row.get(0))?;
        Ok(match value {
            rusqlite::types::Value::Integer(value) => value.to_string(),
            rusqlite::types::Value::Text(value) => value,
            other => format!("{other:?}"),
        })
    }

    /// `EXPLAIN QUERY PLAN` details for each named read statement.
    #[doc(hidden)]
    pub fn read_query_plans(&self) -> Result<Vec<(&'static str, Vec<String>)>> {
        self.read_connection(|connection| {
            READ_STATEMENTS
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
        })
    }

    fn checkout_reader(&self) -> Result<PooledReader<'_>> {
        let existing = self
            .readers
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .pop();
        let connection = match existing {
            Some(connection) => connection,
            None => open_reader_connection(&self.resolved_path)?,
        };
        Ok(PooledReader {
            pool: &self.readers,
            connection: Some(connection),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Connection> {
        // A panic inside a transaction drops it, which rolls it back, so the
        // connection behind a poisoned mutex is still consistent.
        self.connection
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

struct PooledReader<'a> {
    pool: &'a Mutex<Vec<Connection>>,
    connection: Option<Connection>,
}

impl PooledReader<'_> {
    fn connection(&self) -> &Connection {
        self.connection
            .as_ref()
            .expect("pooled reader connection present")
    }

    fn connection_mut(&mut self) -> &mut Connection {
        self.connection
            .as_mut()
            .expect("pooled reader connection present")
    }
}

impl Drop for PooledReader<'_> {
    fn drop(&mut self) {
        if let Some(connection) = self.connection.take() {
            if connection.is_autocommit() {
                let mut pool = self
                    .pool
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner());
                if pool.len() < MAX_IDLE_READERS {
                    pool.push(connection);
                }
            }
        }
    }
}

fn open_reader_connection(resolved_path: &Path) -> Result<Connection> {
    use rusqlite::OpenFlags;
    let mut flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    #[cfg(unix)]
    {
        flags |= OpenFlags::SQLITE_OPEN_NOFOLLOW;
    }
    let connection = Connection::open_with_flags(resolved_path, flags)?;
    connection.busy_timeout(Duration::from_secs(5))?;
    connection.pragma_update(None, "query_only", "ON")?;
    connection.pragma_update(None, "foreign_keys", "ON")?;
    Ok(connection)
}

fn open_state_database_with_path(
    spark_home: &Path,
    home_lock: Option<&std::fs::File>,
) -> Result<(Connection, PathBuf)> {
    std::fs::create_dir_all(spark_home)
        .map_err(|source| StorageError::io("create directory", spark_home, source))?;
    let path = spark_home.join(STATE_DATABASE_FILE_NAME);
    #[cfg(windows)]
    let _private_files = prepare_private_files(&path)?;
    let (mut connection, resolved_path) = connect(&path)?;
    let found = schema_version(&connection, &path)?;
    configure(&connection, &path)?;
    // Current databases can open even while the calling thread holds a writer.
    if found != Some(STATE_DATABASE_SCHEMA_VERSION) {
        // Standalone repositories can open before a server. Never upgrade
        // underneath an older process that still owns this home.
        let _lock = if found.is_some() && home_lock.is_none() {
            Some(super::store::ConversationStore::lock_home(spark_home)?)
        } else {
            None
        };
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Another opener may have initialized or upgraded while we waited.
        match schema_version(&tx, &path)? {
            None => {
                tx.execute_batch(SCHEMA)?;
                tx.execute(
                    "INSERT INTO store_meta (singleton, schema_version, generation, next_revision) \
                     VALUES (1, ?1, ?2, 1)",
                    params![STATE_DATABASE_SCHEMA_VERSION, uuid::Uuid::new_v4().to_string()],
                )?;
                tx.commit()?;
            }
            Some(STATE_DATABASE_SCHEMA_VERSION) => {}
            Some(version) => migrate(tx, &resolved_path, version)?,
        }
    }
    Ok((connection, resolved_path))
}

fn schema_version(connection: &Connection, path: &Path) -> Result<Option<i64>> {
    let empty: bool = connection.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM sqlite_master)",
        [],
        |row| row.get(0),
    )?;
    if empty {
        return Ok(None);
    }
    let found = connection.query_row(
        "SELECT schema_version FROM store_meta WHERE singleton = 1",
        [],
        |row| row.get(0),
    )?;
    if !(BASELINE..=STATE_DATABASE_SCHEMA_VERSION).contains(&found) {
        return Err(StorageError::UnsupportedConversationDatabase {
            path: path.to_owned(),
            found,
            expected: STATE_DATABASE_SCHEMA_VERSION,
        });
    }
    Ok(Some(found))
}

fn migrate(tx: rusqlite::Transaction<'_>, path: &Path, from: i64) -> Result<()> {
    let backup = backup_database(path, from).map_err(|error| StorageError::InvalidConversationState {
        path: path.to_owned(),
        reason: format!(
            "Could not back up {} before upgrading schema {from}. Check free space and permissions, then restart Spark. {error}",
            path.display()
        ),
    })?;
    let apply = || -> Result<()> {
        for sql in &MIGRATIONS[(from - BASELINE) as usize..] {
            tx.execute_batch(sql)?;
        }
        tx.execute(
            "UPDATE store_meta SET schema_version = ?1 WHERE singleton = 1",
            [STATE_DATABASE_SCHEMA_VERSION],
        )?;
        let check: String = tx.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
        if check != "ok" {
            return Err(StorageError::InvalidConversationState {
                path: path.to_owned(),
                reason: format!("Database integrity check failed ({check})"),
            });
        }
        if let Some(table) = tx
            .query_row("PRAGMA foreign_key_check", [], |row| {
                row.get::<_, String>(0)
            })
            .optional()?
        {
            return Err(StorageError::InvalidConversationState {
                path: path.to_owned(),
                reason: format!("Foreign key violation in {table}"),
            });
        }
        tx.commit()?;
        Ok(())
    };
    apply().map_err(|error| StorageError::InvalidConversationState {
        path: path.to_owned(),
        reason: format!(
            "Could not upgrade {} from schema {from} to {STATE_DATABASE_SCHEMA_VERSION}. Keep the original database and its backup at {}. {error}",
            path.display(), backup.display()
        ),
    })
}

fn backup_database(path: &Path, version: i64) -> Result<PathBuf> {
    use rusqlite::backup::{Backup, StepResult};

    let dir = path.with_file_name("state-backups");
    #[cfg(windows)]
    let _directory = crate::private::create_dir(&dir)?;
    #[cfg(not(windows))]
    {
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder
            .recursive(true)
            .create(&dir)
            .map_err(|source| StorageError::io("create backup directory", &dir, source))?;
    }
    let temp = tempfile::NamedTempFile::new_in(&dir)
        .map_err(|source| StorageError::io("create backup in", &dir, source))?
        .into_temp_path();
    {
        // BEGIN IMMEDIATE excludes competing writers. SQLite needs a separate
        // reader to copy the committed snapshot, including uncheckpointed WAL.
        let reader = open_reader_connection(path)?;
        #[cfg(windows)]
        let _private = crate::private::restrict(&[&temp])?;
        let (mut destination, _) = connect(&temp)?;
        let step = Backup::new(&reader, &mut destination)?.step(-1)?;
        if !matches!(step, StepResult::Done) {
            return Err(StorageError::InvalidConversationState {
                path: path.to_owned(),
                reason: format!("SQLite backup did not finish ({step:?})"),
            });
        }
    }
    let backup = dir.join(format!("state-v{version}-{}.sqlite3", uuid::Uuid::new_v4()));
    temp.persist_noclobber(&backup)
        .map_err(|source| StorageError::io("save backup", &backup, source.error))?;
    Ok(backup)
}

#[cfg(windows)]
fn prepare_private_files(path: &Path) -> Result<Vec<std::fs::File>> {
    use crate::private::{create_new, pin, set_acl};
    use std::io::ErrorKind;

    // NTFS sidecars inherit the directory ACL.
    // Secure empty WAL files before SQLite can put data in them.
    let wal = path.with_extension("sqlite3-wal");
    let shm = path.with_extension("sqlite3-shm");
    let journal = path.with_extension("sqlite3-journal");
    let mut paths = vec![path, &wal, &shm];
    let mut files = Vec::new();
    let mut created = Vec::new();
    for &file in &paths {
        match pin(file, false) {
            Ok(handle) => files.push(handle),
            Err(StorageError::Io { source, .. }) if source.kind() == ErrorKind::NotFound => {
                match create_new(file) {
                    Ok(handle) => created.push((file, handle)),
                    Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                        files.push(pin(file, false)?)
                    }
                    Err(error) => return Err(StorageError::io("create", file, error)),
                }
            }
            Err(error) => return Err(error),
        }
    }
    // Release the journal before recovery, which may need to delete it.
    let _journal = match pin(&journal, false) {
        Ok(handle) => {
            paths.push(&journal);
            Some(handle)
        }
        Err(StorageError::Io { source, .. }) if source.kind() == ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    set_acl(&paths)?;
    for (file, exclusive) in created {
        drop(exclusive);
        files.push(pin(file, false)?);
    }
    Ok(files)
}

#[cfg(not(any(unix, windows)))]
fn connect(path: &Path) -> Result<(Connection, PathBuf)> {
    let connection = Connection::open(path)?;
    let resolved =
        spark_common::paths::canonicalize_clean(path).unwrap_or_else(|_| path.to_path_buf());
    Ok((connection, resolved))
}

/// Opens the state database only after making it and its present sidecars
/// owner-only. SQLite opens the resolved file without creating it or
/// following a link, so a file that disappears in between fails instead of
/// being recreated with default permissions.
#[cfg(any(unix, windows))]
fn connect(path: &Path) -> Result<(Connection, PathBuf)> {
    use rusqlite::OpenFlags;
    #[cfg(unix)]
    let resolved = prepare_private_files(path)?;
    #[cfg(windows)]
    let resolved = spark_common::paths::canonicalize_clean(path)
        .map_err(|source| StorageError::io("resolve", path, source))?;
    let flags =
        (OpenFlags::default() - OpenFlags::SQLITE_OPEN_CREATE) | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let connection = Connection::open_with_flags(&resolved, flags)?;
    Ok((connection, resolved))
}

/// Owner read and write: the state database holds bearer secrets.
#[cfg(unix)]
const PRIVATE_MODE: rustix::fs::Mode = rustix::fs::Mode::RUSR.union(rustix::fs::Mode::WUSR);

/// Publishes an empty owner-only file at `path` unless something, even a
/// dangling link, is already there, then restricts the resolved file and its
/// present `-wal`, `-shm` and `-journal` siblings. Returns the resolved path,
/// so an existing link to a relocated database stays in place.
#[cfg(unix)]
fn prepare_private_files(path: &Path) -> Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt as _;
    match std::fs::symlink_metadata(path) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let dir = path.parent().unwrap_or(Path::new("."));
            let temp = tempfile::NamedTempFile::new_in(dir)
                .map_err(|source| StorageError::io("create", dir, source))?;
            temp.as_file()
                .set_permissions(std::fs::Permissions::from_mode(0o600))
                .map_err(|source| StorageError::io("restrict access to", temp.path(), source))?;
            // Another opener's file wins.
            if let Err(error) = temp.into_temp_path().persist_noclobber(path) {
                if error.error.kind() != std::io::ErrorKind::AlreadyExists {
                    return Err(StorageError::io("create", path, error.error));
                }
            }
        }
        Err(source) => return Err(StorageError::io("inspect", path, source)),
    }
    let resolved =
        std::fs::canonicalize(path).map_err(|source| StorageError::io("resolve", path, source))?;
    let (Some(dir), Some(name)) = (resolved.parent(), resolved.file_name()) else {
        return Err(StorageError::io(
            "open",
            &resolved,
            std::io::Error::other("not a regular file"),
        ));
    };
    let directory =
        std::fs::File::open(dir).map_err(|source| StorageError::io("open", dir, source))?;
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let mut file_name = name.to_os_string();
        file_name.push(suffix);
        match restrict_access(&directory, &file_name) {
            Ok(true) => {}
            // Only a sidecar may be absent.
            Ok(false) if !suffix.is_empty() => {}
            Ok(false) => {
                let source = std::io::ErrorKind::NotFound.into();
                return Err(StorageError::io("open", &resolved, source));
            }
            Err(source) => {
                return Err(StorageError::io(
                    "restrict access to",
                    dir.join(&file_name),
                    source,
                ));
            }
        }
    }
    Ok(resolved)
}

/// Sets `name` in `dir` to [`PRIVATE_MODE`] without following a final link;
/// `Ok(false)` if it is absent. An `O_PATH` descriptor pins the inode, and
/// closing one keeps SQLite's POSIX locks on it, unlike an ordinary
/// descriptor. Linux `fchmodat` cannot refuse links, so chmod goes through
/// the descriptor's `/proc` entry.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn restrict_access(dir: &std::fs::File, name: &std::ffi::OsStr) -> std::io::Result<bool> {
    use rustix::fs::{chmod, fstat, openat, Mode, OFlags};
    use std::os::fd::AsRawFd as _;
    let flags = OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let file = match openat(dir, name, flags, Mode::empty()) {
        Ok(file) => file,
        Err(rustix::io::Errno::NOENT) => return Ok(false),
        Err(errno) => return Err(errno.into()),
    };
    if needs_private_mode(fstat(&file)?.st_mode)? {
        chmod(format!("/proc/self/fd/{}", file.as_raw_fd()), PRIVATE_MODE)?;
    }
    Ok(true)
}

/// Sets `name` in `dir` to [`PRIVATE_MODE`] without following a final link,
/// by path so no descriptor on a SQLite file is opened and closed; `Ok(false)`
/// if it is absent.
#[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
fn restrict_access(dir: &std::fs::File, name: &std::ffi::OsStr) -> std::io::Result<bool> {
    use rustix::fs::{chmodat, statat, AtFlags};
    let stat = match statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => stat,
        Err(rustix::io::Errno::NOENT) => return Ok(false),
        Err(errno) => return Err(errno.into()),
    };
    if needs_private_mode(stat.st_mode)? {
        chmodat(dir, name, PRIVATE_MODE, AtFlags::SYMLINK_NOFOLLOW)?;
    }
    Ok(true)
}

/// Whether a regular file's mode differs from [`PRIVATE_MODE`]; any other
/// file type, including a link, is an error.
#[cfg(unix)]
fn needs_private_mode(st_mode: rustix::fs::RawMode) -> std::io::Result<bool> {
    use rustix::fs::{FileType, Mode};
    if FileType::from_raw_mode(st_mode) != FileType::RegularFile {
        return Err(std::io::Error::other("not a regular file"));
    }
    Ok(Mode::from_raw_mode(st_mode) != PRIVATE_MODE)
}

/// Run a checkpoint and require it to be complete: not busy, with every WAL
/// frame checkpointed.
fn checkpoint(connection: &Connection, mode: &str) -> Result<()> {
    require_complete(mode, query_checkpoint(connection, mode)?)
}

/// The raw `(busy, log, checkpointed)` row of one checkpoint.
fn query_checkpoint(connection: &Connection, mode: &str) -> Result<(i64, i64, i64)> {
    Ok(
        connection.query_row(&format!("PRAGMA main.wal_checkpoint({mode})"), [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?,
    )
}

fn require_complete(mode: &str, (busy, log, checkpointed): (i64, i64, i64)) -> Result<()> {
    if busy != 0 || log < 0 || log != checkpointed {
        return Err(StorageError::CheckpointIncomplete {
            reason: format!(
                "conversation database {mode} checkpoint incomplete (busy={busy}, log={log}, \
                 checkpointed={checkpointed})"
            ),
        });
    }
    Ok(())
}

fn require_live(connection: &Connection, conversation_id: &str) -> Result<()> {
    let live: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM conversations WHERE id = ?1 AND deleted = 0)",
        [conversation_id],
        |row| row.get(0),
    )?;
    if !live {
        return Err(StorageError::ConversationCommitRejected {
            conversation_id: conversation_id.to_string(),
            reason: "conversation does not exist or was deleted".to_string(),
        });
    }
    Ok(())
}

fn configure(connection: &Connection, path: &Path) -> Result<()> {
    connection.busy_timeout(Duration::from_secs(5))?;
    connection.pragma_update(None, "foreign_keys", "ON")?;
    let journal_mode: String =
        connection.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))?;
    if !journal_mode.eq_ignore_ascii_case("wal") {
        return Err(StorageError::InvalidConversationState {
            path: path.to_path_buf(),
            reason: format!(
                "Conversation database {} cannot use WAL journaling (got {journal_mode}); \
                 it must live on a local filesystem.",
                path.display()
            ),
        });
    }
    // Approved policy: NORMAL keeps committed state across process crashes but
    // can lose recent acknowledged transactions on power loss.
    connection.pragma_update(None, "synchronous", "NORMAL")?;
    connection.pragma_update(None, "checkpoint_fullfsync", "ON")?;
    Ok(())
}

impl WriteTransaction<'_> {
    /// Revision stamped on every row this transaction changes.
    pub(crate) fn revision(&self) -> i64 {
        self.revision
    }

    /// The connection, for row reads shared with read transactions.
    pub(crate) fn connection(&self) -> &Connection {
        &self.tx
    }

    pub(crate) fn put_conversation(&self, row: &ConversationRow) -> Result<()> {
        self.tx.execute(
            "INSERT INTO conversations (id, project_path, scope, handle, created_at, updated_at, \
             revision, title, preview, running, needs_attention, launched_run_ids, metadata) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13) \
             ON CONFLICT (id) DO UPDATE SET project_path = excluded.project_path, \
             handle = excluded.handle, updated_at = excluded.updated_at, \
             revision = excluded.revision, deleted = 0, title = excluded.title, \
             preview = excluded.preview, running = excluded.running, \
             needs_attention = excluded.needs_attention, \
             launched_run_ids = excluded.launched_run_ids, metadata = excluded.metadata",
            params![
                row.id,
                row.project_path,
                row.scope.as_str(),
                row.handle,
                row.created_at,
                row.updated_at,
                self.revision,
                row.title,
                row.preview,
                row.running,
                row.needs_attention,
                serde_json::to_string(&row.launched_run_ids).expect("string array serializes"),
                row.metadata.to_string(),
            ],
        )?;
        Ok(())
    }

    /// Tombstone a conversation and every live child row, releasing its handle.
    pub(crate) fn delete_conversation(&self, conversation_id: &str) -> Result<bool> {
        for table in [
            "turns",
            "segments",
            "artifacts",
            "attachments",
            "blob_references",
            "runtime_sessions",
        ] {
            self.tx.execute(
                &format!(
                    "UPDATE {table} SET deleted = 1, revision = ?1 \
                     WHERE conversation_id = ?2 AND deleted = 0"
                ),
                params![self.revision, conversation_id],
            )?;
        }
        // Internal state with no tombstones to deliver.
        for table in ["inbox_events", "inbox_runs", "tool_outputs"] {
            self.tx.execute(
                &format!("DELETE FROM {table} WHERE conversation_id = ?1"),
                [conversation_id],
            )?;
        }
        let changed = self.tx.execute(
            "UPDATE conversations SET deleted = 1, revision = ?1 WHERE id = ?2 AND deleted = 0",
            params![self.revision, conversation_id],
        )?;
        Ok(changed > 0)
    }

    pub(crate) fn put_turn(&self, row: &TurnRow) -> Result<()> {
        self.touch(&row.conversation_id)?;
        // Moving an existing turn invalidates older page cursors; appends do not.
        self.tx.execute(
            "INSERT INTO turns (conversation_id, turn_id, role, kind, position, settled, status, \
             updated_at, revision, payload) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10) \
             ON CONFLICT (conversation_id, turn_id) DO UPDATE SET \
             order_changed_revision = iif(turns.position != excluded.position, \
             excluded.revision, turns.order_changed_revision), \
             role = excluded.role, kind = excluded.kind, position = excluded.position, \
             settled = excluded.settled, status = excluded.status, \
             updated_at = excluded.updated_at, revision = excluded.revision, deleted = 0, \
             payload = excluded.payload",
            params![
                row.conversation_id,
                row.id,
                row.role,
                row.kind,
                row.position,
                row.settled,
                row.status,
                row.updated_at,
                self.revision,
                row.payload.to_string(),
            ],
        )?;
        Ok(())
    }

    pub(crate) fn put_segment(&self, row: &SegmentRow) -> Result<()> {
        self.touch(&row.conversation_id)?;
        self.tx.execute(
            "INSERT INTO segments (conversation_id, segment_id, turn_id, kind, sort_order, status, \
             updated_at, revision, payload) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) \
             ON CONFLICT (conversation_id, segment_id) DO UPDATE SET \
             turn_id = excluded.turn_id, kind = excluded.kind, sort_order = excluded.sort_order, \
             status = excluded.status, updated_at = excluded.updated_at, \
             revision = excluded.revision, deleted = 0, payload = excluded.payload",
            params![
                row.conversation_id,
                row.id,
                row.turn_id,
                row.kind,
                row.order,
                row.status,
                row.updated_at,
                self.revision,
                row.payload.to_string(),
            ],
        )?;
        Ok(())
    }

    pub(crate) fn put_artifact(&self, row: &ArtifactRow) -> Result<()> {
        self.touch(&row.conversation_id)?;
        self.tx.execute(
            "INSERT INTO artifacts (conversation_id, collection, artifact_id, turn_id, status, \
             updated_at, revision, payload, position) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, \
             (SELECT coalesce(max(position), 0) + 1 FROM artifacts \
             WHERE conversation_id = ?1 AND collection = ?2)) \
             ON CONFLICT (conversation_id, collection, artifact_id) DO UPDATE SET \
             turn_id = excluded.turn_id, status = excluded.status, \
             updated_at = excluded.updated_at, revision = excluded.revision, deleted = 0, \
             payload = excluded.payload",
            params![
                row.conversation_id,
                row.collection,
                row.id,
                row.turn_id,
                row.status,
                row.updated_at,
                self.revision,
                row.payload.to_string(),
            ],
        )?;
        Ok(())
    }

    pub(crate) fn put_attachment(&self, row: &AttachmentRow) -> Result<()> {
        self.touch(&row.conversation_id)?;
        self.tx.execute(
            "INSERT INTO attachments (conversation_id, attachment_id, blob_path, status, \
             updated_at, revision, payload) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
             ON CONFLICT (conversation_id, attachment_id) DO UPDATE SET \
             blob_path = excluded.blob_path, status = excluded.status, \
             updated_at = excluded.updated_at, revision = excluded.revision, deleted = 0, \
             payload = excluded.payload",
            params![
                row.conversation_id,
                row.id,
                row.blob_path,
                row.status,
                row.updated_at,
                self.revision,
                row.payload.to_string(),
            ],
        )?;
        Ok(())
    }

    pub(crate) fn put_blob_reference(
        &self,
        conversation_id: &str,
        owner_kind: &str,
        owner_id: &str,
        blob_path: &str,
    ) -> Result<()> {
        self.touch(conversation_id)?;
        self.tx.execute(
            "INSERT INTO blob_references (conversation_id, owner_kind, owner_id, blob_path, \
             revision) VALUES (?1, ?2, ?3, ?4, ?5) \
             ON CONFLICT (conversation_id, owner_kind, owner_id, blob_path) DO UPDATE SET \
             revision = excluded.revision, deleted = 0",
            params![
                conversation_id,
                owner_kind,
                owner_id,
                blob_path,
                self.revision
            ],
        )?;
        Ok(())
    }

    pub(crate) fn put_runtime_session(
        &self,
        conversation_id: &str,
        provider: &str,
        payload: &Value,
    ) -> Result<()> {
        // Internal recovery bookkeeping: never a browser-visible change.
        self.require_live(conversation_id)?;
        self.tx.execute(
            "INSERT INTO runtime_sessions (conversation_id, provider, revision, payload) \
             VALUES (?1, ?2, ?3, ?4) ON CONFLICT (conversation_id, provider) DO UPDATE SET \
             revision = excluded.revision, deleted = 0, payload = excluded.payload",
            params![
                conversation_id,
                provider,
                self.revision,
                payload.to_string()
            ],
        )?;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn delete_turn(&self, conversation_id: &str, turn_id: &str) -> Result<bool> {
        self.tombstone("turns", "turn_id = ?3", conversation_id, &[turn_id])
    }

    pub(crate) fn put_tool_output(
        &self,
        conversation_id: &str,
        segment_id: &str,
        content: &str,
    ) -> Result<()> {
        self.require_live(conversation_id)?;
        self.tx.execute(
            "INSERT INTO tool_outputs (conversation_id, segment_id, content) \
             VALUES (?1, ?2, ?3) \
             ON CONFLICT (conversation_id, segment_id) DO UPDATE SET content = excluded.content",
            params![conversation_id, segment_id, content],
        )?;
        Ok(())
    }

    pub(crate) fn delete_tool_output(
        &self,
        conversation_id: &str,
        segment_id: &str,
    ) -> Result<bool> {
        self.require_live(conversation_id)?;
        let deleted = self.tx.execute(
            "DELETE FROM tool_outputs WHERE conversation_id = ?1 AND segment_id = ?2",
            params![conversation_id, segment_id],
        )?;
        Ok(deleted > 0)
    }

    /// Tombstone a segment and delete any externalized tool output it owns.
    pub(crate) fn delete_segment(&self, conversation_id: &str, segment_id: &str) -> Result<bool> {
        let deleted = self.tombstone(
            "segments",
            "segment_id = ?3",
            conversation_id,
            &[segment_id],
        )?;
        self.tx.execute(
            "DELETE FROM tool_outputs WHERE conversation_id = ?1 AND segment_id = ?2",
            params![conversation_id, segment_id],
        )?;
        Ok(deleted)
    }

    pub(crate) fn delete_attachment(
        &self,
        conversation_id: &str,
        attachment_id: &str,
    ) -> Result<bool> {
        self.tombstone(
            "attachments",
            "attachment_id = ?3",
            conversation_id,
            &[attachment_id],
        )
    }

    pub(crate) fn delete_blob_reference(
        &self,
        conversation_id: &str,
        owner_kind: &str,
        owner_id: &str,
        blob_path: &str,
    ) -> Result<bool> {
        self.tombstone(
            "blob_references",
            "owner_kind = ?3 AND owner_id = ?4 AND blob_path = ?5",
            conversation_id,
            &[owner_kind, owner_id, blob_path],
        )
    }

    /// Tombstone every live conversation of a project and record the
    /// pending filesystem cleanup. Returns the tombstoned conversation ids
    /// and whether a row was removed from `projects`.
    pub(crate) fn delete_project(
        &self,
        marker: &ProjectDeletionMarker,
    ) -> Result<(Vec<String>, bool)> {
        let ids = {
            let mut statement = self.tx.prepare(
                "SELECT id FROM conversations WHERE project_path = ?1 AND deleted = 0 \
                 AND scope = 'workspace' ORDER BY id",
            )?;
            let ids = statement
                .query_map([&marker.project_path], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            ids
        };
        for id in &ids {
            self.delete_conversation(id)?;
        }
        // The project's private records go in the same commit; workflow
        // milestones are global and stay.
        let project_deleted = self.tx.execute(
            "DELETE FROM projects WHERE project_id = ?1",
            [&marker.project_id],
        )? > 0;
        for table in ["standing_roles", "missions", "trigger_activations"] {
            self.tx.execute(
                &format!("DELETE FROM {table} WHERE project_id = ?1"),
                [&marker.project_id],
            )?;
        }
        self.tx.execute(
            "INSERT INTO project_deletions (project_path, project_id, phase, deletion_revision, \
             response) VALUES (?1, ?2, 'cleanup_pending', ?3, ?4) \
             ON CONFLICT (project_path) DO UPDATE SET project_id = excluded.project_id, \
             deletion_revision = excluded.deletion_revision, response = excluded.response",
            params![
                marker.project_path,
                marker.project_id,
                self.revision,
                marker.response.to_string()
            ],
        )?;
        Ok((ids, project_deleted))
    }

    fn tombstone(
        &self,
        table: &str,
        identity: &str,
        conversation_id: &str,
        keys: &[&str],
    ) -> Result<bool> {
        self.touch(conversation_id)?;
        let mut values: Vec<&dyn rusqlite::ToSql> = vec![&self.revision, &conversation_id];
        values.extend(keys.iter().map(|key| key as &dyn rusqlite::ToSql));
        let changed = self.tx.execute(
            &format!(
                "UPDATE {table} SET deleted = 1, revision = ?1 \
                 WHERE conversation_id = ?2 AND {identity} AND deleted = 0"
            ),
            values.as_slice(),
        )?;
        Ok(changed > 0)
    }

    /// Every row this transaction changed in one conversation, tombstones
    /// included: the entity result of a mutation.
    pub(crate) fn changed_rows(&self, conversation_id: &str) -> Result<Vec<EntityRow>> {
        entity_rows(
            &self.tx,
            CONVERSATION_CHANGES_SQL,
            params![conversation_id, self.revision - 1, self.revision, i64::MAX],
        )
    }

    fn require_live(&self, conversation_id: &str) -> Result<()> {
        require_live(&self.tx, conversation_id)
    }

    /// Stamp the owning conversation with this revision; children of a
    /// missing or deleted conversation are rejected. Alone, it re-delivers the
    /// conversation row, such as when a summary decoration changed.
    pub(crate) fn touch(&self, conversation_id: &str) -> Result<()> {
        let changed = self.tx.execute(
            "UPDATE conversations SET revision = ?1 WHERE id = ?2 AND deleted = 0",
            params![self.revision, conversation_id],
        )?;
        if changed == 0 {
            return Err(StorageError::ConversationCommitRejected {
                conversation_id: conversation_id.to_string(),
                reason: "conversation does not exist or was deleted".to_string(),
            });
        }
        Ok(())
    }
}

impl ReadTransaction<'_> {
    /// The connection, for row reads shared with write transactions.
    pub(crate) fn connection(&self) -> &Connection {
        &self.tx
    }

    /// Highest committed revision visible to this snapshot.
    pub fn watermark(&self) -> i64 {
        self.watermark
    }

    /// Live conversation rows for one project, or all projects, newest first.
    pub fn summaries(&self, project_path: Option<&str>) -> Result<Vec<EntityRow>> {
        match project_path {
            Some(project_path) => self.entity_rows(SUMMARIES_FOR_PROJECT_SQL, [project_path]),
            None => self.entity_rows(SUMMARIES_ALL_SQL, []),
        }
    }

    /// A live conversation's metadata and summary row.
    pub fn conversation_row(&self, conversation_id: &str) -> Result<Option<EntityRow>> {
        Ok(self
            .entity_rows(LIVE_CONVERSATION_SQL, [conversation_id])?
            .pop())
    }

    /// One turn's current row or tombstone.
    pub fn turn_row(&self, conversation_id: &str, turn_id: &str) -> Result<Option<EntityRow>> {
        Ok(self
            .entity_rows(
                "SELECT 'turn', conversation_id, turn_id, NULL, NULL, position, NULL, revision, \
                 deleted, CASE WHEN deleted THEN NULL ELSE payload END FROM turns \
                 WHERE conversation_id = ?1 AND turn_id = ?2",
                [conversation_id, turn_id],
            )?
            .pop())
    }

    /// One segment's externalized tool output, if stored.
    pub fn tool_output(&self, conversation_id: &str, segment_id: &str) -> Result<Option<String>> {
        Ok(self
            .tx
            .query_row(
                "SELECT content FROM tool_outputs WHERE conversation_id = ?1 AND segment_id = ?2",
                params![conversation_id, segment_id],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// One segment's current row or tombstone.
    pub fn segment_row(
        &self,
        conversation_id: &str,
        segment_id: &str,
    ) -> Result<Option<EntityRow>> {
        Ok(self
            .entity_rows(
                "SELECT 'segment', conversation_id, segment_id, NULL, turn_id, NULL, sort_order, \
                 revision, deleted, CASE WHEN deleted THEN NULL ELSE payload END FROM segments \
                 WHERE conversation_id = ?1 AND segment_id = ?2",
                [conversation_id, segment_id],
            )?
            .pop())
    }

    /// Live conversations needing attention, newest first.
    pub fn attention_summaries(&self) -> Result<Vec<EntityRow>> {
        self.entity_rows(ATTENTION_SUMMARIES_SQL, [])
    }

    /// Replacement rows and tombstones changed after `since`, up to this
    /// snapshot's watermark. Never partial: over the limits it requests resync.
    pub fn changes(&self, scope: ChangeScope<'_>, generation: &str, since: i64) -> Result<CatchUp> {
        if generation != self.generation {
            return Ok(CatchUp::Reset(ResetReason::GenerationChanged));
        }
        if since > self.watermark {
            return Ok(CatchUp::Reset(ResetReason::CursorAhead));
        }
        let limit = CATCH_UP_MAX_ROWS as i64 + 1;
        let rows = match scope {
            ChangeScope::Conversation(conversation_id) => self.entity_rows(
                CONVERSATION_CHANGES_SQL,
                params![conversation_id, since, self.watermark, limit],
            )?,
            ChangeScope::Summaries { project_path } => self.entity_rows(
                SUMMARY_CHANGES_SQL,
                params![project_path, since, self.watermark, limit],
            )?,
        };
        if rows.len() > CATCH_UP_MAX_ROWS {
            return Ok(CatchUp::Reset(ResetReason::CatchupLimit));
        }
        let batch = ChangeBatch {
            from_revision: since,
            watermark: self.watermark,
            rows,
        };
        // The byte cap covers the whole serialized batch: identities,
        // tombstones and envelope fields, not just payloads.
        let bytes = serde_json::to_vec(&batch)
            .map_err(|source| StorageError::JsonWrite {
                path: PathBuf::from(STATE_DATABASE_FILE_NAME),
                source,
            })?
            .len();
        if bytes > CATCH_UP_MAX_BYTES {
            return Ok(CatchUp::Reset(ResetReason::CatchupLimit));
        }
        Ok(CatchUp::Batch(batch))
    }

    /// The newest `limit` live turns, or the `limit` turns older than
    /// `before`, with their segments and owned artifacts.
    pub fn page(
        &self,
        conversation_id: &str,
        limit: usize,
        before: Option<&PageCursor>,
    ) -> Result<PageRead> {
        let Some(conversation) = self
            .entity_rows(LIVE_CONVERSATION_SQL, [conversation_id])?
            .pop()
        else {
            return Ok(PageRead::Missing);
        };
        let opening_revision = match before {
            Some(cursor) => {
                let moved: bool = self.tx.query_row(
                    ORDER_CHANGED_SQL,
                    params![conversation_id, cursor.opening_revision],
                    |row| row.get(0),
                )?;
                if moved {
                    return Ok(PageRead::Reset(ResetReason::OrderChanged));
                }
                cursor.opening_revision
            }
            None => self.watermark,
        };
        let (before_position, before_turn_id) = before
            .map(|cursor| (cursor.before_position, cursor.before_turn_id.as_str()))
            .unwrap_or((i64::MAX, ""));
        let mut turns = self.entity_rows(
            PAGE_TURNS_SQL,
            params![
                conversation_id,
                before_position,
                before_turn_id,
                limit as i64 + 1
            ],
        )?;
        let older_cursor = if turns.len() > limit {
            turns.truncate(limit);
            turns.last().map(|oldest| PageCursor {
                opening_revision,
                before_position: oldest.position.unwrap_or_default(),
                before_turn_id: oldest.id.clone(),
            })
        } else {
            None
        };
        turns.reverse();

        let turn_ids: Vec<String> = turns.iter().map(|turn| turn.id.clone()).collect();
        let mut rows = turns;
        for turn_id in &turn_ids {
            rows.extend(self.entity_rows(PAGE_SEGMENTS_SQL, [conversation_id, turn_id])?);
            rows.extend(self.entity_rows(PAGE_ARTIFACTS_SQL, [conversation_id, turn_id])?);
        }
        // Few rows, sorted here rather than by a second index.
        let mut pinned_turns = self.entity_rows(PINNED_TURNS_SQL, [conversation_id])?;
        pinned_turns
            .sort_by(|left, right| (left.position, &left.id).cmp(&(right.position, &right.id)));
        let mut pinned_artifacts = self.entity_rows(PINNED_ARTIFACTS_SQL, [conversation_id])?;
        pinned_artifacts.sort_by(|left, right| {
            (&left.collection, left.position).cmp(&(&right.collection, right.position))
        });
        let mut pinned_turn_ids = Vec::new();
        for turn in pinned_turns {
            if turn_ids.contains(&turn.id) {
                continue;
            }
            pinned_turn_ids.push(turn.id.clone());
            let segments = self.entity_rows(PAGE_SEGMENTS_SQL, [conversation_id, &turn.id])?;
            rows.push(turn);
            rows.extend(segments);
        }
        let mut pinned_artifact_ids = Vec::new();
        for artifact in pinned_artifacts {
            if artifact
                .turn_id
                .as_ref()
                .is_some_and(|owner| turn_ids.contains(owner))
            {
                continue;
            }
            pinned_artifact_ids.push((
                artifact.collection.clone().unwrap_or_default(),
                artifact.id.clone(),
            ));
            rows.push(artifact);
        }
        Ok(PageRead::Page(TurnPage {
            watermark: self.watermark,
            conversation,
            rows,
            turn_ids,
            pinned_turn_ids,
            pinned_artifact_ids,
            older_cursor,
        }))
    }

    /// Every live row of a conversation; `None` when it is unknown or deleted.
    pub fn conversation(&self, conversation_id: &str) -> Result<Option<StoredConversation>> {
        let head = self.tx.query_row(
            "SELECT project_path, scope, handle, metadata, revision \
             FROM conversations WHERE id = ?1 AND deleted = 0",
            [conversation_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            },
        );
        let (project_path, scope, handle, metadata, revision) = match head {
            Ok(head) => head,
            Err(rusqlite::Error::QueryReturnedNoRows) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let scope = ConversationScope::parse(&scope).ok_or_else(|| {
            StorageError::InvalidConversationState {
                path: PathBuf::from(conversation_id),
                reason: format!("Unknown conversation scope {scope}"),
            }
        })?;
        let turns = self
            .json_rows(
                "SELECT turn_id, position, payload FROM turns \
             WHERE conversation_id = ?1 AND deleted = 0 ORDER BY position, turn_id",
                conversation_id,
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                },
            )?
            .into_iter()
            .map(|(id, position, payload)| Ok((id, position, parse(&payload)?)))
            .collect::<Result<Vec<_>>>()?;
        let segments = self
            .json_rows(
                "SELECT s.payload FROM segments s JOIN turns t \
                 ON t.conversation_id = s.conversation_id AND t.turn_id = s.turn_id \
                 WHERE s.conversation_id = ?1 AND s.deleted = 0 \
                 ORDER BY t.position, s.sort_order, s.segment_id",
                conversation_id,
                |row| row.get::<_, String>(0),
            )?
            .iter()
            .map(|payload| parse(payload))
            .collect::<Result<Vec<_>>>()?;
        let artifacts = self
            .json_rows(
                "SELECT collection, artifact_id, position, turn_id, payload FROM artifacts \
                 WHERE conversation_id = ?1 AND deleted = 0 ORDER BY collection, position",
                conversation_id,
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, String>(4)?,
                    ))
                },
            )?
            .into_iter()
            .map(|(collection, id, position, owner, payload)| {
                Ok((collection, id, position, owner, parse(&payload)?))
            })
            .collect::<Result<Vec<_>>>()?;
        let attachments = self
            .json_rows(
                "SELECT attachment_id, blob_path, status, payload FROM attachments \
                 WHERE conversation_id = ?1 AND deleted = 0 ORDER BY attachment_id",
                conversation_id,
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get::<_, String>(3)?,
                    ))
                },
            )?
            .into_iter()
            .map(
                |(id, path, status, payload): (String, String, String, String)| {
                    Ok((id, path, status, parse(&payload)?))
                },
            )
            .collect::<Result<Vec<_>>>()?;
        Ok(Some(StoredConversation {
            project_path,
            scope,
            handle,
            revision,
            metadata: parse(&metadata)?,
            turns,
            segments,
            artifacts,
            attachments,
        }))
    }

    /// The project a conversation id belongs to and whether it was deleted.
    pub fn conversation_location(&self, conversation_id: &str) -> Result<Option<(String, bool)>> {
        match self.tx.query_row(
            "SELECT project_path, deleted FROM conversations WHERE id = ?1",
            [conversation_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ) {
            Ok(location) => Ok(Some(location)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// The live conversation holding `handle`: (conversation id, project path).
    pub fn conversation_by_handle(&self, handle: &str) -> Result<Option<(String, String)>> {
        match self.tx.query_row(
            "SELECT id, project_path FROM conversations WHERE handle = ?1 AND deleted = 0 \
             AND handle IS NOT NULL",
            [handle],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ) {
            Ok(found) => Ok(Some(found)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// Live conversation ids of one project, in id order.
    pub fn conversation_ids(&self, project_path: &str) -> Result<Vec<String>> {
        self.json_rows(
            "SELECT id FROM conversations WHERE project_path = ?1 AND deleted = 0 \
             AND scope = 'workspace' ORDER BY id",
            project_path,
            |row| row.get(0),
        )
    }

    /// Live conversations with an active or queued turn or an undecided
    /// live delivery: (conversation id, project path).
    pub fn unsettled_conversations(&self) -> Result<Vec<(String, String)>> {
        let mut statement = self.tx.prepare_cached(UNSETTLED_CONVERSATIONS_SQL)?;
        let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The most recently written live runtime session payload.
    pub fn runtime_session(&self, conversation_id: &str) -> Result<Option<Value>> {
        let payload = self
            .json_rows(
                "SELECT payload FROM runtime_sessions WHERE conversation_id = ?1 AND deleted = 0 \
                 ORDER BY revision DESC LIMIT 1",
                conversation_id,
                |row| row.get::<_, String>(0),
            )?
            .pop();
        payload.map(|payload| parse(&payload)).transpose()
    }

    pub fn project_deletions(&self) -> Result<Vec<ProjectDeletionMarker>> {
        let mut statement = self.tx.prepare(
            "SELECT project_path, project_id, response FROM project_deletions ORDER BY project_path",
        )?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get::<_, String>(2)?))
            })?
            .collect::<rusqlite::Result<Vec<(String, String, String)>>>()?;
        rows.into_iter()
            .map(|(project_path, project_id, response)| {
                Ok(ProjectDeletionMarker {
                    project_path,
                    project_id,
                    response: parse(&response)?,
                })
            })
            .collect()
    }

    /// Newest `limit` workflow milestones (oldest first) and the snapshot's
    /// highest `seq` (`-1` when the table is empty).
    pub fn workflow_milestones_tail(&self, limit: usize) -> Result<(i64, Vec<Value>)> {
        let last_seq: i64 = self.tx.query_row(
            "SELECT coalesce(max(seq), -1) FROM workflow_milestones",
            [],
            |row| row.get(0),
        )?;
        let mut statement = self.tx.prepare_cached(
            "SELECT entry FROM (SELECT seq, entry FROM workflow_milestones \
             ORDER BY seq DESC LIMIT ?1) ORDER BY seq ASC",
        )?;
        let entries = statement
            .query_map([limit as i64], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let parsed = entries
            .iter()
            .map(|text| parse(text))
            .collect::<Result<Vec<_>>>()?;
        Ok((last_seq, parsed))
    }

    /// Workflow milestones with `seq > after_seq`, oldest first, together with
    /// the highest returned `seq` (or `after_seq` when none matched).
    pub fn workflow_milestones_after(&self, after_seq: i64) -> Result<(i64, Vec<Value>)> {
        let mut statement = self.tx.prepare_cached(
            "SELECT seq, entry FROM workflow_milestones WHERE seq > ?1 ORDER BY seq ASC",
        )?;
        let rows = statement
            .query_map([after_seq], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut last_seq = after_seq;
        let mut entries = Vec::with_capacity(rows.len());
        for (seq, text) in rows {
            last_seq = seq;
            entries.push(parse(&text)?);
        }
        Ok((last_seq, entries))
    }

    /// Every stored mission id across all projects.
    pub fn mission_ids(&self) -> Result<HashSet<String>> {
        let mut statement = self.tx.prepare_cached("SELECT mission_id FROM missions")?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    fn json_rows<T>(
        &self,
        sql: &str,
        key: &str,
        map: impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
    ) -> Result<Vec<T>> {
        let mut statement = self.tx.prepare_cached(sql)?;
        let rows = statement.query_map([key], map)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    fn entity_rows(&self, sql: &str, params: impl rusqlite::Params) -> Result<Vec<EntityRow>> {
        entity_rows(&self.tx, sql, params)
    }
}

fn entity_rows(
    connection: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> Result<Vec<EntityRow>> {
    let mut statement = connection.prepare_cached(sql)?;
    let rows = statement.query_map(params, |row| {
        let kind = match row.get_ref(0)?.as_str()? {
            "conversation" => EntityKind::Conversation,
            "turn" => EntityKind::Turn,
            "segment" => EntityKind::Segment,
            "artifact" => EntityKind::Artifact,
            _ => EntityKind::Attachment,
        };
        let payload: Option<String> = row.get(9)?;
        Ok(EntityRow {
            kind,
            conversation_id: row.get(1)?,
            id: row.get(2)?,
            collection: row.get(3)?,
            turn_id: row.get(4)?,
            position: row.get(5)?,
            order: row.get(6)?,
            revision: row.get(7)?,
            deleted: row.get(8)?,
            payload: payload
                .map(|payload| serde_json::from_str(&payload))
                .transpose()
                .map_err(|error| {
                    rusqlite::Error::FromSqlConversionFailure(
                        9,
                        rusqlite::types::Type::Text,
                        Box::new(error),
                    )
                })?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The connection after a complete FULL checkpoint, for rechecking cleanup
/// candidates against current rows before removing files.
pub struct CheckpointedView<'a> {
    connection: &'a Connection,
}

impl CheckpointedView<'_> {
    /// Whether any live reference names `blob_path` or a path below it.
    pub fn has_live_reference_under(&self, blob_path: &str) -> Result<bool> {
        let prefix = format!("{}/", blob_path.trim_end_matches('/'));
        Ok(self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM blob_references WHERE deleted = 0 \
             AND (blob_path = ?1 OR substr(blob_path, 1, length(?2)) = ?2))",
            params![blob_path, prefix],
            |row| row.get(0),
        )?)
    }

    pub fn conversation_is_live(&self, conversation_id: &str) -> Result<bool> {
        Ok(self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM conversations WHERE id = ?1 AND deleted = 0)",
            [conversation_id],
            |row| row.get(0),
        )?)
    }

    pub fn project_has_live_conversations(&self, project_path: &str) -> Result<bool> {
        Ok(self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM conversations WHERE project_path = ?1 AND deleted = 0 \
             AND scope = 'workspace')",
            [project_path],
            |row| row.get(0),
        )?)
    }
}

fn parse(payload: &str) -> Result<Value> {
    serde_json::from_str(payload).map_err(|source| StorageError::JsonRead {
        path: PathBuf::from(STATE_DATABASE_FILE_NAME),
        source,
    })
}
