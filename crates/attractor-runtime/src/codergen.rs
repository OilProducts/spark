use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use attractor_core::{AgentSettings, ContextMap, DotGraph, Outcome};
use serde_json::Value;
use spark_agent_adapter::{
    CodergenBackend, CodergenError, CodergenExecution, CodergenHandler, CodergenRequest,
    CodergenSession, OwnerClarification,
};
use spark_storage::ConversationStore;

pub struct RuntimeCodergen {
    graph: DotGraph,
    logs_root: Option<PathBuf>,
    handler: CodergenHandler,
    settings: AgentSettings,
    project_path: Option<PathBuf>,
    metadata: BTreeMap<String, Value>,
    session: Option<CodergenSession>,
    owner_clarifications: Vec<OwnerClarification>,
    conversation_store: Option<Arc<ConversationStore>>,
    storage_project_path: Option<String>,
}

impl RuntimeCodergen {
    pub fn simulation(graph: DotGraph, logs_root: Option<PathBuf>) -> Self {
        Self {
            graph,
            logs_root,
            handler: CodergenHandler::simulation(),
            settings: AgentSettings::default(),
            project_path: None,
            metadata: BTreeMap::new(),
            session: None,
            owner_clarifications: Vec::new(),
            conversation_store: None,
            storage_project_path: None,
        }
    }

    pub fn with_backend(
        graph: DotGraph,
        logs_root: Option<PathBuf>,
        backend: impl CodergenBackend + 'static,
    ) -> Self {
        Self {
            graph,
            logs_root,
            handler: CodergenHandler::with_backend(backend),
            settings: AgentSettings::default(),
            project_path: None,
            metadata: BTreeMap::new(),
            session: None,
            owner_clarifications: Vec::new(),
            conversation_store: None,
            storage_project_path: None,
        }
    }

    pub fn with_boxed_backend(
        graph: DotGraph,
        logs_root: Option<PathBuf>,
        backend: Box<dyn CodergenBackend>,
    ) -> Self {
        Self {
            graph,
            logs_root,
            handler: CodergenHandler::with_boxed_backend(backend),
            settings: AgentSettings::default(),
            project_path: None,
            metadata: BTreeMap::new(),
            session: None,
            owner_clarifications: Vec::new(),
            conversation_store: None,
            storage_project_path: None,
        }
    }

    /// The settings the node's run resolved for it at launch.
    pub fn with_agent_settings(mut self, settings: AgentSettings) -> Self {
        self.settings = settings;
        self
    }

    pub fn with_runtime_context(
        mut self,
        project_path: Option<PathBuf>,
        metadata: BTreeMap<String, Value>,
    ) -> Self {
        self.project_path = project_path;
        self.metadata = metadata;
        self
    }

    /// The named session the node continues.
    pub fn with_session(mut self, session: Option<CodergenSession>) -> Self {
        self.session = session;
        self
    }

    /// The run owner's answered clarifications every prompt carries.
    pub fn with_owner_clarifications(mut self, clarifications: Vec<OwnerClarification>) -> Self {
        self.owner_clarifications = clarifications;
        self
    }

    /// Optional SQLite conversation store and normalized project path for live
    /// steering against the execution's `run_node` transcript.
    pub fn with_conversation_store(
        mut self,
        store: Option<Arc<ConversationStore>>,
        storage_project_path: Option<String>,
    ) -> Self {
        self.conversation_store = store;
        self.storage_project_path = storage_project_path;
        self
    }

    pub fn execute(
        &mut self,
        node_id: &str,
        context: ContextMap,
    ) -> Result<CodergenExecution, CodergenError> {
        self.execute_with_event_sink(node_id, context, None)
    }

    pub fn execute_with_event_sink(
        &mut self,
        node_id: &str,
        context: ContextMap,
        event_sink: Option<spark_agent_adapter::CodergenEventSink>,
    ) -> Result<CodergenExecution, CodergenError> {
        let node =
            self.graph.nodes.get(node_id).cloned().ok_or_else(|| {
                CodergenError::Backend(format!("unknown codergen node: {node_id}"))
            })?;
        self.handler.execute_with_event_sink(
            CodergenRequest {
                node_id: node_id.to_string(),
                node,
                graph: self.graph.clone(),
                context,
                logs_root: self.logs_root.clone(),
                settings: self.settings.clone(),
                project_path: self.project_path.clone(),
                metadata: self.metadata.clone(),
                session: self.session.clone(),
                owner_clarifications: self.owner_clarifications.clone(),
                conversation_store: self.conversation_store.clone().map(Into::into),
                storage_project_path: self.storage_project_path.clone(),
            },
            event_sink,
        )
    }
}

pub fn codergen_outcome(execution: CodergenExecution) -> Outcome {
    execution.outcome
}
