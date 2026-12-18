//! `inbox`: what waits on a human, from `/workspace/api/attention`.

use std::fmt::Write as _;

use serde_json::{json, Value};

/// The attention items in `project`, or all of them. The route takes no
/// filter, so the CLI keeps the items whose `project_path` is `project`
/// exactly as the server spells it: one server project. It never resolves
/// the path here, where a symlink could alias another server project.
pub(crate) fn inbox(payload: &Value, project: Option<&str>) -> Value {
    let items = payload["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| project.is_none_or(|project| item["project_path"] == project))
        .cloned()
        .collect::<Vec<_>>();
    json!({ "items": items })
}

/// Two lines per item: what it is, then the ids that act on it.
pub(crate) fn inbox_text(inbox: &Value) -> String {
    let items = inbox["items"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    if items.is_empty() {
        return "Nothing is waiting on you.\n".to_string();
    }
    let field = |item: &Value, key: &str| item[key].as_str().unwrap_or_default().trim().to_string();
    let mut text = String::new();
    for item in items {
        let kind = field(item, "kind");
        let title = field(item, "title");
        let question = field(item, "question");
        let _ = write!(text, "[{kind}]");
        if !title.is_empty() {
            let _ = write!(text, " {title}");
        }
        if !question.is_empty() {
            let separator = if title.is_empty() { " " } else { ": " };
            let _ = write!(text, "{separator}{question}");
        }
        let ids = match kind.as_str() {
            "run_gate" => {
                let run_id = field(item, "run_id");
                let flow_name = field(item, "flow_name");
                let question_id = field(item, "id")
                    .strip_prefix(&format!("{run_id}:"))
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .map(str::to_string);
                match question_id {
                    Some(question_id) => {
                        format!("run {run_id} ({flow_name}), question {question_id}")
                    }
                    None => format!("run {run_id} ({flow_name})"),
                }
            }
            "mission" => format!("mission {}", field(item, "mission_id")),
            "chat_question" | "flow_run_request" => format!(
                "conversation {}, request {}",
                field(item, "conversation_handle"),
                field(item, "id")
            ),
            "user_request" => {
                let mut parts = Vec::new();
                let mission_id = field(item, "mission_id");
                if !mission_id.is_empty() {
                    parts.push(format!("mission {mission_id}"));
                }
                let handle = field(item, "conversation_handle");
                if !handle.is_empty() {
                    parts.push(format!("conversation {handle}"));
                }
                parts.push(format!("request {}", field(item, "id")));
                parts.join(", ")
            }
            _ => format!("id {}", field(item, "id")),
        };
        let _ = writeln!(
            text,
            "\n  {ids} in {} at {}",
            field(item, "project_path"),
            field(item, "updated_at")
        );
    }
    text
}
