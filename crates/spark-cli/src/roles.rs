//! `role memory --text`.

use serde_json::Value;

/// A memory file's content, or the list of memory files.
pub(crate) fn role_memory_text(payload: &Value) -> String {
    if let Some(content) = payload["content"].as_str() {
        let mut text = content.to_string();
        if !text.ends_with('\n') {
            text.push('\n');
        }
        return text;
    }
    let files = payload["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|file| format!("{file}\n"))
        .collect::<String>();
    if files.is_empty() {
        "No memory files.\n".to_string()
    } else {
        files
    }
}
