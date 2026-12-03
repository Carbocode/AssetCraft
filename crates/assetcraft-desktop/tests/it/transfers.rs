use super::desktop_directory_watch;
#[cfg(target_os = "linux")]
use super::desktop_file_transfer_linux;
use std::fs;
#[cfg(target_os = "linux")]
use std::path::Path;
use std::time::Duration;
#[cfg(target_os = "linux")]
use std::{ffi::OsString, os::unix::ffi::OsStringExt};

#[cfg(target_os = "linux")]
#[test]
fn desktop_copy_and_move_preserve_files_links_metadata_and_existing_destinations() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
    use std::time::UNIX_EPOCH;

    let fixture = tempfile::tempdir().unwrap();
    let source = fixture.path().join("original");
    let destination = fixture.path().join("copy");
    let raw_name = OsString::from_vec(b"raw-\xFF".to_vec());
    fs::create_dir_all(source.join("nested")).unwrap();
    let file = source.join("nested").join(&raw_name);
    fs::write(&file, b"content").unwrap();
    fs::hard_link(&file, source.join("hard")).unwrap();
    symlink("missing", source.join("dangling")).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
    let timestamp = UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    fs::File::open(&file)
        .unwrap()
        .set_modified(timestamp)
        .unwrap();
    let has_xattrs = match rustix::fs::lsetxattr(
        &file,
        "user.assetcraft",
        b"fixture",
        rustix::fs::XattrFlags::empty(),
    ) {
        Ok(()) => true,
        Err(rustix::io::Errno::NOTSUP) => false,
        Err(error) => panic!("xattr setup: {error}"),
    };

    desktop_file_transfer_linux::copy(&source, &destination, &|_| Ok(())).unwrap();
    let copied = destination.join("nested").join(raw_name);
    assert_eq!(fs::read(&copied).unwrap(), b"content");
    assert_eq!(
        fs::metadata(&copied).unwrap().ino(),
        fs::metadata(destination.join("hard")).unwrap().ino()
    );
    assert_eq!(
        fs::metadata(&copied).unwrap().permissions().mode() & 0o777,
        0o640
    );
    assert_eq!(
        fs::metadata(&copied).unwrap().modified().unwrap(),
        timestamp
    );
    if has_xattrs {
        let mut attribute = [0; 7];
        rustix::fs::lgetxattr(&copied, "user.assetcraft", &mut attribute[..]).unwrap();
        assert_eq!(&attribute, b"fixture");
    }
    assert_eq!(
        fs::read_link(destination.join("dangling")).unwrap(),
        Path::new("missing")
    );

    let conflict = fixture.path().join("conflict");
    symlink("absent", &conflict).unwrap();
    for error in [
        desktop_file_transfer_linux::copy(&source, &conflict, &|_| Ok(())).unwrap_err(),
        desktop_file_transfer_linux::move_item(&source, &conflict, &|_| Ok(())).unwrap_err(),
    ] {
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert!(source.is_dir());
        assert_eq!(fs::read_link(&conflict).unwrap(), Path::new("absent"));
    }

    let alias = fixture.path().join("alias");
    symlink(source.join("nested"), &alias).unwrap();
    let invalid = alias.join("inside");
    assert_eq!(
        desktop_file_transfer_linux::copy(&source, &invalid, &|_| Ok(()))
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::InvalidInput
    );
    assert!(!invalid.exists());
    assert_eq!(fs::read_dir(source.join("nested")).unwrap().count(), 1);
    let moved = fixture.path().join("moved");
    desktop_file_transfer_linux::move_item(&destination, &moved, &|_| Ok(())).unwrap();
    assert!(!destination.exists());
    assert!(moved.is_dir());
}

#[cfg(target_os = "linux")]
#[test]
fn desktop_cross_filesystem_move_keeps_the_original_on_failure() {
    use std::os::unix::fs::MetadataExt;

    let fixture = tempfile::tempdir().unwrap();
    let Ok(other_device) = tempfile::tempdir_in("/dev/shm") else {
        eprintln!("Cross-filesystem fixture requires a writable /dev/shm");
        return;
    };
    if fs::metadata(fixture.path()).unwrap().dev()
        == fs::metadata(other_device.path()).unwrap().dev()
    {
        eprintln!("Cross-filesystem fixture requires two distinct filesystems");
        return;
    }
    let registry = tempfile::tempdir().unwrap();
    let move_item = |source: &Path, dest: &Path, progress: &dyn Fn(u64) -> std::io::Result<()>| {
        desktop_file_transfer_linux::move_with_registry(
            source,
            dest,
            progress,
            Some(registry.path()),
        )
    };
    let source = fixture.path().join("source");
    let destination = other_device.path().join("destination");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("file"), b"original").unwrap();

    fs::write(&destination, b"existing").unwrap();
    assert_eq!(
        move_item(&source, &destination, &|_| Ok(()))
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::AlreadyExists
    );
    assert_eq!(fs::read(source.join("file")).unwrap(), b"original");
    assert_eq!(fs::read(&destination).unwrap(), b"existing");
    fs::remove_file(&destination).unwrap();

    let fifo = source.join("fifo");
    rustix::fs::mknodat(
        rustix::fs::CWD,
        &fifo,
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::RUSR,
        0,
    )
    .unwrap();
    assert_eq!(
        move_item(&source, &destination, &|_| Ok(()))
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::Unsupported
    );
    assert!(fifo.symlink_metadata().is_ok());
    assert_eq!(fs::read(source.join("file")).unwrap(), b"original");
    assert!(!destination.exists());
    assert_eq!(fs::read_dir(fixture.path()).unwrap().count(), 1);
    assert_eq!(fs::read_dir(other_device.path()).unwrap().count(), 0);

    fs::remove_file(fifo).unwrap();
    let cancel_after_copying = |bytes| {
        if bytes == 0 {
            Ok(())
        } else {
            Err(std::io::ErrorKind::Interrupted.into())
        }
    };
    assert_eq!(
        move_item(&source, &destination, &cancel_after_copying)
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::Interrupted
    );
    assert_eq!(fs::read(source.join("file")).unwrap(), b"original");
    assert!(!destination.exists());
    assert_eq!(fs::read_dir(fixture.path()).unwrap().count(), 1);
    assert_eq!(fs::read_dir(other_device.path()).unwrap().count(), 0);
    let cancel_after_reusing_original_path = |bytes| {
        if bytes == 0 {
            return Ok(());
        }
        fs::create_dir(&source)?;
        fs::write(source.join("new"), b"replacement")?;
        Err(std::io::ErrorKind::Interrupted.into())
    };
    let error = move_item(&source, &destination, &cancel_after_reusing_original_path).unwrap_err();
    let recovery = fs::read_dir(fixture.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path != &source)
        .unwrap();
    assert!(error.to_string().contains(&recovery.display().to_string()));
    assert_eq!(fs::read(recovery.join("source/file")).unwrap(), b"original");
    assert_eq!(fs::read(source.join("new")).unwrap(), b"replacement");
    assert!(!destination.exists());
    fs::remove_dir_all(&source).unwrap();
    fs::rename(recovery.join("source"), &source).unwrap();
    fs::remove_file(recovery.join("Recovery.txt")).unwrap();
    fs::remove_dir(recovery).unwrap();

    let mut writer = fs::OpenOptions::new()
        .append(true)
        .open(source.join("file"))
        .unwrap();
    let (warning, receipt) = move_item(&source, &destination, &|_| Ok(()))
        .unwrap()
        .unwrap();
    drop(receipt);
    std::io::Write::write_all(&mut writer, b" late edit").unwrap();
    let recovery = fs::read_dir(fixture.path())
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join("source");
    assert!(warning.contains(&recovery.display().to_string()));
    let record = fs::read_to_string(recovery.parent().unwrap().join("Recovery.txt")).unwrap();
    let published = fs::symlink_metadata(&destination).unwrap();
    assert!(record.contains(&format!("Destination inode: {}", published.ino())));
    assert!(record.contains(&format!("Destination device: {}", published.dev())));
    assert_eq!(
        fs::read(recovery.join("file")).unwrap(),
        b"original late edit"
    );
    assert!(!source.exists());
    assert_eq!(fs::read(destination.join("file")).unwrap(), b"original");
    assert_eq!(fs::read_dir(fixture.path()).unwrap().count(), 1);
    assert_eq!(fs::read_dir(other_device.path()).unwrap().count(), 1);
    let notice = desktop_file_transfer_linux::recovery::read(registry.path())
        .unwrap()
        .unwrap();
    assert!(
        notice.message.contains("Published item found"),
        "unexpected recovery notice: {}",
        notice.message
    );
    assert!(notice.message.contains(&recovery.display().to_string()));
    notice.acknowledge().unwrap();
    assert!(
        desktop_file_transfer_linux::recovery::read(registry.path())
            .unwrap()
            .is_none()
    );
}

#[test]
fn desktop_directory_watch_reports_external_changes() {
    let fixture = tempfile::tempdir().unwrap();
    let mut watch = desktop_directory_watch::DirectoryWatch::default();
    let (wake, updates) = std::sync::mpsc::channel();
    watch.set_path(Some(fixture.path()), move || {
        let _ = wake.send(());
    });
    assert!(watch.take_changed());
    watch.mark_changed();
    assert!(watch.take_changed());
    fs::write(fixture.path().join("created elsewhere"), b"new").unwrap();
    updates.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(watch.take_changed());
    assert!(watch.next_wake(false).is_none());
}
