# Vitra — Architecture & Implementation Plan

## Context (Carried Over from Initial Research)
- **Goal:** Build a Rust Wayland compositor + built-in Liquid Glass desktop shell modeled on **iOS 26 / macOS 26 (Tahoe) Liquid Glass** using the optical shader pipeline from [`MasterKPG/rust-glass`](https://github.com/MasterKPG/rust-glass) (`glass.wgsl`, `blur.wgsl`, `stats.wgsl`, `shape.wgsl`).
- **Target Machine:** Arch Linux, `rustc 1.100.1`, NVIDIA GeForce GTX 1060 6GB (Vulkan + DRM/KMS + explicit sync), currently running Hyprland `0.57.2` + Caelestia/Quickshell.
- **Dev Workflow:** Develop and test safely **nested inside Hyprland** (Smithay `winit` backend) before testing on a real TTY (`Ctrl+Alt+F3`).

## Core Architecture (Apple `WindowServer` Equivalent in Rust)
1. **Compositor Core (`smithay`):** DRM/KMS, `libinput`, `xkbcommon`, Wayland protocols (`xdg-shell`, `linux-dmabuf`, `explicit-sync` for Nvidia, `xwayland` for Steam/games, `direct_scanout` for fullscreen gaming).
2. **GPU / Liquid Glass Pipeline:**
   - **Option A (Fastest / Proven):** Keep Smithay's `GlesRenderer` (battle-tested Nvidia DMA-BUF + explicit sync) and translate/port `rust-glass`'s 5 WGSL shaders (`~800` LOC) to GLES 3.2 via `naga`.
   - **Option B (Pure `wgpu`/Vulkan):** Custom Smithay renderer importing client `DMA-BUF`s as `VkImage` → `wgpu::Texture` so `rust-glass`'s `Renderer` runs directly on the live desktop framebuffer.
3. **Built-in Liquid Glass Shell UI:** Top bar, dock, control center, app launcher, notifications, and window chrome rendered in the compositor's own pass over the live framebuffer (`CABackdropLayer` equivalent).
4. **System Plumbing:** `zbus` (D-Bus: notifications, MPRIS, NetworkManager, BlueZ, power-profiles, system tray), `pipewire-rs` (audio), `xdg-desktop-portal`.

## Locked-In Architecture & Performance Contract
- **Selected Pipeline:** **Option A (`GlesRenderer` + GLES 3.2 `vitra-glass` crate)** paired with a **staged build** (Phase 0 standalone `vitra-glass` crate + minimal nested `smithay` PoC inside Hyprland → Phase 1+ integration into a full daily-driver compositor base).
- **Non-Negotiable Performance Standards (No Quickshell/Qt/JS Bloat):**
  1. **Single-process native Rust:** Shell UI renders inside the compositor's own GPU pass — zero IPC hops, zero JS/QML/Electron runtime, targeting **~50–80 MB RSS**.
  2. **Event-driven, 0% idle CPU:** Zero unconditional render loops. Only repaint on Wayland client commit, input events, active spring animations, or explicit timer ticks.
  3. **Zero per-frame heap allocations** in hot render & damage paths (pre-allocated scratch buffers, persistent GPU UBO/SSBO/FBO pools).
  4. **Fast optical glass (< 2 ms GPU budget on GTX 1060):**
     - Regional backdrop capture (only copy/downsample behind active glass panels, never full-screen Gaussian passes).
     - 6-level tent-filter mip pyramid + 4-tap bicubic sampling (`blur.wgsl` → GLES 3.2) so any blur radius costs 1–2 texture taps.
     - Half-resolution interior optimization for large blurred panels + full-res rim/refraction strip.
     - Async GPU luminance stats (`stats` compute shader) with zero CPU/GPU pipeline stalls.
     - Built-in GPU frame timing + adaptive quality fallback (`Full` → `Reduced` → `Low`) if a frame exceeds budget.
  5. **Direct scanout ready:** Fullscreen apps/games bypass compositing and glass passes completely.

## Workspace Layout (Standalone 4-Crate Architecture)
- `crates/vitra-glass`: Standalone GLES 3.2 Liquid Glass optical renderer + single-draw-call GPU shape & glyph atlas renderer (ported from `MasterKPG/rust-glass` MIT/Apache-2.0 shaders: `glass`, `blur`, `stats`, `shape`). Zero-allocation hot loop, regional capture, 6-mip tent blur pyramid, async luminance stats, GPU timer queries.
- `crates/vitra-layout`: Pure-Rust Hyprland-style BSP/Dwindle tiling layout engine + workspaces (`1..=9`), floating overrides, gaps, directional focus, and spring-animated window transitions (zero Wayland/GL dependencies, 100% unit-testable).
- `crates/vitra-shell`: Built-in Liquid Glass desktop shell UI (top menu bar with morphing workspace pills, live clock, active window title, status/GPU badge, liquid-merging bottom dock, interactive lens card, and later Control Center + App Launcher).
- `crates/vitra-compositor`: Thin Smithay 0.7 Wayland compositor wiring `vitra-glass`, `vitra-layout`, and `vitra-shell` to `winit` (nested dev) and later DRM/KMS + `libseat` + `libinput` + `explicit-sync` + `direct_scanout` (following Smithay's MIT `anvil` patterns) + `xwayland-satellite` for X11/Steam.

## Phased Roadmap
- **Phase 0 — Architecture Spike & Nested PoC:** Run a nested Wayland compositor inside Hyprland, spawn a real terminal window (e.g., `foot`/`kitty`), and render a live Liquid Glass panel over it with real-time refraction, dispersion, rim lighting, and adaptive contrast.
- **Phase 1 — Liquid Glass Top Bar & Workspaces:** Built-in Liquid Glass menu bar with morphing workspace pills, clock, active window title, and PipeWire volume slider.
- **Phase 2 — Control Center, Dock & App Launcher:** Spring-animated overlays and liquid-merging dock icons.
- **Phase 3 — Notifications, Tray & Portals:** `zbus` D-Bus services (`org.freedesktop.Notifications`, SNI tray, MPRIS, NetworkManager/BlueZ).
- **Phase 4 — Daily-Driver Polish (TTY / DRM / Nvidia):** Explicit sync, `direct_scanout` for fullscreen gaming, XWayland, multi-monitor, and power management.
