use super::*;
use flate2::write::GzEncoder;
use flate2::Compression;
use std::os::unix::fs::PermissionsExt;
use tar::{Builder, Header};

fn build_tar_gz(entries: &[(&str, EntryType, &[u8], Option<&str>)]) -> Vec<u8> {
    let encoder = GzEncoder::new(Vec::new(), Compression::default());
    let mut tar = Builder::new(encoder);
    for (path, kind, data, link_target) in entries {
        let mut header = Header::new_gnu();
        header.set_entry_type(*kind);
        header.set_mode(if *kind == EntryType::Directory {
            0o755
        } else {
            0o755
        });
        header.set_size(if *kind == EntryType::Regular {
            data.len() as u64
        } else {
            0
        });
        if let Some(target) = link_target {
            header.set_link_name(target).unwrap();
        }
        // Set raw path bytes directly so tests can construct traversal/absolute paths.
        {
            let gnu = header.as_gnu_mut().unwrap();
            let raw = path.as_bytes();
            assert!(raw.len() < gnu.name.len(), "test path too long: {path}");
            gnu.name[..raw.len()].copy_from_slice(raw);
            gnu.name[raw.len()..].fill(0);
        }
        header.set_cksum();
        if *kind == EntryType::Regular {
            tar.append(&header, *data).unwrap();
        } else {
            tar.append(&header, io::empty()).unwrap();
        }
    }
    let encoder = tar.into_inner().unwrap();
    encoder.finish().unwrap()
}

fn write_fake_bundle(dir: &Path, desktop: &[u8], cli: &[u8]) {
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join("spark-desktop"), desktop).unwrap();
    fs::write(dir.join("spark"), cli).unwrap();
    fs::set_permissions(dir.join("spark-desktop"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(dir.join("spark"), fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn fresh_install_stages_version_pair_atomically_with_launcher_icon_and_cli() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("A home");
    let data = root.path().join("custom data");
    let install = Installation::new(&home, &data);
    let source = root.path().join("unpacked/spark");
    write_fake_bundle(&source, b"desktop-v1", b"cli-v1");

    let summary = install
        .install_from_directory(&source, "0.2.10", None, |_, _| Ok(()))
        .unwrap();
    fs::remove_dir_all(&source).unwrap();

    assert_eq!(summary.cli_status, CliLinkStatus::Created);
    assert!(!summary.legacy_appimage_present);
    assert_eq!(
        fs::read_link(&install.current_link).unwrap(),
        Path::new("versions/0.2.10")
    );
    assert_eq!(fs::read(install.current_desktop()).unwrap(), b"desktop-v1");
    assert_eq!(fs::read(install.current_cli()).unwrap(), b"cli-v1");
    assert_eq!(
        install
            .current_desktop()
            .metadata()
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o755
    );
    assert_eq!(
        install
            .current_cli()
            .metadata()
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o755
    );
    assert_eq!(fs::read_link(&install.cli).unwrap(), install.current_cli());
    assert_eq!(fs::read(&install.cli).unwrap(), b"cli-v1");

    let entry = fs::read_to_string(&install.launcher).unwrap();
    assert!(entry.contains(&format!(
        "Exec=\"{}/spark/current/spark-desktop\"\n",
        data.display()
    )));
    assert!(install
        .icon_theme
        .join("256x256/apps/spark-desktop.png")
        .is_file());
    assert!(install
        .verify_managed_exe(&install.versions_dir.join("0.2.10/spark-desktop"))
        .is_ok());
    assert!(install
        .verify_managed_exe(&root.path().join("other/spark-desktop"))
        .is_err());
}

#[test]
fn install_migrates_legacy_appimage_and_source_launchers_without_deleting_appimage() {
    for extracted in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let data = root.path().join("data");
        let install = Installation::new(&home, &data);

        // Simulate an existing 0.2.9 AppImage installation.
        fs::create_dir_all(install.legacy_appimage.parent().unwrap()).unwrap();
        fs::write(&install.legacy_appimage, b"legacy-appimage").unwrap();
        fs::create_dir_all(install.launcher.parent().unwrap()).unwrap();
        let legacy_desktop =
            legacy_appimage_desktop_entry(&install.legacy_appimage, extracted).unwrap();
        fs::write(&install.launcher, &legacy_desktop).unwrap();
        fs::create_dir_all(install.legacy_managed_cli.parent().unwrap()).unwrap();
        fs::write(&install.legacy_managed_cli, b"legacy-cli").unwrap();
        fs::create_dir_all(install.cli.parent().unwrap()).unwrap();
        symlink(&install.legacy_managed_cli, &install.cli).unwrap();

        let source = root.path().join("spark");
        write_fake_bundle(&source, b"desktop-v2", b"cli-v2");

        let summary = install
            .install_from_directory(&source, "0.2.10", None, |_, _| Ok(()))
            .unwrap();

        assert_eq!(summary.cli_status, CliLinkStatus::UpdatedLegacyLink);
        assert!(summary.legacy_appimage_present);
        // Existing AppImage is never silently deleted.
        assert_eq!(
            fs::read(&install.legacy_appimage).unwrap(),
            b"legacy-appimage"
        );
        // Launcher and managed CLI symlink now point at the atomic current link.
        let entry = fs::read_to_string(&install.launcher).unwrap();
        assert!(entry.contains(&format!(
            "Exec=\"{}/spark/current/spark-desktop\"\n",
            data.display()
        )));
        assert_eq!(fs::read_link(&install.cli).unwrap(), install.current_cli());
        assert_eq!(fs::read(&install.cli).unwrap(), b"cli-v2");
    }

    // Legacy `just run-release` desktop launcher is also recognized as Spark-managed.
    let root = tempfile::tempdir().unwrap();
    let install = Installation::new(&root.path().join("h"), &root.path().join("d"));
    fs::create_dir_all(install.launcher.parent().unwrap()).unwrap();
    fs::write(
        &install.launcher,
        "[Desktop Entry]\nName=Spark\nExec=just run-release\n",
    )
    .unwrap();
    let source = root.path().join("spark");
    write_fake_bundle(&source, b"desktop-v2", b"cli-v2");
    install
        .install_from_directory(&source, "0.2.10", None, |_, _| Ok(()))
        .unwrap();
    assert!(fs::read_to_string(&install.launcher)
        .unwrap()
        .contains("spark/current/spark-desktop"));
}

#[test]
fn install_preserves_custom_launcher_unrelated_cli_and_refuses_non_symlink_current() {
    let root = tempfile::tempdir().unwrap();
    let install = Installation::new(&root.path().join("home"), &root.path().join("data"));
    let source = root.path().join("spark");
    write_fake_bundle(&source, b"desktop-v1", b"cli-v1");

    // 1. Custom regular .desktop file -> refused with zero side effects.
    fs::create_dir_all(install.launcher.parent().unwrap()).unwrap();
    fs::write(&install.launcher, "my custom launcher").unwrap();
    assert!(install
        .install_from_directory(&source, "0.2.10", None, |_, _| Ok(()))
        .is_err());
    assert_eq!(fs::read(&install.launcher).unwrap(), b"my custom launcher");
    assert!(!install.versions_dir.exists());
    assert!(!install.current_link.exists());

    // 2. Symlinked .desktop file -> refused with zero side effects.
    fs::remove_file(&install.launcher).unwrap();
    symlink("/etc/custom.desktop", &install.launcher).unwrap();
    assert!(install
        .install_from_directory(&source, "0.2.10", None, |_, _| Ok(()))
        .is_err());
    assert_eq!(
        fs::read_link(&install.launcher).unwrap(),
        Path::new("/etc/custom.desktop")
    );
    assert!(!install.current_link.exists());

    // 3. Unrelated dangling symlink at ~/.local/bin/spark -> preserved untouched.
    fs::remove_file(&install.launcher).unwrap();
    fs::create_dir_all(install.cli.parent().unwrap()).unwrap();
    symlink("/missing/external-cli", &install.cli).unwrap();
    let summary = install
        .install_from_directory(&source, "0.2.10", None, |_, _| Ok(()))
        .unwrap();
    assert_eq!(summary.cli_status, CliLinkStatus::PreservedExisting);
    assert_eq!(
        fs::read_link(&install.cli).unwrap(),
        Path::new("/missing/external-cli")
    );

    // 4. Standalone regular file at ~/.local/bin/spark -> preserved untouched.
    fs::remove_file(&install.cli).unwrap();
    fs::write(&install.cli, b"user-standalone-cli").unwrap();
    let summary = install
        .install_from_directory(&source, "0.2.11", None, |_, _| Ok(()))
        .unwrap();
    assert_eq!(summary.cli_status, CliLinkStatus::PreservedExisting);
    assert_eq!(fs::read(&install.cli).unwrap(), b"user-standalone-cli");

    // 5. Non-symlink at `current` -> refused cleanly without overwriting.
    fs::remove_file(&install.current_link).unwrap();
    fs::create_dir_all(&install.current_link).unwrap();
    assert!(install
        .install_from_directory(&source, "0.2.12", None, |_, _| Ok(()))
        .is_err());
    assert!(fs::symlink_metadata(&install.current_link)
        .unwrap()
        .is_dir());
}

#[test]
fn installing_and_repairing_the_icon_invalidates_an_existing_theme_cache() {
    let root = tempfile::tempdir().unwrap();
    let install = Installation::new(root.path(), root.path());
    let icon = install.icon_theme.join("256x256/apps/spark-desktop.png");
    fs::create_dir_all(icon.parent().unwrap()).unwrap();
    let theme = fs::File::open(&install.icon_theme).unwrap();
    for _ in 0..2 {
        theme
            .set_modified(std::time::SystemTime::UNIX_EPOCH)
            .unwrap();
        install.ensure_icon().unwrap();
        let refreshed = theme.metadata().unwrap().modified().unwrap();
        assert!(refreshed >= icon.metadata().unwrap().modified().unwrap());
        install.ensure_icon().unwrap();
        assert_eq!(theme.metadata().unwrap().modified().unwrap(), refreshed);
    }
}

#[test]
fn staged_update_switches_atomically_prunes_older_versions_and_preserves_custom_launcher() {
    let root = tempfile::tempdir().unwrap();
    let install = Installation::new(&root.path().join("home"), &root.path().join("data"));
    let source = root.path().join("src");
    write_fake_bundle(&source, b"desktop-0.2.10", b"cli-0.2.10");
    install
        .install_from_directory(&source, "0.2.10", None, |_, _| Ok(()))
        .unwrap();

    // User adds a custom comment to their .desktop file after installing.
    let custom_desktop = format!(
        "{}Comment=My Custom Spark\n",
        fs::read_to_string(&install.launcher).unwrap()
    );
    fs::write(&install.launcher, &custom_desktop).unwrap();

    let v11_archive = build_tar_gz(&[
        ("spark", EntryType::Directory, b"", None),
        (
            "spark/spark-desktop",
            EntryType::Regular,
            b"desktop-0.2.11",
            None,
        ),
        ("spark/spark", EntryType::Regular, b"cli-0.2.11", None),
        ("spark/install.sh", EntryType::Regular, b"#!/bin/sh\n", None),
    ]);
    let running_v10 = install.versions_dir.join("0.2.10/spark-desktop");
    install
        .apply_update_archive(&v11_archive, "0.2.11", Some(&running_v10), |_, _| Ok(()))
        .unwrap();

    assert_eq!(
        fs::read_link(&install.current_link).unwrap(),
        Path::new("versions/0.2.11")
    );
    assert_eq!(
        fs::read(install.current_desktop()).unwrap(),
        b"desktop-0.2.11"
    );
    assert_eq!(fs::read(&install.cli).unwrap(), b"cli-0.2.11");
    // Previous running version is kept during the switch; install.sh is not copied into version dir.
    assert!(install.versions_dir.join("0.2.10").is_dir());
    assert!(!install.versions_dir.join("0.2.11/install.sh").exists());
    // User-edited desktop entry pointing at current/spark-desktop is kept intact.
    assert_eq!(
        fs::read_to_string(&install.launcher).unwrap(),
        custom_desktop
    );

    // A second upgrade to 0.2.12 (running from 0.2.11) prunes 0.2.10 while keeping 0.2.11 and 0.2.12.
    let v12_archive = build_tar_gz(&[
        ("./spark", EntryType::Directory, b"", None),
        (
            "./spark/spark-desktop",
            EntryType::Regular,
            b"desktop-0.2.12",
            None,
        ),
        ("./spark/spark", EntryType::Regular, b"cli-0.2.12", None),
    ]);
    let running_v11 = install.versions_dir.join("0.2.11/spark-desktop");
    install
        .apply_update_archive(&v12_archive, "0.2.12", Some(&running_v11), |_, _| Ok(()))
        .unwrap();
    assert_eq!(
        fs::read_link(&install.current_link).unwrap(),
        Path::new("versions/0.2.12")
    );
    assert!(install.versions_dir.join("0.2.12").is_dir());
    assert!(install.versions_dir.join("0.2.11").is_dir());
    assert!(!install.versions_dir.join("0.2.10").exists());

    // Reinstalling the exact same version label allocates a distinct directory without clobbering.
    let running_v12 = install.versions_dir.join("0.2.12/spark-desktop");
    let dir = install
        .apply_update_archive(&v12_archive, "0.2.12", Some(&running_v12), |_, _| Ok(()))
        .unwrap();
    assert_ne!(dir, install.versions_dir.join("0.2.12"));
    assert!(install.versions_dir.join("0.2.12").is_dir());
    assert!(dir.is_dir());
}

#[test]
fn failed_upgrades_and_untrusted_archives_preserve_existing_installation() {
    let root = tempfile::tempdir().unwrap();
    let install = Installation::new(&root.path().join("home"), &root.path().join("data"));
    let source = root.path().join("src");
    write_fake_bundle(&source, b"desktop-good", b"cli-good");
    install
        .install_from_directory(&source, "0.2.10", None, |_, _| Ok(()))
        .unwrap();

    let untrusted_cases: Vec<(&str, Vec<u8>)> = vec![
        ("corrupt gzip", b"not a gzip archive".to_vec()),
        (
            "path traversal",
            build_tar_gz(&[
                ("../evil", EntryType::Regular, b"x", None),
                ("spark/spark-desktop", EntryType::Regular, b"d", None),
                ("spark/spark", EntryType::Regular, b"c", None),
            ]),
        ),
        (
            "nested traversal",
            build_tar_gz(&[
                ("spark/../evil", EntryType::Regular, b"x", None),
                ("spark/spark-desktop", EntryType::Regular, b"d", None),
                ("spark/spark", EntryType::Regular, b"c", None),
            ]),
        ),
        (
            "absolute path",
            build_tar_gz(&[
                ("/tmp/evil", EntryType::Regular, b"x", None),
                ("spark/spark-desktop", EntryType::Regular, b"d", None),
                ("spark/spark", EntryType::Regular, b"c", None),
            ]),
        ),
        (
            "symlink entry",
            build_tar_gz(&[
                (
                    "spark/spark-desktop",
                    EntryType::Symlink,
                    b"",
                    Some("/bin/sh"),
                ),
                ("spark/spark", EntryType::Regular, b"c", None),
            ]),
        ),
        (
            "hardlink entry",
            build_tar_gz(&[
                (
                    "spark/spark-desktop",
                    EntryType::Link,
                    b"",
                    Some("spark/spark"),
                ),
                ("spark/spark", EntryType::Regular, b"c", None),
            ]),
        ),
        (
            "unexpected extra file",
            build_tar_gz(&[
                ("spark/spark-desktop", EntryType::Regular, b"d", None),
                ("spark/spark", EntryType::Regular, b"c", None),
                ("spark/extra", EntryType::Regular, b"x", None),
            ]),
        ),
        (
            "duplicate desktop binary",
            build_tar_gz(&[
                ("spark/spark-desktop", EntryType::Regular, b"d1", None),
                ("spark/spark-desktop", EntryType::Regular, b"d2", None),
                ("spark/spark", EntryType::Regular, b"c", None),
            ]),
        ),
        (
            "missing cli",
            build_tar_gz(&[("spark/spark-desktop", EntryType::Regular, b"d", None)]),
        ),
        (
            "missing desktop",
            build_tar_gz(&[("spark/spark", EntryType::Regular, b"c", None)]),
        ),
        (
            "empty binary",
            build_tar_gz(&[
                ("spark/spark-desktop", EntryType::Regular, b"", None),
                ("spark/spark", EntryType::Regular, b"c", None),
            ]),
        ),
        (
            "trailing slash on regular file",
            build_tar_gz(&[
                ("spark/spark-desktop/", EntryType::Regular, b"d", None),
                ("spark/spark", EntryType::Regular, b"c", None),
            ]),
        ),
        (
            "oversized install.sh",
            build_tar_gz(&[
                ("spark/spark-desktop", EntryType::Regular, b"d", None),
                ("spark/spark", EntryType::Regular, b"c", None),
                (
                    "spark/install.sh",
                    EntryType::Regular,
                    &vec![b'a'; (MAX_SCRIPT_BYTES as usize) + 16],
                    None,
                ),
            ]),
        ),
    ];

    for (label, archive) in untrusted_cases {
        let err = install
            .apply_update_archive(&archive, "0.2.11", None, |_, _| Ok(()))
            .expect_err(label);
        assert!(!err.to_string().is_empty(), "{label}");
    }

    // Invalid version label is rejected before touching disk.
    let valid_archive = build_tar_gz(&[
        (
            "spark/spark-desktop",
            EntryType::Regular,
            b"desktop-new",
            None,
        ),
        ("spark/spark", EntryType::Regular, b"cli-new", None),
    ]);
    assert!(install
        .apply_update_archive(&valid_archive, "../0.2.11", None, |_, _| Ok(()))
        .is_err());

    // Validator failure (e.g. missing WebKitGTK or version mismatch) rolls back cleanly.
    let err = install
        .apply_update_archive(&valid_archive, "0.2.11", None, |_, _| {
            Err(io::Error::other(
                "Missing shared libraries: libwebkit2gtk-4.1.so.0",
            ))
        })
        .expect_err("validation failure must abort upgrade");
    assert!(err.to_string().contains("libwebkit2gtk-4.1.so.0"));

    // Existing installation is intact and no leftover staging directories remain.
    assert_eq!(
        fs::read_link(&install.current_link).unwrap(),
        Path::new("versions/0.2.10")
    );
    assert_eq!(
        fs::read(install.current_desktop()).unwrap(),
        b"desktop-good"
    );
    assert_eq!(fs::read(&install.cli).unwrap(), b"cli-good");
    let entries: Vec<_> = fs::read_dir(&install.versions_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(entries, vec![OsString::from("0.2.10")]);
}

#[test]
fn elf_and_dynamic_linker_checks_report_missing_libraries_and_accept_valid_host_elf() {
    let root = tempfile::tempdir().unwrap();
    let script = root.path().join("not-elf");
    fs::write(&script, b"#!/bin/sh\necho hi\n").unwrap();
    assert!(check_elf_magic(&script).is_err());

    // Real current test binary is a valid Linux ELF whose host shared libs resolve.
    let current = std::env::current_exe().unwrap();
    check_elf_magic(&current).unwrap();
    check_shared_libraries(&current).unwrap();

    // Missing shared libraries are reported with distro install hints.
    let err = parse_dynamic_linker_output(
        Path::new("/tmp/spark-desktop"),
        true,
        "\tlinux-vdso.so.1 (0x00007fff)\n\tlibwebkit2gtk-4.1.so.0 => not found\n\tlibasound.so.2 => not found\n",
        "",
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("libwebkit2gtk-4.1.so.0"), "{err}");
    assert!(err.contains("libasound.so.2"), "{err}");
    assert!(err.contains("libwebkit2gtk-4.1-0"), "{err}");

    // Missing GLIBC symbol versions reported on stderr even when exit code is 0.
    let err = parse_dynamic_linker_output(
        Path::new("/tmp/spark-desktop"),
        true,
        "\tlibc.so.6 => /lib/x86_64-linux-gnu/libc.so.6 (0x00007fff)\n",
        "/tmp/spark-desktop: /lib/x86_64-linux-gnu/libc.so.6: version `GLIBC_2.43' not found\n",
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("GLIBC_2.43"), "{err}");
}
