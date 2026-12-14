//! Local `flow validate --dir`, and the flow views: lists, files, inputs and
//! validation reports.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use spark_common::paths::Environment;

use crate::input::env_project_path;
use crate::output::{json_error, success_json, CommandOutput};
use crate::EXIT_GENERAL_FAILURE;

/// The inputs `flow.md` declares, as a JSON array.
pub(crate) fn flow_inputs_output(payload: &Value) -> CommandOutput {
    let header = payload["files"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|file| file["name"] == attractor_dsl::FLOW_FILE)
        .and_then(|file| file["content"].as_str());
    let Some(header) = header else {
        return json_error("The flow has no flow.md.", EXIT_GENERAL_FAILURE);
    };
    match attractor_dsl::parse_flow_file(header) {
        Ok(flow) => success_json(&json!(flow.inputs)),
        Err(error) => json_error(error.detail(), EXIT_GENERAL_FAILURE),
    }
}

/// Validates a flow directory as the loader assembles it, resolving roles
/// through `project` (else the project whose `.spark/definitions` holds the
/// directory, else `SPARK_PROJECT_PATH`), then user definitions
/// (`$SPARK_HOME/definitions`), then the bundled library.
pub(crate) fn validate_flow_dir(
    dir: &str,
    project: Option<&str>,
    text: bool,
    env: &impl Environment,
) -> CommandOutput {
    // The absolute path, so `--dir .` finds its project too, with `.` and
    // `..` folded away so `flows/../../../loose` is not inside the
    // definitions it climbed out of. Lexically, so symlinks stay as given:
    // an aliased flow keeps its name for subflows. Every use below reads
    // this one path, so `link/..` cannot load one flow and name another.
    let flow_path = expand_user_path(dir, env);
    let flow_path = std::path::absolute(&flow_path)
        .unwrap_or(flow_path)
        .components()
        .fold(PathBuf::new(), |mut path, component| {
            match component {
                std::path::Component::CurDir => {}
                std::path::Component::ParentDir => {
                    path.pop();
                }
                component => path.push(component),
            }
            path
        });
    if !flow_path.is_dir() {
        return json_error(
            format!("Flow directory not found: {dir}"),
            EXIT_GENERAL_FAILURE,
        );
    }
    let project = project
        .map(|project| expand_user_path(project, env))
        .or_else(|| {
            flow_path.ancestors().find_map(|dir| {
                let spark = dir.parent()?;
                (dir.file_name()? == "definitions" && spark.file_name()? == ".spark")
                    .then(|| spark.parent())
                    .flatten()
                    .map(Path::to_path_buf)
            })
        })
        .or_else(|| env_project_path(env).map(|project| expand_user_path(&project, env)));
    let roots = match spark_common::settings::resolve_settings_with_env(&Default::default(), env) {
        Ok(settings) => attractor_dsl::FlowRoots::new(settings.bundled_dir(), project.as_deref())
            .with_user(settings.user_definitions_dir()),
        Err(error) => return json_error(error.to_string(), EXIT_GENERAL_FAILURE),
    };
    let loaded = attractor_dsl::read_flow_dir(&flow_path);
    // Referenced roles and profiles must resolve; the preview keeps the authored form.
    let loaded =
        loaded.and_then(|flow| attractor_dsl::resolve_flow_references(&flow, &roots).map(|_| flow));
    // Subflows validate against their effective children, as at launch.
    let flow_name = flow_path.ancestors().find_map(|dir| {
        (dir.file_name()? == "flows")
            .then(|| flow_path.strip_prefix(dir).ok())
            .flatten()
            .map(|name| name.to_string_lossy().replace('\\', "/"))
    });
    let loaded = loaded.and_then(|flow| {
        attractor_dsl::validate_flow_children(&roots, flow_name.as_deref(), &flow)
            .map(|_| flow)
            .map_err(attractor_dsl::FlowSourceError::from)
    });
    let mut response = match loaded {
        Ok(flow) => attractor_dsl::flow_preview_payload(&flow, json!({})),
        Err(error) => attractor_dsl::flow_validation_error_payload(&error),
    };
    response["name"] = json!(flow_path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default());
    response["path"] = json!(resolve_display_path(&flow_path));
    flow_validation_output(&response, text)
}

pub(crate) fn flow_list_text(payload: &Value) -> String {
    let rows = payload.as_array().map(Vec::as_slice).unwrap_or(&[]);
    if rows.is_empty() {
        return "No flows found.\n".to_string();
    }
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
        let title = row
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or(name)
            .trim();
        let description = row
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        if !title.is_empty() && title != name {
            writeln!(&mut text, "{name}: {title}").expect("writing to String cannot fail");
        } else {
            writeln!(&mut text, "{name}").expect("writing to String cannot fail");
        }
        if !description.is_empty() {
            writeln!(&mut text, "  {description}").expect("writing to String cannot fail");
        }
    }
    text
}

/// A flow's layer and directory, then each file under a `==> <file> <==` header.
pub(crate) fn flow_files_text(payload: &Value) -> String {
    let field = |key: &str| payload.get(key).and_then(Value::as_str).unwrap_or_default();
    let mut text = format!("Layer: {}\nPath: {}\n", field("layer"), field("path"));
    for file in payload
        .get("files")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let content = file
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let name = file.get("name").and_then(Value::as_str).unwrap_or_default();
        text.push_str(&format!("\n==> {name} <==\n{content}"));
        if !content.ends_with('\n') {
            text.push('\n');
        }
    }
    text
}

/// The full report, exiting nonzero when it records a validation failure.
pub(crate) fn flow_validation_output(payload: &Value, text: bool) -> CommandOutput {
    let failed = payload["status"] == "validation_error"
        || payload["diagnostics"]
            .as_array()
            .is_some_and(|diagnostics| diagnostics.iter().any(|d| d["severity"] == "error"));
    let output = if text {
        CommandOutput::stdout(0, validate_flow_text(payload))
    } else {
        success_json(payload)
    };
    CommandOutput {
        exit_code: if failed { EXIT_GENERAL_FAILURE } else { 0 },
        ..output
    }
}

fn validate_flow_text(payload: &Value) -> String {
    let Some(object) = payload.as_object() else {
        let mut text = payload.to_string();
        text.push('\n');
        return text;
    };
    let diagnostics = object
        .get("diagnostics")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let errors = object
        .get("errors")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let mut text = String::new();
    writeln!(
        &mut text,
        "Name: {}",
        object
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
    )
    .expect("writing to String cannot fail");
    writeln!(
        &mut text,
        "Path: {}",
        object
            .get("path")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .unwrap_or("(unknown)")
    )
    .expect("writing to String cannot fail");
    writeln!(
        &mut text,
        "Status: {}",
        object
            .get("status")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .unwrap_or("(unknown)")
    )
    .expect("writing to String cannot fail");
    writeln!(&mut text, "Diagnostics: {}", diagnostics.len())
        .expect("writing to String cannot fail");
    writeln!(&mut text, "Errors: {}", errors.len()).expect("writing to String cannot fail");
    for diagnostic in diagnostics {
        let Some(diagnostic) = diagnostic.as_object() else {
            continue;
        };
        let severity = diagnostic
            .get("severity")
            .and_then(Value::as_str)
            .unwrap_or("info")
            .trim()
            .to_uppercase();
        let rule = diagnostic
            .get("rule_id")
            .or_else(|| diagnostic.get("rule"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        let message = diagnostic
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        let line_suffix = diagnostic
            .get("line")
            .and_then(Value::as_i64)
            .filter(|line| *line > 0)
            .map(|line| format!(" line {line}"))
            .unwrap_or_default();
        let rule_prefix = if rule.is_empty() {
            String::new()
        } else {
            format!(" {rule}")
        };
        writeln!(
            &mut text,
            "- {severity}{rule_prefix}{line_suffix}: {message}"
        )
        .expect("writing to String cannot fail");
    }
    text
}

fn expand_user_path(value: &str, env: &impl Environment) -> PathBuf {
    if value.is_empty() {
        return PathBuf::from(".");
    }
    spark_common::paths::expand_tilde_with_env(Path::new(value), env)
}

fn resolve_display_path(path: &Path) -> String {
    spark_common::paths::canonicalize_clean(path)
        .unwrap_or_else(|_| {
            if path.is_absolute() {
                path.to_path_buf()
            } else {
                std::env::current_dir()
                    .unwrap_or_else(|_| PathBuf::from("."))
                    .join(path)
            }
        })
        .to_string_lossy()
        .into_owned()
}
