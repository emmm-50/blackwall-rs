use crate::{AppResult, ForegroundState, RunMode, WindowEvents};
use raw_window_handle::{
    DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, WindowHandle, XcbDisplayHandle,
    XcbWindowHandle,
};
use std::{num::NonZeroU32, ptr::NonNull, sync::Arc};
use x11rb::connection::Connection;
use x11rb::properties::WmHints;
use x11rb::protocol::randr::{ConnectionExt as _, NotifyMask};
use x11rb::protocol::shape::{ConnectionExt as _, SK, SO};
use x11rb::protocol::xproto::*;
use x11rb::protocol::Event;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::xcb_ffi::XCBConnection;

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        WM_PROTOCOLS, WM_DELETE_WINDOW,
        _NET_ACTIVE_WINDOW, _NET_WM_DESKTOP, _NET_RESTACK_WINDOW,
        _NET_WM_WINDOW_TYPE, _NET_WM_WINDOW_TYPE_DESKTOP, _NET_WM_WINDOW_TYPE_DOCK,
        _NET_WM_STATE, _NET_WM_STATE_STICKY,
        _NET_WM_STATE_SKIP_TASKBAR, _NET_WM_STATE_SKIP_PAGER,
        _NET_WM_STATE_FULLSCREEN, _NET_WM_STATE_MAXIMIZED_VERT, _NET_WM_STATE_MAXIMIZED_HORZ,
    }
}

// The surface owns a reference to the connection that owns its X window.
pub struct Target {
    conn: XCBConnection,
    screen: usize,
    id: u32,
}

impl HasWindowHandle for Target {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let handle = XcbWindowHandle::new(NonZeroU32::new(self.id).unwrap());
        // SAFETY: XCB allocated this ID and we don't destroy it before dropping the connection.
        Ok(unsafe { WindowHandle::borrow_raw(handle.into()) })
    }
}

impl HasDisplayHandle for Target {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        let ptr = NonNull::new(self.conn.get_raw_xcb_connection());
        let handle = XcbDisplayHandle::new(ptr, self.screen as i32);
        // SAFETY: the connection is owned by self for the lifetime of this borrow.
        Ok(unsafe { DisplayHandle::borrow_raw(handle.into()) })
    }
}

pub struct Window {
    target: Arc<Target>,
    atoms: Atoms,
    root: u32,
    desktop: bool,
    bounds: Rectangle,
}

fn primary(conn: &XCBConnection, root: u32) -> AppResult<Rectangle> {
    if let Ok(cookie) = conn.randr_get_monitors(root, true) {
        if let Ok(reply) = cookie.reply() {
            if let Some(m) = reply
                .monitors
                .iter()
                .find(|m| m.primary)
                .or(reply.monitors.first())
            {
                return Ok(Rectangle {
                    x: m.x,
                    y: m.y,
                    width: m.width,
                    height: m.height,
                });
            }
        }
    }
    let screen = conn.get_geometry(root)?.reply()?;
    Ok(Rectangle {
        x: 0,
        y: 0,
        width: screen.width,
        height: screen.height,
    })
}

impl Window {
    pub fn new(mode: RunMode) -> AppResult<(Self, u32, u32)> {
        let desktop = mode == RunMode::Standalone;
        if desktop && std::env::var("XDG_SESSION_TYPE").as_deref() == Ok("wayland") {
            return Err("Desktop mode requires X11. Use --windowed for XWayland preview.".into());
        }
        let (conn, screen) = XCBConnection::connect(None)?;
        let root = conn.setup().roots[screen].root;
        let id = conn.generate_id()?;
        let atoms = Atoms::new(&conn)?.reply()?;
        let bounds = if desktop {
            primary(&conn, root)?
        } else {
            Rectangle {
                x: 0,
                y: 0,
                width: 1280,
                height: 720,
            }
        };
        let mut mask = EventMask::STRUCTURE_NOTIFY;
        if !desktop {
            mask |= EventMask::KEY_PRESS;
        }
        conn.create_window(
            0,
            id,
            root,
            bounds.x,
            bounds.y,
            bounds.width,
            bounds.height,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new().event_mask(mask),
        )?
        .check()?;
        conn.change_property8(
            PropMode::REPLACE,
            id,
            AtomEnum::WM_NAME,
            AtomEnum::STRING,
            b"Blackwall",
        )?;
        conn.change_property8(
            PropMode::REPLACE,
            id,
            AtomEnum::WM_CLASS,
            AtomEnum::STRING,
            b"blackwall-rs\0Blackwall\0",
        )?;
        conn.change_property32(
            PropMode::REPLACE,
            id,
            atoms.WM_PROTOCOLS,
            AtomEnum::ATOM,
            &[atoms.WM_DELETE_WINDOW],
        )?;
        if desktop {
            conn.change_property32(
                PropMode::REPLACE,
                id,
                atoms._NET_WM_WINDOW_TYPE,
                AtomEnum::ATOM,
                &[atoms._NET_WM_WINDOW_TYPE_DESKTOP],
            )?;
            conn.change_property32(
                PropMode::REPLACE,
                id,
                atoms._NET_WM_STATE,
                AtomEnum::ATOM,
                &[
                    atoms._NET_WM_STATE_STICKY,
                    atoms._NET_WM_STATE_SKIP_TASKBAR,
                    atoms._NET_WM_STATE_SKIP_PAGER,
                ],
            )?;
            conn.change_property32(
                PropMode::REPLACE,
                id,
                atoms._NET_WM_DESKTOP,
                AtomEnum::CARDINAL,
                &[u32::MAX],
            )?;
            WmHints {
                input: Some(false),
                ..Default::default()
            }
            .set(&conn, id)?;
            // Empty input region lets desktop icons and context menus receive the mouse.
            conn.shape_rectangles(SO::SET, SK::INPUT, ClipOrdering::UNSORTED, id, 0, 0, &[])?
                .check()?;
            if let Ok(cookie) =
                conn.randr_select_input(root, NotifyMask::SCREEN_CHANGE | NotifyMask::CRTC_CHANGE)
            {
                cookie.ignore_error();
            }
        }
        conn.map_window(id)?.check()?;
        conn.flush()?;
        let target = Arc::new(Target { conn, screen, id });
        let window = Self {
            target,
            atoms,
            root,
            desktop,
            bounds,
        };
        Ok((window, bounds.width.into(), bounds.height.into()))
    }

    pub fn target(&self) -> Arc<Target> {
        Arc::clone(&self.target)
    }

    pub fn poll(&mut self) -> AppResult<WindowEvents> {
        let conn = &self.target.conn;
        let id = self.target.id;
        let mut events = WindowEvents::default();
        while let Some(event) = conn.poll_for_event()? {
            match event {
                Event::DestroyNotify(_) => events.close = true,
                Event::ClientMessage(e)
                    if e.type_ == self.atoms.WM_PROTOCOLS
                        && e.data.as_data32()[0] == self.atoms.WM_DELETE_WINDOW =>
                {
                    events.close = true
                }
                Event::ConfigureNotify(e) => {
                    self.bounds.width = e.width;
                    self.bounds.height = e.height;
                    events.resize = Some((e.width.into(), e.height.into()));
                }
                Event::MapNotify(_) if self.desktop => {
                    // Other desktop windows (e.g. GNOME's Desktop Icons) must stay above us.
                    // On Mutter STATE_BELOW selects a layer *above* DESKTOP.
                    // Lower within the desktop layer instead.
                    let event = ClientMessageEvent::new(
                        32,
                        id,
                        self.atoms._NET_RESTACK_WINDOW,
                        [2, 0, u32::from(StackMode::BELOW), 0, 0],
                    );
                    conn.send_event(
                        false,
                        self.root,
                        EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                        event,
                    )?;
                    conn.flush()?;
                }
                Event::RandrScreenChangeNotify(_) | Event::RandrNotify(_) if self.desktop => {
                    let m = primary(conn, self.root)?;
                    conn.configure_window(
                        id,
                        &ConfigureWindowAux::new()
                            .x(i32::from(m.x))
                            .y(i32::from(m.y))
                            .width(u32::from(m.width))
                            .height(u32::from(m.height)),
                    )?;
                    conn.flush()?;
                }
                Event::KeyPress(e) => {
                    let mapping = conn.get_keyboard_mapping(e.detail, 1)?.reply()?;
                    events.key = match mapping.keysyms.first().copied() {
                        Some(0xff1b) => 0x1b,
                        Some(k @ 0..=127) => (k as u8).to_ascii_uppercase().into(),
                        _ => 0,
                    };
                    if events.key != 0 {
                        break;
                    }
                }
                _ => {}
            }
        }
        Ok(events)
    }

    pub fn cursor(&self) -> (f32, f32) {
        let Ok(cookie) = self.target.conn.query_pointer(self.target.id) else {
            return (0., 0.);
        };
        let Ok(p) = cookie.reply() else {
            return (0., 0.);
        };
        let normalize = |v: i16, size: u16| (2. * v as f32 / size as f32 - 1.).clamp(-1., 1.);
        (
            normalize(p.win_x, self.bounds.width),
            normalize(p.win_y, self.bounds.height),
        )
    }

    fn property(&self, window: u32, atom: Atom) -> Vec<u32> {
        // Focus can change and destroy the active window between these queries.
        self.target
            .conn
            .get_property(false, window, atom, AtomEnum::ANY, 0, 64)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .and_then(|reply| reply.value32().map(Iterator::collect))
            .unwrap_or_default()
    }

    pub fn foreground(&self) -> ForegroundState {
        let a = &self.atoms;
        let active = self
            .property(self.root, a._NET_ACTIVE_WINDOW)
            .first()
            .copied()
            .unwrap_or(0);
        if active == 0 || active == self.target.id {
            return ForegroundState::Desktop;
        }
        let kind = self.property(active, a._NET_WM_WINDOW_TYPE);
        if kind.contains(&a._NET_WM_WINDOW_TYPE_DESKTOP)
            || kind.contains(&a._NET_WM_WINDOW_TYPE_DOCK)
        {
            return ForegroundState::Desktop;
        }
        let state = self.property(active, a._NET_WM_STATE);
        if state.contains(&a._NET_WM_STATE_FULLSCREEN)
            || state.contains(&a._NET_WM_STATE_MAXIMIZED_VERT)
        {
            // Ignore a fullscreen/maximized app on a different monitor.
            let center = (self.bounds.width / 2, self.bounds.height / 2);
            let conn = &self.target.conn;
            if let (Ok(pos), Ok(size)) = (
                conn.translate_coordinates(
                    self.target.id,
                    active,
                    center.0 as i16,
                    center.1 as i16,
                ),
                conn.get_geometry(active),
            ) {
                if let (Ok(p), Ok(g)) = (pos.reply(), size.reply()) {
                    if p.dst_x < 0
                        || p.dst_y < 0
                        || p.dst_x as u16 >= g.width
                        || p.dst_y as u16 >= g.height
                    {
                        return ForegroundState::Desktop;
                    }
                }
            }
        }
        if state.contains(&a._NET_WM_STATE_FULLSCREEN) {
            ForegroundState::Fullscreen
        } else if state.contains(&a._NET_WM_STATE_MAXIMIZED_VERT)
            && state.contains(&a._NET_WM_STATE_MAXIMIZED_HORZ)
        {
            ForegroundState::Maximized
        } else {
            ForegroundState::Windowed
        }
    }
}
