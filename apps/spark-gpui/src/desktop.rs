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
    let root = Installation::from_env()?.root.with_file_name("spark-gpui");
    Ok(Installation::new(&root, &root))
}

pub(super) fn install() -> Result<()> {
    let path = std::env::current_exe()?;
    let summary = installation()?.install_from_directory(
        path.parent().context("Missing package directory")?,
        SPARK_VERSION,
        validate_staged_pair,
    )?;
    println!(
        "Installed Spark GPUI {SPARK_VERSION}. Set a separate SPARK_HOME and run {}",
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
    let mut feed: Release = serde_json::from_slice(&download(url, 1024 * 1024).await?)?;
    if Version::parse(&feed.version)? <= Version::parse(SPARK_VERSION)? {
        return Ok(None);
    }
    Ok(Some((
        feed.version,
        feed.platforms
            .remove("linux-x86_64-tar")
            .context("No Linux package")?,
        key,
    )))
}

pub(super) async fn check() -> Result<Option<String>> {
    managed()?;
    Ok(release().await?.map(|(version, _, _)| version))
}

pub(super) fn configured() -> bool {
    option_env!("SPARK_GPUI_UPDATE_URL").is_some()
        && option_env!("SPARK_GPUI_UPDATE_PUBKEY").is_some()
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
        let signature = Signature::decode(&decode(&package.signature)?)?;
        key.verify(&archive, &signature, true)?;
        let signed = signature
            .trusted_comment()
            .split('\t')
            .find_map(|s| s.strip_prefix("version:"));
        ensure!(signed.map(|s| s.trim_start_matches('v')) == Some(version.as_str()));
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
