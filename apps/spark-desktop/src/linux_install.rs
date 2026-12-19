//! Per-user installation for the Linux AppImage, before opening the Spark home.
use gtk::prelude::*;
use gtk::{ButtonsType, DialogFlags, MessageDialog, MessageType, ResponseType};
use std::os::unix::{fs::symlink, process::CommandExt};
use std::path::{Path, PathBuf};
use std::{env, fs, io};

pub(crate) struct AppImage {
    pub path: PathBuf,
    dir: PathBuf,
}

impl AppImage {
    pub fn current() -> Option<Self> {
        // A development build started from a Spark terminal can inherit both variables.
        let dir = PathBuf::from(env::var_os("APPDIR")?);
        let path = PathBuf::from(env::var_os("APPIMAGE")?);
        (path.is_absolute() && env::current_exe().ok()? == dir.join("usr/bin/spark-desktop"))
            .then_some(Self { path, dir })
    }

    fn extracted(&self) -> bool {
        // The runtime consumes --appimage-extract-and-run before Spark sees argv.
        self.dir
            .file_name()
            .is_some_and(|n| n.as_encoded_bytes().starts_with(b"appimage_extracted_"))
    }

    // AppRun changes cwd and injects library, executable and GTK paths from a
    // temporary mount. exec releases the old process's home lock before the
    // replacement opens the same database. On failure the UI can report it.
    pub fn relaunch(&self, image: &Path) -> io::Error {
        let mut command = std::process::Command::new(image);
        command.current_dir(image.parent().unwrap());
        if self.extracted() {
            command.arg("--appimage-extract-and-run");
        }
        for (key, value) in env::vars_os() {
            if env::split_paths(&value).any(|p| p.starts_with(&self.dir)) {
                let host = env::split_paths(&value)
                    .filter(|p| !p.starts_with(&self.dir) && !p.as_os_str().is_empty());
                let paths = env::join_paths(host).expect("paths split on the same separator");
                if paths.is_empty() {
                    command.env_remove(key);
                } else {
                    command.env(key, paths);
                }
            }
        }
        command
            .env_remove("APPIMAGE")
            .env_remove("ARGV0")
            .env_remove("OWD")
            .exec()
    }

    pub fn offer_install(&self) {
        if let Err(error) = self.setup() {
            let dialog = MessageDialog::new(
                None::<&gtk::Window>,
                DialogFlags::MODAL,
                MessageType::Error,
                ButtonsType::Close,
                "Spark could not finish desktop setup",
            );
            dialog.set_secondary_text(Some(&format!(
                "{error}\n\nSpark will open from {}.",
                self.path.display()
            )));
            dialog.run();
            dialog.close();
        }
    }

    fn setup(&self) -> io::Result<()> {
        let install = Installation::new(&gtk::glib::home_dir(), &gtk::glib::user_data_dir());
        let bundled = self.dir.join("usr/bin/spark");
        if self.path == install.image && install.launcher.is_file() {
            install.ensure_icon()?;
            return install.refresh_cli(&bundled);
        }
        let portable = gtk::glib::user_config_dir().join("dev.spark.desktop/portable");
        if portable.try_exists()? || (self.path != install.image && install.image.try_exists()?) {
            return Ok(());
        }
        let dialog = MessageDialog::new(
            None::<&gtk::Window>,
            DialogFlags::MODAL,
            MessageType::Question,
            ButtonsType::None,
            "Install Spark on this computer?",
        );
        let cli_note = if install.cli.is_symlink() || install.cli.try_exists()? {
            "Your existing ~/.local/bin/spark will be left alone."
        } else {
            "The spark command will be available in ~/.local/bin."
        };
        dialog.set_secondary_text(Some(&format!(
            "Keep Spark in ~/Applications/Spark.AppImage and add it to your applications menu.\n\n{cli_note}"
        )));
        dialog.add_button("Run without installing", ResponseType::Reject);
        dialog.add_button("Install Spark", ResponseType::Accept);
        let response = dialog.run();
        dialog.close();
        match response {
            ResponseType::Reject => {
                spark_storage::write_atomic(portable, []).map_err(io::Error::other)?
            }
            ResponseType::Accept => {
                install.create(self, &bundled)?;
                if self.path != install.image {
                    let error = self.relaunch(&install.image);
                    return Err(io::Error::other(format!(
                        "Installed {}, but could not launch it: {error}",
                        install.image.display()
                    )));
                }
            }
            _ => {}
        }
        Ok(())
    }
}

struct Installation {
    image: PathBuf,
    launcher: PathBuf,
    icon_theme: PathBuf,
    cli: PathBuf,
    managed_cli: PathBuf,
}

impl Installation {
    fn new(home: &Path, data: &Path) -> Self {
        Self {
            image: home.join("Applications/Spark.AppImage"),
            launcher: data.join("applications/spark-desktop.desktop"),
            icon_theme: data.join("icons/hicolor"),
            cli: home.join(".local/bin/spark"),
            managed_cli: data.join("spark/bin/spark"),
        }
    }

    fn create(&self, source: &AppImage, bundled: &Path) -> io::Result<()> {
        let entry = desktop_entry(&self.image, source.extracted())?;
        if self.launcher.try_exists()? {
            let existing = fs::read_to_string(&self.launcher)?;
            if existing.lines().any(|line| line == "Exec=just run-release") {
                let dev = self.launcher.with_file_name("spark-development.desktop");
                if !dev.try_exists()? {
                    spark_storage::write_atomic(
                        dev,
                        existing
                            .replace("Name=Spark\n", "Name=Spark (Development)\n")
                            .replace(
                                "Exec=just run-release",
                                "Exec=bash -ic \"exec just run-release\"",
                            ),
                    )
                    .map_err(io::Error::other)?;
                }
            } else if existing != entry {
                return Err(io::Error::other(format!(
                    "{} already exists.",
                    self.launcher.display()
                )));
            }
        }

        let copy = if source.path != self.image {
            Some(stage_copy(&source.path, &self.image)?)
        } else {
            None
        };
        self.ensure_icon()?;
        if !self.cli.is_symlink() && !self.cli.try_exists()? {
            fs::create_dir_all(self.cli.parent().unwrap())?;
            stage_copy(bundled, &self.managed_cli)?.persist_noclobber(&self.managed_cli)?;
            symlink(&self.managed_cli, &self.cli)?;
        }
        if let Some(copy) = copy {
            copy.persist_noclobber(&self.image)?;
        }
        spark_storage::write_atomic(&self.launcher, entry).map_err(io::Error::other)
    }

    fn ensure_icon(&self) -> io::Result<()> {
        let icon = self.icon_theme.join("256x256/apps/spark-desktop.png");
        if !icon.try_exists()? {
            spark_storage::write_atomic(&icon, include_bytes!("../icons/128x128@2x.png"))
                .map_err(io::Error::other)?;
        }
        // Desktops watch the theme root, not its nested icon directories.
        // Also repair installations that wrote the PNG without touching the root.
        if self.icon_theme.metadata()?.modified()? < icon.metadata()?.modified()? {
            fs::File::open(&self.icon_theme)?.set_modified(std::time::SystemTime::now())?;
        }
        Ok(())
    }

    fn refresh_cli(&self, bundled: &Path) -> io::Result<()> {
        // Only update the link we installed. A standalone CLI belongs to the user.
        if self.cli.read_link().ok().as_ref() == Some(&self.managed_cli)
            && (!self.managed_cli.try_exists()?
                || self.managed_cli.metadata()?.modified()? < self.image.metadata()?.modified()?)
        {
            stage_copy(bundled, &self.managed_cli)?.persist(&self.managed_cli)?;
        }
        Ok(())
    }
}

fn stage_copy(source: &Path, target: &Path) -> io::Result<tempfile::NamedTempFile> {
    let parent = target.parent().unwrap();
    fs::create_dir_all(parent)?;
    let temp = tempfile::NamedTempFile::new_in(parent)?;
    fs::copy(source, temp.path()).map_err(|e| {
        io::Error::other(format!(
            "Could not copy {} to {}: {e}",
            source.display(),
            target.display()
        ))
    })?;
    Ok(temp)
}

fn desktop_entry(image: &Path, extracted: bool) -> io::Result<String> {
    let path = image
        .to_str()
        .filter(|p| !p.contains(['\n', '\r']))
        .ok_or_else(|| {
            io::Error::other("The install path cannot be used in a desktop shortcut.")
        })?;
    // Escape Exec's quoted argument, then the desktop file's string layer.
    let exec = path
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('$', "\\$")
        .replace('`', "\\`")
        .replace('%', "%%")
        .replace('\\', "\\\\");
    let flag = if extracted {
        " --appimage-extract-and-run"
    } else {
        ""
    };
    Ok(format!("[Desktop Entry]\nType=Application\nName=Spark\nExec=\"{exec}\"{flag}\nIcon=spark-desktop\nStartupWMClass=spark-desktop\nTerminal=false\nCategories=Development;\n"))
}

#[cfg(test)]
#[path = "../tests/contracts/linux_install.rs"]
mod tests;
