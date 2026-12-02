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

use super::{TrashEntry, TrashListing, local_trash_file, open_owned_trash, open_trash_directory};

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
    fn open_files(&self) -> io::Result<(OwnedFd, OwnedFd)> {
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
        let files = openat(&root, "files", DIRECTORY_FLAGS, Mode::empty())?;
        if fstat(&files)?.st_uid != self.uid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Trash contents belong to a different user",
            ));
        }
        Ok((root, files))
    }
    fn open(&self) -> io::Result<TrashDirectories> {
        let (root, files) = self.open_files()?;
        let info = self.open_info(&root)?;
        Ok(TrashDirectories { files, info })
    }
    fn open_info(&self, root: &OwnedFd) -> io::Result<OwnedFd> {
        let info = openat(root, "info", DIRECTORY_FLAGS, Mode::empty())?;
        if fstat(&info)?.st_uid != self.uid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Trash contents belong to a different user",
            ));
        }
        Ok(info)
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

fn home_root() -> io::Result<Root> {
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
    Ok(Root {
        directory: data.join("Trash"),
        base: data,
        home: true,
        shared: None,
        uid,
    })
}

fn mounted_roots() -> io::Result<Vec<Root>> {
    let uid = rustix::process::geteuid().as_raw();
    let mounts = std::fs::read("/proc/self/mountinfo")?;
    let mut roots = Vec::new();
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
        roots.push(Root {
            directory: shared.join(uid.to_string()),
            base: mount.clone(),
            shared: Some(shared),
            home: false,
            uid,
        });
        roots.push(Root {
            directory: mount.join(format!(".Trash-{uid}")),
            base: mount,
            shared: None,
            home: false,
            uid,
        });
    }
    Ok(roots)
}

pub(super) fn read() -> io::Result<TrashListing> {
    let mut listing = TrashListing::default();
    let mut seen = BTreeSet::new();
    scan_root(home_root()?, &mut seen, &mut listing);
    match mounted_roots() {
        Ok(roots) => {
            for root in roots {
                scan_root(root, &mut seen, &mut listing);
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
        let (directory, files) = root.open_files()?;
        let info = root.open_info(&directory);
        let stat = fstat(&files)?;
        if !seen.insert((i128::from(stat.st_dev), stat.st_ino)) {
            return Ok(());
        }
        for entry in Dir::read_from(&files)? {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    listing
                        .warnings
                        .push(format!("{}: {error}", root.directory.display()));
                    continue;
                }
            };
            let bytes = entry.file_name().to_bytes();
            if matches!(bytes, b"." | b"..") {
                continue;
            }
            let name = OsStr::from_bytes(bytes);
            let file = local_trash_file(root.directory.join("files").join(name));
            match info
                .as_ref()
                .map_err(|error| io::Error::new(error.kind(), error.to_string()))
                .and_then(|info| load_item_at(&root, &files, info, name))
            {
                Ok(item) => listing.entries.push(TrashEntry {
                    name: item
                        .destination
                        .file_name()
                        .unwrap_or(name)
                        .to_string_lossy()
                        .into_owned(),
                    directory: entry.file_type() == rustix::fs::FileType::Directory,
                    file,
                    restore: Some(item),
                }),
                Err(error) => {
                    listing.warnings.push(format!(
                        "{}: {error}",
                        root.directory.join("files").join(name).display()
                    ));
                    listing.entries.push(TrashEntry {
                        name: name.to_string_lossy().into_owned(),
                        directory: entry.file_type() == rustix::fs::FileType::Directory,
                        file,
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
    load_item_at(root, &directories.files, &directories.info, name)
}

fn load_item_at(
    root: &Root,
    files: &OwnedFd,
    info: &OwnedFd,
    name: &OsStr,
) -> io::Result<RestoreItem> {
    let info_fd = openat(
        info,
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
        file: statat(files, name, AtFlags::SYMLINK_NOFOLLOW)?.into(),
        info: info_stat.into(),
    })
}

pub(crate) fn restore(item: &RestoreItem) -> io::Result<Option<io::Error>> {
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
        Ok(()) => Ok(None),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Ok(Some(error)),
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

impl Root {
    fn create(&self) -> io::Result<TrashDirectories> {
        use rustix::fs::mkdirat;
        if self.home {
            std::fs::create_dir_all(&self.base)?;
        }
        let parent = self.directory.parent().expect("Trash has a parent");
        let parent = open_trash_directory(parent)?;
        if self.shared.is_some()
            && !Mode::from_raw_mode(fstat(&parent)?.st_mode).contains(Mode::SVTX)
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Shared Trash folder has no sticky bit",
            ));
        }
        let name = self.directory.file_name().expect("Trash has a name");
        let create = |parent: &OwnedFd, name: &OsStr| -> io::Result<()> {
            match mkdirat(parent, name, Mode::RWXU) {
                Ok(()) | Err(rustix::io::Errno::EXIST) => Ok(()),
                Err(error) => Err(error.into()),
            }
        };
        create(&parent, name)?;
        let root = openat(&parent, name, DIRECTORY_FLAGS, Mode::empty())?;
        if fstat(&root)?.st_uid != self.uid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Trash folder belongs to a different user",
            ));
        }
        create(&root, OsStr::new("files"))?;
        create(&root, OsStr::new("info"))?;
        self.open()
    }
}

pub(crate) fn trash(path: &std::path::Path) -> io::Result<()> {
    use rustix::io::Errno;
    use std::io::Write;

    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Expected a file or folder"))?;
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?
        .canonicalize()?;
    let source = open_trash_directory(&parent)?;
    let source_stat = statat(&source, name, AtFlags::SYMLINK_NOFOLLOW)?;
    let absolute = parent.join(name);
    let home = home_root()?;
    let mut candidates = vec![home];
    let mut mounts = mounted_roots()?;
    mounts.retain(|root| absolute.starts_with(&root.base));
    mounts.sort_by_key(|root| std::cmp::Reverse(root.base.components().count()));
    if let Some(first) = mounts.first() {
        let mount = first.base.clone();
        candidates.extend(mounts.into_iter().filter(|root| root.base == mount));
    }
    let mut failure = io::Error::new(
        io::ErrorKind::Unsupported,
        "No writable Trash on this volume",
    );
    for root in candidates {
        if absolute.starts_with(&root.directory) || root.directory.starts_with(&absolute) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Cannot trash this folder",
            ));
        }
        let directories = match root.create() {
            Ok(directories) => directories,
            Err(error) => {
                failure = error;
                continue;
            }
        };
        if fstat(&directories.files)?.st_dev != source_stat.st_dev {
            continue;
        }
        let stored_path = if root.home {
            absolute.as_path()
        } else {
            absolute
                .strip_prefix(&root.base)
                .map_err(io::Error::other)?
        };
        let mut encoded = String::new();
        for byte in stored_path.as_os_str().as_bytes() {
            if byte.is_ascii_alphanumeric() || b"/-._~".contains(byte) {
                encoded.push(char::from(*byte));
            } else {
                use std::fmt::Write as _;
                write!(encoded, "%{byte:02X}").expect("writing to a String");
            }
        }
        let deletion_date = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S");
        for attempt in 0..32 {
            let item = if attempt == 0 && name.as_bytes().len() <= 245 {
                name.to_os_string()
            } else {
                OsString::from(uuid::Uuid::new_v4().simple().to_string())
            };
            let metadata_name = info_name(&item);
            let fd = match openat(
                &directories.info,
                &metadata_name,
                OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::CLOEXEC,
                Mode::RUSR | Mode::WUSR,
            ) {
                Ok(fd) => fd,
                Err(Errno::EXIST) => continue,
                Err(error) => return Err(error.into()),
            };
            let result = (|| -> Result<(), io::Error> {
                let mut file = std::fs::File::from(fd);
                writeln!(
                    file,
                    "[Trash Info]\nPath={encoded}\nDeletionDate={deletion_date}"
                )?;
                file.sync_all()?;
                renameat_with(
                    &source,
                    name,
                    &directories.files,
                    &item,
                    RenameFlags::NOREPLACE,
                )?;
                Ok(())
            })();
            match result {
                Ok(()) => return Ok(()),
                Err(error) => {
                    let _ = unlinkat(&directories.info, &metadata_name, AtFlags::empty());
                    if error.kind() == io::ErrorKind::AlreadyExists {
                        continue;
                    }
                    if error.raw_os_error() == Some(Errno::XDEV.raw_os_error()) {
                        failure = error;
                        break;
                    }
                    return Err(error);
                }
            }
        }
    }
    Err(failure)
}

pub(super) fn empty() -> io::Result<()> {
    use rustix::fd::AsRawFd;
    use rustix::io::Errno;
    use std::path::Path;

    let mut failures = Vec::new();
    let mut roots = Vec::new();
    match home_root() {
        Ok(root) => roots.push(root),
        Err(e) => failures.push(e.to_string()),
    }
    match mounted_roots() {
        Ok(mounted) => roots.extend(mounted),
        Err(e) => failures.push(format!("Could not enumerate mounted volumes: {e}")),
    }
    let mut seen = BTreeSet::new();
    for root in roots {
        let result = (|| -> io::Result<()> {
            let (directory, files) = root.open_files()?;
            let info = root.open_info(&directory).map_err(|error| {
                io::Error::other(format!("Could not open Trash metadata: {error}"))
            })?;
            let directories = TrashDirectories { files, info };
            let stat = fstat(&directories.files)?;
            if !seen.insert((i128::from(stat.st_dev), stat.st_ino)) {
                return Ok(());
            }
            rustix::fs::flock(
                &directories.files,
                rustix::fs::FlockOperation::NonBlockingLockExclusive,
            )?;
            // Claim each item by rename. A concurrent restore either wins this rename
            // or sees the item as missing; deletion never follows the restored path.
            let mut entries = Vec::new();
            for entry in Dir::read_from(&directories.files)? {
                match entry {
                    Ok(entry) => entries.push(entry),
                    Err(e) => failures.push(format!(
                        "Could not enumerate {}: {e}",
                        root.directory.display()
                    )),
                }
            }
            for entry in entries {
                let name = entry.file_name();
                if matches!(name.to_bytes(), b"." | b"..") {
                    continue;
                }
                if name.to_bytes().starts_with(b".assetcraft-empty-")
                    && matches!(
                        statat(
                            &directories.info,
                            info_name(OsStr::from_bytes(name.to_bytes())),
                            AtFlags::SYMLINK_NOFOLLOW
                        ),
                        Err(Errno::NOENT)
                    )
                {
                    if let Err(error) = finish_empty_claim(&directories, name) {
                        failures.push(format!(
                            "Could not clean up {}: {error}",
                            root.directory
                                .join("files")
                                .join(OsStr::from_bytes(name.to_bytes()))
                                .display()
                        ));
                    }
                    continue;
                }
                let entry_result = (|| -> io::Result<()> {
                    let folder =
                        Path::new("/proc/self/fd").join(directories.files.as_raw_fd().to_string());
                    let stage = tempfile::Builder::new()
                        .prefix(".assetcraft-empty-")
                        .tempdir_in(&folder)?;
                    let stage_fd = open(stage.path(), DIRECTORY_FLAGS, Mode::empty())?;
                    // Pin the original info inode and its name before the payload leaves files/.
                    rustix::fs::mkdirat(&stage_fd, "metadata", Mode::RWXU)?;
                    let marker = openat(&stage_fd, "metadata", DIRECTORY_FLAGS, Mode::empty())?;
                    let info = info_name(OsStr::from_bytes(name.to_bytes()));
                    match rustix::fs::linkat(
                        &directories.info,
                        &info,
                        &marker,
                        &info,
                        AtFlags::empty(),
                    ) {
                        Ok(()) | Err(Errno::NOENT) => {}
                        Err(e) => return Err(e.into()),
                    }
                    match renameat_with(
                        &directories.files,
                        name,
                        &stage_fd,
                        "entry",
                        RenameFlags::NOREPLACE,
                    ) {
                        Ok(()) => {}
                        Err(Errno::NOENT) => return Ok(()),
                        Err(error) => return Err(error.into()),
                    }
                    let stage_path = stage.keep();
                    let name = stage_path.file_name().expect("temporary folder name");
                    let name = std::ffi::CString::new(name.as_bytes())?;
                    finish_empty_claim(&directories, &name)?;
                    Ok(())
                })();
                if let Err(error) = entry_result {
                    failures.push(format!("{}: {error}", root.directory.display()));
                }
            }
            Ok(())
        })();
        if let Err(error) = result
            && error.kind() != io::ErrorKind::NotFound
        {
            failures.push(format!("{}: {error}", root.directory.display()));
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(io::Error::other(failures.join("\n")))
    }
}

// A retry uses the same inode and metadata name, even after the payload has
// disappeared from the public Trash listing. Never unlink a reused public name.
fn finish_empty_claim(dirs: &TrashDirectories, name: &std::ffi::CStr) -> io::Result<()> {
    use rustix::io::Errno;
    let stage = openat(&dirs.files, name, DIRECTORY_FLAGS, Mode::empty())?;
    if let Ok(marker) = openat(&stage, "metadata", DIRECTORY_FLAGS, Mode::empty())
        && statat(&stage, "entry", AtFlags::SYMLINK_NOFOLLOW).is_ok()
    {
        for entry in Dir::read_from(&marker)? {
            let entry = entry?;
            let info = entry.file_name();
            if !info.to_bytes().ends_with(b".trashinfo") {
                continue;
            }
            let pin = statat(&marker, info, AtFlags::SYMLINK_NOFOLLOW)?;
            let matches = |s: Stat| (s.st_dev, s.st_ino) == (pin.st_dev, pin.st_ino);
            if statat(&dirs.info, info, AtFlags::SYMLINK_NOFOLLOW).is_ok_and(matches) {
                match renameat_with(&dirs.info, info, &stage, "detached", RenameFlags::NOREPLACE) {
                    Ok(()) | Err(Errno::NOENT | Errno::EXIST) => {}
                    Err(e) => return Err(e.into()),
                }
            }
            if let Ok(detached) = statat(&stage, "detached", AtFlags::SYMLINK_NOFOLLOW)
                && !matches(detached)
            {
                renameat_with(&stage, "detached", &dirs.info, info, RenameFlags::NOREPLACE)?;
            }
        }
    }
    delete_claimed(&dirs.files, name, 0)
}

fn delete_claimed(parent: &OwnedFd, name: &std::ffi::CStr, depth: usize) -> io::Result<()> {
    use rustix::fs::{FileType, ResolveFlags, openat2};

    let stat = statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::Directory {
        return unlinkat(parent, name, AtFlags::empty()).map_err(Into::into);
    }
    if depth >= 128 {
        return Err(io::Error::other("Trash folder nesting limit exceeded"));
    }
    if (stat.st_mode & 0o700) != 0o700 {
        use rustix::fd::AsRawFd;
        let handle = openat2(
            parent,
            name,
            OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::NO_XDEV | ResolveFlags::NO_SYMLINKS,
        )?;
        let mode = fstat(&handle)?.st_mode;
        rustix::fs::chmod(
            format!("/proc/self/fd/{}", handle.as_raw_fd()),
            Mode::from_raw_mode((mode & 0o7777) | 0o700),
        )?;
    }
    let directory = openat2(
        parent,
        name,
        DIRECTORY_FLAGS,
        Mode::empty(),
        ResolveFlags::NO_XDEV | ResolveFlags::NO_SYMLINKS,
    )?;
    for child in Dir::read_from(&directory)? {
        let child = child?;
        if !matches!(child.file_name().to_bytes(), b"." | b"..") {
            delete_claimed(&directory, child.file_name(), depth + 1)?;
        }
    }
    unlinkat(parent, name, AtFlags::REMOVEDIR)?;
    Ok(())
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
