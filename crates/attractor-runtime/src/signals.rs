//! Lightweight in-process run stop/cancel signal registry.
//!
//! Active executors, handlers, and queue waiters subscribe to a [`RunStopSignal`]
//! once and read an in-memory atomic flag on every poll tick instead of opening
//! SQLite. [`RunStore`] automatically updates live entries whenever a committed
//! run write changes `status`. Entries drop out of the registry automatically
//! when the last [`RunStopSignal`] for a run is dropped.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

const STATE_ACTIVE: u8 = 0;
const STATE_CANCEL_REQUESTED: u8 = 1;
const STATE_CANCELED: u8 = 2;
const STATE_STOPPED_OTHER: u8 = 3;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct SignalKey {
    db_generation: String,
    run_id: String,
}

#[derive(Debug)]
struct RunStopEntry {
    key: SignalKey,
    /// Last database revision applied to this entry, serializing concurrent
    /// write notifications and initial subscribe snapshots so an older read
    /// or delayed write notification never overwrites a newer commit.
    last_revision: Mutex<i64>,
    state: AtomicU8,
    stopped: AtomicBool,
}

impl RunStopEntry {
    fn new(key: SignalKey) -> Self {
        Self {
            key,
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
        if revision <= *last {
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

fn registry() -> &'static Registry {
    static REGISTRY: OnceLock<Registry> = OnceLock::new();
    REGISTRY.get_or_init(Mutex::default)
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
    /// True once the run has entered any stop or terminal status
    /// (`cancel_requested`, `pause_requested`, `canceled`, `paused`, `failed`,
    /// `completed`, or `validation_error`).
    pub fn is_stopped(&self) -> bool {
        self.entry.stopped.load(Ordering::Acquire)
    }

    /// True once the run has entered `cancel_requested` or `canceled`.
    pub fn is_canceled(&self) -> bool {
        matches!(
            self.entry.state.load(Ordering::Acquire),
            STATE_CANCEL_REQUESTED | STATE_CANCELED
        )
    }

    /// True when the run's status is `cancel_requested`.
    pub fn is_cancel_requested(&self) -> bool {
        self.entry.state.load(Ordering::Acquire) == STATE_CANCEL_REQUESTED
    }

    pub(crate) fn apply_snapshot(&self, revision: i64, status: Option<&str>) {
        self.entry
            .apply_status(revision, status.unwrap_or_default());
    }
}

/// Registers (or reuses) a live signal entry for `(db_generation, run_id)`.
/// Callers must register BEFORE reading the initial DB snapshot so no concurrent
/// commit can slip between the snapshot read and registration.
pub(crate) fn register_signal(db_generation: &str, run_id: &str) -> RunStopSignal {
    let key = SignalKey {
        db_generation: db_generation.to_string(),
        run_id: run_id.to_string(),
    };
    let mut entries = registry()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    if let Some(existing) = entries.get(&key).and_then(Weak::upgrade) {
        return RunStopSignal { entry: existing };
    }
    let entry = Arc::new(RunStopEntry::new(key.clone()));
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
