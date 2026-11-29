//! `delegation wait` polling, and answering a delegation's only open question.

use std::time::Duration;

use crate::client::{failure_output, request_json, submit_answer_once, Tokens};
use crate::output::{json_error, success_json, CommandOutput};
use crate::plan::encode;
use crate::{ApiRequestPlan, HttpMethod, EXIT_GENERAL_FAILURE};

/// What one server poll of `spark delegation wait` asks for: under the
/// client's own request timeout.
const DELEGATION_SERVER_WAIT: Duration = Duration::from_secs(25);

/// Polls until the delegation seals or `timeout` passes (default: no limit).
/// Prints the record, whose `timed_out` and `result` a flow maps. Stopping
/// it changes nothing on either environment.
pub(crate) fn wait_for_delegation(
    plan: &ApiRequestPlan,
    timeout: Option<Duration>,
    token: &Tokens,
) -> CommandOutput {
    let started = std::time::Instant::now();
    loop {
        let remaining = timeout.map(|timeout| timeout.saturating_sub(started.elapsed()));
        let wait = remaining.map_or(DELEGATION_SERVER_WAIT, |remaining| {
            remaining.min(DELEGATION_SERVER_WAIT)
        });
        let poll = ApiRequestPlan {
            path: format!("{}/wait?timeout_ms={}", plan.path, wait.as_millis()),
            ..plan.clone()
        };
        let record = match request_json(&poll, token) {
            Ok(record) => record,
            Err(error) => return failure_output(&poll, error, token),
        };
        let expired = timeout.is_some_and(|timeout| started.elapsed() >= timeout);
        if record["timed_out"] != true || expired {
            return success_json(&record);
        }
    }
}

/// Reads the delegation at `path`, then answers its only open question once.
pub(crate) fn answer_open_delegation_question(
    plan: &ApiRequestPlan,
    token: &Tokens,
) -> CommandOutput {
    let mut plan = plan.clone();
    let read = ApiRequestPlan {
        method: HttpMethod::Get,
        body: None,
        ..plan.clone()
    };
    let record = match request_json(&read, token) {
        Ok(record) => record,
        Err(error) => return failure_output(&read, error, token),
    };
    // The record keeps the target's latest view in `last_state`.
    let open = record["last_state"]["questions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|question| question["question_id"].as_str())
        .collect::<Vec<_>>();
    let [question] = open.as_slice() else {
        return json_error(
            format!(
                "The delegation has {} open questions ({}); pass --question with one of them, from spark delegation get.",
                open.len(),
                open.join(", ")
            ),
            EXIT_GENERAL_FAILURE,
        );
    };
    plan.path = format!("{}/questions/{}/answer", plan.path, encode(question));
    submit_answer_once(&plan, token, "spark delegation get")
}
