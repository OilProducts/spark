use std::env;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use super::json::non_empty;

pub(crate) fn codex_executable() -> PathBuf {
    let explicit = env::var("SPARK_CODEX_APP_SERVER_BIN")
        .ok()
        .and_then(|value| non_empty(&value).map(str::to_string));
    let path = env::var_os("PATH");
    resolve_codex_executable(
        explicit.as_deref(),
        path.as_deref(),
        &bundled_codex_candidates(),
    )
}

fn resolve_codex_executable(
    explicit: Option<&str>,
    path: Option<&OsStr>,
    bundled_candidates: &[PathBuf],
) -> PathBuf {
    if let Some(explicit) = explicit.and_then(non_empty) {
        return PathBuf::from(explicit);
    }
    if let Some(codex) = find_complete_codex_on_path(path) {
        return codex;
    }
    if let Some(codex) = bundled_candidates
        .iter()
        .find_map(|candidate| complete_codex_candidate(candidate))
    {
        return codex;
    }
    // An npm install on Windows has only shims, which a launch of `codex.exe`
    // never finds.
    if cfg!(windows) {
        if let Some(shim) = find_codex_shim(path, &crate::local_environment::own_pathext()) {
            return shim;
        }
    }
    PathBuf::from(codex_binary_name())
}

/// The first `codex.bat` or `codex.cmd` on `path`, directory by directory in
/// `pathext`'s order, as a bare `codex` finds it past an incomplete `codex.exe`.
fn find_codex_shim(path: Option<&OsStr>, pathext: &OsStr) -> Option<PathBuf> {
    let pathext = pathext.to_string_lossy();
    let shims = pathext
        .split(';')
        .filter(|extension| {
            [".bat", ".cmd"]
                .iter()
                .any(|batch| extension.eq_ignore_ascii_case(batch))
        })
        .map(|extension| format!("codex{extension}"))
        .collect::<Vec<_>>();
    crate::local_environment::path_directories(path?).find_map(|directory| {
        shims
            .iter()
            .map(|shim| directory.join(shim))
            .find(|shim| shim.is_file())
            .map(crate::local_environment::launched)
    })
}

/// The Codex program every launch runs: the configured one, else
/// [`codex_executable`], named as discovery finds it, so a bare `codex` from
/// Settings or `SPARK_CODEX_APP_SERVER_BIN` runs a Windows `codex.cmd` shim.
pub(crate) fn codex_program(
    native: Option<&spark_common::agent_settings::NativeAgentSettings>,
) -> PathBuf {
    crate::local_environment::launch_program(
        native
            .and_then(|config| config.codex_binary.as_ref())
            .map(PathBuf::from)
            .unwrap_or_else(codex_executable),
    )
}

fn find_complete_codex_on_path(path: Option<&OsStr>) -> Option<PathBuf> {
    crate::local_environment::path_directories(path?)
        .map(|directory| directory.join(codex_binary_name()))
        .find_map(|candidate| complete_codex_candidate(&candidate))
}

fn complete_codex_candidate(candidate: &Path) -> Option<PathBuf> {
    if has_code_mode_host(candidate) {
        return Some(candidate.to_path_buf());
    }
    let canonical = spark_common::paths::canonicalize_clean(candidate).ok()?;
    has_code_mode_host(&canonical).then_some(canonical)
}

fn has_code_mode_host(codex: &Path) -> bool {
    codex.is_file()
        && codex
            .parent()
            .map(|parent| parent.join(code_mode_host_binary_name()).is_file())
            .unwrap_or(false)
}

fn codex_binary_name() -> &'static str {
    if cfg!(windows) {
        "codex.exe"
    } else {
        "codex"
    }
}

fn code_mode_host_binary_name() -> &'static str {
    if cfg!(windows) {
        "codex-code-mode-host.exe"
    } else {
        "codex-code-mode-host"
    }
}

fn bundled_codex_candidates() -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let relative_paths = [
            "Codex.app/Contents/Resources/codex",
            "ChatGPT.app/Contents/Resources/codex",
        ];
        let mut candidates = relative_paths
            .iter()
            .map(|relative| PathBuf::from("/Applications").join(relative))
            .collect::<Vec<_>>();
        if let Some(home) = env::var_os("HOME").filter(|value| !value.is_empty()) {
            let applications = PathBuf::from(home).join("Applications");
            candidates.extend(
                relative_paths
                    .iter()
                    .map(|relative| applications.join(relative)),
            );
        }
        candidates
    }
    #[cfg(not(target_os = "macos"))]
    {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn create_codex(directory: &Path, include_host: bool) -> PathBuf {
        fs::create_dir_all(directory).expect("codex directory");
        let codex = directory.join(codex_binary_name());
        fs::write(&codex, b"codex").expect("codex binary");
        if include_host {
            fs::write(directory.join(code_mode_host_binary_name()), b"host")
                .expect("code-mode host");
        }
        codex
    }

    #[test]
    fn codex_resolution_prefers_explicit_override() {
        let resolved = resolve_codex_executable(
            Some("/custom/codex"),
            Some(OsStr::new("/ignored")),
            &[PathBuf::from("/bundled/codex")],
        );
        assert_eq!(resolved, PathBuf::from("/custom/codex"));
    }

    #[test]
    fn codex_resolution_uses_complete_path_installation_first() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path_codex = create_codex(&temp.path().join("path-bin"), true);
        let bundled_codex = create_codex(&temp.path().join("bundled"), true);
        let path = env::join_paths([path_codex.parent().expect("path parent")]).expect("PATH");

        let resolved = resolve_codex_executable(None, Some(&path), &[bundled_codex]);

        assert_eq!(resolved, path_codex);
    }

    #[test]
    fn codex_resolution_uses_bundled_pair_when_path_host_is_missing() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path_codex = create_codex(&temp.path().join("path-bin"), false);
        let bundled_codex = create_codex(&temp.path().join("bundled"), true);
        let path = env::join_paths([path_codex.parent().expect("path parent")]).expect("PATH");

        let resolved =
            resolve_codex_executable(None, Some(&path), std::slice::from_ref(&bundled_codex));

        assert_eq!(resolved, bundled_codex);
    }

    #[test]
    fn codex_resolution_keeps_legacy_path_fallback_without_complete_pair() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path_codex = create_codex(&temp.path().join("path-bin"), false);
        let path = env::join_paths([path_codex.parent().expect("path parent")]).expect("PATH");

        let resolved = resolve_codex_executable(None, Some(&path), &[]);

        assert_eq!(resolved, PathBuf::from(codex_binary_name()));
    }

    /// Shims are taken directory by directory, each in `PATHEXT`'s order.
    #[test]
    fn codex_shims_follow_path_then_pathext_order() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (first, second) = (temp.path().join("first"), temp.path().join("second"));
        for shim in [
            first.join("codex"),
            second.join("codex.bat"),
            second.join("codex.cmd"),
        ] {
            fs::create_dir_all(shim.parent().unwrap()).expect("shim dir");
            fs::write(shim, "").expect("shim");
        }
        let path = env::join_paths([&first, &second]).expect("PATH");
        // Lowercase, so a case-insensitive file system returns the files as named.
        let find = |pathext: &str| find_codex_shim(Some(&path), OsStr::new(pathext));

        assert_eq!(find(".exe;.cmd;.bat"), Some(second.join("codex.cmd")));
        assert_eq!(find(".exe;.bat;.cmd"), Some(second.join("codex.bat")));
        fs::write(first.join("codex.cmd"), "").expect("earlier shim");
        assert_eq!(find(".exe;.bat;.cmd"), Some(first.join("codex.cmd")));
        assert_eq!(find(".exe"), None);
    }

    /// Discovery searches an empty `PATH` entry only as a launch does, so on
    /// Windows a `codex.bat` in Spark's own directory, which a launch never
    /// searches, diverts nothing from a later shim. A child takes that
    /// directory, which this process cannot change for its other tests.
    #[test]
    fn codex_discovery_takes_an_empty_path_entry_as_a_launch_does() {
        const PATH_VAR: &str = "SPARK_CODEX_EMPTY_PATH_ENTRY_TEST";
        let Some(path) = env::var_os(PATH_VAR) else {
            let temp = tempfile::tempdir().expect("tempdir");
            let bin = temp.path().join("bin");
            fs::create_dir_all(&bin).expect("bin dir");
            fs::write(temp.path().join("codex.bat"), "").expect("stray shim");
            fs::write(bin.join("codex.cmd"), "").expect("shim");
            let output = std::process::Command::new(env::current_exe().unwrap())
                .args([
                    "--exact",
                    "codex_app_server::executable::tests::codex_discovery_takes_an_empty_path_entry_as_a_launch_does",
                    "--nocapture",
                ])
                .current_dir(temp.path())
                .env(PATH_VAR, env::join_paths([Path::new(""), &bin]).unwrap())
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed"),
                "{stdout}\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        };
        // Lowercase, so a case-insensitive file system returns the files as named.
        let shim = find_codex_shim(Some(&path), OsStr::new(".bat;.cmd")).expect("shim");
        if cfg!(windows) {
            let bin = env::split_paths(&path).last().unwrap();
            assert_eq!(shim, bin.join("codex.cmd"));
            let resolved = resolve_codex_executable(None, Some(&path), &[]);
            let bare = crate::local_environment::find_executable_on_path("codex", Some(&path))
                .expect("bare codex");
            for found in [resolved, bare] {
                assert!(found.as_os_str().eq_ignore_ascii_case(&shim), "{found:?}");
            }
        } else {
            assert_eq!(shim, Path::new("codex.bat"));
        }
    }

    #[cfg(windows)]
    #[test]
    fn codex_resolution_falls_back_to_an_npm_shim_over_an_incomplete_codex_on_windows() {
        let temp = tempfile::tempdir().expect("tempdir");
        let incomplete = create_codex(&temp.path().join("incomplete"), false);
        let bin = temp.path().join("npm");
        fs::create_dir_all(&bin).expect("npm dir");
        // npm writes an extensionless sh script beside the shim.
        for name in ["codex", "codex.cmd"] {
            fs::write(bin.join(name), "").expect("shim");
        }
        let path = env::join_paths([incomplete.parent().unwrap(), &bin]).expect("PATH");

        let resolved = resolve_codex_executable(None, Some(&path), &[]);

        // A shim takes PATHEXT's case, which an NTFS lookup ignores.
        let same = |found: &Path, expected: PathBuf| {
            assert!(
                found.as_os_str().eq_ignore_ascii_case(&expected),
                "{found:?}"
            );
        };
        same(&resolved, bin.join("codex.cmd"));
        // An earlier batch shim comes first, as a bare `codex` finds it.
        let earlier = temp.path().join("earlier");
        fs::create_dir_all(&earlier).expect("earlier dir");
        fs::write(earlier.join("codex.bat"), "").expect("batch shim");
        let path = env::join_paths([&earlier, &bin]).expect("PATH");
        let resolved = resolve_codex_executable(None, Some(&path), &[]);
        same(&resolved, earlier.join("codex.bat"));
        let bare = crate::local_environment::find_executable_on_path("codex", Some(&path))
            .expect("bare codex");
        same(&bare, resolved);
        // A complete bundle still wins.
        let complete = create_codex(&temp.path().join("complete"), true);
        let path = env::join_paths([&bin, complete.parent().unwrap()]).expect("PATH");
        assert_eq!(resolve_codex_executable(None, Some(&path), &[]), complete);
    }
}
