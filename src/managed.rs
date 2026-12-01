//! Layout and verified publication of originals owned by a managed library.

use crate::{
    Asset, Catalog, Error, LibraryKind, ensure_same_file, inspect_file, local_file,
    publish_catalog, read_asset, stored_path,
};
use craft::atomic::{AtomicFs, RealFs};
use sha2::{Digest, Sha256};
use sqlx::{Connection, SqliteConnection};
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use uuid::Uuid;

impl Catalog {
    /// Convert a package in place. Published files from an interrupted attempt can be reused.
    pub async fn convert_to_managed(&mut self) -> Result<(), Error> {
        let root = package_root(&self.path)?;
        sqlx::query("PRAGMA synchronous = EXTRA")
            .execute(&mut self.db)
            .await?;
        let mut transaction = self.db.begin_with("BEGIN IMMEDIATE").await?;
        ensure_kind(&mut transaction, LibraryKind::Linked).await?;
        let mut published = Vec::new();
        let mut markers = Vec::new();
        let converted = async {
            let rows = sqlx::query("SELECT * FROM asset ORDER BY path")
                .fetch_all(&mut *transaction)
                .await?;
            for row in rows {
                let asset = read_asset(&row, None)?;
                let (relative, digest) =
                    conversion_path(&root, &asset, &mut published, &mut markers).map_err(
                        |error| io::Error::other(format!("{}: {error}", asset.path.display())),
                    )?;
                sqlx::query("UPDATE asset SET path = ?, sha256_at_import = ? WHERE id = ?")
                    .bind(relative)
                    .bind(digest.as_slice())
                    .bind(asset.id.as_bytes().as_slice())
                    .execute(&mut *transaction)
                    .await?;
            }
            sqlx::query("UPDATE library SET kind = 'managed' WHERE singleton = 1")
                .execute(&mut *transaction)
                .await?;
            Ok::<_, Error>(())
        }
        .await;
        let result = match converted {
            Ok(()) => transaction.commit().await.map_err(Error::from),
            Err(error) => {
                transaction.rollback().await?;
                Err(error)
            }
        };
        if result.is_err() && !published.is_empty() {
            let mut snapshot = self.db.begin_with("BEGIN IMMEDIATE").await?;
            let library = Self::read_library(&mut snapshot).await?;
            if library.kind == LibraryKind::Linked {
                for path in published {
                    remove_uncommitted_original(&path)?;
                }
            }
            snapshot.commit().await?;
        }
        result?;
        for marker in markers {
            let _ = remove_uncommitted_original(&marker);
        }
        self.managed_root = Some(root);
        self.library.kind = LibraryKind::Managed;
        Ok(())
    }

    /// Convert a consistent snapshot in a staging package while the source remains linked.
    pub async fn stage_managed_copy(&mut self, destination: &Path) -> Result<(), Error> {
        package_root(destination)?;
        let mut snapshot = self.db.begin_with("BEGIN IMMEDIATE").await?;
        ensure_kind(&mut snapshot, LibraryKind::Linked).await?;
        let bytes = snapshot.serialize(None).await?;
        publish_catalog(destination, &bytes)?;
        let mut staged = Self::open(destination).await?;
        staged.convert_to_managed().await?;
        staged.close().await?;
        snapshot.commit().await?;
        Ok(())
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
) -> Result<(Vec<u8>, [u8; 32]), Error> {
    let mut current = inspect_file(asset.path.clone())?;
    if current.format != asset.format {
        return Err(Error::FileChanged);
    }
    current.id = asset.id;
    let (path, created) = publish_original(root, &current, true)?;
    markers.push(conversion_marker(&path));
    if created {
        published.push(path.clone());
    }
    let relative = stored_path(&path, Some(root)).ok_or(Error::InvalidRecord("managed path"))?;
    Ok((relative, current.sha256_at_import))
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

fn relative_path(id: Uuid, extension: &str) -> String {
    let id = id.simple().to_string();
    format!("originals/{}/{id}.{extension}", &id[..2])
}

pub(super) fn resolve_path(root: &Path, id: Uuid, bytes: &[u8]) -> Result<PathBuf, Error> {
    let relative = std::str::from_utf8(bytes).map_err(|_| Error::InvalidRecord("managed path"))?;
    let extension = relative
        .rsplit_once('.')
        .map(|(_, extension)| extension)
        .filter(|extension| extension_valid(extension))
        .ok_or(Error::InvalidRecord("managed path"))?;
    if relative != relative_path(id, extension) {
        return Err(Error::InvalidRecord("managed path"));
    }
    Ok(root.join(relative))
}

pub(super) fn trash_original(
    root: &Path,
    path: &Path,
    system_trash: &mut impl FnMut(&Path) -> io::Result<()>,
) -> Result<(), Error> {
    let metadata = match path.symlink_metadata() {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    if !metadata.is_file()
        || !path.starts_with(root.join("originals"))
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

pub(super) fn copy_original(root: &Path, asset: &Asset) -> Result<PathBuf, Error> {
    publish_original(root, asset, false).map(|(path, _)| path)
}

fn publish_original(root: &Path, asset: &Asset, resume: bool) -> Result<(PathBuf, bool), Error> {
    let extension = asset
        .path
        .extension()
        .and_then(|extension| extension.to_str())
        .filter(|extension| extension_valid(extension))
        .unwrap_or_else(|| asset.format.as_str());
    let destination = root.join(relative_path(asset.id, extension));
    let originals = root.join("originals");
    let shard = destination
        .parent()
        .ok_or(Error::InvalidRecord("managed path"))?;
    ensure_directory(&originals)?;
    ensure_directory(shard)?;

    let mut source = local_file::open_read(&asset.path)?;
    let before = source.metadata()?;
    if !before.is_file() {
        return Err(Error::NotARegularFile);
    }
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
            check_model_dependencies(&mut source, asset, before.len())?;
            ensure_same_file(&asset.path, &before)?;
            sync_original_directories(root, &originals, shard)?;
            return Ok((destination, false));
        }
    }

    let mut stage = tempfile::NamedTempFile::with_prefix_in(".incoming-", shard)?;
    let mut source = source.take(before.len());
    io::copy(&mut source, stage.as_file_mut())?;
    if source.limit() != 0 {
        return Err(Error::FileChanged);
    }
    ensure_same_file(&asset.path, &before)?;
    RealFs.sync(stage.as_file())?;

    stage.as_file_mut().seek(SeekFrom::Start(0))?;
    let mut digest = Sha256::new();
    io::copy(stage.as_file_mut(), &mut digest)?;
    let copied: [u8; 32] = digest.finalize().into();
    if copied != asset.sha256_at_import {
        return Err(Error::FileChanged);
    }
    stage.as_file_mut().rewind()?;
    check_model_dependencies(stage.as_file_mut(), asset, before.len())?;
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
    Ok((destination, true))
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

fn check_model_dependencies(file: &mut fs::File, asset: &Asset, len: u64) -> Result<(), Error> {
    use crate::Format;
    const MAX_TEXT: u64 = 64 << 20;
    let external = match asset.format {
        Format::Gltf | Format::Glb => {
            let json_len = if asset.format == Format::Glb {
                let mut header = [0; 20];
                file.read_exact(&mut header)?;
                if &header[..4] != b"glTF" || &header[16..20] != b"JSON" {
                    return Err(
                        io::Error::other("Could not verify the GLB model dependencies").into(),
                    );
                }
                u64::from(u32::from_le_bytes(
                    header[12..16].try_into().unwrap_or_default(),
                ))
            } else {
                len
            };
            if asset.format == Format::Glb && json_len > len.saturating_sub(20) {
                return Err(io::Error::other("The GLB model metadata is truncated").into());
            }
            if json_len > MAX_TEXT {
                return Err(io::Error::other(
                    "Model metadata is too large to verify for Managed storage",
                )
                .into());
            }
            let json: serde_json::Value =
                serde_json::from_reader(BufReader::new(file.take(json_len)))
                    .map_err(io::Error::other)?;
            ["buffers", "images"].iter().any(|key| {
                json[key].as_array().into_iter().flatten().any(|item| {
                    item.get("uri").is_some_and(|uri| {
                        !uri.as_str().is_some_and(|uri| uri.starts_with("data:"))
                    })
                })
            })
        }
        Format::Obj => {
            if len > MAX_TEXT {
                return Err(io::Error::other(
                    "Model metadata is too large to verify for Managed storage",
                )
                .into());
            }
            let mut reader = BufReader::new(file.take(len));
            let mut line = Vec::new();
            loop {
                line.clear();
                if reader.read_until(b'\n', &mut line)? == 0 {
                    break false;
                }
                let line = line.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&line);
                if line
                    .split(|byte| byte.is_ascii_whitespace())
                    .find(|word| !word.is_empty())
                    == Some(b"mtllib")
                {
                    break true;
                }
            }
        }
        _ => false,
    };
    if external {
        return Err(io::Error::other("This model uses external resources. Keep it in a Linked library or embed its resources first").into());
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

fn verify_published(path: &Path, expected: [u8; 32]) -> Result<(), Error> {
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
    Ok(())
}

fn ensure_directory(path: &Path) -> io::Result<()> {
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
