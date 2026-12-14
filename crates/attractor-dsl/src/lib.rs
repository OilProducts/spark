#![forbid(unsafe_code)]

//! Flow source helpers for Spark flow directories and flow definitions.

mod flow_files;
mod flow_sources;
mod transforms;
mod validation;

pub use attractor_core::{
    DotAttribute, DotEdge, DotGraph, DotNode, DotScopeDefaults, DotValue, DotValueType,
    FlowDefinition, FlowDefinitionError, FlowDiagnostic,
};
pub use flow_files::{
    assemble_flow_files, flow_file_list, in_flow_dir, load_flow, parse_flow_file,
    parse_model_profile, parse_role, read_flow_dir, read_flow_dir_texts, render_flow_files,
    resolve_flow_references, write_flow_dir, write_flow_files, FlowFileText, LoadedFlow,
    ModelProfile, Role, RoleBudget, FLOW_FILE, RESERVED_FILES,
};
pub use flow_sources::{
    flow_diagnostics_payload, flow_preview_graph, flow_preview_payload, flow_ref_name,
    flow_validation_error_payload, normalize_flow_name, validate_flow_children,
    validate_flow_definition, validated_flow, FlowManifest, FlowRoots, FlowSourceError,
    NamedFlowSource, ResolvedFlowDir, BUNDLED_LAYER, ORG_LAYER, USER_LAYER,
};
pub use transforms::{
    apply_graph_transforms, build_transform_pipeline, GoalVariableTransform, GraphTransform,
    ReasoningDefaultsTransform, TransformPipeline,
};
pub use validation::{validate_graph, Diagnostic, DiagnosticSeverity};
