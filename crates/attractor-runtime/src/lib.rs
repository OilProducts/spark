#![forbid(unsafe_code)]

//! Durable Attractor runtime storage for run records, events, journals,
//! checkpoints, manifests, artifacts, and result files.

pub mod agent_settings;
pub mod artifacts;
pub mod checkpoints;
pub mod clarification;
pub mod codergen;
pub mod context;
pub mod controls;
pub mod error;
pub mod events;
pub mod executor;
pub mod flow_runtime;
pub mod handlers;
pub mod journals;
mod manager_loop;
pub mod paths;
pub mod records;
pub mod results;
pub mod retry;
pub mod routing;
pub mod store;
pub mod terminal;
pub mod usage;

pub use artifacts::{
    append_tool_hook_failure, artifact_media_type, copy_tool_artifact_matches, ensure_run_layout,
    list_artifacts, write_node_artifacts, write_tool_output_log, write_tool_text_artifact,
    NodeArtifacts, ToolHookFailureRecord,
};
pub use checkpoints::{normalize_checkpoint_for_write, read_checkpoint, save_checkpoint};
pub use codergen::{codergen_outcome, RuntimeCodergen};
pub use context::{
    apply_outcome_context_updates, checkpoint_from_context, clear_runtime_retry_context,
    initialize_runtime_context, seed_builtin_context, set_runtime_retry_context, CURRENT_NODE_KEY,
    DEFAULT_MAX_RETRIES_KEY, INTERNAL_PIPELINE_RETRY_RUN_ID_KEY, NODE_OUTCOMES_KEY,
    PROJECT_WORK_DIR_ENV, PROJECT_WORK_DIR_KEY, RUNTIME_RETRY_ATTEMPT_KEY,
    RUNTIME_RETRY_FAILURE_REASON_KEY, RUNTIME_RETRY_MAX_ATTEMPTS_KEY, RUNTIME_RETRY_NODE_ID_KEY,
    RUNTIME_SESSIONS_KEY,
};
pub use controls::disk_execution_control;
pub use controls::{
    ContinueRunRequest, ContinueRunStarted, ControlResult, RetryRunPrepared, RuntimeControlError,
    RuntimeControlStatus, RuntimeControls,
};
pub use error::{Result, RuntimeStorageError};
pub use events::{
    append_event, cancel_requested_event, checkpoint_saved_event,
    child_intervention_requested_event, child_invocation_reset_event, child_run_completed_event,
    child_run_started_event, cleanup_error_event, human_gate_answered_event,
    human_gate_pending_event, human_intervention_requested_event, interview_completed_event,
    interview_started_event, lifecycle_event, log_event, parallel_branch_completed_event,
    parallel_branch_node_completed_event, parallel_branch_node_started_event,
    parallel_branch_started_event, parallel_completed_event, parallel_started_event,
    pipeline_completed_event_with_reasons, pipeline_failed_event, pipeline_retry_started_event,
    pipeline_started_event, read_raw_events, recovery_decision_required_event, run_metadata_event,
    run_metadata_event_with_graph_paths, runtime_status_event, stage_completed_event,
    stage_failed_event, stage_retrying_event, stage_started_event, stage_started_event_for_attempt,
    stage_transition_event, utc_timestamp,
};
pub use executor::{
    durable_outcome, prepare_fresh_run, ExecuteRunRequest, ExecutionControlAction, ExecutionStart,
    NodeExecutionRequest, NodeExecutor, PipelineExecutionResult, PipelineExecutor,
    RuntimeNodeError,
};
pub use handlers::{
    execution_transcript_finished_event, execution_transcript_started_event,
    execution_transcript_stream_event, fork_branch_requiring_recovery_decision,
    ChildInterventionRequest, ChildInterventionResult, ChildRunRequest, ChildRunResult,
    ExecutionTranscriptDriver, HandlerRuntime, HumanAnswer, HumanOption, HumanQuestion,
    Interviewer, QueueInterviewer, RuntimeHandlerFn, RuntimeHandlerRunner, TransientEventPublisher,
    EXEC_TRANSCRIPT_EVENT_TYPE, HANDLER_CODERGEN, HANDLER_EXIT, HANDLER_FAN_IN,
    HANDLER_MANAGER_LOOP, HANDLER_MAP, HANDLER_PARALLEL, HANDLER_START, HANDLER_SWITCH,
    HANDLER_TOOL, HANDLER_WAIT_HUMAN,
};
pub use journals::{journal_entries_from_events, journal_entry_from_event};
pub use paths::RunRootPaths;
pub use records::{
    mark_record_cancel_requested, mark_record_canceled, mark_record_retry_started,
    normalize_run_status, read_run_record, write_run_record,
};
pub use results::{
    canceled_run_result, failed_run_result, read_materialized_run_result, result_summary_request,
    ResultSummaryAttempt, DEFAULT_RESULT_SUMMARY_PROMPT,
};
pub use retry::{
    max_retries_for_node, retry_policy_for_node, should_retry_attempt, should_retry_outcome,
    BackoffConfig, RetryPolicy, RetryPreset,
};
pub use routing::{
    is_exit_node, outgoing_routing_edges, resolve_start_node, select_transition, Transition,
    NO_MATCHING_ROUTE, VISIT_LIMIT_REACHED,
};
pub use spark_common::project::RunsRoot;
pub use store::{
    execution_conversation_id, CreateRunRequest, NodeExecution, RunArtifactFile, RunBundle,
    RunEventObserver, RunMeta, RunStore, FLOW_FILES_MANIFEST,
};
pub use terminal::{exit_terminal_outcome, TerminalWorkflowOutcome};
