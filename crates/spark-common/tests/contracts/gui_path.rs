use std::fs;
#[cfg(unix)]
use std::time::{Duration, Instant};

#[test]
fn gui_path_extracts_sentinel_path_ignoring_rc_noise() {
    use spark_common::gui_path::extract_sentinel_path;

    let noisy = b"Welcome to zsh!\nmotd line\n__SPARK_PATH_START__/opt/homebrew/bin:/usr/local/bin:/usr/bin__SPARK_PATH_END__\nbye\n";
    assert_eq!(
        extract_sentinel_path(noisy),
        Some(std::ffi::OsString::from(
            "/opt/homebrew/bin:/usr/local/bin:/usr/bin"
        ))
    );
    assert_eq!(extract_sentinel_path(b"no sentinels here"), None);
    assert_eq!(
        extract_sentinel_path(b"__SPARK_PATH_START____SPARK_PATH_END__"),
        None
    );
}

#[test]
fn gui_path_merges_shell_before_existing_and_existing_fallbacks_with_dedup() {
    use spark_common::gui_path::merge_paths;

    let temp = tempfile::tempdir().expect("tempdir");
    let shell_bin = temp.path().join("shell-bin");
    let shared_bin = temp.path().join("shared-bin");
    let existing_bin = temp.path().join("existing-bin");
    let fallback_bin = temp.path().join("fallback-bin");
    let missing_fallback = temp.path().join("missing-bin");
    for dir in [&shell_bin, &shared_bin, &existing_bin, &fallback_bin] {
        fs::create_dir_all(dir).expect("create bin dir");
    }

    let shell_path = std::env::join_paths([&shell_bin, &shared_bin]).expect("join shell path");
    let existing_path =
        std::env::join_paths([&shared_bin, &existing_bin]).expect("join existing path");
    let merged = merge_paths(
        Some(shell_path.as_os_str()),
        Some(existing_path.as_os_str()),
        &[shared_bin.clone(), fallback_bin.clone(), missing_fallback],
    )
    .expect("merged path");

    let entries: Vec<std::path::PathBuf> = std::env::split_paths(&merged).collect();
    assert_eq!(
        entries,
        vec![shell_bin, shared_bin, existing_bin, fallback_bin]
    );
}

#[cfg(unix)]
#[test]
fn gui_path_probes_interactive_login_shell_and_bounds_hangs_and_background_stdout() {
    use spark_common::gui_path::probe_login_shell;
    use std::os::unix::fs::PermissionsExt;

    // Use checked-in executables so parallel spawns can't inherit a writable
    // descriptor for a freshly created script and cause ETXTBSY on Linux.
    let probe = |name: &str, timeout| {
        let shell = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name);
        // A failed spawn also returns None, which could pass the timeout cases.
        let meta = fs::metadata(&shell).expect(name);
        assert!(
            meta.is_file() && meta.permissions().mode() & 0o111 != 0,
            "{name} must be executable"
        );
        probe_login_shell(&shell, timeout)
    };

    // Verify the interactive login flags and ignore shell startup noise.
    assert_eq!(
        probe("fake-interactive-shell", Duration::from_secs(2)),
        Some(std::ffi::OsString::from("/interactive/rc/bin:/usr/bin"))
    );

    // Either the shell or a background child can hold stdout open indefinitely.
    for name in ["fake-hanging-shell", "fake-bg-hang-shell"] {
        let started = Instant::now();
        assert_eq!(probe(name, Duration::from_millis(200)), None, "{name}");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "{name} probe took {:?}",
            started.elapsed()
        );
    }

    // A sentinel lets the probe finish even while a child holds stdout open.
    let started = Instant::now();
    assert_eq!(
        probe("fake-bg-sentinel-shell", Duration::from_millis(500)),
        Some(std::ffi::OsString::from("/bg/holder/bin:/usr/bin"))
    );
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "bg stdout sentinel probe took {:?}",
        started.elapsed()
    );
}
