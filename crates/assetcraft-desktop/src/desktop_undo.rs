use crate::desktop_files;
use assetcraft::{Catalog, Error, MetadataEdit};
use std::collections::VecDeque;
use std::fs;
use std::io;
use std::path::PathBuf;
use uuid::Uuid;

/// Maximum number of Undo/Redo entries retained per workspace stack.
pub(crate) const MAX_UNDO_HISTORY: usize = 100;

/// Generic bounded Undo/Redo stack.
#[derive(Clone, Debug)]
pub(crate) struct UndoStack<T> {
    undo: VecDeque<T>,
    redo: Vec<T>,
    capacity: usize,
}

impl<T> Default for UndoStack<T> {
    fn default() -> Self {
        Self::new(MAX_UNDO_HISTORY)
    }
}

impl<T> UndoStack<T> {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            undo: VecDeque::new(),
            redo: Vec::new(),
            capacity: capacity.max(1),
        }
    }

    pub(crate) fn push(&mut self, entry: T) {
        self.redo.clear();
        if self.undo.len() >= self.capacity {
            self.undo.pop_front();
        }
        self.undo.push_back(entry);
    }

    pub(crate) fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
    }

    pub(crate) fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub(crate) fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub(crate) fn peek_undo(&self) -> Option<&T> {
        self.undo.back()
    }

    pub(crate) fn peek_redo(&self) -> Option<&T> {
        self.redo.last()
    }

    pub(crate) fn pop_undo(&mut self) -> Option<T> {
        self.undo.pop_back()
    }

    pub(crate) fn pop_redo(&mut self) -> Option<T> {
        self.redo.pop()
    }

    pub(crate) fn push_redo(&mut self, entry: T) {
        if self.redo.len() >= self.capacity {
            self.redo.remove(0);
        }
        self.redo.push(entry);
    }

    pub(crate) fn push_undo_without_clearing_redo(&mut self, entry: T) {
        if self.undo.len() >= self.capacity {
            self.undo.pop_front();
        }
        self.undo.push_back(entry);
    }
}

// ---------------------------------------------------------------------------
// Library Workspace Undo/Redo
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LibraryCatalogStep {
    SetFavorite {
        id: Uuid,
        value: bool,
    },
    SetTrashed {
        id: Uuid,
        value: bool,
    },
    EditMetadata {
        assets: Vec<Uuid>,
        edit: MetadataEdit,
    },
    MoveCategory {
        id: Uuid,
        parent: Option<Uuid>,
        position: usize,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LibraryUndoEntry {
    pub(crate) label: String,
    pub(crate) undo: Vec<LibraryCatalogStep>,
    pub(crate) redo: Vec<LibraryCatalogStep>,
}

pub(crate) type LibraryUndoStack = UndoStack<LibraryUndoEntry>;

/// Applies a sequence of reversible catalog steps to an already-open `Catalog`.
/// Works identically on both `LibraryKind::Linked` and `LibraryKind::Managed`.
pub(crate) async fn apply_library_steps(
    catalog: &mut Catalog,
    steps: &[LibraryCatalogStep],
) -> Result<(), Error> {
    for step in steps {
        match step {
            LibraryCatalogStep::SetFavorite { id, value } => {
                catalog.set_favorite(*id, *value).await?;
            }
            LibraryCatalogStep::SetTrashed { id, value } => {
                catalog.set_trashed(*id, *value).await?;
            }
            LibraryCatalogStep::EditMetadata { assets, edit } => {
                if !assets.is_empty() {
                    catalog.edit_metadata(assets, edit).await?;
                }
            }
            LibraryCatalogStep::MoveCategory {
                id,
                parent,
                position,
            } => {
                catalog.move_category(*id, *parent, Some(*position)).await?;
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// File Manager Workspace Undo/Redo
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FileUndoOp {
    /// Renamed `from` -> `to`.
    /// Undo renames `to` -> `from`; redo renames `from` -> `to`.
    Rename { from: PathBuf, to: PathBuf },
    /// Moved `from` -> `to`.
    /// Undo moves `to` -> `from`; redo moves `from` -> `to`.
    Move { from: PathBuf, to: PathBuf },
    /// Created an empty folder at `path`.
    /// Undo removes it ONLY if it is still an empty directory; redo recreates it if absent.
    CreateDir { path: PathBuf },
    /// Moved `original_path` to the system Trash.
    /// Undo restores it from the system Trash (on Linux/Windows) if `original_path` is absent;
    /// redo moves `original_path` back to system Trash.
    Trash { original_path: PathBuf },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileUndoEntry {
    pub(crate) label: String,
    pub(crate) ops: Vec<FileUndoOp>,
}

impl FileUndoEntry {
    pub(crate) fn affected_paths(&self) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        for op in &self.ops {
            match op {
                FileUndoOp::Rename { from, to } | FileUndoOp::Move { from, to } => {
                    paths.push(from.clone());
                    paths.push(to.clone());
                }
                FileUndoOp::CreateDir { path } => paths.push(path.clone()),
                FileUndoOp::Trash { original_path } => paths.push(original_path.clone()),
            }
        }
        paths
    }
}

pub(crate) type FileUndoStack = UndoStack<FileUndoEntry>;

/// Executes a `FileUndoEntry` in undo or redo direction with strict conflict
/// checks so existing files/folders are never overwritten silently and
/// non-empty folders are never deleted.
pub(crate) fn apply_file_history(entry: &FileUndoEntry, is_undo: bool) -> io::Result<()> {
    if is_undo {
        for op in entry.ops.iter().rev() {
            apply_single_file_op(op, true)?;
        }
    } else {
        for op in &entry.ops {
            apply_single_file_op(op, false)?;
        }
    }
    Ok(())
}

fn apply_single_file_op(op: &FileUndoOp, is_undo: bool) -> io::Result<()> {
    match op {
        FileUndoOp::Rename { from, to } => {
            let (src, dst) = if is_undo { (to, from) } else { (from, to) };
            ensure_source_exists_and_dest_free(src, dst)?;
            desktop_files::rename_entry(src, dst)
        }
        FileUndoOp::Move { from, to } => {
            let (src, dst) = if is_undo { (to, from) } else { (from, to) };
            ensure_source_exists_and_dest_free(src, dst)?;
            let parent = dst.parent().ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("Destination has no parent folder: {}", dst.display()),
                )
            })?;
            if !parent.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("Destination folder no longer exists: {}", parent.display()),
                ));
            }
            desktop_files::move_without_overwrite(src, dst)
        }
        FileUndoOp::CreateDir { path } => {
            if is_undo {
                let meta = path.symlink_metadata().map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::NotFound,
                        format!("Folder no longer exists: {}", path.display()),
                    )
                })?;
                if !meta.is_dir() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("Path is no longer a folder: {}", path.display()),
                    ));
                }
                if fs::read_dir(path)?.next().is_some() {
                    return Err(io::Error::new(
                        io::ErrorKind::DirectoryNotEmpty,
                        format!(
                            "Cannot undo folder creation because '{}' is not empty",
                            path.display()
                        ),
                    ));
                }
                fs::remove_dir(path)
            } else {
                if path.symlink_metadata().is_ok() {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        format!("An item already exists at {}", path.display()),
                    ));
                }
                fs::create_dir(path)
            }
        }
        FileUndoOp::Trash { original_path } => {
            if is_undo {
                restore_from_system_trash_by_path(original_path)
            } else {
                if original_path.symlink_metadata().is_err() {
                    return Err(io::Error::new(
                        io::ErrorKind::NotFound,
                        format!("Item no longer exists: {}", original_path.display()),
                    ));
                }
                desktop_files::move_to_system_trash(original_path)
            }
        }
    }
}

fn ensure_source_exists_and_dest_free(
    src: &std::path::Path,
    dst: &std::path::Path,
) -> io::Result<()> {
    if src.symlink_metadata().is_err() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("Source item no longer exists: {}", src.display()),
        ));
    }
    if dst.symlink_metadata().is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!(
                "Cannot complete because an item already exists at {}",
                dst.display()
            ),
        ));
    }
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
fn restore_from_system_trash_by_path(original_path: &std::path::Path) -> io::Result<()> {
    if original_path.symlink_metadata().is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!(
                "Cannot restore because an item already exists at {}",
                original_path.display()
            ),
        ));
    }
    let listing = crate::desktop_trash::read()?;
    let candidate = listing
        .entries
        .into_iter()
        .filter_map(|entry| entry.restore)
        .find(|item| item.destination == original_path);
    let Some(item) = candidate else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "Could not find '{}' in the system Trash to restore",
                original_path.display()
            ),
        ));
    };
    let _ = crate::desktop_trash::restore(&item)?;
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn restore_from_system_trash_by_path(_original_path: &std::path::Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Restoring from the system Trash via Undo is not supported on this platform",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn undo_stack_respects_capacity_and_clears_redo_on_new_push() {
        let mut stack = UndoStack::new(2);
        stack.push(1);
        stack.push(2);
        stack.push(3);
        assert_eq!(stack.pop_undo(), Some(3));
        stack.push_redo(3);
        assert!(stack.can_redo());
        assert_eq!(stack.pop_undo(), Some(2));
        assert_eq!(stack.pop_undo(), None);
        stack.push(4);
        assert!(!stack.can_redo());
    }

    #[test]
    fn file_undo_rename_and_move_refuse_silent_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.txt");
        let b = dir.path().join("b.txt");
        fs::write(&a, b"hello").unwrap();
        fs::rename(&a, &b).unwrap();

        let rename_entry = FileUndoEntry {
            label: "Rename".to_owned(),
            ops: vec![FileUndoOp::Rename {
                from: a.clone(),
                to: b.clone(),
            }],
        };

        // Create a conflicting file at `a` -> undo must fail cleanly without overwriting `a`!
        fs::write(&a, b"conflict").unwrap();
        let err = apply_file_history(&rename_entry, true).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&a).unwrap(), b"conflict");
        assert_eq!(fs::read(&b).unwrap(), b"hello");

        // Remove conflict -> undo succeeds, redo succeeds.
        fs::remove_file(&a).unwrap();
        apply_file_history(&rename_entry, true).unwrap();
        assert!(a.is_file());
        assert!(!b.exists());
        apply_file_history(&rename_entry, false).unwrap();
        assert!(b.is_file());
        assert!(!a.exists());
    }

    #[test]
    fn file_undo_create_dir_refuses_non_empty_folder() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("new-folder");
        fs::create_dir(&sub).unwrap();
        fs::write(sub.join("keep.txt"), b"important").unwrap();

        let entry = FileUndoEntry {
            label: "New folder".to_owned(),
            ops: vec![FileUndoOp::CreateDir { path: sub.clone() }],
        };
        let err = apply_file_history(&entry, true).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::DirectoryNotEmpty);
        assert!(sub.join("keep.txt").is_file());

        // Once empty, undo removes it and redo recreates it.
        fs::remove_file(sub.join("keep.txt")).unwrap();
        apply_file_history(&entry, true).unwrap();
        assert!(!sub.exists());
        apply_file_history(&entry, false).unwrap();
        assert!(sub.is_dir());
    }
}
