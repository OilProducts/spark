//! A joined project addresses a board on one directly linked Spark. Project
//! paths belong to that machine, so never normalize them on the client.
use serde_json::{json, Value};
use spark_common::settings::SparkSettings;
use spark_storage::{BoardBinding, ConversationStore};

use crate::environments::{self, encode};
use crate::{WorkspaceError, WorkspaceResult};

pub fn board_key(environment: &str, project: &str) -> String {
    format!("{environment}:{project}")
}

fn invalid_response() -> WorkspaceError {
    WorkspaceError::ServiceUnavailable("Invalid response from the board host.".into())
}

// Trigger errors may be persisted or shown in Overview. Never echo a remote
// error body, query string or a partial response into those records.
fn remote_error(error: WorkspaceError) -> WorkspaceError {
    match error {
        WorkspaceError::Forbidden(_) => WorkspaceError::Forbidden(
            "The board host refused this link. Check the pairing on both machines.".into(),
        ),
        WorkspaceError::NotFound(_) => WorkspaceError::NotFound(
            "Board unavailable. Check the link, host project and topic.".into(),
        ),
        WorkspaceError::Conflict(_) => WorkspaceError::Conflict(
            "Board conflict. Check the host board and any reused client post ID.".into(),
        ),
        WorkspaceError::Validation(_) => {
            WorkspaceError::Validation("The host rejected the board request.".into())
        }
        _ => WorkspaceError::ServiceUnavailable("Could not reach the board host.".into()),
    }
}

fn get(settings: &SparkSettings, host: &BoardBinding, path: &str) -> WorkspaceResult<Value> {
    let page = environments::linked_request(settings, &host.environment_id, path, None).map_err(
        |error| match error {
            WorkspaceError::Conflict(_) => WorkspaceError::Conflict(
                "The project now uses a different board. Connect directly to its host.".into(),
            ),
            other => remote_error(other),
        },
    )?;
    if page["board_key"] != board_key(&host.environment_id, &host.project_path)
        || page.get("binding") != Some(&Value::Null)
    {
        return Err(WorkspaceError::Conflict(
            "This project is no longer the board host. Check the linked machine.".into(),
        ));
    }
    Ok(page)
}

pub fn resolve_host(
    settings: &SparkSettings,
    store: &ConversationStore,
    environment: &str,
    selector: &str,
) -> WorkspaceResult<BoardBinding> {
    let link = environments::resolve_environment(settings, store, environment)?
        .ok_or_else(|| WorkspaceError::Validation("Choose a linked machine.".into()))?;
    let projects =
        environments::link_projects(settings, &link.environment_id).map_err(remote_error)?;
    let mut matches = projects
        .as_array()
        .ok_or_else(invalid_response)?
        .iter()
        .filter(|p| {
            p["project_path"] == selector
                || p["project_id"] == selector
                || p["display_name"]
                    .as_str()
                    .is_some_and(|s| s.eq_ignore_ascii_case(selector))
        });
    let project = matches.next().ok_or_else(|| {
        WorkspaceError::NotFound(
            "Project not found on the linked machine. Use its name, ID or absolute path.".into(),
        )
    })?;
    if matches.next().is_some() {
        return Err(WorkspaceError::Validation(
            "Ambiguous project. Use the project's absolute path or ID on the host.".into(),
        ));
    }
    let host = BoardBinding {
        environment_id: link.environment_id,
        project_path: project["project_path"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(invalid_response)?
            .to_owned(),
    };
    let status = get(
        settings,
        &host,
        &format!(
            "/workspace/api/board/binding?project_path={}",
            encode(&host.project_path)
        ),
    )
    .map_err(|error| match error {
        WorkspaceError::NotFound(_) | WorkspaceError::Validation(_) => WorkspaceError::Validation(
            "The project is unavailable or the host needs an upgrade for board sharing.".into(),
        ),
        other => other,
    })?;
    if status["can_post"] != true {
        return Err(WorkspaceError::Forbidden(
            "This link cannot post. Pair the machines again.".into(),
        ));
    }
    Ok(host)
}

pub fn remote_topics(
    settings: &SparkSettings,
    host: &BoardBinding,
    search: &str,
    before: Option<i64>,
    limit: usize,
) -> WorkspaceResult<Value> {
    let mut path = format!(
        "/workspace/api/board?project_path={}&limit={limit}&q={}",
        encode(&host.project_path),
        encode(search)
    );
    if let Some(id) = before {
        path.push_str(&format!("&before={id}"));
    }
    let page = get(settings, host, &path)?;
    if !page["topics"].is_array() || !page["has_more"].is_boolean() {
        return Err(invalid_response());
    }
    Ok(page)
}

pub fn remote_thread(
    settings: &SparkSettings,
    host: &BoardBinding,
    topic: i64,
    last: usize,
    before: Option<i64>,
    after: Option<i64>,
) -> WorkspaceResult<Value> {
    let mut path = format!(
        "/workspace/api/board/{topic}?project_path={}&last={last}",
        encode(&host.project_path)
    );
    if let Some(id) = after {
        path.push_str(&format!("&after={id}"));
    }
    if let Some(id) = before {
        path.push_str(&format!("&before={id}"));
    }
    let page = get(settings, host, &path)?;
    // Never advance a follow cursor from an out-of-order or truncated page.
    let latest = page["topic"]["last_id"]
        .as_i64()
        .ok_or_else(invalid_response)?;
    let replies = page["replies"].as_array().ok_or_else(invalid_response)?;
    let more = page["has_more"].as_bool().ok_or_else(invalid_response)?;
    let mut previous = after.unwrap_or(topic).max(topic);
    if page["topic"]["id"] != topic
        || latest < topic
        || replies.len() > last
        || (more && replies.len() != last)
        || !page["message"].is_string()
    {
        return Err(invalid_response());
    }
    for reply in replies {
        let id = reply["id"].as_i64().ok_or_else(invalid_response)?;
        if id <= previous
            || id > latest
            || before.is_some_and(|bound| id >= bound)
            || !reply["author"].as_str().is_some_and(|s| {
                !s.is_empty() && s.len() <= 512 && !s.chars().any(char::is_control)
            })
            || !reply["message"].is_string()
        {
            return Err(invalid_response());
        }
        previous = id;
    }
    if after.is_some() && (previous < latest) != more {
        return Err(invalid_response());
    }
    Ok(page)
}

pub fn remote_post(
    settings: &SparkSettings,
    host: &BoardBinding,
    topic: Option<i64>,
    subject: Option<&str>,
    message: &str,
    author: &str,
    client_post_id: Option<&str>,
) -> WorkspaceResult<Value> {
    let mut body = json!({
        "project_path": host.project_path,
        "board_key": board_key(&host.environment_id, &host.project_path),
        "message": message,
        "client_post_id": client_post_id,
    });
    if author != "user" {
        body["sender_handle"] = json!(author);
    }
    let path = if let Some(id) = topic {
        format!("/workspace/api/board/{id}/replies")
    } else {
        body["subject"] = json!(subject);
        "/workspace/api/board".into()
    };
    let result = environments::linked_request(settings, &host.environment_id, &path, Some(&body))
        .map_err(remote_error);
    match result {
        Ok(value)
            if value["id"].as_i64().is_some_and(|id| id > 0)
                && value.get("duplicate").is_none_or(Value::is_boolean)
                && (topic.is_none()
                    || value["notification_errors"]
                        .as_array()
                        .is_some_and(|errors| errors.iter().all(Value::is_string))) =>
        {
            Ok(value)
        }
        Ok(_) | Err(WorkspaceError::ServiceUnavailable(_)) => {
            Err(WorkspaceError::ServiceUnavailable(
                "Could not confirm the post. Check the host board before resubmitting. Nothing was queued.".into(),
            ))
        }
        Err(error) => Err(error),
    }
}
