//! Files and lossless path storage for the platform running AssetCraft.

use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io;
#[cfg(unix)]
use std::os::unix::{ffi::OsStrExt, ffi::OsStringExt, fs::OpenOptionsExt};
#[cfg(windows)]
use std::os::windows::{ffi::OsStrExt, ffi::OsStringExt, fs::OpenOptionsExt};
use std::path::{Path, PathBuf};

/// Store native path bytes. Unix bytes match the public version 6 catalog format.
pub fn encode_path(path: &Path) -> Vec<u8> {
    #[cfg(unix)]
    {
        path.as_os_str().as_bytes().to_vec()
    }
    #[cfg(windows)]
    {
        path.as_os_str()
            .encode_wide()
            .flat_map(u16::to_le_bytes)
            .collect()
    }
}

/// Read a native absolute path, rejecting embedded nulls before filesystem access.
pub fn decode_path(bytes: Vec<u8>) -> Option<PathBuf> {
    #[cfg(unix)]
    let path = {
        if bytes.contains(&0) {
            return None;
        }
        PathBuf::from(OsString::from_vec(bytes))
    };
    #[cfg(windows)]
    let path = {
        let (pairs, remainder) = bytes.as_chunks::<2>();
        let units: Vec<_> = pairs.iter().copied().map(u16::from_le_bytes).collect();
        if !remainder.is_empty() || units.contains(&0) {
            return None;
        }
        PathBuf::from(OsString::from_wide(&units))
    };
    path.is_absolute().then_some(path)
}

/// Open an original so its type can be checked before reading any content.
pub fn open_read(path: &Path) -> io::Result<File> {
    read_options_shared(false).open(path)
}

pub(super) fn open_catalog_header(path: &Path) -> io::Result<File> {
    // Allow existing SQLite connections to keep their writable handles open.
    read_options_shared(true).open(path)
}

pub(crate) fn cap_read_options() -> cap_primitives::fs::OpenOptions {
    cap_read_options_shared(false)
}

pub(crate) fn cap_catalog_header_options() -> cap_primitives::fs::OpenOptions {
    cap_read_options_shared(true)
}

fn cap_read_options_shared(allow_write: bool) -> cap_primitives::fs::OpenOptions {
    use cap_primitives::fs::OpenOptionsExt as _;
    let mut options = cap_primitives::fs::OpenOptions::new();
    options.read(true);
    #[cfg(all(
        target_os = "linux",
        any(
            target_arch = "x86",
            target_arch = "x86_64",
            target_arch = "arm",
            target_arch = "aarch64",
            target_arch = "riscv32",
            target_arch = "riscv64",
            target_arch = "powerpc",
            target_arch = "powerpc64",
            target_arch = "s390x",
            target_arch = "loongarch64",
        )
    ))]
    options.custom_flags(0o4000);
    #[cfg(any(
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
    ))]
    options.custom_flags(0x0004);
    #[cfg(windows)]
    {
        let mode = if allow_write {
            0x0000_0001 | 0x0000_0002
        } else {
            0x0000_0001
        };
        options.share_mode(mode);
    }
    #[cfg(not(windows))]
    let _ = allow_write;
    options
}

fn read_options_shared(allow_write: bool) -> OpenOptions {
    let mut options = OpenOptions::new();
    options.read(true);
    // O_NONBLOCK lets us inspect a file replaced with a FIFO without waiting for a writer.
    #[cfg(all(
        target_os = "linux",
        any(
            target_arch = "x86",
            target_arch = "x86_64",
            target_arch = "arm",
            target_arch = "aarch64",
            target_arch = "riscv32",
            target_arch = "riscv64",
            target_arch = "powerpc",
            target_arch = "powerpc64",
            target_arch = "s390x",
            target_arch = "loongarch64",
        )
    ))]
    options.custom_flags(0o4000);
    #[cfg(any(
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
    ))]
    options.custom_flags(0x0004);
    #[cfg(windows)]
    {
        // FILE_SHARE_READ prevents writes and replacement while the original is open;
        // catalog header probes also allow FILE_SHARE_WRITE for open SQLite handles.
        let mode = if allow_write {
            0x0000_0001 | 0x0000_0002
        } else {
            0x0000_0001
        };
        options.share_mode(mode);
    }
    #[cfg(not(windows))]
    let _ = allow_write;
    options
}

/// Join a slash-separated relative path onto `root` component by component so
/// Windows verbatim (`\\?\`) roots never receive raw forward slashes.
pub(crate) fn join_slash_path(root: &Path, relative: &str) -> PathBuf {
    let mut path = root.to_path_buf();
    for part in relative.split('/').filter(|part| !part.is_empty()) {
        path.push(part);
    }
    path
}

/// Canonicalize `path` when it exists, or canonicalize its longest existing
/// ancestor and re-append the remaining suffix. Keeps Windows `\\?\` prefixes
/// and Unix symlinked ancestors aligned with stored canonical catalog paths.
pub(crate) fn normalize_prefix(path: &Path) -> PathBuf {
    if let Ok(canonical) = path.canonicalize() {
        return canonical;
    }
    let mut suffix = Vec::new();
    let mut cursor = path;
    while let Some(parent) = cursor.parent() {
        if let Some(name) = cursor.file_name() {
            suffix.push(name.to_os_string());
        } else {
            break;
        }
        if let Ok(mut canonical) = parent.canonicalize() {
            for part in suffix.into_iter().rev() {
                canonical.push(part);
            }
            return canonical;
        }
        cursor = parent;
    }
    path.to_path_buf()
}
