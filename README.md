# Vitra

[![Version](https://img.shields.io/badge/version-0.3.0-0A84FF?style=flat-square)](#)
[![Rust](https://img.shields.io/badge/Rust-2024%20Edition-orange?style=flat-square)](#)
[![Wayland](https://img.shields.io/badge/Wayland-Smithay%200.7-34C759?style=flat-square)](#)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue?style=flat-square)](#license--attribution)

**Vitra** is a standalone, pure-Rust **BSP tiling Wayland compositor** with built-in **Liquid Glass** optical widgets — engineered for **0% idle CPU**, **sub-millisecond GPU glass rendering**, **zero-copy fullscreen gaming**, and **zero Qt/QML/JS bloat**.

![Vitra Liquid Glass Desktop](assets/screenshot.png)

---

## Why Vitra?

Most Linux "glass" setups glue a C++ compositor to a separate Qt/QML/JS shell process (e.g., Quickshell / AGS / Waybar), costing 80–250 MB of RAM, GC pauses, IPC lag, and approximate blur hacks across process boundaries.

**Vitra unifies the compositor, BSP tiling engine, and Liquid Glass UI inside a single pure-Rust GLES 3.2 pipeline:**

- **0% Idle CPU:** Pure event-driven `calloop` (`epoll`) with exact analytic spring stopping envelopes — sleeps completely when nothing is animating.
- **0.00 ms Glass GPU During Typing, Video & Gaming:** Regional backdrop capture (only ~8–11% of the screen captured, never full-screen blur), hollow focus-ring damage culling, scissored 6-level tent mip pyramid, adaptive mip skipping, single `GlStateGuard`, once-baked procedural wallpaper, and non-blocking async GPU luminance compute probes.
- **Zero-Redraw Hardware Cursor, Direct Scanout & Auto VRR:** Powered by Smithay's `DrmCompositor` — mouse motion runs on the DRM hardware cursor plane (**0.00 ms GPU**), fullscreen apps/games bypass GL compositing via **Zero-Copy Direct Scanout**, and VRR (FreeSync / G-Sync) toggles automatically on supported monitors.
- **Authentic Liquid Glass Physics (`vitra-glass`):** Exact analytic damped harmonic oscillator springs, 3-spring area-preserving velocity squash-and-stretch droplets, rubber-band overscroll, RGB chromatic dispersion, and two-pass optical refraction ported from [`MasterKPG/rust-glass`](https://github.com/MasterKPG/rust-glass).

---

## Architecture (4 Clean Crates)

| Crate | Role |
|---|---|
| [`crates/vitra-glass`](crates/vitra-glass) | Standalone GLES 3.2 Liquid Glass optical renderer, batched `UiRenderer` (`fontdue` glyph atlas), exact spring/droplet physics, and reusable Liquid Glass widget kit (`LiquidToggle`, `LiquidButton`, `PressEffect`, `LiquidTextEdit`, `LiquidScrollArea`, `LiquidMenu`, `LiquidDialog`, `LiquidOsd`) |
| [`crates/vitra-layout`](crates/vitra-layout) | Zero-dependency pure-Rust BSP/dwindle tiling engine (9 dynamic workspaces, floating windows, fullscreen, Scratchpad drawer) |
| [`crates/vitra-shell`](crates/vitra-shell) | Minimal Liquid Glass shell: Top Bar (dynamic `[1] -> [1, 2] -> [1, 2, 4]` workspace slider, prominent Time + active window/media pill, PipeWire volume slider), App Launcher, Control Center, Notification Toasts, Built-in Lock Screen, Live Performance/Frametime HUD, Context Menu, Session Sheet & OSD |
| [`crates/vitra-compositor`](crates/vitra-compositor) | Smithay 0.7 Wayland compositor (`winit` nested + multi-monitor bare-metal `DrmCompositor`), native `XWayland` + `X11Wm`, `wlr-layer-shell`, `ext-session-lock-v1`, kernel-eventfd NVIDIA explicit sync, v4 DMA-BUF feedback, `vitra.toml` hot-reload (`inotify`), `wlr-screencopy`, D-Bus (`zbus`), and `vitrac` IPC CLI |

---

## Supported Wayland & System Protocols

- **Core Graphics & Multi-Monitor:** `wl_compositor`, `wl_shm`, `zwp_linux_dmabuf_v1` v4 (explicit GPU `DmabufFeedback`), `wp_linux_drm_syncobj_manager_v1` (kernel-eventfd `DrmSyncPointBlocker` NVIDIA explicit sync), `wp_viewporter`, `wp_fractional_scale_manager_v1`, multi-output DRM/KMS + auto VRR
- **Shell, Layers & Lock:** `xdg-shell` (toplevels, fullscreen, maximize, full `PopupManager` grabs & output unconstraining), `xdg-decoration` (server-side mode), `xdg_activation_v1`, `zwlr_layer_shell_v1` (Background/Bottom/Top/Overlay), `ext-session-lock-v1` (external lockers + built-in PAM Liquid Glass Lock Screen)
- **Native XWayland (`X11Wm`):** Built-in Smithay `XWayland` + `X11Wm` using system `/usr/bin/Xwayland` — runs Wine/Proton games, Steam, and X11/Electron apps out of the box with fullscreen Direct Scanout & VRR
- **Native App Liquid Glass:** `org_kde_kwin_blur_manager` — translucent apps (`foot`, `kitty`, Qt/KDE) automatically receive real `vitra-glass` optical refraction behind their windows
- **Input & Gaming:** `wl_seat`, `wl_data_device` (clipboard/DnD), `zwp_primary_selection_device_manager_v1`, `wp_cursor_shape_manager_v1` + client surface/hidden cursors, `zwp_relative_pointer_manager_v1`, `zwp_pointer_constraints_v1`
- **Capture:** `zwlr_screencopy_manager_v1` v3 (`grim` / `slurp`), built-in `vitrac screenshot`
- **Desktop Services:** Event-driven `zbus` D-Bus (`org.freedesktop.Notifications` + MPRIS media control), PipeWire (`wpctl`), NetworkManager (`nmcli`), BlueZ (`bluetoothctl`)

---

## Quick Start

### Dependencies (Arch Linux)
```bash
sudo pacman -S rust wayland libxkbcommon seatd libinput mesa pipewire-pulse xorg-xwayland
```

### Build & Run
```bash
# Build stripped LTO release binaries (`vitra-compositor` + `vitrac`)
cargo build --release

# 1. Run safely nested inside your existing Wayland desktop (default Mod = Alt)
./target/release/vitra-compositor --spawn

# 2. Run bare-metal on a real Linux TTY (Ctrl+Alt+F3, default Mod = Super)
./scripts/vitra-tty.sh

# 3. Install system-wide + /usr/share/wayland-sessions/vitra.desktop
./scripts/install-session.sh
```

---

## Keybindings

*(Default modifier: `Alt` in nested mode, `Super` on bare-metal TTY — override with `--mod super|alt`)*

| Shortcut | Action |
|---|---|
| `Mod + Space` | Toggle Liquid Glass App Launcher (`Left`/`Right`/`Ctrl+U`/`Ctrl+W` + scroll) |
| `Mod + C` | Toggle Liquid Glass Control Center (draggable `LiquidToggle`s, Volume, Frost, MPRIS) |
| `Mod + Enter` | Spawn terminal (`foot` / `kitty`) |
| `Mod + Q` | Close focused window |
| `Mod + F` | Toggle fullscreen (engages Direct Scanout + auto VRR) |
| `Mod + V` | Toggle floating mode (`Mod + Left-Drag` moves floating windows) |
| `Mod + S` / `Mod + Shift + S` | Toggle Scratchpad drawer / send focused window to Scratchpad |
| `Mod + 1..9` / `Mod + Shift + 1..9` | Switch workspace / move focused window (or drag/scroll the dynamic top-left Liquid Glass workspace slider!) |
| `Mod + H/J/K/L` (or Arrow keys) | Focus directional neighbor (`+ Shift` swaps windows) |
| `Mod + -` / `Mod + =` | Shrink / grow BSP split ratio |
| `Mod + P` | Toggle live Liquid Glass Performance & Frametime HUD (FPS, P99, Glass GPU, RAM, sparkline) |
| `Mod + Shift + L` | Lock session with built-in Liquid Glass Lock Screen (async PAM auth) |
| `Mod + G` / `Mod + Ctrl + 1/2/3` | Toggle draggable Optical Lens Card / switch `REGULAR`, `CLEAR`, `THICK` |
| `Mod + N` | Push demo Liquid Glass notification toast |
| `Mod + Shift + R` | Hot-reload `~/.config/vitra/vitra.toml` |
| `Mod + Shift + E` | Open Liquid Glass Power & Session Sheet (`Cancel` / `Quit Vitra` / `Suspend` / `Reboot`) |
| `Right-Click` (empty desktop) | Open Liquid Glass Desktop Context Menu |
| `XF86AudioRaise/Lower/Mute` | Live PipeWire volume adjustment + floating Liquid Glass OSD |
| `Ctrl + Alt + F1..F7` | Switch Linux VTs cleanly (bare-metal DRM) |
| `Mod + Esc` | Quit Vitra cleanly |

---

## Configuration (`~/.config/vitra/vitra.toml`)

Vitra auto-generates `~/.config/vitra/vitra.toml` on first launch and hot-reloads changes instantaneously via Linux `inotify`:

```toml
[general]
terminal = "foot"
# wallpaper = "~/Pictures/wallpaper.png"
xwayland = true
exec_once = []

[layout]
gap_inner = 10
gap_outer = 14
inset_top = 52
inset_bottom = 14
default_ratio = 0.5
animate_windows = true

[glass]
quality = "auto"        # "auto" | "full" | "reduced" | "low"
frost = 0.5             # 0.0 (crystal clear) .. 1.0 (heavy frost)
app_blur = true
app_blur_radius = 10.0

[[window_rule]]
app_id = "foot"
glass_blur = true

[[window_rule]]
app_id = "pavucontrol"
floating = true
```

---

## `vitrac` IPC CLI

Vitra exposes a zero-overhead Unix domain socket at `$XDG_RUNTIME_DIR/vitra-$WAYLAND_DISPLAY.sock` (automatically exported as `VITRA_IPC_SOCK` inside Vitra sessions):

```bash
vitrac status                              # Workspaces, GPU ms, RSS RAM, XWayland, outputs
vitrac bench                               # Crisp live FPS / P99 / GPU / RAM benchmark report
vitrac perf                                # Toggle Liquid Glass Live Performance HUD
vitrac lock                                # Lock session with built-in Liquid Glass Lock Screen
vitrac windows                             # JSON list of all Wayland & XWayland windows
vitrac dispatch workspace 2                # Switch workspace
vitrac dispatch fullscreen                 # Toggle fullscreen
vitrac dispatch scratchpad                 # Toggle scratchpad drawer
vitrac glass quality full                  # Force Full / Reduced / Low / Auto glass quality
vitrac glass frost 0.35                    # Live-adjust glass frost (0.0..1.0)
vitrac wallpaper ~/Pictures/tahoe.png      # Live hot-swap wallpaper (omit to reset procedural)
vitrac notify "Build Done" "All 19 tests pass"
vitrac screenshot ~/Pictures/vitra.png     # Crisp off-thread PNG screenshot
vitrac reload                              # Reload vitra.toml
```

---

## Testing

```bash
cargo test --workspace
```

## License & Attribution

Dual-licensed under **MIT OR Apache-2.0** ([LICENSE-MIT](LICENSE-MIT), [LICENSE-APACHE](LICENSE-APACHE)).

Liquid Glass optical shaders and spring/droplet physics incorporate adapted work from [`MasterKPG/rust-glass`](https://github.com/MasterKPG/rust-glass) (MIT OR Apache-2.0, Copyright 2026 Mohammad Amara) — see [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
