//! Settings window shown when the app is started without command-line arguments.
//!
//! Uses a layered dark slate palette with elevated cards, custom toggle switches, segmented
//! controls, and sticky header/footer bars so all connection, display, quality, and audio
//! options stay clean and reachable at any window size.

use crate::config::{CodecChoice, Config, Mode, Quality};
use eframe::egui::{
    self, Color32, CornerRadius, Margin, RichText, Sense, Stroke, StrokeKind, Vec2,
};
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

/// What the user chose in the settings window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsAction {
    /// Save the settings and start the display session.
    Connect,
    /// Close the app.
    Quit,
}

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

/// Shows the settings window and returns when it closes. The edited config is written back to
/// `config` even if the user quits, so changes are never lost.
pub fn run_settings(config: &mut Config, status: &str, logs: &mut Vec<String>) -> SettingsAction {
    let shared = Arc::new(Mutex::new(config.clone()));
    let shared_logs = Arc::new(Mutex::new(logs.clone()));
    let action = Arc::new(Mutex::new(None));
    let app_config = shared.clone();
    let app_logs = shared_logs.clone();
    let app_action = action.clone();
    let status = status.to_string();

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("ezdisplay client")
            .with_inner_size([560.0, 740.0])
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
                action: app_action,
                status,
                log_open: true,
                copied: false,
                clipboard: arboard::Clipboard::new().ok(),
            }))
        }),
    ) {
        tracing::error!(%e, "settings window failed");
    }

    *config = shared
        .lock()
        .map(|c| c.clone())
        .unwrap_or_else(|e| e.into_inner().clone());
    *logs = shared_logs
        .lock()
        .map(|l| l.clone())
        .unwrap_or_else(|e| e.into_inner().clone());
    action
        .lock()
        .map(|a| a.unwrap_or(SettingsAction::Quit))
        .unwrap_or_else(|e| e.into_inner().unwrap_or(SettingsAction::Quit))
}

struct SettingsApp {
    config: Arc<Mutex<Config>>,
    logs: Arc<Mutex<Vec<String>>>,
    action: Arc<Mutex<Option<SettingsAction>>>,
    status: String,
    log_open: bool,
    copied: bool,
    clipboard: Option<arboard::Clipboard>,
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
        let config_arc = self.config.clone();
        let mut c = config_arc.lock().unwrap_or_else(|e| e.into_inner());
        let mut clicked = None;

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
                            egui::Frame::new()
                                .fill(BG_CONTROL)
                                .corner_radius(CornerRadius::same(6))
                                .inner_margin(Margin::symmetric(7, 2))
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new("Desktop Client")
                                            .size(11.0)
                                            .color(TEXT_SECONDARY),
                                    );
                                });
                        });
                        ui.label(
                            RichText::new("Use this computer as a low-latency virtual display")
                                .size(12.0)
                                .color(TEXT_SECONDARY),
                        );
                    });
                });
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
                        clicked = Some(SettingsAction::Quit);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if Self::primary_button(ui, "Connect", c.ready()) {
                            clicked = Some(SettingsAction::Connect);
                        }
                        if !c.ready() {
                            ui.label(
                                RichText::new("Enter a host address")
                                    .size(12.0)
                                    .color(AMBER),
                            );
                        }
                    });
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

                            if submit {
                                clicked = Some(SettingsAction::Connect);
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

                        // ---- Subtle Activity Log Terminal ------------------------------------
                        drop(c);
                        self.log_terminal(ui);
                    });
            });

        if let Some(action) = clicked {
            *self.action.lock().unwrap_or_else(|e| e.into_inner()) = Some(action);
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}
