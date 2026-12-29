#![forbid(unsafe_code)]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::thread;

use desktop_core::{
    bootstrap_desktop_runtime, load_desktop_settings, read_desktop_settings_view, start_app_server,
    DesktopPaths, DesktopServer, DesktopServerSettingsView, LanSharingStatus,
};
use spark_common::paths::ProcessEnvironment;
use spark_http::{DesktopUpdateAction, DesktopUpdateError, DesktopUpdater};
use tauri::{Manager, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_updater::UpdaterExt;
use updater::{
    configured_updater_endpoints, install_update_with_hooks, lock_install, DesktopUpdaterStatus,
    InstallUpdateOutcome, UpdaterRuntime,
};

pub mod desktop_core;
mod dictation;
pub use spark_common::gui_path;
#[cfg(target_os = "linux")]
#[path = "../../spark-gpui/src/linux_install.rs"]
pub mod linux_install;
pub mod updater;

const PREVIEW_ID: &str = "dev.spark.preview";

struct DesktopAppState {
    paths: DesktopPaths,
    client_id: String,
    server: Mutex<DesktopServer>,
    current_bind_host: String,
    server_url: String,
    updater_endpoints: Vec<String>,
    updater: tokio::sync::Mutex<UpdaterRuntime>,
}

#[tauri::command]
fn desktop_client_identity(state: tauri::State<'_, DesktopAppState>) -> String {
    state.client_id.clone()
}

#[tauri::command]
fn desktop_server_settings(
    state: tauri::State<'_, DesktopAppState>,
) -> Result<DesktopServerSettingsView, String> {
    read_desktop_settings_view(&state.paths, &state.current_bind_host, &state.server_url)
}

#[tauri::command]
fn set_desktop_remote_access_enabled(
    state: tauri::State<'_, DesktopAppState>,
    enabled: bool,
    confirmed_warning: bool,
    expected_revision: String,
) -> Result<DesktopServerSettingsView, String> {
    state
        .server
        .lock()
        .map_err(|_| "Desktop server state is unavailable.".to_string())?
        .save_remote_access(&state.paths, enabled, confirmed_warning, &expected_revision)?;
    read_desktop_settings_view(&state.paths, &state.current_bind_host, &state.server_url)
}

#[tauri::command]
fn set_desktop_lan_sharing_enabled(
    state: tauri::State<'_, DesktopAppState>,
    enabled: bool,
    confirmed_warning: bool,
    port: Option<u16>,
) -> Result<LanSharingStatus, String> {
    state
        .server
        .lock()
        .map_err(|_| "Desktop server state is unavailable.".to_string())?
        .set_lan_sharing(enabled, confirmed_warning, port)
}

#[tauri::command]
async fn desktop_updater_status(
    state: tauri::State<'_, DesktopAppState>,
) -> Result<DesktopUpdaterStatus, String> {
    Ok(state.updater.lock().await.status())
}

#[tauri::command]
async fn desktop_check_for_updates(
    app: tauri::AppHandle,
    state: tauri::State<'_, DesktopAppState>,
) -> Result<DesktopUpdaterStatus, String> {
    let mut runtime = state.updater.lock().await;
    check_for_updates(&app, &state.updater_endpoints, &mut runtime).await
}

async fn check_for_updates(
    app: &tauri::AppHandle,
    endpoints: &[String],
    runtime: &mut UpdaterRuntime,
) -> Result<DesktopUpdaterStatus, String> {
    if endpoints.is_empty() {
        return Ok(runtime.status());
    }
    let updater = match app.updater() {
        Ok(updater) => updater,
        Err(error) => {
            let message = format!("Unable to initialize updater: {error}");
            runtime.record_error(message.clone());
            return Err(message);
        }
    };
    match updater.check().await {
        Ok(Some(update)) => {
            let status = runtime.record_available(update, endpoints);
            // Keep the status private until the Windows installer is verified.
            #[cfg(windows)]
            runtime.download_pending().await?;
            Ok(status)
        }
        Ok(None) => Ok(runtime.record_up_to_date()),
        Err(error) => {
            let message = format!("Unable to check for updates: {error}");
            runtime.record_error(message.clone());
            Err(message)
        }
    }
}

#[tauri::command]
async fn desktop_install_update_and_restart(
    app: tauri::AppHandle,
    state: tauri::State<'_, DesktopAppState>,
    expected_version: String,
    force_with_active_work: bool,
) -> Result<InstallUpdateOutcome, String> {
    let guard = lock_install(&state.updater, &expected_version).map_err(|error| match error {
        DesktopUpdateError::Busy => "An update check or installation is already in progress.",
        _ => "The available version changed. Check for updates again.",
    })?;
    install_and_restart(&app, &state, guard, force_with_active_work).await
}

async fn install_and_restart(
    app: &tauri::AppHandle,
    state: &DesktopAppState,
    guard: tokio::sync::MutexGuard<'_, UpdaterRuntime>,
    force_with_active_work: bool,
) -> Result<InstallUpdateOutcome, String> {
    install_update_with_hooks(
        guard,
        &state.paths.data_dir,
        force_with_active_work,
        #[cfg(windows)]
        |_, bytes| {
            updater::launch_windows_installer(&bytes)
                .map_err(|error| format!("Unable to start update installer: {error}"))
        },
        #[cfg(target_os = "linux")]
        |update, bytes| {
            let target = linux_install::install_verified_update(&bytes, &update.version)?;
            // exec replaces this process through the atomic `current` symlink,
            // releasing the home lock, server sockets, and agent lifeline pipe
            // before the replacement starts. On failure the UI stays up to report it.
            let error = linux_install::relaunch(&target);
            Err(format!(
                "Update installed. Reopen {} manually. Restart failed: {error}",
                target.display()
            ))
        },
        #[cfg(not(any(windows, target_os = "linux")))]
        |update, bytes| {
            update
                .install(bytes)
                .map_err(|error| format!("Unable to install update: {error}"))?;
            Ok(())
        },
        || {
            if let Ok(mut server) = state.server.lock() {
                server.request_shutdown();
            }
            #[cfg(windows)]
            {
                // The silent NSIS installer relaunches Spark after replacing the binaries.
                app.cleanup_before_exit();
                std::process::exit(0);
            }
            #[cfg(not(windows))]
            app.restart();
        },
    )
    .await
}

async fn remote_update(
    app: tauri::AppHandle,
    action: DesktopUpdateAction,
) -> Result<serde_json::Value, DesktopUpdateError> {
    let state = app
        .try_state::<DesktopAppState>()
        .ok_or(DesktopUpdateError::Busy)?;
    // Native errors may contain local paths and download URLs. Keep them on this machine.
    let failed = |error: String| {
        eprintln!("Desktop update failed: {error}");
        DesktopUpdateError::Failed
    };
    let status = match action {
        DesktopUpdateAction::Status {} => state
            .updater
            .try_lock()
            .map_err(|_| DesktopUpdateError::Busy)?
            .status(),
        DesktopUpdateAction::Check {} => {
            let mut runtime = state
                .updater
                .try_lock()
                .map_err(|_| DesktopUpdateError::Busy)?;
            check_for_updates(&app, &state.updater_endpoints, &mut runtime)
                .await
                .map_err(failed)?
        }
        DesktopUpdateAction::Install {
            expected_version,
            force_with_active_work,
        } => {
            let guard = lock_install(&state.updater, &expected_version)?;
            let outcome = install_and_restart(&app, &state, guard, force_with_active_work)
                .await
                .map_err(failed)?;
            return Ok(serde_json::json!(outcome));
        }
    };
    if matches!(status.state, updater::DesktopUpdaterState::Error { .. }) {
        return Err(DesktopUpdateError::Failed);
    }
    Ok(serde_json::json!(status))
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let context = tauri::generate_context!();
    let preview = context.config().identifier == PREVIEW_ID;
    #[cfg(target_os = "linux")]
    if let Some(code) = linux_install::maybe_handle_cli_args(preview) {
        std::process::exit(code);
    }
    let profile = if preview {
        #[cfg(target_os = "linux")]
        gtk::glib::set_prgname(Some("spark-preview"));
        desktop_core::configure_preview_home()
    } else {
        Ok(())
    };
    // Hydrate Unix GUI PATH before Tauri spawns any runtime threads.
    gui_path::hydrate_process_path();

    tauri::Builder::default()
        .plugin(
            tauri_plugin_opener::Builder::new()
                .open_js_links_on_click(false)
                .build(),
        )
        .invoke_handler(tauri::generate_handler![
            desktop_client_identity,
            desktop_server_settings,
            set_desktop_remote_access_enabled,
            set_desktop_lan_sharing_enabled,
            desktop_updater_status,
            desktop_check_for_updates,
            desktop_install_update_and_restart,
            dictation::desktop_dictation_ready,
            dictation::desktop_dictation_install,
            dictation::desktop_dictation_start,
            dictation::desktop_dictation_stop,
            dictation::desktop_dictation_cancel
        ])
        .setup(move |app| {
            #[cfg(target_os = "linux")]
            if !preview {
                linux_install::ensure_installed_icon();
            }
            let url = match profile.and_then(|()| initialize_desktop_app(app)) {
                Ok(url) => url,
                Err(error_message) => start_startup_error_server(error_message)
                    .and_then(|raw| {
                        raw.parse()
                            .map_err(|error| format!("Invalid startup error page URL: {error}"))
                    })
                    .map_err(boxed_error)?,
            };
            let mut window = WebviewWindowBuilder::new(app, "main", WebviewUrl::External(url));
            if preview {
                window = window.initialization_script("window.__SPARK_PREVIEW__ = true");
            }
            window
                .title(&app.package_info().name)
                .inner_size(1280.0, 840.0)
                .min_inner_size(960.0, 640.0)
                // The native handler consumes file drops; the web UI handles HTML5 drops itself.
                .disable_drag_drop_handler()
                .build()
                .map_err(|error| boxed_error(format!("Unable to create Spark window: {error}")))?;
            Ok(())
        })
        .on_window_event(|window, event| {
            if matches!(event, tauri::WindowEvent::CloseRequested { .. }) {
                if let Some(state) = window.try_state::<DesktopAppState>() {
                    let server_lock = state.server.lock();
                    if let Ok(mut server) = server_lock {
                        server.request_shutdown();
                    }
                }
            }
        })
        .run(context)
        .expect("failed to run Spark desktop app");
}

fn initialize_desktop_app(app: &tauri::App) -> Result<tauri::Url, String> {
    let paths = tauri_desktop_paths(app.handle())?;
    let client_id = desktop_core::desktop_client_identity(&paths)?;
    let desktop_settings = load_desktop_settings(&paths)?;
    let bootstrap = bootstrap_desktop_runtime(&desktop_settings, &ProcessEnvironment)?;
    let current_version = app.package_info().version.to_string();
    let (updater_endpoints, updater_runtime) = match configured_updater_endpoints(app.config()) {
        Some(endpoints) => {
            app.handle()
                .plugin(updater::updater_plugin_builder().build())
                .map_err(|error| format!("Unable to register desktop updater plugin: {error}"))?;
            (endpoints, UpdaterRuntime::configured(current_version))
        }
        None => (Vec::new(), UpdaterRuntime::unconfigured(current_version)),
    };

    #[cfg(target_os = "linux")]
    let remote_updates_supported =
        !updater_endpoints.is_empty() && linux_install::is_managed_install();
    #[cfg(not(target_os = "linux"))]
    let remote_updates_supported = !updater_endpoints.is_empty();

    let remote: Option<DesktopUpdater> = if !remote_updates_supported {
        None
    } else {
        let handle = app.handle().clone();
        Some(Arc::new(move |action| {
            Box::pin(remote_update(handle.clone(), action))
        }))
    };
    let server = start_app_server(bootstrap.settings, &bootstrap.bind_host, remote)?;
    let server_url = server.url().to_string();
    let webview_url = server
        .bootstrap_url
        .parse()
        .map_err(|error| format!("Invalid desktop server URL: {error}"))?;

    app.add_capability(dictation::capability(&server_url))
        .map_err(|e| format!("Cannot register dictation permission: {e}"))?;
    app.manage(dictation::Dictation::new(&paths.data_dir));
    app.manage(DesktopAppState {
        paths,
        client_id,
        server: Mutex::new(server),
        current_bind_host: bootstrap.bind_host,
        server_url,
        updater_endpoints,
        updater: tokio::sync::Mutex::new(updater_runtime),
    });
    Ok(webview_url)
}

/// Renders a static HTML error page displaying `error_message` verbatim
/// (HTML-escaped) so fatal desktop startup failures are visible outside a terminal.
pub fn render_startup_error_html(error_message: &str) -> String {
    let escaped = escape_html(error_message);
    format!(
        concat!(
            "<!doctype html>\n",
            "<html lang=\"en\">\n",
            "<head>\n",
            "  <meta charset=\"utf-8\" />\n",
            "  <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\" />\n",
            "  <title>Spark failed to start</title>\n",
            "  <style>\n",
            "    :root {{ color-scheme: light dark; }}\n",
            "    body {{ font-family: -apple-system, BlinkMacSystemFont, \"Segoe UI\", sans-serif; margin: 0; padding: 32px; line-height: 1.5; }}\n",
            "    main {{ max-width: 760px; margin: 0 auto; }}\n",
            "    h1 {{ font-size: 20px; margin: 0 0 12px; }}\n",
            "    p {{ margin: 0 0 16px; opacity: 0.85; }}\n",
            "    pre {{ white-space: pre-wrap; word-break: break-word; padding: 16px; border-radius: 8px; border: 1px solid rgba(128,128,128,0.35); background: rgba(128,128,128,0.08); font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; font-size: 13px; }}\n",
            "  </style>\n",
            "</head>\n",
            "<body>\n",
            "  <main>\n",
            "    <h1>Spark could not start</h1>\n",
            "    <p>Spark Desktop encountered a startup error before the workspace could open. Close this window, resolve the issue described below, and relaunch Spark.</p>\n",
            "    <pre>{escaped}</pre>\n",
            "  </main>\n",
            "</body>\n",
            "</html>\n"
        ),
        escaped = escaped
    )
}

fn escape_html(input: &str) -> String {
    let mut escaped = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            _ => escaped.push(ch),
        }
    }
    escaped
}

fn start_startup_error_server(error_message: String) -> Result<String, String> {
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .map_err(|error| format!("Unable to bind startup error responder: {error}"))?;
    let addr = listener
        .local_addr()
        .map_err(|error| format!("Unable to read startup error responder address: {error}"))?;
    let body = render_startup_error_html(&error_message);
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    thread::Builder::new()
        .name("spark-desktop-startup-error".to_string())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut stream = stream;
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(200)));
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        })
        .map_err(|error| format!("Unable to start startup error responder thread: {error}"))?;
    Ok(format!("http://{addr}/"))
}

fn tauri_desktop_paths<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
) -> Result<DesktopPaths, String> {
    let app_config_dir = app
        .path()
        .app_config_dir()
        .map_err(|error| format!("Unable to resolve app config directory: {error}"))?;
    DesktopPaths::resolve(app_config_dir, &ProcessEnvironment)
}

fn boxed_error(message: String) -> Box<dyn std::error::Error> {
    Box::new(std::io::Error::new(std::io::ErrorKind::Other, message))
}
