//! The process environment Spark gives every agent it launches, whatever
//! the harness: its Spark home, how it reaches Spark's API, and the app's
//! own binaries on PATH.

use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::OnceLock;

use spark_common::paths::Environment;

static AGENT_SPARK_HOME: OnceLock<PathBuf> = OnceLock::new();
static AGENT_API: OnceLock<AgentApi> = OnceLock::new();

/// The automatic owner bearer, the origin it may be sent to, and the same
/// server's loopback URL. Spark exports them, empty when unset, to every agent
/// it launches, so a value inherited from elsewhere never survives.
pub const MANAGED_AGENT_API_KEYS: [&str; 3] = [
    "SPARK_AGENT_API_TOKEN",
    "SPARK_AGENT_API_ORIGIN",
    "SPARK_AGENT_LOOPBACK_URL",
];

/// How agents reach this Spark: exported as `SPARK_API_BASE_URL` and, for a
/// non-loopback `base_url`, the `MANAGED_AGENT_API_KEYS`.
#[derive(Clone, PartialEq, Eq)]
pub struct AgentApi {
    pub base_url: String,
    /// The owner bearer for a non-loopback `base_url`; never printed.
    pub token: Option<String>,
    /// The same server's loopback URL, beside a non-loopback `base_url`.
    pub loopback_url: Option<String>,
}

/// Records, once per process, how the agents this process launches reach
/// its Spark, so the spark CLI inside agent shells needs no --base-url.
pub fn configure_agent_api(api: AgentApi) -> Result<(), String> {
    match AGENT_API.set(api.clone()) {
        Ok(()) => Ok(()),
        Err(_) if AGENT_API.get() == Some(&api) => Ok(()),
        Err(_) => Err("The agent API endpoint is already configured differently.".to_string()),
    }
}

/// Windows names are case-insensitive: drops another spelling of a managed
/// key from an assembled environment, so launching cannot reinstate its
/// inherited value over the one Spark exports.
pub(crate) fn drop_managed_key_aliases<V>(env: &mut BTreeMap<String, V>) {
    if cfg!(windows) && AGENT_API.get().is_some() {
        // As `merge_env` compares Windows names, beyond ASCII too.
        env.retain(|key, _| {
            !MANAGED_AGENT_API_KEYS
                .iter()
                .any(|managed| key != managed && key.to_uppercase() == *managed)
        });
    }
}

/// Records, once per process, the Spark home the agents this process
/// launches are bound to.
pub fn configure_codex_spark_home(path: impl Into<PathBuf>) -> Result<(), String> {
    let path = path.into();
    match AGENT_SPARK_HOME.set(path.clone()) {
        Ok(()) => Ok(()),
        Err(_) if AGENT_SPARK_HOME.get() == Some(&path) => Ok(()),
        Err(_) => Err("Codex Spark home is already configured to a different path.".to_string()),
    }
}

/// This process's environment with every value byte for byte, such as a
/// non-UTF-8 HOME. A variable whose name is not UTF-8 is left out.
pub(crate) fn process_environment() -> BTreeMap<String, OsString> {
    env::vars_os()
        .filter_map(|(key, value)| Some((key.into_string().ok()?, value)))
        .collect()
}

/// An agent's own home under Spark's: `<SPARK_HOME>/runtime/<agent>`, else
/// `<home>/.spark/runtime/<agent>`, else `.spark/runtime/<agent>`.
pub(crate) fn spark_runtime_dir(env_map: &BTreeMap<String, OsString>, agent: &str) -> PathBuf {
    let env = AgentEnvironment(env_map);
    env.get_var_os("SPARK_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            spark_common::paths::user_home_dir_with_env(&env).map(|home| home.join(".spark"))
        })
        .unwrap_or_else(|| PathBuf::from(".spark"))
        .join("runtime")
        .join(agent)
}

/// An agent's environment map, in which a blank value counts as unset.
pub(crate) struct AgentEnvironment<'a>(pub(crate) &'a BTreeMap<String, OsString>);

impl Environment for AgentEnvironment<'_> {
    fn get_var(&self, key: &str) -> Option<String> {
        self.get_var_os(key)?.into_string().ok()
    }

    fn get_var_os(&self, key: &str) -> Option<OsString> {
        let value = self.0.get(key)?;
        (!value.to_string_lossy().trim().is_empty()).then(|| value.clone())
    }
}

/// What every agent shell needs for the `spark` CLI to reach this Spark: its
/// home, its API, and the app's own binaries (the CLI among them) first on
/// PATH. Codex and Claude Code sessions get the same, as do flow tool commands.
pub fn spark_agent_environment(path: Option<&str>) -> Vec<(String, OsString)> {
    let mut vars = Vec::new();
    if let Some(spark_home) = AGENT_SPARK_HOME.get() {
        vars.push(("SPARK_HOME".to_string(), spark_home.into()));
    }
    if let Some(api) = AGENT_API.get() {
        vars.push((
            "SPARK_API_BASE_URL".to_string(),
            api.base_url.clone().into(),
        ));
        let origin = api.token.as_ref().map(|_| api.base_url.clone());
        for (key, value) in MANAGED_AGENT_API_KEYS.into_iter().zip([
            api.token.clone(),
            origin,
            api.loopback_url.clone(),
        ]) {
            vars.push((key.to_string(), value.unwrap_or_default().into()));
        }
    }
    // Each tool directory is one entry, quoted on Windows when its name holds
    // `;`, and is left off when no entry can name it. `path` follows as given,
    // so an empty entry still names the launch's own directory on Unix.
    let tools = env::join_paths(first_party_tool_bin_dirs())
        .ok()
        .filter(|tools| !tools.is_empty());
    let path = match (tools, path) {
        (Some(mut tools), Some(path)) => {
            tools.push(path_separator());
            tools.push(path);
            Some(tools)
        }
        (tools, path) => tools.or_else(|| path.map(OsString::from)),
    };
    vars.extend(path.map(|path| ("PATH".to_string(), path)));
    vars
}

fn first_party_tool_bin_dirs() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(executable) = env::current_exe() {
        if let Some(parent) = executable.parent() {
            candidates.push(parent.to_path_buf());
        }
    }
    let mut seen = Vec::<String>::new();
    let mut directories = Vec::new();
    for candidate in candidates {
        let normalized = spark_common::paths::canonicalize_clean(&candidate).unwrap_or(candidate);
        if !normalized.is_dir() {
            continue;
        }
        let key = normalized.to_string_lossy().to_string();
        if seen.iter().any(|entry| entry == &key) {
            continue;
        }
        seen.push(key);
        directories.push(normalized);
    }
    directories
}

fn path_separator() -> &'static str {
    if cfg!(windows) {
        ";"
    } else {
        ":"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_dirs_skip_blank_home_values() {
        let vars = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(key, value)| (key.to_string(), OsString::from(value)))
                .collect::<BTreeMap<_, _>>()
        };
        let runtime = |home: &str, agent: &str| {
            PathBuf::from(home)
                .join(".spark")
                .join("runtime")
                .join(agent)
        };
        let profile = vars(&[("HOME", "   "), ("USERPROFILE", r"C:\Users\chris")]);
        assert_eq!(
            spark_runtime_dir(&profile, "codex"),
            runtime(r"C:\Users\chris", "codex")
        );
        let drive = vars(&[
            ("SPARK_HOME", " "),
            ("HOME", "\t"),
            ("USERPROFILE", "  "),
            ("HOMEDRIVE", "D:"),
            ("HOMEPATH", r"\Users\builder"),
        ]);
        assert_eq!(
            spark_runtime_dir(&drive, "claude"),
            runtime(r"D:\Users\builder", "claude")
        );
        let blank = vars(&[
            ("HOME", " "),
            ("USERPROFILE", " "),
            ("HOMEDRIVE", " "),
            ("HOMEPATH", r"\Users\builder"),
        ]);
        assert_eq!(spark_runtime_dir(&blank, "codex"), runtime("", "codex"));
        let spark = vars(&[("SPARK_HOME", "/srv/spark"), ("HOME", "/home/chris")]);
        assert_eq!(
            spark_runtime_dir(&spark, "codex"),
            PathBuf::from("/srv/spark/runtime/codex")
        );
    }
}
