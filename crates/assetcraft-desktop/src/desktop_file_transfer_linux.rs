#[path = "desktop_move_recovery.rs"]
pub(crate) mod recovery;
use rustix::fd::AsFd;
use rustix::fs::{
    self as sys, AtFlags, CWD, Dir, FileType, Mode, OFlags, RenameFlags, Stat, Timestamps,
    XattrFlags,
};
use rustix::io::Errno;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::{self, File, Permissions};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

const DIRECTORY: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::CLOEXEC);
const SOURCE: OFlags = OFlags::RDONLY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK)
    .union(OFlags::CLOEXEC);

pub(super) fn copy(
    source: &Path,
    destination: &Path,
    progress: &dyn Fn(u64) -> io::Result<()>,
) -> io::Result<()> {
    let (parent, name) = parent_and_name(source)?;
    let parent = sys::open(parent, DIRECTORY, Mode::empty())?;
    copy_and_publish(&parent, name, destination, None, progress).map(|_| ())
}

pub(super) fn move_item(
    source: &Path,
    destination: &Path,
    progress: &dyn Fn(u64) -> io::Result<()>,
) -> io::Result<Option<(String, recovery::MoveRecord)>> {
    move_with_registry(source, destination, progress, None)
}

pub(crate) fn move_with_registry(
    source: &Path,
    destination: &Path,
    progress: &dyn Fn(u64) -> io::Result<()>,
    registry: Option<&Path>,
) -> io::Result<Option<(String, recovery::MoveRecord)>> {
    progress(0)?;
    let (source_parent, source_name) = parent_and_name(source)?;
    let (destination_parent, destination_name) = parent_and_name(destination)?;
    // Bind both paths once. A renamed or relinked parent cannot redirect the operation.
    let parent = sys::open(source_parent, DIRECTORY, Mode::empty())?;
    let target = sys::open(destination_parent, DIRECTORY, Mode::empty())?;
    match sys::renameat_with(
        &parent,
        source_name,
        &target,
        destination_name,
        RenameFlags::NOREPLACE,
    ) {
        Ok(()) => return Ok(None),
        Err(Errno::XDEV) => {}
        Err(error) => return Err(error.into()),
    }

    // Isolate the original before copying it. Its old name may be reused while a
    // cross-filesystem move runs, and cleanup must never delete that newer entry.
    let source_root = fd_path(&parent);
    let hold = tempfile::Builder::new()
        .prefix("AssetCraft recovery-")
        .tempdir_in(&source_root)?;
    let held = sys::open(hold.path(), DIRECTORY | OFlags::NOFOLLOW, Mode::empty())?;
    let record_name = if source_name.as_bytes().eq_ignore_ascii_case(b"Recovery.txt") {
        "Move recovery.txt"
    } else {
        "Recovery.txt"
    };
    let mut record = File::create_new(hold.path().join(record_name))?;
    writeln!(
        record,
        "Source: {:?}\nDestination: {:?}",
        source, destination
    )?;
    writeln!(
        record,
        "This folder preserves the original, including later edits. If the destination matches the device and inode recorded below, the copy was published. Verify its contents before removing the original."
    )?;
    record.sync_all()?;
    let registry = match registry {
        Some(path) => path.to_owned(),
        None => recovery::registry()?,
    };
    let mut tracking = recovery::MoveRecord::create(
        &registry,
        &fs::read_link(fd_path(&parent))?.join(source_name),
        &fs::read_link(fd_path(&held))?.join(source_name),
        &fs::read_link(fd_path(&target))?.join(destination_name),
    )?;
    let held_path = hold.keep();
    if let Err(error) = sys::renameat_with(
        &parent,
        source_name,
        &held,
        source_name,
        RenameFlags::NOREPLACE,
    ) {
        tracking.discard();
        let _ = sys::unlinkat(&held, record_name, AtFlags::empty());
        let _ = fs::remove_dir(&held_path);
        return Err(error.into());
    }

    let target_path = fd_path(&target).join(destination_name);
    let result = (|| {
        // Persist both sides of the source rename before publishing on another volume.
        sys::fsync(&held)?;
        sys::fsync(&parent)?;
        copy_and_publish(
            &held,
            source_name,
            &target_path,
            Some((&mut record, &mut tracking)),
            progress,
        )
    })();
    if let Err(error) = result {
        if let Err(rollback) = sys::renameat_with(
            &held,
            source_name,
            &parent,
            source_name,
            RenameFlags::NOREPLACE,
        ) {
            return Err(io::Error::other(format!(
                "{error}. Could not return the original: {rollback}. {}",
                recovery_location(&held, source_name)
            )));
        }
        tracking.discard();
        let _ = sys::unlinkat(&held, record_name, AtFlags::empty());
        let _ = fs::remove_dir(&held_path);
        return Err(error);
    }

    let mut warning = format!(
        "Published {}. {}",
        destination.display(),
        recovery_location(&held, source_name)
    );
    if let Some(detail) = result? {
        warning.push_str(&format!(" {detail}"));
    }
    Ok(Some((warning, tracking)))
}

fn recovery_location(held: &impl AsFd, name: &OsStr) -> String {
    match fs::read_link(fd_path(held)) {
        Ok(parent) => format!("Original retained at {}", parent.join(name).display()),
        Err(error) => {
            format!("Original retained, but its current path could not be resolved: {error}")
        }
    }
}

fn parent_and_name(path: &Path) -> io::Result<(&Path, &OsStr)> {
    path.parent()
        .zip(path.file_name())
        .filter(|(parent, _)| !parent.as_os_str().is_empty())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "Expected a file or folder path",
            )
        })
}

fn fd_path(fd: &impl AsFd) -> PathBuf {
    use rustix::fd::AsRawFd;
    Path::new("/proc/self/fd").join(fd.as_fd().as_raw_fd().to_string())
}

fn copy_and_publish(
    parent: &impl AsFd,
    name: &OsStr,
    destination: &Path,
    recovery_record: Option<(&mut File, &mut recovery::MoveRecord)>,
    progress: &dyn Fn(u64) -> io::Result<()>,
) -> io::Result<Option<String>> {
    progress(0)?;
    let (folder, destination_name) = parent_and_name(destination)?;
    let target = File::from(sys::open(folder, DIRECTORY, Mode::empty())?);
    match sys::statat(&target, destination_name, AtFlags::SYMLINK_NOFOLLOW) {
        Err(Errno::NOENT) => {}
        Err(error) => return Err(error.into()),
        Ok(_) => return Err(Errno::EXIST.into()),
    }
    let stage = tempfile::Builder::new()
        .prefix(".assetcraft-copy-")
        .tempdir_in(fd_path(&target))?;
    let staged = stage.path().join("entry");
    let source = sys::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?;
    let moving = recovery_record.is_some();
    let mut copier = Copier {
        staging: identity(&sys::stat(stage.path())?),
        device: source.st_dev,
        moving,
        hard_links: HashMap::new(),
        progress,
        buffer: vec![0; 256 * 1024],
        copied: Vec::new(),
    };
    let source_path = fd_path(parent).join(name);
    let result = (|| -> io::Result<()> {
        copier.copy_entry(parent, name, &source, &staged, 0)?;
        copier.verify_source(&source_path, &staged)?;
        progress(0)?;
        if let Some((record, tracking)) = recovery_record {
            let staged_info = sys::statat(CWD, &staged, AtFlags::SYMLINK_NOFOLLOW)?;
            writeln!(
                record,
                "Destination device: {}\nDestination inode: {}",
                staged_info.st_dev, staged_info.st_ino
            )?;
            record.sync_all()?;
            tracking.candidate(staged_info.st_dev, staged_info.st_ino)?;
        }
        sys::renameat_with(
            CWD,
            &staged,
            &target,
            destination_name,
            RenameFlags::NOREPLACE,
        )?;
        Ok(())
    })();
    if let Err(error) = result {
        let recovery = stage
            .path()
            .file_name()
            .expect("temporary folder has a name")
            .to_owned();
        if let Err(cleanup) = stage.close() {
            return Err(io::Error::other(format!(
                "{error}. Could not remove the partial copy in the destination folder ({}): {cleanup}",
                recovery.display()
            )));
        }
        return Err(error);
    }
    if moving && let Err(error) = target.sync_all() {
        return Ok(Some(format!("Destination directory sync failed: {error}")));
    }
    Ok(None)
}

fn identity(info: &Stat) -> (u64, u64) {
    (info.st_dev, info.st_ino)
}

fn check_unchanged(expected: &Stat, actual: &Stat) -> io::Result<()> {
    if identity(actual) == identity(expected)
        && actual.st_size == expected.st_size
        && actual.st_ctime == expected.st_ctime
        && actual.st_ctime_nsec == expected.st_ctime_nsec
        && actual.st_mtime == expected.st_mtime
        && actual.st_mtime_nsec == expected.st_mtime_nsec
    {
        Ok(())
    } else {
        Err(io::Error::other("Source changed during transfer"))
    }
}

struct Copier<'a> {
    staging: (u64, u64),
    device: u64,
    moving: bool,
    hard_links: HashMap<(u64, u64), PathBuf>,
    progress: &'a dyn Fn(u64) -> io::Result<()>,
    buffer: Vec<u8>,
    copied: Vec<(PathBuf, Stat)>,
}

impl Copier<'_> {
    fn copy_entry(
        &mut self,
        parent: &impl AsFd,
        name: &OsStr,
        info: &Stat,
        destination: &Path,
        depth: usize,
    ) -> io::Result<()> {
        (self.progress)(0)?;
        if self.staging == identity(info) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "A folder cannot be placed inside itself",
            ));
        }
        if depth >= 128 || identity(info).0 != self.device {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Transfer crossed a mount point or exceeded the folder nesting limit",
            ));
        }
        let kind = FileType::from_raw_mode(info.st_mode);
        if kind == FileType::Symlink {
            let target = sys::readlinkat(parent, name, Vec::new())?;
            symlink(OsStr::from_bytes(target.to_bytes()), destination)?;
            self.copy_metadata(&fd_path(parent).join(name), destination, info)?;
        } else if kind == FileType::RegularFile || kind == FileType::Directory {
            let flags = if kind == FileType::Directory {
                SOURCE | OFlags::DIRECTORY
            } else {
                SOURCE
            };
            let mut input = File::from(sys::openat(parent, name, flags, Mode::empty())?);
            check_unchanged(info, &sys::fstat(&input)?)?;
            if kind == FileType::Directory {
                fs::create_dir(destination)?;
                let output = File::open(destination)?;
                for child in Dir::read_from(&input)? {
                    let child = child?;
                    let child_name = child.file_name();
                    if matches!(child_name.to_bytes(), b"." | b"..") {
                        continue;
                    }
                    let child_info = sys::statat(&input, child_name, AtFlags::SYMLINK_NOFOLLOW)?;
                    let child_name = OsStr::from_bytes(child_name.to_bytes());
                    self.copy_entry(
                        &input,
                        child_name,
                        &child_info,
                        &destination.join(child_name),
                        depth + 1,
                    )?;
                }
                self.copy_metadata(&fd_path(&input).join("."), destination, info)?;
                if self.moving {
                    output.sync_all()?;
                }
            } else if let Some(first) = self.hard_links.get(&identity(info)) {
                fs::hard_link(first, destination)?;
            } else {
                let mut output = File::create_new(destination)?;
                loop {
                    let bytes = input.read(&mut self.buffer)?;
                    if bytes == 0 {
                        break;
                    }
                    output.write_all(&self.buffer[..bytes])?;
                    (self.progress)(bytes as u64)?;
                }
                self.copy_metadata(&fd_path(parent).join(name), destination, info)?;
                if self.moving {
                    output.sync_all()?;
                }
                if info.st_nlink > 1 {
                    self.hard_links
                        .insert(identity(info), destination.to_path_buf());
                }
            }
            check_unchanged(info, &sys::fstat(&input)?)?;
        } else {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Copying special filesystem entries is unsupported",
            ));
        }
        check_unchanged(info, &sys::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?)?;
        if self.moving {
            self.copied.push((destination.to_path_buf(), *info));
        }
        Ok(())
    }

    fn verify_source(&self, source: &Path, staged: &Path) -> io::Result<()> {
        // An open handle outside the transfer may still modify a file after
        // its data was copied. Recheck every entry before discarding the original.
        for (path, info) in &self.copied {
            let relative = path.strip_prefix(staged).expect("copied path is staged");
            let path = if relative.as_os_str().is_empty() {
                source.to_path_buf()
            } else {
                source.join(relative)
            };
            check_unchanged(info, &sys::lstat(path)?)?;
        }
        Ok(())
    }

    fn copy_metadata(&self, source: &Path, destination: &Path, info: &Stat) -> io::Result<()> {
        let output = sys::lstat(destination)?;
        let mut ownership_preserved = true;
        if output.st_uid != info.st_uid || output.st_gid != info.st_gid {
            let ownership = sys::chownat(
                CWD,
                destination,
                Some(sys::Uid::from_raw(info.st_uid)),
                Some(sys::Gid::from_raw(info.st_gid)),
                AtFlags::SYMLINK_NOFOLLOW,
            );
            match ownership {
                Err(Errno::PERM) if !self.moving => ownership_preserved = false,
                result => result?,
            }
        }
        if FileType::from_raw_mode(info.st_mode) != FileType::Symlink {
            let mode = if ownership_preserved {
                info.st_mode
            } else {
                // Keep set-ID bits only with the original owner and group.
                info.st_mode & !0o6000
            };
            match fs::set_permissions(destination, Permissions::from_mode(mode & 0o7777)) {
                Ok(()) => {}
                Err(error)
                    if !self.moving
                        && matches!(
                            error.kind(),
                            io::ErrorKind::PermissionDenied | io::ErrorKind::Unsupported
                        ) => {}
                Err(error) => return Err(error),
            }
        }
        let mut names = Vec::new();
        for _ in 0..4 {
            let size = match sys::llistxattr_query(source) {
                Err(Errno::NOTSUP) => break,
                result => result?,
            };
            if size == 0 {
                break;
            }
            names.resize(size, 0);
            match sys::llistxattr(source, names.as_mut_slice()) {
                Ok(read) => {
                    names.truncate(read);
                    break;
                }
                Err(Errno::RANGE) => continue,
                Err(Errno::NOTSUP) => {
                    names.clear();
                    break;
                }
                Err(error) => return Err(error.into()),
            }
        }
        for name in names
            .split(|byte| *byte == 0)
            .filter(|name| !name.is_empty())
        {
            let name = OsStr::from_bytes(name);
            let mut value = Vec::new();
            let mut read_ok = false;
            for _ in 0..4 {
                let size = match sys::lgetxattr_query(source, name) {
                    Err(Errno::NODATA | Errno::NOTSUP) => break,
                    result => result?,
                };
                value.resize(size, 0);
                match sys::lgetxattr(source, name, value.as_mut_slice()) {
                    Ok(read) => {
                        value.truncate(read);
                        read_ok = true;
                        break;
                    }
                    Err(Errno::RANGE) => continue,
                    Err(Errno::NODATA | Errno::NOTSUP) => break,
                    Err(error) => return Err(error.into()),
                }
            }
            if !read_ok {
                continue;
            }
            match sys::lsetxattr(destination, name, &value, XattrFlags::empty()) {
                Ok(()) => {}
                Err(Errno::NOTSUP) if !self.moving => {}
                Err(Errno::PERM | Errno::ACCESS) if !self.moving => {}
                Err(error) => return Err(error.into()),
            }
        }
        sys::utimensat(
            CWD,
            destination,
            &Timestamps {
                last_access: sys::Timespec {
                    tv_sec: info.st_atime as _,
                    tv_nsec: info.st_atime_nsec as _,
                },
                last_modification: sys::Timespec {
                    tv_sec: info.st_mtime as _,
                    tv_nsec: info.st_mtime_nsec as _,
                },
            },
            AtFlags::SYMLINK_NOFOLLOW,
        )?;
        Ok(())
    }
}
