//! Antigravity (`agy acp`) extensions to ACP v1, which the generic client in
//! [`crate::acp`] applies only when a harness shows them: the `_meta` system
//! prompt append, mid-turn steering, `update_steps` checklists, background
//! `schedule` calls, subagent and swarm launches, and `interaction_`
//! permission questions. A harness that sends none of these is unaffected.

use agent_client_protocol::v1::schema::{
    Implementation, Meta, PlanEntry, PlanEntryPriority, PlanEntryStatus, RequestPermissionOutcome,
    RequestPermissionResponse, SelectedPermissionOutcome,
};
use serde_json::{json, Value};
use spark_common::forms::FormReply;

/// Whether `initialize` advertised `agentCapabilities._meta.antigravity.systemPrompt.append`.
pub(crate) fn appends_system_prompt(capabilities_meta: Option<&Meta>) -> bool {
    // `Map` indexing panics on a missing key; `Value` indexing does not.
    capabilities_meta
        .and_then(|meta| meta.get("antigravity"))
        .is_some_and(|antigravity| antigravity["systemPrompt"]["append"] == true)
}

/// The `_meta` that appends `instructions` to Antigravity's system prompt on
/// `session/new`, `session/resume` and `session/load`.
pub(crate) fn system_prompt_meta(instructions: &str) -> Meta {
    let Value::Object(meta) = json!({"antigravity": {"systemPrompt": {"append": instructions}}})
    else {
        unreachable!("a JSON object literal")
    };
    meta
}

/// Whether `agentInfo` names Antigravity. Spark reads its tool titles,
/// `schedule` calls and `interaction_` permissions as Antigravity's only from
/// a harness that is.
pub(crate) fn is_antigravity(info: Option<&Implementation>) -> bool {
    info.is_some_and(|info| {
        let name = info.name.to_ascii_lowercase();
        name.contains("antigravity") || name.contains("agy")
    })
}

/// Whether the agent takes a `session/prompt` sent while another is open as
/// steering for that turn: Antigravity 1.5.0 or later, by its `agentInfo`.
pub(crate) fn steers_mid_turn(info: Option<&Implementation>) -> bool {
    let Some(info) = info.filter(|info| is_antigravity(Some(info))) else {
        return false;
    };
    // Release precedence: a prerelease (`-rc.1`) of 1.5.0 is below it;
    // build metadata (`+…`) does not count.
    let version = info.version.trim().trim_start_matches('v');
    let (core, prerelease) = match version.find(['-', '+']) {
        Some(at) => (&version[..at], version[at..].starts_with('-')),
        None => (version, false),
    };
    let mut parts = core.split('.').map(|part| part.parse::<u64>().ok());
    let mut next = || parts.next().flatten();
    match (next(), next(), next()) {
        (Some(major), Some(minor), Some(patch)) => {
            (major, minor, patch) > (1, 5, 0) || ((major, minor, patch) == (1, 5, 0) && !prerelease)
        }
        _ => false,
    }
}

/// The tool an Antigravity call title names: `Running x`, `Run x?` or `Run x`.
fn titled_tool(raw: &Value) -> Option<&str> {
    let title = raw["title"].as_str()?;
    let rest = title
        .strip_prefix("Running ")
        .or_else(|| title.strip_prefix("Run "))?;
    let name = rest.strip_suffix('?').unwrap_or(rest);
    (!name.is_empty() && !name.contains(char::is_whitespace)).then_some(name)
}

/// Antigravity reports its own tools with no ACP kind, or `other`.
fn is_unkinded(raw: &Value) -> bool {
    raw["kind"].is_null() || raw["kind"] == "other"
}

/// Whether the call is an MCP tool, whatever its name collides with.
pub(crate) fn is_mcp_tool_call(raw: &Value) -> bool {
    raw["_meta"]["is_mcp_tool_call"] == true
}

/// Whether the call is Antigravity's `update_steps` checklist, by its title
/// and kind, with or without its `steps` yet; never an MCP tool or a tool of
/// another kind that shares the title.
pub(crate) fn is_update_steps(raw: &Value) -> bool {
    is_unkinded(raw) && !is_mcp_tool_call(raw) && titled_tool(raw) == Some("update_steps")
}

/// An `update_steps` input's `steps` (`[{title, status}]`) as ACP plan entries,
/// so it reads as the agent's plan; `done` is `completed`.
pub(crate) fn plan_entries(raw_input: &Value) -> Option<Vec<PlanEntry>> {
    let steps = raw_input["steps"].as_array()?;
    Some(
        steps
            .iter()
            .filter_map(|step| {
                let status = match step["status"].as_str() {
                    Some("done" | "completed") => PlanEntryStatus::Completed,
                    Some("in_progress") => PlanEntryStatus::InProgress,
                    _ => PlanEntryStatus::Pending,
                };
                Some(PlanEntry::new(
                    step["title"].as_str()?,
                    PlanEntryPriority::Medium,
                    status,
                ))
            })
            .collect(),
    )
}

/// Whether the call is a `schedule` that has not ended: the wake it
/// schedules outlives `end_turn`, like a background command.
pub(crate) fn is_open_schedule(raw: &Value) -> bool {
    // Whatever ACP kind it reports, such as `execute`.
    !is_mcp_tool_call(raw)
        && titled_tool(raw) == Some("schedule")
        && !matches!(raw["status"].as_str(), Some("completed" | "failed"))
}

/// The subagent tool an Antigravity call runs: `start_subagent` or
/// `invoke_subagent`, or `swarm` adding a worker, by its title or name.
/// Never an MCP tool of a colliding name.
pub(crate) fn subagent_tool(raw: &Value) -> Option<&'static str> {
    if !is_unkinded(raw) || is_mcp_tool_call(raw) {
        return None;
    }
    // Named by its title, or by its programmatic name with any title.
    [
        titled_tool(raw),
        raw["title"].as_str(),
        raw["name"].as_str(),
        raw["_meta"]["toolName"].as_str(),
    ]
    .into_iter()
    .flatten()
    .find_map(|tool| match tool {
        "start_subagent" => Some("start_subagent"),
        "invoke_subagent" => Some("invoke_subagent"),
        "swarm" if raw["rawInput"]["action"] == "add" => Some("swarm"),
        _ => None,
    })
}

/// A swarm worker's brief: its `brief`, else its `tasks` (text, or a list of texts).
pub(crate) fn swarm_brief(raw_input: &Value) -> Option<String> {
    let text = |value: &Value| {
        value
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_string)
    };
    text(&raw_input["brief"])
        .or_else(|| text(&raw_input["tasks"]))
        .or_else(|| {
            let tasks = raw_input["tasks"]
                .as_array()?
                .iter()
                .filter_map(text)
                .collect::<Vec<_>>();
            (!tasks.is_empty()).then(|| tasks.join("\n"))
        })
}

/// The form field an `interaction_` question's choice is answered in.
const CHOICE: &str = "choice";

/// Whether a `session/request_permission` is Antigravity asking the user a
/// question (`toolCallId` `interaction_…` with options to choose from)
/// rather than asking for approval.
pub(crate) fn is_interaction(params: &Value) -> bool {
    params["toolCall"]["toolCallId"]
        .as_str()
        .is_some_and(|id| id.starts_with("interaction_"))
        && params["options"]
            .as_array()
            .is_some_and(|options| !options.is_empty())
}

/// An `interaction_` question as `elicitation/create` form params: one
/// required single-select field whose values are the offered option IDs.
pub(crate) fn interaction_form(params: &Value) -> Value {
    let choices = params["options"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|option| {
            let id = &option["optionId"];
            let name = option["name"]
                .as_str()
                .filter(|name| !name.trim().is_empty())
                .map_or_else(|| id.clone(), |name| json!(name));
            json!({"const": id, "title": name})
        })
        .collect::<Vec<_>>();
    let question = params["toolCall"]["title"]
        .as_str()
        .filter(|title| !title.trim().is_empty())
        .unwrap_or("Choose an option.");
    json!({
        "mode": "form",
        "sessionId": params["sessionId"],
        "toolCallId": params["toolCall"]["toolCallId"],
        "message": question,
        "requestedSchema": {
            "type": "object",
            "properties": {CHOICE: {"type": "string", "title": "Answer", "oneOf": choices}},
            "required": [CHOICE],
        },
    })
}

/// The permission response a form reply to [`interaction_form`]'s `schema`
/// gives: the chosen offered option, else cancelled.
pub(crate) fn interaction_reply(schema: &Value, reply: &FormReply) -> Value {
    let chosen = match reply {
        FormReply::Accept { content } => content.get(CHOICE).and_then(Value::as_str),
        FormReply::Decline | FormReply::Cancel => None,
    };
    let offered = |id: &str| {
        schema["properties"][CHOICE]["oneOf"]
            .as_array()
            .is_some_and(|choices| choices.iter().any(|choice| choice["const"] == id))
    };
    let outcome = match chosen.filter(|id| offered(id)) {
        Some(id) => {
            RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(id.to_string()))
        }
        None => RequestPermissionOutcome::Cancelled,
    };
    serde_json::to_value(RequestPermissionResponse::new(outcome)).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steering_needs_antigravity_1_5_or_later() {
        for (name, version, steers) in [
            ("antigravity", "1.5.0", true),
            ("Antigravity CLI", "1.6.2-beta", true),
            ("agy", "v2.0.0", true),
            ("antigravity", "1.4.9", false),
            ("antigravity", "1.5.0-rc.1", false),
            ("antigravity", "1.5.0+build.7", true),
            ("antigravity", "unknown", false),
            ("opencode", "9.9.9", false),
        ] {
            let info = Implementation::new(name, version);
            assert_eq!(steers_mid_turn(Some(&info)), steers, "{name} {version}");
        }
        assert!(!steers_mid_turn(None));
    }

    #[test]
    fn only_an_advertised_append_appends() {
        let meta = |value: Value| match value {
            Value::Object(meta) => meta,
            _ => unreachable!(),
        };
        assert!(appends_system_prompt(Some(&meta(
            json!({"antigravity": {"systemPrompt": {"append": true}}})
        ))));
        for other in [json!({}), json!({"other": true}), json!({"antigravity": 1})] {
            assert!(!appends_system_prompt(Some(&meta(other))));
        }
        assert!(!appends_system_prompt(None));
    }

    #[test]
    fn interaction_replies_select_only_an_offered_option() {
        let form = interaction_form(&json!({
            "toolCall": {"toolCallId": "interaction_1", "title": "Which?"},
            "options": [{"optionId": "a", "name": "A", "kind": "allow_once"}],
        }));
        let schema = &form["requestedSchema"];
        assert!(spark_common::forms::check_schema(schema).is_ok());
        let accept = |id: &str| FormReply::Accept {
            content: serde_json::Map::from_iter([(CHOICE.to_string(), json!(id))]),
        };
        assert_eq!(
            interaction_reply(schema, &accept("a")),
            json!({"outcome": {"outcome": "selected", "optionId": "a"}})
        );
        for reply in [accept("b"), FormReply::Decline, FormReply::Cancel] {
            assert_eq!(
                interaction_reply(schema, &reply),
                json!({"outcome": {"outcome": "cancelled"}})
            );
        }
    }
}
