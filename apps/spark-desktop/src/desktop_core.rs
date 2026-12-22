use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;
use std::sync::{mpsc, Arc};
use std::thread;

use serde::Serialize;
use spark_common::paths::Environment;
use spark_common::settings::SparkSettings;
pub use spark_http::LanShareStatus as LanSharingStatus;
use spark_server::RuntimeInitializationOptions;
use tokio::sync::oneshot;

pub const LOCAL_BIND_HOST: &str = "127.0.0.1";
pub const REMOTE_BIND_HOST: &str = "0.0.0.0";
pub const REMOTE_ACCESS_WARNING: &str =
    "Remote access makes the Spark desktop server listen on every network interface. Other devices need a token this Spark issued (spark environment pair-code); requests from this computer stay trusted.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopPaths {
    /// Spark's data directory, shared with every other Spark process.
    pub data_dir: PathBuf,
    /// Tauri's app config directory; holds only the desktop client id.
    pub app_config_dir: PathBuf,
}

impl DesktopPaths {
    pub fn new(data_dir: impl Into<PathBuf>, app_config_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
            app_config_dir: app_config_dir.into(),
        }
    }

    pub fn resolve(
        app_config_dir: impl Into<PathBuf>,
        env: &impl Environment,
    ) -> Result<Self, String> {
        Ok(Self::new(default_spark_data_dir(env)?, app_config_dir))
    }
}

pub use spark_common::settings::DesktopSettings as DesktopServerSettings;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct DesktopServerSettingsView {
    pub remote_access_enabled: bool,
    pub bind_host: String,
    pub server_url: String,
    pub requires_restart: bool,
    pub revision: String,
    pub remote_access_warning: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopBootstrap {
    pub settings: SparkSettings,
    pub bind_host: String,
}

pub struct DesktopServer {
    pub bootstrap_url: String,
    notify_settings_changed: Box<dyn Fn(&str) + Send + Sync>,
    url: String,
    runtime_handle: Option<tokio::runtime::Handle>,
    lan_share: Option<Arc<spark_http::LanShareRuntime>>,
    shutdown: Option<oneshot::Sender<()>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl DesktopServer {
    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn save_remote_access(
        &self,
        paths: &DesktopPaths,
        enabled: bool,
        confirmed_warning: bool,
        expected_revision: &str,
    ) -> Result<(), String> {
        let document =
            save_remote_access_document(paths, enabled, confirmed_warning, expected_revision)?;
        (self.notify_settings_changed)(&document.revision);
        Ok(())
    }

    pub fn set_lan_sharing(
        &self,
        enabled: bool,
        confirmed_warning: bool,
        port: Option<u16>,
    ) -> Result<LanSharingStatus, String> {
        if enabled && !confirmed_warning {
            return Err("Enabling LAN sharing requires explicit warning confirmation.".to_string());
        }
        let (Some(runtime_handle), Some(lan_share)) = (&self.runtime_handle, &self.lan_share)
        else {
            return Err("Desktop server is shutting down.".to_string());
        };
        let (tx, rx) = mpsc::sync_channel(1);
        let lan_share = lan_share.clone();
        runtime_handle.spawn(async move {
            let result = if enabled {
                lan_share.enable(port).await
            } else {
                lan_share.disable().await
            };
            let _ = tx.send(result.map_err(|error| error.0.to_string()));
        });
        rx.recv().map_err(|_| {
            "Desktop server runtime stopped before completing LAN sharing update.".to_string()
        })?
    }

    pub fn request_shutdown(&mut self) {
        let _ = self.lan_share.take();
        let _ = self.runtime_handle.take();
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        let _ = self.thread.take();
    }

    pub fn shutdown(&mut self) {
        let _ = self.lan_share.take();
        let _ = self.runtime_handle.take();
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for DesktopServer {
    fn drop(&mut self) {
        self.request_shutdown();
    }
}

pub fn default_spark_data_dir(env: &impl Environment) -> Result<PathBuf, String> {
    spark_common::settings::resolve_data_dir(env).map_err(|error| error.to_string())
}

/// Call only at startup, before spawning threads or loading any Spark settings.
pub fn configure_preview_home() -> Result<(), String> {
    let home = spark_common::paths::user_home_dir()
        .filter(|path| path.is_absolute() && path.to_str().is_some())
        .ok_or("Spark Preview requires an absolute UTF-8 home directory.")?;
    let preview = home.join(".spark-preview");
    if preview.is_symlink() {
        return Err(format!(
            "Spark Preview won't open a symlink at {}.",
            preview.display()
        ));
    }
    // An agent launching Preview can pass down the stable app's home and UI.
    std::env::set_var("SPARK_HOME", preview);
    std::env::remove_var("SPARK_UI_DIR");
    std::env::remove_var("TAURI_CONFIG");
    Ok(())
}

pub fn core_config_file(paths: &DesktopPaths) -> PathBuf {
    paths.data_dir.join("config/spark.toml")
}

pub fn load_desktop_settings(paths: &DesktopPaths) -> Result<DesktopServerSettings, String> {
    let path = core_config_file(paths);
    spark_storage::settings::load_core_settings(&path)
        .and_then(|document| document.section(&path, "desktop"))
        .map(|settings| settings.unwrap_or_default())
        .map_err(|error| error.to_string())
}

pub fn desktop_settings_revision(paths: &DesktopPaths) -> Result<String, String> {
    spark_storage::settings::read_settings_document(&core_config_file(paths))
        .map(|document| document.revision)
        .map_err(|error| error.to_string())
}

pub fn read_desktop_settings_view(
    paths: &DesktopPaths,
    current_bind_host: &str,
    server_url: &str,
) -> Result<DesktopServerSettingsView, String> {
    let path = core_config_file(paths);
    let document =
        spark_storage::settings::load_core_settings(&path).map_err(|error| error.to_string())?;
    let settings = document
        .section(&path, "desktop")
        .map_err(|error| error.to_string())?
        .unwrap_or_default();
    Ok(settings_view(
        &settings,
        current_bind_host,
        server_url,
        document.revision,
    ))
}

pub fn set_remote_access_enabled(
    paths: &DesktopPaths,
    enabled: bool,
    confirmed_warning: bool,
    expected_revision: &str,
) -> Result<DesktopServerSettings, String> {
    save_remote_access_document(paths, enabled, confirmed_warning, expected_revision)?;
    Ok(DesktopServerSettings {
        remote_access_enabled: enabled,
    })
}

fn save_remote_access_document(
    paths: &DesktopPaths,
    enabled: bool,
    confirmed_warning: bool,
    expected_revision: &str,
) -> Result<spark_storage::settings::SettingsDocument, String> {
    if enabled && !confirmed_warning {
        return Err("Remote access requires explicit warning confirmation.".to_string());
    }
    let settings = DesktopServerSettings {
        remote_access_enabled: enabled,
    };
    spark_storage::settings::update_desktop_settings(
        &core_config_file(paths),
        expected_revision,
        &settings,
    )
    .map_err(|error| error.to_string())
}

pub fn server_host_for_settings(settings: &DesktopServerSettings) -> &'static str {
    if settings.remote_access_enabled {
        REMOTE_BIND_HOST
    } else {
        LOCAL_BIND_HOST
    }
}

pub fn frontend_url_for_addr(addr: SocketAddr) -> String {
    format!("{}/", spark_http::listener_url(addr))
}

pub fn settings_view(
    settings: &DesktopServerSettings,
    current_bind_host: &str,
    server_url: impl Into<String>,
    revision: String,
) -> DesktopServerSettingsView {
    let bind_host = server_host_for_settings(settings).to_string();
    DesktopServerSettingsView {
        requires_restart: bind_host != current_bind_host,
        remote_access_enabled: settings.remote_access_enabled,
        bind_host,
        server_url: server_url.into(),
        remote_access_warning: REMOTE_ACCESS_WARNING,
        revision,
    }
}

pub fn bootstrap_desktop_runtime(
    settings: &DesktopServerSettings,
    env: &impl Environment,
) -> Result<DesktopBootstrap, String> {
    let spark_settings = spark_server::initialize_runtime_with_options(
        &RuntimeInitializationOptions {
            data_dir: None,
            ui_dir: None,
        },
        env,
    )?;
    let bind_host = server_host_for_settings(settings).to_string();
    Ok(DesktopBootstrap {
        settings: spark_settings,
        bind_host,
    })
}

pub fn start_desktop_server(
    settings: SparkSettings,
    bind_host: &str,
) -> Result<DesktopServer, String> {
    start_desktop_server_with_before_build(settings, bind_host, None, |_| Ok(()))
}

/// The app's embedded server: every agent it launches, from startup
/// recovery on, gets this Spark's home and the server's own URL.
pub fn start_app_server(
    settings: SparkSettings,
    bind_host: &str,
    updater: Option<spark_http::DesktopUpdater>,
) -> Result<DesktopServer, String> {
    spark_agent_adapter::configure_codex_spark_home(&settings.data_dir)?;
    start_desktop_server_with_before_build(
        settings,
        bind_host,
        updater,
        spark_agent_adapter::configure_agent_api,
    )
}

/// Starts the embedded desktop server. With the home lock held and before
/// startup recovery can launch any agent process,
/// it hands `before_build` how local agents reach the server.
pub fn start_desktop_server_with_before_build(
    mut settings: SparkSettings,
    bind_host: &str,
    updater: Option<spark_http::DesktopUpdater>,
    before_build: impl FnOnce(spark_agent_adapter::AgentApi) -> Result<(), String> + Send + 'static,
) -> Result<DesktopServer, String> {
    let listener = TcpListener::bind((bind_host, 0))
        .map_err(|error| format!("Unable to bind desktop server on {bind_host}:0: {error}"))?;
    listener
        .set_nonblocking(true)
        .map_err(|error| format!("Unable to configure desktop server listener: {error}"))?;
    let local_addr = listener
        .local_addr()
        .map_err(|error| format!("Unable to read desktop server address: {error}"))?;
    let url = frontend_url_for_addr(local_addr);
    // Desktop owns its listener and client target; remote access still requires
    // the native confirmation boundary. Report that effective choice separately.
    settings.startup_sources.insert(
        "connections.server_host".into(),
        "Desktop remote-access selection".into(),
    );
    settings.startup_sources.insert(
        "connections.server_port".into(),
        "Desktop automatic port".into(),
    );
    settings.connections.server_host = Some(bind_host.to_owned());
    settings.connections.server_port = Some(local_addr.port());
    settings.connections.client_api_base_url = Some(url.clone());
    type StartupPayload = (
        String,
        Box<dyn Fn(&str) + Send + Sync>,
        tokio::runtime::Handle,
        Arc<spark_http::LanShareRuntime>,
    );
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let (startup_tx, startup_rx) = mpsc::channel::<Result<StartupPayload, String>>();
    let thread = thread::Builder::new()
        .name("spark-desktop-http".to_string())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(error) => {
                    let _ = startup_tx.send(Err(format!(
                        "Unable to start desktop server runtime: {error}"
                    )));
                    return;
                }
            };
            let runtime_handle = runtime.handle().clone();
            runtime.block_on(async move {
                let listener = match tokio::net::TcpListener::from_std(listener) {
                    Ok(listener) => listener,
                    Err(error) => {
                        let _ = startup_tx.send(Err(format!(
                            "Unable to adopt desktop server listener: {error}"
                        )));
                        return;
                    }
                };
                // A failed build has already released the home lock and database.
                let (app, notify, lan_share, bootstrap_url) = match spark_http::build_served_app(
                    settings,
                    local_addr,
                    None,
                    true,
                    updater,
                    before_build,
                ) {
                    Ok(built) => built,
                    Err(error) => {
                        let _ = startup_tx
                            .send(Err(format!("Unable to initialize desktop server: {error}")));
                        return;
                    }
                };
                let lan_share = Arc::new(lan_share);
                lan_share.start_if_enabled().await;
                let _ = startup_tx.send(Ok((
                    bootstrap_url,
                    Box::new(notify),
                    runtime_handle,
                    lan_share.clone(),
                )));
                let _ = spark_http::serve(listener, app, async {
                    let _ = shutdown_rx.await;
                })
                .await;
                lan_share.shutdown().await;
            });
        })
        .map_err(|error| format!("Unable to spawn desktop server thread: {error}"))?;
    let (bootstrap_url, notify_settings_changed, runtime_handle, lan_share) =
        startup_rx
            .recv()
            .map_err(|error| format!("Desktop server startup channel closed: {error}"))??;
    Ok(DesktopServer {
        bootstrap_url,
        notify_settings_changed,
        url,
        runtime_handle: Some(runtime_handle),
        lan_share: Some(lan_share),
        shutdown: Some(shutdown_tx),
        thread: Some(thread),
    })
}

/// App-owned bootstrap identity survives ephemeral HTTP ports and WebView origins.
pub fn desktop_client_identity(paths: &DesktopPaths) -> Result<String, String> {
    spark_storage::settings::load_or_create_client_identity(&paths.app_config_dir.join("client-id"))
        .map_err(|error| error.to_string())
}
