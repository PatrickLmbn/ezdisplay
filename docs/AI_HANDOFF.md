# ezdisplay — handoff brief for an AI agent

This document explains what the project is, how it works, and the exact state of the
uncommitted work at the time of writing. Read `AGENTS.md` first: it defines the repo rules
(language, naming, diagrams, versioning). In particular, documentation diagrams must be
Mermaid, and pen-tablet vendors and commercial drawing apps must be described by behaviour
("graphics tablet", "drawing app") rather than named.

## 1. What the app is

ezdisplay turns an **Android phone or tablet into a real extended monitor and pen display for a
PC**, over USB or Wi‑Fi, with low latency. The Other Machine/PC creates a second virtual display, captures and
hardware-encodes it, and streams it to the client; the client shows the picture, draws the cursor
locally, and sends pen/touch/mouse/keyboard input back to the PC, which injects it as real input.

The user's actual goal in this session: **use a Rust desktop app that mimics the phone/tablet
client, so a second computer becomes the monitor and the real phone stays free.** That app is
`ezd-desktop-client` (see §6). It is a work in progress and is the only part being modified here.

## 2. Data flow

```mermaid
flowchart LR
  subgraph HOST["Host PC (Rust)"]
    VD["virtual display<br/>KWin output / IddCx / X11"] --> CAP["capture<br/>PipeWire DMA-BUF / Desktop Duplication"]
    CAP --> ENC["hardware encode on same GPU<br/>VAAPI / NVENC / D3D11"]
    CUR["cursor shape + position<br/>own channel"]
    INJ["input injection<br/>uinput / synthetic pointer"]
  end
  subgraph CLIENT["Client (Android app, or ezd-desktop-client)"]
    DEC["low-latency decode"] --> WIN["picture on screen"]
    DRAW["locally drawn cursor"] --> WIN
    IN["pen / touch / mouse / keys"] --> SEND["protocol input messages"]
  end
  ENC -- "video: one frame in flight" --> DEC
  CUR -- "cursor channel" --> DRAW
  SEND -- "input channel" --> INJ
```

Design principles (from `docs/architecture.md`): render/capture/encode on the **same GPU**,
draw the cursor locally on its own channel, never queue video (one frame in flight, coalesce
before encoding), low-latency codec settings, native resolution up to 120 Hz.

All channels share one prioritized multiplexed link, so input and cursor updates are never stuck
behind a video frame.

## 3. Crate map (workspace `members = ["crates/*"]`, version `0.2.0-alpha`, edition 2024)

| Crate | Role |
|---|---|
| `ezd-proto` | Wire protocol v0.8: framing, messages, capability negotiation, clock sync. Pure, no I/O. |
| `ezd-link` | Links (TCP via `adb reverse`, QUIC on Wi‑Fi, AOA over USB), identity/PIN pairing, prioritized mux with one-frame video credit. |
| `ezd-host-core` | Platform-independent host: `VideoSource`/`VirtualDisplay` traits, session, pacing. |
| `ezd-ffmpeg` | Safe wrapper over FFmpeg (encoders, decoders, hardware contexts). |
| `ezd-host-service` | Host loop as a library; accepts clients, runs sessions, publishes status. Used by CLI and tray. |
| `ezd-host` | Host CLI: `run`, `diag`, `vdd`. |
| `ezd-tray` | PC tray app binary named `ezdisplay` (this is the AppImage users run; it wraps the host service with an egui settings UI). |
| `ezd-host-linux` / `ezd-host-windows` | Platform backends (virtual output, capture, encode, input injection). |
| `ezd-client-core` | Client session shared by Android and desktop clients: handshake, receive loop, frame acks, clock sync, cursor cache, and `ClientHandle`. |
| `ezd-input` | Client input engine: motion events → protocol input messages, palm rejection, pen gestures, local zoom. |
| `ezd-fake-client` | Desktop stand-in for the Android client, used for testing and by the desktop client's Wi‑Fi connect helper. |
| `ezd-android` + `android/` | Android client: Kotlin UI, Rust native lib with AMediaCodec decode to a SurfaceView. |
| `ezd-desktop-client` | **The WIP app being modified here.** Cross-platform desktop client: winit window, `softbuffer` presentation, locally drawn cursor, winit→protocol input, TCP or Wi‑Fi. |

Root launcher scripts: `ezdisplay-client` (runs `target/release/ezd-desktop-client`) and
`ezdisplay-demo` (synthetic host + client). There is **no** `ezdisplay-host` script. The host
binary is `ezd-host`.

## 4. Protocol and transports

See `docs/protocol.md`. Frames are an 8-byte header (`payload_len`, `channel`, `kind`, flags)
plus a postcard-encoded payload. Channels: 0 Control, 1 Input, 2 Cursor, 3 Video, 4 Audio.
Input messages: `Pen`, `Touch`, `PointerButton`, `Scroll`, `Key`. Notable control messages:
`ClientKeyboard` (client tells host a hardware keyboard is attached), `InputStatus` (host tells
client which input it can inject), `ClientOptions`, `ClientPrefs`.

Two transports:
- **Plain TCP**: `--connect host:port`, unencrypted, trusted LAN. Default port 27183.
- **Wi‑Fi / QUIC**: `--wifi host:port`, encrypted, PIN/QR pairing, separate control and video
  streams. Pairing state lives in a `state_dir` (client: `~/.config/ezdisplay-desktop-client/`;
  host: `~/.config/ezdisplay/` with `identity.crt`/`identity.key` and `paired.json`).

## 5. Input path — important gating rules

These caused the bugs fixed in this session and are easy to miss:

- `ClientHandle::send_input()` (`ezd-client-core/src/handle.rs`) **drops every `Key` message**
  unless the host announced `InputStatus::KEYS`. Pointer/scroll/pen are not gated this way. The
  client announces a keyboard with `set_keyboard_attached(true)`; the host only announces KEYS if
  it successfully created a uinput keyboard device (needs permission/elevation). So "keyboard
  does nothing" is usually a **host-side** problem, not a client bug.
- The host positions its injected pointer from the coordinates in `PointerButton`/`Scroll`/`Pen`
  messages. A cursor move must be sent as a `Pen` sample with `IN_RANGE` (hover); plain mouse
  motion previously was not sent at all.
- The desktop client historically hid the OS cursor and drew only the host's cursor, which
  requires cursor metadata with `visible=true` and a cached shape. When the host sends none, the
  pointer was invisible.
- `F12` is a **local** toggle that pauses/resumes forwarding and is never sent to the host; `Esc`
  stops the session. Forwarding starts paused when the host address is loopback (same machine),
  to avoid an input echo loop.

## 6. Current uncommitted work — `ezd-desktop-client`

The whole `crates/ezd-desktop-client/` directory is **untracked/new**. Also modified: root
`README.md`; untracked `ezdisplay-client`, `ezdisplay-demo`. Nothing is committed. Do not commit
unless asked.

Changes made in this session (all in `crates/ezd-desktop-client/src/`):

1. **Input pause/resume** (`input.rs`, `main.rs`): `InputState` tracks held keys/buttons, releases
   them on pause and re-presses on resume; F12 excluded from HID forwarding; loopback hosts start
   paused; dynamic window title shows state.
2. **Honest session errors** (`main.rs`): a failed session used to exit the process with code 0,
   so the GUI showed "Session finished." Now the failure reason is captured, returned, and the
   settings window shows e.g. `Connection failed: connecting to ...`. Includes an ANSI-stripper
   helper (`strip_ansi`) because tracing writes colour codes into the captured log.
3. **Settings GUI** (`ui.rs`): a polished egui/eframe 0.37 window with all settings from pairing to
   connecting (mode, host, PIN, URI, name, retry, display geometry, fullscreen/on-top/cursor,
   auto-connect). Three-colour palette: **navy + amber** (complementary pair) for structure,
   **green** as the single distinct accent for buttons/accents. A `--settings` CLI flag forces the
   window even when other arguments are present.
4. **Mouse motion forwarding** (`input.rs`): `on_cursor_moved` now sends a `Pen` hover sample, so
   the host pointer follows the local mouse and clicks land where you point.
5. **Window focus** (`main.rs`): `focus_window()` on creation so keystrokes reach the window.
6. **Keyboard status in title** (`main.rs`): appends `[host keyboard unavailable]` when the host
   did not grant `InputStatus::KEYS`.
7. **Visible cursor fallback** (`main.rs`, `render.rs`): `render::present` now takes a resolved
   cursor. If the host sends a usable shaped cursor it is drawn locally; otherwise the **OS cursor
   is shown**, so the pointer is never invisible.

Tests: `cargo test -p ezd-desktop-client` → 7 tests, all passing.

## 7. Build environment (non-obvious, required)

On this machine two env vars are needed or the FFmpeg bindgen build fails on GCC 16 headers:

```sh
export PKG_CONFIG_PATH=/tmp/opencode/ffmpeg-dev/usr/lib64/pkgconfig
export BINDGEN_EXTRA_CLANG_ARGS="-isystem /usr/lib/gcc/x86_64-redhat-linux/16/include"
cargo test -p ezd-desktop-client
cargo build --release -p ezd-desktop-client
```

Without `BINDGEN_EXTRA_CLANG_ARGS`, clang's `include_next <limits.h>` resolution fails. The
release binary the launcher uses is `target/release/ezd-desktop-client`.

## 8. Open issues / gotchas

- **KDE virtual output sometimes comes up disabled**: KWin can keep the portal output
  `Virtual-virtual-xdp-kde-<app id>` "connected but disabled". `kscreen.rs:disabled_virtual_hint`
  gives the recovery: `kscreen-doctor output.<name>.enable` then
  `systemctl --user restart plasma-xdg-desktop-portal-kde`. A mode-switch warning
  (`did not switch to WxH@Hz`) has also appeared while the stream still worked.
- **Keyboard gating is host-side** (see §5). If the title says `[host keyboard unavailable]`,
  the host on the other machine must be run with uinput/keyboard permission; the client cannot
  fix it.
- `ezd-desktop-client` limitations: CPU RGB→RGB24 conversion in `render.rs` is slow at high
  resolution/refresh (a wgpu shader is the natural next step), and **no audio playback** is wired
  up (the client advertises `ClientAudio::none()`).
- Running host and client on the **same machine** (loopback) is a degenerate case: forwarded
  input is injected back into the same desktop. Forwarding starts paused there; press F12 to
  override for testing.
- A single host session slot: only one client can stream at a time. A second client gets
  `refused by the host: Busy`.

## 9. ACTIVE BUG (as of writing) — no visible pointer / input only partly working

This is the issue currently being worked on. **Status: fix implemented and built, but NOT yet
verified by the user.** No client process is running at the moment of writing.

**Reported symptom (user's words):** "the keyboard and mouse is partially working 'cause the
cursor is not visible." When asked to disambiguate, they picked **B + C**: the pointer shows but
typing does nothing, and clicks register but only in one spot. The common thread is input/cursor
handling, not the Wi-Fi connection — pairing and the virtual display work, and the client decodes
frames.

**Diagnosis (from reading the code, not a live trace):**
- **Invisible cursor:** the client used to call `set_cursor_visible(false)` and draw only the
  host's cursor, and only if the host sent cursor metadata with `visible=true` and a cached shape.
  The KDE virtual-display screencast on the host appears not to deliver that, so no pointer was
  drawn at all.
- **Clicks in one spot:** `on_cursor_moved()` recorded coordinates but sent no message, so the
  host pointer never followed the mouse; only clicks/scrolls carried a position.
- **Typing does nothing:** `send_input()` drops `Key` messages unless the host announced
  `InputStatus::KEYS` (host-side uinput keyboard creation). The client does announce
  `set_keyboard_attached(true)`, so if keys are still dead it is likely the host at `.154` lacking
  keyboard/uinput permission — **not fixable from the client machine** (SSH to `.154` times out).

**Fix implemented in `crates/ezd-desktop-client` (release rebuilt 21:46, 7 tests pass):**
- `render::present` now takes a resolved cursor; the client shows the **OS cursor whenever the
  host cursor is not usable**, guaranteeing a visible pointer (`main.rs`, `render.rs`, fix #7 in
  §6).
- Mouse motion is forwarded as a `Pen` hover sample (`input.rs`, fix #4).
- Window takes focus on open (`focus_window()`, fix #5).
- Title appends `[host keyboard unavailable]` when KEYS is not granted (`main.rs`, fix #6).

**What the next agent must do — verification, not more code:**
1. Have the user stop any old session and relaunch with the new binary (`./ezdisplay-client` or
   `--settings`). The session they tested with was on a stale binary (its `/proc/<pid>/exe` showed
   "deleted"); that is why they had not seen the fixes. No client process is running now.
2. Ask: **is the pointer now visible?** (expected yes, via OS cursor fallback). And **does the
   title say `[host keyboard unavailable]`?** If yes, typing cannot work until the host machine
   is run with uinput/keyboard access — explain this is host-side and out of scope for the client.
3. Only change code again if the user reports the pointer is *still* invisible after actually
   running the rebuilt binary. Avoid speculative rewrites of the input path — several fixes were
   already made and need a real test first.

**Do not** re-add `set_cursor_visible(false)` unconditionally: that is what caused the invisible
cursor. Cursor visibility is now decided per frame in the `RedrawRequested` handler.

## 10. Typical session flow used here

Host machine (the one with the virtual display), LAN IP `192.168.100.154`:

```sh
ezd-host run --source virtual --link network \
  --listen 0.0.0.0:27183 --wifi 0.0.0.0:27183        # add --pair to open a PIN/QR window
```

Display machine (runs the client, e.g. `192.168.100.181`):

```sh
./ezdisplay-client                    # settings GUI
./ezdisplay-client --settings         # force the GUI even with other flags
./ezdisplay-client --wifi 192.168.100.154:27183 --pin 123456   # CLI path
```

Once paired, later Wi‑Fi sessions omit `--pin`. `Esc` stops; `F12` pauses/resumes input.
The host's firewall must allow inbound UDP 27183 for Wi‑Fi.

## 11. Reading order for a new agent

1. `AGENTS.md` (repo rules), `README.md` (overview and install), `docs/architecture.md`
   (components and GPU paths), `docs/protocol.md` (wire format), `docs/input.md` (input engine).
2. `crates/ezd-desktop-client/src/`: `main.rs` (event loop, args, error reporting), `input.rs`
   (winit→protocol input), `render.rs` (presentation), `client.rs` (session/caps), `ui.rs`
   (settings GUI), `config.rs` (saved settings), `config.rs`→`cli_args`.
3. `crates/ezd-client-core/src/handle.rs` for the input gating rules in §5.
