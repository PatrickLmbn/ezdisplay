#!/usr/bin/env bash
# One-command installer for the unified ezdisplay Client + Host desktop app on Linux.
#
# Usage:
#   ./install.sh                    # Install dependencies, build, and install app + desktop icon
#   ./install.sh --host-autostart   # Also enable Host mode autostart on login (great for mini PCs)
#   ./install.sh --skip-deps        # Skip OS package installation
#   ./install.sh --no-uinput        # Skip installing the /dev/uinput udev rule

set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
APP_ID="com.librestatic.ezdisplay.client"
BIN_DIR="${HOME}/.local/bin"
BIN_PATH="${BIN_DIR}/ezdisplay-client"
CLI_PATH="${BIN_DIR}/ezdisplay-cli"
APPS_DIR="${HOME}/.local/share/applications"
ICON_DIR="${HOME}/.local/share/icons/hicolor/scalable/apps"
AUTOSTART_DIR="${HOME}/.config/autostart"

SKIP_DEPS=0
NO_UINPUT=0
HOST_AUTOSTART=0

for arg in "$@"; do
    case "$arg" in
        --skip-deps) SKIP_DEPS=1 ;;
        --no-uinput) NO_UINPUT=1 ;;
        --host-autostart) HOST_AUTOSTART=1 ;;
        -h|--help)
            sed -n '2,9p' "${BASH_SOURCE[0]}"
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

warn() {
    printf '\033[1;33m[!]\033[0m %s\n' "$*" >&2
}

install_os_deps() {
    if [[ "$SKIP_DEPS" -eq 1 ]]; then
        log "Skipping OS package installation (--skip-deps)."
        return
    fi

    if command -v pacman >/dev/null 2>&1; then
        log "Detected Arch-based distro (pacman). Installing build & runtime dependencies..."
        sudo pacman -S --needed --noconfirm \
            base-devel curl pkgconf clang ffmpeg pipewire libva \
            wayland libxkbcommon libx11 libxcb libglvnd mesa \
            rsync wl-clipboard xclip
    elif command -v dnf >/dev/null 2>&1; then
        log "Detected Fedora-based distro (dnf). Installing build & runtime dependencies..."
        # Match whichever FFmpeg flavor (RPM Fusion ffmpeg-devel vs Fedora ffmpeg-free-devel) is present.
        local ffmpeg_pkg="ffmpeg-free-devel"
        if rpm -q ffmpeg-libs >/dev/null 2>&1; then
            ffmpeg_pkg="ffmpeg-devel"
        fi
        sudo dnf install -y \
            gcc gcc-c++ make curl pkgconf-pkg-config clang clang-devel \
            "$ffmpeg_pkg" pipewire-devel libva-devel \
            wayland-devel libxkbcommon-devel libX11-devel libxcb-devel mesa-libGL-devel \
            rsync wl-clipboard xclip
    elif command -v apt-get >/dev/null 2>&1; then
        log "Detected Debian/Ubuntu-based distro (apt). Installing build & runtime dependencies..."
        sudo apt-get update
        sudo apt-get install -y \
            build-essential curl pkg-config clang libclang-dev \
            libavcodec-dev libavformat-dev libavutil-dev libavfilter-dev \
            libswscale-dev libswresample-dev \
            libpipewire-0.3-dev libva-dev \
            libwayland-dev libxkbcommon-dev libx11-dev libxcb1-dev libgl-dev \
            rsync wl-clipboard xclip
    elif command -v zypper >/dev/null 2>&1; then
        log "Detected openSUSE (zypper). Installing build & runtime dependencies..."
        sudo zypper --non-interactive install \
            gcc gcc-c++ make curl pkg-config clang \
            ffmpeg-7-libavcodec-devel ffmpeg-7-libavformat-devel ffmpeg-7-libavutil-devel \
            ffmpeg-7-libavfilter-devel ffmpeg-7-libswscale-devel ffmpeg-7-libswresample-devel \
            pipewire-devel libva-devel wayland-devel libxkbcommon-devel \
            libX11-devel libxcb-devel Mesa-libGL-devel \
            rsync wl-clipboard xclip
    else
        warn "Unsupported package manager. Ensure FFmpeg, PipeWire, Clang, Wayland/X11, and OpenGL dev libraries are installed."
    fi
}

ensure_rust() {
    export PATH="${HOME}/.cargo/bin:${PATH}"
    if [[ -f "${HOME}/.cargo/env" ]]; then
        # shellcheck disable=SC1091
        source "${HOME}/.cargo/env"
    fi
    if ! command -v cargo >/dev/null 2>&1 || ! command -v rustc >/dev/null 2>&1; then
        log "Installing Rust & Cargo via rustup..."
        curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --default-toolchain stable
        export PATH="${HOME}/.cargo/bin:${PATH}"
        if [[ -f "${HOME}/.cargo/env" ]]; then
            # shellcheck disable=SC1091
            source "${HOME}/.cargo/env"
        fi
    fi
    if command -v rustup >/dev/null 2>&1 && ! rustc --version >/dev/null 2>&1; then
        log "Setting default Rust toolchain to stable..."
        rustup default stable
    fi
    log "Using $(rustc --version) / $(cargo --version)"
}

build_app() {
    log "Building unified ezdisplay Client + Host app (release)..."
    cd "$SCRIPT_DIR"

    # Provide a tiny compat shim for newer FFmpeg hwcontext_cuda.h headers (which may reference
    # CUarray/CUmipmappedArray/CUdeviceptr beyond the CUcontext/CUstream shims in ffmpeg-sys-next),
    # and include clang's builtin resource dir so libclang bindgen finds stdbool.h on all distros.
    local shim_file="/tmp/ezd-bindgen-compat.h"
    cat > "$shim_file" <<'EOF'
#ifndef EZD_BINDGEN_COMPAT_H
#define EZD_BINDGEN_COMPAT_H
#include <stddef.h>
#ifndef __cuda_cuda_h__
typedef struct CUarray_st *CUarray;
typedef struct CUmipmappedArray_st *CUmipmappedArray;
typedef unsigned long long CUdeviceptr;
typedef unsigned long long CUtexObject;
typedef unsigned long long CUsurfObject;
typedef int CUarray_format;
typedef int CUmemorytype;
typedef struct CUDA_ARRAY_DESCRIPTOR_st {
    size_t Width;
    size_t Height;
    CUarray_format Format;
    unsigned int NumChannels;
} CUDA_ARRAY_DESCRIPTOR;
typedef struct CUDA_ARRAY3D_DESCRIPTOR_st {
    size_t Width;
    size_t Height;
    size_t Depth;
    CUarray_format Format;
    unsigned int NumChannels;
    unsigned int Flags;
} CUDA_ARRAY3D_DESCRIPTOR;
#endif
#ifndef __CUDA_RUNTIME_API_H__
typedef struct cudaArray *cudaArray_t;
#endif
#endif
EOF

    local extra_args="-include ${shim_file}"
    if command -v clang >/dev/null 2>&1; then
        local clang_inc
        clang_inc="$(clang -print-resource-dir 2>/dev/null || true)/include"
        if [[ -d "$clang_inc" ]]; then
            extra_args="-isystem ${clang_inc} ${extra_args}"
        fi
    fi
    if [[ -n "${BINDGEN_EXTRA_CLANG_ARGS:-}" ]]; then
        export BINDGEN_EXTRA_CLANG_ARGS="${BINDGEN_EXTRA_CLANG_ARGS} ${extra_args}"
    else
        export BINDGEN_EXTRA_CLANG_ARGS="${extra_args}"
    fi

    cargo build --release -p ezd-desktop-client
}

install_files() {
    log "Installing binary to ${BIN_PATH} and interactive CLI symlink ${CLI_PATH}..."
    install -Dm755 "${SCRIPT_DIR}/target/release/ezd-desktop-client" "$BIN_PATH"
    ln -sf "$BIN_PATH" "$CLI_PATH"

    log "Installing desktop icon and launcher entry..."
    install -Dm644 "${SCRIPT_DIR}/packaging/linux/com.librestatic.ezdisplay.svg" \
        "${ICON_DIR}/${APP_ID}.svg"
    mkdir -p "$APPS_DIR"
    cat > "${APPS_DIR}/${APP_ID}.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=ezdisplay Client
Comment=View or share a low-latency virtual display (Client + Host)
Exec="${BIN_PATH}"
Icon=${APP_ID}
Terminal=false
Categories=Utility;Network;RemoteAccess;
StartupWMClass=${APP_ID}
EOF

    if [[ "$HOST_AUTOSTART" -eq 1 ]]; then
        log "Enabling Host mode autostart (${AUTOSTART_DIR}/ezdisplay-host.desktop)..."
        mkdir -p "$AUTOSTART_DIR"
        cat > "${AUTOSTART_DIR}/ezdisplay-host.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=ezdisplay Host
Comment=Start ezdisplay in Host mode on login
Exec="${BIN_PATH}" --host
Icon=${APP_ID}
Terminal=false
X-GNOME-Autostart-enabled=true
EOF
    fi

    if [[ "$NO_UINPUT" -eq 0 ]] && [[ -f "${SCRIPT_DIR}/packaging/linux/70-ezdisplay-uinput.rules" ]]; then
        log "Installing /dev/uinput udev rule for Host mouse & keyboard injection..."
        if sudo install -Dm644 "${SCRIPT_DIR}/packaging/linux/70-ezdisplay-uinput.rules" \
            /etc/udev/rules.d/70-ezdisplay-uinput.rules; then
            sudo udevadm control --reload || true
            sudo udevadm trigger --name-match=uinput || true
        else
            warn "Could not install /dev/uinput udev rule (you can run it later for Host input)."
        fi
    fi

    if command -v update-desktop-database >/dev/null 2>&1; then
        update-desktop-database "$APPS_DIR" 2>/dev/null || true
    fi
    if command -v kbuildsycoca6 >/dev/null 2>&1; then
        kbuildsycoca6 2>/dev/null || true
    fi
}

install_os_deps
ensure_rust
build_app
install_files

echo ""
log "ezdisplay installed successfully!"
echo "  Run Client/Host UI:  ${BIN_PATH}"
echo "  Interactive CLI:     ${CLI_PATH}  (zero-flag setup & pairing wizard)"
echo "  Start Host directly: ${BIN_PATH} --host"
if [[ ":${PATH}:" != *":${BIN_DIR}:"* ]]; then
    echo "  Note: add ${BIN_DIR} to your PATH to run 'ezdisplay-client' from anywhere."
fi
echo "  To uninstall later:  ./uninstall.sh"
