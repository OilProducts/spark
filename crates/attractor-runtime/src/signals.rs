//! Lightweight in-process run stop/cancel signal registry.
//!
//! Active executors, handlers, and queue waiters subscribe to a [`RunStopSignal`]
//! once and read an in-memory atomic flag on every poll tick instead of opening
//! SQLite. [`RunStore`] automatically updates live entries whenever a committed
//! run write changes `status`. Cross-process writes are detected via the shared
//! `StateDatabase` writer connection's `PRAGMA data_version`, which SQLite
//! increments only when a *different* connection commits to the database — so
//! single-process polling never queries `runs` while cross-process cancels are
//! still observed promptly. Entries drop out of the registry automatically when
//! the last [`RunStopSignal`] for a run is dropped.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Instant;

use spark_storage::StateDatabase;

const STATE_ACTIVE: u8 = 0;
const STATE_CANCEL_REQUESTED: u8 = 1;
const STATE_CANCELED: u8 = 2;
const STATE_STOPPED_OTHER: u8 = 3;

/// Minimum interval between `PRAGMA data_version` external-change probes on
/// hot polling loops, amortized once per database (not per run).
const EXTERNAL_SYNC_INTERVAL_MS: u64 = 250;

fn monotonic_ms() -> u64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    let elapsed = EPOCH.get_or_init(Instant::now).elapsed().as_millis();
    u64::try_from(elapsed).unwrap_or(u64::MAX)
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct SignalKey {
    db_generation: String,
    run_id: String,
}

struct DbSyncState {
    db_generation: String,
    database: Arc<StateDatabase>,
    last_data_version: AtomicI64,
    last_check_ms: AtomicU64,
    sync_lock: Mutex<()>,
}

impl std::fmt::Debug for DbSyncState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DbSyncState")
            .field("db_generation", &self.db_generation)
            .finish()
    }
}

impl Drop for DbSyncState {
    fn drop(&mut self) {
        let mut states = db_sync_registry()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if states
            .get(&self.db_generation)
            .is_some_and(|weak| weak.strong_count() == 0)
        {
            states.remove(&self.db_generation);
        }
    }
}

#[derive(Debug)]
struct RunStopEntry {
    key: SignalKey,
    db_sync: Arc<DbSyncState>,
    /// Last database revision applied to this entry, serializing concurrent
    /// write notifications and initial subscribe snapshots so an older read
    /// or delayed write notification never overwrites a newer commit.
    last_revision: Mutex<i64>,
    state: AtomicU8,
    stopped: AtomicBool,
}

impl RunStopEntry {
    fn new(key: SignalKey, db_sync: Arc<DbSyncState>) -> Self {
        Self {
            key,
            db_sync,
            last_revision: Mutex::new(-1),
            state: AtomicU8::new(STATE_ACTIVE),
            stopped: AtomicBool::new(false),
        }
    }

    fn apply_status(&self, revision: i64, status: &str) {
        let mut last = self
            .last_revision
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if revision < *last {
            return;
        }
        *last = revision;
        let next = status_to_signal_state(status);
        self.state.store(next, Ordering::Release);
        self.stopped.store(next != STATE_ACTIVE, Ordering::Release);
    }
}

impl Drop for RunStopEntry {
    fn drop(&mut self) {
        let mut entries = registry()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if entries
            .get(&self.key)
            .is_some_and(|weak| weak.strong_count() == 0)
        {
            entries.remove(&self.key);
        }
    }
}

type Registry = Mutex<HashMap<SignalKey, Weak<RunStopEntry>>>;
type DbSyncRegistry = Mutex<HashMap<String, Weak<DbSyncState>>>;

fn registry() -> &'static Registry {
    static REGISTRY: OnceLock<Registry> = OnceLock::new();
    REGISTRY.get_or_init(Mutex::default)
}

fn db_sync_registry() -> &'static DbSyncRegistry {
    static REGISTRY: OnceLock<DbSyncRegistry> = OnceLock::new();
    REGISTRY.get_or_init(Mutex::default)
}

fn register_db_sync(database: &Arc<StateDatabase>) -> Arc<DbSyncState> {
    let generation = database.generation().to_string();
    {
        let states = db_sync_registry()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if let Some(existing) = states.get(&generation).and_then(Weak::upgrade) {
            return existing;
        }
    }
    let initial_version = database.external_data_version(false).unwrap_or(0);
    let mut states = db_sync_registry()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    if let Some(existing) = states.get(&generation).and_then(Weak::upgrade) {
        return existing;
    }
    let state = Arc::new(DbSyncState {
        db_generation: generation.clone(),
        database: Arc::clone(database),
        last_data_version: AtomicI64::new(initial_version),
        last_check_ms: AtomicU64::new(monotonic_ms()),
        sync_lock: Mutex::new(()),
    });
    states.insert(generation, Arc::downgrade(&state));
    state
}

fn sync_external_if_needed(db_sync: &DbSyncState, force: bool) {
    if !force {
        let now_ms = monotonic_ms();
        let last_ms = db_sync.last_check_ms.load(Ordering::Relaxed);
        if now_ms.saturating_sub(last_ms) < EXTERNAL_SYNC_INTERVAL_MS {
            return;
        }
        if db_sync
            .last_check_ms
            .compare_exchange(last_ms, now_ms, Ordering::AcqRel, Ordering::Relaxed)
            .is_err()
        {
            return;
        }
    }
    let Some(version) = db_sync.database.external_data_version(!force) else {
        return;
    };
    if version == db_sync.last_data_version.load(Ordering::Acquire) {
        return;
    }
    let _guard = db_sync
        .sync_lock
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    if version == db_sync.last_data_version.load(Ordering::Acquire) {
        return;
    }
    refresh_live_entries_for_db(&db_sync.db_generation, &db_sync.database);
    db_sync.last_data_version.store(version, Ordering::Release);
}

fn refresh_live_entries_for_db(db_generation: &str, database: &StateDatabase) {
    let live_entries: Vec<Arc<RunStopEntry>> = {
        let entries = registry()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        entries
            .iter()
            .filter(|(key, _)| key.db_generation == db_generation)
            .filter_map(|(_, weak)| weak.upgrade())
            .collect()
    };
    if live_entries.is_empty() {
        return;
    }
    let snapshot = database.read(|tx| {
        let watermark = tx.watermark();
        let mut statuses = Vec::with_capacity(live_entries.len());
        for entry in &live_entries {
            statuses.push(tx.run_status(&entry.key.run_id)?);
        }
        Ok((watermark, statuses))
    });
    if let Ok((watermark, statuses)) = snapshot {
        for (entry, status) in live_entries.into_iter().zip(statuses) {
            if let Some(status) = status {
                entry.apply_status(watermark, &status);
            }
        }
    }
}

fn status_to_signal_state(status: &str) -> u8 {
    match crate::records::normalize_run_status(status.trim()).as_str() {
        "cancel_requested" => STATE_CANCEL_REQUESTED,
        "canceled" => STATE_CANCELED,
        "pause_requested" | "paused" | "failed" | "completed" | "validation_error" => {
            STATE_STOPPED_OTHER
        }
        _ => STATE_ACTIVE,
    }
}

/// Live in-process handle observing a run's stop/cancel state via atomic loads.
/// Cloning is O(1); dropping the last handle for a run removes its registry entry.
#[derive(Debug, Clone)]
pub struct RunStopSignal {
    entry: Arc<RunStopEntry>,
}

impl RunStopSignal {
    /// Checks whether a *different* database connection (e.g., another process)
    /// committed a write since the last sync, and if so refreshes live signals
    /// for this database. Costs a single `PRAGMA data_version` probe and zero
    /// `runs` queries when no external process wrote.
    pub fn sync_external(&self) {
        if !matches!(
            self.entry.state.load(Ordering::Acquire),
            STATE_CANCEL_REQUESTED | STATE_CANCELED
        ) {
            sync_external_if_needed(&self.entry.db_sync, true);
        }
    }

    fn maybe_sync_external_for_cancel(&self) {
        if !matches!(
            self.entry.state.load(Ordering::Acquire),
            STATE_CANCEL_REQUESTED | STATE_CANCELED
        ) {
            sync_external_if_needed(&self.entry.db_sync, false);
        }
    }

    /// True once the run has entered any stop or terminal status
    /// (`cancel_requested`, `pause_requested`, `canceled`, `paused`, `failed`,
    /// `completed`, or `validation_error`).
    pub fn is_stopped(&self) -> bool {
        if !self.entry.stopped.load(Ordering::Acquire) {
            sync_external_if_needed(&self.entry.db_sync, false);
        }
        self.entry.stopped.load(Ordering::Acquire)
    }

    /// True once the run has entered `cancel_requested` or `canceled`.
    pub fn is_canceled(&self) -> bool {
        self.maybe_sync_external_for_cancel();
        matches!(
            self.entry.state.load(Ordering::Acquire),
            STATE_CANCEL_REQUESTED | STATE_CANCELED
        )
    }

    /// True when the run's status is `cancel_requested`.
    pub fn is_cancel_requested(&self) -> bool {
        self.maybe_sync_external_for_cancel();
        self.entry.state.load(Ordering::Acquire) == STATE_CANCEL_REQUESTED
    }

    pub(crate) fn apply_snapshot(&self, revision: i64, status: Option<&str>) {
        self.entry
            .apply_status(revision, status.unwrap_or_default());
    }
}

/// Registers (or reuses) a live signal entry for `(database.generation(), run_id)`.
/// Callers must register BEFORE reading the initial DB snapshot so no concurrent
/// commit can slip between the snapshot read and registration.
pub(crate) fn register_signal(database: &Arc<StateDatabase>, run_id: &str) -> RunStopSignal {
    let db_sync = register_db_sync(database);
    let key = SignalKey {
        db_generation: db_sync.db_generation.clone(),
        run_id: run_id.to_string(),
    };
    let mut entries = registry()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    if let Some(existing) = entries.get(&key).and_then(Weak::upgrade) {
        return RunStopSignal { entry: existing };
    }
    let entry = Arc::new(RunStopEntry::new(key.clone(), db_sync));
    entries.insert(key, Arc::downgrade(&entry));
    RunStopSignal { entry }
}

/// Notifies any live in-process subscribers of a committed status write.
pub(crate) fn notify_run_status(db_generation: &str, run_id: &str, revision: i64, status: &str) {
    let key = SignalKey {
        db_generation: db_generation.to_string(),
        run_id: run_id.to_string(),
    };
    let entry = {
        let entries = registry()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        entries.get(&key).and_then(Weak::upgrade)
    };
    if let Some(entry) = entry {
        entry.apply_status(revision, status);
    }
}

/// Whether the registry currently holds a live entry for `(db_generation, run_id)`.
pub(crate) fn has_live_signal(db_generation: &str, run_id: &str) -> bool {
    let key = SignalKey {
        db_generation: db_generation.to_string(),
        run_id: run_id.to_string(),
    };
    let entries = registry()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    entries
        .get(&key)
        .is_some_and(|weak| weak.strong_count() > 0)
}
