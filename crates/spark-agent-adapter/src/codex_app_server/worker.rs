use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use serde_json::{json, Value};
use spark_common::events::{
    TurnStreamChannel, TurnStreamEvent, TurnStreamEventKind, TurnStreamSource,
};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::time::Instant;

use super::client::CodexAppServerTurnResult;
use super::controls::{SteerMessage, TurnStop};
use super::error::{overloaded, rpc_error, CodexAppServerError};
use super::events::{
    event, extract_turn_id, parse_jsonrpc_line, process_codex_app_server_message,
    process_subagent_thread_message, release_held_subagent_messages, settle_running_commands,
    CodexAppServerTurnState,
};
use super::json::{id_key, json_len, non_empty};
use super::trace::{lock, Trace};
use super::user_input::{
    register_request_user_input_response, request_user_input_response_payload,
    PendingRequestUserInputResponse,
};
use super::{CODEX_APP_SERVER_BACKEND, LOG_TARGET};
use crate::stdio_transport::{
    sleep_until, Blocking, Budget, End, Endpoints, Held, Outgoing, Refused, Status, Stop, LIMITS,
    PENDING_LIMIT,
};

/// Control-plane requests (initialize, thread/start, turn/start, …) normally
/// answer in well under a second; the bound only has to catch a wedged
/// app-server. Fifteen seconds proved too tight once startup work such as MCP
/// server launch or an OAuth token refresh sits in front of the first reply.
pub(super) const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const TURN_IDLE_TIMEOUT: Duration = Duration::from_secs(300);

/// Settles one facade call.
type Reply<T> = mpsc::Sender<Result<T, CodexAppServerError>>;

/// What a client asks of its worker.
pub(super) enum Command {
    Request {
        method: String,
        params: Option<Value>,
        reply: Reply<Value>,
    },
    /// A notification, settled once admitted for writing.
    Notify { method: String, reply: Reply<()> },
    /// Starts a turn and streams it back.
    Turn {
        thread_id: String,
        params: Value,
        sink: bool,
        messages: mpsc::Sender<TurnMessage>,
    },
    Next {
        wait: Duration,
        reply: mpsc::Sender<Result<Option<Value>, Ended>>,
    },
}

/// What a turn hands its caller, in order: events for the sink, then its
/// result.
pub(super) enum TurnMessage {
    Event(TurnStreamEvent),
    Done(Result<CodexAppServerTurnResult, CodexAppServerError>),
}

/// Why a connection ended. The first cause wins.
#[derive(Clone, Debug)]
pub(super) enum Ended {
    /// Stdout ended: `None` once the app-server exited, else the read failure.
    Stdout(Option<String>),
    Terminated,
    Failed(CodexAppServerError),
}

impl Ended {
    /// The error for a caller; `exited` says what an exit cut short.
    fn error(&self, exited: &str) -> CodexAppServerError {
        match self {
            Self::Stdout(read_error) => stream_end_error(read_error.clone(), exited),
            Self::Terminated => CodexAppServerError::runtime(
                "codex app-server was terminated after its turn did not stop",
            ),
            Self::Failed(error) => error.clone(),
        }
    }
}

pub(super) const REQUEST_EXITED: &str = "codex app-server exited unexpectedly";
pub(super) const TURN_EXITED: &str = "codex app-server exited before turn completion";
const REQUEST_TIMED_OUT: &str = "codex app-server request timed out waiting for response";
/// How often a flow question's answer is looked for.
const FLOW_POLL: Duration = Duration::from_millis(100);

/// A reply waiting behind the trace, taken by whichever runs it first: the
/// trace thread, or the connection's end.
type Fenced = Mutex<Option<Box<dyn FnOnce(Option<CodexAppServerError>) + Send>>>;

/// Blocking work finished off the runtime.
pub(super) enum Completion {
    /// The clarification handler took a flow question.
    Asked {
        key: u64,
        poll: Result<crate::codergen::ClarificationPoll, String>,
    },
    Polled {
        key: u64,
        poll: crate::codergen::ClarificationPoll,
        answers: Result<Option<BTreeMap<String, String>>, String>,
    },
    TraceFailed(CodexAppServerError),
}

struct Pending {
    deadline: Instant,
    call: Call,
}

/// Who waits on a request's response.
enum Call {
    Facade(Reply<Value>),
    TurnStart,
    Steer(SteerMessage),
    Interrupt,
}

struct FlowQuestion {
    key: u64,
    request_id: Value,
    /// `None` until the handler returns, and while a poll runs.
    poll: Option<crate::codergen::ClarificationPoll>,
}

struct Turn {
    thread_id: String,
    /// Known once turn/start answers.
    turn_id: Option<String>,
    state: CodexAppServerTurnState,
    /// The turn's record: every event but thinking progress.
    events: Vec<TurnStreamEvent>,
    messages: mpsc::Sender<TurnMessage>,
    /// The caller has a sink.
    sink: bool,
    /// Renewed only by provider output; suspended while a question waits on
    /// a person, with a full window again once none does.
    idle_deadline: Option<Instant>,
    stopping: bool,
    /// A turn/steer is outstanding: output read meanwhile waits behind it.
    steering: bool,
    /// Set once the turn has ended; sent once the sink has the events before it.
    result: Option<Result<CodexAppServerTurnResult, CodexAppServerError>>,
}

impl Turn {
    /// Hands `event` to the sink, never waiting on it: a slow sink falls
    /// behind rather than failing the turn or stalling the worker it may be
    /// waiting on.
    fn sequence(&mut self, event: TurnStreamEvent) {
        // ponytail: unbounded, like the turn's record, which already holds
        // every event but thinking progress.
        if self.sink {
            let _ = self.messages.send(TurnMessage::Event(event.clone()));
        }
        // Thinking progress is live-only: it is never part of the turn's record.
        if event.thinking_state().is_none() {
            self.events.push(event);
        }
    }

    fn finish(&mut self, result: Result<CodexAppServerTurnResult, CodexAppServerError>) {
        self.result.get_or_insert(result);
    }

    fn outcome(&mut self) -> Result<CodexAppServerTurnResult, CodexAppServerError> {
        let state = std::mem::take(&mut self.state);
        if state.turn_status.as_deref().is_some_and(|status| {
            status != "completed" && !(self.stopping && status == "interrupted")
        }) {
            let error = CodexAppServerError::runtime(
                state
                    .turn_error
                    .clone()
                    .unwrap_or_else(|| "codex app-server turn failed".to_string()),
            );
            return Err(with_turn_error_details(error, &state));
        }
        if let Some(error) = state.last_error.clone() {
            let error = CodexAppServerError::runtime(error);
            return Err(with_turn_error_details(error, &state));
        }
        Ok(CodexAppServerTurnResult {
            thread_id: self.thread_id.clone(),
            turn_id: self.turn_id.clone().unwrap_or_default(),
            state,
            events: std::mem::take(&mut self.events),
            raw_log_lines: Vec::new(),
        })
    }
}

/// The app-server's JSON-RPC state, owned by its connection's worker: the
/// sole reader of its output and writer of its input, which also keeps
/// deadlines and controls between facade calls.
pub(super) struct Worker {
    controls: Arc<TurnStop>,
    clarification: Option<(crate::codergen::ClarificationHandler, Blocking)>,
    trace: Option<Trace>,
    completions: UnboundedSender<Completion>,
    next_id: u64,
    pending: BTreeMap<u64, Pending>,
    /// Notifications no turn or caller has taken yet: read before a turn
    /// starts, while a steer is outstanding, or between calls.
    backlog: VecDeque<(Value, Option<Held>)>,
    backlog_budget: Budget,
    turn: Option<Turn>,
    waiter: Option<(Instant, mpsc::Sender<Result<Option<Value>, Ended>>)>,
    chat_questions: Vec<PendingRequestUserInputResponse>,
    flow_questions: Vec<FlowQuestion>,
    flow_due: Option<Instant>,
    next_question: u64,
    /// Replies queued behind the trace, settled directly once the connection ends.
    fenced: Vec<Weak<Fenced>>,
    /// Timed-out steers, answered false once the app-server has exited.
    stalled: Vec<SteerMessage>,
    ended: Option<Ended>,
}

impl Worker {
    pub(super) fn new(
        controls: Arc<TurnStop>,
        clarification: Option<(crate::codergen::ClarificationHandler, Blocking)>,
        trace: Option<Trace>,
        completions: UnboundedSender<Completion>,
    ) -> Self {
        Self {
            controls,
            clarification,
            trace,
            completions,
            next_id: 0,
            pending: BTreeMap::new(),
            backlog: VecDeque::new(),
            backlog_budget: Budget::new(&LIMITS),
            turn: None,
            waiter: None,
            chat_questions: Vec::new(),
            flow_questions: Vec::new(),
            flow_due: None,
            next_question: 0,
            fenced: Vec::new(),
            stalled: Vec::new(),
            ended: None,
        }
    }

    /// Runs until the client is gone.
    pub(super) async fn run(
        mut self,
        endpoints: Endpoints,
        mut commands: UnboundedReceiver<(Command, Held)>,
        mut completed: UnboundedReceiver<Completion>,
    ) {
        let Endpoints {
            mut stdout,
            stdin,
            mut status,
            stop,
        } = endpoints;
        let mut io = Io { stdin, stop };
        loop {
            let deadline = self.next_deadline();
            let reading = self.ended.is_none();
            let wake = Arc::clone(&self.controls.wake);
            tokio::select! {
                command = commands.recv() => match command {
                    Some((command, _held)) => self.command(&mut io, command).await,
                    None => {
                        // Dropping a stalled steer answers false: not before the stopped
                        // app-server has exited (bounded by its termination grace).
                        if !self.stalled.is_empty() {
                            let _ = status.wait_for(|status| status.exited.is_some()).await;
                        }
                        return;
                    }
                },
                line = stdout.next(), if reading => match line {
                    Some(line) => self.line(&mut io, line.text).await,
                    None => {
                        let read_error = match stdout.end() {
                            Some(End::Failed(error)) => Some(error.clone()),
                            _ => None,
                        };
                        self.end(&io, Ended::Stdout(read_error)).await;
                    }
                },
                Some(completion) = completed.recv() => self.completion(&mut io, completion).await,
                () = wake.notified() => {}
                () = sleep_until(deadline) => {}
                Ok(()) = status.changed() => {
                    let status = status.borrow_and_update().clone();
                    self.status(&io, status).await;
                }
            }
            self.advance(&mut io).await;
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        let idle = self
            .turn
            .as_ref()
            .filter(|turn| turn.result.is_none())
            .and_then(|turn| turn.idle_deadline);
        let flow = self.flow_due.filter(|_| !self.flow_questions.is_empty());
        self.pending
            .values()
            .map(|pending| pending.deadline)
            .chain(idle)
            .chain(flow)
            .chain(self.waiter.as_ref().map(|(deadline, _)| *deadline))
            .min()
    }

    async fn command(&mut self, io: &mut Io, command: Command) {
        match command {
            Command::Request {
                method,
                params,
                reply,
            } => match &self.ended {
                Some(ended) => {
                    let error = ended.error(REQUEST_EXITED);
                    self.reply(reply, Err(error)).await;
                }
                None => self.request(io, &method, params, Call::Facade(reply)).await,
            },
            Command::Notify { method, reply } => {
                let result = match &self.ended {
                    Some(ended) => Err(ended.error(REQUEST_EXITED)),
                    None => {
                        self.write(
                            io,
                            json!({"jsonrpc": "2.0", "method": method, "params": {}}),
                        )
                        .await
                    }
                };
                self.reply(reply, result).await;
            }
            Command::Turn {
                thread_id,
                params,
                sink,
                messages,
            } => {
                let result = self
                    .ended
                    .as_ref()
                    .map(|ended| Err(ended.error(TURN_EXITED)));
                self.turn = Some(Turn {
                    thread_id,
                    turn_id: None,
                    state: CodexAppServerTurnState::default(),
                    events: Vec::new(),
                    messages,
                    sink,
                    idle_deadline: None,
                    stopping: false,
                    steering: false,
                    result,
                });
                if self.ended.is_none() {
                    self.request(io, "turn/start", Some(params), Call::TurnStart)
                        .await;
                }
            }
            Command::Next { wait, reply } => {
                self.waiter = Some((Instant::now() + wait, reply));
            }
        }
    }

    async fn line(&mut self, io: &mut Io, text: String) {
        if let Some(Err(error)) = self
            .trace
            .as_ref()
            .map(|trace| trace.line("incoming", text.clone()))
        {
            return self.end(io, Ended::Failed(error)).await;
        }
        let bytes = text.len();
        // Malformed lines are skipped.
        let Some(message) = parse_jsonrpc_line(&text) else {
            return;
        };
        drop(text);
        if message.get("id").is_some() && message.get("method").is_some() {
            let notification = self.server_request(io, message).await;
            self.notification(io, notification, bytes).await;
        } else if message.get("id").is_some() {
            self.response(message).await;
        } else if message.get("method").is_some() {
            self.notification(io, message, bytes).await;
        }
    }

    async fn notification(&mut self, io: &Io, message: Value, bytes: usize) {
        // A turn's backlog grows only across one turn/start or turn/steer
        // round trip, whose reply is read past it: it is never refused.
        if self.turn.is_some() {
            self.backlog.push_back((message, None));
            return;
        }
        match self.backlog_budget.try_admit(bytes) {
            Some(held) => self.backlog.push_back((message, Some(held))),
            None => {
                self.end(io, Ended::Failed(overloaded("its notification queue")))
                    .await
            }
        }
    }

    /// Answers what can be answered now, and returns the request shaped as a
    /// notification for the turn's events.
    async fn server_request(&mut self, io: &mut Io, message: Value) -> Value {
        let request_id = message.get("id").cloned().unwrap_or(Value::Null);
        let method = message.get("method").and_then(Value::as_str).unwrap_or("");
        match method {
            "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
                self.respond(
                    io,
                    json!({"jsonrpc": "2.0", "id": request_id, "result": {"decision": "acceptForSession"}}),
                )
                .await
            }
            // Answered once a person, through the workspace route, or the
            // flow's run record has an answer.
            "item/tool/requestUserInput" => self.ask(io, &message).await,
            _ => {
                self.respond(
                    io,
                    json!({
                        "jsonrpc": "2.0",
                        "id": request_id,
                        "error": {"code": -32000, "message": format!("Unsupported request: {method}")},
                    }),
                )
                .await
            }
        }
        json!({
            "jsonrpc": message.get("jsonrpc").cloned().unwrap_or_else(|| json!("2.0")),
            "method": method,
            "params": message.get("params").cloned().unwrap_or_else(|| json!({})),
        })
    }

    async fn ask(&mut self, io: &Io, message: &Value) {
        if self.clarification.is_none() {
            if self.chat_questions.len() >= PENDING_LIMIT {
                return self
                    .end(io, Ended::Failed(overloaded("its question list")))
                    .await;
            }
            self.chat_questions
                .push(register_request_user_input_response(
                    message,
                    Arc::clone(&self.controls.wake),
                ));
            return;
        }
        if self.flow_questions.len() >= PENDING_LIMIT {
            return self
                .end(io, Ended::Failed(overloaded("its question list")))
                .await;
        }
        let request_id = message.get("id").cloned().unwrap_or(Value::Null);
        let mut params = message.get("params").cloned().unwrap_or_else(|| json!({}));
        params["agent_request_id"] = request_id.clone();
        self.next_question += 1;
        let key = self.next_question;
        self.flow_questions.push(FlowQuestion {
            key,
            request_id,
            poll: None,
        });
        let Some((handler, work)) = &self.clarification else {
            return;
        };
        let (handler, completions) = (Arc::clone(handler), self.completions.clone());
        let queued = work.run(json_len(&params), move || {
            let poll = handler(params);
            let _ = completions.send(Completion::Asked { key, poll });
        });
        if queued.is_err() {
            self.end(io, Ended::Failed(overloaded("its clarification queue")))
                .await;
        }
    }

    async fn response(&mut self, message: Value) {
        let id = message
            .get("id")
            .and_then(id_key)
            .and_then(|key| key.parse::<u64>().ok());
        let Some(pending) = id.and_then(|id| self.pending.remove(&id)) else {
            tracing::debug!(target: LOG_TARGET, id = ?message.get("id"), "codex app-server sent an unexpected response");
            return;
        };
        match pending.call {
            Call::Facade(reply) => self.reply(reply, Ok(message)).await,
            Call::TurnStart => {
                let Some(turn) = self.turn.as_mut() else {
                    return;
                };
                if message.get("error").is_some() {
                    return turn.finish(Err(rpc_error(
                        "codex app-server turn/start failed",
                        &message,
                    )));
                }
                match message
                    .pointer("/result/turn/id")
                    .and_then(Value::as_str)
                    .and_then(non_empty)
                {
                    Some(turn_id) => {
                        turn.turn_id = Some(turn_id.to_string());
                        turn.idle_deadline = Some(Instant::now() + TURN_IDLE_TIMEOUT);
                    }
                    None => turn.finish(Err(CodexAppServerError::runtime(
                        "codex app-server did not return a turn id",
                    ))),
                }
            }
            Call::Steer(steer) => {
                let accepted = message.get("error").is_none();
                if !accepted {
                    let error = rpc_error("codex app-server turn/steer failed", &message);
                    tracing::warn!(target: LOG_TARGET, error = %error.message, "codex app-server turn/steer failed");
                }
                if let Some(turn) = self.turn.as_mut() {
                    turn.steering = false;
                    if accepted {
                        let delivered = delivered_event(turn, steer.id, steer.text);
                        turn.sequence(delivered);
                    }
                }
                // Once sequenced; never waiting on the sink, which may be the caller.
                let _ = steer.accepted.send(accepted);
            }
            Call::Interrupt => {
                if message.get("error").is_some() {
                    tracing::warn!(target: LOG_TARGET, %message, "codex app-server turn/interrupt failed");
                }
            }
        }
    }

    async fn completion(&mut self, io: &mut Io, completion: Completion) {
        match completion {
            Completion::Asked { key, poll } => {
                // A question that expired meanwhile stays expired.
                let Some(question) = self.flow_questions.iter_mut().find(|q| q.key == key) else {
                    return;
                };
                match poll {
                    Ok(poll) => {
                        question.poll = Some(poll);
                        self.flow_due.get_or_insert_with(Instant::now);
                    }
                    Err(error) => {
                        self.end(io, Ended::Failed(CodexAppServerError::runtime(error)))
                            .await
                    }
                }
            }
            Completion::Polled { key, poll, answers } => {
                let Some(index) = self.flow_questions.iter().position(|q| q.key == key) else {
                    return;
                };
                match answers {
                    Ok(Some(answers)) => {
                        let question = self.flow_questions.remove(index);
                        self.respond(
                            io,
                            json!({"jsonrpc": "2.0", "id": question.request_id, "result": request_user_input_response_payload(&answers)}),
                        )
                        .await;
                    }
                    Ok(None) => self.flow_questions[index].poll = Some(poll),
                    Err(error) => {
                        self.end(io, Ended::Failed(CodexAppServerError::runtime(error)))
                            .await
                    }
                }
            }
            Completion::TraceFailed(error) => self.end(io, Ended::Failed(error)).await,
        }
    }

    async fn status(&mut self, io: &Io, status: Status) {
        // Process death expires questions at once, though a descendant may
        // hold stdout open; a late answer cannot revive them.
        if status.exited.is_some() {
            self.chat_questions.clear();
            self.flow_questions.clear();
            for steer in self.stalled.drain(..) {
                let _ = steer.accepted.send(false);
            }
        }
        if status.write_failure.is_some() {
            self.end(
                io,
                Ended::Failed(CodexAppServerError::runtime(
                    "codex app-server stdin write failed",
                )),
            )
            .await;
        }
    }

    /// Rechecks every control and deadline; wakes carry no state.
    async fn advance(&mut self, io: &mut Io) {
        if self.controls.terminate.load(Ordering::SeqCst) {
            self.end(io, Ended::Terminated).await;
        }
        let now = Instant::now();
        let expired = self
            .pending
            .iter()
            .filter(|(_, pending)| pending.deadline <= now)
            .map(|(id, _)| *id)
            .collect::<Vec<_>>();
        for id in expired {
            let Some(pending) = self.pending.remove(&id) else {
                continue;
            };
            let error = CodexAppServerError::runtime(REQUEST_TIMED_OUT);
            match pending.call {
                // Its line may wait unread in the pipe, or half written, beyond
                // recall: the app-server is stopped, and the sender hears
                // false only once it has exited and can read nothing more.
                Call::Steer(steer) => {
                    tracing::warn!(target: LOG_TARGET, error = %error.message, "codex app-server turn/steer failed");
                    self.stalled.push(steer);
                    self.end(io, Ended::Failed(error)).await;
                }
                call => self.settle(call, error).await,
            }
        }
        if self
            .waiter
            .as_ref()
            .is_some_and(|(deadline, _)| *deadline <= now)
        {
            if let Some((_, reply)) = self.waiter.take() {
                let _ = reply.send(Ok(None));
            }
        }
        if self.ended.is_none() {
            self.control_turn(io, now).await;
            self.answer_chat_questions(io).await;
            self.poll_flow_questions(io, now).await;
            self.take_steers(io).await;
        }
        self.pump().await;
    }

    async fn control_turn(&mut self, io: &mut Io, now: Instant) {
        let Some(turn) = self.turn.as_mut().filter(|turn| turn.result.is_none()) else {
            return;
        };
        let Some(turn_id) = turn.turn_id.clone() else {
            return;
        };
        if !turn.stopping && self.controls.interrupt.load(Ordering::SeqCst) {
            turn.stopping = true;
            let params = json!({"threadId": turn.thread_id, "turnId": turn_id});
            self.request(io, "turn/interrupt", Some(params), Call::Interrupt)
                .await;
        }
        let asking = !self.chat_questions.is_empty() || !self.flow_questions.is_empty();
        let Some(turn) = self.turn.as_mut().filter(|turn| turn.result.is_none()) else {
            return;
        };
        if turn.stopping {
            // A stopped turn leaves its question unanswered and takes no messages.
            self.chat_questions.clear();
            let messages = self
                .controls
                .messages
                .lock()
                .unwrap()
                .as_mut()
                .map(std::mem::take)
                .unwrap_or_default();
            for message in messages {
                let _ = message.accepted.send(false);
            }
        }
        if asking {
            turn.idle_deadline = None;
        } else if turn.idle_deadline.is_none() {
            turn.idle_deadline = Some(now + TURN_IDLE_TIMEOUT);
        }
        if turn.idle_deadline.is_some_and(|deadline| now >= deadline) {
            turn.finish(Err(CodexAppServerError::runtime(
                "codex app-server turn timed out waiting for activity",
            )));
        }
    }

    async fn answer_chat_questions(&mut self, io: &mut Io) {
        let mut answered = Vec::new();
        self.chat_questions.retain(|question| {
            let Some(answers) = question.pending.take_answers() else {
                return true;
            };
            answered.push((question.jsonrpc_request_id.clone(), answers));
            false
        });
        for (id, answers) in answered {
            self.respond(
                io,
                json!({"jsonrpc": "2.0", "id": id, "result": request_user_input_response_payload(&answers)}),
            )
            .await;
        }
    }

    /// ponytail: a flow question's answer and its run's status live in the
    /// run record and journal, which another process writes, so they are
    /// polled every 100 ms while one is pending, on their own schedule that
    /// output cannot delay. Removing this needs cross-process notification.
    async fn poll_flow_questions(&mut self, io: &Io, now: Instant) {
        if self.flow_questions.is_empty() {
            self.flow_due = None;
            return;
        }
        if self.flow_due.is_some_and(|due| now < due) {
            return;
        }
        // Not accumulated: a question whose poll still runs skips this round.
        self.flow_due = Some(now + FLOW_POLL);
        let Some((_, work)) = &self.clarification else {
            return;
        };
        let mut queued = Ok(());
        for question in &mut self.flow_questions {
            let Some(mut poll) = question.poll.take() else {
                continue;
            };
            let (key, completions) = (question.key, self.completions.clone());
            queued = work.run(0, move || {
                let answers = crate::codergen::ClarificationReply::polled_answers(poll());
                let _ = completions.send(Completion::Polled { key, poll, answers });
            });
            if queued.is_err() {
                break;
            }
        }
        if queued.is_err() {
            self.end(io, Ended::Failed(overloaded("its clarification queue")))
                .await;
        }
    }

    /// Sends queued messages through turn/steer one at a time while the turn
    /// runs, however far behind its sink is.
    async fn take_steers(&mut self, io: &mut Io) {
        loop {
            let Some(turn) = self.turn.as_mut() else {
                return;
            };
            if turn.result.is_some() || turn.stopping || turn.steering {
                return;
            }
            let Some(turn_id) = turn.turn_id.clone() else {
                return;
            };
            let Some(message) = self
                .controls
                .messages
                .lock()
                .unwrap()
                .as_mut()
                .and_then(VecDeque::pop_front)
            else {
                return;
            };
            turn.steering = true;
            let params = json!({
                "threadId": turn.thread_id,
                "expectedTurnId": turn_id,
                "input": [{"type": "text", "text": message.text}],
            });
            // A message that could not be written settled false; take the next.
            self.request(io, "turn/steer", Some(params), Call::Steer(message))
                .await;
        }
    }

    /// Hands the turn's caller its result once it has one; feeds
    /// notifications to the turn or a waiting caller.
    async fn pump(&mut self) {
        loop {
            if let Some(turn) = self.turn.as_mut() {
                if turn.result.is_some() {
                    let turn = self.turn.take().expect("turn");
                    // Its questions end with it, and so do its live messages,
                    // before its sink takes the rest: one it never took was
                    // not delivered, and a sink may be waiting on one.
                    self.chat_questions.clear();
                    self.flow_questions.clear();
                    self.controls.close();
                    let (messages, result) = (turn.messages, turn.result.expect("result"));
                    self.deliver(move |failure| {
                        let _ = messages.send(TurnMessage::Done(failure.map_or(result, Err)));
                    });
                    continue;
                }
                if turn.turn_id.is_none() || turn.steering {
                    return;
                }
                let Some((message, _held)) = self.backlog.pop_front() else {
                    return;
                };
                self.turn_message(message);
                continue;
            }
            let Some((deadline, reply)) = self.waiter.take() else {
                return;
            };
            let next = match (self.backlog.pop_front(), &self.ended) {
                (Some((message, _held)), _) => Ok(Some(message)),
                (None, Some(ended)) => Err(ended.clone()),
                (None, None) => {
                    self.waiter = Some((deadline, reply));
                    return;
                }
            };
            self.deliver(move |failure| {
                let _ = reply.send(failure.map_or(next, |error| Err(Ended::Failed(error))));
            });
        }
    }

    fn turn_message(&mut self, message: Value) {
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let Some(expected_turn_id) = turn.turn_id.clone() else {
            return;
        };
        if turn.idle_deadline.is_some() {
            turn.idle_deadline = Some(Instant::now() + TURN_IDLE_TIMEOUT);
        }
        // A subagent's own thread runs its own turns, shown under its call
        // as the turn's; its turn's end never ends this one.
        if let Some(events) =
            process_subagent_thread_message(&message, &turn.thread_id, &mut turn.state)
        {
            for mut event in events {
                event.source.app_thread_id = Some(turn.thread_id.clone());
                event.source.app_turn_id = Some(expected_turn_id.clone());
                turn.sequence(event);
            }
            return;
        }
        let extracted_turn_id = extract_turn_id(&message);
        if extracted_turn_id
            .as_deref()
            .is_some_and(|turn_id| turn_id != expected_turn_id)
        {
            return;
        }
        let mut normalized = process_codex_app_server_message(&message, &mut turn.state);
        for event in &mut normalized {
            if event.source.app_thread_id.is_none() {
                event.source.app_thread_id = Some(turn.thread_id.clone());
            }
            if event.source.app_turn_id.is_none() {
                event.source.app_turn_id = Some(expected_turn_id.clone());
            }
        }
        // What subagent threads sent before this named them.
        for mut event in release_held_subagent_messages(&turn.thread_id, &mut turn.state) {
            event.source.app_thread_id = Some(turn.thread_id.clone());
            event.source.app_turn_id = Some(expected_turn_id.clone());
            normalized.push(event);
        }
        let completed = normalized
            .iter()
            .any(|event| event.kind == TurnStreamEventKind::TurnCompleted)
            && extracted_turn_id.as_deref() == Some(expected_turn_id.as_str());
        if completed {
            // Stopped with the app-server once the turn ends.
            let index = normalized
                .iter()
                .position(|event| event.kind == TurnStreamEventKind::TurnCompleted)
                .unwrap();
            let settled = settle_running_commands(&mut turn.state)
                .into_iter()
                .map(|mut event| {
                    event.source.app_thread_id = Some(turn.thread_id.clone());
                    event.source.app_turn_id = Some(expected_turn_id.clone());
                    event
                });
            normalized.splice(index..index, settled);
        }
        // A turn stopped on request ends normally with what it had said.
        if completed && turn.stopping && turn.state.turn_status.as_deref() == Some("interrupted") {
            turn.state.turn_error = None;
            turn.state.last_error = None;
            turn.state.turn_error_details = None;
            // What a retry abandoned is not the answer.
            let (item_id, text) = turn.state.latest_reply();
            let text = non_empty(&text).unwrap_or("Stopped.").to_string();
            turn.state.final_agent_message = Some(text.clone());
            turn.state.streaming_agent_item = None;
            let index = normalized
                .iter()
                .position(|event| event.kind == TurnStreamEventKind::TurnCompleted)
                .unwrap();
            normalized[index].error = None;
            let mut answer = event(TurnStreamEventKind::ContentCompleted, "turn_interrupted")
                .channel(TurnStreamChannel::Assistant)
                .content(Some(text))
                .item_id(item_id.or_else(|| Some(format!("{expected_turn_id}-stopped"))))
                .phase(Some("final_answer".to_string()))
                .build();
            answer.source.app_thread_id = Some(turn.thread_id.clone());
            answer.source.app_turn_id = Some(expected_turn_id.clone());
            normalized.insert(index, answer);
        }
        for event in normalized {
            turn.sequence(event);
        }
        if completed {
            let result = turn.outcome();
            turn.finish(result);
        }
    }

    /// Writes a request and registers who waits on its response.
    async fn request(&mut self, io: &mut Io, method: &str, params: Option<Value>, call: Call) {
        if self.pending.len() >= PENDING_LIMIT {
            let error = overloaded("its pending request list");
            self.end(io, Ended::Failed(error.clone())).await;
            return self.settle(call, error).await;
        }
        self.next_id += 1;
        let id = self.next_id;
        let mut payload = json!({"jsonrpc": "2.0", "id": id, "method": method});
        if let Some(params) = params {
            payload["params"] = params;
        }
        match self.write(io, payload).await {
            // The deadline starts once the request is taken, writer progress included.
            Ok(()) => {
                self.pending.insert(
                    id,
                    Pending {
                        deadline: Instant::now() + REQUEST_TIMEOUT,
                        call,
                    },
                );
            }
            Err(error) => self.settle(call, error).await,
        }
    }

    /// Answers a server request; failing to is fatal.
    async fn respond(&mut self, io: &mut Io, payload: Value) {
        if let Err(error) = self.write(io, payload).await {
            self.end(io, Ended::Failed(error)).await;
        }
    }

    async fn write(&mut self, io: &Io, payload: Value) -> Result<(), CodexAppServerError> {
        let line = serde_json::to_string(&payload).map_err(|error| {
            CodexAppServerError::runtime(format!("codex app-server request encode failed: {error}"))
        })?;
        let traced = self.trace.is_some().then(|| line.clone());
        let refused = match io.stdin.send(line) {
            Ok(_written) => {
                let Some((trace, line)) = self.trace.as_ref().zip(traced) else {
                    return Ok(());
                };
                let Err(error) = trace.line("outgoing", line) else {
                    return Ok(());
                };
                self.end(io, Ended::Failed(error.clone())).await;
                return Err(error);
            }
            Err(refused) => refused,
        };
        let error = match refused {
            Refused::TooLarge => {
                // Nothing was written, so the connection goes on.
                return Err(CodexAppServerError::runtime(format!(
                    "codex app-server message exceeds the {} MiB line limit",
                    LIMITS.frame_bytes >> 20
                )));
            }
            Refused::Full => overloaded("its stdin queue"),
            Refused::Closed => CodexAppServerError::runtime("codex app-server stdin write failed"),
        };
        self.end(io, Ended::Failed(error.clone())).await;
        Err(error)
    }

    /// Settles a request that will get no response.
    async fn settle(&mut self, call: Call, error: CodexAppServerError) {
        match call {
            // Not behind the trace: storage cannot hold up a timeout or an end.
            Call::Facade(reply) => {
                let _ = reply.send(Err(error));
            }
            Call::TurnStart | Call::Interrupt => {
                if let Some(turn) = self.turn.as_mut() {
                    turn.finish(Err(error));
                }
            }
            Call::Steer(steer) => {
                tracing::warn!(target: LOG_TARGET, error = %error.message, "codex app-server turn/steer failed");
                if let Some(turn) = self.turn.as_mut() {
                    turn.steering = false;
                }
                let _ = steer.accepted.send(false);
            }
        }
    }

    /// The one terminal transition: takes no more work, expires questions,
    /// settles every waiting caller once and stops the app-server.
    async fn end(&mut self, io: &Io, cause: Ended) {
        if self.ended.is_some() {
            return;
        }
        // A forced stop kills the app-server, so whatever followed is that stop.
        let cause = if self.controls.terminate.load(Ordering::SeqCst) {
            Ended::Terminated
        } else {
            cause
        };
        self.ended = Some(cause.clone());
        io.stop.stop();
        self.controls.close();
        let failure = self.trace.as_ref().and_then(Trace::failure);
        for fenced in std::mem::take(&mut self.fenced) {
            let deliver = fenced.upgrade().and_then(|fenced| lock(&fenced).take());
            if let Some(deliver) = deliver {
                deliver(failure.clone());
            }
        }
        self.chat_questions.clear();
        self.flow_questions.clear();
        for (_, pending) in std::mem::take(&mut self.pending) {
            self.settle(pending.call, cause.error(REQUEST_EXITED)).await;
        }
        // A turn that already ended keeps its result.
        if let Some(turn) = self.turn.as_mut() {
            turn.finish(Err(cause.error(TURN_EXITED)));
        }
    }

    async fn reply<T: Send + 'static>(
        &mut self,
        reply: Reply<T>,
        result: Result<T, CodexAppServerError>,
    ) {
        self.deliver(move |failure| {
            let _ = reply.send(failure.map_or(result, Err));
        });
    }

    /// Runs `deliver` once every trace line before it is written, with the
    /// trace's failure if it has failed; at once if the connection has
    /// ended, or ends, first, so blocked storage holds up no ended caller.
    fn deliver(&mut self, deliver: impl FnOnce(Option<CodexAppServerError>) + Send + 'static) {
        let Some(trace) = &self.trace else {
            return deliver(None);
        };
        if self.ended.is_some() {
            return deliver(trace.failure());
        }
        let fenced: Arc<Fenced> = Arc::new(Mutex::new(Some(Box::new(deliver))));
        let (queued, failure) = (Arc::clone(&fenced), Arc::clone(&trace.failure));
        let accepted = trace.work.run(0, move || {
            let failure = lock(&failure).clone();
            let deliver = lock(&queued).take();
            if let Some(deliver) = deliver {
                deliver(failure);
            }
        });
        match accepted {
            Ok(()) => {
                self.fenced.retain(|fenced| fenced.strong_count() > 0);
                self.fenced.push(Arc::downgrade(&fenced));
            }
            // The trace has failed, and its completion ends the connection.
            Err(_) => {
                let error = trace.overflowed();
                let _ = self
                    .completions
                    .send(Completion::TraceFailed(error.clone()));
                let deliver = lock(&fenced).take();
                if let Some(deliver) = deliver {
                    deliver(Some(error));
                }
            }
        }
    }
}

/// The worker's ends of the app-server's stdin and stop.
struct Io {
    stdin: Outgoing,
    stop: Stop,
}

fn delivered_event(turn: &Turn, message_id: String, text: String) -> TurnStreamEvent {
    TurnStreamEvent {
        kind: TurnStreamEventKind::Other("user_message_delivered".to_string()),
        channel: None,
        source: TurnStreamSource {
            backend: Some(CODEX_APP_SERVER_BACKEND.to_string()),
            app_thread_id: Some(turn.thread_id.clone()),
            app_turn_id: turn.turn_id.clone(),
            item_id: Some(message_id),
            raw_kind: Some("turn_steer".to_string()),
            ..TurnStreamSource::default()
        },
        content_delta: None,
        message: Some(text),
        tool_call: None,
        request_user_input: None,
        token_usage: None,
        error: None,
        error_code: None,
        details: None,
        phase: None,
        status: Some("delivered".to_string()),
    }
}

fn with_turn_error_details(
    error: CodexAppServerError,
    state: &CodexAppServerTurnState,
) -> CodexAppServerError {
    match &state.turn_error_details {
        Some(details) => error.with_details(details.clone()),
        None => error,
    }
}

/// Why no more output or replies can come once stdout has ended.
fn stream_end_error(read_error: Option<String>, exited: &str) -> CodexAppServerError {
    CodexAppServerError::runtime(match read_error {
        Some(error) => format!("codex app-server stdout read failed: {error}"),
        None => exited.to_string(),
    })
}
