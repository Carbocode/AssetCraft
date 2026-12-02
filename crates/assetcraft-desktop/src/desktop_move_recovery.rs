//! Linux cross-volume moves record their locations before vacating the source.
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, BufRead, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use rustix::fs::{FlockOperation, flock};
use serde::{Deserialize, Serialize};

pub(crate) fn registry() -> io::Result<PathBuf> {
    craft::settings::paths::data_dir("assetcraft")
        .map(|dir| dir.join("move-recovery"))
        .ok_or_else(|| io::Error::other("Move recovery storage unavailable"))
}

#[derive(Serialize, Deserialize)]
struct Locations {
    source: Vec<u8>,
    held: Vec<u8>,
    destination: Vec<u8>,
}

#[derive(Debug)]
pub(crate) struct MoveRecord {
    file: File,
    path: PathBuf,
}

impl MoveRecord {
    pub(super) fn create(
        dir: &Path,
        source: &Path,
        held: &Path,
        destination: &Path,
    ) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        let mut stage = tempfile::NamedTempFile::new_in(dir)?;
        flock(stage.as_file(), FlockOperation::LockExclusive)?;
        let locations = Locations {
            source: source.as_os_str().as_bytes().into(),
            held: held.as_os_str().as_bytes().into(),
            destination: destination.as_os_str().as_bytes().into(),
        };
        serde_json::to_writer(stage.as_file_mut(), &locations)?;
        writeln!(stage)?;
        stage.as_file().sync_all()?;
        let path = dir.join(format!("{}.jsonl", uuid::Uuid::new_v4()));
        let file = stage.persist_noclobber(&path)?;
        File::open(dir)?.sync_all()?;
        if let Some(parent) = dir.parent() {
            File::open(parent)?.sync_all()?;
        }
        Ok(Self { file, path })
    }

    pub(super) fn candidate(&mut self, device: u64, inode: u64) -> io::Result<()> {
        serde_json::to_writer(&mut self.file, &(device, inode))?;
        writeln!(self.file)?;
        self.file.sync_all()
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
    let file = File::open(path)?;
    match flock(&file, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => {}
        Err(rustix::io::Errno::AGAIN) => return Ok(None),
        Err(error) => return Err(error.into()),
    }
    let mut lines = io::BufReader::new(file).lines();
    let locations: Locations = serde_json::from_str(
        &lines
            .next()
            .transpose()?
            .ok_or(io::ErrorKind::UnexpectedEof)?,
    )?;
    let source = Path::new(OsStr::from_bytes(&locations.source));
    let held = Path::new(OsStr::from_bytes(&locations.held));
    let destination = Path::new(OsStr::from_bytes(&locations.destination));
    let candidate = lines
        .next()
        .transpose()?
        .and_then(|line| serde_json::from_str::<(u64, u64)>(&line).ok());
    let state = match destination.symlink_metadata() {
        Ok(meta) if candidate == Some((meta.dev(), meta.ino())) => {
            "Published copy found".to_owned()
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
