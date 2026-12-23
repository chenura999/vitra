#!/usr/bin/env bash
# Launch Vitra bare-metal on a real Linux TTY (e.g. Ctrl+Alt+F3).
# Always switch back to Hyprland safely with Ctrl+Alt+F1 or Ctrl+Alt+F2,
# or quit Vitra cleanly with Super+Esc.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BIN="$SCRIPT_DIR/../target/release/vitra-compositor"

if [ ! -x "$BIN" ]; then
    echo "Release binary not found at $BIN — building first..."
    cargo build --manifest-path "$SCRIPT_DIR/../Cargo.toml" --release
fi

export XDG_SESSION_TYPE=wayland
export XDG_CURRENT_DESKTOP=Vitra
export RUST_LOG="${RUST_LOG:-info,smithay=warn}"

echo "Starting Vitra bare-metal DRM/KMS (logging to /tmp/vitra-tty.log)..."
exec "$BIN" --backend drm --mod super --spawn --xwayland "$@" 2>&1 | tee /tmp/vitra-tty.log
