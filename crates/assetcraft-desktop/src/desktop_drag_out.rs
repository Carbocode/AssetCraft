//! Outbound OS drag-and-drop path resolution, staging, and platform initiation for both
//! Linked and Managed libraries as well as the File Browser.
//!
//! - **macOS**: native AppKit `NSDraggingSession` via `drag`.
//! - **Windows**: native Win32 OLE `DoDragDrop` (`CF_HDROP`) via `drag`.
//! - **Linux (native Wayland)**: native `wl_data_device.start_drag` + `wl_data_source`
//!   (`text/uri-list`, `x-special/gnome-copied-files`, `UTF8_STRING`, `text/plain`) via
//!   `wayland-client` attached to `winit`'s `wl_display`.
//! - **Linux (X11 / XWayland)**: pure safe-Rust XDND v5 (`text/uri-list`,
//!   `x-special/gnome-copied-files`, `UTF8_STRING`, `text/plain`) via `x11rb`.

use assetcraft::{Catalog, LibraryKind};
use futures_executor::block_on;
#[cfg(target_os = "linux")]
use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;
use uuid::Uuid;

/// Maximum number of recent Managed staging directories retained while external apps
/// asynchronously read dropped files. All are cleaned up on library switch or app exit.
const MAX_STAGING_BATCHES: usize = 4;

/// Embedded app icon fallback used as the drag preview image on macOS/Windows when the
/// dragged selection has no direct raster thumbnail.
#[cfg(any(target_os = "macos", windows))]
const FALLBACK_DRAG_ICON: &[u8] = include_bytes!("../../../assets/icon.png");

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum OutboundDragOutcome {
    /// Native OS drag session was initiated with these concrete filesystem paths.
    Started { staged_paths: Vec<PathBuf> },
    /// Native outbound drag could not be started (e.g. headless test or missing handle).
    Unavailable(String),
}

/// Desktop-owned staging directories for materializing Managed library assets during drag-out.
/// Dropped automatically when switching libraries or exiting the app (zero temp leaks).
#[derive(Default)]
pub(super) struct OutboundDragStaging {
    batches: VecDeque<TempDir>,
    #[cfg(target_os = "linux")]
    wayland: Option<crate::desktop_drag_out_wayland::WaylandDragController>,
    #[cfg(target_os = "linux")]
    wayland_init_failed: bool,
}

impl OutboundDragStaging {
    pub(super) fn clear(&mut self) {
        self.batches.clear();
    }

    /// Ensure any persistent platform drag listener (such as the native Wayland
    /// `wl_pointer` button-serial tracker) is attached to the live window display.
    pub(super) fn ensure_platform_ready(&mut self, frame: Option<&eframe::Frame>) {
        #[cfg(target_os = "linux")]
        {
            if self.wayland_init_failed {
                return;
            }
            let Some(RawDisplayHandle::Wayland(display)) = frame
                .and_then(|f| f.display_handle().ok())
                .map(|h| h.as_raw())
            else {
                return;
            };
            let display_ptr = display.display.as_ptr();
            if self
                .wayland
                .as_ref()
                .is_some_and(|controller| controller.matches_display(display_ptr))
            {
                return;
            }
            match crate::desktop_drag_out_wayland::WaylandDragController::connect(display_ptr) {
                Ok(controller) => self.wayland = Some(controller),
                Err(_) => self.wayland_init_failed = true,
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = frame;
        }
    }

    /// Initiate a native OS outbound file drag for `paths` using the active `eframe::Frame`.
    pub(super) fn begin_outbound_os_drag(
        &mut self,
        frame: Option<&eframe::Frame>,
        paths: &[PathBuf],
    ) -> OutboundDragOutcome {
        let existing: Vec<PathBuf> = paths.iter().filter(|p| p.exists()).cloned().collect();
        if existing.is_empty() {
            return OutboundDragOutcome::Unavailable("No local files available to drag".to_owned());
        }

        #[cfg(target_os = "linux")]
        {
            let display = frame
                .and_then(|f| f.display_handle().ok())
                .map(|h| h.as_raw());
            match display {
                Some(RawDisplayHandle::Wayland(wl_display)) => {
                    let window = frame
                        .and_then(|f| f.window_handle().ok())
                        .map(|h| h.as_raw());
                    let Some(RawWindowHandle::Wayland(wl_window)) = window else {
                        return OutboundDragOutcome::Unavailable(
                            "No native Wayland surface handle available for outbound drag"
                                .to_owned(),
                        );
                    };
                    let display_ptr = wl_display.display.as_ptr();
                    if !self
                        .wayland
                        .as_ref()
                        .is_some_and(|controller| controller.matches_display(display_ptr))
                    {
                        match crate::desktop_drag_out_wayland::WaylandDragController::connect(
                            display_ptr,
                        ) {
                            Ok(controller) => {
                                self.wayland = Some(controller);
                                self.wayland_init_failed = false;
                            }
                            Err(err) => return OutboundDragOutcome::Unavailable(err),
                        }
                    }
                    let payloads =
                        crate::desktop_drag_out_linux::XdndPayloads::from_paths(&existing);
                    if payloads.uri_list.is_empty() {
                        return OutboundDragOutcome::Unavailable(
                            "Could not encode file URIs for drag-and-drop".to_owned(),
                        );
                    }
                    match self
                        .wayland
                        .as_ref()
                        .expect("wayland controller initialized")
                        .start_drag(
                            wl_window.surface.as_ptr(),
                            payloads,
                            existing.first().map(PathBuf::as_path),
                        ) {
                        Ok(()) => OutboundDragOutcome::Started {
                            staged_paths: existing,
                        },
                        Err(err) => OutboundDragOutcome::Unavailable(err),
                    }
                }
                Some(RawDisplayHandle::Xlib(_)) | Some(RawDisplayHandle::Xcb(_)) => {
                    match crate::desktop_drag_out_linux::start_xdnd_file_drag(existing.clone()) {
                        Ok(()) => OutboundDragOutcome::Started {
                            staged_paths: existing,
                        },
                        Err(err) => OutboundDragOutcome::Unavailable(err),
                    }
                }
                _ => OutboundDragOutcome::Unavailable(
                    "No native Linux display handle available for outbound drag".to_owned(),
                ),
            }
        }

        #[cfg(any(target_os = "macos", windows))]
        {
            let Some(frame) = frame else {
                return OutboundDragOutcome::Unavailable(
                    "No native window handle available for outbound drag".to_owned(),
                );
            };
            let preview_icon = choose_drag_icon(&existing);
            let item = drag::DragItem::Files(existing.clone());
            let options = drag::Options {
                mode: drag::DragMode::Copy,
                ..drag::Options::default()
            };
            match drag::start_drag(frame, item, preview_icon, |_, _| {}, options) {
                Ok(()) => OutboundDragOutcome::Started {
                    staged_paths: existing,
                },
                Err(err) => OutboundDragOutcome::Unavailable(err.to_string()),
            }
        }

        #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
        {
            let _ = frame;
            OutboundDragOutcome::Unavailable(
                "Outbound OS drag-and-drop is unavailable on this platform".to_owned(),
            )
        }
    }

    fn create_batch_dir(&mut self) -> Result<PathBuf, String> {
        let temp = tempfile::Builder::new()
            .prefix("assetcraft-drag-out-")
            .tempdir()
            .map_err(|err| format!("Could not create drag-out staging folder: {err}"))?;
        let path = temp.path().to_path_buf();
        while self.batches.len() >= MAX_STAGING_BATCHES {
            self.batches.pop_front();
        }
        self.batches.push_back(temp);
        Ok(path)
    }

    /// Resolve selected Library assets to concrete filesystem paths for outbound drag-out.
    /// - `LibraryKind::Linked`: returns existing live file paths.
    /// - `LibraryKind::Managed`: materializes each asset into a desktop-owned temporary folder.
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
            Some(self.create_batch_dir()?)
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

#[cfg(any(target_os = "macos", windows))]
fn choose_drag_icon(paths: &[PathBuf]) -> drag::Image {
    const MAX_ICON_BYTES: u64 = 4 * 1024 * 1024;
    if let Some(path) = paths.first()
        && let Some(ext) = path.extension().and_then(|e| e.to_str())
        && matches!(
            ext.to_ascii_lowercase().as_str(),
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "ico"
        )
        && fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() <= MAX_ICON_BYTES)
    {
        return drag::Image::File(path.clone());
    }
    drag::Image::Raw(FALLBACK_DRAG_ICON.to_vec())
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
        let stage_batch = if kind == LibraryKind::Managed {
            Some(staging.create_batch_dir()?)
        } else {
            None
        };
        let mut copied = 0usize;
        for &id in asset_ids {
            let asset = catalog.asset(id).await.map_err(|err| err.to_string())?;
            let Some((asset, _)) = asset else { continue };
            let source_path = if let Some(batch) = &stage_batch {
                let stage_root = batch.join(id.to_string());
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

            let outcome = staging.begin_outbound_os_drag(None, &paths);
            assert!(
                matches!(outcome, OutboundDragOutcome::Unavailable(_)),
                "without a live frame, begin_outbound_os_drag reports Unavailable: {outcome:?}"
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
