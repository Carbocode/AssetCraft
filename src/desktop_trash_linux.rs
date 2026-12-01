//! FreeDesktop Trash 1.0, sections 5–6.
//! https://specifications.freedesktop.org/trash/latest/
use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::io::{self, Read};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, PathBuf};

use rustix::fd::OwnedFd;
use rustix::fs::{
    AtFlags, Dir, Mode, OFlags, RenameFlags, Stat, fstat, open, openat, renameat_with, statat,
    unlinkat,
};

use super::{TrashEntry, TrashListing, open_owned_trash, open_trash_directory};

#[derive(Clone, Debug)]
struct Root {
    directory: PathBuf,
    base: PathBuf,
    shared: Option<PathBuf>,
    home: bool,
    uid: u32,
}

#[derive(Clone, Debug)]
pub(crate) struct RestoreItem {
    root: Root,
    name: OsString,
    pub(crate) destination: PathBuf,
    file: Identity,
    info: Identity,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Identity {
    device: i128,
    inode: u64,
    changed: i128,
    changed_nsec: i128,
}

impl From<Stat> for Identity {
    fn from(stat: Stat) -> Self {
        Self {
            device: i128::from(stat.st_dev),
            inode: stat.st_ino,
            changed: i128::from(stat.st_ctime),
            changed_nsec: i128::from(stat.st_ctime_nsec),
        }
    }
}

struct TrashDirectories {
    files: OwnedFd,
    info: OwnedFd,
}

const DIRECTORY_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

impl Root {
    fn open(&self) -> io::Result<TrashDirectories> {
        if let Some(shared) = &self.shared {
            let directory = open_trash_directory(shared)?;
            let mode = Mode::from_raw_mode(fstat(&directory)?.st_mode);
            if !mode.contains(Mode::SVTX) {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "Shared Trash folder has no sticky bit",
                ));
            }
        }
        let root = open_owned_trash(&self.directory, self.uid)?;
        Ok(TrashDirectories {
            files: openat(&root, "files", DIRECTORY_FLAGS, Mode::empty())?,
            info: openat(&root, "info", DIRECTORY_FLAGS, Mode::empty())?,
        })
    }

    fn destination(&self, encoded: &[u8]) -> io::Result<PathBuf> {
        let path = PathBuf::from(OsString::from_vec(decode_path(encoded, b'%', 16)?));
        if path.file_name().is_none()
            || path
                .components()
                .any(|part| matches!(part, Component::ParentDir))
        {
            return Err(invalid_metadata());
        }
        if path.is_absolute() {
            if self.home {
                return Ok(path);
            }
            return Err(invalid_metadata());
        }
        Ok(self.base.join(path))
    }
}

pub(super) fn read() -> io::Result<TrashListing> {
    let uid = rustix::process::geteuid().as_raw();
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::home_dir().map(|home| home.join(".local/share")))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Home folder unavailable"))?;
    let data = match data.canonicalize() {
        Ok(path) => path,
        Err(error) if error.kind() == io::ErrorKind::NotFound => data,
        Err(error) => return Err(error),
    };
    let mut listing = TrashListing::default();
    let mut seen = BTreeSet::new();
    let home = Root {
        directory: data.join("Trash"),
        base: data,
        home: true,
        shared: None,
        uid,
    };
    scan_root(home, &mut seen, &mut listing);
    match std::fs::read("/proc/self/mountinfo") {
        Ok(mounts) => {
            let paths: BTreeSet<_> = mounts
                .split(|&byte| byte == b'\n')
                .filter_map(|line| line.split(|&byte| byte == b' ').nth(4))
                .filter_map(|path| decode_path(path, b'\\', 8).ok())
                .map(|path| PathBuf::from(OsString::from_vec(path)))
                .filter(|path| path.is_absolute() && path.is_dir())
                .collect();
            for mount in paths {
                // Inaccessible mount roots cannot contain a reachable user Trash.
                // Still report rejection of a Trash directory on a traversable mount.
                if rustix::fs::accessat(
                    rustix::fs::CWD,
                    &mount,
                    rustix::fs::Access::EXEC_OK,
                    AtFlags::EACCESS,
                )
                .is_err()
                {
                    continue;
                }
                let shared = mount.join(".Trash");
                scan_root(
                    Root {
                        directory: shared.join(uid.to_string()),
                        base: mount.clone(),
                        shared: Some(shared),
                        home: false,
                        uid,
                    },
                    &mut seen,
                    &mut listing,
                );
                scan_root(
                    Root {
                        directory: mount.join(format!(".Trash-{uid}")),
                        base: mount,
                        shared: None,
                        home: false,
                        uid,
                    },
                    &mut seen,
                    &mut listing,
                );
            }
        }
        Err(error) => listing
            .warnings
            .push(format!("Could not enumerate mounted volumes: {error}")),
    }
    Ok(listing)
}

fn scan_root(root: Root, seen: &mut BTreeSet<(i128, u64)>, listing: &mut TrashListing) {
    let mut scan = || -> io::Result<()> {
        let directories = root.open()?;
        let stat = fstat(&directories.files)?;
        if !seen.insert((i128::from(stat.st_dev), stat.st_ino)) {
            return Ok(());
        }
        for entry in Dir::read_from(&directories.files)? {
            let entry = entry?;
            let bytes = entry.file_name().to_bytes();
            if matches!(bytes, b"." | b"..") {
                continue;
            }
            let name = OsStr::from_bytes(bytes);
            match load_item(&root, &directories, name) {
                Ok(item) => listing.entries.push(TrashEntry {
                    name: item
                        .destination
                        .file_name()
                        .unwrap_or(name)
                        .to_string_lossy()
                        .into_owned(),
                    restore: Some(item),
                }),
                Err(error) => {
                    listing.warnings.push(format!(
                        "{}: {error}",
                        root.directory.join("files").join(name).display()
                    ));
                    listing.entries.push(TrashEntry {
                        name: name.to_string_lossy().into_owned(),
                        restore: None,
                    });
                }
            }
        }
        Ok(())
    };
    if let Err(error) = scan()
        && error.kind() != io::ErrorKind::NotFound
    {
        listing
            .warnings
            .push(format!("{}: {error}", root.directory.display()));
    }
}

fn info_name(name: &OsStr) -> OsString {
    let mut info = name.to_os_string();
    info.push(".trashinfo");
    info
}

fn load_item(root: &Root, directories: &TrashDirectories, name: &OsStr) -> io::Result<RestoreItem> {
    let info_fd = openat(
        &directories.info,
        info_name(name),
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let info_stat = fstat(&info_fd)?;
    if rustix::fs::FileType::from_raw_mode(info_stat.st_mode) != rustix::fs::FileType::RegularFile {
        return Err(invalid_metadata());
    }
    let mut content = Vec::new();
    const MAX_INFO: u64 = 64 * 1024;
    std::fs::File::from(info_fd)
        .take(MAX_INFO + 1)
        .read_to_end(&mut content)?;
    if content.len() as u64 > MAX_INFO {
        return Err(invalid_metadata());
    }
    let mut lines = content
        .split(|&byte| byte == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line));
    if lines.next() != Some(b"[Trash Info]") {
        return Err(invalid_metadata());
    }
    let encoded = lines
        .find_map(|line| line.strip_prefix(b"Path="))
        .ok_or_else(invalid_metadata)?;
    Ok(RestoreItem {
        root: root.clone(),
        name: name.to_os_string(),
        destination: root.destination(encoded)?,
        file: statat(&directories.files, name, AtFlags::SYMLINK_NOFOLLOW)?.into(),
        info: info_stat.into(),
    })
}

pub(crate) fn restore(item: &RestoreItem) -> io::Result<()> {
    let directories = item.root.open()?;
    let parent = item.destination.parent().ok_or_else(invalid_metadata)?;
    let name = item.destination.file_name().ok_or_else(invalid_metadata)?;
    // Reject an obsolete selection before creating any missing directories.
    check_current(item, &directories)?;
    std::fs::create_dir_all(parent)?;
    let destination = open(
        parent,
        OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    check_current(item, &directories)?;
    renameat_with(
        &directories.files,
        &item.name,
        &destination,
        name,
        RenameFlags::NOREPLACE,
    )
    .map_err(|error| {
        if error == rustix::io::Errno::XDEV {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "The original location is on a different filesystem. The item remains in Trash.",
            )
        } else if matches!(
            error,
            rustix::io::Errno::INVAL | rustix::io::Errno::NOTSUP | rustix::io::Errno::NOSYS
        ) {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "This location does not support an atomic restore without replacement. The item remains in Trash.",
            )
        } else {
            error.into()
        }
    })?;
    let info = info_name(&item.name);
    let cleanup = || -> io::Result<()> {
        if Identity::from(statat(&directories.info, &info, AtFlags::SYMLINK_NOFOLLOW)?) == item.info
        {
            unlinkat(&directories.info, &info, AtFlags::empty())?;
        }
        Ok(())
    };
    match cleanup() {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(io::Error::other(format!(
            "The item was restored, but its Trash metadata could not be removed: {error}"
        ))),
    }
}

fn check_current(item: &RestoreItem, directories: &TrashDirectories) -> io::Result<()> {
    let current = load_item(&item.root, directories, &item.name);
    if current.is_ok_and(|current| {
        current.file == item.file
            && current.info == item.info
            && current.destination == item.destination
    }) {
        Ok(())
    } else {
        Err(io::Error::other(
            "The Trash item or its original location changed. Refresh the system Trash and try again.",
        ))
    }
}

fn invalid_metadata() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "Invalid Trash path metadata")
}

fn decode_path(raw: &[u8], escape: u8, radix: u32) -> io::Result<Vec<u8>> {
    let mut bytes = raw.iter().copied();
    let mut decoded = Vec::with_capacity(raw.len());
    while let Some(byte) = bytes.next() {
        let value = if byte == escape {
            let mut value = 0u32;
            for _ in 0..if radix == 8 { 3 } else { 2 } {
                let digit = bytes
                    .next()
                    .and_then(|byte| char::from(byte).to_digit(radix))
                    .ok_or_else(invalid_metadata)?;
                value = value * radix + digit;
            }
            u8::try_from(value).map_err(|_| invalid_metadata())?
        } else {
            byte
        };
        if value == 0 {
            return Err(invalid_metadata());
        }
        decoded.push(value);
    }
    Ok(decoded)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    #[test]
    fn atomic_restore_preserves_an_existing_file_and_uses_the_confirmed_metadata() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let root = Root {
            directory: base.join("Trash"),
            base: base.clone(),
            shared: None,
            home: true,
            uid: std::fs::metadata(&base).unwrap().uid(),
        };
        std::fs::create_dir_all(root.directory.join("files")).unwrap();
        std::fs::create_dir(root.directory.join("info")).unwrap();
        let metadata = root.directory.join("info/stored.trashinfo");
        let fixture = root.directory.join("files/stored");
        let destination = base.join("original name");
        std::fs::write(&fixture, b"trashed").unwrap();
        let write_metadata = |name| {
            std::fs::write(
                &metadata,
                format!("[Trash Info]\nPath={name}\nDeletionDate=2026-01-01T00:00:00\n"),
            )
            .unwrap();
        };
        write_metadata("original%20name");
        let directories = root.open().unwrap();
        let item = load_item(&root, &directories, OsStr::new("stored")).unwrap();
        assert_eq!(item.destination, destination);
        std::fs::write(&destination, b"existing").unwrap();
        assert_eq!(
            restore(&item).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(std::fs::read(&destination).unwrap(), b"existing");
        assert_eq!(std::fs::read(&fixture).unwrap(), b"trashed");
        std::fs::remove_file(&destination).unwrap();
        write_metadata("other");
        assert!(restore(&item).is_err());
        assert!(!base.join("other").exists());
        assert!(fixture.exists());
        write_metadata("original%20name");
        let item = load_item(&root, &directories, OsStr::new("stored")).unwrap();
        restore(&item).unwrap();
        assert_eq!(std::fs::read(destination).unwrap(), b"trashed");
        assert!(!metadata.exists());
    }
}
