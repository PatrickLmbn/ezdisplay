//! Turns winit mouse and keyboard events into ezdisplay protocol input messages.

use ezd_client_core::{ClientHandle, now_us};
use ezd_proto::{
    Key, MINOR_POINTER_MOVE, Message, PenSample, PointerButton, PointerMove, Scroll, normalize,
};
use std::collections::HashSet;
use std::time::{Duration, Instant};
use winit::event::{ElementState, MouseButton, MouseScrollDelta};
use winit::keyboard::{KeyCode, PhysicalKey};

/// HID keyboard-page (0x07) usage ids. Physical positions, so the host applies its own layout.
mod usage {
    pub const A: u16 = 0x04;
    pub const D1: u16 = 0x1E;
    pub const D0: u16 = 0x27;
    pub const ENTER: u16 = 0x28;
    pub const ESCAPE: u16 = 0x29;
    pub const BACKSPACE: u16 = 0x2A;
    pub const TAB: u16 = 0x2B;
    pub const SPACE: u16 = 0x2C;
    pub const MINUS: u16 = 0x2D;
    pub const EQUAL: u16 = 0x2E;
    pub const BRACKET_LEFT: u16 = 0x2F;
    pub const BRACKET_RIGHT: u16 = 0x30;
    pub const BACKSLASH: u16 = 0x31;
    pub const SEMICOLON: u16 = 0x33;
    pub const QUOTE: u16 = 0x34;
    pub const BACKQUOTE: u16 = 0x35;
    pub const COMMA: u16 = 0x36;
    pub const PERIOD: u16 = 0x37;
    pub const SLASH: u16 = 0x38;
    pub const CAPS_LOCK: u16 = 0x39;
    pub const F1: u16 = 0x3A;
    pub const PRINT_SCREEN: u16 = 0x46;
    pub const SCROLL_LOCK: u16 = 0x47;
    pub const PAUSE: u16 = 0x48;
    pub const INSERT: u16 = 0x49;
    pub const HOME: u16 = 0x4A;
    pub const PAGE_UP: u16 = 0x4B;
    pub const DELETE: u16 = 0x4C;
    pub const END: u16 = 0x4D;
    pub const PAGE_DOWN: u16 = 0x4E;
    pub const ARROW_RIGHT: u16 = 0x4F;
    pub const ARROW_LEFT: u16 = 0x50;
    pub const ARROW_DOWN: u16 = 0x51;
    pub const ARROW_UP: u16 = 0x52;
    pub const NUM_LOCK: u16 = 0x53;
    pub const KEYPAD_MULTIPLY: u16 = 0x55;
    pub const KEYPAD_1: u16 = 0x59;
    pub const KEYPAD_0: u16 = 0x62;
    pub const INTL_BACKSLASH: u16 = 0x64;
    pub const CONTEXT_MENU: u16 = 0x65;
    pub const KEYPAD_EQUAL: u16 = 0x67;
    pub const F13: u16 = 0x68;
    pub const LEFT_CTRL: u16 = 0xE0;
    pub const LEFT_SHIFT: u16 = 0xE1;
    pub const LEFT_ALT: u16 = 0xE2;
    pub const LEFT_GUI: u16 = 0xE3;
    pub const RIGHT_CTRL: u16 = 0xE4;
    pub const RIGHT_SHIFT: u16 = 0xE5;
    pub const RIGHT_ALT: u16 = 0xE6;
    pub const RIGHT_GUI: u16 = 0xE7;
}

/// Maps a physical key to a USB HID usage id, or `None` for keys we do not forward.
fn hid_usage(key: KeyCode) -> Option<u16> {
    use KeyCode::*;
    // Contiguous runs are compared numerically; Rust does not allow range patterns on enums.
    let c = key as u16;
    if (KeyA as u16..=KeyZ as u16).contains(&c) {
        return Some(usage::A + c - KeyA as u16);
    }
    if (Digit1 as u16..=Digit9 as u16).contains(&c) {
        return Some(usage::D1 + c - Digit1 as u16);
    }
    if (F1 as u16..=F12 as u16).contains(&c) {
        return Some(usage::F1 + c - F1 as u16);
    }
    if (F13 as u16..=F24 as u16).contains(&c) {
        return Some(usage::F13 + c - F13 as u16);
    }
    if (Numpad1 as u16..=Numpad9 as u16).contains(&c) {
        return Some(usage::KEYPAD_1 + c - Numpad1 as u16);
    }
    let u = match key {
        Digit0 => usage::D0,
        Enter | NumpadEnter => usage::ENTER,
        Escape => usage::ESCAPE,
        Backspace | NumpadBackspace => usage::BACKSPACE,
        Tab => usage::TAB,
        Space => usage::SPACE,
        Minus | NumpadSubtract => usage::MINUS,
        Equal | NumpadAdd => usage::EQUAL,
        BracketLeft => usage::BRACKET_LEFT,
        BracketRight => usage::BRACKET_RIGHT,
        Backslash => usage::BACKSLASH,
        Semicolon => usage::SEMICOLON,
        Quote => usage::QUOTE,
        Backquote => usage::BACKQUOTE,
        Comma | NumpadComma => usage::COMMA,
        Period | NumpadDecimal => usage::PERIOD,
        Slash | NumpadDivide => usage::SLASH,
        CapsLock => usage::CAPS_LOCK,
        PrintScreen => usage::PRINT_SCREEN,
        ScrollLock => usage::SCROLL_LOCK,
        Pause => usage::PAUSE,
        Insert => usage::INSERT,
        Home => usage::HOME,
        PageUp => usage::PAGE_UP,
        Delete => usage::DELETE,
        End => usage::END,
        PageDown => usage::PAGE_DOWN,
        ArrowRight => usage::ARROW_RIGHT,
        ArrowLeft => usage::ARROW_LEFT,
        ArrowDown => usage::ARROW_DOWN,
        ArrowUp => usage::ARROW_UP,
        NumLock => usage::NUM_LOCK,
        NumpadMultiply => usage::KEYPAD_MULTIPLY,
        Numpad0 => usage::KEYPAD_0,
        IntlBackslash => usage::INTL_BACKSLASH,
        ContextMenu => usage::CONTEXT_MENU,
        NumpadEqual => usage::KEYPAD_EQUAL,
        ControlLeft => usage::LEFT_CTRL,
        ShiftLeft => usage::LEFT_SHIFT,
        AltLeft => usage::LEFT_ALT,
        SuperLeft => usage::LEFT_GUI,
        ControlRight => usage::RIGHT_CTRL,
        ShiftRight => usage::RIGHT_SHIFT,
        AltRight => usage::RIGHT_ALT,
        SuperRight => usage::RIGHT_GUI,
        // System, media and IME keys are handled by the desktop, not sent to the host.
        _ => return None,
    };
    Some(u)
}

/// Cap hover motion packets to 250 Hz so high-polling mice do not flood the input channel.
const MOVE_INTERVAL: Duration = Duration::from_millis(4);
/// Unknown button code accepted by older Linux hosts' `PointerEncoder::button` to move the
/// pointer device without pressing or releasing any button.
const LEGACY_POINTER_MOVE_BUTTON: u8 = 255;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MoveKind {
    /// Protocol 0.9 `PointerMove`: dedicated mouse pointer movement on all updated hosts.
    PointerMove,
    /// Protocol < 0.9 Linux hosts: routes through `PointerEncoder::button` (`ezdisplay pointer`)
    /// so pointer movement stays on the mouse device instead of switching to the stylus device.
    LegacyLinuxPointerButton,
    /// Protocol < 0.9 non-Linux hosts: fallback to hover `PenSample`.
    LegacyPen,
}

/// Input state shared with the window event handler.
pub struct InputState {
    handle: ClientHandle,
    x: u16,
    y: u16,
    window_w: u32,
    window_h: u32,
    modifiers: u8,
    last_move_sent: Option<Instant>,
    last_sent_pos: Option<(u16, u16)>,
    pending_move: bool,
    /// Whether keyboard and mouse events are forwarded to the host. Pausing stops the
    /// forwarding so the local machine stays usable while the display window is open.
    forwarding: bool,
    /// Keys and buttons held down right now. Pausing releases them on the host so none stay
    /// stuck; resuming presses them again so the host matches the physical state.
    held_keys: HashSet<u16>,
    held_buttons: HashSet<u8>,
}

impl InputState {
    /// `forwarding` is the initial forwarding state. Pass false to start paused, which is what
    /// a host on this machine needs (see [`InputState::toggle_forwarding`]).
    pub fn new(handle: ClientHandle, forwarding: bool) -> Self {
        Self {
            handle,
            x: 0,
            y: 0,
            window_w: 0,
            window_h: 0,
            modifiers: 0,
            last_move_sent: None,
            last_sent_pos: None,
            pending_move: false,
            forwarding,
            held_keys: HashSet::new(),
            held_buttons: HashSet::new(),
        }
    }

    /// True while keyboard and mouse events are forwarded to the host.
    pub fn is_forwarding(&self) -> bool {
        self.forwarding
    }

    /// True while any mouse button is currently held down (e.g. during a drag).
    pub fn has_held_buttons(&self) -> bool {
        !self.held_buttons.is_empty()
    }

    /// Sets input forwarding on or off. When turning off, releases any held keys and buttons on
    /// the host so none stay stuck while focus is outside the virtual display.
    pub fn set_forwarding(&mut self, forwarding: bool) {
        if self.forwarding == forwarding {
            return;
        }
        self.forwarding = forwarding;
        self.pending_move = false;
        if forwarding {
            self.send_pointer_move(Instant::now());
        }
        for &usage in &self.held_keys {
            self.send_key(usage, forwarding);
        }
        for &button in &self.held_buttons {
            self.send_button(button, forwarding);
        }
    }

    /// Flips input forwarding and returns the new state.
    ///
    /// Pausing releases every held key and button on the host so none stay stuck while the local
    /// machine is used; resuming presses the keys and buttons held locally again, because the
    /// host released them on pause.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn toggle_forwarding(&mut self) -> bool {
        self.set_forwarding(!self.forwarding);
        self.forwarding
    }

    /// Releases every held key and button on the host and forgets them locally. Used when the
    /// window loses focus so keys do not stay stuck while the user is in another application.
    pub fn release_held(&mut self) {
        if self.forwarding {
            for &usage in &self.held_keys {
                self.send_key(usage, false);
            }
            for &button in &self.held_buttons {
                self.send_button(button, false);
            }
        }
        self.held_keys.clear();
        self.held_buttons.clear();
        self.pending_move = false;
        self.modifiers = 0;
    }

    fn move_kind(&self) -> MoveKind {
        if self
            .handle
            .host_proto_minor()
            .is_some_and(|m| m >= MINOR_POINTER_MOVE)
        {
            return MoveKind::PointerMove;
        }
        if self
            .handle
            .host_os()
            .is_some_and(|os| os.to_ascii_lowercase().contains("linux"))
        {
            return MoveKind::LegacyLinuxPointerButton;
        }
        MoveKind::LegacyPen
    }

    fn build_move_message(&self, t_us: u64) -> Message {
        match self.move_kind() {
            MoveKind::PointerMove => Message::PointerMove(PointerMove {
                t_us,
                x: self.x,
                y: self.y,
            }),
            MoveKind::LegacyLinuxPointerButton => Message::PointerButton(PointerButton {
                t_us,
                x: self.x,
                y: self.y,
                button: LEGACY_POINTER_MOVE_BUTTON,
                pressed: false,
            }),
            MoveKind::LegacyPen => Message::Pen(PenSample {
                t_us,
                x: self.x,
                y: self.y,
                pressure: 0,
                tilt_x: 0,
                tilt_y: 0,
                flags: PenSample::IN_RANGE,
            }),
        }
    }

    fn send_pointer_move(&mut self, now: Instant) {
        self.last_move_sent = Some(now);
        self.last_sent_pos = Some((self.x, self.y));
        self.pending_move = false;
        let msg = self.build_move_message(now_us());
        self.send(msg);
    }

    fn send_key(&self, usage: u16, pressed: bool) {
        self.send(Message::Key(Key {
            t_us: now_us(),
            usage,
            pressed,
        }));
    }

    fn send_button(&self, button: u8, pressed: bool) {
        self.send(Message::PointerButton(PointerButton {
            t_us: now_us(),
            x: self.x,
            y: self.y,
            button,
            pressed,
        }));
    }

    pub fn set_window_size(&mut self, width: u32, height: u32) {
        self.window_w = width;
        self.window_h = height;
    }

    pub fn set_modifiers(&mut self, ctrl: bool, shift: bool) {
        self.modifiers =
            if ctrl { Scroll::CTRL } else { 0 } | if shift { Scroll::SHIFT } else { 0 };
    }

    fn send(&self, msg: Message) {
        self.handle.send_input(&msg);
    }

    pub fn on_cursor_moved(&mut self, x: f64, y: f64) {
        self.x = normalize(x, f64::from(self.window_w));
        self.y = normalize(y, f64::from(self.window_h));
        if !self.forwarding {
            return;
        }
        if self.last_sent_pos == Some((self.x, self.y)) {
            self.pending_move = false;
            return;
        }
        let now = Instant::now();
        if self
            .last_move_sent
            .is_none_or(|t| now.saturating_duration_since(t) >= MOVE_INTERVAL)
        {
            self.send_pointer_move(now);
        } else {
            self.pending_move = true;
        }
    }

    /// Flushes a throttled pointer move if `MOVE_INTERVAL` has elapsed, or returns the instant
    /// when the event loop should wake up next so trailing hover/drag moves are never dropped.
    pub fn flush_pending_move(&mut self) -> Option<Instant> {
        if !self.forwarding || !self.pending_move {
            return None;
        }
        let now = Instant::now();
        match self.last_move_sent {
            Some(last) if now.saturating_duration_since(last) < MOVE_INTERVAL => {
                Some(last + MOVE_INTERVAL)
            }
            _ => {
                self.send_pointer_move(now);
                None
            }
        }
    }

    pub fn on_mouse_input(&mut self, state: ElementState, button: MouseButton) {
        let code = match button {
            MouseButton::Left => PointerButton::LEFT,
            MouseButton::Right => PointerButton::RIGHT,
            MouseButton::Middle => PointerButton::MIDDLE,
            _ => return,
        };
        let pressed = state == ElementState::Pressed;
        if pressed {
            self.held_buttons.insert(code);
        } else {
            self.held_buttons.remove(&code);
        }
        if self.forwarding {
            self.last_move_sent = Some(Instant::now());
            self.last_sent_pos = Some((self.x, self.y));
            self.pending_move = false;
            self.send_button(code, pressed);
        }
    }

    pub fn on_wheel(&mut self, delta: MouseScrollDelta) {
        if !self.forwarding {
            return;
        }
        // Protocol deltas are in 1/120 of a notch. A line is one notch; pixel deltas are
        // converted at 100 px per notch.
        let (dx, dy) = match delta {
            MouseScrollDelta::LineDelta(x, y) => (
                (f64::from(x) * 120.0).round() as i32,
                (f64::from(y) * 120.0).round() as i32,
            ),
            MouseScrollDelta::PixelDelta(p) => {
                ((p.x * 1.2).round() as i32, (p.y * 1.2).round() as i32)
            }
        };
        if dx == 0 && dy == 0 {
            return;
        }
        self.last_move_sent = Some(Instant::now());
        self.last_sent_pos = Some((self.x, self.y));
        self.pending_move = false;
        self.send(Message::Scroll(Scroll {
            t_us: now_us(),
            x: self.x,
            y: self.y,
            dx,
            dy,
            modifiers: self.modifiers,
        }));
    }

    pub fn on_key(&mut self, key: PhysicalKey, state: ElementState) {
        let PhysicalKey::Code(code) = key else {
            return;
        };
        let Some(usage) = hid_usage(code) else {
            return;
        };
        let pressed = state == ElementState::Pressed;
        if pressed {
            self.held_keys.insert(usage);
        } else {
            self.held_keys.remove(&usage);
        }
        if self.forwarding {
            self.send_key(usage, pressed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_keys_map_to_hid_usages() {
        assert_eq!(hid_usage(KeyCode::KeyA), Some(0x04));
        assert_eq!(hid_usage(KeyCode::KeyZ), Some(0x1D));
        assert_eq!(hid_usage(KeyCode::Digit1), Some(0x1E));
        assert_eq!(hid_usage(KeyCode::Digit0), Some(0x27));
        assert_eq!(hid_usage(KeyCode::Space), Some(usage::SPACE));
        assert_eq!(hid_usage(KeyCode::ControlLeft), Some(Key::LEFT_CTRL));
        assert_eq!(hid_usage(KeyCode::F11), Some(0x44));
        assert_eq!(hid_usage(KeyCode::F12), Some(0x45));
        assert_eq!(hid_usage(KeyCode::Escape), Some(usage::ESCAPE));
        assert_eq!(hid_usage(KeyCode::F13), Some(0x68));
        assert_eq!(hid_usage(KeyCode::F24), Some(0x73));
        assert_eq!(hid_usage(KeyCode::PrintScreen), Some(usage::PRINT_SCREEN));
        assert_eq!(hid_usage(KeyCode::AudioVolumeUp), None);
    }

    #[test]
    fn focus_loss_clears_held_keys_and_buttons() {
        let mut input = InputState::new(ClientHandle::new(), true);
        input.on_key(
            PhysicalKey::Code(KeyCode::ControlLeft),
            ElementState::Pressed,
        );
        input.on_mouse_input(ElementState::Pressed, MouseButton::Left);
        input.set_modifiers(true, false);
        input.release_held();
        assert!(input.held_keys.is_empty());
        assert!(input.held_buttons.is_empty());
        assert_eq!(input.modifiers, 0);
    }

    #[test]
    fn cursor_move_is_normalized() {
        let mut input = InputState::new(ClientHandle::new(), true);
        input.set_window_size(800, 600);
        input.on_cursor_moved(400.0, 300.0);
        // Centre of the window maps to the middle of the normalized range.
        assert!(input.x > 32000 && input.x < 33536, "x = {}", input.x);
        assert!(input.y > 32000 && input.y < 33536, "y = {}", input.y);
    }

    #[test]
    fn pausing_stops_forwarding_and_releases_held_input() {
        let mut input = InputState::new(ClientHandle::new(), true);
        assert!(input.is_forwarding());

        // A press while forwarding is tracked as held.
        input.on_key(PhysicalKey::Code(KeyCode::KeyA), ElementState::Pressed);
        input.on_mouse_input(ElementState::Pressed, MouseButton::Left);
        assert!(input.held_keys.contains(&0x04));
        assert!(input.held_buttons.contains(&PointerButton::LEFT));

        // Pausing flips the state but keeps tracking what is physically held.
        assert!(!input.toggle_forwarding());
        assert!(!input.is_forwarding());
        assert!(input.held_keys.contains(&0x04));
        assert!(input.held_buttons.contains(&PointerButton::LEFT));

        // Releasing while paused still updates the held set (the host already saw the release).
        input.on_key(PhysicalKey::Code(KeyCode::KeyA), ElementState::Released);
        input.on_mouse_input(ElementState::Released, MouseButton::Left);
        assert!(input.held_keys.is_empty());
        assert!(input.held_buttons.is_empty());

        // Resuming flips the state back.
        assert!(input.toggle_forwarding());
        assert!(input.is_forwarding());
    }

    #[test]
    fn paused_input_is_not_tracked_as_sent() {
        // With forwarding off from the start, held keys are still tracked locally.
        let mut input = InputState::new(ClientHandle::new(), false);
        input.on_key(PhysicalKey::Code(KeyCode::KeyB), ElementState::Pressed);
        assert!(input.held_keys.contains(&0x05));
        // Resuming presses the held key on the host; pausing again releases it.
        assert!(input.toggle_forwarding());
        assert!(!input.toggle_forwarding());
        assert!(input.held_keys.contains(&0x05));
    }

    #[test]
    fn throttled_cursor_move_marks_pending_and_flushes() {
        let mut input = InputState::new(ClientHandle::new(), true);
        input.set_window_size(1000, 1000);
        input.on_cursor_moved(100.0, 100.0);
        assert!(!input.pending_move);
        // Immediate follow-up within MOVE_INTERVAL is queued rather than dropped.
        input.on_cursor_moved(500.0, 500.0);
        assert!(input.pending_move);
        assert!(input.flush_pending_move().is_some());
        // Simulate interval elapsed and verify it flushes cleanly.
        input.last_move_sent = Some(Instant::now() - MOVE_INTERVAL);
        assert!(input.flush_pending_move().is_none());
        assert!(!input.pending_move);
        assert_eq!(input.last_sent_pos, Some((input.x, input.y)));
    }

    #[test]
    fn held_buttons_reports_active_drag() {
        let mut input = InputState::new(ClientHandle::new(), true);
        assert!(!input.has_held_buttons());
        input.on_mouse_input(ElementState::Pressed, MouseButton::Left);
        assert!(input.has_held_buttons());
        input.on_mouse_input(ElementState::Released, MouseButton::Left);
        assert!(!input.has_held_buttons());
    }
}
