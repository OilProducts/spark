//! The state every route extracts from, and the slices handlers take of it.

use std::sync::{Arc, Mutex};

use axum::extract::FromRef;
use spark_agent_adapter::AgentTurnBackend;
use spark_common::settings::SparkSettings;

use crate::background::TriggerSourceLoop;
use crate::codex_auth;
use crate::lan_share::{LanShareController, LanShareShutdownGuard};
use crate::live_hub::WorkspaceLiveHub;
use crate::run_side_effects::RunSideEffectTask;

#[derive(Clone)]
pub(crate) struct HttpAppState {
    pub(crate) claude_connection:
        Arc<Mutex<spark_agent_adapter::claude_code::auth::ClaudeCodeConnection>>,
    pub(crate) codex_connection: Arc<Mutex<codex_auth::ConnectionState>>,
    pub(crate) settings: Arc<SparkSettings>,
    pub(crate) conversation_store: Arc<spark_storage::ConversationStore>,
    pub(crate) live_hub: Arc<WorkspaceLiveHub>,
    pub(crate) runtime_handler_runner_factory: attractor_api::RuntimeHandlerRunnerFactory,
    pub(crate) agent_turn_backend: Arc<dyn AgentTurnBackend>,
    #[allow(dead_code)]
    pub(crate) trigger_source_loop: Option<Arc<TriggerSourceLoop>>,
    #[allow(dead_code)]
    pub(crate) run_side_effects: Option<Arc<RunSideEffectTask>>,
    pub(crate) lan_share: Arc<LanShareController>,
    #[allow(dead_code)]
    pub(crate) lan_share_guard: Option<Arc<LanShareShutdownGuard>>,
}

impl FromRef<HttpAppState> for Arc<SparkSettings> {
    fn from_ref(input: &HttpAppState) -> Self {
        input.settings.clone()
    }
}

impl FromRef<HttpAppState> for Arc<spark_storage::ConversationStore> {
    fn from_ref(input: &HttpAppState) -> Self {
        input.conversation_store.clone()
    }
}

impl FromRef<HttpAppState> for Arc<WorkspaceLiveHub> {
    fn from_ref(input: &HttpAppState) -> Self {
        input.live_hub.clone()
    }
}

impl FromRef<HttpAppState> for attractor_api::RuntimeHandlerRunnerFactory {
    fn from_ref(input: &HttpAppState) -> Self {
        input.runtime_handler_runner_factory.clone()
    }
}

impl FromRef<HttpAppState> for Arc<dyn AgentTurnBackend> {
    fn from_ref(input: &HttpAppState) -> Self {
        input.agent_turn_backend.clone()
    }
}

impl HttpAppState {
    pub(crate) fn with_trigger_source_loop(mut self) -> Self {
        self.trigger_source_loop =
            TriggerSourceLoop::spawn(self.settings.clone(), self.live_hub.clone());
        self
    }

    pub(crate) fn without_lan_share_guard(&self) -> Self {
        let mut cloned = self.clone();
        cloned.lan_share_guard = None;
        cloned
    }
}
