//! Suppresses local desktop keyboard shortcuts (such as Ctrl+Alt+T, Alt+Tab and Super) while
//! the display window is focused and forwarding input, so those shortcuts reach the host instead.

use winit::window::Window;

/// Manages OS-level keyboard shortcut grabbing / inhibition for a window.
pub struct ShortcutGrab {
    #[cfg(target_os = "linux")]
    backend: LinuxGrab,
    active: bool,
}

impl ShortcutGrab {
    /// Initializes shortcut grabbing for `window`. Never fails hard: if the display server
    /// does not support grabbing shortcuts, forwarding still works for normal keys.
    pub fn new(window: &Window) -> Self {
        #[cfg(not(target_os = "linux"))]
        let _ = window;
        Self {
            #[cfg(target_os = "linux")]
            backend: LinuxGrab::new(window),
            active: false,
        }
    }

    /// Enables or disables local shortcut suppression.
    pub fn set_active(&mut self, active: bool) {
        if self.active == active {
            return;
        }
        self.active = active;
        #[cfg(target_os = "linux")]
        self.backend.set_active(active);
    }
}

impl Drop for ShortcutGrab {
    fn drop(&mut self) {
        self.set_active(false);
    }
}

#[cfg(target_os = "linux")]
enum LinuxGrab {
    Wayland(Box<WaylandGrab>),
    X11(Box<X11Grab>),
    None,
}

#[cfg(target_os = "linux")]
impl LinuxGrab {
    fn new(window: &Window) -> Self {
        use raw_window_handle::{
            HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle,
        };
        let Ok(dh) = window.display_handle() else {
            return Self::None;
        };
        let Ok(wh) = window.window_handle() else {
            return Self::None;
        };
        match (dh.as_raw(), wh.as_raw()) {
            (RawDisplayHandle::Wayland(d), RawWindowHandle::Wayland(w)) => {
                match WaylandGrab::new(d.display.as_ptr(), w.surface.as_ptr()) {
                    Some(g) => {
                        tracing::info!("Wayland keyboard shortcuts inhibitor ready");
                        Self::Wayland(Box::new(g))
                    }
                    None => {
                        tracing::debug!("Wayland keyboard shortcuts inhibitor unavailable");
                        Self::None
                    }
                }
            }
            (_, RawWindowHandle::Xlib(w)) => match X11Grab::new(w.window as u32) {
                Some(g) => Self::X11(Box::new(g)),
                None => Self::None,
            },
            (_, RawWindowHandle::Xcb(w)) => match X11Grab::new(w.window.get()) {
                Some(g) => Self::X11(Box::new(g)),
                None => Self::None,
            },
            _ => Self::None,
        }
    }

    fn set_active(&mut self, active: bool) {
        match self {
            Self::Wayland(g) => g.set_active(active),
            Self::X11(g) => g.set_active(active),
            Self::None => {}
        }
    }
}

#[cfg(target_os = "linux")]
struct WaylandState;

#[cfg(target_os = "linux")]
impl
    wayland_client::Dispatch<
        wayland_client::protocol::wl_registry::WlRegistry,
        wayland_client::globals::GlobalListContents,
    > for WaylandState
{
    fn event(
        _: &mut WaylandState,
        _: &wayland_client::protocol::wl_registry::WlRegistry,
        _: wayland_client::protocol::wl_registry::Event,
        _: &wayland_client::globals::GlobalListContents,
        _: &wayland_client::Connection,
        _: &wayland_client::QueueHandle<WaylandState>,
    ) {
    }
}

#[cfg(target_os = "linux")]
impl wayland_client::Dispatch<wayland_client::protocol::wl_seat::WlSeat, ()> for WaylandState {
    fn event(
        _: &mut WaylandState,
        _: &wayland_client::protocol::wl_seat::WlSeat,
        _: wayland_client::protocol::wl_seat::Event,
        _: &(),
        _: &wayland_client::Connection,
        _: &wayland_client::QueueHandle<WaylandState>,
    ) {
    }
}

#[cfg(target_os = "linux")]
impl
    wayland_client::Dispatch<
        wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1,
        (),
    > for WaylandState
{
    fn event(
        _: &mut WaylandState,
        _: &wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1,
        _: wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::zwp_keyboard_shortcuts_inhibit_manager_v1::Event,
        _: &(),
        _: &wayland_client::Connection,
        _: &wayland_client::QueueHandle<WaylandState>,
    ) {
    }
}

#[cfg(target_os = "linux")]
impl
    wayland_client::Dispatch<
        wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::zwp_keyboard_shortcuts_inhibitor_v1::ZwpKeyboardShortcutsInhibitorV1,
        (),
    > for WaylandState
{
    fn event(
        _: &mut WaylandState,
        _: &wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::zwp_keyboard_shortcuts_inhibitor_v1::ZwpKeyboardShortcutsInhibitorV1,
        _: wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::zwp_keyboard_shortcuts_inhibitor_v1::Event,
        _: &(),
        _: &wayland_client::Connection,
        _: &wayland_client::QueueHandle<WaylandState>,
    ) {
    }
}

#[cfg(target_os = "linux")]
struct WaylandGrab {
    conn: wayland_client::Connection,
    queue: wayland_client::EventQueue<WaylandState>,
    surface: wayland_client::protocol::wl_surface::WlSurface,
    seat: wayland_client::protocol::wl_seat::WlSeat,
    manager: wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1,
    inhibitor: Option<wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::zwp_keyboard_shortcuts_inhibitor_v1::ZwpKeyboardShortcutsInhibitorV1>,
}

#[cfg(target_os = "linux")]
impl WaylandGrab {
    fn new(display_ptr: *mut std::ffi::c_void, surface_ptr: *mut std::ffi::c_void) -> Option<Self> {
        use wayland_client::Proxy;
        use wayland_client::globals::registry_queue_init;
        use wayland_client::protocol::wl_seat::WlSeat;
        use wayland_client::protocol::wl_surface::WlSurface;
        use wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1;

        if display_ptr.is_null() || surface_ptr.is_null() {
            return None;
        }
        // SAFETY: winit guarantees both `display_ptr` (`wl_display*`) and `surface_ptr`
        // (`wl_surface*`) are valid for the lifetime of the window, which owns `ShortcutGrab`
        // (and drops it before the window closes). `from_foreign_display` creates its own
        // `wl_event_queue` and does not take ownership of the `wl_display`.
        let backend = unsafe {
            wayland_backend::sys::client::Backend::from_foreign_display(display_ptr.cast())
        };
        let conn = wayland_client::Connection::from_backend(backend);
        // SAFETY: `surface_ptr` is a live `wl_surface*` on `display_ptr`.
        let surface_id = unsafe {
            wayland_backend::sys::client::ObjectId::from_ptr(
                WlSurface::interface(),
                surface_ptr.cast(),
            )
        }
        .ok()?;
        let surface = WlSurface::from_id(&conn, surface_id).ok()?;

        let (globals, queue) = registry_queue_init::<WaylandState>(&conn).ok()?;
        let qh = queue.handle();
        let manager: ZwpKeyboardShortcutsInhibitManagerV1 = globals.bind(&qh, 1..=1, ()).ok()?;
        let seat: WlSeat = globals.bind(&qh, 1..=9, ()).ok()?;
        let _ = conn.flush();

        Some(Self {
            conn,
            queue,
            surface,
            seat,
            manager,
            inhibitor: None,
        })
    }

    fn set_active(&mut self, active: bool) {
        let _ = self.queue.dispatch_pending(&mut WaylandState);
        if active {
            if self.inhibitor.is_none() {
                let qh = self.queue.handle();
                self.inhibitor =
                    Some(
                        self.manager
                            .inhibit_shortcuts(&self.surface, &self.seat, &qh, ()),
                    );
                let _ = self.conn.flush();
            }
        } else if let Some(inh) = self.inhibitor.take() {
            inh.destroy();
            let _ = self.conn.flush();
        }
        let _ = self.queue.dispatch_pending(&mut WaylandState);
    }
}

#[cfg(target_os = "linux")]
struct X11Grab {
    conn: x11rb::rust_connection::RustConnection,
    window: u32,
}

#[cfg(target_os = "linux")]
impl X11Grab {
    fn new(window: u32) -> Option<Self> {
        let (conn, _) = x11rb::rust_connection::RustConnection::connect(None).ok()?;
        Some(Self { conn, window })
    }

    fn set_active(&mut self, active: bool) {
        use x11rb::connection::Connection;
        use x11rb::protocol::xproto::{ConnectionExt, GrabMode};
        if active {
            let _ = self.conn.grab_keyboard(
                false,
                self.window,
                x11rb::CURRENT_TIME,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
            );
        } else {
            let _ = self.conn.ungrab_keyboard(x11rb::CURRENT_TIME);
        }
        let _ = self.conn.flush();
    }
}
