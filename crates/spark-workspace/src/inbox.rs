//! Every conversation's inbox. Run reports, trigger deliveries and messages
//! are appended to the conversation store and reach the conversation as
//! turns: one batch per turn, at most one turn in flight. A mission or
//! standing role gates delivery to its conversation; a chat has none (see
//! `process_conversation`). A run's owner conversation is fixed at launch in
//! `context.spark_owner`, and child runs report to their root's owner.
use crate::conversations::{InboxDelivery, PreparedConversationTurn, WorkspaceConversationService};
use crate::live::LiveEnvelope;
use crate::{WorkspaceError, WorkspaceResult};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use spark_agent_adapter::AgentTurnBackend;
use spark_common::settings::SparkSettings;
use spark_storage::conversation::NewInboxEvent;
use spark_storage::{ConversationHandleMatch, ConversationRepository, ConversationStore};
use std::sync::Arc;

pub use spark_storage::conversation::{InboxEvent, InboxRun as RosterEntry, TERMINAL_RUN_STATUSES};
mod remote;
mod requests;
pub(crate) use remote::post_remote;
pub use remote::{RemoteCreate, RemoteMessage, RemotePeer};
pub(crate) use requests::request_reminder;
pub use requests::{list_requests, post_request, RequestPost, RequestQuery};

pub const OWNER_CONTEXT_KEY: &str = "context.spark_owner";

/// A mission's or role's inbox as its responses show it, read from its
/// conversation's inbox; never stored in the record.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Inbox {
    pub runs: Vec<RosterEntry>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub remote_missions: Vec<spark_storage::environment::RemoteMission>,
    /// Sequence of the newest inbox event delivered to the conversation.
    pub cursor: u64,
    /// Sequence of the newest inbox event.
    pub event_seq: u64,
}
impl Inbox {
    pub fn in_flight(&self) -> usize {
        self.runs.iter().filter(|run| run.in_flight()).count()
            + self
                .remote_missions
                .iter()
                .filter(|child| !child.finished)
                .count()
    }
    /// The inbox of `conversation_id`; empty while the conversation has none.
    pub(crate) fn read(
        store: &Arc<ConversationStore>,
        conversation_id: &str,
    ) -> WorkspaceResult<Self> {
        let repository = ConversationRepository::new(store.clone());
        let (event_seq, cursor) = repository.inbox_sequence(conversation_id)?;
        Ok(Self {
            runs: repository.inbox_runs(conversation_id)?,
            remote_missions: repository.remote_missions(conversation_id)?,
            cursor: cursor as u64,
            event_seq: event_seq as u64,
        })
    }
}

/// An event to append; a repeated `id` is dropped as a duplicate.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InboxPost {
    #[serde(default)]
    pub id: Option<String>,
    pub kind: String,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub payload: Value,
}

/// What a server installs so every conversation in its process runs inbox
/// turns through its agent backend, launches flows (such as a trigger's)
/// through its runner, and publishes live updates. Without one, inbox events
/// stay pending.
#[derive(Clone)]
pub struct InboxRuntime {
    pub agent_turn_backend: Arc<dyn AgentTurnBackend>,
    pub runtime_handler_runner_factory: attractor_api::RuntimeHandlerRunnerFactory,
    pub publish: Arc<dyn Fn(LiveEnvelope) + Send + Sync>,
}

// ponytail: keyed by data dir so tests with separate homes can share a process.
fn runtimes(
) -> &'static std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, InboxRuntime>> {
    static RUNTIMES: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, InboxRuntime>>,
    > = std::sync::OnceLock::new();
    RUNTIMES.get_or_init(Default::default)
}
pub fn install_runtime(settings: &SparkSettings, runtime: InboxRuntime) {
    runtimes()
        .lock()
        .unwrap()
        .insert(settings.data_dir.clone(), runtime);
}

/// Registers a handler so unsolicited post-`end_turn` ACP updates on any
/// conversation owned by `store` open and stream a live continuation turn.
/// Holds only a weak reference so shutting down a server releases its store
/// and home lock.
pub fn install_acp_continuation(settings: &SparkSettings, store: &Arc<ConversationStore>) {
    static CONTINUATION_STORES: std::sync::OnceLock<
        std::sync::Mutex<
            std::collections::HashMap<
                std::path::PathBuf,
                (SparkSettings, std::sync::Weak<ConversationStore>),
            >,
        >,
    > = std::sync::OnceLock::new();
    static REGISTERED: std::sync::Once = std::sync::Once::new();
    let stores = CONTINUATION_STORES.get_or_init(Default::default);
    {
        let mut guard = stores.lock().unwrap();
        guard.retain(|_, (_, weak)| weak.strong_count() > 0);
        guard.insert(
            settings.data_dir.clone(),
            (settings.clone(), Arc::downgrade(store)),
        );
    }
    REGISTERED.call_once(|| {
        spark_agent_adapter::acp::register_continuation_handler(Arc::new(
            move |project_path: &str, conversation_id: &str| {
                let candidates: Vec<(SparkSettings, Arc<ConversationStore>)> = {
                    let mut guard = stores.lock().unwrap();
                    let mut live = Vec::new();
                    guard.retain(|_, (settings, weak)| {
                        let Some(store) = weak.upgrade() else {
                            return false;
                        };
                        live.push((settings.clone(), store));
                        true
                    });
                    live
                };
                for (settings, store) in candidates {
                    let owned = ConversationRepository::new(store.clone())
                        .conversation_project_path(conversation_id)
                        .ok()
                        .flatten()
                        .is_some_and(|stored| stored == project_path);
                    if !owned {
                        continue;
                    }
                    let Some(rt) = runtime(&settings) else {
                        continue;
                    };
                    let conversations = conversations(&settings, &store, &rt);
                    let publish = rt.publish;
                    let (project_path, conversation_id) =
                        (project_path.to_string(), conversation_id.to_string());
                    std::thread::spawn(move || {
                        let (conv, proj) = (conversation_id.clone(), project_path.clone());
                        let _ = conversations.run_acp_continuation(
                            &conversation_id,
                            &project_path,
                            move |payload| {
                                publish(crate::live::conversation_event_envelope(
                                    &conv, &proj, payload,
                                ));
                            },
                        );
                    });
                    return true;
                }
                false
            },
        ));
    });
}
pub(crate) fn runtime(settings: &SparkSettings) -> Option<InboxRuntime> {
    runtimes().lock().unwrap().get(&settings.data_dir).cloned()
}
pub(crate) fn conversations(
    settings: &SparkSettings,
    store: &Arc<ConversationStore>,
    runtime: &InboxRuntime,
) -> WorkspaceConversationService {
    WorkspaceConversationService::new_with_runtime_handler_runner_factory_and_agent_turn_backend(
        settings.clone(),
        store.clone(),
        runtime.runtime_handler_runner_factory.clone(),
        runtime.agent_turn_backend.clone(),
    )
}

pub(crate) fn now() -> String {
    time::OffsetDateTime::now_utc().to_string()
}
pub(crate) fn invalid(message: impl Into<String>) -> WorkspaceError {
    WorkspaceError::Validation(message.into())
}
pub(crate) fn decode<T: serde::de::DeserializeOwned>(value: Value) -> WorkspaceResult<T> {
    serde_json::from_value(value).map_err(|e| invalid(e.to_string()))
}

/// Appends an event to a live conversation's inbox unless its id is already
/// there; returns whether it was new.
pub(crate) fn append(
    store: &Arc<ConversationStore>,
    conversation_id: &str,
    post: InboxPost,
    default_source: &str,
) -> WorkspaceResult<bool> {
    let event = NewInboxEvent {
        id: post
            .id
            .filter(|id| !id.trim().is_empty())
            .unwrap_or_else(|| format!("event-{}", uuid::Uuid::new_v4())),
        kind: post.kind,
        source: post
            .source
            .filter(|source| !source.trim().is_empty())
            .unwrap_or_else(|| default_source.into()),
        payload: post.payload,
    };
    Ok(ConversationRepository::new(store.clone())
        .append_inbox_event(conversation_id, event)?
        .is_some())
}

/// A message from one conversation to another, both named by handle.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThreadMessageRequest {
    /// The sender's handle.
    pub conversation_handle: String,
    pub message: String,
    pub request_id: Option<String>,
}

fn peer_identity(
    settings: &SparkSettings,
    store: &Arc<ConversationStore>,
    peer: &spark_storage::ConversationHandleMatch,
) -> WorkspaceResult<Value> {
    let repository = ConversationRepository::new(store.clone());
    let missions = crate::missions::WorkspaceMissionService::new(settings.clone(), store.clone());
    let roles = crate::roles::WorkspaceRoleService::new(settings.clone(), store.clone());
    let head = repository.read_head(&peer.conversation_id, Some(&peer.project_path))?;
    let (conversation_kind, label, title, role_name) = if let Some(mission) =
        missions.conversation_mission(&peer.project_path, &peer.conversation_id)
    {
        (
            "mission",
            Some(format!("mission {:?}", mission.fields.title)),
            spark_common::segments::non_empty_string(&mission.fields.title),
            None,
        )
    } else if let Some(role) = roles.conversation_role(&peer.project_path, &peer.conversation_id) {
        (
            "role",
            Some(format!("standing role {}", role.name)),
            spark_common::segments::non_empty_string(&role.title),
            Some(role.name),
        )
    } else {
        let title = head
            .as_ref()
            .and_then(|head| head["title"].as_str())
            .and_then(spark_common::segments::non_empty_string)
            .filter(|title| title != "New thread" && !title.starts_with("[Inbox:"));
        ("chat", None, title, None)
    };
    let stored_model: Option<spark_common::settings::ModelSettings> = head
        .as_ref()
        .and_then(|head| head.get("model_settings").cloned())
        .and_then(|value| serde_json::from_value(value).ok())
        .flatten();
    let effective_model = crate::settings::resolve_conversation_model(
        settings,
        &peer.project_path,
        role_name.as_deref(),
        stored_model.as_ref(),
    )
    .ok()
    .flatten()
    .map(|(effective, _)| effective);
    let mut identity = json!({
        "conversation_id": peer.conversation_id,
        "project_path": peer.project_path,
        "conversation_handle": peer.conversation_handle,
        "conversation_kind": conversation_kind,
    });
    if let Some(label) = label {
        identity["label"] = json!(label);
    }
    if let Some(title) = title {
        identity["title"] = json!(title);
    }
    if let Some(provider) = effective_model
        .as_ref()
        .and_then(|effective| effective.provider.as_deref())
        .and_then(spark_common::segments::non_empty_string)
    {
        identity["provider"] = json!(provider);
    }
    if let Some(model) = effective_model
        .as_ref()
        .and_then(|effective| effective.model.as_deref())
        .and_then(spark_common::segments::non_empty_string)
    {
        identity["model"] = json!(model);
    }
    Ok(identity)
}

/// Resolve once, before delivery or forwarding. The same match identifies the
/// sender in the recipient's inbox and on the outgoing segment.
pub fn resolve_sender(
    store: &Arc<ConversationStore>,
    handle: &str,
    authenticated_id: Option<&str>,
) -> WorkspaceResult<ConversationHandleMatch> {
    let found = ConversationRepository::new(store.clone()).find_conversation_by_handle(handle)?;
    if let Some(id) = authenticated_id {
        return found
            .filter(|sender| sender.conversation_id == id)
            .ok_or_else(|| {
                WorkspaceError::Forbidden(
                    "Sender does not match the authenticated conversation.".into(),
                )
            });
    }
    found.ok_or_else(|| WorkspaceError::NotFound(format!("Unknown conversation handle: {handle}")))
}

/// Stores `request` as a `thread.message` event in the inbox of the
/// conversation with handle `to`, records the outgoing message on the
/// sender's conversation, then processes the recipient conversation. Every
/// call is a new message. Returns the stored event's recipient.
pub fn send_message(
    settings: &SparkSettings,
    store: &Arc<ConversationStore>,
    to: &str,
    request: ThreadMessageRequest,
) -> WorkspaceResult<Value> {
    if request.conversation_handle.trim().is_empty() {
        return Err(invalid("Sender conversation handle is required"));
    }
    let sender = resolve_sender(store, &request.conversation_handle, None)?;
    send_message_from(
        settings,
        store,
        to,
        sender,
        &request.message,
        request.request_id.as_deref(),
    )
}

pub fn send_message_from(
    settings: &SparkSettings,
    store: &Arc<ConversationStore>,
    to: &str,
    sender: ConversationHandleMatch,
    message: &str,
    request_id: Option<&str>,
) -> WorkspaceResult<Value> {
    let message = message.trim();
    if message.is_empty() {
        return Err(invalid("Message is required"));
    }
    let repository = ConversationRepository::new(store.clone());
    let (handle, env) = if to.contains('@') {
        spark_storage::split_conversation_address(to).map_err(invalid)?
    } else {
        (to.to_owned(), None)
    };
    if let Some(env) = env {
        if request_id.is_some() {
            return Err(invalid(
                "Request references support only local conversations.",
            ));
        }
        if let Some(link) = crate::environments::resolve_environment(settings, store, env)? {
            return post_remote(
                settings,
                store,
                &link,
                json!({"message": message}),
                Some(&sender),
                Some(&handle),
            );
        }
    }
    let recipient = repository
        .find_conversation_by_handle(&handle)?
        .ok_or_else(|| {
            WorkspaceError::NotFound(format!("Unknown conversation handle: {handle}"))
        })?;
    if let Some(id) = request_id {
        let request = repository
            .peer_request(id)?
            .ok_or_else(|| WorkspaceError::NotFound("Unknown request.".into()))?;
        let pair = (&sender.conversation_id, &recipient.conversation_id);
        if !request.assignee.as_ref().is_some_and(|peer| {
            pair == (&request.requester, peer) || pair == (peer, &request.requester)
        }) {
            return Err(WorkspaceError::Forbidden(
                "Only the two participants can reference this request.".into(),
            ));
        }
    }
    send_local(
        settings, store, sender, recipient, message, None, request_id,
    )
}

fn send_local(
    settings: &SparkSettings,
    store: &Arc<ConversationStore>,
    sender: ConversationHandleMatch,
    recipient: ConversationHandleMatch,
    message: &str,
    request: Option<requests::RequestStamp>,
    request_id: Option<&str>,
) -> WorkspaceResult<Value> {
    let repository = ConversationRepository::new(store.clone());
    let sender_identity = peer_identity(settings, store, &sender)?;
    let recipient_identity = if recipient.conversation_id == sender.conversation_id {
        sender_identity.clone()
    } else {
        peer_identity(settings, store, &recipient)?
    };
    let mut event = NewInboxEvent {
        id: format!("event-{}", uuid::Uuid::new_v4()),
        kind: "thread.message".into(),
        source: sender.conversation_id.clone(),
        payload: json!({"sender": sender_identity, "message": message}),
    };
    if let Some(id) = request_id {
        event.payload["request_id"] = json!(id);
    }
    let response = if let Some(stamp) = &request {
        event.payload["request"] = json!(stamp);
        let saved = repository
            .append_peer_request(&recipient.conversation_id, event, stamp.version - 1)?
            .ok_or_else(|| {
                WorkspaceError::Conflict(
                    "The request or a participant changed. Check spark request list --all.".into(),
                )
            })?;
        json!(saved)
    } else {
        if repository
            .append_inbox_event(&recipient.conversation_id, event)?
            .is_none()
        {
            return Err(WorkspaceError::Internal(
                "The message was not stored".into(),
            ));
        }
        json!({
            "ok": true,
            "conversation_id": recipient.conversation_id,
            "conversation_handle": recipient.conversation_handle,
        })
    };
    // Stored is accepted; record the outgoing segment before delivering so
    // self-sends stay chronologically ordered and lock-free.
    if let Err(error) = repository.record_outgoing_peer_message(
        &sender.conversation_id,
        &sender.project_path,
        recipient_identity,
        message,
        request.map(|stamp| json!(stamp)),
        request_id,
    ) {
        eprintln!(
            "Could not record outgoing peer message on conversation {}: {error}",
            sender.conversation_id
        );
    }
    // Stored is accepted; a delivery failure is the recipient's to show.
    let _ = process_conversation(settings, store, &recipient.conversation_id);
    Ok(response)
}

/// The event a trigger delivery appends.
pub(crate) fn trigger_post(request: &spark_triggers::TriggerActivationRequest) -> InboxPost {
    InboxPost {
        // A retried delivery carries the same id and is skipped as a duplicate.
        id: request
            .delivery_id
            .as_ref()
            .map(|delivery| format!("trigger:{}:{delivery}", request.trigger_id)),
        kind: "trigger.fired".into(),
        source: Some(request.trigger_id.clone()),
        payload: json!({"trigger_id": request.trigger_id, "trigger_name": request.trigger_name, "source_type": request.source_type, "source_payload": request.source_payload}),
    }
}

/// A launch context with whatever owner the caller supplied replaced by the
/// server-derived `owner` conversation; without one the run is unowned.
pub(crate) fn owned_launch_context(
    mut context: Map<String, Value>,
    owner: Option<&str>,
) -> Map<String, Value> {
    context.remove(OWNER_CONTEXT_KEY);
    if let Some(conversation_id) = owner {
        context.insert(
            OWNER_CONTEXT_KEY.into(),
            json!({ "conversation_id": conversation_id }),
        );
    }
    context
}

/// Hold the same project lock as close/stop until the launch is persisted.
/// Mission and standing-role conversations are roots, never spawned chats.
pub(crate) fn admit_launch<T>(
    settings: &SparkSettings,
    store: &Arc<ConversationStore>,
    owner: Option<&str>,
    retry: Option<&str>,
    start: impl FnOnce() -> WorkspaceResult<T>,
) -> WorkspaceResult<T> {
    use spark_storage::workspace_records::RecordRepository;
    let Some(owner) = owner else {
        return start();
    };
    let conversations = ConversationRepository::new(store.clone());
    for (id, project) in conversations.launch_lineage(owner)? {
        let mission = id.starts_with("mission-");
        if !mission && !id.starts_with("role-") {
            continue;
        }
        let scope = conversations.project_paths(&project)?;
        let records = if mission {
            RecordRepository::missions(&settings.data_dir, &scope.project_id)
        } else {
            RecordRepository::roles(&settings.data_dir, &scope.project_id)
        };
        return records.locked(|repo| {
            let (concurrent, total, kind, where_to_raise) = if mission {
                let mission = crate::missions::WorkspaceMissionService::load(repo, &scope, &id)?;
                if mission.closed.is_some() {
                    return Err(WorkspaceError::Conflict("Mission is closed.".into()));
                }
                let budget = mission.fields.budget;
                (
                    budget.concurrent_runs,
                    Some(budget.total_runs),
                    "Mission",
                    String::new(),
                )
            } else {
                let role = crate::roles::WorkspaceRoleService::load_for_conversation(repo, &id)?
                    .ok_or_else(|| WorkspaceError::Conflict("Role is no longer active.".into()))?;
                if role.stopped_at.is_some() {
                    return Err(WorkspaceError::Conflict("Role is stopped.".into()));
                }
                let budget = crate::roles::role_file(settings, &project, &role.name)?.budget;
                (
                    budget.concurrent_runs,
                    budget.total_runs,
                    "Role",
                    format!(" in roles/{}.md", role.name),
                )
            };
            let (active, launched) = conversations.launch_usage(&id, retry)?;
            let limit = if active >= concurrent {
                Some(format!("concurrent_runs ({concurrent})"))
            } else {
                total
                    .filter(|cap| retry.is_none() && launched >= *cap)
                    .map(|cap| format!("total_runs ({cap})"))
            };
            if let Some(limit) = limit {
                return Err(WorkspaceError::Conflict(format!(
                    "{kind} budget reached: {limit}. Wait for a run to finish, or ask the user to raise the budget{where_to_raise}."
                )));
            }
            start()
        });
    }
    start()
}

/// Adds a run launched from `conversation_id` to its roster, then reconciles
/// it at once so a run that already finished still reports. Delivers
/// nothing: the caller processes the conversation once it holds no lock.
pub(crate) fn register_launch(
    settings: &SparkSettings,
    store: &Arc<ConversationStore>,
    conversation_id: &str,
    run_id: &str,
    flow_name: &str,
    summary: &str,
) -> WorkspaceResult<()> {
    ConversationRepository::new(store.clone()).register_inbox_run(
        conversation_id,
        run_id,
        flow_name,
        summary,
    )?;
    if let Some(paths) = run_paths(settings, run_id)? {
        reconcile_run(settings, store, conversation_id, &paths, false)?;
    }
    Ok(())
}

/// Delivers a conversation's pending inbox events through its gate: a
/// mission or standing role under its own rules, a chat always. Takes the
/// mission or role record lock, so callers hold no record, turn or storage
/// lock.
pub fn process_conversation(
    settings: &SparkSettings,
    store: &Arc<ConversationStore>,
    conversation_id: &str,
) -> WorkspaceResult<()> {
    let Some(project) =
        ConversationRepository::new(store.clone()).conversation_project_path(conversation_id)?
    else {
        return Ok(());
    };
    let missions = crate::missions::WorkspaceMissionService::new(settings.clone(), store.clone());
    if missions
        .conversation_mission(&project, conversation_id)
        .is_some()
    {
        return missions.process(&project, conversation_id).map(drop);
    }
    let roles = crate::roles::WorkspaceRoleService::new(settings.clone(), store.clone());
    if let Some(role) = roles.conversation_role(&project, conversation_id) {
        return roles.process(&project, &role.name).map(drop);
    }
    deliver_inbox(settings, store, conversation_id, &project, None).map(drop)
}

/// Sends the pending inbox events, after `begin` when given, to the
/// conversation: an idle one starts a turn with them, a running one takes
/// them live, and otherwise they wait in the inbox for the next turn.
/// Messages held or queued in the conversation start first. Returns whether
/// a turn started. Runs under the gate's record lock, if any.
pub(crate) fn deliver_inbox(
    settings: &SparkSettings,
    store: &Arc<ConversationStore>,
    conversation_id: &str,
    project_path: &str,
    begin: Option<&str>,
) -> WorkspaceResult<bool> {
    let Some(runtime) = runtime(settings) else {
        return Ok(false);
    };
    let conversations = conversations(settings, store, &runtime);
    let through_seq = ConversationRepository::new(store.clone())
        .pending_inbox_events(conversation_id)?
        .last()
        .map_or(0, |event| event.seq);
    let delivery = if through_seq == 0 && begin.is_none() {
        InboxDelivery::Waiting
    } else {
        match conversations.deliver_inbox_batch(conversation_id, project_path, through_seq, begin) {
            Ok(delivery) => delivery,
            // The events stay pending for the next processing opportunity.
            Err(error) => {
                conversations.append_notice(
                    conversation_id,
                    project_path,
                    &format!(
                        "Could not start a turn for this conversation's inbox: {error}. Its events wait for the next turn."
                    ),
                )?;
                return Ok(false);
            }
        }
    };
    let prepared = match delivery {
        InboxDelivery::Started(prepared) => prepared,
        InboxDelivery::Joined => return Ok(false),
        InboxDelivery::Waiting => {
            match conversations.start_queued_turn(conversation_id, project_path)? {
                Some((prepared, _)) => prepared,
                None => return Ok(false),
            }
        }
    };
    complete_in_background(runtime.publish, conversations, prepared);
    Ok(true)
}

/// Completes a started turn and each message queued behind it on its own
/// thread; its completion then processes the inbox again. Committed changes
/// reach live clients through the store's commit notices; only transient
/// stream deltas are published here.
pub(crate) fn complete_in_background(
    publish: Arc<dyn Fn(LiveEnvelope) + Send + Sync>,
    conversations: WorkspaceConversationService,
    prepared: PreparedConversationTurn,
) {
    std::thread::spawn(move || {
        let (conversation, project_path) = (
            prepared.conversation_id.clone(),
            prepared.project_path.clone(),
        );
        let _ =
            conversations.complete_started_turn_with_progress_payloads(prepared, move |payload| {
                publish(crate::live::conversation_event_envelope(
                    &conversation,
                    &project_path,
                    payload,
                ));
            });
    });
}

/// A run tree's owner conversation and root record.
#[derive(Clone)]
pub(crate) struct RunOwner {
    pub conversation_id: String,
    pub paths: attractor_runtime::paths::RunRootPaths,
}

/// The reserved owner context: `{"conversation_id": ...}`.
fn internal(error: attractor_runtime::RuntimeStorageError) -> WorkspaceError {
    WorkspaceError::Internal(error.to_string())
}

fn run_paths(
    settings: &SparkSettings,
    run_id: &str,
) -> WorkspaceResult<Option<attractor_runtime::paths::RunRootPaths>> {
    attractor_runtime::RunStore::for_settings(settings)
        .find_run_root(run_id)
        .map_err(internal)
}

/// The owner recorded at the launch of `run_id`'s root, if any.
pub(crate) fn run_owner(
    settings: &SparkSettings,
    run_id: &str,
) -> WorkspaceResult<Option<RunOwner>> {
    let store = attractor_runtime::RunStore::for_settings(settings);
    let Some(owner) = store.run_owner(run_id).map_err(internal)? else {
        return Ok(None);
    };
    Ok(owner.owner_conversation_id.map(|conversation_id| RunOwner {
        conversation_id,
        paths: owner.root_paths,
    }))
}

pub fn run_owner_conversation_id(
    settings: &SparkSettings,
    run_id: &str,
) -> WorkspaceResult<Option<String>> {
    Ok(run_owner(settings, run_id)?.map(|owner| owner.conversation_id))
}

/// Hands a run tree's state to the conversation that owns it, and returns
/// whether its inbox changed. A report whose owner no longer exists is
/// discarded, never redirected.
pub fn deliver_run_events(
    settings: &SparkSettings,
    store: &Arc<ConversationStore>,
    run_id: &str,
) -> WorkspaceResult<bool> {
    let Some(owner) = run_owner(settings, run_id)? else {
        return Ok(false);
    };
    if ConversationRepository::new(store.clone())
        .conversation_project_path(&owner.conversation_id)?
        .is_none()
    {
        eprintln!(
            "Run {run_id} reports to conversation {}, which no longer exists; its report is discarded.",
            owner.conversation_id
        );
        return Ok(false);
    }
    let changed = reconcile_run(settings, store, &owner.conversation_id, &owner.paths, false)?;
    if changed {
        process_conversation(settings, store, &owner.conversation_id)?;
    }
    Ok(changed)
}

/// Startup recovery, once orphaned turns are settled: restores owned root
/// runs a crash left out of their roster (not finished runs already
/// reported, which a roster may have trimmed), reconciles every in-flight
/// roster run, then processes every live conversation with pending events.
pub fn recover(settings: &SparkSettings, store: &Arc<ConversationStore>) -> WorkspaceResult<()> {
    let repository = ConversationRepository::new(store.clone());
    let runs = attractor_runtime::RunStore::for_settings(settings);
    for (conversation_id, record) in runs.list_owned_root_runs().map_err(internal)? {
        if record.parent_run_id.is_some() {
            continue;
        }
        if repository
            .conversation_project_path(&conversation_id)?
            .is_some()
        {
            let status = attractor_runtime::normalize_run_status(record.status.trim());
            let reported = TERMINAL_RUN_STATUSES
                .contains(&status.as_str())
                .then(|| report_id(&record.run_id, &status));
            let _ = repository.restore_inbox_run(
                &conversation_id,
                &record.run_id,
                &record.flow_name,
                record.title.as_deref().unwrap_or_default(),
                Some(record.started_at.trim()).filter(|started| !started.is_empty()),
                reported.as_deref(),
            );
        }
    }
    for (conversation_id, run_id) in repository.in_flight_inbox_runs()? {
        if let Some(paths) = run_paths(settings, &run_id)? {
            let _ = reconcile_run(settings, store, &conversation_id, &paths, true);
        }
    }
    for (conversation_id, _) in repository.pending_inbox_conversations()? {
        let _ = process_conversation(settings, store, &conversation_id);
    }
    Ok(())
}

/// The id of a run tree's terminal or recovery-wait report.
fn report_id(root_id: &str, status: &str) -> String {
    format!("{root_id}:{status}")
}

/// Reconciles an owned run tree into its owner's inbox: appends its
/// questions once per owning run and question id, its terminal or
/// recovery-wait event once, and its roster status. `recovering` accepts
/// terminal runs whose result is still pending (after a restart no executor
/// remains to replace it). Returns whether the inbox changed.
pub(crate) fn reconcile_run(
    settings: &SparkSettings,
    store: &Arc<ConversationStore>,
    conversation_id: &str,
    paths: &attractor_runtime::paths::RunRootPaths,
    recovering: bool,
) -> WorkspaceResult<bool> {
    let runs = attractor_runtime::RunStore::for_settings(settings);
    let root_id = &paths.run_id;
    let mut changed = false;
    let Some(record) = runs.read_run_record(paths).map_err(internal)? else {
        return Ok(false);
    };
    let status = attractor_runtime::normalize_run_status(record.status.trim());
    // Unanswered gates remain in the event log after termination, but can no longer block work.
    let questions = if TERMINAL_RUN_STATUSES.contains(&status.as_str()) {
        vec![]
    } else {
        let response = attractor_api::AttractorApiService::new(settings.clone())
            .list_pipeline_questions(root_id);
        if response.status_code != 200 {
            return Err(WorkspaceError::Internal(response.body.to_string()));
        }
        response.body["questions"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    };
    for mut question in questions.iter().cloned() {
        question["root_run_id"] = json!(root_id);
        let question_id = question["question_id"].as_str().unwrap_or_default();
        let source = question["run_id"].as_str().unwrap_or(root_id).to_string();
        changed |= append(
            store,
            conversation_id,
            InboxPost {
                id: Some(format!("question:{source}:{question_id}")),
                kind: "run.question".into(),
                source: Some(source.clone()),
                payload: question,
            },
            &source,
        )?;
    }
    // Gate records can still say waiting while their answer is being consumed.
    // Recovery decisions are the only non-question waits.
    let recovery_wait = status == "waiting"
        && record.outcome_reason_code.as_deref() == Some("recovery_decision_required");
    let roster_status = if !questions.is_empty() || recovery_wait {
        "waiting"
    } else if status == "waiting" {
        "running"
    } else {
        &status
    };
    let kind = match status.as_str() {
        "completed" => Some("run.completed"),
        "failed" | "validation_error" => Some("run.failed"),
        "canceled" => Some("run.canceled"),
        "waiting" if questions.is_empty() && recovery_wait => Some("run.waiting"),
        _ => None,
    };
    if let Some(kind) = kind {
        if recovering
            || kind == "run.waiting"
            || !runs
                .read_result(paths)
                .map_err(internal)?
                .is_some_and(|result| result.state == "pending")
        {
            changed |= append(
                store,
                conversation_id,
                InboxPost {
                    id: Some(report_id(root_id, &status)),
                    kind: kind.into(),
                    source: Some(root_id.clone()),
                    payload: json!({"status": status, "flow_name": record.flow_name, "outcome": record.outcome, "error": record.last_error}),
                },
                root_id,
            )?;
        } else {
            return Ok(changed);
        }
    }
    changed |= ConversationRepository::new(store.clone()).set_inbox_run_status(
        conversation_id,
        root_id,
        roster_status,
    )?;
    Ok(changed)
}
