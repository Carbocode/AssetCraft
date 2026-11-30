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
    #[cfg(target_os = "linux")]
    {
        run(std::process::Command::new("gio").arg("open").arg(path))
    }
    #[cfg(not(target_os = "linux"))]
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
        if let Some(path) = user_directory(key).or_else(|| standard_place(&home, candidates)) {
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
                run(std::process::Command::new("gio").arg("trash").arg(source))?;
                Ok(false)
            }
            Self::Extract(archive) => {
                extract_archive(&archive, folder)?;
                Ok(false)
            }
        }
    }
}

pub(super) fn is_archive(path: &Path) -> bool {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    matches!(
        extension.as_str(),
        "zip"
            | "tar"
            | "gz"
            | "tgz"
            | "bz2"
            | "tbz2"
            | "xz"
            | "txz"
            | "7z"
            | "rar"
            | "zst"
            | "lz"
            | "lzma"
            | "cab"
    )
}

fn extract_archive(archive: &Path, folder: &Path) -> io::Result<()> {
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
    let extension = archive
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let mut errors = Vec::new();
    let mut attempt = |result: io::Result<()>| {
        if let Err(error) = result {
            errors.push(error.to_string());
            false
        } else {
            errors.clear();
            true
        }
    };
    let extracted = if extension == "zip" {
        attempt(run_quiet(
            "unzip",
            &[
                std::ffi::OsStr::new("-q"),
                archive.as_os_str(),
                std::ffi::OsStr::new("-d"),
                content.as_os_str(),
            ],
        )) || attempt(run_quiet(
            "tar",
            &[
                std::ffi::OsStr::new("-xf"),
                archive.as_os_str(),
                std::ffi::OsStr::new("-C"),
                content.as_os_str(),
            ],
        ))
    } else if matches!(extension.as_str(), "7z" | "rar") {
        attempt(run_quiet(
            "7z",
            &[
                std::ffi::OsStr::new("x"),
                std::ffi::OsStr::new("-y"),
                std::ffi::OsStr::new(&format!("-o{}", content.display())),
                archive.as_os_str(),
            ],
        ))
    } else {
        attempt(run_quiet(
            "tar",
            &[
                std::ffi::OsStr::new("-xf"),
                archive.as_os_str(),
                std::ffi::OsStr::new("-C"),
                content.as_os_str(),
            ],
        ))
    };
    if !extracted {
        return Err(io::Error::other(if errors.is_empty() {
            "Could not extract this archive".to_owned()
        } else {
            errors.join("; ")
        }));
    }
    let mut entries = fs::read_dir(&content)?.collect::<Result<Vec<_>, _>>()?;
    let source = if entries.len() == 1 && entries[0].path().is_dir() {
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
        ".tar.gz", ".tar.bz2", ".tar.xz", ".tgz", ".tbz2", ".txz", ".zip", ".tar", ".gz", ".bz2",
        ".xz", ".7z", ".rar", ".zst", ".lz", ".lzma", ".cab",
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

fn run_quiet(program: &str, args: &[&std::ffi::OsStr]) -> io::Result<()> {
    let output = std::process::Command::new(program).args(args).output()?;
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

fn child(folder: &Path, name: &str) -> io::Result<PathBuf> {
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

fn rename_entry(source: &Path, destination: &Path) -> io::Result<()> {
    if fs::symlink_metadata(destination).is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "An item with this name already exists",
        ));
    }
    fs::rename(source, destination)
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

#[cfg(test)]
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
