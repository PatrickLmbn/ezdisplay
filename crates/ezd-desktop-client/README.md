# ezd-desktop-client

Use a **Windows or Linux desktop as an ezdisplay client**. The host creates the real virtual
monitor; this app plays the role of the Android tablet: it shows the decoded picture in a window,
draws the cursor locally and sends mouse and keyboard input back.

The client is cross-platform: `winit` + `softbuffer` render on both Windows and Linux, and the
transport (`ezd-link`) works the same way on both. That means both directions are possible:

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

Start the app with **no arguments** and it opens a settings window with everything needed to go
from pairing to connecting: transport (TCP or Wi-Fi), the host address, the PIN/URI shown by the
host, the name announced to it, the display geometry, and startup behaviour. Click **Connect** to
save the settings and start the session. The settings are saved to `config.toml` in your config
directory (`~/.config/ezdisplay-desktop-client/` on Linux, `%APPDATA%\ezdisplay-desktop-client\`
on Windows).

The window uses a three-colour palette: navy and amber (a complementary pair) for the structure,
and a single green reserved for the main button and accents.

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

## Keyboard and mouse

While the display window is open it forwards your input to the host: keyboard keys go while the
window is focused, and mouse buttons and the wheel go while the pointer is over it. The host injects
them into its desktop, so you can drive the remote machine from this window.

**F12** pauses and resumes that forwarding. It is a local shortcut and is never sent to the host, so
you can always get your keyboard and mouse back. The window title shows the current state
(`input paused` while paused). While paused, keys and buttons you are holding are released on the
host so none stay stuck; resuming presses them again. **Esc** stops the session.

If the host is on the **same machine** as this client (a loopback address such as `127.0.0.1`),
forwarding starts **paused**: sending input to a host on this machine injects it back into the same
desktop, so there is nothing to control. Press F12 to forward anyway (useful for testing).

## How it fits into ezdisplay

```mermaid
flowchart LR
  subgraph HOST["Host machine (Windows or Linux)"]
    VD["virtual display"] --> CAP["capture + GPU encode"]
  end
  subgraph CLIENT["Display machine (Windows or Linux)"]
    WIN["winit window + softbuffer"] --> DEC["ezd-ffmpeg decoder"]
    CUR["locally drawn cursor"] --> WIN
    IN["mouse and keyboard"] --> SEND["protocol input messages"]
  end
  CAP -- "TCP or Wi-Fi (QUIC)" --> DEC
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

- Video, locally drawn cursor, mouse buttons, wheel and keyboard work on both platforms.
- The picture is converted to RGB on the CPU (`DecodedFrame::to_rgb24`) and scaled with
  nearest-neighbour. This is fine at modest resolutions but too slow for 4K/120 Hz. Replacing the
  RGB conversion with a wgpu YUV shader is the main performance follow-up.
- PC audio playback is not implemented yet; the client advertises no audio to the host.
- User-facing strings are not localized yet; see `AGENTS.md` for the project's localization rules.
