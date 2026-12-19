//! A board belongs to a registered project. Linked clients can browse, but
//! only the local owner and that project's live chats can speak here.
use std::sync::Arc;

use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use spark_common::settings::SparkSettings;
use spark_storage::{ConversationStore, ProjectRegistry};
use spark_workspace::{WorkspaceError, WorkspaceResult, WorkspaceTriggerService};

use super::extract::{json_payload, query_payload};
use super::{blocking_json, forbidden_caller, ApiResult};
use crate::background::publish_trigger_upserts;
use crate::live_hub::WorkspaceLiveHub;
use crate::{HttpAppState, Principal};

pub(super) fn router() -> Router<HttpAppState> {
    Router::new()
        .route("/board", get(list).post(open))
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
struct Topic {
    project_path: String,
    subject: String,
    message: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    project_path: String,
    message: String,
}

fn project(store: &ConversationStore, path: &str) -> WorkspaceResult<String> {
    ProjectRegistry::new(store.home_dir())
        .read_project_record(path)?
        .map(|record| record.project_path)
        .ok_or_else(|| WorkspaceError::NotFound("Unknown board project.".into()))
}

fn author(store: &ConversationStore, caller: &Principal, project: &str) -> WorkspaceResult<String> {
    match caller {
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
    State(store): State<Arc<ConversationStore>>,
    query: Result<Query<List>, QueryRejection>,
) -> ApiResult<Value> {
    let q = query_payload(query)?;
    blocking_json(move || {
        let project = project(&store, &q.project_path)?;
        let limit = page(q.limit, q.before, None)?;
        let search = q.q.trim();
        if search.chars().count() > 160 || search.contains('\0') {
            return Err(WorkspaceError::Validation(
                "Search text must be at most 160 characters without null characters.".into(),
            ));
        }
        Ok(store
            .database()
            .read(|r| r.board_topics(&project, search, q.before, limit))?)
    })
    .await
}

async fn read(
    State(store): State<Arc<ConversationStore>>,
    Path(id): Path<i64>,
    query: Result<Query<Read>, QueryRejection>,
) -> ApiResult<Value> {
    let q = query_payload(query)?;
    blocking_json(move || {
        let project = project(&store, &q.project_path)?;
        let last = page(q.last, q.before, q.after)?;
        store
            .database()
            .read(|r| r.board_thread(&project, id, q.before, q.after, last))?
            .ok_or_else(missing)
    })
    .await
}

async fn open(
    Extension(caller): Extension<Principal>,
    State(store): State<Arc<ConversationStore>>,
    body: Result<Json<Topic>, JsonRejection>,
) -> ApiResult<Value> {
    let topic = json_payload(body)?;
    blocking_json(move || {
        let project = project(&store, &topic.project_path)?;
        let author = author(&store, &caller, &project)?;
        let subject = topic.subject.trim();
        if subject.is_empty()
            || subject.chars().count() > 160
            || subject.chars().any(char::is_control)
        {
            return Err(WorkspaceError::Validation(
                "Enter a one-line subject of 1 to 160 characters.".into(),
            ));
        }
        let id = store.database().create_board_topic(
            &project,
            &author,
            subject,
            message(&topic.message)?,
        )?;
        Ok(json!({"id": id}))
    })
    .await
}

async fn reply(
    Extension(caller): Extension<Principal>,
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    State(hub): State<Arc<WorkspaceLiveHub>>,
    Path(topic): Path<i64>,
    body: Result<Json<Reply>, JsonRejection>,
) -> ApiResult<Value> {
    let reply = json_payload(body)?;
    blocking_json(move || {
        let project = project(&store, &reply.project_path)?;
        let author = author(&store, &caller, &project)?;
        let id = store
            .database()
            .reply_to_board_topic(&project, topic, &author, message(&reply.message)?)?
            .ok_or_else(missing)?;
        let sender = match &caller {
            Principal::Conversation { conversation_id } => Some(conversation_id.as_str()),
            _ => None,
        };
        // The reply has committed. Report notification failures separately so
        // clients never ask the user to post a second copy.
        let service = WorkspaceTriggerService::new((*settings).clone(), store);
        let errors = match service.dispatch_board_reply(&project, topic, id, sender, &author) {
            Ok(outcomes) => {
                let errors = outcomes
                    .iter()
                    .filter(|o| o.status != "success")
                    .map(|o| format!("{}: {}", o.trigger_id, o.message))
                    .collect();
                publish_trigger_upserts(&hub, outcomes);
                errors
            }
            Err(error) => vec![error.detail()],
        };
        Ok(json!({"id": id, "notification_errors": errors}))
    })
    .await
}
