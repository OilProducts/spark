use std::io::{self, Read, Write};
use std::path::Path;

use serde_json::{json, Value};
use unified_llm_adapter::{AdapterError, Client};

use crate::{
    AgentTurnBackend, AgentTurnRequest, CodergenBackend, CodergenBackendRequest,
    RustLlmAgentTurnBackend, RustLlmCodergenBackend,
};

pub fn run() -> i32 {
    match run_inner() {
        Ok(output) => {
            print_json(&output);
            0
        }
        Err(error) => {
            print_json(&json!({ "error": error }));
            0
        }
    }
}

fn run_inner() -> Result<Value, Value> {
    let operation = std::env::args().nth(1).ok_or_else(|| {
        error_payload(
            "missing_operation",
            "missing Rust boundary operation",
            false,
        )
    })?;
    let mut stdin = String::new();
    io::stdin()
        .read_to_string(&mut stdin)
        .map_err(|error| error_payload("stdin_read_failed", error.to_string(), false))?;
    let payload: Value = serde_json::from_str(if stdin.trim().is_empty() {
        "{}"
    } else {
        &stdin
    })
    .map_err(|error| error_payload("invalid_json", error.to_string(), false))?;

    match operation.as_str() {
        "agent-turn" => run_agent_turn(payload),
        "codergen" => run_codergen(payload),
        other => Err(error_payload(
            "unsupported_operation",
            format!("unsupported Rust boundary operation: {other}"),
            false,
        )),
    }
}

fn run_agent_turn(mut payload: Value) -> Result<Value, Value> {
    capture_configuration(&mut payload)?;
    let request: AgentTurnRequest = serde_json::from_value(payload.clone())
        .map_err(|error| error_payload("invalid_agent_turn_request", error.to_string(), false))?;
    let client = client_for_payload(&payload).map_err(adapter_error_payload)?;
    let backend = RustLlmAgentTurnBackend::new(client);
    let output = backend
        .run_turn(request)
        .map_err(|error| error_payload("agent_turn_failed", error.message, error.retryable))?;
    Ok(json!({ "output": output }))
}

fn run_codergen(mut payload: Value) -> Result<Value, Value> {
    capture_configuration(&mut payload)?;
    let request: CodergenBackendRequest = serde_json::from_value(payload.clone())
        .map_err(|error| error_payload("invalid_codergen_request", error.to_string(), false))?;
    let client = client_for_payload(&payload).map_err(adapter_error_payload)?;
    let mut backend = RustLlmCodergenBackend::new(client);
    let output = backend
        .run(request)
        .map_err(|error| error_payload("codergen_failed", error.to_string(), false))?;
    Ok(json!({ "output": output }))
}

fn capture_configuration(payload: &mut Value) -> Result<(), Value> {
    let invalid = || {
        error_payload(
            "invalid_configuration",
            "Invalid Spark execution configuration.",
            false,
        )
    };
    if !payload.is_object()
        || payload
            .get("metadata")
            .is_some_and(|value| !value.is_object())
    {
        return Err(invalid());
    }
    if payload["metadata"]["spark.execution.settings"].is_object() {
        return Ok(());
    }
    let explicit_config_dir = payload["metadata"]["spark.config_dir"]
        .as_str()
        .map(std::path::PathBuf::from);
    let mut settings = spark_common::settings::resolve_settings_with_env(
        &spark_common::settings::SettingsOverrides {
            data_dir: explicit_config_dir
                .as_deref()
                .and_then(Path::parent)
                .map(Path::to_path_buf),
            ..Default::default()
        },
        &spark_common::paths::ProcessEnvironment,
    )
    .map_err(|_| invalid())?;
    if let Some(path) = explicit_config_dir {
        settings.config_dir = path;
    }
    // One read of the installation document keeps the snapshot coherent.
    let core =
        spark_storage::settings::read_settings_document(&settings.config_dir.join("spark.toml"))
            .map_err(|_| invalid())?;
    let mut configuration = spark_storage::settings::execution_configuration(
        &settings.config_dir,
        &core,
        &spark_common::paths::ProcessEnvironment,
    )
    .map_err(|_| invalid())?;
    crate::config::capture_native_binaries(&mut configuration.agents);
    let profiles = unified_llm_adapter::profiles::parse_llm_profiles(&core.values)
        .map_err(|_| error_payload("invalid_configuration", "Invalid LLM profiles.", false))?;
    let omitted = |value: &Value| {
        value.is_null() || value.as_str().is_some_and(|value| value.trim().is_empty())
    };
    // A turn that selects its own harness neither reads nor probes the
    // stored defaults.
    let inherits = omitted(&payload["provider"]) && omitted(&payload["llm_profile"]);
    let mut model_settings = if inherits {
        let project_path = payload["project_path"].as_str().unwrap_or(".");
        let defaults = spark_storage::ProjectRegistry::new(&settings.data_dir)
            .project_settings(project_path)
            .and_then(|project| {
                spark_storage::settings::project_model_defaults(&settings, &core, &project)
                    .map_err(|(_, error)| error)
            })
            .map_err(|error| error.to_string())
            .and_then(|defaults| {
                if let Some((ref group, _)) = defaults {
                    crate::config::validate_model_settings_with_profiles_in_work_area(
                        &settings,
                        Some(Path::new(project_path)),
                        &profiles,
                        group,
                    )?;
                }
                Ok(defaults)
            })
            .map_err(|error| error_payload("invalid_configuration", error, false))?;
        let requested = spark_common::settings::ModelSettings::from_json_fields(payload);
        let (models, _) = defaults.ok_or_else(|| {
            error_payload(
                "invalid_configuration",
                requested.missing_harness_or_model_error(),
                false,
            )
        })?;
        payload["provider"] = json!(models.provider);
        payload["llm_profile"] = json!(models.llm_profile);
        if omitted(&payload["model"]) {
            payload["model"] = json!(models.model);
        }
        if omitted(&payload["reasoning_effort"]) {
            payload["reasoning_effort"] = json!(models.reasoning_effort);
        }
        json!(models)
    } else {
        json!({})
    };
    for key in ["provider", "llm_profile", "model", "reasoning_effort"] {
        model_settings[key] = payload[key].clone();
    }
    payload["metadata"]["spark.execution.settings"] = json!({
        "configuration": configuration, "llm_profiles": profiles,
        "model_settings": model_settings
    });
    Ok(())
}

fn client_for_payload(payload: &Value) -> Result<Client, AdapterError> {
    let snapshot = &payload["metadata"]["spark.execution.settings"];
    if let Some(configuration) = snapshot.get("configuration") {
        let configuration: spark_storage::settings::ExecutionConfiguration =
            serde_json::from_value(configuration.clone()).map_err(|_| {
                AdapterError::new(
                    unified_llm_adapter::AdapterErrorKind::Configuration,
                    "Invalid captured execution configuration.",
                )
            })?;
        let profiles = snapshot
            .get("llm_profiles")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let profiles = serde_json::from_value(profiles).map_err(|_| {
            AdapterError::new(
                unified_llm_adapter::AdapterErrorKind::Configuration,
                "Invalid captured profiles.",
            )
        })?;
        let env = spark_common::paths::utf8_env_vars();
        return Client::from_env_map(&configuration.providers.execution_environment(&env), None)
            .and_then(|client| client.with_profile_definitions(profiles, &env))
            .and_then(|client| client.with_default_provider(None));
    }
    if let Some(config_dir) = payload
        .get("metadata")
        .and_then(|metadata| metadata.get("spark.config_dir"))
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
    {
        return Client::from_env_and_profiles(Path::new(config_dir), None);
    }
    Client::from_env_with_default(None)
}

fn adapter_error_payload(error: AdapterError) -> Value {
    error_payload(
        error.kind.spec_error_name(),
        format!("{}: {}", error.kind.spec_error_name(), error.message),
        error.retryable,
    )
}

fn error_payload(kind: impl Into<String>, message: impl Into<String>, retryable: bool) -> Value {
    json!({
        "kind": kind.into(),
        "message": message.into(),
        "retryable": retryable,
    })
}

fn print_json(value: &Value) {
    let mut stdout = io::stdout().lock();
    let _ = serde_json::to_writer(&mut stdout, value);
    let _ = stdout.write_all(b"\n");
}

#[cfg(test)]
mod settings_tests {
    use super::*;

    /// A project's private model defaults, as its registry row stores them.
    fn store_project_models(home: &std::path::Path, project: &str, models: &str) {
        let registry = spark_storage::ProjectRegistry::new(home);
        registry.register_project(project).unwrap();
        // `key='value'` lines, as the workspace TOML cases spell them.
        let value: serde_json::Map<String, Value> = models
            .lines()
            .map(|line| {
                let (key, value) = line.split_once('=').unwrap();
                (key.to_string(), json!(value.trim_matches('\'')))
            })
            .collect();
        let value = Value::Object(value);
        let revision = registry.project_settings(project).unwrap().revision;
        registry
            .update_project_model_settings(project, &revision, Some(&value))
            .unwrap();
    }

    /// Invalid or unreachable stored defaults fail the turns that inherit
    /// them, and never a turn that selects its own harness.
    #[test]
    fn file_edited_defaults_fail_at_agent_boundaries_before_execution() {
        const OFFLINE_ACP: &str = "provider='acp:offline'\n[agents.acp_harnesses.offline]\nname='Offline'\nexecutable='/nonexistent/acp-agent'";
        for scope in ["workspace", "project"] {
            for group in [
                "provider='nonexistent-provider'",
                "provider='openai'\nmodel='claude-sonnet-4-5'",
                "provider='codex'\nthinking='invalid'",
                "llm_profile='missing'",
                "provider='openai_compatible'",
                OFFLINE_ACP,
            ] {
                if scope == "project" && group == OFFLINE_ACP {
                    continue;
                }
                let home = tempfile::tempdir().unwrap();
                let config = home.path().join("config");
                let project = home.path().join("project");
                if scope == "workspace" {
                    let path = config.join("spark.toml");
                    std::fs::create_dir_all(&config).unwrap();
                    std::fs::write(&path, format!("[models]\n{group}\n")).unwrap();
                } else {
                    store_project_models(home.path(), project.to_str().unwrap(), group);
                }
                let payload =
                    json!({"project_path":project, "metadata":{"spark.config_dir":config}});
                for result in [run_agent_turn(payload.clone()), run_codergen(payload)] {
                    let error = result.unwrap_err();
                    assert_eq!(
                        error["kind"], "invalid_configuration",
                        "{scope}: {group}: {error}"
                    );
                }
                // A workspace document that fails to read fails every turn.
                if scope == "project" || group == OFFLINE_ACP {
                    let mut explicit = json!({"project_path":project, "provider":"codex",
                        "model":"explicit-model", "metadata":{"spark.config_dir":config}});
                    capture_configuration(&mut explicit)
                        .unwrap_or_else(|error| panic!("{scope}: {group}: {error}"));
                    assert_eq!(explicit["provider"], "codex");
                }
            }
        }
    }

    #[test]
    fn serialized_boundary_captures_current_settings_and_preserves_existing_captures() {
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join("config");
        std::fs::create_dir_all(&config).unwrap();
        let path = config.join("spark.toml");
        std::fs::write(&path, "[models]\nprovider='openai_compatible'\nmodel='first'\n[providers.openai_compatible]\nbase_url='http://localhost:1'\n[agents]\nmax_turns=3\n").unwrap();
        let mut first =
            json!({"project_path": home.path(), "metadata": {"spark.config_dir": config}});
        capture_configuration(&mut first).unwrap();
        assert_eq!(first["model"], "first");
        assert_eq!(
            first["metadata"]["spark.execution.settings"]["configuration"]["agents"]["max_turns"],
            3
        );
        std::fs::write(
            &path,
            "[models]\nprovider='openai_compatible'\nmodel='second'\n[agents]\nmax_turns=9\n",
        )
        .unwrap();
        capture_configuration(&mut first).unwrap();
        assert_eq!(first["model"], "first");
        let mut next =
            json!({"project_path": home.path(), "metadata": {"spark.config_dir": config}});
        capture_configuration(&mut next).unwrap();
        assert_eq!(next["model"], "second");
        assert_eq!(
            next["metadata"]["spark.execution.settings"]["configuration"]["agents"]["max_turns"],
            9
        );
        store_project_models(
            home.path(),
            home.path().to_str().unwrap(),
            "provider='codex'\nmodel='project-model'",
        );
        let mut inherited =
            json!({"project_path":home.path(), "metadata":{"spark.config_dir":config}});
        capture_configuration(&mut inherited).unwrap();
        assert_eq!(inherited["provider"], "codex");
        assert_eq!(inherited["model"], "project-model");
        let mut explicit = json!({"project_path":home.path(), "provider":"anthropic", "model":"explicit-model", "metadata":{"spark.config_dir":config}});
        capture_configuration(&mut explicit).unwrap();
        assert_eq!(explicit["provider"], "anthropic");
        assert_eq!(explicit["model"], "explicit-model");
        capture_configuration(&mut next).unwrap();
        assert_eq!(next["model"], "second");
        assert!(capture_configuration(&mut json!({"metadata": "invalid"})).is_err());
    }

    #[test]
    fn missing_harness_reports_no_harness_for_any_model_field_and_no_model_when_empty() {
        use spark_common::settings::{NO_HARNESS_SELECTED_ERROR, NO_MODEL_SELECTED_ERROR};

        let home = tempfile::tempdir().unwrap();
        let config = home.path().join("config");
        std::fs::create_dir_all(&config).unwrap();

        for (label, extra) in [
            ("model", json!({"model": "gpt-5.4"})),
            ("reasoning_effort", json!({"reasoning_effort": "high"})),
            ("thinking", json!({"thinking": "adaptive"})),
            (
                "thinking_budget_tokens",
                json!({"thinking_budget_tokens": 2048}),
            ),
            ("reasoning_mode", json!({"reasoning_mode": "pro"})),
            ("reasoning_summary", json!({"reasoning_summary": "concise"})),
            (
                "session_config",
                json!({"session_config": {"mode": "fast"}}),
            ),
        ] {
            let mut payload =
                json!({"project_path": home.path(), "metadata": {"spark.config_dir": config}});
            for (k, v) in extra.as_object().unwrap() {
                payload[k] = v.clone();
            }
            let error = capture_configuration(&mut payload).unwrap_err();
            assert_eq!(error["kind"], "invalid_configuration", "{label}: {error}");
            assert_eq!(
                error["message"], NO_HARNESS_SELECTED_ERROR,
                "{label}: {error}"
            );
        }

        let mut empty =
            json!({"project_path": home.path(), "metadata": {"spark.config_dir": config}});
        let error = capture_configuration(&mut empty).unwrap_err();
        assert_eq!(error["kind"], "invalid_configuration", "{error}");
        assert_eq!(error["message"], NO_MODEL_SELECTED_ERROR, "{error}");
    }
}
