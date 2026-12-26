use std::path::Path;

use serde::{Deserialize, Serialize};
use tauri_plugin_updater::Update;

pub const UNCONFIGURED_UPDATER_MESSAGE: &str =
    "Desktop updates are not configured in this build. Install an official signed release to enable automatic updates.";

/// Explicit updater target for Linux per-user tarball releases.
///
/// Legacy AppImage builds fall back to `linux-x86_64` in `latest.json`, so
/// tarball builds request a distinct target key and never share `linux-x86_64`.
#[cfg(target_os = "linux")]
pub fn linux_updater_target() -> String {
    format!("linux-{}-tar", std::env::consts::ARCH)
}

/// Builds the Tauri updater plugin configured for the current platform's
/// artifact target.
pub fn updater_plugin_builder() -> tauri_plugin_updater::Builder {
    let builder = tauri_plugin_updater::Builder::new();
    #[cfg(target_os = "linux")]
    let builder = builder.target(linux_updater_target());
    builder
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveWorkSummary {
    pub active_sessions: usize,
}

impl ActiveWorkSummary {
    pub fn has_active_work(&self) -> bool {
        self.active_sessions > 0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DesktopUpdaterState {
    Idle,
    Unconfigured {
        message: String,
    },
    UpToDate,
    Available {
        version: String,
        notes: Option<String>,
        pub_date: Option<String>,
        release_url: Option<String>,
    },
    Error {
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopUpdaterStatus {
    pub current_version: String,
    pub state: DesktopUpdaterState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InstallUpdateOutcome {
    BlockedByActiveWork { active_work: ActiveWorkSummary },
    Restarting,
}

pub struct UpdaterRuntime {
    status: DesktopUpdaterStatus,
    pending_update: Option<(Update, Option<Vec<u8>>)>,
}

impl UpdaterRuntime {
    pub fn configured(current_version: impl Into<String>) -> Self {
        Self {
            status: DesktopUpdaterStatus {
                current_version: current_version.into(),
                state: DesktopUpdaterState::Idle,
            },
            pending_update: None,
        }
    }

    pub fn unconfigured(current_version: impl Into<String>) -> Self {
        Self {
            status: DesktopUpdaterStatus {
                current_version: current_version.into(),
                state: DesktopUpdaterState::Unconfigured {
                    message: UNCONFIGURED_UPDATER_MESSAGE.to_string(),
                },
            },
            pending_update: None,
        }
    }

    pub fn status(&self) -> DesktopUpdaterStatus {
        self.status.clone()
    }

    /// Tauri checks the signature before returning the bytes. Keep them in
    /// memory so the installer consumes exactly what we verified.
    pub async fn download_pending(&mut self) -> Result<(), String> {
        let Some((update, bytes)) = &mut self.pending_update else {
            return Err(
                "No update is ready to install. Check for updates before installing.".into(),
            );
        };
        if bytes.is_none() {
            match update.download(|_, _| {}, || {}).await {
                Ok(payload) => *bytes = Some(payload),
                Err(error) => {
                    let message = format!("Unable to download and verify update: {error}");
                    self.record_error(message.clone());
                    return Err(message);
                }
            }
        }
        Ok(())
    }

    pub fn record_available(
        &mut self,
        update: Update,
        endpoints: &[String],
    ) -> DesktopUpdaterStatus {
        let version = update.version.clone();
        let notes = update
            .body
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(ToOwned::to_owned);
        let pub_date = update.date.as_ref().map(|date| date.to_string());
        let release_url = release_url_from_endpoints(endpoints, &version);
        self.pending_update = Some((update, None));
        self.status.state = DesktopUpdaterState::Available {
            version,
            notes,
            pub_date,
            release_url,
        };
        self.status.clone()
    }

    pub fn record_up_to_date(&mut self) -> DesktopUpdaterStatus {
        self.pending_update = None;
        self.status.state = DesktopUpdaterState::UpToDate;
        self.status.clone()
    }

    pub fn record_error(&mut self, message: impl Into<String>) -> DesktopUpdaterStatus {
        self.pending_update = None;
        self.status.state = DesktopUpdaterState::Error {
            message: message.into(),
        };
        self.status.clone()
    }
}

/// Returns the configured non-empty updater endpoint URLs only when both
/// `plugins.updater.pubkey` and `plugins.updater.endpoints` are configured.
pub fn configured_updater_endpoints(config: &tauri::Config) -> Option<Vec<String>> {
    if config.identifier == crate::PREVIEW_ID {
        return None;
    }
    let updater = config.plugins.0.get("updater")?.as_object()?;
    let pubkey = updater
        .get("pubkey")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())?;
    let _ = pubkey;
    let endpoints: Vec<String> = updater
        .get("endpoints")
        .and_then(|value| value.as_array())?
        .iter()
        .filter_map(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    if endpoints.is_empty() {
        None
    } else {
        Some(endpoints)
    }
}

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

/// Inspects `$SPARK_HOME/state.sqlite3` in a single read snapshot for unsettled
/// conversations.
pub fn read_active_work(data_dir: &Path) -> Result<ActiveWorkSummary, String> {
    let db = spark_storage::StateDatabase::open_shared(data_dir)
        .map_err(|e| format!("Unable to inspect active Spark work before updating: {e}"))?;
    db.read(|tx| {
        Ok(ActiveWorkSummary {
            active_sessions: tx.unsettled_conversations()?.len(),
        })
    })
    .map_err(|e| format!("Unable to read active Spark work before updating: {e}"))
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

/// Hold the same lock from the version check through installation. Another
/// window or linked machine can check for a newer release during confirmation.
pub fn lock_install<'a>(
    runtime: &'a tokio::sync::Mutex<UpdaterRuntime>,
    expected_version: &str,
) -> Result<tokio::sync::MutexGuard<'a, UpdaterRuntime>, spark_http::DesktopUpdateError> {
    let guard = runtime
        .try_lock()
        .map_err(|_| spark_http::DesktopUpdateError::Busy)?;
    if !matches!(&guard.pending_update, Some((update, _)) if update.version == expected_version) {
        return Err(spark_http::DesktopUpdateError::StaleVersion);
    }
    Ok(guard)
}

pub async fn install_update_with_hooks<InstallFn, RestartFn>(
    mut guard: tokio::sync::MutexGuard<'_, UpdaterRuntime>,
    data_dir: &Path,
    force_with_active_work: bool,
    apply_install: InstallFn,
    on_restart: RestartFn,
) -> Result<InstallUpdateOutcome, String>
where
    InstallFn: FnOnce(&Update, Vec<u8>) -> Result<(), String>,
    RestartFn: FnOnce(),
{
    if let DesktopUpdaterState::Unconfigured { message } = &guard.status.state {
        return Err(message.clone());
    }

    // Other platforms download on demand. Check for active work on both
    // sides of that download and immediately before a staged Windows install.
    if !force_with_active_work && matches!(guard.pending_update, Some((_, None))) {
        let active_work = read_active_work(data_dir)?;
        if active_work.has_active_work() {
            return Ok(InstallUpdateOutcome::BlockedByActiveWork { active_work });
        }
    }
    guard.download_pending().await?;
    if !force_with_active_work {
        let active_work = read_active_work(data_dir)?;
        if active_work.has_active_work() {
            return Ok(InstallUpdateOutcome::BlockedByActiveWork { active_work });
        }
    }

    let Some((update, Some(bytes))) = guard.pending_update.take() else {
        return Err("No verified update is ready to install.".into());
    };
    if let Err(error) = apply_install(&update, bytes) {
        guard.record_error(error.clone());
        return Err(error);
    }
    on_restart();
    Ok(InstallUpdateOutcome::Restarting)
}
