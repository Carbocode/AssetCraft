use crate::{Added, Catalog, Error, inspect_file, local_file};
use chrono::Utc;
use sqlx::Row;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchFolder {
    pub id: Uuid,
    pub folder_path: PathBuf,
    pub category_id: Option<Uuid>,
    pub recursive: bool,
    pub enabled: bool,
    pub created_at_unix_ms: i64,
    pub last_scan_unix_ms: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WatchScanSummary {
    pub watch_id: Uuid,
    pub folder_path: PathBuf,
    pub discovered: usize,
    pub imported: usize,
    pub skipped: usize,
    pub indexed: usize,
    pub errors: Vec<String>,
}

fn canonical_managed_root(managed_root: Option<&Path>) -> Option<PathBuf> {
    managed_root.map(|root| fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf()))
}

fn is_inside_managed_root(candidate: &Path, managed_canon: Option<&Path>) -> bool {
    managed_canon.is_some_and(|root| candidate == root || candidate.starts_with(root))
}

fn is_temporary_or_hidden_file(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if name.starts_with('.') {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    lower == "thumbs.db"
        || lower == "desktop.ini"
        || lower.ends_with(".tmp")
        || lower.ends_with(".temp")
        || lower.ends_with(".part")
        || lower.ends_with(".crdownload")
        || lower.ends_with(".download")
        || lower.ends_with(".partial")
}

fn read_watch_folder(row: &sqlx::sqlite::SqliteRow) -> Result<WatchFolder, Error> {
    let id = Uuid::from_slice(row.try_get::<&[u8], _>("id")?)
        .map_err(|_| Error::InvalidRecord("library_watch_folder.id"))?;
    let raw_path: Vec<u8> = row.try_get("folder_path")?;
    let folder_path = local_file::decode_path(raw_path)
        .ok_or(Error::InvalidRecord("library_watch_folder.folder_path"))?;
    let category_bytes: Option<Vec<u8>> = row.try_get("category_id")?;
    let category_id = match category_bytes {
        Some(bytes) => Some(
            Uuid::from_slice(&bytes)
                .map_err(|_| Error::InvalidRecord("library_watch_folder.category_id"))?,
        ),
        None => None,
    };
    let recursive: i64 = row.try_get("recursive")?;
    let enabled: i64 = row.try_get("enabled")?;
    let created_at_unix_ms: i64 = row.try_get("created_at_unix_ms")?;
    let last_scan_unix_ms: Option<i64> = row.try_get("last_scan_unix_ms")?;

    Ok(WatchFolder {
        id,
        folder_path,
        category_id,
        recursive: recursive != 0,
        enabled: enabled != 0,
        created_at_unix_ms,
        last_scan_unix_ms,
    })
}

fn collect_watch_candidates(
    root: &Path,
    recursive: bool,
    managed_canon: Option<&Path>,
    errors: &mut Vec<String>,
) -> Vec<PathBuf> {
    let mut visited_dirs: HashSet<PathBuf> = HashSet::new();
    let mut stack: Vec<PathBuf> = vec![root.to_path_buf()];
    let mut files: Vec<PathBuf> = Vec::new();

    let Ok(canon_root) = fs::canonicalize(root) else {
        return files;
    };
    visited_dirs.insert(canon_root.clone());

    while let Some(dir) = stack.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) => {
                errors.push(format!("Could not read {}: {err}", dir.display()));
                continue;
            }
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(err) => {
                    errors.push(format!("Could not read entry in {}: {err}", dir.display()));
                    continue;
                }
            };
            let path = entry.path();
            if is_temporary_or_hidden_file(&path) {
                continue;
            }
            let Ok(canon) = fs::canonicalize(&path) else {
                continue;
            };
            // Never follow symlinks escaping the watched folder root (also enforces
            // MCP `--automation-read-root` containment for every descendant).
            if !canon.starts_with(&canon_root) {
                continue;
            }
            if is_inside_managed_root(&canon, managed_canon) {
                continue;
            }
            let Ok(meta) = fs::metadata(&canon) else {
                continue;
            };
            if meta.is_dir() {
                if recursive && visited_dirs.insert(canon.clone()) {
                    stack.push(canon);
                }
            } else if meta.is_file() {
                files.push(canon);
            }
        }
    }

    files.sort();
    files.dedup();
    files
}

impl Catalog {
    /// List all configured watched folders in creation order.
    pub async fn list_watch_folders(&mut self) -> Result<Vec<WatchFolder>, Error> {
        let has_table = sqlx::query(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'library_watch_folder' LIMIT 1",
        )
        .fetch_optional(&mut self.db)
        .await?;
        if has_table.is_none() {
            return Ok(Vec::new());
        }
        let rows = sqlx::query(
            "SELECT id, folder_path, category_id, recursive, enabled, created_at_unix_ms, last_scan_unix_ms
             FROM library_watch_folder
             ORDER BY created_at_unix_ms ASC, id ASC",
        )
        .fetch_all(&mut self.db)
        .await?;
        rows.iter().map(read_watch_folder).collect()
    }

    /// Add a watched folder to this catalog (Linked or Managed).
    /// Rejects watching inside a Managed `.assetcraft` library package itself.
    pub async fn add_watch_folder(
        &mut self,
        folder_path: &Path,
        category_id: Option<Uuid>,
        recursive: bool,
    ) -> Result<WatchFolder, Error> {
        let canonical = fs::canonicalize(folder_path).map_err(|err| {
            Error::WatchFolder(format!(
                "Watched folder {} is not accessible: {err}",
                folder_path.display()
            ))
        })?;
        if !fs::metadata(&canonical)?.is_dir() {
            return Err(Error::WatchFolder(format!(
                "Watched folder {} must be an existing directory",
                folder_path.display()
            )));
        }

        let managed_canon = canonical_managed_root(self.managed_root.as_deref());
        if is_inside_managed_root(&canonical, managed_canon.as_deref()) {
            return Err(Error::WatchFolder(
                "Cannot watch a folder inside this Managed library package".to_owned(),
            ));
        }

        if let Some(cid) = category_id {
            let exists = sqlx::query("SELECT 1 FROM folder WHERE id = ? LIMIT 1")
                .bind(cid.as_bytes().as_slice())
                .fetch_optional(&mut self.db)
                .await?;
            if exists.is_none() {
                return Err(Error::CategoryMissing);
            }
        }

        let encoded = local_file::encode_path(&canonical);
        let duplicate =
            sqlx::query("SELECT 1 FROM library_watch_folder WHERE folder_path = ? LIMIT 1")
                .bind(encoded.as_slice())
                .fetch_optional(&mut self.db)
                .await?;
        if duplicate.is_some() {
            return Err(Error::WatchFolder(format!(
                "Folder {} is already watched",
                canonical.display()
            )));
        }

        let watch = WatchFolder {
            id: Uuid::new_v4(),
            folder_path: canonical,
            category_id,
            recursive,
            enabled: true,
            created_at_unix_ms: Utc::now().timestamp_millis(),
            last_scan_unix_ms: None,
        };

        sqlx::query(
            "INSERT INTO library_watch_folder
             (id, folder_path, category_id, recursive, enabled, created_at_unix_ms, last_scan_unix_ms)
             VALUES (?, ?, ?, ?, ?, ?, NULL)",
        )
        .bind(watch.id.as_bytes().as_slice())
        .bind(encoded.as_slice())
        .bind(watch.category_id.map(|c| c.as_bytes().to_vec()))
        .bind(i64::from(watch.recursive))
        .bind(i64::from(watch.enabled))
        .bind(watch.created_at_unix_ms)
        .execute(&mut self.db)
        .await?;

        Ok(watch)
    }

    /// Remove a watched folder by ID. Returns `true` if a row was deleted.
    pub async fn remove_watch_folder(&mut self, id: Uuid) -> Result<bool, Error> {
        let affected = sqlx::query("DELETE FROM library_watch_folder WHERE id = ?")
            .bind(id.as_bytes().as_slice())
            .execute(&mut self.db)
            .await?
            .rows_affected();
        Ok(affected > 0)
    }

    /// Enable or disable a watched folder by ID. Returns `true` if a row was updated.
    pub async fn set_watch_folder_enabled(
        &mut self,
        id: Uuid,
        enabled: bool,
    ) -> Result<bool, Error> {
        let affected = sqlx::query("UPDATE library_watch_folder SET enabled = ? WHERE id = ?")
            .bind(i64::from(enabled))
            .bind(id.as_bytes().as_slice())
            .execute(&mut self.db)
            .await?
            .rows_affected();
        Ok(affected > 0)
    }

    /// Non-destructively scan a watched folder, skip already-cataloged files/duplicates,
    /// import newly discovered supported assets into `category_id`, and run `index_asset`.
    /// Works identically for both Linked and Managed libraries.
    pub async fn scan_watch_folder(&mut self, id: Uuid) -> Result<WatchScanSummary, Error> {
        let row = sqlx::query(
            "SELECT id, folder_path, category_id, recursive, enabled, created_at_unix_ms, last_scan_unix_ms
             FROM library_watch_folder
             WHERE id = ?",
        )
        .bind(id.as_bytes().as_slice())
        .fetch_optional(&mut self.db)
        .await?
        .ok_or_else(|| Error::WatchFolder(format!("Watched folder `{id}` not found")))?;

        let watch = read_watch_folder(&row)?;
        let mut summary = WatchScanSummary {
            watch_id: watch.id,
            folder_path: watch.folder_path.clone(),
            ..WatchScanSummary::default()
        };

        let canonical_dir = fs::canonicalize(&watch.folder_path).map_err(|err| {
            Error::WatchFolder(format!(
                "Watched folder {} is not accessible: {err}",
                watch.folder_path.display()
            ))
        })?;
        if !fs::metadata(&canonical_dir)?.is_dir() {
            return Err(Error::WatchFolder(format!(
                "Watched folder {} is not a directory",
                watch.folder_path.display()
            )));
        }

        let managed_canon = canonical_managed_root(self.managed_root.as_deref());
        if is_inside_managed_root(&canonical_dir, managed_canon.as_deref()) {
            return Err(Error::WatchFolder(
                "Cannot scan a watched folder inside this Managed library package".to_owned(),
            ));
        }

        let candidates = collect_watch_candidates(
            &canonical_dir,
            watch.recursive,
            managed_canon.as_deref(),
            &mut summary.errors,
        );

        let mut existing_paths: HashSet<PathBuf> = HashSet::new();
        let mut existing_hashes: HashSet<[u8; 32]> = HashSet::new();
        let asset_rows = sqlx::query("SELECT path, sha256_at_import FROM asset")
            .fetch_all(&mut self.db)
            .await?;
        for asset_row in asset_rows {
            if self.managed_root.is_none() {
                let raw_path: Vec<u8> = asset_row.try_get("path")?;
                if let Some(decoded) = local_file::decode_path(raw_path) {
                    existing_paths.insert(decoded);
                }
            }
            let hash_bytes: Vec<u8> = asset_row.try_get("sha256_at_import")?;
            if let Ok(hash) = <[u8; 32]>::try_from(hash_bytes.as_slice()) {
                existing_hashes.insert(hash);
            }
        }

        let mut to_import: Vec<PathBuf> = Vec::new();
        for candidate in candidates {
            if self.managed_root.is_none() && existing_paths.contains(&candidate) {
                summary.discovered += 1;
                summary.skipped += 1;
                continue;
            }
            match inspect_file(candidate.clone()) {
                Ok(inspected) => {
                    summary.discovered += 1;
                    if !existing_hashes.insert(inspected.sha256_at_import) {
                        summary.skipped += 1;
                        continue;
                    }
                    to_import.push(candidate);
                }
                Err(Error::UnsupportedImage | Error::NotARegularFile) => {
                    // Non-asset files in a watched folder are silently ignored.
                }
                Err(err) => {
                    summary
                        .errors
                        .push(format!("{}: {err}", candidate.display()));
                }
            }
        }

        if !to_import.is_empty() {
            let (outcomes, _originals) = self
                .add_to_category_tracking_originals(&to_import, watch.category_id)
                .await?;
            for outcome in outcomes {
                match outcome {
                    Added::Imported(asset) => {
                        summary.imported += 1;
                        match self.index_asset(asset.id).await {
                            Ok(_) => summary.indexed += 1,
                            Err(err) => summary
                                .errors
                                .push(format!("index {}: {err}", asset.display_name)),
                        }
                    }
                    Added::Existing(_) => {
                        summary.skipped += 1;
                    }
                    Added::Rejected { path, error } => {
                        if !matches!(error, Error::UnsupportedImage) {
                            summary.errors.push(format!("{}: {error}", path.display()));
                        }
                    }
                }
            }
        }

        let now_ms = Utc::now().timestamp_millis();
        sqlx::query("UPDATE library_watch_folder SET last_scan_unix_ms = ? WHERE id = ?")
            .bind(now_ms)
            .bind(watch.id.as_bytes().as_slice())
            .execute(&mut self.db)
            .await?;

        Ok(summary)
    }

    /// Scan all enabled watched folders in this catalog.
    pub async fn scan_enabled_watch_folders(&mut self) -> Result<Vec<WatchScanSummary>, Error> {
        let watches = self.list_watch_folders().await?;
        let mut summaries = Vec::new();
        for watch in watches {
            if !watch.enabled {
                continue;
            }
            match self.scan_watch_folder(watch.id).await {
                Ok(summary) => summaries.push(summary),
                Err(err) => summaries.push(WatchScanSummary {
                    watch_id: watch.id,
                    folder_path: watch.folder_path,
                    errors: vec![err.to_string()],
                    ..WatchScanSummary::default()
                }),
            }
        }
        Ok(summaries)
    }
}
