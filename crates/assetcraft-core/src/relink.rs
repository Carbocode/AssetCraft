use crate::{Catalog, Error, ensure_same_file, local_file, read_asset, resolve_file};
use sha2::{Digest, Sha256};
use sqlx::{Connection, Row};
use std::collections::HashSet;
#[cfg(windows)]
use std::fs::File;
use std::fs::Metadata;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Debug)]
pub struct RelinkIssue {
    pub relative_path: PathBuf,
    pub reason: Error,
}

#[derive(Debug)]
pub struct RelinkPlan {
    library: Uuid,
    destination: PathBuf,
    changes: Vec<RelinkChange>,
    issues: Vec<RelinkIssue>,
}

impl RelinkPlan {
    pub fn verified_count(&self) -> usize {
        self.changes.len()
    }

    pub fn issues(&self) -> &[RelinkIssue] {
        &self.issues
    }

    pub fn destination(&self) -> &Path {
        &self.destination
    }
}

#[derive(Debug)]
struct RelinkChange {
    id: Uuid,
    old_path: PathBuf,
    relative_path: PathBuf,
    new_path: PathBuf,
    digest: [u8; 32],
}

struct VerifiedPath {
    path: PathBuf,
    metadata: Metadata,
    #[cfg(windows)]
    _handle: File,
}

impl Catalog {
    /// Check matching relative paths against the fingerprints recorded at import.
    pub async fn plan_relink(
        &mut self,
        source: &Path,
        destination: &Path,
    ) -> Result<RelinkPlan, Error> {
        if self.managed_root.is_some() {
            return Err(Error::Relink(
                "Only linked libraries can relink external originals".into(),
            ));
        }
        if !source.is_absolute() {
            return Err(Error::Relink(
                "Choose an absolute original folder path".into(),
            ));
        }
        let normalized_source = local_file::normalize_prefix(source);
        let source = normalized_source.as_path();
        let destination = destination.canonicalize()?;
        if !destination.is_dir() || destination == source {
            return Err(Error::Relink(
                "Choose a different destination folder".into(),
            ));
        }
        let mut snapshot = self.db.begin().await?;
        crate::managed::ensure_kind(&mut snapshot, crate::LibraryKind::Linked).await?;
        let rows = sqlx::query("SELECT * FROM asset ORDER BY path")
            .fetch_all(&mut *snapshot)
            .await?;
        snapshot.commit().await?;
        let mut occupied = HashSet::with_capacity(rows.len());
        let mut assets = Vec::new();
        let destination_is_subfolder = strip_folder_prefix(&destination, source).is_some();
        for row in rows {
            let path = local_file::decode_path(row.try_get("path")?)
                .ok_or(Error::InvalidRecord("path"))?;
            if strip_folder_prefix(&path, source)
                .is_some_and(|relative| !relative.as_os_str().is_empty())
                && !(destination_is_subfolder && strip_folder_prefix(&path, &destination).is_some())
            {
                assets.push(read_asset(&row, None)?);
            }
            occupied.insert(path);
        }
        if assets.is_empty() {
            return Err(Error::Relink(
                "No catalog assets remain under that folder".into(),
            ));
        }
        let mut plan = RelinkPlan {
            library: self.library().id,
            destination,
            changes: Vec::new(),
            issues: Vec::new(),
        };
        for asset in assets {
            let relative_path = strip_folder_prefix(&asset.path, source)
                .ok_or(Error::InvalidRecord("asset path"))?;
            let result = verified_path(&plan.destination, &relative_path, asset.sha256_at_import)
                .and_then(|VerifiedPath { path, .. }| {
                    if occupied.insert(path.clone()) {
                        Ok(path)
                    } else {
                        Err(Error::Relink(
                            "This destination is already referenced".into(),
                        ))
                    }
                });
            match result {
                Ok(new_path) => plan.changes.push(RelinkChange {
                    id: asset.id,
                    old_path: asset.path,
                    relative_path,
                    new_path,
                    digest: asset.sha256_at_import,
                }),
                Err(reason) => plan.issues.push(RelinkIssue {
                    relative_path,
                    reason,
                }),
            }
        }
        Ok(plan)
    }

    /// Apply the verified subset after confirmation. A stale plan rolls back as a unit.
    pub async fn apply_relink(&mut self, plan: RelinkPlan) -> Result<usize, Error> {
        if self.library().id != plan.library {
            return Err(Error::Relink(
                "The library changed. Verify the folder again".into(),
            ));
        }
        let mut transaction = self.db.begin_with("BEGIN IMMEDIATE").await?;
        crate::managed::ensure_kind(&mut transaction, crate::LibraryKind::Linked).await?;
        let verified = plan
            .changes
            .iter()
            .map(|change| {
                match verified_path(&plan.destination, &change.relative_path, change.digest) {
                    Ok(file) if file.path == change.new_path => Ok(file),
                    _ => Err(relink_changed(&change.relative_path)),
                }
            })
            .collect::<Result<Vec<_>, _>>()?;
        for change in &plan.changes {
            let changed = sqlx::query(
                "UPDATE asset SET path = ? WHERE id = ? AND path = ? AND sha256_at_import = ?
                 AND NOT EXISTS (SELECT 1 FROM asset WHERE path = ?)",
            )
            .bind(local_file::encode_path(&change.new_path))
            .bind(change.id.as_bytes().as_slice())
            .bind(local_file::encode_path(&change.old_path))
            .bind(change.digest.as_slice())
            .bind(local_file::encode_path(&change.new_path))
            .execute(&mut *transaction)
            .await?
            .rows_affected();
            if changed != 1 {
                return Err(relink_changed(&change.relative_path));
            }
        }
        for (change, file) in plan.changes.iter().zip(&verified) {
            if ensure_same_file(&change.new_path, &file.metadata).is_err()
                || resolve_file(&plan.destination.join(&change.relative_path))
                    .ok()
                    .as_ref()
                    != Some(&change.new_path)
            {
                return Err(relink_changed(&change.relative_path));
            }
        }
        transaction.commit().await?;
        drop(verified);
        Ok(plan.changes.len())
    }
}

fn relink_changed(relative_path: &Path) -> Error {
    Error::Relink(format!(
        "{} changed after verification. Verify the folder again",
        relative_path.display()
    ))
}

fn verified_path(
    destination: &Path,
    relative: &Path,
    expected: [u8; 32],
) -> Result<VerifiedPath, Error> {
    let path = resolve_file(&destination.join(relative)).map_err(|error| match error {
        Error::Io(error) if error.kind() == io::ErrorKind::NotFound => {
            Error::Relink("File missing from the chosen folder".into())
        }
        error => error,
    })?;
    if !path.starts_with(destination) {
        return Err(Error::Relink(
            "This file resolves outside the chosen folder".into(),
        ));
    }
    let file = local_file::open_read(&path)?;
    let before = file.metadata()?;
    if !before.is_file() {
        return Err(Error::NotARegularFile);
    }
    let mut original = (&file).take(before.len());
    let mut digest = Sha256::new();
    io::copy(&mut original, &mut digest)?;
    if original.limit() != 0 {
        return Err(Error::FileChanged);
    }
    ensure_same_file(&path, &before)?;
    let actual: [u8; 32] = digest.finalize().into();
    if actual != expected {
        return Err(Error::Relink(
            "The file differs from the imported original".into(),
        ));
    }
    Ok(VerifiedPath {
        path,
        metadata: before,
        #[cfg(windows)]
        _handle: file,
    })
}

fn strip_folder_prefix(path: &Path, prefix: &Path) -> Option<PathBuf> {
    if let Ok(relative) = path.strip_prefix(prefix) {
        return Some(relative.to_path_buf());
    }
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        let mut path_components = path.components();
        for prefix_component in prefix.components() {
            let path_component = path_components.next()?;
            let matches = match (
                path_component.as_os_str().to_str(),
                prefix_component.as_os_str().to_str(),
            ) {
                (Some(left), Some(right)) => left.to_lowercase() == right.to_lowercase(),
                _ => path_component == prefix_component,
            };
            if !matches {
                return None;
            }
        }
        Some(path_components.as_path().to_path_buf())
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    None
}
