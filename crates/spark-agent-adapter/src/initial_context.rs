use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde_json::Value;

pub(crate) const INITIAL_CONTEXT_PATH_METADATA_KEY: &str = "spark.runtime.initial_context_path";

pub(crate) fn path_from_metadata(
    metadata: &std::collections::BTreeMap<String, Value>,
) -> Option<PathBuf> {
    metadata
        .get(INITIAL_CONTEXT_PATH_METADATA_KEY)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(PathBuf::from)
}

pub(crate) fn capture_if_configured(
    metadata: &std::collections::BTreeMap<String, Value>,
    content: &str,
    kind: &str,
) -> io::Result<()> {
    let Some(path) = path_from_metadata(metadata) else {
        return Ok(());
    };
    write_capture_if_absent(&path, content, kind)
}

pub(crate) fn write_capture_if_absent(path: &Path, content: &str, kind: &str) -> io::Result<()> {
    write_if_absent(path, content)?;
    write_if_absent(&path.with_extension("kind"), kind)
}

fn write_if_absent(path: &Path, content: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(mut file) => {
            if let Err(error) = file.write_all(content.as_bytes()) {
                drop(file);
                let _ = fs::remove_file(path);
                return Err(error);
            }
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists && path.is_file() => Ok(()),
        Err(error) => Err(error),
    }
}
