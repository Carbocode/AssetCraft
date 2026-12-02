#[cfg(target_os = "linux")]
use super::desktop_command;
use super::desktop_trash;
#[cfg(windows)]
use super::desktop_trash_windows;
use std::fs;
#[cfg(target_os = "linux")]
use std::path::Path;
#[cfg(target_os = "linux")]
use std::process::Command;
#[cfg(target_os = "linux")]
use std::{ffi::OsString, os::unix::ffi::OsStringExt};

#[cfg(target_os = "linux")]
#[test]
fn desktop_trash_gio_round_trip() {
    const SANDBOX_BINARY: &str = "/assetcraft-trash-tests";
    let executable = std::env::current_exe().unwrap();
    if executable == Path::new(SANDBOX_BINARY) {
        exercise_isolated_gio_trash();
        println!("Isolated GIO Trash checks completed");
        return;
    }

    let sandbox = || {
        let mut command = Command::new("bwrap");
        command.args([
            "--unshare-all",
            "--die-with-parent",
            "--clearenv",
            "--setenv",
            "PATH",
            "/usr/bin",
            "--setenv",
            "HOME",
            "/tmp/assetcraft-home",
            "--setenv",
            "XDG_DATA_HOME",
            "/tmp/assetcraft-home/data",
            "--setenv",
            "XDG_RUNTIME_DIR",
            "/run",
            "--ro-bind",
            "/usr",
            "/usr",
            "--symlink",
            "usr/bin",
            "/bin",
            "--symlink",
            "usr/lib",
            "/lib",
            "--symlink",
            "usr/lib64",
            "/lib64",
            "--ro-bind",
            "/etc/passwd",
            "/etc/passwd",
            "--ro-bind",
            "/etc/group",
            "/etc/group",
            "--proc",
            "/proc",
            "--dev",
            "/dev",
            "--tmpfs",
            "/tmp",
            "--tmpfs",
            "/run",
            "--tmpfs",
            "/assetcraft-volume",
            "--tmpfs",
            "/assetcraft-inaccessible",
        ]);
        command
    };

    let probe = sandbox()
        .args([
            "/usr/bin/dbus-run-session",
            "--",
            "/usr/bin/gio",
            "info",
            "trash:///",
        ])
        .output();
    match probe {
        Ok(probe) if probe.status.success() => {}
        Ok(probe) => {
            eprintln!(
                "Skipping the native GIO test because its isolated backend is unavailable: {}",
                String::from_utf8_lossy(&probe.stderr)
            );
            return;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("Skipping the native GIO test because Bubblewrap is unavailable");
            return;
        }
        Err(error) => panic!("Could not start the GIO test sandbox: {error}"),
    }

    let output = sandbox()
        .arg("--ro-bind")
        .arg(executable)
        .arg(SANDBOX_BINARY)
        .args([
            "/usr/bin/dbus-run-session",
            "--",
            SANDBOX_BINARY,
            "--exact",
            "trash::desktop_trash_gio_round_trip",
            "--nocapture",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "Isolated GIO Trash test failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("Isolated GIO Trash checks completed")
    );
}

#[cfg(target_os = "linux")]
fn exercise_isolated_gio_trash() {
    use std::os::unix::fs::PermissionsExt;

    let home = Path::new("/tmp/assetcraft-home");
    assert_eq!(std::env::var_os("HOME").as_deref(), Some(home.as_os_str()));
    assert_eq!(
        std::env::var_os("XDG_DATA_HOME").as_deref(),
        Some(home.join("data").as_os_str())
    );
    fs::create_dir(home).unwrap();
    fs::set_permissions(
        "/assetcraft-inaccessible",
        fs::Permissions::from_mode(0o000),
    )
    .unwrap();

    let name = OsString::from_vec(b"fixture with tab\tnewline\nbackslash\\and byte\xff".to_vec());
    let first_folder = home.join("first");
    let second_folder = home.join("second");
    fs::create_dir(&first_folder).unwrap();
    fs::create_dir(&second_folder).unwrap();
    let first = first_folder.join(&name);
    let second = second_folder.join(&name);
    fs::write(&first, b"first item").unwrap();
    fs::write(&second, b"second item").unwrap();
    assert!(!home.join("data/Trash").exists());
    for path in [&first, &second] {
        desktop_command::command_output(Command::new("gio").arg("trash").arg(path)).unwrap();
    }

    let listing = desktop_trash::read().unwrap();
    assert!(listing.warnings.is_empty());
    assert_eq!(listing.entries.len(), 2);
    assert!(
        listing
            .entries
            .iter()
            .all(|entry| entry.name == name.to_string_lossy())
    );
    let item = listing
        .entries
        .iter()
        .find_map(|entry| {
            entry
                .restore
                .as_ref()
                .filter(|item| item.destination == first)
        })
        .unwrap();

    fs::write(&first, b"keep existing").unwrap();
    assert_eq!(
        desktop_trash::restore(item).unwrap_err().kind(),
        std::io::ErrorKind::AlreadyExists
    );
    assert_eq!(fs::read(&first).unwrap(), b"keep existing");
    assert_eq!(desktop_trash::read().unwrap().entries.len(), 2);
    fs::remove_file(&first).unwrap();
    std::os::unix::fs::symlink(first_folder.join("missing"), &first).unwrap();
    assert_eq!(
        desktop_trash::restore(item).unwrap_err().kind(),
        std::io::ErrorKind::AlreadyExists
    );
    assert!(fs::symlink_metadata(&first).unwrap().is_symlink());
    fs::remove_file(&first).unwrap();
    fs::remove_dir(&first_folder).unwrap();

    desktop_trash::restore(item).unwrap();
    assert_eq!(fs::read(&first).unwrap(), b"first item");
    assert_eq!(
        desktop_trash::restore(item).unwrap_err().kind(),
        std::io::ErrorKind::Other
    );
    let remaining = desktop_trash::read().unwrap();
    assert_eq!(remaining.entries.len(), 1);
    assert_eq!(
        remaining.entries[0].restore.as_ref().unwrap().destination,
        second
    );

    let restored = home.join("restored-copy");
    fs::rename(&first, &restored).unwrap();
    fs::write(&first, b"replacement").unwrap();
    desktop_command::command_output(Command::new("gio").arg("trash").arg(&first)).unwrap();
    let error = desktop_trash::restore(item).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("item or its original location changed")
    );
    assert!(!first.exists());
    assert_eq!(desktop_trash::read().unwrap().entries.len(), 2);

    desktop_trash::empty().unwrap();
    assert!(desktop_trash::read().unwrap().entries.is_empty());
    assert_eq!(fs::read(restored).unwrap(), b"first item");
    assert!(!second.exists());

    let uid = fs::metadata(home).unwrap();
    use std::os::unix::fs::MetadataExt;
    let volume = Path::new("/assetcraft-volume");
    let root = volume.join(format!(".Trash-{}", uid.uid()));
    fs::create_dir_all(root.join("files")).unwrap();
    fs::create_dir(root.join("info")).unwrap();
    fs::write(root.join("files/stored"), b"volume fixture").unwrap();
    fs::write(
        root.join("info/stored.trashinfo"),
        b"[Trash Info]\nPath=folder/restored%20item\nDeletionDate=2026-01-01T00:00:00\n",
    )
    .unwrap();
    let listing = desktop_trash::read().unwrap();
    let item = listing.entries[0].restore.as_ref().unwrap();
    let destination = volume.join("folder/restored item");
    assert_eq!(item.destination, destination);
    desktop_trash::restore(item).unwrap();
    assert_eq!(fs::read(destination).unwrap(), b"volume fixture");
    assert!(!root.join("info/stored.trashinfo").exists());
    assert!(desktop_trash::read().unwrap().entries.is_empty());

    // A resumed claim may hold a replacement, or only metadata whose payload disappeared.
    let conflict = root.join(".assetcraft-empty-claims/claim-0-0-test");
    fs::create_dir_all(conflict.join("metadata")).unwrap();
    let sidecar = conflict.join("metadata/stored.trashinfo");
    fs::write(&sidecar, b"saved metadata").unwrap();
    fs::write(conflict.join("entry"), b"replacement").unwrap();
    assert!(desktop_trash::empty().is_err());
    assert!(desktop_trash::read().unwrap().pending_cleanup);
    assert!(
        desktop_trash::read()
            .unwrap()
            .warnings
            .iter()
            .any(|message| message.contains(conflict.to_str().unwrap()))
    );
    assert_eq!(fs::read(conflict.join("entry")).unwrap(), b"replacement");
    assert_eq!(fs::read(&sidecar).unwrap(), b"saved metadata");
    fs::remove_file(conflict.join("entry")).unwrap();
    assert!(desktop_trash::empty().is_err());
    assert_eq!(fs::read(&sidecar).unwrap(), b"saved metadata");
    assert!(!root.join("info/stored.trashinfo").exists());
    fs::remove_dir_all(&conflict).unwrap();

    fs::remove_dir(root.join("info")).unwrap();
    let orphan = root.join("files/.assetcraft-empty-project");
    fs::write(&orphan, b"orphan").unwrap();
    assert!(
        desktop_trash::read()
            .unwrap()
            .entries
            .iter()
            .any(|entry| entry.name == ".assetcraft-empty-project" && entry.restore.is_none())
    );
    desktop_trash::empty().unwrap();
    assert!(!orphan.exists());

    let verify_path = home.join("verified-file");
    fs::write(&verify_path, b"verified").unwrap();
    let verified = fs::File::open(&verify_path).unwrap();
    fs::rename(&verify_path, home.join("previous-file")).unwrap();
    fs::write(&verify_path, b"replacement").unwrap();
    assert!(desktop_trash::trash_verified(&verify_path, &verified).is_err());
    assert_eq!(fs::read(&verify_path).unwrap(), b"replacement");
    let replacement = fs::File::open(&verify_path).unwrap();
    desktop_trash::trash_verified(&verify_path, &replacement).unwrap();
    desktop_trash::empty().unwrap();
    let target = home.join("link-target");
    let link = home.join("restore-link");
    fs::write(&target, b"target").unwrap();
    std::os::unix::fs::symlink(&target, &link).unwrap();
    desktop_command::command_output(Command::new("gio").arg("trash").arg(&link)).unwrap();
    let listing = desktop_trash::read().unwrap();
    let item = listing.entries[0].restore.as_ref().unwrap();
    assert_eq!(item.destination, link);
    fs::remove_file(&target).unwrap();
    desktop_trash::restore(item).unwrap();
    assert_eq!(fs::read_link(link).unwrap(), target);
    assert!(desktop_trash::read().unwrap().entries.is_empty());
    let native_dir = home.join("native");
    let native_path = native_dir.join(OsString::from_vec(b"native-\xff".to_vec()));
    fs::create_dir(&native_dir).unwrap();
    fs::write(&native_path, b"native bytes").unwrap();
    desktop_trash::trash(&native_path).unwrap();
    assert!(!native_path.exists());
    let listing = desktop_trash::read().unwrap();
    let item = listing.entries[0].restore.as_ref().unwrap();
    assert_eq!(item.destination, native_path);
    desktop_trash::restore(item).unwrap();
    assert_eq!(fs::read(&native_path).unwrap(), b"native bytes");
    desktop_trash::trash(&native_dir).unwrap();
    desktop_trash::empty().unwrap();
    assert!(!native_dir.exists());
    assert!(desktop_trash::read().unwrap().entries.is_empty());

    let volume_file = volume.join("folder/native");
    fs::write(&volume_file, b"volume bytes").unwrap();
    desktop_trash::trash(&volume_file).unwrap();
    let listing = desktop_trash::read().unwrap();
    let item = listing.entries[0].restore.as_ref().unwrap();
    assert_eq!(item.destination, volume_file);
    desktop_trash::restore(item).unwrap();
    assert_eq!(fs::read(volume_file).unwrap(), b"volume bytes");
}

#[cfg(windows)]
#[test]
#[ignore = "requires an interactive Windows Recycle Bin and a writable local volume"]
fn windows_recycle_bin_restores_folders_and_duplicate_names_without_overwriting() {
    // Every selected item originates in this unique fixture. Never empty the real Recycle Bin.
    let folder = tempfile::tempdir().unwrap();
    let first = folder.path().join("first");
    let second = folder.path().join("second");
    fs::create_dir(&first).unwrap();
    fs::create_dir(&second).unwrap();
    let first_item = first.join("same-name");
    let second_item = second.join("same-name");
    fs::create_dir(&first_item).unwrap();
    fs::write(first_item.join("nested"), b"folder data").unwrap();
    fs::write(&second_item, b"file data").unwrap();
    let copy = second.join("copy");
    desktop_trash_windows::copy(&second_item, &copy, &|_| Ok(())).unwrap();
    let moved = first.join("moved");
    desktop_trash_windows::move_item(&copy, &moved, &|_| Ok(())).unwrap();
    assert_eq!(fs::read(moved).unwrap(), b"file data");
    for path in [&first_item, &second_item] {
        desktop_trash_windows::trash(path).unwrap();
    }
    let listing = desktop_trash::read().unwrap();
    let items = listing
        .entries
        .iter()
        .filter_map(|entry| entry.restore.as_ref())
        .filter(|item| item.destination == first_item || item.destination == second_item)
        .collect::<Vec<_>>();
    assert_eq!(items.len(), 2);
    for item in items {
        fs::write(&item.destination, b"keep").unwrap();
        assert_eq!(
            desktop_trash::restore(item).unwrap_err().kind(),
            std::io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&item.destination).unwrap(), b"keep");
        fs::remove_file(&item.destination).unwrap();
        desktop_trash::restore(item).unwrap();
    }
    assert_eq!(fs::read(first_item.join("nested")).unwrap(), b"folder data");
    assert_eq!(fs::read(second_item).unwrap(), b"file data");
}
