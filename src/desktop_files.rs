use assetcraft::{Format, local_file};
use craft::browse::thumbs::FileStat;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

pub(super) struct FileEntry {
    pub(super) path: PathBuf,
    pub(super) name: String,
    pub(super) directory: bool,
    pub(super) stat: Option<FileStat>,
    pub(super) created: Option<std::time::SystemTime>,
}

pub(super) struct Directory {
    pub(super) path: PathBuf,
    pub(super) entries: Vec<FileEntry>,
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
        Ok(Self { path, entries })
    }
}

pub(super) fn home() -> PathBuf {
    std::env::home_dir()
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from(std::path::MAIN_SEPARATOR_STR))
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

pub(super) fn open_folder(path: &Path) -> io::Result<()> {
    if !fs::metadata(path)?.is_dir() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Not a folder"));
    }
    open_path(path)
}

fn open_path(path: &Path) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        run(std::process::Command::new("gio").arg("open").arg(path))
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
        .take(craft::sniff::HEAD as u64)
        .read_to_end(&mut bytes)?;
    if let Some(format) = Format::detect(path, &bytes) {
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
        ("Music", "MUSIC", &["Music"], "play"),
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
    let mut locations = home
        .ancestors()
        .last()
        .into_iter()
        .map(|path| ("Root", "folder", path.to_path_buf()))
        .collect::<Vec<_>>();
    for (name, path) in [
        ("Media", "/media"),
        ("Mount points", "/mnt"),
        ("Volumes", "/Volumes"),
    ] {
        let path = PathBuf::from(path);
        if path.is_dir() {
            locations.push((name, "folder", path));
        }
    }
    if cfg!(target_os = "linux")
        && let Some(user) = home.file_name()
    {
        let path = Path::new("/run/media").join(user);
        if path.is_dir() {
            locations.push(("Removable media", "folder", path));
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
    pub(super) fn apply(self, folder: &Path) -> io::Result<bool> {
        match self {
            Self::NewFolder(name) => fs::create_dir(child(folder, &name)?).map(|()| false),
            Self::Rename(source, name) => {
                let destination = child(folder, &name)?;
                if source != destination {
                    rename_entry(&source, &destination)?;
                }
                Ok(false)
            }
            Self::Copy(source) | Self::Move(source) if source.parent() == Some(folder) => {
                Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "The item is already in this folder",
                ))
            }
            Self::Copy(source) => {
                let destination = paste_destination(folder, &source)?;
                // Copy into a private directory on the target filesystem, then publish
                // the complete entry without merging with an existing directory.
                let staging = tempfile::tempdir_in(folder)?;
                let copy = staging.path().join("entry");
                run(std::process::Command::new("cp")
                    .args(["-a", "-T"])
                    .arg(source)
                    .arg(&copy))?;
                move_entry(&copy, &destination)?;
                Ok(false)
            }
            Self::Move(source) => {
                let destination = paste_destination(folder, &source)?;
                move_entry(&source, &destination)?;
                Ok(true)
            }
            Self::Trash(source) => {
                move_to_system_trash(&source)?;
                Ok(false)
            }
            Self::Extract(archive) => {
                extract_archive(&archive, folder)?;
                Ok(false)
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

fn move_entry(source: &Path, destination: &Path) -> io::Result<()> {
    run(std::process::Command::new("mv")
        .args(["-T", "--update=none-fail"])
        .arg(source)
        .arg(destination))
}

pub(super) const ATOMIC_RENAME: bool = cfg!(any(target_os = "linux", target_os = "macos"));

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn rename_entry(source: &Path, destination: &Path) -> io::Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    renameat_with(CWD, source, CWD, destination, RenameFlags::NOREPLACE).map_err(Into::into)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn rename_entry(_source: &Path, _destination: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Atomic rename is unavailable",
    ))
}

pub(super) fn publish_library_folder(source: &Path, destination: &Path) -> io::Result<()> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    return rename_entry(source, destination);
    #[cfg(windows)]
    {
        if destination.symlink_metadata().is_ok() {
            return Err(io::Error::from(io::ErrorKind::AlreadyExists));
        }
        // Windows cannot replace an existing destination directory with std::fs::rename.
        fs::rename(source, destination)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    rename_entry(source, destination)
}

pub(super) fn move_to_system_trash(path: &Path) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    return run(std::process::Command::new("gio")
        .args(["trash", "--"])
        .arg(path));
    #[cfg(target_os = "macos")]
    return run(std::process::Command::new("/usr/bin/osascript")
        .args([
            "-l",
            "JavaScript",
            "-e",
            r#"ObjC.import("Foundation");
function run(args) {
    const url = $.NSURL.fileURLWithPath(args[0]);
    if (!$.NSFileManager.defaultManager.trashItemAtURLResultingItemURLError(url, null, null)) {
        throw Error("Could not move the library to system Trash");
    }
}"#,
        ])
        .arg(path));
    #[cfg(windows)]
    {
        let path = windows_shell_path(path)?;
        win_desktop_utils::move_to_recycle_bin(&path).map_err(io::Error::other)?;
        match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
            Ok(_) => Err(io::Error::other(
                "Windows did not move the item to the Recycle Bin",
            )),
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = path;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "System trash is unavailable",
        ))
    }
}

#[cfg(windows)]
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
    if shell_path.canonicalize()? != path.canonicalize()? {
        return Err(io::Error::other(
            "Windows Shell cannot safely address this path",
        ));
    }
    Ok(shell_path)
}

fn run(command: &mut std::process::Command) -> io::Result<()> {
    let output = command.output()?;
    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        Err(io::Error::other(if stderr.trim().is_empty() {
            output.status.to_string()
        } else {
            stderr.trim().to_owned()
        }))
    }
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
