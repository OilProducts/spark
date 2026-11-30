//! `project list --text` and `project metadata --text`.

use std::fmt::Write as _;

use serde_json::Value;

pub(crate) fn project_list_text(payload: &Value) -> String {
    let rows = payload.as_array().map(Vec::as_slice).unwrap_or(&[]);
    if rows.is_empty() {
        return "No projects found.\n".to_string();
    }
    let mut text = String::new();
    for row in rows {
        let Some(project) = row.as_object() else {
            continue;
        };
        let name = project
            .get("display_name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        let path = project
            .get("project_path")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        let is_default = project
            .get("is_default")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let is_favorite = project
            .get("is_favorite")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let folder_exists = project
            .get("folder_exists")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let profile = project
            .get("execution_profile_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty());

        let mut flags = Vec::new();
        if is_default {
            flags.push("default");
        }
        if is_favorite {
            flags.push("favorite");
        }
        if !folder_exists {
            flags.push("missing");
        }

        if name.is_empty() {
            write!(&mut text, "{path}").expect("writing to String cannot fail");
        } else {
            write!(&mut text, "{name}: {path}").expect("writing to String cannot fail");
        }
        if !flags.is_empty() {
            write!(&mut text, " [{}]", flags.join(", ")).expect("writing to String cannot fail");
        }
        if let Some(profile) = profile {
            write!(&mut text, " (profile: {profile})").expect("writing to String cannot fail");
        }
        text.push('\n');
    }
    text
}

pub(crate) fn project_metadata_text(payload: &Value) -> String {
    let field = |key: &str| payload[key].as_str().unwrap_or("(none)");
    format!(
        "Name: {}\nDirectory: {}\nBranch: {}\nCommit: {}\n",
        field("name"),
        field("directory"),
        field("branch"),
        field("commit")
    )
}
