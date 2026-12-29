use super::*;
use std::{fs, process::Command};

#[test]
#[ignore = "native release gate with python3 and minisign"]
fn native_release_round_trip() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    let version = SPARK_VERSION;
    let linux = format!("Spark_{version}_linux_x86_64.tar.gz");
    if let Some(path) = std::env::var_os("SPARK_TEST_UPDATER_ARTIFACT") {
        fs::copy(path, dir.join(&linux))?;
    } else {
        fs::write(dir.join(&linux), "linux")?;
    }
    for suffix in ["aarch64.app.tar.gz", "x64.app.tar.gz", "x64-setup.exe"] {
        fs::write(dir.join(format!("Spark_{version}_{suffix}")), suffix)?;
    }
    // Tauri stores both Minisign key files as base64, including their headers.
    let (public, secret) = if let Some(path) = std::env::var_os("SPARK_TEST_UPDATER_KEY") {
        let path = PathBuf::from(path);
        (
            fs::read_to_string(path.with_extension("pub"))?,
            fs::read_to_string(path)?,
        )
    } else {
        ensure!(
            Command::new("minisign")
                .current_dir(dir)
                .args(["-G", "-W", "-s", "secret", "-p", "public"])
                .status()?
                .success()
        );
        (
            STANDARD.encode(fs::read(dir.join("public"))?),
            STANDARD.encode(fs::read(dir.join("secret"))?),
        )
    };
    let key = PublicKey::decode(&decode(&public)?)?;
    ensure!(
        Command::new("python3")
            .current_dir(dir)
            .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/updater.py"))
            .arg(version)
            .env("RELEASE_NOTES", "Test")
            .env("GITHUB_REPOSITORY", "example/spark")
            .env("SPARK_UPDATER_PUBKEY", public)
            .env("TAURI_SIGNING_PRIVATE_KEY", secret)
            .env(
                "TAURI_SIGNING_PRIVATE_KEY_PASSWORD",
                std::env::var("SPARK_TEST_UPDATER_PASSWORD").unwrap_or_default()
            )
            .status()?
            .success()
    );
    let bytes = fs::read(dir.join("latest.json"))?;
    let offer = upgrade(&bytes, "0.0.0")?.context("Missing update")?;
    assert_eq!(offer.notes.as_deref(), Some("Test"));
    let feed: Release = serde_json::from_slice(&bytes)?;
    assert_eq!(feed.version, version);
    assert_eq!(feed.platforms.len(), 4);
    for (target, name) in [
        ("linux-x86_64-tar", linux),
        (
            "darwin-aarch64",
            format!("Spark_{version}_aarch64.app.tar.gz"),
        ),
        ("darwin-x86_64", format!("Spark_{version}_x64.app.tar.gz")),
        ("windows-x86_64", format!("Spark_{version}_x64-setup.exe")),
    ] {
        let package = &feed.platforms[target];
        assert_eq!(
            package.url,
            format!("https://github.com/example/spark/releases/download/v{version}/{name}")
        );
        assert_eq!(
            package.signature,
            fs::read_to_string(dir.join(format!("{name}.sig")))?
        );
        let signature = decode(&package.signature)?;
        let mut archive = fs::read(dir.join(&name))?;
        verify_archive(&key, &signature, version, &archive)?;
        assert!(verify_archive(&key, &signature, "0.0.0", &archive).is_err());
        #[cfg(target_os = "linux")]
        if target == "linux-x86_64-tar" && std::env::var_os("SPARK_TEST_UPDATER_ARTIFACT").is_some()
        {
            let pair = Installation::new(dir, &dir.join("data"));
            pair.apply_update_archive(&archive, version, validate_staged_pair)?;
            assert!(pair.current_desktop().is_file() && pair.current_cli().is_file());
        }
        archive[0] ^= 1;
        assert!(verify_archive(&key, &signature, version, &archive).is_err());
    }
    Ok(())
}

#[test]
fn github_notes_allow_a_version_with_or_without_v() {
    let endpoint = "https://github.com/OilProducts/spark/releases/latest/download/latest.json";
    for version in ["0.2.0", "v0.2.0"] {
        assert_eq!(
            helpers::release_url_from_endpoints(&[endpoint.into()], version).as_deref(),
            Some("https://github.com/OilProducts/spark/releases/tag/v0.2.0")
        );
    }
    assert!(
        helpers::release_url_from_endpoints(&["http://127.0.0.1:8080/latest.json".into()], "0.2.0")
            .is_none()
    );
}
