//! Sending a request with its bearer, and printing its response or failure.

use std::fmt::Write as _;
use std::io::Write;
use std::time::Duration;

use serde_json::Value;
use spark_common::paths::Environment;

use crate::conversations::{
    conversation_action, conversation_list_text, conversation_read_text, transcript_text,
};
use crate::flows::{flow_files_text, flow_inputs_output, flow_list_text, flow_validation_output};
use crate::inbox::{inbox, inbox_text};
use crate::input::env_value;
use crate::missions::create_and_start_mission;
use crate::models::{models_text, provider_statuses};
use crate::output::{failure, success_json, CommandOutput};
use crate::plan::query;
use crate::projects::{project_list_text, project_metadata_text};
use crate::roles::role_memory_text;
use crate::runs::{answer_open_run_question, run_result_text, stream_events};
use crate::target::origin_url;
use crate::triggers::{trigger_issues_text, trigger_list_text, trigger_text};
use crate::{http_status_exit_code, ApiRequestPlan, Hint, HttpMethod, View, EXIT_GENERAL_FAILURE};

/// The client's limit on one request, and so on a `run events` stream
/// without `--until-done`. Longer than the 20 s a server gives a linked
/// environment, so a stalled one's error reaches the CLI first.
pub(crate) const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Automatic owner and agent credentials are pinned to one origin.
pub(crate) struct Tokens {
    manual: Option<String>,
    automatic: Option<(String, reqwest::Url)>,
}

fn local_owner(
    plan: &ApiRequestPlan,
    env: &impl Environment,
) -> Result<Option<(String, reqwest::Url)>, String> {
    if [
        "SPARK_API_TOKEN",
        "SPARK_AGENT_API_TOKEN",
        "SPARK_AGENT_API_ORIGIN",
        "SPARK_AGENT_LOOPBACK_URL",
        "SPARK_CONVERSATION_HANDLE",
        "SPARK_RUN_ID",
    ]
    .iter()
    .any(|key| env.is_set(key))
    {
        return Ok(None);
    }
    let Some(origin) = origin_url(&plan.base_url).filter(|url| {
        url.scheme() == "http"
            && url.host_str().is_some_and(|host| {
                matches!(host, "localhost" | "[::1]")
                    || host
                        .parse::<std::net::Ipv4Addr>()
                        .is_ok_and(|ip| ip.is_loopback())
            })
    }) else {
        return Ok(None);
    };
    let path = spark_common::settings::resolve_data_dir(env)
        .map_err(|e| e.to_string())?
        .join("runtime/owner.token");
    match std::fs::read_to_string(&path) {
        Ok(token) => Ok(Some((token.trim().to_owned(), origin))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("Cannot read {}: {error}", path.display())),
    }
}

pub(crate) fn execute(
    plan: &ApiRequestPlan,
    env: &impl Environment,
    out: &mut dyn Write,
) -> CommandOutput {
    let origin = env_value(env, "SPARK_AGENT_API_ORIGIN");
    let bearer = env_value(env, "SPARK_AGENT_API_TOKEN");
    let managed = origin.is_some()
        || bearer.is_some()
        || env_value(env, "SPARK_AGENT_LOOPBACK_URL").is_some();
    let automatic = bearer.zip(origin.as_deref().and_then(origin_url));
    if managed && automatic.is_none() {
        return failure(
            "Managed agent requires SPARK_AGENT_API_TOKEN and a valid SPARK_AGENT_API_ORIGIN.",
            EXIT_GENERAL_FAILURE,
            None,
            Some((&plan.base_url, plan.target_source)),
        );
    }
    let automatic = match local_owner(plan, env) {
        Ok(owner) => automatic.or(owner),
        Err(error) => {
            return failure(
                error,
                EXIT_GENERAL_FAILURE,
                None,
                Some((&plan.base_url, plan.target_source)),
            )
        }
    };
    let token = &Tokens {
        manual: env_value(env, "SPARK_API_TOKEN"),
        automatic,
    };
    let resolved;
    let plan = if plan.environment.is_some() {
        resolved = match resolve_environment(plan, token) {
            Ok(plan) => plan,
            Err(error) => return failure_output(plan, error, token),
        };
        &resolved
    } else {
        plan
    };
    let payload = match &plan.view {
        View::RawText => return request_raw_text(plan, token),
        View::Events {
            run_id,
            after,
            text,
            until_done,
        } => return stream_events(plan, run_id, *after, *text, *until_done, token, out),
        View::AnswerOnce { check_command } => {
            return submit_answer_once(plan, token, check_command)
        }
        View::AnswerOpenRunQuestion { run_id } => {
            return answer_open_run_question(plan, run_id, token)
        }
        View::MissionCreateAndStart => return create_and_start_mission(plan, token),
        View::Conversation(action) => return conversation_action(plan, action, token),
        View::Providers {
            providers,
            endpoint,
            text,
        } => return provider_statuses(plan, providers, endpoint, *text, token),
        _ => request_json(plan, token),
    };
    let payload = match payload {
        Ok(payload) => payload,
        Err(error) => return failure_output(plan, error, token),
    };
    let shaped = match plan.view {
        View::FlowListText | View::ProjectListText | View::TriggerIssuesText => payload.is_array(),
        View::FlowFilesText | View::FlowInputs | View::RoleFileText => payload["files"].is_array(),
        View::Inbox { .. } => payload["items"].is_array(),
        View::ProjectMetadataText | View::RoleMemoryText => payload.is_object(),
        View::ConversationListText | View::ConversationReadText | View::RunTranscriptText => {
            payload["rows"].is_array()
        }
        View::ModelsText => payload.is_object() && payload["models"].is_array(),
        View::RunResultText => payload.is_object(),
        _ => true,
    };
    if !shaped {
        return failure(
            format!(
                "The server answered with JSON this command cannot read: {}",
                payload.to_string().chars().take(200).collect::<String>()
            ),
            EXIT_GENERAL_FAILURE,
            None,
            Some((&plan.base_url, plan.target_source)),
        );
    }
    // Text from agents, tools, project files and providers has its control
    // characters escaped; flow files print exactly as authored.
    let inert_text = |text: String| CommandOutput::stdout(0, inert(&text));
    match plan.view {
        View::FlowListText => CommandOutput::stdout(0, flow_list_text(&payload)),
        View::FlowFilesText => CommandOutput::stdout(0, flow_files_text(&payload)),
        View::FlowInputs => flow_inputs_output(&payload),
        View::ConversationListText => inert_text(conversation_list_text(&payload)),
        View::ConversationReadText => inert_text(conversation_read_text(&payload)),
        View::ModelsText => CommandOutput::stdout(0, models_text(&payload)),
        View::ProjectListText => CommandOutput::stdout(0, project_list_text(&payload)),
        View::TriggerListText => CommandOutput::stdout(0, trigger_list_text(&payload)),
        View::TriggerText => CommandOutput::stdout(0, trigger_text(&payload)),
        View::RunTranscriptText => inert_text(transcript_text(&payload)),
        View::RunResultText => inert_text(run_result_text(&payload)),
        View::RunSteer => CommandOutput {
            exit_code: if payload["status"] == "rejected" {
                EXIT_GENERAL_FAILURE
            } else {
                0
            },
            ..success_json(&payload)
        },
        View::Validation { text } => flow_validation_output(&payload, text),
        View::TriggerIssuesText => inert_text(trigger_issues_text(&payload)),
        View::ProjectMetadataText => inert_text(project_metadata_text(&payload)),
        View::RoleFileText => inert_text(flow_files_text(&payload)),
        View::RoleMemoryText => inert_text(role_memory_text(&payload)),
        View::Inbox { ref project, text } => {
            let inbox = inbox(&payload, project.as_deref());
            match text {
                true => inert_text(inbox_text(&inbox)),
                false => success_json(&inbox),
            }
        }
        _ => success_json(&payload),
    }
}

fn resolve_environment(plan: &ApiRequestPlan, token: &Tokens) -> Result<ApiRequestPlan, Failure> {
    let selector = plan.environment.as_deref().unwrap().trim();
    let mut read = plan.clone();
    read.environment = None;
    read.method = HttpMethod::Get;
    read.body = None;
    read.path = "/workspace/api/environments/links".into();
    let links = request_json(&read, token)?;
    if links["environment_id"] == selector {
        if plan.method != HttpMethod::Get {
            return Err(Failure::Transport(
                "For local work omit --environment.".into(),
            ));
        }
        return Ok(ApiRequestPlan {
            environment: None,
            ..plan.clone()
        });
    }
    let links = links["links"]
        .as_array()
        .ok_or_else(|| Failure::Transport("Invalid environment link list.".into()))?;
    let id = spark_storage::environment::resolve_link_id(
        selector,
        links.iter().filter_map(|link| {
            Some((
                link["environment_id"].as_str()?,
                link["label"].as_str().unwrap_or_default(),
            ))
        }),
    )
    .map_err(Failure::Transport)?;
    Ok(ApiRequestPlan {
        environment: Some(id.to_owned()),
        ..plan.clone()
    })
}

fn qualify_handles(mut result: Value, id: &str) -> Value {
    let qualify = |record: &mut Value, key: &str| {
        if let Some(handle) = record[key]
            .as_str()
            .filter(|h| !h.is_empty() && !h.contains('@'))
        {
            let target = record["environment_id"].as_str().unwrap_or(id);
            record[key] = Value::String(format!("{handle}@{target}"));
        }
    };
    qualify(&mut result, "conversation_handle");
    for key in ["roles", "missions"] {
        if let Some(items) = result.get_mut(key).and_then(Value::as_array_mut) {
            for item in items {
                qualify(item, "conversation_handle");
            }
        }
    }
    if let Some(rows) = result.get_mut("rows").and_then(Value::as_array_mut) {
        for row in rows {
            if row["kind"] == "conversation" {
                qualify(&mut row["payload"], "handle");
                qualify(&mut row["payload"], "conversation_handle");
            }
            if row["payload"]["kind"] == "peer_message" {
                qualify(&mut row["payload"]["recipient"], "conversation_handle");
            }
            if let Some(events) = row
                .pointer_mut("/payload/inbox_events")
                .and_then(Value::as_array_mut)
            {
                for event in events {
                    if let Some(sender) = event.pointer_mut("/payload/sender") {
                        qualify(sender, "conversation_handle");
                    }
                }
            }
        }
    }
    result
}

/// The text with control characters other than newline and tab escaped
/// (`\u{1b}`), so server content cannot drive the terminal.
pub(crate) fn inert(text: &str) -> String {
    let mut inert = String::with_capacity(text.len());
    for c in text.replace("\r\n", "\n").chars() {
        match c {
            '\n' | '\t' => inert.push(c),
            c if c.is_control() => inert.extend(c.escape_default()),
            c => inert.push(c),
        }
    }
    inert
}

pub(crate) enum Failure {
    Transport(String),
    Http(u16, String),
}

fn transport(error: reqwest::Error) -> Failure {
    Failure::Transport(format!("Request failed: {error}"))
}

/// Sends the automatic bearer only to its pinned origin, else any manual
/// one. Automatic credentials bypass proxies and redirects so they cannot
/// reach a different origin. Without `follow_redirects` a redirect is an
/// error too, so the request is sent exactly once.
pub(crate) fn send(
    plan: &ApiRequestPlan,
    token: &Tokens,
    timeout: Option<Duration>,
    follow_redirects: bool,
) -> Result<reqwest::blocking::Response, Failure> {
    let mut url = plan.base_url.trim_end_matches('/').to_owned();
    if let Some(id) = &plan.environment {
        let _ = write!(
            url,
            "/workspace/api/environments/links/{}",
            crate::plan::encode(id)
        );
        if plan.method == HttpMethod::Get {
            url.push_str("/proxy");
            url.push_str(&plan.path);
        } else {
            url.push_str(
                plan.path
                    .strip_prefix("/workspace/api")
                    .unwrap_or(&plan.path),
            );
        }
    } else {
        url.push_str(&plan.path);
    }
    let automatic = token.automatic.as_ref().filter(|(_, origin)| {
        reqwest::Url::parse(&url).is_ok_and(|url| url.origin() == origin.origin())
    });
    let bearer = automatic
        .map(|(bearer, _)| bearer)
        .or(token.manual.as_ref());
    let managed = automatic.is_some();
    let follow_redirects = follow_redirects && !managed;
    let mut client = reqwest::blocking::Client::builder().timeout(timeout);
    if managed {
        client = client.no_proxy();
    }
    if !follow_redirects {
        client = client.redirect(reqwest::redirect::Policy::none());
    }
    let client = client.build().map_err(transport)?;
    let mut request = match plan.method {
        HttpMethod::Get => client.get(&url),
        HttpMethod::Post => client.post(&url),
        HttpMethod::Patch => client.patch(&url),
        HttpMethod::Put => client.put(&url),
        HttpMethod::Delete => client.delete(&url),
    };
    if let Some(body) = &plan.body {
        request = request.json(body);
    }
    if let Some(bearer) = bearer {
        request = request.bearer_auth(bearer);
    }
    let response = request.send().map_err(transport)?;
    let status = response.status();
    if !follow_redirects && status.is_redirection() {
        let request = if managed { "a Spark-managed" } else { "this" };
        return Err(Failure::Http(
            status.as_u16(),
            format!("The server answered {status}; {request} request does not follow redirects."),
        ));
    }
    Ok(response)
}

/// The response, or the server's error from it.
pub(crate) fn check_status(
    response: reqwest::blocking::Response,
) -> Result<reqwest::blocking::Response, Failure> {
    let status = response.status();
    if !(status.is_client_error() || status.is_server_error()) {
        return Ok(response);
    }
    let text = response.text().map_err(transport)?;
    let payload = serde_json::from_str::<Value>(&text).unwrap_or(Value::Null);
    Err(Failure::Http(
        status.as_u16(),
        error_message_from_payload(&payload, &text),
    ))
}

/// The response's JSON; a success that is not JSON is an error, never an
/// empty result.
fn read_payload(response: reqwest::blocking::Response) -> Result<Value, Failure> {
    let status = response.status();
    let text = check_status(response)?.text().map_err(transport)?;
    serde_json::from_str(&text).map_err(|_| {
        Failure::Transport(format!(
            "The server answered {status} with a body that is not JSON: {:?}",
            text.chars().take(200).collect::<String>()
        ))
    })
}

pub(crate) fn request_json(plan: &ApiRequestPlan, token: &Tokens) -> Result<Value, Failure> {
    let payload = send(
        plan,
        token,
        Some(REQUEST_TIMEOUT),
        plan.environment.is_none(),
    )
    .and_then(read_payload)
    .map_err(|error| match (&plan.environment, error) {
        (Some(env), Failure::Transport(detail)) if plan.method == HttpMethod::Post => {
            Failure::Transport(format!(
                "Could not confirm acceptance on {env} ({detail}). Check the remote before resubmitting."
            ))
        }
        (_, error) => error,
    })?;
    Ok(match &plan.environment {
        Some(id) if plan.path.starts_with("/workspace/api/") => qualify_handles(payload, id),
        _ => payload,
    })
}

fn request_raw_text(plan: &ApiRequestPlan, token: &Tokens) -> CommandOutput {
    let response = match send(plan, token, Some(REQUEST_TIMEOUT), true).and_then(check_status) {
        Ok(response) => response,
        Err(error) => return failure_output(plan, error, token),
    };
    match response.text().map_err(transport) {
        Ok(text) => CommandOutput::stdout(0, text),
        Err(error) => failure_output(plan, error, token),
    }
}

/// The failure as JSON on stderr, naming the target, with the plan's hint
/// when the server's error is the one it answers.
pub(crate) fn failure_output(
    plan: &ApiRequestPlan,
    error: Failure,
    token: &Tokens,
) -> CommandOutput {
    let target = Some((plan.base_url.as_str(), plan.target_source));
    let (status, mut message) = match error {
        Failure::Transport(message) => return failure(message, EXIT_GENERAL_FAILURE, None, target),
        Failure::Http(status, message) => (status, message),
    };
    match &plan.hint {
        Some(Hint::Flow {
            name,
            project,
            conversation,
        }) if status == 404 && message.contains("Unknown flow") => {
            let project = project.clone().or_else(|| {
                conversation
                    .as_deref()
                    .and_then(|handle| conversation_project(plan, handle, token))
            });
            if let Some(names) = similar_flows(plan, name, project, token) {
                let _ = write!(message, "; did you mean {names}?");
            }
        }
        Some(Hint::Retry { run_id })
            if status == 409 && message.contains("Retry requires a failed pipeline") =>
        {
            let _ = write!(
                message,
                "; use spark run continue {run_id} --from <node> to resume a run that did not fail"
            );
        }
        _ => {}
    }
    failure(message, http_status_exit_code(status), Some(status), target)
}

/// The project of the conversation with this handle.
// ponytail: reads every conversation's summary row, only after a flow 404;
// add a by-handle read route if this path gets hot.
fn conversation_project(plan: &ApiRequestPlan, handle: &str, token: &Tokens) -> Option<String> {
    let list = ApiRequestPlan {
        method: HttpMethod::Get,
        path: "/workspace/api/projects/conversations".to_string(),
        body: None,
        ..plan.clone()
    };
    let conversations = request_json(&list, token).ok()?;
    conversations["rows"]
        .as_array()?
        .iter()
        .find(|row| row["kind"] == "conversation" && row["payload"]["handle"] == handle)
        .and_then(|row| row["payload"]["project_path"].as_str())
        .map(str::to_string)
}

/// Flows from `flow list` named `name`, or ending in `/<name>`.
fn similar_flows(
    plan: &ApiRequestPlan,
    name: &str,
    project: Option<String>,
    token: &Tokens,
) -> Option<String> {
    let wanted = name.trim_matches('/');
    let list = ApiRequestPlan {
        method: HttpMethod::Get,
        path: format!(
            "/workspace/api/flows{}",
            query(&[("project_path", project)])
        ),
        body: None,
        ..plan.clone()
    };
    let flows = request_json(&list, token).ok()?;
    let suffix = format!("/{wanted}");
    let names = flows
        .as_array()?
        .iter()
        .filter_map(|flow| flow["name"].as_str())
        .filter(|flow| *flow == wanted || flow.ends_with(&suffix))
        .collect::<Vec<_>>();
    (!names.is_empty()).then(|| names.join(" or "))
}

/// Sends an answer once. A complete HTTP rejection is reported as usual; a
/// lost request, a redirect, or any response it cannot read in full is
/// reported as uncertain and never resent or followed, naming
/// `check_command` to see whether the question closed.
pub(crate) fn submit_answer_once(
    plan: &ApiRequestPlan,
    token: &Tokens,
    check_command: &str,
) -> CommandOutput {
    let unknown = |error: String| {
        let mut check_command = check_command.to_string();
        if let Some(env) = &plan.environment {
            if plan.path.starts_with("/attractor/") {
                let _ = write!(check_command, " --environment {env}");
            }
        }
        failure(
            format!(
                "The answer's outcome is unknown ({error}); it was not resent. Run {check_command} to see whether the question closed."
            ),
            EXIT_GENERAL_FAILURE,
            None,
            Some((&plan.base_url, plan.target_source)),
        )
    };
    let response = match send(plan, token, Some(REQUEST_TIMEOUT), false) {
        Ok(response) => response,
        Err(Failure::Transport(error) | Failure::Http(_, error)) => return unknown(error),
    };
    match read_payload(response) {
        Ok(payload) => success_json(&payload),
        Err(error @ Failure::Http(..)) => failure_output(plan, error, token),
        Err(Failure::Transport(error)) => unknown(error),
    }
}

fn error_message_from_payload(payload: &Value, fallback_text: &str) -> String {
    let Some(object) = payload.as_object() else {
        return fallback_error_text(fallback_text);
    };
    if let Some(message) = non_empty_json_string(object.get("error")) {
        return message;
    }
    if let Some(detail) = object.get("detail") {
        match detail {
            Value::Array(entries) => {
                return entries
                    .iter()
                    .map(format_validation_error)
                    .collect::<Vec<_>>()
                    .join("; ");
            }
            Value::String(_) => {
                if let Some(message) = non_empty_json_string(Some(detail)) {
                    return message;
                }
            }
            Value::Object(detail_object) => {
                if let Some(message) = non_empty_json_string(detail_object.get("error")) {
                    return message;
                }
            }
            _ => {}
        }
    }
    fallback_error_text(fallback_text)
}

fn non_empty_json_string(value: Option<&Value>) -> Option<String> {
    let trimmed = value?.as_str()?.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn fallback_error_text(fallback_text: &str) -> String {
    fallback_text.trim().to_string()
}

fn format_validation_error(value: &Value) -> String {
    let Some(object) = value.as_object() else {
        return value
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| value.to_string());
    };
    let message = object
        .get("msg")
        .and_then(Value::as_str)
        .unwrap_or("Invalid request.");
    let path = object
        .get("loc")
        .and_then(Value::as_array)
        .map(|parts| {
            parts
                .iter()
                .filter_map(|part| {
                    let value = part
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| part.to_string());
                    (value != "body").then_some(value)
                })
                .collect::<Vec<_>>()
                .join(".")
        })
        .filter(|path| !path.is_empty());
    match path {
        Some(path) => format!("{path}: {message}"),
        None => message.to_string(),
    }
}
