//! Project message board text views and topic-follow trigger management.

use std::fmt::Write as _;

use serde_json::{json, Value};

use crate::client::{failure_output, inert, request_json, unreadable_json, Tokens};
use crate::conversations::{check_trigger_armed, text_of};
use crate::output::{json_error, success_json, CommandOutput};
use crate::plan::{encode, query};
use crate::{ApiRequestPlan, HttpMethod, EXIT_GENERAL_FAILURE};

pub(crate) const BOARD_MAX_TEXT_CHARS: usize = 160;
pub(crate) const BOARD_MAX_MESSAGE_BYTES: usize = 16 * 1024;
pub(crate) const BOARD_MAX_CLIENT_POST_ID_LEN: usize = 128;

/// Splits `<project>@<environment>` at the rightmost `@`, keeping both sides untouched.
pub(crate) fn split_board_join_target(raw: &str) -> Result<(&str, &str), String> {
    let Some((project, environment)) = raw.rsplit_once('@') else {
        return Err("Expected <project>@<environment> (split at the last '@').".to_string());
    };
    if project.trim().is_empty() || environment.trim().is_empty() {
        return Err(
            "Both <project> and <environment> in <project>@<environment> must be non-empty."
                .to_string(),
        );
    }
    Ok((project, environment))
}

pub(crate) fn valid_client_post_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= BOARD_MAX_CLIENT_POST_ID_LEN
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
}

fn binding_host(payload: &Value) -> Option<String> {
    let binding = payload.get("binding")?.as_object()?;
    let env_id = binding.get("environment_id")?.as_str()?.trim();
    let project = binding.get("project_path")?.as_str()?.trim();
    if env_id.is_empty() || project.is_empty() {
        return None;
    }
    Some(format!("{project}@{env_id}"))
}

fn write_shared_board_header(text: &mut String, payload: &Value) {
    if let Some(host) = binding_host(payload) {
        if payload["can_post"] == false {
            let _ = writeln!(text, "Shared board: {host} (read-only)");
        } else {
            let _ = writeln!(text, "Shared board: {host}");
        }
    }
}

pub(crate) fn board_list_text(payload: &Value) -> String {
    let mut text = String::new();
    write_shared_board_header(&mut text, payload);
    let topics = payload["topics"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    if topics.is_empty() {
        text.push_str("No board topics found.\n");
        return text;
    }
    let mut oldest_last_id = None;
    for topic in topics {
        let Some(topic) = topic.as_object() else {
            continue;
        };
        let id = topic.get("id").and_then(Value::as_i64).unwrap_or_default();
        let subject = topic
            .get("subject")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        let author = topic
            .get("author")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        let updated_at = topic
            .get("updated_at")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        let reply_count = topic
            .get("reply_count")
            .and_then(Value::as_u64)
            .unwrap_or_default();
        let last_id = topic.get("last_id").and_then(Value::as_i64).unwrap_or(id);
        oldest_last_id = Some(last_id);
        let reply_word = if reply_count == 1 { "reply" } else { "replies" };
        let _ = writeln!(text, "#{id} {subject}");
        let _ = writeln!(
            text,
            "  by {author} | {reply_count} {reply_word} | updated {updated_at} | last_id {last_id}"
        );
    }
    if payload["has_more"] == true {
        match oldest_last_id {
            Some(cursor) if cursor > 0 => {
                let _ = writeln!(
                    text,
                    "More topics available; pass --before {cursor} for older topics."
                );
            }
            _ => {
                let _ = writeln!(text, "More topics available.");
            }
        }
    }
    text
}

pub(crate) fn board_read_text(payload: &Value) -> String {
    let topic = &payload["topic"];
    let id = topic["id"].as_i64().unwrap_or_default();
    let subject = topic["subject"].as_str().unwrap_or_default().trim();
    let author = topic["author"].as_str().unwrap_or_default().trim();
    let created_at = topic["created_at"].as_str().unwrap_or_default().trim();
    let reply_count = topic["reply_count"].as_u64().unwrap_or_default();
    let reply_word = if reply_count == 1 { "reply" } else { "replies" };
    let message = payload["message"].as_str().unwrap_or_default();

    let mut text = String::new();
    write_shared_board_header(&mut text, payload);
    let _ = writeln!(text, "#{id} {subject}");
    let _ = writeln!(
        text,
        "by {author} at {created_at} ({reply_count} {reply_word})"
    );
    text.push('\n');
    text.push_str(message);
    if !message.ends_with('\n') {
        text.push('\n');
    }

    let replies = payload["replies"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    if replies.is_empty() {
        if reply_count == 0 {
            text.push_str("\n(no replies)\n");
        } else {
            text.push_str("\n(no replies in this page)\n");
        }
        return text;
    }

    text.push_str("\nReplies:\n");
    for reply in replies {
        let reply_id = reply["id"].as_i64().unwrap_or_default();
        let reply_author = reply["author"].as_str().unwrap_or_default().trim();
        let reply_created_at = reply["created_at"].as_str().unwrap_or_default().trim();
        let reply_message = reply["message"].as_str().unwrap_or_default();
        let _ = writeln!(text, "\n[#{reply_id} {reply_created_at}] {reply_author}:");
        text.push_str(reply_message);
        if !reply_message.ends_with('\n') {
            text.push('\n');
        }
    }

    if payload["has_more"] == true {
        let first_id = replies.first().and_then(|r| r["id"].as_i64());
        let last_id = replies.last().and_then(|r| r["id"].as_i64());
        match (first_id, last_id) {
            (Some(first), Some(last)) if first > 0 && last > 0 => {
                let _ = writeln!(
                    text,
                    "\nMore replies available; pass --before {first} for older or --after {last} for newer."
                );
            }
            _ => {
                let _ = writeln!(text, "\nMore replies available.");
            }
        }
    }
    text
}

pub(crate) fn board_post_text(payload: &Value) -> String {
    let id = payload["id"].as_i64().unwrap_or_default();
    if payload["duplicate"] == true {
        format!("Topic #{id} already posted (duplicate retry).\n")
    } else {
        format!("Posted topic #{id}.\n")
    }
}

pub(crate) fn board_reply_text(topic_id: i64, payload: &Value) -> String {
    let id = payload["id"].as_i64().unwrap_or_default();
    let mut text = if payload["duplicate"] == true {
        format!("Reply #{id} to topic #{topic_id} already posted (duplicate retry).\n")
    } else {
        format!("Posted reply #{id} to topic #{topic_id}.\n")
    };
    if let Some(errors) = payload["notification_errors"].as_array() {
        let messages = errors
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .collect::<Vec<_>>();
        if !messages.is_empty() {
            text.push_str("Notification errors:\n");
            for message in messages {
                let _ = writeln!(text, "  - {message}");
            }
        }
    }
    text
}

pub(crate) fn board_status_text(payload: &Value) -> String {
    let mut text = String::new();
    match binding_host(payload) {
        Some(host) => {
            let _ = writeln!(text, "Board: shared ({host})");
        }
        None => {
            let _ = writeln!(text, "Board: local");
        }
    }
    if let Some(can_post) = payload["can_post"].as_bool() {
        let _ = writeln!(text, "Can Post: {can_post}");
    }
    if let Some(board_key) = payload["board_key"]
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        let _ = writeln!(text, "Board Key: {board_key}");
    }
    text
}

pub(crate) fn board_join_text(payload: &Value) -> String {
    let mut text = match binding_host(payload) {
        Some(host) => format!(
            "Joined shared board {host}. Check topic IDs and re-enable any board follows.\n"
        ),
        None => "Updated board binding.\n".to_string(),
    };
    if payload["can_post"] == false {
        text.push_str("Posting: disabled (read-only).\n");
    }
    text
}

pub(crate) fn board_leave_text(payload: &Value) -> String {
    match binding_host(payload) {
        Some(host) => format!("Board is still joined to {host}.\n"),
        None => "Returned to the local board. Check topic IDs and re-enable any board follows.\n"
            .to_string(),
    }
}

/// Follows a board topic from the current ordinary local conversation by
/// reusing an enabled `board_reply` trigger, re-enabling a disabled matching
/// trigger, or creating a new enabled trigger.
pub(crate) fn follow_board_topic(
    plan: &ApiRequestPlan,
    conversation_id: &str,
    project_path: &str,
    topic_id: i64,
    expected_project: Option<&str>,
    text: bool,
    token: &Tokens,
) -> CommandOutput {
    if expected_project.is_some_and(|expected| expected != project_path) {
        return json_error(
            format!(
                "spark board follow only supports topics in the current conversation's project ({project_path})."
            ),
            EXIT_GENERAL_FAILURE,
        );
    }

    let list_plan = ApiRequestPlan {
        method: HttpMethod::Get,
        path: format!(
            "/workspace/api/triggers{}",
            query(&[("project_path", Some(project_path.to_string()))])
        ),
        body: None,
        ..plan.clone()
    };
    let triggers = match request_json(&list_plan, token) {
        Ok(payload) => payload,
        Err(error) => return failure_output(&list_plan, error),
    };
    let Some(rows) = triggers.as_array() else {
        return unreadable_json(&list_plan, &triggers);
    };

    let matches_follow = |row: &&Value| {
        row["source_type"].as_str() == Some("board_reply")
            && row["source"]["topic_id"].as_i64() == Some(topic_id)
            && row["action"]["mode"].as_str() == Some("conversation")
            && row["action"]["conversation_id"].as_str() == Some(conversation_id)
    };
    let is_plain_follow = |row: &Value| text_of(&row["action"]["message"]).is_none();

    if let Some(existing) = rows.iter().find(|row| {
        matches_follow(row)
            && row["enabled"] == true
            && text_of(&row["state"]["activation_error"]).is_none()
    }) {
        return follow_output(&list_plan, topic_id, project_path, existing, true, text);
    }

    if let Some(existing) = rows.iter().find(|row| {
        matches_follow(row)
            && is_plain_follow(row)
            && text_of(&row["id"]).is_some()
            && text_of(&row["revision"]).is_some()
    }) {
        let trigger_id = text_of(&existing["id"]).expect("checked above");
        let revision = text_of(&existing["revision"]).expect("checked above");
        let patch_plan = ApiRequestPlan {
            method: HttpMethod::Patch,
            path: format!(
                "/workspace/api/triggers/{}{}",
                encode(trigger_id),
                query(&[("project_path", Some(project_path.to_string()))])
            ),
            body: Some(json!({
                "expected_revision": revision,
                "enabled": true,
            })),
            ..plan.clone()
        };
        return match request_json(&patch_plan, token) {
            Ok(payload) => match check_trigger_armed(&patch_plan, &payload, "Updated") {
                Ok(_) => follow_output(&patch_plan, topic_id, project_path, &payload, false, text),
                Err(output) => output,
            },
            Err(error) => failure_output(&patch_plan, error),
        };
    }

    if let Some(custom) = rows
        .iter()
        .find(|row| matches_follow(row) && !is_plain_follow(row))
    {
        let trigger_id = text_of(&custom["id"]).unwrap_or("<TRIGGER_ID>");
        return json_error(
            format!(
                "Disabled trigger {trigger_id} has a custom action.message for topic #{topic_id}. Review it in Triggers before enabling it."
            ),
            EXIT_GENERAL_FAILURE,
        );
    }

    let create_plan = ApiRequestPlan {
        method: HttpMethod::Post,
        path: "/workspace/api/triggers".to_string(),
        body: Some(json!({
            "project_path": project_path,
            "name": format!("Follow board topic #{topic_id}"),
            "enabled": true,
            "source_type": "board_reply",
            "source": {
                "topic_id": topic_id,
            },
            "action": {
                "mode": "conversation",
                "conversation_id": conversation_id,
            },
        })),
        ..plan.clone()
    };
    match request_json(&create_plan, token) {
        Ok(payload) => match check_trigger_armed(&create_plan, &payload, "Created") {
            Ok(_) => follow_output(&create_plan, topic_id, project_path, &payload, false, text),
            Err(output) => output,
        },
        Err(error) => failure_output(&create_plan, error),
    }
}

fn follow_output(
    plan: &ApiRequestPlan,
    topic_id: i64,
    project_path: &str,
    trigger: &Value,
    already_following: bool,
    text: bool,
) -> CommandOutput {
    let Some(trigger_id) = text_of(&trigger["id"]) else {
        return unreadable_json(plan, trigger);
    };
    let Some(revision) = text_of(&trigger["revision"]) else {
        return unreadable_json(plan, trigger);
    };
    let unfollow_command = if text_of(&trigger["action"]["message"]).is_some() {
        let patch = json!({"expected_revision":revision,"enabled":false});
        format!("spark trigger update {trigger_id} --json '{patch}'")
    } else {
        format!("spark trigger delete {trigger_id} --expected-revision {revision}")
    };
    if text {
        let status = if already_following {
            format!("Already following board topic #{topic_id} via trigger {trigger_id}.")
        } else {
            format!("Following board topic #{topic_id} via trigger {trigger_id}.")
        };
        return CommandOutput::stdout(
            0,
            inert(&format!("{status}\nUnfollow with: {unfollow_command}\n")),
        );
    }
    success_json(&json!({
        "topic_id": topic_id,
        "trigger_id": trigger_id,
        "revision": revision,
        "project_path": project_path,
        "already_following": already_following,
        "unfollow_command": unfollow_command,
        "trigger": trigger,
    }))
}
