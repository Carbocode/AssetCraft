//! Pure safe-Rust Linux X11/XWayland XDND v5 outbound file drag-and-drop source.
//!
//! Offers `text/uri-list` (RFC 2483), `x-special/gnome-copied-files`, `UTF8_STRING`,
//! `text/plain;charset=utf-8`, and `text/plain` so files dragged out of AssetCraft
//! (from Linked or Managed libraries, or the File Browser) can be dropped into
//! external applications (Nautilus, Dolphin, Blender, GIMP, Inkscape, browsers, etc.).

use crate::desktop_clipboard;
use std::path::PathBuf;
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use x11rb::CURRENT_TIME;
#[cfg(target_os = "linux")]
use x11rb::connection::Connection;
#[cfg(target_os = "linux")]
use x11rb::protocol::Event;
#[cfg(target_os = "linux")]
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ClientMessageEvent, ConnectionExt, CreateWindowAux, EventMask, GrabMode,
    GrabStatus, PropMode, SelectionNotifyEvent, SelectionRequestEvent, Window, WindowClass,
};
#[cfg(target_os = "linux")]
use x11rb::wrapper::ConnectionExt as WrapperConnectionExt;

/// Maximum XDND protocol version advertised by this source.
pub(super) const XDND_VERSION: u32 = 5;

/// Encoded payloads served on `SelectionRequest` during an XDND drag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct XdndPayloads {
    pub(super) uri_list: Vec<u8>,
    pub(super) gnome_copied_files: Vec<u8>,
    pub(super) plain_text: Vec<u8>,
}

impl XdndPayloads {
    pub(super) fn from_paths(paths: &[PathBuf]) -> Self {
        let uri_list = desktop_clipboard::format_uri_list(paths).into_bytes();
        let gnome_copied_files =
            desktop_clipboard::format_gnome_copied_files(paths, false).into_bytes();
        let plain_text = paths
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join("\n")
            .into_bytes();
        Self {
            uri_list,
            gnome_copied_files,
            plain_text,
        }
    }
}

/// Pack root `(x, y)` coordinates into the XDND `XdndPosition` `data32[2]` field.
pub(super) fn encode_xdnd_position(root_x: i16, root_y: i16) -> u32 {
    let x = u32::from(root_x as u16);
    let y = u32::from(root_y as u16);
    (x << 16) | y
}

/// Clamp a target window's advertised `XdndAware` version to our supported range (`3..=5`).
pub(super) fn negotiate_xdnd_version(target_version: u32) -> Option<u32> {
    (target_version >= 3).then(|| target_version.min(XDND_VERSION))
}

/// Build the 5 `u32` payload words of an `XdndEnter` client message.
pub(super) fn build_xdnd_enter_data(
    source_window: u32,
    version: u32,
    has_type_list: bool,
    type_atoms: [u32; 3],
) -> [u32; 5] {
    let flags = (version << 24) | u32::from(has_type_list);
    [
        source_window,
        flags,
        type_atoms[0],
        type_atoms[1],
        type_atoms[2],
    ]
}

#[cfg(target_os = "linux")]
struct XdndAtoms {
    xdnd_aware: Atom,
    xdnd_proxy: Atom,
    xdnd_selection: Atom,
    xdnd_enter: Atom,
    xdnd_position: Atom,
    xdnd_status: Atom,
    xdnd_leave: Atom,
    xdnd_drop: Atom,
    xdnd_finished: Atom,
    xdnd_type_list: Atom,
    xdnd_action_copy: Atom,
    targets: Atom,
    text_uri_list: Atom,
    gnome_copied_files: Atom,
    utf8_string: Atom,
    text_plain_utf8: Atom,
    text_plain: Atom,
}

#[cfg(target_os = "linux")]
impl XdndAtoms {
    fn intern(conn: &impl Connection) -> Result<Self, String> {
        let intern = |name: &[u8]| -> Result<Atom, String> {
            conn.intern_atom(false, name)
                .map_err(|err| err.to_string())?
                .reply()
                .map(|reply| reply.atom)
                .map_err(|err| err.to_string())
        };
        Ok(Self {
            xdnd_aware: intern(b"XdndAware")?,
            xdnd_proxy: intern(b"XdndProxy")?,
            xdnd_selection: intern(b"XdndSelection")?,
            xdnd_enter: intern(b"XdndEnter")?,
            xdnd_position: intern(b"XdndPosition")?,
            xdnd_status: intern(b"XdndStatus")?,
            xdnd_leave: intern(b"XdndLeave")?,
            xdnd_drop: intern(b"XdndDrop")?,
            xdnd_finished: intern(b"XdndFinished")?,
            xdnd_type_list: intern(b"XdndTypeList")?,
            xdnd_action_copy: intern(b"XdndActionCopy")?,
            targets: intern(b"TARGETS")?,
            text_uri_list: intern(b"text/uri-list")?,
            gnome_copied_files: intern(b"x-special/gnome-copied-files")?,
            utf8_string: intern(b"UTF8_STRING")?,
            text_plain_utf8: intern(b"text/plain;charset=utf-8")?,
            text_plain: intern(b"text/plain")?,
        })
    }

    fn offered_types(&self) -> [Atom; 5] {
        [
            self.text_uri_list,
            self.gnome_copied_files,
            self.utf8_string,
            self.text_plain_utf8,
            self.text_plain,
        ]
    }
}

#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct XdndTarget {
    /// Window that owns the `XdndAware` property (and whose ID appears in `XdndStatus`).
    window: Window,
    /// Destination window for `Xdnd*` client messages (equals `window` unless `XdndProxy` is set).
    message_window: Window,
    version: u32,
}

/// Start an asynchronous XDND v5 outbound file drag session on X11/XWayland.
///
/// Spawns a short-lived background thread so the egui event loop is never blocked.
#[cfg(target_os = "linux")]
pub(super) fn start_xdnd_file_drag(paths: Vec<PathBuf>) -> Result<(), String> {
    if paths.is_empty() {
        return Err("No files to drag".to_owned());
    }
    let payloads = XdndPayloads::from_paths(&paths);
    if payloads.uri_list.is_empty() {
        return Err("Could not encode file URIs for drag-and-drop".to_owned());
    }
    // Verify we can connect to the X11 server before reporting Started.
    let (conn, screen_num) =
        x11rb::connect(None).map_err(|err| format!("X11 display unavailable: {err}"))?;
    std::thread::Builder::new()
        .name("assetcraft-xdnd".to_owned())
        .spawn(move || {
            let _ = run_xdnd_session(conn, screen_num, payloads);
        })
        .map_err(|err| format!("Could not start XDND drag thread: {err}"))?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn run_xdnd_session(
    conn: impl Connection,
    screen_num: usize,
    payloads: XdndPayloads,
) -> Result<(), String> {
    let screen = conn
        .setup()
        .roots
        .get(screen_num)
        .ok_or_else(|| "Missing X11 root screen".to_owned())?;
    let root = screen.root;
    let atoms = XdndAtoms::intern(&conn)?;

    let helper = conn.generate_id().map_err(|err| err.to_string())?;
    conn.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        helper,
        root,
        -10,
        -10,
        1,
        1,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
    )
    .map_err(|err| err.to_string())?;

    let offered = atoms.offered_types();
    conn.change_property32(
        PropMode::REPLACE,
        helper,
        atoms.xdnd_type_list,
        AtomEnum::ATOM,
        &offered,
    )
    .map_err(|err| err.to_string())?;

    conn.set_selection_owner(helper, atoms.xdnd_selection, CURRENT_TIME)
        .map_err(|err| err.to_string())?;
    conn.flush().map_err(|err| err.to_string())?;

    let owner = conn
        .get_selection_owner(atoms.xdnd_selection)
        .map_err(|err| err.to_string())?
        .reply()
        .map_err(|err| err.to_string())?
        .owner;
    if owner != helper {
        let _ = conn.destroy_window(helper);
        let _ = conn.flush();
        return Err("Could not claim XdndSelection ownership".to_owned());
    }

    // Acquire a pointer grab on the root window so we receive global motion and release.
    let grab_mask = EventMask::POINTER_MOTION | EventMask::BUTTON_RELEASE;
    let mut grabbed = false;
    for _ in 0..20 {
        let reply = conn
            .grab_pointer(
                false,
                root,
                grab_mask,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
                x11rb::NONE,
                x11rb::NONE,
                CURRENT_TIME,
            )
            .map_err(|err| err.to_string())?
            .reply()
            .map_err(|err| err.to_string())?;
        if reply.status == GrabStatus::SUCCESS {
            grabbed = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    if !grabbed {
        let _ = conn.destroy_window(helper);
        let _ = conn.flush();
        return Err("Could not grab X11 pointer for drag-and-drop".to_owned());
    }

    let mut state = XdndSessionState {
        root,
        helper,
        current_target: None,
        target_accepts: false,
    };
    let mut dropped_at: Option<Instant> = None;
    let session_deadline = Instant::now() + Duration::from_secs(60);

    // Seed initial position immediately so dropping right after crossing the border works.
    if let Ok(cookie) = conn.query_pointer(root)
        && let Ok(ptr) = cookie.reply()
    {
        state.handle_motion(&conn, &atoms, ptr.root_x, ptr.root_y, CURRENT_TIME);
    }

    loop {
        let now = Instant::now();
        if now >= session_deadline {
            break;
        }
        if let Some(dropped) = dropped_at
            && now.duration_since(dropped) >= Duration::from_secs(3)
        {
            break;
        }

        let Some(event) = conn.poll_for_event().map_err(|err| err.to_string())? else {
            std::thread::sleep(Duration::from_millis(4));
            continue;
        };

        match event {
            Event::MotionNotify(ev) if dropped_at.is_none() => {
                state.handle_motion(&conn, &atoms, ev.root_x, ev.root_y, ev.time);
            }
            Event::ClientMessage(ev) => {
                if ev.type_ == atoms.xdnd_status {
                    let data = ev.data.as_data32();
                    if state.current_target.is_some_and(|t| t.window == data[0]) {
                        state.target_accepts = (data[1] & 1) != 0;
                    }
                } else if ev.type_ == atoms.xdnd_finished && dropped_at.is_some() {
                    break;
                }
            }
            Event::SelectionRequest(req) => {
                serve_selection_request(&conn, &atoms, &req, &payloads);
            }
            Event::SelectionClear(_) => {
                break;
            }
            Event::ButtonRelease(ev) if dropped_at.is_none() => {
                let _ = conn.ungrab_pointer(CURRENT_TIME);
                let _ = conn.flush();
                if let Some(target) = state.current_target {
                    if state.target_accepts {
                        let _ = send_client_message(
                            &conn,
                            target.message_window,
                            atoms.xdnd_drop,
                            [helper, 0, ev.time, 0, 0],
                        );
                        dropped_at = Some(Instant::now());
                    } else {
                        let _ = send_client_message(
                            &conn,
                            target.message_window,
                            atoms.xdnd_leave,
                            [helper, 0, 0, 0, 0],
                        );
                        break;
                    }
                } else {
                    break;
                }
            }
            _ => {}
        }
    }

    if dropped_at.is_none()
        && let Some(target) = state.current_target
    {
        let _ = send_client_message(
            &conn,
            target.message_window,
            atoms.xdnd_leave,
            [helper, 0, 0, 0, 0],
        );
    }
    let _ = conn.ungrab_pointer(CURRENT_TIME);
    let _ = conn.destroy_window(helper);
    let _ = conn.flush();
    Ok(())
}

#[cfg(target_os = "linux")]
struct XdndSessionState {
    root: Window,
    helper: Window,
    current_target: Option<XdndTarget>,
    target_accepts: bool,
}

#[cfg(target_os = "linux")]
impl XdndSessionState {
    fn handle_motion(
        &mut self,
        conn: &impl Connection,
        atoms: &XdndAtoms,
        root_x: i16,
        root_y: i16,
        time: u32,
    ) {
        let next_target = find_xdnd_target(conn, self.root, self.helper, atoms, root_x, root_y);
        if next_target != self.current_target {
            if let Some(prev) = self.current_target {
                let _ = send_client_message(
                    conn,
                    prev.message_window,
                    atoms.xdnd_leave,
                    [self.helper, 0, 0, 0, 0],
                );
            }
            self.current_target = next_target;
            self.target_accepts = false;
            if let Some(target) = next_target {
                let enter = build_xdnd_enter_data(
                    self.helper,
                    target.version,
                    true,
                    [
                        atoms.text_uri_list,
                        atoms.gnome_copied_files,
                        atoms.utf8_string,
                    ],
                );
                let _ = send_client_message(conn, target.message_window, atoms.xdnd_enter, enter);
            }
        }
        if let Some(target) = self.current_target {
            let packed = encode_xdnd_position(root_x, root_y);
            let _ = send_client_message(
                conn,
                target.message_window,
                atoms.xdnd_position,
                [self.helper, 0, packed, time, atoms.xdnd_action_copy],
            );
        }
    }
}

#[cfg(target_os = "linux")]
fn find_xdnd_target(
    conn: &impl Connection,
    root: Window,
    helper: Window,
    atoms: &XdndAtoms,
    root_x: i16,
    root_y: i16,
) -> Option<XdndTarget> {
    let mut parent = root;
    for _ in 0..32 {
        let translated = conn
            .translate_coordinates(root, parent, root_x, root_y)
            .ok()?
            .reply()
            .ok()?;
        let child = translated.child;
        if child == x11rb::NONE || child == helper {
            break;
        }
        if let Some(version) = xdnd_aware_version(conn, child, atoms.xdnd_aware) {
            let message_window = resolve_xdnd_proxy(conn, child, atoms.xdnd_proxy).unwrap_or(child);
            return Some(XdndTarget {
                window: child,
                message_window,
                version,
            });
        }
        parent = child;
    }
    None
}

#[cfg(target_os = "linux")]
fn xdnd_aware_version(conn: &impl Connection, window: Window, atom: Atom) -> Option<u32> {
    let reply = conn
        .get_property(false, window, atom, AtomEnum::ATOM, 0, 1)
        .ok()?
        .reply()
        .ok()?;
    let version = reply.value32()?.next()?;
    negotiate_xdnd_version(version)
}

#[cfg(target_os = "linux")]
fn resolve_xdnd_proxy(conn: &impl Connection, window: Window, atom: Atom) -> Option<Window> {
    let proxy = conn
        .get_property(false, window, atom, AtomEnum::WINDOW, 0, 1)
        .ok()?
        .reply()
        .ok()?
        .value32()?
        .next()?;
    if proxy == x11rb::NONE {
        return None;
    }
    let back = conn
        .get_property(false, proxy, atom, AtomEnum::WINDOW, 0, 1)
        .ok()?
        .reply()
        .ok()?
        .value32()?
        .next()?;
    (back == proxy).then_some(proxy)
}

#[cfg(target_os = "linux")]
fn serve_selection_request(
    conn: &impl Connection,
    atoms: &XdndAtoms,
    req: &SelectionRequestEvent,
    payloads: &XdndPayloads,
) {
    let property = if req.property == x11rb::NONE {
        req.target
    } else {
        req.property
    };
    let written = if req.target == atoms.targets {
        let mut supported = vec![atoms.targets];
        supported.extend_from_slice(&atoms.offered_types());
        conn.change_property32(
            PropMode::REPLACE,
            req.requestor,
            property,
            AtomEnum::ATOM,
            &supported,
        )
        .is_ok()
    } else if req.target == atoms.text_uri_list {
        conn.change_property8(
            PropMode::REPLACE,
            req.requestor,
            property,
            atoms.text_uri_list,
            &payloads.uri_list,
        )
        .is_ok()
    } else if req.target == atoms.gnome_copied_files {
        conn.change_property8(
            PropMode::REPLACE,
            req.requestor,
            property,
            atoms.gnome_copied_files,
            &payloads.gnome_copied_files,
        )
        .is_ok()
    } else if req.target == atoms.utf8_string
        || req.target == atoms.text_plain_utf8
        || req.target == atoms.text_plain
    {
        conn.change_property8(
            PropMode::REPLACE,
            req.requestor,
            property,
            req.target,
            &payloads.plain_text,
        )
        .is_ok()
    } else {
        false
    };

    let notify = SelectionNotifyEvent {
        response_type: x11rb::protocol::xproto::SELECTION_NOTIFY_EVENT,
        sequence: 0,
        time: req.time,
        requestor: req.requestor,
        selection: req.selection,
        target: req.target,
        property: if written { property } else { x11rb::NONE },
    };
    let _ = conn.send_event(false, req.requestor, EventMask::NO_EVENT, notify);
    let _ = conn.flush();
}

#[cfg(target_os = "linux")]
fn send_client_message(
    conn: &impl Connection,
    destination: Window,
    type_: Atom,
    data: [u32; 5],
) -> Result<(), String> {
    let event = ClientMessageEvent::new(32, destination, type_, data);
    conn.send_event(false, destination, EventMask::NO_EVENT, event)
        .map_err(|err| err.to_string())?;
    conn.flush().map_err(|err| err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xdnd_payloads_encode_uri_list_gnome_files_and_plain_text() {
        let paths = vec![
            PathBuf::from("/tmp/My Asset.png"),
            PathBuf::from("/tmp/folder/scene.glb"),
        ];
        let payloads = XdndPayloads::from_paths(&paths);
        let uri_list = String::from_utf8(payloads.uri_list).unwrap();
        assert_eq!(
            uri_list,
            "file:///tmp/My%20Asset.png\r\nfile:///tmp/folder/scene.glb\r\n"
        );
        let gnome = String::from_utf8(payloads.gnome_copied_files).unwrap();
        assert_eq!(
            gnome,
            "copy\nfile:///tmp/My%20Asset.png\nfile:///tmp/folder/scene.glb"
        );
        let plain = String::from_utf8(payloads.plain_text).unwrap();
        assert_eq!(plain, "/tmp/My Asset.png\n/tmp/folder/scene.glb");
    }

    #[test]
    fn xdnd_protocol_helpers_match_v5_spec() {
        assert_eq!(encode_xdnd_position(640, 480), (640u32 << 16) | 480u32);
        assert_eq!(negotiate_xdnd_version(2), None);
        assert_eq!(negotiate_xdnd_version(3), Some(3));
        assert_eq!(negotiate_xdnd_version(5), Some(5));
        assert_eq!(negotiate_xdnd_version(7), Some(5));

        let enter = build_xdnd_enter_data(42, 5, true, [10, 11, 12]);
        assert_eq!(enter, [42, (5 << 24) | 1, 10, 11, 12]);
    }
}
