use serde_json::{json, Map, Value};

use super::json::{as_non_empty_string, non_empty, object_text};
use crate::file_changes::{self, prefixed, FileChange};

pub(super) fn extract_command_text(payload: &Map<String, Value>) -> Option<String> {
    for key in [
        "command",
        "commandLine",
        "command_line",
        "cmd",
        "commandText",
    ] {
        match payload.get(key) {
            Some(Value::Array(parts)) => {
                let command = parts
                    .iter()
                    .filter_map(as_non_empty_string)
                    .collect::<Vec<_>>()
                    .join(" ");
                if !command.is_empty() {
                    return Some(command);
                }
            }
            Some(value) => {
                if let Some(text) = as_non_empty_string(value) {
                    return Some(text);
                }
            }
            None => {}
        }
    }
    payload
        .get("command")
        .and_then(Value::as_object)
        .and_then(extract_command_text)
}

pub(super) fn tool_call_payload_from_codex_item(
    item: &Map<String, Value>,
    default_status: &str,
) -> Value {
    match object_text(item, &["type"]).as_deref() {
        Some("commandExecution") => command_execution_tool_call_payload(item, default_status),
        Some("fileChange") => file_change_tool_call_payload(item, default_status),
        Some("collabAgentToolCall") => subagent_tool_call_payload(item, default_status),
        Some("subAgentActivity" | "SubAgentActivity") => subagent_activity_payload(item),
        Some("mcpToolCall") => mcp_tool_call_payload(item, default_status),
        Some("dynamicToolCall") => dynamic_tool_call_payload(item, default_status),
        Some("webSearch") => web_search_payload(item, default_status),
        Some("imageView") => image_view_payload(item, default_status),
        _ => Value::Object(item.clone()),
    }
}

/// A call to a tool of any other kind than a command, file change or agent.
fn dynamic_tool(item: &Map<String, Value>, title: &str, status: String) -> Value {
    json!({
        "id": object_text(item, &["id"]).unwrap_or_else(|| "tool".to_string()),
        "kind": "dynamic_tool",
        "status": status,
        "title": title,
    })
}

/// An MCP server's tool call: its result's text, or its error.
fn mcp_tool_call_payload(item: &Map<String, Value>, default_status: &str) -> Value {
    let server = item.get("server").and_then(sent_text);
    let tool = item.get("tool").and_then(sent_text).unwrap_or("MCP tool");
    let title = server.map_or_else(|| tool.to_string(), |server| format!("{server}: {tool}"));
    let error = field(item, "error")["message"].as_str().and_then(non_empty);
    let status = match error {
        Some(_) => "failed".to_string(),
        None => normalize_tool_status(item, default_status),
    };
    let mut tool_call = dynamic_tool(item, &title, status);
    let result = field(item, "result");
    let output = error.map(str::to_string).or_else(|| {
        content_text(&result["content"]).or_else(|| {
            (!result["structuredContent"].is_null())
                .then(|| result["structuredContent"].to_string())
        })
    });
    if let Some(output) = output {
        tool_call["output"] = json!(output);
    }
    tool_call
}

/// A client-defined tool's call: its content's text.
fn dynamic_tool_call_payload(item: &Map<String, Value>, default_status: &str) -> Value {
    let tool = item.get("tool").and_then(sent_text).unwrap_or("Tool");
    let status = match item.get("success").and_then(Value::as_bool) {
        Some(false) => "failed".to_string(),
        _ => normalize_tool_status(item, default_status),
    };
    let mut tool_call = dynamic_tool(item, tool, status);
    let output = content_text(field(item, "contentItems"))
        .or_else(|| item.get("output").and_then(sent_text).map(str::to_string));
    if let Some(output) = output {
        tool_call["output"] = json!(output);
    }
    tool_call
}

/// A web search, its query or page action as the call's shown command.
fn web_search_payload(item: &Map<String, Value>, default_status: &str) -> Value {
    let mut tool_call = dynamic_tool(
        item,
        "Web search",
        normalize_tool_status(item, default_status),
    );
    let action = field(item, "action");
    let text = |value: &Value| sent_text(value).map(str::to_string);
    let command = match action["type"].as_str() {
        Some("openPage") => text(&action["url"]).map(|url| format!("Open {url}")),
        Some("findInPage") => match (text(&action["pattern"]), text(&action["url"])) {
            (Some(pattern), Some(url)) => Some(format!("Find \"{pattern}\" in {url}")),
            (pattern, url) => pattern.or(url),
        },
        _ => None,
    }
    .or_else(|| text(field(item, "query")))
    .or_else(|| text(&action["query"]));
    if let Some(command) = command {
        tool_call["command"] = json!(command);
    }
    tool_call
}

/// An image the agent looked at.
fn image_view_payload(item: &Map<String, Value>, default_status: &str) -> Value {
    let mut tool_call = dynamic_tool(
        item,
        "View image",
        normalize_tool_status(item, default_status),
    );
    let paths: Vec<&str> = item.get("path").and_then(sent_text).into_iter().collect();
    tool_call["file_paths"] = json!(paths);
    tool_call
}

/// An item's field, null when absent.
fn field<'a>(item: &'a Map<String, Value>, key: &str) -> &'a Value {
    item.get(key).unwrap_or(&Value::Null)
}

/// The readable text of a tool result's content, joined. Image, audio and
/// binary entries are named by their type, never their data.
fn content_text(content: &Value) -> Option<String> {
    let text = content
        .as_array()?
        .iter()
        .filter_map(|entry| {
            let text = entry["text"]
                .as_str()
                .or(entry["resource"]["text"].as_str());
            match (text, entry["type"].as_str()) {
                (Some(text), _) => non_empty(text).map(str::to_string),
                (None, Some("resource_link")) => entry["uri"]
                    .as_str()
                    .and_then(non_empty)
                    .map(str::to_string),
                (None, Some(kind)) => Some(format!("[{kind}]")),
                (None, None) => None,
            }
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    (!text.is_empty()).then_some(text)
}

pub(super) fn command_execution_tool_call_payload(
    payload: &Map<String, Value>,
    default_status: &str,
) -> Value {
    let mut tool_call = Map::new();
    tool_call.insert(
        "id".to_string(),
        Value::String(
            object_text(payload, &["id"])
                .or_else(|| object_text(payload, &["itemId"]))
                .unwrap_or_else(|| "command_execution".to_string()),
        ),
    );
    tool_call.insert(
        "kind".to_string(),
        Value::String("command_execution".to_string()),
    );
    tool_call.insert(
        "status".to_string(),
        Value::String(normalize_tool_status(payload, default_status)),
    );
    tool_call.insert(
        "title".to_string(),
        Value::String("Run command".to_string()),
    );
    if let Some(command) = extract_command_text(payload) {
        tool_call.insert("command".to_string(), Value::String(command));
    }
    tool_call.insert(
        "output".to_string(),
        // A string when it has any output: Codex sends null before it does.
        ["aggregatedOutput", "aggregated_output"]
            .iter()
            .find_map(|key| payload.get(*key).and_then(Value::as_str))
            .filter(|output| !output.is_empty())
            .map_or(Value::Null, |output| json!(output)),
    );
    Value::Object(tool_call)
}

/// A collab agent call. Spawning one is shown like any backend's subagent
/// call; waiting on, messaging, resuming or closing agents is a plain tool
/// call that reports each agent's status and last message.
fn subagent_tool_call_payload(item: &Map<String, Value>, default_status: &str) -> Value {
    let tool = object_text(item, &["tool"]);
    let title = match tool.as_deref() {
        Some("spawnAgent") => "Spawn agent".to_string(),
        Some("wait") => "Wait for agents".to_string(),
        Some("sendInput") => "Message agent".to_string(),
        Some("closeAgent") => "Close agent".to_string(),
        Some("resumeAgent") => "Resume agent".to_string(),
        Some(other) => other.to_string(),
        None => "Subagent".to_string(),
    };
    let mut tool_call = Map::from_iter([
        (
            "id".to_string(),
            json!(object_text(item, &["id"]).unwrap_or_else(|| "subagent".to_string())),
        ),
        (
            "kind".to_string(),
            json!(if tool.as_deref() == Some("spawnAgent") {
                "subagent"
            } else {
                "dynamic_tool"
            }),
        ),
        (
            "status".to_string(),
            json!(normalize_tool_status(item, default_status)),
        ),
        ("title".to_string(), json!(title)),
    ]);
    // Text fields as sent: a null is absent, and a reply keeps its Markdown.
    for key in ["prompt", "model"] {
        if let Some(value) = item.get(key).and_then(sent_text) {
            tool_call.insert(key.to_string(), json!(value));
        }
    }
    let agents = agent_states(item);
    if !agents.is_empty() {
        let summary = agents
            .iter()
            .map(|(thread_id, status, _)| format!("{thread_id}: {status}"))
            .collect::<Vec<_>>()
            .join(", ");
        tool_call.insert("summary".to_string(), json!(summary));
        let replies = agents
            .iter()
            .filter_map(|(thread_id, status, message)| Some((thread_id, status, (*message)?)))
            .collect::<Vec<_>>();
        // One agent's reply is its message; several agents' keep their
        // headings, even when only one has replied.
        let output = match (agents.len(), replies.as_slice()) {
            (_, []) => None,
            (1, [(_, _, message)]) => Some(message.to_string()),
            _ => Some(
                replies
                    .iter()
                    .map(|(thread_id, status, message)| {
                        format!("### {thread_id} ({status})\n\n{message}")
                    })
                    .collect::<Vec<_>>()
                    .join("\n\n"),
            ),
        };
        if let Some(output) = output {
            tool_call.insert("output".to_string(), json!(output));
        }
    }
    Value::Object(tool_call)
}

/// Each agent a collab call reports on: its thread id, status and last
/// message.
pub(super) fn agent_states(item: &Map<String, Value>) -> Vec<(&String, &str, Option<&str>)> {
    ["agentsStates", "agents_states"]
        .iter()
        .find_map(|key| item.get(*key).and_then(Value::as_object))
        .into_iter()
        .flatten()
        .map(|(thread_id, state)| {
            let status = state["status"].as_str().unwrap_or("unknown");
            let message = sent_text(&state["message"]);
            (thread_id, status, message)
        })
        .collect()
}

/// A subagent's activity: it started, was messaged, or finished. Every
/// activity of one agent thread is the same call, titled by the agent's
/// name, the last segment of its path.
fn subagent_activity_payload(item: &Map<String, Value>) -> Value {
    let text = |keys: &[&str]| {
        keys.iter()
            .find_map(|key| item.get(*key).and_then(sent_text))
    };
    let thread_id = text(&["agent_thread_id", "agentThreadId", "id"]).unwrap_or("subagent");
    let path = text(&["agent_path", "agentPath"]);
    let title = path
        .and_then(|path| path.rsplit('/').find(|segment| !segment.trim().is_empty()))
        .unwrap_or("Subagent");
    // Interaction carries no liveness transition; leave any known status alone.
    let status = match text(&["kind"]).map(str::to_ascii_lowercase).as_deref() {
        Some("completed") => Some("completed"),
        Some("failed" | "errored" | "interrupted") => Some("failed"),
        Some("interacted") => None,
        _ => Some("running"),
    };
    let mut tool_call = json!({
        "id": thread_id,
        "kind": "subagent",
        "title": title,
        "agent_thread_id": thread_id,
    });
    if let Some(status) = status {
        tool_call["status"] = json!(status);
    }
    let fields: [(&str, &[&str]); 3] = [
        ("agent_path", &["agent_path", "agentPath"]),
        ("model", &["model"]),
        ("reasoning_effort", &["reasoning_effort", "reasoningEffort"]),
    ];
    for (field, keys) in fields {
        if let Some(value) = text(keys) {
            tool_call[field] = json!(value);
        }
    }
    tool_call
}

/// A tool status as reported, in Spark's terms.
pub(super) fn status_text(raw_status: &str, default_status: &str) -> String {
    match raw_status.to_ascii_lowercase().as_str() {
        "running" | "in_progress" | "inprogress" | "started" | "pending" | "pendinginit" => {
            "running"
        }
        "failed" | "failure" | "error" | "errored" | "cancelled" | "canceled" | "declined"
        | "interrupted" | "notfound" | "not_found" => "failed",
        "completed" | "complete" | "succeeded" | "success" | "done" | "shutdown" => "completed",
        _ => default_status,
    }
    .to_string()
}

/// A string field as sent, when it has any text.
fn sent_text(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.trim().is_empty())
}

pub(super) fn file_change_tool_call_payload(
    payload: &Map<String, Value>,
    default_status: &str,
) -> Value {
    let mut tool_call = Map::new();
    tool_call.insert(
        "id".to_string(),
        Value::String(
            object_text(payload, &["id"])
                .or_else(|| object_text(payload, &["itemId"]))
                .unwrap_or_else(|| "file_change".to_string()),
        ),
    );
    tool_call.insert("kind".to_string(), Value::String("file_change".to_string()));
    tool_call.insert(
        "status".to_string(),
        Value::String(normalize_tool_status(payload, default_status)),
    );
    tool_call.insert(
        "title".to_string(),
        Value::String("Apply file changes".to_string()),
    );
    tool_call.insert(
        "file_paths".to_string(),
        Value::Array(
            extract_file_paths(payload)
                .into_iter()
                .map(Value::String)
                .collect(),
        ),
    );
    if let Some(changes) = file_changes::payload(codex_file_changes(payload)) {
        tool_call.insert("file_changes".to_string(), changes);
    }
    Value::Object(tool_call)
}

/// A native `fileChange` item's `changes`: update diffs as reported, added
/// and deleted files' contents as `+`/`-` lines.
fn codex_file_changes(payload: &Map<String, Value>) -> Vec<FileChange> {
    let changes = payload.get("changes").and_then(Value::as_array);
    changes
        .into_iter()
        .flatten()
        .filter_map(|change| {
            let path = change
                .get("path")
                .and_then(Value::as_str)
                .and_then(non_empty)?;
            let diff = change.get("diff").and_then(Value::as_str)?;
            let kind = change.get("kind").unwrap_or(&Value::Null);
            let move_to = kind["move_path"].as_str().and_then(non_empty);
            Some(match (kind["type"].as_str(), move_to) {
                (Some("add"), _) => FileChange::new(path, Some("add"), prefixed(diff, '+')),
                (Some("delete"), _) => FileChange::new(path, Some("delete"), prefixed(diff, '-')),
                (Some("update"), Some(to)) => {
                    let trailer = format!("\n\nMoved to: {to}");
                    let diff = diff.strip_suffix(&trailer).unwrap_or(diff);
                    let mut change = FileChange::new(to, Some("move"), diff.to_string());
                    change.move_from = Some(path.to_string());
                    change
                }
                (Some("update"), None) => FileChange::new(path, Some("update"), diff.to_string()),
                _ => FileChange::new(path, None, diff.to_string()),
            })
        })
        .collect()
}

fn normalize_tool_status(payload: &Map<String, Value>, default_status: &str) -> String {
    object_text(payload, &["status", "state"]).map_or_else(
        || default_status.to_string(),
        |raw| status_text(&raw, default_status),
    )
}

fn extract_file_paths(payload: &Map<String, Value>) -> Vec<String> {
    let mut paths = Vec::new();
    for key in ["file_paths", "filePaths", "paths"] {
        collect_file_paths(payload.get(key), &mut paths);
    }
    for key in ["changes", "edits", "files"] {
        collect_file_paths(payload.get(key), &mut paths);
    }
    paths.sort();
    paths.dedup();
    paths
}

fn collect_file_paths(value: Option<&Value>, paths: &mut Vec<String>) {
    match value {
        Some(Value::String(path)) => push_file_path(path, paths),
        Some(Value::Array(entries)) => {
            for entry in entries {
                collect_file_path_value(entry, paths);
            }
        }
        Some(Value::Object(object)) => {
            for key in ["path", "filePath", "file_path", "filename", "name"] {
                if let Some(path) = object.get(key).and_then(as_non_empty_string) {
                    push_file_path(&path, paths);
                    return;
                }
            }
        }
        _ => {}
    }
}

fn collect_file_path_value(value: &Value, paths: &mut Vec<String>) {
    match value {
        Value::String(path) => push_file_path(path, paths),
        Value::Object(object) => collect_file_paths(Some(&Value::Object(object.clone())), paths),
        _ => {}
    }
}

fn push_file_path(path: &str, paths: &mut Vec<String>) {
    if let Some(path) = non_empty(path) {
        paths.push(path.to_string());
    }
}
