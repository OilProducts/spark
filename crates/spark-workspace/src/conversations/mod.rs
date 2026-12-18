//! The workspace conversation service: chats and their turns.

mod assistant;
mod attention;
mod backend;
mod execution;
mod frame;
mod history;
mod model_settings;
mod paths;
mod questions;
mod snapshot;
mod titles;
mod turns;
mod types;

pub(crate) use backend::capture_execution_settings;
pub(crate) use turns::InboxDelivery;
pub use types::{
    ConversationCreateResponse, ConversationDeleteResponse,
    ConversationRequestUserInputAnswerRequest, ConversationSettingsUpdate, ConversationSummary,
    ConversationTurnRequest, CreateConversationRequest, MutationAck, PreparedConversationTurn,
    TurnAcceptance,
};

use std::sync::Arc;

use spark_agent_adapter::AgentTurnBackend;
use spark_common::settings::SparkSettings;
use spark_storage::{ConversationRepository, ConversationStore};

use backend::default_agent_turn_backend;

#[derive(Clone)]
pub struct WorkspaceConversationService {
    settings: SparkSettings,
    store: Arc<ConversationStore>,
    agent_turn_backend: Arc<dyn AgentTurnBackend>,
    live_publisher: Option<Arc<dyn Fn(crate::live::LiveEnvelope) + Send + Sync>>,
}

impl WorkspaceConversationService {
    pub fn new(settings: SparkSettings, store: Arc<ConversationStore>) -> Self {
        let agent_turn_backend = default_agent_turn_backend(&settings);
        Self::new_with_agent_turn_backend(settings, store, agent_turn_backend)
    }

    pub fn default_agent_turn_backend(settings: &SparkSettings) -> Arc<dyn AgentTurnBackend> {
        default_agent_turn_backend(settings)
    }

    pub fn new_with_agent_turn_backend(
        settings: SparkSettings,
        store: Arc<ConversationStore>,
        agent_turn_backend: Arc<dyn AgentTurnBackend>,
    ) -> Self {
        Self {
            settings,
            store,
            agent_turn_backend,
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
}
