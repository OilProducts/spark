//! Desktop-only dictation. Neither PCM nor model selection goes through spark-http.
#[path = "../../spark-gpui/src/dictation/capture.rs"]
mod capture;
#[path = "../../spark-gpui/src/dictation/model.rs"]
mod model;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use capture::Recording;
use tauri::State;

// Use this launch's exact loopback origin instead of the settings wildcard.
pub(super) fn capability(server_url: &str) -> tauri::ipc::CapabilityBuilder {
    tauri::ipc::CapabilityBuilder::new("desktop-dictation")
        .window("main")
        .local(false)
        .remote(format!("{server_url}*"))
        .permission("allow-desktop-dictation")
}

struct Session {
    id: String,
    recording: Option<Recording>,
}

#[derive(Default)]
struct Microphone(Mutex<Option<Session>>);

impl Microphone {
    fn begin(&self, id: &str) -> Result<(), String> {
        let mut active = self.0.lock().unwrap();
        if active.is_some() {
            return Err("Dictation is already active.".into());
        }
        *active = Some(Session {
            id: id.to_owned(),
            recording: None,
        });
        Ok(())
    }

    // A late cancellation or timer from another chat must not stop a new session.
    fn take(&self, id: &str) -> Option<Recording> {
        let mut active = self.0.lock().unwrap();
        if active.as_ref()?.id == id {
            return active.take()?.recording;
        }
        None
    }
}

pub(super) struct Dictation {
    dir: PathBuf,
    microphone: Arc<Microphone>,
    // Bound memory and disk use even if the UI is reloaded mid-operation.
    worker: Arc<Mutex<()>>,
}

impl Dictation {
    pub fn new(home: &Path) -> Self {
        Self {
            dir: home.join("models").join(model::NAME),
            microphone: Arc::default(),
            worker: Arc::default(),
        }
    }
}

#[tauri::command]
pub(super) fn desktop_dictation_ready(state: State<'_, Dictation>) -> bool {
    model::ready(&state.dir)
}

#[tauri::command]
pub(super) async fn desktop_dictation_install(state: State<'_, Dictation>) -> Result<(), String> {
    let dir = state.dir.clone();
    let worker = state.worker.clone();
    tokio::task::spawn_blocking(move || {
        let _guard = worker
            .try_lock()
            .map_err(|_| "Dictation is busy. Try again shortly.")?;
        model::install(&dir).map_err(|e| format!("Could not install dictation: {e}"))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(super) async fn desktop_dictation_start(
    state: State<'_, Dictation>,
    session: String,
) -> Result<(), String> {
    if !model::ready(&state.dir) {
        return Err("Download the dictation model first.".into());
    }
    let microphone = state.microphone.clone();
    microphone.begin(&session)?;
    let result = tokio::task::spawn_blocking(Recording::start)
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r);
    let recording = match result {
        Ok(recording) => recording,
        Err(e) => {
            microphone.take(&session);
            return Err(e);
        }
    };
    {
        let mut active = microphone.0.lock().unwrap();
        let pending = active
            .as_mut()
            .filter(|s| s.id == session)
            .ok_or("Dictation was cancelled.")?;
        pending.recording = Some(recording);
    }
    // The UI requests transcription at 60s. Release the device even if the webview disappeared.
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(capture::MAX_SECONDS + 5)).await;
        microphone.take(&session);
    });
    Ok(())
}

#[tauri::command]
pub(super) fn desktop_dictation_cancel(state: State<'_, Dictation>, session: String) {
    state.microphone.take(&session);
}

#[tauri::command]
pub(super) async fn desktop_dictation_stop(
    state: State<'_, Dictation>,
    session: String,
) -> Result<String, String> {
    let recording = state
        .microphone
        .take(&session)
        .ok_or("Dictation ended. Please try again.")?;
    let dir = state.dir.clone();
    let worker = state.worker.clone();
    tokio::task::spawn_blocking(move || {
        let audio = recording.finish()?;
        let _guard = worker.lock().map_err(|_| "Dictation is unavailable.")?;
        model::transcribe(&dir, audio.rate, &audio.samples)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
#[path = "../tests/contracts/dictation.rs"]
mod tests;
