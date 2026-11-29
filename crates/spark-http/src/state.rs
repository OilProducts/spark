//! The state every route extracts from, and the slices handlers take of it.

use std::sync::{Arc, Mutex};

use axum::extract::FromRef;
use spark_agent_adapter::AgentTurnBackend;
use spark_common::settings::SparkSettings;

use crate::background::TriggerSourceLoop;
use crate::codex_auth;
use crate::live_hub::WorkspaceLiveHub;
use crate::run_events::RunEventPublisher;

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
    pub(crate) run_event_observer: RunEventObserverHandle,
    #[allow(dead_code)]
    pub(crate) trigger_source_loop: Option<Arc<TriggerSourceLoop>>,
    #[allow(dead_code)]
    pub(crate) run_event_publisher: Option<Arc<RunEventPublisher>>,
}

/// The app-wide run-event observer handed to every execution surface; fires
/// into the coalescing publisher so background runs stream live updates.
#[derive(Clone, Default)]
pub(crate) struct RunEventObserverHandle(pub(crate) Option<attractor_api::RunEventObserver>);

impl FromRef<HttpAppState> for RunEventObserverHandle {
    fn from_ref(input: &HttpAppState) -> Self {
        input.run_event_observer.clone()
    }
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
        self.trigger_source_loop = TriggerSourceLoop::spawn(
            self.settings.clone(),
            self.live_hub.clone(),
            self.run_event_observer.clone(),
        );
        self
    }
}
