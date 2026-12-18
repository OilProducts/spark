//! Project path normalization for conversation requests and responses.

use spark_common::project::normalize_project_path;

use crate::errors::{WorkspaceError, WorkspaceResult};

pub(super) fn normalize_optional_project_path(
    value: Option<&str>,
) -> WorkspaceResult<Option<String>> {
    match value.and_then(|value| {
        let trimmed = value.trim();
        (!trimmed.is_empty()).then_some(trimmed)
    }) {
        Some(value) => normalize_project_path(value)
            .map_err(|error| WorkspaceError::Validation(error.to_string()))
            .map(|value| value.map(|path| path.to_string_lossy().into_owned())),
        None => Ok(None),
    }
}

pub(super) fn normalize_project_path_string(value: &str) -> Option<String> {
    normalize_project_path(value)
        .ok()
        .flatten()
        .map(|path| path.to_string_lossy().into_owned())
}
