#![forbid(unsafe_code)]

//! Attractor's HTTP route surface: pipeline launch, inspection, control and
//! flow management over the run store.

mod preview;
mod router;
mod run_registry;
mod runtime_control;
mod service;
mod types;

pub use attractor_dsl::NamedFlowSource;
pub use attractor_runtime::{
    execution_conversation_id, RunEventObserver, RunStore, TransientEventPublisher,
};

pub use preview::{flow_source_error_preview, preview, preview_with_config, preview_with_roots};
pub use router::{
    handle_attractor_request, handle_attractor_request_with_options,
    handle_attractor_request_with_runtime_handler_runner_factory, handle_preview_request,
};
pub use run_registry::run_has_live_executor;
pub use runtime_control::{execution_placement_settings, RuntimeControlService};
pub use service::{
    default_runtime_handler_runner_factory, flow_roots, harness_runtime_handler_runner_factory,
    AttractorApiService, ContainerCommandRunnerFactory, RuntimeHandlerRunnerFactory,
};
pub use types::{
    ContinuePipelineRequest, HumanAnswerRequest, NodeOverride, PipelineMetadataUpdateRequest,
    PipelineStartRequest, PipelineSteerRequest, PreviewRequest, PreviewRouteResponse,
    PreviewServiceConfig, ResolvedContinueFlow, RuntimeRouteResponse, SaveFlowRequest,
};
