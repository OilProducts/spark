//! Trigger list, detail and issue text.

use std::fmt::Write as _;

use serde_json::Value;

/// The action field naming a trigger's target: its mission, conversation, role, or flow.
fn action_target_key(action: &serde_json::Map<String, Value>) -> &'static str {
    match action.get("mode").and_then(Value::as_str) {
        Some("mission") => "mission_id",
        Some("conversation") => "conversation_id",
        Some("role") => "role",
        _ => "flow_name",
    }
}

pub(crate) fn trigger_list_text(payload: &Value) -> String {
    let rows = payload.as_array().map(Vec::as_slice).unwrap_or(&[]);
    let mut text = String::new();
    for row in rows {
        let Some(row) = row.as_object() else {
            continue;
        };
        let name = row
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        let trigger_id = row
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        let source_type = row
            .get("source_type")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        let enabled = row.get("enabled").and_then(Value::as_bool).unwrap_or(false);
        let protected = row
            .get("protected")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let flow_name = row
            .get("action")
            .and_then(Value::as_object)
            .and_then(|action| action.get(action_target_key(action)))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        let project_path = row
            .get("project_path")
            .and_then(Value::as_str)
            .unwrap_or_default();
        writeln!(
            &mut text,
            "{trigger_id}: {name} [{source_type}] -> {flow_name}"
        )
        .expect("writing to String cannot fail");
        writeln!(
            &mut text,
            "  project={project_path} enabled={} protected={}",
            enabled, protected
        )
        .expect("writing to String cannot fail");
    }
    text
}

pub(crate) fn trigger_text(payload: &Value) -> String {
    let Some(object) = payload.as_object() else {
        let mut text = payload.to_string();
        text.push('\n');
        return text;
    };
    let action = object.get("action").and_then(Value::as_object);
    let state = object.get("state").and_then(Value::as_object);
    let enabled = object
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let protected = object
        .get("protected")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let project_path = object
        .get("project_path")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let last_fired_at = state
        .and_then(|state| state.get("last_fired_at"))
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .unwrap_or("(never)");
    let last_result = state
        .and_then(|state| state.get("last_result"))
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .unwrap_or("(none)");
    let next_run_at = state
        .and_then(|state| state.get("next_run_at"))
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .unwrap_or("(n/a)");

    let mut text = String::new();
    writeln!(
        &mut text,
        "ID: {}",
        object.get("id").and_then(Value::as_str).unwrap_or_default()
    )
    .expect("writing to String cannot fail");
    writeln!(
        &mut text,
        "Name: {}",
        object
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
    )
    .expect("writing to String cannot fail");
    writeln!(&mut text, "Project: {project_path}").expect("writing to String cannot fail");
    writeln!(
        &mut text,
        "Source Type: {}",
        object
            .get("source_type")
            .and_then(Value::as_str)
            .unwrap_or_default()
    )
    .expect("writing to String cannot fail");
    writeln!(&mut text, "Enabled: {}", enabled).expect("writing to String cannot fail");
    writeln!(&mut text, "Protected: {}", protected).expect("writing to String cannot fail");
    writeln!(
        &mut text,
        "{} Target: {}",
        match action.and_then(|a| a.get("mode")).and_then(Value::as_str) {
            Some("mission") => "Mission",
            Some("conversation") => "Conversation",
            Some("role") => "Role",
            _ => "Flow",
        },
        action
            .and_then(|action| action.get(action_target_key(action)))
            .and_then(Value::as_str)
            .unwrap_or_default()
    )
    .expect("writing to String cannot fail");
    writeln!(&mut text, "Last Fired: {last_fired_at}").expect("writing to String cannot fail");
    writeln!(&mut text, "Last Result: {last_result}").expect("writing to String cannot fail");
    writeln!(&mut text, "Next Run: {next_run_at}").expect("writing to String cannot fail");
    if let Some(webhook_secret) = object
        .get("webhook_secret")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
    {
        writeln!(&mut text, "Webhook Secret: {webhook_secret}")
            .expect("writing to String cannot fail");
    }
    text
}

/// One line per definition that cannot run.
pub(crate) fn trigger_issues_text(payload: &Value) -> String {
    let rows = payload.as_array().map(Vec::as_slice).unwrap_or(&[]);
    if rows.is_empty() {
        return "No trigger issues.\n".to_string();
    }
    let mut text = String::new();
    for row in rows {
        let trigger = row["trigger_id"].as_str().unwrap_or("(unknown trigger)");
        writeln!(
            &mut text,
            "{}: {trigger}: {}",
            row["project_path"].as_str().unwrap_or_default(),
            row["error"].as_str().unwrap_or_default()
        )
        .expect("writing to String cannot fail");
    }
    text
}
