use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use serde::Serialize;
use time::OffsetDateTime;
use tokio::sync::mpsc::UnboundedSender;

use super::error::{overloaded, CodexAppServerError};
use super::worker::Completion;
use crate::stdio_transport::Blocking;

/// Writes the JSON-RPC trace in order on its own thread. Replies pass
/// through it, so a caller hears back only once every line traced before
/// its reply is written, or of the failure that stopped the trace.
pub(super) struct Trace {
    sink: CodexJsonrpcTraceSink,
    pub(super) work: Blocking,
    pub(super) failure: Arc<Mutex<Option<CodexAppServerError>>>,
    completions: UnboundedSender<Completion>,
}

impl Trace {
    pub(super) fn new(
        path: PathBuf,
        work: Blocking,
        completions: UnboundedSender<Completion>,
    ) -> Self {
        Self {
            sink: CodexJsonrpcTraceSink::new(path),
            work,
            failure: Arc::default(),
            completions,
        }
    }

    /// Queues `line`; a full queue fails the trace, and so the connection.
    pub(super) fn line(
        &self,
        direction: &'static str,
        line: String,
    ) -> Result<(), CodexAppServerError> {
        let (sink, failure, completions) = (
            self.sink.clone(),
            Arc::clone(&self.failure),
            self.completions.clone(),
        );
        self.work
            .run(line.len(), move || {
                if lock(&failure).is_some() {
                    return;
                }
                // Unlocked meanwhile: the worker reads it while storage blocks.
                if let Err(error) = sink.append(direction, &line) {
                    lock(&failure).get_or_insert(error.clone());
                    let _ = completions.send(Completion::TraceFailed(error));
                }
            })
            .map_err(|_| self.overflowed())
    }

    /// Later lines are dropped, not written out of order.
    pub(super) fn overflowed(&self) -> CodexAppServerError {
        let error = overloaded("its trace queue");
        lock(&self.failure).get_or_insert(error.clone());
        error
    }

    pub(super) fn failure(&self) -> Option<CodexAppServerError> {
        lock(&self.failure).clone()
    }
}

pub(super) fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Debug, Clone)]
struct CodexJsonrpcTraceSink {
    path: PathBuf,
}

impl CodexJsonrpcTraceSink {
    fn new(path: PathBuf) -> Self {
        Self { path }
    }

    fn append(&self, direction: &str, line: &str) -> Result<(), CodexAppServerError> {
        spark_storage::append_jsonl_record(
            &self.path,
            &CodexJsonrpcTraceLine {
                timestamp: iso_now(),
                direction,
                line,
            },
        )
        .map_err(|error| {
            CodexAppServerError::runtime(format!("codex app-server trace write failed: {error}"))
        })
    }
}

#[derive(Serialize)]
struct CodexJsonrpcTraceLine<'a> {
    timestamp: String,
    direction: &'a str,
    line: &'a str,
}

fn iso_now() -> String {
    let now = OffsetDateTime::now_utc();
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second()
    )
}
