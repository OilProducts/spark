//! Optional Linux package. Keep its binaries, launcher, CLI and signing key
//! independent of the shipping installation.
// This shared 2021-edition file also includes the shipping app’s command handlers.
#[allow(dead_code, clippy::collapsible_if)]
#[rustfmt::skip]
#[path = "../../spark-desktop/src/linux_install.rs"]
mod linux_install;

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use linux_install::{Installation, validate_staged_pair};
use minisign_verify::{PublicKey, Signature};
use reqwest::{Client, Url};
use semver::Version;
use serde::Deserialize;
use spark_http::SPARK_VERSION;
use std::{path::PathBuf, sync::OnceLock, time::Duration};

pub(super) static RESTART: OnceLock<PathBuf> = OnceLock::new();

fn installation() -> Result<Installation> {
    let system = Installation::from_env()?;
    let root = system.root.with_file_name("spark-gpui");
    Ok(Installation {
        launcher: system.launcher.with_file_name("spark-gpui.desktop"),
        icon_theme: system.icon_theme,
        app_name: "Spark GPUI",
        app_id: "spark-gpui",
        ..Installation::new(&root, &root)
    })
}

pub(super) fn install() -> Result<()> {
    let path = std::env::current_exe()?;
    let summary = installation()?.install_from_directory(
        path.parent().context("Missing package directory")?,
        SPARK_VERSION,
        validate_staged_pair,
    )?;
    println!(
        "Installed Spark GPUI {SPARK_VERSION}. Open Spark GPUI from Applications or run {}",
        summary.current_desktop.display()
    );
    Ok(())
}

fn managed() -> Result<Installation> {
    let pair = installation()?;
    let exe = std::env::current_exe()?;
    pair.verify_managed_exe(&exe).map_err(anyhow::Error::msg)?;
    ensure!(exe == pair.current_desktop().canonicalize()?);
    Ok(pair)
}

pub(super) fn installed() -> bool {
    managed().is_ok()
}

#[derive(Deserialize)]
struct Release {
    version: String,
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

async fn release() -> Result<Option<(String, Package, PublicKey)>> {
    let key = PublicKey::decode(&decode(
        option_env!("SPARK_GPUI_UPDATE_PUBKEY").context("Missing key")?,
    )?)?;
    let url = option_env!("SPARK_GPUI_UPDATE_URL").context("Missing update feed")?;
    let bytes = download(url, 1024 * 1024).await?;
    Ok(upgrade(&bytes, SPARK_VERSION)?.map(|(version, package)| (version, package, key)))
}

fn upgrade(bytes: &[u8], current: &str) -> Result<Option<(String, Package)>> {
    let mut feed: Release = serde_json::from_slice(bytes)?;
    if Version::parse(&feed.version)? <= Version::parse(current)? {
        return Ok(None);
    }
    let package = feed
        .platforms
        .remove("linux-x86_64-tar")
        .context("No Linux package")?;
    Ok(Some((feed.version, package)))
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

pub(super) async fn check() -> Result<Option<String>> {
    managed()?;
    Ok(release().await?.map(|(version, _, _)| version))
}

pub(super) fn configured() -> bool {
    option_env!("SPARK_GPUI_UPDATE_URL").is_some_and(|s| !s.trim().is_empty())
        && option_env!("SPARK_GPUI_UPDATE_PUBKEY").is_some_and(|s| !s.trim().is_empty())
}

fn active(home: &std::path::Path) -> Result<usize> {
    Ok(spark_storage::StateDatabase::open_shared(home)?
        .read(|tx| Ok(tx.unsettled_conversations()?.len()))?)
}

pub(super) async fn update(home: PathBuf, expected: &str, force: bool) -> Result<usize> {
    if !force {
        let path = home.clone();
        let count = tokio::task::spawn_blocking(move || active(&path)).await??;
        if count > 0 {
            return Ok(count);
        }
    }
    let (version, package, key) = release().await?.context("Update no longer available")?;
    ensure!(version == expected);
    let archive = download(&package.url, 512 * 1024 * 1024).await?;
    tokio::task::spawn_blocking(move || {
        verify_archive(&key, &decode(&package.signature)?, &version, &archive)?;
        let pair = managed()?;
        if !force {
            let count = active(&home)?;
            if count > 0 {
                return Ok(count);
            }
        }
        let dir = pair.apply_update_archive(&archive, &version, validate_staged_pair)?;
        RESTART
            .set(dir.join("spark-desktop"))
            .map_err(|_| anyhow::anyhow!("Restart already requested"))?;
        Ok(0)
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_newer_linux_package_is_offered() -> Result<()> {
        let feed = br#"{"version":"1.10.0","platforms":{"linux-x86_64-tar":{"url":"test","signature":"test"}}}"#;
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
        assert_eq!(
            runtime.block_on(update(home.path().to_owned(), "1.2.3", false))?,
            1
        );
        Ok(())
    }
}
