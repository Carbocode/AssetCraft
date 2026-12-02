use std::io;

#[cfg(target_os = "linux")]
#[path = "desktop_trash_linux.rs"]
mod linux;
#[cfg(target_os = "windows")]
pub(super) use super::desktop_trash_windows::RestoreItem;

#[cfg(target_os = "windows")]
pub(super) fn restore(item: &RestoreItem) -> io::Result<Option<io::Error>> {
    super::desktop_trash_windows::restore(item)
}
#[cfg(target_os = "linux")]
pub(super) use linux::{RestoreItem, restore, trash, trash_verified};

#[derive(Default)]
pub(super) struct TrashListing {
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    pub(super) pending_cleanup: bool,
    pub(super) entries: Vec<TrashEntry>,
    pub(super) warnings: Vec<String>,
}

pub(super) struct TrashEntry {
    pub(super) name: String,
    pub(super) directory: bool,
    pub(super) file: Option<(std::path::PathBuf, craft::browse::thumbs::FileStat)>,
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    pub(super) restore: Option<RestoreItem>,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn local_trash_file(
    path: std::path::PathBuf,
) -> Option<(std::path::PathBuf, craft::browse::thumbs::FileStat)> {
    let metadata = path.symlink_metadata().ok()?;
    metadata.is_file().then(|| {
        (
            path,
            craft::browse::thumbs::FileStat {
                len: metadata.len(),
                modified: metadata.modified().ok(),
            },
        )
    })
}

pub(super) fn read() -> io::Result<TrashListing> {
    let mut listing = read_platform()?;
    listing.entries.sort_by(|first, second| {
        second
            .directory
            .cmp(&first.directory)
            .then_with(|| first.name.cmp(&second.name))
    });
    Ok(listing)
}

#[cfg(target_os = "linux")]
fn read_platform() -> io::Result<TrashListing> {
    linux::read()
}

#[cfg(target_os = "macos")]
fn mac_trash_folders() -> io::Result<(Vec<std::path::PathBuf>, u32, Vec<String>)> {
    use std::os::unix::fs::MetadataExt;
    use std::{fs, path::Path};

    let home = std::env::home_dir()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Home folder unavailable"))?;
    let uid = rustix::process::geteuid().as_raw();
    let mut warnings = Vec::new();
    let mut folders = vec![home.canonicalize()?.join(".Trash")];
    let volumes = Path::new("/Volumes");
    if let Err(error) = (|| -> io::Result<()> {
        let device = fs::metadata(volumes)?.dev();
        for volume in fs::read_dir(volumes)? {
            let volume = match volume {
                Ok(volume) => volume,
                Err(error) => {
                    warnings.push(format!("{}: {error}", volumes.display()));
                    continue;
                }
            };
            match volume.metadata() {
                Ok(metadata) if metadata.is_dir() && metadata.dev() != device => {
                    folders.push(volume.path().join(".Trashes").join(uid.to_string()))
                }
                Ok(_) => {}
                Err(error) => warnings.push(format!("{}: {error}", volume.path().display())),
            }
        }
        Ok(())
    })() {
        warnings.push(format!("{}: {error}", volumes.display()));
    }
    Ok((folders, uid, warnings))
}

#[cfg(target_os = "macos")]
fn read_platform() -> io::Result<TrashListing> {
    let (folders, uid, warnings) = mac_trash_folders()?;
    let mut listing = TrashListing {
        entries: Vec::new(),
        warnings,
    };
    for folder in folders {
        match open_owned_trash(&folder, uid) {
            Ok(directory) => {
                if let Err(error) = list_directory(&directory, &folder, &mut listing) {
                    listing
                        .warnings
                        .push(format!("{}: {error}", folder.display()));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => listing
                .warnings
                .push(format!("{}: {error}", folder.display())),
        }
    }
    Ok(listing)
}

#[cfg(any(target_os = "macos", all(test, target_os = "linux")))]
fn list_directory(
    directory: &rustix::fd::OwnedFd,
    folder: &std::path::Path,
    listing: &mut TrashListing,
) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;

    let readable = rustix::fs::openat(
        directory,
        ".",
        rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )?;
    for entry in rustix::fs::Dir::new(readable)? {
        let entry = entry?;
        let name = entry.file_name();
        if !matches!(name.to_bytes(), b"." | b"..") {
            listing.entries.push(TrashEntry {
                name: name.to_string_lossy().into_owned(),
                directory: entry.file_type() == rustix::fs::FileType::Directory,
                file: local_trash_file(folder.join(std::ffi::OsStr::from_bytes(name.to_bytes()))),
                #[cfg(target_os = "linux")]
                restore: None,
            });
        }
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn read_platform() -> io::Result<TrashListing> {
    super::desktop_trash_windows::read()
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
fn read_platform() -> io::Result<TrashListing> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "System Trash is unavailable on this platform",
    ))
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use super::{list_directory, open_owned_trash};
    use std::{
        fs,
        os::unix::fs::{MetadataExt, symlink},
    };

    #[test]
    fn listing_validates_the_trash_root_and_preserves_symlink_targets() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let trash = root.join("Trash");
        let other = root.join("other");
        fs::create_dir_all(trash.join("nested")).unwrap();
        fs::create_dir(&other).unwrap();
        fs::write(trash.join("nested/item"), b"trashed").unwrap();
        fs::write(trash.join("regular.png"), b"preview").unwrap();
        fs::write(other.join("item"), b"keep").unwrap();
        symlink(&other, trash.join("external")).unwrap();
        symlink(&trash, root.join("redirect")).unwrap();
        let uid = fs::metadata(&trash).unwrap().uid();
        assert!(open_owned_trash(&root.join("redirect"), uid).is_err());
        symlink(&root, root.join("redirect-parent")).unwrap();
        assert!(open_owned_trash(&root.join("redirect-parent/Trash"), uid).is_err());
        assert_eq!(
            open_owned_trash(&trash, uid ^ 1).unwrap_err().kind(),
            std::io::ErrorKind::PermissionDenied
        );
        let directory = open_owned_trash(&trash, uid).unwrap();
        let mut listing = super::TrashListing::default();
        list_directory(&directory, &trash, &mut listing).unwrap();
        assert_eq!(listing.entries.len(), 3);
        assert!(
            listing
                .entries
                .iter()
                .any(|entry| entry.name == "external" && entry.file.is_none())
        );
        assert!(listing.entries.iter().any(|entry| {
            entry
                .file
                .as_ref()
                .is_some_and(|(path, stat)| path == &trash.join("regular.png") && stat.len == 7)
        }));
        assert_eq!(fs::read(trash.join("nested/item")).unwrap(), b"trashed");
        assert_eq!(fs::read(other.join("item")).unwrap(), b"keep");
    }
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
pub(super) fn empty() -> io::Result<()> {
    empty_platform()
}

#[cfg(target_os = "linux")]
fn empty_platform() -> io::Result<()> {
    linux::empty()
}

#[cfg(target_os = "windows")]
fn empty_platform() -> io::Result<()> {
    super::desktop_trash_windows::empty()
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn open_owned_trash(path: &std::path::Path, uid: u32) -> io::Result<rustix::fd::OwnedFd> {
    let directory = open_trash_directory(path)?;
    if rustix::fs::fstat(&directory)?.st_uid != uid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Trash folder belongs to a different user",
        ));
    }
    Ok(directory)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn open_trash_directory(path: &std::path::Path) -> io::Result<rustix::fd::OwnedFd> {
    use rustix::fs::{Mode, OFlags, open, openat};
    use std::path::Component;

    #[cfg(target_os = "linux")]
    let access = OFlags::PATH;
    #[cfg(target_os = "macos")]
    let access = OFlags::RDONLY;
    let flags = access | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut components = path.components();
    if components.next() != Some(Component::RootDir) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Expected an absolute Trash path",
        ));
    }
    let mut directory = open("/", flags, Mode::empty())?;
    for component in components {
        let Component::Normal(name) = component else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Invalid Trash path",
            ));
        };
        directory = openat(&directory, name, flags, Mode::empty())?;
    }
    Ok(directory)
}
