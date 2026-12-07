//! Outbound drag-out path resolution and staging for both Linked and Managed libraries.
//!
//! `craft::ui::runtime::drag` (in `craft-libs` rev `90e1437`) supports in-process and
//! cross-viewport drag-and-drop plus inbound OS file drops (`OsFiles`), but does not yet
//! expose a safe outbound OS drag-and-drop initiator (`NSDraggingSession`, `DoDragDrop`, or
//! `wl_data_source`/XDND). AssetCraft forbids new `unsafe` code outside Windows Shell COM
//! trash handling, so outbound drags currently operate across AssetCraft's own views and
//! File Browser drop targets while staging Managed assets cleanly into a desktop-owned
//! temporary directory with automatic cleanup.

use assetcraft::{Catalog, LibraryKind};
#[cfg(test)]
use futures_executor::block_on;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;
use uuid::Uuid;

/// Whether `craft::ui::runtime::drag` currently exposes an OS-level outbound file drag initiator.
#[cfg(test)]
pub(super) const OUTBOUND_OS_DRAG_SUPPORTED: bool = false;

#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum OutboundDragOutcome {
    /// OS outbound drag session is not yet exposed by `craft::ui::runtime::drag`.
    /// The resolved/materialized file paths are ready for in-app drag targets or future OS handoff.
    UnsupportedByRuntime { staged_paths: Vec<PathBuf> },
}

/// Desktop-owned staging directory for materializing Managed library assets during drag-out.
/// Dropped automatically when switching libraries or exiting the app (zero temp leaks).
#[derive(Default)]
pub(super) struct OutboundDragStaging {
    dir: Option<TempDir>,
}

impl OutboundDragStaging {
    pub(super) fn clear(&mut self) {
        self.dir = None;
    }

    fn ensure_dir(&mut self) -> Result<&Path, String> {
        if self.dir.is_none() {
            let temp = tempfile::Builder::new()
                .prefix("assetcraft-drag-out-")
                .tempdir()
                .map_err(|err| format!("Could not create drag-out staging folder: {err}"))?;
            self.dir = Some(temp);
        }
        self.dir
            .as_ref()
            .map(TempDir::path)
            .ok_or_else(|| "Drag-out staging folder unavailable".to_owned())
    }

    /// Resolve selected Library assets to concrete filesystem paths for outbound drag-out.
    /// - `LibraryKind::Linked`: returns existing live file paths.
    /// - `LibraryKind::Managed`: materializes each asset into a desktop-owned temporary folder.
    #[cfg(test)]
    pub(super) fn prepare_library_paths(
        &mut self,
        catalog_path: &Path,
        kind: LibraryKind,
        asset_ids: &[Uuid],
    ) -> Result<Vec<PathBuf>, String> {
        if asset_ids.is_empty() {
            return Ok(Vec::new());
        }
        let staging_root = if kind == LibraryKind::Managed {
            Some(self.ensure_dir()?.to_path_buf())
        } else {
            None
        };

        block_on(async move {
            let mut catalog = Catalog::open_read_only(catalog_path)
                .await
                .map_err(|err| err.to_string())?;
            let mut paths = Vec::with_capacity(asset_ids.len());
            for &id in asset_ids {
                let asset = catalog.asset(id).await.map_err(|err| err.to_string())?;
                let Some((asset, _)) = asset else { continue };
                match (&staging_root, kind) {
                    (Some(root), LibraryKind::Managed) => {
                        let slot = root.join(id.to_string());
                        if let Some(materialized) = catalog
                            .materialize_managed_asset(id, &slot)
                            .await
                            .map_err(|err| err.to_string())?
                        {
                            paths.push(materialized);
                        } else if asset.path.is_file() {
                            paths.push(asset.path);
                        }
                    }
                    _ => {
                        if asset.path.is_file() {
                            paths.push(asset.path);
                        }
                    }
                }
            }
            catalog.close().await.map_err(|err| err.to_string())?;
            Ok(paths)
        })
    }
}

/// Hook for initiating a native OS outbound file drag once `craft::ui::runtime::drag` supports it.
#[cfg(test)]
pub(super) fn begin_outbound_os_drag(paths: &[PathBuf]) -> OutboundDragOutcome {
    let _ = OUTBOUND_OS_DRAG_SUPPORTED;
    OutboundDragOutcome::UnsupportedByRuntime {
        staged_paths: paths.to_vec(),
    }
}

fn unique_destination_path(dest_dir: &Path, file_name: &str) -> PathBuf {
    let candidate = dest_dir.join(file_name);
    if !candidate.exists() {
        return candidate;
    }
    let path = Path::new(file_name);
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("asset");
    let ext = path.extension().and_then(|e| e.to_str());
    for index in 2..10_000usize {
        let next_name = match ext {
            Some(ext) => format!("{stem} ({index}).{ext}"),
            None => format!("{stem} ({index})"),
        };
        let next = dest_dir.join(next_name);
        if !next.exists() {
            return next;
        }
    }
    dest_dir.join(format!("{stem}-{}", Uuid::new_v4()))
}

/// Non-destructively copy/export selected Library assets (Linked or Managed) into a destination folder
/// (e.g. when dragging Library assets onto a File Browser folder).
pub(super) async fn export_library_assets_to_folder(
    catalog_path: &Path,
    kind: LibraryKind,
    asset_ids: &[Uuid],
    destination_dir: &Path,
) -> Result<usize, String> {
    if asset_ids.is_empty() {
        return Ok(0);
    }
    if !destination_dir.is_dir() {
        return Err(format!(
            "Destination {} is not a directory",
            destination_dir.display()
        ));
    }

    let mut staging = OutboundDragStaging::default();
    let exported = async {
        let mut catalog = Catalog::open_read_only(catalog_path)
            .await
            .map_err(|err| err.to_string())?;
        let mut copied = 0usize;
        for &id in asset_ids {
            let asset = catalog.asset(id).await.map_err(|err| err.to_string())?;
            let Some((asset, _)) = asset else { continue };
            let source_path = if kind == LibraryKind::Managed {
                let stage_root = staging.ensure_dir()?.join(id.to_string());
                match catalog
                    .materialize_managed_asset(id, &stage_root)
                    .await
                    .map_err(|err| err.to_string())?
                {
                    Some(materialized) => materialized,
                    None => asset.path.clone(),
                }
            } else {
                asset.path.clone()
            };

            if !source_path.is_file() {
                continue;
            }
            let file_name = source_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(&asset.display_name);
            let target = unique_destination_path(destination_dir, file_name);
            fs::copy(&source_path, &target).map_err(|err| {
                format!(
                    "Could not copy {} to {}: {err}",
                    source_path.display(),
                    target.display()
                )
            })?;
            copied += 1;
        }
        catalog.close().await.map_err(|err| err.to_string())?;
        Ok::<usize, String>(copied)
    }
    .await;
    staging.clear();
    exported
}

#[cfg(test)]
mod tests {
    use super::*;
    use assetcraft::Appearance;

    const PNG: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x00, 0x00, 0x00, 0x00, 0x3a,
        0x7e, 0x9b, 0x55, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0xda, 0x63, 0x70,
        0x03, 0x00, 0x00, 0x48, 0x00, 0x47, 0xe6, 0xdf, 0xdc, 0x2f, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];

    #[test]
    fn outbound_drag_staging_and_export_work_for_linked_and_managed() {
        for kind in [LibraryKind::Linked, LibraryKind::Managed] {
            let root = tempfile::tempdir().unwrap();
            let src = root.path().join("sample.png");
            fs::write(&src, PNG).unwrap();
            let catalog_path = match kind {
                LibraryKind::Linked => root.path().join("linked.sqlite"),
                LibraryKind::Managed => {
                    let pkg = root.path().join("Managed.assetcraft");
                    fs::create_dir_all(&pkg).unwrap();
                    pkg.join("catalog.sqlite")
                }
            };
            let asset_id = block_on(async {
                let mut catalog = Catalog::create_with_kind(
                    &catalog_path,
                    "Drag Test",
                    &Appearance::default(),
                    kind,
                )
                .await
                .unwrap();
                let outcomes = catalog.add(std::slice::from_ref(&src)).await.unwrap();
                let id = match &outcomes[0] {
                    assetcraft::Added::Imported(a) => a.id,
                    other => panic!("unexpected outcome: {other:?}"),
                };
                catalog.close().await.unwrap();
                id
            });

            let mut staging = OutboundDragStaging::default();
            let paths = staging
                .prepare_library_paths(&catalog_path, kind, &[asset_id])
                .unwrap();
            assert_eq!(paths.len(), 1);
            assert!(paths[0].is_file());
            assert_eq!(fs::read(&paths[0]).unwrap(), PNG);

            let outcome = begin_outbound_os_drag(&paths);
            assert_eq!(
                outcome,
                OutboundDragOutcome::UnsupportedByRuntime {
                    staged_paths: paths.clone()
                }
            );
            staging.clear();
            if kind == LibraryKind::Managed {
                assert!(!paths[0].exists(), "staged temp file must be cleaned up");
            }

            let export_dir = root.path().join("exported");
            fs::create_dir_all(&export_dir).unwrap();
            let copied = block_on(export_library_assets_to_folder(
                &catalog_path,
                kind,
                &[asset_id],
                &export_dir,
            ))
            .unwrap();
            assert_eq!(copied, 1);
            assert_eq!(fs::read(export_dir.join("sample.png")).unwrap(), PNG);
        }
    }
}
