use super::*;
use std::{fs, process::Command};

#[test]
fn startup_recovery_uses_the_locked_desktop_home_and_loopback_api() -> Result<()> {
    // Agent configuration is process-wide. Give this launch its own home and fake agent.
    const CHILD: &str = "SPARK_TEST_DESKTOP_ROOT";
    let Some(root) = std::env::var_os(CHILD) else {
        let temp = tempfile::tempdir()?;
        let root = spark_common::paths::canonicalize_clean(temp.path())?;
        let status = Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--nocapture",
            ])
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env(CHILD, &root)
            .env("HOME", &root)
            .env("SPARK_HOME", root.join("data"))
            .env("SPARK_CODEX_APP_SERVER_BIN", env_dumping_agent(&root))
            .env("ATTRACTOR_CODEX_RUNTIME_ROOT", root.join("codex-runtime"))
            .status()?;
        ensure!(status.success());
        return Ok(());
    };
    let root = PathBuf::from(root);
    let data_dir = root.join("data");
    fs::create_dir_all(data_dir.join("config"))?;
    fs::write(
        data_dir.join("config/spark.toml"),
        "[models]\nprovider = \"codex\"\nmodel = \"test-model\"\n",
    )?;
    let project = root.join("project");
    fs::create_dir_all(&project)?;
    let project = project.to_string_lossy().into_owned();
    spark_storage::ProjectRegistry::new(&data_dir)
        .ensure_project_paths(&project)
        .unwrap();
    // Startup recovery delivers this stored message to the first agent.
    {
        let store = spark_storage::ConversationStore::open(&data_dir).unwrap();
        let repo = spark_storage::ConversationRepository::new(store);
        repo.touch_conversation("chat-startup", &project).unwrap();
        repo.append_inbox_event(
            "chat-startup",
            spark_storage::conversation::NewInboxEvent {
                id: "startup".into(),
                kind: "thread.message".into(),
                source: "peer".into(),
                payload: serde_json::json!({
                    "message": "Report your environment.",
                    "sender": {"conversation_handle": "peer", "project_path": project}
                }),
            },
        )?;
    }

    tokio::runtime::Runtime::new()?.block_on(async {
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let (api, server) = start(data_dir.clone(), None, stopped).await?;
        assert!(data_dir.join("bundled/skills/delegate/SKILL.md").is_file());
        assert!(matches!(
            spark_storage::ConversationStore::open(&data_dir),
            Err(spark_storage::StorageError::HomeLocked { .. })
        ));
        let live = api
            .live(None, None, None)
            .send()
            .await?
            .error_for_status()?;
        let origin = live.url().origin().ascii_serialization();
        assert!(origin.starts_with("http://127.0.0.1:"));
        let mut http = api.clone();
        http.sharing = None;
        let error = http.set_sharing(true).await.unwrap_err();
        assert_eq!(
            crate::api::http_error(&error).unwrap().status,
            reqwest::StatusCode::FORBIDDEN
        );
        let dump = root.join("agent.env");
        tokio::time::timeout(Duration::from_secs(30), async {
            while !dump.exists() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await?;
        let env = fs::read_to_string(dump)?;
        for key in [
            format!("SPARK_API_BASE_URL={origin}"),
            format!("SPARK_HOME={}", data_dir.display()),
        ] {
            assert!(env.lines().any(|line| line == key), "{key}");
        }
        stop.send(()).unwrap();
        drop(live);
        tokio::time::timeout(Duration::from_secs(3), server.unwrap()).await???;
        Ok(())
    })
}

/// An agent that writes the environment it was launched with to
/// `agent.env` in `dir`, whole, and exits.
fn env_dumping_agent(dir: &std::path::Path) -> std::path::PathBuf {
    let dump = dir.join("agent.env");
    #[cfg(windows)]
    let (agent, script) = (
        dir.join("agent.cmd"),
        format!(
            "@set \"PART={0}.%RANDOM%\"\r\n@set > \"%PART%\"\r\n@move /y \"%PART%\" \"{0}\" > nul\r\n",
            dump.display()
        ),
    );
    #[cfg(not(windows))]
    let (agent, script) = (
        dir.join("agent"),
        format!(
            "#!/bin/sh\nenv > '{0}.'$$ && mv '{0}.'$$ '{0}'\n",
            dump.display()
        ),
    );
    fs::write(&agent, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&agent, fs::Permissions::from_mode(0o755)).unwrap();
    }
    agent
}
