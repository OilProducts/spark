#![forbid(unsafe_code)]

//! `spark-server` command shell: `serve` and `init`.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use spark_common::debug::{codex_jsonrpc_trace_enabled_with_env, ENV_SPARK_DEBUG_CODEX_JSONRPC};
use spark_common::logging::init_spark_logging;
use spark_common::paths::{Environment, ProcessEnvironment};
use spark_common::settings::{
    resolve_settings_with_env, resolve_settings_with_persisted, validate_settings, RuntimeSettings,
    SettingsOverrides, SparkSettings,
};
use spark_common::source_checkout::{
    installed_package_root_from_executable, require_explicit_dev_home_with_env, source_guard_root,
    strip_program_name,
};
use spark_common::SparkCommonError;
use tracing::Level;

const EXIT_GENERAL_FAILURE: i32 = 1;
const EXIT_USAGE_ERROR: i32 = 2;

const TOP_LEVEL_HELP: &str = concat!(
    "usage: spark-server [-h] [-V] {serve,init} ...\n",
    "\n",
    "Spark operator CLI\n",
    "\n",
    "positional arguments:\n",
    "  {serve,init}\n",
    "    serve               Start the Spark API server\n",
    "    init                Initialize Spark runtime directories and seed packaged\n",
    "                        flows\n",
    "\n",
    "options:\n",
    "  -h, --help            show this help message and exit\n",
    "  -V, --version         show version and exit\n",
);

const SERVE_HELP: &str = concat!(
    "usage: spark-server serve [-h] [--host HOST] [--port PORT] [--data-dir DATA_DIR]\n",
    "                          [--ui-dir UI_DIR] [--debug-codex-jsonrpc]\n",
    "\n",
    "Start the Spark API server. On start it prints the address it listens on;\n",
    "--port 0 picks a free port.\n",
    "\n",
    "options:\n",
    "  -h, --help  show this help message and exit\n",
);

const INIT_HELP: &str = concat!(
    "usage: spark-server init [-h] [--data-dir DATA_DIR]\n",
    "\n",
    "Initialize Spark runtime directories and seed packaged flows.\n",
    "\n",
    "options:\n",
    "  -h, --help  show this help message and exit\n",
);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl CommandOutput {
    fn stdout(exit_code: i32, stdout: impl Into<String>) -> Self {
        Self {
            exit_code,
            stdout: stdout.into(),
            stderr: String::new(),
        }
    }

    fn stderr(exit_code: i32, stderr: impl Into<String>) -> Self {
        Self {
            exit_code,
            stdout: String::new(),
            stderr: stderr.into(),
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct InitArgs {
    data_dir: Option<PathBuf>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct ServeArgs {
    data_dir: Option<PathBuf>,
    ui_dir: Option<PathBuf>,
    host: Option<String>,
    port: Option<u16>,
    debug_codex_jsonrpc: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServeConfiguration {
    pub host: String,
    pub port: u16,
    pub debug_codex_jsonrpc: bool,
    pub settings: SparkSettings,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RuntimeInitializationOptions {
    pub data_dir: Option<PathBuf>,
    pub ui_dir: Option<PathBuf>,
}

/// Runs the `spark-server` command and writes process output.
pub fn run() -> i32 {
    let _ = init_spark_logging(Level::INFO);
    let args = std::env::args_os().collect::<Vec<_>>();
    let stripped = strip_program_name(args.clone(), "spark-server");
    if stripped.first().map(String::as_str) == Some("serve")
        && !stripped.iter().skip(1).any(|arg| is_help_arg(arg))
    {
        match run_serve_process(&stripped, &ProcessEnvironment) {
            Ok(()) => return 0,
            Err(output) => {
                write_process_output(&output);
                return output.exit_code;
            }
        }
    }
    let output = run_with_args(args);
    write_process_output(&output);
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
    let args = strip_program_name(args, "spark-server");
    run_server_shell(&args, env)
}

fn run_server_shell(args: &[String], env: &impl Environment) -> CommandOutput {
    if args.is_empty() || is_help_arg(&args[0]) {
        return CommandOutput::stdout(0, TOP_LEVEL_HELP);
    }
    if is_version_arg(&args[0]) {
        return CommandOutput::stdout(0, format!("spark-server {}\n", env!("CARGO_PKG_VERSION")));
    }
    // Help never reaches a command's setup, which writes to the Spark home.
    if args[1..].iter().any(|arg| is_help_arg(arg)) {
        match args[0].as_str() {
            "serve" => return CommandOutput::stdout(0, SERVE_HELP),
            "init" => return CommandOutput::stdout(0, INIT_HELP),
            _ => {}
        }
    }

    match args[0].as_str() {
        "serve" => run_serve_shell(args, env),
        "init" => run_init_shell(args, env),
        _ => usage_error(format!("argument command: invalid choice: '{}'", args[0])),
    }
}

fn run_serve_shell(args: &[String], env: &impl Environment) -> CommandOutput {
    match build_serve_configuration_from_args(args, env) {
        Ok(config) => CommandOutput::stdout(
            0,
            format!(
                "spark-server serve configured for {}:{}\n",
                config.host, config.port
            ),
        ),
        Err(output) => output,
    }
}

fn run_init_shell(args: &[String], env: &impl Environment) -> CommandOutput {
    let init_args = match parse_init_args(&args[1..]) {
        Ok(args) => args,
        Err(message) => return usage_error(message),
    };
    if let Some(guard_output) =
        enforce_runtime_home_guard("spark-server init", init_args.data_dir.as_deref(), env)
    {
        return guard_output;
    }

    match initialize_runtime(&init_args, env) {
        Ok(settings) => CommandOutput::stdout(
            0,
            format!(
                "Initialized Spark at {}\nBundled library: {}\n",
                settings.data_dir.display(),
                settings.bundled_dir().display(),
            ),
        ),
        Err(message) => CommandOutput::stderr(EXIT_GENERAL_FAILURE, format!("{message}\n")),
    }
}

fn initialize_runtime(
    args: &InitArgs,
    env: &impl Environment,
) -> std::result::Result<SparkSettings, String> {
    initialize_runtime_with_options(
        &RuntimeInitializationOptions {
            data_dir: args.data_dir.clone(),
            ui_dir: None,
        },
        env,
    )
}

pub fn initialize_runtime_with_options(
    options: &RuntimeInitializationOptions,
    env: &impl Environment,
) -> std::result::Result<SparkSettings, String> {
    let settings = resolve_server_settings_with_env(
        &SettingsOverrides {
            data_dir: options.data_dir.clone(),
            runs_dir: None,
            ui_dir: options.ui_dir.clone(),
        },
        env,
    )
    .map_err(|error| error.to_string())?;
    validate_settings(&settings).map_err(|error| error.to_string())?;

    write_bundled_library(&settings)?;
    Ok(settings)
}

pub fn build_serve_configuration_from_args(
    args: &[String],
    env: &impl Environment,
) -> std::result::Result<ServeConfiguration, CommandOutput> {
    let serve_args = parse_serve_args(&args[1..]).map_err(usage_error)?;
    if let Some(guard_output) =
        enforce_runtime_home_guard("spark-server serve", serve_args.data_dir.as_deref(), env)
    {
        return Err(guard_output);
    }
    let mut settings = resolve_server_settings_with_env(
        &SettingsOverrides {
            data_dir: serve_args.data_dir.clone(),
            runs_dir: None,
            ui_dir: serve_args.ui_dir.clone(),
        },
        env,
    )
    .map_err(|error| CommandOutput::stderr(EXIT_GENERAL_FAILURE, format!("{error}\n")))?;
    validate_settings(&settings)
        .map_err(|error| CommandOutput::stderr(EXIT_GENERAL_FAILURE, format!("{error}\n")))?;
    write_bundled_library(&settings)
        .map_err(|error| CommandOutput::stderr(EXIT_GENERAL_FAILURE, format!("{error}\n")))?;
    for (key, cli, variable, stored) in [
        (
            "connections.server_host",
            serve_args.host.is_some(),
            "SPARK_HOST",
            settings.connections.server_host.is_some(),
        ),
        (
            "connections.server_port",
            serve_args.port.is_some(),
            "SPARK_PORT",
            settings.connections.server_port.is_some(),
        ),
    ] {
        settings.startup_sources.insert(
            key.into(),
            spark_common::settings::setting_source(cli, env, variable, stored),
        );
    }
    settings.connections = settings
        .connections
        .resolve(env, serve_args.host.as_deref(), serve_args.port)
        .map_err(|error| CommandOutput::stderr(EXIT_GENERAL_FAILURE, format!("{error}\n")))?;
    Ok(ServeConfiguration {
        host: settings
            .connections
            .server_host
            .clone()
            .expect("resolved host"),
        port: settings.connections.server_port.expect("resolved port"),
        debug_codex_jsonrpc: serve_args.debug_codex_jsonrpc
            || codex_jsonrpc_trace_enabled_with_env(env),
        settings,
    })
}

fn resolve_server_settings_with_env(
    overrides: &SettingsOverrides,
    env: &impl Environment,
) -> std::result::Result<SparkSettings, SparkCommonError> {
    let executable_path = std::env::current_exe().ok();
    resolve_server_settings_with_executable_path(overrides, env, executable_path.as_deref())
}

pub fn resolve_server_settings_with_executable_path(
    overrides: &SettingsOverrides,
    env: &impl Environment,
    executable_path: Option<&Path>,
) -> std::result::Result<SparkSettings, SparkCommonError> {
    let bootstrap = resolve_settings_with_env(overrides, env)?;
    let path = bootstrap.config_dir.join("spark.toml");
    let document = spark_storage::settings::load_core_settings(&path)
        .map_err(|error| SparkCommonError::SettingsValidation(error.to_string()))?;
    let runtime = document
        .section::<RuntimeSettings>(&path, "runtime")
        .map_err(|error| SparkCommonError::SettingsValidation(error.to_string()))?
        .unwrap_or_default();
    let mut settings = resolve_settings_with_persisted(overrides, env, &runtime)?;
    settings.connections = document
        .section(&path, "connections")
        .map_err(|error| SparkCommonError::SettingsValidation(error.to_string()))?
        .unwrap_or_default();
    let execution =
        spark_storage::settings::read_execution_configuration(&settings.config_dir, env)
            .map_err(|error| SparkCommonError::SettingsValidation(error.to_string()))?;
    let (stored_agents, _) = spark_storage::settings::agents_section(&path, &document)
        .map_err(|error| SparkCommonError::SettingsValidation(error.to_string()))?;
    for (key, variable, stored) in [
        (
            "agents.native.codex_runtime_root",
            "ATTRACTOR_CODEX_RUNTIME_ROOT",
            stored_agents.native.codex_runtime_root.is_some(),
        ),
        (
            "agents.native.codex_seed_dir",
            "ATTRACTOR_CODEX_SEED_DIR",
            stored_agents.native.codex_seed_dir.is_some(),
        ),
        (
            "agents.native.claude_config_dir",
            "SPARK_CLAUDE_CODE_CONFIG_DIR",
            stored_agents.native.claude_config_dir.is_some(),
        ),
    ] {
        settings.startup_sources.insert(
            key.into(),
            spark_common::settings::setting_source(false, env, variable, stored),
        );
    }
    settings.agents = execution.agents;
    if let Some(package_root) = executable_path
        .and_then(|path| installed_package_root_from_executable(path, "spark-server"))
    {
        settings.project_root = package_root;
    }
    Ok(settings)
}

fn run_serve_process(
    args: &[String],
    env: &impl Environment,
) -> std::result::Result<(), CommandOutput> {
    let config = build_serve_configuration_from_args(args, env)?;
    // Agents get the data directory as SPARK_HOME, so their homes live under it.
    spark_agent_adapter::configure_codex_spark_home(&config.settings.data_dir)
        .map_err(|error| CommandOutput::stderr(EXIT_GENERAL_FAILURE, format!("{error}\n")))?;
    if config.debug_codex_jsonrpc {
        std::env::set_var(ENV_SPARK_DEBUG_CODEX_JSONRPC, "1");
    }
    let bind_host = config.host.trim_matches(['[', ']']).to_string();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| CommandOutput::stderr(EXIT_GENERAL_FAILURE, format!("{error}\n")))?;
    runtime.block_on(async move {
        let fail = |error: std::io::Error| {
            CommandOutput::stderr(EXIT_GENERAL_FAILURE, format!("{error}\n"))
        };
        let listener = tokio::net::TcpListener::bind((bind_host.as_str(), config.port))
            .await
            .map_err(fail)?;
        // `--port 0` binds a free port; everything after this uses the real one.
        let local_addr = listener.local_addr().map_err(fail)?;
        let port = local_addr.port();
        // A specific non-loopback bind also listens on loopback, at the same
        // port when it is free, for the owner's UI and local tools.
        let bound = local_addr.ip().to_canonical();
        let companion = if bound.is_loopback() || bound.is_unspecified() {
            None
        } else {
            let loopback: std::net::IpAddr = match local_addr.ip() {
                std::net::IpAddr::V4(_) => std::net::Ipv4Addr::LOCALHOST.into(),
                std::net::IpAddr::V6(_) => std::net::Ipv6Addr::LOCALHOST.into(),
            };
            let companion = match tokio::net::TcpListener::bind((loopback, port)).await {
                Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {
                    tokio::net::TcpListener::bind((loopback, 0)).await
                }
                bound => bound,
            }
            .map_err(fail)?;
            Some(companion)
        };
        let companion_addr = match &companion {
            Some(companion) => Some(companion.local_addr().map_err(fail)?),
            None => None,
        };
        let local_url = spark_http::listener_url(companion_addr.unwrap_or(local_addr));
        let mut settings = config.settings;
        settings.connections.server_port = Some(port);
        if config.port == 0 {
            settings.connections.client_api_base_url = Some(local_url.clone());
        }
        // Fails before serving, e.g. when another server holds this home.
        let (app, _, lan_share, bootstrap_url) = spark_http::build_served_app(
            settings,
            local_addr,
            companion_addr,
            false,
            spark_agent_adapter::configure_agent_api,
        )
        .map_err(|error| {
            CommandOutput::stderr(
                EXIT_GENERAL_FAILURE,
                format!("Unable to initialize Spark server: {error}\n"),
            )
        })?;
        lan_share.start_if_enabled().await;
        let listen_host = if config.host.contains(':') && !config.host.starts_with('[') {
            format!("[{}]", config.host)
        } else {
            config.host.clone()
        };
        println!(
            "Spark agent base URL {}",
            spark_http::listener_url(local_addr)
        );
        println!("Spark local UI {bootstrap_url}");
        println!("Spark server listening on http://{listen_host}:{port}");
        let primary = spark_http::serve(listener, app.clone(), std::future::pending());
        let served = match companion {
            Some(companion) => tokio::try_join!(
                primary,
                spark_http::serve(companion, app, std::future::pending())
            )
            .map(|_| ()),
            None => primary.await,
        };
        lan_share.shutdown().await;
        served.map_err(fail)
    })
}

/// Wipes and rewrites `$SPARK_HOME/bundled/{flows,model-profiles,skills,guides}` from the
/// packaged assets, and removes any retired `playbooks` directory. The bundled library is
/// read-only: projects override it in their `.spark/definitions`.
fn write_bundled_library(settings: &SparkSettings) -> std::result::Result<(), String> {
    let flows = spark_assets::flows::starter_flow_assets()
        .map_err(|error| format!("Packaged flow assets are unavailable: {error:?}"))?
        .into_iter()
        .map(|asset| (asset.name, asset.content));
    let bundled = settings.bundled_dir();
    for (dir, assets) in [
        (bundled.join("flows"), flows.collect::<Vec<_>>()),
        // Remove obsolete packaged files on upgrade. Never touch user definitions.
        (bundled.join("roles"), Vec::new()),
        (bundled.join("playbooks"), Vec::new()),
        (
            bundled.join("model-profiles"),
            spark_assets::model_profiles::assets(),
        ),
        (bundled.join("skills"), spark_assets::skills::assets()),
        (bundled.join("guides"), spark_assets::guides::assets()),
    ] {
        match fs::remove_dir_all(&dir) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("Unable to clear {}: {error}", dir.display())),
        }
        for (name, content) in assets {
            let path = dir.join(name);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).map_err(|error| {
                    format!("Unable to create directory {}: {error}", parent.display())
                })?;
            }
            fs::write(&path, content)
                .map_err(|error| format!("Unable to write {}: {error}", path.display()))?;
        }
    }
    Ok(())
}

fn enforce_runtime_home_guard(
    command_name: &'static str,
    data_dir: Option<&Path>,
    env: &impl Environment,
) -> Option<CommandOutput> {
    let project_root = source_guard_root("spark-server");
    match require_explicit_dev_home_with_env(command_name, data_dir, &project_root, env) {
        Ok(()) => None,
        Err(SparkCommonError::SourceCheckoutGuard(message)) => Some(CommandOutput::stderr(
            EXIT_GENERAL_FAILURE,
            format!("{message}\n"),
        )),
        Err(error) => Some(CommandOutput::stderr(
            EXIT_GENERAL_FAILURE,
            format!("{error}\n"),
        )),
    }
}

fn parse_init_args(args: &[String]) -> std::result::Result<InitArgs, String> {
    let mut parsed = InitArgs::default();
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--data-dir" => {
                parsed.data_dir = Some(next_path(args, &mut index, "--data-dir")?);
            }
            unknown => return Err(format!("unrecognized arguments: {unknown}")),
        }
    }
    Ok(parsed)
}

fn parse_serve_args(args: &[String]) -> std::result::Result<ServeArgs, String> {
    let mut parsed = ServeArgs::default();
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--data-dir" => parsed.data_dir = Some(next_path(args, &mut index, "--data-dir")?),
            "--ui-dir" => parsed.ui_dir = Some(next_path(args, &mut index, "--ui-dir")?),
            "--host" => parsed.host = Some(next_value(args, &mut index, "--host")?),
            "--port" => {
                let value = next_value(args, &mut index, "--port")?;
                parsed.port = Some(
                    value
                        .parse::<u16>()
                        .map_err(|_| format!("argument --port: invalid int value: '{value}'"))?,
                );
            }
            "--debug-codex-jsonrpc" => {
                parsed.debug_codex_jsonrpc = true;
                index += 1;
            }
            unknown => return Err(format!("unrecognized arguments: {unknown}")),
        }
    }
    Ok(parsed)
}

fn next_path(
    args: &[String],
    index: &mut usize,
    flag: &str,
) -> std::result::Result<PathBuf, String> {
    let value = args
        .get(*index + 1)
        .ok_or_else(|| format!("argument {flag}: expected one argument"))?;
    *index += 2;
    Ok(PathBuf::from(value))
}

fn next_value(
    args: &[String],
    index: &mut usize,
    flag: &str,
) -> std::result::Result<String, String> {
    let value = args
        .get(*index + 1)
        .ok_or_else(|| format!("argument {flag}: expected one argument"))?;
    *index += 2;
    Ok(value.to_string())
}

fn usage_error(message: impl AsRef<str>) -> CommandOutput {
    CommandOutput::stderr(
        EXIT_USAGE_ERROR,
        format!(
            "usage: spark-server [-h] [-V] {{serve,init}} ...\n\
spark-server: error: {}\n",
            message.as_ref()
        ),
    )
}

fn is_help_arg(value: &str) -> bool {
    value == "-h" || value == "--help"
}

fn is_version_arg(value: &str) -> bool {
    value == "-V" || value == "--version"
}

fn write_process_output(output: &CommandOutput) {
    use std::io::Write;

    if !output.stdout.is_empty() {
        let _ = std::io::stdout().write_all(output.stdout.as_bytes());
    }
    if !output.stderr.is_empty() {
        let _ = std::io::stderr().write_all(output.stderr.as_bytes());
    }
}
