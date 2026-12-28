//! The native window either owns a loopback server or attaches to one explicitly.
use crate::api::Api;
use anyhow::{Context, Result, ensure};
use spark_common::paths::{Environment, ProcessEnvironment, normalize_path_with_env};
use std::{net::SocketAddr, path::PathBuf, time::Duration};

fn owner_shell(env: &impl Environment) -> Result<()> {
    // Mirror spark-cli's refusal to borrow owner authority in agent sessions.
    for key in [
        "SPARK_API_TOKEN",
        "SPARK_AGENT_API_TOKEN",
        "SPARK_AGENT_API_ORIGIN",
        "SPARK_AGENT_LOOPBACK_URL",
        "SPARK_CONVERSATION_HANDLE",
        "SPARK_RUN_ID",
    ] {
        ensure!(
            !env.is_set(key),
            "Start Spark GPUI from an owner shell without {key}"
        );
    }
    Ok(())
}

fn target(env: &impl Environment) -> Result<(PathBuf, Option<SocketAddr>)> {
    owner_shell(env)?;
    let attach = if env.is_set("SPARK_API_BASE_URL") {
        Some(
            env.get_var("SPARK_API_BASE_URL")
                .and_then(|url| url.strip_prefix("http://")?.parse::<SocketAddr>().ok())
                .filter(|addr| addr.ip().is_loopback() && addr.port() != 0)
                .context("Use a loopback address such as http://127.0.0.1:8000")?,
        )
    } else {
        None
    };
    ensure!(
        env.get_var("SPARK_HOME")
            .is_some_and(|s| !s.trim().is_empty()),
        "Set SPARK_HOME to a separate development directory"
    );
    let home = spark_common::settings::resolve_data_dir(env)?;
    if attach.is_none() {
        ensure!(
            home != normalize_path_with_env("~/.spark", env)?,
            "Use a development SPARK_HOME separate from ~/.spark"
        );
    }
    Ok((home, attach))
}

pub fn run() -> Result<()> {
    let env = ProcessEnvironment;
    #[cfg(all(target_os = "linux", feature = "desktop"))]
    match std::env::args_os()
        .nth(1)
        .as_deref()
        .and_then(|s| s.to_str())
    {
        Some("--version" | "--install") if std::env::args_os().len() > 2 => {
            anyhow::bail!("Unexpected arguments")
        }
        Some("--version") => {
            println!("spark-desktop {}", spark_http::SPARK_VERSION);
            return Ok(());
        }
        Some("--install") => {
            owner_shell(&env)?;
            return crate::desktop::install();
        }
        _ => {}
    }
    let (home, attach) = target(&env)?;
    let runtime = tokio::runtime::Runtime::new()?;
    // GPUI polls its own tasks inside one long-lived block_on poll. A shared Tokio
    // budget would stall every UI read after enough switches or file chunks.
    let result: Result<()> = runtime.block_on(tokio::task::unconstrained(async {
        if let Some(addr) = attach {
            crate::run(
                gpui_platform::application(),
                Api::local(&home, addr)?,
                vec![],
            );
            return Ok(());
        }

        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
        let addr = listener.local_addr()?;
        let mut settings = spark_server::resolve_server_settings_with_executable_path(
            &Default::default(),
            &env,
            None,
        )?;
        settings.connections.server_host = Some(addr.ip().to_string());
        settings.connections.server_port = Some(addr.port());
        settings.connections.client_api_base_url = Some(spark_http::listener_url(addr));
        // Keep startup local even if sharing was enabled in a previous session.
        let (app, _, sharing, _) =
            spark_http::build_served_app(settings, addr, None, true, None, |agent_api| {
                // Initialization rewrites bundled assets. Only do it under the home lock.
                spark_server::initialize_runtime_with_options(&Default::default(), &env)?;
                spark_agent_adapter::configure_codex_spark_home(&home)?;
                spark_agent_adapter::configure_agent_api(agent_api)
            })
            .map_err(anyhow::Error::msg)?;
        let sharing = std::sync::Arc::new(tokio::sync::Mutex::new(sharing));
        let mut api = Api::local(&home, addr)?;
        api.sharing = Some(sharing.clone());
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(spark_http::serve(listener, app, async move {
            let _ = stopped.await;
            sharing.lock().await.shutdown().await;
        }));
        crate::run(gpui_platform::application(), api, vec![]);
        let _ = stop.send(());
        // Bound both sharing shutdown and waiting for open SSE connections.
        tokio::time::timeout(Duration::from_secs(3), server)
            .await
            .context("Timed out stopping Spark")???;
        Ok(())
    }));
    runtime.shutdown_timeout(Duration::from_secs(3));
    #[cfg(all(target_os = "linux", feature = "desktop"))]
    if let Some(path) = crate::desktop::RESTART.get() {
        use std::os::unix::process::CommandExt;
        if let Err(error) = result {
            eprintln!("Error stopping Spark before restart: {error:#}");
        }
        return Err(std::process::Command::new(path).exec().into());
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_unsafe_launches_before_opening_the_home() {
        let home = ("SPARK_HOME".to_string(), "/tmp/test-profile".to_string());
        for url in [
            "",
            "https://example.org",
            "http://127.0.0.1:8000@remote.test",
            "http://192.0.2.1:8000",
        ] {
            let env = [home.clone(), ("SPARK_API_BASE_URL".into(), url.into())];
            assert!(target(&env).unwrap_err().to_string().contains("loopback"));
        }
        for key in [
            "SPARK_CONVERSATION_HANDLE",
            "SPARK_AGENT_API_TOKEN",
            "SPARK_RUN_ID",
        ] {
            let env = [home.clone(), (key.into(), "test".into())];
            assert!(
                target(&env)
                    .unwrap_err()
                    .to_string()
                    .contains("owner shell")
            );
        }
        assert!(target(&[("HOME".into(), "/tmp/test".into())]).is_err());
        assert!(
            target(&[
                ("HOME".into(), "/tmp/test".into()),
                ("SPARK_HOME".into(), "~/.spark".into())
            ])
            .is_err()
        );
        assert_eq!(
            target(&[("SPARK_HOME".into(), "/tmp/test-profile".into())])
                .unwrap()
                .1,
            None
        );
        let env = [
            home,
            ("SPARK_API_BASE_URL".into(), "http://127.0.0.1:8000".into()),
        ];
        assert_eq!(target(&env).unwrap().1.unwrap().port(), 8000);
    }
}
