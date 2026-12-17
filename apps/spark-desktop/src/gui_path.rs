use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

#[cfg(unix)]
use std::io::Read;
#[cfg(unix)]
use std::os::unix::ffi::OsStringExt;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::path::Path;
#[cfg(unix)]
use std::process::Stdio;
#[cfg(unix)]
use std::sync::mpsc;
#[cfg(unix)]
use std::time::{Duration, Instant};

const PATH_START_SENTINEL: &[u8] = b"__SPARK_PATH_START__";
const PATH_END_SENTINEL: &[u8] = b"__SPARK_PATH_END__";
#[cfg(unix)]
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);
#[cfg(unix)]
const MAX_PROBE_STDOUT_BYTES: usize = 1024 * 1024;

/// Hydrates the desktop process `PATH` from the user's interactive login shell
/// plus standard Unix tool directories.
///
/// Must be called at the very start of `spark_desktop::run()` before Tauri
/// spawns runtime threads. On timeout, `probe_login_shell` may leave a detached
/// pipe-reader thread running; that thread only reads the child's stdout pipe
/// and never accesses process environment variables.
#[cfg(unix)]
pub fn hydrate_process_path() {
    let existing = std::env::var_os("PATH");
    let shell = resolve_login_shell();
    let probed = probe_login_shell(&shell, PROBE_TIMEOUT);
    let fallbacks = default_fallback_dirs();
    if let Some(merged) = merge_paths(probed.as_deref(), existing.as_deref(), &fallbacks) {
        if existing.as_deref() != Some(merged.as_os_str()) {
            std::env::set_var("PATH", merged);
        }
    }
}

#[cfg(not(unix))]
pub fn hydrate_process_path() {}

/// Extracts the `PATH` payload between `__SPARK_PATH_START__` and
/// `__SPARK_PATH_END__` from captured shell stdout, ignoring any surrounding
/// profile or rc output.
pub fn extract_sentinel_path(stdout: &[u8]) -> Option<OsString> {
    let end_pos = find_subslice(stdout, PATH_END_SENTINEL)?;
    let before_end = &stdout[..end_pos];
    let start_pos = rfind_subslice(before_end, PATH_START_SENTINEL)?;
    let payload = &before_end[start_pos + PATH_START_SENTINEL.len()..];
    if payload.is_empty() {
        return None;
    }
    #[cfg(unix)]
    {
        Some(OsString::from_vec(payload.to_vec()))
    }
    #[cfg(not(unix))]
    {
        String::from_utf8(payload.to_vec()).ok().map(OsString::from)
    }
}

/// Merges shell `PATH`, existing process `PATH`, and existing fallback
/// directories in priority order while deduplicating entries.
pub fn merge_paths(
    shell_path: Option<&OsStr>,
    existing_path: Option<&OsStr>,
    fallback_dirs: &[PathBuf],
) -> Option<OsString> {
    let mut seen = HashSet::<PathBuf>::new();
    let mut ordered = Vec::<PathBuf>::new();

    for raw in [shell_path, existing_path].into_iter().flatten() {
        for entry in std::env::split_paths(raw) {
            if entry.as_os_str().is_empty() {
                continue;
            }
            if seen.insert(entry.clone()) {
                ordered.push(entry);
            }
        }
    }

    for dir in fallback_dirs {
        if dir.as_os_str().is_empty() || !dir.is_dir() {
            continue;
        }
        if seen.insert(dir.clone()) {
            ordered.push(dir.clone());
        }
    }

    if ordered.is_empty() {
        return None;
    }
    std::env::join_paths(ordered).ok()
}

/// Probes `shell` as an interactive login shell (`-ilc`) and extracts its
/// `PATH`, bounding both the shell process and stdout reader by `timeout`.
#[cfg(unix)]
pub fn probe_login_shell(shell: &Path, timeout: Duration) -> Option<OsString> {
    let deadline = Instant::now() + timeout;
    let is_fish = shell.file_name().and_then(OsStr::to_str) == Some("fish");
    let command = if is_fish {
        "printf '__SPARK_PATH_START__%s__SPARK_PATH_END__' (string join : $PATH)"
    } else {
        "printf '__SPARK_PATH_START__%s__SPARK_PATH_END__' \"$PATH\""
    };

    let mut child = spark_common::background_command(shell)
        .args(["-ilc", command])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;

    let mut stdout = child.stdout.take()?;
    let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(1);
    // ponytail: intentionally detached reader thread; if a backgrounded child
    // inherits stdout and blocks forever, never join it on startup.
    let _ = std::thread::Builder::new()
        .name("spark-gui-path-reader".to_string())
        .spawn(move || {
            let mut collected = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                match stdout.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(read) => {
                        let remaining_cap = MAX_PROBE_STDOUT_BYTES.saturating_sub(collected.len());
                        if remaining_cap == 0 {
                            break;
                        }
                        let take = read.min(remaining_cap);
                        collected.extend_from_slice(&chunk[..take]);
                        if find_subslice(&collected, PATH_END_SENTINEL).is_some() {
                            break;
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            let _ = tx.send(collected);
        });

    let remaining = deadline.saturating_duration_since(Instant::now());
    let received = rx.recv_timeout(remaining).ok();
    let extracted = received.as_deref().and_then(extract_sentinel_path);

    if extracted.is_some() {
        let grace_deadline = deadline.min(Instant::now() + Duration::from_millis(50));
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if Instant::now() < grace_deadline => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
            }
        }
    } else {
        let _ = child.kill();
        let _ = child.wait();
    }

    extracted
}

#[cfg(unix)]
fn resolve_login_shell() -> PathBuf {
    if let Some(shell) = std::env::var_os("SHELL") {
        let path = PathBuf::from(shell);
        if path.is_absolute() && is_executable_file(&path) {
            return path;
        }
    }
    #[cfg(target_os = "macos")]
    {
        let zsh = PathBuf::from("/bin/zsh");
        if is_executable_file(&zsh) {
            return zsh;
        }
    }
    PathBuf::from("/bin/sh")
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|meta| meta.is_file() && (meta.permissions().mode() & 0o111 != 0))
        .unwrap_or(false)
}

#[cfg(unix)]
fn default_fallback_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/opt/homebrew/sbin"),
        PathBuf::from("/usr/local/bin"),
    ];
    if let Some(home) = std::env::var_os("HOME").filter(|value| !value.is_empty()) {
        let home = PathBuf::from(home);
        dirs.push(home.join(".local/bin"));
        dirs.push(home.join(".cargo/bin"));
    }
    dirs
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn rfind_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(haystack.len());
    }
    haystack
        .windows(needle.len())
        .rposition(|window| window == needle)
}
