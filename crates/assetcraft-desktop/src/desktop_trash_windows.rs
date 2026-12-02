//! Recycle Bin access through the Windows Shell namespace.
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf};

use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::System::SystemServices::SFGAO_FOLDER;
use windows::Win32::UI::Shell::PropertiesSystem::PSGetPropertyKeyFromName;
use windows::Win32::UI::Shell::{
    BHID_EnumItems, BHID_Transfer, FOLDERID_RecycleBinFolder, IEnumShellItems, IShellItem,
    IShellItem2, ITransferSource, KF_FLAG_DEFAULT, SHCreateItemFromParsingName,
    SHGetKnownFolderItem, SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_NORMALDISPLAY, TSF_FAIL_EXIST,
};
use windows::core::{Interface, PCWSTR, PWSTR, w};

#[derive(Clone, Debug)]
pub(super) struct RestoreItem {
    id: OsString,
    pub(super) destination: PathBuf,
}

struct Apartment(std::marker::PhantomData<*const ()>);

impl Apartment {
    fn open() -> io::Result<Self> {
        // SAFETY: Initialization and the matching uninitialization run on this job's thread.
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok() }.map_err(io::Error::other)?;
        Ok(Self(std::marker::PhantomData))
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: This guard exists only after a successful CoInitializeEx on the same thread.
        unsafe { CoUninitialize() };
    }
}

fn shell_string(value: PWSTR) -> io::Result<OsString> {
    if value.is_null() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Empty Shell property",
        ));
    }
    // SAFETY: The Shell methods returning this string allocate a NUL-terminated buffer with the COM allocator.
    let text = unsafe {
        let text = OsString::from_wide(value.as_wide());
        CoTaskMemFree(Some(value.0.cast()));
        text
    };
    Ok(text)
}

fn visit(
    mut visit_item: impl FnMut(&IShellItem, &IShellItem) -> io::Result<bool>,
) -> io::Result<()> {
    let _apartment = Apartment::open()?;
    // SAFETY: COM is initialized and the known-folder ID and binding ID are valid for these interfaces.
    let (bin, items): (IShellItem, IEnumShellItems) = unsafe {
        let bin: IShellItem =
            SHGetKnownFolderItem(&FOLDERID_RecycleBinFolder, KF_FLAG_DEFAULT, None)
                .map_err(io::Error::other)?;
        let items = bin
            .BindToHandler(None, &BHID_EnumItems)
            .map_err(io::Error::other)?;
        (bin, items)
    };
    loop {
        let mut next = [None];
        // SAFETY: The slice has space for one COM reference and stays valid for this call.
        unsafe { items.Next(&mut next, None) }.map_err(io::Error::other)?;
        let [Some(item)] = next else {
            return Ok(());
        };
        if !visit_item(&bin, &item)? {
            return Ok(());
        }
    }
}

fn restore_info(item: &IShellItem) -> io::Result<RestoreItem> {
    let properties: IShellItem2 = item.cast().map_err(io::Error::other)?;
    let property = |name| {
        let mut key = PROPERTYKEY::default();
        // SAFETY: The names are static NUL-terminated property names, and key is a writable output parameter.
        unsafe { PSGetPropertyKeyFromName(name, &mut key) }.map_err(io::Error::other)?;
        // SAFETY: properties is a live Shell item and key is a valid initialized property key.
        shell_string(unsafe { properties.GetString(&key) }.map_err(io::Error::other)?)
    };
    let folder = PathBuf::from(property(w!("System.Recycle.DeletedFrom"))?);
    let name = property(w!("System.ItemName"))?;
    let destination = original_destination(&folder, &name)?;
    // SAFETY: item is a live Shell item and the returned string uses the COM allocator.
    let id = shell_string(
        unsafe { item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING) }.map_err(io::Error::other)?,
    )?;
    Ok(RestoreItem { id, destination })
}

fn original_destination(folder: &Path, name: &OsStr) -> io::Result<PathBuf> {
    let mut parts = Path::new(name).components();
    if folder.is_absolute()
        && matches!(parts.next(), Some(Component::Normal(part)) if part == name)
        && parts.next().is_none()
    {
        return Ok(folder.join(name));
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        "Invalid original location",
    ))
}

pub(super) fn read() -> io::Result<super::desktop_trash::TrashListing> {
    let mut listing = super::desktop_trash::TrashListing::default();
    visit(|_, item| {
        // SAFETY: item is a live Shell item and the returned string uses the COM allocator.
        let name = shell_string(
            unsafe { item.GetDisplayName(SIGDN_NORMALDISPLAY) }.map_err(io::Error::other)?,
        )?;
        // SAFETY: item is live within the Shell enumeration on this apartment.
        let directory = unsafe { item.GetAttributes(SFGAO_FOLDER) }
            .is_ok_and(|flags| flags.contains(SFGAO_FOLDER));
        let restore = match restore_info(item) {
            Ok(info) => Some(info),
            Err(error) => {
                listing.warnings.push(format!(
                    "Could not read restore metadata for {}: {error}",
                    name.to_string_lossy()
                ));
                None
            }
        };
        listing.entries.push(super::desktop_trash::TrashEntry {
            name: name.to_string_lossy().into_owned(),
            directory,
            file: None,
            restore,
        });
        Ok(true)
    })?;
    Ok(listing)
}

pub(super) fn restore(expected: &RestoreItem) -> io::Result<()> {
    let mut found = false;
    visit(|bin, item| {
        let Ok(current) = restore_info(item) else {
            return Ok(true);
        };
        if current.id != expected.id {
            return Ok(true);
        }
        if current.destination != expected.destination {
            return Err(io::Error::other(
                "The original location changed. Refresh the system Trash and try again.",
            ));
        }
        match std::fs::symlink_metadata(&current.destination) {
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "The original location already contains an item with that name",
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let parent = current
            .destination
            .parent()
            .ok_or_else(|| io::Error::other("The original folder is unavailable"))?;
        std::fs::create_dir_all(parent)?;
        let parent = windows_shell_path(parent)?;
        let name = current
            .destination
            .file_name()
            .ok_or_else(|| io::Error::other("The original name is unavailable"))?;
        let parent: Vec<u16> = parent.as_os_str().encode_wide().chain([0]).collect();
        let name: Vec<u16> = name.encode_wide().chain([0]).collect();
        // SAFETY: All interfaces are live on this COM thread, and both UTF-16 buffers are terminated
        // and remain valid for the Shell calls. The transfer flag rejects a destination collision.
        let result: windows::core::Result<()> = unsafe {
            let folder: IShellItem = SHCreateItemFromParsingName(PCWSTR(parent.as_ptr()), None)?;
            let transfer: ITransferSource = bin.BindToHandler(None, &BHID_Transfer)?;
            transfer
                .MoveItem(
                    item,
                    &folder,
                    PCWSTR(name.as_ptr()),
                    TSF_FAIL_EXIST.0 as u32,
                )
                .map(|_| ())
        };
        match result {
            Ok(_) => {}
            Err(error)
                if error.code() == windows::Win32::Foundation::E_NOINTERFACE
                    || error.code()
                        == windows::Win32::Foundation::ERROR_NOT_SAME_DEVICE.to_hresult() =>
            {
                publish_shell_copy(item, &current.destination, &|_| Ok(()))?;
                let delete = operation(FOF_NO_UI | FOFX_EARLYFAILURE)?;
                // SAFETY: The selected recycle item and the delete operation are live in this apartment.
                unsafe { delete.DeleteItem(item, None::<&IFileOperationProgressSink>) }
                    .map_err(io::Error::other)?;
                perform(&delete).map_err(|error| {
                    io::Error::other(format!(
                        "Restored a copy but could not remove the Recycle Bin entry: {error}"
                    ))
                })?;
            }
            Err(error) => return Err(io::Error::other(error)),
        }
        found = true;
        Ok(false)
    })?;
    if found {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            "The item is no longer in the system Trash",
        ))
    }
}

use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Shell::{
    FILEOPERATION_FLAGS, FOF_NO_UI, FOFX_EARLYFAILURE, FOFX_RECYCLEONDELETE, FileOperation,
    IFileOperation, IFileOperationProgressSink,
};

fn windows_shell_path(path: &Path) -> io::Result<PathBuf> {
    use std::path::{Component, Prefix};

    let mut components = path.components();
    let Some(Component::Prefix(prefix)) = components.next() else {
        return Ok(path.to_path_buf());
    };
    let Prefix::VerbatimDisk(drive) = prefix.kind() else {
        return Ok(path.to_path_buf());
    };
    let mut shell_path = PathBuf::from(format!("{}:\\", char::from(drive)));
    shell_path.extend(components.filter(|part| matches!(part, Component::Normal(_))));
    if path.exists() && shell_path.canonicalize()? != path.canonicalize()? {
        return Err(io::Error::other(
            "Windows Shell cannot safely address this path",
        ));
    }
    Ok(shell_path)
}

fn item(path: &Path) -> io::Result<IShellItem> {
    let path = windows_shell_path(path)?;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: The thread has a live COM apartment and wide is terminated and valid for this call.
    unsafe { SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None) }.map_err(io::Error::other)
}

fn operation(flags: FILEOPERATION_FLAGS) -> io::Result<IFileOperation> {
    // SAFETY: The caller holds a COM apartment and the class ID identifies an IFileOperation server.
    unsafe {
        let operation: IFileOperation =
            CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER)
                .map_err(io::Error::other)?;
        operation
            .SetOperationFlags(flags)
            .map_err(io::Error::other)?;
        Ok(operation)
    }
}

fn perform(operation: &IFileOperation) -> io::Result<()> {
    // SAFETY: The operation and prepared Shell items belong to the caller's live apartment.
    unsafe {
        operation.PerformOperations().map_err(io::Error::other)?;
        if operation
            .GetAnyOperationsAborted()
            .map_err(io::Error::other)?
            .as_bool()
        {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Windows Shell cancelled the operation",
            ));
        }
    }
    Ok(())
}

pub(super) fn trash(path: &Path) -> io::Result<()> {
    let _apartment = Apartment::open()?;
    let item = item(path)?;
    let operation = operation(FOF_NO_UI | FOFX_RECYCLEONDELETE | FOFX_EARLYFAILURE)?;
    // SAFETY: Both interfaces are live in this apartment. No per-item progress sink is provided.
    unsafe { operation.DeleteItem(&item, None::<&IFileOperationProgressSink>) }
        .map_err(io::Error::other)?;
    perform(&operation)?;
    match path.symlink_metadata() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
        Ok(_) => Err(io::Error::other(
            "Windows did not move the item to the Recycle Bin",
        )),
    }
}

pub(super) fn empty() -> io::Result<()> {
    let _apartment = Apartment::open()?;
    let operation = operation(FOF_NO_UI | FOFX_EARLYFAILURE)?;
    let mut queued = false;
    visit(|_, item| {
        // SAFETY: The item and operation belong to this COM thread. DeleteItem retains the item.
        unsafe { operation.DeleteItem(item, None::<&IFileOperationProgressSink>) }
            .map_err(io::Error::other)?;
        queued = true;
        Ok(true)
    })?;
    if queued {
        perform(&operation)?;
    }
    Ok(())
}

fn check_vacant(path: &Path) -> io::Result<()> {
    match path.symlink_metadata() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
        Ok(_) => Err(io::ErrorKind::AlreadyExists.into()),
    }
}

pub(super) fn rename(source: &Path, destination: &Path) -> io::Result<()> {
    atomicwrites::move_atomic(source, destination)
}

pub(super) fn copy(
    source: &Path,
    destination: &Path,
    progress: &dyn Fn(u64) -> io::Result<()>,
) -> io::Result<()> {
    progress(0)?;
    check_vacant(destination)?;
    let parent = destination.parent().ok_or(io::ErrorKind::InvalidInput)?;
    if source.symlink_metadata()?.is_dir()
        && parent.canonicalize()?.starts_with(source.canonicalize()?)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "A folder cannot be placed inside itself",
        ));
    }
    let _apartment = Apartment::open()?;
    publish_shell_copy(&item(source)?, destination, progress)
}

fn publish_shell_copy(
    source_item: &IShellItem,
    destination: &Path,
    progress: &dyn Fn(u64) -> io::Result<()>,
) -> io::Result<()> {
    check_vacant(destination)?;
    let parent = destination.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let stage = tempfile::Builder::new()
        .prefix(".assetcraft-copy-")
        .tempdir_in(parent)?;
    let folder = item(stage.path())?;
    let operation = operation(FOF_NO_UI | FOFX_EARLYFAILURE)?;
    // SAFETY: Both items and the operation are live in this apartment. The name is a static UTF-16 string.
    unsafe {
        operation.CopyItem(
            source_item,
            &folder,
            w!("entry"),
            None::<&IFileOperationProgressSink>,
        )
    }
    .map_err(io::Error::other)?;
    perform(&operation)?;
    progress(0)?;
    rename(&stage.path().join("entry"), destination)
}

pub(super) fn move_item(
    source: &Path,
    destination: &Path,
    progress: &dyn Fn(u64) -> io::Result<()>,
) -> io::Result<()> {
    progress(0)?;
    match rename(source, destination) {
        Ok(()) => return Ok(()),
        Err(error) if error.kind() == io::ErrorKind::CrossesDevices => {}
        Err(error) => return Err(error),
    }
    let holding = tempfile::Builder::new()
        .prefix(".assetcraft-move-")
        .tempdir_in(source.parent().ok_or(io::ErrorKind::InvalidInput)?)?
        .keep();
    let original = holding.join(source.file_name().ok_or(io::ErrorKind::InvalidInput)?);
    if let Err(error) = rename(source, &original) {
        let _ = std::fs::remove_dir(&holding);
        return Err(error);
    }
    if let Err(error) = copy(&original, destination, progress) {
        if let Err(rollback) = rename(&original, source) {
            return Err(io::Error::other(format!(
                "{error}. Could not return the original: {rollback}. Original kept at {}",
                original.display()
            )));
        }
        let _ = std::fs::remove_dir(&holding);
        return Err(error);
    }
    clear_readonly_tree(&holding);
    std::fs::remove_dir_all(&holding).map_err(|error| {
        io::Error::other(format!(
            "Item moved, but the original could not be removed from {}: {error}",
            holding.display()
        ))
    })
}

fn clear_readonly_tree(root: &Path) {
    let mut stack = vec![root.to_path_buf()];
    while let Some(path) = stack.pop() {
        if let Ok(meta) = std::fs::symlink_metadata(&path) {
            if meta.file_type().is_symlink() {
                continue;
            }
            let mut perms = meta.permissions();
            if perms.readonly() {
                #[allow(clippy::permissions_set_readonly_false)]
                perms.set_readonly(false);
                let _ = std::fs::set_permissions(&path, perms);
            }
            if meta.is_dir()
                && let Ok(entries) = std::fs::read_dir(&path)
            {
                for entry in entries.flatten() {
                    stack.push(entry.path());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn original_destination_preserves_the_filename_and_rejects_path_components() {
        let folder = Path::new(r"C:\Projects\Scans");
        assert_eq!(
            original_destination(folder, OsStr::new("référence.v2.png")).unwrap(),
            folder.join("référence.v2.png")
        );
        for name in [
            r"..",
            r"..\report.txt",
            r"nested\report.txt",
            r"report.txt\",
            r"D:report.txt",
            r"\report.txt",
        ] {
            assert!(
                original_destination(folder, OsStr::new(name)).is_err(),
                "{name}"
            );
        }
        assert!(original_destination(Path::new(r"C:relative"), OsStr::new("report.txt")).is_err());
    }
}
