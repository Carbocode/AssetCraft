use std::io;

#[cfg(target_os = "linux")]
use std::{os::unix::ffi::OsStringExt, path::PathBuf, process::Command};

#[cfg(target_os = "windows")]
pub(super) use super::desktop_trash_windows::{RestoreItem, restore};

#[cfg(target_os = "linux")]
#[derive(Clone, Debug)]
pub(super) struct RestoreItem {
    uri: String,
    pub(super) destination: PathBuf,
    identity: GioIdentity,
}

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
    let rows =
        super::desktop_command::command_output(Command::new("gio").env("LC_ALL", "C").args([
            "list",
            "-h",
            "-u",
            "-a",
            RESTORE_ATTRIBUTES,
            "trash:///",
        ]))?;
    let entries = rows
        .split(|&byte| byte == b'\n')
        .filter(|row| !row.is_empty())
        .map(linux_trash_entry)
        .collect::<io::Result<_>>()?;
    Ok(TrashListing {
        entries,
        warnings: Vec::new(),
    })
}

#[cfg(target_os = "linux")]
fn linux_trash_entry(row: &[u8]) -> io::Result<TrashEntry> {
    let mut fields = row.splitn(4, |&byte| byte == b'\t');
    let uri = std::str::from_utf8(fields.next().unwrap_or_default()).map_err(io::Error::other)?;
    let fallback = trash_uri_name(uri)?;
    let attributes = fields.nth(2).unwrap_or_default();
    // GIO lists the id and time attributes before the Trash attributes. The
    // original path is last and may contain spaces or attribute-like text.
    let path_key = b"trash::orig-path=";
    let (identity, original) = if let Some(path) = attributes.strip_prefix(path_key) {
        (&[][..], path)
    } else if let Some(index) = attributes
        .windows(path_key.len() + 1)
        .position(|part| part[0] == b' ' && &part[1..] == path_key)
    {
        (
            &attributes[..index],
            &attributes[index + path_key.len() + 1..],
        )
    } else {
        return Ok(TrashEntry {
            name: fallback,
            restore: None,
        });
    };
    let destination = gio_original_path(original);
    let name = destination
        .as_deref()
        .and_then(std::path::Path::file_name)
        .map_or(fallback, |name| name.to_string_lossy().into_owned());
    let identity =
        GioIdentity::from_attributes(identity.split(|&byte| byte == b' ').filter_map(|field| {
            let at = field.iter().position(|&byte| byte == b'=')?;
            Some((&field[..at], &field[at + 1..]))
        }));
    let restore = destination
        .zip(identity)
        .map(|(destination, identity)| RestoreItem {
            uri: uri.to_owned(),
            destination,
            identity,
        });
    Ok(TrashEntry { name, restore })
}

#[cfg(target_os = "linux")]
const RESTORE_ATTRIBUTES: &str =
    "id::file,time::created,time::created-usec,time::created-nsec,trash::orig-path";

#[cfg(target_os = "linux")]
#[derive(Clone, Debug, PartialEq, Eq)]
struct GioIdentity {
    file: Vec<u8>,
    created: Option<Vec<u8>>,
    created_usec: Option<Vec<u8>>,
    created_nsec: Option<Vec<u8>>,
}

#[cfg(target_os = "linux")]
impl GioIdentity {
    fn from_attributes<'a>(attributes: impl Iterator<Item = (&'a [u8], &'a [u8])>) -> Option<Self> {
        let (mut file, mut created, mut created_usec, mut created_nsec) = (None, None, None, None);
        for (key, value) in attributes {
            match key {
                b"id::file" if !value.is_empty() => file = Some(value.to_vec()),
                b"time::created" => created = Some(value.to_vec()),
                b"time::created-usec" => created_usec = Some(value.to_vec()),
                b"time::created-nsec" => created_nsec = Some(value.to_vec()),
                _ => {}
            }
        }
        Some(Self {
            file: file?,
            created,
            created_usec,
            created_nsec,
        })
    }
}

#[cfg(target_os = "linux")]
fn gio_original_path(raw: &[u8]) -> Option<PathBuf> {
    let mut bytes = raw.iter().copied();
    let mut decoded = Vec::with_capacity(raw.len());
    while let Some(byte) = bytes.next() {
        let value = if byte == b'\\' {
            if bytes.next()? != b'x' {
                return None;
            }
            let digit = |byte: u8| char::from(byte).to_digit(16).map(|digit| digit as u8);
            bytes.next().and_then(digit)? * 16 + bytes.next().and_then(digit)?
        } else {
            byte
        };
        if value == 0 {
            return None;
        }
        decoded.push(value);
    }
    let path = PathBuf::from(std::ffi::OsString::from_vec(decoded));
    path.is_absolute().then_some(path)
}

#[cfg(target_os = "linux")]
pub(super) fn restore(item: &RestoreItem) -> io::Result<()> {
    let info =
        super::desktop_command::command_output(Command::new("gio").env("LC_ALL", "C").args([
            "info",
            "-a",
            RESTORE_ATTRIBUTES,
            &item.uri,
        ]))?;
    let current = info
        .split(|&byte| byte == b'\n')
        .find_map(|line| line.strip_prefix(b"  trash::orig-path: "))
        .and_then(gio_original_path);
    let identity =
        GioIdentity::from_attributes(info.split(|&byte| byte == b'\n').filter_map(|line| {
            let line = line.strip_prefix(b"  ")?;
            let at = line.windows(2).position(|part| part == b": ")?;
            Some((&line[..at], &line[at + 2..]))
        }));
    if current.as_ref() != Some(&item.destination) || identity.as_ref() != Some(&item.identity) {
        return Err(io::Error::other(
            "The Trash item or its original location changed. Refresh the system Trash and try again.",
        ));
    }
    match std::fs::symlink_metadata(&item.destination) {
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "The original location already contains an item with that name",
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    super::desktop_command::command_output(Command::new("gio").args([
        "trash",
        "--restore",
        &item.uri,
    ]))?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn trash_uri_name(uri: &str) -> io::Result<String> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "Invalid Trash item URI");
    let name = uri
        .strip_prefix("trash:///")
        .filter(|name| !name.is_empty())
        .ok_or_else(invalid)?;
    let mut bytes = name.bytes();
    let mut decoded = Vec::with_capacity(name.len());
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let digit = |byte: u8| char::from(byte).to_digit(16).map(|digit| digit as u8);
            let high = bytes.next().and_then(digit).ok_or_else(invalid)?;
            let low = bytes.next().and_then(digit).ok_or_else(invalid)?;
            decoded.push(high * 16 + low);
        } else {
            decoded.push(byte);
        }
    }
    Ok(String::from_utf8_lossy(&decoded).into_owned())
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
    #[cfg(target_os = "linux")]
    use super::{linux_trash_entry, trash_uri_name};
    use std::{
        fs,
        os::unix::fs::{MetadataExt, symlink},
    };

    #[test]
    #[cfg(target_os = "linux")]
    fn trash_uris_keep_spaces_percent_signs_and_line_breaks_in_names() {
        assert_eq!(trash_uri_name("trash:///a%20b%25%0Ac").unwrap(), "a b%\nc");
        assert!(trash_uri_name("trash:///broken%2").is_err());
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn gio_listing_preserves_escaped_destination_bytes_and_requires_an_absolute_path() {
        use std::os::unix::ffi::OsStrExt;
        let row = b"trash:///report%0A%FF\t0\t(regular)\tid::file=l1:2 trash::orig-path=/tmp/report\\x0a\\xff";
        let item = linux_trash_entry(row).unwrap().restore.unwrap();
        assert_eq!(
            item.destination.as_os_str().as_bytes(),
            b"/tmp/report\n\xff"
        );
        let row = b"trash:///report\t0\t(regular)\ttrash::orig-path=relative";
        assert!(linux_trash_entry(row).unwrap().restore.is_none());
    }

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

#[cfg(any(target_os = "macos", all(test, target_os = "linux")))]
fn open_owned_trash(path: &std::path::Path, uid: u32) -> io::Result<rustix::fd::OwnedFd> {
    use rustix::fs::{Mode, OFlags, fstat, open, openat};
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
    if fstat(&directory)?.st_uid != uid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Trash folder belongs to a different user",
        ));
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
