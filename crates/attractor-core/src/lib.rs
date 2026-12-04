#![forbid(unsafe_code)]

//! Core Attractor contracts: the flow definition and its runtime graph
//! projection, context and its read/write contracts, conditions, outcomes,
//! and the persisted run records. Flow files, the runtime and the HTTP API
//! live in `attractor-dsl`, `attractor-runtime` and `attractor-api`.

/// Context namespace and launch context boundary.
pub mod context;

/// Runtime condition expression evaluator.
pub mod conditions;

/// Authored context read/write contract boundary.
pub mod context_contracts;

/// Core error types.
pub mod error;

/// FlowDefinition workflow model (JSON interchange; flows are stored as
/// per-node markdown directories by `attractor-dsl`).
pub mod flow_definition;

/// Runtime graph projection and node identifiers.
pub mod graph;

/// Terminal outcome boundary.
pub mod outcomes;

/// Persisted run records, checkpoints, events and results.
pub mod runtime;

pub use conditions::{
    condition_keys, evaluate_condition, normalize_condition_literal, split_condition_clauses,
};
pub use context::{
    apply_launch_context, readable_spark_keys, validate_context_key, validate_launch_context,
    AttractorContext, ContextMap, ContextValue, LaunchContext, ALLOWED_CONTEXT_PREFIXES,
    FLOW_CONTEXT_PREFIX, READABLE_SPARK_KEYS, RUNTIME_LAUNCH_MODEL_KEY,
    RUNTIME_LAUNCH_PROVIDER_KEY, RUNTIME_LAUNCH_REASONING_EFFORT_KEY, RUNTIME_SESSIONS_KEY,
    RUNTIME_UNAVAILABLE_ROUTES_KEY,
};
pub use context_contracts::{
    invalid_context_key_reason, parse_context_read_contract, parse_context_write_contract,
    resolve_context_read_contract, resolve_context_write_contract,
    validate_context_updates_against_contract,
    validate_context_updates_against_contract_with_exemptions, ContextReadContract,
    ContextWriteContract, ContextWriteContractViolation,
};
pub use error::{AttractorCoreError, Result};
pub use flow_definition::{
    decode_case_key, dot_edge, flow_definition_schema_value, is_legacy_routing_field,
    node_attrs_for_handler, normalize_flow_ref, schema_version_diagnostic, switch_decision,
    valid_decision_id, ExecutionConfig, ExitOutcome, ExitResult, FlowDefaults, FlowDefinition,
    FlowDefinitionError, FlowDiagnostic, FlowEdge, FlowEdgeKind, FlowExecutionLock, FlowInput,
    FlowMetadata, FlowNode, FlowRoute, ManagerLoopConfig, MapFailurePolicy, NodeConfig,
    NodeContracts, NodeKind, NodeRuntimeConfig, RecoveryPolicy, RetryConfig, SwitchNumber,
    SwitchScalar, UiConfig, DECISION_ENVELOPE, FLOW_SCHEMA_VERSION, NEXT_DECISION,
};
pub use graph::{
    attr_bool, attr_i64, attr_string, attr_text, dot_value_text, dot_value_to_json,
    node_has_explicit_attr, AttributeMap, AttributeValue, DotAttribute, DotEdge, DotGraph, DotNode,
    DotScopeDefaults, DotValue, DotValueType, EdgeRef, NodeId, RoutingEdge,
};
/// Route maps keep their authored order; dependents name the type through this re-export.
pub use indexmap::IndexMap;
pub use outcomes::{BranchTerminal, FailureKind, Outcome, OutcomeStatus};
pub use runtime::{
    AgentSettings, ArtifactInfo, CheckpointState, JournalEntry, RawRuntimeEvent, RunExecutionLock,
    RunManifest, RunRecord, RunResult, RUN_STATUS_UNREADABLE,
};
