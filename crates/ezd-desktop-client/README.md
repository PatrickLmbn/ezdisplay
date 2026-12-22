# ezd-desktop-client

Use a **Windows or Linux desktop as an ezdisplay client**. The host creates the real virtual
monitor; this app plays the role of the Android tablet: it shows the decoded picture in a window,
draws the cursor locally and sends mouse and keyboard input back.

The client is cross-platform: `winit` + an OpenGL (`glutin` + `glow`) YUV420 renderer run on both
Windows and Linux, audio plays via PipeWire (Linux) or WASAPI (Windows), and the transport
(`ezd-link`) works the same way on both. That means both directions are possible:

| Host (virtual monitor) | Display (this client) | Status |
| --- | --- | --- |
| Windows | Linux desktop / laptop | works |
| Windows | Windows desktop / laptop | works |
| Linux (KDE Plasma 6) | Windows desktop / laptop | works |
| Linux (KDE Plasma 6) | Linux desktop / laptop | works |

On the Linux host side, KDE Plasma 6 on Wayland is the well-tested backend; GNOME, Sway, Hyprland
and X11 are experimental in upstream ezdisplay. USB/ADB is Android-only, so PC-to-PC sessions use
**Wi-Fi (encrypted QUIC, PIN/QR pairing)** or **plain TCP on a trusted LAN**.

## Settings window (no commands needed)

Start the app with **no arguments** and it opens a dark settings window with everything needed to go
from pairing to connecting: transport (TCP or Wi-Fi), the host address, the PIN/URI shown by the
host, the name announced to it, display geometry (auto-matching your monitor by default), quality
and codec (`H.264` / `HEVC`), audio playback, auto-reconnect, and startup behaviour, plus an
embedded monospace Activity log with one-click clipboard copy. Click **Connect** to save the
settings and start the session. The settings are saved to `config.toml` in your config directory
(`~/.config/ezdisplay-desktop-client/` on Linux, `%APPDATA%\ezdisplay-desktop-client\` on Windows).

If you launched the app with command-line options but still want the window, add `--settings`.
That flag opens the settings window regardless of the other arguments.

Tick **Connect automatically when the app starts** and launching the app connects straight away —
no window, no typing. After a session ends, the settings window comes back so you can change
things or quit. Command-line arguments still work and take precedence (except `--settings`).

```sh
cargo run --release -p ezd-desktop-client              # settings window / auto-connect
cargo run --release -p ezd-desktop-client -- --settings # force the settings window
cargo run --release -p ezd-desktop-client -- --help     # all CLI options
```

## Run from the command line

On the **host** machine (the one whose second monitor you want), start `ezd-host`. For two PCs,
either open the TCP listener to the LAN:

```sh
ezd-host run --listen 0.0.0.0:27183
```

or use the encrypted Wi-Fi listener:

```sh
ezd-host run --wifi
```

On the **display** machine, run:

```sh
# Plain TCP on the LAN (unencrypted - trust your network)
cargo run --release -p ezd-desktop-client -- --connect 192.168.1.10:27183

# Or Wi-Fi with PIN pairing (the host prints a QR code and a 6-digit PIN)
cargo run --release -p ezd-desktop-client -- --wifi 192.168.1.10:27183 --pin 123456

# Later sessions remember the host
cargo run --release -p ezd-desktop-client -- --wifi 192.168.1.10:27183
```

Use `--windowed` for a normal window instead of borderless fullscreen, `--always-on-top` to keep it
above other windows, and `--width`, `--height`, `--refresh-hz`, `--dpi` to describe the display you
want the host to render for.

## Keyboard, mouse, and seamless auto-focus

While the display window is open it automatically follows your cursor:

- Moving the cursor into the virtual display window (or clicking the canvas) automatically engages
  input forwarding and system shortcut capture, so key combos like `Ctrl+Alt+T` or `Super` reach
  the remote desktop instead of triggering apps on your local machine.
- Moving the cursor out of the window—or hovering the top-center control island—automatically
  releases shortcut capture and forwarding so you can switch back to your local machine without
  clicking a lock button.
- Hovering near the top-center of the window reveals the control island with a manual focus toggle,
  **Settings**, and **Quit** buttons.
- Mouse movement uses the `PointerMove` message (protocol `0.9+`), enabling native hover states
  and smooth window dragging on the host.

If the host is on the **same machine** as this client (a loopback address such as `127.0.0.1`),
forwarding starts **paused** so input does not echo back into the same desktop; use the focus
toggle in the top-center island if you want to forward anyway for testing.

## Headless Linux boot-to-login

When connecting to a headless Linux mini PC running SDDM + KDE Plasma (Wayland), the client
automatically reconnects across the login screen → desktop session handoff (disable with
`--no-reconnect`). See [docs/headless-kde-login.md](../../docs/headless-kde-login.md) for the
host-side SDDM and `systemd` setup.

## How it fits into ezdisplay

```mermaid
flowchart LR
  subgraph HOST["Host machine (Windows or Linux)"]
    VD["virtual display"] --> CAP["capture + GPU encode"]
    AUD_H["PipeWire / WASAPI audio"]
  end
  subgraph CLIENT["Display machine (Windows or Linux)"]
    DEC["ezd-ffmpeg decoder"] --> WIN["OpenGL YUV420 shader + sharpening"]
    CUR["locally drawn cursor"] --> WIN
    AUD_C["PipeWire / WASAPI playback"]
    IN["auto-focus + top island"] --> SEND["PointerMove (0.9) + keys"]
  end
  CAP -- "TCP or Wi-Fi (QUIC)" --> DEC
  AUD_H -- "Opus / PCM audio" --> AUD_C
  SEND -- "input channel" --> HOST
```

The client session comes from `ezd-client-core`; the decoder, cursor cache and input back-channel
are reused unchanged. The new part is the window, the renderer and the winit-to-protocol input
mapping.

## Building on each OS

Both platforms use the same source. Requirements: Rust (the pinned toolchain installs itself via
`rustup`), FFmpeg 7 or 8 development libraries discoverable with `pkg-config` (or `FFMPEG_DIR` on
Windows), and `clang` for the bindings.

```sh
cargo build --release -p ezd-desktop-client
```

On Windows, point `FFMPEG_DIR` at a FFmpeg development build (the same one the installer downloads)
if `pkg-config` is not available.

## Status / next steps

- Video (GPU OpenGL YUV420 with 1:1 luma sampling and contrast-adaptive sharpening), locally drawn
  cursor, native `PointerMove` hovering and dragging, mouse buttons, wheel, keyboard shortcut grab,
  and Opus/PCM host audio playback work on Linux and Windows.
- User-facing strings are not localized yet; see `AGENTS.md` for the project's localization rules.
