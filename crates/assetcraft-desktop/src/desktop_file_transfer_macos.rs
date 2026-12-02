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
    progress(0)?;
    match destination.symlink_metadata() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
        Ok(_) => return Err(io::ErrorKind::AlreadyExists.into()),
    }
    let parent = destination.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let source_directory = source.symlink_metadata()?.is_dir();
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
    NSFileManager::defaultManager()
        .copyItemAtURL_toURL_error(
            &*url(source, source_directory)?,
            &*url(&entry, source_directory)?,
        )
        .map_err(|error| foundation_error(&error))?;
    progress(0)?;
    super::desktop_files::rename_entry(&entry, destination)
}

pub(super) fn move_item(
    source: &Path,
    destination: &Path,
    progress: &dyn Fn(u64) -> io::Result<()>,
) -> io::Result<()> {
    progress(0)?;
    match super::desktop_files::rename_entry(source, destination) {
        Ok(()) => return Ok(()),
        Err(error) if error.raw_os_error() == Some(rustix::io::Errno::XDEV.raw_os_error()) => {}
        Err(error) => return Err(error),
    }
    let parent = source.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let holding = tempfile::Builder::new()
        .prefix(".assetcraft-move-")
        .tempdir_in(parent)?
        .keep();
    let original = holding.join(source.file_name().ok_or(io::ErrorKind::InvalidInput)?);
    if let Err(error) = super::desktop_files::rename_entry(source, &original) {
        let _ = std::fs::remove_dir(&holding);
        return Err(error);
    }
    if let Err(error) = copy(&original, destination, progress) {
        if let Err(rollback) = super::desktop_files::rename_entry(&original, source) {
            return Err(io::Error::other(format!(
                "{error}. Could not return the original: {rollback}. Original kept at {}",
                original.display()
            )));
        }
        let _ = std::fs::remove_dir(&holding);
        return Err(error);
    }
    NSFileManager::defaultManager()
        .removeItemAtURL_error(&*url(&holding, true)?)
        .map_err(|error| {
            io::Error::other(format!(
                "Item moved, but the original could not be removed from {}: {}",
                holding.display(),
                error.localizedDescription()
            ))
        })
}
