use std::path::{Path, PathBuf};

use crate::error::{Result, SparkCommonError};
use crate::paths::Environment;

pub const DEFAULT_API_BASE_URL: &str = "http://127.0.0.1:8000";

pub fn is_source_checkout(project_root: impl AsRef<Path>) -> bool {
    let root = project_root.as_ref();
    root.join(".git").exists()
        || (root.join("Cargo.toml").is_file()
            && root.join("crates/spark-cli").is_dir()
            && root.join("crates/spark-server").is_dir()
            && root.join("crates/spark-assets/assets/flows").is_dir()
            && root.join("frontend").is_dir())
}

pub fn require_explicit_dev_home_with_env(
    command: &str,
    data_dir: Option<&Path>,
    project_root: &Path,
    env: &impl Environment,
) -> Result<()> {
    if !is_source_checkout(project_root) {
        return Ok(());
    }
    if data_dir.is_some()
        || env
            .get_var("SPARK_HOME")
            .map(|value| !value.is_empty())
            .unwrap_or(false)
    {
        return Ok(());
    }
    Err(SparkCommonError::SourceCheckoutGuard(
        default_runtime_home_refusal_message(command, project_root),
    ))
}

pub fn require_explicit_agent_base_url_with_env(
    command: &str,
    base_url: Option<&str>,
    project_root: &Path,
    env: &impl Environment,
) -> Result<()> {
    if !is_source_checkout(project_root) {
        return Ok(());
    }
    if base_url
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .is_some()
        || env
            .get_var("SPARK_API_BASE_URL")
            .map(|value| !value.trim().is_empty())
            .unwrap_or(false)
    {
        return Ok(());
    }
    Err(SparkCommonError::SourceCheckoutGuard(
        default_api_target_refusal_message(command, project_root),
    ))
}

pub fn default_runtime_home_refusal_message(command: &str, project_root: &Path) -> String {
    join_lines([
        format!(
            "Refusing to use default runtime home ~/.spark from a source checkout at {}.",
            project_root.display()
        ),
        String::new(),
        "The default home is reserved for the installed or stable Spark instance.".to_string(),
        format!(
            "Run the source checkout with an explicit dev home before `{command}`, for example:"
        ),
        String::new(),
        "  SPARK_HOME=~/.spark-dev cargo run -p spark-server --bin spark-server -- init".to_string(),
        "  SPARK_HOME=~/.spark-dev cargo run -p spark-server --bin spark-server -- serve --port 8010".to_string(),
    ])
}

pub fn default_api_target_refusal_message(command: &str, project_root: &Path) -> String {
    join_lines([
        format!(
            "Refusing to use default API target {DEFAULT_API_BASE_URL} from a source checkout at {}.",
            project_root.display()
        ),
        String::new(),
        "The default API target is reserved for the installed or stable Spark instance.".to_string(),
        format!(
            "Run the source checkout with an explicit dev server target before `{command}`, for example:"
        ),
        String::new(),
        "  SPARK_API_BASE_URL=http://127.0.0.1:8010 cargo run -p spark-cli --bin spark -- flow list".to_string(),
        "  SPARK_API_BASE_URL=http://127.0.0.1:8010 cargo run -p spark-cli --bin spark -- flow get examples/simple-linear".to_string(),
        "  cargo run -p spark-cli --bin spark -- flow validate --dir crates/spark-assets/assets/flows/examples/simple-linear --text".to_string(),
    ])
}

pub fn installed_package_root_from_executable(
    executable_path: &Path,
    binary_name: &str,
) -> Option<PathBuf> {
    let name = executable_path.file_name()?.to_str()?;
    if name != binary_name && name != format!("{binary_name}.exe") {
        return None;
    }
    executable_path
        .parent()
        .filter(|parent| parent.file_name().and_then(|value| value.to_str()) == Some("bin"))
        .and_then(Path::parent)
        .map(Path::to_path_buf)
}

pub fn source_checkout_root_from_manifest() -> PathBuf {
    crate::paths::detect_project_root()
}

/// The root the source checkout guards inspect: the installed package that
/// holds the running `binary_name`, or else this build's source checkout.
pub fn source_guard_root(binary_name: &str) -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|executable| installed_package_root_from_executable(&executable, binary_name))
        .unwrap_or_else(source_checkout_root_from_manifest)
}

/// `args` as strings, without a leading program name `binary_name`.
pub fn strip_program_name<I, S>(args: I, binary_name: &str) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: Into<std::ffi::OsString>,
{
    let mut values = args
        .into_iter()
        .map(|arg| arg.into().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    if values
        .first()
        .and_then(|value| Path::new(value).file_name())
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            name == binary_name
                || (cfg!(windows) && name.eq_ignore_ascii_case(&format!("{binary_name}.exe")))
        })
    {
        values.remove(0);
    }
    values
}

fn join_lines<const N: usize>(lines: [String; N]) -> String {
    lines.join("\n")
}
