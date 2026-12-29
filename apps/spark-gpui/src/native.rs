//! The native window either owns a loopback server or attaches to one explicitly.
use crate::api::Api;
use anyhow::{Context, Result, ensure};
use spark_common::paths::{Environment, ProcessEnvironment};
use std::{net::SocketAddr, path::PathBuf, time::Duration};

pub(super) const APP_NAME: &str = if cfg!(feature = "preview") {
    crate::TITLE
} else {
    "Spark GPUI"
};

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
            "Start {APP_NAME} from an owner shell without {key}"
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
    let home = spark_common::settings::resolve_data_dir(env)?;
    if !cfg!(feature = "desktop") {
        ensure!(
            env.get_var("SPARK_HOME")
                .is_some_and(|s| !s.trim().is_empty()),
            "Set SPARK_HOME to a separate development directory"
        );
        if attach.is_none() {
            ensure!(
                home != spark_common::paths::normalize_path_with_env("~/.spark", env)?,
                "Use a development SPARK_HOME separate from ~/.spark"
            );
        }
    }
    Ok((home, attach))
}

pub fn run() -> Result<()> {
    let env = ProcessEnvironment;
    #[cfg(feature = "desktop")]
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
        #[cfg(target_os = "linux")]
        Some("--install") => {
            owner_shell(&env)?;
            return crate::desktop::install();
        }
        #[cfg(not(target_os = "linux"))]
        Some("--install") => anyhow::bail!("--install is only available on Linux"),
        _ => {}
    }
    #[cfg(feature = "preview")]
    {
        let home = crate::preview::home(&env).map_err(anyhow::Error::msg)?;
        // SAFETY: native startup is still single-threaded, before GPUI or Tokio.
        unsafe {
            std::env::set_var("SPARK_HOME", home);
            std::env::remove_var("SPARK_UI_DIR");
            std::env::remove_var("TAURI_CONFIG");
        }
    }
    let launch = target(&env);
    #[cfg(target_os = "linux")]
    if env.is_set("GPUI_HEADLESS")
        || (env.get_var_os("DISPLAY").is_none() && env.get_var_os("WAYLAND_DISPLAY").is_none())
    {
        // A headless GPUI window would run indefinitely with no way to close it.
        launch?;
        anyhow::bail!("{APP_NAME} needs an X11 or Wayland display");
    }
    let (home, attach) = launch.inspect_err(startup_error)?;
    #[cfg(feature = "desktop")]
    spark_common::gui_path::hydrate_process_path();
    let runtime = tokio::runtime::Runtime::new()?;
    // GPUI polls its own tasks inside one long-lived block_on poll. A shared Tokio
    // budget would stall every UI read after enough switches or file chunks.
    let result: Result<()> = runtime.block_on(tokio::task::unconstrained(async {
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let (api, server) = start(home, attach, stopped)
            .await
            .inspect_err(startup_error)?;
        let shutdown = async move {
            let Some(server) = server else { return Ok(()) };
            let _ = stop.send(());
            // Bound both sharing shutdown and waiting for open SSE connections.
            tokio::time::timeout(Duration::from_secs(3), server)
                .await
                .context("Timed out stopping Spark")???;
            Ok(())
        };
        crate::run(
            gpui_platform::application(),
            api,
            vec![],
            #[cfg(target_os = "macos")]
            shutdown,
        );
        #[cfg(not(target_os = "macos"))]
        return shutdown.await;
        #[cfg(target_os = "macos")]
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
    #[cfg(all(windows, feature = "desktop"))]
    if let Some(bytes) = crate::desktop::RESTART.get() {
        if let Err(error) = result {
            eprintln!("Error stopping Spark before restart: {error:#}");
        }
        return crate::desktop::launch_windows_installer(bytes)
            .context("Launching Spark installer");
    }
    result
}

async fn start(
    home: PathBuf,
    attach: Option<SocketAddr>,
    stopped: tokio::sync::oneshot::Receiver<()>,
) -> Result<(Api, Option<tokio::task::JoinHandle<std::io::Result<()>>>)> {
    if let Some(addr) = attach {
        return Ok((Api::local(&home, addr)?, None));
    }
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let addr = listener.local_addr()?;
    let mut settings = spark_server::resolve_server_settings_with_executable_path(
        &Default::default(),
        &ProcessEnvironment,
        None,
    )?;
    settings.connections.server_host = Some(addr.ip().to_string());
    settings.connections.server_port = Some(addr.port());
    settings.connections.client_api_base_url = Some(spark_http::listener_url(addr));
    #[cfg(feature = "desktop")]
    let updater = crate::desktop::updater(&home);
    #[cfg(not(feature = "desktop"))]
    let updater = None;
    let (app, _, sharing, _) =
        spark_http::build_served_app(settings, addr, None, true, updater.clone(), |agent_api| {
            // Initialization rewrites bundled assets. Only do it under the home lock.
            spark_server::initialize_runtime_with_options(
                &Default::default(),
                &ProcessEnvironment,
            )?;
            spark_agent_adapter::configure_codex_spark_home(&home)?;
            spark_agent_adapter::configure_agent_api(agent_api)
        })
        .map_err(anyhow::Error::msg)?;
    let mut api = Api::local(&home, addr)?;
    #[cfg(feature = "desktop")]
    {
        api.updater = updater;
        sharing.start_if_enabled().await;
    }
    let sharing = std::sync::Arc::new(tokio::sync::Mutex::new(sharing));
    api.sharing = Some(sharing.clone());
    let server = tokio::spawn(spark_http::serve(listener, app, async move {
        let _ = stopped.await;
        sharing.lock().await.shutdown().await;
    }));
    Ok((api, Some(server)))
}

pub(super) fn open_window<T: 'static>(window: gpui::Task<Result<T>>, cx: &mut gpui::App) {
    cx.spawn(async move |_| {
        if let Err(error) = window.await {
            // There is no window to close. Never strand the server holding the home lock.
            eprintln!("Could not open Spark: {error:#}");
            std::process::exit(1);
        }
    })
    .detach();
}

fn startup_error(error: &anyhow::Error) {
    use gpui::{prelude::*, *};
    if !cfg!(feature = "desktop") {
        return;
    }
    struct StartupError(String);
    impl Render for StartupError {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .bg(rgb(0x18181b))
                .text_color(rgb(0xf4f4f5))
                .p_5()
                .child(gpui::text!(self.0.clone()))
        }
    }
    let message = format!("{APP_NAME} could not start. {error:#}");
    let app = gpui_platform::application();
    // On Linux the initial connection panics for an unreachable display.
    // Request it explicitly so the original startup error still reaches main.
    #[cfg(target_os = "linux")]
    let app = app.with_windowing(WindowingRequest::Headless);
    app.with_quit_mode(QuitMode::LastWindowClosed)
        .run(move |cx| {
            #[cfg(target_os = "linux")]
            let display =
                cx.request_windowing(WindowingRequest::Windowed(GraphicalEnvironment::detect()));
            cx.spawn(async move |cx| {
                #[cfg(target_os = "linux")]
                if let Err(error) = display.await {
                    eprintln!("Could not connect to display: {error:#}");
                    return cx.update(|cx| cx.quit());
                }
                let bounds = cx.update(|cx| Bounds::centered(None, size(px(500.), px(180.)), cx));
                let window = cx.open_window(
                    WindowOptions {
                        titlebar: Some(TitlebarOptions {
                            title: Some(APP_NAME.into()),
                            ..Default::default()
                        }),
                        window_bounds: Some(WindowBounds::Windowed(bounds)),
                        app_id: Some(crate::APP_ID.into()),
                        ..Default::default()
                    },
                    move |_, cx| cx.new(|_| StartupError(message)),
                );
                match window.await {
                    Ok(_) => cx.update(|cx| cx.activate(true)),
                    Err(error) => {
                        eprintln!("Could not open startup error: {error:#}");
                        cx.update(|cx| cx.quit());
                    }
                }
            })
            .detach();
        });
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
        let user = || ("HOME".to_string(), "/tmp/test".to_string());
        for result in [
            target(&[user()]),
            target(&[user(), ("SPARK_HOME".into(), "~/.spark".into())]),
        ] {
            if cfg!(feature = "desktop") {
                let expected =
                    spark_common::paths::normalize_path_with_env("~/.spark", &[user()]).unwrap();
                assert_eq!(result.unwrap(), (expected, None));
            } else {
                assert!(result.is_err());
            }
        }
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
