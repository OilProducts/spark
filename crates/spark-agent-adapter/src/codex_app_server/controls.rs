use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock, Weak};

use tokio::sync::Notify;

use crate::stdio_transport::{Budget, Held, Stop, LIMITS};

/// A queued turn/steer message, holding its share of the steer queue.
pub(super) struct SteerMessage {
    pub(super) id: String,
    pub(super) text: String,
    pub(super) timeout: std::time::Duration,
    pub(super) accepted: mpsc::Sender<bool>,
    pub(super) _held: Held,
}

/// A turn's controls, shared with `CodexAppServerBackend`'s live calls.
pub(super) struct TurnStop {
    pub(super) interrupt: AtomicBool,
    pub(super) terminate: AtomicBool,
    /// Messages for turn/steer. `None` once the turn has ended.
    pub(super) messages: Mutex<Option<VecDeque<SteerMessage>>>,
    pub(super) steer_budget: Budget,
    /// Makes the worker recheck these controls; carries no state.
    pub(super) wake: Arc<Notify>,
    /// Kills the app-server directly, past its worker and queues.
    connection: Mutex<Option<Stop>>,
}

impl TurnStop {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            interrupt: AtomicBool::new(false),
            terminate: AtomicBool::new(false),
            messages: Mutex::new(Some(VecDeque::new())),
            steer_budget: Budget::new(&LIMITS),
            wake: Arc::new(Notify::new()),
            connection: Mutex::new(None),
        })
    }

    pub(super) fn attach(&self, stop: Stop) {
        let mut connection = self.connection.lock().unwrap();
        if self.terminate.load(Ordering::SeqCst) {
            stop.stop();
        }
        *connection = Some(stop);
    }

    pub(super) fn terminate(&self) {
        let connection = self.connection.lock().unwrap();
        self.terminate.store(true, Ordering::SeqCst);
        if let Some(stop) = connection.as_ref() {
            stop.stop();
        }
        drop(connection);
        self.wake.notify_one();
    }

    /// Takes no more messages; one the turn never took was not delivered.
    pub(super) fn close(&self) {
        let untaken = self
            .messages
            .lock()
            .ok()
            .and_then(|mut messages| messages.take());
        for message in untaken.unwrap_or_default() {
            let _ = message.accepted.send(false);
        }
    }
}

pub(super) type InterruptRegistry = Mutex<BTreeMap<(String, String), Weak<TurnStop>>>;
pub(super) fn interrupt_registry() -> &'static InterruptRegistry {
    static REGISTRY: OnceLock<InterruptRegistry> = OnceLock::new();
    REGISTRY.get_or_init(Mutex::default)
}
