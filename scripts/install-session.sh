#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN_COMP="$ROOT/target/release/vitra-compositor"
BIN_CLI="$ROOT/target/release/vitrac"

if [[ ! -x "$BIN_COMP" || ! -x "$BIN_CLI" ]]; then
  echo "Building optimized release binaries..."
  cargo build --release --manifest-path "$ROOT/Cargo.toml"
fi

echo "Installing vitra-compositor & vitrac to /usr/local/bin/ and Wayland session to /usr/share/wayland-sessions/..."
sudo install -Dm755 "$BIN_COMP" /usr/local/bin/vitra-compositor
sudo install -Dm755 "$BIN_CLI" /usr/local/bin/vitrac
sudo install -Dm644 "$ROOT/assets/vitra.desktop" /usr/share/wayland-sessions/vitra.desktop
echo "Done! You can now select 'Vitra' from your display manager (SDDM/GDM/greetd) or run 'vitra-compositor' from any TTY."
