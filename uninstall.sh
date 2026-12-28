#!/usr/bin/env bash
# Uninstaller for the unified ezdisplay Client + Host desktop app on Linux.
#
# Usage:
#   ./uninstall.sh          # Remove binary, desktop entry, icon, and autostart (keeps config)
#   ./uninstall.sh --purge  # Also remove saved config, state, and /dev/uinput udev rule

set -euo pipefail

APP_ID="com.librestatic.ezdisplay.client"
BIN_PATH="${HOME}/.local/bin/ezdisplay-client"
CLI_PATH="${HOME}/.local/bin/ezdisplay-cli"
DESKTOP_PATH="${HOME}/.local/share/applications/${APP_ID}.desktop"
ICON_PATH="${HOME}/.local/share/icons/hicolor/scalable/apps/${APP_ID}.svg"
AUTOSTART_PATH="${HOME}/.config/autostart/ezdisplay-host.desktop"
CONFIG_DIR="${HOME}/.config/ezdisplay-desktop-client"
HOST_CONFIG_DIR="${HOME}/.config/ezdisplay"
HOST_STATE_DIR="${HOME}/.local/state/ezdisplay"
UDEV_RULE="/etc/udev/rules.d/70-ezdisplay-uinput.rules"

PURGE=0
for arg in "$@"; do
    case "$arg" in
        --purge) PURGE=1 ;;
        -h|--help)
            sed -n '2,6p' "${BASH_SOURCE[0]}"
            exit 0
            ;;
        *)
            echo "Unknown option: $arg" >&2
            exit 1
            ;;
    esac
done

log() {
    printf '\033[1;32m==>\033[0m %s\n' "$*"
}

if pgrep -x "ezdisplay-client" >/dev/null 2>&1 || pgrep -x "ezd-desktop-client" >/dev/null 2>&1; then
    log "Stopping running ezdisplay processes..."
    pkill -x "ezdisplay-client" 2>/dev/null || true
    pkill -x "ezd-desktop-client" 2>/dev/null || true
    sleep 0.5
fi

log "Removing installed binary, CLI symlink, icon, launcher, and autostart entries..."
rm -f "$BIN_PATH" "$CLI_PATH" "$DESKTOP_PATH" "$ICON_PATH" "$AUTOSTART_PATH"

if [[ "$PURGE" -eq 1 ]]; then
    log "Purging saved configuration and state..."
    rm -rf "$CONFIG_DIR" "$HOST_CONFIG_DIR" "$HOST_STATE_DIR"
    if [[ -f "$UDEV_RULE" ]]; then
        log "Removing ${UDEV_RULE}..."
        sudo rm -f "$UDEV_RULE" || true
        sudo udevadm control --reload 2>/dev/null || true
    fi
fi

if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "${HOME}/.local/share/applications" 2>/dev/null || true
fi
if command -v kbuildsycoca6 >/dev/null 2>&1; then
    kbuildsycoca6 2>/dev/null || true
fi

echo ""
log "ezdisplay uninstalled."
if [[ "$PURGE" -eq 0 ]]; then
    echo "  Saved settings were kept in ${CONFIG_DIR}."
    echo "  Run './uninstall.sh --purge' to remove settings and udev rules as well."
fi
