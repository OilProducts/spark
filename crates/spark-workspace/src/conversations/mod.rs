//! The workspace conversation service: chats, their turns, and the flow runs they launch.

mod attention;
mod backend;
mod execution;
mod flow_requests;
mod frame;
mod history;
mod launch;
mod model_settings;
mod paths;
mod questions;
mod recovery;
mod snapshot;
mod titles;
mod turns;
mod types;

pub(crate) use backend::capture_execution_settings;
pub(crate) use frame::{
    peer_messaging_instructions, playbook_instructions, project_storage_instructions,
    run_question_instructions, spark_control_surface,
};
pub(crate) use paths::absolute_path_string;
pub(crate) use turns::InboxDelivery;
pub use types::{
    ConversationCreateResponse, ConversationDeleteResponse,
    ConversationRequestUserInputAnswerRequest, ConversationSettingsUpdate, ConversationSummary,
    ConversationTurnRequest, CreateConversationRequest, FlowRunRequestCreateByHandleRequest,
    FlowRunRequestReviewRequest, MutationAck, PreparedConversationTurn, RunContinueRequest,
    RunLaunchRequest, RunRetryRequest, StandingRoleSummary, TurnAcceptance,
};

use std::sync::Arc;

use attractor_api::RuntimeHandlerRunnerFactory;
use spark_agent_adapter::AgentTurnBackend;
use spark_common::settings::SparkSettings;
use spark_storage::{ConversationRepository, ConversationStore};

use backend::default_agent_turn_backend;

#[derive(Clone)]
pub struct WorkspaceConversationService {
    settings: SparkSettings,
    store: Arc<ConversationStore>,
    runtime_handler_runner_factory: RuntimeHandlerRunnerFactory,
    agent_turn_backend: Arc<dyn AgentTurnBackend>,
    run_event_observer: Option<attractor_runtime::RunEventObserver>,
    live_publisher: Option<Arc<dyn Fn(crate::live::LiveEnvelope) + Send + Sync>>,
}

impl WorkspaceConversationService {
    pub fn new(settings: SparkSettings, store: Arc<ConversationStore>) -> Self {
        Self::new_with_runtime_handler_runner_factory(
            settings,
            store,
            attractor_api::default_runtime_handler_runner_factory(),
        )
    }

    pub fn default_agent_turn_backend(settings: &SparkSettings) -> Arc<dyn AgentTurnBackend> {
        default_agent_turn_backend(settings)
    }

    pub fn new_with_runtime_handler_runner_factory(
        settings: SparkSettings,
        store: Arc<ConversationStore>,
        runtime_handler_runner_factory: RuntimeHandlerRunnerFactory,
    ) -> Self {
        let agent_turn_backend = default_agent_turn_backend(&settings);
        Self::new_with_runtime_handler_runner_factory_and_agent_turn_backend(
            settings,
            store,
            runtime_handler_runner_factory,
            agent_turn_backend,
        )
    }

    pub fn new_with_agent_turn_backend(
        settings: SparkSettings,
        store: Arc<ConversationStore>,
        agent_turn_backend: Arc<dyn AgentTurnBackend>,
    ) -> Self {
        Self::new_with_runtime_handler_runner_factory_and_agent_turn_backend(
            settings,
            store,
            attractor_api::default_runtime_handler_runner_factory(),
            agent_turn_backend,
        )
    }

    pub fn new_with_runtime_handler_runner_factory_and_agent_turn_backend(
        settings: SparkSettings,
        store: Arc<ConversationStore>,
        runtime_handler_runner_factory: RuntimeHandlerRunnerFactory,
        agent_turn_backend: Arc<dyn AgentTurnBackend>,
    ) -> Self {
        Self {
            settings,
            store,
            runtime_handler_runner_factory,
            agent_turn_backend,
            run_event_observer: None,
            live_publisher: None,
        }
    }

    /// Publishes changes this service makes outside a request, such as a
    /// generated title, to live clients.
    pub fn with_live_publisher(
        mut self,
        publisher: Arc<dyn Fn(crate::live::LiveEnvelope) + Send + Sync>,
    ) -> Self {
        self.live_publisher = Some(publisher);
        self
    }

    pub fn with_run_event_observer(
        mut self,
        observer: attractor_runtime::RunEventObserver,
    ) -> Self {
        self.run_event_observer = Some(observer);
        self
    }

    pub(crate) fn repository(&self) -> ConversationRepository {
        ConversationRepository::new(self.store.clone())
    }

    pub fn settings(&self) -> &SparkSettings {
        &self.settings
    }

    /// The app's conversation store this service writes through.
    pub fn store(&self) -> &Arc<ConversationStore> {
        &self.store
    }

    pub(crate) fn runtime_api_service(&self) -> attractor_api::AttractorApiService {
        let service = attractor_api::AttractorApiService::new_with_runtime_handler_runner_factory(
            self.settings.clone(),
            self.runtime_handler_runner_factory.clone(),
        );
        match &self.run_event_observer {
            Some(observer) => service.with_run_event_observer(observer.clone()),
            None => service,
        }
    }
}
