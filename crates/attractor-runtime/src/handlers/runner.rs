//! The handler runner: its configuration, the per-node runtime it hands to
//! handlers, and dispatch by handler type.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use attractor_core::{
    ContextMap, DotAttribute, DotGraph, FailureKind, FlowDefinition, FlowNode, NodeConfig, Outcome,
    RoutingEdge,
};

use super::child_runs::{
    adapter_intervention_request_from_runtime, adapter_intervention_result_to_runtime,
    ChildInterventionRequest, ChildInterventionResult, ChildRunRequest, ChildRunResult,
};
use super::human::{Interviewer, QueueInterviewer};
use super::{
    HANDLER_CODERGEN, HANDLER_EXIT, HANDLER_FAN_IN, HANDLER_MANAGER_LOOP, HANDLER_MAP,
    HANDLER_PARALLEL, HANDLER_START, HANDLER_SWITCH, HANDLER_TOOL, HANDLER_WAIT_HUMAN,
};
use crate::error::Result;
use crate::events::append_event;
use crate::executor::{
    outcome_from_node_error, panic_payload_message, NodeExecutionRequest, NodeExecutor,
    RuntimeNodeError,
};
use crate::paths::RunRootPaths;

pub type RuntimeHandlerFn =
    Box<dyn FnMut(HandlerRuntime) -> std::result::Result<Outcome, RuntimeNodeError> + Send>;

pub type RuntimeThreadSafeHandlerFn =
    dyn Fn(HandlerRuntime) -> std::result::Result<Outcome, RuntimeNodeError> + Send + Sync;

pub type CodergenBackendFactory =
    Arc<dyn Fn() -> Box<dyn spark_agent_adapter::CodergenBackend> + Send + Sync>;
pub type ChildRunLauncher = Arc<dyn Fn(ChildRunRequest) -> ChildRunResult + Send + Sync>;
pub type ChildStatusResolver = Arc<dyn Fn(&str) -> Option<ChildRunResult> + Send + Sync>;
pub type ChildInterventionRequester =
    Arc<dyn Fn(ChildInterventionRequest) -> ChildInterventionResult + Send + Sync>;
pub type TransientEventPublisher = Arc<dyn Fn(&str, &str, serde_json::Value) + Send + Sync>;

#[derive(Clone)]
enum RegisteredRuntimeHandler {
    Serialized(Arc<Mutex<RuntimeHandlerFn>>),
    ThreadSafe(Arc<RuntimeThreadSafeHandlerFn>),
}

impl RegisteredRuntimeHandler {
    fn execute(&self, runtime: HandlerRuntime) -> std::result::Result<Outcome, RuntimeNodeError> {
        match self {
            Self::Serialized(handler) => {
                let mut handler = handler
                    .lock()
                    .map_err(|_| RuntimeNodeError::runtime("custom handler lock poisoned"))?;
                handler(runtime)
            }
            Self::ThreadSafe(handler) => handler(runtime),
        }
    }
}

#[derive(Debug, Clone)]
pub struct HandlerRuntime {
    pub node_id: String,
    pub node: FlowNode,
    pub node_attrs: BTreeMap<String, DotAttribute>,
    pub outgoing_edges: Vec<RoutingEdge>,
    pub prompt: String,
    pub context: ContextMap,
    pub flow: FlowDefinition,
    pub(crate) handler_graph: DotGraph,
    pub logs_root: Option<PathBuf>,
    pub artifacts_root: Option<PathBuf>,
    pub run_workdir: PathBuf,
    pub project_path: String,
    pub run_id: String,
    pub stage_index: u64,
    pub attempt: u64,
    pub run_paths: Option<RunRootPaths>,
    /// What each agent node of the run executes with, resolved at launch.
    pub agent_settings: BTreeMap<String, attractor_core::AgentSettings>,
    /// Set by the owning fork when this node runs in a branch: raised when
    /// the fork stops its remaining branches.
    pub cancel: Option<Arc<AtomicBool>>,
    /// Raised when this invocation was actually interrupted by its fork's
    /// cancellation or the run's, so its error is the cancellation and not
    /// an execution error of its own.
    pub interrupted: Arc<AtomicBool>,
}

impl HandlerRuntime {
    pub(super) fn from_request(request: NodeExecutionRequest) -> Self {
        let logs_root = request
            .run_paths
            .as_ref()
            .map(crate::paths::RunRootPaths::logs_dir);
        let artifacts_root = request
            .run_paths
            .as_ref()
            .map(crate::paths::RunRootPaths::artifacts_dir);
        Self {
            node_id: request.node_id,
            node: request.node,
            node_attrs: request.node_attrs,
            outgoing_edges: request.outgoing_edges,
            prompt: request.prompt,
            context: request.context,
            handler_graph: crate::flow_runtime::flow_graph_for_handler_compat(&request.flow),
            flow: request.flow,
            logs_root,
            artifacts_root,
            run_workdir: request.run_workdir,
            project_path: request.project_path,
            run_id: request.run_id,
            stage_index: request.stage_index,
            attempt: request.attempt,
            run_paths: request.run_paths,
            agent_settings: request.agent_settings,
            cancel: None,
            interrupted: Arc::new(AtomicBool::new(false)),
        }
    }

    pub(super) fn canceled_by_owner(&self) -> bool {
        self.cancel
            .as_ref()
            .is_some_and(|cancel| cancel.load(Ordering::SeqCst))
    }

    /// Whether the owning fork or the user asked this invocation to stop.
    /// This is not evidence it was interrupted: work it merely observes, such
    /// as a child run, can still end on its own account.
    pub(crate) fn stop_signaled(&self) -> bool {
        self.canceled_by_owner()
            || self
                .run_paths
                .as_ref()
                .is_some_and(|paths| run_record_cancel_requested(paths))
    }

    /// For a caller that stops its work when told to: a positive answer marks
    /// the invocation interrupted.
    pub(crate) fn stop_requested(&self) -> bool {
        let stop = self.stop_signaled();
        if stop {
            self.interrupted.store(true, Ordering::SeqCst);
        }
        stop
    }
}

#[derive(Clone)]
pub struct RuntimeHandlerRunner {
    custom_handlers: BTreeMap<String, RegisteredRuntimeHandler>,
    pub(super) interviewer: Arc<Mutex<Box<dyn Interviewer + Send>>>,
    pub(super) codergen_backend_factory: Option<CodergenBackendFactory>,
    pub(super) codergen_intervention_broker:
        Option<spark_agent_adapter::CodergenSessionInterventionBroker>,
    event_append_lock: Arc<Mutex<()>>,
    child_run_launcher: Option<ChildRunLauncher>,
    child_status_resolver: Option<ChildStatusResolver>,
    child_intervention_requester: Option<ChildInterventionRequester>,
    pub(super) run_event_observer: Option<crate::store::RunEventObserver>,
    pub(super) external_event_sink:
        Option<Arc<dyn Fn(attractor_core::RawRuntimeEvent) -> Result<()> + Send + Sync>>,
    pub(super) conversation_store: Option<Arc<spark_storage::ConversationStore>>,
    pub(super) transient_event_publisher: Option<TransientEventPublisher>,
    pub(super) human_gate_blocking: bool,
}

impl Default for RuntimeHandlerRunner {
    fn default() -> Self {
        Self::new()
    }
}

impl RuntimeHandlerRunner {
    pub fn new() -> Self {
        Self {
            custom_handlers: BTreeMap::new(),
            interviewer: Arc::new(Mutex::new(Box::<QueueInterviewer>::default())),
            codergen_backend_factory: None,
            codergen_intervention_broker: None,
            event_append_lock: Arc::new(Mutex::new(())),
            child_run_launcher: None,
            child_status_resolver: None,
            child_intervention_requester: None,
            run_event_observer: None,
            external_event_sink: None,
            conversation_store: None,
            transient_event_publisher: None,
            human_gate_blocking: false,
        }
    }

    /// Human gates without a queued answer publish a pending question and
    /// block the (detached) executor thread until the answer route journals
    /// one, honoring persisted cancel requests. Off by default so test
    /// runners keep skip semantics.
    pub fn with_blocking_human_gates(mut self) -> Self {
        self.human_gate_blocking = true;
        self
    }

    pub fn with_run_event_observer(mut self, observer: crate::store::RunEventObserver) -> Self {
        self.run_event_observer = Some(observer);
        self
    }

    pub fn with_external_event_sink(
        mut self,
        sink: impl Fn(attractor_core::RawRuntimeEvent) -> Result<()> + Send + Sync + 'static,
    ) -> Self {
        self.external_event_sink = Some(Arc::new(sink));
        self
    }

    pub fn set_external_event_sink(
        &mut self,
        sink: impl Fn(attractor_core::RawRuntimeEvent) -> Result<()> + Send + Sync + 'static,
    ) {
        self.external_event_sink = Some(Arc::new(sink));
    }

    pub fn with_conversation_store(mut self, store: Arc<spark_storage::ConversationStore>) -> Self {
        self.conversation_store = Some(store);
        self
    }

    pub fn set_conversation_store(&mut self, store: Arc<spark_storage::ConversationStore>) {
        self.conversation_store = Some(store);
    }

    pub fn conversation_store(&self) -> Option<Arc<spark_storage::ConversationStore>> {
        self.conversation_store.clone()
    }

    pub fn with_transient_event_publisher(mut self, publisher: TransientEventPublisher) -> Self {
        self.transient_event_publisher = Some(publisher);
        self
    }

    pub fn set_transient_event_publisher(&mut self, publisher: TransientEventPublisher) {
        self.transient_event_publisher = Some(publisher);
    }

    pub fn transient_event_publisher(&self) -> Option<TransientEventPublisher> {
        self.transient_event_publisher.clone()
    }

    pub fn append_and_notify(
        &self,
        paths: &RunRootPaths,
        event: attractor_core::RawRuntimeEvent,
    ) -> Result<attractor_core::RawRuntimeEvent> {
        let _guard = self.event_append_lock.lock().map_err(|_| {
            crate::error::RuntimeStorageError::io(
                "lock runtime event append",
                paths.events_jsonl(),
                std::io::Error::other("runtime event append lock poisoned"),
            )
        })?;
        let event = append_event(paths, event)?;
        if let Some(observer) = &self.run_event_observer {
            observer(&paths.run_id);
        }
        Ok(event)
    }

    pub fn notify_run_event(&self, run_id: &str) {
        if let Some(observer) = &self.run_event_observer {
            observer(run_id);
        }
    }

    pub(crate) fn run_event_observer(&self) -> Option<crate::store::RunEventObserver> {
        self.run_event_observer.clone()
    }

    pub fn with_interviewer(interviewer: impl Interviewer + Send + 'static) -> Self {
        Self {
            interviewer: Arc::new(Mutex::new(Box::new(interviewer))),
            ..Self::new()
        }
    }

    pub fn with_codergen_backend_factory(
        mut self,
        factory: impl Fn() -> Box<dyn spark_agent_adapter::CodergenBackend> + Send + Sync + 'static,
    ) -> Self {
        self.codergen_backend_factory = Some(Arc::new(factory));
        self.codergen_intervention_broker = None;
        self
    }

    pub fn with_harness_codergen_backend(mut self) -> Self {
        let broker = spark_agent_adapter::CodergenSessionInterventionBroker::shared();
        let factory_broker = broker.clone();
        self.codergen_backend_factory = Some(Arc::new(move || {
            Box::new(
                spark_agent_adapter::RustLlmCodergenBackend::with_intervention_broker(
                    factory_broker.clone(),
                ),
            )
        }));
        self.codergen_intervention_broker = Some(broker);
        self
    }

    pub fn set_codergen_backend_factory(
        &mut self,
        factory: impl Fn() -> Box<dyn spark_agent_adapter::CodergenBackend> + Send + Sync + 'static,
    ) {
        self.codergen_backend_factory = Some(Arc::new(factory));
        self.codergen_intervention_broker = None;
    }

    pub fn with_child_run_launcher(
        mut self,
        launcher: impl Fn(ChildRunRequest) -> ChildRunResult + Send + Sync + 'static,
    ) -> Self {
        self.child_run_launcher = Some(Arc::new(launcher));
        self
    }

    pub fn set_child_run_launcher(
        &mut self,
        launcher: impl Fn(ChildRunRequest) -> ChildRunResult + Send + Sync + 'static,
    ) {
        self.child_run_launcher = Some(Arc::new(launcher));
    }

    pub fn with_child_status_resolver(
        mut self,
        resolver: impl Fn(&str) -> Option<ChildRunResult> + Send + Sync + 'static,
    ) -> Self {
        self.child_status_resolver = Some(Arc::new(resolver));
        self
    }

    pub fn set_child_status_resolver(
        &mut self,
        resolver: impl Fn(&str) -> Option<ChildRunResult> + Send + Sync + 'static,
    ) {
        self.child_status_resolver = Some(Arc::new(resolver));
    }

    pub fn with_child_intervention_requester(
        mut self,
        requester: impl Fn(ChildInterventionRequest) -> ChildInterventionResult + Send + Sync + 'static,
    ) -> Self {
        self.child_intervention_requester = Some(Arc::new(requester));
        self
    }

    pub fn set_child_intervention_requester(
        &mut self,
        requester: impl Fn(ChildInterventionRequest) -> ChildInterventionResult + Send + Sync + 'static,
    ) {
        self.child_intervention_requester = Some(Arc::new(requester));
    }

    pub fn child_run_launcher(&self) -> Option<ChildRunLauncher> {
        self.child_run_launcher.clone()
    }

    pub(crate) fn child_status_resolver(&self) -> Option<ChildStatusResolver> {
        self.child_status_resolver.clone()
    }

    pub(crate) fn child_intervention_requester(&self) -> Option<ChildInterventionRequester> {
        if let Some(requester) = self.child_intervention_requester.clone() {
            return Some(requester);
        }
        let broker = self.codergen_intervention_broker.clone()?;
        Some(Arc::new(move |request| {
            adapter_intervention_result_to_runtime(
                broker
                    .request_child_intervention(adapter_intervention_request_from_runtime(request)),
            )
        }))
    }

    pub fn request_child_intervention(
        &self,
        request: ChildInterventionRequest,
    ) -> ChildInterventionResult {
        if let Some(requester) = self.child_intervention_requester() {
            return requester(request.clone());
        }
        ChildInterventionResult {
            run_id: request.child_run_id,
            status: "rejected".to_string(),
            delivery_mode: "unsupported".to_string(),
            reason: "backend_steering_unsupported".to_string(),
            message: "child intervention requester is unavailable".to_string(),
            target_node_id: request.target_node_id,
        }
    }

    pub fn register_handler_fn(
        &mut self,
        handler_type: impl Into<String>,
        handler: impl FnMut(HandlerRuntime) -> std::result::Result<Outcome, RuntimeNodeError>
            + Send
            + 'static,
    ) {
        self.custom_handlers.insert(
            handler_type.into(),
            RegisteredRuntimeHandler::Serialized(Arc::new(Mutex::new(Box::new(handler)))),
        );
    }

    pub fn register_thread_safe_handler_fn(
        &mut self,
        handler_type: impl Into<String>,
        handler: impl Fn(HandlerRuntime) -> std::result::Result<Outcome, RuntimeNodeError>
            + Send
            + Sync
            + 'static,
    ) {
        self.custom_handlers.insert(
            handler_type.into(),
            RegisteredRuntimeHandler::ThreadSafe(Arc::new(handler)),
        );
    }

    pub fn register_static_handler(&mut self, handler_type: impl Into<String>, outcome: Outcome) {
        self.register_thread_safe_handler_fn(handler_type, move |_runtime| Ok(outcome.clone()));
    }

    pub fn resolve_handler_type(&self, node: &FlowNode) -> String {
        crate::flow_runtime::handler_type_for_node(node).to_string()
    }

    fn execute_request(
        &self,
        request: NodeExecutionRequest,
    ) -> std::result::Result<Outcome, RuntimeNodeError> {
        let runtime = HandlerRuntime::from_request(request);
        self.execute_runtime(runtime)
    }

    pub(super) fn execute_runtime(
        &self,
        runtime: HandlerRuntime,
    ) -> std::result::Result<Outcome, RuntimeNodeError> {
        let handler_type = self.resolve_handler_type(&runtime.node);
        if let Some(handler) = self.custom_handlers.get(&handler_type) {
            return handler.execute(runtime);
        }

        match handler_type.as_str() {
            HANDLER_START => Ok(Outcome::completed(attractor_core::NEXT_DECISION)),
            HANDLER_EXIT => Ok(Outcome::completed("")),
            HANDLER_SWITCH => Ok(execute_switch(&runtime)),
            HANDLER_TOOL => self.execute_tool(runtime),
            HANDLER_WAIT_HUMAN => self.execute_human(runtime),
            HANDLER_PARALLEL => self.execute_parallel(runtime),
            HANDLER_FAN_IN => self.execute_fan_in(runtime),
            HANDLER_CODERGEN => self.execute_codergen(runtime),
            HANDLER_MANAGER_LOOP => crate::manager_loop::execute_manager_loop(self, runtime),
            HANDLER_MAP => self.execute_map(runtime),
            _ => self.execute_codergen(runtime),
        }
    }

    pub(crate) fn emit(
        &self,
        runtime: &HandlerRuntime,
        event: attractor_core::RawRuntimeEvent,
    ) -> Result<()> {
        // A container worker shares the host's run root: journal there so
        // the host sees the event, and forward it so the host is notified.
        let event = match &runtime.run_paths {
            Some(paths) => self.append_and_notify(paths, event)?,
            None => event,
        };
        if let Some(sink) = &self.external_event_sink {
            sink(event)?;
        }
        Ok(())
    }

    pub(crate) fn emit_transcript_event(
        &self,
        runtime: &HandlerRuntime,
        event: attractor_core::RawRuntimeEvent,
    ) -> Result<()> {
        let event = if let Some(paths) = &runtime.run_paths {
            let _guard = self.event_append_lock.lock().map_err(|_| {
                crate::error::RuntimeStorageError::io(
                    "lock runtime event append",
                    paths.events_jsonl(),
                    std::io::Error::new(
                        std::io::ErrorKind::Other,
                        "runtime event append lock poisoned",
                    ),
                )
            })?;
            append_event(paths, event)?
        } else {
            event
        };
        if let Some(sink) = &self.external_event_sink {
            sink(event)?;
        }
        Ok(())
    }
}

impl NodeExecutor for RuntimeHandlerRunner {
    fn execute(
        &mut self,
        request: NodeExecutionRequest,
    ) -> std::result::Result<Outcome, RuntimeNodeError> {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.execute_request(request)
        })) {
            Ok(Ok(outcome)) => Ok(outcome),
            Ok(Err(error)) => Ok(outcome_from_node_error(error)),
            Err(payload) => Ok(Outcome::error(
                FailureKind::Runtime,
                panic_payload_message(payload),
                Some(false),
            )),
        }
    }
}

/// A switch reads its key once and compares exact scalars. A missing key
/// or an unsupported value is an execution error, never `otherwise`.
fn execute_switch(runtime: &HandlerRuntime) -> Outcome {
    let Some(NodeConfig::Switch {
        on,
        cases,
        otherwise,
    }) = runtime.node.config.as_ref()
    else {
        return Outcome::error(
            FailureKind::Runtime,
            "switch node has no switch config",
            Some(false),
        );
    };
    let Some(value) = runtime.context.get(on) else {
        return Outcome::error(
            FailureKind::Contract,
            format!("switch key {on} is missing from the context"),
            Some(false),
        );
    };
    match attractor_core::switch_decision(cases, otherwise, value) {
        Ok(decision) => Outcome {
            notes: format!("{on} = {value}"),
            ..Outcome::completed(decision)
        },
        Err(reason) => Outcome::error(
            FailureKind::Contract,
            format!("switch key {on}: {reason}"),
            Some(false),
        ),
    }
}

pub(super) fn run_record_cancel_requested(paths: &RunRootPaths) -> bool {
    crate::records::read_run_record(paths)
        .ok()
        .flatten()
        .is_some_and(|record| {
            matches!(
                crate::records::normalize_run_status(&record.status).as_str(),
                "cancel_requested" | "canceled"
            )
        })
}
