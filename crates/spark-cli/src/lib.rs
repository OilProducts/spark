#![forbid(unsafe_code)]

//! The `spark` command. Each leaf of the clap command tree sends one Spark
//! HTTP request, except `flow validate --dir`, which checks a flow directory
//! locally.

mod cli;
mod client;
mod conversations;
mod delegations;
mod entry;
mod flows;
mod inbox;
mod input;
mod missions;
mod models;
mod output;
mod plan;
mod projects;
mod roles;
mod route;
mod runs;
mod target;
mod triggers;

pub use entry::{
    request_plan_with_args_env_and_stdin, run, run_with_args, run_with_args_and_env,
    run_with_args_env_and_stdin,
};
pub use output::CommandOutput;
pub use plan::{ApiRequestPlan, ConversationAction, Hint, HttpMethod, View};

pub const EXIT_GENERAL_FAILURE: i32 = 1;
pub const EXIT_USAGE_ERROR: i32 = 2;
pub const EXIT_NOT_FOUND: i32 = 3;
pub const DEFAULT_API_BASE_URL: &str = spark_common::source_checkout::DEFAULT_API_BASE_URL;

pub fn http_status_exit_code(status_code: u16) -> i32 {
    if status_code == 404 {
        EXIT_NOT_FOUND
    } else {
        EXIT_GENERAL_FAILURE
    }
}
