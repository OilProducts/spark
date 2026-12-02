use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};

use spark_common::paths::Environment;

use super::error::CodexAppServerError;
use crate::process_env::{
    drop_managed_key_aliases, process_environment, spark_agent_environment, spark_runtime_dir,
    AgentEnvironment,
};

const CODEX_RUNTIME_ROOT_ENV: &str = "ATTRACTOR_CODEX_RUNTIME_ROOT";
const CODEX_SEED_DIR_ENV: &str = "ATTRACTOR_CODEX_SEED_DIR";

pub fn build_codex_runtime_environment() -> Result<BTreeMap<String, OsString>, CodexAppServerError>
{
    build_codex_runtime_environment_with_settings(None)
}

pub(crate) fn build_codex_runtime_environment_with_settings(
    native: Option<&spark_common::agent_settings::NativeAgentSettings>,
) -> Result<BTreeMap<String, OsString>, CodexAppServerError> {
    let mut env_map = process_environment();
    if let Some(native) = native {
        for (key, value) in [
            (CODEX_RUNTIME_ROOT_ENV, &native.codex_runtime_root),
            (CODEX_SEED_DIR_ENV, &native.codex_seed_dir),
        ] {
            env_map.remove(key);
            if let Some(value) = value {
                env_map.insert(key.into(), value.into());
            }
        }
    }
    let existing_path_key = env_map
        .keys()
        .find(|key| crate::local_environment::is_path_key(key))
        .cloned();
    let path = existing_path_key
        .as_deref()
        .and_then(|key| env_map.remove(key));
    drop_managed_key_aliases(&mut env_map);
    env_map.extend(spark_agent_environment(
        path.as_deref().and_then(OsStr::to_str),
    ));
    let runtime_root = runtime_root(&env_map);
    ensure_dir(&runtime_root)?;
    let codex_home = runtime_root.join(".codex");
    let xdg_config_home = env_map
        .get("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| runtime_root.join(".config"));
    let xdg_data_home = env_map
        .get("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| runtime_root.join(".local/share"));
    for directory in [&runtime_root, &codex_home, &xdg_config_home, &xdg_data_home] {
        ensure_dir(directory)?;
    }

    // Only an explicit seed dir seeds Spark's Codex home; the user's own
    // CODEX_HOME or ~/.codex never reaches it.
    let seed = env_map
        .get(CODEX_SEED_DIR_ENV)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/codex-seed"));
    // OAuth credentials must come from a login in this home. Even a one-time
    // copy shares the host's refresh token and can invalidate either session.
    if seed != codex_home {
        let _ = copy_file_if_changed(&seed.join("config.toml"), &codex_home.join("config.toml"));
        let _ = copy_tree_contents(
            &seed.join("plugins").join("cache"),
            &codex_home.join("plugins").join("cache"),
        );
    }
    force_standard_service_tier(&codex_home.join("config.toml")).map_err(|error| {
        CodexAppServerError::configuration(format!(
            "codex runtime config could not default to the standard service tier: {error}"
        ))
    })?;

    // On Windows these replace an inherited spelling such as `UserProfile`,
    // which would otherwise reach the child after them and win.
    crate::local_environment::merge_env(
        &mut env_map,
        [
            ("HOME", runtime_root.clone()),
            ("USERPROFILE", runtime_root),
            ("CODEX_HOME", codex_home),
            ("XDG_CONFIG_HOME", xdg_config_home),
            ("XDG_DATA_HOME", xdg_data_home),
        ]
        .map(|(key, path)| (key.to_string(), path.into_os_string())),
        cfg!(windows),
    );
    Ok(env_map)
}

fn runtime_root(env_map: &BTreeMap<String, OsString>) -> PathBuf {
    AgentEnvironment(env_map)
        .get_var_os(CODEX_RUNTIME_ROOT_ENV)
        .map(PathBuf::from)
        .unwrap_or_else(|| spark_runtime_dir(env_map, "codex"))
}

fn ensure_dir(path: &Path) -> Result<(), CodexAppServerError> {
    fs::create_dir_all(path).map_err(|error| {
        CodexAppServerError::configuration(format!(
            "codex runtime directory '{}' could not be created: {error}",
            path.display()
        ))
    })
}

fn copy_file_if_changed(source: &Path, destination: &Path) -> std::io::Result<()> {
    if destination.is_file() && fs::read(source).ok() == fs::read(destination).ok() {
        return Ok(());
    }
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::copy(source, destination).map(|_| ())
}

fn force_standard_service_tier(path: &Path) -> std::io::Result<()> {
    let standard = format!("service_tier = {:?}", super::codex_service_tier(None));
    let contents = fs::read_to_string(path).unwrap_or_default();
    let mut found = false;
    let mut normalized = Vec::new();
    let mut in_top_level = true;

    for line in contents.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with('[') {
            in_top_level = false;
        }
        if in_top_level
            && trimmed
                .split_once('=')
                .is_some_and(|(key, _)| key.trim() == "service_tier")
        {
            normalized.push(standard.as_str());
            found = true;
        } else {
            normalized.push(line);
        }
    }
    if !found {
        normalized.insert(0, standard.as_str());
    }

    let mut output = normalized.join("\n");
    output.push('\n');
    if output != contents {
        fs::write(path, output)?;
    }
    Ok(())
}

fn copy_tree_contents(source: &Path, destination: &Path) -> std::io::Result<()> {
    if !source.is_dir() {
        return Ok(());
    }
    fs::create_dir_all(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let target = destination.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree_contents(&entry.path(), &target)?;
        } else if entry.file_type()?.is_file() {
            copy_file_if_changed(&entry.path(), &target)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;

    /// Runs in a child process: HOME and the configured Spark home are
    /// process-wide.
    #[cfg(unix)]
    #[test]
    fn agents_launch_with_the_exact_non_utf8_paths_spark_prepares() {
        use std::os::unix::ffi::OsStrExt;

        const CHILD: &str = "SPARK_AGENT_NON_UTF8_HOME_TEST";
        if env::var_os(CHILD).is_none() {
            let temp = tempfile::tempdir().expect("tempdir");
            let root = temp.path().canonicalize().expect("canonical tempdir");
            let output = std::process::Command::new(env::current_exe().unwrap())
                .args([
                    "--exact",
                    "codex_app_server::environment::tests::agents_launch_with_the_exact_non_utf8_paths_spark_prepares",
                    "--nocapture",
                ])
                // No SPARK_HOME: Spark's home is `~/.spark`.
                .env_clear()
                .env(CHILD, "1")
                .env("HOME", root.join(OsStr::from_bytes(b"home-\xff")))
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed"),
                "{stdout}\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        let home = PathBuf::from(env::var_os("HOME").unwrap());
        assert!(home.to_str().is_none());
        // As spark-server configures it at startup.
        let spark_home =
            spark_common::settings::resolve_data_dir(&spark_common::paths::ProcessEnvironment)
                .unwrap();
        assert_eq!(spark_home, home.join(".spark"));
        crate::process_env::configure_codex_spark_home(&spark_home).unwrap();
        let runtime = spark_home.join("runtime");
        let exact = |path: &Path| Some(path.as_os_str().to_owned());

        // Every turn binds the Spark home for its agent processes.
        let turn = crate::agent::agent_turn_env(&BTreeMap::new());
        assert_eq!(turn.get("SPARK_HOME").cloned(), exact(&spark_home));

        // Claude Code's command, as launched.
        let (_, command) = crate::claude_code::claude_command(None);
        let claude = command
            .get_envs()
            .map(|(key, value)| (key.to_owned(), value.map(OsStr::to_owned)))
            .collect::<BTreeMap<_, _>>();
        assert_eq!(claude[OsStr::new("SPARK_HOME")], exact(&spark_home));
        assert_eq!(
            claude[OsStr::new("CLAUDE_CONFIG_DIR")],
            exact(&runtime.join("claude"))
        );

        // Codex's launch environment, and the dirs prepared for it.
        let codex = runtime.join("codex");
        match build_codex_runtime_environment() {
            Ok(env) => {
                for (key, path) in [
                    ("SPARK_HOME", spark_home.clone()),
                    ("HOME", codex.clone()),
                    ("USERPROFILE", codex.clone()),
                    ("CODEX_HOME", codex.join(".codex")),
                    ("XDG_CONFIG_HOME", codex.join(".config")),
                    ("XDG_DATA_HOME", codex.join(".local/share")),
                ] {
                    assert_eq!(env.get(key).cloned(), exact(&path), "{key}");
                }
                assert!(codex.join(".codex/config.toml").is_file());
            }
            // APFS stores only UTF-8 names, so no such home can exist there.
            Err(error) if cfg!(target_os = "macos") => {
                assert!(error.message.contains("could not be created"), "{error:?}")
            }
            Err(error) => panic!("{error:?}"),
        }
    }
}
