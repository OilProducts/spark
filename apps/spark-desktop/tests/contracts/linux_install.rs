use super::*;
use std::os::unix::fs::PermissionsExt;

#[test]
fn install_registers_the_stable_image_and_preserves_the_development_launcher() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("A home");
    let install = Installation::new(&home, &root.path().join("custom data"));
    let source = AppImage {
        path: root.path().join("Spark_1.AppImage"),
        dir: root.path().join("appimage_extracted_test"),
    };
    fs::write(&source.path, "app").unwrap();
    fs::set_permissions(&source.path, fs::Permissions::from_mode(0o755)).unwrap();
    fs::create_dir_all(install.launcher.parent().unwrap()).unwrap();
    fs::write(
        &install.launcher,
        "[Desktop Entry]\nName=Spark\nExec=just run-release\n",
    )
    .unwrap();
    let bundled = root.path().join("spark");
    fs::write(&bundled, "old").unwrap();
    install.create(&source, &bundled).unwrap();
    fs::remove_file(&source.path).unwrap();

    assert_eq!(fs::read(&install.image).unwrap(), b"app");
    assert_eq!(
        install.image.metadata().unwrap().permissions().mode() & 0o111,
        0o111
    );
    let entry = fs::read_to_string(&install.launcher).unwrap();
    assert!(entry.contains(&format!(
        "Exec=\"{}/Applications/Spark.AppImage\" --appimage-extract-and-run\n",
        home.display()
    )));
    assert!(install
        .icon_theme
        .join("256x256/apps/spark-desktop.png")
        .is_file());
    assert!(
        fs::read_to_string(install.launcher.with_file_name("spark-development.desktop"))
            .unwrap()
            .contains("Name=Spark (Development)")
    );
    assert_eq!(fs::read(&install.cli).unwrap(), b"old");

    // An update replaces the AppImage. The next launch refreshes its CLI.
    fs::write(&bundled, "new").unwrap();
    fs::File::open(&install.managed_cli)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH)
        .unwrap();
    install.refresh_cli(&bundled).unwrap();
    assert_eq!(fs::read(&install.cli).unwrap(), b"new");
}

#[test]
fn installing_and_repairing_the_icon_invalidates_an_existing_theme_cache() {
    let root = tempfile::tempdir().unwrap();
    let install = Installation::new(root.path(), root.path());
    let icon = install.icon_theme.join("256x256/apps/spark-desktop.png");
    fs::create_dir_all(icon.parent().unwrap()).unwrap();
    let theme = fs::File::open(&install.icon_theme).unwrap();
    // First install into a populated theme, then reopen with a stale cache.
    for _ in 0..2 {
        theme.set_modified(std::time::UNIX_EPOCH).unwrap();
        install.ensure_icon().unwrap();
        let refreshed = theme.metadata().unwrap().modified().unwrap();
        assert!(refreshed >= icon.metadata().unwrap().modified().unwrap());
        install.ensure_icon().unwrap();
        assert_eq!(theme.metadata().unwrap().modified().unwrap(), refreshed);
    }
}

#[test]
fn install_leaves_an_existing_cli_and_custom_launcher_alone() {
    let root = tempfile::tempdir().unwrap();
    let install = Installation::new(root.path(), &root.path().join("data"));
    let source = AppImage {
        path: root.path().join("download"),
        dir: root.path().to_owned(),
    };
    fs::write(&source.path, "app").unwrap();
    fs::create_dir_all(install.launcher.parent().unwrap()).unwrap();
    fs::write(&install.launcher, "my launcher").unwrap();
    assert!(install.create(&source, &source.path).is_err());
    assert_eq!(fs::read(&install.launcher).unwrap(), b"my launcher");
    assert!(!install.image.exists());

    fs::remove_file(&install.launcher).unwrap();
    fs::create_dir_all(install.cli.parent().unwrap()).unwrap();
    symlink("/missing/external-cli", &install.cli).unwrap();
    install.create(&source, &source.path).unwrap();
    install.refresh_cli(&source.path).unwrap();
    assert_eq!(
        install.cli.read_link().unwrap(),
        Path::new("/missing/external-cli")
    );
    assert!(!install.managed_cli.exists());
}
