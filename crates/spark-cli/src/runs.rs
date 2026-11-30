//! `run events` streaming, answering a run's only open question, and event
//! and result text.

use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Write};

use serde_json::Value;

use crate::client::{
    check_status, failure_output, request_json, send, submit_answer_once, Failure, Tokens,
    REQUEST_TIMEOUT,
};
use crate::output::{failure, json_error, CommandOutput};
use crate::plan::encode;
use crate::{ApiRequestPlan, HttpMethod, EXIT_GENERAL_FAILURE};

/// Prints each event as it arrives. Without `until_done`, stops at the
/// client's request timeout. With it, stops at the run's last journal entry
/// once the run has ended, so replayed ends of a retried run do not stop it;
/// a stream lost or lagging before then is an error.
pub(crate) fn stream_events(
    plan: &ApiRequestPlan,
    run_id: &str,
    after: Option<u64>,
    text: bool,
    until_done: bool,
    token: &Tokens,
    out: &mut dyn Write,
) -> CommandOutput {
    let done = CommandOutput::stdout(0, String::new());
    let mut last = None;
    if until_done {
        last = match last_sequence_if_ended(plan, run_id, token) {
            Ok(last) => last,
            Err(error) => return failure_output(plan, error, token),
        };
        if last.is_some_and(|last| after.unwrap_or(0) >= last) {
            return done;
        }
    }
    let timeout = (!until_done).then_some(REQUEST_TIMEOUT);
    let response = match send(plan, token, timeout, true).and_then(check_status) {
        Ok(response) => response,
        Err(error) => return failure_output(plan, error, token),
    };
    let mut cursor = after;
    let mut data = Vec::new();
    let lines = BufReader::new(response).lines().map_while(Result::ok);
    for line in lines.chain([String::new()]) {
        if let Some(value) = line.strip_prefix("data:") {
            data.push(value.trim_start().to_string());
            continue;
        }
        if !line.is_empty() || data.is_empty() {
            continue;
        }
        let raw = data.join("\n");
        data.clear();
        let Ok(envelope @ Value::Object(_)) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let line = if text {
            run_event_text(&envelope)
        } else {
            format!("{envelope}\n")
        };
        if out
            .write_all(line.as_bytes())
            .and_then(|()| out.flush())
            .is_err()
        {
            return done;
        }
        if envelope["cursor"]["kind"] == "run_sequence" {
            cursor = envelope["cursor"]["value"].as_u64().or(cursor);
        }
        if !until_done {
            continue;
        }
        // Dropped frames may include the run's end: hand back the cursor so
        // a rerun replays the rest from the journal.
        if envelope["type"] == "resync_required" {
            break;
        }
        if last.is_none() && is_run_end(&envelope) {
            last = match last_sequence_if_ended(plan, run_id, token) {
                Ok(last) => last,
                Err(error) => return failure_output(plan, error, token),
            };
        }
        if last.is_some_and(|last| cursor.unwrap_or(0) >= last) {
            return done;
        }
    }
    if !until_done {
        return done;
    }
    failure(
        format!(
            "The event stream for run {run_id} dropped events or ended before the run did; continue with spark run events {run_id} --after {} --until-done.",
            cursor.unwrap_or(0)
        ),
        EXIT_GENERAL_FAILURE,
        None,
        Some((&plan.base_url, plan.target_source)),
    )
}

/// An event that may end a root run: completion, failure, or the
/// `canceled` status, which is all a run canceled before it started writes.
// ponytail: a live run's cancel appends `PipelineFailed` right after its
// `canceled` status; a check that beats that append stops before it.
fn is_run_end(envelope: &Value) -> bool {
    let entry = &envelope["payload"];
    let ends = match entry["raw_type"].as_str() {
        Some("PipelineCompleted" | "PipelineFailed") => true,
        Some("runtime") => entry["payload"]["status"] == "canceled",
        _ => false,
    };
    envelope["type"] == "run.journal_entry" && ends && entry["source_scope"] != "child"
}

/// The sequence of the run's last journal entry, once the run has ended.
/// A retry reopens the run, so only its ended record says the journal is
/// complete.
fn last_sequence_if_ended(
    plan: &ApiRequestPlan,
    run_id: &str,
    token: &Tokens,
) -> Result<Option<u64>, Failure> {
    let read = |path: String| ApiRequestPlan {
        method: HttpMethod::Get,
        path,
        body: None,
        ..plan.clone()
    };
    let run_path = format!("/attractor/pipelines/{}", encode(run_id));
    if request_json(&read(run_path.clone()), token)?["ended_at"].is_null() {
        return Ok(None);
    }
    let journal = request_json(&read(format!("{run_path}/journal?limit=1")), token)?;
    Ok(Some(journal["newest_sequence"].as_u64().unwrap_or(0)))
}

/// Fetches a run's open questions, and when exactly one is open, submits the
/// answer once to that question's owning run ID and question ID.
pub(crate) fn answer_open_run_question(
    plan: &ApiRequestPlan,
    run_id: &str,
    token: &Tokens,
) -> CommandOutput {
    let read = ApiRequestPlan {
        method: HttpMethod::Get,
        body: None,
        ..plan.clone()
    };
    let payload = match request_json(&read, token) {
        Ok(payload) => payload,
        Err(error) => return failure_output(&read, error, token),
    };
    let Some(questions) = payload["questions"].as_array() else {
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
    let open = questions
        .iter()
        .filter_map(|question| {
            let question_id = question["question_id"]
                .as_str()
                .map(str::trim)
                .filter(|id| !id.is_empty())?;
            let owner = question["run_id"]
                .as_str()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .unwrap_or(run_id);
            Some((owner, question_id))
        })
        .collect::<Vec<_>>();
    let [(owner, question_id)] = open.as_slice() else {
        if open.is_empty() {
            return json_error(
                format!("Run {run_id} has no open questions."),
                EXIT_GENERAL_FAILURE,
            );
        }
        let listed = open
            .iter()
            .map(|(owner, question_id)| {
                if *owner == run_id {
                    (*question_id).to_string()
                } else {
                    format!("{question_id} (run {owner})")
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        return json_error(
            format!(
                "Run {run_id} has {} open questions ({listed}); pass --question with one of them, from spark run questions {run_id}.",
                open.len()
            ),
            EXIT_GENERAL_FAILURE,
        );
    };
    let post = ApiRequestPlan {
        method: HttpMethod::Post,
        path: format!(
            "/attractor/pipelines/{}/questions/{}/answer",
            encode(owner),
            encode(question_id)
        ),
        ..plan.clone()
    };
    submit_answer_once(&post, token, &format!("spark run questions {run_id}"))
}

fn run_event_text(envelope: &Value) -> String {
    let event = envelope
        .get("payload")
        .filter(|value| value.is_object())
        .unwrap_or(envelope);
    let sequence = event.get("sequence").and_then(Value::as_i64);
    let event_type = event
        .get("type")
        .or_else(|| envelope.get("type"))
        .and_then(Value::as_str)
        .unwrap_or("event");
    let message = event
        .get("summary")
        .or_else(|| event.get("message"))
        .or_else(|| event.get("msg"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut text = String::new();
    if let Some(sequence) = sequence {
        write!(&mut text, "{sequence} ").expect("writing to String cannot fail");
    }
    text.push_str(event_type);
    if !message.is_empty() {
        write!(&mut text, ": {message}").expect("writing to String cannot fail");
    }
    text.push('\n');
    text
}

/// A run's status line, any error, then its result body.
pub(crate) fn run_result_text(result: &Value) -> String {
    let field = |key: &str| {
        result[key]
            .as_str()
            .map(str::trim)
            .filter(|value| !value.is_empty())
    };
    let mut text = format!(
        "Run {}: {}",
        field("run_id").unwrap_or("?"),
        field("status").unwrap_or("unknown")
    );
    if let Some(state) = field("state") {
        let _ = write!(text, " (result {state})");
    }
    text.push('\n');
    for (key, label) in [("error", "error"), ("summary_error", "summary error")] {
        if let Some(error) = field(key) {
            let _ = writeln!(text, "[{label}: {error}]");
        }
    }
    if let Some(body) = field("body_markdown") {
        let _ = writeln!(text, "\n{body}");
    }
    text
}
