//! Native Wayland outbound file drag-and-drop (`wl_data_device.start_drag`).
//!
//! Attaches a dedicated `wayland-client` `EventQueue` to the live `wl_display`
//! owned by `winit`/`eframe`, binds `wl_seat` + `wl_data_device_manager` +
//! `wl_pointer` to observe the compositor's implicit-grab button press serial,
//! and initiates native `wl_data_device.start_drag` sessions offering
//! `text/uri-list`, `x-special/gnome-copied-files`, `UTF8_STRING`,
//! `text/plain;charset=utf-8`, and `text/plain`.

use crate::desktop_drag_out_linux::XdndPayloads;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use std::collections::HashMap;
use std::ffi::c_void;
use std::fs::File;
use std::io::Write;
use std::os::fd::AsFd;
use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::JoinHandle;
use std::time::Duration;
use wayland_backend::sys::client::{Backend, ObjectId};
use wayland_client::protocol::wl_buffer::{self, WlBuffer};
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_data_device::{self, WlDataDevice};
use wayland_client::protocol::wl_data_device_manager::{DndAction, WlDataDeviceManager};
use wayland_client::protocol::wl_data_offer::{self, WlDataOffer};
use wayland_client::protocol::wl_data_source::{self, WlDataSource};
use wayland_client::protocol::wl_pointer::{self, ButtonState, WlPointer};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, Capability, WlSeat};
use wayland_client::protocol::wl_shm::{self, WlShm};
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum, event_created_child};

/// Fallback icon PNG rendered onto the Wayland drag surface when the dragged file
/// is not a directly decodable PNG/GIF thumbnail.
const FALLBACK_DRAG_ICON: &[u8] = include_bytes!("../../../assets/icon.png");

/// Maximum pixel edge for the Wayland drag preview surface (aspect ratio preserved).
const DRAG_ICON_MAX_EDGE: u32 = 96;

/// Pixel edge for the embedded AssetCraft fallback icon when the dragged item has no preview.
const FALLBACK_ICON_EDGE: u32 = 48;

/// Offered MIME types in preference order for Wayland file drag-and-drop.
const OFFERED_MIME_TYPES: &[&str] = &[
    "text/uri-list",
    "x-special/gnome-copied-files",
    "UTF8_STRING",
    "text/plain;charset=utf-8",
    "text/plain",
];

/// Maximum payload size written inline on the Wayland dispatch thread before
/// offloading to a short-lived writer thread so the event loop never stalls.
const INLINE_PIPE_WRITE_LIMIT: usize = 4096;

/// Opaque wrapper for raw Wayland pointers passed across thread boundaries.
///
/// The pointers (`wl_display*` and `wl_surface*`) are owned by `winit` for the
/// lifetime of the application window and are only accessed through libwayland's
/// thread-safe client APIs.
#[derive(Clone, Copy)]
struct SendPtr(usize);

impl SendPtr {
    fn new(ptr: *mut c_void) -> Self {
        Self(ptr as usize)
    }

    fn as_ptr(self) -> *mut c_void {
        self.0 as *mut c_void
    }
}

struct DragIconBuffer {
    width: i32,
    height: i32,
    argb: Vec<u8>,
}

enum DragCommand {
    StartDrag {
        surface: SendPtr,
        payloads: XdndPayloads,
        icon: DragIconBuffer,
        reply: Sender<Result<(), String>>,
    },
    Shutdown,
}

/// Persistent native Wayland drag-out controller bound to the active `wl_display`.
pub(super) struct WaylandDragController {
    display_addr: usize,
    tx: Sender<DragCommand>,
    worker: Option<JoinHandle<()>>,
}

impl WaylandDragController {
    /// Connect to the live `wl_display*` owned by `winit`/`eframe` and start
    /// listening for pointer button serials on a dedicated Wayland event queue.
    pub(super) fn connect(display_ptr: *mut c_void) -> Result<Self, String> {
        if display_ptr.is_null() {
            return Err("Wayland display pointer is null".to_owned());
        }
        let display = SendPtr::new(display_ptr);
        let (tx, rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();

        let worker = std::thread::Builder::new()
            .name("assetcraft-wayland-drag".to_owned())
            .spawn(move || run_wayland_drag_loop(display, rx, ready_tx))
            .map_err(|err| format!("Could not spawn Wayland drag thread: {err}"))?;

        match ready_rx.recv_timeout(Duration::from_secs(2)) {
            Ok(Ok(())) => Ok(Self {
                display_addr: display.0,
                tx,
                worker: Some(worker),
            }),
            Ok(Err(err)) => {
                let _ = worker.join();
                Err(err)
            }
            Err(_) => {
                let _ = tx.send(DragCommand::Shutdown);
                let _ = worker.join();
                Err("Timed out initializing Wayland drag-and-drop controller".to_owned())
            }
        }
    }

    pub(super) fn matches_display(&self, display_ptr: *mut c_void) -> bool {
        self.display_addr == display_ptr as usize
    }

    /// Initiate a native `wl_data_device.start_drag` session on `surface_ptr`.
    pub(super) fn start_drag(
        &self,
        surface_ptr: *mut c_void,
        payloads: XdndPayloads,
        preview_path: Option<&Path>,
    ) -> Result<(), String> {
        if surface_ptr.is_null() {
            return Err("Wayland surface pointer is null".to_owned());
        }
        let icon = build_drag_icon_argb8888(preview_path);
        let (reply_tx, reply_rx) = mpsc::channel();
        self.tx
            .send(DragCommand::StartDrag {
                surface: SendPtr::new(surface_ptr),
                payloads,
                icon,
                reply: reply_tx,
            })
            .map_err(|_| "Wayland drag controller thread is no longer running".to_owned())?;
        reply_rx
            .recv_timeout(Duration::from_secs(2))
            .map_err(|_| "Timed out waiting for Wayland drag initiation".to_owned())?
    }
}

impl Drop for WaylandDragController {
    fn drop(&mut self) {
        let _ = self.tx.send(DragCommand::Shutdown);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct DragIconResources {
    surface: WlSurface,
    buffer: WlBuffer,
    pool: WlShmPool,
    width: i32,
    height: i32,
    _file: File,
}

impl DragIconResources {
    fn commit(&self) {
        self.surface.attach(Some(&self.buffer), 0, 0);
        if self.surface.version() >= 4 {
            self.surface.damage_buffer(0, 0, self.width, self.height);
        } else {
            self.surface.damage(0, 0, self.width, self.height);
        }
        self.surface.commit();
    }

    fn destroy(self) {
        self.buffer.destroy();
        self.pool.destroy();
        self.surface.destroy();
    }
}

struct ActiveDrag {
    source: WlDataSource,
    payloads: XdndPayloads,
    icon: Option<DragIconResources>,
}

impl ActiveDrag {
    fn destroy(self) {
        self.source.destroy();
        if let Some(icon) = self.icon {
            icon.destroy();
        }
    }
}

struct WaylandDragState {
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    seat: Option<WlSeat>,
    pointer: Option<WlPointer>,
    data_device_manager: Option<WlDataDeviceManager>,
    data_device: Option<WlDataDevice>,
    last_button_serial: Option<u32>,
    active_sources: HashMap<ObjectId, ActiveDrag>,
}

impl WaylandDragState {
    fn new() -> Self {
        Self {
            compositor: None,
            shm: None,
            seat: None,
            pointer: None,
            data_device_manager: None,
            data_device: None,
            last_button_serial: None,
            active_sources: HashMap::new(),
        }
    }

    fn ensure_data_device(&mut self, qh: &QueueHandle<Self>) {
        if self.data_device.is_none()
            && let (Some(manager), Some(seat)) = (&self.data_device_manager, &self.seat)
        {
            self.data_device = Some(manager.get_data_device(seat, qh, ()));
        }
    }
}

impl Dispatch<WlRegistry, ()> for WaylandDragState {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" if state.compositor.is_none() => {
                    let compositor =
                        registry.bind::<WlCompositor, _, _>(name, version.min(6), qh, ());
                    state.compositor = Some(compositor);
                }
                "wl_shm" if state.shm.is_none() => {
                    let shm = registry.bind::<WlShm, _, _>(name, version.min(1), qh, ());
                    state.shm = Some(shm);
                }
                "wl_seat" if state.seat.is_none() => {
                    let seat = registry.bind::<WlSeat, _, _>(name, version.min(9), qh, ());
                    state.seat = Some(seat);
                    state.ensure_data_device(qh);
                }
                "wl_data_device_manager" if state.data_device_manager.is_none() => {
                    let manager =
                        registry.bind::<WlDataDeviceManager, _, _>(name, version.min(3), qh, ());
                    state.data_device_manager = Some(manager);
                    state.ensure_data_device(qh);
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlSeat, ()> for WaylandDragState {
    fn event(
        state: &mut Self,
        seat: &WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        {
            if caps.contains(Capability::Pointer) {
                if state.pointer.is_none() {
                    state.pointer = Some(seat.get_pointer(qh, ()));
                }
            } else if let Some(pointer) = state.pointer.take()
                && pointer.version() >= 3
            {
                pointer.release();
            }
        }
    }
}

impl Dispatch<WlPointer, ()> for WaylandDragState {
    fn event(
        state: &mut Self,
        _: &WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_pointer::Event::Button {
            serial,
            state: WEnum::Value(ButtonState::Pressed),
            ..
        } = event
        {
            state.last_button_serial = Some(serial);
        }
    }
}

impl Dispatch<WlDataDeviceManager, ()> for WaylandDragState {
    fn event(
        _: &mut Self,
        _: &WlDataDeviceManager,
        _: wayland_client::protocol::wl_data_device_manager::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlDataDevice, ()> for WaylandDragState {
    fn event(
        _: &mut Self,
        _: &WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // Destroy any inbound selection/DnD offers sent to this auxiliary data device
        // once on creation so we never leak Wayland object IDs; `winit` handles inbound drops/clipboard.
        if let wl_data_device::Event::DataOffer { id } = event {
            id.destroy();
        }
    }

    event_created_child!(WaylandDragState, WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, ()),
    ]);
}

impl Dispatch<WlDataOffer, ()> for WaylandDragState {
    fn event(
        _: &mut Self,
        _: &WlDataOffer,
        _: wl_data_offer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlDataSource, ()> for WaylandDragState {
    fn event(
        state: &mut Self,
        source: &WlDataSource,
        event: wl_data_source::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_source::Event::Send { mime_type, fd } => {
                if let Some(active) = state.active_sources.get(&source.id())
                    && let Some(bytes) = payload_for_mime(&active.payloads, &mime_type)
                {
                    let owned = bytes.to_vec();
                    let mut file = File::from(fd);
                    if owned.len() <= INLINE_PIPE_WRITE_LIMIT {
                        let _ = file.write_all(&owned);
                    } else {
                        let _ = std::thread::Builder::new()
                            .name("assetcraft-wl-dnd-send".to_owned())
                            .spawn(move || {
                                let _ = file.write_all(&owned);
                            });
                    }
                }
            }
            wl_data_source::Event::DndFinished | wl_data_source::Event::Cancelled => {
                if let Some(active) = state.active_sources.remove(&source.id()) {
                    active.destroy();
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlCompositor, ()> for WaylandDragState {
    fn event(
        _: &mut Self,
        _: &WlCompositor,
        _: wayland_client::protocol::wl_compositor::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlShm, ()> for WaylandDragState {
    fn event(
        _: &mut Self,
        _: &WlShm,
        _: wl_shm::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlShmPool, ()> for WaylandDragState {
    fn event(
        _: &mut Self,
        _: &WlShmPool,
        _: wayland_client::protocol::wl_shm_pool::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlBuffer, ()> for WaylandDragState {
    fn event(
        _: &mut Self,
        _: &WlBuffer,
        _: wl_buffer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlSurface, ()> for WaylandDragState {
    fn event(
        _: &mut Self,
        _: &WlSurface,
        _: wayland_client::protocol::wl_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

pub(super) fn payload_for_mime<'a>(
    payloads: &'a XdndPayloads,
    mime_type: &str,
) -> Option<&'a [u8]> {
    match mime_type {
        "text/uri-list" => Some(&payloads.uri_list),
        "x-special/gnome-copied-files" => Some(&payloads.gnome_copied_files),
        "UTF8_STRING" | "text/plain;charset=utf-8" | "text/plain" => Some(&payloads.plain_text),
        _ => None,
    }
}

fn run_wayland_drag_loop(
    display_ptr: SendPtr,
    rx: Receiver<DragCommand>,
    ready_tx: Sender<Result<(), String>>,
) {
    // SAFETY: `display_ptr` comes from `eframe::Frame::display_handle()` as
    // `RawDisplayHandle::Wayland`, which is the live `wl_display*` owned by `winit`
    // for the entire lifetime of the application window. `Backend::from_foreign_display`
    // borrows the display without taking ownership or disconnecting it on drop.
    let backend = unsafe { Backend::from_foreign_display(display_ptr.as_ptr().cast()) };
    let conn = Connection::from_backend(backend);
    let mut queue = conn.new_event_queue::<WaylandDragState>();
    let qh = queue.handle();
    let mut state = WaylandDragState::new();

    let display = conn.display();
    let _registry = display.get_registry(&qh, ());

    // Two roundtrips: first discovers `wl_seat` + `wl_data_device_manager`, second
    // receives `wl_seat::Event::Capabilities` so `wl_pointer` is bound immediately.
    if let Err(err) = queue.roundtrip(&mut state) {
        let _ = ready_tx.send(Err(format!("Wayland registry roundtrip failed: {err}")));
        return;
    }
    let _ = queue.roundtrip(&mut state);

    if state.data_device_manager.is_none() || state.data_device.is_none() {
        let _ = ready_tx.send(Err(
            "Wayland compositor does not advertise wl_data_device_manager/wl_seat".to_owned(),
        ));
        return;
    }
    let _ = ready_tx.send(Ok(()));

    let poll_timeout = Timespec {
        tv_sec: 0,
        tv_nsec: 15_000_000, // 15 ms
    };

    loop {
        // Process any incoming drag commands first.
        let mut shutdown = false;
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                DragCommand::StartDrag {
                    surface,
                    payloads,
                    icon,
                    reply,
                } => {
                    // Drain any freshly queued pointer button events before reading serial.
                    let _ = queue.dispatch_pending(&mut state);
                    let result = initiate_drag(&conn, &qh, &mut state, surface, payloads, &icon);
                    let _ = reply.send(result);
                }
                DragCommand::Shutdown => {
                    shutdown = true;
                    break;
                }
            }
        }
        if shutdown {
            break;
        }

        if queue.dispatch_pending(&mut state).is_err() {
            break;
        }
        let _ = conn.flush();

        if let Some(guard) = queue.prepare_read() {
            let fd = guard.connection_fd();
            let mut fds = [PollFd::new(&fd, PollFlags::IN)];
            if poll(&mut fds, Some(&poll_timeout)).is_ok_and(|ready| ready > 0) {
                let _ = guard.read();
                let _ = queue.dispatch_pending(&mut state);
            }
            // Otherwise `guard` drops and cancels the read safely without blocking `winit`.
        }
    }

    for (_, active) in state.active_sources.drain() {
        active.destroy();
    }
    if let Some(pointer) = state.pointer.take()
        && pointer.version() >= 3
    {
        pointer.release();
    }
    if let Some(device) = state.data_device.take()
        && device.version() >= 2
    {
        device.release();
    }
    let _ = conn.flush();
}

fn create_drag_icon_surface(
    qh: &QueueHandle<WaylandDragState>,
    state: &WaylandDragState,
    icon: &DragIconBuffer,
) -> Option<DragIconResources> {
    let compositor = state.compositor.as_ref()?;
    let shm = state.shm.as_ref()?;
    if icon.width <= 0 || icon.height <= 0 {
        return None;
    }
    let expected_len = (icon.width as usize)
        .checked_mul(icon.height as usize)?
        .checked_mul(4)?;
    if icon.argb.len() != expected_len {
        return None;
    }
    let mut file = tempfile::tempfile().ok()?;
    file.write_all(&icon.argb).ok()?;
    file.flush().ok()?;
    let pool = shm.create_pool(file.as_fd(), expected_len as i32, qh, ());
    let buffer = pool.create_buffer(
        0,
        icon.width,
        icon.height,
        icon.width * 4,
        wl_shm::Format::Argb8888,
        qh,
        (),
    );
    let surface = compositor.create_surface(qh, ());
    Some(DragIconResources {
        surface,
        buffer,
        pool,
        width: icon.width,
        height: icon.height,
        _file: file,
    })
}

fn rgba_to_premultiplied_argb8888(rgba: &[u8]) -> Vec<u8> {
    let mut argb = vec![0u8; rgba.len()];
    for (src, dst) in rgba.chunks_exact(4).zip(argb.chunks_exact_mut(4)) {
        let [r, g, b, a] = [src[0], src[1], src[2], src[3]];
        // Premultiply alpha for Wayland `wl_shm::Format::Argb8888` (little-endian BGRA).
        let af = u16::from(a);
        let pr = ((u16::from(r) * af + 127) / 255) as u8;
        let pg = ((u16::from(g) * af + 127) / 255) as u8;
        let pb = ((u16::from(b) * af + 127) / 255) as u8;
        dst[0] = pb;
        dst[1] = pg;
        dst[2] = pr;
        dst[3] = a;
    }
    argb
}

/// Build a premultiplied little-endian ARGB8888 drag preview from the first dragged
/// item using AssetCraft's full thumbnail decoder (JPEG, PNG, WebP, AVIF, HEIC, JXL,
/// SVG, PDF, PSD, video, Blender, etc.), falling back to the embedded AssetCraft icon.
fn build_drag_icon_argb8888(preview_path: Option<&Path>) -> DragIconBuffer {
    if let Some((width, height, rgba)) = preview_path
        .and_then(|path| crate::desktop_thumbnails::decode_drag_icon_rgba(path, DRAG_ICON_MAX_EDGE))
        && width > 0
        && height > 0
        && rgba.len() == (width as usize) * (height as usize) * 4
    {
        return DragIconBuffer {
            width: width as i32,
            height: height as i32,
            argb: rgba_to_premultiplied_argb8888(&rgba),
        };
    }

    let size = FALLBACK_ICON_EDGE;
    if let Ok(img) = image::load_from_memory(FALLBACK_DRAG_ICON) {
        let thumb = img.thumbnail_exact(size, size).to_rgba8();
        return DragIconBuffer {
            width: size as i32,
            height: size as i32,
            argb: rgba_to_premultiplied_argb8888(thumb.as_raw()),
        };
    }

    // Solid neutral fallback badge if image decoding ever fails.
    let mut argb = vec![0u8; (size * size * 4) as usize];
    for chunk in argb.chunks_exact_mut(4) {
        chunk.copy_from_slice(&[0xC8, 0xA0, 0x80, 0xE6]);
    }
    DragIconBuffer {
        width: size as i32,
        height: size as i32,
        argb,
    }
}

fn initiate_drag(
    conn: &Connection,
    qh: &QueueHandle<WaylandDragState>,
    state: &mut WaylandDragState,
    surface: SendPtr,
    payloads: XdndPayloads,
    icon_buffer: &DragIconBuffer,
) -> Result<(), String> {
    let Some(manager) = &state.data_device_manager else {
        return Err("Wayland wl_data_device_manager is unavailable".to_owned());
    };
    let Some(data_device) = &state.data_device else {
        return Err("Wayland wl_data_device is unavailable".to_owned());
    };
    let Some(serial) = state.last_button_serial else {
        return Err("No active Wayland pointer button serial for drag-and-drop".to_owned());
    };

    // SAFETY: `surface` comes from `eframe::Frame::window_handle()` as
    // `RawWindowHandle::Wayland`, which is the live `wl_surface*` owned by `winit`
    // on the same `wl_display`. `WlSurface::from_id` creates a non-owning proxy
    // handle whose `Drop` implementation does not send `wl_surface.destroy`.
    let surface_id = unsafe { ObjectId::from_ptr(WlSurface::interface(), surface.as_ptr().cast()) }
        .map_err(|err| format!("Invalid Wayland surface handle: {err}"))?;
    let origin_surface = WlSurface::from_id(conn, surface_id)
        .map_err(|err| format!("Could not resolve Wayland origin surface: {err}"))?;

    let source = manager.create_data_source(qh, ());
    for mime in OFFERED_MIME_TYPES {
        source.offer((*mime).to_owned());
    }
    if manager.version() >= 3 {
        source.set_actions(DndAction::Copy);
    }

    let icon = create_drag_icon_surface(qh, state, icon_buffer);
    let icon_surface_ref = icon.as_ref().map(|res| &res.surface);

    data_device.start_drag(Some(&source), &origin_surface, icon_surface_ref, serial);
    // Attach and commit the drag icon buffer after `start_drag` assigns the `dnd_icon` role,
    // which is required by compositors such as Mutter/GNOME Shell to map the drag surface.
    if let Some(icon) = &icon {
        icon.commit();
    }
    state.active_sources.insert(
        source.id(),
        ActiveDrag {
            source,
            payloads,
            icon,
        },
    );
    conn.flush()
        .map_err(|err| format!("Could not flush Wayland start_drag request: {err}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn payload_for_mime_maps_all_offered_types_and_rejects_unknown() {
        let payloads = XdndPayloads::from_paths(&[PathBuf::from("/tmp/example photo.png")]);
        assert_eq!(
            payload_for_mime(&payloads, "text/uri-list"),
            Some(payloads.uri_list.as_slice())
        );
        assert_eq!(
            payload_for_mime(&payloads, "x-special/gnome-copied-files"),
            Some(payloads.gnome_copied_files.as_slice())
        );
        assert_eq!(
            payload_for_mime(&payloads, "UTF8_STRING"),
            Some(payloads.plain_text.as_slice())
        );
        assert_eq!(
            payload_for_mime(&payloads, "text/plain;charset=utf-8"),
            Some(payloads.plain_text.as_slice())
        );
        assert_eq!(
            payload_for_mime(&payloads, "text/plain"),
            Some(payloads.plain_text.as_slice())
        );
        assert_eq!(payload_for_mime(&payloads, "image/png"), None);
    }

    #[test]
    fn build_drag_icon_produces_exact_argb8888_buffer() {
        let fallback = build_drag_icon_argb8888(None);
        assert_eq!(fallback.width, FALLBACK_ICON_EDGE as i32);
        assert_eq!(fallback.height, FALLBACK_ICON_EDGE as i32);
        assert_eq!(
            fallback.argb.len(),
            (FALLBACK_ICON_EDGE * FALLBACK_ICON_EDGE * 4) as usize
        );
        assert!(fallback.argb.chunks_exact(4).any(|px| px[3] > 0));
    }
}
