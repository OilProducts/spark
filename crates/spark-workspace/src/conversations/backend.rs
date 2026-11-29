//! The environment-configured agent turn backend and its execution settings snapshot.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{json, Value};
use spark_agent_adapter::{
    AgentError, AgentRequestUserInputAnswerRequest, AgentTurnBackend, AgentTurnEventSink,
    AgentTurnOutput, AgentTurnRequest, RustLlmAgentTurnBackend,
};
use spark_common::agent_settings::HarnessIdentity;
use spark_common::segments::non_empty_string;
use spark_common::settings::{ModelSettings, SparkSettings};

use crate::errors::{WorkspaceError, WorkspaceResult};

/// The `spark.execution.settings` snapshot a model call resolves credentials,
/// profiles and reasoning controls from, plus the selected profile.
pub(crate) fn capture_execution_settings(
    settings: &SparkSettings,
    effective: &ModelSettings,
) -> WorkspaceResult<(Value, Option<unified_llm_adapter::LlmProfile>)> {
    // One read of the installation document keeps the snapshot coherent.
    let core =
        spark_storage::settings::read_settings_document(&settings.config_dir.join("spark.toml"))?;
    let profile_definitions = unified_llm_adapter::profiles::parse_llm_profiles(&core.values);
    let profile_contents = effective
        .llm_profile
        .as_deref()
        .map(|id| {
            profile_definitions
                .as_ref()
                .ok()
                .and_then(|profiles| profiles.get(id.trim()).cloned())
                .ok_or_else(|| {
                    WorkspaceError::Validation("Unable to load selected LLM profile.".into())
                })
        })
        .transpose()?;
    let mut configuration = spark_storage::settings::execution_configuration(
        &settings.config_dir,
        &core,
        &spark_common::paths::ProcessEnvironment,
    )?;
    configuration.retain_startup_settings(settings);
    spark_agent_adapter::config::capture_native_binaries(&mut configuration.agents);
    if let Some(HarnessIdentity::Acp(id)) = effective
        .provider
        .as_deref()
        .and_then(|provider| HarnessIdentity::parse(provider).ok())
        .flatten()
    {
        if let Some(misconfigured) = configuration.misconfigured_acp_harnesses.get(&id) {
            return Err(WorkspaceError::Validation(format!(
                "ACP harness {} (acp:{id}) is misconfigured: {} Fix or remove it in Settings > Models & accounts > Agent harnesses.",
                misconfigured.name, misconfigured.error
            )));
        }
        if !configuration.agents.acp_harnesses.contains_key(&id) {
            return Err(WorkspaceError::Validation(format!(
                "ACP harness {id} is not registered in the agents settings."
            )));
        }
    }
    configuration.agents.redact_acp_env();
    let profile_definitions = profile_definitions.map_err(|_| {
        WorkspaceError::Validation(
            "Unable to load LLM profiles; check [llm_profiles] in spark.toml.".into(),
        )
    })?;
    Ok((
        json!({"configuration": configuration, "llm_profiles": profile_definitions, "model_settings": effective, "llm_profile": profile_contents}),
        profile_contents,
    ))
}

#[derive(Clone)]
pub(crate) struct EnvironmentAgentTurnBackend {
    config_dir: PathBuf,
}

impl EnvironmentAgentTurnBackend {
    pub(crate) fn new(config_dir: PathBuf) -> Self {
        Self { config_dir }
    }
    pub(crate) fn client_for_execution(
        &self,
        metadata: &BTreeMap<String, Value>,
        environment: &BTreeMap<String, String>,
    ) -> Result<unified_llm_adapter::Client, AgentError> {
        if let Some(snapshot) = metadata.get("spark.execution.settings") {
            let profile: Option<unified_llm_adapter::LlmProfile> =
                serde_json::from_value(snapshot["llm_profile"].clone()).map_err(|_| {
                    AgentError {
                        message: "Invalid captured LLM profile.".into(),
                        retryable: false,
                        raw: None,
                    }
                })?;
            let profiles = if let Some(profiles) = snapshot.get("llm_profiles") {
                serde_json::from_value(profiles.clone()).map_err(|_| AgentError {
                    message: "Invalid captured LLM profiles.".into(),
                    retryable: false,
                    raw: None,
                })?
            } else {
                profile
                    .into_iter()
                    .map(|profile| (profile.id.clone(), profile))
                    .collect()
            };
            let credential_environment = environment.clone();
            let env = if let Some(configuration) = snapshot.get("configuration") {
                let configuration: spark_storage::settings::ExecutionConfiguration =
                    serde_json::from_value(configuration.clone()).map_err(|_| AgentError {
                        message: "Invalid captured execution configuration.".into(),
                        retryable: false,
                        raw: None,
                    })?;
                configuration
                    .providers
                    .execution_environment(&credential_environment)
            } else {
                credential_environment.clone()
            };
            unified_llm_adapter::Client::from_env_map(&env, None)
                .and_then(|client| {
                    client.with_profile_definitions(profiles, &credential_environment)
                })
                .and_then(|client| client.with_default_provider(None))
        } else {
            unified_llm_adapter::Client::from_env_map_and_profiles(
                environment,
                &self.config_dir,
                None,
            )
        }
        .map_err(adapter_error_to_agent_error)
    }
}

impl AgentTurnBackend for EnvironmentAgentTurnBackend {
    fn interrupt_turn(&self, project_path: &str, conversation_id: &str) -> bool {
        RustLlmAgentTurnBackend::new(unified_llm_adapter::Client::new())
            .interrupt_turn(project_path, conversation_id)
    }

    fn close_session(&self, project_path: &str, conversation_id: &str) {
        RustLlmAgentTurnBackend::new(unified_llm_adapter::Client::new())
            .close_session(project_path, conversation_id);
    }

    fn has_pending_acp_continuation(&self, project_path: &str, conversation_id: &str) -> bool {
        RustLlmAgentTurnBackend::new(unified_llm_adapter::Client::new())
            .has_pending_acp_continuation(project_path, conversation_id)
    }

    fn run_acp_continuation(
        &self,
        project_path: &str,
        conversation_id: &str,
        event_sink: Option<AgentTurnEventSink>,
    ) -> Result<Option<AgentTurnOutput>, AgentError> {
        RustLlmAgentTurnBackend::new(unified_llm_adapter::Client::new()).run_acp_continuation(
            project_path,
            conversation_id,
            event_sink,
        )
    }

    fn send_message(
        &self,
        project_path: &str,
        conversation_id: &str,
        message_id: &str,
        message: &str,
    ) -> bool {
        RustLlmAgentTurnBackend::new(unified_llm_adapter::Client::new()).send_message(
            project_path,
            conversation_id,
            message_id,
            message,
        )
    }

    fn run_turn(&self, request: AgentTurnRequest) -> Result<AgentTurnOutput, AgentError> {
        self.run_turn_with_event_sink(request, None)
    }

    fn run_turn_with_event_sink(
        &self,
        request: AgentTurnRequest,
        event_sink: Option<AgentTurnEventSink>,
    ) -> Result<AgentTurnOutput, AgentError> {
        let client =
            self.client_for_execution(&request.metadata, &spark_common::paths::utf8_env_vars())?;
        RustLlmAgentTurnBackend::new(client).run_turn_with_event_sink(request, event_sink)
    }

    fn answer_request_user_input(
        &self,
        request: AgentRequestUserInputAnswerRequest,
    ) -> Result<AgentTurnOutput, AgentError> {
        let client =
            self.client_for_execution(&request.metadata, &spark_common::paths::utf8_env_vars())?;
        RustLlmAgentTurnBackend::new(client).answer_request_user_input(request)
    }
}

pub(super) fn default_agent_turn_backend(settings: &SparkSettings) -> Arc<dyn AgentTurnBackend> {
    Arc::new(EnvironmentAgentTurnBackend::new(
        settings.config_dir.clone(),
    ))
}

fn adapter_error_to_agent_error(error: unified_llm_adapter::AdapterError) -> AgentError {
    AgentError {
        message: error.to_string(),
        retryable: error.retryable,
        raw: serde_json::to_value(error).ok(),
    }
}

pub(super) fn agent_turn_backend_error(error: AgentError) -> WorkspaceError {
    let message =
        non_empty_string(&error.message).unwrap_or_else(|| "Agent turn failed.".to_string());
    if error.retryable {
        WorkspaceError::ServiceUnavailable(message)
    } else {
        WorkspaceError::Internal(message)
    }
}

#[cfg(test)]
mod captured_credential_tests {
    use super::*;

    #[test]
    fn provider_aliases_do_not_supply_credentials_to_unrelated_profile_references() {
        let backend = EnvironmentAgentTurnBackend::new(PathBuf::from("/unused-captured-config"));
        let metadata = BTreeMap::from([(
            "spark.execution.settings".into(),
            json!({
                "configuration": {"providers": {"openai": {"api_key_env": "TEAM_KEY", "base_url": "http://localhost:1"}}, "agents": {}},
                "llm_profile": null,
                "llm_profiles": {"separate": {"id": "separate", "provider": "openai_compatible", "base_url": "http://localhost:1", "models": ["test-model"], "api_key_env": "OPENAI_API_KEY"}}
            }),
        )]);
        let client = backend
            .client_for_execution(
                &metadata,
                &BTreeMap::from([("TEAM_KEY".into(), "NEVER_EXPOSE_THIS_VALUE".into())]),
            )
            .unwrap();
        let error = client
            .complete(unified_llm_adapter::Request {
                provider: Some("separate".into()),
                model: "test-model".into(),
                messages: vec![unified_llm_adapter::Message::user("test")],
                ..Default::default()
            })
            .unwrap_err();
        assert_eq!(
            error.kind,
            unified_llm_adapter::AdapterErrorKind::Configuration
        );
        assert!(error.message.contains("OPENAI_API_KEY"));
        assert!(!error.message.contains("NEVER_EXPOSE_THIS_VALUE"));
    }
}
