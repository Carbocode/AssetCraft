use std::io;

#[cfg(target_os = "linux")]
#[path = "desktop_trash_linux.rs"]
mod linux;
#[cfg(target_os = "windows")]
pub(super) use super::desktop_trash_windows::{RestoreItem, restore};
#[cfg(target_os = "linux")]
pub(super) use linux::{RestoreItem, restore};

#[derive(Default)]
pub(super) struct TrashListing {
    pub(super) entries: Vec<TrashEntry>,
    pub(super) warnings: Vec<String>,
}

pub(super) struct TrashEntry {
    pub(super) name: String,
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    pub(super) restore: Option<RestoreItem>,
}

pub(super) fn read() -> io::Result<TrashListing> {
    let mut listing = read_platform()?;
    listing
        .entries
        .sort_by(|first, second| first.name.cmp(&second.name));
    Ok(listing)
}

#[cfg(target_os = "macos")]
fn output(command: &mut std::process::Command) -> io::Result<String> {
    String::from_utf8(super::desktop_command::command_output(command)?)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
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
    let uid = output(std::process::Command::new("/usr/bin/id").arg("-u"))?;
    let uid = uid.trim().parse::<u32>().map_err(io::Error::other)?;
    let mut warnings = Vec::new();
    let mut folders = vec![home.canonicalize()?.join(".Trash")];
    let volumes = Path::new("/Volumes");
    if let Err(error) = (|| -> io::Result<()> {
        let device = fs::metadata(volumes)?.dev();
        for volume in fs::read_dir(volumes)? {
            let volume = volume?;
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
                if let Err(error) = list_directory(&directory, &mut listing) {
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
fn list_directory(directory: &rustix::fd::OwnedFd, listing: &mut TrashListing) -> io::Result<()> {
    for entry in rustix::fs::Dir::read_from(directory)? {
        let entry = entry?;
        let name = entry.file_name();
        if !matches!(name.to_bytes(), b"." | b"..") {
            listing.entries.push(TrashEntry {
                name: name.to_string_lossy().into_owned(),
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
    use super::{empty_directory, list_directory, open_owned_trash};
    use std::{
        fs,
        os::unix::fs::{MetadataExt, symlink},
    };

    #[test]
    fn emptying_removes_nested_items_and_preserves_symlink_targets() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let trash = root.join("Trash");
        let other = root.join("other");
        fs::create_dir_all(trash.join("nested")).unwrap();
        fs::create_dir(&other).unwrap();
        fs::write(trash.join("nested/item"), b"trashed").unwrap();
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
        list_directory(&directory, &mut listing).unwrap();
        assert_eq!(listing.entries.len(), 2);
        assert!(empty_directory(&directory, 0).is_empty());
        assert!(empty_directory(&directory, 0).is_empty());
        assert!(fs::read_dir(trash).unwrap().next().is_none());
        assert_eq!(fs::read(other.join("item")).unwrap(), b"keep");
    }
}

pub(super) fn empty() -> io::Result<()> {
    empty_platform()
}

#[cfg(target_os = "linux")]
fn empty_platform() -> io::Result<()> {
    super::desktop_command::command_output(
        std::process::Command::new("gio").args(["trash", "--empty"]),
    )
    .map(|_| ())
}

#[cfg(target_os = "windows")]
fn empty_platform() -> io::Result<()> {
    super::desktop_command::command_output(std::process::Command::new("powershell.exe").args([
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        "Clear-RecycleBin -Force -ErrorAction Stop",
    ]))
    .map(|_| ())
}

#[cfg(target_os = "macos")]
fn empty_platform() -> io::Result<()> {
    let (folders, uid, mut errors) = mac_trash_folders()?;
    for folder in folders {
        match open_owned_trash(&folder, uid) {
            Ok(trash) => errors.extend(
                empty_directory(&trash, 0)
                    .into_iter()
                    .map(|error| format!("{}: {error}", folder.display())),
            ),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => errors.push(format!("{}: {error}", folder.display())),
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(io::Error::other(errors.join("\n")))
    }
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

    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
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

#[cfg(any(target_os = "macos", all(test, target_os = "linux")))]
fn empty_directory(directory: &rustix::fd::OwnedFd, depth: usize) -> Vec<String> {
    use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, fstat, openat, statat, unlinkat};
    let scan =
        || Ok::<_, rustix::io::Errno>((Dir::read_from(directory)?, fstat(directory)?.st_dev));
    let (entries, device) = match scan() {
        Ok(scan) => scan,
        Err(error) => return vec![error.to_string()],
    };
    let mut errors = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                errors.push(error.to_string());
                break;
            }
        };
        let name = entry.file_name();
        if matches!(name.to_bytes(), b"." | b"..") {
            continue;
        }
        let remove = || -> io::Result<()> {
            let item = statat(directory, name, AtFlags::SYMLINK_NOFOLLOW)?;
            if FileType::from_raw_mode(item.st_mode) != FileType::Directory {
                unlinkat(directory, name, AtFlags::empty())?;
                return Ok(());
            }
            if depth >= 128 {
                return Err(io::Error::other("Trash folder nesting limit exceeded"));
            }
            let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            let child = openat(directory, name, flags, Mode::empty())?;
            let opened = fstat(&child)?;
            if opened.st_dev != device {
                return Err(io::Error::other("Trash item is on a different filesystem"));
            }
            if opened.st_ino != item.st_ino {
                return Err(io::Error::other("Trash item changed during removal"));
            }
            let failures = empty_directory(&child, depth + 1);
            if !failures.is_empty() {
                return Err(io::Error::other(failures.join("\n")));
            }
            unlinkat(directory, name, AtFlags::REMOVEDIR)?;
            Ok(())
        };
        if let Err(error) = remove()
            && error.kind() != io::ErrorKind::NotFound
        {
            errors.push(format!("{}: {error}", name.to_string_lossy()));
        }
    }
    errors
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
fn empty_platform() -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Emptying system Trash is unavailable on this platform",
    ))
}
