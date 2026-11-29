//! Process-wide registries of run execution: the runs with a live executor
//! here, and the execution-lock queues runs wait in.

use attractor_core::RunExecutionLock;
use attractor_runtime::{RunStore, RuntimeControls};

const EXECUTION_LOCK_SCOPE_PROJECT: &str = "project";
const EXECUTION_LOCK_CONFLICT_POLICY_QUEUE: &str = "queue";
const EXECUTION_LOCK_STATE_QUEUED: &str = "queued";
const EXECUTION_LOCK_STATE_HOLDING: &str = "holding";
const EXECUTION_LOCK_STATE_RELEASED: &str = "released";
const EXECUTION_LOCK_QUEUE_POLL_INTERVAL: std::time::Duration =
    std::time::Duration::from_millis(200);

/// Tracks run ids with a live executor in this process. Runs execute as
/// threads, so a restart orphans every non-terminal run: its durable state
/// survives but nothing is advancing it. This registry lets cancellation
/// finalize orphans immediately and lets startup recovery skip live runs.
pub(crate) fn live_run_registry() -> &'static std::sync::Mutex<std::collections::HashSet<String>> {
    static REGISTRY: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> =
        std::sync::OnceLock::new();
    REGISTRY.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()))
}

/// Whether this process is executing `run_id` now.
pub fn run_has_live_executor(run_id: &str) -> bool {
    live_run_registry()
        .lock()
        .map(|live| live.contains(run_id))
        .unwrap_or(false)
}

/// RAII registration: present in the registry exactly while the executor
/// runs, including panics.
pub(crate) struct LiveRunGuard(pub(crate) String);

impl LiveRunGuard {
    pub(crate) fn register(run_id: &str) -> Self {
        if let Ok(mut live) = live_run_registry().lock() {
            live.insert(run_id.to_string());
        }
        Self(run_id.to_string())
    }
}

impl Drop for LiveRunGuard {
    fn drop(&mut self) {
        if let Ok(mut live) = live_run_registry().lock() {
            live.remove(&self.0);
        }
    }
}

/// Process-wide execution-lock table. Runs live as threads in this process,
/// so lock lifetime matches run lifetime; each identity holds a FIFO queue
/// of run ids, with the front entry holding the lock.
struct ExecutionLockRegistry {
    queues: std::sync::Mutex<std::collections::HashMap<String, std::collections::VecDeque<String>>>,
    changed: std::sync::Condvar,
}

fn execution_lock_registry() -> &'static ExecutionLockRegistry {
    static REGISTRY: std::sync::OnceLock<ExecutionLockRegistry> = std::sync::OnceLock::new();
    REGISTRY.get_or_init(|| ExecutionLockRegistry {
        queues: std::sync::Mutex::new(std::collections::HashMap::new()),
        changed: std::sync::Condvar::new(),
    })
}

pub(crate) fn resolve_execution_lock(
    spec: &attractor_core::FlowExecutionLock,
    working_directory: &str,
) -> std::result::Result<RunExecutionLock, String> {
    let scope = spec.scope.trim().to_lowercase();
    if scope != EXECUTION_LOCK_SCOPE_PROJECT {
        return Err(format!("Unsupported execution lock scope: {}", spec.scope));
    }
    let key = spec.key.trim().to_string();
    if key.is_empty() {
        return Err("Execution lock key must not be empty.".to_string());
    }
    let conflict_policy = {
        let policy = spec.conflict_policy.trim().to_lowercase();
        if policy.is_empty() {
            EXECUTION_LOCK_CONFLICT_POLICY_QUEUE.to_string()
        } else if policy == EXECUTION_LOCK_CONFLICT_POLICY_QUEUE {
            policy
        } else {
            return Err(format!(
                "Unsupported execution lock conflict policy: {}",
                spec.conflict_policy
            ));
        }
    };
    let scope_path = spark_common::project::repository_scope_path(working_directory);
    let scope_id = spark_common::project::build_project_id(scope_path.to_string_lossy())
        .map_err(|error| format!("Unable to resolve execution lock identity: {error}"))?;
    Ok(RunExecutionLock {
        identity: format!("{scope}:{scope_id}:{key}"),
        scope,
        key,
        conflict_policy,
        state: EXECUTION_LOCK_STATE_QUEUED.to_string(),
        queue_position: None,
    })
}

/// Blocks until `run_id` holds the lock. Returns false when the run was
/// canceled while waiting; the caller must skip execution.
pub(crate) fn acquire_execution_lock(identity: &str, run_id: &str, store: &RunStore) -> bool {
    let registry = execution_lock_registry();
    let mut queues = registry.queues.lock().expect("execution lock registry");
    queues
        .entry(identity.to_string())
        .or_default()
        .push_back(run_id.to_string());
    let mut recorded_position: Option<u64> = None;
    loop {
        let position = queues
            .get(identity)
            .and_then(|queue| queue.iter().position(|entry| entry == run_id))
            .unwrap_or(0) as u64;
        if position == 0 {
            let _ = store.update_run_record(run_id, |record| {
                record.status = "running".to_string();
                if let Some(lock) = record.execution_lock.as_mut() {
                    lock.state = EXECUTION_LOCK_STATE_HOLDING.to_string();
                    lock.queue_position = None;
                }
            });
            return true;
        }
        if recorded_position != Some(position) {
            recorded_position = Some(position);
            let _ = store.update_run_record(run_id, |record| {
                record.status = EXECUTION_LOCK_STATE_QUEUED.to_string();
                if let Some(lock) = record.execution_lock.as_mut() {
                    lock.state = EXECUTION_LOCK_STATE_QUEUED.to_string();
                    lock.queue_position = Some(position);
                }
            });
        }
        let (guard, _) = registry
            .changed
            .wait_timeout(queues, EXECUTION_LOCK_QUEUE_POLL_INTERVAL)
            .expect("execution lock registry");
        queues = guard;
        let canceled = store
            .read_run_meta(run_id)
            .ok()
            .flatten()
            .and_then(|bundle| bundle.record)
            .map(|record| {
                matches!(
                    attractor_runtime::normalize_run_status(&record.status).as_str(),
                    "cancel_requested" | "canceled"
                )
            })
            .unwrap_or(false);
        if canceled {
            if let Some(queue) = queues.get_mut(identity) {
                queue.retain(|entry| entry != run_id);
                if queue.is_empty() {
                    queues.remove(identity);
                }
            }
            registry.changed.notify_all();
            drop(queues);
            let controls = RuntimeControls::new(store.clone());
            let _ = controls.mark_canceled(run_id, "canceled while queued");
            let _ = store.update_run_record(run_id, |record| {
                if let Some(lock) = record.execution_lock.as_mut() {
                    lock.state = EXECUTION_LOCK_STATE_RELEASED.to_string();
                    lock.queue_position = None;
                }
            });
            return false;
        }
    }
}

pub(crate) fn release_execution_lock(identity: &str, run_id: &str, store: &RunStore) {
    let registry = execution_lock_registry();
    {
        let mut queues = registry.queues.lock().expect("execution lock registry");
        if let Some(queue) = queues.get_mut(identity) {
            queue.retain(|entry| entry != run_id);
            if queue.is_empty() {
                queues.remove(identity);
            }
        }
    }
    registry.changed.notify_all();
    let _ = store.update_run_record(run_id, |record| {
        if let Some(lock) = record.execution_lock.as_mut() {
            lock.state = EXECUTION_LOCK_STATE_RELEASED.to_string();
            lock.queue_position = None;
        }
    });
}
