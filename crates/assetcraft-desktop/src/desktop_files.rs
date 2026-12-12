use assetcraft::{Format, local_file};
use craft::browse::thumbs::FileStat;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

#[derive(PartialEq, Eq)]
pub(super) struct FileEntry {
    pub(super) path: PathBuf,
    pub(super) name: String,
    pub(super) directory: bool,
    pub(super) stat: Option<FileStat>,
    pub(super) created: Option<std::time::SystemTime>,
}

pub(super) struct Directory {
    pub(super) path: PathBuf,
    pub(super) entries: std::sync::Arc<[FileEntry]>,
}

impl Directory {
    pub(super) fn read(path: PathBuf) -> io::Result<Self> {
        let path = path.canonicalize()?;
        let mut entries = Vec::new();
        for entry in fs::read_dir(&path)? {
            let entry = entry?;
            let path = entry.path();
            let metadata = fs::metadata(&path).ok();
            let created = metadata
                .as_ref()
                .and_then(|metadata| metadata.created().ok());
            entries.push(FileEntry {
                directory: metadata.as_ref().is_some_and(fs::Metadata::is_dir),
                stat: metadata
                    .filter(fs::Metadata::is_file)
                    .map(|metadata| FileStat {
                        len: metadata.len(),
                        modified: metadata.modified().ok(),
                    }),
                name: entry.file_name().to_string_lossy().into_owned(),
                path,
                created,
            });
        }
        entries.sort_by(|a, b| {
            b.directory
                .cmp(&a.directory)
                .then_with(|| a.name.cmp(&b.name))
                .then_with(|| a.path.cmp(&b.path))
        });
        Ok(Self {
            path,
            entries: entries.into(),
        })
    }
}

pub(super) fn home() -> PathBuf {
    let path = std::env::home_dir()
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from(std::path::MAIN_SEPARATOR_STR));
    path.canonicalize().unwrap_or(path)
}

pub(super) fn open_file(path: &Path) -> io::Result<()> {
    if !fs::metadata(path)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Not a regular file",
        ));
    }
    open_path(path)
}

fn open_path(path: &Path) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        match run(std::process::Command::new("gio").arg("open").arg(path)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                run(std::process::Command::new("xdg-open").arg(path))
            }
            result => result,
        }
    }
    #[cfg(target_os = "macos")]
    {
        run(std::process::Command::new("open").arg("--").arg(path))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let target = path.to_str().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "File path is not valid UTF-8")
        })?;
        craft::platform::open::open_external(target).map_err(io::Error::other)
    }
}

pub(super) fn preview_format(path: &Path) -> io::Result<Option<Format>> {
    let mut file = local_file::open_read(path)?;
    let mut bytes = Vec::new();
    (&mut file)
        .take((craft::sniff::HEAD + 4) as u64)
        .read_to_end(&mut bytes)?;
    if let Some(format) = Format::detect(path, &bytes)
        && (format != Format::Text
            || !path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("json")))
    {
        return Ok(Some(format));
    }
    // Some container and text formats need more than a signature to identify.
    file.take((64 << 20) - bytes.len() as u64)
        .read_to_end(&mut bytes)?;
    Ok(Format::detect(path, &bytes))
}

pub(super) fn places() -> Vec<(&'static str, &'static str, PathBuf)> {
    let home = home();
    let mut places = vec![("Home", "home", home.clone())];
    for (name, key, candidates, icon) in [
        ("Desktop", "DESKTOP", &["Desktop"][..], "monitor"),
        ("Documents", "DOCUMENTS", &["Documents"], "file"),
        ("Downloads", "DOWNLOAD", &["Downloads"], "arrow_down"),
        ("Pictures", "PICTURES", &["Pictures"], "image"),
        ("Music", "MUSIC", &["Music"], "solo"),
        ("Videos", "VIDEOS", &["Videos", "Movies"], "play"),
    ] {
        if let Some(path) = user_directory(key).or_else(|| standard_place(&home, candidates))
            && !places.iter().any(|(_, _, existing)| *existing == path)
        {
            places.push((name, icon, path));
        }
    }
    places
}

#[cfg(target_os = "linux")]
fn user_directory(key: &str) -> Option<PathBuf> {
    let output = std::process::Command::new("xdg-user-dir")
        .arg(key)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let path = PathBuf::from(
        String::from_utf8(output.stdout)
            .ok()?
            .trim_end_matches('\n'),
    );
    (path.is_absolute() && path.is_dir()).then_some(path)
}

#[cfg(not(target_os = "linux"))]
fn user_directory(_key: &str) -> Option<PathBuf> {
    None
}

fn standard_place(home: &Path, candidates: &[&str]) -> Option<PathBuf> {
    for candidate in candidates {
        let path = home.join(candidate);
        if path.is_dir() {
            return Some(path);
        }
    }
    let redirected = home.join("OneDrive");
    for candidate in candidates {
        let path = redirected.join(candidate);
        if path.is_dir() {
            return Some(path);
        }
    }
    None
}

pub(super) fn volumes() -> Vec<(&'static str, &'static str, PathBuf)> {
    let home = home();
    let locations = home
        .ancestors()
        .last()
        .into_iter()
        .map(|path| ("Root", "monitor", path.to_path_buf()))
        .collect::<Vec<_>>();
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let mut locations = locations;
    #[cfg(target_os = "linux")]
    for (name, icon, path) in [
        ("Media", "folder_open", "/media"),
        ("Mount points", "link", "/mnt"),
    ] {
        let path = PathBuf::from(path);
        if path.is_dir() {
            locations.push((name, icon, path));
        }
    }
    #[cfg(target_os = "macos")]
    {
        let path = PathBuf::from("/Volumes");
        if path.is_dir() {
            locations.push(("Volumes", "layers", path));
        }
    }
    #[cfg(target_os = "linux")]
    if let Some(user) = std::env::var_os("USER")
        .filter(|user| !user.is_empty())
        .or_else(|| home.file_name().map(std::ffi::OsStr::to_os_string))
    {
        let path = Path::new("/run/media").join(user);
        if path.is_dir() {
            locations.push(("Removable media", "arrow_up", path));
        }
    }
    locations
}

pub(super) enum Edit {
    NewFolder(String),
    Rename(PathBuf, String),
    Copy(PathBuf),
    Move(PathBuf),
    Trash(PathBuf),
    Extract(PathBuf),
}

impl Edit {
    pub(super) fn transfer_source(&self) -> Option<&Path> {
        match self {
            Self::Copy(path) | Self::Move(path) => Some(path),
            _ => None,
        }
    }

    pub(super) fn apply(
        self,
        folder: &Path,
        progress: &dyn Fn(u64) -> io::Result<()>,
        #[cfg(any(target_os = "linux", target_os = "macos", windows))] transfer: Option<
            &super::FileTransfer,
        >,
    ) -> io::Result<(
        bool,
        Option<String>,
        Option<crate::desktop_undo::FileUndoOp>,
    )> {
        match self {
            Self::NewFolder(name) => {
                let path = child(folder, &name)?;
                fs::create_dir(&path)?;
                Ok((
                    false,
                    None,
                    Some(crate::desktop_undo::FileUndoOp::CreateDir { path }),
                ))
            }
            Self::Rename(source, name) => {
                let destination = child(folder, &name)?;
                if source != destination {
                    rename_entry(&source, &destination)?;
                    return Ok((
                        false,
                        None,
                        Some(crate::desktop_undo::FileUndoOp::Rename {
                            from: source,
                            to: destination,
                        }),
                    ));
                }
                Ok((false, None, None))
            }
            Self::Copy(source) | Self::Move(source) if source.parent() == Some(folder) => {
                Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "The item is already in this folder",
                ))
            }
            Self::Copy(source) => {
                let destination = paste_destination(folder, &source)?;
                copy_entry(&source, &destination, progress)?;
                Ok((false, None, None))
            }
            Self::Move(source) => {
                let destination = paste_destination(folder, &source)?;
                let warning = move_entry(&source, &destination, progress)?;
                #[cfg(any(target_os = "linux", target_os = "macos", windows))]
                let warning = warning.map(|(message, record)| {
                    if let Some(transfer) = transfer {
                        transfer
                            .recovery
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push(record);
                    }
                    message
                });
                Ok((
                    true,
                    warning,
                    Some(crate::desktop_undo::FileUndoOp::Move {
                        from: source,
                        to: destination,
                    }),
                ))
            }
            Self::Trash(source) => {
                move_to_system_trash(&source)?;
                Ok((
                    false,
                    None,
                    Some(crate::desktop_undo::FileUndoOp::Trash {
                        original_path: source,
                    }),
                ))
            }
            Self::Extract(archive) => {
                extract_archive(&archive, folder)?;
                Ok((false, None, None))
            }
        }
    }
}

fn system_tool(name: &str) -> Option<PathBuf> {
    ["/usr/bin", "/bin"]
        .into_iter()
        .map(|dir| Path::new(dir).join(name))
        .find(|path| path.is_file())
}

fn archive_decoder(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_str()?.to_ascii_lowercase();
    let program = if name.ends_with(".zip") {
        "unzip"
    } else if [".7z", ".rar"].iter().any(|suffix| name.ends_with(suffix)) {
        "7z"
    } else if [
        ".tar",
        ".tar.gz",
        ".tar.bz2",
        ".tar.xz",
        ".tar.zst",
        ".tar.lz",
        ".tar.lzma",
        ".tgz",
        ".tbz2",
        ".txz",
    ]
    .iter()
    .any(|suffix| name.ends_with(suffix))
    {
        "tar"
    } else {
        return None;
    };
    system_tool(program)
}

pub(super) fn is_archive(path: &Path) -> bool {
    cfg!(target_os = "linux") && system_tool("bwrap").is_some() && archive_decoder(path).is_some()
}

fn extract_archive(archive: &Path, folder: &Path) -> io::Result<()> {
    let unsupported = || {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "Isolated extraction is unavailable for this archive",
        )
    };
    if !cfg!(target_os = "linux") {
        return Err(unsupported());
    }
    let sandbox = system_tool("bwrap").ok_or_else(unsupported)?;
    let decoder = archive_decoder(archive).ok_or_else(unsupported)?;
    let archive_file = local_file::open_read(archive)?;
    if !archive_file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Not a regular file",
        ));
    }
    let destination = folder.join(archive_stem(archive));
    if fs::symlink_metadata(&destination).is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "An item with this name already exists",
        ));
    }
    let staging = tempfile::tempdir_in(folder)?;
    let content = staging.path().join("entry");
    fs::create_dir(&content)?;
    let mut command = std::process::Command::new(sandbox);
    command.args([
        "--unshare-all",
        "--die-with-parent",
        "--clearenv",
        "--setenv",
        "PATH",
        "/usr/bin:/bin",
    ]);
    for dir in ["/usr", "/bin", "/lib", "/lib64"] {
        command.args(["--ro-bind-try", dir, dir]);
    }
    command
        .args([
            "--dev",
            "/dev",
            "--proc",
            "/proc",
            "--tmpfs",
            "/tmp",
            "--ro-bind",
            "/proc/self/fd/0",
            "/archive",
            "--bind",
        ])
        .arg(&content)
        .args(["/out", "--chdir", "/out", "--"])
        .arg(&decoder)
        .stdin(archive_file);
    match decoder.file_name().and_then(|name| name.to_str()) {
        Some("unzip") => command.args(["-q", "/archive", "-d", "/out"]),
        Some("7z") => command.args(["x", "-y", "-o/out", "/archive"]),
        _ => command.args(["-xf", "/archive", "-C", "/out"]),
    };
    run(&mut command)?;
    let mut entries = fs::read_dir(&content)?.collect::<Result<Vec<_>, _>>()?;
    let source = if entries.len() == 1 && entries[0].file_type()?.is_dir() {
        entries.remove(0).path()
    } else {
        content
    };
    rename_entry(&source, &destination)
}

fn archive_stem(path: &Path) -> String {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "archive".to_owned());
    let lower = name.to_ascii_lowercase();
    for suffix in [
        ".tar.gz",
        ".tar.bz2",
        ".tar.xz",
        ".tar.zst",
        ".tar.lz",
        ".tar.lzma",
        ".tgz",
        ".tbz2",
        ".txz",
        ".zip",
        ".tar",
        ".gz",
        ".bz2",
        ".xz",
        ".7z",
        ".rar",
        ".zst",
        ".lz",
        ".lzma",
        ".cab",
    ] {
        if lower.ends_with(suffix) {
            let stem = &name[..name.len() - suffix.len()];
            if !stem.is_empty() {
                return stem.to_owned();
            }
        }
    }
    name
}

pub(super) fn child(folder: &Path, name: &str) -> io::Result<PathBuf> {
    use std::path::Component;
    let name_path = Path::new(name);
    let mut parts = name_path.components();
    if let Some(Component::Normal(part)) = parts.next()
        && part == name_path.as_os_str()
        && parts.next().is_none()
    {
        return Ok(folder.join(part));
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        "Enter a single file or folder name",
    ))
}

fn paste_destination(folder: &Path, source: &Path) -> io::Result<PathBuf> {
    if folder.starts_with(source) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "A folder cannot be placed inside itself",
        ));
    }
    source
        .file_name()
        .map(|name| folder.join(name))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Missing file name"))
}

#[cfg(target_os = "linux")]
use super::desktop_file_transfer_linux::{copy as copy_entry, move_item as move_entry};

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn copy_entry(
    _source: &Path,
    _destination: &Path,
    _progress: &dyn Fn(u64) -> io::Result<()>,
) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Copy is unavailable",
    ))
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn move_entry(
    _source: &Path,
    _destination: &Path,
    _progress: &dyn Fn(u64) -> io::Result<()>,
) -> io::Result<Option<String>> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Move is unavailable",
    ))
}

#[cfg(target_os = "macos")]
use super::desktop_file_transfer_macos::{copy as copy_entry, move_item as move_entry};

#[cfg(windows)]
pub(super) use super::desktop_trash_windows::rename as rename_entry;
#[cfg(windows)]
use super::desktop_trash_windows::{copy as copy_entry, move_item as move_entry};

pub(super) const FILE_TRANSFER: bool = cfg!(any(target_os = "linux", target_os = "macos", windows));

pub(super) const ATOMIC_RENAME: bool = FILE_TRANSFER;

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn rename_entry(source: &Path, destination: &Path) -> io::Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    renameat_with(CWD, source, CWD, destination, RenameFlags::NOREPLACE).map_err(Into::into)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub(super) fn rename_entry(_source: &Path, _destination: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Atomic rename is unavailable",
    ))
}

pub(super) fn copy_package_entry(source: &Path, destination: &Path) -> io::Result<()> {
    copy_entry(source, destination, &|_| Ok(()))
}

pub(super) fn copy_into_folder(source: &Path, folder: &Path) -> io::Result<PathBuf> {
    let destination = paste_destination(folder, source)?;
    copy_entry(source, &destination, &|_| Ok(()))?;
    Ok(destination)
}

pub(super) fn move_without_overwrite(source: &Path, destination: &Path) -> io::Result<()> {
    if destination.symlink_metadata().is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!(
                "Cannot move because an item already exists at {}",
                destination.display()
            ),
        ));
    }
    let _ = move_entry(source, destination, &|_| Ok(()))?;
    Ok(())
}

pub(super) fn publish_library_folder(source: &Path, destination: &Path) -> io::Result<()> {
    rename_entry(source, destination)
}

pub(super) fn trash_verified_original(path: &Path, verified: &fs::File) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    return super::desktop_trash::trash_verified(path, verified);
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (path, verified);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "System Trash cannot guarantee the verified file identity on this platform",
        ))
    }
}

pub(super) fn move_to_system_trash(path: &Path) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    return super::desktop_trash::trash(path);
    #[cfg(target_os = "macos")]
    return super::desktop_file_transfer_macos::trash(path);
    #[cfg(windows)]
    return super::desktop_trash_windows::trash(path);
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = path;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "System trash is unavailable",
        ))
    }
}

fn run(command: &mut std::process::Command) -> io::Result<()> {
    super::desktop_command::command_output(command).map(|_| ())
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use super::*;

    #[test]
    fn rename_keeps_both_items_when_the_name_is_taken() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source");
        let other = root.path().join("other");
        fs::write(&source, b"source").unwrap();
        fs::write(&other, b"other").unwrap();

        let error = rename_entry(&source, &other).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&source).unwrap(), b"source");
        assert_eq!(fs::read(&other).unwrap(), b"other");

        let renamed = root.path().join("renamed");
        rename_entry(&source, &renamed).unwrap();
        assert!(!source.exists());
        assert_eq!(fs::read(&renamed).unwrap(), b"source");
    }
}
