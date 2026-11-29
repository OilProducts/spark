//! Project path normalization for conversation requests and responses.

use std::path::Path;

use spark_common::project::normalize_project_path;

use crate::errors::{WorkspaceError, WorkspaceResult};

/// `path` as responses show it: canonical, without a needless `\\?\` prefix.
pub(crate) fn absolute_path_string(path: &Path) -> String {
    spark_common::paths::canonicalize_clean(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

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

// For equality checks against normalized paths: handle-repository records may hold
// an unresolved (e.g. symlinked) spelling of a path the registry stores canonically.
pub(super) fn normalize_or_raw_project_path(value: &str) -> String {
    normalize_project_path_string(value).unwrap_or_else(|| value.to_string())
}

#[cfg(test)]
mod response_path_tests {
    use super::*;

    /// Flow and change-request responses show the canonical path, without
    /// the `\\?\` prefix Windows canonicalization adds to ordinary paths.
    #[test]
    fn response_paths_are_canonical_and_conventional() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("request.md");
        std::fs::write(&file, "").unwrap();
        let shown = absolute_path_string(&temp.path().join(".").join("request.md"));
        assert_eq!(
            Path::new(&shown),
            spark_common::paths::canonicalize_clean(&file).unwrap()
        );
        assert!(!shown.starts_with(r"\\?\"), "{shown}");
        let missing = temp.path().join("missing");
        assert_eq!(absolute_path_string(&missing), missing.to_string_lossy());
    }
}
