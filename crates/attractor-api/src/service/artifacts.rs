//! Run artifact routes: listing, viewing and downloading.

use std::path::Path;

use attractor_runtime::RunStore;
use serde_json::{json, Value};

use super::AttractorApiService;
use crate::types::RuntimeRouteResponse;

impl AttractorApiService {
    pub fn list_pipeline_artifacts(&self, pipeline_id: &str) -> RuntimeRouteResponse {
        let store = RunStore::for_settings(&self.settings);
        let bundle = match store.read_run_meta(pipeline_id) {
            Ok(Some(bundle)) => bundle,
            Ok(None) => {
                return RuntimeRouteResponse::json(404, json!({"detail": "Unknown pipeline"}))
            }
            Err(error) => {
                return RuntimeRouteResponse::json(500, json!({"detail": error.to_string()}))
            }
        };
        match store.list_artifacts(&bundle.paths) {
            Ok(artifacts) => RuntimeRouteResponse::json(
                200,
                json!({"pipeline_id": pipeline_id, "artifacts": artifacts}),
            ),
            Err(error) => RuntimeRouteResponse::json(500, json!({"detail": error.to_string()})),
        }
    }

    /// Reads the run's artifact and hands it to `serve`, or answers why not.
    fn with_pipeline_artifact(
        &self,
        pipeline_id: &str,
        artifact_path: &str,
        serve: impl FnOnce(attractor_runtime::RunArtifactFile) -> RuntimeRouteResponse,
    ) -> RuntimeRouteResponse {
        let store = RunStore::for_settings(&self.settings);
        let bundle = match store.read_run_meta(pipeline_id) {
            Ok(Some(bundle)) => bundle,
            Ok(None) => {
                return RuntimeRouteResponse::json(404, json!({"detail": "Unknown pipeline"}))
            }
            Err(error) => {
                return RuntimeRouteResponse::json(500, json!({"detail": error.to_string()}))
            }
        };
        match store.read_artifact(&bundle.paths, artifact_path) {
            Ok(Some(file)) => serve(file),
            Ok(None) => RuntimeRouteResponse::json(404, json!({"detail": "Artifact not found"})),
            Err(attractor_runtime::RuntimeStorageError::UnsafeArtifactPath { .. }) => {
                RuntimeRouteResponse::json(400, json!({"detail": "Invalid artifact path"}))
            }
            Err(error @ attractor_runtime::RuntimeStorageError::ArtifactTooLarge { .. }) => {
                RuntimeRouteResponse::json(413, json!({"detail": error.to_string()}))
            }
            Err(error) => RuntimeRouteResponse::json(500, json!({"detail": error.to_string()})),
        }
    }

    pub fn get_pipeline_artifact_file(
        &self,
        pipeline_id: &str,
        artifact_path: &str,
    ) -> RuntimeRouteResponse {
        self.with_pipeline_artifact(pipeline_id, artifact_path, |file| {
            let content_type = artifact_content_type(&file.absolute_path);
            // HTML, XHTML, SVG and XML run script when a browser opens them
            // as documents on Spark's origin, so they are only ever served as
            // downloads.
            if [
                "text/html",
                "application/xhtml+xml",
                "image/svg+xml",
                "application/xml",
            ]
            .iter()
            .any(|scripted| content_type.starts_with(scripted))
            {
                return artifact_attachment(file);
            }
            // ponytail: previews are text only, so a binary image such as a PNG
            // answers 415 here. The run's owner chose to leave passive images
            // as they were rather than add inline image serving, which the
            // Runs UI does not use (it previews via fetch().text()). Add an
            // image/* bytes path when an inline image viewer needs one.
            match String::from_utf8(file.content) {
                Ok(body) => RuntimeRouteResponse::file(200, content_type, body),
                Err(_) => RuntimeRouteResponse::json(
                    415,
                    json!({"detail": "Artifact is not viewable as text"}),
                ),
            }
        })
    }

    /// The artifact's exact bytes, as a download named after its last
    /// segment with only characters safe inside a quoted header value.
    pub fn download_pipeline_artifact(
        &self,
        pipeline_id: &str,
        artifact_path: &str,
    ) -> RuntimeRouteResponse {
        self.with_pipeline_artifact(pipeline_id, artifact_path, artifact_attachment)
    }
}

/// The artifact's exact bytes as an attachment, named after the file storage
/// resolved rather than the path as spelled.
fn artifact_attachment(file: attractor_runtime::RunArtifactFile) -> RuntimeRouteResponse {
    let name = attachment_file_name(
        &file
            .absolute_path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy(),
    );
    RuntimeRouteResponse {
        status_code: 200,
        content_type: artifact_content_type(&file.absolute_path),
        body: Value::Null,
        download: Some((format!("attachment; filename=\"{name}\""), file.content)),
    }
}

/// `name` with only characters safe inside a quoted `Content-Disposition`
/// filename; every other character becomes `_`.
fn attachment_file_name(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// The artifact's `Content-Type`: its shared media type, with a UTF-8
/// charset on text.
fn artifact_content_type(path: &Path) -> String {
    let media_type = attractor_runtime::artifact_media_type(path);
    if media_type.starts_with("text/") {
        format!("{media_type}; charset=utf-8")
    } else {
        media_type.to_string()
    }
}

#[cfg(test)]
mod tests {
    // Runs on every platform: the name is a string, not a file, so it may hold
    // characters some filesystems reject.
    #[test]
    fn attachment_file_name_replaces_quotes_backslashes_and_control_bytes() {
        assert_eq!(
            super::attachment_file_name("my \"capture\";v1\\x\r\n\t\u{0}\u{7f}é.bin"),
            "my__capture__v1_x______.bin"
        );
        assert_eq!(
            super::attachment_file_name("report-v1_final.bin"),
            "report-v1_final.bin"
        );
    }
}
