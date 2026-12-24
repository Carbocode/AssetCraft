//! Native Wayland outbound file drag-and-drop (`wl_data_device.start_drag`).
//!
//! Attaches a dedicated `wayland-client` `EventQueue` to the live `wl_display`
//! owned by `winit`/`eframe`, binds `wl_seat` + `wl_data_device_manager` +
//! `wl_pointer` to observe the compositor's implicit-grab button press serial,
//! and initiates native `wl_data_device.start_drag` sessions offering
//! `text/uri-list`, `x-special/gnome-copied-files`, `UTF8_STRING`,
//! `text/plain;charset=utf-8`, and `text/plain`.

use crate::desktop_drag_out::{
    DragIconRgba, StagingBatches, allocate_staging_batch_dir, materialize_library_paths_into,
    record_staging_async_error,
};
use crate::desktop_drag_out_linux::XdndPayloads;
use assetcraft::LibraryKind;
use craft::egui::{self, Event as EguiEvent, PointerButton, Pos2, RawInput, pos2};
use std::collections::HashMap;
use std::ffi::c_void;
use std::fs::File;
use std::io::Write;
use std::os::fd::AsFd;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::Duration;
use uuid::Uuid;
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

/// Payload source for a native Wayland drag session.
pub(super) enum WaylandDragPayload {
    /// Concrete filesystem paths already encoded as XDND/URI payloads.
    Ready(XdndPayloads),
    /// Managed library assets materialized lazily on a background thread only if an
    /// external application requests `wl_data_source::Event::Send`.
    ManagedLazy(Arc<ManagedLazyPayload>),
}

pub(super) struct ManagedLazyPayload {
    catalog_path: PathBuf,
    asset_ids: Vec<Uuid>,
    batches: Arc<Mutex<StagingBatches>>,
    expected_generation: u64,
    wake_ctx: Option<craft::egui::Context>,
    resolved: OnceLock<XdndPayloads>,
}

impl WaylandDragPayload {
    pub(super) fn managed_lazy(
        catalog_path: PathBuf,
        asset_ids: Vec<Uuid>,
        batches: Arc<Mutex<StagingBatches>>,
        expected_generation: u64,
        wake_ctx: Option<craft::egui::Context>,
    ) -> Self {
        Self::ManagedLazy(Arc::new(ManagedLazyPayload {
            catalog_path,
            asset_ids,
            batches,
            expected_generation,
            wake_ctx,
            resolved: OnceLock::new(),
        }))
    }
}

impl ManagedLazyPayload {
    fn resolve(&self) -> &XdndPayloads {
        self.resolved.get_or_init(|| {
            let staging_dir =
                match allocate_staging_batch_dir(&self.batches, self.expected_generation) {
                    Ok(dir) => dir,
                    Err(err) => {
                        record_staging_async_error(&self.batches, err);
                        if let Some(ctx) = &self.wake_ctx {
                            ctx.request_repaint();
                        }
                        return XdndPayloads::from_paths(&[]);
                    }
                };
            let paths = match materialize_library_paths_into(
                &self.catalog_path,
                LibraryKind::Managed,
                &self.asset_ids,
                Some(&staging_dir),
            ) {
                Ok(paths) => paths,
                Err(err) => {
                    record_staging_async_error(&self.batches, err);
                    if let Some(ctx) = &self.wake_ctx {
                        ctx.request_repaint();
                    }
                    Vec::new()
                }
            };
            XdndPayloads::from_paths(&paths)
        })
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
        payloads: WaylandDragPayload,
        icon: DragIconBuffer,
        reply: Sender<Result<(), String>>,
    },
    Shutdown,
}

fn drag_debug_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("ASSETCRAFT_DRAG_DEBUG").is_some())
}

/// Wayland compositor drag events routed back to egui while AssetCraft owns an active
/// native `wl_data_device.start_drag` session, enabling Nautilus-like seamless in-app and
/// cross-app drag-and-drop (including leaving and re-entering the window).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum WaylandSelfDragEvent {
    Enter { x: f32, y: f32 },
    Motion { x: f32, y: f32 },
    Leave,
    Drop,
    Ended,
}

/// Action returned by `apply_wayland_self_drag_to_raw_input` for the desktop shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WaylandBridgeAction {
    None,
    /// Native drag finished outside the window (or was cancelled): cancel the in-app drag state.
    CancelInAppDrag,
}

/// Pure, deterministically testable bridge state that translates Wayland `wl_data_device`
/// self-drag events into synthetic `egui::RawInput` pointer events.
#[derive(Debug, Default)]
pub(super) struct WaylandSelfDragBridge {
    active: bool,
    last_pos: Option<Pos2>,
    dropped_inside: bool,
    suppress_next_external_drop_frame: bool,
}

impl WaylandSelfDragBridge {
    pub(super) fn begin(&mut self, initial_pos: Option<Pos2>) {
        self.active = true;
        self.last_pos = initial_pos;
        self.dropped_inside = false;
        self.suppress_next_external_drop_frame = false;
    }

    pub(super) fn is_active(&self) -> bool {
        self.active
    }
}

/// Translate queued `WaylandSelfDragEvent`s into `egui::RawInput` pointer events while
/// suppressing duplicate `winit` `PointerGone`/`DroppedFile` events during a self-drag.
pub(super) fn apply_wayland_self_drag_to_raw_input(
    bridge: &mut WaylandSelfDragBridge,
    events: &[WaylandSelfDragEvent],
    raw_input: &mut RawInput,
) -> WaylandBridgeAction {
    if !bridge.active && events.is_empty() {
        if bridge.suppress_next_external_drop_frame {
            raw_input.dropped_files.clear();
            raw_input.hovered_files.clear();
            bridge.suppress_next_external_drop_frame = false;
        }
        return WaylandBridgeAction::None;
    }

    // Safety net: Wayland grabs all pointer buttons during an active DnD session, so if `winit`
    // delivers a fresh button press, no Wayland self-drag can still be active. Reset immediately
    // so the UI can never get stuck ignoring clicks even if a compositor omits `Cancelled`/`DndFinished`.
    if bridge.active
        && raw_input
            .events
            .iter()
            .any(|ev| matches!(ev, EguiEvent::PointerButton { pressed: true, .. }))
    {
        if drag_debug_enabled() {
            eprintln!(
                "[wayland-drag] safety reset: fresh PointerButton(pressed=true) while active"
            );
        }
        bridge.active = false;
        bridge.dropped_inside = false;
        return WaylandBridgeAction::CancelInAppDrag;
    }

    // Never let `winit`'s own DnD events for our self-drag trigger external-file import.
    raw_input.dropped_files.clear();
    raw_input.hovered_files.clear();

    // While Wayland owns the drag grab, strip `winit`'s `PointerGone` (from `wl_pointer::leave`)
    // and any synthetic primary-button release so our `wl_data_device` events stay authoritative.
    if bridge.active {
        raw_input.events.retain(|ev| {
            !matches!(
                ev,
                EguiEvent::PointerGone
                    | EguiEvent::PointerButton {
                        button: PointerButton::Primary,
                        pressed: false,
                        ..
                    }
            )
        });
    }

    let mut action = WaylandBridgeAction::None;
    for &event in events {
        match event {
            WaylandSelfDragEvent::Enter { x, y } | WaylandSelfDragEvent::Motion { x, y } => {
                let pos = pos2(x, y);
                bridge.last_pos = Some(pos);
                // Coalesce consecutive Motion events within the same frame to avoid egui input lag.
                if let Some(EguiEvent::PointerMoved(prev)) = raw_input.events.last_mut() {
                    *prev = pos;
                } else {
                    raw_input.events.push(EguiEvent::PointerMoved(pos));
                }
            }
            WaylandSelfDragEvent::Leave => {
                raw_input.events.push(EguiEvent::PointerGone);
            }
            WaylandSelfDragEvent::Drop => {
                bridge.dropped_inside = true;
                bridge.suppress_next_external_drop_frame = true;
                if let Some(pos) = bridge.last_pos {
                    raw_input.events.push(EguiEvent::PointerMoved(pos));
                    raw_input.events.push(EguiEvent::PointerButton {
                        pos,
                        button: PointerButton::Primary,
                        pressed: false,
                        modifiers: egui::Modifiers::NONE,
                    });
                }
            }
            WaylandSelfDragEvent::Ended => {
                let dropped_inside = bridge.dropped_inside;
                bridge.active = false;
                bridge.dropped_inside = false;
                bridge.suppress_next_external_drop_frame = true;
                if !dropped_inside {
                    action = WaylandBridgeAction::CancelInAppDrag;
                }
            }
        }
    }
    action
}

struct SharedEventSink {
    events: Mutex<Vec<WaylandSelfDragEvent>>,
    wake_ctx: Mutex<Option<egui::Context>>,
}

impl SharedEventSink {
    fn new() -> Self {
        Self {
            events: Mutex::new(Vec::new()),
            wake_ctx: Mutex::new(None),
        }
    }

    fn set_wake_ctx(&self, ctx: egui::Context) {
        if let Ok(mut guard) = self.wake_ctx.lock() {
            *guard = Some(ctx);
        }
    }

    fn push(&self, event: WaylandSelfDragEvent) {
        if let Ok(mut guard) = self.events.lock() {
            guard.push(event);
        }
        if let Ok(guard) = self.wake_ctx.lock()
            && let Some(ctx) = guard.as_ref()
        {
            ctx.request_repaint();
        }
    }

    fn drain(&self) -> Vec<WaylandSelfDragEvent> {
        self.events
            .lock()
            .map(|mut guard| std::mem::take(&mut *guard))
            .unwrap_or_default()
    }
}

/// Persistent native Wayland drag-out controller bound to the active `wl_display`.
pub(super) struct WaylandDragController {
    display_addr: usize,
    tx: Sender<DragCommand>,
    sink: Arc<SharedEventSink>,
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
        let sink = Arc::new(SharedEventSink::new());
        let worker_sink = Arc::clone(&sink);

        let worker = std::thread::Builder::new()
            .name("assetcraft-wayland-drag".to_owned())
            .spawn(move || run_wayland_drag_loop(display, rx, ready_tx, worker_sink))
            .map_err(|err| format!("Could not spawn Wayland drag thread: {err}"))?;

        match ready_rx.recv_timeout(Duration::from_secs(2)) {
            Ok(Ok(())) => Ok(Self {
                display_addr: display.0,
                tx,
                sink,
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

    pub(super) fn set_wake_ctx(&self, ctx: egui::Context) {
        self.sink.set_wake_ctx(ctx);
    }

    pub(super) fn drain_self_drag_events(&self) -> Vec<WaylandSelfDragEvent> {
        self.sink.drain()
    }

    /// Initiate a native `wl_data_device.start_drag` session on `surface_ptr`.
    pub(super) fn start_drag(
        &self,
        surface_ptr: *mut c_void,
        payloads: WaylandDragPayload,
        icon: &DragIconRgba,
    ) -> Result<(), String> {
        if surface_ptr.is_null() {
            return Err("Wayland surface pointer is null".to_owned());
        }
        let icon = build_drag_icon_argb8888(icon);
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
    payloads: WaylandDragPayload,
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
    pointer_button_down: bool,
    origin_surface_id: Option<ObjectId>,
    pending_offers: Vec<WlDataOffer>,
    active_self_offer: Option<WlDataOffer>,
    active_sources: HashMap<ObjectId, ActiveDrag>,
    sink: Arc<SharedEventSink>,
}

impl WaylandDragState {
    fn new(sink: Arc<SharedEventSink>) -> Self {
        Self {
            compositor: None,
            shm: None,
            seat: None,
            pointer: None,
            data_device_manager: None,
            data_device: None,
            last_button_serial: None,
            pointer_button_down: false,
            origin_surface_id: None,
            pending_offers: Vec::new(),
            active_self_offer: None,
            active_sources: HashMap::new(),
            sink,
        }
    }

    fn has_active_self_drag(&self) -> bool {
        !self.active_sources.is_empty()
    }

    fn clear_offers(&mut self) {
        if let Some(offer) = self.active_self_offer.take() {
            offer.destroy();
        }
        for offer in self.pending_offers.drain(..) {
            offer.destroy();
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
            state: WEnum::Value(button_state),
            ..
        } = event
        {
            match button_state {
                ButtonState::Pressed => {
                    state.last_button_serial = Some(serial);
                    state.pointer_button_down = true;
                }
                ButtonState::Released => {
                    state.pointer_button_down = false;
                }
                _ => {}
            }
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
        state: &mut Self,
        _: &WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        conn: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_device::Event::DataOffer { id } => {
                if state.has_active_self_drag() {
                    // Retain until `Enter` claims it or `Selection`/`Leave`/`Ended` destroys it.
                    state.pending_offers.push(id);
                } else {
                    // Outside a self-drag, destroy immediately so we never leak object IDs.
                    id.destroy();
                }
            }
            wl_data_device::Event::Enter {
                serial,
                surface,
                x,
                y,
                id,
            } => {
                if drag_debug_enabled() {
                    eprintln!(
                        "[wayland-drag] data_device::Enter active={} surface_match={} x={x:.1} y={y:.1} has_offer={}",
                        state.has_active_self_drag(),
                        state.origin_surface_id.as_ref() == Some(&surface.id()),
                        id.is_some()
                    );
                }
                if state.has_active_self_drag()
                    && state.origin_surface_id.as_ref() == Some(&surface.id())
                {
                    if let Some(prev) = state.active_self_offer.take() {
                        prev.destroy();
                    }
                    if let Some(offer) = id {
                        state.pending_offers.retain(|o| o.id() != offer.id());
                        offer.accept(serial, Some("text/uri-list".to_owned()));
                        if offer.version() >= 3 {
                            offer.set_actions(DndAction::Copy, DndAction::Copy);
                        }
                        state.active_self_offer = Some(offer);
                        let _ = conn.flush();
                    }
                    state.sink.push(WaylandSelfDragEvent::Enter {
                        x: x as f32,
                        y: y as f32,
                    });
                } else if let Some(offer) = id {
                    state.pending_offers.retain(|o| o.id() != offer.id());
                    offer.destroy();
                }
            }
            wl_data_device::Event::Motion { x, y, .. } => {
                if state.has_active_self_drag() {
                    state.sink.push(WaylandSelfDragEvent::Motion {
                        x: x as f32,
                        y: y as f32,
                    });
                }
            }
            wl_data_device::Event::Leave => {
                if drag_debug_enabled() {
                    eprintln!(
                        "[wayland-drag] data_device::Leave active={}",
                        state.has_active_self_drag()
                    );
                }
                if let Some(offer) = state.active_self_offer.take() {
                    offer.destroy();
                }
                if state.has_active_self_drag() {
                    state.sink.push(WaylandSelfDragEvent::Leave);
                }
            }
            wl_data_device::Event::Drop => {
                if drag_debug_enabled() {
                    eprintln!(
                        "[wayland-drag] data_device::Drop active={}",
                        state.has_active_self_drag()
                    );
                }
                if let Some(offer) = state.active_self_offer.take() {
                    if offer.version() >= 3 {
                        offer.finish();
                    }
                    offer.destroy();
                    let _ = conn.flush();
                }
                if state.has_active_self_drag() {
                    state.sink.push(WaylandSelfDragEvent::Drop);
                }
            }
            wl_data_device::Event::Selection { id: Some(offer) } => {
                state.pending_offers.retain(|o| o.id() != offer.id());
                offer.destroy();
            }
            _ => {}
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
                if drag_debug_enabled() {
                    eprintln!("[wayland-drag] data_source::Send mime={mime_type}");
                }
                if let Some(active) = state.active_sources.get(&source.id()) {
                    match &active.payloads {
                        WaylandDragPayload::Ready(payloads) => {
                            if let Some(bytes) = payload_for_mime(payloads, &mime_type) {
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
                        WaylandDragPayload::ManagedLazy(lazy) => {
                            let lazy = Arc::clone(lazy);
                            let mut file = File::from(fd);
                            let _ = std::thread::Builder::new()
                                .name("assetcraft-wl-dnd-send".to_owned())
                                .spawn(move || {
                                    let payloads = lazy.resolve();
                                    if let Some(bytes) = payload_for_mime(payloads, &mime_type) {
                                        let _ = file.write_all(bytes);
                                    }
                                });
                        }
                    }
                }
            }
            wl_data_source::Event::DndFinished | wl_data_source::Event::Cancelled => {
                if drag_debug_enabled() {
                    eprintln!("[wayland-drag] data_source::{event:?}");
                }
                if let Some(active) = state.active_sources.remove(&source.id()) {
                    active.destroy();
                }
                if state.active_sources.is_empty() {
                    state.clear_offers();
                    state.origin_surface_id = None;
                    state.sink.push(WaylandSelfDragEvent::Ended);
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
    sink: Arc<SharedEventSink>,
) {
    // SAFETY: `display_ptr` comes from `eframe::Frame::display_handle()` as
    // `RawDisplayHandle::Wayland`, which is the live `wl_display*` owned by `winit`
    // for the entire lifetime of the application window. `Backend::from_foreign_display`
    // borrows the display without taking ownership or disconnecting it on drop.
    let backend = unsafe { Backend::from_foreign_display(display_ptr.as_ptr().cast()) };
    let conn = Connection::from_backend(backend);
    let mut queue = conn.new_event_queue::<WaylandDragState>();
    let qh = queue.handle();
    let mut state = WaylandDragState::new(sink);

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

    // Never call `queue.prepare_read()` / `guard.read()` on this auxiliary thread: `winit`'s
    // main event loop owns socket reads for the shared `wl_display`, and calling `prepare_read()`
    // concurrently stalls `winit`'s `wl_display_read_events()` on libwayland's reader barrier.
    // `winit` automatically routes incoming events for our proxies into `queue`, so we only
    // dispatch pending events and wake immediately on `DragCommand` via `rx.recv_timeout`.
    loop {
        let wait = if state.has_active_self_drag() {
            Duration::from_millis(4)
        } else {
            Duration::from_millis(25)
        };
        let first_cmd = match rx.recv_timeout(wait) {
            Ok(cmd) => Some(cmd),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => break,
        };

        let mut shutdown = false;
        for cmd in first_cmd.into_iter().chain(rx.try_iter()) {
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
    }

    state.clear_offers();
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
    for (&[r, g, b, a], dst) in rgba
        .as_chunks::<4>()
        .0
        .iter()
        .zip(argb.as_chunks_mut::<4>().0.iter_mut())
    {
        // Premultiply alpha for Wayland `wl_shm::Format::Argb8888` (little-endian BGRA).
        let af = u16::from(a);
        let pr = ((u16::from(r) * af + 127) / 255) as u8;
        let pg = ((u16::from(g) * af + 127) / 255) as u8;
        let pb = ((u16::from(b) * af + 127) / 255) as u8;
        *dst = [pb, pg, pr, a];
    }
    argb
}

/// Convert a unified RGBA8 drag preview into premultiplied little-endian ARGB8888
/// for Wayland `wl_shm::Format::Argb8888`.
fn build_drag_icon_argb8888(icon: &DragIconRgba) -> DragIconBuffer {
    DragIconBuffer {
        width: icon.width as i32,
        height: icon.height as i32,
        argb: rgba_to_premultiplied_argb8888(&icon.rgba),
    }
}

fn initiate_drag(
    conn: &Connection,
    qh: &QueueHandle<WaylandDragState>,
    state: &mut WaylandDragState,
    surface: SendPtr,
    payloads: WaylandDragPayload,
    icon_buffer: &DragIconBuffer,
) -> Result<(), String> {
    let Some(manager) = &state.data_device_manager else {
        return Err("Wayland wl_data_device_manager is unavailable".to_owned());
    };
    let Some(data_device) = &state.data_device else {
        return Err("Wayland wl_data_device is unavailable".to_owned());
    };
    if !state.pointer_button_down {
        return Err("Wayland pointer button is no longer pressed for drag-and-drop".to_owned());
    }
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
    if drag_debug_enabled() {
        eprintln!(
            "[wayland-drag] start_drag serial={serial} icon={}x{}",
            icon_buffer.width, icon_buffer.height
        );
    }
    // Attach and commit the drag icon buffer after `start_drag` assigns the `dnd_icon` role,
    // which is required by compositors such as Mutter/GNOME Shell to map the drag surface.
    if let Some(icon) = &icon {
        icon.commit();
    }
    state.origin_surface_id = Some(origin_surface.id());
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
        let sample = DragIconRgba {
            width: 2,
            height: 2,
            rgba: vec![
                255, 0, 0, 255, // red
                0, 255, 0, 128, // semi-transparent green
                0, 0, 255, 255, // blue
                0, 0, 0, 0, // transparent
            ],
        };
        let converted = build_drag_icon_argb8888(&sample);
        assert_eq!(converted.width, 2);
        assert_eq!(converted.height, 2);
        assert_eq!(&converted.argb[0..4], &[0, 0, 255, 255]);
        assert_eq!(&converted.argb[8..12], &[255, 0, 0, 255]);
        assert_eq!(&converted.argb[12..16], &[0, 0, 0, 0]);
    }

    #[test]
    fn self_drag_bridge_tracks_motion_leave_reenter_and_in_app_drop() {
        let mut bridge = WaylandSelfDragBridge::default();
        bridge.begin(Some(pos2(100.0, 120.0)));
        assert!(bridge.is_active());

        // Frame 1: winit emits PointerGone (from wl_pointer::leave) and an external hovered file,
        // while Wayland sends Enter + Motion inside the window.
        let mut raw = RawInput {
            events: vec![EguiEvent::PointerGone],
            hovered_files: vec![Default::default()],
            ..RawInput::default()
        };
        let action = apply_wayland_self_drag_to_raw_input(
            &mut bridge,
            &[
                WaylandSelfDragEvent::Enter { x: 140.0, y: 180.0 },
                WaylandSelfDragEvent::Motion { x: 160.0, y: 200.0 },
            ],
            &mut raw,
        );
        assert_eq!(action, WaylandBridgeAction::None);
        assert!(raw.hovered_files.is_empty());
        assert!(raw.dropped_files.is_empty());
        assert_eq!(
            raw.events,
            vec![EguiEvent::PointerMoved(pos2(160.0, 200.0))]
        );

        // Frame 2: pointer leaves window (dragged toward Nautilus).
        let mut raw_leave = RawInput::default();
        let action = apply_wayland_self_drag_to_raw_input(
            &mut bridge,
            &[WaylandSelfDragEvent::Leave],
            &mut raw_leave,
        );
        assert_eq!(action, WaylandBridgeAction::None);
        assert_eq!(raw_leave.events, vec![EguiEvent::PointerGone]);

        // Frame 3: pointer re-enters window and drops on a folder at (240, 310).
        let mut raw_drop = RawInput {
            hovered_files: vec![Default::default()],
            ..RawInput::default()
        };
        let action = apply_wayland_self_drag_to_raw_input(
            &mut bridge,
            &[
                WaylandSelfDragEvent::Enter { x: 240.0, y: 310.0 },
                WaylandSelfDragEvent::Drop,
                WaylandSelfDragEvent::Ended,
            ],
            &mut raw_drop,
        );
        assert_eq!(action, WaylandBridgeAction::None);
        assert!(!bridge.is_active());
        assert!(raw_drop.dropped_files.is_empty());
        assert!(raw_drop.events.iter().any(|ev| matches!(
            ev,
            EguiEvent::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: false,
                ..
            } if *pos == pos2(240.0, 310.0)
        )));
    }

    #[test]
    fn self_drag_bridge_cancels_in_app_drag_when_dropped_externally_or_cancelled() {
        let mut bridge = WaylandSelfDragBridge::default();
        bridge.begin(Some(pos2(50.0, 60.0)));

        let mut raw = RawInput::default();
        let action = apply_wayland_self_drag_to_raw_input(
            &mut bridge,
            &[WaylandSelfDragEvent::Leave, WaylandSelfDragEvent::Ended],
            &mut raw,
        );
        assert_eq!(action, WaylandBridgeAction::CancelInAppDrag);
        assert!(!bridge.is_active());
        assert!(
            !raw.events
                .iter()
                .any(|ev| matches!(ev, EguiEvent::PointerButton { .. })),
            "external drop/cancel must not synthesize an in-app drop release"
        );
    }

    #[test]
    fn self_drag_bridge_resets_if_fresh_pointer_press_arrives_from_winit() {
        let mut bridge = WaylandSelfDragBridge::default();
        bridge.begin(Some(pos2(10.0, 20.0)));
        let mut raw = RawInput {
            events: vec![EguiEvent::PointerButton {
                pos: pos2(30.0, 40.0),
                button: PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }],
            ..RawInput::default()
        };
        let action = apply_wayland_self_drag_to_raw_input(&mut bridge, &[], &mut raw);
        assert_eq!(action, WaylandBridgeAction::CancelInAppDrag);
        assert!(!bridge.is_active());
    }
}
