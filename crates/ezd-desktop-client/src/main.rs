//! `ezd-desktop-client`: use a Windows or Linux desktop as an ezdisplay client.
//!
//! With no arguments it opens a settings window; after the first configuration, enabling
//! auto-connect makes launching the app connect straight away. Command-line arguments still work
//! for scripting and are what the settings window uses to start the display process.

mod audio;
mod client;
mod config;
mod input;
mod island;
mod render;
mod shortcut_grab;
mod ui;

use anyhow::Result;
use clap::{Parser, ValueEnum};
use ezd_client_core::ClientHandle;
use ezd_ffmpeg::DecodedFrame;
use ezd_proto::{Codec, CursorShape, InputStatus, QualityLevel};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use winit::application::ApplicationHandler;
use winit::dpi::PhysicalSize;
use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::ModifiersState;
use winit::window::{
    Cursor, CursorIcon, CustomCursor, Fullscreen, MAX_CURSOR_SIZE, Window, WindowLevel,
};

use crate::config::{CodecChoice, Config, Mode, Quality};
use crate::input::InputState;
use crate::island::{Island, IslandButton};
use crate::render::{FrameSlot, Renderer};
use crate::shortcut_grab::ShortcutGrab;
use crate::ui::SettingsAction;

const ENV_FROM_SETTINGS: &str = "EZD_FROM_SETTINGS";
const EXIT_OPEN_SETTINGS: i32 = 42;

/// Events sent from the session thread to the window thread.
#[derive(Debug)]
pub enum UserEvent {
    /// A new picture was decoded.
    FrameReady,
    /// The cursor shape or position changed.
    Cursor,
    /// Host input capabilities arrived (`InputStatus`).
    InputStatus,
    /// The session ended, successfully or with an error.
    SessionEnded(Result<(), String>),
}

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
enum QualityArg {
    Normal,
    High,
    Lossless,
}

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
enum CodecArg {
    Auto,
    H264,
    Hevc,
    Av1,
}

#[derive(Parser, Debug, Clone)]
#[command(
    version,
    about = "Use a Windows or Linux desktop as an ezdisplay client"
)]
struct Args {
    /// Host address for a plain TCP session.
    #[arg(long, default_value = "127.0.0.1:27183")]
    connect: String,
    /// Host address for a Wi-Fi (QUIC) session.
    #[arg(long)]
    wifi: Option<String>,
    /// PIN to pair with the Wi-Fi host.
    #[arg(long)]
    pin: Option<String>,
    /// Pairing URI from the host (pins the host certificate).
    #[arg(long)]
    uri: Option<String>,
    /// Directory for the Wi-Fi identity and paired hosts.
    #[arg(long)]
    state_dir: Option<PathBuf>,
    /// Name announced to the host.
    #[arg(long, default_value = "ezdisplay-desktop")]
    name: String,
    /// Display width in pixels.
    #[arg(long, default_value_t = 1920)]
    width: u32,
    /// Display height in pixels.
    #[arg(long, default_value_t = 1080)]
    height: u32,
    /// Display refresh rate in Hz.
    #[arg(long, default_value_t = 60.0)]
    refresh_hz: f64,
    /// Display density in DPI.
    #[arg(long, default_value_t = 160)]
    dpi: u32,
    /// Stream quality requested from the host (high gives sharper desktop text).
    #[arg(long, value_enum, default_value_t = QualityArg::High)]
    quality: QualityArg,
    /// Preferred video codec requested from the host.
    #[arg(long, value_enum, default_value_t = CodecArg::Auto)]
    codec: CodecArg,
    /// Do not automatically match this monitor's native resolution and refresh rate in fullscreen.
    #[arg(long)]
    no_match_monitor: bool,
    /// Disable subtle GPU luma sharpening.
    #[arg(long)]
    no_sharpen: bool,
    /// Use a window instead of borderless fullscreen.
    #[arg(long)]
    windowed: bool,
    /// Keep the window above other windows.
    #[arg(long)]
    always_on_top: bool,
    /// Do not draw the cursor locally (useful when diagnosing flicker).
    #[arg(long)]
    no_cursor: bool,
    /// Disable host audio playback on this computer.
    #[arg(long)]
    no_audio: bool,
    /// Do not automatically reconnect when the host disconnects.
    #[arg(long)]
    no_reconnect: bool,
    /// Seconds to retry the connection before giving up.
    #[arg(long, default_value_t = 10)]
    connect_timeout: u64,
    /// Open the settings window even if other options were given.
    #[arg(long)]
    settings: bool,
}

impl Args {
    fn refresh_mhz(&self) -> u32 {
        (self.refresh_hz * 1000.0).round().max(1.0) as u32
    }

    fn quality_pref(&self) -> QualityLevel {
        match self.quality {
            QualityArg::Normal => QualityLevel::Normal,
            QualityArg::High => QualityLevel::High,
            QualityArg::Lossless => QualityLevel::Lossless,
        }
    }

    fn codec_pref(&self) -> Option<Codec> {
        match self.codec {
            CodecArg::Auto => None,
            CodecArg::H264 => Some(Codec::H264),
            CodecArg::Hevc => Some(Codec::Hevc),
            CodecArg::Av1 => Some(Codec::Av1),
        }
    }
}

/// True when `addr` (`host:port`) points at this machine. Forwarding input to a host on the same
/// machine injects it back into the same desktop — the injected keys land on the focused display
/// window and would be forwarded again — so the client starts paused there and the user toggles
/// forwarding with F12.
fn is_loopback_host(addr: &str) -> bool {
    let addr = addr.trim();
    // Split off the port: everything before the last colon, when the tail is a number.
    let host = match addr.rsplit_once(':') {
        Some((h, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => h,
        _ => addr,
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost")
        || host == "::1"
        || host
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|a| a.is_loopback())
}

struct App {
    args: Args,
    handle: ClientHandle,
    frames: FrameSlot,
    proxy: EventLoopProxy<UserEvent>,
    session_started: bool,
    input: InputState,
    window: Option<Arc<Window>>,
    renderer: Option<Renderer>,
    shortcut_grab: Option<ShortcutGrab>,
    island: Island,
    pointer_pos: Option<(f64, f64)>,
    from_settings: bool,
    outcome: DisplayOutcome,
    /// True when a redraw has been requested but not yet completed.
    frame_ready: bool,
    /// The last presented picture, kept so a redraw always has something to draw.
    last_frame: Option<DecodedFrame>,
    /// Monotonic counter incremented when a new decoded frame replaces `last_frame`.
    frame_seq: u64,
    /// True once the first video frame has been presented.
    first_frame_shown: bool,
    /// Whether the display window currently holds OS keyboard focus.
    focused: bool,
    /// True when focus lock should follow window focus / canvas clicks automatically
    /// (disabled for loopback same-machine hosts to prevent input echo).
    auto_focus: bool,
    /// True after the user explicitly clicked Focus in the island to release input while the
    /// window is still focused; cleared once the user leaves the window or clicks the canvas.
    manually_released: bool,
    /// Last applied input capture state (`focused && forwarding`) to avoid re-grabbing on clicks.
    capture_active: Option<bool>,
    /// Whether the pointer is inside the display window.
    cursor_inside: bool,
    /// Custom OS cursors built from host `CursorShape`s, keyed by `shape_id`.
    cursor_cache: HashMap<u32, CustomCursor>,
    /// Shape id currently applied to the window (`None` = `CursorIcon::Default`).
    active_cursor_shape: Option<u32>,
    /// Why the session ended in failure, surfaced to the settings window instead of being
    /// swallowed as a clean exit.
    session_error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DisplayOutcome {
    Quit,
    OpenSettings,
}

const MAX_CUSTOM_CURSORS: usize = 256;

/// Converts a host `CursorShape` into a `winit::window::CustomCursor` when it is non-empty and
/// has at least one visible pixel.
fn build_custom_cursor(elwt: &ActiveEventLoop, shape: &CursorShape) -> Option<CustomCursor> {
    if shape.width == 0
        || shape.height == 0
        || shape.width > MAX_CURSOR_SIZE
        || shape.height > MAX_CURSOR_SIZE
    {
        return None;
    }
    let expected = usize::from(shape.width) * usize::from(shape.height) * 4;
    if shape.rgba.len() < expected {
        return None;
    }
    let rgba = &shape.rgba[..expected];
    if !rgba.iter().skip(3).step_by(4).any(|&a| a > 0) {
        return None;
    }
    let hot_x = shape.hot_x.min(shape.width.saturating_sub(1));
    let hot_y = shape.hot_y.min(shape.height.saturating_sub(1));
    let source =
        CustomCursor::from_rgba(rgba.to_vec(), shape.width, shape.height, hot_x, hot_y).ok()?;
    Some(elwt.create_custom_cursor(source))
}

impl App {
    fn new(
        args: Args,
        handle: ClientHandle,
        frames: FrameSlot,
        proxy: EventLoopProxy<UserEvent>,
        from_settings: bool,
    ) -> Self {
        // A host on this machine would echo input back into the same desktop, so start unlocked.
        let host = args
            .wifi
            .as_deref()
            .unwrap_or(args.connect.as_str())
            .to_string();
        let focus_lock = !is_loopback_host(&host);
        if !focus_lock {
            tracing::info!(
                host = %host,
                "host is on this machine; focus lock starts off, toggle it in the top-center island"
            );
        }
        Self {
            input: InputState::new(handle.clone(), focus_lock),
            args,
            handle,
            frames,
            proxy,
            session_started: false,
            window: None,
            renderer: None,
            shortcut_grab: None,
            island: Island::new(focus_lock),
            pointer_pos: None,
            from_settings,
            outcome: if from_settings {
                DisplayOutcome::OpenSettings
            } else {
                DisplayOutcome::Quit
            },
            frame_ready: false,
            last_frame: None,
            frame_seq: 0,
            first_frame_shown: false,
            focused: false,
            auto_focus: focus_lock,
            manually_released: false,
            capture_active: None,
            cursor_inside: true,
            cursor_cache: HashMap::new(),
            active_cursor_shape: None,
            session_error: None,
        }
    }

    fn window(&self) -> Option<Arc<Window>> {
        self.window.clone()
    }

    /// Suppresses local OS keyboard shortcuts (Ctrl+Alt+T, Alt+Tab, Super, etc.) while the
    /// pointer is actively inside the virtual display canvas, and releases them immediately when
    /// the pointer leaves the window, hovers the top-center island, or focus moves elsewhere.
    /// The cursor itself is never confined so the user can glide freely between displays.
    fn sync_input_capture(&mut self) {
        let hovering_island = self
            .pointer_pos
            .is_some_and(|(px, py)| self.island.contains_pointer(px, py));
        let active =
            self.focused && self.cursor_inside && !hovering_island && self.input.is_forwarding();
        if self.capture_active == Some(active) {
            return;
        }
        if let Some(grab) = self.shortcut_grab.as_mut() {
            grab.set_active(active);
        }
        self.capture_active = Some(active);
    }

    /// Keeps the OS cursor visible at all times and applies the host's cursor shape when usable.
    fn sync_cursor(&mut self, elwt: &ActiveEventLoop) {
        let Some(window) = self.window() else {
            return;
        };
        window.set_cursor_visible(true);

        if let Some((px, py)) = self.pointer_pos
            && self.island.contains_pointer(px, py)
        {
            let icon = if self.island.hit_test(px, py).is_some() {
                CursorIcon::Pointer
            } else {
                CursorIcon::Default
            };
            window.set_cursor(Cursor::Icon(icon));
            self.active_cursor_shape = None;
            return;
        }

        let want_shape = if self.args.no_cursor || !self.input.is_forwarding() {
            None
        } else {
            self.handle
                .cursor()
                .filter(|c| c.state.visible)
                .map(|c| c.state.shape_id)
        };

        if let Some(shape_id) = want_shape {
            if self.active_cursor_shape == Some(shape_id) {
                return;
            }
            if !self.cursor_cache.contains_key(&shape_id)
                && let Some(shape) = self.handle.cursor_shape(shape_id)
                && let Some(custom) = build_custom_cursor(elwt, &shape)
            {
                if self.cursor_cache.len() >= MAX_CUSTOM_CURSORS {
                    self.cursor_cache.clear();
                }
                self.cursor_cache.insert(shape_id, custom);
            }
            if let Some(custom) = self.cursor_cache.get(&shape_id) {
                window.set_cursor(Cursor::Custom(custom.clone()));
                self.active_cursor_shape = Some(shape_id);
                return;
            }
        }

        if self.active_cursor_shape.is_some() {
            window.set_cursor(Cursor::Icon(CursorIcon::Default));
            self.active_cursor_shape = None;
        }
    }

    fn set_focus_lock(&mut self, locked: bool, show_island: bool, elwt: &ActiveEventLoop) {
        self.input.set_forwarding(locked);
        self.island.set_locked(locked, show_island);
        if let Some(window) = self.window() {
            window.set_title(&self.title());
            if locked {
                window.focus_window();
            }
            window.request_redraw();
        }
        self.sync_input_capture();
        self.sync_cursor(elwt);
        tracing::info!(locked, "virtual display focus updated");
    }

    fn close_with(&mut self, outcome: DisplayOutcome, elwt: &ActiveEventLoop) {
        self.outcome = outcome;
        if let Some(grab) = self.shortcut_grab.as_mut() {
            grab.set_active(false);
        }
        self.handle.stop();
        elwt.exit();
    }

    /// The window title, which reports the focus state and keyboard availability.
    fn title(&self) -> String {
        let base = format!("ezdisplay — {}", self.args.name);
        // Keys are dropped by the shared session unless the host announced `InputStatus::KEYS`.
        // Wait until `InputStatus` arrives before marking it unavailable.
        let key_note = match self.handle.input_status() {
            Some(s) if s.caps & InputStatus::KEYS == 0 => " [host keyboard unavailable]",
            _ => "",
        };
        if self.input.is_forwarding() {
            format!("{base} (focused — hover top center for controls){key_note}")
        } else {
            format!("{base} (input released — hover top center for controls){key_note}")
        }
    }
}

impl ApplicationHandler<UserEvent> for App {
    fn resumed(&mut self, elwt: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let mut attrs = Window::default_attributes()
            .with_title(self.title())
            .with_inner_size(PhysicalSize::new(self.args.width, self.args.height));
        if !self.args.windowed {
            attrs = attrs.with_fullscreen(Some(Fullscreen::Borderless(None)));
        }
        if self.args.always_on_top {
            attrs = attrs.with_window_level(WindowLevel::AlwaysOnTop);
        }

        let (window, renderer) = match render::create_window_and_renderer(elwt, attrs) {
            Ok(pair) => pair,
            Err(e) => {
                tracing::error!(%e, "creating the display window");
                self.session_error = Some(format!("could not create the display window: {e}"));
                elwt.exit();
                return;
            }
        };
        // Take keyboard focus so keystrokes reach this window (and are forwarded) instead of
        // going to whatever was focused when the display opened.
        window.focus_window();
        let size = window.inner_size();
        self.input.set_window_size(size.width, size.height);
        self.island
            .set_window_size(size.width, size.height, window.scale_factor());
        self.shortcut_grab = Some(ShortcutGrab::new(&window));
        self.window = Some(window.clone());
        self.renderer = Some(renderer);
        self.sync_cursor(elwt);
        self.sync_input_capture();
        window.request_redraw();

        if !self.session_started {
            self.session_started = true;
            if !self.args.windowed
                && !self.args.no_match_monitor
                && let Some(monitor) = window
                    .current_monitor()
                    .or_else(|| elwt.primary_monitor())
                    .or_else(|| elwt.available_monitors().next())
            {
                let msize = monitor.size();
                if msize.width >= 320 && msize.height >= 240 {
                    self.args.width = msize.width & !1;
                    self.args.height = msize.height & !1;
                }
                if let Some(mhz) = monitor.refresh_rate_millihertz()
                    && (30_000..=240_000).contains(&mhz)
                {
                    self.args.refresh_hz = f64::from(mhz) / 1000.0;
                }
                tracing::info!(
                    width = self.args.width,
                    height = self.args.height,
                    refresh_hz = self.args.refresh_hz,
                    "matched native monitor resolution and refresh rate"
                );
            }
            let session_args = self.args.clone();
            let session_handle = self.handle.clone();
            let session_frames = self.frames.clone();
            let session_proxy = self.proxy.clone();
            let end_proxy = self.proxy.clone();
            if let Err(e) = std::thread::Builder::new()
                .name("ezd-desktop-session".into())
                .spawn(move || {
                    let result =
                        client::run(session_args, session_handle, session_frames, session_proxy)
                            .map_err(|e| e.to_string());
                    let _ = end_proxy.send_event(UserEvent::SessionEnded(result));
                })
            {
                self.session_error = Some(format!("spawning session thread: {e}"));
                elwt.exit();
            }
        }
    }

    fn window_event(
        &mut self,
        elwt: &ActiveEventLoop,
        _id: winit::window::WindowId,
        event: WindowEvent,
    ) {
        match event {
            WindowEvent::Resized(size) => {
                self.input.set_window_size(size.width, size.height);
                if let Some(window) = self.window() {
                    self.island
                        .set_window_size(size.width, size.height, window.scale_factor());
                    window.request_redraw();
                }
                if let Some(renderer) = self.renderer.as_mut() {
                    renderer.resize(size);
                }
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                if let Some(window) = self.window() {
                    let size = window.inner_size();
                    self.island
                        .set_window_size(size.width, size.height, scale_factor);
                    window.request_redraw();
                }
            }
            WindowEvent::Focused(focused) => {
                self.focused = focused;
                if !focused {
                    self.input.release_held();
                    self.manually_released = false;
                    if self.auto_focus && self.input.is_forwarding() {
                        self.set_focus_lock(false, false, elwt);
                        return;
                    }
                } else if self.auto_focus
                    && self.cursor_inside
                    && !self.manually_released
                    && !self.input.is_forwarding()
                {
                    self.set_focus_lock(true, false, elwt);
                    return;
                }
                self.sync_input_capture();
            }
            WindowEvent::CursorEntered { .. } => {
                self.cursor_inside = true;
                if self.auto_focus && !self.manually_released {
                    if !self.focused
                        && let Some(window) = self.window()
                    {
                        window.focus_window();
                    }
                    if !self.input.is_forwarding() {
                        self.set_focus_lock(true, false, elwt);
                        return;
                    }
                }
                self.sync_input_capture();
            }
            WindowEvent::CursorLeft { .. } => {
                self.cursor_inside = false;
                let island_changed = self.island.on_cursor_left();
                if self.auto_focus && self.input.is_forwarding() && !self.input.has_held_buttons() {
                    self.set_focus_lock(false, false, elwt);
                    return;
                }
                self.sync_input_capture();
                if island_changed && let Some(window) = self.window() {
                    window.request_redraw();
                }
            }
            WindowEvent::RedrawRequested => {
                // One presentation per redraw. Keep the newest frame so we never show a blank
                // buffer, and request another redraw only if a frame arrived while presenting.
                if let Some(frame) = self.frames.lock().ok().and_then(|mut slot| slot.take()) {
                    self.last_frame = Some(frame);
                    self.frame_seq = self.frame_seq.wrapping_add(1);
                }
                self.frame_ready = false;
                let overlay = self.island.overlay();
                if let (Some(renderer), Some(window)) =
                    (self.renderer.as_mut(), self.window.as_ref())
                {
                    if let Err(e) = renderer.present(
                        window,
                        self.last_frame.as_ref(),
                        self.frame_seq,
                        !self.args.no_sharpen,
                        overlay,
                    ) {
                        tracing::error!(%e, "presenting a frame");
                    }
                    if self.last_frame.is_some() && !self.first_frame_shown {
                        self.first_frame_shown = true;
                        let window = window.clone();
                        window.focus_window();
                        self.sync_input_capture();
                    }
                }
                self.sync_cursor(elwt);
                if self.frames.lock().map(|s| s.is_some()).unwrap_or(false) {
                    self.frame_ready = true;
                    if let Some(window) = self.window() {
                        window.request_redraw();
                    }
                }
            }
            WindowEvent::CloseRequested => {
                self.close_with(DisplayOutcome::Quit, elwt);
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor_inside = true;
                self.pointer_pos = Some((position.x, position.y));
                if !self.input.has_held_buttons() {
                    let island_changed = self.island.on_cursor_moved(position.x, position.y);
                    if island_changed {
                        self.sync_input_capture();
                        self.sync_cursor(elwt);
                        if let Some(window) = self.window() {
                            window.request_redraw();
                        }
                    }
                    if self.island.contains_pointer(position.x, position.y) {
                        return;
                    }
                }
                if self.auto_focus && !self.manually_released && !self.input.is_forwarding() {
                    self.set_focus_lock(true, false, elwt);
                } else if !self.focused
                    && self.cursor_inside
                    && self.input.is_forwarding()
                    && let Some(window) = self.window()
                {
                    window.focus_window();
                }
                self.input.on_cursor_moved(position.x, position.y);
            }
            WindowEvent::MouseInput { state, button, .. } => {
                if !self.input.has_held_buttons()
                    && let Some((px, py)) = self.pointer_pos
                    && self.island.contains_pointer(px, py)
                {
                    if state == ElementState::Pressed
                        && button == MouseButton::Left
                        && let Some(btn) = self.island.hit_test(px, py)
                    {
                        match btn {
                            IslandButton::Focus => {
                                let next = !self.input.is_forwarding();
                                self.manually_released = !next;
                                self.set_focus_lock(next, !next, elwt);
                            }
                            IslandButton::Settings => {
                                self.close_with(DisplayOutcome::OpenSettings, elwt);
                            }
                            IslandButton::Quit => self.close_with(DisplayOutcome::Quit, elwt),
                        }
                    }
                    return;
                }
                if state == ElementState::Pressed {
                    if !self.focused
                        && let Some(window) = self.window()
                    {
                        window.focus_window();
                    }
                    if self.auto_focus && !self.input.is_forwarding() {
                        self.manually_released = false;
                        self.set_focus_lock(true, false, elwt);
                    }
                }
                self.sync_input_capture();
                self.input.on_mouse_input(state, button);
            }
            WindowEvent::MouseWheel { delta, .. } => {
                if let Some((px, py)) = self.pointer_pos
                    && self.island.contains_pointer(px, py)
                {
                    return;
                }
                self.input.on_wheel(delta);
            }
            WindowEvent::KeyboardInput { event, .. } => {
                self.input.on_key(event.physical_key, event.state);
            }
            WindowEvent::ModifiersChanged(mods) => {
                let state: ModifiersState = mods.state();
                self.input
                    .set_modifiers(state.control_key(), state.shift_key());
            }
            _ => {}
        }
    }

    fn user_event(&mut self, elwt: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::FrameReady => {
                // Coalesce bursts: at most one redraw is pending at a time.
                if !self.frame_ready {
                    self.frame_ready = true;
                    if let Some(window) = self.window() {
                        window.request_redraw();
                    }
                }
            }
            UserEvent::Cursor => {
                self.sync_cursor(elwt);
            }
            UserEvent::InputStatus => {
                if let Some(window) = self.window() {
                    window.set_title(&self.title());
                }
            }
            UserEvent::SessionEnded(Ok(())) => {
                tracing::info!("session finished");
                self.outcome = if self.from_settings {
                    DisplayOutcome::OpenSettings
                } else {
                    DisplayOutcome::Quit
                };
                if let Some(grab) = self.shortcut_grab.as_mut() {
                    grab.set_active(false);
                }
                elwt.exit();
            }
            UserEvent::SessionEnded(Err(e)) => {
                tracing::error!(%e, "session failed");
                self.session_error = Some(e);
                if let Some(grab) = self.shortcut_grab.as_mut() {
                    grab.set_active(false);
                }
                elwt.exit();
            }
        }
    }

    fn about_to_wait(&mut self, elwt: &ActiveEventLoop) {
        match self.input.flush_pending_move() {
            Some(deadline) => elwt.set_control_flow(ControlFlow::WaitUntil(deadline)),
            None => elwt.set_control_flow(ControlFlow::Wait),
        }
    }
}

/// Runs the display window and its client session.
fn run_display(args: Args, from_settings: bool) -> Result<DisplayOutcome, String> {
    let event_loop = EventLoop::<UserEvent>::with_user_event()
        .build()
        .map_err(|e| e.to_string())?;
    let proxy: EventLoopProxy<UserEvent> = event_loop.create_proxy();

    let handle = ClientHandle::new();
    let frames: FrameSlot = Arc::new(std::sync::Mutex::new(None));

    let mut app = App::new(args, handle, frames, proxy, from_settings);
    event_loop.run_app(&mut app).map_err(|e| e.to_string())?;
    // A failed session still exits the event loop cleanly. Report the real reason so the
    // settings window can show it instead of a misleading "Session finished.".
    match app.session_error {
        Some(e) => Err(e),
        None => Ok(app.outcome),
    }
}

/// Removes ANSI colour escapes that `tracing_subscriber` emits into a captured log line, so the
/// error text can be matched and shown plainly in the settings window.
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            // Consume the CSI sequence up to and including its final byte.
            if chars.next() == Some('[') {
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
        } else {
            out.push(ch);
        }
    }
    out
}

enum SpawnOutcome {
    Quit,
    Settings(String),
}

const MAX_LOG_LINES: usize = 200;

fn push_log(logs: &mut Vec<String>, line: impl Into<String>) {
    let text = line.into();
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return;
    }
    logs.push(trimmed.to_string());
    if logs.len() > MAX_LOG_LINES {
        let excess = logs.len() - MAX_LOG_LINES;
        logs.drain(..excess);
    }
}

/// Starts the display in a separate process. This keeps the GUI event loop and the display event
/// loop independent, and makes the settings window reusable after a session ends.
fn spawn_display(config: &Config, logs: &mut Vec<String>) -> SpawnOutcome {
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            let msg = format!("Could not find the app executable: {e}");
            push_log(logs, format!("[error] {msg}"));
            return SpawnOutcome::Settings(msg);
        }
    };
    let transport = match config.mode {
        Mode::Tcp => "TCP",
        Mode::Wifi => "Wi-Fi",
    };
    push_log(
        logs,
        format!(
            "[session] Connecting to {} ({transport}, quality={}, codec={})...",
            config.host.trim(),
            config.quality.as_str(),
            config.codec.as_str()
        ),
    );
    let mut command = std::process::Command::new(exe);
    command.args(config.cli_args());
    command.env(ENV_FROM_SETTINGS, "1");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW: the settings app is a GUI, do not open a console for the child.
        command.creation_flags(0x0800_0000);
    }
    // Capture the child's output so a failed session can report *why* in the settings window.
    let output = match command
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .output()
    {
        Ok(o) => o,
        Err(e) => {
            let msg = format!("Could not start the display process: {e}");
            push_log(logs, format!("[error] {msg}"));
            return SpawnOutcome::Settings(msg);
        }
    };
    let stdout = strip_ansi(&String::from_utf8_lossy(&output.stdout));
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    for line in stdout.lines().chain(stderr.lines()) {
        push_log(logs, line);
    }
    if output.status.success() {
        return SpawnOutcome::Quit;
    }
    if output.status.code() == Some(EXIT_OPEN_SETTINGS) {
        push_log(logs, "[session] Returned to settings.");
        return SpawnOutcome::Settings("Session finished.".to_string());
    }
    // tracing writes to stdout (`ERROR ...: session failed e=...`); the anyhow error that
    // `main` returns lands on stderr (`Error: ...`). Search both for the real reason.
    let reason = stdout
        .lines()
        .rev()
        .find_map(|line| {
            let marker = "session failed e=";
            line.rsplit_once(marker)
                .map(|(_, msg)| msg.trim().to_string())
        })
        .or_else(|| {
            stderr
                .lines()
                .rev()
                .find_map(|line| line.strip_prefix("Error: ").map(|s| s.trim().to_string()))
        })
        .or_else(|| {
            stdout
                .lines()
                .chain(stderr.lines())
                .rev()
                .find(|l| l.contains("ERROR") || l.contains("error"))
                .map(|l| l.trim().to_string())
        })
        .unwrap_or_else(|| format!("exit status {}", output.status));
    let msg = format!("Connection failed: {reason}");
    push_log(logs, format!("[error] {msg}"));
    SpawnOutcome::Settings(msg)
}

fn config_from_args(args: &Args) -> Config {
    let mut c = Config::load();
    if let Some(addr) = &args.wifi {
        c.mode = Mode::Wifi;
        c.host = addr.clone();
    } else {
        c.mode = Mode::Tcp;
        c.host = args.connect.clone();
    }
    if let Some(pin) = &args.pin {
        c.pin = pin.clone();
    }
    if let Some(uri) = &args.uri {
        c.uri = uri.clone();
    }
    c.name = args.name.clone();
    c.width = args.width;
    c.height = args.height;
    c.refresh_hz = args.refresh_hz;
    c.dpi = args.dpi;
    c.match_monitor = !args.no_match_monitor;
    c.quality = match args.quality {
        QualityArg::Normal => Quality::Normal,
        QualityArg::High => Quality::High,
        QualityArg::Lossless => Quality::Lossless,
    };
    c.codec = match args.codec {
        CodecArg::Auto => CodecChoice::Auto,
        CodecArg::H264 => CodecChoice::H264,
        CodecArg::Hevc => CodecChoice::Hevc,
        CodecArg::Av1 => CodecChoice::Av1,
    };
    c.sharpen = !args.no_sharpen;
    c.fullscreen = !args.windowed;
    c.always_on_top = args.always_on_top;
    c.show_cursor = !args.no_cursor;
    c.audio = !args.no_audio;
    c.reconnect = !args.no_reconnect;
    c.connect_timeout = args.connect_timeout;
    c
}

fn run_settings_loop(mut config: Config, mut status: String, mut logs: Vec<String>) -> Result<()> {
    if logs.is_empty() {
        push_log(
            &mut logs,
            "[client] Ready — configure host and press Connect.",
        );
    }
    if !status.is_empty() && logs.last().is_none_or(|l| !l.contains(&status)) {
        push_log(&mut logs, format!("[client] {status}"));
    }
    loop {
        let action = ui::run_settings(&mut config, &status, &mut logs);
        if let Err(e) = config.save() {
            tracing::warn!(%e, "could not save settings");
            push_log(&mut logs, format!("[warn] Could not save settings: {e}"));
        }
        match action {
            SettingsAction::Connect => match spawn_display(&config, &mut logs) {
                SpawnOutcome::Settings(msg) => status = msg,
                SpawnOutcome::Quit => return Ok(()),
            },
            SettingsAction::Quit => return Ok(()),
        }
    }
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    // With arguments, behave like the plain CLI (also used by the settings window's child).
    // `--settings` is the exception: it opens the GUI even when other options were supplied.
    if std::env::args_os().len() > 1 {
        let args = Args::parse();
        if args.settings {
            return run_settings_loop(Config::load(), String::new(), Vec::new());
        }
        let from_settings = std::env::var_os(ENV_FROM_SETTINGS).is_some();
        match run_display(args.clone(), from_settings) {
            Ok(DisplayOutcome::Quit) => return Ok(()),
            Ok(DisplayOutcome::OpenSettings) => {
                if from_settings {
                    std::process::exit(EXIT_OPEN_SETTINGS);
                }
                return run_settings_loop(config_from_args(&args), String::new(), Vec::new());
            }
            Err(e) => return Err(anyhow::anyhow!(e)),
        }
    }

    let config = Config::load();
    let mut status = String::new();
    let mut logs = Vec::new();
    if config.auto_connect && config.ready() {
        match spawn_display(&config, &mut logs) {
            SpawnOutcome::Settings(msg) => status = msg,
            SpawnOutcome::Quit => return Ok(()),
        }
    }

    run_settings_loop(config, status, logs)
}

#[cfg(test)]
mod tests {
    use super::{is_loopback_host, strip_ansi};

    #[test]
    fn same_machine_hosts_are_loopback() {
        // The desktop client's default config points at the host on this machine.
        assert!(is_loopback_host("127.0.0.1:27183"));
        assert!(is_loopback_host("127.1.2.3:27183"));
        assert!(is_loopback_host("localhost:27183"));
        assert!(is_loopback_host("[::1]:27183"));
        assert!(is_loopback_host("127.0.0.1"));
    }

    #[test]
    fn other_machine_hosts_are_not_loopback() {
        assert!(!is_loopback_host("192.168.1.10:27183"));
        assert!(!is_loopback_host("10.0.0.5:27183"));
        assert!(!is_loopback_host("[fe80::1]:27183"));
        assert!(!is_loopback_host("example.com:27183"));
    }

    #[test]
    fn strip_ansi_reveals_the_session_error() {
        // A tracing line with colour escapes embedded in the middle, as captured from the child.
        let colored =
            "\x1b[2mERROR\x1b[0m session failed \x1b[2me\x1b[0m\x1b[2m=\x1b[0mconnection refused";
        let plain = strip_ansi(colored);
        assert!(
            plain.contains("session failed e=connection refused"),
            "{plain}"
        );
        assert_eq!(
            plain
                .rsplit_once("session failed e=")
                .map(|(_, m)| m.trim()),
            Some("connection refused")
        );
    }
}
