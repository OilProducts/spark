#![forbid(unsafe_code)]

//! Bundled resource discovery: the frontend build, guides, and skills.

use std::borrow::Cow;
use std::path::{Component, Path, PathBuf};

use include_dir::{include_dir, Dir, DirEntry};

static FRONTEND_DIST: Dir<'_> = include_dir!("$SPARK_FRONTEND_DIST_DIR");
static SKILLS: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/assets/skills");
static GUIDES: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/assets/guides");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceSource {
    ExplicitUiDir,
    SourceTree,
    Packaged,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceFile {
    logical_path: String,
    source: ResourceSource,
    filesystem_path: Option<PathBuf>,
    bytes: Cow<'static, [u8]>,
}

impl ResourceFile {
    fn from_filesystem(
        logical_path: impl Into<String>,
        source: ResourceSource,
        path: PathBuf,
    ) -> Option<Self> {
        let bytes = std::fs::read(&path).ok()?;
        Some(Self {
            logical_path: logical_path.into(),
            source,
            filesystem_path: Some(path),
            bytes: Cow::Owned(bytes),
        })
    }

    fn from_packaged(logical_path: impl Into<String>, bytes: &'static [u8]) -> Self {
        Self {
            logical_path: logical_path.into(),
            source: ResourceSource::Packaged,
            filesystem_path: None,
            bytes: Cow::Borrowed(bytes),
        }
    }

    pub fn logical_path(&self) -> &str {
        &self.logical_path
    }

    pub fn source(&self) -> ResourceSource {
        self.source
    }

    pub fn filesystem_path(&self) -> Option<&Path> {
        self.filesystem_path.as_deref()
    }

    pub fn bytes(&self) -> &[u8] {
        self.bytes.as_ref()
    }

    pub fn text(&self) -> Result<&str, std::str::Utf8Error> {
        std::str::from_utf8(self.bytes())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourcePathError {
    UnsafePath,
}

fn validate_relative_path(relative: &str) -> Result<(), ResourcePathError> {
    let path = Path::new(relative);
    if relative.is_empty() || path.is_absolute() {
        return Err(ResourcePathError::UnsafePath);
    }
    for component in path.components() {
        match component {
            Component::Normal(_) => {}
            Component::CurDir
            | Component::ParentDir
            | Component::RootDir
            | Component::Prefix(_) => return Err(ResourcePathError::UnsafePath),
        }
    }
    Ok(())
}

fn packaged_file(dir: &'static Dir<'static>, logical_path: &str) -> Option<ResourceFile> {
    validate_relative_path(logical_path).ok()?;
    let file = dir.get_file(logical_path)?;
    Some(ResourceFile::from_packaged(
        logical_path.to_string(),
        file.contents(),
    ))
}

fn collect_file_names(dir: &'static Dir<'static>, output: &mut Vec<String>) {
    for entry in dir.entries() {
        match entry {
            DirEntry::Dir(child) => collect_file_names(child, output),
            DirEntry::File(file) => {
                output.push(file.path().to_string_lossy().replace('\\', "/"));
            }
        }
    }
}

/// Frontend asset boundary.
pub mod frontend {
    use std::path::{Path, PathBuf};

    use spark_common::settings::SparkSettings;

    use super::{
        packaged_file, validate_relative_path, ResourceFile, ResourcePathError, ResourceSource,
        FRONTEND_DIST,
    };

    const INDEX_FILE: &str = "index.html";
    const FAVICON_ASSET: &str = "assets/spark-app-icon.png";

    pub type AssetPathError = ResourcePathError;

    /// Resolves the filesystem UI root when one is configured or installed.
    pub fn resolve_ui_root(settings: &SparkSettings) -> Option<PathBuf> {
        filesystem_ui_root(settings).map(|(path, _)| path)
    }

    pub fn resolve_index_path(settings: &SparkSettings) -> Option<PathBuf> {
        let ui_root = resolve_ui_root(settings)?;
        let index_path = ui_root.join(INDEX_FILE);
        index_path.exists().then_some(index_path)
    }

    pub fn resolve_favicon_path(settings: &SparkSettings) -> Option<PathBuf> {
        resolve_asset_path(settings, FAVICON_ASSET).ok().flatten()
    }

    pub fn resolve_asset_path(
        settings: &SparkSettings,
        relative: &str,
    ) -> Result<Option<PathBuf>, AssetPathError> {
        validate_relative_path(relative)?;
        let Some((ui_root, _)) = filesystem_ui_root(settings) else {
            return Ok(None);
        };
        let candidate = ui_root.join(relative);
        if !candidate.exists() || !candidate.is_file() {
            return Ok(None);
        }

        let root = ui_root
            .canonicalize()
            .map_err(|_| AssetPathError::UnsafePath)?;
        let canonical_candidate = candidate
            .canonicalize()
            .map_err(|_| AssetPathError::UnsafePath)?;
        if canonical_candidate.starts_with(&root) {
            Ok(Some(candidate))
        } else {
            Err(ResourcePathError::UnsafePath)
        }
    }

    pub fn load_index(settings: &SparkSettings) -> Option<ResourceFile> {
        if let Some((ui_root, source)) = filesystem_ui_root(settings) {
            return ResourceFile::from_filesystem(INDEX_FILE, source, ui_root.join(INDEX_FILE));
        }
        packaged_file(&FRONTEND_DIST, INDEX_FILE)
    }

    pub fn load_favicon(settings: &SparkSettings) -> Option<ResourceFile> {
        load_asset(settings, FAVICON_ASSET).ok().flatten()
    }

    pub fn load_asset(
        settings: &SparkSettings,
        relative: &str,
    ) -> Result<Option<ResourceFile>, AssetPathError> {
        validate_relative_path(relative)?;
        if let Some((_, source)) = filesystem_ui_root(settings) {
            return resolve_asset_path(settings, relative).map(|path| {
                path.and_then(|path| ResourceFile::from_filesystem(relative, source, path))
            });
        }
        Ok(packaged_file(&FRONTEND_DIST, relative))
    }

    pub fn packaged_asset_names() -> Vec<String> {
        let mut names = Vec::new();
        super::collect_file_names(&FRONTEND_DIST, &mut names);
        names.sort();
        names
    }

    fn has_index(path: &Path) -> bool {
        path.join(INDEX_FILE).is_file()
    }

    fn filesystem_ui_root(settings: &SparkSettings) -> Option<(PathBuf, ResourceSource)> {
        if let Some(ui_dir) = settings.ui_dir.as_deref() {
            if has_index(ui_dir) {
                return Some((ui_dir.to_path_buf(), ResourceSource::ExplicitUiDir));
            }
        }

        let source_dist = settings.project_root.join("apps/spark-gpui/dist");
        if has_index(&source_dist) {
            return Some((source_dist, ResourceSource::SourceTree));
        }

        None
    }
}

/// Guide resource boundary.
pub mod guides {
    use super::{collect_file_names, packaged_file, ResourceFile, GUIDES};

    pub const ASSISTANT_GUIDE_NAME: &str = "assistant.md";
    pub const SPARK_OPERATIONS_GUIDE_NAME: &str = "spark-operations.md";

    pub fn guide_names() -> Vec<String> {
        let mut names = Vec::new();
        collect_file_names(&GUIDES, &mut names);
        names.retain(|name| name.ends_with(".md"));
        names.sort();
        names
    }

    pub fn load_guide(name: &str) -> Option<ResourceFile> {
        packaged_file(&GUIDES, name)
    }

    pub fn assistant_guide() -> Option<ResourceFile> {
        load_guide(ASSISTANT_GUIDE_NAME)
    }

    pub fn spark_operations_guide() -> Option<ResourceFile> {
        load_guide(SPARK_OPERATIONS_GUIDE_NAME)
    }

    /// Bundled guides (`guides/<name>.md`): `(file name, Markdown text)`, sorted.
    pub fn assets() -> Vec<(String, String)> {
        super::markdown_assets(&GUIDES)
    }
}

/// Bundled skills (`skills/<name>/SKILL.md`): `(relative path, Markdown text)`, sorted by path.
pub mod skills {
    /// One folder per skill. Keep the same paths when writing the bundled library.
    pub fn assets() -> Vec<(String, String)> {
        let mut assets: Vec<(String, String)> = super::SKILLS
            .dirs()
            .flat_map(super::markdown_assets)
            .collect();
        assets.sort();
        assets
    }
}

fn markdown_assets(dir: &'static Dir<'static>) -> Vec<(String, String)> {
    let mut assets: Vec<(String, String)> = dir
        .files()
        .filter_map(|file| {
            Some((
                file.path().to_str()?.replace('\\', "/"),
                file.contents_utf8()?.to_string(),
            ))
        })
        .collect();
    assets.sort();
    assets
}
