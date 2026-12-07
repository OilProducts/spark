use attractor_core::{JournalEntry, RunRecord};
use serde::{Deserialize, Serialize};
use spark_common::iso_now;

const FAILURE_REASON_MAX_CHARS: usize = 200;

/// One milestone in the global, project-agnostic workflow event log.
///
/// The log deliberately has a high noise floor: only lifecycle boundaries a
/// human would act on or recount are recorded — never per-node progress.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowLogEntry {
    /// Deterministic identity: `{run_id}:{kind}` (gates append the question id),
    /// so readers can deduplicate replays and crash-window double-appends.
    pub id: String,
    pub seq: u64,
    pub timestamp: String,
    pub kind: String,
    pub message: String,
    pub project_path: String,
    pub run_id: String,
    pub flow_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
}

fn one_line(value: &str) -> String {
    let line = value.lines().next().unwrap_or("").trim();
    if line.chars().count() > FAILURE_REASON_MAX_CHARS {
        let truncated: String = line.chars().take(FAILURE_REASON_MAX_CHARS).collect();
        format!("{truncated}…")
    } else {
        line.to_string()
    }
}

fn terminal_milestone_kind(status: &str) -> Option<&'static str> {
    match status {
        "completed" => Some("run_completed"),
        "failed" | "validation_error" => Some("run_failed"),
        "canceled" | "cancelled" | "aborted" => Some("run_canceled"),
        _ => None,
    }
}

fn entry_flow_name(record: &RunRecord) -> String {
    if record.flow_name.is_empty() {
        record.run_id.clone()
    } else {
        record.flow_name.clone()
    }
}

fn entry_project_path(record: &RunRecord) -> String {
    if record.project_path.is_empty() {
        record.working_directory.clone()
    } else {
        record.project_path.clone()
    }
}

pub(crate) fn started_milestone(record: &RunRecord) -> WorkflowLogEntry {
    let flow_name = entry_flow_name(record);
    let (kind, message) = if let Some(source_run) = record
        .continued_from_run_id
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        let prefix: String = source_run.chars().take(8).collect();
        (
            "run_continued",
            format!("Continued {flow_name} from {prefix}"),
        )
    } else {
        ("run_started", format!("Started {flow_name}"))
    };
    WorkflowLogEntry {
        id: format!("{}:{kind}", record.run_id),
        seq: 0,
        timestamp: iso_now(),
        kind: kind.to_string(),
        message,
        project_path: entry_project_path(record),
        run_id: record.run_id.clone(),
        flow_name,
        node_id: None,
    }
}

pub(crate) fn terminal_milestone(record: &RunRecord, status: &str) -> Option<WorkflowLogEntry> {
    let kind = terminal_milestone_kind(status)?;
    let flow_name = entry_flow_name(record);
    let message = match kind {
        // A completed run reached a declared exit; a failure exit
        // is not a success.
        "run_completed" if record.outcome.as_deref() == Some("failure") => {
            let result = record.outcome_reason_code.as_deref().unwrap_or("failure");
            match record
                .outcome_reason_message
                .as_deref()
                .filter(|value| !value.trim().is_empty())
            {
                Some(reason) => {
                    format!("{flow_name} ended {result} (failure): {}", one_line(reason))
                }
                None => format!("{flow_name} ended {result} (failure)"),
            }
        }
        "run_completed" => format!("Completed {flow_name}"),
        "run_canceled" => format!("Canceled {flow_name}"),
        _ => {
            let reason = record
                .outcome_reason_message
                .as_deref()
                .filter(|value| !value.trim().is_empty())
                .map(one_line)
                .or_else(|| {
                    (!record.last_error.trim().is_empty()).then(|| one_line(&record.last_error))
                });
            match reason {
                Some(reason) => format!("{flow_name} failed: {reason}"),
                None => format!("{flow_name} failed"),
            }
        }
    };
    Some(WorkflowLogEntry {
        id: format!("{}:{kind}", record.run_id),
        seq: 0,
        timestamp: iso_now(),
        kind: kind.to_string(),
        message,
        project_path: entry_project_path(record),
        run_id: record.run_id.clone(),
        flow_name,
        node_id: None,
    })
}

pub(crate) fn waiting_milestone(
    record: &RunRecord,
    entry: &JournalEntry,
) -> Option<WorkflowLogEntry> {
    if entry.source_scope == "child" {
        return None;
    }
    let question_id = entry
        .question_id
        .as_deref()
        .filter(|value| !value.is_empty())?;
    let flow_name = entry_flow_name(record);
    let node_id = entry
        .node_id
        .as_deref()
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let location = node_id
        .as_deref()
        .map(|node| format!(" at {node}"))
        .unwrap_or_default();
    Some(WorkflowLogEntry {
        id: format!("{}:waiting:{question_id}", record.run_id),
        seq: 0,
        timestamp: iso_now(),
        kind: "run_waiting_on_input".to_string(),
        message: format!("{flow_name} is waiting for input{location}"),
        project_path: entry_project_path(record),
        run_id: record.run_id.clone(),
        flow_name,
        node_id,
    })
}
