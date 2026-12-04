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

/// The `spark.execution.settings` snapshot a model call resolves agent settings
/// and reasoning controls from.
pub(crate) fn capture_execution_settings(
    settings: &SparkSettings,
    effective: &ModelSettings,
) -> WorkspaceResult<Value> {
    // One read of the installation document keeps the snapshot coherent.
    let core =
        spark_storage::settings::read_settings_document(&settings.config_dir.join("spark.toml"))?;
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
    Ok(json!({"configuration": configuration, "model_settings": effective}))
}

#[derive(Clone)]
pub(crate) struct EnvironmentAgentTurnBackend {
    _config_dir: PathBuf,
}

impl EnvironmentAgentTurnBackend {
    pub(crate) fn new(config_dir: PathBuf) -> Self {
        Self {
            _config_dir: config_dir,
        }
    }
    pub(crate) fn client_for_execution(
        &self,
        metadata: &BTreeMap<String, Value>,
        environment: &BTreeMap<String, String>,
    ) -> Result<unified_llm_adapter::Client, AgentError> {
        if let Some(snapshot) = metadata.get("spark.execution.settings") {
            if let Some(configuration) = snapshot.get("configuration") {
                let _: spark_storage::settings::ExecutionConfiguration =
                    serde_json::from_value(configuration.clone()).map_err(|_| AgentError {
                        message: "Invalid captured execution configuration.".into(),
                        retryable: false,
                        raw: None,
                    })?;
            }
            unified_llm_adapter::Client::from_env_map(environment, None)
                .and_then(|client| client.with_default_provider(None))
        } else {
            unified_llm_adapter::Client::from_env_map(environment, None)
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
