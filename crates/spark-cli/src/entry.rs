//! The public entry points: parse, route, resolve the target, then send.

use std::ffi::OsString;

use spark_common::logging::init_spark_logging;
use spark_common::paths::{Environment, ProcessEnvironment};
use spark_common::source_checkout::strip_program_name;
use tracing::Level;

use crate::cli::parse;
use crate::client::execute;
use crate::input::RuntimeStdin;
use crate::output::{self, CommandOutput};
use crate::route::route;
use crate::target::with_target;
use crate::ApiRequestPlan;

/// Runs the `spark` command and writes process output.
pub fn run() -> i32 {
    let _ = init_spark_logging(Level::INFO);
    let args = strip_program_name(std::env::args_os(), "spark");
    let output = run_agent_shell(&args, &ProcessEnvironment, &mut RuntimeStdin::new(None));
    output::write_process_output(&output);
    output.exit_code
}

pub fn run_with_args<I, S>(args: I) -> CommandOutput
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    run_with_args_and_env(args, &ProcessEnvironment)
}

pub fn run_with_args_and_env<I, S, E>(args: I, env: &E) -> CommandOutput
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
    E: Environment,
{
    run_with_args_env_and_stdin(args, env, "")
}

pub fn run_with_args_env_and_stdin<I, S, E>(
    args: I,
    env: &E,
    stdin_text: impl Into<String>,
) -> CommandOutput
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
    E: Environment,
{
    let args = strip_program_name(args, "spark");
    let mut stdin = RuntimeStdin::new(Some(stdin_text.into()));
    run_agent_shell(&args, env, &mut stdin)
}

/// The request a command would send, without sending it.
pub fn request_plan_with_args_env_and_stdin<I, S, E>(
    args: I,
    env: &E,
    stdin_text: impl Into<String>,
) -> Result<ApiRequestPlan, CommandOutput>
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
    E: Environment,
{
    let args = strip_program_name(args, "spark");
    let (names, matches) = parse(&args)?;
    let names = names.iter().map(String::as_str).collect::<Vec<_>>();
    let mut stdin = RuntimeStdin::new(Some(stdin_text.into()));
    let plan = route(&names, &matches, env, &mut stdin)?;
    with_target(plan, &names, &matches, env)
}

fn run_agent_shell(
    args: &[String],
    env: &impl Environment,
    stdin: &mut RuntimeStdin,
) -> CommandOutput {
    let (names, matches) = match parse(args) {
        Ok(parsed) => parsed,
        Err(output) => return output,
    };
    let names = names.iter().map(String::as_str).collect::<Vec<_>>();
    let plan = match route(&names, &matches, env, stdin) {
        Ok(plan) => plan,
        Err(output) => return output,
    };
    match with_target(plan, &names, &matches, env) {
        Ok(plan) => execute(&plan, env),
        Err(output) => output,
    }
}
