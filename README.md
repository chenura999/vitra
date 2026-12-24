# Vitra

[![Version](https://img.shields.io/badge/version-0.3.0-f57729?style=flat-square)](#)
[![Rust](https://img.shields.io/badge/Rust-2024%20Edition-orange?style=flat-square)](#)
[![Wayland](https://img.shields.io/badge/Wayland-Smithay%200.7-34C759?style=flat-square)](#)
[![Tests](https://img.shields.io/badge/tests-29%2F29%20passing-34C759?style=flat-square)](#testing)
[![Contributions Welcome](https://img.shields.io/badge/PRs-welcome-0A84FF?style=flat-square)](#open-for-contributions)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue?style=flat-square)](#license--attribution)

**Vitra** is a standalone, pure-Rust **BSP tiling Wayland compositor** with a built-in **Liquid Glass** optical engine — replacing a full 10-daemon desktop stack (`compositor + shell/bar + wallpaper + color extractor + launcher + notifications + clipboard history + lock screen + idle/DPMS + night light`) inside **one fast, synchronized Rust binary** with **~0% idle CPU**, **sub-millisecond GPU glass**, **zero-copy fullscreen Direct Scanout**, and **zero Qt/QML/JS/Electron bloat**.

![Vitra Liquid Glass Dynamic Island](assets/screenshots/dynamic-island.png)

---

## Screenshots

| Native Liquid Glass Terminal (`0.16 ms` cached GPU blur) | Unified System Settings & Chromatic Auto-Theme |
| :---: | :---: |
| ![Vitra Liquid Glass Terminal](assets/screenshots/liquid-glass-terminal.png) | ![Vitra Settings](assets/screenshots/settings.png) |

| Native `vitra-ui` App (`2.7 MiB` RSS, `0` GPU contexts) + Live Perf HUD |
| :---: |
| ![Vitra UI Calculator and Performance HUD](assets/screenshots/vitra-ui-perf.png) |

---

## Measured Performance Benchmarks

Measured directly on **Intel Core i7-8700 @ 3.20 GHz + NVIDIA GeForce GTX 1060 6 GB** using stripped thin-LTO release binaries (`cargo build --release --workspace`) with a 5K wallpaper automatically capped to `2560×1920` on decode:

| Metric | Measured Result | Notes |
|---|---|---|
| **Idle CPU Usage** | **`0.3%`** (`1` kernel tick / `3.0 s`) | Pure event-driven `calloop` (`epoll`) with exact analytic spring stopping |
| **Liquid Glass GPU (Desktop + Dynamic Island)** | **`0.23 ms`** | Regional capture + scissored 6-level tent mip pyramid (Auto / Full tier) |
| **Liquid Glass GPU (Fullscreen Glass Terminal)** | **`0.16 ms`** | Pre-blurred static wallpaper mip cache — **0 blur passes per keystroke** |
| **Hardware Cursor / Fullscreen Games (DRM)** | **`0.00 ms` GPU** | Hardware DRM cursor plane + Zero-Copy Direct Scanout + Auto VRR |
| **Hardware Night Light (DRM CRTC Gamma)** | **`0.00 ms` GPU** | Hardware CRTC Gamma LUT (`2700K–6500K`), works during Direct Scanout |
| **Compositor + Full Shell Resident RAM** | **`133.1 MiB` RSS** | Includes EGL/NVIDIA driver + `2560×1920` wallpaper + full shell + XDG icon atlas |
| **Native `vitra-ui` App (`vitra-calc`)** | **`2.7 MiB` RSS · `1` thread** | **`0` GPU contexts**, **`518 KB`** binary — shares compositor's Liquid Glass renderer |
| **Release Binary Sizes (LTO + stripped)** | **`14 MB`** compositor · **`483 KB`** `vitrac` | Single binary replaces 10+ external desktop daemons |

Reproduce anytime inside Vitra with:
```bash
vitrac bench
vitrac status
```

---

## Key Features

### One Synchronized Liquid Glass System
- **Authentic Optical Liquid Glass (`vitra-glass`):** Continuous superellipse SDF (`want = r × 1.35, p = lerp(2.0, 2.83)`), dual-bevel refraction, RGB chromatic dispersion, specular rims, area-preserving droplet squash-and-stretch physics, and two-pass optical lenses adapted from [`MasterKPG/rust-glass`](https://github.com/MasterKPG/rust-glass).
- **100% Unified Corner Geometry:** Every Wayland/XWayland window (`ROUNDED_WINDOW_FRAG`), translucent app backdrop (`AppGlassElement`), shell panel, and `vitra-ui` surface shares the **exact same superellipse curve** and concentric inner corner formula driven live by `window_corner_radius`.
- **Built-in Chromatic Wallpaper Engine (No `matugen`/`pywal`):** Extracts dominant vibrant Dark & Light accents + perceived luminance from any wallpaper in `< 0.5 ms` in pure Rust and synchronizes every button, toggle, slider, active tab, Dynamic Island badge, `vitra-ui` app, and terminal cursor live in one frame.
- **Native Liquid Glass Dynamic Island (`Mod + I` / click / drag down):** Interactive top-center Liquid Glass hub with magnetic cursor pull, refractive pointer glow, seamless capsule-to-hub corner morphing (never squared), live MPRIS music visualizer & `Prev / Play-Pause / Next` controls, transient notification Live Activities, scroll-to-volume, and one-click Quick Actions (`Apps`, `Clip`, `Term`, `Settings`, `Lock`).
- **Configurable Motion Feel (`Settings → Appearance`):** Switch live between **`Bloom`** (origin-bloom morphing), **`Vitra`** (elastic liquid bounce), **`Subtle`** (critically damped micro-glide), and **`Off`** (instant).
- **Synchronized Native Liquid Glass Terminal:** Auto-generates clean `alpha = 0.0` configs for `foot` and `kitty` synced with Dark/Light + active wallpaper accent, backed by Vitra's cached `0.16 ms` static wallpaper blur pyramid.

### Daily-Driver Tiling WM & Built-in Utilities (Zero Daemon Sprawl)
- **BSP / Dwindle Tiling Engine (`vitra-layout`):** Dynamic Hyprland-style workspaces (`[1] → [1, 2] → [1, 2, 4]`), floating windows (`Mod + V`/`W`), smooth `Mod + Left-Drag` move & `Mod + Right-Drag` resize, `F11`/`Mod + F` fullscreen, Scratchpad drawer (`Mod + S`), and 3-finger touchpad workspace swipe.
- **Built-in Liquid Glass Clipboard History (`Mod + Shift + V`):** Captures Wayland clipboard text natively inside `SelectionHandler` (24-item deduplicated ring buffer) — zero `cliphist` daemon required.
- **Native System Settings (`Mod + ,`):** 8-tab Liquid Glass panel (*Appearance, Wallpaper Gallery, Layout, Input, Display & Power, Top Bar, Network & Sound, System*) with live apply and one-click persistence to `~/.config/vitra/vitra.toml`.
- **App Launcher (`Mod + Space`), Control Center (`Mod + C`), Notification Toasts, PAM Lock Screen (`Mod + Shift + L`), Live Perf HUD (`Mod + P`), & Context Menu.**
- **Shared Native UI Runtime (`vitra-ui`):** Compositor-hosted declarative Liquid Glass app runtime (e.g. `vitra-calc` in the launcher) — ~2.7 MiB RSS, 1 thread, 0 GPU contexts, and automatic theme/accent/corner synchronization.

### Bare-Metal DRM/KMS, Multi-Monitor & Gaming Stack
- **Multi-Monitor DRM/KMS + Live `udev` Hotplug:** Per-monitor `[[output]]` configuration (`mode = "WxH@Hz"`, fractional `scale`, `x`/`y`, `vrr`), smart high-Hz default mode selection, and zero-restart monitor attach/detach.
- **Zero-Copy Direct Scanout + Auto VRR + NVIDIA Explicit Sync:** Hardware DRM cursor plane, automatic FreeSync/G-Sync (`on_demand` / `on` / `off`), `zwp_linux_dmabuf_v1` v4 GPU feedback, and kernel-eventfd `wp_linux_drm_syncobj_manager_v1`.
- **Hardware Night Light & Idle Power Management:** Zero-GPU-cost DRM CRTC Gamma LUT (`2700K–6500K`), idle auto-lock, and hardware DRM DPMS display sleep respecting `zwp_idle_inhibit_v1`.
- **Native XWayland (`X11Wm`) & Pure-Rust Glass Prism Cursor:** System `/usr/bin/Xwayland` integration for Steam/Wine/Proton/X11 apps + anti-aliased resizable (`18–48px`) hardware cursor plane.

---

## Architecture (5 Clean Crates)

| Crate | Role |
|---|---|
| [`crates/vitra-glass`](crates/vitra-glass) | Standalone GLES 3.2 Liquid Glass optical renderer, cached static backdrop blur pyramid, batched `UiRenderer` (`fontdue` + XDG RGBA icon atlas), exact spring/droplet physics, `AnimationStyle`, and reusable Liquid Glass widgets |
| [`crates/vitra-layout`](crates/vitra-layout) | Zero-dependency pure-Rust BSP/dwindle tiling engine (9 dynamic workspaces, floating, fullscreen, Scratchpad) |
| [`crates/vitra-ui`](crates/vitra-ui) | Shared zero-GPU-context native Liquid Glass UI protocol, client SDK, and reference `vitra-calc` app (~2.7 MiB RSS) |
| [`crates/vitra-shell`](crates/vitra-shell) | Native Liquid Glass desktop shell: Dynamic Island, dynamic workspace slider, App Launcher, Clipboard History, 8-tab Settings + Wallpaper Gallery, Control Center, Notification Toasts, PAM Lock Screen, Perf HUD, and `HostedUiManager` |
| [`crates/vitra-compositor`](crates/vitra-compositor) | Smithay 0.7 Wayland compositor (`winit` nested + bare-metal `DrmCompositor`), live `udev` hotplug, HW gamma Night Light & DPMS, native `XWayland`/`X11Wm`, `libinput` tuning, custom `[[bind]]`, `inotify` hot-reload, D-Bus (`zbus`), and `vitrac` IPC CLI |

---

## Supported Wayland & System Protocols

- **Graphics & Display:** `wl_compositor`, `wl_shm`, `zwp_linux_dmabuf_v1` v4 (`DmabufFeedback`), `wp_linux_drm_syncobj_manager_v1` (kernel eventfd explicit sync), `wp_viewporter`, `wp_fractional_scale_manager_v1`, multi-output DRM/KMS + VRR + hotplug + DPMS + HW Gamma LUT
- **Shell, Layers & Security:** `xdg-shell` (toplevels, fullscreen, maximize, `PopupManager` grabs/unconstraining), `xdg-decoration` (SSD), `xdg_activation_v1`, `zwlr_layer_shell_v1`, `ext-session-lock-v1`, `org_kde_kwin_blur_manager`
- **Clipboard, Input & Gaming:** `wl_seat`, `wl_data_device`, `zwp_primary_selection_device_manager_v1`, `zwlr_data_control_v1`, `ext_data_control_v1`, `zwp_keyboard_shortcuts_inhibit_v1`, `zwp_idle_inhibit_v1`, `zwp_pointer_gestures_v1`, `wp_cursor_shape_manager_v1`, `zwp_relative_pointer_manager_v1`, `zwp_pointer_constraints_v1`
- **Capture & X11:** `zwlr_screencopy_manager_v1` v3 (`grim` / `slurp` / `vitrac screenshot`), native Smithay `XWayland` + `X11Wm`
- **Desktop Services:** Event-driven `zbus` D-Bus (`org.freedesktop.Notifications` + MPRIS media control), PipeWire (`wpctl`), NetworkManager (`nmcli`), BlueZ (`bluetoothctl`), `dbus-update-activation-environment`

---

## Quick Start

### Dependencies (Arch Linux)
```bash
sudo pacman -S rust wayland libxkbcommon seatd libinput mesa pipewire-pulse xorg-xwayland foot
```

### Build & Run
```bash
# Build stripped LTO release binaries (`vitra-compositor`, `vitrac`, `vitra-calc`)
cargo build --release --workspace

# 1. Run safely nested inside an existing Wayland desktop (default Mod = Alt)
./target/release/vitra-compositor --spawn

# 2. Run bare-metal on a Linux TTY (Ctrl+Alt+F3, default Mod = Super)
./scripts/vitra-tty.sh

# 3. Install system-wide + /usr/share/wayland-sessions/vitra.desktop
./scripts/install-session.sh
```

---

## Keybindings

*(Default modifier: `Alt` in nested mode, `Super` on bare-metal TTY — override with `--mod super|alt`, or define custom `[[bind]]` rules in `vitra.toml`)*

| Shortcut | Action |
|---|---|
| `Mod + I` (or click / drag-down center pill) | Toggle **Liquid Glass Dynamic Island** (Live Media + Quick Actions) |
| `Mod + Space` | Toggle Liquid Glass App Launcher (with XDG icons + `vitra-calc`) |
| `Mod + Shift + V` | Toggle built-in **Liquid Glass Clipboard History** |
| `Mod + ,` | Toggle **Vitra Settings** (8 tabs, Wallpaper Gallery, Animation Style, Input, Display) |
| `Mod + C` | Toggle Liquid Glass Control Center |
| `Mod + Enter` / `Mod + T` | Spawn synchronized Liquid Glass terminal (`foot` / `kitty`) |
| `Mod + Q` | Close focused window |
| `Mod + F` / `F11` | Toggle fullscreen (Direct Scanout + Auto VRR) |
| `Mod + V` / `Mod + W` | Toggle floating (`Mod + Left-Drag` move, `Mod + Right-Drag` resize) |
| `Mod + S` / `Mod + Shift + S` | Toggle Scratchpad drawer / send focused window to Scratchpad |
| `Mod + 1..9` / `Mod + Shift + 1..9` | Switch workspace / move window (also `Ctrl + Mod + Left/Right`, 3-finger swipe, or drag top-left pill) |
| `Mod + H/J/K/L` (or Arrow keys) | Focus directional neighbor (`+ Shift` swaps windows) |
| `Mod + -` / `Mod + =` | Shrink / grow BSP split ratio |
| `Mod + P` | Toggle live Liquid Glass Performance & Frametime HUD |
| `Mod + Shift + L` | Lock session (built-in PAM Liquid Glass Lock Screen) |
| `Mod + G` / `Mod + Ctrl + 1/2/3` | Toggle Optical Lens Card / switch `REGULAR`, `CLEAR`, `THICK` |
| `Mod + N` | Push demo Liquid Glass notification + Dynamic Island Live Activity |
| `Mod + Shift + R` | Hot-reload `~/.config/vitra/vitra.toml` |
| `Mod + Shift + E` | Open Power & Session Sheet |
| `Right-Click` (empty desktop) | Open Liquid Glass Desktop Context Menu |
| `XF86AudioRaise/Lower/Mute` | Live PipeWire volume + Liquid Glass OSD |
| `Ctrl + Alt + F1..F7` | Switch Linux VTs cleanly (bare-metal DRM) |
| `Mod + Esc` | Quit Vitra cleanly |

---

## Configuration (`~/.config/vitra/vitra.toml`)

Vitra auto-generates `~/.config/vitra/vitra.toml` on first launch and hot-reloads edits immediately via Linux `inotify`:

```toml
[general]
terminal = "foot"
# wallpaper = "~/Pictures/Wallpapers/sunset.png"
cursor_size = 24
xwayland = true
exec_once = []

[layout]
gap_inner = 10
gap_outer = 14
default_ratio = 0.5
animate_windows = true

[glass]
quality = "auto"                # "auto" | "full" | "reduced" | "low"
theme = "dark"                  # "dark" | "light" | "auto" | "system"
frost = 0.5                     # 0.0 (crystal clear) .. 1.0 (heavy frost)
window_corner_radius = 16.0     # Unified superellipse curve across windows & shell
auto_theme_from_wallpaper = true
animation_style = "bloom"       # "bloom" | "vitra" | "subtle" | "off"
app_blur = true

[input]
mouse_sensitivity = 0.0         # -1.0 .. 1.0
mouse_flat_accel = false        # true = raw Flat profile for FPS gaming
tap_to_click = true
natural_scroll = true
repeat_rate = 35
repeat_delay = 300
xkb_layout = ""

[display]
night_light = false
night_light_temp = 4200         # 2700..6500K (0.00ms hardware CRTC gamma LUT)
idle_lock_secs = 0              # 0 = off
idle_dpms_secs = 0              # 0 = off

# Optional per-monitor rules
# [[output]]
# name = "DP-1"
# mode = "2560x1440@144"
# scale = 1.25
# vrr = "on_demand"             # "on_demand" | "on" | "off"

# Optional custom keybinds
# [[bind]]
# mods = ["super"]
# key = "b"
# action = "spawn"
# arg = "firefox"
```

---

## `vitrac` IPC CLI

```bash
vitrac status                              # Workspaces, accent, GPU ms, RSS, Night Light, clipboard count
vitrac bench                               # Live FPS / P99 / Glass GPU / RAM benchmark table
vitrac nightlight on|off|3800              # Live hardware CRTC Night Light (2700K..6500K)
vitrac dispatch island                     # Toggle Liquid Glass Dynamic Island
vitrac dispatch clipboard                  # Toggle built-in Clipboard History
vitrac dispatch settings_display           # Open Settings -> Display & Power (also settings_wallpaper)
vitrac dispatch workspace 2                # Switch workspace
vitrac dispatch fullscreen                 # Toggle fullscreen
vitrac glass quality full                  # auto | full | reduced | low
vitrac glass frost 0.35                    # Live glass frost (0.0..1.0)
vitrac wallpaper ~/Pictures/sunset.png     # Live hot-swap wallpaper & chromatic accent
vitrac notify "Build Done" "All 29 tests pass"
vitrac screenshot ~/Pictures/vitra.png     # Crisp off-thread PNG screenshot
vitrac reload                              # Hot-reload vitra.toml
```

---

## Testing

```bash
cargo test --workspace
```

---

## Roadmap & Future Plans

- **Native Screen Sharing & Privacy Rules:** DMA-BUF screencopy + built-in PipeWire ScreenCast portal with a Liquid Glass picker overlay and per-window `block_screencast = true` privacy shielding (for OBS, Discord, and browsers).
- **Ultra-Low-Latency Gaming Protocols:** `wp_tearing_control_v1` (opt-in async page flips) and `wp_content_type_v1` (automatic game/video Direct Scanout & VRR hints).
- **Input Methods & Accessibility:** `zwp_text_input_v3` (fcitx5 / ibus / CJK & emoji pickers) and tablet/touch polish.
- **Per-Monitor Independent Workspaces & Overview Mode:** Independent workspace sets per physical display plus a Liquid Glass Workspace Overview / Expo view.
- **More Zero-Overhead `vitra-ui` Micro-Tools:** Native Liquid Glass Color Picker, Audio Mixer, Quick Notes, and System Monitor sharing the compositor's renderer at ~2–3 MiB RSS each.

---

## Open for Contributions

**Vitra is proudly open for contributions!** Whether you want to optimize GLES shaders, implement a Wayland protocol in Smithay, design new `vitra-ui` micro-apps, refine animations, or report bare-metal GPU/hardware edge cases, your PRs and issues are very welcome.

### How to Contribute
1. **Fork & clone** the repository, then run `cargo test --workspace` to verify your toolchain.
2. **Keep performance first:** Aim for **0% idle CPU**, zero per-frame heap allocations in render hot paths, and minimal dependency bloat.
3. **Stay clean & modular:** Keep shader/widget primitives in `vitra-glass`, tiling logic in `vitra-layout`, UI components in `vitra-shell` / `vitra-ui`, and Wayland/DRM plumbing in `vitra-compositor`.
4. **Open a Pull Request** with a concise description, test coverage (`cargo test --workspace`), and screenshots for visual changes.

Good first areas to jump into:
- New `vitra-ui` micro-apps (Color Picker, Audio Mixer, Quick Notes, Pomodoro timer)
- Additional Wayland protocols (`wp_tearing_control_v1`, `wp_content_type_v1`, `zwp_text_input_v3`)
- Multi-GPU / AMD / Intel / NVIDIA bare-metal DRM testing & bug reports
- Packaging (AUR `PKGBUILD`, Nix flake, Void/Fedora specs)

---

## License & Attribution

Dual-licensed under **MIT OR Apache-2.0** ([LICENSE-MIT](LICENSE-MIT), [LICENSE-APACHE](LICENSE-APACHE)).

Liquid Glass optical shaders and spring/droplet physics incorporate adapted work from [`MasterKPG/rust-glass`](https://github.com/MasterKPG/rust-glass) (MIT OR Apache-2.0, Copyright 2026 Mohammad Amara) — see [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
