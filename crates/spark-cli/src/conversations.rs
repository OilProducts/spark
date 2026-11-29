//! Conversation list and transcript text.

use std::fmt::Write as _;

use serde_json::Value;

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

    if let Some(conv) = rows
        .iter()
        .find(|row| row["kind"] == "conversation" && row["payload"].is_object())
        .and_then(|row| row["payload"].as_object())
    {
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
        text.push_str(":\n");

        let mut printed_text = false;
        if let Some(segments) = segments_by_turn.get(turn_id) {
            for (_, _, segment) in segments {
                let seg_kind = segment["kind"].as_str().unwrap_or("segment").trim();
                let seg_content = segment["content"].as_str().unwrap_or_default().trim();
                if seg_kind == "assistant_message" {
                    if !seg_content.is_empty() {
                        writeln!(&mut text, "{seg_content}")
                            .expect("writing to String cannot fail");
                        printed_text = true;
                    }
                } else {
                    writeln!(&mut text, "  {}", summarize_segment(segment))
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

fn summarize_segment(segment: &Value) -> String {
    let kind = segment["kind"].as_str().unwrap_or("segment").trim();
    let status = segment["status"].as_str().unwrap_or_default().trim();
    let mut summary = match kind {
        "tool_call" | "model_tool_call" => {
            let tool = &segment["tool_call"];
            let label = tool["title"]
                .as_str()
                .or_else(|| tool["name"].as_str())
                .or_else(|| tool["kind"].as_str())
                .map(str::trim)
                .filter(|value| !value.is_empty());
            let tool_status = tool["status"]
                .as_str()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or(status);
            match (label, tool_status.is_empty()) {
                (Some(label), false) => format!("[{kind}: {label} ({tool_status})]"),
                (Some(label), true) => format!("[{kind}: {label}]"),
                (None, false) => format!("[{kind} ({tool_status})]"),
                (None, true) => format!("[{kind}]"),
            }
        }
        "plan" => {
            let preview = segment["content"]
                .as_str()
                .and_then(|content| content.lines().find(|line| !line.trim().is_empty()))
                .map(|line| {
                    let trimmed = line.trim();
                    let truncated: String = trimmed.chars().take(80).collect();
                    if trimmed.chars().count() > 80 {
                        format!("{truncated}...")
                    } else {
                        truncated
                    }
                });
            match (preview, status.is_empty()) {
                (Some(preview), false) => format!("[plan ({status}): {preview}]"),
                (Some(preview), true) => format!("[plan: {preview}]"),
                (None, false) => format!("[plan ({status})]"),
                (None, true) => "[plan]".to_string(),
            }
        }
        _ => {
            if status.is_empty() || status == "complete" {
                format!("[{kind}]")
            } else {
                format!("[{kind} ({status})]")
            }
        }
    };
    if let Some(error) = segment["error"]
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        let _ = write!(summary, " — {error}");
    }
    summary
}
