//! Per-user Linux desktop installation and atomic staged updates.
//!
//! Layout under `$XDG_DATA_HOME` (default `$HOME/.local/share`):
//! - `<data>/spark/versions/<version>/{spark-desktop,spark}`
//! - `<data>/spark/current -> versions/<version>` (swapped atomically)
//! - `<data>/applications/spark-desktop.desktop`
//! - `<data>/icons/hicolor/256x256/apps/spark-desktop.png`
//! - `$HOME/.local/bin/spark -> <data>/spark/current/spark` (only if free or Spark-managed)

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

const DESKTOP_BIN: &str = "spark-desktop";
const PREVIEW_BIN: &str = "spark-preview";
const CLI_BIN: &str = "spark";
const MAX_BINARY_BYTES: u64 = 512 * 1024 * 1024;
const MAX_SCRIPT_BYTES: u64 = 1024 * 1024;
const MAX_ARCHIVE_ENTRIES: usize = 16;
const VALIDATION_TIMEOUT: Duration = Duration::from_secs(10);
const ELF_MAGIC: [u8; 4] = *b"\x7fELF";

const APPIMAGE_VARS: [&str; 10] = [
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
    pub root: PathBuf,
    pub versions_dir: PathBuf,
    pub current_link: PathBuf,
    pub launcher: PathBuf,
    pub app_name: &'static str,
    pub app_id: &'static str,
    pub icon_theme: PathBuf,
    pub cli: PathBuf,
    pub legacy_managed_cli: PathBuf,
    pub legacy_appimage: PathBuf,
}

/// Handles `--version` and `--install` before GTK/Tauri initialization so they
/// work headlessly without a display or opening `$SPARK_HOME`.
pub(crate) fn maybe_handle_cli_args(preview: bool) -> Option<i32> {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    match args.first()?.to_str()? {
        "--version" if args.len() == 1 => {
            let name = if preview { PREVIEW_BIN } else { DESKTOP_BIN };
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
                Ok(s) => {
                    println!(
                        "Installed Spark {}:\n  Desktop:  {}\n  Launcher: {}",
                        env!("CARGO_PKG_VERSION"),
                        s.current_desktop.display(),
                        s.launcher.display()
                    );
                    let cli_msg = match s.cli_status {
                        CliLinkStatus::Created | CliLinkStatus::UpdatedLegacyLink => {
                            format!("~/.local/bin/spark -> {}", s.current_cli.display())
                        }
                        CliLinkStatus::AlreadyManaged => {
                            format!(
                                "~/.local/bin/spark (already -> {})",
                                s.current_cli.display()
                            )
                        }
                        CliLinkStatus::PreservedExisting => format!(
                            "left existing ~/.local/bin/spark untouched (bundled CLI at {})",
                            s.current_cli.display()
                        ),
                    };
                    println!("  CLI:      {cli_msg}");
                    if s.legacy_appimage_present {
                        println!(
                            "Note: Existing ~/Applications/Spark.AppImage was left untouched. Remove it after confirming the new install works."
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
    let source = exe
        .parent()
        .ok_or_else(|| io::Error::other("Cannot resolve source directory for spark-desktop."))?;
    Installation::from_env()?.install_from_directory(
        source,
        env!("CARGO_PKG_VERSION"),
        validate_staged_pair,
    )
}

/// Returns true when running from `<data>/spark/versions/<ver>/spark-desktop`.
pub(crate) fn is_managed_install() -> bool {
    Installation::for_running_exe().is_ok()
}

/// Best-effort icon repair on startup when running from a managed installation.
pub(crate) fn ensure_installed_icon() {
    if let Ok(install) = Installation::for_running_exe() {
        let _ = install.ensure_icon();
    }
}

/// Stages, validates, and atomically activates a verified `.tar.gz` update
/// archive for a managed per-user Linux installation.
pub(crate) fn install_verified_update(
    bytes: &[u8],
    expected_version: &str,
) -> Result<PathBuf, String> {
    let install = Installation::for_running_exe()?;
    install
        .apply_update_archive(bytes, expected_version, validate_staged_pair)
        .map_err(|error| format!("Unable to install update: {error}"))?;
    Ok(install.current_desktop())
}

/// Stages, validates (ELF + shared libraries + `--version` parity), and
/// activates a verified `.tar.gz` update archive under `home` / `data_dir`.
pub fn apply_verified_update_in(
    home: &Path,
    data_dir: &Path,
    bytes: &[u8],
    expected_version: &str,
) -> Result<PathBuf, String> {
    Installation::new(home, data_dir)
        .apply_update_archive(bytes, expected_version, validate_staged_pair)
        .map_err(|error| format!("Unable to install update: {error}"))
}

/// Replaces this process with the newly activated desktop binary via `execve`,
/// releasing the home lock, server sockets, and agent lifeline pipe first.
pub(crate) fn relaunch(target: &Path) -> io::Error {
    let mut command = Command::new(target);
    if let Ok(install) = Installation::from_env() {
        let in_versions = std::env::current_dir()
            .ok()
            .and_then(|cwd| cwd.canonicalize().ok())
            .zip(install.versions_dir.canonicalize().ok())
            .is_some_and(|(cwd, versions)| cwd.starts_with(&versions));
        if std::env::current_dir().is_err() || in_versions {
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
            versions_dir: root.join("versions"),
            current_link: root.join("current"),
            launcher: data.join("applications/spark-desktop.desktop"),
            app_name: "Spark",
            app_id: DESKTOP_BIN,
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
            .ok_or_else(|| io::Error::other("Cannot determine an absolute HOME directory."))?;
        let data = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .unwrap_or_else(|| home.join(".local/share"));
        Ok(Self::new(&home, &data))
    }

    pub(crate) fn for_running_exe() -> Result<Self, String> {
        let install = Self::from_env().map_err(|e| e.to_string())?;
        let exe = std::env::current_exe()
            .map_err(|e| format!("Cannot resolve running executable path: {e}"))?;
        install.verify_managed_exe(&exe)?;
        Ok(install)
    }

    pub(crate) fn verify_managed_exe(&self, exe: &Path) -> Result<(), String> {
        let not_managed = || {
            format!(
                "Automatic updates require a managed Linux installation under {}. Run ./install.sh from the extracted release archive, or update this folder manually.",
                self.root.display()
            )
        };
        if self.validate_install_slots().is_err() || !self.current_link.is_symlink() {
            return Err(not_managed());
        }
        let versions = self
            .versions_dir
            .canonicalize()
            .map_err(|_| not_managed())?;
        let canonical_exe = exe.canonicalize().map_err(|_| not_managed())?;
        let ok_name = canonical_exe.file_name() == Some(OsStr::new(DESKTOP_BIN));
        let in_versions = canonical_exe
            .parent()
            .and_then(Path::parent)
            .is_some_and(|parent| parent == versions);
        if ok_name && in_versions {
            Ok(())
        } else {
            Err(not_managed())
        }
    }

    pub(crate) fn current_desktop(&self) -> PathBuf {
        self.current_link.join(DESKTOP_BIN)
    }

    pub(crate) fn current_cli(&self) -> PathBuf {
        self.current_link.join(CLI_BIN)
    }

    pub(crate) fn install_from_directory<V>(
        &self,
        source_dir: &Path,
        version: &str,
        validate: V,
    ) -> io::Result<InstallSummary>
    where
        V: FnOnce(&Path, &str) -> io::Result<()>,
    {
        validate_version_label(version)?;
        let (src_desktop, src_cli) = (source_dir.join(DESKTOP_BIN), source_dir.join(CLI_BIN));
        if !src_desktop.is_file() || !src_cli.is_file() {
            return Err(io::Error::other(format!(
                "Expected executable {} and {} in {}.",
                DESKTOP_BIN,
                CLI_BIN,
                source_dir.display()
            )));
        }

        // Verify ownership and directory/symlink invariants BEFORE mutating disk.
        let entry = self.desktop_entry()?;
        let previous_launcher = self.read_managed_or_absent_launcher(&entry)?;
        let previous_current = self.validate_install_slots()?;
        match fs::symlink_metadata(&self.cli) {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }

        fs::create_dir_all(&self.versions_dir)?;
        let staging = tempfile::Builder::new()
            .prefix(".staging-")
            .tempdir_in(&self.versions_dir)?;
        copy_executable(&src_desktop, &staging.path().join(DESKTOP_BIN))?;
        copy_executable(&src_cli, &staging.path().join(CLI_BIN))?;
        validate(staging.path(), version)?;

        self.ensure_icon()?;
        let version_dir = self.activate_staged_dir(staging, version)?;
        let mut launcher_written = false;
        let finalize = (|| -> io::Result<CliLinkStatus> {
            spark_storage::write_atomic(&self.launcher, &entry).map_err(io::Error::other)?;
            launcher_written = true;
            self.ensure_cli_link()
        })();
        let cli_status = match finalize {
            Ok(status) => status,
            Err(error) => {
                // Roll back so a failed install never leaves `current` or launcher half-activated.
                if let Err(rollback_err) = self.rollback_activation(
                    &version_dir,
                    previous_current.as_deref(),
                    launcher_written.then_some(previous_launcher.as_deref()),
                ) {
                    return Err(io::Error::other(format!(
                        "{error} (rollback failed: {rollback_err})"
                    )));
                }
                return Err(error);
            }
        };

        Ok(InstallSummary {
            version_dir,
            current_desktop: self.current_desktop(),
            current_cli: self.current_cli(),
            launcher: self.launcher.clone(),
            cli_status,
            legacy_appimage_present: fs::symlink_metadata(&self.legacy_appimage).is_ok(),
        })
    }

    pub(crate) fn apply_update_archive<V>(
        &self,
        archive_bytes: &[u8],
        expected_version: &str,
        validate: V,
    ) -> io::Result<PathBuf>
    where
        V: FnOnce(&Path, &str) -> io::Result<()>,
    {
        validate_version_label(expected_version)?;
        self.validate_install_slots()?;
        fs::create_dir_all(&self.versions_dir)?;

        let staging = tempfile::Builder::new()
            .prefix(".staging-")
            .tempdir_in(&self.versions_dir)?;
        extract_update_archive(archive_bytes, staging.path())?;
        validate(staging.path(), expected_version)?;

        let version_dir = self.activate_staged_dir(staging, expected_version)?;
        let _ = self.ensure_icon();
        if let Ok(entry) = self.desktop_entry() {
            if self.read_managed_or_absent_launcher(&entry).is_ok() {
                let _ = spark_storage::write_atomic(&self.launcher, entry);
            }
        }
        let _ = self.ensure_cli_link();
        Ok(version_dir)
    }

    /// Refuses unsafe symlinked `root`/`versions_dir` and unmanaged `current`
    /// targets before staging or switching. Returns the existing `current`
    /// symlink target when present.
    fn validate_install_slots(&self) -> io::Result<Option<PathBuf>> {
        for dir in [&self.root, &self.versions_dir] {
            match fs::symlink_metadata(dir) {
                Ok(meta) if meta.file_type().is_dir() => {}
                Ok(_) => {
                    return Err(io::Error::other(format!(
                        "{} exists and is not a regular directory; refusing to follow or overwrite it.",
                        dir.display()
                    )));
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        match fs::symlink_metadata(&self.current_link) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
            Ok(meta) if !meta.file_type().is_symlink() => Err(io::Error::other(format!(
                "{} exists and is not a symlink; refusing to overwrite it.",
                self.current_link.display()
            ))),
            Ok(_) => {
                let target = fs::read_link(&self.current_link)?;
                if !self.is_managed_current_target(&target) {
                    return Err(io::Error::other(format!(
                        "{} points to unmanaged target {}; refusing to overwrite it.",
                        self.current_link.display(),
                        target.display()
                    )));
                }
                Ok(Some(target))
            }
        }
    }

    fn is_managed_current_target(&self, target: &Path) -> bool {
        let mut comps = target.components();
        let name = match (comps.next(), comps.next(), comps.next()) {
            (Some(Component::Normal(v)), Some(Component::Normal(name)), None)
                if v == OsStr::new("versions") =>
            {
                name.to_str()
            }
            _ => target
                .strip_prefix(&self.versions_dir)
                .ok()
                .and_then(|rel| {
                    let mut c = rel.components();
                    match (c.next(), c.next()) {
                        (Some(Component::Normal(name)), None) => name.to_str(),
                        _ => None,
                    }
                }),
        };
        let Some(name) = name.filter(|s| validate_version_label(s).is_ok()) else {
            return false;
        };
        let dir = self.versions_dir.join(name);
        fs::symlink_metadata(&dir).is_ok_and(|m| m.file_type().is_dir())
            && fs::symlink_metadata(dir.join(DESKTOP_BIN)).is_ok_and(|m| m.file_type().is_file())
            && fs::symlink_metadata(dir.join(CLI_BIN)).is_ok_and(|m| m.file_type().is_file())
    }

    fn activate_staged_dir(
        &self,
        staging: tempfile::TempDir,
        version: &str,
    ) -> io::Result<PathBuf> {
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
        // ponytail: keep prior version dirs rather than recursively pruning
        // `versions/`; add marker-verified cleanup only if disk usage matters.
        Ok(final_dir)
    }

    fn rollback_activation(
        &self,
        new_version_dir: &Path,
        previous_current: Option<&Path>,
        restore_launcher: Option<Option<&str>>,
    ) -> io::Result<()> {
        let mut errors = Vec::new();
        let current_restored = match previous_current {
            Some(prev) => atomic_symlink(prev, &self.current_link),
            None => match fs::remove_file(&self.current_link) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(e),
            },
        };
        if let Err(error) = &current_restored {
            errors.push(format!(
                "could not restore {}: {error}",
                self.current_link.display()
            ));
        }
        if let Some(previous_launcher) = restore_launcher {
            let launcher_res = match previous_launcher {
                Some(content) => {
                    spark_storage::write_atomic(&self.launcher, content).map_err(io::Error::other)
                }
                None => match fs::remove_file(&self.launcher) {
                    Ok(()) => Ok(()),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                    Err(e) => Err(e),
                },
            };
            if let Err(error) = launcher_res {
                errors.push(format!(
                    "could not restore {}: {error}",
                    self.launcher.display()
                ));
            }
        }
        // Only remove the newly staged version once `current` no longer points at it.
        if current_restored.is_ok() {
            if let Err(error) = fs::remove_dir_all(new_version_dir) {
                errors.push(format!(
                    "could not remove {}: {error}",
                    new_version_dir.display()
                ));
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(io::Error::other(errors.join("; ")))
        }
    }

    fn unique_version_dir_name(&self, version: &str) -> io::Result<String> {
        let is_free = |name: &str| {
            matches!(
                fs::symlink_metadata(self.versions_dir.join(name)),
                Err(e) if e.kind() == io::ErrorKind::NotFound
            )
        };
        if is_free(version) {
            return Ok(version.to_string());
        }
        let pid = std::process::id();
        for suffix in 1u32..=1000 {
            let candidate = format!("{version}-{pid}-{suffix}");
            if is_free(&candidate) {
                return Ok(candidate);
            }
        }
        Err(io::Error::other(format!(
            "Could not allocate a unique directory for version {version}."
        )))
    }

    fn read_managed_or_absent_launcher(&self, expected_entry: &str) -> io::Result<Option<String>> {
        match fs::symlink_metadata(&self.launcher) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
            Ok(meta) if !meta.file_type().is_file() => Err(io::Error::other(format!(
                "{} already exists and is not a regular Spark-managed launcher.",
                self.launcher.display()
            ))),
            Ok(_) => {
                let existing = fs::read_to_string(&self.launcher)?;
                if self.is_managed_launcher(&existing, expected_entry) {
                    Ok(Some(existing))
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
        existing == expected_entry
            || existing.lines().any(|line| line == "Exec=just run-release")
            || [false, true].into_iter().any(|extracted| {
                legacy_appimage_desktop_entry(&self.legacy_appimage, extracted)
                    .is_ok_and(|legacy| existing == legacy)
            })
    }

    fn desktop_entry(&self) -> io::Result<String> {
        let exec = escape_desktop_exec_path(&self.current_desktop())?;
        let name = self.app_name;
        let id = self.app_id;
        Ok(format!(
            "[Desktop Entry]\nType=Application\nName={name}\nExec=\"{exec}\"\nIcon={id}\nStartupWMClass={id}\nTerminal=false\nCategories=Development;\n"
        ))
    }

    pub(crate) fn ensure_icon(&self) -> io::Result<()> {
        let icon = self
            .icon_theme
            .join(format!("256x256/apps/{}.png", self.app_id));
        match fs::symlink_metadata(&icon) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let bytes: &[u8] = if self.app_id == PREVIEW_BIN {
                    include_bytes!("../icons/preview/128x128@2x.png")
                } else {
                    include_bytes!("../icons/128x128@2x.png")
                };
                spark_storage::write_atomic(&icon, bytes).map_err(io::Error::other)?;
            }
            Err(error) => return Err(error),
            Ok(_) => {}
        }
        // Desktops watch the theme root, not nested icon subdirectories.
        if let Ok(icon_meta) = fs::metadata(&icon) {
            if self.icon_theme.metadata()?.modified()? < icon_meta.modified()? {
                File::open(&self.icon_theme)?.set_modified(std::time::SystemTime::now())?;
            }
        }
        Ok(())
    }

    fn ensure_cli_link(&self) -> io::Result<CliLinkStatus> {
        let target = self.current_cli();
        match fs::symlink_metadata(&self.cli) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                atomic_symlink(&target, &self.cli)?;
                Ok(CliLinkStatus::Created)
            }
            Err(error) => Err(error),
            Ok(meta) if meta.file_type().is_symlink() => {
                let existing = fs::read_link(&self.cli)?;
                if existing == target {
                    Ok(CliLinkStatus::AlreadyManaged)
                } else if existing == self.legacy_managed_cli {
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
    let ok = !version.is_empty()
        && version != "."
        && version != ".."
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+'));
    if !ok {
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
    fs::set_permissions(dest, fs::Permissions::from_mode(0o755))
}

fn atomic_symlink(target: &Path, link_path: &Path) -> io::Result<()> {
    let parent = link_path
        .parent()
        .ok_or_else(|| io::Error::other("Symlink path has no parent directory."))?;
    fs::create_dir_all(parent)?;
    let name = link_path
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or("link");
    let pid = std::process::id();
    let mut last_err = None;
    for attempt in 0u32..100 {
        let tmp = parent.join(format!(".{name}.tmp.{pid}.{attempt}"));
        match symlink(target, &tmp) {
            Ok(()) => {
                return fs::rename(&tmp, link_path).inspect_err(|_| {
                    let _ = fs::remove_file(&tmp);
                });
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => last_err = Some(e),
            Err(e) => return Err(e),
        }
    }
    Err(last_err.unwrap_or_else(|| io::Error::other("Could not create temporary symlink.")))
}

/// Strictly extracts a verified Spark Linux `.tar.gz` update archive into
/// `staging_dir`, rejecting traversal, symlinks/hardlinks/special entries,
/// unexpected files, duplicates, and oversized payloads.
pub(crate) fn extract_update_archive(archive_bytes: &[u8], staging_dir: &Path) -> io::Result<()> {
    let invalid = |msg: String| io::Error::new(io::ErrorKind::InvalidData, msg);
    let mut archive = Archive::new(GzDecoder::new(io::Cursor::new(archive_bytes)));
    let (mut saw_root, mut saw_desktop, mut saw_cli, mut saw_script) = (false, false, false, false);

    for (count, entry) in archive.entries()?.enumerate() {
        if count >= MAX_ARCHIVE_ENTRIES {
            return Err(invalid("Archive contains too many entries.".into()));
        }
        let entry = entry?;
        let raw_bytes = entry.path_bytes();
        if raw_bytes.contains(&0) {
            return Err(invalid("Archive contains a NUL byte in path.".into()));
        }
        let raw = std::str::from_utf8(&raw_bytes)
            .map_err(|_| invalid("Archive contains a non-UTF-8 entry path.".into()))?;
        let kind = entry.header().entry_type();
        let norm = normalize_archive_entry_path(raw, kind == EntryType::Directory)?;

        match (kind, norm.as_str()) {
            (EntryType::Directory, "spark") if !saw_root => saw_root = true,
            (EntryType::Regular, "spark/spark-desktop") if !saw_desktop => {
                extract_bounded_file(entry, &staging_dir.join(DESKTOP_BIN), MAX_BINARY_BYTES)?;
                saw_desktop = true;
            }
            (EntryType::Regular, "spark/spark") if !saw_cli => {
                extract_bounded_file(entry, &staging_dir.join(CLI_BIN), MAX_BINARY_BYTES)?;
                saw_cli = true;
            }
            (EntryType::Regular, "spark/install.sh") if !saw_script => {
                if io::copy(&mut entry.take(MAX_SCRIPT_BYTES + 1), &mut io::sink())?
                    > MAX_SCRIPT_BYTES
                {
                    return Err(invalid(
                        "Archive entry spark/install.sh is too large.".into(),
                    ));
                }
                saw_script = true;
            }
            _ => {
                return Err(invalid(format!(
                    "Archive contains unexpected or duplicate {kind:?} entry '{raw}'."
                )));
            }
        }
    }

    if !saw_desktop || !saw_cli {
        return Err(invalid(
            "Archive must contain both spark/spark-desktop and spark/spark.".into(),
        ));
    }
    Ok(())
}

fn normalize_archive_entry_path(raw: &str, is_dir: bool) -> io::Result<String> {
    let bad = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Archive contains unsafe path '{raw}'."),
        )
    };
    if raw.is_empty()
        || raw.starts_with('/')
        || raw.contains('\\')
        || (!is_dir && raw.ends_with('/'))
    {
        return Err(bad());
    }
    let trimmed = if is_dir {
        raw.strip_suffix('/').unwrap_or(raw)
    } else {
        raw
    };
    let mut parts = Vec::new();
    let mut saw_curdir = false;
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::CurDir if parts.is_empty() && !saw_curdir => saw_curdir = true,
            Component::Normal(p) => parts.push(p.to_str().ok_or_else(bad)?),
            _ => return Err(bad()),
        }
    }
    if parts.is_empty() {
        return Err(bad());
    }
    Ok(parts.join("/"))
}

fn extract_bounded_file<R: Read>(reader: R, dest: &Path, max_bytes: u64) -> io::Result<()> {
    let mut out = OpenOptions::new().write(true).create_new(true).open(dest)?;
    let copied = io::copy(&mut reader.take(max_bytes + 1), &mut out)?;
    if copied == 0 || copied > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "Archive entry {} has invalid size ({copied} bytes).",
                dest.display()
            ),
        ));
    }
    out.sync_all()?;
    fs::set_permissions(dest, fs::Permissions::from_mode(0o755))
}

/// Validates a staged `spark-desktop` + `spark` pair: ELF magic, host shared
/// libraries (in a clean host env), and `--version` parity on both binaries.
pub(crate) fn validate_staged_pair(staging_dir: &Path, expected_version: &str) -> io::Result<()> {
    for (name, expected) in [
        (DESKTOP_BIN, format!("{DESKTOP_BIN} {expected_version}")),
        (CLI_BIN, format!("{CLI_BIN} {expected_version}")),
    ] {
        let bin = staging_dir.join(name);
        check_elf_magic(&bin)?;
        check_shared_libraries(&bin)?;
        check_binary_version(&bin, &expected)?;
    }
    Ok(())
}

pub(crate) fn check_elf_magic(path: &Path) -> io::Result<()> {
    let mut magic = [0u8; 4];
    File::open(path)?.read_exact(&mut magic).map_err(|_| {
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
    #[cfg(target_arch = "x86_64")]
    const LOADER: &str = "/lib64/ld-linux-x86-64.so.2";
    #[cfg(target_arch = "aarch64")]
    const LOADER: &str = "/lib/ld-linux-aarch64.so.1";
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    const LOADER: &str = "";

    let mut command = if !LOADER.is_empty() && Path::new(LOADER).is_file() {
        let mut c = Command::new(LOADER);
        c.env("LD_TRACE_LOADED_OBJECTS", "1").arg(binary);
        c
    } else {
        let mut c = Command::new("ldd");
        c.arg(binary);
        c
    };
    apply_clean_host_probe_env(&mut command);
    let output = run_command_with_timeout(command, VALIDATION_TIMEOUT)?;
    parse_dynamic_linker_output(
        binary,
        output.status.success(),
        &String::from_utf8_lossy(&output.stdout),
        &String::from_utf8_lossy(&output.stderr),
    )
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
            let lib = lib.trim();
            if rest.trim() == "not found" && !lib.is_empty() && !missing.iter().any(|m| m == lib) {
                missing.push(lib.to_string());
            }
        }
    }
    let errs: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if !missing.is_empty() || !errs.is_empty() || !success {
        let mut details = Vec::new();
        if !missing.is_empty() {
            details.push(format!("Missing shared libraries: {}", missing.join(", ")));
        }
        if !errs.is_empty() {
            details.push(format!("Dynamic linker errors: {}", errs.join("; ")));
        }
        if details.is_empty() {
            details.push("Dynamic linker check failed.".into());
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
        return Err(io::Error::other(format!(
            "{} --version failed ({}): {}",
            binary.display(),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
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
    if let Some(appdir) = std::env::var_os("APPDIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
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
    for key in APPIMAGE_VARS {
        command.env_remove(key);
    }
}

fn run_command_with_timeout(mut command: Command, timeout: Duration) -> io::Result<Output> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut out_pipe = child.stdout.take();
    let mut err_pipe = child.stderr.take();
    let out_t = thread::spawn(move || {
        let mut b = Vec::new();
        if let Some(mut p) = out_pipe.take() {
            let _ = p.read_to_end(&mut b);
        }
        b
    });
    let err_t = thread::spawn(move || {
        let mut b = Vec::new();
        if let Some(mut p) = err_pipe.take() {
            let _ = p.read_to_end(&mut b);
        }
        b
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait()? {
            Some(s) => break s,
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
    Ok(Output {
        status,
        stdout: out_t.join().unwrap_or_default(),
        stderr: err_t.join().unwrap_or_default(),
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
