//! Layout and verified publication of originals owned by a managed library.

use crate::{
    Asset, Catalog, Error, LibraryKind, ensure_same_file, inspect_file, local_file,
    publish_catalog, read_asset,
};
use craft::atomic::{AtomicFs, RealFs};
use sha2::{Digest, Sha256};
use sqlx::{Connection, SqliteConnection};
use std::fs;
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use uuid::Uuid;

struct ConvertedOriginal {
    relative: Vec<u8>,
    asset: Asset,
    copy: PublishedOriginal,
}

/// Original files with verified copies stored in a managed library.
#[derive(Default)]
pub struct VerifiedOriginals {
    files: Vec<VerifiedOriginal>,
    warnings: Vec<String>,
}

struct VerifiedOriginal {
    source: PathBuf,
    primary: PathBuf,
    digest: [u8; 32],
    format: crate::Format,
    resources: Vec<(PathBuf, [u8; 32])>,
}

impl VerifiedOriginals {
    pub(super) fn record(
        &mut self,
        original: PathBuf,
        relative: PathBuf,
        digest: [u8; 32],
        format: crate::Format,
        copy: PublishedOriginal,
    ) {
        if copy.missing.is_empty() {
            self.files.push(VerifiedOriginal {
                source: original,
                primary: relative,
                digest,
                format,
                resources: copy.resources,
            });
        } else {
            self.warn_missing(&original, &copy.missing, true);
        }
    }

    pub(super) fn warn_discovery(&mut self, original: &Path, error: &Error) {
        self.warnings.push(format!(
            "{}: could not verify dependencies: {error}",
            original.display()
        ));
    }

    pub(super) fn warn_missing(&mut self, original: &Path, missing: &[PathBuf], kept: bool) {
        if missing.is_empty() {
            return;
        }
        let paths = missing
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join("\n");
        let retained = if kept { " Original kept." } else { "" };
        self.warnings.push(format!(
            "{}: {} unresolved resources.{retained}\n{paths}",
            original.display(),
            missing.len(),
        ));
    }

    /// Report assets imported with resources already missing from the source.
    pub fn into_warnings(self) -> Vec<String> {
        self.warnings
    }

    /// Move verified originals to Trash after the managed copies and catalog have been published.
    pub fn trash_verified(
        self,
        catalog: &Path,
        mut trash: impl FnMut(&Path, &fs::File) -> io::Result<()>,
    ) -> Vec<String> {
        let mut warnings = self.warnings;
        if self.files.is_empty() {
            return warnings;
        }
        let root =
            match package_root(catalog).and_then(|path| path.canonicalize().map_err(Into::into)) {
                Ok(root) => root,
                Err(error) => {
                    warnings.push(format!("Original files were kept: {error}"));
                    return warnings;
                }
            };
        for VerifiedOriginal {
            source: original,
            primary: relative,
            digest,
            format,
            resources,
        } in self.files
        {
            let result = (|| -> Result<(), Error> {
                let source = original.canonicalize()?;
                if source.starts_with(root.join("originals"))
                    || source.starts_with(root.join("content"))
                    || source == root.join("catalog.sqlite")
                {
                    return Err(Error::InvalidRecord(
                        "original is part of the managed library",
                    ));
                }
                let managed = root.join(relative);
                verify_published(&managed, digest)?;
                let verified = verified_file(&original, digest)?;
                if !resources.is_empty() {
                    verify_source_resources(format, &original, &root, &resources)?;
                }
                trash(&original, &verified)?;
                Ok(())
            })();
            if let Err(error) = result {
                warnings.push(format!("Original kept at {}: {error}", original.display()));
            }
        }
        warnings
    }
}

impl Catalog {
    /// Convert a package in place. Published files from an interrupted attempt can be reused.
    pub async fn convert_to_managed(&mut self) -> Result<(), Error> {
        self.convert_to_managed_tracking_originals()
            .await
            .map(|_| ())
    }

    pub async fn convert_to_managed_tracking_originals(
        &mut self,
    ) -> Result<VerifiedOriginals, Error> {
        let root = package_root(&self.path)?;
        sqlx::query("PRAGMA synchronous = EXTRA")
            .execute(&mut self.db)
            .await?;
        let outcome = self.convert_to_managed_inner(&root).await;
        let _ = sqlx::query("PRAGMA synchronous = FULL")
            .execute(&mut self.db)
            .await;
        outcome
    }

    async fn convert_to_managed_inner(&mut self, root: &Path) -> Result<VerifiedOriginals, Error> {
        let mut transaction = self.db.begin_with("BEGIN IMMEDIATE").await?;
        ensure_kind(&mut transaction, LibraryKind::Linked).await?;
        let mut published = Vec::new();
        let mut staged_originals = Vec::new();
        let mut created_blobs = Vec::new();
        let mut markers = Vec::new();
        let mut originals = VerifiedOriginals::default();
        let converted = async {
            let rows = sqlx::query("SELECT * FROM asset ORDER BY path")
                .fetch_all(&mut *transaction)
                .await?;
            for row in rows {
                let asset = read_asset(&row, None)?;
                let ConvertedOriginal {
                    relative,
                    asset: mut managed_asset,
                    copy,
                } = conversion_path(root, &asset, &mut published, &mut markers).map_err(
                    |error| io::Error::other(format!("{}: {error}", asset.path.display())),
                )?;
                sqlx::query("UPDATE asset SET path = ?, sha256_at_import = ? WHERE id = ?")
                    .bind(&relative)
                    .bind(managed_asset.sha256_at_import.as_slice())
                    .bind(asset.id.as_bytes().as_slice())
                    .execute(&mut *transaction)
                    .await?;
                crate::managed_content::register(
                    &mut transaction,
                    root,
                    &managed_asset,
                    &copy,
                    &mut created_blobs,
                )
                .await?;
                staged_originals.push(copy.path.clone());
                use_shared_primary(root, &mut managed_asset, &copy);
                originals.record(
                    asset.path,
                    managed_asset
                        .path
                        .strip_prefix(root)
                        .map_err(|_| Error::InvalidRecord("managed path"))?
                        .to_path_buf(),
                    managed_asset.sha256_at_import,
                    asset.format,
                    copy,
                );
            }
            crate::managed_content::mark_content_layout(&mut transaction).await?;
            sqlx::query("UPDATE library SET kind = 'managed' WHERE singleton = 1")
                .execute(&mut *transaction)
                .await?;
            Ok::<_, Error>(())
        }
        .await;
        let result = match converted {
            Ok(()) => transaction.commit().await.map_err(Error::from),
            Err(error) => {
                let _ = transaction.rollback().await;
                Err(error)
            }
        };
        if let Err(error) = result {
            if (!published.is_empty() || !created_blobs.is_empty())
                && let Ok(mut snapshot) = self.db.begin_with("BEGIN IMMEDIATE").await
            {
                if let Ok(library) = Self::read_library(&mut snapshot).await
                    && library.kind == LibraryKind::Linked
                {
                    for path in &published {
                        let _ = discard_original(root, path);
                    }
                    crate::managed_content::cleanup_unreferenced_blobs(
                        &mut snapshot,
                        root,
                        &created_blobs,
                    )
                    .await;
                }
                let _ = snapshot.commit().await;
            }
            for marker in &markers {
                let _ = remove_uncommitted_original(marker);
            }
            let _ = crate::managed_content::prune_empty_originals(root);
            return Err(error);
        }
        for path in staged_originals {
            let _ = discard_original(root, &path);
        }
        for marker in markers {
            let _ = remove_uncommitted_original(&marker);
        }
        let _ = crate::managed_content::prune_empty_originals(root);
        self.managed_root = Some(root.to_path_buf());
        self.library.kind = LibraryKind::Managed;
        self.library_format_version = crate::CONTENT_LIBRARY_FORMAT;
        Ok(originals)
    }

    /// Convert a consistent snapshot in a staging package while the source remains linked.
    pub async fn stage_managed_copy(&mut self, destination: &Path) -> Result<(), Error> {
        self.stage_managed_copy_tracking_originals(destination)
            .await
            .map(|_| ())
    }

    pub async fn stage_linked_catalog(
        source: &Path,
        destination: &Path,
    ) -> Result<VerifiedOriginals, Error> {
        let mut catalog = Self::open_catalog(source, true).await?;
        let result = catalog
            .stage_managed_copy_tracking_originals(destination)
            .await;
        let closed = catalog.close().await;
        let originals = result?;
        closed?;
        Ok(originals)
    }

    pub async fn stage_managed_copy_tracking_originals(
        &mut self,
        destination: &Path,
    ) -> Result<VerifiedOriginals, Error> {
        let destination_root = package_root(destination)?;
        for reserved in ["originals", "content"] {
            match destination_root.join(reserved).symlink_metadata() {
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        format!("Staging destination already contains {reserved}"),
                    )
                    .into());
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        let mut snapshot = self.db.begin().await?;
        ensure_kind(&mut snapshot, LibraryKind::Linked).await?;
        let bytes = snapshot.serialize(None).await?;
        snapshot.commit().await?;
        publish_catalog(destination, &bytes)?;
        let result = async {
            let mut staged = Self::open(destination).await?;
            let converted = staged.convert_to_managed_tracking_originals().await;
            let close_result = staged.close().await;
            let originals = converted?;
            close_result?;
            Ok::<_, Error>(originals)
        }
        .await;
        if result.is_err() {
            let _ = fs::remove_file(destination);
            for directory in [
                destination_root.join("content").join("sha256"),
                destination_root.join("content"),
                destination_root.join("originals"),
            ] {
                let _ = fs::remove_dir(directory);
            }
        }
        result
    }
}

pub(super) async fn ensure_kind(
    db: &mut SqliteConnection,
    expected: LibraryKind,
) -> Result<(), Error> {
    let kind: String = sqlx::query_scalar("SELECT kind FROM library WHERE singleton = 1")
        .fetch_one(db)
        .await?;
    if kind == expected.as_str() {
        Ok(())
    } else {
        Err(io::Error::other("The library type changed. Reopen the library and try again").into())
    }
}

fn conversion_path(
    root: &Path,
    asset: &Asset,
    published: &mut Vec<PathBuf>,
    markers: &mut Vec<PathBuf>,
) -> Result<ConvertedOriginal, Error> {
    let mut current = inspect_file(asset.path.clone())?;
    if current.format != asset.format {
        return Err(Error::FileChanged);
    }
    current.id = asset.id;
    let copy = publish_original(root, &current, true)?;
    if bundle_directory(root, &copy.path).is_none() {
        markers.push(conversion_marker(&copy.path));
    }
    if copy.created {
        published.push(copy.path.clone());
    }
    let relative = catalog_location(root, &current, &copy)?;
    current.path.clone_from(&copy.path);
    Ok(ConvertedOriginal {
        relative,
        asset: current,
        copy,
    })
}

pub(super) fn package_root(catalog: &Path) -> Result<PathBuf, Error> {
    let path = catalog
        .parent()
        .filter(|root| root.extension().is_some_and(|ext| ext == "assetcraft"))
        .filter(|_| {
            catalog
                .file_name()
                .is_some_and(|name| name == "catalog.sqlite")
        })
        .ok_or(Error::InvalidRecord("managed library package"))?;
    Ok(path.canonicalize()?)
}

fn extension_valid(extension: &str) -> bool {
    !extension.is_empty()
        && extension.len() <= 16
        && extension.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

pub(super) fn relative_path(id: Uuid, extension: &str) -> String {
    let id = id.simple().to_string();
    format!("originals/{}/{id}.{extension}", &id[..2])
}

pub(super) fn shared_location(id: Uuid, extension: &str) -> String {
    format!("content-assets/{}.{extension}", id.simple())
}

pub(super) fn compound_location(id: Uuid, extension: &str) -> String {
    format!("bundle-assets/{}.{extension}", id.simple())
}

pub(super) fn catalog_location(
    root: &Path,
    asset: &Asset,
    copy: &PublishedOriginal,
) -> Result<Vec<u8>, Error> {
    let extension = copy
        .path
        .extension()
        .and_then(|ext| ext.to_str())
        .filter(|ext| extension_valid(ext))
        .unwrap_or_else(|| asset.format.as_str());
    let location = if bundle_directory(root, &copy.path).is_some() {
        compound_location(asset.id, extension)
    } else {
        shared_location(asset.id, extension)
    };
    Ok(location.into_bytes())
}

pub(super) fn use_shared_primary(root: &Path, asset: &mut Asset, copy: &PublishedOriginal) {
    asset.managed_compound = bundle_directory(root, &copy.path).is_some();
    asset.path = crate::managed_content::content_path(root, asset.sha256_at_import);
}

pub(super) fn resolve_path(
    root: &Path,
    id: Uuid,
    bytes: &[u8],
    digest: [u8; 32],
) -> Result<PathBuf, Error> {
    let relative = std::str::from_utf8(bytes).map_err(|_| Error::InvalidRecord("managed path"))?;
    let extension = relative
        .rsplit_once('.')
        .map(|(_, extension)| extension)
        .filter(|extension| extension_valid(extension))
        .ok_or(Error::InvalidRecord("managed path"))?;
    if relative == shared_location(id, extension) || relative == compound_location(id, extension) {
        return Ok(crate::managed_content::content_path(root, digest));
    }
    let flat = relative_path(id, extension);
    if relative != flat {
        let id = id.simple().to_string();
        let prefix = format!("originals/{}/{id}-", &id[..2]);
        let Some((suffix, name)) = relative
            .strip_prefix(&prefix)
            .and_then(|path| path.split_once('/'))
        else {
            return Err(Error::InvalidRecord("managed path"));
        };
        if suffix.len() != 12
            || !suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
            || name != format!("{id}.{extension}")
        {
            return Err(Error::InvalidRecord("managed path"));
        }
    }
    Ok(local_file::join_slash_path(root, relative))
}

pub(super) fn trash_original(
    root: &Path,
    path: &Path,
    system_trash: &mut impl FnMut(&Path) -> io::Result<()>,
) -> Result<(), Error> {
    if !path.starts_with(root.join("originals")) {
        return Err(Error::InvalidRecord("managed original location"));
    }
    let bundle = bundle_directory(root, path);
    let path = bundle.unwrap_or(path);
    let metadata = match path.symlink_metadata() {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    if (bundle.is_some() && !metadata.is_dir())
        || (bundle.is_none() && !metadata.is_file())
        || path.canonicalize()? != path
    {
        return Err(Error::InvalidRecord("managed original location"));
    }
    system_trash(path)?;
    match path.symlink_metadata() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
        Ok(_) => Err(
            io::Error::other("The file is still in the library after moving it to trash").into(),
        ),
    }
}

pub(super) struct PublishedOriginal {
    pub path: PathBuf,
    pub(super) created: bool,
    pub missing: Vec<PathBuf>,
    pub resources: Vec<(PathBuf, [u8; 32])>,
}

pub(super) fn verify_legacy_original(
    root: &Path,
    asset: &Asset,
) -> Result<PublishedOriginal, Error> {
    use crate::managed_resources::{discover, open_resource};
    let path = &asset.path;
    if !path.starts_with(root.join("originals")) || path.canonicalize()? != *path {
        return Err(Error::InvalidRecord("legacy managed path"));
    }
    verify_published(path, asset.sha256_at_import)?;
    let parent = path
        .parent()
        .ok_or(Error::InvalidRecord("managed original location"))?;
    let stem = Path::new(&asset.display_name)
        .file_stem()
        .or_else(|| path.file_stem());
    let referenced = discover(
        asset.format,
        &mut local_file::open_read(path)?,
        parent,
        stem,
    )?;
    if bundle_directory(root, path).is_none()
        && (!referenced.local.is_empty() || !referenced.unresolved.is_empty())
    {
        return Err(Error::InvalidRecord("unbundled legacy dependencies"));
    }
    let handle = cap_primitives::fs::open_ambient_dir(parent, cap_primitives::ambient_authority())?;
    let mut missing: Vec<_> = referenced.unresolved.into_iter().collect();
    let mut resources = Vec::new();
    for relative in referenced.local {
        let mut file = match open_resource(&handle, &relative) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                missing.push(relative);
                continue;
            }
            Err(error) => return Err(error.into()),
        };
        let source = parent.join(&relative);
        if source.canonicalize()? != source {
            return Err(Error::InvalidRecord("legacy resource path"));
        }
        let metadata = file.metadata()?;
        let mut digest = Sha256::new();
        io::copy(&mut file, &mut digest)?;
        ensure_same_file(&source, &metadata)?;
        resources.push((relative, digest.finalize().into()));
    }
    Ok(PublishedOriginal {
        path: path.clone(),
        created: false,
        missing,
        resources,
    })
}

pub(super) fn copy_original(root: &Path, asset: &Asset) -> Result<PublishedOriginal, Error> {
    publish_original(root, asset, false)
}

fn publish_original(root: &Path, asset: &Asset, resume: bool) -> Result<PublishedOriginal, Error> {
    let extension = asset
        .path
        .extension()
        .and_then(|extension| extension.to_str())
        .filter(|extension| extension_valid(extension))
        .unwrap_or_else(|| asset.format.as_str());
    let destination = local_file::join_slash_path(root, &relative_path(asset.id, extension));
    let originals = root.join("originals");
    let shard = destination
        .parent()
        .ok_or(Error::InvalidRecord("managed path"))?;

    let mut source = local_file::open_read(&asset.path)?;
    let before = source.metadata()?;
    if !before.is_file() {
        return Err(Error::NotARegularFile);
    }
    let source_directory = asset
        .path
        .parent()
        .ok_or(Error::InvalidRecord("asset folder"))?;
    let resources = crate::managed_resources::discover(
        asset.format,
        &mut source,
        source_directory,
        asset.path.file_stem(),
    )?;
    source.rewind()?;
    if !resources.local.is_empty() || !resources.unresolved.is_empty() {
        ensure_directory(&originals)?;
        ensure_directory(shard)?;
        return publish_bundle(root, shard, asset, source, &before, extension, &resources);
    }
    if !resume {
        // Standalone managed imports stream directly into `content/sha256/` inside
        // `managed_content::register`, avoiding a redundant copy through `originals/`.
        if let Ok(meta) = originals.symlink_metadata()
            && !meta.is_dir()
        {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("Expected a folder at {}", originals.display()),
            )
            .into());
        }
        return Ok(PublishedOriginal {
            path: asset.path.clone(),
            created: false,
            missing: Vec::new(),
            resources: Vec::new(),
        });
    }
    ensure_directory(&originals)?;
    ensure_directory(shard)?;
    let marker = resume.then(|| conversion_marker(&destination));
    let existing = match destination.symlink_metadata() {
        Ok(_) => true,
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err(error.into()),
    };
    if let Some(marker) = &marker
        && existing
    {
        if let Err(mismatch) = verify_published(&destination, asset.sha256_at_import) {
            let previous = read_conversion_marker(marker).map_err(|_| mismatch)?;
            verify_published(&destination, previous)?;
        } else {
            ensure_same_file(&asset.path, &before)?;
            sync_original_directories(root, &originals, shard)?;
            return Ok(PublishedOriginal {
                path: destination,
                created: false,
                missing: Vec::new(),
                resources: Vec::new(),
            });
        }
    }

    let mut stage = tempfile::NamedTempFile::with_prefix_in(".incoming-", shard)?;
    let mut source = source.take(before.len());
    let mut digest = Sha256::new();
    {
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
        let mut writer = HashingWriter {
            inner: stage.as_file_mut(),
            hash: &mut digest,
        };
        io::copy(&mut source, &mut writer)?;
    }
    if source.limit() != 0 {
        return Err(Error::FileChanged);
    }
    ensure_same_file(&asset.path, &before)?;
    RealFs.sync(stage.as_file())?;
    let copied: [u8; 32] = digest.finalize().into();
    if copied != asset.sha256_at_import {
        return Err(Error::FileChanged);
    }
    if let Some(marker) = marker {
        if existing {
            // Only replace the same bytes whose ownership was verified before staging.
            verify_published(&destination, read_conversion_marker(&marker)?)?;
            remove_uncommitted_original(&destination)?;
            RealFs.sync_dir(shard)?;
        }
        let mut record = tempfile::NamedTempFile::with_prefix_in(".conversion-", shard)?;
        record.write_all(&copied)?;
        RealFs.sync(record.as_file())?;
        drop(record.persist(marker).map_err(|error| error.error)?);
        sync_original_directories(root, &originals, shard)?;
    }
    drop(
        stage
            .persist_noclobber(&destination)
            .map_err(|error| error.error)?,
    );
    if let Err(error) = sync_original_directories(root, &originals, shard) {
        remove_uncommitted_original(&destination)?;
        return Err(error.into());
    }
    Ok(PublishedOriginal {
        path: destination,
        created: true,
        missing: Vec::new(),
        resources: Vec::new(),
    })
}

fn conversion_marker(path: &Path) -> PathBuf {
    path.with_extension(format!(
        "{}.conversion-sha256",
        path.extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or_default()
    ))
}

fn read_conversion_marker(path: &Path) -> io::Result<[u8; 32]> {
    let metadata = path.symlink_metadata()?;
    if !metadata.is_file() || metadata.len() != 32 {
        return Err(io::Error::other("Invalid conversion record"));
    }
    let mut digest = [0; 32];
    local_file::open_read(path)?.read_exact(&mut digest)?;
    Ok(digest)
}

pub(super) fn bundle_directory<'a>(root: &Path, path: &'a Path) -> Option<&'a Path> {
    (path
        .strip_prefix(root.join("originals"))
        .ok()?
        .components()
        .count()
        == 3)
        .then(|| path.parent())
        .flatten()
}

pub(super) fn discard_original(root: &Path, path: &Path) -> io::Result<()> {
    if let Some(directory) = bundle_directory(root, path) {
        match fs::remove_dir_all(directory) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    } else {
        remove_uncommitted_original(path)
    }
}

fn publish_bundle(
    root: &Path,
    shard: &Path,
    asset: &Asset,
    source: fs::File,
    before: &fs::Metadata,
    extension: &str,
    resources: &crate::managed_resources::Resources,
) -> Result<PublishedOriginal, Error> {
    use crate::managed_resources::{discover, open_resource, resource_error};
    let source_directory = asset
        .path
        .parent()
        .ok_or(Error::InvalidRecord("asset folder"))?;
    let handle = cap_primitives::fs::open_ambient_dir(
        source_directory,
        cap_primitives::ambient_authority(),
    )?;
    let mut snapshots = Vec::with_capacity(resources.local.len());
    let mut missing: Vec<_> = resources.unresolved.iter().cloned().collect();
    for relative in &resources.local {
        match open_resource(&handle, relative) {
            Ok(resource) => snapshots.push((relative, resource.metadata()?)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => missing.push(relative.clone()),
            Err(error) => return Err(resource_error(relative, error).into()),
        }
    }
    let id = asset.id.simple();
    let bundle = tempfile::Builder::new()
        .prefix(&format!("{id}-"))
        .rand_bytes(12)
        .tempdir_in(shard)?;
    let primary = bundle.path().join(format!("{id}.{extension}"));
    copy_checked(source, &primary, before.len())?;
    ensure_same_file(&asset.path, before)?;
    verify_published(&primary, asset.sha256_at_import)?;

    let mut directories = std::collections::BTreeSet::new();
    let mut verified_resources = Vec::with_capacity(snapshots.len());
    for (relative, before) in &snapshots {
        let resource =
            open_resource(&handle, relative).map_err(|error| resource_error(relative, error))?;
        ensure_same_file(&source_directory.join(relative), before)?;
        let copy = bundle.path().join(relative);
        let parent = copy
            .parent()
            .ok_or(Error::InvalidRecord("resource directory"))?;
        fs::create_dir_all(parent)?;
        let digest = copy_checked(resource, &copy, before.len())?;
        verified_resources.push(((*relative).clone(), digest));
        for directory in parent.ancestors().take_while(|path| *path != bundle.path()) {
            directories.insert(directory.to_path_buf());
        }
    }
    for (relative, before) in snapshots {
        ensure_same_file(&source_directory.join(relative), &before)?;
    }
    ensure_same_file(&asset.path, before)?;
    if discover(
        asset.format,
        &mut local_file::open_read(&primary)?,
        bundle.path(),
        asset.path.file_stem(),
    )? != *resources
    {
        return Err(Error::FileChanged);
    }
    for directory in directories.iter().rev() {
        RealFs.sync_dir(directory)?;
    }
    RealFs.sync_dir(bundle.path())?;
    sync_original_directories(root, &root.join("originals"), shard)?;
    let _ = bundle.keep();
    Ok(PublishedOriginal {
        path: primary,
        created: true,
        missing,
        resources: verified_resources,
    })
}

pub(super) fn copy_checked(
    mut source: fs::File,
    destination: &Path,
    length: u64,
) -> Result<[u8; 32], Error> {
    let mut input = (&mut source).take(length);
    let mut file = fs::File::create_new(destination)?;
    io::copy(&mut input, &mut file)?;
    if input.limit() != 0 {
        return Err(Error::FileChanged);
    }
    RealFs.sync(&file)?;
    drop(file);
    source.rewind()?;
    let mut input = source.take(length);
    let mut digest = Sha256::new();
    io::copy(&mut input, &mut digest)?;
    if input.limit() != 0 {
        return Err(Error::FileChanged);
    }
    let digest = digest.finalize().into();
    verify_published(destination, digest)?;
    Ok(digest)
}

fn verify_source_resources(
    format: crate::Format,
    source: &Path,
    root: &Path,
    expected: &[(PathBuf, [u8; 32])],
) -> Result<(), Error> {
    use crate::managed_resources::{discover, open_resource, resource_error};
    let source_dir = source
        .parent()
        .ok_or(Error::InvalidRecord("asset folder"))?;
    let resources = discover(
        format,
        &mut local_file::open_read(source)?,
        source_dir,
        source.file_stem(),
    )?;
    if !resources.unresolved.is_empty() || resources.local.len() != expected.len() {
        return Err(Error::FileChanged);
    }
    let source_root =
        cap_primitives::fs::open_ambient_dir(source_dir, cap_primitives::ambient_authority())?;
    for (relative, digest) in expected {
        if !resources.local.contains(relative) {
            return Err(Error::FileChanged);
        }
        let mut file = open_resource(&source_root, relative)
            .map_err(|error| resource_error(relative, error))?;
        let before = file.metadata()?;
        let mut hash = Sha256::new();
        io::copy(&mut file, &mut hash)?;
        ensure_same_file(&source_dir.join(relative), &before)?;
        if <[u8; 32]>::from(hash.finalize()) != *digest {
            return Err(Error::FileChanged);
        }
        verify_published(
            &crate::managed_content::content_path(root, *digest),
            *digest,
        )?;
    }
    Ok(())
}

pub(super) fn remove_uncommitted_original(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn sync_original_directories(root: &Path, originals: &Path, shard: &Path) -> io::Result<()> {
    RealFs.sync_dir(shard)?;
    RealFs.sync_dir(originals)?;
    RealFs.sync_dir(root)
}

pub(super) fn verify_published(path: &Path, expected: [u8; 32]) -> Result<(), Error> {
    verified_file(path, expected).map(drop)
}

fn verified_file(path: &Path, expected: [u8; 32]) -> Result<fs::File, Error> {
    if !path.symlink_metadata()?.is_file() {
        return Err(Error::NotARegularFile);
    }
    let file = local_file::open_read(path)?;
    let before = file.metadata()?;
    let mut reader = file.take(before.len());
    let mut digest = Sha256::new();
    io::copy(&mut reader, &mut digest)?;
    let actual: [u8; 32] = digest.finalize().into();
    ensure_same_file(path, &before)?;
    if reader.limit() != 0 || actual != expected {
        return Err(
            io::Error::other("A previous conversion copy differs from the original").into(),
        );
    }
    Ok(reader.into_inner())
}

pub(super) fn ensure_directory(path: &Path) -> io::Result<()> {
    match fs::create_dir(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            if fs::symlink_metadata(path)?.is_dir() {
                Ok(())
            } else {
                Err(error)
            }
        }
        Err(error) => Err(error),
    }
}
