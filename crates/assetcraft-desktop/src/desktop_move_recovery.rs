//! Cross-volume moves record their locations before vacating the source.
use std::ffi::OsStr;
#[cfg(windows)]
use std::fs::TryLockError;
use std::fs::{self, File};
use std::io::{self, BufRead, Write};
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
#[cfg(windows)]
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use craft::atomic::{AtomicFs, RealFs};
#[cfg(unix)]
use rustix::fs::{FlockOperation, flock};
use serde::{Deserialize, Serialize};

pub(crate) fn registry() -> io::Result<PathBuf> {
    craft::settings::paths::data_dir("assetcraft")
        .map(|dir| dir.join("move-recovery"))
        .ok_or_else(|| io::Error::other("Move recovery storage unavailable"))
}

#[cfg(unix)]
type EncodedPath = Vec<u8>;
#[cfg(windows)]
type EncodedPath = Vec<u16>;

#[cfg(unix)]
fn encode_path(path: &Path) -> EncodedPath {
    path.as_os_str().as_bytes().into()
}

#[cfg(windows)]
fn encode_path(path: &Path) -> EncodedPath {
    path.as_os_str().encode_wide().collect()
}

#[cfg(unix)]
fn decode_path(encoded: &[u8]) -> PathBuf {
    Path::new(OsStr::from_bytes(encoded)).to_path_buf()
}

#[cfg(windows)]
fn decode_path(encoded: &[u16]) -> PathBuf {
    PathBuf::from(std::ffi::OsString::from_wide(encoded))
}

#[derive(Serialize, Deserialize)]
struct Locations {
    source: EncodedPath,
    held: EncodedPath,
    destination: EncodedPath,
}

#[derive(Debug)]
pub(crate) struct MoveRecord {
    #[cfg_attr(
        windows,
        expect(dead_code, reason = "Keeps the exclusive file lock alive until drop")
    )]
    file: File,
    path: PathBuf,
}

impl MoveRecord {
    pub(crate) fn create(
        dir: &Path,
        source: &Path,
        held: &Path,
        destination: &Path,
    ) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        let mut stage = tempfile::NamedTempFile::new_in(dir)?;
        #[cfg(unix)]
        flock(stage.as_file(), FlockOperation::LockExclusive)?;
        #[cfg(windows)]
        stage.as_file().lock()?;
        let locations = Locations {
            source: encode_path(source),
            held: encode_path(held),
            destination: encode_path(destination),
        };
        serde_json::to_writer(stage.as_file_mut(), &locations)?;
        writeln!(stage)?;
        RealFs.sync(stage.as_file())?;
        let path = dir.join(format!("{}.jsonl", uuid::Uuid::new_v4()));
        let file = stage.persist_noclobber(&path)?;
        let synced = (|| -> io::Result<()> {
            RealFs.sync_dir(dir)?;
            if let Some(parent) = dir.parent() {
                RealFs.sync_dir(parent)?;
            }
            Ok(())
        })();
        if let Err(error) = synced {
            drop(file);
            let _ = fs::remove_file(&path);
            return Err(error);
        }
        Ok(Self { file, path })
    }

    #[cfg(unix)]
    pub(crate) fn candidate(&mut self, device: u64, inode: u64) -> io::Result<()> {
        serde_json::to_writer(&mut self.file, &(device, inode))?;
        writeln!(self.file)?;
        RealFs.sync(&self.file)
    }

    pub(crate) fn discard(self) {
        let _ = fs::remove_file(self.path);
    }
}

pub(crate) struct RecoveryNotice {
    pub(crate) message: String,
    records: Vec<PathBuf>,
}

impl RecoveryNotice {
    pub(crate) fn acknowledge(self) -> io::Result<()> {
        for record in self.records {
            fs::remove_file(record)?;
        }
        Ok(())
    }
}

fn describe(path: &Path) -> io::Result<Option<String>> {
    #[cfg(unix)]
    let file = {
        let file = File::open(path)?;
        match flock(&file, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => file,
            Err(rustix::io::Errno::AGAIN) => return Ok(None),
            Err(error) => return Err(error.into()),
        }
    };
    #[cfg(windows)]
    let file = {
        let file = fs::OpenOptions::new().read(true).write(true).open(path)?;
        match file.try_lock() {
            Ok(()) => file,
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Error(error)) => return Err(error),
        }
    };
    let mut lines = io::BufReader::new(file).lines();
    let locations: Locations = serde_json::from_str(
        &lines
            .next()
            .transpose()?
            .ok_or(io::ErrorKind::UnexpectedEof)?,
    )?;
    let source = decode_path(&locations.source);
    let held = decode_path(&locations.held);
    let destination = decode_path(&locations.destination);
    #[cfg(unix)]
    let candidate = lines
        .next()
        .transpose()?
        .and_then(|line| serde_json::from_str::<(u64, u64)>(&line).ok());
    let state = match destination.symlink_metadata() {
        #[cfg(unix)]
        Ok(meta) if candidate == Some((meta.dev(), meta.ino())) => {
            "Published item found".to_owned()
        }
        Ok(_) => "Destination exists. Publication could not be verified".to_owned(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => "Destination not found".to_owned(),
        Err(e) => format!("Could not inspect destination: {e}"),
    };
    let held_state = match held.symlink_metadata() {
        Ok(_) => "Retained item found".to_owned(),
        Err(e) => format!("Could not locate retained item: {e}"),
    };
    Ok(Some(format!(
        "Source: {}\n{held_state}: {}\n{state}: {}",
        source.display(),
        held.display(),
        destination.display()
    )))
}

pub(crate) fn read(dir: &Path) -> io::Result<Option<RecoveryNotice>> {
    let entries = match fs::read_dir(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        other => other?,
    };
    let mut messages = Vec::new();
    let mut records = Vec::new();
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if path.extension() != Some(OsStr::new("jsonl")) || !entry.file_type()?.is_file() {
            continue;
        }
        match describe(&path) {
            Ok(Some(message)) => {
                messages.push(message);
                records.push(path);
            }
            Ok(None) => {}
            Err(e) => messages.push(format!("Could not read {}: {e}", path.display())),
        }
    }
    Ok((!messages.is_empty()).then(|| RecoveryNotice {
        message: messages.join("\n\n"),
        records,
    }))
}
