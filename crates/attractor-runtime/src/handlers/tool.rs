//! `tool` nodes: hooks, environment and output bindings, the decision a
//! finished command selects, and declared artifact capture.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use attractor_core::{
    attr_text, ContextMap, DotAttribute, DotValue, FailureKind, NodeConfig, Outcome,
};
use serde_json::{json, Value};

use super::shell::{run_owned_shell_command, ShellOutput};
use super::{HandlerRuntime, RuntimeHandlerRunner};
use crate::artifacts::{
    append_tool_hook_failure, copy_tool_artifact_matches, write_tool_output_log,
    write_tool_text_artifact, ToolHookFailureRecord,
};
use crate::error::Result;
use crate::executor::RuntimeNodeError;

impl RuntimeHandlerRunner {
    pub(super) fn execute_tool(
        &self,
        runtime: HandlerRuntime,
    ) -> std::result::Result<Outcome, RuntimeNodeError> {
        let Some(command) = attr_text(&runtime.node_attrs, "tool.command") else {
            return Ok(Outcome::error(
                FailureKind::Runtime,
                "No tool.command specified",
                Some(false),
            ));
        };
        let cwd = tool_cwd(&runtime);
        let tool_env = match resolve_tool_env_map(&runtime) {
            Ok(env) => env,
            Err(reason) => {
                write_tool_output_if_available(&runtime, "")?;
                return Ok(Outcome {
                    context_updates: tool_context_updates("", -1),
                    ..Outcome::error(FailureKind::Contract, reason, Some(false))
                });
            }
        };

        // Tools and their hooks stop when their fork or the user cancels, at the
        // root and in a child as in a branch; the run record is read at most
        // every 250 ms. A stop of the invocation's own work marks it interrupted;
        // a stop of a post-hook does not, since the tool's result already stands.
        let mut last_check = Instant::now();
        let mut stop_check = |marks_interrupted: bool| {
            if runtime.canceled_by_owner() {
                if marks_interrupted {
                    runtime.interrupted.store(true, Ordering::SeqCst);
                }
                return true;
            }
            if last_check.elapsed() < Duration::from_millis(250) {
                return false;
            }
            last_check = Instant::now();
            if marks_interrupted {
                runtime.stop_requested()
            } else {
                runtime.stop_signaled()
            }
        };
        let report_cleanup = |problem: &str| {
            let _ = self.emit(
                &runtime,
                crate::events::log_event(
                    &runtime.run_id,
                    &format!(
                        "[System] Tool at {} is not settled yet, retrying: {problem}",
                        runtime.node_id
                    ),
                ),
            );
        };

        if let Some(pre_hook) = resolve_hook_command(&runtime, "tool.hooks.pre") {
            let pre_hook_result = run_hook(
                &pre_hook,
                "pre",
                &runtime,
                &command,
                &cwd,
                &mut || stop_check(true),
                &report_cleanup,
            );
            // A stop that ended the hook is no hook failure.
            if pre_hook_result.interrupted {
                write_tool_output_if_available(&runtime, "")?;
                return Ok(tool_stopped_outcome(""));
            }
            record_hook_failure(&runtime, &pre_hook, "pre", &pre_hook_result)?;
            if pre_hook_result.exit_code != 0 {
                write_tool_output_if_available(&runtime, "")?;
                return Ok(Outcome {
                    context_updates: tool_context_updates("", -1),
                    ..Outcome::error(
                        FailureKind::Runtime,
                        pre_hook_failure_reason(&pre_hook, &pre_hook_result),
                        None,
                    )
                });
            }
            // The hook succeeded, and a stop since then starts no tool. Only here:
            // a hook that failed on its own keeps that error whatever came after.
            if runtime.stop_requested() {
                write_tool_output_if_available(&runtime, "")?;
                return Ok(tool_stopped_outcome(""));
            }
        }

        let timeout = timeout_seconds(&runtime.node_attrs).map(Duration::from_secs_f64);
        let spawned = run_owned_shell_command(
            &runtime,
            &command,
            &cwd,
            timeout,
            tool_env,
            None,
            &mut || stop_check(true),
            &report_cleanup,
        );
        let command_output = match spawned {
            Ok(output) => output,
            Err(error) => {
                write_tool_output_if_available(&runtime, "")?;
                return Ok(Outcome {
                    context_updates: tool_context_updates("", -1),
                    ..Outcome::error(
                        FailureKind::Runtime,
                        format!("tool command could not be launched: {error}"),
                        None,
                    )
                });
            }
        };
        write_tool_output_if_available(&runtime, &command_output.stdout)?;

        let mut outcome = if command_output.interrupted {
            tool_stopped_outcome(command_output.stdout.trim())
        } else if command_output.timed_out {
            Outcome {
                context_updates: tool_context_updates(command_output.stdout.trim(), -1),
                ..Outcome::error(
                    FailureKind::Runtime,
                    timeout_failure_reason(&command, timeout),
                    None,
                )
            }
        } else {
            tool_decision_outcome(&runtime, &command_output)
        };

        // A stop means no further work, and a hook it stops did not fail. Either
        // way the tool's own result stands: completed or its own error.
        if let Some(post_hook) = resolve_hook_command(&runtime, "tool.hooks.post")
            .filter(|_| !command_output.interrupted && !runtime.stop_signaled())
        {
            let post_hook_result = run_hook(
                &post_hook,
                "post",
                &runtime,
                &command,
                &cwd,
                &mut || stop_check(false),
                &report_cleanup,
            );
            if !post_hook_result.interrupted {
                record_hook_failure(&runtime, &post_hook, "post", &post_hook_result)?;
            }
        }

        if let Some(reason) = capture_declared_artifacts(
            &runtime,
            &cwd,
            &command_output.stdout,
            &command_output.stderr,
        )? {
            outcome = Outcome {
                context_updates: outcome.context_updates,
                ..Outcome::error(FailureKind::Runtime, reason, Some(false))
            };
        }
        Ok(outcome)
    }
}

/// The decision a finished tool command selects through its node's one
/// adapter, with `tool.output`, `tool.exit_code` and any `output_map` values applied
/// together. Unmapped exits, malformed JSON and undeclared decisions are
/// execution errors carrying the exit code and stderr.
fn tool_decision_outcome(runtime: &HandlerRuntime, output: &ShellOutput) -> Outcome {
    let Some(NodeConfig::Tool {
        exit_codes,
        decision_field,
        ..
    }) = runtime.node.config.as_ref()
    else {
        return Outcome::error(
            FailureKind::Runtime,
            "tool node has no tool config",
            Some(false),
        );
    };
    let mut context_updates = tool_context_updates(output.stdout.trim(), output.exit_code);
    let evidence = |message: String| {
        let stderr = output.stderr.trim();
        if stderr.is_empty() {
            message
        } else {
            format!("{message}; stderr: {stderr}")
        }
    };
    let decision = match decision_field.as_deref() {
        Some(field) if output.exit_code != 0 => Err(evidence(format!(
            "tool exited with code {} instead of 0 with a JSON {field} decision",
            output.exit_code
        ))),
        Some(field) => match serde_json::from_str::<Value>(output.stdout.trim()) {
            Ok(Value::Object(object)) => match object.get(field) {
                Some(Value::String(decision)) => Ok(decision.clone()),
                Some(_) => Err(evidence(format!("tool JSON field {field} is not a string"))),
                None => Err(evidence(format!("tool JSON output has no {field} field"))),
            },
            _ => Err(evidence(format!(
                "tool stdout is not one JSON object with a {field} decision"
            ))),
        },
        None => exit_codes
            .iter()
            .find(|(code, _)| code.trim().parse::<i32>().ok() == Some(output.exit_code))
            .map(|(_, decision)| decision.clone())
            .ok_or_else(|| {
                evidence(format!(
                    "tool exited with unmapped code {}",
                    output.exit_code
                ))
            }),
    };
    let decision = match decision {
        Ok(decision) if runtime.node.routes.contains_key(&decision) => decision,
        Ok(decision) => {
            return Outcome {
                context_updates,
                ..Outcome::error(
                    FailureKind::Contract,
                    evidence(format!("tool returned undeclared decision {decision:?}")),
                    Some(false),
                )
            }
        }
        Err(reason) => {
            return Outcome {
                context_updates,
                ..Outcome::error(FailureKind::Runtime, reason, None)
            }
        }
    };
    match resolve_tool_output_updates(runtime, &output.stdout) {
        Ok(output_updates) => {
            context_updates.extend(output_updates);
            // A JSON decision's notes are its own `notes` field, not the
            // object that carried the decision.
            let notes = match decision_field {
                Some(_) => serde_json::from_str::<Value>(output.stdout.trim())
                    .ok()
                    .and_then(|value| Some(value.get("notes")?.as_str()?.trim().to_string()))
                    .unwrap_or_default(),
                None => output.stdout.trim().to_string(),
            };
            Outcome {
                context_updates,
                notes,
                ..Outcome::completed(decision)
            }
        }
        Err(reason) => Outcome {
            context_updates,
            ..Outcome::error(FailureKind::Contract, reason, Some(false))
        },
    }
}

fn tool_context_updates(output: &str, exit_code: i32) -> ContextMap {
    ContextMap::from([
        ("tool.output".to_string(), json!(output)),
        ("tool.exit_code".to_string(), json!(exit_code)),
    ])
}

fn tool_attr_string_map(
    runtime: &HandlerRuntime,
    attr: &str,
) -> std::result::Result<BTreeMap<String, String>, String> {
    let Some(raw) = attr_text(&runtime.node_attrs, attr) else {
        return Ok(BTreeMap::new());
    };
    if raw.trim().is_empty() {
        return Ok(BTreeMap::new());
    }
    serde_json::from_str::<BTreeMap<String, String>>(&raw)
        .map_err(|error| format!("{attr} must be an object of string pairs: {error}"))
}

fn resolve_tool_env_map(
    runtime: &HandlerRuntime,
) -> std::result::Result<BTreeMap<String, String>, String> {
    let bindings = tool_attr_string_map(runtime, "tool.env_map")?;
    let mut env = BTreeMap::new();
    if let Some(work) = runtime
        .context
        .get(crate::PROJECT_WORK_DIR_KEY)
        .and_then(Value::as_str)
    {
        env.insert(crate::PROJECT_WORK_DIR_ENV.to_string(), work.to_string());
    }
    for (name, context_key) in bindings {
        if !is_valid_env_var_name(&name) {
            return Err(format!(
                "tool.env_map name '{name}' is not a valid environment variable name"
            ));
        }
        let value = runtime
            .context
            .get(&context_key)
            .filter(|value| !value.is_null())
            .cloned()
            .ok_or_else(|| {
                format!("tool.env_map key {context_key} did not resolve to a context value")
            })?;
        let text = match value {
            Value::String(text) => text,
            Value::Bool(_) | Value::Number(_) => value.to_string(),
            other => serde_json::to_string(&other).map_err(|error| {
                format!("tool.env_map key {context_key} could not be serialized: {error}")
            })?,
        };
        env.insert(name, text);
    }
    Ok(env)
}

fn is_valid_env_var_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

fn resolve_tool_output_updates(
    runtime: &HandlerRuntime,
    stdout: &str,
) -> std::result::Result<ContextMap, String> {
    let bindings = tool_attr_string_map(runtime, "tool.output_map")?;
    let mut updates = ContextMap::new();
    if bindings.is_empty() {
        return Ok(updates);
    }
    let parsed: Value = serde_json::from_str(stdout.trim()).map_err(|error| {
        format!("tool.output_map requires the tool to print a JSON object: {error}")
    })?;
    for (context_key, source_path) in bindings {
        let mut current = &parsed;
        for segment in source_path.split('.') {
            let segment = segment.trim();
            if segment.is_empty() {
                return Err(format!(
                    "tool.output_map path '{source_path}' contains an empty segment"
                ));
            }
            current = current.get(segment).ok_or_else(|| {
                format!("tool.output_map path '{source_path}' not found in tool JSON output")
            })?;
        }
        updates.insert(context_key, current.clone());
    }
    Ok(updates)
}

fn tool_cwd(runtime: &HandlerRuntime) -> PathBuf {
    runtime
        .context
        .get("internal.run_workdir")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| runtime.run_workdir.clone())
}

fn resolve_hook_command(runtime: &HandlerRuntime, key: &str) -> Option<String> {
    attr_text(&runtime.node_attrs, key)
        .or_else(|| crate::flow_runtime::flow_attr_text(&runtime.flow, key))
        .filter(|value| !value.trim().is_empty())
}

fn run_hook(
    command: &str,
    hook_phase: &str,
    runtime: &HandlerRuntime,
    tool_command: &str,
    cwd: &Path,
    stop: &mut dyn FnMut() -> bool,
    report_cleanup: &dyn Fn(&str),
) -> ShellOutput {
    let payload = json!({
        "hook_phase": hook_phase,
        "node_id": runtime.node_id,
        "tool_command": tool_command,
    });
    let mut env = BTreeMap::new();
    env.insert(
        "ATTRACTOR_TOOL_HOOK_PHASE".to_string(),
        hook_phase.to_string(),
    );
    env.insert(
        "ATTRACTOR_TOOL_NODE_ID".to_string(),
        runtime.node_id.clone(),
    );
    env.insert(
        "ATTRACTOR_TOOL_COMMAND".to_string(),
        tool_command.to_string(),
    );
    run_owned_shell_command(
        runtime,
        command,
        cwd,
        None,
        env,
        Some(payload.to_string()),
        stop,
        report_cleanup,
    )
    .unwrap_or_else(|error| ShellOutput {
        exit_code: -1,
        stdout: String::new(),
        stderr: error.to_string(),
        timed_out: false,
        interrupted: false,
    })
}

fn record_hook_failure(
    runtime: &HandlerRuntime,
    command: &str,
    hook_phase: &str,
    result: &ShellOutput,
) -> std::result::Result<(), RuntimeNodeError> {
    if result.exit_code == 0 {
        return Ok(());
    }
    if let Some(paths) = &runtime.run_paths {
        append_tool_hook_failure(
            paths,
            &runtime.node_id,
            &ToolHookFailureRecord {
                command: command.to_string(),
                exit_code: result.exit_code,
                hook_phase: hook_phase.to_string(),
                stderr: result.stderr.trim().to_string(),
                stdout: result.stdout.trim().to_string(),
            },
        )
        .map_err(|error| RuntimeNodeError::runtime(error.to_string()))?;
    }
    Ok(())
}

fn tool_stopped_outcome(output: &str) -> Outcome {
    Outcome {
        context_updates: tool_context_updates(output, -1),
        ..Outcome::error(
            FailureKind::Runtime,
            "tool command stopped by cancellation",
            Some(false),
        )
    }
}

fn pre_hook_failure_reason(command: &str, result: &ShellOutput) -> String {
    let stderr = result.stderr.trim();
    if !stderr.is_empty() {
        return format!("tool pre-hook blocked execution: {stderr}");
    }
    format!(
        "tool pre-hook blocked execution (exit code {}): {command}",
        result.exit_code
    )
}

fn write_tool_output_if_available(
    runtime: &HandlerRuntime,
    output: &str,
) -> std::result::Result<(), RuntimeNodeError> {
    if let Some(paths) = &runtime.run_paths {
        write_tool_output_log(paths, &runtime.node_id, output)
            .map_err(|error| RuntimeNodeError::runtime(error.to_string()))?;
    }
    Ok(())
}

fn capture_declared_artifacts(
    runtime: &HandlerRuntime,
    cwd: &Path,
    stdout_text: &str,
    stderr_text: &str,
) -> std::result::Result<Option<String>, RuntimeNodeError> {
    let artifact_paths = artifact_patterns(&runtime.node_attrs, "tool.artifacts.paths");
    let stdout_path = attr_text(&runtime.node_attrs, "tool.artifacts.stdout");
    let stderr_path = attr_text(&runtime.node_attrs, "tool.artifacts.stderr");
    if artifact_paths.is_empty() && stdout_path.is_none() && stderr_path.is_none() {
        return Ok(None);
    }
    let Some(paths) = &runtime.run_paths else {
        return Ok(Some(
            "artifact capture unavailable: runtime does not expose an artifact store".to_string(),
        ));
    };
    let result = (|| -> Result<()> {
        if let Some(path) = stdout_path.as_deref() {
            write_tool_text_artifact(paths, &runtime.node_id, path, stdout_text)?;
        }
        if let Some(path) = stderr_path.as_deref() {
            write_tool_text_artifact(paths, &runtime.node_id, path, stderr_text)?;
        }
        if !artifact_paths.is_empty() {
            copy_tool_artifact_matches(paths, &runtime.node_id, cwd, &artifact_paths)?;
        }
        Ok(())
    })();
    Ok(result.err().map(|error| {
        let reason = error.to_string();
        format!("artifact capture failed: {reason}")
    }))
}

fn artifact_patterns(attrs: &BTreeMap<String, DotAttribute>, key: &str) -> Vec<String> {
    attr_text(attrs, key)
        .map(|value| {
            value
                .split(',')
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn timeout_seconds(attrs: &BTreeMap<String, DotAttribute>) -> Option<f64> {
    attrs
        .get("timeout")
        .and_then(|attribute| match &attribute.value {
            DotValue::Integer(value) => Some(*value as f64),
            DotValue::Float(value) => Some(*value),
            DotValue::String(value) => value.trim().parse::<f64>().ok(),
            DotValue::Boolean(_) | DotValue::Null => None,
        })
}

fn timeout_failure_reason(command: &str, timeout: Option<Duration>) -> String {
    timeout
        .map(|timeout| {
            format!(
                "Command '{command}' timed out after {} seconds",
                timeout.as_secs_f64()
            )
        })
        .unwrap_or_else(|| "tool command timed out".to_string())
}
