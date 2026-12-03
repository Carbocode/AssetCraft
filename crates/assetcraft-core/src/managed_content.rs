use crate::{
    Asset, Catalog, Error, local_file,
    managed::{
        PublishedOriginal, bundle_directory, compound_location, ensure_directory, relative_path,
        shared_location, verify_published,
    },
};
use craft::atomic::{AtomicFs, RealFs};
use sha2::{Digest, Sha256};
use sqlx::{Connection, Row, SqliteConnection};
use std::fmt::Write as _;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use uuid::Uuid;

/// A managed file pinned to a verified content digest. An empty path denotes the primary file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManagedAssetFile {
    pub relative_path: PathBuf,
    /// Missing companions have no digest until a verified copy is supplied.
    pub digest: Option<[u8; 32]>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManagedDependent {
    pub id: Uuid,
    pub name: String,
    pub trashed: bool,
}

#[derive(Debug, Default)]
pub struct CompactedManaged {
    pub removed_copies: usize,
    pub removed_bytes: u64,
    pub warnings: Vec<String>,
}

impl Catalog {
    /// Return the primary and companion bindings recorded for this managed asset.
    pub async fn managed_asset_files(
        &mut self,
        asset_id: Uuid,
    ) -> Result<Vec<ManagedAssetFile>, Error> {
        let rows = sqlx::query(
            "SELECT relative_path, digest FROM managed_asset_file WHERE asset_id = ? ORDER BY relative_path",
        )
        .bind(asset_id.as_bytes().as_slice())
        .fetch_all(&mut self.db)
        .await?;
        rows.into_iter()
            .map(|row| {
                let relative: String = row.try_get("relative_path")?;
                let digest: Option<Vec<u8>> = row.try_get("digest")?;
                let digest = digest
                    .map(|digest| {
                        digest
                            .try_into()
                            .map_err(|_| Error::InvalidRecord("content digest"))
                    })
                    .transpose()?;
                Ok(ManagedAssetFile {
                    relative_path: PathBuf::from(relative),
                    digest,
                })
            })
            .collect()
    }

    /// Return assets using the given version as a companion, including trashed assets.
    pub async fn managed_dependents(
        &mut self,
        digest: [u8; 32],
    ) -> Result<Vec<ManagedDependent>, Error> {
        let rows = sqlx::query(
            "SELECT DISTINCT a.id, a.display_name, COALESCE(s.trashed, 0) AS trashed
             FROM managed_asset_file f
             JOIN asset a ON a.id = f.asset_id
             LEFT JOIN asset_state s ON s.asset_id = a.id
             WHERE f.digest = ? AND f.relative_path <> ''
             ORDER BY a.display_name COLLATE NOCASE, a.id",
        )
        .bind(digest.as_slice())
        .fetch_all(&mut self.db)
        .await?;
        rows.into_iter()
            .map(|row| {
                let id: Vec<u8> = row.try_get("id")?;
                Ok(ManagedDependent {
                    id: Uuid::from_slice(&id).map_err(|_| Error::InvalidRecord("asset id"))?,
                    name: row.try_get("display_name")?,
                    trashed: row.try_get("trashed")?,
                })
            })
            .collect()
    }

    /// Repoint verified legacy working copies to their registered blobs.
    pub async fn compact_managed(&mut self) -> Result<CompactedManaged, Error> {
        let root = self
            .managed_root
            .clone()
            .ok_or(Error::InvalidRecord("expected a Managed library"))?;
        sqlx::query("PRAGMA synchronous = EXTRA")
            .execute(&mut self.db)
            .await?;
        let mut journal = Vec::new();
        let outcome = self.compact_managed_inner(&root, &mut journal).await;
        if outcome.is_err()
            && !journal.is_empty()
            && let Ok(mut tx) = self.db.begin_with("BEGIN IMMEDIATE").await
        {
            cleanup_unreferenced_blobs(&mut tx, &root, &journal).await;
            let _ = tx.commit().await;
        }
        let _ = sqlx::query("PRAGMA synchronous = FULL")
            .execute(&mut self.db)
            .await;
        outcome
    }

    async fn compact_managed_inner(
        &mut self,
        root: &Path,
        journal: &mut Vec<[u8; 32]>,
    ) -> Result<CompactedManaged, Error> {
        let mut transaction = self.db.begin_with("BEGIN IMMEDIATE").await?;
        crate::managed::ensure_kind(&mut transaction, crate::LibraryKind::Managed).await?;
        let mut result = CompactedManaged::default();
        let legacy = sqlx::query(
            "SELECT a.* FROM asset a WHERE NOT EXISTS (
                 SELECT 1 FROM managed_asset_file f WHERE f.asset_id = a.id AND f.relative_path = ''
             )",
        )
        .fetch_all(&mut *transaction)
        .await?;
        for row in legacy {
            let asset = crate::read_asset(&row, Some(root))?;
            match crate::managed::verify_legacy_original(root, &asset) {
                Ok(copy) => {
                    register(&mut transaction, root, &asset, &copy, journal).await?;
                }
                Err(error) => result
                    .warnings
                    .push(format!("Copy kept at {}: {error}", asset.path.display())),
            }
        }
        let rows = sqlx::query(
            "SELECT a.*, cleanup.legacy_path FROM asset a
             JOIN managed_asset_file f ON f.asset_id = a.id
             LEFT JOIN managed_bundle_cleanup cleanup ON cleanup.asset_id = a.id
             WHERE f.relative_path = '' AND f.digest = a.sha256_at_import",
        )
        .fetch_all(&mut *transaction)
        .await?;

        let mut verified = Vec::new();
        let mut bundles = Vec::new();
        for row in rows {
            let asset = crate::read_asset(&row, Some(root))?;
            let saved = row.try_get::<&[u8], _>("path")?;
            let saved_text =
                std::str::from_utf8(saved).map_err(|_| Error::InvalidRecord("managed path"))?;
            let extension = saved_text
                .rsplit_once('.')
                .map(|(_, extension)| extension)
                .ok_or(Error::InvalidRecord("managed extension"))?;
            let pending = row.try_get::<Option<Vec<u8>>, _>("legacy_path")?;
            if pending.is_some() || bundle_directory(root, &asset.path).is_some() {
                let legacy_path = pending.as_deref().unwrap_or(saved);
                let primary = crate::managed::resolve_path(
                    root,
                    asset.id,
                    legacy_path,
                    asset.sha256_at_import,
                )?;
                let directory = bundle_directory(root, &primary)
                    .ok_or(Error::InvalidRecord("legacy managed bundle"))?;
                match verify_legacy_bundle(
                    &mut transaction,
                    root,
                    &asset,
                    &primary,
                    directory,
                    pending.is_some(),
                )
                .await
                {
                    Ok(files) => {
                        sqlx::query("INSERT INTO managed_bundle_cleanup VALUES (?, ?) ON CONFLICT DO NOTHING")
                            .bind(asset.id.as_bytes().as_slice()).bind(legacy_path)
                            .execute(&mut *transaction).await?;
                        sqlx::query("UPDATE asset SET path = ? WHERE id = ?")
                            .bind(compound_location(asset.id, extension).as_bytes())
                            .bind(asset.id.as_bytes().as_slice())
                            .execute(&mut *transaction)
                            .await?;
                        bundles.push((asset.id, directory.to_path_buf(), files));
                    }
                    Err(error) => result
                        .warnings
                        .push(format!("Bundle kept at {}: {error}", directory.display())),
                }
                continue;
            }
            let relative = relative_path(asset.id, extension);
            let shared = shared_location(asset.id, extension);
            let already_shared = saved == shared.as_bytes();
            if !already_shared && saved != relative.as_bytes() {
                continue;
            }
            let copy = local_file::join_slash_path(root, &relative);
            let blob = content_path(root, asset.sha256_at_import);
            let check = (|| -> Result<Option<std::fs::Metadata>, Error> {
                let metadata = match copy.symlink_metadata() {
                    Ok(metadata) => metadata,
                    Err(error) if already_shared && error.kind() == io::ErrorKind::NotFound => {
                        return Ok(None);
                    }
                    Err(error) => return Err(error.into()),
                };
                if !metadata.is_file()
                    || copy.canonicalize()? != copy
                    || blob.canonicalize()? != blob
                {
                    return Err(Error::InvalidRecord("managed content location"));
                }
                verify_published(&copy, asset.sha256_at_import)?;
                verify_published(&blob, asset.sha256_at_import)?;
                crate::ensure_same_file(&copy, &metadata)?;
                Ok(Some(metadata))
            })();
            let metadata = match check {
                Ok(Some(metadata)) => metadata,
                Ok(None) => continue,
                Err(error) => {
                    result
                        .warnings
                        .push(format!("Copy kept at {}: {error}", copy.display()));
                    continue;
                }
            };
            if !already_shared {
                sqlx::query("UPDATE asset SET path = ? WHERE id = ?")
                    .bind(shared.as_bytes())
                    .bind(asset.id.as_bytes().as_slice())
                    .execute(&mut *transaction)
                    .await?;
            }
            verified.push((copy, metadata));
        }
        let upgrade_layout = result.warnings.is_empty();
        if upgrade_layout {
            mark_content_layout(&mut transaction).await?;
        }
        // Persist the new references before retiring any of the legacy copies.
        transaction.commit().await?;
        if upgrade_layout {
            self.library_format_version = crate::CONTENT_LIBRARY_FORMAT;
        }
        for (id, directory, files) in bundles {
            match retire_legacy_bundle(files) {
                Ok((count, bytes)) => {
                    result.removed_copies += count;
                    result.removed_bytes += bytes;
                    if let Err(error) =
                        sqlx::query("DELETE FROM managed_bundle_cleanup WHERE asset_id = ?")
                            .bind(id.as_bytes().as_slice())
                            .execute(&mut self.db)
                            .await
                    {
                        result.warnings.push(format!(
                            "Bundle cleanup record kept for {}: {error}",
                            directory.display()
                        ));
                    }
                }
                Err(error) => result.warnings.push(format!(
                    "Bundle cleanup pending at {}: {error}",
                    directory.display()
                )),
            }
        }
        for (copy, metadata) in verified {
            let removed = (|| -> Result<(), Error> {
                crate::ensure_same_file(&copy, &metadata)?;
                std::fs::remove_file(&copy)?;
                Ok(())
            })();
            match removed {
                Ok(()) => {
                    result.removed_copies += 1;
                    result.removed_bytes += metadata.len();
                }
                Err(error) => result
                    .warnings
                    .push(format!("Copy kept at {}: {error}", copy.display())),
            }
        }
        if let Err(error) = prune_empty_originals(root) {
            result
                .warnings
                .push(format!("Could not prune empty legacy folders: {error}"));
        }
        match self.gc_unreferenced_content(root).await {
            Ok((count, bytes, warnings)) => {
                result.removed_copies += count;
                result.removed_bytes += bytes;
                result.warnings.extend(warnings);
            }
            Err(error) => result.warnings.push(format!(
                "Could not garbage-collect unreferenced blobs: {error}"
            )),
        }
        Ok(result)
    }

    async fn gc_unreferenced_content(
        &mut self,
        root: &Path,
    ) -> Result<(usize, u64, Vec<String>), Error> {
        let mut transaction = self.db.begin_with("BEGIN IMMEDIATE").await?;
        let rows = sqlx::query(
            "SELECT c.digest, c.bytes FROM managed_content c
             WHERE NOT EXISTS (
                 SELECT 1 FROM managed_asset_file f WHERE f.digest = c.digest
             )",
        )
        .fetch_all(&mut *transaction)
        .await?;
        let mut removed_copies = 0usize;
        let mut removed_bytes = 0u64;
        let mut warnings = Vec::new();
        for row in rows {
            let digest: [u8; 32] = row
                .try_get::<Vec<u8>, _>("digest")?
                .try_into()
                .map_err(|_| Error::InvalidRecord("content digest"))?;
            let blob = content_path(root, digest);
            match unlink_blob(root, digest) {
                Ok(bytes) => {
                    removed_copies += 1;
                    removed_bytes += bytes;
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => {
                    warnings.push(format!(
                        "Unreferenced blob kept at {}: {error}",
                        blob.display()
                    ));
                    continue;
                }
            }
            sqlx::query("DELETE FROM managed_content WHERE digest = ?")
                .bind(digest.as_slice())
                .execute(&mut *transaction)
                .await?;
        }
        transaction.commit().await?;

        Ok((removed_copies, removed_bytes, warnings))
    }

    /// Materialize a managed asset into a new directory, using its pinned versions.
    /// Older assets without bindings return `None` and retain their existing files.
    pub async fn materialize_managed_asset(
        &mut self,
        asset_id: Uuid,
        destination: &Path,
    ) -> Result<Option<PathBuf>, Error> {
        self.materialize(asset_id, destination, false).await
    }

    /// Prepare a local preview using the available pinned files, even for incomplete assets.
    pub async fn materialize_managed_preview(
        &mut self,
        asset_id: Uuid,
        destination: &Path,
    ) -> Result<Option<PathBuf>, Error> {
        self.materialize(asset_id, destination, true).await
    }

    async fn materialize(
        &mut self,
        asset_id: Uuid,
        destination: &Path,
        allow_missing: bool,
    ) -> Result<Option<PathBuf>, Error> {
        let Some(root) = self.managed_root.clone() else {
            return Ok(None);
        };
        let mut snapshot = self.db.begin().await?;
        let row = sqlx::query("SELECT * FROM asset WHERE id = ?")
            .bind(asset_id.as_bytes().as_slice())
            .fetch_optional(&mut *snapshot)
            .await?
            .ok_or(Error::InvalidRecord("asset"))?;
        let asset = crate::read_asset(&row, Some(&root))?;
        let file_rows = sqlx::query(
            "SELECT relative_path, digest FROM managed_asset_file
             WHERE asset_id = ? ORDER BY relative_path",
        )
        .bind(asset_id.as_bytes().as_slice())
        .fetch_all(&mut *snapshot)
        .await?;
        snapshot.commit().await?;
        let files = file_rows
            .into_iter()
            .map(|row| -> Result<ManagedAssetFile, Error> {
                let relative: String = row.try_get("relative_path")?;
                let digest = row
                    .try_get::<Option<Vec<u8>>, _>("digest")?
                    .map(|bytes| {
                        bytes
                            .try_into()
                            .map_err(|_| Error::InvalidRecord("content digest"))
                    })
                    .transpose()?;
                Ok(ManagedAssetFile {
                    relative_path: PathBuf::from(relative),
                    digest,
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        if files.is_empty() {
            return Ok(None);
        }
        let root = &root;
        let display = Path::new(&asset.display_name);
        let fallback = format!("{}.{}", asset.id.simple(), asset.format.as_str());
        let compound_name;
        let name = if asset.managed_compound {
            let path: String = String::from_utf8(row.try_get("path")?)
                .map_err(|_| Error::InvalidRecord("managed path"))?;
            compound_name = PathBuf::from(path);
            compound_name
                .file_name()
                .ok_or(Error::InvalidRecord("managed asset name"))?
        } else if asset.path.starts_with(root.join("content")) {
            if display.components().count() == 1
                && catalog_path(display).is_ok()
                && display.extension().is_some()
            {
                display.as_os_str()
            } else {
                std::ffi::OsStr::new(&fallback)
            }
        } else {
            asset
                .path
                .file_name()
                .ok_or(Error::InvalidRecord("managed asset name"))?
        };
        let primary = destination.join(name);
        let mut plan = Vec::with_capacity(files.len());
        for file in files {
            if allow_missing && file.digest.is_none() {
                continue;
            }
            let digest = file.digest.ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("Missing managed resource {}", file.relative_path.display()),
                )
            })?;
            let relative = if file.relative_path.as_os_str().is_empty() {
                PathBuf::from(name)
            } else {
                catalog_path(&file.relative_path)?;
                file.relative_path
            };
            plan.push((relative, digest));
        }
        std::fs::create_dir(destination)?;
        let result = (|| -> Result<(), Error> {
            let mut dirs = std::collections::BTreeSet::new();
            dirs.insert(destination.to_path_buf());
            for (relative, digest) in plan {
                let content = content_path(root, digest);
                if content.canonicalize()? != content {
                    return Err(Error::InvalidRecord("managed content path"));
                }
                let target = if let Some(slash) = relative.to_str() {
                    local_file::join_slash_path(destination, slash)
                } else {
                    destination.join(relative)
                };
                let parent = target
                    .parent()
                    .ok_or(Error::InvalidRecord("materialized folder"))?;
                std::fs::create_dir_all(parent)?;
                let mut ancestor = parent;
                while ancestor.starts_with(destination) {
                    if !dirs.insert(ancestor.to_path_buf()) {
                        break;
                    }
                    let Some(next) = ancestor.parent() else {
                        break;
                    };
                    ancestor = next;
                }
                let input = local_file::open_read(&content)?;
                let before = input.metadata()?;
                if !before.is_file() {
                    return Err(Error::NotARegularFile);
                }
                if crate::managed::copy_checked(input, &target, before.len())? != digest {
                    return Err(Error::FileChanged);
                }
                crate::ensure_same_file(&content, &before)?;
            }
            for dir in dirs.into_iter().rev() {
                RealFs.sync_dir(&dir)?;
            }
            Ok(())
        })();
        if let Err(error) = result {
            let _ = std::fs::remove_dir_all(destination);
            return Err(error);
        }
        Ok(Some(primary))
    }
}

pub(super) async fn mark_content_layout(db: &mut SqliteConnection) -> Result<(), Error> {
    sqlx::query("UPDATE library_format SET version = ? WHERE singleton = 1 AND version = 1")
        .bind(crate::CONTENT_LIBRARY_FORMAT)
        .execute(db)
        .await?;
    Ok(())
}

#[derive(Default)]
struct VerifiedBundle {
    files: Vec<(PathBuf, std::fs::Metadata)>,
    directories: Vec<PathBuf>,
}

async fn verify_legacy_bundle(
    db: &mut SqliteConnection,
    root: &Path,
    asset: &Asset,
    primary: &Path,
    directory: &Path,
    pending: bool,
) -> Result<VerifiedBundle, Error> {
    use std::collections::BTreeMap;
    let rows =
        sqlx::query("SELECT relative_path, digest FROM managed_asset_file WHERE asset_id = ?")
            .bind(asset.id.as_bytes().as_slice())
            .fetch_all(db)
            .await?;
    let mut expected = BTreeMap::new();
    for row in rows {
        let relative: String = row.try_get("relative_path")?;
        let Some(digest) = row.try_get::<Option<Vec<u8>>, _>("digest")? else {
            continue;
        };
        let digest = digest
            .try_into()
            .map_err(|_| Error::InvalidRecord("content digest"))?;
        let file = if relative.is_empty() {
            primary.to_path_buf()
        } else {
            let relative_path = Path::new(&relative);
            catalog_path(relative_path)?;
            local_file::join_slash_path(directory, &relative)
        };
        let blob = content_path(root, digest);
        if blob.canonicalize()? != blob {
            return Err(Error::InvalidRecord("managed content location"));
        }
        verify_published(&blob, digest)?;
        expected.insert(file, digest);
    }
    if !directory.try_exists()? && pending {
        return Ok(VerifiedBundle::default());
    }
    let mut directories = vec![directory.to_path_buf()];
    let mut verified = VerifiedBundle::default();
    while let Some(parent) = directories.pop() {
        verified.directories.push(parent.clone());
        if parent.canonicalize()? != parent {
            return Err(Error::InvalidRecord("legacy bundle path"));
        }
        for entry in std::fs::read_dir(parent)? {
            let entry = entry?;
            let path = entry.path();
            let kind = entry.file_type()?;
            if kind.is_dir() {
                if !expected.keys().any(|file| file.starts_with(&path)) {
                    return Err(io::Error::other(format!(
                        "Unregistered folder {}",
                        path.display()
                    ))
                    .into());
                }
                directories.push(path);
            } else {
                let digest = expected.remove(&path).ok_or_else(|| {
                    io::Error::other(format!("Unregistered file {}", path.display()))
                })?;
                let metadata = entry.metadata()?;
                verify_published(&path, digest)?;
                crate::ensure_same_file(&path, &metadata)?;
                verified.files.push((path, metadata));
            }
        }
    }
    if !pending && !expected.is_empty() {
        return Err(io::Error::other("A registered working file is missing").into());
    }
    Ok(verified)
}

fn retire_legacy_bundle(bundle: VerifiedBundle) -> Result<(usize, u64), Error> {
    let count = bundle.files.len();
    let mut bytes = 0;
    for (path, metadata) in &bundle.files {
        if path.canonicalize()? != *path {
            return Err(Error::InvalidRecord("legacy bundle path"));
        }
        crate::ensure_same_file(path, metadata)?;
    }
    for (path, metadata) in bundle.files {
        std::fs::remove_file(path)?;
        bytes += metadata.len();
    }
    for directory in bundle.directories.into_iter().rev() {
        std::fs::remove_dir(directory)?;
    }
    Ok((count, bytes))
}

pub(super) fn prune_empty_originals(root: &Path) -> io::Result<()> {
    let originals = root.join("originals");
    if !originals.is_dir() || originals.canonicalize()? != originals {
        return Ok(());
    }
    for shard in std::fs::read_dir(&originals)? {
        let shard = shard?;
        if shard.file_type()?.is_dir() {
            for entry in std::fs::read_dir(shard.path())? {
                let entry = entry?;
                let file_type = entry.file_type()?;
                if file_type.is_symlink() || !file_type.is_file() {
                    continue;
                }
                if let Some(stem) = entry
                    .file_name()
                    .to_str()
                    .and_then(|name| name.strip_suffix(".conversion-sha256"))
                {
                    let original = shard.path().join(stem);
                    if matches!(
                        original.symlink_metadata(),
                        Err(error) if error.kind() == io::ErrorKind::NotFound
                    ) {
                        let _ = std::fs::remove_file(entry.path());
                    }
                }
            }
            if std::fs::read_dir(shard.path())?.next().is_none() {
                std::fs::remove_dir(shard.path())?;
            }
        }
    }
    if std::fs::read_dir(&originals)?.next().is_none() {
        std::fs::remove_dir(originals)?;
    }
    Ok(())
}

pub(super) async fn register(
    db: &mut SqliteConnection,
    root: &Path,
    asset: &Asset,
    copy: &PublishedOriginal,
    journal: &mut Vec<[u8; 32]>,
) -> Result<(), Error> {
    let parent = copy
        .path
        .parent()
        .ok_or(Error::InvalidRecord("managed original location"))?;
    register_file(
        db,
        root,
        asset.id,
        "",
        &copy.path,
        asset.sha256_at_import,
        journal,
    )
    .await?;
    for (relative, digest) in &copy.resources {
        register_file(
            db,
            root,
            asset.id,
            &catalog_path(relative)?,
            &parent.join(relative),
            *digest,
            journal,
        )
        .await?;
    }
    for relative in &copy.missing {
        // Unresolved labels are display-only and never joined to a filesystem path.
        let label = catalog_path(relative).or_else(|_| {
            relative
                .to_str()
                .ok_or(Error::InvalidRecord("managed resource label"))
                .map(str::to_owned)
        })?;
        sqlx::query(
            "INSERT INTO managed_asset_file (asset_id, relative_path, digest) VALUES (?, ?, NULL)",
        )
        .bind(asset.id.as_bytes().as_slice())
        .bind(label)
        .execute(&mut *db)
        .await?;
    }
    Ok(())
}

/// Remove newly-written content blobs that are not referenced after a rolled-back transaction.
pub(super) async fn cleanup_unreferenced_blobs(
    db: &mut SqliteConnection,
    root: &Path,
    digests: &[[u8; 32]],
) {
    for &digest in digests {
        let referenced: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM managed_content WHERE digest = ?)
                 OR EXISTS(SELECT 1 FROM managed_asset_file WHERE digest = ?)",
        )
        .bind(digest.as_slice())
        .bind(digest.as_slice())
        .fetch_one(&mut *db)
        .await
        .unwrap_or(true);
        if !referenced {
            let _ = unlink_blob(root, digest);
        }
    }
}

fn open_digest_store(root: &Path) -> io::Result<std::fs::File> {
    use cap_primitives::fs as cap;
    let package = cap::open_ambient_dir(root, cap_primitives::ambient_authority())?;
    let content = cap::open_dir_nofollow(&package, Path::new("content"))?;
    cap::open_dir_nofollow(&content, Path::new("sha256"))
}

fn unlink_blob(root: &Path, digest: [u8; 32]) -> io::Result<u64> {
    use cap_primitives::fs as cap;
    let algorithm = open_digest_store(root)?;
    let path = content_path(Path::new(""), digest);
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .expect("hex digest");
    let prefix = Path::new(&name[..2]);
    let shard = cap::open_dir_nofollow(&algorithm, prefix)?;
    let name = Path::new(name);
    let meta = cap::stat(&shard, name, cap::FollowSymlinks::No)?;
    if !meta.is_file() {
        return Err(io::Error::other("Unexpected managed blob type"));
    }
    cap::remove_file(&shard, name)?;
    drop(shard);
    let _ = cap::remove_dir(&algorithm, prefix);
    Ok(meta.len())
}

fn catalog_path(path: &Path) -> Result<String, Error> {
    path.components()
        .map(|component| match component {
            Component::Normal(part) => part
                .to_str()
                .filter(|part| !part.contains([':', '\\', '\0']))
                .ok_or(Error::InvalidRecord("managed resource path")),
            _ => Err(Error::InvalidRecord("managed resource path")),
        })
        .collect::<Result<Vec<_>, _>>()
        .map(|components| components.join("/"))
}

async fn register_file(
    db: &mut SqliteConnection,
    root: &Path,
    asset_id: Uuid,
    relative: &str,
    source: &Path,
    digest: [u8; 32],
    journal: &mut Vec<[u8; 32]>,
) -> Result<(), Error> {
    let bytes = publish_content(root, source, digest, journal)?;
    sqlx::query(
        "INSERT INTO managed_content (digest, bytes) VALUES (?, ?) ON CONFLICT(digest) DO NOTHING",
    )
    .bind(digest.as_slice())
    .bind(i64::try_from(bytes).map_err(|_| Error::InvalidRecord("content size"))?)
    .execute(&mut *db)
    .await?;
    sqlx::query(
        "INSERT INTO managed_asset_file (asset_id, relative_path, digest) VALUES (?, ?, ?)",
    )
    .bind(asset_id.as_bytes().as_slice())
    .bind(relative)
    .bind(digest.as_slice())
    .execute(&mut *db)
    .await?;
    Ok(())
}

pub(super) fn content_path(root: &Path, digest: [u8; 32]) -> PathBuf {
    let mut name = String::with_capacity(64);
    for byte in digest {
        write!(name, "{byte:02x}").expect("writing to a String");
    }
    root.join("content")
        .join("sha256")
        .join(&name[..2])
        .join(&name)
}

fn publish_content(
    root: &Path,
    source: &Path,
    digest: [u8; 32],
    journal: &mut Vec<[u8; 32]>,
) -> Result<u64, Error> {
    let target = content_path(root, digest);
    let store = root.join("content");
    let algorithm = store.join("sha256");
    let shard = target
        .parent()
        .ok_or(Error::InvalidRecord("content shard"))?;
    ensure_directory(&store)?;
    ensure_directory(&algorithm)?;
    use cap_primitives::fs as cap;
    let parent = open_digest_store(root)?;
    let prefix = Path::new(shard.file_name().expect("content shard has a name"));
    let created_shard = match cap::create_dir(&parent, prefix, &cap::DirOptions::new()) {
        Ok(()) => true,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            cap::open_dir_nofollow(&parent, prefix)?;
            false
        }
        Err(error) => return Err(error.into()),
    };
    let result = publish_blob(root, source, digest, journal, &target);
    if result.is_err() && created_shard {
        // remove_dir succeeds only if no blob or incoming file occupies the shard.
        let _ = cap::remove_dir(&parent, prefix);
    }
    result
}

fn publish_blob(
    root: &Path,
    source: &Path,
    digest: [u8; 32],
    journal: &mut Vec<[u8; 32]>,
    target: &Path,
) -> Result<u64, Error> {
    let shard = target.parent().expect("content path has a shard");
    match target.symlink_metadata() {
        Ok(info) => {
            verify_published(target, digest)?;
            for directory in shard.ancestors().take_while(|path| path.starts_with(root)) {
                RealFs.sync_dir(directory)?;
            }
            return Ok(info.len());
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }

    let input = local_file::open_read(source)?;
    let before = input.metadata()?;
    if !before.is_file() {
        return Err(Error::NotARegularFile);
    }
    let mut reader = input.take(before.len());
    let mut temp = tempfile::NamedTempFile::with_prefix_in(".incoming-", shard)?;
    let mut hash = Sha256::new();
    let mut writer = HashingWriter {
        inner: temp.as_file_mut(),
        hash: &mut hash,
    };
    io::copy(&mut reader, &mut writer)?;
    if reader.limit() != 0 {
        return Err(Error::FileChanged);
    }
    crate::ensure_same_file(source, &before)?;
    RealFs.sync(temp.as_file())?;
    if <[u8; 32]>::from(hash.finalize()) != digest {
        return Err(Error::FileChanged);
    }
    match temp.persist_noclobber(target) {
        Ok(file) => {
            journal.push(digest);
            drop(file);
        }
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
            verify_published(target, digest)?;
        }
        Err(error) => return Err(error.error.into()),
    };
    for directory in shard.ancestors().take_while(|path| path.starts_with(root)) {
        RealFs.sync_dir(directory)?;
    }
    Ok(before.len())
}

struct HashingWriter<'a, W> {
    inner: &'a mut W,
    hash: &'a mut Sha256,
}

impl<W: io::Write> io::Write for HashingWriter<'_, W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(buf)?;
        self.hash.update(&buf[..written]);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(test)]
mod publication_tests {
    use super::*;

    #[test]
    fn failed_first_blob_removes_only_the_new_empty_shard() {
        let root = tempfile::tempdir().unwrap();
        let digest = [1; 32];
        let missing = root.path().join("missing");
        let target = content_path(root.path(), digest);
        let shard = target.parent().unwrap();
        let mut journal = Vec::new();
        assert!(publish_content(root.path(), &missing, digest, &mut journal).is_err());
        assert!(journal.is_empty());
        assert!(!shard.exists());
        std::fs::create_dir(shard).unwrap();
        assert!(publish_content(root.path(), &missing, digest, &mut journal).is_err());
        assert!(shard.is_dir());
    }
}
