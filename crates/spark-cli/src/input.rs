//! Values a command reads from its matches, stdin, files and the environment.

use std::io::Read;

use clap::ArgMatches;
use serde_json::{Map, Value};
use spark_common::paths::Environment;

use crate::output::{json_error, usage_error, CommandOutput};
use crate::EXIT_GENERAL_FAILURE;

/// Stdin for flags given `-`. Only one flag may read it.
pub(crate) struct RuntimeStdin {
    injected: Option<String>,
    read_by: Option<String>,
}

impl RuntimeStdin {
    pub(crate) fn new(injected: Option<String>) -> Self {
        Self {
            injected,
            read_by: None,
        }
    }

    pub(crate) fn read(&mut self, flag: &str) -> Result<String, CommandOutput> {
        if let Some(other) = self.read_by.replace(flag.to_string()) {
            return Err(usage_error(format!(
                "--{other} and --{flag} both read stdin (-); pass one of them inline or as a file."
            )));
        }
        if let Some(text) = self.injected.take() {
            return Ok(text);
        }
        let mut text = String::new();
        std::io::stdin()
            .read_to_string(&mut text)
            .map_err(|error| {
                json_error(
                    format!("Unable to read --{flag} from stdin: {error}"),
                    EXIT_GENERAL_FAILURE,
                )
            })?;
        Ok(text)
    }
}

/// The launch payload `run start` and `delegation start --kind flow` share.
pub(crate) fn launch_body(
    m: &ArgMatches,
    stdin: &mut RuntimeStdin,
) -> Result<Map<String, Value>, CommandOutput> {
    let mut body = Map::new();
    put(&mut body, "flow_name", value_of(m, "flow"));
    put(&mut body, "summary", value_of(m, "summary"));
    let goal = match value_of(m, "goal") {
        Some(goal) if goal == "-" => Some(stdin.read("goal")?.trim().to_string()),
        goal => goal,
    };
    put(&mut body, "goal", goal.filter(|goal| !goal.is_empty()));
    let mut launch_context = json_input(m, "context", stdin)?;
    if let Some(inputs) = m.try_get_many::<String>("input").ok().flatten() {
        let map = launch_context.get_or_insert_with(Map::new);
        for entry in inputs {
            let Some((raw_key, raw_value)) = entry.split_once('=') else {
                return Err(usage_error(format!(
                    "Invalid --input {entry:?}: expected KEY=VALUE."
                )));
            };
            let key = raw_key.trim();
            if key.is_empty() {
                return Err(usage_error(format!(
                    "Invalid --input {entry:?}: key before '=' must not be empty."
                )));
            }
            if map.contains_key(key) {
                return Err(usage_error(format!(
                    "Duplicate launch input key '{key}': each key may be set once across --input and --context."
                )));
            }
            let value = if raw_value == "-" {
                stdin.read(&format!("input {key}"))?.trim().to_string()
            } else {
                raw_value.to_string()
            };
            map.insert(key.to_string(), Value::String(value));
        }
    }
    if let Some(context) = launch_context {
        body.insert("launch_context".to_string(), Value::Object(context));
    }
    // The server checks each override's fields.
    if let Some(overrides) = json_input(m, "node-overrides", stdin)? {
        body.insert("node_overrides".to_string(), Value::Object(overrides));
    }
    model_fields(&mut body, m);
    Ok(body)
}

pub(crate) fn env_conversation_handle(env: &impl Environment) -> Option<String> {
    env_value(env, spark_common::project::CONVERSATION_HANDLE_ENV)
}

pub(crate) fn env_project_path(env: &impl Environment) -> Option<String> {
    env_value(env, spark_common::project::PROJECT_PATH_ENV)
}

pub(crate) fn env_mission_id(env: &impl Environment) -> Option<String> {
    env_value(env, spark_common::project::MISSION_ID_ENV)
}

pub(crate) fn env_run_id(env: &impl Environment) -> Option<String> {
    env_value(env, spark_common::project::RUN_ID_ENV)
}

pub(crate) fn model_fields(body: &mut Map<String, Value>, m: &ArgMatches) {
    put(body, "model", value_of(m, "model"));
    put(
        body,
        "llm_provider",
        value_of(m, "provider").map(|provider| provider.to_lowercase()),
    );
    put(body, "reasoning_effort", value_of(m, "reasoning-effort"));
}

/// A JSON-object flag: inline JSON when the value starts with `{` or `[`,
/// stdin for `-`, else a file path.
pub(crate) fn json_input(
    m: &ArgMatches,
    flag: &str,
    stdin: &mut RuntimeStdin,
) -> Result<Option<Map<String, Value>>, CommandOutput> {
    let Some(raw) = value_of(m, flag) else {
        return Ok(None);
    };
    let fail = |message: String| json_error(message, EXIT_GENERAL_FAILURE);
    let (source, text) = if raw.starts_with(['{', '[']) {
        ("inline value".to_string(), raw.clone())
    } else if raw == "-" {
        ("stdin".to_string(), stdin.read(flag)?)
    } else {
        let text = std::fs::read_to_string(&raw).map_err(|error| {
            fail(if error.kind() == std::io::ErrorKind::NotFound {
                format!("--{flag} file not found: {raw}; pass inline JSON, a file path, or - for stdin.")
            } else {
                format!("Unable to read --{flag} file {raw}: {error}")
            })
        })?;
        (raw.clone(), text)
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(object)) => Ok(Some(object)),
        Ok(_) => Err(fail(format!(
            "--{flag} must be a JSON object{}.",
            match flag {
                "node-overrides" => " keyed by node id",
                "answers" => " of question ID to answer",
                _ => "",
            }
        ))),
        Err(error) => Err(fail(format!(
            "--{flag} {source} is not valid JSON: {error}"
        ))),
    }
}

pub(crate) fn value_of(m: &ArgMatches, id: &str) -> Option<String> {
    m.try_get_one::<String>(id).ok().flatten().cloned()
}

/// Reads `--{flag}`, resolving `-` from stdin (trimming surrounding whitespace)
/// and rejecting empty/whitespace-only stdin with a usage error.
pub(crate) fn text_from_flag_or_stdin(
    m: &ArgMatches,
    flag: &str,
    stdin: &mut RuntimeStdin,
) -> Result<Option<String>, CommandOutput> {
    match value_of(m, flag) {
        None => Ok(None),
        Some(value) if value == "-" => {
            let text = stdin.read(flag)?;
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return Err(usage_error(format!(
                    "--{flag} from stdin must not be empty."
                )));
            }
            Ok(Some(trimmed.to_string()))
        }
        Some(value) => Ok(Some(value)),
    }
}

/// Reads `--message`, resolving `-` from stdin and rejecting empty/whitespace stdin.
pub(crate) fn message_input(
    m: &ArgMatches,
    stdin: &mut RuntimeStdin,
) -> Result<Option<String>, CommandOutput> {
    text_from_flag_or_stdin(m, "message", stdin)
}

pub(crate) fn switch_of(m: &ArgMatches, id: &str) -> bool {
    m.try_get_one::<bool>(id)
        .ok()
        .flatten()
        .copied()
        .unwrap_or(false)
}

pub(crate) fn put(body: &mut Map<String, Value>, key: &str, value: Option<String>) {
    if let Some(value) = value {
        body.insert(key.to_string(), Value::String(value));
    }
}

pub(crate) fn env_value(env: &impl Environment, key: &str) -> Option<String> {
    env.get_var(key)
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}
