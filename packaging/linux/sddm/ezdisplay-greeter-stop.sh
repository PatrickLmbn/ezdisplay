#!/usr/bin/env bash
# SDDM DisplayStopCommand hook: stops the greeter ezd-host cleanly so port
# 27183 is free for the user's KDE Plasma (Wayland) ezd-host.service.
#
# Install to /usr/local/libexec/ezdisplay-greeter-stop.sh (chmod +x).

set -euo pipefail

PID_FILE="/run/ezdisplay-greeter.pid"

if [[ -f "$PID_FILE" ]]; then
    pid="$(cat "$PID_FILE" 2>/dev/null || true)"
    if [[ -n "$pid" ]] && kill -0 "$pid" 2>/dev/null; then
        kill -TERM "$pid" 2>/dev/null || true
        for _ in 1 2 3 4 5 6 7 8 9 10; do
            if ! kill -0 "$pid" 2>/dev/null; then
                break
            fi
            sleep 0.1
        done
        kill -KILL "$pid" 2>/dev/null || true
    fi
    rm -f "$PID_FILE"
fi

if [[ -x /usr/share/sddm/scripts/Xstop ]]; then
    /usr/share/sddm/scripts/Xstop || true
fi
