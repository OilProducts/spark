//! Conversation list and transcript text, starting conversations, and
//! commands that act on a conversation by handle.

use std::collections::HashMap;
use std::fmt::Write as _;

use serde_json::{json, Value};

use crate::client::{failure_output, request_json, submit_answer_once, Failure, Tokens};
use crate::output::{failure, json_error, success_json, CommandOutput};
use crate::plan::{encode, query};
use crate::{ApiRequestPlan, ConversationAction, HttpMethod, EXIT_GENERAL_FAILURE};

/// A new conversation's id, in the browser's `conversation-<project>-<hex>`
/// form.
pub(crate) fn new_conversation_id(project_path: Option<&str>) -> String {
    use std::hash::{BuildHasher, Hasher};
    let slug = project_path
        .unwrap_or_default()
        .to_lowercase()
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    // Two OS-seeded `RandomState` hashes give a 128-bit suffix; the clock
    // keeps calls within the same process apart.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let mut hi = std::collections::hash_map::RandomState::new().build_hasher();
    let mut lo = std::collections::hash_map::RandomState::new().build_hasher();
    hi.write_u128(now);
    lo.write_u128(now.wrapping_add(1));
    let slug = if slug.is_empty() { "project" } else { &slug };
    format!(
        "conversation-{slug}-{:016x}{:016x}",
        hi.finish(),
        lo.finish()
    )
}

/// Reads the conversation by handle at the plan's path for its id, project
/// and latest turns, then sends the action there.
pub(crate) fn conversation_action(
    plan: &ApiRequestPlan,
    action: &ConversationAction,
    token: &Tokens,
) -> CommandOutput {
    let read = ApiRequestPlan {
        method: HttpMethod::Get,
        body: None,
        ..plan.clone()
    };
    let page = match request_json(&read, token) {
        Ok(page) => page,
        Err(error) => return failure_output(&read, error, token),
    };
    let rows = page["rows"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let conversation = rows.iter().find(|row| row["kind"] == "conversation");
    let resolved = conversation.and_then(|row| {
        Some((
            text_of(&row["id"])?,
            text_of(&row["payload"]["project_path"])?,
        ))
    });
    let (Some(conversation), Some((conversation_id, project_path))) = (conversation, resolved)
    else {
        return failure(
            format!(
                "The server answered with JSON this command cannot read: {}",
                page.to_string().chars().take(200).collect::<String>()
            ),
            EXIT_GENERAL_FAILURE,
            None,
            Some((&plan.base_url, plan.target_source)),
        );
    };
    let handle = text_of(&conversation["payload"]["handle"]).unwrap_or(conversation_id);
    let base = format!("/workspace/api/conversations/{}", encode(conversation_id));
    if matches!(action, ConversationAction::Settings) && plan.body.is_none() {
        let payload = &conversation["payload"];
        return success_json(&json!({
            "conversation_id": conversation_id,
            "handle": handle,
            "project_path": project_path,
            "chat_mode": payload["metadata"]["chat_mode"],
            "settings": payload["settings"],
            "effective": payload["effective"],
        }));
    }
    let mut body = plan.body.clone().unwrap_or_else(|| json!({}));
    body["project_path"] = json!(project_path);
    let (path, body) = match action {
        ConversationAction::Interrupt => (format!("{base}/interrupt"), Some(body)),
        ConversationAction::Retry { turn_id } => {
            let turn_id = match turn_id {
                Some(turn_id) => turn_id.clone(),
                None => {
                    let rows = match read_back(&read, &page, token, |rows| {
                        rows.iter().any(is_failed_turn)
                    }) {
                        Ok(rows) => rows,
                        Err((plan, error)) => return failure_output(&plan, error, token),
                    };
                    // Older pages hold lower positions, so the newest is the max.
                    let newest = rows
                        .iter()
                        .filter(|row| is_failed_turn(row))
                        .max_by_key(|row| {
                            row["position"]
                                .as_str()
                                .and_then(|position| position.parse::<i64>().ok())
                        });
                    match newest.and_then(|row| text_of(&row["id"])) {
                        Some(turn_id) => turn_id.to_string(),
                        None => {
                            return json_error(
                                format!("Conversation {handle} has no failed turn to retry."),
                                EXIT_GENERAL_FAILURE,
                            )
                        }
                    }
                }
            };
            (
                format!("{base}/turns/{}/retry", encode(&turn_id)),
                Some(body),
            )
        }
        ConversationAction::Delete => (
            format!(
                "{base}{}",
                query(&[("project_path", Some(project_path.to_string()))])
            ),
            None,
        ),
        ConversationAction::Settings => {
            // The revision just read, unless --json names one.
            if body.get("expected_revision").is_none() {
                body["expected_revision"] =
                    conversation["payload"]["settings"]["models"]["revision"].clone();
            }
            (format!("{base}/settings"), Some(body))
        }
        ConversationAction::Answer { request_id, value } => {
            let request_id = match (request_id.as_deref(), value.as_deref()) {
                // Explicit --request with --answers or --form needs no question lookup; the server validates the id.
                (Some(id), None) => id.to_string(),
                _ => {
                    // Active turns and their pending requests are pinned on page 1, so stop as soon
                    // as the named request or any pending request is seen rather than scanning all history.
                    let rows = match read_back(&read, &page, token, |rows| {
                        let mut requests = user_input_requests(rows);
                        match request_id {
                            Some(id) => {
                                requests.any(|request| request["request_id"] == id.as_str())
                            }
                            None => requests.any(|request| request["status"] == "pending"),
                        }
                    }) {
                        Ok(rows) => rows,
                        Err((plan, error)) => return failure_output(&plan, error, token),
                    };
                    let request = match user_input_request(&rows, request_id.as_deref(), handle) {
                        Ok(request) => request,
                        Err(output) => return output,
                    };
                    let resolved_id = request_id
                        .clone()
                        .or_else(|| text_of(&request["request_id"]).map(str::to_string))
                        .unwrap_or_default();
                    if let Some(value) = value {
                        if request["form"].is_object() {
                            return json_error(
                                format!(
                                    "Request {resolved_id} is a form; answer it with --form '{{\"action\":\"accept\",\"content\":{{...}}}}' or --form '{{\"action\":\"decline\"}}'."
                                ),
                                EXIT_GENERAL_FAILURE,
                            );
                        }
                        let questions = request["questions"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|question| text_of(&question["id"]))
                            .collect::<Vec<_>>();
                        let &[question] = questions.as_slice() else {
                            let every: serde_json::Map<String, Value> = questions
                                .iter()
                                .map(|id| (id.to_string(), json!("...")))
                                .collect();
                            return json_error(
                                format!(
                                    "Request {resolved_id} asks {} questions ({}); answer every one with --answers '{}'.",
                                    questions.len(),
                                    questions.join(", "),
                                    Value::Object(every)
                                ),
                                EXIT_GENERAL_FAILURE,
                            );
                        };
                        body["answers"] = json!({ question: value });
                    }
                    resolved_id
                }
            };
            let send = ApiRequestPlan {
                path: format!("{base}/request-user-input/{}/answer", encode(&request_id)),
                body: Some(body),
                ..plan.clone()
            };
            return submit_answer_once(
                &send,
                token,
                &format!("spark conversation read {handle} --text"),
            );
        }
        ConversationAction::ScheduleSelfMessage => {
            if conversation_id.starts_with("mission-")
                || conversation_id.starts_with("role-")
                || conversation["payload"]["scope"]
                    .as_str()
                    .is_some_and(|scope| scope != "workspace")
            {
                return json_error(
                    "spark send --at supports only an ordinary local conversation.",
                    EXIT_GENERAL_FAILURE,
                );
            }
            body["action"]["conversation_id"] = json!(conversation_id);
            let send = ApiRequestPlan {
                path: "/workspace/api/triggers".to_string(),
                body: Some(body),
                ..plan.clone()
            };
            return match request_json(&send, token) {
                Ok(payload) => scheduled_trigger_output(&send, &payload),
                Err(error) => failure_output(&send, error, token),
            };
        }
    };
    let send = ApiRequestPlan {
        path,
        body,
        ..plan.clone()
    };
    match request_json(&send, token) {
        Ok(payload) => success_json(&payload),
        Err(error) => failure_output(&send, error, token),
    }
}

fn scheduled_trigger_output(plan: &ApiRequestPlan, payload: &Value) -> CommandOutput {
    let Some(trigger_id) = text_of(&payload["id"]) else {
        return failure(
            format!(
                "The server answered with JSON this command cannot read: {}",
                payload.to_string().chars().take(200).collect::<String>()
            ),
            EXIT_GENERAL_FAILURE,
            None,
            Some((&plan.base_url, plan.target_source)),
        );
    };
    let activation_error = text_of(&payload["state"]["activation_error"]);
    if payload["enabled"] != true || activation_error.is_some() {
        let message = match activation_error {
            Some(reason) => {
                format!("Created trigger {trigger_id}, but it failed to arm: {reason}")
            }
            None => format!("Created trigger {trigger_id}, but it failed to arm."),
        };
        return failure(
            message,
            EXIT_GENERAL_FAILURE,
            None,
            Some((&plan.base_url, plan.target_source)),
        );
    }
    success_json(payload)
}

fn is_failed_turn(row: &Value) -> bool {
    row["kind"] == "turn"
        && row["deleted"] != true
        && row["payload"]["role"] == "assistant"
        && row["payload"]["status"] == "failed"
}

/// The rows of `page` and of the older pages of `read` behind it, read until
/// `settled` holds for the rows so far or history ends.
fn read_back(
    read: &ApiRequestPlan,
    page: &Value,
    token: &Tokens,
    settled: impl Fn(&[Value]) -> bool,
) -> Result<Vec<Value>, (ApiRequestPlan, Failure)> {
    let mut rows = Vec::new();
    let mut page = page.clone();
    loop {
        rows.extend(page["rows"].as_array().into_iter().flatten().cloned());
        let Some(cursor) = text_of(&page["older_cursor"]).filter(|_| !settled(&rows)) else {
            return Ok(rows);
        };
        let older = ApiRequestPlan {
            path: format!(
                "{}{}",
                read.path,
                query(&[("before", Some(cursor.to_string()))])
            ),
            ..read.clone()
        };
        page = request_json(&older, token).map_err(|error| (older, error))?;
    }
}

fn user_input_requests(rows: &[Value]) -> impl Iterator<Item = &Value> {
    let mut seen_segments = std::collections::HashSet::new();
    let mut seen_requests = std::collections::HashSet::new();
    rows.iter()
        .filter(|row| row["kind"] == "segment" && row["deleted"] != true)
        .filter(move |row| {
            text_of(&row["id"])
                .or_else(|| text_of(&row["payload"]["id"]))
                .is_none_or(|id| seen_segments.insert(id))
        })
        .map(|row| &row["payload"]["request_user_input"])
        .filter(|request| request.is_object())
        .filter(move |request| {
            text_of(&request["request_id"]).is_none_or(|id| seen_requests.insert(id))
        })
}

/// The named request for user input, else the only pending one.
fn user_input_request(
    rows: &[Value],
    request_id: Option<&str>,
    handle: &str,
) -> Result<Value, CommandOutput> {
    let mut requests = user_input_requests(rows);
    if let Some(request_id) = request_id {
        return requests
            .find(|request| request["request_id"] == request_id)
            .cloned()
            .ok_or_else(|| {
                json_error(
                    format!("Conversation {handle} has no request {request_id}."),
                    EXIT_GENERAL_FAILURE,
                )
            });
    }
    let pending = requests
        .filter(|request| request["status"] == "pending")
        .collect::<Vec<_>>();
    match pending.as_slice() {
        [only] => Ok((*only).clone()),
        [] => Err(json_error(
            format!("Conversation {handle} has no pending request for user input."),
            EXIT_GENERAL_FAILURE,
        )),
        many => Err(json_error(
            format!(
                "Conversation {handle} has {} pending requests ({}); pass --request with one of them, from spark conversation read {handle} --text.",
                many.len(),
                many.iter()
                    .filter_map(|request| text_of(&request["request_id"]))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            EXIT_GENERAL_FAILURE,
        )),
    }
}

/// A node execution's transcript, rendered as a conversation's turns.
pub(crate) fn transcript_text(payload: &Value) -> String {
    let mut text = format!(
        "Run {} node {} (stage {}, attempt {})\n\n",
        payload["run_id"].as_str().unwrap_or("?"),
        payload["node_id"].as_str().unwrap_or("?"),
        payload["stage_index"],
        payload["attempt"]
    );
    text.push_str(&conversation_read_text(payload));
    text
}

pub(crate) fn conversation_list_text(payload: &Value) -> String {
    let rows = payload["rows"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let mut text = String::new();
    for row in rows {
        if row["kind"] != "conversation" || row["deleted"] == true {
            continue;
        }
        let Some(summary) = row["payload"].as_object() else {
            continue;
        };
        let handle = summary
            .get("handle")
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .or_else(|| row["id"].as_str())
            .unwrap_or_default()
            .trim();
        let title = summary
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        let running = summary
            .get("running")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let needs_attention = summary
            .get("needs_attention")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let updated_at = summary
            .get("updated_at")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        let mut flags = Vec::new();
        if running {
            flags.push("running");
        }
        if needs_attention {
            flags.push("needs_attention");
        }
        write!(&mut text, "{handle}").expect("writing to String cannot fail");
        if !title.is_empty() {
            write!(&mut text, ": {title}").expect("writing to String cannot fail");
        }
        if !flags.is_empty() {
            write!(&mut text, " [{}]", flags.join(", ")).expect("writing to String cannot fail");
        }
        if !updated_at.is_empty() {
            write!(&mut text, " ({updated_at})").expect("writing to String cannot fail");
        }
        text.push('\n');
    }
    if text.is_empty() {
        "No conversations found.\n".to_string()
    } else {
        text
    }
}

pub(crate) fn conversation_read_text(payload: &Value) -> String {
    let rows = payload["rows"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let mut text = String::new();

    let conversation_row = rows
        .iter()
        .find(|row| row["kind"] == "conversation" && row["payload"].is_object());
    if let Some(conv) = conversation_row.and_then(|row| row["payload"].as_object()) {
        let handle = conv
            .get("handle")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        let title = conv
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        match (handle.is_empty(), title.is_empty()) {
            (false, false) => {
                writeln!(&mut text, "Conversation: {handle} — {title}")
                    .expect("writing to String cannot fail");
            }
            (false, true) => {
                writeln!(&mut text, "Conversation: {handle}")
                    .expect("writing to String cannot fail");
            }
            (true, false) => {
                writeln!(&mut text, "Conversation: {title}")
                    .expect("writing to String cannot fail");
            }
            (true, true) => {}
        }
    }

    let mut segments_by_turn: std::collections::BTreeMap<&str, Vec<(i64, &str, &Value)>> =
        std::collections::BTreeMap::new();
    for row in rows {
        if row["kind"] != "segment" || row["deleted"] == true || !row["payload"].is_object() {
            continue;
        }
        let Some(turn_id) = row["turn_id"]
            .as_str()
            .or_else(|| row["payload"]["turn_id"].as_str())
        else {
            continue;
        };
        let order = row["order"]
            .as_str()
            .and_then(|value| value.parse::<i64>().ok())
            .or_else(|| row["payload"]["order"].as_i64())
            .unwrap_or(i64::MAX);
        let seg_id = row["id"].as_str().unwrap_or_default();
        segments_by_turn
            .entry(turn_id)
            .or_default()
            .push((order, seg_id, &row["payload"]));
    }
    for segments in segments_by_turn.values_mut() {
        segments.sort_by(|left, right| (left.0, left.1).cmp(&(right.0, right.1)));
    }

    let mut turns = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| {
            row["kind"] == "turn" && row["deleted"] != true && row["payload"].is_object()
        })
        .map(|(index, row)| {
            let position = row["position"]
                .as_str()
                .and_then(|value| value.parse::<i64>().ok());
            (position, index, row)
        })
        .collect::<Vec<_>>();
    turns.sort_by_key(|(position, index, _)| (position.unwrap_or(*index as i64), *index));

    if turns.is_empty() {
        if text.is_empty() {
            return "No turns found.\n".to_string();
        }
        writeln!(&mut text, "(no turns)").expect("writing to String cannot fail");
    }

    for (position, _, row) in turns {
        if !text.is_empty() {
            text.push('\n');
        }
        let turn = &row["payload"];
        let role = turn["role"].as_str().unwrap_or("unknown").trim();
        let kind = turn["kind"]
            .as_str()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("message");
        let timestamp = turn["timestamp"].as_str().unwrap_or_default().trim();
        let status = turn["status"].as_str().unwrap_or_default().trim();
        let turn_id = row["id"]
            .as_str()
            .or_else(|| turn["id"].as_str())
            .unwrap_or_default();
        let content = turn["content"].as_str().unwrap_or_default().trim();

        match (position, timestamp.is_empty()) {
            (Some(pos), false) => {
                write!(&mut text, "[#{pos} {timestamp}] ").expect("writing to String cannot fail");
            }
            (Some(pos), true) => {
                write!(&mut text, "[#{pos}] ").expect("writing to String cannot fail");
            }
            (None, false) => {
                write!(&mut text, "[{timestamp}] ").expect("writing to String cannot fail");
            }
            (None, true) => {}
        }
        write!(&mut text, "{role} ({kind})").expect("writing to String cannot fail");
        if !status.is_empty() && status != "complete" {
            write!(&mut text, " [{status}]").expect("writing to String cannot fail");
        }
        if status == "failed" && !turn_id.is_empty() {
            write!(&mut text, " (turn {turn_id})").expect("writing to String cannot fail");
        }
        text.push_str(":\n");

        let mut printed_text = false;
        if let Some(segments) = segments_by_turn.get(turn_id) {
            let subagents = segments
                .iter()
                .filter_map(|(_, _, segment)| {
                    let call = &segment["tool_call"];
                    if call["kind"] != "subagent" {
                        return None;
                    }
                    let label = text_of(&call["title"]).or_else(|| text_of(&call["subagent_type"]));
                    Some((text_of(&call["id"])?, label?))
                })
                .collect::<HashMap<_, _>>();
            for (_, _, segment) in segments {
                // A subagent's own segments sit under the call that spawned it.
                let parent = text_of(&segment["parent_call_id"])
                    .or_else(|| text_of(&segment["tool_call"]["parent_call_id"]));
                if segment["kind"] == "assistant_message" {
                    if let Some(seg_content) = text_of(&segment["content"]) {
                        match parent {
                            None => {
                                writeln!(&mut text, "{seg_content}")
                                    .expect("writing to String cannot fail");
                                printed_text = true;
                            }
                            Some(parent) => {
                                let label = subagents.get(parent).copied().unwrap_or(parent);
                                let mut content_lines = seg_content.lines();
                                if let Some(first) = content_lines.next() {
                                    writeln!(&mut text, "    ↳ {label}: {first}")
                                        .expect("writing to String cannot fail");
                                }
                                for line in content_lines {
                                    writeln!(&mut text, "      {line}")
                                        .expect("writing to String cannot fail");
                                }
                            }
                        }
                    }
                    continue;
                }
                let mut lines = segment_lines(segment);
                let indent = match parent {
                    Some(parent) => {
                        let label = subagents.get(parent).copied().unwrap_or(parent);
                        lines[0] = format!("↳ {label}: {}", lines[0]);
                        "    "
                    }
                    None => "  ",
                };
                for (index, line) in lines.iter().enumerate() {
                    let nested = if index == 0 { "" } else { "  " };
                    writeln!(&mut text, "{indent}{nested}{line}")
                        .expect("writing to String cannot fail");
                }
            }
        }
        if !printed_text && !content.is_empty() {
            writeln!(&mut text, "{content}").expect("writing to String cannot fail");
        }
        if let Some(error) = turn["error"]
            .as_str()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            writeln!(&mut text, "  [error: {error}]").expect("writing to String cannot fail");
        }
    }

    if let Some(cursor) = payload["older_cursor"]
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        writeln!(&mut text, "\nOlder turns available: --before {cursor}")
            .expect("writing to String cannot fail");
    }
    text
}

/// A segment's summary line, then any detail lines.
fn segment_lines(segment: &Value) -> Vec<String> {
    let kind = text_of(&segment["kind"]).unwrap_or("segment");
    let status = text_of(&segment["status"]).filter(|status| *status != "complete");
    let mut lines = match kind {
        "tool_call" | "model_tool_call" => tool_call_lines(kind, &segment["tool_call"], status),
        "request_user_input" => request_user_input_lines(&segment["request_user_input"]),
        "peer_message" => peer_message_lines(segment, status),
        _ => vec![bracket(
            kind,
            text_of(&segment["content"]).map(preview),
            status,
        )],
    };
    if let Some(error) = text_of(&segment["error"]) {
        let _ = write!(lines[0], " — {error}");
    }
    lines
}

fn tool_call_lines(kind: &str, call: &Value, status: Option<&str>) -> Vec<String> {
    let status = text_of(&call["status"]).or(status);
    let title = text_of(&call["title"]).or_else(|| text_of(&call["name"]));
    let call_kind = text_of(&call["kind"]);
    let subagent = call_kind == Some("subagent");
    let mut lines = vec![match call_kind {
        Some("command_execution") => bracket(
            "command",
            text_of(&call["command"])
                .map(|command| format!("$ {}", command_preview(command)))
                .or(title.map(str::to_string)),
            status,
        ),
        Some("file_change") => bracket(
            "file_change",
            file_summary(call).or(title.map(str::to_string)),
            status,
        ),
        Some("subagent") => {
            let head = match text_of(&call["subagent_type"]) {
                Some(agent_type) => format!("sub-agent {agent_type}"),
                None => "sub-agent".to_string(),
            };
            bracket(&head, title.map(str::to_string), status)
        }
        other => bracket(kind, title.or(other).map(str::to_string), status),
    }];
    if subagent {
        if let Some(prompt) = text_of(&call["prompt"]) {
            lines.push(format!("prompt: {}", preview(prompt)));
        }
        let mut stats = Vec::new();
        if let Some(uses) = call["tool_uses"].as_u64() {
            stats.push(format!("{uses} tool uses"));
        }
        if let Some(model) = text_of(&call["model"]) {
            stats.push(format!("model {model}"));
        }
        if !stats.is_empty() {
            lines.push(stats.join(", "));
        }
        if let Some(summary) = text_of(&call["summary"]) {
            lines.push(format!("summary: {}", preview(summary)));
        }
    }
    // Calls other than file_change, such as ACP tools, may report files too.
    if call_kind != Some("file_change") {
        if let Some(files) = file_summary(call) {
            lines.push(format!("files: {files}"));
        }
    }
    if let Some(output) = text_of(&call["output"]) {
        let mut line = format!("output: {}", preview(output));
        if call["output_truncated"] == true {
            line.push_str(" (truncated)");
        }
        lines.push(line);
    }
    lines
}

/// `N files: path (kind, +added -removed), ...`: the call's changes, with
/// line counts where a diff came, then its paths that have no change. A
/// truncated diff's counts are left out.
fn file_summary(call: &Value) -> Option<String> {
    let mut files = Vec::new();
    let mut changed = Vec::new();
    for change in call["file_changes"].as_array().into_iter().flatten() {
        let Some(path) = text_of(&change["path"]) else {
            continue;
        };
        let mut detail: Vec<String> = text_of(&change["kind"])
            .map(str::to_string)
            .into_iter()
            .collect();
        if change["truncated"] == true {
            detail.push("diff truncated".to_string());
        } else if let Some(diff) = change["diff"].as_str() {
            let (added, removed) = diff_counts(diff);
            detail.push(format!("+{added} -{removed}"));
        }
        files.push(match detail.is_empty() {
            true => path.to_string(),
            false => format!("{path} ({})", detail.join(", ")),
        });
        changed.push(path);
    }
    for path in call["file_paths"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(text_of)
    {
        if !changed.contains(&path) {
            files.push(path.to_string());
        }
    }
    const SHOWN: usize = 5;
    let mut summary = match files.len() {
        0 => return None,
        1 => "1 file: ".to_string(),
        count => format!("{count} files: "),
    };
    summary.push_str(&files[..files.len().min(SHOWN)].join(", "));
    if files.len() > SHOWN {
        let _ = write!(summary, ", +{} more", files.len() - SHOWN);
    }
    Some(summary)
}

/// Added and removed lines in a diff. As the browser shows diffs, lines
/// before the first `@@` hunk are headers when there is one; otherwise every
/// line is content, so `+++x` counts as an added `++x`.
fn diff_counts(diff: &str) -> (usize, usize) {
    let mut in_hunk = !diff.lines().any(|line| line.starts_with("@@"));
    let (mut added, mut removed) = (0, 0);
    for line in diff.lines() {
        if line.starts_with("@@") {
            in_hunk = true;
        } else if in_hunk && line.starts_with('+') {
            added += 1;
        } else if in_hunk && line.starts_with('-') {
            removed += 1;
        }
    }
    (added, removed)
}

/// The request's status, then each question with its options and answer.
fn request_user_input_lines(request: &Value) -> Vec<String> {
    let mut lines = vec![bracket(
        "request_user_input",
        text_of(&request["request_id"]).map(str::to_string),
        text_of(&request["status"]),
    )];
    for question in request["questions"].as_array().into_iter().flatten() {
        let id = text_of(&question["id"]).unwrap_or("?");
        let mut line = format!("{id}: ");
        if let Some(header) = text_of(&question["header"]) {
            let _ = write!(line, "{} — ", one_line(header));
        }
        line.push_str(&one_line(
            text_of(&question["question"]).unwrap_or_default(),
        ));
        let mut options = question["options"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|option| text_of(&option["label"]))
            .map(str::to_string)
            .collect::<Vec<_>>();
        if !options.is_empty() {
            if question["allow_other"] == true {
                options.push("other".to_string());
            }
            let _ = write!(line, " [options: {}]", options.join(", "));
        }
        lines.push(line);
        if let Some(answer) = text_of(&request["answers"][id]) {
            let answer = if question["is_secret"] == true {
                "(secret)".to_string()
            } else {
                one_line(answer)
            };
            lines.push(format!("  answer: {answer}"));
        }
    }
    if let Some(message) = text_of(&request["form"]["message"]) {
        lines.push(format!("form: {}", one_line(message)));
    }
    if let Some(action) = text_of(&request["reply"]["action"]) {
        lines.push(format!("reply: {action}"));
    }
    lines
}

/// Outgoing peer message header with recipient provenance, followed by the full body lines.
fn peer_message_lines(segment: &Value, status: Option<&str>) -> Vec<String> {
    let recipient = &segment["recipient"];
    let title = text_of(&recipient["title"]);
    let address = text_of(&recipient["conversation_handle"]).map(|handle| {
        match text_of(&recipient["environment_id"]) {
            Some(id) if !handle.contains('@') => format!("{handle}@{id}"),
            _ => handle.to_owned(),
        }
    });
    let handle = address.as_deref();
    let label = text_of(&recipient["label"]);
    let conversation_id = text_of(&recipient["conversation_id"]);
    let kind = text_of(&recipient["conversation_kind"]);
    let provider = text_of(&recipient["provider"]);
    let model = text_of(&recipient["model"]);

    let display = title
        .or(handle)
        .or(label)
        .or(conversation_id)
        .unwrap_or("peer conversation");
    let mut descriptors = Vec::new();
    if let Some(handle) = handle.filter(|h| *h != display) {
        descriptors.push(handle.to_string());
    }
    if let Some(kind) = kind {
        descriptors.push(kind.to_string());
    }
    match (provider, model) {
        (Some(provider), Some(model)) => {
            if model.starts_with(&format!("{provider}/")) {
                descriptors.push(model.to_string());
            } else {
                descriptors.push(format!("{provider}/{model}"));
            }
        }
        (Some(provider), None) => descriptors.push(provider.to_string()),
        (None, Some(model)) => descriptors.push(model.to_string()),
        (None, None) => {}
    }
    if let (Some(id), Some(status)) = (
        text_of(&segment["request"]["id"]),
        text_of(&segment["request"]["status"]),
    ) {
        descriptors.push(format!("{} {}", one_line(id), one_line(status)));
    } else if let Some(id) = text_of(&segment["request_id"]) {
        descriptors.push(format!("about {}", one_line(id)));
    }
    let detail = if descriptors.is_empty() {
        format!("sent to {}", one_line(display))
    } else {
        format!("sent to {} ({})", one_line(display), descriptors.join(", "))
    };
    let mut lines = vec![bracket("peer_message", Some(detail), status)];
    if let Some(content) = text_of(&segment["content"]) {
        for line in content.lines() {
            lines.push(line.to_string());
        }
    }
    lines
}

/// `[head: detail (status)]`.
fn bracket(head: &str, detail: Option<String>, status: Option<&str>) -> String {
    let mut text = format!("[{head}");
    if let Some(detail) = detail {
        let _ = write!(text, ": {detail}");
    }
    if let Some(status) = status {
        let _ = write!(text, " ({status})");
    }
    text.push(']');
    text
}

fn text_of(value: &Value) -> Option<&str> {
    value
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A command as given, its whitespace kept and line breaks shown as `\n`,
/// cut to 120 characters.
fn command_preview(command: &str) -> String {
    cut(&command.replace("\r\n", "\\n").replace('\n', "\\n"))
}

/// The text on one line, cut to 120 characters.
fn preview(text: &str) -> String {
    cut(&one_line(text))
}

fn cut(line: &str) -> String {
    const LIMIT: usize = 120;
    if line.chars().count() <= LIMIT {
        return line.to_string();
    }
    let mut cut = line.chars().take(LIMIT).collect::<String>();
    cut.push('…');
    cut
}
