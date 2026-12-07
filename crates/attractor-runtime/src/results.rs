use std::path::{Path, PathBuf};

use attractor_core::{CheckpointState, FlowDefinition, NodeConfig, NodeKind, RunResult};
use spark_storage::{read_json_optional, write_json_atomic, write_text_atomic, JsonWriteOptions};

use crate::error::{Result, RuntimeStorageError};
use crate::paths::RunRootPaths;

pub const DEFAULT_RESULT_SUMMARY_PROMPT: &str = "You are writing the final result of a Spark flow run from its recorded state and recorded artifacts in the current working directory. Inspect the run with `spark run get`, `spark run checkpoint`, `spark run journal`, and `spark run transcript` (each defaults to `$SPARK_RUN_ID`), and read on-disk per-node records under `logs/` (`prompt.md`, `response.md`, `status.json`, `tool_output.txt`) and `artifacts/` as needed. Report concisely, in markdown: what the flow accomplished; what was actually built or changed (branches, commits, validation outcomes); deviations from the requested task; blockers or issues encountered, especially when the run failed; and anything else the user should know. Be faithful to the recorded evidence and do not speculate beyond it. Do not modify any files. Respond with only the markdown report.";

/// The prompt and outcome of one summarizer-agent attempt.
pub type ResultSummaryAttempt = (String, std::result::Result<String, String>);

/// Whether an exit node with `result_summary` summarizes this run.
/// Root runs default to `true`; child runs default to `false`.
pub fn exit_result_summary_enabled(result_summary: Option<bool>, is_child_run: bool) -> bool {
    result_summary.unwrap_or(!is_child_run)
}

/// Whether any exit in `flow` has result summarization enabled for this run.
pub fn flow_has_result_summary(flow: &FlowDefinition, is_child_run: bool) -> bool {
    flow.nodes
        .values()
        .any(|node| exit_summary_prompt(node, is_child_run).is_some())
}

/// Resolves whether this terminal run wants a summarized result and with
/// which prompt. Completed runs honor the exit node they reached; failed
/// runs, which never reach an exit, honor the first non-disabled exit by node
/// ID. Root runs default `None` to enabled; child runs default `None` to
/// disabled.
pub fn result_summary_request(
    flow: &FlowDefinition,
    checkpoint: &CheckpointState,
    status: &str,
    is_child_run: bool,
) -> Option<String> {
    let reached = flow
        .nodes
        .get(&checkpoint.current_node)
        .and_then(|node| exit_summary_prompt(node, is_child_run));
    if let Some(prompt) = reached {
        return Some(prompt);
    }
    if status == "failed" {
        return flow
            .nodes
            .values()
            .find_map(|node| exit_summary_prompt(node, is_child_run));
    }
    None
}

fn exit_summary_prompt(node: &attractor_core::FlowNode, is_child_run: bool) -> Option<String> {
    match node.config.as_ref() {
        Some(NodeConfig::Exit {
            result_summary,
            result_summary_prompt,
            ..
        }) if exit_result_summary_enabled(*result_summary, is_child_run) => Some(
            result_summary_prompt
                .as_deref()
                .map(str::trim)
                .filter(|prompt| !prompt.is_empty())
                .unwrap_or(DEFAULT_RESULT_SUMMARY_PROMPT)
                .to_string(),
        ),
        _ => None,
    }
}

/// Builds the result for a failed run. Without a summary attempt this is the
/// bare failure record; a successful summary upgrades it to a readable
/// report while preserving the failure reason.
pub fn failed_run_result(
    run_id: &str,
    failure_reason: &str,
    summary: Option<ResultSummaryAttempt>,
) -> RunResult {
    let mut result = RunResult {
        run_id: run_id.to_string(),
        status: "failed".to_string(),
        state: "error".to_string(),
        error: Some(failure_reason.to_string()),
        ..RunResult::default()
    };
    match summary {
        Some((prompt, Ok(body))) => {
            result.state = "ready".to_string();
            result.display_mode = Some("summary".to_string());
            result.body_markdown = body;
            result.summary_enabled = true;
            result.summary_prompt = Some(prompt);
        }
        Some((prompt, Err(summary_error))) => {
            result.summary_enabled = true;
            result.summary_prompt = Some(prompt);
            result.summary_error = Some(summary_error);
        }
        None => {}
    }
    result
}

pub fn canceled_run_result(run_id: &str, last_error: &str) -> RunResult {
    RunResult {
        run_id: run_id.to_string(),
        status: "canceled".to_string(),
        state: "error".to_string(),
        error: Some(last_error.to_string()),
        ..RunResult::default()
    }
}

pub fn read_materialized_run_result(paths: &RunRootPaths) -> Result<Option<RunResult>> {
    let Some(mut result) = read_json_optional::<RunResult>(paths.result_json())? else {
        return Ok(None);
    };
    result.body_markdown = std::fs::read_to_string(paths.result_markdown()).map_err(|source| {
        RuntimeStorageError::io("read result markdown", paths.result_markdown(), source)
    })?;
    Ok(Some(result))
}

/// Writes the prose to `result.md`, then the metadata, without the prose, to
/// `result.json`. A reader that finds the JSON therefore finds the Markdown.
pub fn write_run_result(paths: &RunRootPaths, result: &RunResult) -> Result<()> {
    write_text_atomic(paths.result_markdown(), &result.body_markdown)?;
    let mut metadata = serde_json::to_value(result)
        .map_err(|source| RuntimeStorageError::json(paths.result_json(), source))?;
    if let Some(fields) = metadata.as_object_mut() {
        fields.remove("body_markdown");
    }
    write_json_atomic(paths.result_json(), &metadata, JsonWriteOptions::default())?;
    Ok(())
}

/// Builds the terminal result for a finished run; callers persist it through
/// `RunStore::write_result`, which notifies run-event observers.
pub fn build_run_result(
    paths: &RunRootPaths,
    run_id: &str,
    status: &str,
    flow: &FlowDefinition,
    checkpoint: &CheckpointState,
    summary: Option<ResultSummaryAttempt>,
) -> Result<RunResult> {
    if let Some((prompt, Ok(body))) = summary {
        let result = RunResult {
            run_id: run_id.to_string(),
            status: status.to_string(),
            state: "ready".to_string(),
            display_mode: Some("summary".to_string()),
            body_markdown: body,
            summary_enabled: true,
            summary_prompt: Some(prompt),
            ..RunResult::default()
        };
        return Ok(result);
    }
    let summary_failure = match summary {
        Some((prompt, Err(summary_error))) => Some((prompt, summary_error)),
        _ => None,
    };
    let result = match resolve_run_result(paths, run_id, status, flow, checkpoint) {
        Ok(mut result) => {
            if let Some((prompt, summary_error)) = summary_failure {
                result.summary_enabled = true;
                result.summary_prompt = Some(prompt);
                result.summary_error = Some(summary_error);
            }
            result
        }
        Err(error) => RunResult {
            run_id: run_id.to_string(),
            status: status.to_string(),
            state: "error".to_string(),
            error: Some(error.to_string()),
            ..RunResult::default()
        },
    };
    Ok(result)
}

fn resolve_run_result(
    paths: &RunRootPaths,
    run_id: &str,
    status: &str,
    flow: &FlowDefinition,
    checkpoint: &CheckpointState,
) -> Result<RunResult> {
    let Some(source_node_id) = select_source_node_id(flow, checkpoint) else {
        return Ok(RunResult::unavailable(run_id, status));
    };
    let Some(source_artifact_path) = source_artifact_path(paths, &source_node_id) else {
        return Ok(RunResult::unavailable(run_id, status));
    };

    let source_text =
        std::fs::read_to_string(paths.root.join(&source_artifact_path)).map_err(|source| {
            RuntimeStorageError::io(
                "read result source artifact",
                paths.root.join(&source_artifact_path),
                source,
            )
        })?;

    Ok(RunResult {
        run_id: run_id.to_string(),
        status: status.to_string(),
        state: "ready".to_string(),
        source_node_id: Some(source_node_id),
        source_artifact_path: Some(source_artifact_path.to_string_lossy().replace('\\', "/")),
        display_mode: Some("raw".to_string()),
        body_markdown: source_text,
        ..RunResult::default()
    })
}

fn select_source_node_id(flow: &FlowDefinition, checkpoint: &CheckpointState) -> Option<String> {
    const RESULT_NODE: &str = "spark.result_node";
    // An authored array or object selects explicitly, but names no node.
    if crate::flow_runtime::flow_attr(flow, RESULT_NODE)
        .is_some_and(|value| value.is_array() || value.is_object())
    {
        return None;
    }
    if let Some(explicit) = crate::flow_runtime::flow_attr_text(flow, RESULT_NODE) {
        return source_node_is_valid(flow, checkpoint, &explicit).then_some(explicit);
    }

    let exit_predecessors = flow
        .edges()
        .into_iter()
        .filter(|edge| {
            flow.nodes
                .get(&edge.to)
                .is_some_and(|node| node.kind == NodeKind::Exit)
                && (checkpoint.current_node.is_empty()
                    || edge.to == checkpoint.current_node
                    || !flow.nodes.contains_key(&checkpoint.current_node))
        })
        .map(|edge| edge.from)
        .collect::<Vec<_>>();

    for node_id in checkpoint.completed_nodes.iter().rev() {
        if !exit_predecessors.contains(node_id) {
            continue;
        }
        if source_node_is_valid(flow, checkpoint, node_id) {
            return Some(node_id.clone());
        }
    }
    checkpoint
        .completed_nodes
        .iter()
        .rev()
        .find(|node_id| source_node_is_valid(flow, checkpoint, node_id))
        .cloned()
}

fn source_node_is_valid(
    flow: &FlowDefinition,
    checkpoint: &CheckpointState,
    node_id: &str,
) -> bool {
    let Some(node) = flow.nodes.get(node_id) else {
        return false;
    };
    if matches!(node.kind, NodeKind::Start | NodeKind::Exit) {
        return false;
    }
    let outcomes = checkpoint.context.get("_attractor.node_outcomes");
    if let Some(outcomes) = outcomes.and_then(|value| value.as_object()) {
        return outcomes
            .get(node_id)
            .and_then(|value| value.get("status"))
            .and_then(|value| value.as_str())
            == Some("completed");
    }
    checkpoint
        .completed_nodes
        .iter()
        .any(|item| item == node_id)
}

fn source_artifact_path(paths: &RunRootPaths, node_id: &str) -> Option<PathBuf> {
    let executions = Path::new("logs").join(node_id).join("executions");
    let latest_execution = std::fs::read_dir(paths.root.join(&executions))
        .ok()
        .into_iter()
        .flatten()
        .filter_map(std::result::Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            let (stage, attempt) = name.split_once('-')?;
            Some((
                (stage.parse::<u64>().ok()?, attempt.parse::<u64>().ok()?),
                name,
            ))
        })
        .max_by_key(|(identity, _)| *identity)
        .map(|(_, name)| executions.join(name).join("response.md"));
    latest_execution.filter(|candidate| {
        let path = paths.root.join(candidate);
        path.exists() && path.is_file()
    })
}
