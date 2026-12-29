//! Native desktop installation and signed updates.
#[cfg(target_os = "linux")]
#[path = "linux_install.rs"]
mod linux_install;

#[cfg(target_os = "linux")]
use crate::{APP_ID, TITLE};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
#[cfg(target_os = "linux")]
pub(super) use linux_install::relaunch;
#[cfg(target_os = "linux")]
use linux_install::{Installation, validate_staged_pair};
use minisign_verify::{PublicKey, Signature};
use reqwest::{Client, Url};
use semver::Version;
use serde::Deserialize;
use serde_json::{Value, json};
use spark_http::{
    DesktopUpdateAction as Action, DesktopUpdateError as Error, DesktopUpdater, SPARK_VERSION,
};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::{Mutex, SetOnce, mpsc};

#[path = "update_helpers.rs"]
mod helpers;

#[cfg(unix)]
type Restart = PathBuf;
#[cfg(windows)]
type Restart = Vec<u8>;
pub(super) static RESTART: SetOnce<Restart> = SetOnce::const_new();

enum Update {
    Stale,
    Blocked(usize),
    Ready(Restart),
}

#[cfg(windows)]
pub(super) use helpers::launch_windows_installer;

#[cfg(any(windows, test))]
fn windows_installer(archive: Vec<u8>) -> Result<Vec<u8>> {
    // Reject a signed package for the wrong platform before committing to quit.
    ensure!(archive.starts_with(b"MZ"), "Expected a Windows executable");
    Ok(archive)
}

#[cfg(target_os = "linux")]
fn installation() -> Result<Installation> {
    Ok(profile_installation(Installation::from_env()?))
}

#[cfg(target_os = "linux")]
fn profile_installation(system: Installation) -> Installation {
    if !cfg!(feature = "preview") {
        return system;
    }
    let root = system.root.with_file_name(APP_ID);
    Installation {
        launcher: system.launcher.with_file_name(format!("{APP_ID}.desktop")),
        icon_theme: system.icon_theme,
        app_name: TITLE,
        app_id: APP_ID,
        ..Installation::new(&root, &root)
    }
}

#[cfg(target_os = "linux")]
pub(super) fn install() -> Result<()> {
    let path = std::env::current_exe()?;
    let summary = installation()?.install_from_directory(
        path.parent().context("Missing package directory")?,
        SPARK_VERSION,
        validate_staged_pair,
    )?;
    println!(
        "Installed {TITLE} {SPARK_VERSION}. Open {TITLE} from Applications or run {}",
        summary.current_desktop.display()
    );
    Ok(())
}

#[cfg(target_os = "linux")]
fn managed() -> Result<Installation> {
    let pair = installation()?;
    let exe = std::env::current_exe()?;
    pair.verify_managed_exe(&exe).map_err(anyhow::Error::msg)?;
    ensure!(exe == pair.current_desktop().canonicalize()?);
    Ok(pair)
}

pub(super) fn supports_updates() -> bool {
    if cfg!(feature = "preview") {
        return false;
    }
    #[cfg(target_os = "linux")]
    return cfg!(target_arch = "x86_64") && managed().is_ok();
    #[cfg(target_os = "macos")]
    return app_bundle().is_ok();
    #[cfg(windows)]
    return cfg!(target_arch = "x86_64");
}

#[derive(Deserialize)]
struct Release {
    version: String,
    notes: Option<String>,
    platforms: std::collections::HashMap<String, Package>,
}

#[derive(Deserialize)]
struct Package {
    url: String,
    signature: String,
}

fn decode(text: &str) -> Result<String> {
    Ok(String::from_utf8(STANDARD.decode(text.trim())?)?)
}

async fn download(url: &str, limit: usize) -> Result<Vec<u8>> {
    let url = Url::parse(url)?;
    // Only debug fixtures can serve test packages over loopback HTTP.
    let fixture =
        cfg!(debug_assertions) && url.scheme() == "http" && url.host_str() == Some("127.0.0.1");
    ensure!(url.scheme() == "https" || fixture);
    let redirects = if fixture {
        reqwest::redirect::Policy::none()
    } else {
        reqwest::redirect::Policy::limited(10)
    };
    let client = Client::builder()
        .redirect(redirects)
        .https_only(!fixture)
        .timeout(Duration::from_secs(600))
        .build()?;
    let mut response = client.get(url).send().await?.error_for_status()?;
    ensure!(response.status().is_success());
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(chunk.len() <= limit - bytes.len());
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

struct Upgrade {
    version: String,
    notes: Option<String>,
    package: Package,
}

const KEY: Option<&str> = option_env!("SPARK_UPDATER_PUBKEY");

fn feed() -> &'static str {
    option_env!("SPARK_UPDATE_URL")
        .or(option_env!("SPARK_GPUI_UPDATE_URL"))
        .unwrap_or("https://github.com/OilProducts/spark/releases/latest/download/latest.json")
}

async fn release() -> Result<Option<(Upgrade, PublicKey)>> {
    let key = PublicKey::decode(&decode(KEY.context("Missing key")?)?)?;
    let bytes = download(feed(), 1024 * 1024).await?;
    Ok(upgrade(&bytes, SPARK_VERSION)?.map(|release| (release, key)))
}

#[cfg(target_os = "linux")]
const TARGET: &str = "linux-x86_64-tar";
#[cfg(windows)]
const TARGET: &str = "windows-x86_64";
#[cfg(all(target_os = "macos", target_arch = "x86_64"))]
const TARGET: &str = "darwin-x86_64";
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
const TARGET: &str = "darwin-aarch64";

fn upgrade(bytes: &[u8], current: &str) -> Result<Option<Upgrade>> {
    let mut feed: Release = serde_json::from_slice(bytes)?;
    if Version::parse(&feed.version)? <= Version::parse(current)? {
        return Ok(None);
    }
    let package = feed
        .platforms
        .remove(TARGET)
        .context("No package for this desktop")?;
    Ok(Some(Upgrade {
        version: feed.version,
        notes: feed.notes,
        package,
    }))
}

fn verify_archive(key: &PublicKey, signature: &str, version: &str, archive: &[u8]) -> Result<()> {
    let signature = Signature::decode(signature)?;
    key.verify(archive, &signature, true)?;
    let signed = signature
        .trusted_comment()
        .split('\t')
        .find_map(|s| s.strip_prefix("version:"))
        .context("Missing signed version")?;
    ensure!(signed.strip_prefix('v').unwrap_or(signed) == version);
    Ok(())
}

pub(super) fn notes_url(version: &str) -> Option<String> {
    helpers::release_url_from_endpoints(&[feed().to_owned()], version)
}

async fn check() -> Result<Value> {
    Ok(match release().await? {
        Some((offer, _)) => json!({"kind":"available", "version":offer.version,
            "notes":offer.notes, "release_url":notes_url(&offer.version)}),
        None => json!({"kind":"up_to_date"}),
    })
}

pub(super) fn updater(home: &Path) -> Option<DesktopUpdater> {
    if feed().trim().is_empty() || !KEY.is_some_and(|s| !s.trim().is_empty()) || !supports_updates()
    {
        return None;
    }
    let home = home.to_owned();
    // The shipping client reads the last check when it opens a paired desktop.
    let status = Arc::new(Mutex::new(json!({"kind":"idle"})));
    Some(Arc::new(move |action| {
        let status = status.clone();
        let home = home.clone();
        Box::pin(async move {
            let mut state = status.try_lock_owned().map_err(|_| Error::Busy)?;
            if RESTART.get().is_some() {
                return Err(Error::Busy);
            }
            // Installation must keep the lock even if a requesting peer disconnects.
            let (reply, mut response) = mpsc::channel(1);
            tokio::spawn(async move {
                let result = respond(&mut state, home, action).await;
                deliver(result, reply, &RESTART).await;
            });
            response.recv().await.ok_or(Error::Failed)?
        })
    }))
}

// Wait for the caller to take the reply or disconnect before waking the window.
// Only the HTTP server can flush it to the wire. A peer can still lose the reply.
async fn deliver(
    result: Result<(Value, Option<Restart>), Error>,
    reply: mpsc::Sender<Result<Value, Error>>,
    restart: &SetOnce<Restart>,
) {
    match result {
        Ok((value, Some(target))) => {
            let _ = reply.send(Ok(value)).await;
            reply.closed().await;
            restart
                .set(target)
                .expect("updater holds the exclusive lock");
        }
        other => {
            let _ = reply.send(other.map(|(value, _)| value)).await;
        }
    }
}

async fn respond(
    state: &mut Value,
    home: PathBuf,
    action: Action,
) -> Result<(Value, Option<Restart>), Error> {
    let failed = |error: anyhow::Error| {
        // A native error may contain local paths or download URLs.
        eprintln!("Desktop update failed: {error:#}");
        Error::Failed
    };
    match action {
        Action::Status {} => (),
        Action::Check {} => {
            *state = json!({"kind":"idle"});
            *state = check().await.map_err(failed)?;
        }
        Action::Install {
            expected_version,
            force_with_active_work,
        } => {
            if state["kind"] != "available" || state["version"] != expected_version {
                return Err(Error::StaleVersion);
            }
            match update(home, &expected_version, force_with_active_work)
                .await
                .map_err(failed)?
            {
                Update::Stale => {
                    *state = json!({"kind":"idle"});
                    return Err(Error::StaleVersion);
                }
                Update::Blocked(count) => {
                    return Ok((
                        json!({"kind":"blocked_by_active_work","active_work":{"active_sessions":count}}),
                        None,
                    ));
                }
                Update::Ready(target) => {
                    *state = json!({"kind":"restarting"});
                    return Ok((state.clone(), Some(target)));
                }
            }
        }
    }
    Ok((
        json!({"current_version":SPARK_VERSION, "state":state}),
        None,
    ))
}

fn active(home: &Path) -> Result<usize> {
    Ok(spark_storage::StateDatabase::open_shared(home)?
        .read(|tx| Ok(tx.unsettled_conversations()?.len()))?)
}

async fn update(home: PathBuf, expected: &str, force: bool) -> Result<Update> {
    if !force {
        let path = home.clone();
        let count = tokio::task::spawn_blocking(move || active(&path)).await??;
        if count > 0 {
            return Ok(Update::Blocked(count));
        }
    }
    let Some((offer, key)) = release().await?.filter(|(o, _)| o.version == expected) else {
        return Ok(Update::Stale);
    };
    let Upgrade {
        version, package, ..
    } = offer;
    let archive = download(&package.url, 512 * 1024 * 1024).await?;
    tokio::task::spawn_blocking(move || {
        verify_archive(&key, &decode(&package.signature)?, &version, &archive)?;
        if !force {
            let count = active(&home)?;
            if count > 0 {
                return Ok(Update::Blocked(count));
            }
        }
        #[cfg(windows)]
        let target = windows_installer(archive);

        #[cfg(unix)]
        let target = apply(&archive, &version);
        target.map(Update::Ready)
    })
    .await?
}

#[cfg(target_os = "linux")]
fn apply(archive: &[u8], version: &str) -> Result<PathBuf> {
    let dir = managed()?.apply_update_archive(archive, version, validate_staged_pair)?;
    Ok(dir.join("spark-desktop"))
}

#[cfg(target_os = "macos")]
fn app_bundle() -> Result<PathBuf> {
    use rustix::fs::{Access, access};
    let exe = std::env::current_exe()?;
    let bundle = exe.ancestors().nth(3).context("Missing app bundle")?;
    ensure!(bundle.ends_with("Spark.app") && exe == bundle.join("Contents/MacOS/spark-desktop"));
    access(
        bundle.parent().context("Missing install directory")?,
        Access::WRITE_OK | Access::EXEC_OK,
    )?;
    Ok(bundle.to_owned())
}

#[cfg(target_os = "macos")]
fn apply(archive: &[u8], version: &str) -> Result<PathBuf> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    use std::process::Command;
    let app = app_bundle()?;
    let staging = tempfile::tempdir_in(app.parent().context("Missing install directory")?)?;
    tar::Archive::new(flate2::read::GzDecoder::new(archive)).unpack(staging.path())?;
    let next = staging.path().join("Spark.app");
    let bin = next.join("Contents/MacOS");
    for name in ["spark-desktop", "spark"] {
        let check = Command::new(bin.join(name)).arg("--version").output()?;
        ensure!(
            check.status.success()
                && std::str::from_utf8(&check.stdout)?.trim() == format!("{name} {version}")
        );
    }
    // One filesystem exchange keeps the previous app in place if activation fails.
    renameat_with(CWD, &next, CWD, &app, RenameFlags::EXCHANGE)?;
    drop(staging);
    Ok(app)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "preview")]
    #[test]
    fn preview_has_no_local_update_control_or_server_updater() {
        assert!(!supports_updates());
        assert!(updater(Path::new(".")).is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_install_keeps_the_profile_pair_launcher_and_icon_together() -> Result<()> {
        use std::fs;
        let dir = tempfile::tempdir()?;
        let data = dir.path().join("data");
        let pair = profile_installation(Installation::new(dir.path(), &data));
        let (id, name, icon): (_, _, &[u8]) = if cfg!(feature = "preview") {
            (
                "spark-preview",
                "Spark Preview",
                include_bytes!("../icons/preview/128x128@2x.png"),
            )
        } else {
            (
                "spark-desktop",
                "Spark",
                include_bytes!("../icons/128x128@2x.png"),
            )
        };
        fs::write(dir.path().join("spark"), "cli")?;
        fs::write(dir.path().join("spark-desktop"), "desktop")?;
        let installed = pair.install_from_directory(dir.path(), SPARK_VERSION, |_, _| Ok(()))?;
        assert_eq!(
            installed.current_desktop,
            data.join(if cfg!(feature = "preview") {
                "spark-preview/spark"
            } else {
                "spark"
            })
            .join("current/spark-desktop")
        );
        assert_eq!(
            installed.launcher,
            data.join(format!("applications/{id}.desktop"))
        );
        let entry = fs::read_to_string(installed.launcher)?;
        assert!(entry.contains(&format!("Name={name}\n")));
        assert!(entry.contains(&format!("Icon={id}\nStartupWMClass={id}\n")));
        assert_eq!(
            fs::read(data.join(format!("icons/hicolor/256x256/apps/{id}.png")))?,
            icon
        );
        assert_eq!(
            dir.path().join(".local/bin/spark").is_symlink(),
            !cfg!(feature = "preview")
        );
        Ok(())
    }

    #[test]
    fn windows_stages_the_verified_bytes_without_launching() {
        assert!(windows_installer(b"wrong package".to_vec()).is_err());
        let bytes = b"MZ test package";
        assert_eq!(windows_installer(bytes.to_vec()).unwrap(), bytes);
    }

    #[test]
    fn restart_waits_for_the_caller_to_receive_or_disconnect() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        runtime.block_on(async {
            for connected in [true, false] {
                let restart = SetOnce::new();
                let (send, mut receive) = mpsc::channel(1);
                let message = json!({"kind":"restarting"});
                let target = Restart::default();
                let delivery = deliver(Ok((message.clone(), Some(target))), send, &restart);
                let caller = async {
                    if connected {
                        assert_eq!(receive.recv().await.unwrap().unwrap(), message);
                    }
                    assert!(restart.get().is_none());
                    drop(receive);
                };
                futures_util::future::join(delivery, caller).await;
                assert!(restart.get().is_some());
            }
        });
    }

    #[test]
    fn only_a_newer_matching_package_is_offered() -> Result<()> {
        let feed =
            json!({"version":"1.10.0","platforms":{(TARGET):{"url":"test","signature":"test"}}})
                .to_string();
        let feed = feed.as_bytes();
        assert!(upgrade(feed, "1.9.0")?.is_some());
        assert!(upgrade(feed, "1.10.0")?.is_none());
        assert!(upgrade(feed, "2.0.0")?.is_none());
        assert!(upgrade(br#"{"version":"2.0.0","platforms":{}}"#, "1.0.0").is_err());
        Ok(())
    }

    #[test]
    fn signature_binds_the_bytes_and_version_to_the_configured_key() -> Result<()> {
        // Disposable test key, signing the seven bytes "archive".
        let key =
            PublicKey::from_base64("RWR0ZXN0LWtlefyYkyaUPNtfZXmWoteqkiWU8PHdUGI6uuZniDtyfQK4")?;
        let other =
            PublicKey::from_base64("RWR0ZXN0LWtleRE60jE0a9fhYE5zKBcPZKNhNlq6LxUvwW1ZjiV0Rv+2")?;
        let signature = "untrusted comment: test
RUR0ZXN0LWtleYTUEysh8lRpGeDImXOCy+iCZzerbABpYIzojoCflWQ8tkEgQYHrO5sKAYnlUBosqEWkYUzIRsVVY0AGpNGnLg8=
trusted comment: file:Spark.tar.gz\tversion:1.2.3
m9W3rJaiDxux+BIR7lFy/bNcHd+XHyqXTfa3EcVJ8r4VyRAIEz12SBiRl0yanAJwy9Zk2cM0EcarxrK6VMG5CA==";
        verify_archive(&key, signature, "1.2.3", b"archive")?;
        assert!(verify_archive(&key, signature, "1.2.3", b"changed").is_err());
        assert!(verify_archive(&other, signature, "1.2.3", b"archive").is_err());
        assert!(verify_archive(&key, signature, "1.2.4", b"archive").is_err());
        Ok(())
    }

    #[test]
    fn status_and_install_refer_to_the_same_offer() -> Result<()> {
        let runtime = tokio::runtime::Builder::new_current_thread().build()?;
        let mut state = json!({"kind":"available","version":"1.2.3"});
        let home = tempfile::tempdir()?;
        let (status, restart) = runtime
            .block_on(respond(
                &mut state,
                home.path().to_owned(),
                Action::Status {},
            ))
            .unwrap();
        assert!(restart.is_none());
        assert_eq!(
            status,
            json!({"current_version":SPARK_VERSION,"state":state})
        );
        let action = Action::Install {
            expected_version: "1.2.2".into(),
            force_with_active_work: true,
        };
        assert!(matches!(
            runtime.block_on(respond(&mut state, home.path().to_owned(), action)),
            Err(Error::StaleVersion)
        ));
        Ok(())
    }

    #[test]
    fn active_work_requires_confirmation_before_download() -> Result<()> {
        use spark_storage::conversation::{Admission, MessageInput};
        let home = tempfile::tempdir()?;
        let project = tempfile::tempdir()?;
        let path = project.path().to_str().unwrap();
        spark_storage::ProjectRegistry::new(home.path()).ensure_project_paths(path)?;
        let store = spark_storage::ConversationStore::open(home.path())?;
        let repo = spark_storage::ConversationRepository::new(store);
        assert_eq!(active(home.path())?, 0);
        repo.accept_message(
            "chat",
            path,
            MessageInput {
                admission: Admission::Start,
                user_turn_id: "user".into(),
                content: "Hello".into(),
                attachments: None,
                client_request_sha256: None,
                expected_settings_revision: 0,
                settings: Default::default(),
                held: false,
                assistant_turn_id: "assistant".into(),
                execution_settings: serde_json::json!({}),
            },
        )?;
        let runtime = tokio::runtime::Builder::new_current_thread().build()?;
        let mut state = json!({"kind":"available","version":"1.2.3"});
        let action = Action::Install {
            expected_version: "1.2.3".into(),
            force_with_active_work: false,
        };
        let (result, restart) = runtime
            .block_on(respond(&mut state, home.path().to_owned(), action))
            .unwrap();
        assert!(restart.is_none());
        assert_eq!(
            result,
            json!({"kind":"blocked_by_active_work","active_work":{"active_sessions":1}})
        );
        assert_eq!(state["version"], "1.2.3");
        Ok(())
    }
}

#[cfg(test)]
#[path = "../tests/contracts/updater.rs"]
mod release_tests;
