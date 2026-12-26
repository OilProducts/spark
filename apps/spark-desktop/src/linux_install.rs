//! Per-user Linux desktop installation and atomic staged updates.
//!
//! Installed layout under `$XDG_DATA_HOME` (default `$HOME/.local/share`):
//! - `<data>/spark/versions/<version>/spark-desktop`
//! - `<data>/spark/versions/<version>/spark`
//! - `<data>/spark/current -> versions/<version>` (swapped atomically)
//! - `<data>/applications/spark-desktop.desktop`
//! - `<data>/icons/hicolor/256x256/apps/spark-desktop.png`
//! - `$HOME/.local/bin/spark -> <data>/spark/current/spark` (only if free or Spark-managed)

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use flate2::read::GzDecoder;
use tar::{Archive, EntryType};

const DESKTOP_BINARY: &str = "spark-desktop";
const PREVIEW_BINARY: &str = "spark-preview";
const CLI_BINARY: &str = "spark";
const ARCHIVE_ROOT: &str = "spark";
const MAX_BINARY_BYTES: u64 = 512 * 1024 * 1024;
const MAX_SCRIPT_BYTES: u64 = 1024 * 1024;
const MAX_ARCHIVE_ENTRIES: usize = 16;
const VALIDATION_TIMEOUT: Duration = Duration::from_secs(10);
const ELF_MAGIC: [u8; 4] = *b"\x7fELF";

const APPIMAGE_CONTAMINATED_VARS: [&str; 10] = [
    "APPIMAGE",
    "APPDIR",
    "ARGV0",
    "OWD",
    "PYTHONHOME",
    "PYTHONPATH",
    "GTK_PATH",
    "GIO_MODULE_DIR",
    "GI_TYPELIB_PATH",
    "GST_PLUGIN_SYSTEM_PATH",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CliLinkStatus {
    Created,
    UpdatedLegacyLink,
    AlreadyManaged,
    PreservedExisting,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InstallSummary {
    pub version_dir: PathBuf,
    pub current_desktop: PathBuf,
    pub current_cli: PathBuf,
    pub launcher: PathBuf,
    pub cli_status: CliLinkStatus,
    pub legacy_appimage_present: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Installation {
    pub home: PathBuf,
    pub data: PathBuf,
    pub root: PathBuf,
    pub versions_dir: PathBuf,
    pub current_link: PathBuf,
    pub launcher: PathBuf,
    pub icon_theme: PathBuf,
    pub cli: PathBuf,
    pub legacy_managed_cli: PathBuf,
    pub legacy_appimage: PathBuf,
}

/// Handles `--version` and `--install` before GTK/Tauri initialization so they
/// work headlessly without a display or opening `$SPARK_HOME`.
pub(crate) fn maybe_handle_cli_args(preview: bool) -> Option<i32> {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let first = args.first()?.to_str()?;
    match first {
        "--version" if args.len() == 1 => {
            let name = if preview {
                PREVIEW_BINARY
            } else {
                DESKTOP_BINARY
            };
            println!("{name} {}", env!("CARGO_PKG_VERSION"));
            Some(0)
        }
        "--install" => {
            if args.len() > 1 {
                eprintln!("Error: --install does not accept additional arguments.");
                return Some(2);
            }
            if preview {
                eprintln!(
                    "Spark Preview runs directly from its unpacked folder and does not install a system launcher."
                );
                return Some(1);
            }
            match run_cli_install() {
                Ok(summary) => {
                    println!("Installed Spark {}:", env!("CARGO_PKG_VERSION"));
                    println!("  Desktop:  {}", summary.current_desktop.display());
                    println!("  Launcher: {}", summary.launcher.display());
                    match summary.cli_status {
                        CliLinkStatus::Created | CliLinkStatus::UpdatedLegacyLink => {
                            println!(
                                "  CLI:      ~/.local/bin/spark -> {}",
                                summary.current_cli.display()
                            );
                        }
                        CliLinkStatus::AlreadyManaged => {
                            println!(
                                "  CLI:      ~/.local/bin/spark (already points to {})",
                                summary.current_cli.display()
                            );
                        }
                        CliLinkStatus::PreservedExisting => {
                            println!(
                                "  CLI:      left existing ~/.local/bin/spark untouched (bundled CLI at {})",
                                summary.current_cli.display()
                            );
                        }
                    }
                    if summary.legacy_appimage_present {
                        println!(
                            "Note: Existing ~/Applications/Spark.AppImage was left untouched. You can remove it after confirming the new installation works."
                        );
                    }
                    Some(0)
                }
                Err(error) => {
                    eprintln!("Spark installation failed:\n{error}");
                    Some(1)
                }
            }
        }
        _ => None,
    }
}

fn run_cli_install() -> io::Result<InstallSummary> {
    let exe = std::env::current_exe()?;
    let source_dir = exe
        .parent()
        .ok_or_else(|| io::Error::other("Cannot resolve source directory for spark-desktop."))?;
    let install = Installation::from_env()?;
    install.install_from_directory(
        source_dir,
        env!("CARGO_PKG_VERSION"),
        Some(&exe),
        validate_staged_pair,
    )
}

/// Returns true when this process is executing from a managed per-user Spark
/// Linux installation (`<data>/spark/versions/<ver>/spark-desktop`).
pub(crate) fn is_managed_install() -> bool {
    Installation::for_running_exe().is_ok()
}

/// Best-effort icon repair on startup when running from a managed installation.
pub(crate) fn ensure_installed_icon() {
    if let Ok((install, _)) = Installation::for_running_exe() {
        let _ = install.ensure_icon();
    }
}

/// Stages, validates, and atomically activates a verified `.tar.gz` update
/// archive for a managed per-user Linux installation.
pub(crate) fn install_verified_update(
    bytes: &[u8],
    expected_version: &str,
) -> Result<PathBuf, String> {
    let (install, running_exe) = Installation::for_running_exe()?;
    install
        .apply_update_archive(
            bytes,
            expected_version,
            Some(&running_exe),
            validate_staged_pair,
        )
        .map_err(|error| format!("Unable to install update: {error}"))?;
    Ok(install.current_desktop())
}

/// Stages, validates (ELF + shared libraries + `--version` on both binaries),
/// and atomically activates a verified `.tar.gz` update archive under `home` /
/// `data_dir`. Used by integration tests against real packaged tarballs.
pub fn apply_verified_update_in(
    home: &Path,
    data_dir: &Path,
    bytes: &[u8],
    expected_version: &str,
) -> Result<PathBuf, String> {
    let install = Installation::new(home, data_dir);
    install
        .apply_update_archive(bytes, expected_version, None, validate_staged_pair)
        .map_err(|error| format!("Unable to install update: {error}"))
}

/// Replaces the current process with the newly activated desktop binary via
/// `execve`. On success this never returns, releasing the home lock, server
/// sockets, and agent lifeline pipe before the replacement starts.
pub(crate) fn relaunch(target: &Path) -> io::Error {
    let mut command = Command::new(target);
    // Avoid keeping cwd inside an old version directory that may be pruned.
    if let Ok(install) = Installation::from_env() {
        let cwd_inside_versions = std::env::current_dir()
            .ok()
            .and_then(|cwd| cwd.canonicalize().ok())
            .zip(install.versions_dir.canonicalize().ok())
            .is_some_and(|(cwd, versions)| cwd.starts_with(&versions));
        if std::env::current_dir().is_err() || cwd_inside_versions {
            command.current_dir(&install.home);
        }
    }
    command.exec()
}

impl Installation {
    pub(crate) fn new(home: &Path, data: &Path) -> Self {
        let root = data.join("spark");
        Self {
            home: home.to_path_buf(),
            data: data.to_path_buf(),
            versions_dir: root.join("versions"),
            current_link: root.join("current"),
            launcher: data.join("applications/spark-desktop.desktop"),
            icon_theme: data.join("icons/hicolor"),
            cli: home.join(".local/bin/spark"),
            legacy_managed_cli: root.join("bin/spark"),
            legacy_appimage: home.join("Applications/Spark.AppImage"),
            root,
        }
    }

    pub(crate) fn from_env() -> io::Result<Self> {
        let home = spark_common::paths::user_home_dir()
            .filter(|path| path.is_absolute())
            .ok_or_else(|| {
                io::Error::other("Cannot determine an absolute home directory from HOME.")
            })?;
        let data = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .unwrap_or_else(|| home.join(".local/share"));
        Ok(Self::new(&home, &data))
    }

    pub(crate) fn for_running_exe() -> Result<(Self, PathBuf), String> {
        let install = Self::from_env().map_err(|error| error.to_string())?;
        let exe = std::env::current_exe()
            .map_err(|error| format!("Cannot resolve running executable path: {error}"))?;
        install.verify_managed_exe(&exe)?;
        Ok((install, exe))
    }

    pub(crate) fn verify_managed_exe(&self, exe: &Path) -> Result<(), String> {
        let not_managed = || {
            format!(
                "Automatic updates require a managed Linux installation under {}. Run ./install.sh from the extracted release archive to install Spark, or update this folder manually.",
                self.root.display()
            )
        };
        if !self.current_link.is_symlink() {
            return Err(not_managed());
        }
        let versions = self
            .versions_dir
            .canonicalize()
            .map_err(|_| not_managed())?;
        let canonical_exe = exe.canonicalize().map_err(|_| not_managed())?;
        let valid_name = canonical_exe.file_name() == Some(OsStr::new(DESKTOP_BINARY));
        let in_versions = canonical_exe
            .parent()
            .and_then(Path::parent)
            .is_some_and(|parent| parent == versions);
        if valid_name && in_versions {
            Ok(())
        } else {
            Err(not_managed())
        }
    }

    pub(crate) fn current_desktop(&self) -> PathBuf {
        self.current_link.join(DESKTOP_BINARY)
    }

    pub(crate) fn current_cli(&self) -> PathBuf {
        self.current_link.join(CLI_BINARY)
    }

    pub(crate) fn install_from_directory<V>(
        &self,
        source_dir: &Path,
        version: &str,
        running_exe: Option<&Path>,
        validate: V,
    ) -> io::Result<InstallSummary>
    where
        V: FnOnce(&Path, &str) -> io::Result<()>,
    {
        validate_version_label(version)?;
        let source_desktop = source_dir.join(DESKTOP_BINARY);
        let source_cli = source_dir.join(CLI_BINARY);
        if !source_desktop.is_file() {
            return Err(io::Error::other(format!(
                "Expected {} beside the installer.",
                source_desktop.display()
            )));
        }
        if !source_cli.is_file() {
            return Err(io::Error::other(format!(
                "Expected matching CLI binary at {}.",
                source_cli.display()
            )));
        }

        // Check ownership and symlink invariants BEFORE staging or mutating anything.
        let entry = desktop_entry(&self.current_desktop())?;
        self.require_managed_or_absent_launcher(&entry)?;
        self.ensure_current_slot_valid()?;

        fs::create_dir_all(&self.versions_dir)?;
        let staging = tempfile::Builder::new()
            .prefix(".staging-")
            .tempdir_in(&self.versions_dir)?;
        copy_executable(&source_desktop, &staging.path().join(DESKTOP_BINARY))?;
        copy_executable(&source_cli, &staging.path().join(CLI_BINARY))?;
        validate(staging.path(), version)?;

        let version_dir = self.activate_staged_dir(staging, version, running_exe)?;
        self.ensure_icon()?;
        spark_storage::write_atomic(&self.launcher, entry).map_err(io::Error::other)?;
        let cli_status = self.ensure_cli_link()?;
        let legacy_appimage_present = fs::symlink_metadata(&self.legacy_appimage).is_ok();

        Ok(InstallSummary {
            version_dir,
            current_desktop: self.current_desktop(),
            current_cli: self.current_cli(),
            launcher: self.launcher.clone(),
            cli_status,
            legacy_appimage_present,
        })
    }

    pub(crate) fn apply_update_archive<V>(
        &self,
        archive_bytes: &[u8],
        expected_version: &str,
        running_exe: Option<&Path>,
        validate: V,
    ) -> io::Result<PathBuf>
    where
        V: FnOnce(&Path, &str) -> io::Result<()>,
    {
        validate_version_label(expected_version)?;
        self.ensure_current_slot_valid()?;
        fs::create_dir_all(&self.versions_dir)?;

        let staging = tempfile::Builder::new()
            .prefix(".staging-")
            .tempdir_in(&self.versions_dir)?;
        extract_update_archive(archive_bytes, staging.path())?;
        validate(staging.path(), expected_version)?;

        let version_dir = self.activate_staged_dir(staging, expected_version, running_exe)?;
        let _ = self.ensure_icon();
        if let Ok(entry) = desktop_entry(&self.current_desktop()) {
            // Only touch the desktop entry when absent or already Spark-managed;
            // preserve any user-customized .desktop file.
            if self.require_managed_or_absent_launcher(&entry).is_ok() {
                let _ = spark_storage::write_atomic(&self.launcher, entry);
            }
        }
        // Migrate a legacy managed CLI link if it somehow remained, without
        // touching an unrelated user CLI.
        let _ = self.ensure_cli_link();
        Ok(version_dir)
    }

    fn ensure_current_slot_valid(&self) -> io::Result<()> {
        match fs::symlink_metadata(&self.current_link) {
            Ok(meta) if meta.file_type().is_symlink() => Ok(()),
            Ok(_) => Err(io::Error::other(format!(
                "{} exists and is not a symlink; refusing to overwrite it.",
                self.current_link.display()
            ))),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    fn activate_staged_dir(
        &self,
        staging: tempfile::TempDir,
        version: &str,
        running_exe: Option<&Path>,
    ) -> io::Result<PathBuf> {
        let previous_dir_name = self.current_target_version_name();
        let final_name = self.unique_version_dir_name(version)?;
        let final_dir = self.versions_dir.join(&final_name);

        fs::set_permissions(staging.path(), fs::Permissions::from_mode(0o755))?;
        let staging_path = staging.keep();
        if let Err(error) = fs::rename(&staging_path, &final_dir) {
            let _ = fs::remove_dir_all(&staging_path);
            return Err(io::Error::other(format!(
                "Could not move staged version into {}: {error}",
                final_dir.display()
            )));
        }

        let relative_target = Path::new("versions").join(&final_name);
        if let Err(error) = atomic_symlink(&relative_target, &self.current_link) {
            let _ = fs::remove_dir_all(&final_dir);
            return Err(io::Error::other(format!(
                "Could not activate {}: {error}",
                final_dir.display()
            )));
        }

        self.prune_old_versions(&final_name, previous_dir_name.as_deref(), running_exe);
        Ok(final_dir)
    }

    fn unique_version_dir_name(&self, version: &str) -> io::Result<String> {
        let base = version.to_string();
        if fs::symlink_metadata(self.versions_dir.join(&base)).is_err() {
            return Ok(base);
        }
        let pid = std::process::id();
        for suffix in 1u32..=1000 {
            let candidate = format!("{version}-{pid}-{suffix}");
            if fs::symlink_metadata(self.versions_dir.join(&candidate)).is_err() {
                return Ok(candidate);
            }
        }
        Err(io::Error::other(format!(
            "Could not allocate a unique directory for version {version}."
        )))
    }

    fn current_target_version_name(&self) -> Option<String> {
        let target = fs::read_link(&self.current_link).ok()?;
        let resolved = if target.is_absolute() {
            target
        } else {
            self.root.join(target)
        };
        if resolved.parent() == Some(self.versions_dir.as_path()) {
            return resolved
                .file_name()
                .and_then(OsStr::to_str)
                .map(ToOwned::to_owned);
        }
        let canonical_versions = self.versions_dir.canonicalize().ok()?;
        let canonical_target = resolved.canonicalize().ok()?;
        if canonical_target.parent() == Some(canonical_versions.as_path()) {
            canonical_target
                .file_name()
                .and_then(OsStr::to_str)
                .map(ToOwned::to_owned)
        } else {
            None
        }
    }

    fn prune_old_versions(
        &self,
        active_name: &str,
        previous_name: Option<&str>,
        running_exe: Option<&Path>,
    ) {
        let mut keep = HashSet::new();
        keep.insert(active_name.to_string());
        if let Some(prev) = previous_name {
            keep.insert(prev.to_string());
        }
        if let Some(running) = running_exe
            .and_then(|exe| exe.canonicalize().ok())
            .and_then(|exe| {
                let versions = self.versions_dir.canonicalize().ok()?;
                let dir = exe.parent()?;
                (dir.parent() == Some(versions.as_path()))
                    .then(|| dir.file_name()?.to_str().map(ToOwned::to_owned))?
            })
        {
            keep.insert(running);
        }
        let Ok(entries) = fs::read_dir(&self.versions_dir) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            if name_str.starts_with('.') || keep.contains(name_str) {
                continue;
            }
            let path = entry.path();
            if fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()) {
                let _ = fs::remove_dir_all(&path);
            }
        }
    }

    fn require_managed_or_absent_launcher(&self, expected_entry: &str) -> io::Result<()> {
        match fs::symlink_metadata(&self.launcher) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
            Ok(meta) if !meta.file_type().is_file() => Err(io::Error::other(format!(
                "{} already exists and is not a regular Spark-managed launcher.",
                self.launcher.display()
            ))),
            Ok(_) => {
                let existing = fs::read_to_string(&self.launcher)?;
                if self.is_managed_launcher(&existing, expected_entry) {
                    Ok(())
                } else {
                    Err(io::Error::other(format!(
                        "{} already exists and does not appear to be managed by Spark.",
                        self.launcher.display()
                    )))
                }
            }
        }
    }

    fn is_managed_launcher(&self, existing: &str, expected_entry: &str) -> bool {
        if existing == expected_entry {
            return true;
        }
        if existing.lines().any(|line| line == "Exec=just run-release") {
            return true;
        }
        for extracted in [false, true] {
            if let Ok(legacy) = legacy_appimage_desktop_entry(&self.legacy_appimage, extracted) {
                if existing == legacy {
                    return true;
                }
            }
        }
        false
    }

    pub(crate) fn ensure_icon(&self) -> io::Result<()> {
        let icon = self.icon_theme.join("256x256/apps/spark-desktop.png");
        let icon_bytes = include_bytes!("../icons/128x128@2x.png");
        let needs_write = match fs::read(&icon) {
            Ok(existing) => existing.as_slice() != icon_bytes.as_slice(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => true,
            Err(error) => return Err(error),
        };
        if needs_write {
            spark_storage::write_atomic(&icon, icon_bytes).map_err(io::Error::other)?;
        }
        // Desktops watch the theme root, not its nested icon directories.
        // Also repair installations that wrote the PNG without touching the root.
        if self.icon_theme.metadata()?.modified()? < icon.metadata()?.modified()? {
            fs::File::open(&self.icon_theme)?.set_modified(std::time::SystemTime::now())?;
        }
        Ok(())
    }

    fn ensure_cli_link(&self) -> io::Result<CliLinkStatus> {
        let target = self.current_cli();
        match fs::symlink_metadata(&self.cli) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if let Some(parent) = self.cli.parent() {
                    fs::create_dir_all(parent)?;
                }
                atomic_symlink(&target, &self.cli)?;
                Ok(CliLinkStatus::Created)
            }
            Err(error) => Err(error),
            Ok(meta) if meta.file_type().is_symlink() => {
                let existing_target = fs::read_link(&self.cli)?;
                if existing_target == target {
                    Ok(CliLinkStatus::AlreadyManaged)
                } else if existing_target == self.legacy_managed_cli {
                    atomic_symlink(&target, &self.cli)?;
                    Ok(CliLinkStatus::UpdatedLegacyLink)
                } else {
                    Ok(CliLinkStatus::PreservedExisting)
                }
            }
            Ok(_) => Ok(CliLinkStatus::PreservedExisting),
        }
    }
}

fn validate_version_label(version: &str) -> io::Result<()> {
    let trimmed = version.trim();
    if trimmed.is_empty()
        || trimmed != version
        || trimmed == "."
        || trimmed == ".."
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+'))
    {
        return Err(io::Error::other(format!(
            "Invalid Spark version label: {version:?}"
        )));
    }
    Ok(())
}

fn copy_executable(source: &Path, dest: &Path) -> io::Result<()> {
    let mut input = File::open(source)?;
    let mut output = OpenOptions::new().write(true).create_new(true).open(dest)?;
    io::copy(&mut input, &mut output)?;
    output.sync_all()?;
    fs::set_permissions(dest, fs::Permissions::from_mode(0o755))?;
    Ok(())
}

fn atomic_symlink(target: &Path, link_path: &Path) -> io::Result<()> {
    let parent = link_path
        .parent()
        .ok_or_else(|| io::Error::other("Symlink path has no parent directory."))?;
    fs::create_dir_all(parent)?;
    let file_name = link_path
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or("link");
    let pid = std::process::id();
    let mut last_err = None;
    for attempt in 0u32..100 {
        let tmp_link = parent.join(format!(".{file_name}.tmp.{pid}.{attempt}"));
        match symlink(target, &tmp_link) {
            Ok(()) => {
                if let Err(error) = fs::rename(&tmp_link, link_path) {
                    let _ = fs::remove_file(&tmp_link);
                    return Err(error);
                }
                return Ok(());
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                last_err = Some(error);
            }
            Err(error) => return Err(error),
        }
    }
    Err(last_err.unwrap_or_else(|| io::Error::other("Could not create temporary symlink.")))
}

/// Strictly extracts a verified Spark Linux `.tar.gz` update archive into
/// `staging_dir`, rejecting path traversal, symlinks/hardlinks/special entries,
/// unexpected files, duplicates, and oversized payloads.
pub(crate) fn extract_update_archive(archive_bytes: &[u8], staging_dir: &Path) -> io::Result<()> {
    let decoder = GzDecoder::new(io::Cursor::new(archive_bytes));
    let mut archive = Archive::new(decoder);
    let mut saw_root = false;
    let mut saw_desktop = false;
    let mut saw_cli = false;
    let mut saw_install_script = false;
    let mut entry_count = 0usize;

    for entry in archive.entries()? {
        entry_count += 1;
        if entry_count > MAX_ARCHIVE_ENTRIES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Archive contains too many entries.",
            ));
        }
        let entry = entry?;
        let raw_bytes = entry.path_bytes();
        if raw_bytes.contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Archive contains a path with a NUL byte.",
            ));
        }
        let raw_path = std::str::from_utf8(&raw_bytes).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "Archive contains a non-UTF-8 entry path.",
            )
        })?;
        let entry_type = entry.header().entry_type();
        let normalized =
            normalize_archive_entry_path(raw_path, entry_type == EntryType::Directory)?;

        match entry_type {
            EntryType::Directory => {
                if normalized != ARCHIVE_ROOT || saw_root {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("Archive contains unexpected directory '{raw_path}'."),
                    ));
                }
                saw_root = true;
            }
            EntryType::Regular => match normalized.as_str() {
                "spark/spark-desktop" => {
                    if saw_desktop {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "Archive contains duplicate spark/spark-desktop entry.",
                        ));
                    }
                    extract_bounded_file(
                        entry,
                        &staging_dir.join(DESKTOP_BINARY),
                        MAX_BINARY_BYTES,
                        0o755,
                    )?;
                    saw_desktop = true;
                }
                "spark/spark" => {
                    if saw_cli {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "Archive contains duplicate spark/spark entry.",
                        ));
                    }
                    extract_bounded_file(
                        entry,
                        &staging_dir.join(CLI_BINARY),
                        MAX_BINARY_BYTES,
                        0o755,
                    )?;
                    saw_cli = true;
                }
                "spark/install.sh" => {
                    if saw_install_script {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "Archive contains duplicate spark/install.sh entry.",
                        ));
                    }
                    // Validate bounded size without copying into versions/<ver>/.
                    drain_bounded(entry, MAX_SCRIPT_BYTES, "spark/install.sh")?;
                    saw_install_script = true;
                }
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("Archive contains unexpected file '{raw_path}'."),
                    ));
                }
            },
            other => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("Archive contains unsupported entry type {other:?} at '{raw_path}'."),
                ));
            }
        }
    }

    if !saw_desktop {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Archive is missing spark/spark-desktop.",
        ));
    }
    if !saw_cli {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Archive is missing spark/spark.",
        ));
    }
    Ok(())
}

fn normalize_archive_entry_path(raw: &str, is_dir: bool) -> io::Result<String> {
    if raw.is_empty() || raw.starts_with('/') || raw.contains('\\') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Archive contains unsafe path '{raw}'."),
        ));
    }
    let trimmed = if is_dir {
        raw.strip_suffix('/').unwrap_or(raw)
    } else {
        if raw.ends_with('/') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Archive file entry has trailing slash '{raw}'."),
            ));
        }
        raw
    };
    let mut parts = Vec::new();
    let mut saw_curdir = false;
    for component in Path::new(trimmed).components() {
        match component {
            Component::CurDir if parts.is_empty() && !saw_curdir => {
                saw_curdir = true;
            }
            Component::Normal(part) => {
                let part = part.to_str().ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("Archive contains invalid path '{raw}'."),
                    )
                })?;
                parts.push(part);
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("Archive contains unsafe path '{raw}'."),
                ));
            }
        }
    }
    if parts.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Archive contains unsafe path '{raw}'."),
        ));
    }
    Ok(parts.join("/"))
}

fn extract_bounded_file<R: Read>(
    reader: R,
    dest: &Path,
    max_bytes: u64,
    mode: u32,
) -> io::Result<()> {
    let mut output = OpenOptions::new().write(true).create_new(true).open(dest)?;
    let copied = io::copy(&mut reader.take(max_bytes + 1), &mut output)?;
    if copied == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Extracted file {} is empty.", dest.display()),
        ));
    }
    if copied > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "Archive entry {} exceeds maximum allowed size ({max_bytes} bytes).",
                dest.display()
            ),
        ));
    }
    output.sync_all()?;
    fs::set_permissions(dest, fs::Permissions::from_mode(mode))?;
    Ok(())
}

fn drain_bounded<R: Read>(reader: R, max_bytes: u64, label: &str) -> io::Result<()> {
    let copied = io::copy(&mut reader.take(max_bytes + 1), &mut io::sink())?;
    if copied > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Archive entry {label} exceeds maximum allowed size ({max_bytes} bytes)."),
        ));
    }
    Ok(())
}

/// Validates a staged `spark-desktop` + `spark` pair before activating it:
/// 1. Both are valid ELF binaries.
/// 2. All shared library prerequisites resolve in the clean host environment.
/// 3. Both execute `--version` and report the exact expected version.
pub(crate) fn validate_staged_pair(staging_dir: &Path, expected_version: &str) -> io::Result<()> {
    let desktop = staging_dir.join(DESKTOP_BINARY);
    let cli = staging_dir.join(CLI_BINARY);

    check_elf_magic(&desktop)?;
    check_elf_magic(&cli)?;

    check_shared_libraries(&desktop)?;
    check_shared_libraries(&cli)?;

    check_binary_version(&desktop, &format!("{DESKTOP_BINARY} {expected_version}"))?;
    check_binary_version(&cli, &format!("{CLI_BINARY} {expected_version}"))?;
    Ok(())
}

pub(crate) fn check_elf_magic(path: &Path) -> io::Result<()> {
    let mut magic = [0u8; 4];
    let mut file = File::open(path)?;
    file.read_exact(&mut magic).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} is not a valid Linux ELF binary.", path.display()),
        )
    })?;
    if magic != ELF_MAGIC {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} is not a valid Linux ELF binary.", path.display()),
        ));
    }
    Ok(())
}

pub(crate) fn check_shared_libraries(binary: &Path) -> io::Result<()> {
    let mut command = dynamic_linker_list_command(binary)?;
    apply_clean_host_probe_env(&mut command);
    let output = run_command_with_timeout(command, VALIDATION_TIMEOUT)?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    parse_dynamic_linker_output(binary, output.status.success(), &stdout, &stderr)
}

fn dynamic_linker_list_command(binary: &Path) -> io::Result<Command> {
    #[cfg(target_arch = "x86_64")]
    const LOADER: &str = "/lib64/ld-linux-x86-64.so.2";
    #[cfg(target_arch = "aarch64")]
    const LOADER: &str = "/lib/ld-linux-aarch64.so.1";
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    const LOADER: &str = "";

    if !LOADER.is_empty() && Path::new(LOADER).is_file() {
        let mut command = Command::new(LOADER);
        command.arg("--list").arg(binary);
        return Ok(command);
    }
    let mut command = Command::new("ldd");
    command.arg(binary);
    Ok(command)
}

fn parse_dynamic_linker_output(
    binary: &Path,
    success: bool,
    stdout: &str,
    stderr: &str,
) -> io::Result<()> {
    let mut missing = Vec::new();
    for line in stdout.lines() {
        if let Some((lib, rest)) = line.split_once("=>") {
            if rest.trim() == "not found" {
                let lib = lib.trim();
                if !lib.is_empty() && !missing.iter().any(|existing| existing == lib) {
                    missing.push(lib.to_string());
                }
            }
        }
    }
    let stderr_lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();

    if !missing.is_empty() || !stderr_lines.is_empty() || !success {
        let mut details = Vec::new();
        if !missing.is_empty() {
            details.push(format!("Missing shared libraries: {}", missing.join(", ")));
        }
        if !stderr_lines.is_empty() {
            details.push(format!(
                "Dynamic linker errors: {}",
                stderr_lines.join("; ")
            ));
        }
        if details.is_empty() {
            details.push("Dynamic linker check failed.".to_string());
        }
        return Err(io::Error::other(format!(
            "{} cannot run on this system.\n{}\n\nInstall the required desktop runtime libraries and retry:\n  Ubuntu 24.04+ / Debian 13+: sudo apt-get update && sudo apt-get install -y libwebkit2gtk-4.1-0 libasound2t64\n  Ubuntu 22.04 / Debian 12:   sudo apt-get update && sudo apt-get install -y libwebkit2gtk-4.1-0 libasound2\n  Fedora:                     sudo dnf install webkit2gtk4.1 alsa-lib\n  Arch:                       sudo pacman -S webkit2gtk-4.1 alsa-lib",
            binary.display(),
            details.join("\n")
        )));
    }
    Ok(())
}

fn check_binary_version(binary: &Path, expected: &str) -> io::Result<()> {
    let mut command = Command::new(binary);
    command.arg("--version");
    apply_clean_host_probe_env(&mut command);
    let output = run_command_with_timeout(command, VALIDATION_TIMEOUT)?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(io::Error::other(format!(
            "{} --version failed ({}): {}",
            binary.display(),
            output.status,
            stderr.trim()
        )));
    }
    let actual = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if actual != expected {
        return Err(io::Error::other(format!(
            "{} reported version '{actual}', expected '{expected}'.",
            binary.display()
        )));
    }
    Ok(())
}

fn apply_clean_host_probe_env(command: &mut Command) {
    if let Some(appdir) = std::env::var_os("APPDIR").map(PathBuf::from) {
        if appdir.is_absolute() {
            if let Some(ld) = std::env::var_os("LD_LIBRARY_PATH") {
                let host: Vec<PathBuf> = std::env::split_paths(&ld)
                    .filter(|p| !p.as_os_str().is_empty() && !p.starts_with(&appdir))
                    .collect();
                if host.is_empty() {
                    command.env_remove("LD_LIBRARY_PATH");
                } else if let Ok(joined) = std::env::join_paths(host) {
                    command.env("LD_LIBRARY_PATH", joined);
                }
            }
        }
    }
    for key in APPIMAGE_CONTAMINATED_VARS {
        command.env_remove(key);
    }
}

fn run_command_with_timeout(mut command: Command, timeout: Duration) -> io::Result<Output> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn()?;
    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();

    let stdout_thread = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stdout_pipe.take() {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });
    let stderr_thread = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stderr_pipe.take() {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait()? {
            Some(status) => break status,
            None if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            None => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Validation command timed out.",
                ));
            }
        }
    };
    let stdout = stdout_thread.join().unwrap_or_default();
    let stderr = stderr_thread.join().unwrap_or_default();
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

fn escape_desktop_exec_path(path: &Path) -> io::Result<String> {
    let path = path
        .to_str()
        .filter(|p| !p.contains(['\n', '\r']))
        .ok_or_else(|| {
            io::Error::other("The install path cannot be used in a desktop shortcut.")
        })?;
    // Escape Exec's quoted argument, then the desktop file's string layer.
    Ok(path
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('$', "\\$")
        .replace('`', "\\`")
        .replace('%', "%%")
        .replace('\\', "\\\\"))
}

pub(crate) fn desktop_entry(desktop_binary: &Path) -> io::Result<String> {
    let exec = escape_desktop_exec_path(desktop_binary)?;
    Ok(format!(
        "[Desktop Entry]\nType=Application\nName=Spark\nExec=\"{exec}\"\nIcon=spark-desktop\nStartupWMClass=spark-desktop\nTerminal=false\nCategories=Development;\n"
    ))
}

fn legacy_appimage_desktop_entry(image: &Path, extracted: bool) -> io::Result<String> {
    let exec = escape_desktop_exec_path(image)?;
    let flag = if extracted {
        " --appimage-extract-and-run"
    } else {
        ""
    };
    Ok(format!(
        "[Desktop Entry]\nType=Application\nName=Spark\nExec=\"{exec}\"{flag}\nIcon=spark-desktop\nStartupWMClass=spark-desktop\nTerminal=false\nCategories=Development;\n"
    ))
}

#[cfg(test)]
#[path = "../tests/contracts/linux_install.rs"]
mod tests;
