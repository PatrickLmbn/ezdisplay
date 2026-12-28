//! Application icon and Linux desktop-entry registration so KDE Plasma / GNOME / X11 / Windows
//! taskbars display the ezdisplay icon for both the Settings and Virtual Display windows.

use eframe::egui::IconData;
use winit::window::Icon;

/// Freedesktop reverse-DNS application ID (matched by Wayland `app_id` and X11 `WM_CLASS`).
pub const APP_ID: &str = "com.librestatic.ezdisplay.client";

#[cfg(target_os = "linux")]
const ICON_SVG: &str = include_str!("../../../packaging/linux/com.librestatic.ezdisplay.svg");

/// Ensures the SVG icon and `.desktop` file exist in `~/.local/share/` on Linux so Wayland
/// compositors (which resolve taskbar icons via `app_id` -> `<app_id>.desktop`) show the app icon.
#[cfg(target_os = "linux")]
pub fn ensure_linux_desktop_entry() {
    let Some(data_dir) = dirs::data_local_dir() else {
        return;
    };
    let icon_dir = data_dir.join("icons/hicolor/scalable/apps");
    let icon_path = icon_dir.join(format!("{APP_ID}.svg"));
    if !icon_path.exists() && std::fs::create_dir_all(&icon_dir).is_ok() {
        let _ = std::fs::write(&icon_path, ICON_SVG);
    }

    let apps_dir = data_dir.join("applications");
    let desktop_path = apps_dir.join(format!("{APP_ID}.desktop"));
    let exe = std::env::current_exe()
        .ok()
        .and_then(|p| p.into_os_string().into_string().ok())
        .unwrap_or_else(|| "ezd-desktop-client".to_string());
    let desktop = format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=ezdisplay Client\n\
         Comment=Use this computer as a low-latency virtual display\n\
         Exec=\"{exe}\"\n\
         Icon={APP_ID}\n\
         Terminal=false\n\
         Categories=Utility;Network;RemoteAccess;\n\
         StartupWMClass={APP_ID}\n"
    );
    let needs_write = std::fs::read_to_string(&desktop_path)
        .map(|existing| existing != desktop)
        .unwrap_or(true);
    if needs_write && std::fs::create_dir_all(&apps_dir).is_ok() {
        let _ = std::fs::write(&desktop_path, desktop);
    }
}

#[cfg(not(target_os = "linux"))]
pub fn ensure_linux_desktop_entry() {}

/// Generates a crisp 64×64 RGBA8 app icon matching the dark-slate & emerald monitor emblem.
fn render_rgba_icon() -> (Vec<u8>, u32, u32) {
    const SIZE: u32 = 64;
    let mut rgba = vec![0u8; (SIZE * SIZE * 4) as usize];

    let mut set_px = |x: i32, y: i32, col: [u8; 4]| {
        if (0..SIZE as i32).contains(&x) && (0..SIZE as i32).contains(&y) {
            let idx = ((y as u32 * SIZE + x as u32) * 4) as usize;
            rgba[idx..idx + 4].copy_from_slice(&col);
        }
    };

    // Rounded dark-slate badge background (#0F172A) with subtle border (#293854).
    let r = 13.0_f32;
    for y in 0..SIZE as i32 {
        for x in 0..SIZE as i32 {
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;
            let dx = (fx - 32.0).abs() - (30.0 - r);
            let dy = (fy - 32.0).abs() - (30.0 - r);
            let dist = dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - r;
            if dist <= 0.0 {
                let col = if dist >= -1.8 {
                    [41, 56, 84, 255]
                } else {
                    [15, 23, 42, 255]
                };
                set_px(x, y, col);
            }
        }
    }

    // Monitor outer frame (#22C58B) and inner dark screen (#0B1220).
    for y in 14..42 {
        for x in 10..54 {
            let border = !(14..50).contains(&x) || !(18..38).contains(&y);
            let col = if border {
                [34, 197, 139, 255]
            } else {
                [11, 18, 32, 255]
            };
            set_px(x, y, col);
        }
    }

    // Subtle accent live dot inside the top-right of the screen (#F5A623).
    for y in 21..27 {
        for x in 41..47 {
            let dx = (x as f32 - 43.5).abs();
            let dy = (y as f32 - 23.5).abs();
            if dx.hypot(dy) <= 2.6 {
                set_px(x, y, [245, 166, 35, 255]);
            }
        }
    }

    // Monitor neck and base (#94A3B8).
    for y in 42..47 {
        for x in 29..35 {
            set_px(x, y, [148, 163, 184, 255]);
        }
    }
    for y in 47..51 {
        for x in 21..43 {
            set_px(x, y, [148, 163, 184, 255]);
        }
    }

    (rgba, SIZE, SIZE)
}

/// Icon for the `eframe` Settings window.
pub fn egui_icon() -> IconData {
    let (rgba, width, height) = render_rgba_icon();
    IconData {
        rgba,
        width,
        height,
    }
}

/// Icon for the `winit` Virtual Display window.
pub fn winit_icon() -> Option<Icon> {
    let (rgba, width, height) = render_rgba_icon();
    Icon::from_rgba(rgba, width, height).ok()
}
