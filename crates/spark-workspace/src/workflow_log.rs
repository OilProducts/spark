pub use attractor_runtime::WorkflowLogEntry;
use serde_json::json;
use spark_common::settings::SparkSettings;
use spark_storage::StateDatabase;

use crate::live::{LiveCursor, LiveEnvelope, LiveResource};
use crate::{WorkspaceError, WorkspaceResult};

pub const WORKFLOW_LOG_TAIL_LIMIT: usize = 100;

/// Reads the newest `limit` entries, oldest first.
pub fn read_workflow_log_tail(
    settings: &SparkSettings,
    limit: usize,
) -> WorkspaceResult<Vec<WorkflowLogEntry>> {
    let database = StateDatabase::open_shared(&settings.data_dir)?;
    read_workflow_log_tail_with_cursor(&database, limit).map(|(_, entries)| entries)
}

/// Reads the newest `limit` entries (oldest first) and the highest `seq`
/// (`-1` when empty) in one snapshot from `database`.
pub fn read_workflow_log_tail_with_cursor(
    database: &StateDatabase,
    limit: usize,
) -> WorkspaceResult<(i64, Vec<WorkflowLogEntry>)> {
    let (last_seq, rows) = database.workflow_milestones_tail(limit)?;
    let entries = rows
        .into_iter()
        .map(|entry| {
            serde_json::from_value(entry)
                .map_err(|error| WorkspaceError::Internal(error.to_string()))
        })
        .collect::<WorkspaceResult<Vec<_>>>()?;
    Ok((last_seq, entries))
}

/// Reads entries with `seq > after_seq` in ascending order, returning
/// `(last_seq, entries)` where `last_seq` stays `after_seq` when empty.
pub fn read_workflow_log_after(
    database: &StateDatabase,
    after_seq: i64,
) -> WorkspaceResult<(i64, Vec<WorkflowLogEntry>)> {
    let (last_seq, rows) = database.workflow_milestones_after(after_seq)?;
    let entries = rows
        .into_iter()
        .map(|entry| {
            serde_json::from_value(entry)
                .map_err(|error| WorkspaceError::Internal(error.to_string()))
        })
        .collect::<WorkspaceResult<Vec<_>>>()?;
    Ok((last_seq, entries))
}

pub fn workflow_log_envelope(entry: &WorkflowLogEntry) -> LiveEnvelope {
    LiveEnvelope {
        event_type: "workflow_log.entry".to_string(),
        project_path: Some(entry.project_path.clone()),
        resource: LiveResource {
            kind: "workflow_log".to_string(),
            id: Some(entry.id.clone()),
        },
        cursor: Some(LiveCursor {
            kind: "workflow_log_seq".to_string(),
            value: entry.seq as i64,
        }),
        payload: serde_json::to_value(entry).unwrap_or_else(|_| json!({})),
        reason: None,
    }
}
