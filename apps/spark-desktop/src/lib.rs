#![forbid(unsafe_code)]

use std::sync::Mutex;

use desktop_core::{
    bootstrap_desktop_runtime, load_desktop_settings, read_desktop_settings_view, start_app_server,
    DesktopPaths, DesktopServer, DesktopServerSettingsView, LanSharingStatus,
};
use spark_common::paths::ProcessEnvironment;
use tauri::{Manager, WebviewUrl, WebviewWindowBuilder};

pub mod desktop_core;

struct DesktopAppState {
    paths: DesktopPaths,
    client_id: String,
    server: Mutex<DesktopServer>,
    current_bind_host: String,
    server_url: String,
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

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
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
            set_desktop_lan_sharing_enabled
        ])
        .setup(|app| {
            let paths = tauri_desktop_paths(app.handle()).map_err(boxed_error)?;
            let client_id = desktop_core::desktop_client_identity(&paths).map_err(boxed_error)?;
            let desktop_settings = load_desktop_settings(&paths).map_err(boxed_error)?;
            let bootstrap = bootstrap_desktop_runtime(&desktop_settings, &ProcessEnvironment)
                .map_err(boxed_error)?;
            let server =
                start_app_server(bootstrap.settings, &bootstrap.bind_host).map_err(boxed_error)?;
            let server_url = server.url().to_string();
            let webview_url = server
                .bootstrap_url
                .parse()
                .map_err(|error| boxed_error(format!("Invalid desktop server URL: {error}")))?;
            app.manage(DesktopAppState {
                paths,
                client_id,
                server: Mutex::new(server),
                current_bind_host: bootstrap.bind_host,
                server_url,
            });
            WebviewWindowBuilder::new(app, "main", WebviewUrl::External(webview_url))
                .title("Spark")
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
                let state = window.state::<DesktopAppState>();
                let server_lock = state.server.lock();
                if let Ok(mut server) = server_lock {
                    server.request_shutdown();
                }
            }
        })
        .run(tauri::generate_context!())
        .expect("failed to run Spark desktop app");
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
