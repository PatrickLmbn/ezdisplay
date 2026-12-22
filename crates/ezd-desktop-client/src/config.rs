//! Saved settings of the desktop client (`config.toml`).
//!
//! The settings window edits this file; launching the app with no command-line arguments uses it
//! to connect without typing anything.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// How to reach the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Unencrypted TCP on a trusted LAN.
    #[default]
    Tcp,
    /// Encrypted QUIC with PIN/QR pairing.
    Wifi,
}

/// Stream quality preference requested from the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Quality {
    Normal,
    #[default]
    High,
    Lossless,
}

impl Quality {
    pub fn as_str(self) -> &'static str {
        match self {
            Quality::Normal => "normal",
            Quality::High => "high",
            Quality::Lossless => "lossless",
        }
    }
}

/// Preferred video codec requested from the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CodecChoice {
    #[default]
    Auto,
    H264,
    Hevc,
    Av1,
}

impl CodecChoice {
    pub fn as_str(self) -> &'static str {
        match self {
            CodecChoice::Auto => "auto",
            CodecChoice::H264 => "h264",
            CodecChoice::Hevc => "hevc",
            CodecChoice::Av1 => "av1",
        }
    }
}

/// Everything the settings window exposes.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub mode: Mode,
    /// `host:port` of the host machine.
    pub host: String,
    /// PIN shown by `ezd-host --wifi` on first pairing.
    pub pin: String,
    /// Pairing URI from the host (pins its certificate).
    pub uri: String,
    /// Name announced to the host.
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub refresh_hz: f64,
    pub dpi: u32,
    /// Automatically match this monitor's native physical resolution and refresh rate in fullscreen.
    pub match_monitor: bool,
    pub quality: Quality,
    pub codec: CodecChoice,
    /// Apply subtle GPU contrast-adaptive luma sharpening for crisper text.
    pub sharpen: bool,
    pub fullscreen: bool,
    pub always_on_top: bool,
    pub show_cursor: bool,
    /// Play audio streamed from the host on this computer.
    pub audio: bool,
    pub connect_timeout: u64,
    /// Connect as soon as the app starts, without showing the settings window.
    pub auto_connect: bool,
    /// Automatically reconnect when the host disconnects (e.g. login screen to desktop handoff).
    pub reconnect: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            mode: Mode::Tcp,
            host: "127.0.0.1:27183".into(),
            pin: String::new(),
            uri: String::new(),
            name: "ezdisplay-desktop".into(),
            width: 1920,
            height: 1080,
            refresh_hz: 60.0,
            dpi: 160,
            match_monitor: true,
            quality: Quality::High,
            codec: CodecChoice::Auto,
            sharpen: true,
            fullscreen: true,
            always_on_top: false,
            show_cursor: true,
            audio: true,
            connect_timeout: 10,
            auto_connect: false,
            reconnect: true,
        }
    }
}

impl Config {
    /// Where the settings live on this machine.
    pub fn path() -> Option<PathBuf> {
        dirs::config_dir().map(|d| d.join("ezdisplay-desktop-client").join("config.toml"))
    }

    /// Loads the settings, using defaults when the file does not exist yet.
    pub fn load() -> Self {
        let Some(path) = Self::path() else {
            return Self::default();
        };
        match std::fs::read_to_string(&path) {
            Ok(text) => toml::from_str(&text).unwrap_or_else(|e| {
                tracing::warn!(%e, path = %path.display(), "ignoring unreadable settings");
                Self::default()
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(e) => {
                tracing::warn!(%e, path = %path.display(), "could not read settings");
                Self::default()
            }
        }
    }

    /// Saves the settings, creating the config directory if needed.
    pub fn save(&self) -> Result<()> {
        let path = Self::path().context("no config directory on this machine")?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        let text = toml::to_string_pretty(self).context("serializing settings")?;
        std::fs::write(&path, text).with_context(|| format!("writing {}", path.display()))
    }

    /// True when there is enough information to try a connection.
    pub fn ready(&self) -> bool {
        !self.host.trim().is_empty()
    }

    /// Command-line arguments for the display process. Using a separate process keeps the GUI
    /// event loop and the display event loop independent.
    pub fn cli_args(&self) -> Vec<String> {
        let mut args = Vec::new();
        if self.mode == Mode::Wifi {
            args.push("--wifi".into());
            args.push(self.host.trim().to_string());
            if !self.pin.trim().is_empty() {
                args.push("--pin".into());
                args.push(self.pin.trim().to_string());
            }
            if !self.uri.trim().is_empty() {
                args.push("--uri".into());
                args.push(self.uri.trim().to_string());
            }
        } else {
            args.push("--connect".into());
            args.push(self.host.trim().to_string());
        }
        args.push("--name".into());
        args.push(self.name.clone());
        args.push("--width".into());
        args.push(self.width.to_string());
        args.push("--height".into());
        args.push(self.height.to_string());
        args.push("--refresh-hz".into());
        args.push(self.refresh_hz.to_string());
        args.push("--dpi".into());
        args.push(self.dpi.to_string());
        args.push("--quality".into());
        args.push(self.quality.as_str().into());
        args.push("--codec".into());
        args.push(self.codec.as_str().into());
        args.push("--connect-timeout".into());
        args.push(self.connect_timeout.to_string());
        if !self.match_monitor {
            args.push("--no-match-monitor".into());
        }
        if !self.sharpen {
            args.push("--no-sharpen".into());
        }
        if !self.fullscreen {
            args.push("--windowed".into());
        }
        if self.always_on_top {
            args.push("--always-on-top".into());
        }
        if !self.show_cursor {
            args.push("--no-cursor".into());
        }
        if !self.audio {
            args.push("--no-audio".into());
        }
        if !self.reconnect {
            args.push("--no-reconnect".into());
        }
        args
    }
}
