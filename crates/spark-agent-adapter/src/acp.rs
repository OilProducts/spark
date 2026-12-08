//! Stable ACP v1 client for registered harnesses (`acp:<id>`), driven by the
//! pinned SDK over the shared stdio transport.
//!
//! Chat conversations keep their ACP session process warm across turns until
//! idle timeout, config/instruction change, or explicit close so harness-owned
//! background work survives turn boundaries. When `end_turn` arrives while a
//! non-daemon tool call is still `in_progress`, the turn stays open until the
//! background tool and its post-wakeup response settle. Flow nodes run
//! one-shot processes after draining any open background tool calls.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError, Weak};
use std::time::Duration;

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::util::MatchDispatch;
use agent_client_protocol::v1::schema::{
    AuthCapabilities, AuthMethod, AuthenticateRequest, CancelNotification, ClientCapabilities,
    ContentBlock, ContentChunk, ElicitationCapabilities, ElicitationFormCapabilities,
    Implementation, InitializeRequest, LoadSessionRequest, NewSessionRequest, PermissionOptionKind,
    PlanEntry, PromptRequest, PromptResponse, RequestPermissionOutcome, RequestPermissionRequest,
    RequestPermissionResponse, ResumeSessionRequest, SelectedPermissionOutcome, SessionConfigKind,
    SessionConfigOption, SessionConfigOptionCategory, SessionConfigOptionValue,
    SessionConfigSelectOptions, SessionNotification, SessionUpdate, SetSessionConfigOptionRequest,
    StopReason, SystemPrompt,
};
use agent_client_protocol::v1::{ActiveSession, ConnectionTo, SessionMessage, SessionSetup};
use agent_client_protocol::{Agent, Client, Dispatch, ErrorCode, Lines, Raw, Responder};
use futures_util::future::BoxFuture;
use futures_util::stream::FuturesUnordered;
use futures_util::{FutureExt as _, StreamExt as _};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use spark_common::agent_settings::{
    is_acp_harness_default_model, AcpHarness, AcpPermissionPolicy, EnvironmentInheritancePolicy,
    HarnessIdentity, ACP_HARNESS_DEFAULT_MODEL,
};
use spark_common::events::{
    TurnStreamChannel, TurnStreamEvent, TurnStreamEventKind, TurnStreamSource,
};
use spark_common::forms::FormReply;
use tokio::sync::mpsc::{
    error::TrySendError, Receiver, Sender, UnboundedReceiver, UnboundedSender,
};
use tokio::time::Instant;

use crate::acp_antigravity;
use crate::agent::HistoryTurn;
use crate::agent::{
    AgentRawLogLine, AgentTurnEventSink, AgentTurnOutput, AgentTurnRequest,
    AGENT_INSTRUCTIONS_METADATA_KEY,
};
use crate::file_changes::{self, prefixed, FileChange};
use crate::stdio_transport::{self, sleep_until, Endpoints, Incoming, Outgoing, Stop, LIMITS};

pub const ACP_BACKEND: &str = "acp";
/// The session a turn continues, and the one it leaves for the next turn.
pub const ACP_SESSION_METADATA_KEY: &str = "spark.runtime.acp.session";
/// Emitted once a session is set up; its details are the session record.
pub const ACP_SESSION_ESTABLISHED: &str = "session_established";
/// How long a cancelled prompt may take to settle before its process is stopped.
const CANCEL_GRACE: Duration = Duration::from_secs(5);
/// How long a deferred end-of-turn waits for the harness to start its
/// post-tool wakeup once the last background tool call completes.
const POST_TOOL_WAKEUP_WAIT: Duration = Duration::from_secs(30);
/// How long a post-tool wakeup may go quiet after streaming an assistant
/// message before settling when no `usage_update` ends the step.
const POST_WAKEUP_STREAM_IDLE: Duration = Duration::from_secs(15);
/// How long a post-tool wakeup or continuation may go quiet while still
/// mid-step with no open assistant message (e.g. after thoughts or completed
/// tools while the model generates tool-call arguments).
// ponytail: ACP has no explicit end-of-wakeup signal; bound stuck harnesses
// without cutting off long tool-call generation after a thought summary.
const POST_WAKEUP_IN_PROGRESS_IDLE: Duration = Duration::from_secs(180);
/// Brief settle window after a post-tool `usage_update` once an assistant
/// message is open, so an immediately following tool call can still arrive
/// before the turn closes.
const POST_WAKEUP_USAGE_SETTLE: Duration = Duration::from_secs(2);
/// How long an idle pooled chat ACP process lives before being reaped.
const SESSION_IDLE_TIMEOUT: Duration = Duration::from_secs(30 * 60);
// The bounds below are short under unit tests, which exercise them.
/// How long `initialize` and session setup may go unanswered before a hung
/// harness fails the turn.
const STARTUP_TIMEOUT: Duration = match cfg!(test) {
    true => Duration::from_secs(3),
    false => Duration::from_secs(30),
};
/// How long a turn held open for background tools after `end_turn` may hear
/// nothing from the harness before it settles, so a dropped wake cannot hold
/// it forever.
const BACKGROUND_SILENCE_LIMIT: Duration = match cfg!(test) {
    true => Duration::from_secs(2),
    false => Duration::from_secs(30 * 60),
};
/// How long an open prompt may hear nothing from the harness, while no
/// question waits on the user, before the turn fails.
const PROMPT_SILENCE_LIMIT: Duration = match cfg!(test) {
    true => Duration::from_secs(2),
    false => Duration::from_secs(15 * 60),
};
/// How long an idle worker buffers unsolicited continuation updates waiting
/// for the workspace continuation handler to attach before draining them.
const CONTINUATION_ATTACH_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a form answer waits for the turn to take it.
const FORM_DELIVERY: Duration = Duration::from_secs(5);
/// Bound on retained diagnostics (unknown updates, policy refusals).
const MAX_LOG_LINES: usize = 200;
const MAX_LOG_LINE_BYTES: usize = 2_000;
/// Maximum bytes of prior conversation turns replayed into a fresh ACP prompt.
/// Kept well below harness single-prompt caps so history replay never causes
/// the new user message at the end of the prompt to be tail-truncated.
const MAX_FRESH_CONTEXT_BYTES: usize = 24 * 1024;
/// Target total bytes for the first prompt of a fresh ACP session
/// (instructions + replayed history + current user prompt).
const TARGET_FRESH_PROMPT_BYTES: usize = 36 * 1024;

/// Everything a later turn needs to resume a session, and to tell whether
/// it still may: the same harness, work area, configuration and instructions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpSessionRecord {
    pub harness: String,
    pub session_id: String,
    pub cwd: String,
    pub configuration_generation: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions_sha256: Option<String>,
}

impl AcpSessionRecord {
    pub fn from_metadata(metadata: &BTreeMap<String, Value>) -> Option<Self> {
        serde_json::from_value(metadata.get(ACP_SESSION_METADATA_KEY)?.clone()).ok()
    }

    pub fn to_metadata(&self) -> BTreeMap<String, Value> {
        BTreeMap::from([(ACP_SESSION_METADATA_KEY.to_string(), json!(self))])
    }

    /// Whether this saved session may continue as `current`: every field
    /// matches exactly, except that the saved work area may carry a Windows
    /// `\\?\` prefix. When `allow_instruction_update` is true (instructions
    /// delivered in the prompt, or in Antigravity's `_meta` system-prompt
    /// append on resume and load), a changed `instructions_sha256` still
    /// resumes and sends the updated instructions on that turn.
    fn continues_as(&self, current: &Self, allow_instruction_update: bool) -> bool {
        let cwd = spark_common::paths::strip_verbatim_prefix(PathBuf::from(&self.cwd));
        let mut expected = Self {
            session_id: current.session_id.clone(),
            cwd: cwd.to_string_lossy().into_owned(),
            ..self.clone()
        };
        if allow_instruction_update {
            expected.instructions_sha256 = current.instructions_sha256.clone();
        }
        expected == *current
    }
}

/// A turn that failed. Once its primary prompt was sent, the harness may
/// have done the work, so it must never be resent automatically.
#[derive(Debug, Default)]
pub struct AcpFailure {
    pub message: String,
    pub prompted: bool,
    /// Every event the sink was given before the failure.
    pub events: Vec<TurnStreamEvent>,
}

/// A settled primary prompt.
pub struct AcpTurn {
    pub output: AgentTurnOutput,
    pub stop_reason: StopReason,
    /// The session the next turn may resume: none when the turn stopped
    /// before setup, or when a cancelled prompt had to be stopped.
    pub record: Option<AcpSessionRecord>,
}

// ---- live turns ----------------------------------------------------------

type Key = (String, String);

/// A running turn as other threads reach it.
struct Live {
    /// Holds one pending interrupt; more add nothing.
    interrupts: Sender<()>,
    stop: Mutex<Option<Stop>>,
    terminated: AtomicBool,
    do_not_pool: AtomicBool,
    closed: AtomicBool,
    /// Replies for the turn's pending forms.
    replies: UnboundedSender<FormAnswer>,
    /// User messages delivered into the running turn.
    messages: UnboundedSender<LiveMessage>,
    /// True only while the turn can dispatch a new `session/prompt` now:
    /// parked between prompts (`WaitingForTools` / `AwaitingWakeup`), or, for
    /// a harness that steers mid-turn, while its prompt is open.
    accepting_messages: Arc<AtomicBool>,
}

/// Everything a parked chat ACP process is valid for.
#[derive(Clone, PartialEq, Eq)]
struct SessionIdentity {
    record: AcpSessionRecord,
    policy: AcpPermissionPolicy,
    in_prompt: bool,
}

impl SessionIdentity {
    /// Changed instructions keep a warm session only when they travel in the
    /// prompt. Any other delivery, including Antigravity's `_meta` append,
    /// takes effect at session setup, so the warm process is dropped and the
    /// cold `session/resume` or `session/load` carries the new instructions.
    fn matches(&self, plan: &Plan) -> bool {
        let Some(saved) = &plan.saved else {
            return false;
        };
        let instructions_ok = self.record.instructions_sha256 == plan.instructions_sha256
            || (self.in_prompt && !plan.channel_rendered && plan.instructions.is_some());
        self.policy == plan.policy
            && self.record.harness == plan.harness_id
            && self.record.session_id == saved.session_id
            && self.record.cwd == plan.cwd.to_string_lossy()
            && self.record.configuration_generation == plan.generation
            && instructions_ok
    }
}

/// A live ACP worker process and its channel for subsequent turns.
struct LiveWorker {
    /// Dropped BEFORE `connection` so `more_turns.recv()` closes and lets the
    /// worker thread exit before `Connection::drop` joins it.
    turns: UnboundedSender<TurnWork>,
    connection: stdio_transport::Connection,
    _instruction_file: Option<tempfile::NamedTempFile>,
    alive: Arc<AtomicBool>,
    /// Signaled once the calling thread has released `registry()` and parked
    /// this worker into `pool()`, so idle continuation wakeups never race
    /// ahead of parking.
    parked: Arc<tokio::sync::Notify>,
    /// True while the idle worker has buffered unsolicited post-`end_turn`
    /// activity waiting for a continuation turn to attach.
    pending_continuation: Arc<AtomicBool>,
}

impl LiveWorker {
    fn alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst) && !self.turns.is_closed()
    }
}

/// Callback invoked when a parked chat ACP session starts emitting unsolicited
/// agent activity after `end_turn`. Returns `true` if it claimed the
/// conversation and scheduled `run_continuation`.
pub type ContinuationHandler = Arc<dyn Fn(&str, &str) -> bool + Send + Sync + 'static>;

fn continuation_handlers() -> &'static Mutex<Vec<ContinuationHandler>> {
    static HANDLERS: OnceLock<Mutex<Vec<ContinuationHandler>>> = OnceLock::new();
    HANDLERS.get_or_init(Mutex::default)
}

/// Registers a handler that claims and runs unsolicited ACP continuations for
/// its owned conversations.
pub fn register_continuation_handler(handler: ContinuationHandler) {
    continuation_handlers()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .push(handler);
}

fn notify_continuation(project_path: &str, conversation_id: &str) -> bool {
    let handlers = continuation_handlers()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    handlers
        .into_iter()
        .any(|handler| handler(project_path, conversation_id))
}

/// A warm ACP session parked between chat turns.
struct PooledSession {
    worker: LiveWorker,
    identity: SessionIdentity,
}

fn pool() -> &'static Mutex<HashMap<Key, PooledSession>> {
    static POOL: OnceLock<Mutex<HashMap<Key, PooledSession>>> = OnceLock::new();
    POOL.get_or_init(Mutex::default)
}

/// The harness ID of a live parked ACP session for `(project_path, conversation_id)`.
pub fn pooled_harness(project_path: &str, conversation_id: &str) -> Option<String> {
    let key = (project_path.to_string(), conversation_id.to_string());
    let entries = pool().lock().unwrap_or_else(|error| error.into_inner());
    entries
        .get(&key)
        .filter(|session| session.worker.alive())
        .map(|session| session.identity.record.harness.clone())
}

/// Whether a parked ACP session for `(project_path, conversation_id)` has
/// buffered unsolicited post-`end_turn` activity waiting for a continuation.
pub fn has_pending_continuation(project_path: &str, conversation_id: &str) -> bool {
    let key = (project_path.to_string(), conversation_id.to_string());
    let entries = pool().lock().unwrap_or_else(|error| error.into_inner());
    entries.get(&key).is_some_and(|session| {
        session.worker.alive() && session.worker.pending_continuation.load(Ordering::SeqCst)
    })
}

/// Takes a matching warm session out of the pool for `key`, sweeping dead
/// entries and dropping any mismatched session outside the pool lock.
fn take_pooled_session(key: &Key, plan: &Plan) -> Option<LiveWorker> {
    let mut dead = Vec::new();
    let candidate = {
        let mut entries = pool().lock().unwrap_or_else(|error| error.into_inner());
        let dead_keys = entries
            .iter()
            .filter(|(entry_key, session)| *entry_key != key && !session.worker.alive())
            .map(|(entry_key, _)| entry_key.clone())
            .collect::<Vec<_>>();
        for dead_key in dead_keys {
            if let Some(session) = entries.remove(&dead_key) {
                dead.push(session);
            }
        }
        entries.remove(key)
    };
    drop(dead);
    match candidate {
        Some(pooled) if pooled.worker.alive() && pooled.identity.matches(plan) => {
            Some(pooled.worker)
        }
        Some(other) => {
            drop(other);
            None
        }
        None => None,
    }
}

/// Takes any live parked session for `key` to attach a post-`end_turn`
/// continuation.
fn take_pooled_for_continuation(key: &Key) -> Option<PooledSession> {
    let candidate = {
        let mut entries = pool().lock().unwrap_or_else(|error| error.into_inner());
        entries.remove(key)
    };
    match candidate {
        Some(pooled) if pooled.worker.alive() => Some(pooled),
        Some(other) => {
            drop(other);
            None
        }
        None => None,
    }
}

/// Parks a healthy session in the pool and wakes its worker to watch for
/// idle updates; any displaced session is dropped outside the pool lock.
fn park_pooled_session(key: Key, worker: LiveWorker, identity: SessionIdentity) {
    if !worker.alive() {
        drop(worker);
        return;
    }
    let parked = Arc::clone(&worker.parked);
    let displaced = {
        let mut entries = pool().lock().unwrap_or_else(|error| error.into_inner());
        entries.insert(key, PooledSession { worker, identity })
    };
    drop(displaced);
    parked.notify_one();
}

/// Closes any parked ACP session for `(project_path, conversation_id)`, and
/// prevents a currently running turn from being parked when it finishes.
pub fn close_session(project_path: &str, conversation_id: &str) -> bool {
    let marked = if let Some(live) = find(project_path, conversation_id) {
        live.do_not_pool.store(true, Ordering::SeqCst);
        true
    } else {
        false
    };
    let key = (project_path.to_string(), conversation_id.to_string());
    let removed = {
        let mut entries = pool().lock().unwrap_or_else(|error| error.into_inner());
        entries.remove(&key)
    };
    let had_pooled = removed.is_some();
    drop(removed);
    marked || had_pooled
}

/// A reply for one of a turn's pending forms, by its Spark request ID, and
/// where to say whether the harness got it.
struct FormAnswer {
    request_id: String,
    reply: FormReply,
    delivered: std::sync::mpsc::Sender<bool>,
}

/// A user message to dispatch as a new `session/prompt` into the running turn.
struct LiveMessage {
    message_id: String,
    message: String,
    delivered: std::sync::mpsc::Sender<bool>,
}

fn registry() -> &'static Mutex<HashMap<Key, Weak<Live>>> {
    static REGISTRY: OnceLock<Mutex<HashMap<Key, Weak<Live>>>> = OnceLock::new();
    REGISTRY.get_or_init(Mutex::default)
}

fn find(project_path: &str, conversation_id: &str) -> Option<Arc<Live>> {
    registry()
        .lock()
        .unwrap()
        .get(&(project_path.to_string(), conversation_id.to_string()))
        .and_then(Weak::upgrade)
        .filter(|live| !live.closed.load(Ordering::SeqCst))
}

/// Removes the turn from the registry on every exit path.
struct Registered(Key, Arc<Live>);

impl Drop for Registered {
    fn drop(&mut self) {
        self.1.closed.store(true, Ordering::SeqCst);
        let mut entries = registry().lock().unwrap();
        if entries
            .get(&self.0)
            .is_some_and(|entry| entry.as_ptr() == Arc::as_ptr(&self.1))
        {
            entries.remove(&self.0);
        }
    }
}

/// Sends `session/cancel` once the prompt is out, or skips the prompt.
pub fn interrupt(project_path: &str, conversation_id: &str) -> bool {
    find(project_path, conversation_id)
        .is_some_and(|live| !matches!(live.interrupts.try_send(()), Err(TrySendError::Closed(_))))
}

/// Sends `reply` to the harness waiting on the running turn's form
/// `request_id`. False when no such form is pending: it was answered, or its
/// prompt, connection or turn has ended, and a stored request never revives it.
pub fn answer(
    project_path: &str,
    conversation_id: &str,
    request_id: &str,
    reply: FormReply,
) -> bool {
    let Some(live) = find(project_path, conversation_id) else {
        return false;
    };
    let (delivered, received) = std::sync::mpsc::channel();
    let answer = FormAnswer {
        request_id: request_id.to_string(),
        reply,
        delivered,
    };
    live.replies.send(answer).is_ok() && received.recv_timeout(FORM_DELIVERY).unwrap_or(false)
}

/// Sends `message` into a running ACP turn when it is waiting between prompts
/// (a post-`end_turn` background tool wait), or while its prompt is open on a
/// harness that steers mid-turn (Antigravity 1.5.0 or later), returning
/// `true` once `session/prompt` was dispatched. Returns `false` otherwise, or
/// when no turn is active, leaving the caller to queue it.
pub fn send_message(
    project_path: &str,
    conversation_id: &str,
    message_id: &str,
    message: &str,
) -> bool {
    let Some(live) = find(project_path, conversation_id) else {
        return false;
    };
    if !live.accepting_messages.load(Ordering::SeqCst) {
        return false;
    }
    let (delivered, received) = std::sync::mpsc::channel();
    let pending = LiveMessage {
        message_id: message_id.to_string(),
        message: message.to_string(),
        delivered,
    };
    live.messages.send(pending).is_ok() && received.recv_timeout(FORM_DELIVERY).unwrap_or(false)
}

/// Stops the turn's process group directly, and closes any parked session.
pub fn terminate(project_path: &str, conversation_id: &str) -> bool {
    let mut stopped = false;
    if let Some(live) = find(project_path, conversation_id) {
        live.terminated.store(true, Ordering::SeqCst);
        live.do_not_pool.store(true, Ordering::SeqCst);
        if let Some(stop) = live.stop.lock().unwrap().as_ref() {
            stop.stop();
        }
        stopped = true;
    }
    let key = (project_path.to_string(), conversation_id.to_string());
    let removed = {
        let mut entries = pool().lock().unwrap_or_else(|error| error.into_inner());
        entries.remove(&key)
    };
    let had_pooled = removed.is_some();
    drop(removed);
    stopped || had_pooled
}

// ---- the turn ------------------------------------------------------------

/// What the worker hands the calling thread, in order.
enum Message {
    Event(TurnStreamEvent),
    /// The primary prompt is about to be sent.
    Prompted,
    Done(Result<Finished, String>),
    /// A pooled worker exited before starting this turn, returning it intact.
    Rejected(TurnWork),
}

/// Everything one prompted turn hands to a new or pooled session worker.
struct PromptWork {
    plan: Plan,
    out: Out,
    interrupts: Receiver<()>,
    answered: UnboundedReceiver<FormAnswer>,
    live_messages: UnboundedReceiver<LiveMessage>,
    accepting_messages: Arc<AtomicBool>,
}

/// Everything an unsolicited post-`end_turn` continuation hands to a parked
/// session worker.
struct ContinuationWork {
    out: Out,
    interrupts: Receiver<()>,
    answered: UnboundedReceiver<FormAnswer>,
    live_messages: UnboundedReceiver<LiveMessage>,
    accepting_messages: Arc<AtomicBool>,
}

enum TurnWork {
    Prompt(PromptWork),
    Continuation(ContinuationWork),
}

impl TurnWork {
    fn out_sender(&self) -> std::sync::mpsc::Sender<Message> {
        match self {
            Self::Prompt(work) => work.out.messages.clone(),
            Self::Continuation(work) => work.out.messages.clone(),
        }
    }
}

struct Finished {
    stop_reason: StopReason,
    final_text: Option<String>,
    usage: Option<Value>,
    /// None when the turn was interrupted before its session was set up.
    record: Option<AcpSessionRecord>,
    in_prompt: bool,
    reset: Option<String>,
    forced: bool,
    logs: Vec<AgentRawLogLine>,
}

/// What the worker needs, fixed before launch.
struct Plan {
    harness_id: String,
    /// The registration's display name, shown with the forms it asks.
    harness_label: String,
    harness: AcpHarness,
    inheritance: EnvironmentInheritancePolicy,
    /// Whether the turn allows interactive form elicitations.
    allow_questions: bool,
    policy: AcpPermissionPolicy,
    cwd: PathBuf,
    generation: String,
    instructions: Option<String>,
    instructions_sha256: Option<String>,
    /// The registration's channel carries the instructions; never `systemPrompt`.
    channel_rendered: bool,
    /// Required config selections: the model, the effort, then the channel's.
    selections: Vec<(Selector, String)>,
    /// True when the request explicitly carried the opaque harness-default
    /// marker (valid only when the harness offers no model choice).
    harness_default_model: bool,
    saved: Option<AcpSessionRecord>,
    prompt: String,
    /// Earlier context for a session that starts fresh.
    fresh_context: Option<String>,
    /// Byte budget for lazily built `fresh_context` on in-call resume fallback.
    history_budget: usize,
    /// Deferred history loader called only when a saved session cannot resume.
    history_loader: Option<crate::agent::LazyHistoryLoader>,
}

impl Plan {
    /// Records `options`, a full set the harness acknowledged, for choosers.
    /// An empty set is a response that omitted them, so it changes nothing.
    fn acknowledge(&self, options: &[SessionConfigOption]) {
        if options.is_empty() {
            return;
        }
        let options = options
            .iter()
            .filter_map(|option| serde_json::to_value(option).ok())
            .collect();
        ACKNOWLEDGED
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(
                (
                    self.cwd.clone(),
                    self.harness_id.clone(),
                    self.generation.clone(),
                ),
                options,
            );
    }
}

#[derive(Clone, Debug)]
enum Selector {
    Category(SessionConfigOptionCategory, &'static str),
    /// A config ID, and who asked for it.
    Id(String, &'static str),
}

/// Runs one primary prompt with `harness_id`'s registration, as captured in
/// the request's execution settings. Forms wait in-process for [`answer`].
pub fn run_turn(
    request: &AgentTurnRequest,
    harness_id: &str,
    sink: Option<&AgentTurnEventSink>,
) -> Result<AcpTurn, AcpFailure> {
    run_turn_with_history_loader(request, harness_id, sink, None)
}

/// Like [`run_turn`], with an optional lazy history loader invoked only when
/// a saved ACP session cannot continue and this call falls back to
/// `session/new`.
pub fn run_turn_with_history_loader(
    request: &AgentTurnRequest,
    harness_id: &str,
    sink: Option<&AgentTurnEventSink>,
    history_loader: Option<crate::agent::LazyHistoryLoader>,
) -> Result<AcpTurn, AcpFailure> {
    let mut seen = AcpFailure::default();
    let result = turn(request, harness_id, sink, history_loader, &mut seen);
    result.map_err(|message| AcpFailure { message, ..seen })
}

/// Attaches to a parked chat ACP session that emitted unsolicited post-`end_turn`
/// activity, streaming its updates through `sink` until the wakeup settles.
/// Returns `Ok(None)` if no parked session is available.
pub fn run_continuation(
    project_path: &str,
    conversation_id: &str,
    sink: Option<&AgentTurnEventSink>,
) -> Result<Option<AcpTurn>, AcpFailure> {
    let mut seen = AcpFailure::default();
    let result = continuation(project_path, conversation_id, sink, &mut seen);
    result.map_err(|message| AcpFailure { message, ..seen })
}

fn continuation(
    project_path: &str,
    conversation_id: &str,
    sink: Option<&AgentTurnEventSink>,
    seen: &mut AcpFailure,
) -> Result<Option<AcpTurn>, String> {
    let key = (project_path.to_string(), conversation_id.to_string());
    let (interrupts, interrupted) = tokio::sync::mpsc::channel(1);
    let (replies, answered) = tokio::sync::mpsc::unbounded_channel();
    let (messages_tx, live_messages) = tokio::sync::mpsc::unbounded_channel();
    let accepting_messages = Arc::new(AtomicBool::new(false));
    let live = Arc::new(Live {
        interrupts,
        stop: Mutex::new(None),
        terminated: AtomicBool::new(false),
        do_not_pool: AtomicBool::new(false),
        closed: AtomicBool::new(false),
        replies,
        messages: messages_tx,
        accepting_messages: Arc::clone(&accepting_messages),
    });
    let registered = {
        let mut entries = registry().lock().unwrap();
        if entries
            .get(&key)
            .and_then(Weak::upgrade)
            .is_some_and(|other| !other.closed.load(Ordering::SeqCst))
        {
            return Ok(None);
        }
        entries.insert(key.clone(), Arc::downgrade(&live));
        Registered(key.clone(), Arc::clone(&live))
    };

    let Some(pooled) = take_pooled_for_continuation(&key) else {
        return Ok(None);
    };
    let harness_id = pooled.identity.record.harness.clone();
    let identity = pooled.identity;
    let worker = pooled.worker;
    attach_stop(&live, &worker.connection);

    let (messages, delivered) = std::sync::mpsc::channel();
    let work = TurnWork::Continuation(ContinuationWork {
        out: Out { messages },
        interrupts: interrupted,
        answered,
        live_messages,
        accepting_messages,
    });
    if worker.turns.send(work).is_err() {
        drop(worker);
        return Ok(None);
    }

    let app_turn_id = uuid::Uuid::new_v4().to_string();
    let mut done: Option<Result<Finished, String>> = None;
    for message in delivered {
        match message {
            Message::Event(mut event) => {
                event.source.app_turn_id = Some(app_turn_id.clone());
                if let Some(sink) = sink {
                    sink(event.clone());
                }
                seen.events.push(event);
            }
            Message::Prompted => seen.prompted = true,
            Message::Done(result) => {
                done = Some(result);
                break;
            }
            Message::Rejected(_) => {
                drop(worker);
                return Ok(None);
            }
        }
    }

    let finished = match done {
        Some(Ok(finished)) => finished,
        failed => {
            let stderr = worker.connection.stderr();
            let lines = stderr.lines().collect::<Vec<_>>();
            let tail = lines[lines.len().saturating_sub(10)..].join("\n");
            drop(worker);
            let message = match failed {
                Some(Err(message)) => message,
                _ => "the ACP connection worker stopped".to_string(),
            };
            let message = if tail.is_empty() {
                format!("ACP harness {harness_id}: {message}")
            } else {
                format!("ACP harness {harness_id}: {message}; stderr tail:\n{tail}")
            };
            return Err(message);
        }
    };
    let record = finished.record.filter(|_| !finished.forced);
    let should_park = !finished.forced
        && !live.terminated.load(Ordering::SeqCst)
        && !live.do_not_pool.load(Ordering::SeqCst)
        && record.is_some();
    drop(registered);
    if should_park {
        park_pooled_session(
            key,
            worker,
            SessionIdentity {
                record: record.clone().unwrap(),
                policy: identity.policy,
                in_prompt: identity.in_prompt,
            },
        );
    } else {
        drop(worker);
    }
    let reset = match finished.forced {
        true => Some(format!(
            "ACP harness {harness_id} did not settle the cancelled prompt within {}s, so it was stopped; the next turn starts a fresh session",
            CANCEL_GRACE.as_secs()
        )),
        false => finished.reset,
    };
    let thread_resume_failure = reset.map(|message| crate::agent::AgentThreadResumeFailure {
        message,
        error_code: Some("thread_resume_failure".into()),
        details: Some(json!({"harness": harness_id})),
    });
    Ok(Some(AcpTurn {
        output: AgentTurnOutput {
            events: std::mem::take(&mut seen.events),
            app_thread_id: record.as_ref().map(|record| record.session_id.clone()),
            app_turn_id: Some(app_turn_id),
            final_assistant_text: finished.final_text,
            token_usage: finished.usage.clone(),
            token_usage_breakdown: finished.usage,
            raw_log_lines: finished.logs,
            thread_resume_failure,
        },
        stop_reason: finished.stop_reason,
        record,
    }))
}

/// `harness_id`'s current registration in the settings the work was captured
/// from, if they can be read.
// ponytail: a worker that cannot read the captured settings path, such as one
// in a container, cannot restore harness environments; pass them in if needed.
fn live_harness(request: &AgentTurnRequest, harness_id: &str) -> Option<AcpHarness> {
    let path = std::path::Path::new(
        request.metadata.get("spark.execution.settings")?["configuration"]["config_dir"]
            .as_str()?,
    )
    .join("spark.toml");
    let document = spark_storage::settings::read_settings_document(&path).ok()?;
    let (agents, _) = spark_storage::settings::agents_section(&path, &document).ok()?;
    agents.acp_harnesses.get(harness_id).cloned()
}

/// Whether a harness registered with `program` and no `env` of its own finds
/// it under `inheritance`, as its setup and launches do. A relative path is
/// taken as found, since where it resolves depends on the launch's project.
pub fn program_found(program: &str, inheritance: EnvironmentInheritancePolicy) -> bool {
    let candidate = Path::new(program);
    if !candidate.is_absolute() && candidate.components().count() > 1 {
        return true;
    }
    let harness = AcpHarness {
        name: String::new(),
        executable: program.to_string(),
        args: Vec::new(),
        env: BTreeMap::new(),
        permission_policy: Default::default(),
        system_instructions: None,
    };
    found(&harness_command(
        &harness,
        inheritance,
        None,
        spark_path(&harness, inheritance, &[]),
    ))
}

/// The `PATH` binding that puts Spark's own tool directories, `spark` among
/// them, ahead of the `PATH` `harness` otherwise gives its child under
/// `inheritance` with `channel_env`, its instruction channel's rendered
/// variables, as every backend's agents get them. Its setup and launches all
/// bind it, so they find the same program.
fn spark_path(
    harness: &AcpHarness,
    inheritance: EnvironmentInheritancePolicy,
    channel_env: &[(String, String)],
) -> Option<(String, OsString)> {
    let inherited = crate::process_env::inherited_environment(inheritance);
    let path = inherited
        .iter()
        .chain(&harness.env)
        .chain(channel_env.iter().map(|(key, value)| (key, value)))
        .filter(|(key, _)| crate::process_env::is_path_key(key))
        .last()
        .map(|(_, value)| value.as_str());
    crate::process_env::spark_agent_environment(path)
        .into_iter()
        .find(|(key, _)| key == "PATH")
}

/// `harness`'s program in `cwd` (else Spark's own directory) with the
/// environment it inherits under `inheritance`, its own `env`, then
/// `bindings`, applied in that order.
fn harness_command(
    harness: &AcpHarness,
    inheritance: EnvironmentInheritancePolicy,
    cwd: Option<&Path>,
    bindings: impl IntoIterator<Item = (String, OsString)>,
) -> Command {
    let env = crate::process_env::inherited_environment(inheritance)
        .into_iter()
        .chain(harness.env.clone())
        .map(|(key, value)| (key, OsString::from(value)))
        .chain(bindings)
        .collect::<Vec<_>>();
    let command = |program: &std::ffi::OsStr| {
        let mut command = Command::new(program);
        command.env_clear().envs(env.iter().cloned());
        if let Some(cwd) = cwd {
            command.current_dir(cwd);
        }
        command
    };
    let named = command(harness.executable.as_ref());
    // A Windows launch of a bare name tries only `.exe`, so there the launch
    // names the file its child finds, such as a project's npm `.cmd` shim.
    // Elsewhere the system's own search runs, as from a shell. Either way
    // [`ensure_found`] stops a launch the system would look for past the
    // child's `PATH`.
    match cfg!(windows)
        .then(|| crate::process_env::child_program(&named))
        .flatten()
    {
        Some(program) => command(program.as_os_str()),
        None => named,
    }
}

/// Whether `command` from [`harness_command`] runs a program its child finds.
fn found(command: &Command) -> bool {
    crate::process_env::child_program(command).is_some()
}

/// Stops a launch the system would look for past the child's `PATH`: on
/// Windows any program its child does not find, such as one on Spark's own
/// `PATH`, and elsewhere a bare name the child has no `PATH` for, which the
/// system would look for on its default path, so that launch fails exactly
/// when [`program_found`] reports the program missing. Any other launch
/// elsewhere is the system's own, which starts what [`found`] cannot inspect
/// and says why a file it finds cannot start, such as a script without
/// execute permission.
fn ensure_found(command: &Command) -> std::io::Result<()> {
    let pathless_name = || {
        Path::new(command.get_program()).components().count() == 1
            && !command.get_envs().any(|(key, value)| {
                value.is_some() && key.to_str().is_some_and(crate::process_env::is_path_key)
            })
    };
    if (cfg!(windows) || pathless_name()) && !found(command) {
        return Err(std::io::ErrorKind::NotFound.into());
    }
    Ok(())
}

/// The configuration generation a launch of `harness` records: its
/// registration's, plus the values it inherits now, so a changed inherited
/// environment starts fresh. Only this hash is kept, never the values.
pub fn launch_generation(
    harness: &AcpHarness,
    inheritance: EnvironmentInheritancePolicy,
) -> String {
    let inherited = crate::process_env::inherited_environment(inheritance);
    spark_common::project::sha256_hex(
        json!([harness.generation(inheritance), inherited])
            .to_string()
            .as_bytes(),
    )
}

// ---- discovery -----------------------------------------------------------

/// How long discovery waits for a harness to initialize and open its
/// temporary session before reporting it unreachable.
const PROBE_TIMEOUT: Duration = Duration::from_secs(15);
/// How long a sign-in waits for the user to finish what the harness asks,
/// such as a browser sign-in.
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(180);
/// What a declared instruction channel carries during discovery, which
/// never submits a prompt.
const PROBE_INSTRUCTIONS: &str = "Spark is checking this harness's capabilities. No task follows.";

/// A capability's effective state for Spark's use of a harness: `supported`,
/// `unsupported` or `unverified`, or for flows `limited`, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Capability {
    pub state: String,
    pub reason: String,
}

impl Capability {
    fn new(state: &str, reason: impl Into<String>) -> Self {
        Self {
            state: state.to_string(),
            reason: reason.into(),
        }
    }

    pub fn supported(&self) -> bool {
        self.state == "supported"
    }
}

/// What a prompt-free probe of a registered harness found. Discovery is
/// advisory: each turn's own negotiation decides. Setup failures stay apart
/// from capabilities, since a harness that responds may still be unable to
/// run a particular request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AcpDiscovery {
    /// `ready`, `unreachable`, `unauthenticated` or `not_installed`.
    pub setup_status: String,
    /// Why setup failed; callers report it as their own status error.
    #[serde(skip)]
    pub error: Option<String>,
    /// The sign-in methods the harness offers through ACP `authenticate`,
    /// once it answered initialize but setup failed.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub auth_methods: Vec<AcpAuthMethod>,
    pub capabilities: BTreeMap<String, Capability>,
    /// The temporary session's config options exactly as the harness sent
    /// them: IDs, value IDs, types, labels, order and groups.
    pub config_options: Vec<Value>,
    /// Legacy session modes, kept only when there are no config options.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modes: Option<Value>,
    /// Legacy `session/new` `models.currentModelId`, when the harness reported one.
    #[serde(skip)]
    pub reported_model: Option<String>,
}

impl AcpDiscovery {
    /// Whether discovery reported `model_selection` as supported.
    pub fn offers_model_selection(&self) -> bool {
        self.capabilities
            .get("model_selection")
            .is_some_and(Capability::supported)
    }

    /// The active model the harness revealed at discovery when it offers no
    /// model choice: the legacy `session/new` `models.currentModelId`. Returns
    /// `None` when the harness offers a model choice or reveals no model.
    pub fn revealed_model(&self) -> Option<&str> {
        (!self.offers_model_selection())
            .then_some(self.reported_model.as_deref())
            .flatten()
    }
}

/// Human-readable error when an ACP harness probe failed (`setup_status` is
/// `unreachable`, `not_installed`, or `unauthenticated`).
pub fn probe_error(harness_id: &str, discovery: &AcpDiscovery) -> String {
    match discovery
        .error
        .as_deref()
        .map(str::trim)
        .filter(|detail| !detail.is_empty())
    {
        Some(detail) => format!(
            "ACP harness 'acp:{harness_id}' is unavailable ({}: {detail})",
            discovery.setup_status
        ),
        None => format!(
            "ACP harness 'acp:{harness_id}' is unavailable ({})",
            discovery.setup_status
        ),
    }
}

struct DiscoveryCheck {
    work_area: PathBuf,
    harness_id: String,
    generation: String,
    version: &'static str,
    result: Option<AcpDiscovery>,
    /// The running probe's number; entries cleared while running are discarded.
    running: Option<u64>,
}

struct DiscoveryCache {
    entries: Mutex<Vec<DiscoveryCheck>>,
    done: Condvar,
    next_probe: AtomicU64,
}

fn discovery_cache() -> &'static DiscoveryCache {
    static CACHE: OnceLock<DiscoveryCache> = OnceLock::new();
    CACHE.get_or_init(|| DiscoveryCache {
        entries: Mutex::new(Vec::new()),
        done: Condvar::new(),
        next_probe: AtomicU64::new(0),
    })
}

fn canonical_work_area(work_area: &Path) -> PathBuf {
    spark_common::paths::canonicalize_clean(work_area).unwrap_or_else(|_| work_area.to_path_buf())
}

fn with_acknowledged(
    mut discovery: AcpDiscovery,
    work_area: &Path,
    harness_id: &str,
    generation: &str,
) -> AcpDiscovery {
    // A session's acknowledged state supersedes the probe's.
    if discovery.setup_status == "ready" {
        if let Some(options) = acknowledged_options(work_area, harness_id, generation) {
            discovery.config_options = options;
            discovery.modes = None;
        }
    }
    discovery
}

/// Drops every cached ACP discovery; any running probes are discarded.
pub fn clear_discovery_cache() {
    let cache = discovery_cache();
    cache
        .entries
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clear();
    cache.done.notify_all();
}

/// Drops cached ACP discoveries for work areas other than `work_area`.
pub fn retain_discoveries_for_work_area(work_area: &Path) {
    let work_area = canonical_work_area(work_area);
    let cache = discovery_cache();
    cache
        .entries
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .retain(|check| check.work_area == work_area);
    cache.done.notify_all();
}

fn find_entry(
    entries: &[DiscoveryCheck],
    work_area: &Path,
    harness_id: &str,
    generation: &str,
    version: &'static str,
) -> Option<usize> {
    entries.iter().position(|check| {
        check.work_area == work_area
            && check.harness_id == harness_id
            && check.generation == generation
            && check.version == version
    })
}

/// Starts a background [`discover`] probe for `check` if none is already
/// running and either no result is cached or `refresh` requests a fresh one.
/// Uses the shared cache's single probe counter so concurrent probes across
/// callers, harnesses, and work areas can never claim another entry.
fn start_probe_if_needed(
    cache: &'static DiscoveryCache,
    check: &mut DiscoveryCheck,
    harness: &AcpHarness,
    inheritance: EnvironmentInheritancePolicy,
    refresh: bool,
    finished: impl FnOnce() + Send + 'static,
) {
    if check.running.is_some() || (check.result.is_some() && !refresh) {
        return;
    }
    let number = cache.next_probe.fetch_add(1, Ordering::Relaxed);
    check.running = Some(number);
    let (id, harness, work_area) = (
        check.harness_id.clone(),
        harness.clone(),
        check.work_area.clone(),
    );
    std::thread::spawn(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            discover(&id, &harness, inheritance, &work_area)
        }));
        let mut entries = cache.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let stored = if let Some(check) = entries
            .iter_mut()
            .find(|check| check.running == Some(number))
        {
            check.running = None;
            if let Ok(result) = result {
                check.result = Some(result);
                true
            } else {
                false
            }
        } else {
            false
        };
        cache.done.notify_all();
        drop(entries);
        if stored {
            finished();
        }
    });
}

/// `harness_id`'s cached discovery in `work_area`, or `None` while its first
/// probe runs in the background. When no probe is running and there is no
/// cached result (or `refresh` asks for a new one), starts [`discover`] in the
/// background and calls `finished` once the result is stored.
pub fn discover_cached_or_start(
    harness_id: &str,
    harness: &AcpHarness,
    inheritance: EnvironmentInheritancePolicy,
    work_area: &Path,
    refresh: bool,
    finished: impl FnOnce() + Send + 'static,
) -> Option<AcpDiscovery> {
    let work_area = canonical_work_area(work_area);
    let generation = launch_generation(harness, inheritance);
    let version = env!("CARGO_PKG_VERSION");
    let cache = discovery_cache();
    let mut entries = cache.entries.lock().unwrap_or_else(PoisonError::into_inner);
    let index = match find_entry(&entries, &work_area, harness_id, &generation, version) {
        Some(index) => index,
        None => {
            entries.push(DiscoveryCheck {
                work_area: work_area.clone(),
                harness_id: harness_id.to_string(),
                generation: generation.clone(),
                version,
                result: None,
                running: None,
            });
            entries.len() - 1
        }
    };
    let check = &mut entries[index];
    start_probe_if_needed(cache, check, harness, inheritance, refresh, finished);
    check
        .result
        .clone()
        .map(|discovery| with_acknowledged(discovery, &work_area, harness_id, &generation))
}

/// `harness_id`'s cached discovery in `work_area`, running [`discover`] (or
/// waiting for an in-flight probe on the same cache) when no result is cached.
pub fn discover_cached(
    harness_id: &str,
    harness: &AcpHarness,
    inheritance: EnvironmentInheritancePolicy,
    work_area: &Path,
) -> AcpDiscovery {
    let work_area = canonical_work_area(work_area);
    let generation = launch_generation(harness, inheritance);
    let version = env!("CARGO_PKG_VERSION");
    let cache = discovery_cache();
    let mut entries = cache.entries.lock().unwrap_or_else(PoisonError::into_inner);
    let mut waited_probe: Option<u64> = None;
    loop {
        let index = match find_entry(&entries, &work_area, harness_id, &generation, version) {
            Some(index) => index,
            None => {
                // Entry was cleared while waiting; start a fresh probe.
                waited_probe = None;
                entries.push(DiscoveryCheck {
                    work_area: work_area.clone(),
                    harness_id: harness_id.to_string(),
                    generation: generation.clone(),
                    version,
                    result: None,
                    running: None,
                });
                entries.len() - 1
            }
        };
        if let Some(discovery) = entries[index].result.clone() {
            drop(entries);
            return with_acknowledged(discovery, &work_area, harness_id, &generation);
        }
        if entries[index].running.is_none() {
            if waited_probe.is_some() {
                drop(entries);
                return discovery(Err(ProbeFailure::from(
                    "ACP discovery probe did not produce a result.".to_string(),
                )));
            }
            start_probe_if_needed(
                cache,
                &mut entries[index],
                harness,
                inheritance,
                false,
                || {},
            );
        }
        waited_probe = entries[index].running;
        entries = cache
            .done
            .wait(entries)
            .unwrap_or_else(PoisonError::into_inner);
    }
}

/// A sign-in method a harness offers: one Spark starts with [`sign_in`],
/// or, with `terminal`, one the user runs in a terminal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AcpAuthMethod {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The command to run, as words: the variables the method sets as
    /// `NAME=value`, then the harness's program, arguments and the method's
    /// own arguments.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal: Option<Vec<String>>,
}

/// What initialize and the temporary session reported.
struct Probed {
    resume: bool,
    load: bool,
    /// The harness takes a message into its open prompt, as live turns
    /// negotiate it.
    steers: bool,
    /// The raw `session/new` result.
    session: Value,
}

#[derive(Default)]
struct ProbeFailure {
    unauthenticated: bool,
    /// The connection failed rather than the harness answering, as when it
    /// quits.
    lost: bool,
    /// The program could not be found to launch.
    missing: bool,
    message: String,
    auth_methods: Vec<AcpAuthMethod>,
}

impl From<String> for ProbeFailure {
    fn from(message: String) -> Self {
        Self {
            message,
            ..Default::default()
        }
    }
}

/// Probes `harness` in `cwd` without a prompt: initialize, then one
/// temporary session for its config options. The process is stopped before
/// this returns.
pub fn discover(
    harness_id: &str,
    harness: &AcpHarness,
    inheritance: EnvironmentInheritancePolicy,
    cwd: &Path,
) -> AcpDiscovery {
    discovery(probe(harness_id, harness, inheritance, cwd, None))
}

/// Signs in to `harness` with the method `method_id` it offered, waiting for
/// the user to finish what the harness asks, then probes it as [`discover`]
/// does. The harness keeps its own sign-in, as it would from its own login.
pub fn sign_in(
    harness_id: &str,
    harness: &AcpHarness,
    inheritance: EnvironmentInheritancePolicy,
    cwd: &Path,
    method_id: &str,
) -> AcpDiscovery {
    discovery(probe(
        harness_id,
        harness,
        inheritance,
        cwd,
        Some(method_id),
    ))
}

fn probe(
    harness_id: &str,
    harness: &AcpHarness,
    inheritance: EnvironmentInheritancePolicy,
    cwd: &Path,
    sign_in: Option<&str>,
) -> Result<Probed, ProbeFailure> {
    let cwd = spark_common::paths::canonicalize_clean(cwd)
        .map_err(|error| format!("work area {} is unavailable: {error}", cwd.display()))?;
    // A declared channel launches as it would for chat, with harmless text.
    let instructions = harness
        .system_instructions
        .as_ref()
        .map(|_| PROBE_INSTRUCTIONS);
    let (command, instruction_file) = launch_command(
        harness_id,
        harness,
        inheritance,
        &cwd,
        instructions,
        &BTreeMap::new(),
    )?;
    let (done, result) = std::sync::mpsc::channel();
    let method = sign_in.map(str::to_string);
    let program = std::iter::once(&harness.executable)
        .chain(&harness.args)
        .cloned()
        .collect();
    // Only a program its child cannot find is missing; one that exists but
    // cannot start, such as a script whose interpreter is gone, failed.
    let missing = !found(&command);
    let connection = ensure_found(&command)
        .and_then(|()| {
            stdio_transport::launch(command, LIMITS, move |endpoints| {
                probe_protocol(endpoints, cwd, program, method, done)
            })
        })
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound if missing => ProbeFailure {
                missing: true,
                message: format!("executable not found: {}", harness.executable),
                ..Default::default()
            },
            _ => format!("launch failed: {error}").into(),
        })?;
    let (timeout, step) = match sign_in {
        Some(_) => (SIGN_IN_TIMEOUT, "signing in"),
        None => (PROBE_TIMEOUT, "setup"),
    };
    let outcome = match sign_in {
        Some(_) => wait_for_sign_in(harness_id, &result),
        None => result.recv_timeout(timeout),
    };
    // A harness that quit explains a lost connection better than the
    // connection's own error.
    let exited = matches!(outcome, Ok(Err(ref failure)) if failure.lost)
        .then(|| connection.exit_code_within(Duration::from_millis(500)))
        .flatten();
    let stderr = connection.stderr();
    // Stops the process and waits for its worker.
    drop(connection);
    drop(instruction_file);
    let mut failure = match (outcome, exited) {
        (Ok(Ok(probed)), _) => return Ok(probed),
        (Ok(Err(_)), Some(exited)) => ProbeFailure::from(format!(
            "the harness quit during setup with exit code {exited}"
        )),
        (Ok(Err(failure)), None) => failure,
        (Err(std::sync::mpsc::RecvTimeoutError::Timeout), _) => ProbeFailure::from(format!(
            "the harness did not finish {step} within {}s",
            timeout.as_secs()
        )),
        (Err(std::sync::mpsc::RecvTimeoutError::Disconnected), _) => {
            ProbeFailure::from("the ACP connection worker stopped".to_string())
        }
    };
    let lines = stderr.lines().collect::<Vec<_>>();
    let tail = lines[lines.len().saturating_sub(10)..].join("\n");
    if !tail.is_empty() && !failure.unauthenticated {
        failure.message = format!("{}; stderr tail:\n{tail}", failure.message);
    }
    Err(failure)
}

/// Sign-ins in progress, each with its harness ID and the flag that
/// cancels it.
static SIGNING_IN: Mutex<Vec<(String, Arc<AtomicBool>)>> = Mutex::new(Vec::new());

/// Cancels the sign-ins in progress for `harness_id`, stopping the harness;
/// whether there was one.
pub fn cancel_sign_in(harness_id: &str) -> bool {
    let signing = SIGNING_IN.lock().unwrap_or_else(|error| error.into_inner());
    let mut found = false;
    for (_, cancelled) in signing.iter().filter(|(id, _)| id == harness_id) {
        cancelled.store(true, Ordering::Relaxed);
        found = true;
    }
    found
}

/// What a sign-in found, waiting until [`SIGN_IN_TIMEOUT`] unless it is
/// cancelled with [`cancel_sign_in`].
fn wait_for_sign_in(
    harness_id: &str,
    result: &std::sync::mpsc::Receiver<Result<Probed, ProbeFailure>>,
) -> Result<Result<Probed, ProbeFailure>, std::sync::mpsc::RecvTimeoutError> {
    use std::sync::mpsc::RecvTimeoutError::Timeout;
    let cancelled = Arc::new(AtomicBool::new(false));
    SIGNING_IN
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .push((harness_id.to_string(), Arc::clone(&cancelled)));
    let started = std::time::Instant::now();
    let outcome = loop {
        match result.recv_timeout(Duration::from_millis(100)) {
            Err(Timeout) if cancelled.load(Ordering::Relaxed) => {
                break Ok(Err(ProbeFailure {
                    unauthenticated: true,
                    message: "sign-in was cancelled".into(),
                    ..Default::default()
                }))
            }
            Err(Timeout) if started.elapsed() < SIGN_IN_TIMEOUT => {}
            outcome => break outcome,
        }
    };
    SIGNING_IN
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .retain(|(_, flag)| !Arc::ptr_eq(flag, &cancelled));
    outcome
}

async fn probe_protocol(
    endpoints: Endpoints,
    cwd: PathBuf,
    program: Vec<String>,
    sign_in: Option<String>,
    done: std::sync::mpsc::Sender<Result<Probed, ProbeFailure>>,
) {
    let Endpoints { stdout, stdin, .. } = endpoints;
    let failure = Failure::default();
    let transport = Lines::new(
        Box::pin(outgoing(stdin)),
        Box::pin(incoming(stdout, Arc::clone(&failure))),
    );
    let result = Client
        .v1()
        .name("spark")
        .connect_with(transport, async |cx| {
            Ok(probe_session(&cx, &cwd, &program, sign_in.as_deref()).await)
        })
        .await
        .unwrap_or_else(|error| {
            Err(ProbeFailure {
                lost: true,
                message: describe(&error),
                ..Default::default()
            })
        })
        .map_err(|error| match failure.get() {
            Some(unusable) => unusable.clone().into(),
            None => error,
        });
    let _ = done.send(result);
}

/// `program` is the harness's program and arguments, which a terminal
/// sign-in method extends.
async fn probe_session(
    cx: &ConnectionTo<Agent>,
    cwd: &Path,
    program: &[String],
    sign_in: Option<&str>,
) -> Result<Probed, ProbeFailure> {
    let failed = |error: agent_client_protocol::Error, method: &str| ProbeFailure {
        unauthenticated: is_auth_error(&error),
        lost: agent_client_protocol::is_incoming_transport_closed(&error)
            || agent_client_protocol::is_connection_terminated(&error),
        // Shown where the user signs in, so without the turn's pointer there.
        message: match is_auth_error(&error) {
            true => auth_error(&error),
            false => setup_error(&error, method),
        },
        ..Default::default()
    };
    let init = cx
        .send_request(
            InitializeRequest::new(ProtocolVersion::V1)
                .client_info(Implementation::new("spark", env!("CARGO_PKG_VERSION")))
                // Spark shows a terminal method as the command for the user to run.
                .client_capabilities(
                    ClientCapabilities::new().auth(AuthCapabilities::new().terminal(true)),
                ),
        )
        .block_task()
        .await
        .map_err(|error| failed(error, "initialize"))?;
    if init.protocol_version != ProtocolVersion::V1 {
        return Err(format!(
            "the harness negotiated ACP protocol version {}, but Spark speaks version 1",
            init.protocol_version.as_u16()
        )
        .into());
    }
    let auth_methods = init
        .auth_methods
        .iter()
        .filter_map(|method| match method {
            AuthMethod::Agent(method) => Some(AcpAuthMethod {
                id: method.id.to_string(),
                name: method.name.clone(),
                description: method.description.clone(),
                terminal: None,
            }),
            // Spark has no terminal to run it in; the user runs it in theirs.
            AuthMethod::Terminal(method) => Some(AcpAuthMethod {
                id: method.id.to_string(),
                name: method.name.clone(),
                description: method.description.clone(),
                terminal: Some(
                    BTreeMap::from_iter(&method.env)
                        .into_iter()
                        .map(|(name, value)| format!("{name}={value}"))
                        .chain(program.iter().chain(&method.args).cloned())
                        .collect(),
                ),
            }),
            _ => None,
        })
        .collect::<Vec<_>>();
    if let Some(method) = auth_methods
        .iter()
        .find(|method| Some(method.id.as_str()) == sign_in && method.terminal.is_some())
    {
        return Err(format!("{} is run in a terminal, not by Spark", method.name).into());
    }
    let failed = |error, method: &str| ProbeFailure {
        auth_methods: auth_methods.clone(),
        ..failed(error, method)
    };
    if let Some(method) = sign_in {
        cx.send_request(AuthenticateRequest::new(method.to_string()))
            .block_task()
            .await
            .map_err(|error| failed(error, "authenticate"))?;
    }
    // Options and modes belong to a session; this one never gets a prompt.
    // Sent untyped, so options of types Spark does not know are kept.
    let request = agent_client_protocol::UntypedMessage::new(
        "session/new",
        NewSessionRequest::new(cwd.to_path_buf()),
    )
    .map_err(|error| describe(&error))?;
    let session = cx
        .send_request(request)
        .block_task()
        .await
        .map_err(|error| failed(error, "session/new"))?;
    let capabilities = init.agent_capabilities;
    Ok(Probed {
        resume: capabilities.session_capabilities.resume.is_some(),
        load: capabilities.load_session,
        steers: acp_antigravity::steers_mid_turn(init.agent_info.as_ref()),
        session,
    })
}

/// Each harness's config options as a session last acknowledged them, by
/// work area, harness ID and launch generation: what its choosers offer now,
/// values that depend on an earlier choice included.
// ponytail: one entry per work area and registration, never pruned.
type AcknowledgedKey = (PathBuf, String, String);
static ACKNOWLEDGED: Mutex<BTreeMap<AcknowledgedKey, Vec<Value>>> = Mutex::new(BTreeMap::new());

/// The options `harness_id` last acknowledged in `cwd` under `generation`.
pub fn acknowledged_options(cwd: &Path, harness_id: &str, generation: &str) -> Option<Vec<Value>> {
    let key = (
        spark_common::paths::canonicalize_clean(cwd).ok()?,
        harness_id.to_string(),
        generation.to_string(),
    );
    ACKNOWLEDGED
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(&key)
        .cloned()
}

/// A select option's values in order, with grouped values flattened.
pub fn select_values(option: &Value) -> Vec<&Value> {
    option["options"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|entry| match entry["options"].as_array() {
            Some(group) => group.iter().collect(),
            None => vec![entry],
        })
        .collect()
}

/// The first select option of `category`, such as `model`.
pub fn select_option<'a>(options: &'a [Value], category: &str) -> Option<&'a Value> {
    options
        .iter()
        .find(|option| option["category"] == category && option["type"] == "select")
}

/// Legacy `session/new` `models.currentModelId` (`SessionModelState`).
fn reported_session_model(session: &Value) -> Option<String> {
    session
        .pointer("/models/currentModelId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// Spark's effective support, from what the probe saw and what this backend
/// implements.
fn discovery(probed: Result<Probed, ProbeFailure>) -> AcpDiscovery {
    let unsupported = |reason: &str| Capability::new("unsupported", reason);
    // Fixed by this implementation, whatever a harness reports.
    let mut capabilities = BTreeMap::from([
        ("plan_mode".to_string(), unsupported("Spark can't confirm that an ACP agent's plan mode only reads.")),
        ("steering".to_string(), unsupported("A message sent during a turn waits for the next turn.")),
        ("child_intervention".to_string(), unsupported("Spark can't step into an ACP agent's subagents.")),
        ("forms".to_string(), Capability::new("supported", "Spark shows the agent's questions and forms in chats and flows, and declines one it can't show.")),
        ("per_prompt_usage".to_string(), Capability::new("unverified", "Counted when the agent reports it; otherwise unknown.")),
    ]);
    let probed = match probed {
        Ok(probed) => probed,
        Err(failure) => {
            for name in ["session_resume", "model_selection", "reasoning_effort"] {
                capabilities.insert(
                    name.to_string(),
                    Capability::new("unverified", "Known once the agent is ready."),
                );
            }
            return AcpDiscovery {
                setup_status: if failure.unauthenticated {
                    "unauthenticated"
                } else if failure.missing {
                    "not_installed"
                } else {
                    "unreachable"
                }
                .to_string(),
                error: Some(failure.message),
                auth_methods: failure.auth_methods,
                capabilities,
                config_options: Vec::new(),
                modes: None,
                reported_model: None,
            };
        }
    };
    let options = probed.session["configOptions"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if probed.steers {
        capabilities.insert(
            "steering".to_string(),
            Capability::new(
                "supported",
                "A message sent during a turn steers it, without stopping its work.",
            ),
        );
    }
    capabilities.insert(
        "session_resume".to_string(),
        if probed.resume {
            Capability::new("supported", "The agent can resume a session.")
        } else if probed.load {
            Capability::new("supported", "The agent can reload a session.")
        } else {
            unsupported("Each turn starts a fresh session, with earlier messages as context.")
        },
    );
    capabilities.insert(
        "model_selection".to_string(),
        match select_option(&options, "model") {
            Some(_) => Capability::new("supported", "The agent offers a choice of model."),
            None => unsupported("The agent offers no choice of model; turns use its default."),
        },
    );
    capabilities.insert(
        "reasoning_effort".to_string(),
        match select_option(&options, "thought_level") {
            Some(_) => Capability::new(
                "supported",
                "The agent offers a choice of reasoning effort.",
            ),
            None => unsupported("The agent offers no choice of reasoning effort."),
        },
    );
    let reported_model = reported_session_model(&probed.session);
    AcpDiscovery {
        setup_status: "ready".to_string(),
        error: None,
        auth_methods: Vec::new(),
        capabilities,
        modes: options
            .is_empty()
            .then(|| {
                probed
                    .session
                    .get("modes")
                    .filter(|modes| !modes.is_null())
                    .cloned()
            })
            .flatten(),
        config_options: options,
        reported_model,
    }
}

/// A prompt's ACP usage in Spark's convention. ACP counts each token type
/// once, so its total is their sum; Spark's input includes cache reads and
/// writes, and its output includes thinking.
fn spark_usage(usage: &agent_client_protocol::v1::schema::Usage) -> Value {
    let cached = usage.cached_read_tokens.unwrap_or(0);
    let creation = usage.cached_write_tokens.unwrap_or(0);
    let input = usage.input_tokens + cached + creation;
    let output = usage.output_tokens + usage.thought_tokens.unwrap_or(0);
    json!({
        "input_tokens": input,
        "cached_input_tokens": cached,
        "cache_creation_input_tokens": creation,
        "output_tokens": output,
        "reasoning_tokens": usage.thought_tokens,
        "total_tokens": usage.total_tokens.max(input + output),
    })
}

/// Reasoning controls a turn may carry; ACP v1 has no portable equivalent.
const REASONING_CONTROLS: [&str; 1] = ["reasoning_summary"];

fn turn(
    request: &AgentTurnRequest,
    harness_id: &str,
    sink: Option<&AgentTurnEventSink>,
    history_loader: Option<crate::agent::LazyHistoryLoader>,
    seen: &mut AcpFailure,
) -> Result<AcpTurn, String> {
    let config = crate::config::captured_session_config(&request.metadata)?.unwrap_or_default();
    let harness: AcpHarness = config
        .acp_harnesses
        .get(harness_id)
        .cloned()
        .ok_or_else(|| {
            format!("ACP harness {harness_id} is not registered, or its registration is invalid; check Settings > Models & accounts > Agent harnesses.")
        })?
        .restore_env(
            live_harness(request, harness_id).as_ref(),
            config.environment_inheritance,
        )
        .map_err(|error| format!("ACP harness {harness_id}: {error}"))?;
    if request
        .chat_mode
        .as_deref()
        .is_some_and(|mode| mode.trim().eq_ignore_ascii_case("plan"))
    {
        return Err(format!(
            "Plan mode is unavailable for ACP harness {harness_id}: no read-only mode is verified for it."
        ));
    }
    // Refused, never silently ignored: a flow node's own, else the chat's.
    let reasoning = request
        .metadata
        .get("spark.execution.reasoning")
        .or_else(|| {
            request
                .metadata
                .get("spark.execution.settings")?
                .get("model_settings")
        });
    if let Some((control, value)) = reasoning.and_then(|settings| {
        REASONING_CONTROLS
            .into_iter()
            .find_map(|control| Some((control, settings.get(control).filter(|v| !v.is_null())?)))
    }) {
        return Err(format!(
            "ACP harness {harness_id} has no {control} control, so {control} {value} cannot be applied; clear it or choose another harness."
        ));
    }
    let cwd = spark_common::paths::canonicalize_clean(&request.project_path).map_err(|error| {
        format!(
            "ACP harness {harness_id} work area {} is unavailable: {error}",
            request.project_path
        )
    })?;
    // Exact bytes: never trimmed, so the fingerprint is the chat's own.
    let instructions = request
        .metadata
        .get(AGENT_INSTRUCTIONS_METADATA_KEY)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_string);
    let channel = harness
        .system_instructions
        .as_ref()
        .filter(|_| instructions.is_some());
    let allow_questions = request
        .metadata
        .get(crate::codergen::ALLOW_QUESTIONS_METADATA_KEY)
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let persist = !request.metadata.contains_key("spark.runtime.run_id")
        && !request
            .metadata
            .contains_key("spark.runtime.codergen.node_id");

    let mut selections = Vec::new();
    let mut harness_default_model = false;
    if let Some(model) = request
        .model
        .as_deref()
        .filter(|model| !model.trim().is_empty())
    {
        if is_acp_harness_default_model(model) {
            harness_default_model = true;
        } else {
            selections.push((
                Selector::Category(SessionConfigOptionCategory::Model, "model"),
                model.to_string(),
            ));
        }
    }
    if let Some(effort) = request
        .reasoning_effort
        .as_deref()
        .filter(|effort| !effort.trim().is_empty())
    {
        selections.push((
            Selector::Category(
                SessionConfigOptionCategory::ThoughtLevel,
                "reasoning effort",
            ),
            effort.to_string(),
        ));
    }
    // Session controls chosen for this harness; ones chosen for another
    // provider, such as a flow's launch default a node overrides, are not its.
    let controls = reasoning
        .filter(|settings| {
            settings["provider"]
                .as_str()
                .and_then(|provider| HarnessIdentity::parse(provider).ok().flatten())
                == Some(HarnessIdentity::Acp(harness_id.to_string()))
        })
        .and_then(|settings| settings.get("session_config"))
        .and_then(Value::as_object);
    for (id, value) in controls.into_iter().flatten() {
        let value = value
            .as_str()
            .ok_or_else(|| format!("session control {id:?} must name a value ID"))?;
        selections.push((
            Selector::Id(id.clone(), "chosen in its session controls"),
            value.to_string(),
        ));
    }
    for (id, value) in channel.map(|channel| &channel.config).into_iter().flatten() {
        selections.push((
            Selector::Id(id.clone(), "required by its system_instructions"),
            value.clone(),
        ));
    }

    let attachments = crate::attachments::request_attachments(&request.metadata);
    let earlier = crate::attachments::history_attachments(&request.history);
    let prompt =
        crate::attachments::message_with_attachment_references(&request.prompt, &attachments);
    let fixed_bytes = prompt.len()
        + "\n\n---\n\n".len()
        + instructions.as_ref().map_or(0, |text| {
            text.len() + "<instructions>\n\n</instructions>\n\n".len()
        });
    let history_budget = TARGET_FRESH_PROMPT_BYTES
        .saturating_sub(fixed_bytes)
        .min(MAX_FRESH_CONTEXT_BYTES);
    let plan = Plan {
        harness_id: harness_id.to_string(),
        harness_label: harness.name.clone(),
        harness: harness.clone(),
        inheritance: config.environment_inheritance,
        allow_questions,
        policy: harness.permission_policy,
        generation: launch_generation(&harness, config.environment_inheritance),
        instructions_sha256: instructions
            .as_deref()
            .map(|text| spark_common::project::sha256_hex(text.as_bytes())),
        instructions,
        channel_rendered: channel.is_some(),
        selections,
        harness_default_model,
        saved: AcpSessionRecord::from_metadata(&request.metadata),
        prompt,
        fresh_context: fresh_context(&request.history, &earlier, history_budget),
        history_budget,
        history_loader,
        cwd: cwd.clone(),
    };

    let (interrupts, interrupted) = tokio::sync::mpsc::channel(1);
    let (replies, answered) = tokio::sync::mpsc::unbounded_channel();
    let (messages_tx, live_messages) = tokio::sync::mpsc::unbounded_channel();
    let accepting_messages = Arc::new(AtomicBool::new(false));
    let live = Arc::new(Live {
        interrupts,
        stop: Mutex::new(None),
        terminated: AtomicBool::new(false),
        do_not_pool: AtomicBool::new(false),
        closed: AtomicBool::new(false),
        replies,
        messages: messages_tx,
        accepting_messages: Arc::clone(&accepting_messages),
    });
    let key = (
        request.project_path.clone(),
        request.conversation_id.clone(),
    );
    let registered = {
        let mut entries = registry().lock().unwrap();
        if entries
            .get(&key)
            .and_then(Weak::upgrade)
            .is_some_and(|other| !other.closed.load(Ordering::SeqCst))
        {
            return Err("An ACP turn is already running for this conversation.".into());
        }
        entries.insert(key.clone(), Arc::downgrade(&live));
        Registered(key.clone(), Arc::clone(&live))
    };

    let app_turn_id = uuid::Uuid::new_v4().to_string();
    let (messages, delivered) = std::sync::mpsc::channel();
    let mut pending = Some((
        PromptWork {
            plan,
            out: Out { messages },
            interrupts: interrupted,
            answered,
            live_messages,
            accepting_messages,
        },
        delivered,
    ));

    // Reuse a warm chat session when its identity still matches; fall back to
    // a fresh process if the pooled worker exited right before taking the turn.
    let mut worker: Option<LiveWorker> = None;
    let mut done: Option<Result<Finished, String>> = None;
    if persist {
        let pooled = pending
            .as_ref()
            .and_then(|(work, _)| take_pooled_session(&key, &work.plan));
        if let Some(pooled) = pooled {
            let (work, delivered) = pending.take().unwrap();
            attach_stop(&live, &pooled.connection);
            match pooled.turns.send(TurnWork::Prompt(work)) {
                Ok(()) => {
                    let mut rejected = None;
                    for message in delivered {
                        match message {
                            Message::Event(mut event) => {
                                event.source.app_turn_id = Some(app_turn_id.clone());
                                if let Some(sink) = sink {
                                    sink(event.clone());
                                }
                                seen.events.push(event);
                            }
                            Message::Prompted => seen.prompted = true,
                            Message::Done(result) => {
                                done = Some(result);
                                break;
                            }
                            Message::Rejected(TurnWork::Prompt(returned)) => {
                                rejected = Some(returned);
                                break;
                            }
                            Message::Rejected(TurnWork::Continuation(_)) => break,
                        }
                    }
                    if let Some(mut returned) = rejected {
                        drop(pooled);
                        let (messages, fresh_delivered) = std::sync::mpsc::channel();
                        returned.out = Out { messages };
                        pending = Some((returned, fresh_delivered));
                    } else {
                        worker = Some(pooled);
                    }
                }
                Err(error) => {
                    drop(pooled);
                    let TurnWork::Prompt(mut returned) = error.0 else {
                        unreachable!("sent PromptWork");
                    };
                    let (messages, fresh_delivered) = std::sync::mpsc::channel();
                    returned.out = Out { messages };
                    pending = Some((returned, fresh_delivered));
                }
            }
        }
    }

    let worker = match worker {
        Some(worker) => worker,
        None => {
            let (work, delivered) = pending.take().unwrap();
            let (command, instruction_file) = launch_command(
                harness_id,
                &harness,
                config.environment_inheritance,
                &cwd,
                work.plan.instructions.as_deref(),
                &request.metadata,
            )?;
            let missing = !found(&command);
            ensure_found(&command).map_err(|_| {
                format!(
                    "ACP harness {harness_id} executable not found: {}",
                    harness.executable
                )
            })?;
            let (turns_tx, turns_rx) = tokio::sync::mpsc::unbounded_channel();
            let alive = Arc::new(AtomicBool::new(true));
            let parked = Arc::new(tokio::sync::Notify::new());
            let pending_continuation = Arc::new(AtomicBool::new(false));
            let alive_worker = Arc::clone(&alive);
            let parked_worker = Arc::clone(&parked);
            let pending_worker = Arc::clone(&pending_continuation);
            let worker_key = key.clone();
            let connection = stdio_transport::launch(command, LIMITS, move |endpoints| {
                drive_session(
                    endpoints,
                    worker_key,
                    work,
                    turns_rx,
                    persist,
                    alive_worker,
                    parked_worker,
                    pending_worker,
                )
            })
            .map_err(|error| match error.kind() {
                std::io::ErrorKind::NotFound if missing => format!(
                    "ACP harness {harness_id} executable not found: {}",
                    harness.executable
                ),
                _ => format!("ACP harness {harness_id} launch failed: {error}"),
            })?;
            attach_stop(&live, &connection);
            let launched = LiveWorker {
                connection,
                _instruction_file: instruction_file,
                turns: turns_tx,
                alive,
                parked,
                pending_continuation,
            };
            // The sink runs here, off the worker, which keeps servicing the connection.
            for message in delivered {
                match message {
                    Message::Event(mut event) => {
                        event.source.app_turn_id = Some(app_turn_id.clone());
                        if let Some(sink) = sink {
                            sink(event.clone());
                        }
                        seen.events.push(event);
                    }
                    Message::Prompted => seen.prompted = true,
                    Message::Done(result) => {
                        done = Some(result);
                        break;
                    }
                    Message::Rejected(_) => break,
                }
            }
            launched
        }
    };

    let finished = match done {
        Some(Ok(finished)) => finished,
        failed => {
            let stderr = worker.connection.stderr();
            let lines = stderr.lines().collect::<Vec<_>>();
            let tail = lines[lines.len().saturating_sub(10)..].join("\n");
            drop(worker);
            let message = match failed {
                Some(Err(message)) => message,
                _ => "the ACP connection worker stopped".to_string(),
            };
            let message = if tail.is_empty() {
                format!("ACP harness {harness_id}: {message}")
            } else {
                format!("ACP harness {harness_id}: {message}; stderr tail:\n{tail}")
            };
            return Err(message);
        }
    };
    // A stopped process leaves its session in an unknown state: never resume it.
    let record = finished.record.filter(|_| !finished.forced);
    let should_park = persist
        && !finished.forced
        && !live.terminated.load(Ordering::SeqCst)
        && !live.do_not_pool.load(Ordering::SeqCst)
        && record.is_some();
    drop(registered);
    if should_park {
        park_pooled_session(
            key,
            worker,
            SessionIdentity {
                record: record.clone().unwrap(),
                policy: harness.permission_policy,
                in_prompt: finished.in_prompt,
            },
        );
    } else {
        drop(worker);
    }
    let reset = match finished.forced {
        true => Some(format!(
            "ACP harness {harness_id} did not settle the cancelled prompt within {}s, so it was stopped; the next turn starts a fresh session",
            CANCEL_GRACE.as_secs()
        )),
        false => finished.reset,
    };
    let thread_resume_failure = reset.map(|message| crate::agent::AgentThreadResumeFailure {
        message,
        error_code: Some("thread_resume_failure".into()),
        details: Some(json!({"harness": harness_id})),
    });
    Ok(AcpTurn {
        output: AgentTurnOutput {
            events: std::mem::take(&mut seen.events),
            app_thread_id: record.as_ref().map(|record| record.session_id.clone()),
            app_turn_id: Some(app_turn_id),
            final_assistant_text: finished.final_text,
            token_usage: finished.usage.clone(),
            token_usage_breakdown: finished.usage,
            raw_log_lines: finished.logs,
            thread_resume_failure,
        },
        stop_reason: finished.stop_reason,
        record,
    })
}

/// The command that launches `harness` in `cwd`, carrying `instructions`
/// through its declared channel, and the instruction file that must outlive
/// the process. Spark's reserved bindings, its tool directories first on
/// `PATH` among them, come last, so nothing overrides them.
fn launch_command(
    harness_id: &str,
    harness: &AcpHarness,
    inheritance: EnvironmentInheritancePolicy,
    cwd: &Path,
    instructions: Option<&str>,
    metadata: &BTreeMap<String, Value>,
) -> Result<(Command, Option<tempfile::NamedTempFile>), String> {
    let channel = harness.system_instructions.as_ref().zip(instructions);
    let instruction_file = channel
        .filter(|(channel, _)| channel.uses_file())
        .map(|(_, text)| {
            let mut file = tempfile::NamedTempFile::new()?;
            file.write_all(text.as_bytes())?;
            file.flush()?;
            Ok::<_, std::io::Error>(file)
        })
        .transpose()
        .map_err(|error| {
            format!("ACP harness {harness_id} instruction file write failed: {error}")
        })?;
    let (channel_env, channel_args) = match channel {
        Some((channel, text)) => channel
            .render(
                text,
                &instruction_file
                    .as_ref()
                    .map(|file| file.path().to_string_lossy().into_owned())
                    .unwrap_or_default(),
            )
            .map_err(|error| format!("ACP harness {harness_id} system_instructions: {error}"))?,
        None => Default::default(),
    };
    let spark_path = spark_path(harness, inheritance, &channel_env);
    let mut command = harness_command(
        harness,
        inheritance,
        Some(cwd),
        channel_env
            .into_iter()
            .map(|(key, value)| (key, OsString::from(value)))
            .chain(spark_path)
            .chain(crate::agent::agent_turn_env(metadata)),
    );
    command.args(&harness.args).args(channel_args);
    // Windows runs a batch file through cmd.exe, which takes no line break in
    // an argument, as multiline instructions would bring.
    let program = Path::new(command.get_program());
    if cfg!(windows)
        && crate::process_env::is_batch_file(program)
        && command
            .get_args()
            .any(|arg| arg.to_string_lossy().contains(['\r', '\n']))
    {
        return Err(format!(
            "ACP harness {harness_id} runs the batch file {}, to which Windows cannot pass \
             an argument with line breaks, such as multiline instructions. Pass them through \
             {{{{instructions_file}}}} or an environment variable instead.",
            program.display()
        ));
    }
    Ok((command, instruction_file))
}

/// Earlier conversation as ordinary context for a session that starts
/// fresh. Pinned instructions are never part of it. Keeps the newest turns
/// within `max_bytes` so replayed history cannot push the new user message
/// past a harness prompt cap.
fn fresh_context(
    history: &[HistoryTurn],
    earlier: &[crate::attachments::AgentAttachment],
    max_bytes: usize,
) -> Option<String> {
    const FULL_HEADER: &str =
        "Earlier in this conversation (context only; reply to the new message below):\n\n";
    let omitted_header = |omitted: usize| {
        if omitted == 0 {
            FULL_HEADER.to_string()
        } else {
            let noun = if omitted == 1 { "turn" } else { "turns" };
            format!(
                "Earlier in this conversation (context only; reply to the new message below; {omitted} earlier {noun} omitted):\n\n"
            )
        }
    };

    let mut lines = Vec::new();
    for turn in history {
        let (who, text) = match turn {
            HistoryTurn::User(turn) => ("User", turn.text()),
            HistoryTurn::Assistant(turn) => ("Assistant", turn.text()),
        };
        if !text.trim().is_empty() {
            lines.push(format!("{who}: {text}"));
        }
    }
    let mut context = String::new();
    if !lines.is_empty() {
        let full_body_bytes: usize = lines.iter().map(String::len).sum::<usize>()
            + 2usize.saturating_mul(lines.len().saturating_sub(1));
        if FULL_HEADER.len() + full_body_bytes <= max_bytes {
            context = format!("{FULL_HEADER}{}", lines.join("\n\n"));
        } else {
            let mut kept_rev = Vec::new();
            let mut body_bytes = 0usize;
            for (index, line) in lines.iter().enumerate().rev() {
                let sep = if kept_rev.is_empty() { 0 } else { 2 };
                let candidate_body = body_bytes + sep + line.len();
                let header = omitted_header(index);
                if header.len() + candidate_body <= max_bytes {
                    kept_rev.push(line.as_str());
                    body_bytes = candidate_body;
                } else {
                    break;
                }
            }
            if !kept_rev.is_empty() {
                kept_rev.reverse();
                let omitted = lines.len() - kept_rev.len();
                context = format!("{}{}", omitted_header(omitted), kept_rev.join("\n\n"));
            } else {
                let omitted = lines.len() - 1;
                let header = omitted_header(omitted);
                let suffix = "\n[truncated]";
                let available = max_bytes.saturating_sub(header.len() + suffix.len());
                if available >= 128 {
                    let (prefix, _) =
                        spark_common::segments::truncate_utf8(lines.last().unwrap(), available);
                    context = format!("{header}{prefix}{suffix}");
                } else {
                    let noun = if lines.len() == 1 { "turn" } else { "turns" };
                    context = format!(
                        "Earlier in this conversation ({} earlier {noun} omitted to fit prompt limit).",
                        lines.len()
                    );
                }
            }
        }
    }
    let context = crate::attachments::prompt_with_attachment_references(&context, &[], earlier);
    (!context.is_empty()).then_some(context)
}

fn prepend_instructions(text: String, instructions: &str, replaced_earlier: bool) -> String {
    if replaced_earlier {
        format!(
            "Your instructions changed since your last turn; the instructions below replace the earlier ones.\n\n<instructions>\n{instructions}\n</instructions>\n\n{text}"
        )
    } else {
        format!("<instructions>\n{instructions}\n</instructions>\n\n{text}")
    }
}

// ---- the worker ----------------------------------------------------------

/// Sends events and the result to the calling thread, never waiting on the
/// sink: a slow sink falls behind rather than failing the turn or stalling
/// the worker it may be waiting on.
struct Out {
    // ponytail: unbounded, like the turn's record, which already holds every
    // event.
    messages: std::sync::mpsc::Sender<Message>,
}

impl Out {
    fn event(&self, event: TurnStreamEvent) {
        let _ = self.messages.send(Message::Event(event));
    }
}

/// The first reason the harness's output became unusable.
type Failure = Arc<OnceLock<String>>;

/// The transport's stdout as the SDK's line stream: a read failure or a line
/// that is not a JSON-RPC message is an error, EOF or drained output ends it.
fn incoming(
    stdout: Incoming,
    failure: Failure,
) -> impl futures_util::Stream<Item = std::io::Result<String>> {
    futures_util::stream::unfold(Some(stdout), move |stdout| {
        let failure = Arc::clone(&failure);
        async move {
            let mut stdout = stdout?;
            let error = match stdout.next().await {
                // ponytail: the SDK parses each line again; one parse would need our own transport.
                Some(line) => match agent_client_protocol::TransportFrame::parse_json(&line.text) {
                    agent_client_protocol::TransportFrame::Malformed { error, .. } => format!(
                        "the harness wrote malformed protocol output: {}",
                        error.message
                    ),
                    _ => return Some((Ok(line.text), Some(stdout))),
                },
                None => match stdout.end() {
                    Some(stdio_transport::End::Failed(error)) => error.clone(),
                    _ => return None,
                },
            };
            let _ = failure.set(error.clone());
            Some((Err(std::io::Error::other(error)), None))
        }
    })
}

/// The transport's stdin as the SDK's line sink: each line is written and
/// flushed before the next is taken, and a refused or failed write is an error.
fn outgoing(stdin: Outgoing) -> impl futures_util::Sink<String, Error = std::io::Error> {
    futures_util::sink::unfold(stdin, |stdin, line: String| async move {
        let written = stdin.send(line).map_err(|refused| {
            std::io::Error::other(format!("stdin refused the line: {refused:?}"))
        })?;
        written
            .await
            .map_err(|_| std::io::Error::other("the stdin writer stopped"))??;
        Ok(stdin)
    })
}

fn attach_stop(live: &Live, connection: &stdio_transport::Connection) {
    let stop = connection.stop_handle();
    if live.terminated.load(Ordering::SeqCst) {
        stop.stop();
    }
    *live.stop.lock().unwrap() = Some(stop);
}

fn is_continuation_trigger(dispatch: &Dispatch) -> bool {
    match dispatch {
        Dispatch::Request(request, _) => matches!(
            request.method(),
            "session/request_permission" | "elicitation/create"
        ),
        Dispatch::Notification(notification) => {
            notification.method() == "session/update"
                && matches!(
                    notification.params()["update"]["sessionUpdate"].as_str(),
                    Some(
                        "agent_message_chunk"
                            | "agent_thought_chunk"
                            | "tool_call"
                            | "tool_call_update"
                            | "plan"
                    )
                )
        }
        Dispatch::Response(_, _) => false,
    }
}

#[allow(clippy::too_many_arguments)]
async fn drive_session(
    endpoints: Endpoints,
    key: Key,
    first_work: PromptWork,
    more_turns: UnboundedReceiver<TurnWork>,
    persist: bool,
    alive: Arc<AtomicBool>,
    parked: Arc<tokio::sync::Notify>,
    pending_continuation: Arc<AtomicBool>,
) {
    let Endpoints {
        stdout,
        stdin,
        mut status,
        stop,
    } = endpoints;
    let failure = Failure::default();
    let transport = Lines::new(
        Box::pin(outgoing(stdin)),
        Box::pin(incoming(stdout, Arc::clone(&failure))),
    );
    // Holds the active turn's output channel if `connect_with` itself fails
    // before the closure can deliver `Message::Done`.
    let active_out: Arc<Mutex<Option<Out>>> = Arc::new(Mutex::new(Some(Out {
        messages: first_work.out.messages.clone(),
    })));
    let active_out_closure = Arc::clone(&active_out);
    let failure_closure = Arc::clone(&failure);
    let more_turns_cell = Arc::new(Mutex::new(Some(more_turns)));
    let more_turns_closure = Arc::clone(&more_turns_cell);
    let pending_closure = Arc::clone(&pending_continuation);
    let session_result = Client
        .v1()
        .name("spark")
        .connect_with(transport, async move |cx| {
            let mut more_turns = more_turns_closure.lock().unwrap().take().unwrap();
            let mut runner = Turn::new(first_work, stop);
            let established = runner.run_first(&cx, &failure_closure).await;
            if let Ok(Some((mut session, mut options, mut record))) = established {
                active_out_closure.lock().unwrap().take();
                if persist {
                    let mut buffered: Vec<Dispatch> = Vec::new();
                    let mut attach_deadline: Option<Instant> = None;
                    let mut wait_for_park = true;
                    // Idle loop between chat turns: keep servicing stdout so
                    // background tasks survive, and wake a continuation turn
                    // whenever the harness emits unsolicited agent work.
                    loop {
                        if wait_for_park {
                            let next = tokio::select! {
                                biased;
                                () = parked.notified() => None,
                                next = more_turns.recv() => match next {
                                    Some(work) => Some(work),
                                    None => break,
                                },
                                _ = status.wait_for(|s| s.exited.is_some() || s.write_failure.is_some()) => break,
                            };
                            wait_for_park = false;
                            if let Some(next_work) = next {
                                pending_closure.store(false, Ordering::SeqCst);
                                attach_deadline = None;
                                let pending_buffered = std::mem::take(&mut buffered);
                                *active_out_closure.lock().unwrap() = Some(Out {
                                    messages: next_work.out_sender(),
                                });
                                let keep = match next_work {
                                    TurnWork::Prompt(work) => {
                                        runner
                                            .run_next(
                                                work,
                                                pending_buffered,
                                                &mut session,
                                                &mut options,
                                                &mut record,
                                                &failure_closure,
                                            )
                                            .await
                                    }
                                    TurnWork::Continuation(work) => {
                                        runner
                                            .run_continuation(
                                                work,
                                                pending_buffered,
                                                &mut session,
                                                &mut options,
                                                &record,
                                                &failure_closure,
                                            )
                                            .await
                                    }
                                };
                                active_out_closure.lock().unwrap().take();
                                if !keep {
                                    break;
                                }
                                wait_for_park = true;
                                continue;
                            }
                        }

                        let idle_deadline = (buffered.is_empty()
                            && !runner.has_open_background_tools())
                        .then(|| Instant::now() + SESSION_IDLE_TIMEOUT);
                        tokio::select! {
                            next = more_turns.recv() => match next {
                                Some(next_work) => {
                                    pending_closure.store(false, Ordering::SeqCst);
                                    attach_deadline = None;
                                    let pending_buffered = std::mem::take(&mut buffered);
                                    *active_out_closure.lock().unwrap() = Some(Out {
                                        messages: next_work.out_sender(),
                                    });
                                    let keep = match next_work {
                                        TurnWork::Prompt(work) => {
                                            runner
                                                .run_next(
                                                    work,
                                                    pending_buffered,
                                                    &mut session,
                                                    &mut options,
                                                    &mut record,
                                                    &failure_closure,
                                                )
                                                .await
                                        }
                                        TurnWork::Continuation(work) => {
                                            runner
                                                .run_continuation(
                                                    work,
                                                    pending_buffered,
                                                    &mut session,
                                                    &mut options,
                                                    &record,
                                                    &failure_closure,
                                                )
                                                .await
                                        }
                                    };
                                    active_out_closure.lock().unwrap().take();
                                    if !keep {
                                        break;
                                    }
                                    wait_for_park = true;
                                }
                                None => break,
                            },
                            update = session.read_update() => match update {
                                Ok(SessionMessage::Message(dispatch)) => {
                                    let raw = dispatch.into_raw();
                                    if !buffered.is_empty() {
                                        buffered.push(raw);
                                    } else if is_continuation_trigger(&raw) {
                                        pending_closure.store(true, Ordering::SeqCst);
                                        if notify_continuation(&key.0, &key.1) {
                                            buffered.push(raw);
                                            attach_deadline =
                                                Some(Instant::now() + CONTINUATION_ATTACH_TIMEOUT);
                                        } else {
                                            pending_closure.store(false, Ordering::SeqCst);
                                            if runner
                                                .handle_idle_raw_dispatch(raw, &mut options)
                                                .await
                                                .is_err()
                                            {
                                                break;
                                            }
                                        }
                                    } else if runner
                                        .handle_idle_raw_dispatch(raw, &mut options)
                                        .await
                                        .is_err()
                                    {
                                        break;
                                    }
                                }
                                Ok(_) => {}
                                Err(_) => break,
                            },
                            () = sleep_until(attach_deadline) => {
                                attach_deadline = None;
                                pending_closure.store(false, Ordering::SeqCst);
                                for raw in std::mem::take(&mut buffered) {
                                    if runner
                                        .handle_idle_raw_dispatch(raw, &mut options)
                                        .await
                                        .is_err()
                                    {
                                        break;
                                    }
                                }
                            }
                            // Exit the idle loop immediately if the harness
                            // process dies or stdout/stdin closes between turns.
                            _ = status.wait_for(|s| s.exited.is_some() || s.write_failure.is_some()) => break,
                            () = sleep_until(idle_deadline) => break,
                        }
                    }
                }
            } else {
                active_out_closure.lock().unwrap().take();
            }
            pending_closure.store(false, Ordering::SeqCst);
            more_turns.close();
            while let Ok(work) = more_turns.try_recv() {
                let sender = work.out_sender();
                let _ = sender.send(Message::Rejected(work));
            }
            Ok(())
        })
        .await;
    alive.store(false, Ordering::SeqCst);
    pending_continuation.store(false, Ordering::SeqCst);
    if let Some(mut more_turns) = more_turns_cell.lock().unwrap().take() {
        more_turns.close();
        while let Ok(work) = more_turns.try_recv() {
            let sender = work.out_sender();
            let _ = sender.send(Message::Rejected(work));
        }
    }
    let pending_out = active_out.lock().unwrap().take();
    if let Some(out) = pending_out {
        let error = match session_result {
            Err(error) => failure.get().cloned().unwrap_or_else(|| describe(&error)),
            Ok(()) => failure
                .get()
                .cloned()
                .unwrap_or_else(|| "the ACP connection worker stopped".to_string()),
        };
        let _ = out.messages.send(Message::Done(Err(error)));
    }
}

fn describe(error: &agent_client_protocol::Error) -> String {
    if agent_client_protocol::is_incoming_transport_closed(error)
        || agent_client_protocol::is_connection_terminated(error)
    {
        "the harness closed the connection".to_string()
    } else {
        match &error.data {
            Some(data) => format!("{} ({}): {data}", error.message, error.code.value()),
            None => format!("{} ({})", error.message, error.code.value()),
        }
    }
}

fn is_auth_error(error: &agent_client_protocol::Error) -> bool {
    error.code == ErrorCode::AUTH_REQUIRED
}

struct Turn {
    plan: Plan,
    out: Out,
    interrupts: Receiver<()>,
    answered: UnboundedReceiver<FormAnswer>,
    stop: Stop,
    translate: Translate,
    /// Tool call IDs whose permission request Spark denied or cancelled, so
    /// deferred end-of-turn never waits on them.
    denied_tools: HashSet<String>,
    /// This launch's connection, which every form it asks is tied to.
    connection: String,
    /// Forms the harness waits on, by Spark request ID.
    forms: HashMap<String, PendingForm>,
    /// User messages arriving while this turn is live.
    live_messages: UnboundedReceiver<LiveMessage>,
    /// Shared flag telling `send_message` when the turn is between prompts.
    accepting_messages: Arc<AtomicBool>,
    /// Whether instructions are pinned into each prompt because the harness has
    /// neither a declared instruction channel nor ACP `systemPrompt` support.
    in_prompt: bool,
    /// Whether the harness takes a `session/prompt` sent while its prompt is
    /// open as steering for that prompt, rather than refusing it.
    steering: bool,
}

/// A harness's `elicitation/create` waiting for its reply.
struct PendingForm {
    responder: Responder<Value, Raw>,
    /// The question as asked, for its expiry.
    request: Value,
    /// Asked for an Antigravity `interaction_` permission request, which is
    /// answered with the chosen option rather than the form reply.
    permission: bool,
}

impl PendingForm {
    /// What the harness is sent for `reply`.
    fn reply(&self, reply: &FormReply) -> Value {
        match self.permission {
            true => acp_antigravity::interaction_reply(&self.request["form"]["schema"], reply),
            false => json!(reply),
        }
    }
}

/// Withdraws every form still pending on any exit, such as a lost connection.
impl Drop for Turn {
    fn drop(&mut self) {
        self.close_live_messages();
        self.expire_forms();
    }
}

type Session = ActiveSession<'static, Agent>;

/// A session ready for the primary prompt.
struct Ready {
    session: Session,
    options: Vec<SessionConfigOption>,
    record: AcpSessionRecord,
    reset: Option<String>,
    resumed: bool,
    /// Instructions delivered in prompt text when no system-prompt channel exists.
    in_prompt: bool,
    /// Whether prompt-delivered instructions need to be sent on this turn.
    send_in_prompt_instructions: bool,
    /// Whether the resumed session previously received an earlier instructions block.
    had_previous_instructions: bool,
}

/// State after `PromptResponse(EndTurn)` arrived while background tool calls
/// were still `in_progress`.
#[derive(Debug, PartialEq, Eq)]
enum DeferredEnd {
    /// At least one non-daemon tool call is still `in_progress`; settles
    /// once the harness stays silent until the deadline.
    WaitingForTools(Instant),
    /// All open tool calls settled; waiting for the harness's post-tool wakeup.
    AwaitingWakeup(Instant),
    /// Post-tool wakeup is streaming; settles after quiet/usage_update grace.
    StreamingWakeup(Instant),
}

impl DeferredEnd {
    fn deadline(&self) -> Option<Instant> {
        match self {
            Self::WaitingForTools(deadline)
            | Self::AwaitingWakeup(deadline)
            | Self::StreamingWakeup(deadline) => Some(*deadline),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UpdateKind {
    Tool,
    Usage,
    AssistantMessage,
    Progress,
    Other,
}

fn update_kind(update: &SessionUpdate) -> UpdateKind {
    match update {
        SessionUpdate::ToolCall(_) | SessionUpdate::ToolCallUpdate(_) => UpdateKind::Tool,
        SessionUpdate::UsageUpdate(_) => UpdateKind::Usage,
        SessionUpdate::AgentMessageChunk(_) => UpdateKind::AssistantMessage,
        SessionUpdate::AgentThoughtChunk(_) | SessionUpdate::Plan(_) => UpdateKind::Progress,
        _ => UpdateKind::Other,
    }
}

fn advance_deferred_at(
    current: DeferredEnd,
    seen_kind: Option<UpdateKind>,
    has_open_background_tools: bool,
    has_open_assistant: bool,
    now: Instant,
) -> DeferredEnd {
    if has_open_background_tools {
        return DeferredEnd::WaitingForTools(now + BACKGROUND_SILENCE_LIMIT);
    }
    match (current, seen_kind) {
        (DeferredEnd::WaitingForTools(_), _) => {
            DeferredEnd::AwaitingWakeup(now + POST_TOOL_WAKEUP_WAIT)
        }
        (_, Some(UpdateKind::Usage)) if has_open_assistant => {
            DeferredEnd::StreamingWakeup(now + POST_WAKEUP_USAGE_SETTLE)
        }
        (DeferredEnd::StreamingWakeup(_), Some(UpdateKind::Usage)) => {
            DeferredEnd::StreamingWakeup(now + POST_WAKEUP_IN_PROGRESS_IDLE)
        }
        (_, Some(UpdateKind::AssistantMessage)) => {
            DeferredEnd::StreamingWakeup(now + POST_WAKEUP_STREAM_IDLE)
        }
        (_, Some(UpdateKind::Progress | UpdateKind::Tool)) => {
            DeferredEnd::StreamingWakeup(now + POST_WAKEUP_IN_PROGRESS_IDLE)
        }
        (state, _) => state,
    }
}

impl Turn {
    fn new(work: PromptWork, stop: Stop) -> Self {
        let harness_id = work.plan.harness_id.clone();
        Self {
            plan: work.plan,
            out: work.out,
            interrupts: work.interrupts,
            answered: work.answered,
            stop,
            translate: Translate::new(&harness_id),
            denied_tools: HashSet::new(),
            connection: uuid::Uuid::new_v4().to_string(),
            forms: HashMap::new(),
            live_messages: work.live_messages,
            accepting_messages: work.accepting_messages,
            in_prompt: false,
            steering: false,
        }
    }

    /// Whether a live message may go out now as a `session/prompt`: between
    /// prompts while background tools run, or into an open prompt the
    /// harness steers.
    fn can_accept_live_message(
        &self,
        deferred: Option<&DeferredEnd>,
        cancelled: bool,
        prompts_open: usize,
    ) -> bool {
        !cancelled
            && match deferred {
                Some(DeferredEnd::WaitingForTools(_) | DeferredEnd::AwaitingWakeup(_)) => true,
                Some(DeferredEnd::StreamingWakeup(_)) => false,
                None => self.steering && prompts_open > 0,
            }
    }

    fn close_live_messages(&mut self) {
        self.accepting_messages.store(false, Ordering::SeqCst);
        self.live_messages.close();
        while let Ok(live_message) = self.live_messages.try_recv() {
            let _ = live_message.delivered.send(false);
        }
    }

    fn has_open_background_tools(&self) -> bool {
        self.translate.has_open_background_tools(&self.denied_tools)
    }

    async fn run_first(
        &mut self,
        cx: &ConnectionTo<Agent>,
        failure: &Failure,
    ) -> Result<Option<(Session, Vec<SessionConfigOption>, AcpSessionRecord)>, ()> {
        let mut interrupts =
            std::mem::replace(&mut self.interrupts, tokio::sync::mpsc::channel(1).1);
        // An interrupt before the prompt is sent skips the prompt.
        let ready = tokio::select! {
            biased;
            Some(()) = interrupts.recv() => Ok(None),
            ready = self.setup(cx) => ready.map(Some),
        };
        self.interrupts = interrupts;
        let ready = match ready {
            Ok(Some(ready)) => ready,
            Ok(None) => {
                let finished = self.finish(StopReason::Cancelled, None, None, None, false);
                let _ = self.out.messages.send(Message::Done(Ok(finished)));
                return Ok(None);
            }
            Err(error) => {
                let error = failure.get().cloned().unwrap_or(error);
                let _ = self.out.messages.send(Message::Done(Err(error)));
                return Err(());
            }
        };
        let Ready {
            mut session,
            mut options,
            mut record,
            reset,
            resumed,
            in_prompt,
            send_in_prompt_instructions,
            had_previous_instructions,
        } = ready;
        self.in_prompt = in_prompt;
        let mut text = self.plan.prompt.clone();
        if !resumed {
            let resolved_context = match &self.plan.fresh_context {
                Some(context) => Some(context.clone()),
                None => match &self.plan.history_loader {
                    Some(loader) => match loader() {
                        Ok(history) => {
                            let earlier = crate::attachments::history_attachments(&history);
                            fresh_context(&history, &earlier, self.plan.history_budget)
                        }
                        Err(error) => {
                            let _ = self.out.messages.send(Message::Done(Err(error.message)));
                            return Err(());
                        }
                    },
                    None => None,
                },
            };
            if let Some(context) = resolved_context {
                text = format!("{context}\n\n---\n\n{text}");
            }
        }
        // Without a system-prompt channel, send instructions on a fresh session
        // and only resend on the turn where instructions actually change.
        if let Some(instructions) = self
            .plan
            .instructions
            .as_ref()
            .filter(|_| self.in_prompt && send_in_prompt_instructions)
        {
            text = prepend_instructions(text, instructions, had_previous_instructions);
        }
        let _ = self.out.messages.send(Message::Prompted);
        if let Err(error) = session
            .send_prompt(text)
            .map_err(|error| format!("session/prompt failed: {}", describe(&error)))
        {
            self.emit_session_established(&record, resumed);
            let error = failure.get().cloned().unwrap_or(error);
            let _ = self.out.messages.send(Message::Done(Err(error)));
            return Err(());
        }
        if self.in_prompt && send_in_prompt_instructions {
            record.instructions_sha256 = self.plan.instructions_sha256.clone();
        }
        self.emit_session_established(&record, resumed);
        let result = self
            .prompt(&mut session, &mut options, record.clone(), reset)
            .await
            .map_err(|error| failure.get().cloned().unwrap_or(error));
        self.close_live_messages();
        if result.is_err() {
            self.expire_forms();
        }
        let keep = result
            .as_ref()
            .is_ok_and(|finished| !finished.forced && finished.record.is_some());
        let _ = self.out.messages.send(Message::Done(result));
        Ok(keep.then_some((session, options, record)))
    }

    async fn run_next(
        &mut self,
        work: PromptWork,
        buffered: Vec<Dispatch>,
        session: &mut Session,
        options: &mut Vec<SessionConfigOption>,
        record: &mut AcpSessionRecord,
        failure: &Failure,
    ) -> bool {
        self.close_live_messages();
        self.expire_forms();
        self.plan = work.plan;
        self.out = work.out;
        self.interrupts = work.interrupts;
        self.answered = work.answered;
        self.live_messages = work.live_messages;
        self.accepting_messages = work.accepting_messages;
        self.translate.begin_turn(&self.denied_tools);
        self.denied_tools.clear();

        if self.interrupts.try_recv().is_ok() {
            let finished = self.finish(
                StopReason::Cancelled,
                None,
                Some(record.clone()),
                None,
                false,
            );
            let _ = self.out.messages.send(Message::Done(Ok(finished)));
            return true;
        }
        self.plan.acknowledge(options);
        if let Err(error) = self.select(session, options).await {
            let error = failure.get().cloned().unwrap_or(error);
            let _ = self.out.messages.send(Message::Done(Err(error)));
            return false;
        }
        let had_previous_instructions = record.instructions_sha256.is_some();
        let instructions_changed = record.instructions_sha256 != self.plan.instructions_sha256;
        let mut text = self.plan.prompt.clone();
        if let Some(instructions) = self
            .plan
            .instructions
            .as_ref()
            .filter(|_| self.in_prompt && instructions_changed)
        {
            text = prepend_instructions(text, instructions, had_previous_instructions);
        }
        let _ = self.out.messages.send(Message::Prompted);
        if let Err(error) = session
            .send_prompt(text)
            .map_err(|error| format!("session/prompt failed: {}", describe(&error)))
        {
            let error = failure.get().cloned().unwrap_or(error);
            let _ = self.out.messages.send(Message::Done(Err(error)));
            return false;
        }
        if self.in_prompt && instructions_changed {
            record.instructions_sha256 = self.plan.instructions_sha256.clone();
        }
        self.emit_session_established(record, true);
        let result = self
            .prompt_with_initial(session, options, record.clone(), None, None, buffered)
            .await
            .map_err(|error| failure.get().cloned().unwrap_or(error));
        self.close_live_messages();
        if result.is_err() {
            self.expire_forms();
        }
        let keep = result
            .as_ref()
            .is_ok_and(|finished| !finished.forced && finished.record.is_some());
        let _ = self.out.messages.send(Message::Done(result));
        keep
    }

    async fn run_continuation(
        &mut self,
        work: ContinuationWork,
        buffered: Vec<Dispatch>,
        session: &mut Session,
        options: &mut Vec<SessionConfigOption>,
        record: &AcpSessionRecord,
        failure: &Failure,
    ) -> bool {
        self.close_live_messages();
        self.expire_forms();
        self.out = work.out;
        self.interrupts = work.interrupts;
        self.answered = work.answered;
        self.live_messages = work.live_messages;
        self.accepting_messages = work.accepting_messages;
        self.translate.begin_turn(&self.denied_tools);
        self.denied_tools.clear();

        self.out.event(self.translate.event(
            TurnStreamEventKind::Other(ACP_SESSION_ESTABLISHED.into()),
            ACP_SESSION_ESTABLISHED,
            |event| {
                event.details = Some(json!(record));
                event.status = Some("resumed".into());
            },
        ));
        let initial_deferred = Some(DeferredEnd::StreamingWakeup(
            Instant::now() + POST_WAKEUP_IN_PROGRESS_IDLE,
        ));
        let result = self
            .prompt_with_initial(
                session,
                options,
                record.clone(),
                None,
                initial_deferred,
                buffered,
            )
            .await
            .map_err(|error| failure.get().cloned().unwrap_or(error));
        self.close_live_messages();
        if result.is_err() {
            self.expire_forms();
        }
        let keep = result
            .as_ref()
            .is_ok_and(|finished| !finished.forced && finished.record.is_some());
        let _ = self.out.messages.send(Message::Done(result));
        keep
    }

    /// Services notifications and requests while parked idle between turns so
    /// the harness stays healthy and stdout never stalls.
    async fn handle_idle_raw_dispatch(
        &mut self,
        dispatch: Dispatch,
        options: &mut Vec<SessionConfigOption>,
    ) -> Result<(), String> {
        let dispatch = match dispatch {
            Dispatch::Request(request, responder) if request.method() == "elicitation/create" => {
                let error = agent_client_protocol::Error::new(
                    ErrorCode::INVALID_REQUEST,
                    "no active turn to answer elicitation",
                );
                let _ = responder.respond_with_error(error);
                return Ok(());
            }
            // No one to ask between turns, and the policy must not answer it.
            Dispatch::Request(request, responder)
                if request.method() == "session/request_permission"
                    && self.translate.antigravity
                    && acp_antigravity::is_interaction(request.params()) =>
            {
                let _ = responder.respond(acp_antigravity::interaction_reply(
                    &Value::Null,
                    &FormReply::Cancel,
                ));
                return Ok(());
            }
            dispatch => dispatch,
        };
        let policy = self.plan.policy;
        let (translate, plan, denied_tools) =
            (&mut self.translate, &self.plan, &mut self.denied_tools);
        MatchDispatch::new(dispatch)
            .if_notification(async |notification: SessionNotification| {
                if let SessionUpdate::ConfigOptionUpdate(update) = &notification.update {
                    *options = update.config_options.clone();
                    plan.acknowledge(options);
                }
                let _ = translate.update(notification.update);
                Ok(())
            })
            .await
            .if_request(async |request: RequestPermissionRequest, responder| {
                let (response, _, denied) = permission(&request, policy);
                if denied {
                    denied_tools.insert(request.tool_call.tool_call_id.0.to_string());
                }
                responder.respond(response)
            })
            .await
            .otherwise_ignore()
            .map_err(|error| format!("malformed message from the harness: {}", describe(&error)))
    }

    /// Initializes, then resumes, loads or creates the session and applies
    /// the required selections.
    async fn setup(&mut self, cx: &ConnectionTo<Agent>) -> Result<Ready, String> {
        let id = self.plan.harness_id.clone();
        let capabilities = if self.plan.allow_questions {
            ClientCapabilities::new().elicitation(
                ElicitationCapabilities::new().form(ElicitationFormCapabilities::new()),
            )
        } else {
            ClientCapabilities::new()
        };
        let init = answered(
            "initialize",
            cx.send_request(
                InitializeRequest::new(ProtocolVersion::V1)
                    .client_info(Implementation::new("spark", env!("CARGO_PKG_VERSION")))
                    .client_capabilities(capabilities),
            )
            .block_task(),
        )
        .await?
        .map_err(|error| format!("initialize failed: {}", describe(&error)))?;
        if init.protocol_version != ProtocolVersion::V1 {
            return Err(format!(
                "the harness negotiated ACP protocol version {}, but Spark speaks version 1",
                init.protocol_version.as_u16()
            ));
        }
        self.steering = acp_antigravity::steers_mid_turn(init.agent_info.as_ref());
        self.translate.antigravity = acp_antigravity::is_antigravity(init.agent_info.as_ref());
        let capabilities = init.agent_capabilities;
        // Without a channel, ACP system prompts or Antigravity's `_meta`
        // append, the instructions lead the first prompt of each fresh
        // session instead.
        let unchanneled = self.plan.instructions.is_some()
            && !self.plan.channel_rendered
            && capabilities.session_capabilities.system_prompt.is_none();
        let append =
            unchanneled && acp_antigravity::appends_system_prompt(capabilities.meta.as_ref());
        let in_prompt = unchanneled && !append;
        let system_prompt = self
            .plan
            .instructions
            .as_ref()
            .filter(|_| {
                !self.plan.channel_rendered
                    && capabilities.session_capabilities.system_prompt.is_some()
            })
            .map(|text| SystemPrompt::new(vec![ContentBlock::from(text.clone())]));
        let meta = self
            .plan
            .instructions
            .as_deref()
            .filter(|_| append)
            .map(acp_antigravity::system_prompt_meta);

        let current = AcpSessionRecord {
            harness: id.clone(),
            session_id: String::new(),
            cwd: self.plan.cwd.to_string_lossy().into_owned(),
            configuration_generation: self.plan.generation.clone(),
            instructions_sha256: self.plan.instructions_sha256.clone(),
        };
        let mut reset = None;
        let mut restored = None;
        if let Some(saved) = &self.plan.saved {
            let restore = if !saved.continues_as(&current, in_prompt || append) {
                Err("its harness, work area, configuration or instructions changed".to_string())
            } else if capabilities.session_capabilities.resume.is_some() {
                let request = ResumeSessionRequest::new(saved.session_id.clone(), &self.plan.cwd)
                    .system_prompt(system_prompt.clone())
                    .meta(meta.clone());
                match answered(
                    "session/resume",
                    cx.resume_session_from(request).block_task().start_session(),
                )
                .await?
                {
                    Ok(SessionSetup {
                        session, response, ..
                    }) => Ok((session, response.config_options.unwrap_or_default())),
                    Err(error) => Err(reset_reason(&error, "resume")?),
                }
            } else if capabilities.load_session {
                let request = LoadSessionRequest::new(saved.session_id.clone(), &self.plan.cwd)
                    .system_prompt(system_prompt.clone())
                    .meta(meta.clone());
                match answered(
                    "session/load",
                    cx.load_session_from(request).block_task().start_session(),
                )
                .await?
                {
                    Ok(SessionSetup {
                        mut session,
                        response,
                        ..
                    }) => {
                        // Replay arrived before the response: none of it is new.
                        while session.read_update().now_or_never().is_some() {}
                        Ok((session, response.config_options.unwrap_or_default()))
                    }
                    Err(error) => Err(reset_reason(&error, "load")?),
                }
            } else {
                Err("the harness cannot resume or load sessions".to_string())
            };
            match restore {
                Ok(setup) => restored = Some(setup),
                Err(reason) => {
                    let message = format!(
                        "ACP harness {id} could not continue session {}: {reason}; started a fresh session",
                        saved.session_id
                    );
                    self.out.event(self.translate.event(
                        TurnStreamEventKind::Other("continuity_reset".into()),
                        "continuity_reset",
                        |event| {
                            event.message = Some(message.clone());
                            event.error_code = Some("thread_resume_failure".into());
                        },
                    ));
                    reset = Some(message);
                }
            }
        }
        let resumed = restored.is_some();
        let (session, mut options) = match restored {
            Some(setup) => setup,
            None => {
                let request = NewSessionRequest::new(&self.plan.cwd)
                    .system_prompt(system_prompt.clone())
                    .meta(meta);
                answered(
                    "session/new",
                    cx.build_session_from(request).block_task().start_session(),
                )
                .await?
                .map(
                    |SessionSetup {
                         session, response, ..
                     }| {
                        (session, response.config_options.unwrap_or_default())
                    },
                )
                .map_err(|error| setup_error(&error, "session/new"))?
            }
        };
        let prior_instructions_sha256 = self
            .plan
            .saved
            .as_ref()
            .filter(|_| resumed)
            .and_then(|saved| saved.instructions_sha256.clone());
        let send_in_prompt_instructions =
            in_prompt && (!resumed || prior_instructions_sha256 != current.instructions_sha256);
        let had_previous_instructions = resumed && prior_instructions_sha256.is_some();
        let record = AcpSessionRecord {
            session_id: session.session_id().0.to_string(),
            instructions_sha256: if in_prompt {
                prior_instructions_sha256
            } else {
                current.instructions_sha256.clone()
            },
            ..current
        };
        self.translate.session_id = Some(record.session_id.clone());

        self.plan.acknowledge(&options);
        if let Err(error) = self.select(&session, &mut options).await {
            self.emit_session_established(&record, resumed);
            return Err(error);
        }
        Ok(Ready {
            session,
            options,
            record,
            reset,
            resumed,
            in_prompt,
            send_in_prompt_instructions,
            had_previous_instructions,
        })
    }

    fn emit_session_established(&self, record: &AcpSessionRecord, resumed: bool) {
        self.out.event(self.translate.event(
            TurnStreamEventKind::Other(ACP_SESSION_ESTABLISHED.into()),
            ACP_SESSION_ESTABLISHED,
            |event| {
                event.details = Some(json!(record));
                event.status = Some(if resumed { "resumed" } else { "new" }.into());
            },
        ));
    }

    /// Applies each required selection against the harness's current options,
    /// using the full state each acknowledgement returns.
    async fn select(
        &mut self,
        session: &Session,
        options: &mut Vec<SessionConfigOption>,
    ) -> Result<(), String> {
        if self.plan.harness_default_model
            && options.iter().any(|option| {
                option.category == Some(SessionConfigOptionCategory::Model)
                    && matches!(option.kind, SessionConfigKind::Select(_))
            })
        {
            return Err(format!(
                "the harness offers a choice of model, so {ACP_HARNESS_DEFAULT_MODEL:?} cannot be used; select a model"
            ));
        }
        let mut chosen = BTreeMap::<String, String>::new();
        for (selector, value) in self.plan.selections.clone() {
            let Some(option) = options.iter().find(|option| match &selector {
                Selector::Category(category, _) => option.category.as_ref() == Some(category),
                Selector::Id(id, _) => option.id.0.as_ref() == id,
            }) else {
                // A non-choice harness that revealed this exact active model
                // through shared discovery already runs it without set_config_option.
                if matches!(
                    &selector,
                    Selector::Category(SessionConfigOptionCategory::Model, _)
                ) {
                    let (harness_id, harness, inheritance, cwd) = (
                        self.plan.harness_id.clone(),
                        self.plan.harness.clone(),
                        self.plan.inheritance,
                        self.plan.cwd.clone(),
                    );
                    let discovery = tokio::task::spawn_blocking({
                        let harness_id = harness_id.clone();
                        move || discover_cached(&harness_id, &harness, inheritance, &cwd)
                    })
                    .await
                    .map_err(|error| format!("ACP discovery task failed: {error}"))?;
                    if discovery.setup_status != "ready" {
                        return Err(probe_error(&harness_id, &discovery));
                    }
                    if discovery.revealed_model() == Some(value.as_str()) {
                        continue;
                    }
                }
                return Err(match &selector {
                    Selector::Category(_, label) => format!(
                        "the harness offers no {label} selection, so {label} {value:?} cannot be applied"
                    ),
                    Selector::Id(id, source) => {
                        format!("the harness offers no config option {id:?} {source}")
                    }
                });
            };
            let config_id = option.id.0.to_string();
            let SessionConfigKind::Select(select) = &option.kind else {
                return Err(format!(
                    "config option {config_id:?} is not a select option"
                ));
            };
            let offered: Vec<&str> = match &select.options {
                SessionConfigSelectOptions::Ungrouped(options) => options
                    .iter()
                    .map(|option| option.value.0.as_ref())
                    .collect(),
                SessionConfigSelectOptions::Grouped(groups) => groups
                    .iter()
                    .flat_map(|group| &group.options)
                    .map(|option| option.value.0.as_ref())
                    .collect(),
                _ => Vec::new(),
            };
            if !offered.contains(&value.as_str()) {
                return Err(format!(
                    "config option {config_id:?} does not offer the value {value:?}; it offers {offered:?}. Choose one of those for this chat or flow step, or run it on another harness"
                ));
            }
            if let Some(previous) = chosen
                .get(&config_id)
                .filter(|previous| **previous != value)
            {
                return Err(format!(
                    "config option {config_id:?} is required as both {previous:?} and {value:?}"
                ));
            }
            if select.current_value.0.as_ref() != value {
                let request = session
                    .connection()
                    .send_request(SetSessionConfigOptionRequest::new(
                        session.session_id().clone(),
                        config_id.clone(),
                        SessionConfigOptionValue::value_id(value.clone()),
                    ))
                    .block_task();
                let response = answered("session/set_config_option", request)
                    .await?
                    .map_err(|error| {
                        format!(
                            "setting config option {config_id:?} failed: {}",
                            describe(&error)
                        )
                    })?;
                *options = response.config_options;
                self.plan.acknowledge(options);
            }
            chosen.insert(config_id, value);
        }
        // A later acknowledgement may change or drop an earlier selection;
        // the prompt runs only under the state every selection asked for.
        for (config_id, value) in &chosen {
            let current = options
                .iter()
                .find(|option| option.id.0.as_ref() == config_id)
                .and_then(|option| match &option.kind {
                    SessionConfigKind::Select(select) => Some(select.current_value.0.to_string()),
                    _ => None,
                });
            match current {
                Some(current) if current == *value => {}
                Some(current) => {
                    return Err(format!(
                        "config option {config_id:?} is {current:?} after the later selections, not the selected {value:?}"
                    ))
                }
                None => {
                    return Err(format!(
                        "the harness no longer offers config option {config_id:?} after the later selections, so {value:?} does not hold"
                    ))
                }
            }
        }
        Ok(())
    }

    /// Runs the primary prompt to its response, servicing updates, permission
    /// requests, forms and interrupts meanwhile. If `end_turn` arrives while a
    /// non-daemon tool call is still `in_progress`, stays open until the tool
    /// and any post-tool wakeup settle.
    async fn prompt(
        &mut self,
        session: &mut Session,
        options: &mut Vec<SessionConfigOption>,
        record: AcpSessionRecord,
        reset: Option<String>,
    ) -> Result<Finished, String> {
        self.prompt_with_initial(session, options, record, reset, None, Vec::new())
            .await
    }

    async fn handle_turn_raw_dispatch(
        &mut self,
        dispatch: Dispatch,
        options: &mut Vec<SessionConfigOption>,
        withdrawn: &mut FuturesUnordered<BoxFuture<'static, String>>,
    ) -> Result<Option<UpdateKind>, String> {
        let dispatch = match dispatch {
            Dispatch::Request(request, responder) if request.method() == "elicitation/create" => {
                if let Some((request_id, cancellation)) =
                    self.elicit(request.params(), responder, false)
                {
                    withdrawn.push(Box::pin(async move {
                        cancellation.cancelled().await;
                        request_id
                    }));
                }
                return Ok(None);
            }
            // A question for the user, not an approval the policy answers.
            Dispatch::Request(request, responder)
                if request.method() == "session/request_permission"
                    && self.translate.antigravity
                    && acp_antigravity::is_interaction(request.params()) =>
            {
                let params = acp_antigravity::interaction_form(request.params());
                if let Some((request_id, cancellation)) = self.elicit(&params, responder, true) {
                    withdrawn.push(Box::pin(async move {
                        cancellation.cancelled().await;
                        request_id
                    }));
                }
                return Ok(None);
            }
            dispatch => dispatch,
        };
        let (translate, out, plan, denied_tools) = (
            &mut self.translate,
            &self.out,
            &self.plan,
            &mut self.denied_tools,
        );
        let policy = plan.policy;
        let mut seen_kind = None;
        MatchDispatch::new(dispatch)
            .if_notification(async |notification: SessionNotification| {
                seen_kind = Some(update_kind(&notification.update));
                if let SessionUpdate::ConfigOptionUpdate(update) = &notification.update {
                    *options = update.config_options.clone();
                    plan.acknowledge(options);
                }
                for event in translate.update(notification.update) {
                    out.event(event);
                }
                Ok(())
            })
            .await
            .if_request(async |request: RequestPermissionRequest, responder| {
                let (response, refused, denied) = permission(&request, policy);
                if denied {
                    denied_tools.insert(request.tool_call.tool_call_id.0.to_string());
                }
                if let Some(message) = refused {
                    out.event(translate.event(
                        TurnStreamEventKind::Other("warning".into()),
                        "permission_policy_refused",
                        |event| event.message = Some(message.clone()),
                    ));
                    translate.log(message);
                }
                responder.respond(response)
            })
            .await
            .otherwise_ignore()
            .map_err(|error| format!("malformed message from the harness: {}", describe(&error)))?;
        Ok(seen_kind)
    }

    fn advance_deferred(&self, current: DeferredEnd, seen_kind: Option<UpdateKind>) -> DeferredEnd {
        advance_deferred_at(
            current,
            seen_kind,
            self.has_open_background_tools(),
            self.translate.has_open_assistant(),
            Instant::now(),
        )
    }

    async fn prompt_with_initial(
        &mut self,
        session: &mut Session,
        options: &mut Vec<SessionConfigOption>,
        record: AcpSessionRecord,
        reset: Option<String>,
        initial_deferred: Option<DeferredEnd>,
        buffered: Vec<Dispatch>,
    ) -> Result<Finished, String> {
        let connection = session.connection().clone();
        let session_id = session.session_id().clone();
        let mut cancelled = false;
        let mut cancel_deadline = None;
        // A continuation starts with no prompt of Spark's open.
        let mut prompts_open = usize::from(initial_deferred.is_none());
        // Each prompt's place in the order Spark sent them; the session
        // stream answers only the one prompt sent with none open.
        let mut sent: u64 = 0;
        let mut session_prompt: u64 = 0;
        // The answer that decides the turn, with its usage: the latest-sent
        // prompt's to answer without an error, so
        // a steering prompt's answer outranks the prompt it steered.
        let mut latest: Option<(u64, StopReason, Option<Value>)> = None;
        // Why the turn fails if no prompt answers without an error.
        let mut failure: Option<String> = None;
        // Answers to steering prompts, sent into an open prompt, with their
        // places, messages' IDs and the turn's messages they split.
        let (steered_tx, mut steered) = tokio::sync::mpsc::unbounded_channel::<(
            u64,
            String,
            Option<String>,
            Result<PromptResponse, agent_client_protocol::Error>,
        )>();
        let mut deferred = initial_deferred;
        let mut prompt_usage: Option<Value> = None;
        // When the harness was last heard from, or a question it asked was settled.
        let mut last_heard = Instant::now();
        // Forms the harness withdrew with `$/cancel_request`.
        let mut withdrawn = FuturesUnordered::<BoxFuture<'static, String>>::new();
        for dispatch in buffered {
            let seen_kind = self
                .handle_turn_raw_dispatch(dispatch, options, &mut withdrawn)
                .await?;
            if let Some(current) = deferred.take() {
                deferred = Some(self.advance_deferred(current, seen_kind));
            }
        }
        loop {
            self.accepting_messages.store(
                self.can_accept_live_message(deferred.as_ref(), cancelled, prompts_open),
                Ordering::SeqCst,
            );
            // Paused, like the silence deadline, while a question waits on the user.
            let deferred_deadline = deferred
                .as_ref()
                .filter(|_| !cancelled && self.forms.is_empty())
                .and_then(DeferredEnd::deadline);
            // Paused while a question waits on the user.
            let silence_deadline =
                (prompts_open > 0 && deferred.is_none() && !cancelled && self.forms.is_empty())
                    .then(|| last_heard + PROMPT_SILENCE_LIMIT);
            // Whether a prompt answered in this pass.
            let mut answered = false;
            tokio::select! {
                // Updates first: a steering prompt's answer is queued after
                // every update the harness sent before it.
                biased;
                update = session.read_update() => match update {
                    Ok(SessionMessage::Message(dispatch)) => {
                        last_heard = Instant::now();
                        let seen_kind = self
                            .handle_turn_raw_dispatch(dispatch.into_raw(), options, &mut withdrawn)
                            .await?;
                        if let Some(current) = deferred.take() {
                            if cancelled {
                                deferred = Some(current);
                                if !self.has_open_background_tools() {
                                    return Ok(self.finish(
                                        StopReason::Cancelled,
                                        prompt_usage,
                                        Some(record),
                                        reset,
                                        false,
                                    ));
                                }
                            } else {
                                deferred = Some(self.advance_deferred(current, seen_kind));
                            }
                        }
                    }
                    Ok(SessionMessage::PromptResponse(response)) => {
                        prompts_open = prompts_open.saturating_sub(1);
                        last_heard = Instant::now();
                        answered = true;
                        match response {
                            Ok(response) => {
                                self.prompt_answered(session_prompt, response, &mut latest, cancelled)
                            }
                            // The cancelled prompt ended with its process.
                            Err(_) if cancelled => {
                                return Ok(self.finish(StopReason::Cancelled, None, Some(record), reset, true));
                            }
                            // Fails the turn only if no steering prompt answers.
                            Err(error) => {
                                let error = format!("session/prompt failed: {}", describe(&error));
                                self.translate.log(error.clone());
                                failure = Some(error);
                            }
                        }
                    }
                    Ok(_) => {}
                    // The connection closed under a cancel.
                    Err(_) if cancelled => {
                        return Ok(self.finish(StopReason::Cancelled, None, Some(record), reset, true));
                    }
                    Err(error) => return Err(describe(&error)),
                },
                Some((place, message_id, splits, response)) = steered.recv() => {
                    prompts_open = prompts_open.saturating_sub(1);
                    last_heard = Instant::now();
                    answered = true;
                    match response {
                        Ok(response) => {
                            self.prompt_answered(place, response, &mut latest, cancelled);
                        }
                        // A steering prompt the harness failed for the cancel
                        // ends the turn cancelled, whatever answered before.
                        Err(_) if cancelled => {
                            self.translate.steer_refused(splits.as_deref());
                            return Ok(self.finish(StopReason::Cancelled, None, Some(record), reset, true));
                        }
                        Err(error) => {
                            self.translate.steer_refused(splits.as_deref());
                            let error = describe(&error);
                            // Shown failed where it was sent.
                            let message = format!("Not delivered: the harness refused it: {error}");
                            self.out.event(self.translate.event(
                                TurnStreamEventKind::Other("user_message_not_delivered".into()),
                                "user_message_not_delivered",
                                |event| {
                                    event.source.item_id = Some(message_id);
                                    event.message = Some(message);
                                },
                            ));
                            let error = format!("session/prompt failed: {error}");
                            self.translate.log(error.clone());
                            failure = Some(error);
                        }
                    }
                }
                Some(answer) = self.answered.recv() => {
                    self.deliver(answer);
                    last_heard = Instant::now();
                    if let Some(current) = deferred.take() {
                        deferred = Some(self.rearm_deferred(current));
                    }
                }
                Some(live_message) = self.live_messages.recv() => {
                    // Into an open prompt it steers, without `session/cancel`,
                    // so running subagents and background commands survive.
                    let accepted = if self.can_accept_live_message(deferred.as_ref(), cancelled, prompts_open) {
                        sent += 1;
                        let place = sent;
                        let sent = if prompts_open == 0 {
                            // Between prompts every message so far is commentary.
                            for event in self.translate.close(false) {
                                self.out.event(event);
                            }
                            // The answered prompt's usage is not the new one's.
                            (session_prompt, latest, failure, prompt_usage) =
                                (place, None, None, None);
                            session.send_prompt(live_message.message.clone())
                        } else {
                            let splits = self.translate.steer_sent();
                            let (steered_tx, message_id, refused_splits) = (
                                steered_tx.clone(),
                                live_message.message_id.clone(),
                                splits.clone(),
                            );
                            let result = connection
                                .send_request(PromptRequest::new(
                                    session_id.clone(),
                                    vec![live_message.message.clone().into()],
                                ))
                                .on_receiving_result(move |result| async move {
                                    let _ = steered_tx.send((place, message_id, refused_splits, result));
                                    Ok(())
                                });
                            if result.is_err() {
                                self.translate.steer_refused(splits.as_deref());
                            }
                            result
                        };
                        match sent {
                            Ok(()) => {
                                prompts_open += 1;
                                last_heard = Instant::now();
                                self.out.event(self.translate.event(
                                    TurnStreamEventKind::Other("user_message_delivered".into()),
                                    "user_message_delivered",
                                    |event| {
                                        event.source.item_id = Some(live_message.message_id);
                                        event.message = Some(live_message.message);
                                        event.status = Some("delivered".into());
                                    },
                                ));
                                deferred = None;
                                true
                            }
                            Err(_) => false,
                        }
                    } else {
                        false
                    };
                    let _ = live_message.delivered.send(accepted);
                }
                Some(request_id) = withdrawn.next(), if !withdrawn.is_empty() => {
                    // Dropping the responder sends the cancelled request's error.
                    if let Some(PendingForm { request, .. }) = self.forms.remove(&request_id) {
                        self.expired(request);
                    }
                    last_heard = Instant::now();
                    if let Some(current) = deferred.take() {
                        deferred = Some(self.rearm_deferred(current));
                    }
                }
                Some(()) = self.interrupts.recv(), if !cancelled => {
                    cancelled = true;
                    self.expire_forms();
                    if deferred.is_some() {
                        let _ = connection.send_notification(CancelNotification::new(session_id.clone()));
                        if !self.has_open_background_tools() {
                            return Ok(self.finish(
                                StopReason::Cancelled,
                                prompt_usage,
                                Some(record),
                                reset,
                                false,
                            ));
                        }
                        cancel_deadline = Some(Instant::now() + CANCEL_GRACE);
                    } else {
                        cancel_deadline = Some(Instant::now() + CANCEL_GRACE);
                        connection
                            .send_notification(CancelNotification::new(session_id.clone()))
                            .map_err(|error| format!("session/cancel failed: {}", describe(&error)))?;
                    }
                }
                () = sleep_until(deferred_deadline) => {
                    if matches!(deferred, Some(DeferredEnd::WaitingForTools(_))) {
                        for event in self.translate.abandon_background_tools(&self.denied_tools) {
                            self.out.event(event);
                        }
                        let message = format!(
                            "ACP harness {} reported nothing for {}s while background tools were still running, so the turn ended without their results",
                            self.plan.harness_id,
                            BACKGROUND_SILENCE_LIMIT.as_secs()
                        );
                        self.out.event(self.translate.event(
                            TurnStreamEventKind::Other("warning".into()),
                            "background_wait_timeout",
                            |event| event.message = Some(message.clone()),
                        ));
                        self.translate.log(message);
                    }
                    return Ok(self.finish(
                        StopReason::EndTurn,
                        prompt_usage,
                        Some(record),
                        reset,
                        false,
                    ));
                }
                () = sleep_until(silence_deadline) => {
                    return Err(format!(
                        "the harness reported nothing for {}s while its prompt was open, so Spark stopped waiting",
                        PROMPT_SILENCE_LIMIT.as_secs()
                    ));
                }
                // A cancel the harness never settled ends the turn with its process.
                () = sleep_until(cancel_deadline) => {
                    self.stop.stop();
                    return Ok(self.finish(
                        StopReason::Cancelled,
                        prompt_usage,
                        Some(record),
                        reset,
                        true,
                    ));
                }
            }
            // The turn ends when its last open prompt answers.
            if !answered || prompts_open > 0 {
                continue;
            }
            let Some((_, stop_reason, usage)) = latest.take() else {
                return Err(failure
                    .take()
                    .unwrap_or_else(|| "session/prompt failed".into()));
            };
            prompt_usage = usage;
            if stop_reason == StopReason::EndTurn && !cancelled && self.has_open_background_tools()
            {
                // Keep the turn open while harness-owned background tools
                // finish; any message so far is commentary.
                for event in self.translate.close(false) {
                    self.out.event(event);
                }
                deferred = Some(DeferredEnd::WaitingForTools(
                    Instant::now() + BACKGROUND_SILENCE_LIMIT,
                ));
                continue;
            }
            return Ok(self.finish(stop_reason, prompt_usage, Some(record), reset, false));
        }
    }

    /// Keeps the answer, and reports its usage, when it decides the turn over
    /// the one kept: a cancellation the user asked for, else the later-sent
    /// prompt's, whatever order they arrive in. An outranked answer's usage
    /// is never reported, so it cannot replace the deciding answer's.
    fn prompt_answered(
        &mut self,
        place: u64,
        response: PromptResponse,
        latest: &mut Option<(u64, StopReason, Option<Value>)>,
        cancelled: bool,
    ) {
        let rank =
            |place: u64, stop: StopReason| (cancelled && stop == StopReason::Cancelled, place);
        if latest
            .as_ref()
            .is_none_or(|(kept, stop, _)| rank(*kept, *stop) < rank(place, response.stop_reason))
        {
            let reported = response.usage.as_ref().map(spark_usage);
            if let Some(reported) = &reported {
                self.out.event(self.translate.event(
                    TurnStreamEventKind::TokenUsageUpdated,
                    "prompt_usage",
                    |event| event.token_usage = Some(reported.clone()),
                ));
            }
            *latest = Some((place, response.stop_reason, reported));
        }
    }

    /// A deferred end re-armed once the user settles a question the harness
    /// asked, which paused it: the harness now acts on the answer.
    fn rearm_deferred(&self, current: DeferredEnd) -> DeferredEnd {
        self.advance_deferred(current, Some(UpdateKind::Progress))
    }

    /// Asks the user a harness's form as a pending question [`answer`] replies
    /// to. Returns the pending form's Spark request ID and its cancellation, or
    /// `None` when the request was refused: only form mode is advertised, and a
    /// schema Spark cannot show fails explicitly rather than in part.
    /// `permission` forms ask an Antigravity `interaction_` question, in
    /// `elicitation/create` params, and are answered with the chosen option.
    fn elicit(
        &mut self,
        params: &Value,
        responder: Responder<Value, Raw>,
        permission: bool,
    ) -> Option<(String, agent_client_protocol::RequestCancellation)> {
        let refuse = |responder: Responder<Value, Raw>, message: String| {
            let error = agent_client_protocol::Error::new(ErrorCode::INVALID_PARAMS, message);
            let _ = responder.respond_with_error(error);
        };
        if !self.plan.allow_questions {
            refuse(
                responder,
                "No one can answer questions during this turn. Proceed on your best judgment and state the assumptions you made."
                    .into(),
            );
            return None;
        }
        if params["mode"] != "form" {
            refuse(responder, "Spark supports only form elicitation".into());
            return None;
        }
        let schema = &params["requestedSchema"];
        if let Err(reason) = spark_common::forms::check_schema(schema) {
            let message = format!(
                "ACP harness {} asked for a form Spark cannot show: {reason}",
                self.plan.harness_id
            );
            self.out.event(self.translate.event(
                TurnStreamEventKind::Other("warning".into()),
                "elicitation_unsupported",
                |event| event.message = Some(message.clone()),
            ));
            self.translate.log(message.clone());
            refuse(responder, message);
            return None;
        }
        let request_id = format!("acp-form-{}", uuid::Uuid::new_v4());
        // The form names its Spark request ID, so a person sees which request they answer.
        let form = json!({
            "request_id": request_id,
            "harness": HarnessIdentity::Acp(self.plan.harness_id.clone()).selector(),
            "harness_label": self.plan.harness_label,
            "message": params["message"],
            "schema": schema,
        });
        let request = json!({"request_id": request_id, "questions": [], "form": form});
        let correlation = json!({
            "connection": self.connection,
            "session_id": params["sessionId"],
            "tool_call_id": params["toolCallId"],
            "rpc_request_id": responder.raw_id(),
        });
        self.out.event(self.translate.event(
            TurnStreamEventKind::RequestUserInputRequested,
            "elicitation_requested",
            |event| {
                event.request_user_input = Some(request.clone());
                event.source.item_id = Some(request_id.clone());
                event.details = Some(correlation);
            },
        ));
        let cancellation = responder.cancellation();
        self.forms.insert(
            request_id.clone(),
            PendingForm {
                responder,
                request,
                permission,
            },
        );
        Some((request_id, cancellation))
    }

    /// Sends a reply to its pending form. A reply for no pending form, being
    /// stale or a duplicate, is refused and changes nothing.
    fn deliver(&mut self, answer: FormAnswer) {
        let FormAnswer {
            request_id,
            reply,
            delivered,
        } = answer;
        let Some(form) = self.forms.remove(&request_id) else {
            let _ = delivered.send(false);
            return;
        };
        let reply = form.reply(&reply);
        let sent = form.responder.respond(reply).is_ok();
        let _ = delivered.send(sent);
    }

    /// Cancels every pending form with the harness and expires its question.
    fn expire_forms(&mut self) {
        for (_, form) in std::mem::take(&mut self.forms) {
            let cancel = form.reply(&FormReply::Cancel);
            let PendingForm {
                responder, request, ..
            } = form;
            let _ = responder.respond(cancel);
            self.expired(request);
        }
    }

    /// Reports a form that can no longer be answered.
    fn expired(&mut self, mut request: Value) {
        request["status"] = json!("expired");
        let request_id = request["request_id"].as_str().map(str::to_string);
        self.out.event(self.translate.event(
            TurnStreamEventKind::RequestUserInputRequested,
            "elicitation_expired",
            |event| {
                event.request_user_input = Some(request);
                event.source.item_id = request_id;
                event.status = Some("expired".into());
            },
        ));
    }

    fn finish(
        &mut self,
        stop_reason: StopReason,
        usage: Option<Value>,
        record: Option<AcpSessionRecord>,
        reset: Option<String>,
        forced: bool,
    ) -> Finished {
        self.expire_forms();
        let end_turn = stop_reason == StopReason::EndTurn;
        for event in self.translate.close(end_turn) {
            self.out.event(event);
        }
        // Only an answered prompt completes here; the caller settles any other end.
        if end_turn {
            self.out.event(self.translate.event(
                TurnStreamEventKind::TurnCompleted,
                "prompt_response",
                |event| event.status = Some(stop_label(&stop_reason)),
            ));
        }
        Finished {
            final_text: self.translate.last_assistant.clone().filter(|_| end_turn),
            stop_reason,
            usage,
            record,
            in_prompt: self.in_prompt,
            reset,
            forced,
            logs: std::mem::take(&mut self.translate.logs),
        }
    }
}

/// The stop reason's wire name, such as `end_turn`.
pub fn stop_label(reason: &StopReason) -> String {
    serde_json::to_value(reason)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_else(|| format!("{reason:?}"))
}

/// Why a rejected restore resets continuity; a login requirement is a setup
/// failure instead.
fn reset_reason(error: &agent_client_protocol::Error, method: &str) -> Result<String, String> {
    if is_auth_error(error) {
        return Err(setup_error(error, method));
    }
    Ok(format!(
        "session/{method} was rejected: {}",
        describe(error)
    ))
}

/// What the harness said when it asked to be signed in, without the
/// protocol's error code.
fn auth_error(error: &agent_client_protocol::Error) -> String {
    match &error.data {
        Some(data) => format!(
            "the agent needs you to sign in. It said: {}: {data}",
            error.message
        ),
        None => format!("the agent needs you to sign in. It said: {}", error.message),
    }
}

fn setup_error(error: &agent_client_protocol::Error, method: &str) -> String {
    if is_auth_error(error) {
        format!(
            "{}. Sign in from Settings > Models & accounts > Agent harnesses, then retry",
            auth_error(error)
        )
    } else {
        format!("{method} failed: {}", describe(error))
    }
}

/// `request`'s answer, or an error once a setup request goes unanswered for
/// [`STARTUP_TIMEOUT`], so a hung harness fails the turn instead of hanging it.
async fn answered<T>(
    method: &str,
    request: impl std::future::Future<Output = T>,
) -> Result<T, String> {
    tokio::time::timeout(STARTUP_TIMEOUT, request)
        .await
        .map_err(|_| {
            format!(
                "{method} got no answer within {}s, so the harness looks hung",
                STARTUP_TIMEOUT.as_secs()
            )
        })
}

/// The policy's answer: an offered option of the allowed (or, for `deny`,
/// rejecting) kinds, else the cancellation outcome with a diagnostic, and
/// whether permission was denied/cancelled.
fn permission(
    request: &RequestPermissionRequest,
    policy: AcpPermissionPolicy,
) -> (RequestPermissionResponse, Option<String>, bool) {
    let kinds = match policy {
        AcpPermissionPolicy::Allow => [
            PermissionOptionKind::AllowOnce,
            PermissionOptionKind::AllowAlways,
        ],
        AcpPermissionPolicy::Deny => [
            PermissionOptionKind::RejectOnce,
            PermissionOptionKind::RejectAlways,
        ],
    };
    let chosen = kinds.iter().find_map(|kind| {
        request
            .options
            .iter()
            .find(|option| option.kind == *kind)
            .map(|option| option.option_id.clone())
    });
    match chosen {
        Some(option_id) => (
            RequestPermissionResponse::new(RequestPermissionOutcome::Selected(
                SelectedPermissionOutcome::new(option_id),
            )),
            None,
            policy == AcpPermissionPolicy::Deny,
        ),
        None => (
            RequestPermissionResponse::new(RequestPermissionOutcome::Cancelled),
            Some(format!(
                "permission request for tool call {} offered no option the {} policy accepts; answered cancelled",
                request.tool_call.tool_call_id.0,
                match policy {
                    AcpPermissionPolicy::Allow => "allow",
                    AcpPermissionPolicy::Deny => "deny",
                }
            )),
            true,
        ),
    }
}

// ---- event translation ---------------------------------------------------

/// An assistant or reasoning message being streamed.
struct Open {
    channel: TurnStreamChannel,
    item_id: String,
    /// Whether `item_id` is the agent's own message id.
    named: bool,
    text: String,
    /// Steers sent into the turn while this unnamed message was open and not
    /// yet refused: its next chunk starts a new message, as an accepted
    /// steer's answer cannot be told from the steered prompt's, and it is
    /// never the turn's final answer.
    // ponytail: a chunk handled before a refusal that preceded it still
    // splits, as for an accepted steer; nothing is lost or repeated.
    split_on_steers: usize,
}

/// Maps session updates onto Spark's turn events, accumulating each
/// message's text and every tool call's state.
struct Translate {
    harness: String,
    session_id: Option<String>,
    /// The message each agent is streaming: the turn's own under `None`, a
    /// subagent's under its call id.
    open: BTreeMap<Option<String>, Open>,
    last_assistant: Option<String>,
    tool_calls: BTreeMap<String, Value>,
    /// The call that spawned each subagent conversation an agent such as
    /// Antigravity reports; that subagent's calls are `<conversation>:<call>`.
    subagent_conversations: BTreeMap<String, String>,
    /// The tool each call recognized as a subagent invoked, such as
    /// `invoke_subagent`, whatever a later title says.
    subagent_calls: HashMap<String, String>,
    /// Antigravity `update_steps` calls, shown as the plan they carry rather
    /// than as tool calls. Kept across turns, as a checklist can outlive one.
    // ponytail: one ID per checklist for a warm session's life; prune on
    // completion if sessions grow very long.
    plan_calls: HashSet<String>,
    /// Antigravity blank-title placeholder tool calls not yet emitted so a
    /// late-named `update_steps` leaves no stray tool row.
    deferred_tool_calls: HashSet<String>,
    /// The harness is Antigravity, whose extensions apply only to it.
    antigravity: bool,
    items: u64,
    logs: Vec<AgentRawLogLine>,
}

fn is_in_progress_tool(raw: &Value) -> bool {
    matches!(
        raw["status"].as_str(),
        Some("in_progress" | "inProgress" | "running")
    )
}

/// Whether a call's work may outlive `end_turn`: a running tool, or an
/// Antigravity `schedule` whose wake is still to come.
fn is_open_tool(raw: &Value, antigravity: bool) -> bool {
    is_in_progress_tool(raw) || (antigravity && acp_antigravity::is_open_schedule(raw))
}

impl Translate {
    fn new(harness: &str) -> Self {
        Self {
            harness: harness.to_string(),
            session_id: None,
            open: BTreeMap::new(),
            last_assistant: None,
            tool_calls: BTreeMap::new(),
            subagent_conversations: BTreeMap::new(),
            subagent_calls: HashMap::new(),
            plan_calls: HashSet::new(),
            deferred_tool_calls: HashSet::new(),
            antigravity: false,
            items: 0,
            logs: Vec::new(),
        }
    }

    /// The subagent call a tool call runs under: from its `_meta`, or from
    /// the subagent conversation its id is scoped to.
    fn parent_call_id(&self, id: &str, raw: &Value) -> Option<String> {
        meta_parent_call_id(&raw["_meta"]).or_else(|| {
            self.subagent_conversations
                .iter()
                .find(|(conversation, _)| {
                    id.strip_prefix(conversation.as_str())
                        .is_some_and(|rest| rest.starts_with(':'))
                })
                .map(|(_, call_id)| call_id.clone())
        })
    }

    /// A tool call's event; a subagent call that reports its conversation
    /// becomes the parent of that conversation's calls.
    fn tool_call_event(&mut self, id: &str, started: bool) -> TurnStreamEvent {
        // An MCP tool is never a subagent, even one first taken for it.
        if acp_antigravity::is_mcp_tool_call(&self.tool_calls[id]) {
            self.subagent_calls.remove(id);
            self.subagent_conversations.retain(|_, call| call != id);
        }
        let event = self.tool_event(id, started);
        let is_subagent = event
            .tool_call
            .as_ref()
            .is_some_and(|call| call["kind"] == "subagent");
        if is_subagent {
            let name = event
                .tool_call
                .as_ref()
                .and_then(|call| call["name"].as_str());
            if let Some(name) = name {
                self.subagent_calls
                    .entry(id.to_string())
                    .or_insert_with(|| name.to_string());
            }
            let swarm = self.antigravity && name == Some("swarm");
            if let Some(conversation) = reported_conversation_id(&self.tool_calls[id], swarm) {
                self.subagent_conversations
                    .insert(conversation, id.to_string());
            }
        }
        event
    }

    /// A `<uuid>:<call>` call's conversation belongs to the subagent call its
    /// metadata names, replacing any earlier binding. A conversation nothing
    /// names yet belongs to the turn's one `invoke_subagent` call outside it
    /// no conversation names, if there is exactly one; with several it stays
    /// unparented rather than guessed.
    fn bind_conversation(&mut self, id: &str) {
        let (Some((conversation, _)), Some(raw)) = (id.split_once(':'), self.tool_calls.get(id))
        else {
            return;
        };
        if uuid::Uuid::try_parse(conversation).is_err() {
            return;
        }
        if let Some(parent) = meta_parent_call_id(&raw["_meta"]) {
            if self.subagent_calls.contains_key(&parent)
                && !parent.starts_with(&format!("{conversation}:"))
            {
                self.subagent_conversations
                    .insert(conversation.to_string(), parent);
            }
            return;
        }
        if self.subagent_conversations.contains_key(conversation) {
            return;
        }
        let mut unmapped = self.subagent_calls.iter().filter_map(|(call, name)| {
            // A call in the conversation cannot be the call that runs it.
            (name == "invoke_subagent"
                && !call.starts_with(&format!("{conversation}:"))
                && self.tool_calls.contains_key(call)
                && !self
                    .subagent_conversations
                    .values()
                    .any(|bound| bound == call))
            .then_some(call)
        });
        if let (Some(call), None) = (unmapped.next(), unmapped.next()) {
            self.subagent_conversations
                .insert(conversation.to_string(), call.clone());
        }
    }

    /// Resets per-turn state before another prompt on the same live session,
    /// keeping only still-open tool calls (such as long-lived daemons) the
    /// last turn neither denied nor left an unstarted placeholder.
    fn begin_turn(&mut self, denied: &HashSet<String>) {
        self.open.clear();
        self.last_assistant = None;
        self.logs.clear();
        let (antigravity, deferred) = (self.antigravity, &self.deferred_tool_calls);
        self.tool_calls.retain(|id, raw| {
            !denied.contains(id) && !deferred.contains(id) && is_open_tool(raw, antigravity)
        });
        self.deferred_tool_calls.clear();
        let tool_calls = &self.tool_calls;
        self.subagent_calls
            .retain(|id, _| tool_calls.contains_key(id));
    }

    /// The started, non-daemon, non-denied tool calls still open.
    fn open_background_tools<'a>(
        &'a self,
        denied: &'a HashSet<String>,
    ) -> impl Iterator<Item = &'a String> + 'a {
        self.tool_calls.iter().filter_map(move |(id, raw)| {
            (!denied.contains(id)
                && !self.deferred_tool_calls.contains(id)
                && is_open_tool(raw, self.antigravity)
                && raw["rawInput"]["IsDaemon"].as_bool() != Some(true))
            .then_some(id)
        })
    }

    fn has_open_background_tools(&self, denied: &HashSet<String>) -> bool {
        self.open_background_tools(denied).next().is_some()
    }

    /// Fails the open background tools the harness stopped reporting, so
    /// they never hold a later turn on the same session.
    fn abandon_background_tools(&mut self, denied: &HashSet<String>) -> Vec<TurnStreamEvent> {
        let ids = self
            .open_background_tools(denied)
            .cloned()
            .collect::<Vec<_>>();
        ids.iter()
            .map(|id| {
                self.tool_calls.get_mut(id).expect("an open call")["status"] = json!("failed");
                self.tool_call_event(id, false)
            })
            .collect()
    }

    /// Whether an assistant answer message is currently open and uninterrupted.
    fn has_open_assistant(&self) -> bool {
        self.open
            .get(&None)
            .is_some_and(|open| open.channel == TurnStreamChannel::Assistant)
    }

    fn event(
        &self,
        kind: TurnStreamEventKind,
        raw_kind: &str,
        fill: impl FnOnce(&mut TurnStreamEvent),
    ) -> TurnStreamEvent {
        let mut event = TurnStreamEvent {
            kind,
            channel: None,
            source: TurnStreamSource {
                backend: Some(ACP_BACKEND.to_string()),
                session_id: Some(self.harness.clone()),
                app_thread_id: self.session_id.clone(),
                raw_kind: Some(raw_kind.to_string()),
                ..TurnStreamSource::default()
            },
            content_delta: None,
            message: None,
            tool_call: None,
            request_user_input: None,
            token_usage: None,
            error: None,
            error_code: None,
            details: None,
            phase: None,
            status: None,
        };
        fill(&mut event);
        event
    }

    fn log(&mut self, line: String) {
        if self.logs.len() < MAX_LOG_LINES {
            let mut line = line;
            if line.len() > MAX_LOG_LINE_BYTES {
                let mut end = MAX_LOG_LINE_BYTES;
                while !line.is_char_boundary(end) {
                    end -= 1;
                }
                line.truncate(end);
            }
            self.logs.push(AgentRawLogLine {
                direction: "diagnostic".into(),
                line,
            });
        }
    }

    fn update(&mut self, update: SessionUpdate) -> Vec<TurnStreamEvent> {
        match update {
            SessionUpdate::AgentMessageChunk(chunk) => {
                self.chunk(TurnStreamChannel::Assistant, chunk)
            }
            SessionUpdate::AgentThoughtChunk(chunk) => {
                self.chunk(TurnStreamChannel::Reasoning, chunk)
            }
            SessionUpdate::ToolCall(call) => {
                let id = call.tool_call_id.0.to_string();
                let raw = serde_json::to_value(&call).unwrap_or_default();
                if self.antigravity && acp_antigravity::is_update_steps(&raw) {
                    self.plan_calls.insert(id);
                    return self.steps_plan(&raw);
                }
                self.tool_calls.insert(id.clone(), raw);
                if self.antigravity && is_blank_antigravity_placeholder(&self.tool_calls[&id]) {
                    self.deferred_tool_calls.insert(id);
                    return Vec::new();
                }
                self.bind_conversation(&id);
                let parent = self.parent_call_id(&id, &self.tool_calls[&id]);
                let mut events = self.interrupt(&parent);
                events.push(self.tool_call_event(&id, true));
                events
            }
            SessionUpdate::ToolCallUpdate(update) => {
                let id = update.tool_call_id.0.to_string();
                // The update's fields and its `_meta`.
                let fields = serde_json::to_value(&update).unwrap_or_default();
                let was_deferred = self.deferred_tool_calls.contains(&id);
                let started = !self.tool_calls.contains_key(&id) || was_deferred;
                if self.plan_calls.contains(&id) {
                    return self.steps_plan(&fields);
                }
                let raw = self
                    .tool_calls
                    .entry(id.clone())
                    .or_insert_with(|| json!({"toolCallId": id}));
                if let (Some(raw), Some(fields)) = (raw.as_object_mut(), fields.as_object()) {
                    for (key, value) in fields {
                        match raw.get_mut(key) {
                            _ if value.is_null() => {}
                            // Metadata and input patch what is known, so an
                            // update never drops the call's name, parent or
                            // arguments.
                            Some(known) if key == "_meta" || key == "rawInput" => {
                                merge_json(known, value)
                            }
                            // An empty result never hides one already reported.
                            Some(known)
                                if (key == "rawOutput" || key == "content")
                                    && is_empty_output(value)
                                    && !is_empty_output(known) => {}
                            _ => {
                                raw.insert(key.clone(), value.clone());
                            }
                        }
                    }
                }
                if self.antigravity && acp_antigravity::is_update_steps(raw) {
                    self.deferred_tool_calls.remove(&id);
                    return self.steps_call(&id, started);
                }
                if was_deferred && is_blank_antigravity_placeholder(raw) {
                    return Vec::new();
                }
                self.deferred_tool_calls.remove(&id);
                let ended = matches!(raw["status"].as_str(), Some("completed" | "failed"));
                self.bind_conversation(&id);
                let parent = self.parent_call_id(&id, &self.tool_calls[&id]);
                let mut events = self.interrupt(&parent);
                // A finished subagent call ends its agent's message.
                if ended {
                    events.extend(self.close_open(&Some(id.clone()), false));
                }
                events.push(self.tool_call_event(&id, started));
                events
            }
            SessionUpdate::Plan(plan) => self.plan(&plan.entries),
            SessionUpdate::UsageUpdate(usage) => {
                // Context occupancy and session cost, never request consumption.
                let details = serde_json::to_value(&usage).unwrap_or_default();
                vec![self.event(
                    TurnStreamEventKind::Other("context_usage_updated".into()),
                    "usage_update",
                    |event| event.details = Some(details),
                )]
            }
            other => {
                let line = serde_json::to_string(&other).unwrap_or_default();
                self.log(format!("session/update not translated: {line}"));
                Vec::new()
            }
        }
    }

    fn plan(&mut self, entries: &[PlanEntry]) -> Vec<TurnStreamEvent> {
        let mut events = self.interrupt(&None);
        let entries = serde_json::to_value(entries).unwrap_or_default();
        events.push(self.event(
            TurnStreamEventKind::Other("plan_updated".into()),
            "plan",
            |event| event.details = Some(json!({"entries": entries})),
        ));
        events
    }

    /// Moves a call an update shows is `update_steps` from the tool calls to
    /// the plan calls, with the plan it carries. A row already shown for it
    /// is closed rather than left running.
    fn steps_call(&mut self, id: &str, started: bool) -> Vec<TurnStreamEvent> {
        let mut events = Vec::new();
        if !started {
            self.tool_calls.get_mut(id).expect("a known call")["status"] = json!("completed");
            events.push(self.tool_event(id, false));
        }
        let raw = self.tool_calls.remove(id).expect("a known call");
        self.plan_calls.insert(id.to_string());
        events.extend(self.steps_plan(&raw));
        events
    }

    /// The plan an `update_steps` call or update carries, if it carries steps.
    fn steps_plan(&mut self, raw: &Value) -> Vec<TurnStreamEvent> {
        match acp_antigravity::plan_entries(&raw["rawInput"]) {
            Some(entries) => self.plan(&entries),
            None => Vec::new(),
        }
    }

    fn chunk(&mut self, channel: TurnStreamChannel, chunk: ContentChunk) -> Vec<TurnStreamEvent> {
        let ContentBlock::Text(text) = chunk.content else {
            self.log("non-text message content not translated".into());
            return Vec::new();
        };
        let message_id = chunk.message_id.map(|id| id.0.to_string());
        let parent = chunk
            .meta
            .map(Value::Object)
            .and_then(|meta| meta_parent_call_id(&meta));
        let mut events = Vec::new();
        // A new channel, a new message id or a pending steer starts a new
        // message.
        if self.open.get(&parent).is_some_and(|open| {
            open.channel != channel
                || message_id
                    .as_ref()
                    .is_some_and(|id| !open.named || *id != open.item_id)
                || open.split_on_steers > 0
        }) {
            events = self.close_open(&parent, false);
        }
        let open = self.open.entry(parent.clone()).or_insert_with(|| {
            self.items += 1;
            Open {
                channel: channel.clone(),
                named: message_id.is_some(),
                item_id: message_id.unwrap_or_else(|| format!("message-{}", self.items)),
                text: String::new(),
                split_on_steers: 0,
            }
        });
        open.text.push_str(&text.text);
        let item_id = open.item_id.clone();
        events.push(self.event(
            TurnStreamEventKind::ContentDelta,
            "message_chunk",
            |event| {
                event.channel = Some(channel);
                event.content_delta = Some(text.text.clone());
                event.source.item_id = Some(item_id);
                event.source.parent_call_id = parent;
            },
        ));
        events
    }

    /// Completes the agent's open message a tool call or plan interrupts. A
    /// message the agent named continues around them until its id changes.
    fn interrupt(&mut self, parent: &Option<String>) -> Vec<TurnStreamEvent> {
        match self.open.get(parent) {
            Some(open) if open.named => Vec::new(),
            _ => self.close_open(parent, false),
        }
    }

    /// Notes a steer sent into the turn: the turn's own unnamed message, if
    /// open, ends at its next chunk unless the steer is refused first. A
    /// named message ends when its id changes, and subagents' messages
    /// stream on. Returns the message it splits.
    fn steer_sent(&mut self) -> Option<String> {
        let open = self.open.get_mut(&None)?;
        if open.named {
            return None;
        }
        open.split_on_steers += 1;
        Some(open.item_id.clone())
    }

    /// A steer that was not sent or was refused no longer ends the message it
    /// split, `splits`, if that is still open; a later message is a later
    /// steer's to split.
    fn steer_refused(&mut self, splits: Option<&str>) {
        if let Some(open) = self.open.get_mut(&None) {
            if splits == Some(open.item_id.as_str()) {
                open.split_on_steers = open.split_on_steers.saturating_sub(1);
            }
        }
    }

    /// Completes every open message; the turn's own assistant message that
    /// ends the turn is its final answer.
    fn close(&mut self, final_answer: bool) -> Vec<TurnStreamEvent> {
        let parents = self.open.keys().cloned().collect::<Vec<_>>();
        parents
            .iter()
            .flat_map(|parent| self.close_open(parent, final_answer && parent.is_none()))
            .collect()
    }

    /// Completes one agent's open message. Only the turn's own assistant
    /// text can become its reply.
    fn close_open(&mut self, parent: &Option<String>, final_answer: bool) -> Vec<TurnStreamEvent> {
        let Some(open) = self.open.remove(parent) else {
            return Vec::new();
        };
        // What a steer the harness took interrupted was progress, not the
        // answer, even if nothing follows it.
        let final_answer = final_answer && open.split_on_steers == 0;
        let is_assistant = open.channel == TurnStreamChannel::Assistant;
        if is_assistant && parent.is_none() {
            self.last_assistant = Some(open.text.clone());
        }
        vec![
            self.event(TurnStreamEventKind::ContentCompleted, "message", |event| {
                event.content_delta = Some(open.text.clone());
                event.message = Some(open.text);
                event.source.item_id = Some(open.item_id);
                event.source.parent_call_id = parent.clone();
                if is_assistant {
                    event.phase = Some(
                        if final_answer {
                            "final_answer"
                        } else {
                            "commentary"
                        }
                        .into(),
                    );
                }
                event.channel = Some(open.channel);
            }),
        ]
    }

    fn tool_event(&self, id: &str, started: bool) -> TurnStreamEvent {
        let raw = &self.tool_calls[id];
        let status = raw["status"].as_str().unwrap_or("pending").to_string();
        let raw_title = raw["title"].as_str().unwrap_or("tool");
        let is_execute = raw["kind"] == "execute";
        let command = raw["rawInput"]["command"]
            .as_str()
            .or_else(|| raw["rawInput"]["CommandLine"].as_str())
            .or_else(|| raw["rawInput"]["cmd"].as_str())
            .or_else(|| {
                is_execute
                    .then_some(raw_title)
                    .filter(|title| !title.trim().is_empty())
            });
        let title = if is_execute {
            raw["rawInput"]["toolSummary"]
                .as_str()
                .map(str::trim)
                .filter(|summary| !summary.is_empty())
                .or_else(|| {
                    raw_title
                        .lines()
                        .map(str::trim)
                        .find(|line| !line.is_empty())
                })
                .unwrap_or("tool")
                .to_string()
        } else {
            raw_title.to_string()
        };
        let meta = &raw["_meta"];
        let antigravity_subagent = acp_antigravity::subagent_tool(raw).filter(|_| self.antigravity);
        // A subagent call names its tool only in metadata for some agents,
        // and only in its title for Antigravity.
        let name = match (self.subagent_calls.get(id), antigravity_subagent) {
            (Some(name), _) => name.clone(),
            (None, Some(name)) => name.to_string(),
            (None, None) => [
                &raw["name"],
                &meta["claudeCode"]["toolName"],
                &meta["toolName"],
            ]
            .into_iter()
            .find_map(Value::as_str)
            .unwrap_or(&title)
            .to_string(),
        };
        let is_subagent = self.subagent_calls.contains_key(id)
            || antigravity_subagent.is_some()
            || (matches!(name.as_str(), "Agent" | "Task" | "invoke_subagent")
                && !acp_antigravity::is_mcp_tool_call(raw));
        let input_text = |key: &str| {
            raw["rawInput"][key]
                .as_str()
                .map(str::trim)
                .filter(|text| !text.is_empty())
        };
        let mut tool_call = json!({
            "id": id,
            "name": name,
            "title": title,
            "kind": if is_subagent { "subagent" } else if is_execute { "command_execution" } else { "dynamic_tool" },
            "acp_kind": raw["kind"].as_str().unwrap_or("other"),
            "status": status,
            "input": raw["rawInput"],
        });
        if is_subagent {
            // Agents name a subagent's fields differently, such as
            // Antigravity's `Role`, `TypeName` and `Task`.
            let fields: [(&str, &[&str]); 4] = [
                (
                    "title",
                    &["description", "Role", "role", "Description", "toolSummary"],
                ),
                (
                    "subagent_type",
                    &["subagent_type", "TypeName", "SubagentType", "agent_type"],
                ),
                ("prompt", &["prompt", "Prompt", "task", "Task"]),
                ("model", &["model", "Model"]),
            ];
            // An Antigravity swarm worker also has a `name` for a title, a
            // `brief` or `tasks` for a prompt, and reports the model it runs.
            let swarm = self.antigravity && name == "swarm";
            for (field, keys) in fields {
                let value = keys
                    .iter()
                    .find_map(|key| input_text(key))
                    .map(str::to_string)
                    .or_else(|| match field {
                        "title" if swarm => input_text("name").map(str::to_string),
                        "prompt" if swarm => acp_antigravity::swarm_brief(&raw["rawInput"]),
                        _ => None,
                    });
                if let Some(value) = value {
                    tool_call[field] = json!(value);
                }
            }
            if let Some(model) = raw["rawOutput"]["model"]
                .as_str()
                .map(str::trim)
                .filter(|model| swarm && !model.is_empty())
            {
                tool_call["model"] = json!(model);
            }
        } else if let Some(command) = command {
            tool_call["command"] = json!(command);
        }
        let parent = self.parent_call_id(id, raw);
        if let Some(parent) = &parent {
            tool_call["parent_call_id"] = json!(parent);
        }
        let paths = raw["locations"]
            .as_array()
            .map(|locations| {
                locations
                    .iter()
                    .filter_map(|l| l["path"].as_str())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if !paths.is_empty() {
            tool_call["file_paths"] = json!(paths);
        }
        // Agents such as Gemini CLI report results only as text content.
        let content = raw["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| item["content"]["text"].as_str())
            .collect::<Vec<_>>();
        let raw_output = &raw["rawOutput"];
        if !is_empty_output(raw_output) {
            tool_call["output"] = json!(raw_output_text(raw_output));
        } else if !content.is_empty() {
            tool_call["output"] = json!(content.join("\n"));
        }
        // A diff without its old text is a new file.
        let diffs = raw["content"].as_array().into_iter().flatten();
        let changes = diffs
            .filter(|item| item["type"] == "diff")
            .filter_map(|item| {
                let path = item["path"].as_str()?;
                let new = item["newText"].as_str()?;
                Some(match item["oldText"].as_str() {
                    Some(old) => FileChange::compare(path, old, new),
                    None => FileChange::new(path, None, prefixed(new, '+')),
                })
            })
            .collect();
        if let Some(changes) = file_changes::payload(changes) {
            tool_call["file_changes"] = changes;
        }
        let kind = match status.as_str() {
            "completed" => TurnStreamEventKind::ToolCallCompleted,
            "failed" => TurnStreamEventKind::ToolCallFailed,
            _ if started => TurnStreamEventKind::ToolCallStarted,
            _ => TurnStreamEventKind::ToolCallUpdated,
        };
        self.event(kind, "tool_call", |event| {
            event.tool_call = Some(tool_call);
            event.status = Some(status);
            event.source.item_id = Some(id.to_string());
            event.source.parent_call_id = parent;
        })
    }
}

/// Whether a tool's `rawOutput` or `content` reports nothing.
fn is_empty_output(value: &Value) -> bool {
    value.is_null() || *value == json!({}) || *value == "" || *value == json!([])
}

/// Whether an Antigravity `tool_call` is an empty blank-title placeholder
/// before the real tool name (which may be `Run update_steps`) arrives.
fn is_blank_antigravity_placeholder(raw: &Value) -> bool {
    raw["title"].as_str().is_none_or(|t| t.trim().is_empty())
        && (raw["kind"].is_null() || raw["kind"] == "other")
        && !matches!(raw["status"].as_str(), Some("completed" | "failed"))
        && is_empty_output(&raw["rawInput"])
        && is_empty_output(&raw["rawOutput"])
        && is_empty_output(&raw["content"])
        && raw["locations"].as_array().is_none_or(Vec::is_empty)
}

/// The subagent call an update's `_meta` places it under.
fn meta_parent_call_id(meta: &Value) -> Option<String> {
    [&meta["parent_tool_call_id"], &meta["parentToolUseId"]]
        .into_iter()
        .find_map(Value::as_str)
        .filter(|parent| !parent.trim().is_empty())
        .map(str::to_string)
}

/// Merges `patch` into `target` key by key through nested objects; a null
/// or empty object patch leaves any non-null known value.
fn merge_json(target: &mut Value, patch: &Value) {
    if patch.is_null()
        || (!target.is_null() && patch.as_object().is_some_and(serde_json::Map::is_empty))
    {
        return;
    }
    match (target.as_object_mut(), patch.as_object()) {
        (Some(target), Some(patch)) => {
            for (key, value) in patch.iter().filter(|(_, value)| !value.is_null()) {
                match target.get_mut(key) {
                    Some(existing) => merge_json(existing, value),
                    None => {
                        target.insert(key.clone(), value.clone());
                    }
                }
            }
        }
        _ => *target = patch.clone(),
    }
}

/// A tool's `rawOutput` as text, past any lone `output`, `result` or
/// `response` wrapper: a string as it is, the text blocks of a content
/// array (alone or under `content`) joined, anything else as indented JSON.
/// A wrapper beside other fields, such as an exit code, is shown whole.
fn raw_output_text(output: &Value) -> String {
    let mut output = output;
    while let Some([(key, inner)]) = output
        .as_object()
        .map(|object| object.iter().collect::<Vec<_>>())
        .as_deref()
    {
        if !matches!(key.as_str(), "output" | "result" | "response") {
            break;
        }
        output = inner;
    }
    if let Some(text) = output.as_str() {
        return text.to_string();
    }
    let texts = output
        .as_array()
        .or_else(|| output["content"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|block| block["text"].as_str().or(block["content"]["text"].as_str()))
        .collect::<Vec<_>>();
    if !texts.is_empty() {
        return texts.join("\n");
    }
    serde_json::to_string_pretty(output).unwrap_or_default()
}

/// The subagent conversation a call reports in its output or text content:
/// a `conversationId` (and, for an Antigravity swarm, `conversation_id`) field
/// anywhere in it, including in JSON text, alone or within prose.
fn reported_conversation_id(raw: &Value, allow_snake_case: bool) -> Option<String> {
    fn find(value: &Value, allow_snake_case: bool) -> Option<String> {
        match value {
            Value::String(text) => match serde_json::from_str::<Value>(text) {
                Ok(parsed) => (!parsed.is_string())
                    .then(|| find(&parsed, allow_snake_case))
                    .flatten(),
                // ponytail: tries each `{` in turn; only text naming a
                // conversationId is scanned, so the quadratic case stays rare.
                Err(_)
                    if text.contains("\"conversationId\"")
                        || (allow_snake_case && text.contains("\"conversation_id\"")) =>
                {
                    text.match_indices('{').find_map(|(start, _)| {
                        serde_json::Deserializer::from_str(&text[start..])
                            .into_iter::<Value>()
                            .next()?
                            .ok()
                            .as_ref()
                            .and_then(|parsed| find(parsed, allow_snake_case))
                    })
                }
                Err(_) => None,
            },
            Value::Array(items) => items.iter().find_map(|item| find(item, allow_snake_case)),
            Value::Object(object) => {
                let keys: &[&str] = if allow_snake_case {
                    &["conversationId", "conversation_id"]
                } else {
                    &["conversationId"]
                };
                keys.iter()
                    .find_map(|key| object.get(*key))
                    .and_then(Value::as_str)
                    .filter(|id| !id.trim().is_empty())
                    .map(str::to_string)
                    .or_else(|| {
                        object
                            .values()
                            .find_map(|item| find(item, allow_snake_case))
                    })
            }
            _ => None,
        }
    }
    find(&raw["rawOutput"], allow_snake_case).or_else(|| find(&raw["content"], allow_snake_case))
}

/// How long `agy -p /usage --output-format json` may take before Spark stops it.
const USAGE_TIMEOUT: Duration = Duration::from_secs(15);

/// Whether a registered ACP harness runs the Antigravity CLI (`agy`).
pub fn is_antigravity_harness(harness: &AcpHarness) -> bool {
    Path::new(&harness.executable)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .is_some_and(|stem| stem.eq_ignore_ascii_case("agy"))
}

/// The signed-in Antigravity account's plan limits, from `agy -p /usage --output-format json`.
/// The command makes no model call (`num_turns: 0`).
// ponytail: special case for Antigravity until ACP standardizes plan quota windows;
// an unknown response shape reports an error instead of a wrong number.
pub fn read_antigravity_usage(
    harness: &AcpHarness,
    inheritance: EnvironmentInheritancePolicy,
) -> Result<Vec<crate::UsageWindow>, String> {
    let mut command = harness_command(
        harness,
        inheritance,
        None,
        spark_path(harness, inheritance, &[]),
    );
    ensure_found(&command)
        .map_err(|error| format!("Could not launch {}: {error}", harness.executable))?;
    crate::process_env::configure_process_group(&mut command);
    command
        .args(["-p", "/usage", "--output-format", "json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = crate::process_env::spawn_process_group(command)
        .map_err(|error| format!("Could not launch {}: {error}", harness.executable))?;
    let group = child.id();
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(child.wait_with_output());
    });
    let output = match receiver.recv_timeout(USAGE_TIMEOUT) {
        Ok(Ok(output)) => output,
        Ok(Err(error)) => {
            return Err(format!("Could not read Antigravity usage: {error}"));
        }
        Err(_) => {
            crate::process_env::terminate_process_group(group, None);
            return Err(format!(
                "Antigravity did not report its usage within {}s.",
                USAGE_TIMEOUT.as_secs()
            ));
        }
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let trimmed_stdout = stdout.trim();
    if trimmed_stdout.is_empty() {
        let detail = stderr.trim();
        return Err(if detail.is_empty() {
            "Antigravity exited without reporting its usage.".into()
        } else {
            format!("Antigravity could not read usage: {detail}")
        });
    }
    let payload: Value = serde_json::from_str(trimmed_stdout).map_err(|_| {
        let detail = stderr.trim();
        if !output.status.success() && !detail.is_empty() {
            format!("Antigravity could not read usage: {detail}")
        } else {
            "Antigravity reported usage in an unknown format.".into()
        }
    })?;
    parse_antigravity_usage(&payload, stderr.trim())
}

fn parse_antigravity_usage(
    payload: &Value,
    stderr: &str,
) -> Result<Vec<crate::UsageWindow>, String> {
    if payload.get("status").and_then(Value::as_str) != Some("SUCCESS") {
        let message = payload
            .get("error")
            .and_then(|error| {
                error
                    .as_str()
                    .or_else(|| error.get("message").and_then(Value::as_str))
            })
            .or_else(|| payload.get("response").and_then(Value::as_str))
            .map(str::trim)
            .filter(|message| !message.is_empty())
            .or_else(|| (!stderr.is_empty()).then_some(stderr))
            .unwrap_or("unknown error");
        return Err(format!("Antigravity could not read usage: {message}"));
    }
    let invalid = || "Antigravity reported usage in an unknown format.".to_string();
    let groups = payload
        .pointer("/command/data/groups")
        .and_then(Value::as_array)
        .ok_or_else(invalid)?;
    let mut windows = Vec::new();
    for group in groups {
        let group_name = group
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .ok_or_else(invalid)?;
        let buckets = group
            .get("buckets")
            .and_then(Value::as_array)
            .ok_or_else(invalid)?;
        for bucket in buckets {
            let span = match bucket.get("window").and_then(Value::as_str).map(str::trim) {
                Some("weekly") => "Weekly".to_string(),
                Some(hours)
                    if hours.ends_with('h') && hours[..hours.len() - 1].parse::<u64>().is_ok() =>
                {
                    format!("{}-hour", &hours[..hours.len() - 1])
                }
                Some(other) if !other.is_empty() => {
                    let other = other.replace('_', " ");
                    let mut chars = other.chars();
                    chars.next().map_or(String::new(), |first| {
                        first.to_uppercase().chain(chars).collect()
                    })
                }
                _ => bucket
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .ok_or_else(invalid)?
                    .to_string(),
            };
            let remaining = bucket
                .get("remaining_fraction")
                .and_then(Value::as_f64)
                .filter(|value| value.is_finite())
                .ok_or_else(invalid)?;
            let resets_at = bucket
                .get("reset_time")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned);
            windows.push(crate::UsageWindow {
                label: format!("{span} · {group_name}"),
                used_percent: ((1.0 - remaining) * 100.0).clamp(0.0, 100.0),
                resets_at,
            });
        }
    }
    Ok(windows)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Settings offers a known harness only when a registration of it finds
    /// its program under the configured inheritance, as setup and launches
    /// do. An explicit path needs no PATH, and on Windows may omit `.exe`;
    /// Spark's own tool directory is on every PATH.
    #[test]
    fn program_found_follows_the_inheritance_policy() {
        let shell = if cfg!(windows) { "cmd" } else { "sh" };
        let harness = AcpHarness {
            name: String::new(),
            executable: shell.to_string(),
            args: Vec::new(),
            env: BTreeMap::new(),
            permission_policy: Default::default(),
            system_instructions: None,
        };
        for (inheritance, found) in [
            (EnvironmentInheritancePolicy::InheritAll, true),
            (EnvironmentInheritancePolicy::InheritCoreOnly, true),
            (EnvironmentInheritancePolicy::InheritNone, false),
        ] {
            assert_eq!(program_found(shell, inheritance), found, "{inheritance:?}");
            // A bare name launches exactly when Settings finds it, even where
            // the system would search a default path without PATH.
            let launch = ensure_found(&harness_command(&harness, inheritance, None, []));
            assert_eq!(launch.is_ok(), found, "{inheritance:?}");
            if let Err(error) = launch {
                assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
            }
        }
        let exe = std::env::current_exe().unwrap();
        // Spark's own tool directory leads every launch's PATH, so Settings
        // finds a bare name there even when nothing is inherited.
        assert!(program_found(
            exe.file_name().unwrap().to_str().unwrap(),
            EnvironmentInheritancePolicy::InheritNone
        ));
        let explicit = if cfg!(windows) {
            exe.with_extension("")
        } else {
            exe
        };
        assert!(program_found(
            explicit.to_str().unwrap(),
            EnvironmentInheritancePolicy::InheritNone
        ));
    }

    /// Elsewhere than Windows setup refuses only a bare name its child has
    /// no PATH for; a configured path launches as the system does, which says
    /// why a script without execute permission cannot start.
    #[cfg(unix)]
    #[test]
    fn unix_setup_leaves_a_configured_path_to_the_system() {
        let temp = tempfile::tempdir().unwrap();
        let script = temp.path().join("agent");
        std::fs::write(&script, "#!/bin/sh\n").unwrap();
        let setup = |executable: &str| {
            let harness = AcpHarness {
                name: String::new(),
                executable: executable.to_string(),
                args: Vec::new(),
                env: BTreeMap::new(),
                permission_policy: Default::default(),
                system_instructions: None,
            };
            discover(
                "agent",
                &harness,
                EnvironmentInheritancePolicy::InheritNone,
                temp.path(),
            )
        };

        let unrunnable = setup(script.to_str().unwrap());
        assert_eq!(unrunnable.setup_status, "unreachable");
        assert!(
            unrunnable
                .error
                .as_deref()
                .is_some_and(|error| error.contains("Permission denied")),
            "{:?}",
            unrunnable.error
        );
        let pathless = setup("sh");
        assert_eq!(
            pathless.setup_status, "not_installed",
            "{:?}",
            pathless.error
        );
    }

    #[test]
    fn deferred_end_uses_in_progress_idle_until_an_assistant_message_is_open() {
        let now = Instant::now();
        let streaming = DeferredEnd::StreamingWakeup(now);

        // Thoughts, plans, and completed tools keep the long in-progress bound.
        for kind in [UpdateKind::Progress, UpdateKind::Tool] {
            assert_eq!(
                advance_deferred_at(
                    DeferredEnd::StreamingWakeup(now),
                    Some(kind),
                    false,
                    false,
                    now
                ),
                DeferredEnd::StreamingWakeup(now + POST_WAKEUP_IN_PROGRESS_IDLE),
            );
        }

        // Usage updates without an open assistant answer do not shrink to the 2s settle window.
        assert_eq!(
            advance_deferred_at(streaming, Some(UpdateKind::Usage), false, false, now),
            DeferredEnd::StreamingWakeup(now + POST_WAKEUP_IN_PROGRESS_IDLE),
        );
        let awaiting = DeferredEnd::AwaitingWakeup(now + POST_TOOL_WAKEUP_WAIT);
        assert_eq!(
            advance_deferred_at(
                DeferredEnd::AwaitingWakeup(now + POST_TOOL_WAKEUP_WAIT),
                Some(UpdateKind::Usage),
                false,
                false,
                now
            ),
            awaiting,
        );

        // Once an assistant message is streaming, idle uses 15s and usage_update settles in 2s.
        assert_eq!(
            advance_deferred_at(
                DeferredEnd::StreamingWakeup(now),
                Some(UpdateKind::AssistantMessage),
                false,
                true,
                now
            ),
            DeferredEnd::StreamingWakeup(now + POST_WAKEUP_STREAM_IDLE),
        );
        assert_eq!(
            advance_deferred_at(
                DeferredEnd::StreamingWakeup(now),
                Some(UpdateKind::Usage),
                false,
                true,
                now
            ),
            DeferredEnd::StreamingWakeup(now + POST_WAKEUP_USAGE_SETTLE),
        );

        // Any open background tool always takes precedence.
        assert_eq!(
            advance_deferred_at(
                DeferredEnd::StreamingWakeup(now),
                Some(UpdateKind::Usage),
                true,
                true,
                now
            ),
            DeferredEnd::WaitingForTools(now + BACKGROUND_SILENCE_LIMIT),
        );
    }

    /// A probe and every live session request name the work area alike: its
    /// conventional canonical path, whatever spelling the caller used, and
    /// options a live session acknowledges reach the chooser asking under
    /// another spelling. A saved session continues in the same directory, and
    /// resets once the checkout path is replaced by a symlink to another one.
    /// The agent is a shell script.
    #[cfg(unix)]
    #[test]
    fn probe_and_live_sessions_send_one_conventional_work_area() {
        const AGENT: &str = r#"
log=$1
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$log"
  id=${line#*\"id\":}
  id=${id%%[,\}]*}
  IFS= read -r capabilities < "$2"
  case $line in
    *'"method":"initialize"'*) result="{\"protocolVersion\":1,\"agentCapabilities\":$capabilities}" ;;
    *'"method":"session/new"'*) result='{"sessionId":"shell-session","configOptions":[{"id":"model","name":"Model","type":"select","currentValue":"small","options":[{"value":"small","name":"Small"}]}]}' ;;
    *'"method":"session/resume"'* | *'"method":"session/load"'*) result='{}' ;;
    *'"method":"session/prompt"'*) result='{"stopReason":"end_turn"}' ;;
    *) continue ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"#;
        let temp = tempfile::tempdir().unwrap();
        let real = temp.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let alias = temp.path().join("alias");
        std::os::unix::fs::symlink(&real, &alias).unwrap();
        let cwd = spark_common::paths::canonicalize_clean(&real).unwrap();
        let (agent, log, capabilities) = (
            temp.path().join("agent.sh"),
            temp.path().join("acp.log"),
            temp.path().join("capabilities"),
        );
        std::fs::write(&agent, AGENT).unwrap();
        let harness = json!({
            "name": "Shell agent",
            "executable": "/bin/sh",
            "args": [agent, log, capabilities],
        });
        let request = |saved: Option<&AcpSessionRecord>| AgentTurnRequest {
            conversation_id: "work-area".to_string(),
            project_path: alias.to_string_lossy().into_owned(),
            prompt: "Hi.".to_string(),
            history: Vec::new(),
            provider: Some("acp:shell".to_string()),
            model: None,
            reasoning_effort: None,
            chat_mode: None,
            metadata: BTreeMap::from([
                (
                    "spark.execution.settings".to_string(),
                    json!({"configuration": {"agents": {"acp_harnesses": {"shell": harness}}}}),
                ),
                // A flow node's turn: nothing parks, so each turn launches anew.
                ("spark.runtime.run_id".to_string(), json!("run")),
            ])
            .into_iter()
            .chain(saved.map(AcpSessionRecord::to_metadata).unwrap_or_default())
            .collect(),
        };
        let run = |saved, agent_capabilities: &str| {
            std::fs::write(&capabilities, agent_capabilities).unwrap();
            run_turn(&request(saved), "shell", None)
                .map_err(|failure| failure.message)
                .unwrap()
        };

        std::fs::write(&capabilities, "{}").unwrap();
        let shell: AcpHarness = serde_json::from_value(harness.clone()).unwrap();
        discover("shell", &shell, Default::default(), &alias);
        let fresh = run(None, "{}").record.unwrap();
        assert_eq!(Path::new(&fresh.cwd), cwd);
        assert!(acknowledged_options(
            &alias,
            "shell",
            &launch_generation(&shell, Default::default())
        )
        .is_some());
        let resume = r#"{"sessionCapabilities":{"resume":{}}}"#;
        for agent_capabilities in [resume, r#"{"loadSession":true}"#] {
            let turn = run(Some(&fresh), agent_capabilities);
            assert!(turn.output.thread_resume_failure.is_none());
            assert_eq!(turn.record.as_ref(), Some(&fresh));
        }
        // The checkout becomes a symlink to another one: a fresh session.
        let other = temp.path().join("other");
        std::fs::create_dir(&other).unwrap();
        std::fs::remove_dir(&real).unwrap();
        std::os::unix::fs::symlink(&other, &real).unwrap();
        let other = spark_common::paths::canonicalize_clean(&other).unwrap();
        let moved = run(Some(&fresh), resume);
        assert!(moved.output.thread_resume_failure.is_some());
        assert_eq!(Path::new(&moved.record.unwrap().cwd), other);

        let sent = std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|message| {
                message["method"].as_str().is_some_and(|method| {
                    method.starts_with("session/") && method != "session/prompt"
                })
            })
            .map(|message| (message["method"].clone(), message["params"]["cwd"].clone()))
            .collect::<Vec<_>>();
        let expected = [
            ("session/new", &cwd),
            ("session/new", &cwd),
            ("session/resume", &cwd),
            ("session/load", &cwd),
            ("session/new", &other),
        ]
        .map(|(method, cwd)| (json!(method), json!(cwd)));
        assert_eq!(sent, expected);
    }

    #[cfg(unix)]
    #[test]
    fn acp_lazy_history_loader_skips_successful_resume_and_supplies_history_on_fresh_fallback() {
        use crate::agent::{AssistantTurn, UserTurn};
        use std::sync::atomic::{AtomicUsize, Ordering};

        const AGENT: &str = r#"
log=$1
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$log"
  id=${line#*\"id\":}
  id=${id%%[,\}]*}
  IFS= read -r capabilities < "$2"
  case $line in
    *'"method":"initialize"'*) result="{\"protocolVersion\":1,\"agentCapabilities\":$capabilities}" ;;
    *'"method":"session/new"'*) result='{"sessionId":"shell-session","configOptions":[]}' ;;
    *'"method":"session/resume"'*) result='{}' ;;
    *'"method":"session/prompt"'*) result='{"stopReason":"end_turn"}' ;;
    *) continue ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"#;
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let (agent, log, capabilities) = (
            temp.path().join("agent.sh"),
            temp.path().join("acp.log"),
            temp.path().join("capabilities"),
        );
        std::fs::write(&agent, AGENT).unwrap();
        let harness = json!({
            "name": "Shell agent",
            "executable": "/bin/sh",
            "args": [agent, log, capabilities],
        });
        let make_request = |saved: Option<&AcpSessionRecord>, prompt: &str| AgentTurnRequest {
            conversation_id: "lazy-acp".to_string(),
            project_path: project.to_string_lossy().into_owned(),
            prompt: prompt.to_string(),
            history: Vec::new(),
            provider: Some("acp:shell".to_string()),
            model: None,
            reasoning_effort: None,
            chat_mode: None,
            metadata: BTreeMap::from([
                (
                    "spark.execution.settings".to_string(),
                    json!({"configuration": {"agents": {"acp_harnesses": {"shell": harness}}}}),
                ),
                // Flow-node marker prevents pooling so every call runs a fresh process.
                ("spark.runtime.run_id".to_string(), json!("run")),
            ])
            .into_iter()
            .chain(saved.map(AcpSessionRecord::to_metadata).unwrap_or_default())
            .collect(),
        };

        // 1. Establish initial session.
        std::fs::write(&capabilities, "{}").unwrap();
        let initial = run_turn(&make_request(None, "First turn"), "shell", None)
            .map_err(|failure| failure.message)
            .unwrap();
        let saved = initial.record.expect("saved ACP session");

        // 2. Successful session/resume skips the lazy history loader.
        let resume_calls = Arc::new(AtomicUsize::new(0));
        let resume_counter = Arc::clone(&resume_calls);
        std::fs::write(&capabilities, r#"{"sessionCapabilities":{"resume":{}}}"#).unwrap();
        let resumed = run_turn_with_history_loader(
            &make_request(Some(&saved), "Resumed turn"),
            "shell",
            None,
            Some(Arc::new(move || {
                resume_counter.fetch_add(1, Ordering::SeqCst);
                Ok(vec![HistoryTurn::User(UserTurn::new("Should not load"))])
            })),
        )
        .map_err(|failure| failure.message)
        .unwrap();
        assert!(resumed.output.thread_resume_failure.is_none());
        assert_eq!(resume_calls.load(Ordering::SeqCst), 0);

        // 3. When the harness cannot resume (falls back to session/new in the
        //    same call), the lazy history loader runs once and populates
        //    fresh_context in the prompt sent to session/new.
        let fallback_calls = Arc::new(AtomicUsize::new(0));
        let fallback_counter = Arc::clone(&fallback_calls);
        std::fs::write(&capabilities, "{}").unwrap();
        let fallback = run_turn_with_history_loader(
            &make_request(Some(&saved), "Fallback turn"),
            "shell",
            None,
            Some(Arc::new(move || {
                fallback_counter.fetch_add(1, Ordering::SeqCst);
                Ok(vec![
                    HistoryTurn::User(UserTurn::new("Earlier user question")),
                    HistoryTurn::Assistant(AssistantTurn::new("Earlier assistant reply")),
                ])
            })),
        )
        .map_err(|failure| failure.message)
        .unwrap();
        assert!(fallback.output.thread_resume_failure.is_some());
        assert_eq!(fallback_calls.load(Ordering::SeqCst), 1);

        let prompts = std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|message| message["method"] == "session/prompt")
            .map(|message| message["params"]["prompt"].to_string())
            .collect::<Vec<_>>();
        assert_eq!(prompts.len(), 3, "{prompts:?}");
        assert!(!prompts[1].contains("Should not load"), "{}", prompts[1]);
        assert!(
            prompts[2].contains("Earlier user question")
                && prompts[2].contains("Earlier assistant reply")
                && prompts[2].contains("Fallback turn"),
            "fresh ACP fallback prompt must include lazily loaded history: {}",
            prompts[2]
        );
    }

    /// A harness that never answers `initialize`, or a required
    /// `session/set_config_option`, fails the turn once [`STARTUP_TIMEOUT`]
    /// passes; one silent through an open prompt fails it after
    /// [`PROMPT_SILENCE_LIMIT`]; and one silent after `end_turn` while
    /// background tools run settles the turn, with a warning and the tools
    /// failed, after [`BACKGROUND_SILENCE_LIMIT`], so they never hold the
    /// warm session's next turn. Each bound is short under unit tests. The
    /// agent is a shell script.
    #[cfg(unix)]
    #[test]
    fn a_hung_or_silent_harness_fails_or_settles_within_its_bounds() {
        const AGENT: &str = r#"
mode=$1
prompts=0
while IFS= read -r line; do
  [ "$mode" = hang ] && continue
  id=${line#*\"id\":}
  id=${id%%[,\}]*}
  case $line in
    *'"method":"initialize"'*) result='{"protocolVersion":1,"agentCapabilities":{}}' ;;
    *'"method":"session/new"'*)
      result='{"sessionId":"shell-session","configOptions":[{"id":"model","name":"Model","category":"model","type":"select","currentValue":"small","options":[{"value":"small","name":"Small"},{"value":"large","name":"Large"}]}]}' ;;
    *'"method":"session/prompt"'*)
      [ "$mode" = silent ] && continue
      prompts=$((prompts + 1))
      [ $prompts = 1 ] && printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"shell-session","update":{"sessionUpdate":"tool_call","toolCallId":"bg","title":"sleep","kind":"execute","status":"in_progress"}}}'
      result='{"stopReason":"end_turn"}' ;;
    *) continue ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"#;
        let temp = tempfile::tempdir().unwrap();
        let agent = temp.path().join("agent.sh");
        std::fs::write(&agent, AGENT).unwrap();
        let request = |mode: &str| {
            let harness =
                json!({"name": "Shell agent", "executable": "/bin/sh", "args": [&agent, mode]});
            AgentTurnRequest {
                conversation_id: format!("bounds-{mode}"),
                project_path: temp.path().to_string_lossy().into_owned(),
                prompt: "Hi.".to_string(),
                history: Vec::new(),
                provider: Some("acp:shell".to_string()),
                model: None,
                reasoning_effort: None,
                chat_mode: None,
                metadata: BTreeMap::from([
                    (
                        "spark.execution.settings".to_string(),
                        json!({"configuration": {"agents": {"acp_harnesses": {"shell": harness}}}}),
                    ),
                    ("spark.runtime.run_id".to_string(), json!("run")),
                ]),
            }
        };
        let timed = |request: &AgentTurnRequest| {
            let started = std::time::Instant::now();
            let result = run_turn(request, "shell", None).map_err(|failure| failure.message);
            (result, started.elapsed())
        };
        let run = |mode: &str| timed(&request(mode));

        let (hung, waited) = run("hang");
        let error = hung.err().unwrap();
        assert!(
            error.contains("initialize got no answer within 3s"),
            "{error}"
        );
        assert!(
            waited >= STARTUP_TIMEOUT && waited < STARTUP_TIMEOUT * 4,
            "{waited:?}"
        );

        let mut config = request("config");
        config.model = Some("large".to_string());
        let (unset, waited) = timed(&config);
        let error = unset.err().unwrap();
        assert!(
            error.contains("session/set_config_option got no answer within 3s"),
            "{error}"
        );
        assert!(
            waited >= STARTUP_TIMEOUT && waited < STARTUP_TIMEOUT * 4,
            "{waited:?}"
        );

        let (silent, waited) = run("silent");
        let error = silent.err().unwrap();
        assert!(
            error.contains("reported nothing for 2s while its prompt was open"),
            "{error}"
        );
        assert!(waited >= PROMPT_SILENCE_LIMIT, "{waited:?}");

        // A chat, so its session stays warm for the next turn.
        let mut chat = request("background");
        chat.metadata.remove("spark.runtime.run_id");
        let (held, waited) = timed(&chat);
        let turn = held.expect("a silent background wait settles");
        assert_eq!(turn.stop_reason, StopReason::EndTurn);
        assert!(waited >= BACKGROUND_SILENCE_LIMIT, "{waited:?}");
        let events = &turn.output.events;
        assert!(events.iter().any(|event| {
            event.source.raw_kind.as_deref() == Some("background_wait_timeout")
                && event.kind == TurnStreamEventKind::Other("warning".into())
        }));
        assert!(events.iter().any(|event| {
            event.kind == TurnStreamEventKind::ToolCallFailed
                && event
                    .tool_call
                    .as_ref()
                    .is_some_and(|call| call["id"] == "bg")
        }));
        // The warm session's next turn never waits on the expired tool,
        // which the harness never updates.
        chat.history = vec![
            HistoryTurn::User(crate::agent::UserTurn::new("Hi.")),
            HistoryTurn::Assistant(crate::agent::AssistantTurn::new("Hello.")),
        ];
        chat.metadata.extend(turn.record.unwrap().to_metadata());
        let (next, waited) = timed(&chat);
        assert_eq!(next.expect("warm turn").stop_reason, StopReason::EndTurn);
        assert!(waited < BACKGROUND_SILENCE_LIMIT, "{waited:?}");
        assert!(close_session(&chat.project_path, &chat.conversation_id));
    }

    /// Only a Windows `\\?\` prefix may differ between a saved session's
    /// work area and the current one; every other field must match (except
    /// `instructions_sha256` when `allow_instruction_update` is true).
    #[test]
    fn a_saved_session_continues_only_where_a_verbatim_prefix_differs() {
        let current = AcpSessionRecord {
            harness: "shell".into(),
            session_id: String::new(),
            cwd: r"C:\proj".into(),
            configuration_generation: "1".into(),
            instructions_sha256: Some("sha-a".into()),
        };
        let saved = |cwd: &str| AcpSessionRecord {
            session_id: "session".into(),
            cwd: cwd.into(),
            ..current.clone()
        };
        assert!(saved(r"C:\proj").continues_as(&current, false));
        assert!(saved(r"\\?\C:\proj").continues_as(&current, false));
        assert!(!saved(r"\\?\C:\other").continues_as(&current, false));
        let kept = AcpSessionRecord {
            cwd: r"\\?\C:\proj.".into(),
            ..current.clone()
        };
        assert!(saved(r"\\?\C:\proj.").continues_as(&kept, false));
        assert!(!saved(r"C:\proj.").continues_as(&kept, false));
        let regenerated = AcpSessionRecord {
            configuration_generation: "2".into(),
            ..current.clone()
        };
        assert!(!saved(r"\\?\C:\proj").continues_as(&regenerated, false));
        let updated_instructions = AcpSessionRecord {
            instructions_sha256: Some("sha-b".into()),
            ..current.clone()
        };
        assert!(!saved(r"C:\proj").continues_as(&updated_instructions, false));
        assert!(saved(r"C:\proj").continues_as(&updated_instructions, true));
    }

    #[test]
    fn fresh_context_keeps_newest_turns_within_budget_and_truncates_oversized_turn() {
        use crate::agent::{AssistantTurn, UserTurn};

        let history = vec![
            HistoryTurn::User(UserTurn::new(
                "turn-1 oldest ".to_string() + &"a".repeat(200),
            )),
            HistoryTurn::Assistant(AssistantTurn::new(
                "turn-2 middle ".to_string() + &"b".repeat(200),
            )),
            HistoryTurn::User(UserTurn::new(
                "turn-3 recent ".to_string() + &"c".repeat(200),
            )),
            HistoryTurn::Assistant(AssistantTurn::new(
                "turn-4 newest ".to_string() + &"d".repeat(200),
            )),
        ];

        // Fits cleanly: exact full format, no omission header.
        let full = fresh_context(&history, &[], MAX_FRESH_CONTEXT_BYTES).unwrap();
        assert!(full.contains("turn-1 oldest"));
        assert!(full.contains("turn-4 newest"));
        assert!(!full.contains("omitted"));

        // Tight budget: keeps the newest whole turns and drops oldest first.
        let bounded = fresh_context(&history, &[], 620).unwrap();
        assert!(bounded.len() <= 620, "bounded len was {}", bounded.len());
        assert!(bounded.contains("2 earlier turns omitted"), "{bounded}");
        assert!(!bounded.contains("turn-1 oldest"), "{bounded}");
        assert!(!bounded.contains("turn-2 middle"), "{bounded}");
        assert!(bounded.contains("turn-3 recent"), "{bounded}");
        assert!(bounded.contains("turn-4 newest"), "{bounded}");

        // Single newest turn exceeds budget: truncates on UTF-8 boundary cleanly.
        let huge = vec![
            HistoryTurn::User(UserTurn::new("old question")),
            HistoryTurn::Assistant(AssistantTurn::new("é".repeat(500))),
        ];
        let truncated = fresh_context(&huge, &[], 320).unwrap();
        assert!(
            truncated.len() <= 320,
            "truncated len was {}",
            truncated.len()
        );
        assert!(truncated.contains("1 earlier turn omitted"), "{truncated}");
        assert!(truncated.ends_with("\n[truncated]"), "{truncated}");

        // Tiny remaining budget: emits compact omission note without panicking.
        let tiny = fresh_context(&history, &[], 120).unwrap();
        assert!(tiny.contains("4 earlier turns omitted"), "{tiny}");
    }

    /// The program is the one the child's own `PATH` finds: `Path` is bound
    /// after `PATH` in a registration, a channel's binding comes last, and a
    /// relative entry resolves from the work area.
    #[cfg(windows)]
    #[test]
    fn a_windows_launch_names_the_program_on_the_path_its_child_receives() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = ["a", "b", "c"].map(|name| {
            let dir = temp.path().join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("agent.cmd"), "").unwrap();
            dir
        });
        let harness: AcpHarness = serde_json::from_value(json!({
            "name": "Agent",
            "executable": "agent",
            "env": {"PATH": dirs[0], "Path": dirs[1]},
        }))
        .unwrap();
        let launch = |bindings: Vec<(String, OsString)>| {
            let command = harness_command(
                &harness,
                EnvironmentInheritancePolicy::InheritNone,
                None,
                bindings,
            );
            let path = command
                .get_envs()
                .filter(|(key, _)| key.eq_ignore_ascii_case("PATH"))
                .filter_map(|(_, value)| value.map(std::ffi::OsStr::to_owned))
                .collect::<Vec<_>>();
            (command.get_program().to_owned(), path)
        };
        let named = |(program, path): (OsString, Vec<OsString>), dir: &Path| {
            assert!(
                program.eq_ignore_ascii_case(dir.join("agent.cmd")),
                "{program:?}"
            );
            assert_eq!(path, [dir.as_os_str()]);
        };

        named(launch(Vec::new()), dirs[1].as_path());
        named(
            launch(vec![("PATH".into(), dirs[2].clone().into())]),
            dirs[2].as_path(),
        );

        let project = temp.path().join("project");
        let bin = project.join("node_modules").join(".bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("agent.cmd"), "").unwrap();
        let local = AcpHarness {
            env: BTreeMap::from([("PATH".to_string(), r"node_modules\.bin".to_string())]),
            ..harness.clone()
        };
        let command = harness_command(
            &local,
            EnvironmentInheritancePolicy::InheritNone,
            Some(&project),
            [],
        );
        assert!(
            command
                .get_program()
                .eq_ignore_ascii_case(bin.join("agent.cmd")),
            "{:?}",
            command.get_program()
        );
    }
}
