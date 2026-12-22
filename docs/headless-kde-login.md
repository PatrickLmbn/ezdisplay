# Headless KDE Plasma (Wayland) Boot-to-Login Setup

On a headless Linux mini PC running KDE Plasma (Wayland), `ezd-host` can serve both the SDDM login screen at boot and your KDE Plasma (Wayland) desktop after login, with `ezd-desktop-client` reconnecting automatically across the handoff.

```mermaid
flowchart LR
    BOOT["Mini PC boots"] --> SDDM["SDDM X11 greeter<br/>DisplayCommand starts ezd-host<br/>--output primary"]
    SDDM --> LOGIN["ezdisplay-client connects<br/>user types password"]
    LOGIN --> STOP["SDDM DisplayStopCommand<br/>stops greeter ezd-host"]
    STOP --> PLASMA["KDE Plasma (Wayland)<br/>systemd --user starts ezd-host"]
    PLASMA --> RECONN["ezdisplay-client auto-reconnects"]
```

## Why SDDM Uses X11 While Your Desktop Uses Wayland

`KdeProvider` captures a Plasma Wayland session via `xdg-desktop-portal` (`PortalCapture`), which requires a logged-in user session and a saved ScreenCast restore token. The isolated `sddm` greeter user does not expose a user ScreenCast portal.

Running **only the SDDM greeter** on X11 (`DisplayServer=x11`) allows `ezd-host` to capture the login screen via X11 (`--output primary`) and inject mouse/keyboard input via `/dev/uinput`. Once you log in, SDDM still launches your normal **KDE Plasma (Wayland)** session.

## Prerequisites on the Mini PC

1. **Install `ezd-host`** to `/usr/local/bin/ezd-host` (built with `cargo build --release -p ezd-host`) and install the uinput udev rule (`packaging/linux/70-ezdisplay-uinput.rules`).
2. **Give Xorg a display to render the greeter on:**
   - Recommended: plug a cheap HDMI or DisplayPort dummy plug into the mini PC.
   - Alternative (software-only): install `xf86-video-dummy` and configure a dummy screen in `/etc/X11/xorg.conf.d/`.

## 1. Install the SDDM Greeter Hooks

```bash
sudo install -Dm755 packaging/linux/sddm/ezdisplay-greeter-start.sh /usr/local/libexec/ezdisplay-greeter-start.sh
sudo install -Dm755 packaging/linux/sddm/ezdisplay-greeter-stop.sh  /usr/local/libexec/ezdisplay-greeter-stop.sh
sudo install -Dm644 packaging/linux/sddm/10-ezdisplay-x11-greeter.conf /etc/sddm.conf.d/10-ezdisplay-x11-greeter.conf
```

Optional overrides (for example, to bind a specific interface or use `--wifi`) can be placed in `/etc/ezdisplay/greeter.env`:

```bash
EZD_HOST_BIN=/usr/local/bin/ezd-host
EZD_GREETER_ARGS="--listen 0.0.0.0:27183"
```

## 2. Enable the User Session Service (KDE Plasma Wayland)

Install and enable the user unit on the mini PC under your normal user account:

```bash
install -Dm644 packaging/linux/sddm/ezdisplay-host.service ~/.config/systemd/user/ezdisplay-host.service
systemctl --user daemon-reload
systemctl --user enable --now ezdisplay-host.service
```

> **First-time KWin ScreenCast portal approval:** The very first time `ezdisplay-client` connects to your Plasma Wayland session, KWin's portal asks to approve screen sharing. Approve it once with "Remember" enabled so KWin saves the restore token to `~/.local/state/ezdisplay/kde-screencast-token`. Subsequent boots reconnect without a prompt.

## 3. Connect from `ezdisplay-client`

In `ezdisplay-client` Settings, make sure **Auto-reconnect across login / session restarts** is enabled (it is on by default). When you connect to the mini PC after boot:

1. You see the SDDM login screen.
2. Click the password field, enter your password, and press Enter.
3. SDDM stops the greeter `ezd-host` and starts KDE Plasma (Wayland); `ezdisplay-client` waits briefly and reconnects straight into your Plasma Wayland desktop.
