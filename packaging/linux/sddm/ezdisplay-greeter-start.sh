#!/usr/bin/env bash
# SDDM DisplayCommand hook: starts ezd-host attached to the X11 greeter screen
# so a remote ezdisplay-client can see and type into the login window.
#
# Install to /usr/local/libexec/ezdisplay-greeter-start.sh (chmod +x).
# Optional overrides can be placed in /etc/ezdisplay/greeter.env, e.g.:
#   EZD_HOST_BIN=/usr/local/bin/ezd-host
#   EZD_GREETER_ARGS="--listen 0.0.0.0:27183"

set -euo pipefail

# Run the distro's default Xsetup first if present.
if [[ -x /usr/share/sddm/scripts/Xsetup ]]; then
    /usr/share/sddm/scripts/Xsetup || true
fi

EZD_HOST_BIN="/usr/local/bin/ezd-host"
EZD_GREETER_ARGS="--listen 0.0.0.0:27183"
PID_FILE="/run/ezdisplay-greeter.pid"
LOG_FILE="/run/ezdisplay-greeter.log"

if [[ -f /etc/ezdisplay/greeter.env ]]; then
    # shellcheck disable=SC1091
    source /etc/ezdisplay/greeter.env
fi

# Stop any stale greeter instance before starting a fresh one.
if [[ -f "$PID_FILE" ]]; then
    old_pid="$(cat "$PID_FILE" 2>/dev/null || true)"
    if [[ -n "$old_pid" ]] && kill -0 "$old_pid" 2>/dev/null; then
        kill "$old_pid" 2>/dev/null || true
        sleep 0.2
    fi
    rm -f "$PID_FILE"
fi

if [[ ! -x "$EZD_HOST_BIN" ]]; then
    exit 0
fi

# Capture the active greeter screen over X11; disable audio on the login screen.
# shellcheck disable=SC2086
EZD_LINUX_BACKEND=x11 XDG_SESSION_TYPE=x11 \
    nohup "$EZD_HOST_BIN" run \
        --source virtual \
        --output primary \
        --audio off \
        --pen-mode mouse \
        $EZD_GREETER_ARGS \
        >"$LOG_FILE" 2>&1 </dev/null &

echo $! >"$PID_FILE"
