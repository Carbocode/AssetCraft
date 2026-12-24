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

use crate::desktop_thumbnails::{DragPreviewPalette, Previews};
use assetcraft::{Catalog, LibraryKind};
use craft::egui::{Context, Pos2, RawInput};
use futures_executor::block_on;
#[cfg(target_os = "linux")]
use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;
use uuid::Uuid;

/// Maximum number of recent Managed staging directories retained while external apps
/// asynchronously read dropped files. All are cleaned up on library switch or app exit.
const MAX_STAGING_BATCHES: usize = 8;

/// Maximum pixel edge for native OS outbound drag preview icons.
pub(super) const DRAG_ICON_MAX_EDGE: u32 = 96;

/// Premultiplication-ready straight RGBA8 drag preview image shared by Wayland, macOS, and Windows.
#[derive(Debug, Clone)]
pub(super) struct DragIconRgba {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) rgba: Vec<u8>,
}

/// Embedded app icon fallback used only when no preview can be generated at all.
const FALLBACK_DRAG_ICON: &[u8] = include_bytes!("../../../assets/icon.png");

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum OutboundDragOutcome {
    /// Native OS drag session was initiated with these concrete filesystem paths.
    Started { staged_paths: Vec<PathBuf> },
    /// Native outbound drag could not be started (e.g. headless test or missing handle).
    Unavailable(String),
}

#[derive(Default)]
pub(super) struct StagingBatches {
    generation: u64,
    dirs: VecDeque<TempDir>,
    errors: Vec<String>,
}

/// Desktop-owned staging directories for materializing Managed library assets during drag-out.
/// Dropped automatically when switching libraries or exiting the app (zero temp leaks).
#[derive(Default)]
pub(super) struct OutboundDragStaging {
    batches: Arc<Mutex<StagingBatches>>,
    #[cfg(target_os = "linux")]
    wayland: Option<crate::desktop_drag_out_wayland::WaylandDragController>,
    #[cfg(target_os = "linux")]
    wayland_init_failed: bool,
    #[cfg(target_os = "linux")]
    wayland_bridge: crate::desktop_drag_out_wayland::WaylandSelfDragBridge,
}

impl Drop for OutboundDragStaging {
    fn drop(&mut self) {
        self.clear();
    }
}

impl OutboundDragStaging {
    pub(super) fn clear(&mut self) {
        if let Ok(mut batches) = self.batches.lock() {
            batches.generation = batches.generation.wrapping_add(1);
            batches.dirs.clear();
            batches.errors.clear();
        }
    }

    pub(super) fn take_async_errors(&self) -> Vec<String> {
        self.batches
            .lock()
            .ok()
            .map(|mut batches| std::mem::take(&mut batches.errors))
            .unwrap_or_default()
    }

    pub(super) fn is_native_wayland(&self, frame: Option<&eframe::Frame>) -> bool {
        #[cfg(target_os = "linux")]
        {
            matches!(
                frame
                    .and_then(|f| f.display_handle().ok())
                    .map(|h| h.as_raw()),
                Some(RawDisplayHandle::Wayland(_))
            )
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = frame;
            false
        }
    }

    pub(super) fn is_wayland_self_drag_active(&self) -> bool {
        #[cfg(target_os = "linux")]
        {
            self.wayland_bridge.is_active()
        }
        #[cfg(not(target_os = "linux"))]
        {
            false
        }
    }

    /// Route queued Wayland `wl_data_device` self-drag events into `raw_input` before egui
    /// processes the frame, returning `true` if the in-app drag should be cancelled (dropped outside).
    pub(super) fn apply_wayland_self_drag_raw_input(
        &mut self,
        ctx: &Context,
        raw_input: &mut RawInput,
    ) -> bool {
        #[cfg(target_os = "linux")]
        {
            let events = if let Some(controller) = &self.wayland {
                controller.set_wake_ctx(ctx.clone());
                controller.drain_self_drag_events()
            } else {
                Vec::new()
            };
            matches!(
                crate::desktop_drag_out_wayland::apply_wayland_self_drag_to_raw_input(
                    &mut self.wayland_bridge,
                    &events,
                    raw_input,
                ),
                crate::desktop_drag_out_wayland::WaylandBridgeAction::CancelInAppDrag
            )
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (ctx, raw_input);
            false
        }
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
    #[allow(clippy::too_many_arguments)]
    pub(super) fn begin_outbound_os_drag(
        &mut self,
        frame: Option<&eframe::Frame>,
        ctx: Option<&Context>,
        paths: &[PathBuf],
        preview_paths: &[PathBuf],
        previews: Option<&Previews>,
        palette: &DragPreviewPalette,
        initial_pos: Option<Pos2>,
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
                    let payloads =
                        crate::desktop_drag_out_linux::XdndPayloads::from_paths(&existing);
                    if payloads.uri_list.is_empty() {
                        return OutboundDragOutcome::Unavailable(
                            "Could not encode file URIs for drag-and-drop".to_owned(),
                        );
                    }
                    let icon_sources = if preview_paths.is_empty() {
                        &existing
                    } else {
                        preview_paths
                    };
                    let icon =
                        build_selection_drag_icon(icon_sources, existing.len(), previews, palette);
                    self.start_wayland_drag_with_payload(
                        frame,
                        wl_display.display.as_ptr(),
                        ctx,
                        crate::desktop_drag_out_wayland::WaylandDragPayload::Ready(payloads),
                        &icon,
                        initial_pos,
                        existing,
                    )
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
            let _ = (ctx, initial_pos);
            let Some(frame) = frame else {
                return OutboundDragOutcome::Unavailable(
                    "No native window handle available for outbound drag".to_owned(),
                );
            };
            let icon_sources = if preview_paths.is_empty() {
                &existing
            } else {
                preview_paths
            };
            let preview_icon = choose_drag_icon(icon_sources, existing.len(), previews, palette);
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
            let _ = (frame, ctx, preview_paths, previews, palette, initial_pos);
            OutboundDragOutcome::Unavailable(
                "Outbound OS drag-and-drop is unavailable on this platform".to_owned(),
            )
        }
    }

    /// Initiate a native Wayland drag for Managed library assets without blocking the UI thread:
    /// files are only materialized into a staging directory lazily on a background thread if an
    /// external application actually requests `wl_data_source::Event::Send`.
    #[cfg(target_os = "linux")]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn begin_outbound_wayland_managed_drag(
        &mut self,
        frame: Option<&eframe::Frame>,
        ctx: Option<&Context>,
        catalog_path: &Path,
        asset_ids: &[Uuid],
        preview_paths: &[PathBuf],
        previews: Option<&Previews>,
        palette: &DragPreviewPalette,
        initial_pos: Option<Pos2>,
    ) -> OutboundDragOutcome {
        let Some(RawDisplayHandle::Wayland(wl_display)) = frame
            .and_then(|f| f.display_handle().ok())
            .map(|h| h.as_raw())
        else {
            return OutboundDragOutcome::Unavailable(
                "No native Wayland display handle available for outbound drag".to_owned(),
            );
        };
        let generation = self
            .batches
            .lock()
            .map(|b| b.generation)
            .unwrap_or_default();
        let icon = build_selection_drag_icon(preview_paths, asset_ids.len(), previews, palette);
        let payload = crate::desktop_drag_out_wayland::WaylandDragPayload::managed_lazy(
            catalog_path.to_path_buf(),
            asset_ids.to_vec(),
            Arc::clone(&self.batches),
            generation,
            ctx.cloned(),
        );
        self.start_wayland_drag_with_payload(
            frame,
            wl_display.display.as_ptr(),
            ctx,
            payload,
            &icon,
            initial_pos,
            Vec::new(),
        )
    }

    #[cfg(target_os = "linux")]
    #[allow(clippy::too_many_arguments)]
    fn start_wayland_drag_with_payload(
        &mut self,
        frame: Option<&eframe::Frame>,
        display_ptr: *mut std::ffi::c_void,
        ctx: Option<&Context>,
        payload: crate::desktop_drag_out_wayland::WaylandDragPayload,
        icon: &DragIconRgba,
        initial_pos: Option<Pos2>,
        staged_paths: Vec<PathBuf>,
    ) -> OutboundDragOutcome {
        let window = frame
            .and_then(|f| f.window_handle().ok())
            .map(|h| h.as_raw());
        let Some(RawWindowHandle::Wayland(wl_window)) = window else {
            return OutboundDragOutcome::Unavailable(
                "No native Wayland surface handle available for outbound drag".to_owned(),
            );
        };
        if !self
            .wayland
            .as_ref()
            .is_some_and(|controller| controller.matches_display(display_ptr))
        {
            match crate::desktop_drag_out_wayland::WaylandDragController::connect(display_ptr) {
                Ok(controller) => {
                    self.wayland = Some(controller);
                    self.wayland_init_failed = false;
                }
                Err(err) => return OutboundDragOutcome::Unavailable(err),
            }
        }
        let controller = self
            .wayland
            .as_ref()
            .expect("wayland controller initialized");
        if let Some(ctx) = ctx {
            controller.set_wake_ctx(ctx.clone());
        }
        match controller.start_drag(wl_window.surface.as_ptr(), payload, icon) {
            Ok(()) => {
                self.wayland_bridge.begin(initial_pos);
                OutboundDragOutcome::Started { staged_paths }
            }
            Err(err) => OutboundDragOutcome::Unavailable(err),
        }
    }

    fn create_batch_dir(&mut self) -> Result<PathBuf, String> {
        let generation = self
            .batches
            .lock()
            .map(|b| b.generation)
            .unwrap_or_default();
        allocate_staging_batch_dir(&self.batches, generation)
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
        materialize_library_paths_into(catalog_path, kind, asset_ids, staging_root.as_deref())
    }
}

pub(super) fn allocate_staging_batch_dir(
    batches: &Arc<Mutex<StagingBatches>>,
    expected_generation: u64,
) -> Result<PathBuf, String> {
    let mut guard = batches
        .lock()
        .map_err(|_| "Drag-out staging lock poisoned".to_owned())?;
    if guard.generation != expected_generation {
        return Err(String::new());
    }
    let temp = tempfile::Builder::new()
        .prefix("assetcraft-drag-out-")
        .tempdir()
        .map_err(|err| format!("Could not create drag-out staging folder: {err}"))?;
    let path = temp.path().to_path_buf();
    while guard.dirs.len() >= MAX_STAGING_BATCHES {
        guard.dirs.pop_front();
    }
    guard.dirs.push_back(temp);
    Ok(path)
}

#[cfg(target_os = "linux")]
pub(super) fn record_staging_async_error(batches: &Arc<Mutex<StagingBatches>>, error: String) {
    if !error.is_empty()
        && let Ok(mut guard) = batches.lock()
    {
        guard.errors.push(error);
    }
}

/// Materialize/resolve `asset_ids` into concrete filesystem paths (using `staging_root` for Managed).
pub(super) fn materialize_library_paths_into(
    catalog_path: &Path,
    kind: LibraryKind,
    asset_ids: &[Uuid],
    staging_root: Option<&Path>,
) -> Result<Vec<PathBuf>, String> {
    block_on(async move {
        let mut catalog = Catalog::open_read_only(catalog_path)
            .await
            .map_err(|err| err.to_string())?;
        let mut paths = Vec::with_capacity(asset_ids.len());
        for &id in asset_ids {
            let asset = catalog.asset(id).await.map_err(|err| err.to_string())?;
            let Some((asset, _)) = asset else { continue };
            match (staging_root, kind) {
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

/// Build a unified drag-out preview icon (RGBA8) matching AssetCraft's in-app selection preview:
/// - Single item: aspect-preserving thumbnail from `Previews` in-memory cache (zero UI-thread
///   video/image decoding), or direct decode when `previews` is `None` (tests/headless).
/// - Multiple items: 96×96 fanned card stack of up to 3 real item previews + top-right count badge.
pub(super) fn build_selection_drag_icon(
    preview_paths: &[PathBuf],
    total_count: usize,
    previews: Option<&Previews>,
    palette: &DragPreviewPalette,
) -> DragIconRgba {
    let count = total_count.max(preview_paths.len());
    let resolve_item = |path: &Path, edge: u32| -> Option<(u32, u32, Vec<u8>)> {
        if let Some(cache) = previews {
            Some(cache.cached_drag_icon_rgba(path, edge, palette))
        } else {
            crate::desktop_thumbnails::decode_drag_icon_rgba(path, edge, palette)
        }
    };

    if count == 1
        && let Some(first) = preview_paths.first()
        && let Some((width, height, rgba)) = resolve_item(first, DRAG_ICON_MAX_EDGE)
        && width > 0
        && height > 0
        && rgba.len() == (width as usize) * (height as usize) * 4
    {
        return DragIconRgba {
            width,
            height,
            rgba,
        };
    }

    if count > 1 && !preview_paths.is_empty() {
        return composite_multi_selection_drag_icon(preview_paths, count, previews, palette);
    }

    fallback_app_drag_icon()
}

fn fallback_app_drag_icon() -> DragIconRgba {
    let size = 48u32;
    if let Ok(img) = image::load_from_memory(FALLBACK_DRAG_ICON) {
        let thumb = img.thumbnail_exact(size, size).to_rgba8();
        return DragIconRgba {
            width: size,
            height: size,
            rgba: thumb.into_raw(),
        };
    }
    let mut rgba = vec![0u8; (size * size * 4) as usize];
    for chunk in rgba.as_chunks_mut::<4>().0 {
        *chunk = [0x80, 0xA0, 0xC8, 0xE6];
    }
    DragIconRgba {
        width: size,
        height: size,
        rgba,
    }
}

fn composite_multi_selection_drag_icon(
    paths: &[PathBuf],
    count: usize,
    previews: Option<&Previews>,
    palette: &DragPreviewPalette,
) -> DragIconRgba {
    let side = DRAG_ICON_MAX_EDGE;
    let mut canvas = vec![0u8; (side * side * 4) as usize];
    let card_slot = (side as f32 * 0.62).round();
    let pad = 3.0f32;
    let offset = side as f32 * 0.07;
    let placement: &[(f32, f32, f32)] = match count {
        2 => &[(1.0, 0.55, 0.12), (-1.0, -0.55, -0.15)],
        _ => &[(0.9, 0.85, 0.09), (-1.2, 0.0, -0.15), (0.55, -1.25, 0.16)],
    };

    let item_edge = (card_slot as u32).clamp(32, 64);
    for (path, &(ox, oy, angle)) in paths.iter().zip(placement.iter()).rev() {
        let (tw, th, thumb) = if let Some(cache) = previews {
            cache.cached_drag_icon_rgba(path, item_edge, palette)
        } else {
            crate::desktop_thumbnails::decode_drag_icon_rgba(path, item_edge, palette)
                .unwrap_or_else(|| {
                    let fb = fallback_app_drag_icon();
                    (fb.width, fb.height, fb.rgba)
                })
        };
        let cx = side as f32 * 0.5 + ox * offset;
        let cy = side as f32 * 0.5 + oy * offset;

        // Fit thumbnail inside `card_slot - 2*pad` preserving aspect ratio.
        let inner_max = (card_slot - pad * 2.0).max(16.0);
        let scale = (inner_max / tw.max(1) as f32).min(inner_max / th.max(1) as f32);
        let pic_w = (tw as f32 * scale).max(10.0);
        let pic_h = (th as f32 * scale).max(10.0);
        let card_hw = pic_w * 0.5 + pad;
        let card_hh = pic_h * 0.5 + pad;

        draw_rotated_preview_card(
            &mut canvas,
            side,
            cx,
            cy,
            angle,
            card_hw,
            card_hh,
            pic_w * 0.5,
            pic_h * 0.5,
            tw,
            th,
            &thumb,
            palette,
        );
    }

    draw_count_badge(&mut canvas, side, count, palette);

    DragIconRgba {
        width: side,
        height: side,
        rgba: canvas,
    }
}

fn blend_pixel(dst: &mut [u8], src: [u8; 4]) {
    let sa = src[3] as f32 / 255.0;
    if sa <= 0.0 {
        return;
    }
    if sa >= 1.0 {
        dst.copy_from_slice(&src);
        return;
    }
    let da = dst[3] as f32 / 255.0;
    let out_a = sa + da * (1.0 - sa);
    if out_a <= 0.0 {
        return;
    }
    for c in 0..3 {
        let s = src[c] as f32 / 255.0;
        let d = dst[c] as f32 / 255.0;
        let out = (s * sa + d * da * (1.0 - sa)) / out_a;
        dst[c] = (out.clamp(0.0, 1.0) * 255.0).round() as u8;
    }
    dst[3] = (out_a.clamp(0.0, 1.0) * 255.0).round() as u8;
}

#[allow(clippy::too_many_arguments)]
fn draw_rotated_preview_card(
    canvas: &mut [u8],
    side: u32,
    cx: f32,
    cy: f32,
    angle: f32,
    card_hw: f32,
    card_hh: f32,
    pic_hw: f32,
    pic_hh: f32,
    tw: u32,
    th: u32,
    thumb: &[u8],
    palette: &DragPreviewPalette,
) {
    let cos = angle.cos();
    let sin = angle.sin();
    let paper = palette.raised;
    let border = palette.frame;
    let shadow = [0u8, 0, 0, 76];

    for y in 0..side {
        for x in 0..side {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;

            // Subtle offset drop shadow beneath the rotated card.
            let sdx = px - (cx + 1.5);
            let sdy = py - (cy + 2.0);
            let slx = sdx * cos + sdy * sin;
            let sly = -sdx * sin + sdy * cos;
            let off = ((y * side + x) as usize) * 4;
            if slx.abs() <= card_hw && sly.abs() <= card_hh {
                blend_pixel(&mut canvas[off..off + 4], shadow);
            }

            // Transform pixel into card-local coordinates.
            let dx = px - cx;
            let dy = py - cy;
            let lx = dx * cos + dy * sin;
            let ly = -dx * sin + dy * cos;
            if lx.abs() > card_hw || ly.abs() > card_hh {
                continue;
            }
            let is_border = (card_hw - lx.abs()) < 1.2 || (card_hh - ly.abs()) < 1.2;
            if is_border {
                blend_pixel(&mut canvas[off..off + 4], border);
                continue;
            }
            blend_pixel(&mut canvas[off..off + 4], paper);
            if lx.abs() <= pic_hw && ly.abs() <= pic_hh && tw > 0 && th > 0 {
                let u = ((lx + pic_hw) / (pic_hw * 2.0)).clamp(0.0, 1.0);
                let v = ((ly + pic_hh) / (pic_hh * 2.0)).clamp(0.0, 1.0);
                let sx = ((u * (tw - 1) as f32).round() as u32).min(tw - 1);
                let sy = ((v * (th - 1) as f32).round() as u32).min(th - 1);
                let soff = ((sy * tw + sx) as usize) * 4;
                let pixel = [
                    thumb[soff],
                    thumb[soff + 1],
                    thumb[soff + 2],
                    thumb[soff + 3],
                ];
                blend_pixel(&mut canvas[off..off + 4], pixel);
            }
        }
    }
}

fn digit_bitmap(ch: char) -> [u8; 7] {
    match ch {
        '0' => [
            0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110,
        ],
        '1' => [
            0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        '2' => [
            0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111,
        ],
        '3' => [
            0b01110, 0b10001, 0b00001, 0b00110, 0b00001, 0b10001, 0b01110,
        ],
        '4' => [
            0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010,
        ],
        '5' => [
            0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110,
        ],
        '6' => [
            0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110,
        ],
        '7' => [
            0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000,
        ],
        '8' => [
            0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110,
        ],
        '9' => [
            0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100,
        ],
        '+' => [
            0b00000, 0b00100, 0b00100, 0b11111, 0b00100, 0b00100, 0b00000,
        ],
        _ => [0; 7],
    }
}

fn draw_count_badge(canvas: &mut [u8], side: u32, count: usize, palette: &DragPreviewPalette) {
    let label = if count > 999 {
        "999+".to_owned()
    } else {
        count.to_string()
    };
    let char_w = 5u32;
    let char_h = 7u32;
    let gap = 1u32;
    let text_w = (label.len() as u32) * char_w + (label.len().saturating_sub(1) as u32) * gap;
    let pill_h = 17u32;
    let pill_w = (text_w + 10).max(pill_h);
    let x1 = side.saturating_sub(2);
    let x0 = x1.saturating_sub(pill_w);
    let y0 = 2u32;
    let y1 = (y0 + pill_h).min(side);
    let radius = pill_h as f32 * 0.5;

    let fill = palette.accent_fill;
    let ring = palette.accent_text;

    for y in y0..y1 {
        for x in x0..x1 {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let cx = px.clamp(x0 as f32 + radius, x1 as f32 - radius);
            let cy = y0 as f32 + radius;
            let dist = ((px - cx).powi(2) + (py - cy).powi(2)).sqrt();
            if dist > radius {
                continue;
            }
            let off = ((y * side + x) as usize) * 4;
            let color = if dist > radius - 1.4 { ring } else { fill };
            blend_pixel(&mut canvas[off..off + 4], color);
        }
    }

    let text_x = x0 + (pill_w.saturating_sub(text_w)) / 2;
    let text_y = y0 + (pill_h.saturating_sub(char_h)) / 2;
    for (idx, ch) in label.chars().enumerate() {
        let glyph = digit_bitmap(ch);
        let gx = text_x + (idx as u32) * (char_w + gap);
        for (row, bits) in glyph.iter().enumerate() {
            for col in 0..char_w {
                if (bits >> (char_w - 1 - col)) & 1 != 0 {
                    let px = gx + col;
                    let py = text_y + row as u32;
                    if px < side && py < side {
                        let off = ((py * side + px) as usize) * 4;
                        canvas[off..off + 4].copy_from_slice(&ring);
                    }
                }
            }
        }
    }
}

#[cfg(any(target_os = "macos", windows))]
fn choose_drag_icon(
    paths: &[PathBuf],
    total_count: usize,
    previews: Option<&Previews>,
    palette: &DragPreviewPalette,
) -> drag::Image {
    let icon = build_selection_drag_icon(paths, total_count, previews, palette);
    let mut png_bytes = Vec::new();
    let encoder = image::codecs::png::PngEncoder::new(&mut png_bytes);
    if image::ImageEncoder::write_image(
        encoder,
        &icon.rgba,
        icon.width,
        icon.height,
        image::ExtendedColorType::Rgba8,
    )
    .is_ok()
    {
        return drag::Image::Raw(png_bytes);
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

            let outcome = staging.begin_outbound_os_drag(
                None,
                None,
                &paths,
                &paths,
                None,
                &DragPreviewPalette::default(),
                None,
            );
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

    #[test]
    fn selection_drag_icon_renders_text_folder_and_multi_selection_stack() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("Shots");
        fs::create_dir_all(&folder).unwrap();
        let text = root.path().join("notes.rs");
        fs::write(&text, "fn main() {\n    println!(\"hello\");\n}\n").unwrap();
        let img = root.path().join("pixel.png");
        fs::write(&img, PNG).unwrap();

        let palette = DragPreviewPalette::default();
        let text_icon = build_selection_drag_icon(std::slice::from_ref(&text), 1, None, &palette);
        assert!(
            text_icon.height > text_icon.width,
            "A4 text page should be portrait"
        );
        assert_eq!(
            text_icon.rgba.len(),
            (text_icon.width * text_icon.height * 4) as usize
        );

        let folder_icon =
            build_selection_drag_icon(std::slice::from_ref(&folder), 1, None, &palette);
        assert!(
            folder_icon.width > folder_icon.height,
            "Folder icon should be landscape"
        );
        assert!(
            folder_icon
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .any(|px| px[3] > 0)
        );

        let multi_icon = build_selection_drag_icon(&[folder, text, img], 3, None, &palette);
        assert_eq!(multi_icon.width, DRAG_ICON_MAX_EDGE);
        assert_eq!(multi_icon.height, DRAG_ICON_MAX_EDGE);
        assert!(
            multi_icon
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .any(|px| px[3] > 0)
        );
    }

    #[test]
    fn staging_clear_invalidates_stale_generations_and_drains_tempdirs() {
        let mut staging = OutboundDragStaging::default();
        let gen0 = staging.batches.lock().unwrap().generation;
        let dir0 = allocate_staging_batch_dir(&staging.batches, gen0).expect("alloc gen0");
        assert!(dir0.exists());

        staging.clear();
        assert!(!dir0.exists(), "clear() must drop staged TempDirs");

        // Stale generation from before clear() must be rejected without allocating a new TempDir.
        assert!(allocate_staging_batch_dir(&staging.batches, gen0).is_err());
        assert!(staging.batches.lock().unwrap().dirs.is_empty());

        // Fresh generation after clear() succeeds and cleans up on Drop.
        let gen1 = staging.batches.lock().unwrap().generation;
        let dir1 = allocate_staging_batch_dir(&staging.batches, gen1).expect("alloc gen1");
        assert!(dir1.exists());
        drop(staging);
        assert!(!dir1.exists(), "Drop must drain staged TempDirs");
    }
}
