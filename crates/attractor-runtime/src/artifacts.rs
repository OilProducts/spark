use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use attractor_core::ArtifactInfo;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use spark_storage::{append_line, write_json_atomic, write_text_atomic, JsonWriteOptions};

use crate::error::{Result, RuntimeStorageError};
use crate::paths::{validate_relative_path, RunRootPaths};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct NodeArtifacts {
    pub prompt: Option<String>,
    pub response: Option<String>,
    pub status: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolHookFailureRecord {
    pub command: String,
    pub exit_code: i32,
    pub hook_phase: String,
    pub stderr: String,
    pub stdout: String,
}

pub fn ensure_run_layout(paths: &RunRootPaths) -> Result<()> {
    for dir in [paths.logs_dir(), paths.artifacts_dir(), paths.result_dir()] {
        fs::create_dir_all(&dir)
            .map_err(|source| RuntimeStorageError::io("create directory", dir, source))?;
    }
    Ok(())
}

pub fn write_node_artifacts(
    paths: &RunRootPaths,
    node_id: &str,
    stage_index: u64,
    attempt: u64,
    artifacts: &NodeArtifacts,
) -> Result<PathBuf> {
    let node_path = validate_relative_path(node_id)?;
    let root = paths
        .logs_dir()
        .join(node_path)
        .join("executions")
        .join(format!("{stage_index}-{attempt}"));
    fs::create_dir_all(&root).map_err(|source| {
        RuntimeStorageError::io("create node artifact directory", &root, source)
    })?;
    if let Some(prompt) = artifacts.prompt.as_deref() {
        write_text_atomic(root.join("prompt.md"), prompt)?;
    }
    if let Some(response) = artifacts.response.as_deref() {
        write_text_atomic(root.join("response.md"), response)?;
    }
    if let Some(status) = artifacts.status.as_ref() {
        write_json_atomic(
            root.join("status.json"),
            status,
            JsonWriteOptions::default(),
        )?;
    }
    Ok(root)
}

pub fn write_tool_output_log(paths: &RunRootPaths, node_id: &str, output: &str) -> Result<PathBuf> {
    let node_path = validate_relative_path(node_id)?;
    let stage_dir = paths.logs_dir().join(node_path);
    fs::create_dir_all(&stage_dir).map_err(|source| {
        RuntimeStorageError::io("create tool log directory", &stage_dir, source)
    })?;
    let output_path = stage_dir.join("tool_output.txt");
    write_text_atomic(&output_path, output)?;
    Ok(output_path)
}

pub fn append_tool_hook_failure(
    paths: &RunRootPaths,
    node_id: &str,
    record: &ToolHookFailureRecord,
) -> Result<PathBuf> {
    let node_path = validate_relative_path(node_id)?;
    let stage_dir = paths.logs_dir().join(node_path);
    fs::create_dir_all(&stage_dir).map_err(|source| {
        RuntimeStorageError::io("create tool hook log directory", &stage_dir, source)
    })?;
    let output_path = stage_dir.join("tool_hook_failures.jsonl");
    let line = serde_json::to_string(record)
        .map_err(|source| RuntimeStorageError::json(&output_path, source))?;
    append_line(&output_path, format!("{line}\n"))?;
    Ok(output_path)
}

pub fn write_tool_text_artifact(
    paths: &RunRootPaths,
    node_id: &str,
    relative_path: &str,
    text: &str,
) -> Result<PathBuf> {
    let node_path = validate_relative_path(node_id)?;
    let artifact_path = validate_relative_path(relative_path)?;
    let destination = paths.artifacts_dir().join(node_path).join(artifact_path);
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent).map_err(|source| {
            RuntimeStorageError::io("create tool artifact directory", parent, source)
        })?;
    }
    write_text_atomic(&destination, text)?;
    Ok(destination)
}

pub fn copy_tool_artifact_matches(
    paths: &RunRootPaths,
    node_id: &str,
    cwd: &Path,
    patterns: &[String],
) -> Result<Vec<PathBuf>> {
    let node_path = validate_relative_path(node_id)?;
    let mut copied = Vec::new();
    for pattern in patterns {
        let safe_pattern = validate_relative_path(pattern)?;
        let glob_pattern = cwd.join(&safe_pattern).to_string_lossy().to_string();
        let matches = glob::glob(&glob_pattern).map_err(|source| {
            RuntimeStorageError::InvalidRuntimeGraph {
                reason: format!("invalid artifact glob '{pattern}': {source}"),
            }
        })?;
        for entry in matches {
            let source = entry.map_err(|source| RuntimeStorageError::InvalidRuntimeGraph {
                reason: format!("artifact glob failed for '{pattern}': {source}"),
            })?;
            if !source.is_file() {
                continue;
            }
            let relative =
                source
                    .strip_prefix(cwd)
                    .map_err(|_| RuntimeStorageError::UnsafeArtifactPath {
                        path: source.to_string_lossy().to_string(),
                        reason: "captured path must stay within the tool workdir".to_string(),
                    })?;
            let relative = validate_relative_path(&relative.to_string_lossy())?;
            let destination = paths
                .artifacts_dir()
                .join(&node_path)
                .join("captured")
                .join(relative);
            if let Some(parent) = destination.parent() {
                fs::create_dir_all(parent).map_err(|source| {
                    RuntimeStorageError::io("create captured artifact directory", parent, source)
                })?;
            }
            fs::copy(&source, &destination).map_err(|source_error| {
                RuntimeStorageError::io("copy tool artifact", &source, source_error)
            })?;
            copied.push(destination);
        }
    }
    Ok(copied)
}

pub fn list_artifacts(paths: &RunRootPaths) -> Result<Vec<ArtifactInfo>> {
    paths.ensure_exists()?;
    let canonical_run_root = fs::canonicalize(&paths.root)
        .map_err(|source| RuntimeStorageError::io("canonicalize run root", &paths.root, source))?;
    let mut files = BTreeMap::<String, PathBuf>::new();
    for path in [
        paths.manifest_json(),
        paths.checkpoint_json(),
        paths.result_json(),
        paths.result_markdown(),
    ] {
        add_file(&mut files, &paths.root, &canonical_run_root, path)?;
    }
    add_files_recursive(
        &mut files,
        &paths.root,
        &canonical_run_root,
        &paths.logs_dir(),
    )?;

    add_files_recursive(
        &mut files,
        &paths.root,
        &canonical_run_root,
        &paths.artifacts_dir(),
    )?;

    let mut entries = Vec::new();
    for (relative_path, absolute_path) in &files {
        if is_internal_file(relative_path) {
            continue;
        }
        let metadata = fs::metadata(&absolute_path)
            .map_err(|source| RuntimeStorageError::io("stat artifact", absolute_path, source))?;
        let media_type = artifact_media_type(absolute_path);
        entries.push(ArtifactInfo {
            context_capture_kind: initial_context_capture_kind(&files, relative_path)?,
            path: relative_path.clone(),
            size_bytes: metadata.len(),
            viewable: artifact_is_viewable(media_type),
            media_type: media_type.to_string(),
        });
    }
    Ok(entries)
}

/// The capture kind of `logs/<node_id>/executions/<id>/initial-context.txt`, read from
/// that execution's own activity, which records the capture. The activity file comes
/// from the listed `files`, so it passed the same run-root containment and regular-file
/// checks. Only lines naming a capture kind are parsed, up to the first one: agents
/// record it as their turn starts.
fn initial_context_capture_kind(
    files: &BTreeMap<String, PathBuf>,
    relative_path: &str,
) -> Result<Option<String>> {
    let Some(execution) = relative_path
        .strip_suffix("/initial-context.txt")
        .filter(|_| is_initial_context(relative_path))
    else {
        return Ok(None);
    };
    let activity_key = format!("{execution}/{}", spark_storage::ACTIVITY_EVENTS_FILE_NAME);
    let Some(activity) = files.get(&activity_key) else {
        return Ok(None);
    };
    let file = fs::File::open(activity)
        .map_err(|source| RuntimeStorageError::io("read execution activity", activity, source))?;
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = reader.read_until(b'\n', &mut line).map_err(|source| {
            RuntimeStorageError::io("read execution activity", activity, source)
        })?;
        if read == 0 {
            break;
        }
        // An interrupted append (including mid-UTF-8) labels nothing.
        let Ok(line) = std::str::from_utf8(&line) else {
            continue;
        };
        if !line.contains("context_capture_kind") {
            continue;
        }
        let Ok(stored) = serde_json::from_str::<spark_storage::ActivityEvent>(line) else {
            continue;
        };
        let kind = stored
            .event
            .get("payload")
            .and_then(|payload| payload.get("context_capture_kind"))
            .and_then(Value::as_str);
        if let Some(kind @ ("assembled_messages" | "codex_turn_input" | "claude_code_turn_input")) =
            kind
        {
            return Ok(Some(kind.to_string()));
        }
    }
    Ok(None)
}

/// Matches `logs/<node_id>/executions/<id>/initial-context.txt`.
fn is_initial_context(path: &str) -> bool {
    path.strip_prefix("logs/")
        .and_then(|path| path.strip_suffix("/initial-context.txt"))
        .and_then(|execution| execution.rsplit_once("/executions/"))
        .is_some_and(|(_, execution_id)| !execution_id.contains('/'))
}

fn add_files_recursive(
    files: &mut BTreeMap<String, PathBuf>,
    run_root: &Path,
    canonical_run_root: &Path,
    root: &Path,
) -> Result<()> {
    if !root.exists() {
        return Ok(());
    }
    let canonical_root = fs::canonicalize(root).map_err(|source| {
        RuntimeStorageError::io("canonicalize artifact directory", root, source)
    })?;
    if !canonical_root.starts_with(canonical_run_root) {
        return Ok(());
    }
    for entry in fs::read_dir(root)
        .map_err(|source| RuntimeStorageError::io("read artifacts", root, source))?
    {
        let entry =
            entry.map_err(|source| RuntimeStorageError::io("read artifacts", root, source))?;
        let path = entry.path();
        let Ok(canonical_path) = fs::canonicalize(&path) else {
            continue;
        };
        if !canonical_path.starts_with(canonical_run_root) {
            continue;
        }
        if path.is_dir() {
            add_files_recursive(files, run_root, canonical_run_root, &path)?;
        } else {
            add_file(files, run_root, canonical_run_root, path)?;
        }
    }
    Ok(())
}

fn add_file(
    files: &mut BTreeMap<String, PathBuf>,
    run_root: &Path,
    canonical_run_root: &Path,
    path: PathBuf,
) -> Result<()> {
    if !path.is_file() {
        return Ok(());
    }
    let canonical_path = fs::canonicalize(&path)
        .map_err(|source| RuntimeStorageError::io("canonicalize artifact", &path, source))?;
    if !canonical_path.starts_with(canonical_run_root) {
        return Ok(());
    }
    let Ok(relative) = path.strip_prefix(run_root) else {
        return Ok(());
    };
    files.insert(relative.to_string_lossy().replace('\\', "/"), path);
    Ok(())
}

fn is_internal_file(relative_path: &str) -> bool {
    matches!(relative_path, "run.json" | "events.jsonl")
}

/// An artifact's media type, by file extension. The listing and the API's
/// file routes share this table.
pub fn artifact_media_type(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "md" => "text/markdown",
        "json" => "application/json",
        "txt" | "log" | "dot" | "yaml" | "yml" => "text/plain",
        "html" | "htm" => "text/html",
        "xhtml" => "application/xhtml+xml",
        "svg" => "image/svg+xml",
        "xml" => "application/xml",
        "csv" => "text/csv",
        _ => "application/octet-stream",
    }
}

fn artifact_is_viewable(media_type: &str) -> bool {
    media_type.starts_with("text/")
        || matches!(
            media_type,
            "application/json" | "application/xml" | "image/svg+xml"
        )
}
