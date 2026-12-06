use objc2_foundation::{NSError, NSFileManager, NSFileWriteFileExistsError, NSString, NSURL};
use std::io;
use std::path::Path;

fn url(path: &Path, is_directory: bool) -> io::Result<impl std::ops::Deref<Target = NSURL>> {
    let path = path.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Foundation requires a Unicode path",
        )
    })?;
    Ok(NSURL::fileURLWithPath_isDirectory(
        &NSString::from_str(path),
        is_directory,
    ))
}

fn foundation_error(error: &NSError) -> io::Error {
    let kind = if error.code() == NSFileWriteFileExistsError {
        io::ErrorKind::AlreadyExists
    } else {
        io::ErrorKind::Other
    };
    io::Error::new(kind, error.localizedDescription().to_string())
}

pub(super) fn trash(path: &Path) -> io::Result<()> {
    let is_dir = path.symlink_metadata().is_ok_and(|meta| meta.is_dir());
    NSFileManager::defaultManager()
        .trashItemAtURL_resultingItemURL_error(&*url(path, is_dir)?, None)
        .map_err(|error| foundation_error(&error))
}

pub(super) fn copy(
    source: &Path,
    destination: &Path,
    progress: &dyn Fn(u64) -> io::Result<()>,
) -> io::Result<()> {
    copy_with_record(source, destination, None, progress).map(|_| ())
}

fn copy_with_record(
    source: &Path,
    destination: &Path,
    mut recovery_record: Option<(
        &mut std::fs::File,
        &mut crate::desktop_move_recovery::MoveRecord,
    )>,
    progress: &dyn Fn(u64) -> io::Result<()>,
) -> io::Result<Option<String>> {
    use craft::atomic::{AtomicFs, RealFs};
    use std::io::Write;
    use std::os::unix::fs::MetadataExt;

    progress(0)?;
    match destination.symlink_metadata() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
        Ok(_) => return Err(io::ErrorKind::AlreadyExists.into()),
    }
    let parent = destination.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let source_meta = source.symlink_metadata()?;
    let source_directory = source_meta.is_dir();
    if source_directory && parent.canonicalize()?.starts_with(source.canonicalize()?) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "A folder cannot be placed inside itself",
        ));
    }
    let stage = tempfile::Builder::new()
        .prefix(".assetcraft-copy-")
        .tempdir_in(parent)?;
    let entry = stage.path().join("entry");
    let moving = recovery_record.is_some();
    let result = (|| -> io::Result<()> {
        NSFileManager::defaultManager()
            .copyItemAtURL_toURL_error(
                &*url(source, source_directory)?,
                &*url(&entry, source_directory)?,
            )
            .map_err(|error| foundation_error(&error))?;
        if source_meta.is_file() {
            let after = source.symlink_metadata()?;
            if !after.is_file()
                || after.len() != source_meta.len()
                || after.modified().ok() != source_meta.modified().ok()
            {
                return Err(io::Error::other(
                    "The source file changed while it was being copied",
                ));
            }
        }
        if moving {
            sync_entry(&entry)?;
        }
        progress(0)?;
        if let Some((record, tracking)) = recovery_record.as_mut() {
            let staged_info = entry.symlink_metadata()?;
            writeln!(
                record,
                "Destination device: {}\nDestination inode: {}",
                staged_info.dev(),
                staged_info.ino()
            )?;
            RealFs.sync(record)?;
            tracking.candidate(staged_info.dev(), staged_info.ino())?;
        }
        super::desktop_files::rename_entry(&entry, destination)?;
        Ok(())
    })();
    if let Err(error) = result {
        let recovery_name = stage
            .path()
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        if let Err(cleanup) = stage.close() {
            return Err(io::Error::other(format!(
                "{error}. Could not remove the partial copy in the destination folder ({recovery_name}): {cleanup}"
            )));
        }
        return Err(error);
    }
    if moving && let Err(error) = RealFs.sync_dir(parent) {
        return Ok(Some(format!("Destination directory sync failed: {error}")));
    }
    Ok(None)
}

fn sync_entry(path: &Path) -> io::Result<()> {
    use craft::atomic::{AtomicFs, RealFs};
    let meta = path.symlink_metadata()?;
    if meta.file_type().is_symlink() {
        return Ok(());
    }
    if meta.is_file() {
        let file = std::fs::File::open(path)?;
        return RealFs.sync(&file);
    }
    if meta.is_dir() {
        let mut stack = vec![path.to_path_buf()];
        let mut dirs = Vec::new();
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir)? {
                let entry = entry?;
                let child = entry.path();
                let child_meta = child.symlink_metadata()?;
                if child_meta.file_type().is_symlink() {
                    continue;
                }
                if child_meta.is_dir() {
                    stack.push(child);
                } else if child_meta.is_file() {
                    let file = std::fs::File::open(&child)?;
                    RealFs.sync(&file)?;
                }
            }
            dirs.push(dir);
        }
        for dir in dirs.into_iter().rev() {
            RealFs.sync_dir(&dir)?;
        }
    }
    Ok(())
}

pub(super) fn move_item(
    source: &Path,
    destination: &Path,
    progress: &dyn Fn(u64) -> io::Result<()>,
) -> io::Result<Option<(String, crate::desktop_move_recovery::MoveRecord)>> {
    use craft::atomic::{AtomicFs, RealFs};
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    progress(0)?;
    match super::desktop_files::rename_entry(source, destination) {
        Ok(()) => return Ok(None),
        Err(error) if error.raw_os_error() == Some(rustix::io::Errno::XDEV.raw_os_error()) => {}
        Err(error) => return Err(error),
    }
    let parent = source.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let source_name = source.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    let holding_dir = tempfile::Builder::new()
        .prefix("AssetCraft recovery-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in(parent)?;
    let original = holding_dir.path().join(source_name);
    let sidecar_name = if source_name
        .to_str()
        .is_some_and(|name| name.eq_ignore_ascii_case("Recovery.txt"))
    {
        "AssetCraft recovery.txt"
    } else {
        "Recovery.txt"
    };
    let record_path = holding_dir.path().join(sidecar_name);
    let mut record = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&record_path)?;
    writeln!(
        record,
        "Source: {}\nDestination: {}\nRetained: {}",
        source.display(),
        destination.display(),
        original.display()
    )?;
    RealFs.sync(&record)?;
    let registry = crate::desktop_move_recovery::registry()?;
    let mut tracking = crate::desktop_move_recovery::MoveRecord::create(
        &registry,
        source,
        &original,
        destination,
    )?;
    let holding = holding_dir.keep();
    if let Err(error) = super::desktop_files::rename_entry(source, &original) {
        let _ = std::fs::remove_file(&record_path);
        let _ = std::fs::remove_dir(&holding);
        tracking.discard();
        return Err(error);
    }
    let sync_warning = match RealFs
        .sync_dir(&holding)
        .and_then(|()| RealFs.sync_dir(parent))
        .and_then(|()| {
            copy_with_record(
                &original,
                destination,
                Some((&mut record, &mut tracking)),
                progress,
            )
        }) {
        Ok(warning) => warning,
        Err(error) => {
            if let Err(rollback) = super::desktop_files::rename_entry(&original, source) {
                return Err(io::Error::other(format!(
                    "{error}. Could not return the original: {rollback}. Original kept at {}",
                    original.display()
                )));
            }
            if let Err(sync_error) = RealFs.sync_dir(parent) {
                return Err(io::Error::other(format!(
                    "{error}. Restored original at {}, but could not sync parent directory: {sync_error}",
                    source.display()
                )));
            }
            let _ = std::fs::remove_file(&record_path);
            let _ = std::fs::remove_dir(&holding);
            tracking.discard();
            return Err(error);
        }
    };
    let mut message = format!(
        "Published {}. Original retained at {} to preserve writes through open handles.",
        destination.display(),
        original.display()
    );
    if let Some(warning) = sync_warning {
        message.push(' ');
        message.push_str(&warning);
    }
    Ok(Some((message, tracking)))
}
