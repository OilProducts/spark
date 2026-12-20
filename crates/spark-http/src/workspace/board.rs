//! One board per local project. A saved join changes the destination for
//! local callers only. An incoming peer can never use this Spark as a relay.
use std::sync::Arc;

use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use spark_storage::{
    normalize_conversation_handle, BoardBinding, ConversationStore, ProjectRegistry, StorageError,
};
use spark_workspace::board;
use spark_workspace::{WorkspaceError, WorkspaceResult, WorkspaceTriggerService};

use super::extract::{json_payload, query_payload};
use super::{blocking_json, forbidden_caller, ApiResult};
use crate::background::publish_trigger_upserts;
use crate::{HttpAppState, Principal};

pub(super) fn router() -> Router<HttpAppState> {
    Router::new()
        .route("/board", get(list).post(open))
        .route("/board/binding", get(status).put(join).delete(leave))
        .route("/board/{id}", get(read))
        .route("/board/{id}/replies", post(reply))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct List {
    project_path: String,
    limit: Option<usize>,
    before: Option<i64>,
    #[serde(default)]
    q: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Read {
    project_path: String,
    last: Option<usize>,
    before: Option<i64>,
    after: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Post {
    project_path: String,
    subject: Option<String>,
    message: String,
    client_post_id: Option<String>,
    board_key: Option<String>,
    sender_handle: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Join {
    project_path: String,
    environment: String,
    project: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BindingQuery {
    project_path: String,
    board_key: Option<String>,
}

struct Board {
    project: String,
    binding: Option<BoardBinding>,
}

impl Board {
    fn load(store: &ConversationStore, path: &str) -> WorkspaceResult<Self> {
        let project = ProjectRegistry::new(store.home_dir())
            .read_project_record(path)?
            .ok_or_else(|| WorkspaceError::NotFound("Unknown board project.".into()))?
            .project_path;
        let binding = store.database().board_binding(&project)?;
        Ok(Self { project, binding })
    }

    fn key(&self, store: &ConversationStore) -> String {
        match &self.binding {
            Some(host) => board::board_key(&host.environment_id, &host.project_path),
            None => board::board_key(store.environment_id(), &self.project),
        }
    }

    fn check(
        &self,
        caller: &Principal,
        store: &ConversationStore,
        key: Option<&str>,
    ) -> WorkspaceResult<()> {
        if self.binding.is_some() && matches!(caller, Principal::Peer { .. }) {
            return Err(WorkspaceError::Conflict(
                "This project uses a board on another machine. Connect directly to the host."
                    .into(),
            ));
        }
        if key.is_some_and(|expected| expected != self.key(store)) {
            return Err(changed());
        }
        Ok(())
    }

    fn describe(
        &self,
        store: &ConversationStore,
        caller: &Principal,
        mut page: Value,
    ) -> WorkspaceResult<Value> {
        let permitted = match author(store, caller, &self.project, None) {
            Ok(_) => self.binding.is_none() || !matches!(caller, Principal::Peer { .. }),
            Err(WorkspaceError::Forbidden(_)) => false,
            Err(error) => return Err(error),
        };
        page["can_post"] = json!(permitted && page["can_post"] != false);
        page["binding"] = json!(self.binding);
        page["board_key"] = json!(self.key(store));
        Ok(page)
    }

    fn bind(
        mut self,
        state: HttpAppState,
        desired: Option<BoardBinding>,
    ) -> WorkspaceResult<Value> {
        let store = &state.conversation_store;
        if !store.database().set_board_binding(
            &self.project,
            self.binding.as_ref(),
            desired.as_ref(),
        )? {
            return Err(changed());
        }
        self.binding = desired;
        // Binding and disarming follows committed together. Refresh live
        // views independently so a notification error never undoes a join.
        let triggers = WorkspaceTriggerService::new((*state.settings).clone(), store.clone());
        match triggers.list_triggers(Some(&self.project)) {
            Ok(rows) => {
                for row in rows
                    .into_iter()
                    .filter(|row| row.source_type == "board_reply")
                {
                    state
                        .live_hub
                        .publish(spark_workspace::live::trigger_upsert_envelope(&json!(row)));
                }
            }
            Err(error) => eprintln!("Board changed but trigger refresh failed: {error}"),
        }
        state
            .live_hub
            .publish_settings_change("workspace", "triggers", None, Value::Null);
        self.describe(store, &Principal::LocalOwner, json!({}))
    }
}

fn changed() -> WorkspaceError {
    WorkspaceError::Conflict(
        "The project's board changed. Refresh and check the destination.".into(),
    )
}

async fn status(
    State(store): State<Arc<ConversationStore>>,
    Extension(caller): Extension<Principal>,
    query: Result<Query<BindingQuery>, QueryRejection>,
) -> ApiResult<Value> {
    let q = query_payload(query)?;
    blocking_json(move || {
        let board = Board::load(&store, &q.project_path)?;
        board.describe(&store, &caller, json!({}))
    })
    .await
}

async fn join(
    State(state): State<HttpAppState>,
    Extension(caller): Extension<Principal>,
    body: Result<Json<Join>, JsonRejection>,
) -> ApiResult<Value> {
    if !matches!(caller, Principal::LocalOwner) {
        return Err(forbidden_caller().into());
    }
    let body = json_payload(body)?;
    blocking_json(move || {
        let board = Board::load(&state.conversation_store, &body.project_path)?;
        if board.binding.is_some() {
            return Err(WorkspaceError::Conflict(
                "Leave the current board before joining another.".into(),
            ));
        }
        let target = board::resolve_host(
            &state.settings,
            &state.conversation_store,
            &body.environment,
            &body.project,
        )?;
        board.bind(state, Some(target))
    })
    .await
}

async fn leave(
    State(state): State<HttpAppState>,
    Extension(caller): Extension<Principal>,
    query: Result<Query<BindingQuery>, QueryRejection>,
) -> ApiResult<Value> {
    if !matches!(caller, Principal::LocalOwner) {
        return Err(forbidden_caller().into());
    }
    let q = query_payload(query)?;
    blocking_json(move || {
        let board = Board::load(&state.conversation_store, &q.project_path)?;
        board.check(&caller, &state.conversation_store, q.board_key.as_deref())?;
        if board.binding.is_none() {
            return Err(WorkspaceError::Conflict(
                "This project already uses its local board.".into(),
            ));
        }
        board.bind(state, None)
    })
    .await
}

fn author(
    store: &ConversationStore,
    caller: &Principal,
    project: &str,
    sender: Option<&str>,
) -> WorkspaceResult<String> {
    // Only a paired Spark can assert a handle on its own machine. Neither
    // a local chat nor a remote body chooses the machine suffix.
    if sender.is_some() && !matches!(caller, Principal::Peer { .. }) {
        return Err(forbidden_caller());
    }
    match caller {
        Principal::Peer {
            environment_id: Some(id),
            ..
        } => {
            let name = match sender {
                None => "user",
                Some(s)
                    if !s.is_empty() && s.len() <= 256 && normalize_conversation_handle(s) == s =>
                {
                    s
                }
                _ => return Err(forbidden_caller()),
            };
            Ok(format!("{name}@{id}"))
        }
        Principal::LocalOwner => Ok("user".into()),
        Principal::Peer { .. } => Err(forbidden_caller()),
        Principal::Conversation { conversation_id } => {
            let row = store
                .database()
                .read(|r| r.conversation_row(conversation_id))?;
            let chat = row
                .and_then(|row| row.payload)
                .ok_or_else(forbidden_caller)?;
            if chat["project_path"] != project || chat["scope"] != "workspace" {
                return Err(forbidden_caller());
            }
            chat["handle"]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(forbidden_caller)
        }
    }
}

fn page(size: Option<usize>, before: Option<i64>, after: Option<i64>) -> WorkspaceResult<usize> {
    let size = size.unwrap_or(20);
    if !(1..=100).contains(&size) {
        return Err(WorkspaceError::Validation(
            "Page size must be 1 to 100.".into(),
        ));
    }
    if before.is_some() && after.is_some() || before.or(after).is_some_and(|v| v <= 0) {
        return Err(WorkspaceError::Validation(
            "Supply at most one positive before or after ID.".into(),
        ));
    }
    Ok(size)
}

fn message(text: &str) -> WorkspaceResult<&str> {
    let text = text.trim();
    if text.is_empty() || text.len() > 16 * 1024 || text.contains('\0') {
        return Err(WorkspaceError::Validation(
            "Enter a message of up to 16 KiB without null characters.".into(),
        ));
    }
    Ok(text)
}

fn missing() -> WorkspaceError {
    WorkspaceError::NotFound("Unknown board topic.".into())
}

async fn list(
    State(state): State<HttpAppState>,
    Extension(caller): Extension<Principal>,
    query: Result<Query<List>, QueryRejection>,
) -> ApiResult<Value> {
    let q = query_payload(query)?;
    blocking_json(move || {
        let store = &state.conversation_store;
        let board = Board::load(store, &q.project_path)?;
        board.check(&caller, store, None)?;
        let limit = page(q.limit, q.before, None)?;
        let search = q.q.trim();
        if search.chars().count() > 160 || search.contains('\0') {
            return Err(WorkspaceError::Validation(
                "Search text must be at most 160 characters without null characters.".into(),
            ));
        }
        let page = match &board.binding {
            Some(host) => board::remote_topics(&state.settings, host, search, q.before, limit)?,
            None => store
                .database()
                .read(|r| r.board_topics(&board.project, search, q.before, limit))?,
        };
        board.describe(store, &caller, page)
    })
    .await
}

async fn read(
    State(state): State<HttpAppState>,
    Extension(caller): Extension<Principal>,
    Path(id): Path<i64>,
    query: Result<Query<Read>, QueryRejection>,
) -> ApiResult<Value> {
    let q = query_payload(query)?;
    blocking_json(move || {
        let store = &state.conversation_store;
        let board = Board::load(store, &q.project_path)?;
        board.check(&caller, store, None)?;
        let last = page(q.last, q.before, q.after)?;
        let page = match &board.binding {
            Some(host) => board::remote_thread(&state.settings, host, id, last, q.before, q.after)?,
            None => store
                .database()
                .read(|r| r.board_thread(&board.project, id, q.before, q.after, last))?
                .ok_or_else(missing)?,
        };
        board.describe(store, &caller, page)
    })
    .await
}

async fn open(
    State(state): State<HttpAppState>,
    Extension(caller): Extension<Principal>,
    body: Result<Json<Post>, JsonRejection>,
) -> ApiResult<Value> {
    let post = json_payload(body)?;
    blocking_json(move || publish(state, caller, None, post)).await
}

async fn reply(
    State(state): State<HttpAppState>,
    Extension(caller): Extension<Principal>,
    Path(topic): Path<i64>,
    body: Result<Json<Post>, JsonRejection>,
) -> ApiResult<Value> {
    let post = json_payload(body)?;
    blocking_json(move || publish(state, caller, Some(topic), post)).await
}

fn write_error(err: StorageError) -> WorkspaceError {
    match err {
        StorageError::InvalidConversationInput { reason } => WorkspaceError::Conflict(reason),
        other => other.into(),
    }
}

fn publish(
    state: HttpAppState,
    caller: Principal,
    topic: Option<i64>,
    post: Post,
) -> WorkspaceResult<Value> {
    let store = &state.conversation_store;
    let board = Board::load(store, &post.project_path)?;
    board.check(&caller, store, post.board_key.as_deref())?;
    let author = author(
        store,
        &caller,
        &board.project,
        post.sender_handle.as_deref(),
    )?;
    let message = message(&post.message)?;
    let subject = post.subject.as_deref().map(str::trim);
    if topic.is_some() == subject.is_some()
        || subject.is_some_and(|s| {
            s.is_empty() || s.chars().count() > 160 || s.chars().any(char::is_control)
        })
    {
        return Err(WorkspaceError::Validation(
            "Only a new topic requires a one-line subject of 1 to 160 characters.".into(),
        ));
    }
    let key = post.client_post_id.as_deref();
    if key.is_some_and(|s| {
        s.is_empty()
            || s.len() > 128
            || !s
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    }) {
        return Err(WorkspaceError::Validation("Invalid client_post_id.".into()));
    }
    if let Some(host) = &board.binding {
        return board::remote_post(&state.settings, host, topic, subject, message, &author, key);
    }
    let project = board.project;
    let Some(topic) = topic else {
        let (id, inserted) = store
            .database()
            .create_board_topic_once(&project, &author, subject.unwrap(), message, key)
            .map_err(write_error)?;
        let mut value = json!({"id":id});
        if !inserted {
            value["duplicate"] = json!(true);
        }
        return Ok(value);
    };
    let (id, inserted) = store
        .database()
        .reply_to_board_topic_once(&project, topic, &author, message, key)
        .map_err(write_error)?
        .ok_or_else(missing)?;
    if !inserted {
        return Ok(json!({"id":id,"duplicate":true,"notification_errors":[]}));
    }
    let sender = match &caller {
        Principal::Conversation { conversation_id } => Some(conversation_id.as_str()),
        _ => None,
    };
    // The reply has committed. Report notification failures separately.
    let service = WorkspaceTriggerService::new((*state.settings).clone(), state.conversation_store);
    let mut errors = match service.dispatch_board_reply(&project, topic, id, sender, &author) {
        Ok(outcomes) => {
            let errors = outcomes
                .iter()
                .filter(|o| o.status != "success")
                .map(|o| format!("{}: {}", o.trigger_id, o.message))
                .collect();
            publish_trigger_upserts(&state.live_hub, outcomes);
            errors
        }
        Err(error) => vec![error.detail()],
    };
    if !errors.is_empty() && matches!(caller, Principal::Peer { .. }) {
        // Trigger diagnostics belong to the host.
        errors = vec!["Check the board host's triggers for details.".into()];
    }
    Ok(json!({"id": id, "notification_errors": errors}))
}
