//! Settings window shown when the app is started without command-line arguments.
//!
//! Uses a layered dark slate palette with elevated cards, custom toggle switches, segmented
//! controls, and sticky header/footer bars so all connection, display, quality, and audio
//! options stay clean and reachable at any window size.

use crate::config::{AppTab, CodecChoice, Config, HostAudioChoice, Mode, Quality};
use crate::ethernet::{self, EthernetSnapshot};
use crate::fileshare::{self, FileShareServer};
use crate::host::{HostController, HostSnapshot};
use crate::{
    CMD_QUIT_SESSION, CMD_RESUME_DISPLAY, ENV_FROM_SETTINGS, EXIT_OPEN_SETTINGS,
    SIGNAL_OPEN_SETTINGS, strip_ansi,
};
use eframe::egui::{
    self, Color32, CornerRadius, Margin, RichText, Sense, Stroke, StrokeKind, Vec2,
};
use ezd_host_service::HostStatus;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};

// ---- Palette ---------------------------------------------------------------------------------

const BG_APP: Color32 = Color32::from_rgb(15, 23, 42);
const BG_BAR: Color32 = Color32::from_rgb(19, 29, 50);
const BG_CARD: Color32 = Color32::from_rgb(24, 35, 56);
const BG_INPUT: Color32 = Color32::from_rgb(11, 18, 32);
const BG_CONTROL: Color32 = Color32::from_rgb(33, 47, 74);
const BG_CONTROL_HOVER: Color32 = Color32::from_rgb(44, 62, 96);
const BORDER_SUBTLE: Color32 = Color32::from_rgb(41, 56, 84);

const TEXT_PRIMARY: Color32 = Color32::from_rgb(241, 245, 249);
const TEXT_SECONDARY: Color32 = Color32::from_rgb(148, 163, 184);
const TEXT_MUTED: Color32 = Color32::from_rgb(100, 116, 139);

const ACCENT: Color32 = Color32::from_rgb(34, 197, 139);
const ACCENT_HOVER: Color32 = Color32::from_rgb(52, 216, 158);
const ON_ACCENT: Color32 = Color32::from_rgb(6, 35, 26);

const AMBER: Color32 = Color32::from_rgb(245, 166, 35);
const AMBER_BG: Color32 = Color32::from_rgb(46, 37, 24);
const DANGER: Color32 = Color32::from_rgb(248, 113, 113);
const DANGER_BG: Color32 = Color32::from_rgb(56, 25, 32);

/// Applies typography, spacing, and dark slate visuals once when the egui context starts.
fn apply_theme(ctx: &egui::Context) {
    let mut style = (*ctx.style_of(egui::Theme::Dark)).clone();
    style.spacing.item_spacing = Vec2::new(8.0, 8.0);
    style.spacing.button_padding = Vec2::new(12.0, 6.0);
    style.spacing.interact_size.y = 28.0;
    ctx.set_style_of(egui::Theme::Dark, style);
    ctx.set_theme(egui::Theme::Dark);

    let mut visuals = egui::Visuals::dark();
    visuals.dark_mode = true;
    visuals.window_fill = BG_APP;
    visuals.panel_fill = BG_APP;
    visuals.faint_bg_color = BG_CARD;
    visuals.extreme_bg_color = BG_INPUT;
    visuals.text_edit_bg_color = Some(BG_INPUT);
    visuals.code_bg_color = BG_INPUT;
    visuals.hyperlink_color = ACCENT;
    visuals.warn_fg_color = AMBER;
    visuals.error_fg_color = DANGER;
    visuals.selection.bg_fill = ACCENT;
    visuals.selection.stroke = Stroke::new(1.0, ON_ACCENT);
    visuals.button_frame = true;

    let radius = CornerRadius::same(8);
    visuals.widgets.noninteractive.bg_fill = BG_CARD;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER_SUBTLE);
    visuals.widgets.noninteractive.fg_stroke.color = TEXT_PRIMARY;
    visuals.widgets.noninteractive.corner_radius = radius;

    for state in [
        &mut visuals.widgets.inactive,
        &mut visuals.widgets.hovered,
        &mut visuals.widgets.active,
        &mut visuals.widgets.open,
    ] {
        state.bg_fill = BG_CONTROL;
        state.weak_bg_fill = BG_CONTROL;
        state.bg_stroke = Stroke::new(1.0, BORDER_SUBTLE);
        state.fg_stroke.color = TEXT_PRIMARY;
        state.corner_radius = radius;
    }
    visuals.widgets.hovered.bg_fill = BG_CONTROL_HOVER;
    visuals.widgets.hovered.weak_bg_fill = BG_CONTROL_HOVER;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, ACCENT);
    visuals.widgets.active.bg_stroke = Stroke::new(1.5, ACCENT);
    visuals.widgets.open.bg_stroke = Stroke::new(1.0, ACCENT);

    ctx.set_visuals(visuals);
}

/// Why the Settings window closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsExit {
    /// User clicked Connect or Return to Display; keep the live display session running and wait
    /// for the display child to signal `OpenSettings` or exit.
    WaitForDisplay,
    /// User quit the application.
    QuitApp,
}

/// Wake-up events sent from the display child watcher thread to `main`'s settings loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParentWake {
    /// Display island's Settings button was clicked (session still running).
    OpenSettings,
    /// Display child exited cleanly via Quit (close the whole app).
    ChildQuit,
    /// Display child exited via Quit Session or an error (reopen Settings).
    ChildStopped,
}

/// Shared state for a live display child process, kept alive across Settings window open/close.
#[derive(Default)]
pub struct SessionUiState {
    pub running: bool,
    pub stdin: Option<ChildStdin>,
    pub status_update: Option<String>,
    pub close_app: bool,
    pub wake_tx: Option<mpsc::Sender<ParentWake>>,
}

impl SessionUiState {
    /// Sends a control command (`QUIT_SESSION` or `RESUME_DISPLAY`) to the running display child.
    pub fn send_cmd(&mut self, cmd: &str) {
        if let Some(stdin) = self.stdin.as_mut() {
            let _ = writeln!(stdin, "{cmd}");
            let _ = stdin.flush();
        }
        if cmd == CMD_QUIT_SESSION {
            self.stdin = None;
        }
    }
}

/// Shows a fresh Settings window (guaranteed to appear on top on Wayland/X11/Windows) and returns
/// when the user connects, returns to the live display, or quits.
pub fn run_settings(
    config: &mut Config,
    status: &mut String,
    logs: Arc<Mutex<Vec<String>>>,
    share_server: Arc<Mutex<Option<FileShareServer>>>,
    session_state: Arc<Mutex<SessionUiState>>,
    host_ctrl: HostController,
    auto_connect_now: bool,
) -> SettingsExit {
    let shared = Arc::new(Mutex::new(config.clone()));
    let exit_reason = Arc::new(Mutex::new(SettingsExit::QuitApp));
    let app_config = shared.clone();
    let app_logs = logs;
    let app_exit = exit_reason.clone();
    let initial_status = {
        let mut st = session_state.lock().unwrap_or_else(|e| e.into_inner());
        st.status_update.take().unwrap_or_else(|| status.clone())
    };

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("ezdisplay client")
            .with_app_id(crate::icon::APP_ID)
            .with_icon(Arc::new(crate::icon::egui_icon()))
            .with_inner_size([560.0, 760.0])
            .with_min_inner_size([460.0, 540.0]),
        ..Default::default()
    };
    if let Err(e) = eframe::run_native(
        "ezdisplay client",
        options,
        Box::new(move |cc| {
            apply_theme(&cc.egui_ctx);
            Ok(Box::new(SettingsApp {
                config: app_config,
                logs: app_logs,
                status: initial_status,
                log_open: true,
                copied: false,
                clipboard: arboard::Clipboard::new().ok(),
                eth_state: Arc::new(Mutex::new(EthernetUiState::default())),
                eth_selected: 0,
                eth_open: false,
                eth_cmd_copied: false,
                wol_cmd_copied: false,
                eth_scan_started: false,
                share_server,
                transfer_open: false,
                share_url_copied: false,
                transfer_state: Arc::new(Mutex::new(TransferUiState::default())),
                session_state,
                host_ctrl,
                host_copied_addr: None,
                host_copied_uri: false,
                pending_auto_connect: auto_connect_now,
                exit_reason: app_exit,
            }))
        }),
    ) {
        tracing::error!(%e, "settings window failed");
    }

    *config = shared
        .lock()
        .map(|c| c.clone())
        .unwrap_or_else(|e| e.into_inner().clone());
    *status = String::new();
    *exit_reason.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Default)]
struct EthernetUiState {
    snapshot: Option<EthernetSnapshot>,
    busy: bool,
    feedback: Option<(bool, String)>,
}

#[derive(Default)]
struct TransferUiState {
    busy: bool,
    feedback: Option<(bool, String)>,
}

struct SettingsApp {
    config: Arc<Mutex<Config>>,
    logs: Arc<Mutex<Vec<String>>>,
    status: String,
    log_open: bool,
    copied: bool,
    clipboard: Option<arboard::Clipboard>,
    eth_state: Arc<Mutex<EthernetUiState>>,
    eth_selected: usize,
    eth_open: bool,
    eth_cmd_copied: bool,
    wol_cmd_copied: bool,
    eth_scan_started: bool,
    share_server: Arc<Mutex<Option<FileShareServer>>>,
    transfer_open: bool,
    share_url_copied: bool,
    transfer_state: Arc<Mutex<TransferUiState>>,
    session_state: Arc<Mutex<SessionUiState>>,
    host_ctrl: HostController,
    host_copied_addr: Option<String>,
    host_copied_uri: bool,
    pending_auto_connect: bool,
    exit_reason: Arc<Mutex<SettingsExit>>,
}

/// Copies `text` to the system clipboard, using `arboard` and (on Linux) falling back to
/// `wl-copy` / `xclip` / `xsel` so the selection also survives if the window closes.
fn copy_to_clipboard(clipboard: &mut Option<arboard::Clipboard>, text: &str) -> bool {
    let mut ok = false;
    #[cfg(target_os = "linux")]
    {
        use std::io::Write;
        use std::process::{Command, Stdio};

        let tools: &[(&str, &[&str])] = if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            &[
                ("wl-copy", &[]),
                ("xclip", &["-selection", "clipboard"]),
                ("xsel", &["--clipboard", "--input"]),
            ]
        } else {
            &[
                ("xclip", &["-selection", "clipboard"]),
                ("xsel", &["--clipboard", "--input"]),
                ("wl-copy", &[]),
            ]
        };
        for &(bin, args) in tools {
            if let Ok(mut child) = Command::new(bin)
                .args(args)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                && let Some(mut stdin) = child.stdin.take()
                && stdin.write_all(text.as_bytes()).is_ok()
            {
                drop(stdin);
                if child.wait().is_ok_and(|s| s.success()) {
                    ok = true;
                    break;
                }
            }
        }
    }
    if ok {
        return true;
    }
    if clipboard.is_none() {
        *clipboard = arboard::Clipboard::new().ok();
    }
    if let Some(cb) = clipboard.as_mut() {
        match cb.set_text(text.to_owned()) {
            Ok(()) => ok = true,
            Err(e) => tracing::warn!(%e, "clipboard copy failed"),
        }
    }
    ok
}

impl SettingsApp {
    /// Draws a small crisp monitor emblem in the header.
    fn draw_logo(ui: &mut egui::Ui) {
        let size = Vec2::splat(36.0);
        let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
        let p = ui.painter();
        p.rect_filled(rect, CornerRadius::same(10), BG_CARD);
        p.rect_stroke(
            rect,
            CornerRadius::same(10),
            Stroke::new(1.0, BORDER_SUBTLE),
            StrokeKind::Inside,
        );
        // Monitor frame
        let screen = egui::Rect::from_center_size(
            rect.center() - Vec2::new(0.0, 2.5),
            Vec2::new(20.0, 14.0),
        );
        p.rect_filled(screen, CornerRadius::same(3), BG_INPUT);
        p.rect_stroke(
            screen,
            CornerRadius::same(3),
            Stroke::new(1.6, ACCENT),
            StrokeKind::Inside,
        );
        // Stand
        let stand_y = screen.bottom() + 3.0;
        p.line_segment(
            [
                egui::pos2(rect.center().x - 5.0, stand_y),
                egui::pos2(rect.center().x + 5.0, stand_y),
            ],
            Stroke::new(1.8, TEXT_SECONDARY),
        );
        // Live dot inside screen
        p.circle_filled(screen.right_top() + Vec2::new(-4.0, 4.0), 2.0, AMBER);
    }

    /// Elevated rounded card container with a subtle title header.
    fn card(
        ui: &mut egui::Ui,
        title: &str,
        subtitle: &str,
        add_contents: impl FnOnce(&mut egui::Ui),
    ) {
        egui::Frame::new()
            .fill(BG_CARD)
            .stroke(Stroke::new(1.0, BORDER_SUBTLE))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::symmetric(16, 14))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    let (dot_rect, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                    ui.painter().circle_filled(dot_rect.center(), 3.5, ACCENT);
                    ui.label(RichText::new(title).size(14.5).strong().color(TEXT_PRIMARY));
                    if !subtitle.is_empty() {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(RichText::new(subtitle).size(11.5).color(TEXT_MUTED));
                        });
                    }
                });
                ui.add_space(6.0);
                add_contents(ui);
            });
    }

    /// Muted form field label with a consistent width.
    fn field_label(ui: &mut egui::Ui, text: &str) {
        ui.label(RichText::new(text).size(13.0).color(TEXT_SECONDARY));
    }

    /// Styled single-line text field stretching to fill the remaining row width.
    fn text_input(ui: &mut egui::Ui, value: &mut String, hint: &str) -> egui::Response {
        ui.add(
            egui::TextEdit::singleline(value)
                .desired_width(f32::INFINITY)
                .margin(Margin::symmetric(10, 7))
                .hint_text(RichText::new(hint).color(TEXT_MUTED)),
        )
    }

    /// Segmented pill selector spanning the available width.
    fn segmented<T: Copy + PartialEq>(ui: &mut egui::Ui, current: &mut T, options: &[(T, &str)]) {
        egui::Frame::new()
            .fill(BG_INPUT)
            .stroke(Stroke::new(1.0, BORDER_SUBTLE))
            .corner_radius(CornerRadius::same(9))
            .inner_margin(Margin::same(3))
            .show(ui, |ui| {
                let count = options.len().max(1) as f32;
                let spacing = 4.0;
                let total_w = ui.available_width();
                let item_w = ((total_w - spacing * (count - 1.0)) / count).max(56.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = spacing;
                    for &(val, label) in options {
                        let selected = *current == val;
                        let fill = if selected {
                            ACCENT
                        } else {
                            Color32::TRANSPARENT
                        };
                        let text_color = if selected { ON_ACCENT } else { TEXT_SECONDARY };
                        let mut text = RichText::new(label).size(12.5).color(text_color);
                        if selected {
                            text = text.strong();
                        }
                        let btn = egui::Button::new(text)
                            .fill(fill)
                            .stroke(Stroke::NONE)
                            .corner_radius(CornerRadius::same(6))
                            .min_size(Vec2::new(item_w, 28.0));
                        if ui.add(btn).clicked() {
                            *current = val;
                        }
                    }
                });
            });
    }

    /// Compact pill toggle switch with a label.
    fn toggle_row(ui: &mut egui::Ui, on: &mut bool, label: &str) -> bool {
        let mut changed = false;
        ui.horizontal(|ui| {
            let desired = Vec2::new(36.0, 20.0);
            let (rect, response) = ui.allocate_exact_size(desired, Sense::click());
            if response.clicked() {
                *on = !*on;
                changed = true;
            }
            let anim = ui.ctx().animate_bool_responsive(response.id, *on);
            let bg = if *on {
                if response.hovered() {
                    ACCENT_HOVER
                } else {
                    ACCENT
                }
            } else if response.hovered() {
                BG_CONTROL_HOVER
            } else {
                BG_CONTROL
            };
            let radius = rect.height() * 0.5;
            ui.painter()
                .rect_filled(rect, CornerRadius::same(radius as u8), bg);
            if !*on {
                ui.painter().rect_stroke(
                    rect,
                    CornerRadius::same(radius as u8),
                    Stroke::new(1.0, BORDER_SUBTLE),
                    StrokeKind::Inside,
                );
            }
            let knob_r = rect.height() * 0.36;
            let knob_x = egui::lerp((rect.left() + radius)..=(rect.right() - radius), anim);
            let knob_color = if *on { ON_ACCENT } else { TEXT_PRIMARY };
            ui.painter()
                .circle_filled(egui::pos2(knob_x, rect.center().y), knob_r, knob_color);

            let label_resp = ui.add(
                egui::Label::new(RichText::new(label).size(13.0).color(TEXT_PRIMARY))
                    .sense(Sense::click()),
            );
            if label_resp.clicked() {
                *on = !*on;
                changed = true;
            }
        });
        changed
    }

    /// Prominent accent CTA button.
    fn primary_button(ui: &mut egui::Ui, text: &str, enabled: bool) -> bool {
        ui.add_enabled_ui(enabled, |ui| {
            let fill = if enabled { ACCENT } else { BG_CONTROL };
            let fg = if enabled { ON_ACCENT } else { TEXT_MUTED };
            let button = egui::Button::new(RichText::new(text).size(13.5).color(fg).strong())
                .fill(fill)
                .stroke(Stroke::NONE)
                .min_size(Vec2::new(140.0, 36.0))
                .corner_radius(CornerRadius::same(9));
            ui.add(button).clicked()
        })
        .inner
    }

    /// Secondary ghost/outline button.
    fn secondary_button(ui: &mut egui::Ui, text: &str) -> bool {
        let button = egui::Button::new(RichText::new(text).size(13.0).color(TEXT_SECONDARY))
            .fill(BG_CONTROL)
            .stroke(Stroke::new(1.0, BORDER_SUBTLE))
            .min_size(Vec2::new(88.0, 36.0))
            .corner_radius(CornerRadius::same(9));
        ui.add(button).clicked()
    }

    /// Tiny subtle button used inside the embedded log terminal header.
    fn mini_button(ui: &mut egui::Ui, text: &str) -> bool {
        let btn = egui::Button::new(RichText::new(text).size(11.0).color(TEXT_SECONDARY))
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::new(1.0, BORDER_SUBTLE))
            .corner_radius(CornerRadius::same(6))
            .min_size(Vec2::new(44.0, 20.0));
        ui.add(btn).clicked()
    }

    /// Danger-tinted action button (used for disconnecting a live session).
    fn danger_button(ui: &mut egui::Ui, label: &str) -> bool {
        let btn = egui::Button::new(RichText::new(label).size(13.0).strong().color(DANGER))
            .fill(DANGER_BG)
            .stroke(Stroke::new(1.0, DANGER.gamma_multiply(0.6)))
            .corner_radius(CornerRadius::same(9))
            .min_size(Vec2::new(112.0, 36.0));
        ui.add(btn).clicked()
    }

    /// Sends a control command (`QUIT_SESSION` or `RESUME_DISPLAY`) to the running display child.
    fn send_session_cmd(&self, cmd: &str) {
        self.session_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .send_cmd(cmd);
    }

    /// Spawns the display window as a child process while keeping session state alive in the
    /// parent so opening Settings from the top-center island never disconnects the session.
    fn start_session(&mut self, ctx: &egui::Context, c: &Config) -> bool {
        {
            let st = self.session_state.lock().unwrap_or_else(|e| e.into_inner());
            if st.running {
                return true;
            }
        }
        if let Err(e) = c.save() {
            self.push_ui_log("[warn]", &format!("Could not save settings: {e}"));
        }
        let exe = match std::env::current_exe() {
            Ok(p) => p,
            Err(e) => {
                let msg = format!("Could not find the app executable: {e}");
                self.status = msg.clone();
                self.push_ui_log("[error]", &msg);
                return false;
            }
        };
        let transport = match c.mode {
            Mode::Tcp => "TCP",
            Mode::Wifi => "Wi-Fi",
        };
        self.status.clear();
        self.push_ui_log(
            "[session]",
            &format!(
                "Connecting to {} ({transport}, quality={}, codec={})...",
                c.host.trim(),
                c.quality.as_str(),
                c.codec.as_str()
            ),
        );

        let mut command = Command::new(exe);
        command
            .args(c.cli_args())
            .env(ENV_FROM_SETTINGS, "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000);
        }
        let mut child = match command.spawn() {
            Ok(ch) => ch,
            Err(e) => {
                let msg = format!("Could not start the display process: {e}");
                self.status = msg.clone();
                self.push_ui_log("[error]", &msg);
                return false;
            }
        };

        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        {
            let mut st = self.session_state.lock().unwrap_or_else(|e| e.into_inner());
            st.running = true;
            st.stdin = stdin;
            st.status_update = None;
            st.close_app = false;
        }

        let captured_stdout = Arc::new(Mutex::new(Vec::<String>::new()));
        let captured_stderr = Arc::new(Mutex::new(Vec::<String>::new()));

        let out_handle = stdout.map(|out| {
            let logs = self.logs.clone();
            let state = self.session_state.clone();
            let cap = captured_stdout.clone();
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(out).lines().map_while(Result::ok) {
                    let clean = strip_ansi(&line);
                    let trimmed = clean.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    if trimmed == SIGNAL_OPEN_SETTINGS {
                        let st = state.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(tx) = st.wake_tx.as_ref() {
                            let _ = tx.send(ParentWake::OpenSettings);
                        }
                        ctx.request_repaint();
                        continue;
                    }
                    cap.lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(trimmed.to_string());
                    {
                        let mut l = logs.lock().unwrap_or_else(|e| e.into_inner());
                        l.push(trimmed.to_string());
                        if l.len() > 200 {
                            let excess = l.len() - 200;
                            l.drain(..excess);
                        }
                    }
                    ctx.request_repaint();
                }
            })
        });

        let err_handle = stderr.map(|err| {
            let logs = self.logs.clone();
            let cap = captured_stderr.clone();
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(err).lines().map_while(Result::ok) {
                    let clean = strip_ansi(&line);
                    let trimmed = clean.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    cap.lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(trimmed.to_string());
                    {
                        let mut l = logs.lock().unwrap_or_else(|e| e.into_inner());
                        l.push(trimmed.to_string());
                        if l.len() > 200 {
                            let excess = l.len() - 200;
                            l.drain(..excess);
                        }
                    }
                    ctx.request_repaint();
                }
            })
        });

        let state = self.session_state.clone();
        let logs = self.logs.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let status = child.wait();
            if let Some(h) = out_handle {
                let _ = h.join();
            }
            if let Some(h) = err_handle {
                let _ = h.join();
            }

            let out_lines = captured_stdout.lock().unwrap_or_else(|e| e.into_inner());
            let err_lines = captured_stderr.lock().unwrap_or_else(|e| e.into_inner());

            let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
            st.running = false;
            st.stdin = None;
            let wake = match status {
                Ok(s) if s.success() => {
                    st.close_app = true;
                    ParentWake::ChildQuit
                }
                Ok(s) if s.code() == Some(EXIT_OPEN_SETTINGS) => {
                    let mut l = logs.lock().unwrap_or_else(|e| e.into_inner());
                    l.push("[session] Disconnected.".to_string());
                    st.status_update = Some("Session disconnected.".to_string());
                    ParentWake::ChildStopped
                }
                Ok(s) => {
                    let reason = out_lines
                        .iter()
                        .rev()
                        .find_map(|line| {
                            line.rsplit_once("session failed e=")
                                .map(|(_, msg)| msg.trim().to_string())
                        })
                        .or_else(|| {
                            err_lines.iter().rev().find_map(|line| {
                                line.strip_prefix("Error: ").map(|m| m.trim().to_string())
                            })
                        })
                        .or_else(|| {
                            if s.code().is_none() {
                                return Some(format!("display process crashed ({s})"));
                            }
                            out_lines
                                .iter()
                                .chain(err_lines.iter())
                                .rev()
                                .find(|l| {
                                    !l.contains("ffmpeg:")
                                        && (l.contains("ERROR") || l.contains("error"))
                                })
                                .cloned()
                        })
                        .unwrap_or_else(|| format!("exit status {s}"));
                    let msg = format!("Connection failed: {reason}");
                    let mut l = logs.lock().unwrap_or_else(|e| e.into_inner());
                    l.push(format!("[error] {msg}"));
                    st.status_update = Some(msg);
                    ParentWake::ChildStopped
                }
                Err(e) => {
                    let msg = format!("Display process error: {e}");
                    let mut l = logs.lock().unwrap_or_else(|e| e.into_inner());
                    l.push(format!("[error] {msg}"));
                    st.status_update = Some(msg);
                    ParentWake::ChildStopped
                }
            };
            if let Some(tx) = st.wake_tx.as_ref() {
                let _ = tx.send(wake);
            }
            ctx.request_repaint();
        });
        true
    }

    /// Triggers an asynchronous scan of local Ethernet interfaces and connected peers.
    fn trigger_eth_scan(&self, ctx: &egui::Context) {
        {
            let mut st = self.eth_state.lock().unwrap_or_else(|e| e.into_inner());
            if st.busy {
                return;
            }
            st.busy = true;
        }
        let state = self.eth_state.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let snap = ethernet::scan();
            let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
            st.snapshot = Some(snap);
            st.busy = false;
            ctx.request_repaint();
        });
    }

    /// Runs an asynchronous Ethernet setup action (`enable_shared` or `revert_dhcp`), logs the
    /// result to the Activity log, and refreshes the Ethernet snapshot.
    fn trigger_eth_action(
        &self,
        ctx: &egui::Context,
        enable: bool,
        device: String,
        connection: Option<String>,
    ) {
        {
            let mut st = self.eth_state.lock().unwrap_or_else(|e| e.into_inner());
            if st.busy {
                return;
            }
            st.busy = true;
            st.feedback = None;
        }
        let state = self.eth_state.clone();
        let logs = self.logs.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = if enable {
                ethernet::enable_shared(&device, connection.as_deref())
            } else {
                ethernet::revert_dhcp(&device, connection.as_deref())
            };
            let snap = ethernet::scan();
            let (ok, msg) = match result {
                Ok(m) => (true, m),
                Err(e) => (false, e),
            };
            {
                let mut l = logs.lock().unwrap_or_else(|e| e.into_inner());
                let tag = if ok { "[ethernet]" } else { "[error]" };
                l.push(format!("{tag} {msg}"));
                if l.len() > 200 {
                    let excess = l.len() - 200;
                    l.drain(..excess);
                }
            }
            let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
            st.snapshot = Some(snap);
            st.feedback = Some((ok, msg));
            st.busy = false;
            ctx.request_repaint();
        });
    }

    /// Renders the collapsible Direct Ethernet Link setup card.
    fn ethernet_card(&mut self, ui: &mut egui::Ui, c: &mut Config) {
        if !self.eth_scan_started {
            self.eth_scan_started = true;
            self.trigger_eth_scan(ui.ctx());
        }

        let (snapshot, busy, feedback) = {
            let st = self.eth_state.lock().unwrap_or_else(|e| e.into_inner());
            (st.snapshot.clone(), st.busy, st.feedback.clone())
        };

        let summary = if busy && snapshot.is_none() {
            "Scanning Ethernet ports...".to_string()
        } else if let Some(snap) = snapshot.as_ref() {
            if let Some(port) = snap.ports.get(self.eth_selected).or(snap.ports.first()) {
                match (port.shared, port.is_connected(), port.peer_ip.as_deref()) {
                    (true, true, Some(peer)) => format!("{} · Shared · Host {peer}", port.device),
                    (true, true, None) => format!("{} · Shared · Ready", port.device),
                    (true, false, _) => format!("{} · Shared · Plug in cable", port.device),
                    (false, true, _) => format!("{} · Connected (standard)", port.device),
                    (false, false, _) => format!("{} · Unplugged", port.device),
                }
            } else {
                "Direct cable · Internet sharing".to_string()
            }
        } else {
            "Direct cable · Internet sharing".to_string()
        };

        egui::Frame::new()
            .fill(BG_CARD)
            .stroke(Stroke::new(1.0, BORDER_SUBTLE))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::symmetric(16, 12))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    let dot_color = snapshot
                        .as_ref()
                        .and_then(|s| s.ports.get(self.eth_selected).or(s.ports.first()))
                        .map(|p| {
                            if p.shared && p.is_connected() {
                                ACCENT
                            } else if p.shared {
                                AMBER
                            } else {
                                TEXT_MUTED
                            }
                        })
                        .unwrap_or(TEXT_MUTED);
                    let (dot_rect, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                    ui.painter().circle_filled(dot_rect.center(), 3.5, dot_color);
                    ui.label(
                        RichText::new("Direct Ethernet Link")
                            .size(14.5)
                            .strong()
                            .color(TEXT_PRIMARY),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let toggle_lbl = if self.eth_open { "Hide" } else { "Setup" };
                        if Self::mini_button(ui, toggle_lbl) {
                            self.eth_open = !self.eth_open;
                            if self.eth_open {
                                self.trigger_eth_scan(ui.ctx());
                            }
                        }
                        ui.label(RichText::new(&summary).size(11.5).color(TEXT_MUTED));
                    });
                });

                if !self.eth_open {
                    return;
                }

                ui.add_space(6.0);
                ui.add(
                    egui::Label::new(
                        RichText::new(
                            "Plug an Ethernet cable directly between this PC and the host PC. Shared mode gives the host PC an IP and shares this PC's internet while streaming over 0.2 ms local TCP (up to 80 Mbit/s, High/Lossless HEVC).",
                        )
                        .size(11.5)
                        .color(TEXT_SECONDARY),
                    )
                    .wrap(),
                );
                ui.add_space(8.0);

                if let Some(snap) = snapshot.as_ref() {
                    if let Some(note) = &snap.note {
                        ui.add(
                            egui::Label::new(RichText::new(note).size(12.0).color(AMBER)).wrap(),
                        );
                    } else if !snap.ports.is_empty() {
                        if self.eth_selected >= snap.ports.len() {
                            self.eth_selected = 0;
                        }

                        if snap.ports.len() > 1 {
                            ui.horizontal(|ui| {
                                Self::field_label(ui, "Ethernet port");
                                for (idx, p) in snap.ports.iter().enumerate() {
                                    let active = idx == self.eth_selected;
                                    let resp = ui.add(
                                        egui::Button::new(
                                            RichText::new(&p.device).size(12.0).color(if active {
                                                ON_ACCENT
                                            } else {
                                                TEXT_PRIMARY
                                            }),
                                        )
                                        .fill(if active { ACCENT } else { BG_CONTROL })
                                        .corner_radius(CornerRadius::same(6)),
                                    );
                                    if resp.clicked() {
                                        self.eth_selected = idx;
                                    }
                                }
                            });
                            ui.add_space(4.0);
                        }

                        let port = &snap.ports[self.eth_selected];
                        // Remember the host's Ethernet MAC automatically once detected so WoL
                        // still works later when the host PC is powered off.
                        if c.wol_mac.trim().is_empty()
                            && let Some(mac) = port.peer_mac.as_deref()
                        {
                            c.wol_mac = mac.to_string();
                        }

                        egui::Frame::new()
                            .fill(BG_INPUT)
                            .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(Margin::symmetric(10, 8))
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(&port.device)
                                            .monospace()
                                            .size(12.0)
                                            .strong()
                                            .color(TEXT_PRIMARY),
                                    );
                                    let mode_text = if port.shared {
                                        "Shared (DHCP + Internet)"
                                    } else {
                                        "Standard"
                                    };
                                    ui.label(
                                        RichText::new(format!("· {} · {}", port.state, mode_text))
                                            .size(11.5)
                                            .color(if port.shared { ACCENT } else { TEXT_MUTED }),
                                    );
                                });
                                ui.horizontal(|ui| {
                                    let local = port.local_ip.as_deref().unwrap_or("—");
                                    let peer = port.peer_ip.as_deref().unwrap_or("not detected yet");
                                    ui.label(
                                        RichText::new(format!(
                                            "This PC: {local}   |   Host PC: {peer}"
                                        ))
                                        .monospace()
                                        .size(11.5)
                                        .color(TEXT_SECONDARY),
                                    );
                                });
                            });

                        ui.add_space(6.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.add_enabled_ui(!busy, |ui| {
                                if !port.shared {
                                    if Self::primary_button(
                                        ui,
                                        "Enable Direct Ethernet (Share Internet)",
                                        true,
                                    ) {
                                        self.trigger_eth_action(
                                            ui.ctx(),
                                            true,
                                            port.device.clone(),
                                            port.connection.clone(),
                                        );
                                    }
                                } else if Self::secondary_button(ui, "Revert to DHCP") {
                                    self.trigger_eth_action(
                                        ui.ctx(),
                                        false,
                                        port.device.clone(),
                                        port.connection.clone(),
                                    );
                                }

                                if Self::secondary_button(
                                    ui,
                                    if busy { "Scanning..." } else { "Detect Host" },
                                ) {
                                    self.trigger_eth_scan(ui.ctx());
                                }

                                if let Some(peer_addr) = port.peer_addr()
                                    && Self::primary_button(
                                        ui,
                                        &format!("Use {peer_addr}"),
                                        true,
                                    )
                                {
                                    c.mode = Mode::Tcp;
                                    c.host = peer_addr.clone();
                                    c.quality = Quality::High;
                                    c.codec = CodecChoice::Hevc;
                                    if let Some(mac) = port.peer_mac.as_deref() {
                                        c.wol_mac = mac.to_string();
                                    }
                                    let mut l =
                                        self.logs.lock().unwrap_or_else(|e| e.into_inner());
                                    l.push(format!(
                                        "[ethernet] Selected {peer_addr} (TCP, High quality, HEVC)."
                                    ));
                                }
                            });
                        });

                        // ---- Wake-on-LAN over direct Ethernet cable --------------------------
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            Self::field_label(ui, "Wake-on-LAN MAC");
                            ui.add(
                                egui::TextEdit::singleline(&mut c.wol_mac)
                                    .desired_width(165.0)
                                    .margin(Margin::symmetric(8, 5))
                                    .hint_text(
                                        RichText::new("e8:d8:d1:3d:7a:9a").color(TEXT_MUTED),
                                    ),
                            );
                            let can_wake =
                                port.link_up() && ethernet::parse_mac(&c.wol_mac).is_ok();
                            if Self::primary_button(ui, "Wake Host (WoL)", can_wake) {
                                let res = ethernet::send_wol(&c.wol_mac, port);
                                let (ok, msg) = match res {
                                    Ok(m) => (true, m),
                                    Err(e) => (false, e),
                                };
                                {
                                    let mut l =
                                        self.logs.lock().unwrap_or_else(|e| e.into_inner());
                                    let tag = if ok { "[wol]" } else { "[error]" };
                                    l.push(format!("{tag} {msg}"));
                                    if l.len() > 200 {
                                        let excess = l.len() - 200;
                                        l.drain(..excess);
                                    }
                                }
                                let mut st =
                                    self.eth_state.lock().unwrap_or_else(|e| e.into_inner());
                                st.feedback = Some((ok, msg));
                            }
                        });
                        if !port.link_up() {
                            ui.label(
                                RichText::new(
                                    "Plug in the Ethernet cable between both PCs to enable Wake-on-LAN.",
                                )
                                .size(11.0)
                                .color(TEXT_MUTED),
                            );
                        } else if c.wol_mac.trim().is_empty() {
                            ui.label(
                                RichText::new(
                                    "Connect once while the host PC is on to auto-save its MAC address, or enter it above.",
                                )
                                .size(11.0)
                                .color(TEXT_MUTED),
                            );
                        }
                    }
                } else {
                    ui.label(
                        RichText::new("Checking NetworkManager Ethernet ports...")
                            .size(12.0)
                            .color(TEXT_MUTED),
                    );
                }

                if let Some((ok, msg)) = feedback {
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(msg)
                                .size(11.5)
                                .color(if ok { ACCENT } else { DANGER }),
                        )
                        .wrap(),
                    );
                }

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("Host PC one-time TCP setup (Linux):")
                            .size(11.5)
                            .color(TEXT_SECONDARY),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let wol_lbl = if self.wol_cmd_copied {
                            "WoL copied"
                        } else {
                            "Copy WoL setup"
                        };
                        if Self::mini_button(ui, wol_lbl) {
                            self.wol_cmd_copied =
                                copy_to_clipboard(&mut self.clipboard, ethernet::HOST_WOL_SETUP_CMD);
                        }
                        let lbl = if self.eth_cmd_copied {
                            "Copied"
                        } else {
                            "Copy TCP setup"
                        };
                        if Self::mini_button(ui, lbl) {
                            self.eth_cmd_copied =
                                copy_to_clipboard(&mut self.clipboard, ethernet::HOST_TCP_SETUP_CMD);
                        }
                    });
                });
                egui::Frame::new()
                    .fill(BG_INPUT)
                    .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::symmetric(8, 6))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.add(
                            egui::Label::new(
                                RichText::new(ethernet::HOST_TCP_SETUP_CMD)
                                    .monospace()
                                    .size(10.5)
                                    .color(TEXT_MUTED),
                            )
                            .wrap(),
                        );
                    });
            });
    }

    /// Starts or stops the background LAN File Share server to match `enabled`.
    fn sync_share_server(&self, enabled: bool) {
        let mut guard = self.share_server.lock().unwrap_or_else(|e| e.into_inner());
        if enabled && guard.is_none() {
            let dir = fileshare::default_share_dir();
            let bind = format!("0.0.0.0:{}", fileshare::SHARE_PORT);
            match FileShareServer::start(&bind, dir) {
                Ok(srv) => {
                    let msg = format!(
                        "LAN File Share running on port {} ({})",
                        srv.port(),
                        srv.share_dir().display()
                    );
                    *guard = Some(srv);
                    self.push_ui_log("[fileshare]", &msg);
                    let mut st = self
                        .transfer_state
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    st.feedback = Some((true, msg));
                }
                Err(e) => {
                    self.push_ui_log("[error]", &e);
                    let mut st = self
                        .transfer_state
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    st.feedback = Some((false, e));
                }
            }
        } else if !enabled && guard.take().is_some() {
            let msg = "LAN File Share stopped.".to_string();
            self.push_ui_log("[fileshare]", &msg);
            let mut st = self
                .transfer_state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            st.feedback = Some((true, msg));
        }
    }

    fn push_ui_log(&self, tag: &str, msg: &str) {
        let mut l = self.logs.lock().unwrap_or_else(|e| e.into_inner());
        l.push(format!("{tag} {msg}"));
        if l.len() > 200 {
            let excess = l.len() - 200;
            l.drain(..excess);
        }
    }

    /// Pushes dropped or picked files to the host PC in a background thread.
    fn trigger_file_push(
        &self,
        ctx: &egui::Context,
        paths: Vec<PathBuf>,
        host: String,
        ssh_user: String,
    ) {
        {
            let mut st = self
                .transfer_state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if st.busy {
                return;
            }
            st.busy = true;
            st.feedback = Some((true, format!("Sending {} item(s) to host...", paths.len())));
        }
        let state = self.transfer_state.clone();
        let logs = self.logs.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let res = fileshare::push_files_ssh(&paths, &host, &ssh_user);
            let (ok, msg) = match res {
                Ok(m) => (true, m),
                Err(e) => (false, e),
            };
            {
                let mut l = logs.lock().unwrap_or_else(|e| e.into_inner());
                let tag = if ok { "[fileshare]" } else { "[error]" };
                l.push(format!("{tag} {msg}"));
                if l.len() > 200 {
                    let excess = l.len() - 200;
                    l.drain(..excess);
                }
            }
            let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
            st.feedback = Some((ok, msg));
            st.busy = false;
            ctx.request_repaint();
        });
    }

    /// Renders the collapsible File Transfer card (LAN HTTP File Share + SFTP / drag-and-drop push).
    fn file_transfer_card(&mut self, ui: &mut egui::Ui, c: &mut Config) {
        // Handle OS drag-and-drop onto the settings window from anywhere.
        let dropped: Vec<PathBuf> = ui.ctx().input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .collect()
        });
        if !dropped.is_empty() {
            self.transfer_open = true;
            self.trigger_file_push(ui.ctx(), dropped, c.host.clone(), c.ssh_user.clone());
        }

        let share_running = self
            .share_server
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some();
        let local_eth_ip = self
            .eth_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .snapshot
            .as_ref()
            .and_then(|s| s.ports.get(self.eth_selected).or(s.ports.first()))
            .and_then(|p| p.local_ip.clone());
        let share_url = format!(
            "http://{}:{}",
            local_eth_ip.as_deref().unwrap_or("10.42.0.1"),
            fileshare::SHARE_PORT
        );

        let (busy, feedback) = {
            let st = self
                .transfer_state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            (st.busy, st.feedback.clone())
        };

        let summary = if busy {
            "Transferring files...".to_string()
        } else if share_running {
            format!("Share ON · {share_url}")
        } else {
            "Two-way LAN share · Drag & drop".to_string()
        };

        egui::Frame::new()
            .fill(BG_CARD)
            .stroke(Stroke::new(1.0, BORDER_SUBTLE))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::symmetric(16, 12))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    let dot_color = if share_running { ACCENT } else { TEXT_MUTED };
                    let (dot_rect, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                    ui.painter().circle_filled(dot_rect.center(), 3.5, dot_color);
                    ui.label(
                        RichText::new("File Transfer")
                            .size(14.5)
                            .strong()
                            .color(TEXT_PRIMARY),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let lbl = if self.transfer_open { "Hide" } else { "Open" };
                        if Self::mini_button(ui, lbl) {
                            self.transfer_open = !self.transfer_open;
                        }
                        ui.label(RichText::new(&summary).size(11.5).color(TEXT_MUTED));
                    });
                });

                if !self.transfer_open {
                    return;
                }

                ui.add_space(6.0);
                let prev_share = c.file_share;
                Self::toggle_row(
                    ui,
                    &mut c.file_share,
                    "Built-in LAN File Share (stays active during virtual display)",
                );
                if c.file_share != prev_share {
                    self.sync_share_server(c.file_share);
                }

                ui.add_space(4.0);
                egui::Frame::new()
                    .fill(BG_INPUT)
                    .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(&share_url)
                                    .monospace()
                                    .size(12.0)
                                    .strong()
                                    .color(if c.file_share { ACCENT } else { TEXT_MUTED }),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if Self::mini_button(ui, "Open Folder") {
                                        match fileshare::open_local_folder(
                                            &fileshare::default_share_dir(),
                                        ) {
                                            Ok(m) => self.push_ui_log("[fileshare]", &m),
                                            Err(e) => self.push_ui_log("[error]", &e),
                                        }
                                    }
                                    let copy_lbl = if self.share_url_copied {
                                        "Copied"
                                    } else {
                                        "Copy URL"
                                    };
                                    if Self::mini_button(ui, copy_lbl) {
                                        self.share_url_copied =
                                            copy_to_clipboard(&mut self.clipboard, &share_url);
                                    }
                                },
                            );
                        });
                        ui.add(
                            egui::Label::new(
                                RichText::new(
                                    "Open this URL in the host PC's browser to upload files to this PC or download files from ~/Downloads/ezdisplay-share (zero setup on host).",
                                )
                                .size(11.0)
                                .color(TEXT_MUTED),
                            )
                            .wrap(),
                        );
                    });

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    Self::field_label(ui, "Host SSH user");
                    ui.add(
                        egui::TextEdit::singleline(&mut c.ssh_user)
                            .desired_width(130.0)
                            .margin(Margin::symmetric(8, 5))
                            .hint_text(RichText::new("peanut").color(TEXT_MUTED)),
                    );
                    if Self::secondary_button(ui, "Browse Host Files (SFTP)") {
                        match fileshare::open_sftp_browser(&c.host, &c.ssh_user) {
                            Ok(m) => {
                                self.push_ui_log("[fileshare]", &m);
                                let mut st = self
                                    .transfer_state
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner());
                                st.feedback = Some((true, m));
                            }
                            Err(e) => {
                                self.push_ui_log("[error]", &e);
                                let mut st = self
                                    .transfer_state
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner());
                                st.feedback = Some((false, e));
                            }
                        }
                    }
                });

                ui.add_space(6.0);
                let hovering_files = ui.ctx().input(|i| !i.raw.hovered_files.is_empty());
                egui::Frame::new()
                    .fill(if hovering_files { BG_CONTROL } else { BG_INPUT })
                    .stroke(Stroke::new(
                        1.0,
                        if hovering_files { ACCENT } else { BORDER_SUBTLE },
                    ))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::symmetric(12, 10))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.centered_and_justified(|ui| {
                            let label = if hovering_files {
                                "Drop to send to host PC's ~/Downloads/"
                            } else {
                                "Drag & drop files onto this window to send directly to host PC (80 MB/s cap)"
                            };
                            ui.label(
                                RichText::new(label)
                                    .size(11.5)
                                    .color(if hovering_files { ACCENT } else { TEXT_SECONDARY }),
                            );
                        });
                    });

                if let Some((ok, msg)) = feedback {
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(msg)
                                .size(11.5)
                                .color(if ok { ACCENT } else { DANGER }),
                        )
                        .wrap(),
                    );
                }
            });
    }

    /// Renders the Host tab UI: live status, local IPs, Wi-Fi pairing, network/stream settings.
    fn host_tab_ui(&mut self, ui: &mut egui::Ui, c: &mut Config, snap: &HostSnapshot) {
        let port_num = snap
            .listen_addr
            .map(|a| a.port())
            .or_else(|| {
                c.host_cfg
                    .listen
                    .trim()
                    .rsplit_once(':')
                    .and_then(|(_, p)| p.parse::<u16>().ok())
            })
            .unwrap_or(ezd_proto::DEFAULT_PORT);

        // ---- Card 1: Host Status & Connection Info -------------------------------------------
        let (status_badge, status_color, status_detail) = match &snap.status {
            HostStatus::Stopped => (
                "Stopped".to_string(),
                TEXT_MUTED,
                "Click Start Host below to expose this PC's virtual display.".to_string(),
            ),
            HostStatus::Waiting { devices } => {
                let extra = if devices.is_empty() {
                    String::new()
                } else {
                    format!(" · {} USB device(s)", devices.len())
                };
                (
                    "Waiting for client".to_string(),
                    ACCENT,
                    format!(
                        "Listening on TCP {}{}{extra}",
                        snap.listen_addr
                            .map(|a| a.to_string())
                            .unwrap_or_else(|| c.host_cfg.listen.clone()),
                        if snap.wifi_info.is_some() {
                            " + Wi-Fi (QUIC)"
                        } else {
                            ""
                        }
                    ),
                )
            }
            HostStatus::Streaming(live) => {
                let hz = f64::from(live.stream.refresh_mhz) / 1000.0;
                (
                    format!("Streaming to {}", live.device_name),
                    ACCENT,
                    format!(
                        "{}x{} @ {:.0} Hz · {:?} · {:.1} Mbit/s · {:?}",
                        live.stream.width,
                        live.stream.height,
                        hz,
                        live.stream.codec,
                        f64::from(live.stream.bitrate_kbps) / 1000.0,
                        live.transport,
                    ),
                )
            }
            HostStatus::Error(err) => ("Attention needed".to_string(), DANGER, err.to_string()),
        };

        Self::card(ui, "Host Status", &status_badge, |ui| {
            ui.add(
                egui::Label::new(RichText::new(&status_detail).size(12.5).color(status_color))
                    .wrap(),
            );

            if let HostStatus::Streaming(live) = &snap.status
                && let Some(stats) = &live.stats
            {
                ui.add_space(6.0);
                let secs = stats.window.as_secs_f64().max(0.001);
                let fps = stats.frames as f64 / secs;
                let mbps = (stats.bytes as f64 * 8.0) / (secs * 1_000_000.0);
                let xfer = stats
                    .transfer_us_p50
                    .map(|us| format!("{:.1} ms", f64::from(us) / 1000.0))
                    .unwrap_or_else(|| "—".into());
                let rtt = stats
                    .rtt_us
                    .map(|us| format!("{:.1} ms", us as f64 / 1000.0))
                    .unwrap_or_else(|| "—".into());
                egui::Frame::new()
                    .fill(BG_INPUT)
                    .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::symmetric(10, 7))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.label(
                            RichText::new(format!(
                                "Live: {fps:.0} fps  ·  {mbps:.1} Mbit/s  ·  Transfer p50: {xfer}  ·  RTT: {rtt}"
                            ))
                            .monospace()
                            .size(11.5)
                            .color(TEXT_PRIMARY),
                        );
                    });
            }

            if let Some(err) = &snap.last_error {
                ui.add_space(4.0);
                ui.add(egui::Label::new(RichText::new(err).size(11.5).color(DANGER)).wrap());
            }

            // Local addresses to connect from the other machine
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                Self::field_label(ui, "Connect from Client PC using:");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if Self::mini_button(ui, "Refresh IPs") {
                        self.host_ctrl.refresh_ips();
                    }
                });
            });
            egui::Frame::new()
                .fill(BG_INPUT)
                .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    if snap.local_ips.is_empty() {
                        ui.label(
                            RichText::new("No LAN IPv4 detected yet.")
                                .size(11.5)
                                .color(TEXT_MUTED),
                        );
                    } else {
                        for ip in &snap.local_ips {
                            let full = format!("{ip}:{port_num}");
                            let tag = if ip.starts_with("10.42.") {
                                "Direct Ethernet"
                            } else {
                                "LAN / Wi-Fi"
                            };
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(&full).monospace().size(12.0).strong().color(
                                        if ip.starts_with("10.42.") {
                                            ACCENT
                                        } else {
                                            TEXT_PRIMARY
                                        },
                                    ),
                                );
                                ui.label(
                                    RichText::new(format!("({tag})"))
                                        .size(11.0)
                                        .color(TEXT_MUTED),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        let copied =
                                            self.host_copied_addr.as_deref() == Some(full.as_str());
                                        if Self::mini_button(
                                            ui,
                                            if copied { "Copied" } else { "Copy" },
                                        ) && copy_to_clipboard(&mut self.clipboard, &full)
                                        {
                                            self.host_copied_addr = Some(full.clone());
                                        }
                                    },
                                );
                            });
                        }
                    }
                });

            // Wi-Fi pairing PIN/URI box when pairing window is open
            if let Some(pair) = &snap.pairing {
                ui.add_space(8.0);
                egui::Frame::new()
                    .fill(AMBER_BG)
                    .stroke(Stroke::new(1.0, AMBER.gamma_multiply(0.55)))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(12, 10))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!("Pairing PIN: {}", pair.pin))
                                    .monospace()
                                    .size(15.0)
                                    .strong()
                                    .color(AMBER),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if Self::mini_button(ui, "Close") {
                                        self.host_ctrl.close_pairing();
                                    }
                                    let lbl = if self.host_copied_uri {
                                        "URI copied"
                                    } else {
                                        "Copy URI"
                                    };
                                    if Self::mini_button(ui, lbl) {
                                        self.host_copied_uri =
                                            copy_to_clipboard(&mut self.clipboard, &pair.uri);
                                    }
                                },
                            );
                        });
                        ui.label(
                            RichText::new(format!(
                                "Fingerprint: {}  ·  Enter this PIN in Client Wi-Fi mode",
                                pair.fingerprint
                            ))
                            .size(11.0)
                            .color(TEXT_SECONDARY),
                        );
                    });
            }
        });

        // ---- Card 2: Host Network & Input ----------------------------------------------------
        Self::card(
            ui,
            "Network & Access",
            if snap.running {
                "Restart host to apply changes"
            } else {
                "TCP + Wi-Fi"
            },
            |ui| {
                egui::Grid::new("host_net_grid")
                    .num_columns(2)
                    .spacing(Vec2::new(12.0, 8.0))
                    .min_col_width(96.0)
                    .show(ui, |ui| {
                        Self::field_label(ui, "TCP listen");
                        Self::text_input(ui, &mut c.host_cfg.listen, "0.0.0.0:27183");
                        ui.end_row();
                    });
                ui.add_space(6.0);
                Self::toggle_row(
                    ui,
                    &mut c.host_cfg.wifi_enabled,
                    "Enable encrypted Wi-Fi listener (QUIC with PIN pairing)",
                );
                Self::toggle_row(
                    ui,
                    &mut c.host_cfg.usb_adb,
                    "Watch for Android tablets over USB (ADB)",
                );
                Self::toggle_row(
                    ui,
                    &mut c.host_cfg.input,
                    "Allow remote mouse & keyboard control",
                );
            },
        );

        // ---- Card 3: Stream & Performance ----------------------------------------------------
        let perf_summary = format!(
            "{} Hz · window {}",
            c.host_cfg.max_refresh_hz, c.host_cfg.video_window
        );
        Self::card(ui, "Stream & Performance", &perf_summary, |ui| {
            egui::Grid::new("host_perf_grid")
                .num_columns(4)
                .spacing(Vec2::new(10.0, 8.0))
                .show(ui, |ui| {
                    Self::field_label(ui, "Max refresh");
                    ui.add(
                        egui::DragValue::new(&mut c.host_cfg.max_refresh_hz)
                            .range(30..=240)
                            .suffix(" Hz"),
                    );
                    Self::field_label(ui, "Pipeline");
                    ui.add(
                        egui::DragValue::new(&mut c.host_cfg.video_window)
                            .range(1..=4)
                            .suffix(" frames"),
                    );
                    ui.end_row();
                });

            ui.add_space(6.0);
            Self::field_label(ui, "Host PC audio");
            Self::segmented(
                ui,
                &mut c.host_cfg.audio,
                &[
                    (HostAudioChoice::Auto, "Auto"),
                    (HostAudioChoice::Pcm, "PCM"),
                    (HostAudioChoice::Opus, "Opus"),
                    (HostAudioChoice::Off, "Off"),
                ],
            );

            ui.add_space(4.0);
            Self::field_label(ui, "Codec override");
            Self::segmented(
                ui,
                &mut c.host_cfg.codec,
                &[
                    (CodecChoice::Auto, "Auto"),
                    (CodecChoice::H264, "H.264"),
                    (CodecChoice::Hevc, "HEVC"),
                    (CodecChoice::Av1, "AV1"),
                ],
            );

            ui.add_space(4.0);
            Self::field_label(ui, "Quality override");
            Self::segmented(
                ui,
                &mut c.host_cfg.quality,
                &[
                    (Quality::Normal, "Follow Client"),
                    (Quality::High, "Force High"),
                    (Quality::Lossless, "Lossless"),
                ],
            );

            ui.add_space(6.0);
            Self::toggle_row(
                ui,
                &mut c.host_cfg.auto_start,
                "Start hosting automatically when app launches",
            );
            Self::toggle_row(
                ui,
                &mut c.host_cfg.synthetic,
                "Use synthetic test pattern (diagnostics)",
            );
        });
    }

    /// Subtle monospace log terminal showing session and connection output.
    fn log_terminal(&mut self, ui: &mut egui::Ui) {
        let mut logs = self.logs.lock().unwrap_or_else(|e| e.into_inner());
        egui::Frame::new()
            .fill(BG_CARD)
            .stroke(Stroke::new(1.0, BORDER_SUBTLE))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::symmetric(14, 10))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(">_")
                            .monospace()
                            .size(12.0)
                            .strong()
                            .color(ACCENT),
                    );
                    ui.label(
                        RichText::new("Activity log")
                            .size(13.0)
                            .strong()
                            .color(TEXT_SECONDARY),
                    );
                    egui::Frame::new()
                        .fill(BG_INPUT)
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::symmetric(6, 1))
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new(logs.len().to_string())
                                    .monospace()
                                    .size(10.5)
                                    .color(TEXT_MUTED),
                            );
                        });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let toggle_lbl = if self.log_open { "Hide" } else { "Show" };
                        if Self::mini_button(ui, toggle_lbl) {
                            self.log_open = !self.log_open;
                        }
                        if self.log_open {
                            if Self::mini_button(ui, "Clear") {
                                logs.clear();
                                self.copied = false;
                            }
                            let copy_lbl = if self.copied { "Copied" } else { "Copy" };
                            if Self::mini_button(ui, copy_lbl) {
                                let text = logs.join("\n");
                                self.copied = copy_to_clipboard(&mut self.clipboard, &text);
                            }
                        }
                    });
                });

                if self.log_open {
                    ui.add_space(6.0);
                    egui::Frame::new()
                        .fill(BG_INPUT)
                        .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            egui::ScrollArea::vertical()
                                .id_salt("activity_log_scroll")
                                .max_height(112.0)
                                .auto_shrink([false, false])
                                .stick_to_bottom(true)
                                .show(ui, |ui| {
                                    ui.spacing_mut().item_spacing.y = 3.0;
                                    if logs.is_empty() {
                                        ui.label(
                                            RichText::new("No log entries yet.")
                                                .monospace()
                                                .size(11.0)
                                                .color(TEXT_MUTED),
                                        );
                                    } else {
                                        for line in logs.iter() {
                                            let color = if line.contains("ERROR")
                                                || line.starts_with("[error]")
                                                || line.starts_with("Error:")
                                            {
                                                DANGER
                                            } else if line.contains("WARN")
                                                || line.starts_with("[warn]")
                                            {
                                                AMBER
                                            } else if line.starts_with("[session]")
                                                || line.starts_with("[client]")
                                            {
                                                ACCENT
                                            } else {
                                                TEXT_SECONDARY
                                            };
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(line)
                                                        .monospace()
                                                        .size(11.0)
                                                        .color(color),
                                                )
                                                .wrap(),
                                            );
                                        }
                                    }
                                });
                        });
                }
            });
    }
}

impl eframe::App for SettingsApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let (session_running, status_update, close_app) = {
            let mut st = self.session_state.lock().unwrap_or_else(|e| e.into_inner());
            let running = st.running;
            let status_update = st.status_update.take();
            let close = std::mem::take(&mut st.close_app);
            (running, status_update, close)
        };
        if let Some(msg) = status_update {
            self.status = msg;
        }
        if close_app {
            *self.exit_reason.lock().unwrap_or_else(|e| e.into_inner()) = SettingsExit::QuitApp;
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }

        let config_arc = self.config.clone();
        let mut c = config_arc.lock().unwrap_or_else(|e| e.into_inner());
        if self.pending_auto_connect {
            self.pending_auto_connect = false;
            if c.ready() {
                let snapshot = c.clone();
                drop(c);
                if self.start_session(ui.ctx(), &snapshot) {
                    *self.exit_reason.lock().unwrap_or_else(|e| e.into_inner()) =
                        SettingsExit::WaitForDisplay;
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                    return;
                }
                c = config_arc.lock().unwrap_or_else(|e| e.into_inner());
            }
        }

        let host_snap = self.host_ctrl.snapshot();
        let mut want_connect = false;
        let mut want_quit_session = false;
        let mut want_resume_display = false;
        let mut want_quit_app = false;
        let mut want_start_host = false;
        let mut want_stop_host = false;
        let mut want_pair_device = false;
        let mut want_disconnect_client = false;

        // ---- Sticky header -------------------------------------------------------------------
        egui::Panel::top("header")
            .resizable(false)
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(BG_BAR)
                    .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                    .inner_margin(Margin::symmetric(18, 12)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    Self::draw_logo(ui);
                    ui.add_space(4.0);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("ezdisplay")
                                    .size(18.0)
                                    .strong()
                                    .color(TEXT_PRIMARY),
                            );
                            if session_running {
                                egui::Frame::new()
                                    .fill(ACCENT.gamma_multiply(0.18))
                                    .stroke(Stroke::new(1.0, ACCENT.gamma_multiply(0.5)))
                                    .corner_radius(CornerRadius::same(6))
                                    .inner_margin(Margin::symmetric(7, 2))
                                    .show(ui, |ui| {
                                        ui.label(
                                            RichText::new("● Live Client")
                                                .size(11.0)
                                                .strong()
                                                .color(ACCENT),
                                        );
                                    });
                            }
                            if host_snap.running {
                                let host_lbl =
                                    if matches!(host_snap.status, HostStatus::Streaming(_)) {
                                        "● Streaming"
                                    } else {
                                        "● Hosting"
                                    };
                                egui::Frame::new()
                                    .fill(AMBER_BG)
                                    .stroke(Stroke::new(1.0, AMBER.gamma_multiply(0.5)))
                                    .corner_radius(CornerRadius::same(6))
                                    .inner_margin(Margin::symmetric(7, 2))
                                    .show(ui, |ui| {
                                        ui.label(
                                            RichText::new(host_lbl)
                                                .size(11.0)
                                                .strong()
                                                .color(AMBER),
                                        );
                                    });
                            }
                        });
                        let subtitle = match c.active_tab {
                            AppTab::Client => "View another PC as a low-latency virtual display",
                            AppTab::Host => {
                                "Share this PC's virtual display over Ethernet or Wi-Fi"
                            }
                        };
                        ui.label(RichText::new(subtitle).size(12.0).color(TEXT_SECONDARY));
                    });
                });
                ui.add_space(10.0);
                Self::segmented(
                    ui,
                    &mut c.active_tab,
                    &[
                        (AppTab::Client, "Client  (View Remote PC)"),
                        (AppTab::Host, "Host  (Share This PC)"),
                    ],
                );
            });

        // ---- Sticky footer with primary actions ----------------------------------------------
        egui::Panel::bottom("footer")
            .resizable(false)
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(BG_BAR)
                    .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                    .inner_margin(Margin::symmetric(18, 12)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if Self::secondary_button(ui, "Quit") {
                        want_quit_app = true;
                    }
                    ui.with_layout(
                        egui::Layout::right_to_left(egui::Align::Center),
                        |ui| match c.active_tab {
                            AppTab::Client => {
                                if session_running {
                                    if Self::primary_button(ui, "Return to Display", true) {
                                        want_resume_display = true;
                                    }
                                    if Self::danger_button(ui, "Quit Session") {
                                        want_quit_session = true;
                                    }
                                } else {
                                    if Self::primary_button(ui, "Connect", c.ready()) {
                                        want_connect = true;
                                    }
                                    if !c.ready() {
                                        ui.label(
                                            RichText::new("Enter a host address")
                                                .size(12.0)
                                                .color(AMBER),
                                        );
                                    }
                                }
                            }
                            AppTab::Host => {
                                if host_snap.running {
                                    if Self::danger_button(ui, "Stop Host") {
                                        want_stop_host = true;
                                    }
                                    if matches!(host_snap.status, HostStatus::Streaming(_))
                                        && Self::secondary_button(ui, "Disconnect Client")
                                    {
                                        want_disconnect_client = true;
                                    } else if host_snap.wifi_info.is_some()
                                        && host_snap.pairing.is_none()
                                        && Self::secondary_button(ui, "Pair Device")
                                    {
                                        want_pair_device = true;
                                    }
                                } else if Self::primary_button(
                                    ui,
                                    if host_snap.busy {
                                        "Starting..."
                                    } else {
                                        "Start Host"
                                    },
                                    !host_snap.busy,
                                ) {
                                    want_start_host = true;
                                }
                            }
                        },
                    );
                });
            });

        // ---- Scrollable body -----------------------------------------------------------------
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(BG_APP)
                    .inner_margin(Margin::symmetric(18, 14)),
            )
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 12.0;

                        if c.active_tab == AppTab::Host {
                            self.host_tab_ui(ui, &mut c, &host_snap);
                        } else {
                            // Status banner
                            if !self.status.is_empty() {
                            let is_error = self.status.to_ascii_lowercase().contains("failed")
                                || self.status.to_ascii_lowercase().contains("error");
                            let (bg, fg) = if is_error {
                                (DANGER_BG, DANGER)
                            } else {
                                (AMBER_BG, AMBER)
                            };
                            egui::Frame::new()
                                .fill(bg)
                                .stroke(Stroke::new(1.0, fg.gamma_multiply(0.45)))
                                .corner_radius(CornerRadius::same(10))
                                .inner_margin(Margin::symmetric(12, 9))
                                .show(ui, |ui| {
                                    ui.set_min_width(ui.available_width());
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&self.status).size(12.5).color(fg),
                                        )
                                        .wrap(),
                                    );
                                });
                        }

                        // ---- Card 1: Connection ----------------------------------------------
                        let mode_hint = match c.mode {
                            Mode::Tcp => "Direct LAN · High quality",
                            Mode::Wifi => "QUIC · PIN paired",
                        };
                        Self::card(ui, "Connection", mode_hint, |ui| {
                            Self::segmented(
                                ui,
                                &mut c.mode,
                                &[
                                    (Mode::Tcp, "TCP (Trusted LAN)"),
                                    (Mode::Wifi, "Wi-Fi (Encrypted)"),
                                ],
                            );
                            ui.add_space(6.0);

                            let mut submit = false;
                            egui::Grid::new("connection_grid")
                                .num_columns(2)
                                .spacing(Vec2::new(12.0, 8.0))
                                .min_col_width(88.0)
                                .show(ui, |ui| {
                                    Self::field_label(ui, "Host");
                                    let r = Self::text_input(ui, &mut c.host, "192.168.1.10:27183");
                                    if r.lost_focus()
                                        && ui.input(|i| i.key_pressed(egui::Key::Enter))
                                        && c.ready()
                                    {
                                        submit = true;
                                    }
                                    ui.end_row();

                                    if c.mode == Mode::Wifi {
                                        Self::field_label(ui, "PIN");
                                        Self::text_input(ui, &mut c.pin, "6-digit pairing PIN");
                                        ui.end_row();

                                        Self::field_label(ui, "Pairing URI");
                                        Self::text_input(
                                            ui,
                                            &mut c.uri,
                                            "ezd://pair?... (optional)",
                                        );
                                        ui.end_row();
                                    }

                                    Self::field_label(ui, "Client name");
                                    Self::text_input(ui, &mut c.name, "ezdisplay-desktop");
                                    ui.end_row();

                                    Self::field_label(ui, "Retry timeout");
                                    ui.horizontal(|ui| {
                                        ui.add(
                                            egui::DragValue::new(&mut c.connect_timeout)
                                                .range(1..=120)
                                                .suffix(" s"),
                                        );
                                        ui.label(
                                            RichText::new("before giving up")
                                                .size(12.0)
                                                .color(TEXT_MUTED),
                                        );
                                    });
                                    ui.end_row();
                                });

                            if submit && !session_running {
                                want_connect = true;
                            }

                            if c.mode == Mode::Wifi {
                                ui.add_space(4.0);
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(
                                            "Enter the host PIN on first pairing. The QR pairing URI is optional and pins the host certificate.",
                                        )
                                        .size(11.5)
                                        .color(TEXT_MUTED),
                                    )
                                    .wrap(),
                                );
                            }
                        });

                        // ---- Card 1b: Direct Ethernet Link -----------------------------------
                        self.ethernet_card(ui, &mut c);

                        // ---- Card 1c: File Transfer ------------------------------------------
                        self.file_transfer_card(ui, &mut c);

                        // ---- Card 2: Display & Quality ---------------------------------------
                        let display_summary = if c.match_monitor && c.fullscreen {
                            "Auto-match native monitor".to_string()
                        } else {
                            format!("{}x{} · {:.0} Hz", c.width, c.height, c.refresh_hz)
                        };
                        Self::card(ui, "Display & Quality", &display_summary, |ui| {
                            Self::toggle_row(
                                ui,
                                &mut c.match_monitor,
                                "Match this monitor's native resolution and refresh rate",
                            );

                            ui.add_space(2.0);
                            ui.add_enabled_ui(!c.match_monitor || !c.fullscreen, |ui| {
                                egui::Grid::new("geometry_grid")
                                    .num_columns(4)
                                    .spacing(Vec2::new(10.0, 8.0))
                                    .show(ui, |ui| {
                                        Self::field_label(ui, "Width");
                                        ui.add(
                                            egui::DragValue::new(&mut c.width)
                                                .range(320..=7680)
                                                .suffix(" px"),
                                        );
                                        Self::field_label(ui, "Height");
                                        ui.add(
                                            egui::DragValue::new(&mut c.height)
                                                .range(240..=4320)
                                                .suffix(" px"),
                                        );
                                        ui.end_row();

                                        Self::field_label(ui, "Refresh");
                                        ui.add(
                                            egui::DragValue::new(&mut c.refresh_hz)
                                                .range(30.0..=240.0)
                                                .suffix(" Hz"),
                                        );
                                        Self::field_label(ui, "Density");
                                        ui.add(
                                            egui::DragValue::new(&mut c.dpi)
                                                .range(72..=480)
                                                .suffix(" DPI"),
                                        );
                                        ui.end_row();
                                    });
                            });

                            ui.add_space(6.0);
                            Self::field_label(ui, "Stream quality");
                            Self::segmented(
                                ui,
                                &mut c.quality,
                                &[
                                    (Quality::High, "High (Sharp)"),
                                    (Quality::Normal, "Normal"),
                                    (Quality::Lossless, "Lossless"),
                                ],
                            );

                            ui.add_space(4.0);
                            Self::field_label(ui, "Preferred codec");
                            Self::segmented(
                                ui,
                                &mut c.codec,
                                &[
                                    (CodecChoice::Auto, "Auto"),
                                    (CodecChoice::H264, "H.264"),
                                    (CodecChoice::Hevc, "HEVC"),
                                    (CodecChoice::Av1, "AV1"),
                                ],
                            );

                            ui.add_space(8.0);
                            egui::Grid::new("options_grid")
                                .num_columns(2)
                                .spacing(Vec2::new(20.0, 8.0))
                                .min_col_width(210.0)
                                .show(ui, |ui| {
                                    Self::toggle_row(ui, &mut c.fullscreen, "Fullscreen");
                                    Self::toggle_row(ui, &mut c.sharpen, "Crisp text sharpening");
                                    ui.end_row();

                                    Self::toggle_row(ui, &mut c.audio, "Play host audio");
                                    Self::toggle_row(ui, &mut c.show_cursor, "Draw local cursor");
                                    ui.end_row();

                                    Self::toggle_row(ui, &mut c.always_on_top, "Always on top");
                                    ui.label("");
                                    ui.end_row();
                                });
                        });

                        // ---- Card 3: Startup -------------------------------------------------
                        Self::card(ui, "Startup & Controls", "", |ui| {
                            Self::toggle_row(
                                ui,
                                &mut c.auto_connect,
                                "Connect automatically when the app starts",
                            );
                            Self::toggle_row(
                                ui,
                                &mut c.reconnect,
                                "Auto-reconnect across login / session restarts",
                            );
                            ui.add_space(2.0);
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(
                                            "In the display window, hover the top-center island to toggle Focus Lock, reopen Settings, or Quit.",
                                        )
                                        .size(11.5)
                                        .color(TEXT_MUTED),
                                    )
                                    .wrap(),
                                );
                            });
                        }

                        // ---- Subtle Activity Log Terminal ------------------------------------
                        drop(c);
                        self.log_terminal(ui);
                    });
            });

        if want_connect {
            let snapshot = self
                .config
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if self.start_session(ui.ctx(), &snapshot) {
                *self.exit_reason.lock().unwrap_or_else(|e| e.into_inner()) =
                    SettingsExit::WaitForDisplay;
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
            }
        } else if want_quit_session {
            self.send_session_cmd(CMD_QUIT_SESSION);
        } else if want_resume_display {
            self.send_session_cmd(CMD_RESUME_DISPLAY);
            *self.exit_reason.lock().unwrap_or_else(|e| e.into_inner()) =
                SettingsExit::WaitForDisplay;
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
        } else if want_start_host {
            let cfg_snap = self
                .config
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let _ = cfg_snap.save();
            self.host_ctrl
                .start(&cfg_snap.host_cfg, Some(ui.ctx().clone()));
        } else if want_stop_host {
            self.host_ctrl.stop();
        } else if want_pair_device {
            self.host_ctrl.open_pairing();
        } else if want_disconnect_client {
            self.host_ctrl.disconnect_client();
        } else if want_quit_app {
            *self.exit_reason.lock().unwrap_or_else(|e| e.into_inner()) = SettingsExit::QuitApp;
            self.send_session_cmd(CMD_QUIT_SESSION);
            self.host_ctrl.stop();
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}
