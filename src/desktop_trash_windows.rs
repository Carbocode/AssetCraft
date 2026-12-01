//! Recycle Bin access through the Windows Shell namespace.
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf};

use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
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

struct Apartment;

impl Apartment {
    fn open() -> io::Result<Self> {
        // SAFETY: Initialization and the matching uninitialization run on this job's thread.
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok() }.map_err(io::Error::other)?;
        Ok(Self)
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
        listing.entries.push(super::desktop_trash::TrashEntry {
            name: name.to_string_lossy().into_owned(),
            restore: restore_info(item).ok(),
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
        let name = current
            .destination
            .file_name()
            .ok_or_else(|| io::Error::other("The original name is unavailable"))?;
        let parent: Vec<u16> = parent.as_os_str().encode_wide().chain([0]).collect();
        let name: Vec<u16> = name.encode_wide().chain([0]).collect();
        // SAFETY: All interfaces are live on this COM thread, and both UTF-16 buffers are terminated
        // and remain valid for the Shell calls. The transfer flag rejects a destination collision.
        unsafe {
            let folder: IShellItem = SHCreateItemFromParsingName(PCWSTR(parent.as_ptr()), None)
                .map_err(io::Error::other)?;
            let transfer: ITransferSource = bin
                .BindToHandler(None, &BHID_Transfer)
                .map_err(io::Error::other)?;
            transfer
                .MoveItem(
                    item,
                    &folder,
                    PCWSTR(name.as_ptr()),
                    TSF_FAIL_EXIST.0 as u32,
                )
                .map_err(|error| {
                    if error.code() == windows::Win32::Foundation::E_NOINTERFACE {
                        io::Error::new(io::ErrorKind::Unsupported,
                            "Windows Shell could not move this item directly. The item was not restored. Use File Explorer to restore it.")
                    } else {
                        io::Error::other(error)
                    }
                })?;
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
