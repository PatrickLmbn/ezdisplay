//! Upper-middle pop-up island for the display window.
//!
//! Hovering the upper-middle edge pops open a floating pill with three controls:
//! - Keyboard & mouse focus-lock toggle (captures pointer & OS shortcuts inside the app)
//! - Settings (returns to or opens the settings window)
//! - Quit (exits the app)
//!
//! The island is rasterized to an RGBA8 buffer only when its layout or hover/lock state changes,
//! so normal video frames pay zero UI layout/text cost.

use crate::render::Overlay;
use ab_glyph::{Font, FontRef, ScaleFont, point};

/// Colour palette shared with `ui.rs`.
const NAVY: [u8; 4] = [19, 29, 50, 244];
const NAVY_SOFT: [u8; 4] = [33, 47, 74, 255];
const NAVY_HOVER: [u8; 4] = [44, 62, 96, 255];
const AMBER: [u8; 4] = [245, 166, 35, 255];
const GREEN: [u8; 4] = [34, 197, 139, 255];
const GREEN_HOVER: [u8; 4] = [52, 216, 158, 255];
const ON_GREEN: [u8; 4] = [6, 35, 26, 255];
const TEXT_LIGHT: [u8; 4] = [241, 245, 249, 255];
const QUIT_HOVER: [u8; 4] = [220, 72, 82, 255];
const NOTCH_BG: [u8; 4] = [19, 29, 50, 185];
const NOTCH_ACCENT: [u8; 4] = [34, 197, 139, 220];

/// Buttons inside the pop-up island.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IslandButton {
    Focus,
    Settings,
    Quit,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Rect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl Rect {
    fn contains(self, px: f32, py: f32) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RenderKey {
    window_w: u32,
    window_h: u32,
    scale_milli: u32,
    open: bool,
    locked: bool,
    hovered: Option<IslandButton>,
}

/// State and cached RGBA bitmap of the upper-middle pop-up island.
pub struct Island {
    window_w: u32,
    window_h: u32,
    scale: f32,
    open: bool,
    locked: bool,
    hovered: Option<IslandButton>,
    focus_rect: Rect,
    settings_rect: Rect,
    quit_rect: Rect,
    pill_rect: Rect,
    rendered_key: Option<RenderKey>,
    version: u64,
    rgba: Vec<u8>,
    tex_x: i32,
    tex_y: i32,
    tex_w: u32,
    tex_h: u32,
}

impl Island {
    pub fn new(locked: bool) -> Self {
        let mut s = Self {
            window_w: 0,
            window_h: 0,
            scale: 1.0,
            open: !locked,
            locked,
            hovered: None,
            focus_rect: Rect {
                x: 0.0,
                y: 0.0,
                w: 0.0,
                h: 0.0,
            },
            settings_rect: Rect {
                x: 0.0,
                y: 0.0,
                w: 0.0,
                h: 0.0,
            },
            quit_rect: Rect {
                x: 0.0,
                y: 0.0,
                w: 0.0,
                h: 0.0,
            },
            pill_rect: Rect {
                x: 0.0,
                y: 0.0,
                w: 0.0,
                h: 0.0,
            },
            rendered_key: None,
            version: 0,
            rgba: Vec::new(),
            tex_x: 0,
            tex_y: 0,
            tex_w: 0,
            tex_h: 0,
        };
        s.recompute_layout();
        s
    }

    pub fn set_window_size(&mut self, width: u32, height: u32, scale_factor: f64) {
        self.window_w = width;
        self.window_h = height;
        self.scale = (scale_factor as f32).clamp(1.0, 4.0);
        self.recompute_layout();
    }

    pub fn set_locked(&mut self, locked: bool, open: bool) {
        self.locked = locked;
        self.open = open;
        self.recompute_layout();
    }

    /// Updates open/hover state from a pointer position in physical pixels.
    /// Returns true if the visual state changed and a redraw should be requested.
    pub fn on_cursor_moved(&mut self, px: f64, py: f64) -> bool {
        let (x, y) = (px as f32, py as f32);
        let prev_open = self.open;
        let prev_hover = self.hovered;

        let trigger_pad_x = 24.0 * self.scale;
        let trigger_h = 20.0 * self.scale;
        let in_trigger = y <= trigger_h
            && x >= self.pill_rect.x - trigger_pad_x
            && x <= self.pill_rect.x + self.pill_rect.w + trigger_pad_x;

        let keep_pad = 14.0 * self.scale;
        let in_keep_zone = x >= self.pill_rect.x - keep_pad
            && x <= self.pill_rect.x + self.pill_rect.w + keep_pad
            && y <= self.pill_rect.y + self.pill_rect.h + keep_pad;

        if in_trigger {
            self.open = true;
        } else if self.open && !in_keep_zone && self.locked {
            self.open = false;
        }

        self.hovered = if self.open {
            self.button_at(x, y)
        } else {
            None
        };

        self.open != prev_open || self.hovered != prev_hover
    }

    pub fn on_cursor_left(&mut self) -> bool {
        let prev_open = self.open;
        let prev_hover = self.hovered;
        self.hovered = None;
        if self.locked {
            self.open = false;
        }
        self.open != prev_open || self.hovered != prev_hover
    }

    /// True when the pointer is over the expanded island so clicks/moves stay local to the UI.
    pub fn contains_pointer(&self, px: f64, py: f64) -> bool {
        self.open && self.pill_rect.contains(px as f32, py as f32)
    }

    /// Returns the button under `(px, py)` when the island is open.
    pub fn hit_test(&self, px: f64, py: f64) -> Option<IslandButton> {
        if !self.open {
            return None;
        }
        self.button_at(px as f32, py as f32)
    }

    fn button_at(&self, x: f32, y: f32) -> Option<IslandButton> {
        if self.focus_rect.contains(x, y) {
            Some(IslandButton::Focus)
        } else if self.settings_rect.contains(x, y) {
            Some(IslandButton::Settings)
        } else if self.quit_rect.contains(x, y) {
            Some(IslandButton::Quit)
        } else {
            None
        }
    }

    fn recompute_layout(&mut self) {
        let s = self.scale;
        let pad_x = 8.0 * s;
        let pad_y = 6.0 * s;
        let gap = 8.0 * s;
        let btn_h = 30.0 * s;

        let focus_w = 132.0 * s;
        let settings_w = 104.0 * s;
        let quit_w = 78.0 * s;

        let pill_w = pad_x * 2.0 + focus_w + settings_w + quit_w + gap * 2.0;
        let pill_h = pad_y * 2.0 + btn_h;
        let pill_x = ((self.window_w as f32 - pill_w) * 0.5).max(0.0);
        let pill_y = 10.0 * s;

        self.pill_rect = Rect {
            x: pill_x,
            y: pill_y,
            w: pill_w,
            h: pill_h,
        };
        self.focus_rect = Rect {
            x: pill_x + pad_x,
            y: pill_y + pad_y,
            w: focus_w,
            h: btn_h,
        };
        self.settings_rect = Rect {
            x: self.focus_rect.x + focus_w + gap,
            y: pill_y + pad_y,
            w: settings_w,
            h: btn_h,
        };
        self.quit_rect = Rect {
            x: self.settings_rect.x + settings_w + gap,
            y: pill_y + pad_y,
            w: quit_w,
            h: btn_h,
        };
    }

    /// Returns the up-to-date RGBA overlay for rendering (re-rasterizing only on state change).
    pub fn overlay(&mut self) -> Option<Overlay<'_>> {
        if self.window_w == 0 || self.window_h == 0 {
            return None;
        }
        let key = RenderKey {
            window_w: self.window_w,
            window_h: self.window_h,
            scale_milli: (self.scale * 1000.0).round() as u32,
            open: self.open,
            locked: self.locked,
            hovered: self.hovered,
        };
        if self.rendered_key != Some(key) {
            self.rasterize();
            self.rendered_key = Some(key);
            self.version = self.version.wrapping_add(1);
        }
        if self.tex_w == 0 || self.tex_h == 0 {
            return None;
        }
        Some(Overlay {
            x: self.tex_x,
            y: self.tex_y,
            width: self.tex_w,
            height: self.tex_h,
            rgba: &self.rgba,
            version: self.version,
        })
    }

    fn rasterize(&mut self) {
        let s = self.scale;
        if !self.open {
            // Subtle centered pull-tab at the top edge so the user knows where to hover.
            let w = (88.0 * s).round().max(1.0) as u32;
            let h = (8.0 * s).round().max(1.0) as u32;
            let x = ((self.window_w as i32 - w as i32) / 2).max(0);
            let y = (2.0 * s).round() as i32;
            self.tex_x = x;
            self.tex_y = y;
            self.tex_w = w;
            self.tex_h = h;
            let mut canvas = Canvas::new(w, h);
            canvas.rounded_rect(0.0, 0.0, w as f32, h as f32, h as f32 * 0.5, NOTCH_BG);
            let bar_w = w as f32 * 0.45;
            let bar_h = (2.0 * s).max(1.5);
            canvas.rounded_rect(
                (w as f32 - bar_w) * 0.5,
                (h as f32 - bar_h) * 0.5,
                bar_w,
                bar_h,
                bar_h * 0.5,
                NOTCH_ACCENT,
            );
            self.rgba = canvas.rgba;
            return;
        }

        let w = self.pill_rect.w.ceil().max(1.0) as u32;
        let h = self.pill_rect.h.ceil().max(1.0) as u32;
        let ox = self.pill_rect.x;
        let oy = self.pill_rect.y;
        self.tex_x = ox.round() as i32;
        self.tex_y = oy.round() as i32;
        self.tex_w = w;
        self.tex_h = h;

        let mut canvas = Canvas::new(w, h);
        let radius = 12.0 * s;
        canvas.rounded_rect(0.0, 0.0, w as f32, h as f32, radius, AMBER);
        let border = (1.25 * s).max(1.0);
        canvas.rounded_rect(
            border,
            border,
            w as f32 - border * 2.0,
            h as f32 - border * 2.0,
            (radius - border).max(2.0),
            NAVY,
        );

        let font = FontRef::try_from_slice(epaint_default_fonts::UBUNTU_LIGHT).ok();
        let btn_radius = 8.0 * s;

        // 1. Focus / Keyboard + Mouse button
        let fr = Rect {
            x: self.focus_rect.x - ox,
            y: self.focus_rect.y - oy,
            w: self.focus_rect.w,
            h: self.focus_rect.h,
        };
        let (focus_bg, focus_fg) = if self.locked {
            let bg = if self.hovered == Some(IslandButton::Focus) {
                GREEN_HOVER
            } else {
                GREEN
            };
            (bg, ON_GREEN)
        } else {
            let bg = if self.hovered == Some(IslandButton::Focus) {
                NAVY_HOVER
            } else {
                NAVY_SOFT
            };
            (bg, TEXT_LIGHT)
        };
        canvas.rounded_rect(fr.x, fr.y, fr.w, fr.h, btn_radius, focus_bg);
        draw_keyboard_icon(
            &mut canvas,
            fr.x + 9.0 * s,
            fr.y + 8.0 * s,
            s,
            focus_fg,
            focus_bg,
        );
        draw_mouse_icon(
            &mut canvas,
            fr.x + 30.0 * s,
            fr.y + 7.5 * s,
            s,
            focus_fg,
            focus_bg,
        );
        let focus_label = if self.locked { "Focused" } else { "Focus" };
        if let Some(f) = &font {
            canvas.text(
                f,
                focus_label,
                fr.x + 48.0 * s,
                fr.y + fr.h * 0.5,
                14.5 * s,
                focus_fg,
            );
        }

        // 2. Settings button
        let sr = Rect {
            x: self.settings_rect.x - ox,
            y: self.settings_rect.y - oy,
            w: self.settings_rect.w,
            h: self.settings_rect.h,
        };
        let settings_bg = if self.hovered == Some(IslandButton::Settings) {
            NAVY_HOVER
        } else {
            NAVY_SOFT
        };
        canvas.rounded_rect(sr.x, sr.y, sr.w, sr.h, btn_radius, settings_bg);
        draw_gear_icon(&mut canvas, sr.x + 17.0 * s, sr.y + sr.h * 0.5, s, AMBER);
        if let Some(f) = &font {
            canvas.text(
                f,
                "Settings",
                sr.x + 31.0 * s,
                sr.y + sr.h * 0.5,
                14.5 * s,
                TEXT_LIGHT,
            );
        }

        // 3. Quit button
        let qr = Rect {
            x: self.quit_rect.x - ox,
            y: self.quit_rect.y - oy,
            w: self.quit_rect.w,
            h: self.quit_rect.h,
        };
        let quit_bg = if self.hovered == Some(IslandButton::Quit) {
            QUIT_HOVER
        } else {
            NAVY_SOFT
        };
        let quit_fg = if self.hovered == Some(IslandButton::Quit) {
            TEXT_LIGHT
        } else {
            AMBER
        };
        canvas.rounded_rect(qr.x, qr.y, qr.w, qr.h, btn_radius, quit_bg);
        draw_close_icon(&mut canvas, qr.x + 16.0 * s, qr.y + qr.h * 0.5, s, quit_fg);
        if let Some(f) = &font {
            canvas.text(
                f,
                "Quit",
                qr.x + 29.0 * s,
                qr.y + qr.h * 0.5,
                14.5 * s,
                TEXT_LIGHT,
            );
        }

        self.rgba = canvas.rgba;
    }
}

struct Canvas {
    w: u32,
    h: u32,
    rgba: Vec<u8>,
}

impl Canvas {
    fn new(w: u32, h: u32) -> Self {
        Self {
            w,
            h,
            rgba: vec![0; w as usize * h as usize * 4],
        }
    }

    fn blend_px(&mut self, x: i32, y: i32, color: [u8; 4], cov: f32) {
        if x < 0 || y < 0 || x as u32 >= self.w || y as u32 >= self.h {
            return;
        }
        let a = (f32::from(color[3]) / 255.0) * cov.clamp(0.0, 1.0);
        if a <= 0.001 {
            return;
        }
        let idx = (y as usize * self.w as usize + x as usize) * 4;
        let dst_a = f32::from(self.rgba[idx + 3]) / 255.0;
        let out_a = a + dst_a * (1.0 - a);
        if out_a <= 0.001 {
            return;
        }
        for c in 0..3 {
            let src = f32::from(color[c]);
            let dst = f32::from(self.rgba[idx + c]);
            let val = (src * a + dst * dst_a * (1.0 - a)) / out_a;
            self.rgba[idx + c] = val.round().clamp(0.0, 255.0) as u8;
        }
        self.rgba[idx + 3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
    }

    fn rounded_rect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, color: [u8; 4]) {
        let r = r.min(w * 0.5).min(h * 0.5).max(0.0);
        let x0 = (x.floor() as i32 - 1).max(0);
        let y0 = (y.floor() as i32 - 1).max(0);
        let x1 = (x + w).ceil() as i32 + 1;
        let y1 = (y + h).ceil() as i32 + 1;
        let cx = x + w * 0.5;
        let cy = y + h * 0.5;
        let hw = w * 0.5 - r;
        let hh = h * 0.5 - r;
        for py in y0..=y1 {
            for px in x0..=x1 {
                let dx = ((px as f32 + 0.5) - cx).abs() - hw;
                let dy = ((py as f32 + 0.5) - cy).abs() - hh;
                let dist = dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - r;
                let cov = (0.5 - dist).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_px(px, py, color, cov);
                }
            }
        }
    }

    fn circle_ring(&mut self, cx: f32, cy: f32, r_outer: f32, r_inner: f32, color: [u8; 4]) {
        let x0 = (cx - r_outer - 1.0).floor() as i32;
        let y0 = (cy - r_outer - 1.0).floor() as i32;
        let x1 = (cx + r_outer + 1.0).ceil() as i32;
        let y1 = (cy + r_outer + 1.0).ceil() as i32;
        for py in y0..=y1 {
            for px in x0..=x1 {
                let d = (px as f32 + 0.5 - cx).hypot(py as f32 + 0.5 - cy);
                let cov_out = (r_outer + 0.5 - d).clamp(0.0, 1.0);
                let cov_in = (d - (r_inner - 0.5)).clamp(0.0, 1.0);
                let cov = cov_out.min(cov_in);
                if cov > 0.0 {
                    self.blend_px(px, py, color, cov);
                }
            }
        }
    }

    fn line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, thickness: f32, color: [u8; 4]) {
        let half = thickness * 0.5;
        let min_x = x0.min(x1).floor() as i32 - half.ceil() as i32 - 1;
        let max_x = x0.max(x1).ceil() as i32 + half.ceil() as i32 + 1;
        let min_y = y0.min(y1).floor() as i32 - half.ceil() as i32 - 1;
        let max_y = y0.max(y1).ceil() as i32 + half.ceil() as i32 + 1;
        let vx = x1 - x0;
        let vy = y1 - y0;
        let len_sq = vx * vx + vy * vy;
        for py in min_y..=max_y {
            for px in min_x..=max_x {
                let cx = px as f32 + 0.5 - x0;
                let cy = py as f32 + 0.5 - y0;
                let t = if len_sq > 0.0001 {
                    ((cx * vx + cy * vy) / len_sq).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let d = (cx - vx * t).hypot(cy - vy * t) - half;
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_px(px, py, color, cov);
                }
            }
        }
    }

    fn text(
        &mut self,
        font: &FontRef<'_>,
        text: &str,
        x: f32,
        center_y: f32,
        px: f32,
        color: [u8; 4],
    ) {
        let scaled = font.as_scaled(px);
        let baseline = center_y + (scaled.ascent() + scaled.descent()) * 0.5;
        let mut cursor_x = x;
        let mut prev: Option<ab_glyph::GlyphId> = None;
        for ch in text.chars() {
            let gid = scaled.glyph_id(ch);
            if let Some(p) = prev {
                cursor_x += scaled.kern(p, gid);
            }
            let glyph = gid.with_scale_and_position(px, point(cursor_x, baseline));
            if let Some(outlined) = font.outline_glyph(glyph) {
                let bounds = outlined.px_bounds();
                let bx = bounds.min.x.floor() as i32;
                let by = bounds.min.y.floor() as i32;
                outlined.draw(|gx, gy, cov| {
                    self.blend_px(bx + gx as i32, by + gy as i32, color, cov);
                });
            }
            cursor_x += scaled.h_advance(gid);
            prev = Some(gid);
        }
    }
}

/// Crisp keyboard silhouette (body + two rows of keycaps + spacebar).
fn draw_keyboard_icon(c: &mut Canvas, x: f32, y: f32, s: f32, color: [u8; 4], bg: [u8; 4]) {
    let w = 18.0 * s;
    let h = 13.0 * s;
    c.rounded_rect(x, y, w, h, 2.5 * s, color);
    let pad = (1.5 * s).max(1.0);
    c.rounded_rect(
        x + pad,
        y + pad,
        w - pad * 2.0,
        h - pad * 2.0,
        (1.5 * s).max(0.5),
        bg,
    );
    let kw = 2.0 * s;
    let kh = 1.8 * s;
    for row in 0..2 {
        let ky = y + (3.2 + row as f32 * 3.0) * s;
        for col in 0..4 {
            let kx = x + (3.0 + col as f32 * 3.2) * s;
            c.rounded_rect(kx, ky, kw, kh, 0.4 * s, color);
        }
    }
    c.rounded_rect(x + 4.5 * s, y + 9.2 * s, 9.0 * s, 1.8 * s, 0.5 * s, color);
}

/// Crisp mouse silhouette (oval body + center wheel notch).
fn draw_mouse_icon(c: &mut Canvas, x: f32, y: f32, s: f32, color: [u8; 4], bg: [u8; 4]) {
    let w = 10.5 * s;
    let h = 14.5 * s;
    c.rounded_rect(x, y, w, h, w * 0.5, color);
    let pad = (1.6 * s).max(1.0);
    let inner_w = w - pad * 2.0;
    let inner_h = h - pad * 2.0;
    c.rounded_rect(x + pad, y + pad, inner_w, inner_h, inner_w * 0.5, bg);
    // Scroll wheel tick
    c.line(
        x + w * 0.5,
        y + 3.2 * s,
        x + w * 0.5,
        y + 6.4 * s,
        (1.6 * s).max(1.0),
        color,
    );
}

/// Crisp settings gear icon centered at `(cx, cy)`.
fn draw_gear_icon(c: &mut Canvas, cx: f32, cy: f32, s: f32, color: [u8; 4]) {
    c.circle_ring(cx, cy, 5.2 * s, 2.5 * s, color);
    for i in 0..8 {
        let ang = (i as f32) * std::f32::consts::FRAC_PI_4;
        let (sin, cos) = ang.sin_cos();
        c.line(
            cx + cos * 4.5 * s,
            cy + sin * 4.5 * s,
            cx + cos * 6.8 * s,
            cy + sin * 6.8 * s,
            (2.0 * s).max(1.2),
            color,
        );
    }
}

/// Crisp close / quit X icon centered at `(cx, cy)`.
fn draw_close_icon(c: &mut Canvas, cx: f32, cy: f32, s: f32, color: [u8; 4]) {
    let r = 4.5 * s;
    let t = (1.8 * s).max(1.2);
    c.line(cx - r, cy - r, cx + r, cy + r, t, color);
    c.line(cx - r, cy + r, cx + r, cy - r, t, color);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn island_opens_on_top_middle_hover_and_closes_when_leaving() {
        let mut island = Island::new(true);
        island.set_window_size(1920, 1080, 1.0);
        assert!(!island.open);
        // Hovering near top-middle pops open the island.
        assert!(island.on_cursor_moved(960.0, 6.0));
        assert!(island.open);
        // Hovering over the island itself keeps it open and suppresses host input.
        assert!(island.contains_pointer(960.0, 22.0));
        assert!(island.hit_test(960.0, 22.0).is_some());
        // Moving down into the virtual screen hides the island again.
        assert!(island.on_cursor_moved(960.0, 200.0));
        assert!(!island.open);
        assert!(!island.contains_pointer(960.0, 200.0));
    }

    #[test]
    fn unlocked_island_stays_visible_and_renders_bitmap() {
        let mut island = Island::new(false);
        island.set_window_size(1280, 720, 1.0);
        assert!(island.open);
        let ov = island.overlay().expect("overlay bitmap");
        assert!(ov.width > 200 && ov.height > 20);
        assert_eq!(ov.rgba.len(), ov.width as usize * ov.height as usize * 4);
    }
}
