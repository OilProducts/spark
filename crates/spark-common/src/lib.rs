#![forbid(unsafe_code)]

//! Shared Spark primitives.
//!
//! This foundation crate owns runtime paths, settings, source checkout
//! guards, project identity, logging, and turn event boundaries.

pub mod agent_settings;
pub mod debug;
pub mod error;
pub mod events;
pub mod forms;
#[cfg(not(target_family = "wasm"))]
pub mod gui_path;
pub mod logging;
pub mod paths;
pub mod project;
pub mod segments;
pub mod settings;
pub mod source_checkout;

use std::sync::OnceLock;

use crate::paths::{Environment, ProcessEnvironment};

pub use error::{Result, SparkCommonError};

/// Launch a host tool without a console window or Spark's AppImage libraries.
pub fn background_command(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    let mut command = std::process::Command::new(program);
    // Capture inheritance only on a fresh command. For an already configured
    // agent, a missing variable could mean the caller used env_clear().
    #[cfg(unix)]
    if std::env::var_os("APPIMAGE").is_some() {
        if let Some(paths) = std::env::var_os("LD_LIBRARY_PATH") {
            command.env("LD_LIBRARY_PATH", paths);
        }
    }
    configure_background_command(&mut command);
    command
}

pub fn configure_background_command(command: &mut std::process::Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(unix)]
    if std::env::var_os("APPIMAGE").is_some() {
        let Some(dir) = std::env::var_os("APPDIR").map(std::path::PathBuf::from) else {
            return;
        };
        let Some((_, Some(paths))) = command
            .get_envs()
            .find(|(key, _)| *key == "LD_LIBRARY_PATH")
        else {
            return;
        };
        // AppRun prepends its own libraries, which WebKit needs but which
        // can be older than the ones required by e.g. the host's /usr/bin/env.
        if dir.is_absolute() && std::env::split_paths(paths).any(|path| path.starts_with(&dir)) {
            let host = std::env::split_paths(paths)
                .filter(|path| !path.as_os_str().is_empty() && !path.starts_with(&dir));
            let host = std::env::join_paths(host).expect("paths split on the same separator");
            if host.is_empty() {
                command.env_remove("LD_LIBRARY_PATH");
            } else {
                command.env("LD_LIBRARY_PATH", host);
            }
        }
    }
    #[cfg(not(any(windows, unix)))]
    let _ = command;
}

/// The current UTC time as RFC 3339 with whole seconds, such as
/// `2030-01-01T10:00:00Z`.
pub fn iso_now() -> String {
    let now = time::OffsetDateTime::now_utc();
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second()
    )
}

static RAW_HOSTNAME: OnceLock<Option<String>> = OnceLock::new();
static MACHINE_DISPLAY_NAME: OnceLock<String> = OnceLock::new();

/// The machine's raw OS hostname, read once without the `"Spark"` fallback.
pub fn raw_hostname() -> Option<String> {
    RAW_HOSTNAME
        .get_or_init(|| {
            let nonempty =
                |name: String| Some(name.trim().to_string()).filter(|name| !name.is_empty());
            computer_name(&ProcessEnvironment)
                .and_then(nonempty)
                .or_else(|| {
                    background_command("hostname")
                        .output()
                        .ok()
                        .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
                        .and_then(nonempty)
                })
        })
        .clone()
}

/// The machine's friendly display name, read once.
// ponytail: COMPUTERNAME (Windows only), then `hostname`; falls back to "Spark".
pub fn machine_display_name() -> &'static str {
    MACHINE_DISPLAY_NAME.get_or_init(|| resolve_display_name(raw_hostname(), || None))
}

/// Returns the cached machine display name if already initialized.
pub fn cached_machine_display_name() -> Option<&'static str> {
    MACHINE_DISPLAY_NAME.get().map(String::as_str)
}

/// `COMPUTERNAME` names the machine only on Windows; elsewhere a stray value
/// must never override `hostname`.
#[cfg(windows)]
fn computer_name(env: &impl Environment) -> Option<String> {
    env.get_var("COMPUTERNAME")
}

#[cfg(not(windows))]
fn computer_name(_env: &impl Environment) -> Option<String> {
    None
}

/// The first trimmed, nonempty name of `computer_name`, then `hostname`;
/// otherwise `"Spark"`.
pub fn resolve_display_name(
    computer_name: Option<String>,
    hostname: impl FnOnce() -> Option<String>,
) -> String {
    let nonempty = |name: String| Some(name.trim().to_string()).filter(|name| !name.is_empty());
    computer_name
        .and_then(nonempty)
        .or_else(|| hostname().and_then(nonempty))
        .unwrap_or_else(|| "Spark".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_name_prefers_a_nonempty_computer_name_then_hostname_then_spark() {
        let host = || Some(" host-box\n".to_string());
        assert_eq!(
            resolve_display_name(Some(" win-box ".into()), host),
            "win-box"
        );
        assert_eq!(resolve_display_name(Some(" \t".into()), host), "host-box");
        assert_eq!(resolve_display_name(None, host), "host-box");
        assert_eq!(resolve_display_name(Some(String::new()), || None), "Spark");
        assert_eq!(resolve_display_name(None, || Some("\n".into())), "Spark");
    }

    #[test]
    fn only_windows_reads_computer_name() {
        let env = [("COMPUTERNAME".to_string(), "other-box".to_string())];
        let name = resolve_display_name(computer_name(&env), || Some("host-box".into()));
        let expected = if cfg!(windows) {
            "other-box"
        } else {
            "host-box"
        };
        assert_eq!(name, expected);
    }
}
