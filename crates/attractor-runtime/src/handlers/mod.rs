//! Node handlers, by handler type. The runner dispatches each node to the
//! module that owns its type.

mod agent;
mod child_runs;
mod human;
mod map;
mod parallel;
mod runner;
mod shell;
mod tool;
mod transcript;

pub use child_runs::{
    ChildInterventionRequest, ChildInterventionResult, ChildRunRequest, ChildRunResult,
};
pub use human::{HumanAnswer, HumanOption, HumanQuestion, Interviewer, QueueInterviewer};
pub(crate) use parallel::cancel_unsettled_branches;
pub use parallel::fork_branch_requiring_recovery_decision;
pub use runner::{
    ChildInterventionRequester, ChildRunLauncher, ChildStatusResolver, CodergenBackendFactory,
    HandlerRuntime, RuntimeHandlerFn, RuntimeHandlerRunner, RuntimeThreadSafeHandlerFn,
    TransientEventPublisher,
};
pub(crate) use shell::stop_orphaned_tools;
pub use transcript::{
    execution_transcript_finished_event, execution_transcript_started_event,
    execution_transcript_stream_event, ExecutionTranscriptDriver, EXEC_TRANSCRIPT_EVENT_TYPE,
};

pub const HANDLER_START: &str = "start";
pub const HANDLER_EXIT: &str = "exit";
pub const HANDLER_CODERGEN: &str = "codergen";
pub const HANDLER_WAIT_HUMAN: &str = "wait.human";
pub const HANDLER_SWITCH: &str = "switch";
pub const HANDLER_PARALLEL: &str = "parallel";
pub const HANDLER_FAN_IN: &str = "parallel.fan_in";
pub const HANDLER_TOOL: &str = "tool";
pub const HANDLER_MANAGER_LOOP: &str = "stack.manager_loop";
pub const HANDLER_MAP: &str = "map";
