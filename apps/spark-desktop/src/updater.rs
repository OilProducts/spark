use std::path::Path;

use serde::{Deserialize, Serialize};
use tauri_plugin_updater::Update;

pub const UNCONFIGURED_UPDATER_MESSAGE: &str =
    "Desktop updates are not configured in this build. Install an official signed release to enable automatic updates.";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveWorkSummary {
    pub active_runs: usize,
    pub active_sessions: usize,
}

impl ActiveWorkSummary {
    pub fn has_active_work(&self) -> bool {
        self.active_runs > 0 || self.active_sessions > 0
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
    pending_update: Option<Update>,
    installing: bool,
}

impl UpdaterRuntime {
    pub fn configured(current_version: impl Into<String>) -> Self {
        Self {
            status: DesktopUpdaterStatus {
                current_version: current_version.into(),
                state: DesktopUpdaterState::Idle,
            },
            pending_update: None,
            installing: false,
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
            installing: false,
        }
    }

    pub fn status(&self) -> DesktopUpdaterStatus {
        self.status.clone()
    }

    pub fn is_installing(&self) -> bool {
        self.installing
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
        self.pending_update = Some(update);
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

/// Inspects `$SPARK_HOME/state.sqlite3` in a single read snapshot for active
/// root runs (queued, running, waiting, cancel_requested) and unsettled
/// conversations.
pub fn read_active_work(data_dir: &Path) -> Result<ActiveWorkSummary, String> {
    let db = spark_storage::StateDatabase::open_shared(data_dir)
        .map_err(|e| format!("Unable to inspect active Spark work before updating: {e}"))?;
    db.read(|tx| {
        Ok(ActiveWorkSummary {
            active_runs: tx.active_root_run_ids()?.len(),
            active_sessions: tx.unsettled_conversations()?.len(),
        })
    })
    .map_err(|e| format!("Unable to read active Spark work before updating: {e}"))
}

/// Orchestrates active-work gating (pre-download and post-download), signed
/// download verification, install, and restart through injectable hooks.
pub async fn install_update_with_hooks<InstallFn, RestartFn>(
    runtime: &tokio::sync::Mutex<UpdaterRuntime>,
    data_dir: &Path,
    force_with_active_work: bool,
    apply_install: InstallFn,
    on_restart: RestartFn,
) -> Result<InstallUpdateOutcome, String>
where
    InstallFn: FnOnce(&Update, Vec<u8>) -> Result<(), String>,
    RestartFn: FnOnce(),
{
    {
        let mut guard = runtime.lock().await;
        if let DesktopUpdaterState::Unconfigured { message } = &guard.status.state {
            return Err(message.clone());
        }
        if guard.installing {
            return Err("An update installation is already in progress.".to_string());
        }
        if guard.pending_update.is_none() {
            return Err(
                "No update is ready to install. Check for updates before installing.".to_string(),
            );
        }
        guard.installing = true;
    }

    if !force_with_active_work {
        let counts = match read_active_work(data_dir) {
            Ok(counts) => counts,
            Err(error) => {
                let mut guard = runtime.lock().await;
                guard.installing = false;
                return Err(error);
            }
        };
        if counts.has_active_work() {
            let mut guard = runtime.lock().await;
            guard.installing = false;
            return Ok(InstallUpdateOutcome::BlockedByActiveWork {
                active_work: counts,
            });
        }
    }

    let update = {
        let mut guard = runtime.lock().await;
        match guard.pending_update.take() {
            Some(update) => update,
            None => {
                guard.installing = false;
                return Err(
                    "No update is ready to install. Check for updates before installing."
                        .to_string(),
                );
            }
        }
    };

    let bytes = match update.download(|_, _| {}, || {}).await {
        Ok(bytes) => bytes,
        Err(error) => {
            let message = format!("Unable to download and verify update: {error}");
            let mut guard = runtime.lock().await;
            guard.installing = false;
            guard.record_error(message.clone());
            return Err(message);
        }
    };

    if !force_with_active_work {
        let counts = match read_active_work(data_dir) {
            Ok(counts) => counts,
            Err(error) => {
                let mut guard = runtime.lock().await;
                guard.pending_update = Some(update);
                guard.installing = false;
                return Err(error);
            }
        };
        if counts.has_active_work() {
            let mut guard = runtime.lock().await;
            guard.pending_update = Some(update);
            guard.installing = false;
            return Ok(InstallUpdateOutcome::BlockedByActiveWork {
                active_work: counts,
            });
        }
    }

    if let Err(error) = apply_install(&update, bytes) {
        let mut guard = runtime.lock().await;
        guard.installing = false;
        guard.record_error(error.clone());
        return Err(error);
    }

    on_restart();

    let mut guard = runtime.lock().await;
    guard.installing = false;
    Ok(InstallUpdateOutcome::Restarting)
}
