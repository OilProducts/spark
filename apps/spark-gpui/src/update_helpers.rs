/// Derives a stable GitHub release page URL (`https://github.com/<owner>/<repo>/releases/tag/v<version>`)
/// from the first configured GitHub releases endpoint.
pub fn release_url_from_endpoints(endpoints: &[String], version: &str) -> Option<String> {
    let trimmed_version = version.trim().trim_start_matches('v');
    if trimmed_version.is_empty() {
        return None;
    }
    let prefix = "https://github.com/";
    for endpoint in endpoints {
        let Some(rest) = endpoint.trim().strip_prefix(prefix) else {
            continue;
        };
        let Some((repo_slug, _)) = rest.split_once("/releases/") else {
            continue;
        };
        let mut segments = repo_slug.split('/');
        let (Some(owner), Some(repo), None) = (segments.next(), segments.next(), segments.next())
        else {
            continue;
        };
        if owner.is_empty() || repo.is_empty() {
            continue;
        }
        return Some(format!(
            "https://github.com/{owner}/{repo}/releases/tag/v{trimmed_version}"
        ));
    }
    None
}

/// Windows releases ship a single NSIS executable. Tauri's ShellExecuteW
/// cannot request the explicit job breakaway needed to survive Spark's exit.
#[cfg(windows)]
pub(crate) fn launch_windows_installer(bytes: &[u8]) -> std::io::Result<()> {
    use std::io::{Error, ErrorKind, Write};
    use std::process::Command;

    if !bytes.starts_with(b"MZ") {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "Expected a Windows installer executable",
        ));
    }
    let dir = tempfile::Builder::new()
        .prefix("Spark-updater-")
        .tempdir()?;
    let path = dir.path().join("Spark-installer.exe");
    std::fs::File::create_new(&path)?.write_all(bytes)?;
    // Silent update, relaunch on success. Spark Desktop takes no startup arguments.
    spark_agent_adapter::process_env::spawn_outside_spark_job(
        Command::new(&path).args(["/S", "/UPDATE", "/R", "/ARGS"]),
    )?;
    // NSIS reopens its executable to read the payload after launch.
    let _ = dir.keep();
    Ok(())
}
