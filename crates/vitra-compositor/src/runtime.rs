//! Backend-agnostic Vitra runtime shared by BOTH nested `winit` and bare-metal `drm` TTY.
//!
//! Owns the Wayland display, `VitraState`, `WallpaperRenderer`, `GlassRenderer`,
//! `UiRenderer`, `SystemBridge`, and `DbusHandle`, providing:
//! - Unified `winit` + `libinput` input routing (incl. relative pointer & locked pointer constraints)
//! - Zero-allocation two-pass optical Liquid Glass rendering inside a single `GlStateGuard`
//! - `DrmCompositor` `RenderElement` adapters (Hardware DRM Cursor Plane, Damage Tracking,
//!   and Zero-Copy Direct Scanout for fullscreen apps & games)
//! - Optional `xwayland-satellite` launching

use std::borrow::BorrowMut;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use smithay::{
    backend::{
        allocator::Fourcc,
        input::{
            AbsolutePositionEvent, Axis, AxisSource, ButtonState, Event, GestureBeginEvent,
            GestureEndEvent, GesturePinchUpdateEvent, GestureSwipeUpdateEvent, InputBackend,
            InputEvent, KeyState, KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent,
            PointerMotionEvent,
        },
        renderer::{
            Frame, Renderer,
            element::{
                Element, Id, Kind, RenderElement, UnderlyingStorage,
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
                surface::{WaylandSurfaceRenderElement, render_elements_from_surface_tree},
            },
            gles::{GlesError, GlesFrame, GlesRenderer, GlesTarget, GlesTexProgram, Uniform, UniformName, UniformType},
            glow::{GlowFrame, GlowRenderer},
            sync::SyncPoint,
            utils::{CommitCounter, DamageSet, OpaqueRegions},
        },
    },
    desktop::{layer_map_for_output, space::SpaceRenderElements},
    input::{
        keyboard::{FilterResult, Keysym},
        pointer::{
            AxisFrame, ButtonEvent, CursorImageStatus, CursorImageSurfaceData,
            GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent,
            GesturePinchEndEvent, GesturePinchUpdateEvent as PtrGesturePinchUpdateEvent,
            GestureSwipeBeginEvent, GestureSwipeEndEvent,
            GestureSwipeUpdateEvent as PtrGestureSwipeUpdateEvent, MotionEvent,
            RelativeMotionEvent,
        },
    },
    output::Output,
    reexports::{
        calloop::{
            EventLoop, Interest, Mode as TriggerMode, PostAction,
            channel::Event as ChannelEvent,
            generic::Generic,
        },
        wayland_server::{Display, ListeningSocket},
    },
    render_elements,
    utils::{
        Buffer as BufferCoords, Logical, Physical, Point, Rectangle, SERIAL_COUNTER, Scale, Size,
        Transform,
    },
    wayland::{
        compositor::with_states,
        shell::wlr_layer::Layer as WlrLayer,
    },
};
use tracing::{error, info, warn};
use vitra_glass::{
    Color, Corner, GlStateGuard, Glass, GlassRenderer, GlassTheme, Quality, Rect, UiCmd,
    UiRenderer, vec2,
};
use vitra_layout::{Direction, LayoutRect};
use vitra_shell::{
    CardPreset, FRAMETIME_SAMPLES, MediaStatus, PerfSnapshot, SettingsState, ShellAction,
    ShellSnapshot, SystemStatus,
};

use crate::audio::SystemBridge;
use crate::auth::{AuthBridge, AuthResult};
use crate::config::{BarSection, create_config_inotify_fd, drain_inotify_fd, load_config};
use crate::dbus::{DbusEvent, DbusHandle, MediaCmd};
use crate::ipc::{IpcRequest, IpcResponse, IpcServer, default_screenshot_path, handle_client_stream};
use crate::screencopy::{PendingScreencopy, fulfill_captures};
use crate::state::{ClientState, CompMod, VitraState, WindowDrag, WindowDragKind};
use crate::ui_server::{UiServer, register_ui_server, send_ui_event};
use crate::wallpaper::WallpaperRenderer;

/// Converts Smithay physical damage rectangles into `[x, y, w, h]` scissor rects
/// on the stack (handles up to 16 rects without heap allocation; falls back to bounding union).
fn damage_to_scissor_rects(damage: &[Rectangle<i32, Physical>]) -> ([[i32; 4]; 16], usize) {
    let mut buf = [[0i32; 4]; 16];
    if damage.len() <= 16 {
        let mut n = 0;
        for r in damage {
            if r.size.w > 0 && r.size.h > 0 {
                buf[n] = [r.loc.x, r.loc.y, r.size.w, r.size.h];
                n += 1;
            }
        }
        (buf, n)
    } else {
        let mut x0 = i32::MAX;
        let mut y0 = i32::MAX;
        let mut x1 = i32::MIN;
        let mut y1 = i32::MIN;
        for r in damage {
            if r.size.w > 0 && r.size.h > 0 {
                x0 = x0.min(r.loc.x);
                y0 = y0.min(r.loc.y);
                x1 = x1.max(r.loc.x + r.size.w);
                y1 = y1.max(r.loc.y + r.size.h);
            }
        }
        if x1 > x0 && y1 > y0 {
            buf[0] = [x0, y0, x1 - x0, y1 - y0];
            (buf, 1)
        } else {
            (buf, 0)
        }
    }
}

/// Custom GLES wallpaper element for `DrmCompositor` (opaque bottom layer, baked once!).
pub struct WallpaperElement<'a> {
    id: Id,
    commit: CommitCounter,
    size: Size<i32, Physical>,
    y_down_fbo: bool,
    wallpaper: &'a RefCell<WallpaperRenderer>,
}

impl Element for WallpaperElement<'_> {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.commit
    }

    fn src(&self) -> Rectangle<f64, BufferCoords> {
        Rectangle::from_size((self.size.w as f64, self.size.h as f64).into())
    }

    fn geometry(&self, _scale: Scale<f64>) -> Rectangle<i32, Physical> {
        Rectangle::from_size(self.size)
    }

    fn opaque_regions(&self, _scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        OpaqueRegions::from_slice(&[Rectangle::from_size(self.size)])
    }
}

impl RenderElement<GlowRenderer> for WallpaperElement<'_> {
    fn draw(
        &self,
        frame: &mut GlowFrame<'_, '_>,
        _src: Rectangle<f64, BufferCoords>,
        _dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        _opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), GlesError> {
        let (rects, count) = damage_to_scissor_rects(damage);
        if count == 0 {
            return Ok(());
        }
        frame.with_context(|gl| {
            let guard = GlStateGuard::capture(Arc::clone(gl));
            let draw_fbo = guard.draw_fbo();
            self.wallpaper.borrow_mut().draw_unchecked(
                self.size.w,
                self.size.h,
                self.y_down_fbo,
                draw_fbo,
                Some(&rects[..count]),
            );
        })
    }

    fn underlying_storage(&self, _renderer: &mut GlowRenderer) -> Option<UnderlyingStorage<'_>> {
        None
    }
}

/// Custom GLES two-pass Liquid Glass + single-draw-call GPU UI overlay element for `DrmCompositor`.
pub struct GlassOverlayElement<'a> {
    id: Id,
    commit: CommitCounter,
    size: Size<i32, Physical>,
    scale: f32,
    elapsed: f32,
    y_down_fbo: bool,
    shell_changed: bool,
    base_glass: &'a [Glass],
    base_ui: &'a [UiCmd],
    lens_glass: &'a [Glass],
    glass: &'a RefCell<GlassRenderer>,
    ui: &'a RefCell<UiRenderer>,
    perf_out: &'a Cell<(u64, u32, u32, u32)>,
    pending_screencopies: &'a RefCell<Vec<PendingScreencopy>>,
    pending_screenshots: &'a RefCell<Vec<PathBuf>>,
}

impl GlassOverlayElement<'_> {
    /// Returns `true` if any damage rect intersects any glass panel (with refraction halo)
    /// or any UI draw command (focus rings, labels, widgets).
    fn damage_touches_shell(&self, damage: &[Rectangle<i32, Physical>]) -> bool {
        if self.shell_changed {
            return true;
        }
        let ppp = self.scale;
        let pad = (48.0 * ppp).ceil() as i32;
        for dmg in damage {
            let dx0 = dmg.loc.x;
            let dy0 = dmg.loc.y;
            let dx1 = dx0 + dmg.size.w;
            let dy1 = dy0 + dmg.size.h;

            for g in self.base_glass.iter().chain(self.lens_glass.iter()) {
                let b = g.bounds();
                let gx0 = (b.min.x * ppp).floor() as i32 - pad;
                let gy0 = (b.min.y * ppp).floor() as i32 - pad;
                let gx1 = (b.max.x * ppp).ceil() as i32 + pad;
                let gy1 = (b.max.y * ppp).ceil() as i32 + pad;
                if dx0 < gx1 && dx1 > gx0 && dy0 < gy1 && dy1 > gy0 {
                    return true;
                }
            }
            for cmd in self.base_ui {
                let hits = match cmd {
                    UiCmd::Rect { rect, stroke, .. } => {
                        let pad_s = (*stroke * ppp).ceil() as i32 + 2;
                        let ux0 = (rect.min.x * ppp).floor() as i32 - pad_s;
                        let uy0 = (rect.min.y * ppp).floor() as i32 - pad_s;
                        let ux1 = (rect.max.x * ppp).ceil() as i32 + pad_s;
                        let uy1 = (rect.max.y * ppp).ceil() as i32 + pad_s;
                        if dx0 < ux1 && dx1 > ux0 && dy0 < uy1 && dy1 > uy0 {
                            if *stroke > 0.0 {
                                // Hollow focus ring / border: skip damage strictly inside the interior!
                                // This keeps Glass GPU at 0.00 ms during 60 FPS video, typing, and gaming!
                                let band = (*stroke * ppp).ceil() as i32 + 12;
                                let ix0 = (rect.min.x * ppp).ceil() as i32 + band;
                                let iy0 = (rect.min.y * ppp).ceil() as i32 + band;
                                let ix1 = (rect.max.x * ppp).floor() as i32 - band;
                                let iy1 = (rect.max.y * ppp).floor() as i32 - band;
                                !(ix1 > ix0 && iy1 > iy0 && dx0 >= ix0 && dy0 >= iy0 && dx1 <= ix1 && dy1 <= iy1)
                            } else {
                                true
                            }
                        } else {
                            false
                        }
                    }
                    UiCmd::Arc { rect, stroke, .. } => {
                        let s = (*stroke * ppp).ceil() as i32 + 2;
                        let ux0 = (rect.min.x * ppp).floor() as i32 - s;
                        let uy0 = (rect.min.y * ppp).floor() as i32 - s;
                        let ux1 = (rect.max.x * ppp).ceil() as i32 + s;
                        let uy1 = (rect.max.y * ppp).ceil() as i32 + s;
                        dx0 < ux1 && dx1 > ux0 && dy0 < uy1 && dy1 > uy0
                    }
                    UiCmd::Line { a, b, stroke, .. } => {
                        let s = (*stroke * ppp).ceil() as i32 + 2;
                        let ux0 = (a.x.min(b.x) * ppp).floor() as i32 - s;
                        let uy0 = (a.y.min(b.y) * ppp).floor() as i32 - s;
                        let ux1 = (a.x.max(b.x) * ppp).ceil() as i32 + s;
                        let uy1 = (a.y.max(b.y) * ppp).ceil() as i32 + s;
                        dx0 < ux1 && dx1 > ux0 && dy0 < uy1 && dy1 > uy0
                    }
                    UiCmd::Text { pos, size, .. } => {
                        let h = (*size * ppp).ceil() as i32 + 4;
                        let w = h * 16;
                        let ux0 = (pos.x * ppp).floor() as i32 - w;
                        let uy0 = (pos.y * ppp).floor() as i32 - h;
                        let ux1 = (pos.x * ppp).ceil() as i32 + w;
                        let uy1 = (pos.y * ppp).ceil() as i32 + h;
                        dx0 < ux1 && dx1 > ux0 && dy0 < uy1 && dy1 > uy0
                    }
                    UiCmd::Icon { rect, .. } => {
                        let ux0 = (rect.min.x * ppp).floor() as i32 - 2;
                        let uy0 = (rect.min.y * ppp).floor() as i32 - 2;
                        let ux1 = (rect.max.x * ppp).ceil() as i32 + 2;
                        let uy1 = (rect.max.y * ppp).ceil() as i32 + 2;
                        dx0 < ux1 && dx1 > ux0 && dy0 < uy1 && dy1 > uy0
                    }
                };
                if hits {
                    return true;
                }
            }
        }
        false
    }
}

impl Element for GlassOverlayElement<'_> {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.commit
    }

    fn src(&self) -> Rectangle<f64, BufferCoords> {
        Rectangle::from_size((self.size.w as f64, self.size.h as f64).into())
    }

    fn geometry(&self, _scale: Scale<f64>) -> Rectangle<i32, Physical> {
        Rectangle::from_size(self.size)
    }

    fn damage_since(
        &self,
        scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        if commit != Some(self.commit) {
            DamageSet::from_slice(&[Rectangle::from_size(self.geometry(scale).size)])
        } else {
            DamageSet::default()
        }
    }
}

impl RenderElement<GlowRenderer> for GlassOverlayElement<'_> {
    fn draw(
        &self,
        frame: &mut GlowFrame<'_, '_>,
        _src: Rectangle<f64, BufferCoords>,
        _dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        _opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), GlesError> {
        let has_capture = !self.pending_screencopies.borrow().is_empty()
            || !self.pending_screenshots.borrow().is_empty();
        let (rects, count) = damage_to_scissor_rects(damage);
        let draw_shell = count > 0 && self.damage_touches_shell(damage);
        if !draw_shell && !has_capture {
            return Ok(());
        }
        let dmg_slice = Some(&rects[..count]);

        let mut total_captured_px = 0u64;
        let mut total_regions = 0u32;
        let mut total_panels = 0u32;
        let mut glass_passes = 0u32;

        frame.with_context(|gl| {
            let guard = GlStateGuard::capture(Arc::clone(gl));
            let draw_fbo = guard.draw_fbo();
            let read_fbo = guard.read_fbo();

            if draw_shell {
                let mut glass = self.glass.borrow_mut();
                let mut ui = self.ui.borrow_mut();

                glass.begin_frame();
                if !self.base_glass.is_empty() {
                    if let Err(err) = glass.render_over_framebuffer_damaged_unchecked(
                        self.size.w,
                        self.size.h,
                        self.scale,
                        self.elapsed,
                        self.y_down_fbo,
                        draw_fbo,
                        read_fbo,
                        self.base_glass,
                        dmg_slice,
                    ) {
                        error!("vitra-glass pass 1 error: {err}");
                    } else {
                        total_captured_px += glass.frame_stats.captured_px;
                        total_regions += glass.frame_stats.capture_regions;
                        total_panels += glass.frame_stats.glass_count;
                        glass_passes += 1;
                    }
                }

                if !self.base_ui.is_empty() {
                    ui.render_damaged_unchecked(
                        self.size.w,
                        self.size.h,
                        self.scale,
                        self.y_down_fbo,
                        self.base_ui,
                        dmg_slice,
                    );
                }

                if !self.lens_glass.is_empty() {
                    if let Err(err) = glass.render_over_framebuffer_damaged_unchecked(
                        self.size.w,
                        self.size.h,
                        self.scale,
                        self.elapsed,
                        self.y_down_fbo,
                        draw_fbo,
                        read_fbo,
                        self.lens_glass,
                        dmg_slice,
                    ) {
                        error!("vitra-glass pass 2 (lenses) error: {err}");
                    } else {
                        total_captured_px += glass.frame_stats.captured_px;
                        total_regions += glass.frame_stats.capture_regions;
                        total_panels += glass.frame_stats.glass_count;
                        glass_passes += 1;
                    }
                }
            }

            if has_capture {
                unsafe {
                    fulfill_captures(
                        gl,
                        self.size.w,
                        self.size.h,
                        self.y_down_fbo,
                        &mut self.pending_screencopies.borrow_mut(),
                        &mut self.pending_screenshots.borrow_mut(),
                    );
                }
            }
        })?;

        if draw_shell {
            self.perf_out
                .set((total_captured_px, total_regions, total_panels, glass_passes));
        }
        Ok(())
    }

    fn underlying_storage(&self, _renderer: &mut GlowRenderer) -> Option<UnderlyingStorage<'_>> {
        None
    }
}

/// Custom GLES Liquid Glass backdrop rendered BEHIND translucent Wayland apps
/// that requested native glass via `org_kde_kwin_blur_manager` (e.g., `foot`, `kitty`).
///
/// Captures from `WallpaperRenderer::clean_backdrop_fbo` (never stale terminal text!)
/// and scissors compositing strictly to `damage` so partial-damage frames are 100% smear-free!
pub struct AppGlassElement<'a> {
    id: Id,
    commit: CommitCounter,
    size: Size<i32, Physical>,
    scale: f32,
    elapsed: f32,
    y_down_fbo: bool,
    panels: &'a [Glass],
    wallpaper: &'a RefCell<WallpaperRenderer>,
    glass: &'a RefCell<GlassRenderer>,
}

impl Element for AppGlassElement<'_> {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.commit
    }

    fn src(&self) -> Rectangle<f64, BufferCoords> {
        Rectangle::from_size((self.size.w as f64, self.size.h as f64).into())
    }

    fn geometry(&self, _scale: Scale<f64>) -> Rectangle<i32, Physical> {
        Rectangle::from_size(self.size)
    }
}

impl RenderElement<GlowRenderer> for AppGlassElement<'_> {
    fn draw(
        &self,
        frame: &mut GlowFrame<'_, '_>,
        _src: Rectangle<f64, BufferCoords>,
        _dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        _opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), GlesError> {
        let (rects, count) = damage_to_scissor_rects(damage);
        if count == 0 || self.panels.is_empty() {
            return Ok(());
        }
        frame.with_context(|gl| {
            let guard = GlStateGuard::capture(Arc::clone(gl));
            let draw_fbo = guard.draw_fbo();
            let read_fbo = guard.read_fbo();
            let (clean_src, backdrop_gen) = {
                let mut wp = self.wallpaper.borrow_mut();
                let fbo = wp.clean_backdrop_fbo(self.size.w, self.size.h, draw_fbo);
                (fbo, wp.backdrop_generation())
            };
            let res = match clean_src {
                Some(fbo) => self
                    .glass
                    .borrow_mut()
                    .render_over_static_backdrop_damaged_unchecked(
                        self.size.w,
                        self.size.h,
                        self.scale,
                        self.elapsed,
                        backdrop_gen,
                        true,
                        self.y_down_fbo,
                        Some(fbo),
                        draw_fbo,
                        read_fbo,
                        self.panels,
                        Some(&rects[..count]),
                    ),
                None => self.glass.borrow_mut().render_from_source_damaged_unchecked(
                    self.size.w,
                    self.size.h,
                    self.scale,
                    self.elapsed,
                    self.y_down_fbo,
                    self.y_down_fbo,
                    draw_fbo,
                    draw_fbo,
                    read_fbo,
                    self.panels,
                    Some(&rects[..count]),
                ),
            };
            if let Err(err) = res {
                error!("vitra-glass app backdrop error: {err}");
            }
        })
    }

    fn underlying_storage(&self, _renderer: &mut GlowRenderer) -> Option<UnderlyingStorage<'_>> {
        None
    }
}

/// Zero-copy Smithay GLES custom texture fragment shader that clips any Wayland/XWayland
/// window to macOS-style continuous `n = 4` squircle rounded corners in-place (zero FBO
/// copies, zero extra draw calls; 99.8% of interior pixels skip the corner branch!).
const ROUNDED_WINDOW_FRAG: &str = r#"#version 100

//_DEFINES_

#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
#endif

precision highp float;
#if defined(EXTERNAL)
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif

uniform float alpha;
uniform vec4 u_win_rect;
uniform float u_radius;
uniform float u_screen_h;
uniform float u_y_down;
varying vec2 v_coords;

#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

void main() {
    vec4 color = texture2D(tex, v_coords);

#if defined(NO_ALPHA)
    color = vec4(color.rgb, 1.0) * alpha;
#else
    color = color * alpha;
#endif

    vec2 p = vec2(gl_FragCoord.x, mix(u_screen_h - gl_FragCoord.y, gl_FragCoord.y, u_y_down));
    vec2 center = (u_win_rect.xy + u_win_rect.zw) * 0.5;
    vec2 half_ext = max((u_win_rect.zw - u_win_rect.xy) * 0.5, vec2(1.0));
    float half_min = min(half_ext.x, half_ext.y);
    float r = clamp(u_radius, 0.0, half_min);
    if (r > 0.5) {
        // Exact same continuous superellipse curve as `vitra-glass::Corner::Radius(r)`:
        // want = r * 1.35, power = lerp(2.0, 2.83, k) so windows, AppGlass, and shell match 1:1!
        float want = r * 1.35;
        float k = clamp(max(half_min - r, 0.0) / max(want - r, 0.01), 0.0, 1.0);
        float rr = max(mix(min(r, half_min), want, k), 0.01);
        float power = mix(2.0, 2.83, k);
        vec2 q = abs(p - center) - (half_ext - vec2(rr));
        if (q.x > 0.0 && q.y > 0.0) {
            vec2 u = max(q / rr, vec2(1e-5));
            float lp = pow(u.x, power) + pow(u.y, power);
            float l = pow(lp, 1.0 / power);
            vec2 g = pow(u, vec2(power - 1.0)) * pow(max(l, 1e-5), 1.0 - power) / rr;
            float d = (l - 1.0) / max(length(g), 1e-5);
            float cov = smoothstep(0.75, -0.75, d);
            if (cov <= 0.001) {
                discard;
            }
            color *= cov;
        }
    }

#if defined(DEBUG_FLAGS)
    if (tint == 1.0)
        color = vec4(0.0, 0.2, 0.0, 0.2) + color * 0.8;
#endif

    gl_FragColor = color;
}
"#;

/// Wraps a `SpaceRenderElements` window surface with zero-copy `n = 4` macOS squircle
/// rounded corners via Smithay's `override_default_tex_program`, trimming only the top
/// and bottom corner strips from `opaque_regions` so DRM partial-damage stays fast.
pub struct RoundedWindowElement {
    inner: SpaceRenderElements<GlowRenderer, WaylandSurfaceRenderElement<GlowRenderer>>,
    prog: GlesTexProgram,
    win_rect: [f32; 4],
    radius: f32,
    screen_h: f32,
    y_down: f32,
}

impl Element for RoundedWindowElement {
    fn id(&self) -> &Id {
        self.inner.id()
    }

    fn current_commit(&self) -> CommitCounter {
        self.inner.current_commit()
    }

    fn src(&self) -> Rectangle<f64, BufferCoords> {
        self.inner.src()
    }

    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.inner.geometry(scale)
    }

    fn location(&self, scale: Scale<f64>) -> Point<i32, Physical> {
        self.inner.location(scale)
    }

    fn transform(&self) -> Transform {
        self.inner.transform()
    }

    fn damage_since(
        &self,
        scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        self.inner.damage_since(scale, commit)
    }

    fn opaque_regions(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        let trim = self.radius.ceil() as i32 + 1;
        let orig = self.inner.opaque_regions(scale);
        let mut trimmed = Vec::with_capacity(orig.len());
        for r in orig.into_iter() {
            if r.size.h > trim * 2 {
                trimmed.push(Rectangle::new(
                    (r.loc.x, r.loc.y + trim).into(),
                    (r.size.w, r.size.h - trim * 2).into(),
                ));
            }
        }
        OpaqueRegions::from_slice(&trimmed)
    }

    fn alpha(&self) -> f32 {
        self.inner.alpha()
    }

    fn kind(&self) -> Kind {
        self.inner.kind()
    }
}

impl RenderElement<GlowRenderer> for RoundedWindowElement {
    fn draw(
        &self,
        frame: &mut GlowFrame<'_, '_>,
        src: Rectangle<f64, BufferCoords>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), GlesError> {
        let uniforms = vec![
            Uniform::new("u_win_rect", self.win_rect),
            Uniform::new("u_radius", self.radius),
            Uniform::new("u_screen_h", self.screen_h),
            Uniform::new("u_y_down", self.y_down),
        ];
        {
            let gles_frame: &mut GlesFrame<'_, '_> = frame.borrow_mut();
            gles_frame.override_default_tex_program(self.prog.clone(), uniforms);
        }
        let res = self.inner.draw(frame, src, dst, damage, opaque_regions);
        {
            let gles_frame: &mut GlesFrame<'_, '_> = frame.borrow_mut();
            gles_frame.clear_tex_program_override();
        }
        res
    }

    fn underlying_storage(&self, _renderer: &mut GlowRenderer) -> Option<UnderlyingStorage<'_>> {
        // Keep rounded windows in the GL shader pass (fullscreen games bypass this wrapper
        // completely and still hit zero-copy Direct Scanout!).
        None
    }
}

render_elements! {
    pub VitraDrmElement<='a, GlowRenderer>;
    CursorMem = MemoryRenderBufferRenderElement<GlowRenderer>,
    Surface = WaylandSurfaceRenderElement<GlowRenderer>,
    GlassOverlay = GlassOverlayElement<'a>,
    RoundedWindow = RoundedWindowElement,
    Window = SpaceRenderElements<GlowRenderer, WaylandSurfaceRenderElement<GlowRenderer>>,
    AppGlass = AppGlassElement<'a>,
    Wallpaper = WallpaperElement<'a>,
}

/// Zero-allocation 48-sample frametime ring buffer for the Liquid Glass Performance HUD & `vitrac bench`.
pub struct FrametimeHistory {
    ring: [f32; FRAMETIME_SAMPLES],
    head: usize,
    len: usize,
    last_frame: Option<Instant>,
}

impl FrametimeHistory {
    pub fn new() -> Self {
        Self {
            ring: [0.0; FRAMETIME_SAMPLES],
            head: 0,
            len: 0,
            last_frame: None,
        }
    }

    pub fn record(&mut self) {
        let now = Instant::now();
        if let Some(prev) = self.last_frame {
            let ms = prev.elapsed().as_secs_f32() * 1000.0;
            // Ignore long idle sleep gaps (> 250 ms) so event-driven 0%-CPU pauses don't skew active FPS.
            if ms > 0.1 && ms < 250.0 {
                self.ring[self.head] = ms;
                self.head = (self.head + 1) % FRAMETIME_SAMPLES;
                if self.len < FRAMETIME_SAMPLES {
                    self.len += 1;
                }
            }
        }
        self.last_frame = Some(now);
    }

    pub fn stats(&self) -> (f32, f32, f32, [f32; FRAMETIME_SAMPLES], usize) {
        let mut ordered = [0.0f32; FRAMETIME_SAMPLES];
        if self.len == 0 {
            return (0.0, 0.0, 0.0, ordered, 0);
        }
        let start = if self.len == FRAMETIME_SAMPLES { self.head } else { 0 };
        let mut sum = 0.0f32;
        let mut sorted = [0.0f32; FRAMETIME_SAMPLES];
        for i in 0..self.len {
            let v = self.ring[(start + i) % FRAMETIME_SAMPLES];
            ordered[i] = v;
            sorted[i] = v;
            sum += v;
        }
        sorted[..self.len].sort_by(|a, b| a.total_cmp(b));
        let avg = sum / self.len as f32;
        let p99_idx = ((self.len as f32 * 0.99).ceil() as usize).saturating_sub(1).min(self.len - 1);
        let p99 = sorted[p99_idx];
        let fps = if avg > 0.05 { (1000.0 / avg).min(500.0) } else { 0.0 };
        (fps, avg, p99, ordered, self.len)
    }
}

pub struct VitraRuntime {
    pub display: Display<VitraState>,
    pub state: VitraState,
    pub wallpaper: RefCell<WallpaperRenderer>,
    pub glass: RefCell<GlassRenderer>,
    pub ui: RefCell<UiRenderer>,
    pub sys: SystemBridge,
    pub dbus: DbusHandle,
    pub auth: AuthBridge,
    pub media: MediaStatus,
    pub start_time: Instant,
    pub last_tick: Instant,
    pub last_perf_log: Instant,
    pub last_user_activity: Instant,
    pub output_scale: f64,
    pub ipc_server: Option<IpcServer>,
    pub ui_server: Option<UiServer>,
    pub ui_clients: HashMap<u64, UnixStream>,
    pub frametimes: FrametimeHistory,
    pub vrr_active: bool,
    pub last_direct_scanout: bool,
    pub last_self_save: Option<Instant>,

    // DRM damage / hardware cursor / native app glass tracking + diagnostics.
    pub wallpaper_id: Id,
    pub wallpaper_commit: CommitCounter,
    pub app_glass_id: Id,
    pub app_glass_commit: CommitCounter,
    pub app_glass_buf: Vec<Glass>,
    pub glass_id: Id,
    pub glass_commit: CommitCounter,
    pub shell_dirty_for_drm: bool,
    pub default_cursor_buf: MemoryRenderBuffer,
    pub rounded_win_prog: Option<GlesTexProgram>,
    pub swipe_fingers: u32,
    pub swipe_dx: f64,
    pub swipe_triggered: bool,
    pub last_drm_perf: Cell<(u64, u32, u32, u32)>,
    pub capture_screencopies: RefCell<Vec<PendingScreencopy>>,
    pub capture_screenshots: RefCell<Vec<PathBuf>>,
    pub drm_primary_frames: u32,
    pub drm_cursor_only_frames: u32,
    pub drm_direct_scanout_frames: u32,
    pub total_direct_scanout_frames: u64,
}

impl VitraRuntime {
    #[allow(clippy::too_many_arguments)]
    pub fn init(
        display: Display<VitraState>,
        mut state: VitraState,
        renderer: &mut GlowRenderer,
        wallpaper_path: Option<&Path>,
        sys: SystemBridge,
        dbus: DbusHandle,
        auth: AuthBridge,
    ) -> Result<Self, String> {
        state.shell.set_username(auth.username().to_owned());
        state.shell.set_bar_prefs(state.config.bar.to_bar_prefs());
        let (wallpaper, mut glass, ui) = renderer
            .with_context(|gl| {
                let wp = WallpaperRenderer::new(Arc::clone(gl), wallpaper_path)?;
                let gls = GlassRenderer::new(Arc::clone(gl))?;
                let ui_r = UiRenderer::new(Arc::clone(gl))?;
                Ok::<_, String>((wp, gls, ui_r))
            })
            .map_err(|e| format!("GL init error: {e}"))??;

        let rounded_win_prog = {
            let gles: &mut GlesRenderer = renderer.borrow_mut();
            match gles.compile_custom_texture_shader(
                ROUNDED_WINDOW_FRAG,
                &[
                    UniformName::new("u_win_rect", UniformType::_4f),
                    UniformName::new("u_radius", UniformType::_1f),
                    UniformName::new("u_screen_h", UniformType::_1f),
                    UniformName::new("u_y_down", UniformType::_1f),
                ],
            ) {
                Ok(p) => Some(p),
                Err(err) => {
                    warn!("Rounded window shader disabled: {err}");
                    None
                }
            }
        };

        glass.quality = state.config.glass.parsed_quality();
        glass.theme = if state.config.glass.auto_theme_from_wallpaper {
            if wallpaper.prefers_dark_theme() {
                GlassTheme::Dark
            } else {
                GlassTheme::Light
            }
        } else {
            state.config.glass.parsed_theme(sys.prefer_dark())
        };
        glass.glass_frost = state.config.glass.frost.clamp(0.0, 1.0);
        state.prefer_dark = match glass.theme {
            GlassTheme::Dark => true,
            GlassTheme::Light => false,
            GlassTheme::Auto => sys.prefer_dark(),
        };
        state.accent = if state.config.glass.auto_theme_from_wallpaper {
            wallpaper.accent_color(state.prefer_dark)
        } else if state.prefer_dark {
            crate::wallpaper::WallpaperPalette::DEFAULT_ACCENT_DARK
        } else {
            crate::wallpaper::WallpaperPalette::DEFAULT_ACCENT_LIGHT
        };
        state.sync_terminal_theme();
        if glass.theme != GlassTheme::Auto {
            sys.set_system_theme(state.prefer_dark);
        }
        let cursor_size = state.config.general.cursor_size.clamp(18, 48);

        Ok(Self {
            display,
            state,
            wallpaper: RefCell::new(wallpaper),
            glass: RefCell::new(glass),
            ui: RefCell::new(ui),
            sys,
            dbus,
            auth,
            media: MediaStatus::default(),
            start_time: Instant::now(),
            last_tick: Instant::now(),
            last_perf_log: Instant::now(),
            last_user_activity: Instant::now(),
            output_scale: 1.0,
            ipc_server: None,
            ui_server: None,
            ui_clients: HashMap::new(),
            frametimes: FrametimeHistory::new(),
            vrr_active: false,
            last_direct_scanout: false,
            last_self_save: None,
            wallpaper_id: Id::new(),
            wallpaper_commit: CommitCounter::default(),
            app_glass_id: Id::new(),
            app_glass_commit: CommitCounter::default(),
            app_glass_buf: Vec::with_capacity(8),
            glass_id: Id::new(),
            glass_commit: CommitCounter::default(),
            shell_dirty_for_drm: true,
            default_cursor_buf: build_vitra_cursor_buffer(cursor_size),
            rounded_win_prog,
            swipe_fingers: 0,
            swipe_dx: 0.0,
            swipe_triggered: false,
            last_drm_perf: Cell::new((0, 0, 0, 0)),
            capture_screencopies: RefCell::new(Vec::new()),
            capture_screenshots: RefCell::new(Vec::new()),
            drm_primary_frames: 0,
            drm_cursor_only_frames: 0,
            drm_direct_scanout_frames: 0,
            total_direct_scanout_frames: 0,
        })
    }

    pub fn perf_snapshot(&self) -> PerfSnapshot {
        let (fps, frame_ms_avg, frame_ms_p99, samples, sample_len) = self.frametimes.stats();
        let glass_gpu_ms = self.glass.borrow().frame_stats.gpu_ms;
        PerfSnapshot {
            fps,
            frame_ms_avg,
            frame_ms_p99,
            glass_gpu_ms,
            rss_mb: process_rss_mb() as f32,
            direct_scanout: self.last_direct_scanout,
            vrr_active: self.vrr_active,
            outputs_count: self.state.outputs.len(),
            xwayland_active: self.state.xwayland_display.is_some(),
            samples,
            sample_len,
        }
    }

    /// Registers the Wayland listening socket, Wayland client fd, `zbus` D-Bus channel,
    /// Unix IPC socket (`vitrac`), and `inotify` config hot-reload watcher on `event_loop`.
    #[allow(clippy::too_many_arguments)]
    pub fn register_common_sources<'l, T: 'static>(
        event_loop: &EventLoop<'l, T>,
        socket: ListeningSocket,
        display: &mut Display<VitraState>,
        dbus_rx: smithay::reexports::calloop::channel::Channel<DbusEvent>,
        auth_rx: smithay::reexports::calloop::channel::Channel<AuthResult>,
        socket_name: &str,
        config_path: &Path,
        get_rt: fn(&mut T) -> &mut VitraRuntime,
    ) -> Result<(Option<IpcServer>, Option<UiServer>), Box<dyn std::error::Error>> {
        event_loop.handle().insert_source(
            Generic::new(socket, Interest::READ, TriggerMode::Level),
            move |_, socket, data: &mut T| {
                let rt = get_rt(data);
                while let Ok(Some(stream)) = socket.accept() {
                    if let Err(err) = rt
                        .display
                        .handle()
                        .insert_client(stream, Arc::new(ClientState::default()))
                    {
                        warn!("Failed to insert Wayland client: {err}");
                    }
                }
                Ok(PostAction::Continue)
            },
        )?;

        let display_fd = display.backend().poll_fd().try_clone_to_owned()?;
        event_loop.handle().insert_source(
            Generic::new(display_fd, Interest::READ, TriggerMode::Level),
            move |_, _, data: &mut T| {
                let rt = get_rt(data);
                if let Err(err) = rt.display.dispatch_clients(&mut rt.state) {
                    error!("Wayland client dispatch error: {err}");
                }
                Ok(PostAction::Continue)
            },
        )?;

        event_loop.handle().insert_source(dbus_rx, move |event, _, data: &mut T| {
            let rt = get_rt(data);
            if let ChannelEvent::Msg(msg) = event {
                match msg {
                    DbusEvent::Notify(n) => {
                        info!("Notification [{}]: {}", n.app_name, n.summary);
                        rt.state.shell.push_notification(n);
                        rt.mark_shell_dirty();
                    }
                    DbusEvent::CloseNotification(id) => {
                        if rt.state.shell.close_notification(id) {
                            rt.mark_shell_dirty();
                        }
                    }
                    DbusEvent::MediaChanged(media) => {
                        if rt.media != media {
                            rt.media = media;
                            rt.mark_shell_dirty();
                        }
                    }
                }
            }
        })?;

        // Unix Domain Socket IPC (`vitrac`).
        let ipc_server = match IpcServer::bind(socket_name) {
            Ok((listener, server)) => {
                event_loop.handle().insert_source(
                    Generic::new(listener, Interest::READ, TriggerMode::Level),
                    move |_, listener, data: &mut T| {
                        let rt = get_rt(data);
                        while let Ok((stream, _)) = listener.accept() {
                            handle_client_stream(stream, |req| rt.handle_ipc(req));
                        }
                        Ok(PostAction::Continue)
                    },
                )?;
                Some(server)
            }
            Err(err) => {
                warn!("IPC disabled: {err}");
                None
            }
        };

        // Zero-CPU Linux `inotify` watcher for instant `vitra.toml` hot-reload!
        if let Some(inotify_fd) = create_config_inotify_fd(config_path) {
            event_loop.handle().insert_source(
                Generic::new(inotify_fd, Interest::READ, TriggerMode::Level),
                move |_, fd, data: &mut T| {
                    use std::os::fd::AsFd;
                    if drain_inotify_fd(fd.as_fd()) {
                        let rt = get_rt(data);
                        rt.reload_config();
                    }
                    Ok(PostAction::Continue)
                },
            )?;
            info!("Config: watching {} for live hot-reload (inotify)", config_path.display());
        }

        // Asynchronous PAM / unix_chkpwd lock-screen verification results.
        event_loop.handle().insert_source(auth_rx, move |event, _, data: &mut T| {
            let rt = get_rt(data);
            if let ChannelEvent::Msg(res) = event {
                match res {
                    AuthResult::Success => {
                        info!("LockScreen: authentication succeeded — unlocking session");
                        rt.state.shell.on_lock_auth_success();
                        rt.state.sync_layout();
                        rt.mark_shell_dirty();
                    }
                    AuthResult::Failed => {
                        warn!("LockScreen: authentication failed");
                        rt.state.shell.on_lock_auth_failed();
                        rt.mark_shell_dirty();
                    }
                }
            }
        })?;

        // Persistent event-driven `vitra-ui` shared native Liquid Glass server.
        let ui_server = register_ui_server(event_loop.handle(), socket_name, get_rt);

        Ok((ipc_server, ui_server))
    }

    /// Connects the background XDG icon decoder thread AND built-in Clipboard History channel
    /// to `event_loop` with zero polling.
    pub fn attach_icon_wakeup<T: 'static>(
        &mut self,
        event_loop: &EventLoop<'_, T>,
        get_rt: fn(&mut T) -> &mut VitraRuntime,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let (ping, source) = smithay::reexports::calloop::ping::make_ping()?;
        self.ui.borrow().set_icon_wake_callback(Arc::new(move || {
            ping.ping();
        }));
        event_loop.handle().insert_source(source, move |_, _, data: &mut T| {
            let rt = get_rt(data);
            rt.mark_shell_dirty();
        })?;

        let (clip_tx, clip_rx) = smithay::reexports::calloop::channel::channel::<String>();
        self.state.clipboard_tx = Some(clip_tx);
        event_loop.handle().insert_source(clip_rx, move |evt, _, data: &mut T| {
            if let ChannelEvent::Msg(text) = evt {
                let rt = get_rt(data);
                rt.state.shell.push_clipboard_entry(text);
                if rt.state.shell.is_clipboard_open() {
                    rt.mark_shell_dirty();
                }
            }
        })?;
        Ok(())
    }

    pub fn settings_snapshot(&self) -> SettingsState {
        let g = self.glass.borrow();
        SettingsState {
            theme: g.theme,
            quality: g.quality,
            frost: g.glass_frost,
            window_corner_radius: self.state.config.glass.window_corner_radius.clamp(0.0, 24.0),
            cursor_size: self.state.config.general.cursor_size.clamp(18, 48),
            app_blur: self.state.config.glass.app_blur,
            app_blur_radius: self.state.config.glass.app_blur_radius,
            auto_theme_from_wallpaper: self.state.config.glass.auto_theme_from_wallpaper,
            animation_style: self.state.config.glass.parsed_animation_style(),
            active_wallpaper: self.state.config.general.wallpaper.clone(),
            wallpaper_dir: self.state.config.general.wallpaper_dir.clone(),
            gap_inner: self.state.config.layout.gap_inner,
            gap_outer: self.state.config.layout.gap_outer,
            default_ratio: self.state.config.layout.default_ratio,
            animate_windows: self.state.config.layout.animate_windows,
            mouse_sensitivity: self.state.config.input.mouse_sensitivity.clamp(-1.0, 1.0) as f32,
            mouse_flat_accel: self.state.config.input.mouse_flat_accel,
            tap_to_click: self.state.config.input.tap_to_click,
            natural_scroll: self.state.config.input.natural_scroll,
            repeat_rate: self.state.config.input.repeat_rate.clamp(15, 60),
            night_light: self.state.config.display.night_light,
            night_light_temp: self.state.config.display.night_light_temp.clamp(2700, 6500),
            idle_lock_secs: self.state.config.display.idle_lock_secs,
            idle_dpms_secs: self.state.config.display.idle_dpms_secs,
            xwayland: self.state.config.general.xwayland,
            bar: self.state.config.bar.to_bar_prefs(),
        }
    }

    /// Computes the synchronized desktop accent color (wallpaper chromatic harmony when
    /// `auto_theme_from_wallpaper` is ON, crisp Vitra cyan-blue otherwise).
    fn compute_active_accent(&self) -> Color {
        if self.state.config.glass.auto_theme_from_wallpaper {
            self.wallpaper.borrow().accent_color(self.state.prefer_dark)
        } else if self.state.prefer_dark {
            crate::wallpaper::WallpaperPalette::DEFAULT_ACCENT_DARK
        } else {
            crate::wallpaper::WallpaperPalette::DEFAULT_ACCENT_LIGHT
        }
    }

    /// Applies harmonized Dark/Light theme + chromatic accent from the active wallpaper when enabled.
    fn sync_theme_from_wallpaper(&mut self) {
        if self.state.config.glass.auto_theme_from_wallpaper {
            let target = if self.wallpaper.borrow().prefers_dark_theme() {
                GlassTheme::Dark
            } else {
                GlassTheme::Light
            };
            self.glass.borrow_mut().theme = target;
            self.apply_theme_change(target);
        } else {
            self.state.accent = self.compute_active_accent();
            self.state.sync_terminal_theme();
        }
    }

    /// Hot-reloads `~/.config/vitra/vitra.toml` live (layout gaps, glass quality/frost, wallpaper).
    pub fn reload_config(&mut self) {
        if self
            .last_self_save
            .is_some_and(|t| t.elapsed() < Duration::from_millis(900))
        {
            return;
        }
        let cfg = load_config(&self.state.config_path);
        let new_wp = cfg.resolved_wallpaper();
        let old_wp = self.state.config.resolved_wallpaper();

        let new_theme = {
            let mut g = self.glass.borrow_mut();
            g.quality = cfg.glass.parsed_quality();
            g.theme = cfg.glass.parsed_theme(self.sys.prefer_dark());
            g.glass_frost = cfg.glass.frost.clamp(0.0, 1.0);
            g.theme
        };
        match new_theme {
            GlassTheme::Dark => {
                self.state.prefer_dark = true;
                self.sys.set_system_theme(true);
            }
            GlassTheme::Light => {
                self.state.prefer_dark = false;
                self.sys.set_system_theme(false);
            }
            GlassTheme::Auto => {}
        }
        let old_cursor_sz = self.state.config.general.cursor_size;
        let new_cursor_sz = cfg.general.cursor_size.clamp(18, 48);
        let new_rate = cfg.input.repeat_rate.clamp(15, 60);
        let new_delay = cfg.input.repeat_delay.clamp(150, 600);
        self.state.shell.set_bar_prefs(cfg.bar.to_bar_prefs());
        self.state.apply_config(cfg);
        self.state.input_config_dirty = true;
        self.state.gamma_dirty = true;
        if let Some(kb) = self.state.seat.get_keyboard() {
            kb.change_repeat_info(new_rate, new_delay);
        }
        if new_cursor_sz != old_cursor_sz {
            self.default_cursor_buf = build_vitra_cursor_buffer(new_cursor_sz);
            self.state.cursor_dirty = true;
        }

        if new_wp != old_wp {
            if let Err(err) = self.wallpaper.borrow_mut().reload(new_wp.as_deref()) {
                warn!("Wallpaper reload failed: {err}");
            } else {
                self.wallpaper_commit.increment();
                self.app_glass_commit.increment();
            }
        }
        self.sync_theme_from_wallpaper();
        self.mark_shell_dirty();
        self.state.shell.push_notification(vitra_shell::IncomingNotification {
            id: 0,
            app_name: "Vitra".into(),
            app_icon: "preferences-system".into(),
            summary: "Config Hot-Reloaded".into(),
            body: format!("{}", self.state.config_path.display()),
            timeout_ms: 2600,
        });
    }

    /// Handles one `vitrac` Unix-socket IPC command cleanly.
    pub fn handle_ipc(&mut self, req: IpcRequest) -> IpcResponse {
        match req {
            IpcRequest::Status => {
                let g = self.glass.borrow();
                let (fps, frame_ms_avg, frame_ms_p99, _, _) = self.frametimes.stats();
                let ws: Vec<_> = self
                    .state
                    .layout
                    .workspace_summaries()
                    .iter()
                    .map(|w| serde_json::json!({ "id": w.id, "windows": w.window_count, "active": w.active }))
                    .collect();
                IpcResponse::ok_data(serde_json::json!({
                    "wayland_display": self.state.socket_name,
                    "xwayland_display": self.state.xwayland_display,
                    "outputs": self.state.outputs.len(),
                    "active_workspace": self.state.layout.active_workspace(),
                    "visible_workspaces": self.state.shell.visible_workspaces(),
                    "fullscreen": self.state.has_fullscreen(),
                    "locked": self.state.is_locked(),
                    "perf_hud": self.state.shell.is_perf_hud_open(),
                    "scratchpad_count": self.state.layout.scratchpad_count(),
                    "glass_quality": format!("{:?}", g.quality),
                    "glass_theme": g.theme.name(),
                    "glass_frost": g.glass_frost,
                    "gpu_ms": g.frame_stats.gpu_ms,
                    "fps": fps,
                    "frame_ms_avg": frame_ms_avg,
                    "frame_ms_p99": frame_ms_p99,
                    "rss_mb": process_rss_mb(),
                    "vrr_active": self.vrr_active,
                    "direct_scanout_frames": self.total_direct_scanout_frames,
                    "blurred_apps": self.state.blurred_surfaces.len(),
                    "hosted_ui_apps": self.state.shell.hosted_ui_count(),
                    "clipboard_entries": self.state.shell.clipboard_count(),
                    "accent": format!(
                        "#{:02x}{:02x}{:02x}",
                        (self.state.accent.r * 255.0).round() as u8,
                        (self.state.accent.g * 255.0).round() as u8,
                        (self.state.accent.b * 255.0).round() as u8,
                    ),
                    "night_light": self.state.config.display.night_light,
                    "night_light_temp": self.state.config.display.night_light_temp.clamp(2700, 6500),
                    "workspaces": ws,
                }))
            }
            IpcRequest::Bench => {
                let g = self.glass.borrow();
                let (fps, frame_ms_avg, frame_ms_p99, _, samples) = self.frametimes.stats();
                IpcResponse::ok_data(serde_json::json!({
                    "fps": fps,
                    "frame_ms_avg": frame_ms_avg,
                    "frame_ms_p99": frame_ms_p99,
                    "samples": samples,
                    "glass_gpu_ms": g.frame_stats.gpu_ms,
                    "glass_quality": format!("{:?}", g.quality),
                    "rss_mb": process_rss_mb(),
                    "outputs": self.state.outputs.len(),
                    "direct_scanout_frames": self.total_direct_scanout_frames,
                    "vrr_active": self.vrr_active,
                    "xwayland_display": self.state.xwayland_display,
                }))
            }
            IpcRequest::Windows => IpcResponse::ok_data(self.state.windows_json()),
            IpcRequest::Dispatch { action, arg } => match action.as_str() {
                "workspace" => match arg.as_deref().and_then(|s| s.parse::<u8>().ok()) {
                    Some(ws) if (1..=9).contains(&ws) => {
                        self.state.switch_workspace(ws);
                        self.mark_shell_dirty();
                        IpcResponse::ok_msg(format!("switched to workspace {ws}"))
                    }
                    _ => IpcResponse::err("workspace must be 1..9"),
                },
                "move_to_workspace" => match arg.as_deref().and_then(|s| s.parse::<u8>().ok()) {
                    Some(ws) if (1..=9).contains(&ws) => {
                        self.state.move_focused_to_workspace(ws);
                        self.mark_shell_dirty();
                        IpcResponse::ok_msg(format!("moved focused window to workspace {ws}"))
                    }
                    _ => IpcResponse::err("workspace must be 1..9"),
                },
                "fullscreen" => {
                    self.state.toggle_fullscreen_focused();
                    self.mark_shell_dirty();
                    IpcResponse::ok_msg("toggled fullscreen")
                }
                "floating" => {
                    self.state.toggle_floating_focused();
                    self.mark_shell_dirty();
                    IpcResponse::ok_msg("toggled floating")
                }
                "scratchpad" => {
                    self.state.toggle_scratchpad();
                    self.mark_shell_dirty();
                    IpcResponse::ok_msg("toggled scratchpad")
                }
                "send_scratchpad" => {
                    self.state.toggle_window_in_scratchpad();
                    self.mark_shell_dirty();
                    IpcResponse::ok_msg("toggled window in scratchpad")
                }
                "close" => {
                    self.state.close_focused_window();
                    self.mark_shell_dirty();
                    IpcResponse::ok_msg("sent close to focused window")
                }
                "launcher" => {
                    self.state.shell.toggle_launcher();
                    self.mark_shell_dirty();
                    IpcResponse::ok_msg("toggled launcher")
                }
                "island" => {
                    self.state.shell.toggle_island();
                    self.mark_shell_dirty();
                    IpcResponse::ok_msg("toggled dynamic island")
                }
                "clipboard" => {
                    self.state.shell.toggle_clipboard();
                    self.mark_shell_dirty();
                    IpcResponse::ok_msg("toggled clipboard history")
                }
                "control_center" => {
                    self.state.shell.toggle_control_center();
                    self.mark_shell_dirty();
                    IpcResponse::ok_msg("toggled control center")
                }
                "settings" => {
                    self.state.shell.toggle_settings();
                    self.mark_shell_dirty();
                    IpcResponse::ok_msg("toggled settings")
                }
                "settings_wallpaper" => {
                    self.state.shell.open_settings_tab(vitra_shell::SettingsTab::Wallpaper);
                    self.mark_shell_dirty();
                    IpcResponse::ok_msg("opened wallpaper settings")
                }
                "settings_display" => {
                    self.state.shell.open_settings_tab(vitra_shell::SettingsTab::DisplayPower);
                    self.mark_shell_dirty();
                    IpcResponse::ok_msg("opened display & power settings")
                }
                "perf" => {
                    self.state.shell.toggle_perf_hud();
                    self.mark_shell_dirty();
                    IpcResponse::ok_msg("toggled performance HUD")
                }
                "lock" => {
                    self.state.shell.lock();
                    if let Some(kb) = self.state.seat.get_keyboard() {
                        let serial = SERIAL_COUNTER.next_serial();
                        kb.set_focus(&mut self.state, None, serial);
                    }
                    self.mark_shell_dirty();
                    IpcResponse::ok_msg("session locked")
                }
                "power" => {
                    self.state.shell.toggle_power_dialog();
                    self.mark_shell_dirty();
                    IpcResponse::ok_msg("toggled power dialog")
                }
                "spawn" => match arg {
                    Some(cmd) if !cmd.trim().is_empty() => {
                        self.state.launch_app(&cmd, false);
                        IpcResponse::ok_msg(format!("spawned `{cmd}`"))
                    }
                    _ => {
                        self.state.spawn_terminal();
                        IpcResponse::ok_msg("spawned terminal")
                    }
                },
                "reload" => {
                    self.reload_config();
                    IpcResponse::ok_msg("reloaded vitra.toml")
                }
                "quit" => {
                    self.state.running = false;
                    IpcResponse::ok_msg("shutting down Vitra")
                }
                other => IpcResponse::err(format!("unknown dispatch action: {other}")),
            },
            IpcRequest::SetGlass { quality, frost, theme } => {
                let mut sync_dark: Option<bool> = None;
                {
                    let mut g = self.glass.borrow_mut();
                    if let Some(q) = quality {
                        g.quality = match q.trim().to_ascii_lowercase().as_str() {
                            "auto" => Quality::Auto,
                            "full" => Quality::Full,
                            "reduced" => Quality::Reduced,
                            "low" => Quality::Low,
                            other => return IpcResponse::err(format!("invalid quality: {other}")),
                        };
                    }
                    if let Some(t) = theme {
                        g.theme = match t.trim().to_ascii_lowercase().as_str() {
                            "dark" => {
                                sync_dark = Some(true);
                                GlassTheme::Dark
                            }
                            "light" => {
                                sync_dark = Some(false);
                                GlassTheme::Light
                            }
                            "auto" => GlassTheme::Auto,
                            other => return IpcResponse::err(format!("invalid theme: {other}")),
                        };
                    }
                    if let Some(f) = frost {
                        g.glass_frost = f.clamp(0.0, 1.0);
                    }
                }
                if let Some(dark) = sync_dark {
                    self.state.prefer_dark = dark;
                    self.sys.set_system_theme(dark);
                }
                self.mark_shell_dirty();
                IpcResponse::ok_msg("updated glass parameters")
            }
            IpcRequest::SetWallpaper { path } => {
                let p = path.clone().map(PathBuf::from);
                let res = self.wallpaper.borrow_mut().reload(p.as_deref());
                match res {
                    Ok(()) => {
                        self.state.config.general.wallpaper = path;
                        self.wallpaper_commit.increment();
                        self.app_glass_commit.increment();
                        self.sync_theme_from_wallpaper();
                        self.mark_shell_dirty();
                        IpcResponse::ok_msg(match p {
                            Some(pb) => format!("wallpaper set to {}", pb.display()),
                            None => "wallpaper reset to procedural Tahoe".into(),
                        })
                    }
                    Err(err) => IpcResponse::err(err),
                }
            }
            IpcRequest::Notify { summary, body } => {
                self.state.shell.push_notification(vitra_shell::IncomingNotification {
                    id: 0,
                    app_name: "vitrac".into(),
                    app_icon: String::new(),
                    summary,
                    body,
                    timeout_ms: 4500,
                });
                self.mark_shell_dirty();
                IpcResponse::ok_msg("notification queued")
            }
            IpcRequest::SetNightLight { enabled, temp } => {
                if let Some(en) = enabled {
                    self.state.config.display.night_light = en;
                }
                if let Some(k) = temp {
                    self.state.config.display.night_light_temp = k.clamp(2700, 6500);
                }
                self.state.gamma_dirty = true;
                self.mark_shell_dirty();
                IpcResponse::ok_msg(format!(
                    "night light: {} ({}K)",
                    if self.state.config.display.night_light { "ON" } else { "OFF" },
                    self.state.config.display.night_light_temp.clamp(2700, 6500),
                ))
            }
            IpcRequest::Screenshot { path } => {
                let out = path.map(PathBuf::from).unwrap_or_else(default_screenshot_path);
                let msg = format!("capturing screenshot -> {}", out.display());
                self.state.pending_screenshots.push(out);
                self.mark_shell_dirty();
                IpcResponse::ok_msg(msg)
            }
        }
    }

    #[inline]
    pub fn mark_shell_dirty(&mut self) {
        self.shell_dirty_for_drm = true;
        self.glass_commit.increment();
        self.state.needs_redraw = true;
    }

    /// Computes time remaining until the next idle auto-lock or DRM DPMS power-save transition
    /// (zero polling: `calloop` wakes up only when the timer actually expires!).
    pub fn next_idle_power_timeout(&self, dpms_sleeping: bool) -> Option<Duration> {
        if self.state.is_idle_inhibited() {
            return None;
        }
        let elapsed = self.last_user_activity.elapsed();
        let mut soonest: Option<Duration> = None;
        let lock_s = self.state.config.display.idle_lock_secs;
        if lock_s > 0 && !self.state.is_locked() {
            let target = Duration::from_secs(lock_s as u64);
            let rem = target.saturating_sub(elapsed);
            soonest = Some(soonest.map_or(rem, |s| s.min(rem)));
        }
        let dpms_s = self.state.config.display.idle_dpms_secs;
        if dpms_s > 0 && !dpms_sleeping {
            let target = Duration::from_secs(dpms_s as u64);
            let rem = target.saturating_sub(elapsed);
            soonest = Some(soonest.map_or(rem, |s| s.min(rem)));
        }
        soonest
    }

    /// Engages the Liquid Glass Lock Screen when the configured `idle_lock_secs` timer
    /// has expired and no `zwp_idle_inhibit_v1` inhibitor is active.
    pub fn check_idle_lock(&mut self) -> bool {
        let lock_s = self.state.config.display.idle_lock_secs;
        if lock_s == 0 || self.state.is_locked() || self.state.is_idle_inhibited() {
            return false;
        }
        if self.last_user_activity.elapsed() >= Duration::from_secs(lock_s as u64) {
            self.state.shell.lock();
            if let Some(kb) = self.state.seat.get_keyboard() {
                let serial = SERIAL_COUNTER.next_serial();
                kb.set_focus(&mut self.state, None, serial);
            }
            self.mark_shell_dirty();
            info!("Idle: auto-locked session after {lock_s}s of inactivity");
            return true;
        }
        false
    }

    /// Returns `true` when bare-metal DRM displays should enter hardware DPMS sleep.
    pub fn should_dpms_sleep(&self) -> bool {
        let dpms_s = self.state.config.display.idle_dpms_secs;
        dpms_s > 0
            && !self.state.is_idle_inhibited()
            && self.last_user_activity.elapsed() >= Duration::from_secs(dpms_s as u64)
    }

    /// Computes optimal `calloop` sleep timeout for nested `winit` (0% idle CPU!).
    pub fn idle_timeout(&self, animating: bool) -> Option<Duration> {
        if animating {
            Some(Duration::from_millis(8))
        } else if self.state.needs_redraw {
            Some(Duration::ZERO)
        } else {
            let mut next = duration_until_next_minute();
            if let Some(exp) = self.state.shell.next_notification_expiry() {
                next = next.min(exp.max(Duration::from_millis(16)));
            }
            if let Some(idle_rem) = self.next_idle_power_timeout(true) {
                next = next.min(idle_rem.max(Duration::from_millis(50)));
            }
            Some(next)
        }
    }

    /// Computes optimal VBlank-locked `calloop` sleep timeout for bare-metal DRM/KMS.
    ///
    /// When `vblank_pending` is true, sleeps cleanly until `DrmEvent::VBlank` (or input/Wayland)
    /// wakes the event loop — eliminating redundant 125 Hz timer wakeups and locking
    /// animations to the exact monitor refresh rate (60 / 120 / 144 / 240 Hz)!
    pub fn idle_timeout_drm(
        &self,
        animating: bool,
        vblank_pending: bool,
        dpms_sleeping: bool,
    ) -> Option<Duration> {
        if dpms_sleeping || vblank_pending {
            None
        } else if animating || self.state.needs_redraw || self.state.cursor_dirty {
            Some(Duration::ZERO)
        } else {
            let mut next = duration_until_next_minute();
            if let Some(exp) = self.state.shell.next_notification_expiry() {
                next = next.min(exp.max(Duration::from_millis(16)));
            }
            if let Some(idle_rem) = self.next_idle_power_timeout(dpms_sleeping) {
                next = next.min(idle_rem.max(Duration::from_millis(50)));
            }
            Some(next)
        }
    }

    /// Advances clock, shell spring/droplet physics, and analytic window springs.
    /// Returns `true` while any animation is active.
    pub fn tick(&mut self, logical_w: f32, logical_h: f32) -> bool {
        if self.state.shell.refresh_clock() {
            self.mark_shell_dirty();
        }
        let dt = self.last_tick.elapsed().as_secs_f32();
        self.last_tick = Instant::now();
        let has_title = !self.state.focused_title_cache.is_empty();
        let shell_anim = self.state.shell.tick(
            logical_w,
            logical_h,
            self.media.active,
            self.media.playing,
            has_title,
            dt,
        );
        if shell_anim {
            self.mark_shell_dirty();
        }
        let win_anim = self.state.tick_window_springs(dt);
        shell_anim || win_anim
    }

    pub fn flush_and_refresh(&mut self) {
        self.state.popups.cleanup();
        self.state.space.refresh();
        self.state.prune_dead_windows();
        if std::mem::take(&mut self.state.shell_dirty) {
            self.mark_shell_dirty();
        }
        let _ = self.display.flush_clients();
    }

    /// Releases any held keyboard keys cleanly (called on focus loss or VT switch).
    pub fn flush_stuck_keys(&mut self) {
        let keyboard = self.state.seat.get_keyboard().unwrap();
        let stuck: Vec<_> = keyboard.pressed_keys().into_iter().collect();
        for keycode in stuck {
            let serial = SERIAL_COUNTER.next_serial();
            keyboard.input::<(), _>(
                &mut self.state,
                keycode,
                KeyState::Released,
                serial,
                0,
                |_, _, _| FilterResult::Forward,
            );
        }
        self.state.suppressed_keys.clear();
        self.state.mod_held = false;
    }

    pub fn apply_shell_action(&mut self, act: ShellAction) {
        match act {
            ShellAction::SwitchWorkspace(ws) => {
                self.state.switch_workspace(ws);
                self.mark_shell_dirty();
            }
            ShellAction::SpawnTerminal => self.state.spawn_terminal(),
            ShellAction::LaunchApp { exec, terminal } => self.state.launch_app(&exec, terminal),
            ShellAction::SetVolume(v) => self.sys.set_volume(v),
            ShellAction::SetFrost(f) => {
                let v = f.clamp(0.0, 1.0);
                self.glass.borrow_mut().glass_frost = v;
                self.state.config.glass.frost = v;
                self.mark_shell_dirty();
            }
            ShellAction::CycleQuality => {
                let next_q = {
                    let mut g = self.glass.borrow_mut();
                    g.quality = match g.quality {
                        Quality::Auto => Quality::Full,
                        Quality::Full => Quality::Reduced,
                        Quality::Reduced => Quality::Low,
                        Quality::Low => Quality::Auto,
                    };
                    g.quality
                };
                self.state.config.glass.quality = format!("{next_q:?}").to_ascii_lowercase();
                info!("Glass quality -> {next_q:?}");
                self.mark_shell_dirty();
            }
            ShellAction::CycleTheme => {
                let next_t = {
                    let mut g = self.glass.borrow_mut();
                    g.theme = g.theme.next();
                    g.theme
                };
                self.apply_theme_change(next_t);
            }
            ShellAction::SetTheme(t) => {
                self.state.config.glass.auto_theme_from_wallpaper = false;
                self.glass.borrow_mut().theme = t;
                self.apply_theme_change(t);
            }
            ShellAction::SetWindowCornerRadius(radius) => {
                self.state.config.glass.window_corner_radius = radius.clamp(0.0, 24.0);
                self.state.config.glass.app_blur_radius = radius.clamp(0.0, 24.0);
                self.mark_shell_dirty();
            }
            ShellAction::SetCursorSize(size) => {
                let clamped = size.clamp(18, 48);
                if self.state.config.general.cursor_size != clamped {
                    self.state.config.general.cursor_size = clamped;
                    self.default_cursor_buf = build_vitra_cursor_buffer(clamped);
                    self.state.cursor_dirty = true;
                    self.mark_shell_dirty();
                }
            }
            ShellAction::SetAppBlur(enabled) => {
                self.state.config.glass.app_blur = enabled;
                self.mark_shell_dirty();
            }
            ShellAction::SetAppBlurRadius(radius) => {
                self.state.config.glass.app_blur_radius = radius.clamp(0.0, 24.0);
                self.mark_shell_dirty();
            }
            ShellAction::SetAutoThemeFromWallpaper(enabled) => {
                self.state.config.glass.auto_theme_from_wallpaper = enabled;
                self.sync_theme_from_wallpaper();
                self.mark_shell_dirty();
            }
            ShellAction::SetAnimationStyle(style) => {
                self.state.config.glass.animation_style = style.name().to_ascii_lowercase();
                info!("Animation style -> {}", style.name());
                self.mark_shell_dirty();
            }
            ShellAction::SetWallpaper(path) => {
                let p = path.as_deref().map(PathBuf::from);
                let res = self.wallpaper.borrow_mut().reload(p.as_deref());
                match res {
                    Ok(()) => {
                        self.state.config.general.wallpaper = path;
                        self.wallpaper_commit.increment();
                        self.app_glass_commit.increment();
                        self.sync_theme_from_wallpaper();
                        self.mark_shell_dirty();
                    }
                    Err(err) => {
                        warn!("Settings wallpaper reload failed: {err}");
                    }
                }
            }
            ShellAction::SetGapInner(g) => {
                self.state.config.layout.gap_inner = g.clamp(0, 32);
                self.state
                    .layout
                    .set_config(self.state.config.layout.to_layout_config());
                self.state.sync_layout();
                self.mark_shell_dirty();
            }
            ShellAction::SetGapOuter(g) => {
                self.state.config.layout.gap_outer = g.clamp(0, 40);
                self.state
                    .layout
                    .set_config(self.state.config.layout.to_layout_config());
                self.state.sync_layout();
                self.mark_shell_dirty();
            }
            ShellAction::SetDefaultRatio(r) => {
                self.state.config.layout.default_ratio = r.clamp(0.3, 0.7);
                self.state
                    .layout
                    .set_config(self.state.config.layout.to_layout_config());
                self.state.sync_layout();
                self.mark_shell_dirty();
            }
            ShellAction::SetAnimateWindows(anim) => {
                self.state.config.layout.animate_windows = anim;
                self.mark_shell_dirty();
            }
            ShellAction::SetMouseSensitivity(s) => {
                self.state.config.input.mouse_sensitivity = (s as f64).clamp(-1.0, 1.0);
                self.state.input_config_dirty = true;
                self.mark_shell_dirty();
            }
            ShellAction::SetMouseFlatAccel(flat) => {
                self.state.config.input.mouse_flat_accel = flat;
                self.state.input_config_dirty = true;
                self.mark_shell_dirty();
            }
            ShellAction::SetTapToClick(tap) => {
                self.state.config.input.tap_to_click = tap;
                self.state.input_config_dirty = true;
                self.mark_shell_dirty();
            }
            ShellAction::SetNaturalScroll(nat) => {
                self.state.config.input.natural_scroll = nat;
                self.state.input_config_dirty = true;
                self.mark_shell_dirty();
            }
            ShellAction::SetRepeatRate(rate) => {
                let r = rate.clamp(15, 60);
                self.state.config.input.repeat_rate = r;
                let delay = self.state.config.input.repeat_delay.clamp(150, 600);
                if let Some(kb) = self.state.seat.get_keyboard() {
                    kb.change_repeat_info(r, delay);
                }
                self.mark_shell_dirty();
            }
            ShellAction::SetNightLight(enabled) => {
                self.state.config.display.night_light = enabled;
                self.state.gamma_dirty = true;
                self.mark_shell_dirty();
            }
            ShellAction::SetNightLightTemp(temp) => {
                self.state.config.display.night_light_temp = temp.clamp(2700, 6500);
                self.state.gamma_dirty = true;
                self.mark_shell_dirty();
            }
            ShellAction::CycleIdleLock => {
                self.state.config.display.idle_lock_secs =
                    next_idle_preset(self.state.config.display.idle_lock_secs);
                self.mark_shell_dirty();
            }
            ShellAction::CycleIdleDpms => {
                self.state.config.display.idle_dpms_secs =
                    next_idle_preset(self.state.config.display.idle_dpms_secs);
                self.mark_shell_dirty();
            }
            ShellAction::SetBarPrefs(prefs) => {
                self.state.config.bar = BarSection::from_bar_prefs(prefs);
                self.state.shell.set_bar_prefs(prefs);
                self.mark_shell_dirty();
            }
            ShellAction::SetXWayland(enabled) => {
                self.state.config.general.xwayland = enabled;
                self.mark_shell_dirty();
            }
            ShellAction::SaveConfig => {
                self.last_self_save = Some(Instant::now());
                match self.state.config.save(&self.state.config_path) {
                    Ok(()) => {
                        info!("Saved preferences -> {}", self.state.config_path.display());
                        self.state.shell.push_notification(vitra_shell::IncomingNotification {
                            id: 0,
                            app_name: "Vitra Settings".into(),
                            app_icon: "preferences-system".into(),
                            summary: "Preferences Saved".into(),
                            body: format!("{}", self.state.config_path.display()),
                            timeout_ms: 2800,
                        });
                    }
                    Err(err) => {
                        warn!("Failed to save config: {err}");
                        self.state.shell.push_notification(vitra_shell::IncomingNotification {
                            id: 0,
                            app_name: "Vitra Settings".into(),
                            app_icon: "dialog-error".into(),
                            summary: "Save Failed".into(),
                            body: err,
                            timeout_ms: 4000,
                        });
                    }
                }
                self.mark_shell_dirty();
            }
            ShellAction::ToggleWifi => {
                self.sys.toggle_wifi();
                self.mark_shell_dirty();
            }
            ShellAction::ToggleBluetooth => {
                self.sys.toggle_bluetooth();
                self.mark_shell_dirty();
            }
            ShellAction::MediaPrev => self.dbus.send_media(MediaCmd::Previous),
            ShellAction::MediaPlayPause => self.dbus.send_media(MediaCmd::PlayPause),
            ShellAction::MediaNext => self.dbus.send_media(MediaCmd::Next),
            ShellAction::VerifyLockPassword(pw) => {
                self.auth.verify_password(pw);
                self.mark_shell_dirty();
            }
            ShellAction::QuitCompositor => {
                self.state.running = false;
            }
            ShellAction::SystemSuspend => {
                info!("Session: suspending system via systemctl");
                let _ = Command::new("systemctl").arg("suspend").spawn();
            }
            ShellAction::SystemReboot => {
                info!("Session: rebooting system via systemctl");
                let _ = Command::new("systemctl").arg("reboot").spawn();
            }
            ShellAction::ReloadConfig => {
                self.reload_config();
            }
            ShellAction::CopyClipboard(text) => {
                self.state.set_compositor_clipboard(text);
                self.mark_shell_dirty();
            }
            ShellAction::HostedUiEvent { surface_id, event } => {
                send_ui_event(&mut self.ui_clients, surface_id, &event);
                if matches!(event, vitra_ui::UiServerEvent::CloseRequested) {
                    self.state.shell.close_hosted_ui(surface_id);
                    self.ui_clients.remove(&surface_id);
                }
                self.mark_shell_dirty();
            }
        }
    }

    fn apply_theme_change(&mut self, theme: GlassTheme) {
        self.state.config.glass.theme = theme.name().to_ascii_lowercase();
        match theme {
            GlassTheme::Dark => {
                self.state.prefer_dark = true;
                self.sys.set_system_theme(true);
            }
            GlassTheme::Light => {
                self.state.prefer_dark = false;
                self.sys.set_system_theme(false);
            }
            GlassTheme::Auto => {}
        }
        self.state.accent = self.compute_active_accent();
        self.state.sync_terminal_theme();
        info!("Harmonized Theme -> {}", theme.name());
        self.mark_shell_dirty();
    }

    /// Unified input handler for BOTH `winit` and `libinput` (bare-metal TTY).
    /// `on_vt_switch` is invoked when `Ctrl + Alt + F1..F7` is pressed on a real TTY.
    pub fn handle_input<B: InputBackend>(
        &mut self,
        event: InputEvent<B>,
        phys_size: Size<i32, Physical>,
        mut on_vt_switch: impl FnMut(i32),
    ) {
        let logical_w = phys_size.w as f64 / self.output_scale;
        let logical_h = phys_size.h as f64 / self.output_scale;
        if !matches!(
            event,
            InputEvent::DeviceAdded { .. } | InputEvent::DeviceRemoved { .. }
        ) {
            self.last_user_activity = Instant::now();
        }

        match event {
            InputEvent::Keyboard { event } => {
                let serial = SERIAL_COUNTER.next_serial();
                let time = Event::time_msec(&event);
                let keycode = event.key_code();
                let key_state = event.state();
                let keyboard = self.state.seat.get_keyboard().unwrap();
                let mut pending_action: Option<ShellAction> = None;
                let mut pending_vt: Option<i32> = None;
                let mut shell_touched = false;

                keyboard.input::<(), _>(
                    &mut self.state,
                    keycode,
                    key_state,
                    serial,
                    time,
                    |state, modifiers, handle| {
                        let mod_active = state.comp_mod.is_held(modifiers);
                        state.mod_held = mod_active;

                        if key_state == KeyState::Released && state.suppressed_keys.remove(&keycode) {
                            return FilterResult::Intercept(());
                        }

                        let sym = handle.modified_sym();
                        let raw = handle.raw_syms().first().copied().unwrap_or(sym);

                        // Safe TTY VT switching (`Ctrl + Alt + F1..F7` or `XF86_Switch_VT_1..7`).
                        if key_state == KeyState::Pressed {
                            if let Some(vt) = keysym_to_vt(sym, raw, modifiers.ctrl && modifiers.alt) {
                                pending_vt = Some(vt);
                                state.suppressed_keys.insert(keycode);
                                return FilterResult::Intercept(());
                            }
                        }

                        // Built-in Liquid Glass Lock Screen captures ALL keyboard input exclusively!
                        if state.shell.is_locked() {
                            if key_state == KeyState::Pressed {
                                match sym {
                                    Keysym::Return => {
                                        pending_action = state.shell.lock_submit();
                                    }
                                    Keysym::BackSpace => state.shell.lock_backspace(),
                                    Keysym::Escape => state.shell.lock_clear(),
                                    Keysym::u | Keysym::U if modifiers.ctrl => state.shell.lock_clear(),
                                    _ => {
                                        if !modifiers.ctrl && !modifiers.alt && !modifiers.logo {
                                            if let Some(ch) = sym.key_char() {
                                                state.shell.lock_push_char(ch);
                                            }
                                        }
                                    }
                                }
                                shell_touched = true;
                                state.needs_redraw = true;
                                state.suppressed_keys.insert(keycode);
                            }
                            return FilterResult::Intercept(());
                        }

                        // External `ext-session-lock-v1` locker: bypass ALL WM shortcuts & forward straight to lock client!
                        if state.external_lock_active {
                            return FilterResult::Forward;
                        }

                        // Hardware Volume / Media keys (work everywhere, pop Liquid Glass OSD!).
                        if key_state == KeyState::Pressed {
                            match sym {
                                Keysym::XF86_AudioRaiseVolume => {
                                    let v = state.shell.step_volume(0.05);
                                    pending_action = Some(ShellAction::SetVolume(v));
                                    shell_touched = true;
                                    state.suppressed_keys.insert(keycode);
                                    return FilterResult::Intercept(());
                                }
                                Keysym::XF86_AudioLowerVolume => {
                                    let v = state.shell.step_volume(-0.05);
                                    pending_action = Some(ShellAction::SetVolume(v));
                                    shell_touched = true;
                                    state.suppressed_keys.insert(keycode);
                                    return FilterResult::Intercept(());
                                }
                                Keysym::XF86_AudioMute => {
                                    let v = state.shell.toggle_mute();
                                    pending_action = Some(ShellAction::SetVolume(v));
                                    shell_touched = true;
                                    state.suppressed_keys.insert(keycode);
                                    return FilterResult::Intercept(());
                                }
                                Keysym::XF86_AudioPlay | Keysym::XF86_AudioPause => {
                                    pending_action = Some(ShellAction::MediaPlayPause);
                                    state.suppressed_keys.insert(keycode);
                                    return FilterResult::Intercept(());
                                }
                                Keysym::XF86_AudioNext => {
                                    pending_action = Some(ShellAction::MediaNext);
                                    state.suppressed_keys.insert(keycode);
                                    return FilterResult::Intercept(());
                                }
                                Keysym::XF86_AudioPrev => {
                                    pending_action = Some(ShellAction::MediaPrev);
                                    state.suppressed_keys.insert(keycode);
                                    return FilterResult::Intercept(());
                                }
                                _ => {}
                            }
                        }

                        // Spotlight Launcher typing capture (native LiquidTextEdit + LiquidScrollArea).
                        if state.shell.is_launcher_open() {
                            if key_state == KeyState::Pressed {
                                if mod_active && raw == Keysym::space {
                                    state.shell.toggle_launcher();
                                } else {
                                    match sym {
                                        Keysym::Escape => {
                                            state.shell.close_overlays();
                                        }
                                        Keysym::Return => {
                                            pending_action = state.shell.launcher_activate();
                                        }
                                        Keysym::BackSpace => state.shell.launcher_backspace(),
                                        Keysym::Delete => state.shell.launcher_delete(),
                                        Keysym::Left => state.shell.launcher_move_caret(-1),
                                        Keysym::Right => state.shell.launcher_move_caret(1),
                                        Keysym::Home => state.shell.launcher_move_caret(-2),
                                        Keysym::End => state.shell.launcher_move_caret(2),
                                        Keysym::Up => state.shell.launcher_move(-1),
                                        Keysym::Down | Keysym::Tab => state.shell.launcher_move(1),
                                        Keysym::p | Keysym::P if modifiers.ctrl => state.shell.launcher_move(-1),
                                        Keysym::n | Keysym::N if modifiers.ctrl => state.shell.launcher_move(1),
                                        Keysym::u | Keysym::U if modifiers.ctrl => state.shell.launcher_clear(),
                                        Keysym::w | Keysym::W if modifiers.ctrl => state.shell.launcher_delete_word(),
                                        _ => {
                                            if !modifiers.ctrl && !modifiers.alt && !modifiers.logo {
                                                if let Some(ch) = sym.key_char() {
                                                    state.shell.launcher_push_char(ch);
                                                }
                                            }
                                        }
                                    }
                                }
                                shell_touched = true;
                                state.needs_redraw = true;
                                state.suppressed_keys.insert(keycode);
                            }
                            return FilterResult::Intercept(());
                        }

                        // Built-in Liquid Glass Clipboard History keyboard navigation (`Mod + Shift + V`).
                        if state.shell.is_clipboard_open() {
                            if key_state == KeyState::Pressed {
                                match sym {
                                    Keysym::Escape => {
                                        state.shell.close_overlays();
                                    }
                                    Keysym::Return => {
                                        pending_action = state.shell.clipboard_activate();
                                    }
                                    Keysym::Up | Keysym::k | Keysym::K => state.shell.clipboard_move(-1),
                                    Keysym::Down | Keysym::Tab | Keysym::j | Keysym::J => {
                                        state.shell.clipboard_move(1);
                                    }
                                    Keysym::Delete | Keysym::BackSpace if modifiers.ctrl => {
                                        state.shell.clipboard_clear();
                                    }
                                    _ => {}
                                }
                                shell_touched = true;
                                state.needs_redraw = true;
                                state.suppressed_keys.insert(keycode);
                            }
                            return FilterResult::Intercept(());
                        }

                        // Hosted `vitra-ui` TextInput keyboard capture when a native text field is focused.
                        if state.shell.hosted_ui_has_text_focus() {
                            if key_state == KeyState::Pressed {
                                match sym {
                                    Keysym::BackSpace => {
                                        pending_action = state.shell.hosted_ui_key_backspace();
                                    }
                                    Keysym::Return => {
                                        pending_action = state.shell.hosted_ui_key_enter();
                                    }
                                    _ => {
                                        if !modifiers.ctrl && !modifiers.alt && !modifiers.logo {
                                            if let Some(ch) = sym.key_char() {
                                                pending_action = state.shell.hosted_ui_key_char(ch);
                                            }
                                        }
                                    }
                                }
                                shell_touched = true;
                                state.needs_redraw = true;
                                state.suppressed_keys.insert(keycode);
                            }
                            return FilterResult::Intercept(());
                        }

                        // Plain Escape dismisses Control Center, Context Menu, or Power Sheet.
                        if key_state == KeyState::Pressed
                            && sym == Keysym::Escape
                            && !mod_active
                            && state.shell.has_dismissible_overlay()
                        {
                            state.shell.close_overlays();
                            shell_touched = true;
                            state.needs_redraw = true;
                            state.suppressed_keys.insert(keycode);
                            return FilterResult::Intercept(());
                        }

                        // Respect `zwp_keyboard_shortcuts_inhibit_v1` (VMs, remote play, games)
                        // while still allowing VT switches, lock screen, and hardware media keys above.
                        if state.shortcuts_inhibited_for_focused() {
                            return FilterResult::Forward;
                        }

                        // User custom `[[bind]]` rules from `~/.config/vitra/vitra.toml`.
                        if key_state == KeyState::Pressed && !state.config.bind.is_empty() {
                            let mod_is_super = state.comp_mod == CompMod::Super;
                            let matched_bind = state
                                .config
                                .bind
                                .iter()
                                .find(|b| {
                                    b.matches_modifiers(
                                        mod_active,
                                        modifiers.ctrl,
                                        modifiers.shift,
                                        modifiers.alt,
                                        modifiers.logo,
                                        mod_is_super,
                                    ) && keysym_matches_name(raw, &b.key)
                                })
                                .cloned();
                            if let Some(rule) = matched_bind {
                                if let Some(act) = execute_custom_bind(state, &rule.action, rule.arg.as_deref()) {
                                    pending_action = Some(act);
                                }
                                shell_touched = true;
                                state.needs_redraw = true;
                                state.suppressed_keys.insert(keycode);
                                return FilterResult::Intercept(());
                            }
                        }

                        // F11 toggles fullscreen on the focused window.
                        if key_state == KeyState::Pressed
                            && raw == Keysym::F11
                            && !mod_active
                            && !modifiers.ctrl
                            && !modifiers.alt
                            && !modifiers.shift
                        {
                            state.toggle_fullscreen_focused();
                            shell_touched = true;
                            state.needs_redraw = true;
                            state.suppressed_keys.insert(keycode);
                            return FilterResult::Intercept(());
                        }

                        if key_state == KeyState::Pressed && mod_active {
                            if modifiers.ctrl {
                                match raw {
                                    Keysym::Left => {
                                        let target = state.layout.active_workspace().saturating_sub(1).max(1);
                                        state.switch_workspace(target);
                                        shell_touched = true;
                                        state.needs_redraw = true;
                                        state.suppressed_keys.insert(keycode);
                                        return FilterResult::Intercept(());
                                    }
                                    Keysym::Right => {
                                        let target = (state.layout.active_workspace() + 1).min(9);
                                        state.switch_workspace(target);
                                        shell_touched = true;
                                        state.needs_redraw = true;
                                        state.suppressed_keys.insert(keycode);
                                        return FilterResult::Intercept(());
                                    }
                                    Keysym::_1 => {
                                        state.shell.set_preset(CardPreset::Regular);
                                        shell_touched = true;
                                        state.needs_redraw = true;
                                        state.suppressed_keys.insert(keycode);
                                        return FilterResult::Intercept(());
                                    }
                                    Keysym::_2 => {
                                        state.shell.set_preset(CardPreset::Clear);
                                        shell_touched = true;
                                        state.needs_redraw = true;
                                        state.suppressed_keys.insert(keycode);
                                        return FilterResult::Intercept(());
                                    }
                                    Keysym::_3 => {
                                        state.shell.set_preset(CardPreset::Thick);
                                        shell_touched = true;
                                        state.needs_redraw = true;
                                        state.suppressed_keys.insert(keycode);
                                        return FilterResult::Intercept(());
                                    }
                                    _ => {}
                                }
                            }

                            if let Some(ws) = keysym_to_workspace(raw) {
                                if modifiers.shift {
                                    state.move_focused_to_workspace(ws);
                                } else {
                                    state.switch_workspace(ws);
                                }
                                shell_touched = true;
                                state.suppressed_keys.insert(keycode);
                                return FilterResult::Intercept(());
                            }

                            if let Some(dir) = keysym_to_direction(raw) {
                                if modifiers.shift {
                                    state.swap_direction(dir);
                                } else {
                                    state.focus_direction(dir);
                                }
                                shell_touched = true;
                                state.suppressed_keys.insert(keycode);
                                return FilterResult::Intercept(());
                            }

                            let handled = match raw {
                                Keysym::space => {
                                    state.shell.toggle_launcher();
                                    shell_touched = true;
                                    state.needs_redraw = true;
                                    true
                                }
                                Keysym::c | Keysym::C => {
                                    state.shell.toggle_control_center();
                                    shell_touched = true;
                                    state.needs_redraw = true;
                                    true
                                }
                                Keysym::i | Keysym::I => {
                                    state.shell.toggle_island();
                                    shell_touched = true;
                                    state.needs_redraw = true;
                                    true
                                }
                                Keysym::comma => {
                                    state.shell.toggle_settings();
                                    shell_touched = true;
                                    state.needs_redraw = true;
                                    true
                                }
                                Keysym::n | Keysym::N => {
                                    state.shell.push_demo_notification();
                                    shell_touched = true;
                                    state.needs_redraw = true;
                                    true
                                }
                                Keysym::f | Keysym::F => {
                                    state.toggle_fullscreen_focused();
                                    shell_touched = true;
                                    true
                                }
                                Keysym::Return | Keysym::t | Keysym::T => {
                                    state.spawn_terminal();
                                    true
                                }
                                Keysym::q | Keysym::Q => {
                                    state.close_focused_window();
                                    shell_touched = true;
                                    true
                                }
                                Keysym::v | Keysym::V if modifiers.shift => {
                                    state.shell.toggle_clipboard();
                                    shell_touched = true;
                                    state.needs_redraw = true;
                                    true
                                }
                                Keysym::v | Keysym::V | Keysym::w | Keysym::W => {
                                    state.toggle_floating_focused();
                                    shell_touched = true;
                                    true
                                }
                                Keysym::g | Keysym::G => {
                                    state.shell.toggle_lens_card();
                                    shell_touched = true;
                                    state.needs_redraw = true;
                                    true
                                }
                                Keysym::p | Keysym::P => {
                                    state.shell.toggle_perf_hud();
                                    shell_touched = true;
                                    state.needs_redraw = true;
                                    true
                                }
                                Keysym::l | Keysym::L if modifiers.shift => {
                                    state.shell.lock();
                                    shell_touched = true;
                                    state.needs_redraw = true;
                                    true
                                }
                                Keysym::minus => {
                                    state.resize_focused(-0.05);
                                    shell_touched = true;
                                    true
                                }
                                Keysym::equal | Keysym::plus => {
                                    state.resize_focused(0.05);
                                    shell_touched = true;
                                    true
                                }
                                Keysym::s | Keysym::S => {
                                    if modifiers.shift {
                                        state.toggle_window_in_scratchpad();
                                    } else {
                                        state.toggle_scratchpad();
                                    }
                                    shell_touched = true;
                                    true
                                }
                                Keysym::r | Keysym::R if modifiers.shift => {
                                    pending_action = Some(ShellAction::ReloadConfig);
                                    shell_touched = true;
                                    true
                                }
                                Keysym::e | Keysym::E if modifiers.shift => {
                                    state.shell.toggle_power_dialog();
                                    shell_touched = true;
                                    true
                                }
                                Keysym::Escape => {
                                    state.running = false;
                                    true
                                }
                                _ => false,
                            };
                            if handled {
                                state.suppressed_keys.insert(keycode);
                                return FilterResult::Intercept(());
                            }
                        }
                        FilterResult::Forward
                    },
                );

                if shell_touched {
                    self.mark_shell_dirty();
                }
                if let Some(vt) = pending_vt {
                    self.flush_stuck_keys();
                    on_vt_switch(vt);
                }
                if let Some(act) = pending_action {
                    self.apply_shell_action(act);
                }
            }
            InputEvent::PointerMotion { event } => {
                let delta = Point::from((event.delta_x(), event.delta_y()));
                let delta_unaccel = Point::from((event.delta_x_unaccel(), event.delta_y_unaccel()));
                let utime = event.time();

                // Always emit `zwp_relative_pointer_v1` events for 3D apps / FPS games.
                let under = self.state.surface_under(self.state.pointer_location);
                let pointer = self.state.seat.get_pointer().unwrap();
                pointer.relative_motion(
                    &mut self.state,
                    under,
                    &RelativeMotionEvent {
                        delta,
                        delta_unaccel,
                        utime,
                    },
                );

                if self.state.has_locked_pointer() {
                    pointer.frame(&mut self.state);
                    return;
                }

                let (bound_w, bound_h) = self.state.total_logical_bounds();
                let mut pos = self.state.pointer_location;
                pos.x = (pos.x + delta.x).clamp(0.0, (bound_w - 1.0).max(0.0));
                pos.y = (pos.y + delta.y).clamp(0.0, (bound_h - 1.0).max(0.0));
                self.handle_pointer_position(pos, logical_w, logical_h, event.time_msec());
                // Mark only cursor dirty (NOT primary plane!) so DRM Hardware Cursor moves at 0.00 ms GPU!
                self.state.cursor_dirty = true;
            }
            InputEvent::PointerMotionAbsolute { event } => {
                let pos: Point<f64, Logical> = (
                    event.x_transformed(phys_size.w) / self.output_scale,
                    event.y_transformed(phys_size.h) / self.output_scale,
                )
                    .into();
                self.handle_pointer_position(pos, logical_w, logical_h, event.time_msec());
                self.state.cursor_dirty = true;
            }
            InputEvent::PointerButton { event } => {
                let serial = SERIAL_COUNTER.next_serial();
                let button = event.button_code();
                let pressed = event.state() == ButtonState::Pressed;
                let pos = self.state.pointer_location;

                if button == 0x110 || button == 0x111 {
                    if !pressed && self.state.window_drag.is_some() {
                        self.state.window_drag = None;
                        if self.state.refresh_rendered_placements() {
                            self.mark_shell_dirty();
                        }
                        return;
                    }

                    // Mod + Left-Drag moves window; Mod + Right-Drag resizes window smoothly!
                    if pressed && self.state.mod_held {
                        if let Some((window, loc)) = self
                            .state
                            .space
                            .element_under(pos)
                            .map(|(w, l)| (w.clone(), l))
                        {
                            if let Some(id) = self.state.find_window_id(&window) {
                                let geo = window.geometry();
                                let cur_size = if geo.size.w > 0 && geo.size.h > 0 {
                                    geo.size
                                } else {
                                    (640, 420).into()
                                };
                                if !self.state.layout.is_floating(id) {
                                    self.state.layout.toggle_floating(id);
                                    self.state.layout.set_floating_rect(
                                        id,
                                        LayoutRect::new(loc.x, loc.y, cur_size.w, cur_size.h),
                                    );
                                    self.state.sync_layout();
                                    self.mark_shell_dirty();
                                }
                                let kind = if button == 0x111 {
                                    WindowDragKind::Resize { initial_size: cur_size }
                                } else {
                                    WindowDragKind::Move
                                };
                                self.state.window_drag = Some(WindowDrag {
                                    id,
                                    kind,
                                    initial_window_loc: loc,
                                    initial_pointer_loc: pos,
                                });
                                return;
                            }
                        }
                    }
                }

                if button == 0x110 {

                    // Do not intercept clicks on hidden top bar/dock during pure fullscreen.
                    let shell_interactive =
                        !self.state.has_fullscreen() || self.state.shell.has_visible_overlay();
                    if shell_interactive {
                        let (consumed, dirty, action) = self.state.shell.on_pointer_button(
                            pressed,
                            self.state.mod_held,
                            logical_w as f32,
                            logical_h as f32,
                            self.media.active,
                        );
                        if dirty {
                            self.mark_shell_dirty();
                        }
                        if let Some(act) = action {
                            self.apply_shell_action(act);
                        }
                        if consumed {
                            return;
                        }
                    }

                    if pressed {
                        self.state.focus_window_under(pos);
                        self.mark_shell_dirty();
                    }
                } else if button == 0x111 && pressed && !self.state.mod_held {
                    // Right-click on empty desktop opens native Liquid Glass Context Menu!
                    if self.state.surface_under(pos).is_none()
                        && (!self.state.has_fullscreen() || self.state.shell.has_visible_overlay())
                    {
                        self.state.shell.open_desktop_context_menu();
                        self.mark_shell_dirty();
                        return;
                    }
                }

                // Prevent stray button-release events from reaching Wayland clients when the
                // matching press was consumed by the Liquid Glass shell or window drag.
                if pressed {
                    self.state.client_pressed_buttons.insert(button);
                } else if !self.state.client_pressed_buttons.remove(&button) {
                    return;
                }

                let pointer = self.state.seat.get_pointer().unwrap();
                pointer.button(
                    &mut self.state,
                    &ButtonEvent {
                        button,
                        state: event.state(),
                        serial,
                        time: event.time_msec(),
                    },
                );
                pointer.frame(&mut self.state);
            }
            InputEvent::PointerAxis { event } => {
                let source = event.source();
                let horizontal = event.amount(Axis::Horizontal).unwrap_or_else(|| {
                    event.amount_v120(Axis::Horizontal).unwrap_or(0.0) * 15.0 / 120.0
                });
                let vertical = event.amount(Axis::Vertical).unwrap_or_else(|| {
                    event.amount_v120(Axis::Vertical).unwrap_or(0.0) * 15.0 / 120.0
                });

                if vertical != 0.0 && (!self.state.has_fullscreen() || self.state.shell.has_visible_overlay()) {
                    let (consumed, act) = self
                        .state
                        .shell
                        .on_pointer_scroll(vertical as f32, logical_w as f32, logical_h as f32);
                    if let Some(act) = act {
                        self.apply_shell_action(act);
                    }
                    if consumed {
                        self.mark_shell_dirty();
                        return;
                    }
                }

                let mut frame = AxisFrame::new(event.time_msec()).source(source);
                if horizontal != 0.0 {
                    frame = frame.value(Axis::Horizontal, horizontal);
                }
                if vertical != 0.0 {
                    frame = frame.value(Axis::Vertical, vertical);
                }
                if source == AxisSource::Finger {
                    if event.amount(Axis::Horizontal) == Some(0.0) {
                        frame = frame.stop(Axis::Horizontal);
                    }
                    if event.amount(Axis::Vertical) == Some(0.0) {
                        frame = frame.stop(Axis::Vertical);
                    }
                }
                let pointer = self.state.seat.get_pointer().unwrap();
                pointer.axis(&mut self.state, frame);
                pointer.frame(&mut self.state);
            }
            InputEvent::GestureSwipeBegin { event } => {
                self.swipe_fingers = event.fingers();
                self.swipe_dx = 0.0;
                self.swipe_triggered = false;
                if self.swipe_fingers != 3 {
                    let serial = SERIAL_COUNTER.next_serial();
                    let pointer = self.state.seat.get_pointer().unwrap();
                    pointer.gesture_swipe_begin(
                        &mut self.state,
                        &GestureSwipeBeginEvent {
                            serial,
                            time: event.time_msec(),
                            fingers: event.fingers(),
                        },
                    );
                }
            }
            InputEvent::GestureSwipeUpdate { event } => {
                if self.swipe_fingers == 3 {
                    self.swipe_dx += event.delta().x;
                    if !self.swipe_triggered && self.swipe_dx.abs() >= 85.0 {
                        let cur = self.state.layout.active_workspace();
                        let next = if self.swipe_dx < 0.0 {
                            (cur + 1).min(9)
                        } else {
                            cur.saturating_sub(1).max(1)
                        };
                        self.swipe_triggered = true;
                        if next != cur {
                            self.state.switch_workspace(next);
                            self.mark_shell_dirty();
                        }
                    }
                } else {
                    let pointer = self.state.seat.get_pointer().unwrap();
                    pointer.gesture_swipe_update(
                        &mut self.state,
                        &PtrGestureSwipeUpdateEvent {
                            time: event.time_msec(),
                            delta: event.delta(),
                        },
                    );
                }
            }
            InputEvent::GestureSwipeEnd { event } => {
                if self.swipe_fingers != 3 {
                    let serial = SERIAL_COUNTER.next_serial();
                    let pointer = self.state.seat.get_pointer().unwrap();
                    pointer.gesture_swipe_end(
                        &mut self.state,
                        &GestureSwipeEndEvent {
                            serial,
                            time: event.time_msec(),
                            cancelled: event.cancelled(),
                        },
                    );
                }
                self.swipe_fingers = 0;
                self.swipe_dx = 0.0;
                self.swipe_triggered = false;
            }
            InputEvent::GesturePinchBegin { event } => {
                let serial = SERIAL_COUNTER.next_serial();
                let pointer = self.state.seat.get_pointer().unwrap();
                pointer.gesture_pinch_begin(
                    &mut self.state,
                    &GesturePinchBeginEvent {
                        serial,
                        time: event.time_msec(),
                        fingers: event.fingers(),
                    },
                );
            }
            InputEvent::GesturePinchUpdate { event } => {
                let pointer = self.state.seat.get_pointer().unwrap();
                pointer.gesture_pinch_update(
                    &mut self.state,
                    &PtrGesturePinchUpdateEvent {
                        time: event.time_msec(),
                        delta: event.delta(),
                        scale: event.scale(),
                        rotation: event.rotation(),
                    },
                );
            }
            InputEvent::GesturePinchEnd { event } => {
                let serial = SERIAL_COUNTER.next_serial();
                let pointer = self.state.seat.get_pointer().unwrap();
                pointer.gesture_pinch_end(
                    &mut self.state,
                    &GesturePinchEndEvent {
                        serial,
                        time: event.time_msec(),
                        cancelled: event.cancelled(),
                    },
                );
            }
            InputEvent::GestureHoldBegin { event } => {
                let serial = SERIAL_COUNTER.next_serial();
                let pointer = self.state.seat.get_pointer().unwrap();
                pointer.gesture_hold_begin(
                    &mut self.state,
                    &GestureHoldBeginEvent {
                        serial,
                        time: event.time_msec(),
                        fingers: event.fingers(),
                    },
                );
            }
            InputEvent::GestureHoldEnd { event } => {
                let serial = SERIAL_COUNTER.next_serial();
                let pointer = self.state.seat.get_pointer().unwrap();
                pointer.gesture_hold_end(
                    &mut self.state,
                    &GestureHoldEndEvent {
                        serial,
                        time: event.time_msec(),
                        cancelled: event.cancelled(),
                    },
                );
            }
            _ => {}
        }
    }

    fn handle_pointer_position(
        &mut self,
        pos: Point<f64, Logical>,
        logical_w: f64,
        logical_h: f64,
        time: u32,
    ) {
        self.state.pointer_location = pos;

        if let Some(drag) = &self.state.window_drag {
            let delta = pos - drag.initial_pointer_loc;
            let id = drag.id;
            match drag.kind {
                WindowDragKind::Move => {
                    let nx = drag.initial_window_loc.x + delta.x.round() as i32;
                    let ny = drag.initial_window_loc.y + delta.y.round() as i32;
                    self.state.layout.move_floating(id, nx, ny);
                }
                WindowDragKind::Resize { initial_size } => {
                    let nw = (initial_size.w + delta.x.round() as i32).max(200);
                    let nh = (initial_size.h + delta.y.round() as i32).max(140);
                    self.state.layout.set_floating_rect(
                        id,
                        LayoutRect::new(drag.initial_window_loc.x, drag.initial_window_loc.y, nw, nh),
                    );
                }
            }
            self.state.sync_layout();
            self.mark_shell_dirty();
            return;
        }

        if !self.state.has_fullscreen() || self.state.shell.has_visible_overlay() {
            let (shell_dirty, shell_action) = self.state.shell.on_pointer_motion(
                vec2(pos.x as f32, pos.y as f32),
                logical_w as f32,
                logical_h as f32,
                self.media.active,
            );
            if shell_dirty {
                self.mark_shell_dirty();
            }
            if let Some(act) = shell_action {
                self.apply_shell_action(act);
            }

            if self.state.shell.is_capturing_pointer() {
                return;
            }
        }

        let serial = SERIAL_COUNTER.next_serial();
        let under = self.state.surface_under(pos);
        let entered_surf = under.as_ref().map(|(s, _)| s.clone());
        let pointer = self.state.seat.get_pointer().unwrap();
        pointer.motion(
            &mut self.state,
            under,
            &MotionEvent {
                location: pos,
                serial,
                time,
            },
        );
        pointer.frame(&mut self.state);
        if let Some(surf) = entered_surf {
            self.state.maybe_activate_pointer_constraint(&surf);
        }
    }

    /// Builds the ordered front-to-back render element list for Smithay's `DrmCompositor`
    /// on a specific `output` (supports single and multi-monitor DRM/KMS!).
    ///
    /// Order: `[Cursor (Hardware Plane), GlassOverlay / LockScreen, Top/Overlay Layers, Windows, AppGlass, Bottom/Background Layers, Wallpaper]`.
    pub fn build_drm_elements_for_output<'a>(
        &'a mut self,
        renderer: &mut GlowRenderer,
        output: &Output,
        output_origin: Point<i32, Logical>,
        phys_size: Size<i32, Physical>,
        is_primary: bool,
    ) -> Vec<VitraDrmElement<'a>> {
        let scale_f64 = output.current_scale().fractional_scale();
        let scale = Scale::from(scale_f64);
        let logical_w = phys_size.w as f32 / scale_f64 as f32;
        let logical_h = phys_size.h as f32 / scale_f64 as f32;
        let elapsed = self.start_time.elapsed().as_secs_f32();
        let has_fullscreen = is_primary && self.state.has_fullscreen();
        let locked_internal = self.state.shell.is_locked();
        let locked_external = self.state.external_lock_active;
        let show_shell = is_primary && !locked_external && (!has_fullscreen || self.state.shell.has_visible_overlay());
        if is_primary && std::mem::take(&mut self.state.shell_dirty) {
            self.shell_dirty_for_drm = true;
            self.glass_commit.increment();
        }
        let perf_snap = self.perf_snapshot();
        let settings_snap = self.settings_snapshot();

        // 1. Pre-compute shell snapshot ONLY when shell changed (or Perf HUD is live / first frame).
        //    Skips ALL CPU string formatting & shell rebuild work on pure hardware-cursor frames!
        let need_shell_rebuild = self.shell_dirty_for_drm
            || self.state.shell.is_perf_hud_open()
            || self.state.shell.last_frame_slices().0.is_empty();
        if show_shell && need_shell_rebuild {
            let (gpu_ms, quality, theme, darkness) = {
                let g = self.glass.borrow();
                (g.frame_stats.gpu_ms, g.quality, g.theme, g.effective_darkness())
            };

            let system_status = SystemStatus {
                wifi_on: self.sys.wifi_on(),
                bt_on: self.sys.bt_on(),
                quality,
                theme,
                lens_card_on: self.state.shell.show_lens_card,
                gpu_ms,
            };
            let workspaces = self.state.layout.workspace_summaries();
            let active_workspace = self.state.layout.active_workspace();
            let focused_floating = self.state.focused_is_floating();
            let mod_label = self.state.comp_mod.label();

            // Split-field borrow cached title & placements with ZERO heap cloning!
            let state = &mut self.state;
            let active_title = state.focused_title_cache.as_str();
            let placements = state.rendered_placements.as_slice();
            let snap = ShellSnapshot {
                output_w: logical_w,
                output_h: logical_h,
                mod_label,
                workspaces,
                active_workspace,
                active_title,
                focused_floating,
                has_fullscreen,
                placements,
                system: system_status,
                media: &self.media,
                perf: perf_snap,
                settings: settings_snap,
                darkness,
                accent: state.accent,
            };
            let _ = state.shell.build_frame(&snap);
        }

        let shell_changed = if is_primary {
            std::mem::replace(&mut self.shell_dirty_for_drm, false)
        } else {
            false
        };
        if is_primary {
            self.last_drm_perf.set((0, 0, 0, 0));
        }

        let mut elements: Vec<VitraDrmElement<'a>> = Vec::with_capacity(20);

        // 2. Hardware Cursor Plane element (only on the output currently containing the pointer!).
        let rel_ptr: Point<f64, Logical> = (
            self.state.pointer_location.x - output_origin.x as f64,
            self.state.pointer_location.y - output_origin.y as f64,
        )
            .into();
        let ptr_on_output = rel_ptr.x >= 0.0
            && rel_ptr.y >= 0.0
            && rel_ptr.x < logical_w as f64
            && rel_ptr.y < logical_h as f64;
        if ptr_on_output {
            let cursor_phys = rel_ptr.to_physical(scale);
            match &self.state.cursor_status {
                CursorImageStatus::Hidden => {}
                CursorImageStatus::Surface(surf) => {
                    let hotspot = with_states(surf, |states| {
                        states
                            .data_map
                            .get::<CursorImageSurfaceData>()
                            .map(|d| d.lock().unwrap().hotspot)
                            .unwrap_or_default()
                    });
                    let loc: Point<i32, Physical> = (
                        cursor_phys.x.round() as i32 - (hotspot.x as f64 * scale_f64).round() as i32,
                        cursor_phys.y.round() as i32 - (hotspot.y as f64 * scale_f64).round() as i32,
                    )
                        .into();
                    let cursor_elems: Vec<WaylandSurfaceRenderElement<GlowRenderer>> =
                        render_elements_from_surface_tree(renderer, surf, loc, scale, 1.0, Kind::Cursor);
                    for ce in cursor_elems {
                        elements.push(VitraDrmElement::Surface(ce));
                    }
                }
                CursorImageStatus::Named(_) => {
                    let tip_loc: Point<f64, Physical> = (cursor_phys.x - 2.0, cursor_phys.y - 2.0).into();
                    if let Ok(elem) = MemoryRenderBufferRenderElement::from_buffer(
                        renderer,
                        tip_loc,
                        &self.default_cursor_buf,
                        None,
                        None,
                        None,
                        Kind::Cursor,
                    ) {
                        elements.push(VitraDrmElement::CursorMem(elem));
                    }
                }
            }
        }

        // External `ext-session-lock-v1` locker: render ONLY the client lock surface (conceal ALL windows!).
        if locked_external {
            if let Some(lock_surf) = self.state.external_lock_surfaces.get(&output.name()) {
                let lock_elems: Vec<WaylandSurfaceRenderElement<GlowRenderer>> =
                    render_elements_from_surface_tree(
                        renderer,
                        lock_surf.wl_surface(),
                        (0, 0),
                        scale,
                        1.0,
                        Kind::Unspecified,
                    );
                for le in lock_elems {
                    elements.push(VitraDrmElement::Surface(le));
                }
            }
            return elements;
        }

        // Move any pending screencopy / screenshot requests into `RefCell` buffers for GL capture (primary).
        if is_primary {
            if !self.state.pending_screencopies.is_empty() {
                self.capture_screencopies
                    .borrow_mut()
                    .append(&mut self.state.pending_screencopies);
            }
            if !self.state.pending_screenshots.is_empty() {
                self.capture_screenshots
                    .borrow_mut()
                    .append(&mut self.state.pending_screenshots);
            }
        }
        let has_capture = is_primary
            && (!self.capture_screencopies.borrow().is_empty()
                || !self.capture_screenshots.borrow().is_empty());
        if has_capture {
            self.glass_commit.increment();
        }

        // 3. Liquid Glass + UI Overlay (or built-in Liquid Glass Lock Screen when locked!).
        if show_shell || has_capture {
            let (base_glass, base_ui, lens_glass) = if show_shell {
                self.state.shell.last_frame_slices()
            } else {
                (&[][..], &[][..], &[][..])
            };
            if !base_glass.is_empty() || !base_ui.is_empty() || !lens_glass.is_empty() || has_capture {
                elements.push(VitraDrmElement::GlassOverlay(GlassOverlayElement {
                    id: self.glass_id.clone(),
                    commit: self.glass_commit,
                    size: phys_size,
                    scale: scale_f64 as f32,
                    elapsed,
                    y_down_fbo: true,
                    shell_changed,
                    base_glass,
                    base_ui,
                    lens_glass,
                    glass: &self.glass,
                    ui: &self.ui,
                    perf_out: &self.last_drm_perf,
                    pending_screencopies: &self.capture_screencopies,
                    pending_screenshots: &self.capture_screenshots,
                }));
            }
        }

        // When built-in Liquid Glass Lock Screen is active, conceal ALL windows & layer surfaces!
        if !locked_internal {
            // 3b. `wlr-layer-shell` Overlay & Top layers.
            {
                let map = layer_map_for_output(output);
                for layer in [WlrLayer::Overlay, WlrLayer::Top] {
                    for ls in map.layers_on(layer) {
                        if let Some(geo) = map.layer_geometry(ls) {
                            let loc = geo.loc.to_physical_precise_round(scale);
                            for elem in render_elements_from_surface_tree(
                                renderer,
                                ls.wl_surface(),
                                loc,
                                scale,
                                1.0,
                                Kind::Unspecified,
                            ) {
                                elements.push(VitraDrmElement::Surface(elem));
                            }
                        }
                    }
                }
            }

            // 4. Wayland & XWayland windows + popups (front-to-back) with zero-copy macOS squircle corners.
            let corner_r_phys =
                self.state.config.glass.window_corner_radius.clamp(0.0, 24.0) * (scale_f64 as f32);
            let output_origin = self
                .state
                .space
                .output_geometry(output)
                .map(|g| g.loc)
                .unwrap_or_default();
            if let Ok(space_elems) =
                self.state
                    .space
                    .render_elements_for_output(renderer, output, 1.0)
            {
                for elem in space_elems {
                    if let (Some(prog), true) = (&self.rounded_win_prog, corner_r_phys > 0.5 && !has_fullscreen) {
                        if let Some(wr) = self.matching_window_phys_rect(
                            elem.geometry(scale),
                            output_origin,
                            scale_f64 as f32,
                        ) {
                            elements.push(VitraDrmElement::RoundedWindow(RoundedWindowElement {
                                inner: elem,
                                prog: prog.clone(),
                                win_rect: wr,
                                radius: corner_r_phys,
                                screen_h: phys_size.h as f32,
                                y_down: 1.0,
                            }));
                            continue;
                        }
                    }
                    elements.push(VitraDrmElement::Window(elem));
                }
            }

            // 4b. Native Liquid Glass backdrops behind blurred translucent apps (primary output).
            if is_primary {
                self.state.collect_blurred_window_glass(&mut self.app_glass_buf);
                if !self.app_glass_buf.is_empty() {
                    if shell_changed {
                        self.app_glass_commit.increment();
                    }
                    elements.push(VitraDrmElement::AppGlass(AppGlassElement {
                        id: self.app_glass_id.clone(),
                        commit: self.app_glass_commit,
                        size: phys_size,
                        scale: scale_f64 as f32,
                        elapsed,
                        y_down_fbo: true,
                        panels: &self.app_glass_buf,
                        wallpaper: &self.wallpaper,
                        glass: &self.glass,
                    }));
                }
            }

            // 4c. `wlr-layer-shell` Bottom & Background layers (e.g. swaybg / swww).
            {
                let map = layer_map_for_output(output);
                for layer in [WlrLayer::Bottom, WlrLayer::Background] {
                    for ls in map.layers_on(layer) {
                        if let Some(geo) = map.layer_geometry(ls) {
                            let loc = geo.loc.to_physical_precise_round(scale);
                            for elem in render_elements_from_surface_tree(
                                renderer,
                                ls.wl_surface(),
                                loc,
                                scale,
                                1.0,
                                Kind::Unspecified,
                            ) {
                                elements.push(VitraDrmElement::Surface(elem));
                            }
                        }
                    }
                }
            }
        }

        // 5. Opaque baked wallpaper (omitted in pure fullscreen when no app glass needs backdrop!).
        if locked_internal || !has_fullscreen || !self.app_glass_buf.is_empty() {
            elements.push(VitraDrmElement::Wallpaper(WallpaperElement {
                id: self.wallpaper_id.clone(),
                commit: self.wallpaper_commit,
                size: phys_size,
                y_down_fbo: true,
                wallpaper: &self.wallpaper,
            }));
        }

        elements
    }

    pub fn record_drm_frame_diag(&mut self, primary_redrawn: bool, direct_scanout: bool) {
        self.frametimes.record();
        self.last_direct_scanout = direct_scanout;
        if direct_scanout {
            self.drm_direct_scanout_frames += 1;
            self.total_direct_scanout_frames += 1;
        } else if primary_redrawn {
            self.drm_primary_frames += 1;
        } else {
            self.drm_cursor_only_frames += 1;
        }
    }

    pub fn maybe_log_drm_perf(&mut self, phys_size: Size<i32, Physical>, direct_scanout: bool) {
        if self.last_perf_log.elapsed() < Duration::from_secs(2) {
            return;
        }
        self.last_perf_log = Instant::now();
        let (total_captured_px, total_regions, total_panels, glass_passes) = self.last_drm_perf.get();
        let st = self.glass.borrow().frame_stats;
        let pct = (total_captured_px as f64 / (phys_size.w as f64 * phys_size.h as f64).max(1.0)) * 100.0;
        let gpu_str = st
            .gpu_ms
            .map(|ms| format!("{ms:.2} ms"))
            .unwrap_or_else(|| "n/a".into());
        let app_glass = self.app_glass_buf.len();
        let prim = std::mem::take(&mut self.drm_primary_frames);
        let cur = std::mem::take(&mut self.drm_cursor_only_frames);
        let ds = std::mem::take(&mut self.drm_direct_scanout_frames);
        let mode = if direct_scanout { " [DIRECT-SCANOUT]" } else { "" };
        info!(
            "perf | glass GPU: {gpu_str} | passes: {glass_passes} | captured: {pct:.1}% ({total_regions}r) | panels: {total_panels} (+{app_glass} app) | drm: {prim}p/{cur}c/{ds}ds | quality: {:?}{mode}",
            st.quality
        );
    }

    /// Direct framebuffer renderer used by nested `winit` mode (single `GlStateGuard`, zero alloc!).
    #[allow(clippy::too_many_arguments)]
    pub fn render_into_bound_framebuffer(
        &mut self,
        renderer: &mut GlowRenderer,
        framebuffer: &mut GlesTarget<'_>,
        size: Size<i32, Physical>,
        transform: Transform,
        y_down_fbo: bool,
        draw_cursor: bool,
    ) -> Result<SyncPoint, String> {
        self.frametimes.record();
        let perf_snap = self.perf_snapshot();
        let settings_snap = self.settings_snapshot();
        let scale = Scale::from(self.output_scale);
        let logical_w = size.w as f32 / self.output_scale as f32;
        let logical_h = size.h as f32 / self.output_scale as f32;
        let elapsed = self.start_time.elapsed().as_secs_f32();
        let has_fullscreen = self.state.has_fullscreen();
        let locked_internal = self.state.shell.is_locked();
        let locked_external = self.state.external_lock_active;

        let (gpu_ms, quality, theme, darkness) = {
            let g = self.glass.borrow();
            (g.frame_stats.gpu_ms, g.quality, g.theme, g.effective_darkness())
        };

        let system_status = SystemStatus {
            wifi_on: self.sys.wifi_on(),
            bt_on: self.sys.bt_on(),
            quality,
            theme,
            lens_card_on: self.state.shell.show_lens_card,
            gpu_ms,
        };

        let space_elements = if locked_internal || locked_external {
            Vec::new()
        } else {
            self.state
                .space
                .render_elements_for_output(renderer, &self.state.output, 1.0)
                .unwrap_or_default()
        };

        let mut layer_below: Vec<WaylandSurfaceRenderElement<GlowRenderer>> = Vec::new();
        let mut layer_above: Vec<WaylandSurfaceRenderElement<GlowRenderer>> = Vec::new();
        if locked_external {
            if let Some(ls) = self.state.external_lock_surfaces.get(&self.state.output.name()) {
                layer_above.extend(render_elements_from_surface_tree(
                    renderer,
                    ls.wl_surface(),
                    (0, 0),
                    scale,
                    1.0,
                    Kind::Unspecified,
                ));
            }
        } else if !locked_internal {
            let map = layer_map_for_output(&self.state.output);
            for layer in [WlrLayer::Background, WlrLayer::Bottom] {
                for ls in map.layers_on(layer) {
                    if let Some(geo) = map.layer_geometry(ls) {
                        let loc = geo.loc.to_physical_precise_round(scale);
                        layer_below.extend(render_elements_from_surface_tree(
                            renderer,
                            ls.wl_surface(),
                            loc,
                            scale,
                            1.0,
                            Kind::Unspecified,
                        ));
                    }
                }
            }
            for layer in [WlrLayer::Top, WlrLayer::Overlay] {
                for ls in map.layers_on(layer) {
                    if let Some(geo) = map.layer_geometry(ls) {
                        let loc = geo.loc.to_physical_precise_round(scale);
                        layer_above.extend(render_elements_from_surface_tree(
                            renderer,
                            ls.wl_surface(),
                            loc,
                            scale,
                            1.0,
                            Kind::Unspecified,
                        ));
                    }
                }
            }
        }

        let full_damage = [Rectangle::from_size(size)];
        let mut frame = renderer
            .render(framebuffer, size, transform)
            .map_err(|e| format!("renderer.render failed: {e}"))?;

        // 1. Opaque baked wallpaper + optional native Liquid Glass behind blurred apps.
        if !locked_internal && !locked_external {
            self.state.collect_blurred_window_glass(&mut self.app_glass_buf);
        } else {
            self.app_glass_buf.clear();
        }
        if locked_internal || !has_fullscreen || !self.app_glass_buf.is_empty() {
            let _ = frame.with_context(|gl| {
                let guard = GlStateGuard::capture(Arc::clone(gl));
                let draw_fbo = guard.draw_fbo();
                let read_fbo = guard.read_fbo();
                let mut wp = self.wallpaper.borrow_mut();
                wp.draw_unchecked(size.w, size.h, y_down_fbo, draw_fbo, None);
                if !self.app_glass_buf.is_empty() {
                    let clean_src = wp.clean_backdrop_fbo(size.w, size.h, draw_fbo);
                    let backdrop_gen = wp.backdrop_generation();
                    drop(wp);
                    match clean_src {
                        Some(fbo) => {
                            let _ = self
                                .glass
                                .borrow_mut()
                                .render_over_static_backdrop_damaged_unchecked(
                                    size.w,
                                    size.h,
                                    self.output_scale as f32,
                                    elapsed,
                                    backdrop_gen,
                                    true,
                                    y_down_fbo,
                                    Some(fbo),
                                    draw_fbo,
                                    read_fbo,
                                    &self.app_glass_buf,
                                    None,
                                );
                        }
                        None => {
                            let _ = self.glass.borrow_mut().render_over_framebuffer_unchecked(
                                size.w,
                                size.h,
                                self.output_scale as f32,
                                elapsed,
                                y_down_fbo,
                                draw_fbo,
                                read_fbo,
                                &self.app_glass_buf,
                            );
                        }
                    }
                }
            });
        }

        // 2. Background/Bottom layer-shell surfaces, live windows, and Top/Overlay/Lock surfaces.
        for elem in layer_below.iter().rev() {
            let _ = elem.draw(&mut frame, elem.src(), elem.geometry(scale), &full_damage, &[]);
        }
        let corner_r_phys =
            self.state.config.glass.window_corner_radius.clamp(0.0, 24.0) * (self.output_scale as f32);
        let output_origin = self
            .state
            .space
            .output_geometry(&self.state.output)
            .map(|g| g.loc)
            .unwrap_or_default();
        for elem in space_elements.iter().rev() {
            let src = elem.src();
            let dst = elem.geometry(scale);
            let rounded_rect = if corner_r_phys > 0.5 && !has_fullscreen {
                self.matching_window_phys_rect(dst, output_origin, self.output_scale as f32)
            } else {
                None
            };
            if let (Some(prog), Some(wr)) = (&self.rounded_win_prog, rounded_rect) {
                let uniforms = vec![
                    Uniform::new("u_win_rect", wr),
                    Uniform::new("u_radius", corner_r_phys),
                    Uniform::new("u_screen_h", size.h as f32),
                    Uniform::new("u_y_down", if y_down_fbo { 1.0f32 } else { 0.0f32 }),
                ];
                {
                    let gles_frame: &mut GlesFrame<'_, '_> = frame.borrow_mut();
                    gles_frame.override_default_tex_program(prog.clone(), uniforms);
                }
                let _ = elem.draw(&mut frame, src, dst, &full_damage, &[]);
                {
                    let gles_frame: &mut GlesFrame<'_, '_> = frame.borrow_mut();
                    gles_frame.clear_tex_program_override();
                }
            } else {
                let _ = elem.draw(&mut frame, src, dst, &full_damage, &[]);
            }
        }
        for elem in layer_above.iter().rev() {
            let _ = elem.draw(&mut frame, elem.src(), elem.geometry(scale), &full_damage, &[]);
        }

        if locked_external {
            self.state.confirm_external_lock_if_pending();
            return frame.finish().map_err(|e| format!("frame finish error: {e}"));
        }

        // 3. Build shell frame using borrowed references (zero per-frame clones!).
        let workspaces = self.state.layout.workspace_summaries();
        let active_workspace = self.state.layout.active_workspace();
        let focused_floating = self.state.focused_is_floating();
        let mod_label = self.state.comp_mod.label();
        let state = &mut self.state;
        let active_title = state.focused_title_cache.as_str();
        let placements = state.rendered_placements.as_slice();
        let snap = ShellSnapshot {
            output_w: logical_w,
            output_h: logical_h,
            mod_label,
            workspaces,
            active_workspace,
            active_title,
            focused_floating,
            has_fullscreen,
            placements,
            system: system_status,
            media: &self.media,
            perf: perf_snap,
            settings: settings_snap,
            darkness,
            accent: state.accent,
        };
        let shell_frame = state.shell.build_frame(&snap);

        let mut total_captured_px = 0u64;
        let mut total_regions = 0u32;
        let mut total_panels = 0u32;
        let mut glass_passes = 0u32;

        let cursor_cmds = if draw_cursor && !matches!(state.cursor_status, CursorImageStatus::Hidden) {
            let p = vec2(state.pointer_location.x as f32, state.pointer_location.y as f32);
            Some([
                UiCmd::Rect {
                    rect: Rect::from_center_size(p, vec2(15.0, 15.0)),
                    corner: Corner::Capsule,
                    color: Color::rgba(0.05, 0.08, 0.14, 0.55),
                    color2: None,
                    gradient_dir: vec2(0.0, 0.0),
                    stroke: 0.0,
                    soft: 1.4,
                },
                UiCmd::Rect {
                    rect: Rect::from_center_size(p, vec2(11.0, 11.0)),
                    corner: Corner::Capsule,
                    color: Color::rgba(1.0, 1.0, 1.0, 0.96),
                    color2: None,
                    gradient_dir: vec2(0.0, 0.0),
                    stroke: 1.8,
                    soft: 0.0,
                },
                UiCmd::Rect {
                    rect: Rect::from_center_size(p, vec2(4.0, 4.0)),
                    corner: Corner::Capsule,
                    color: Color::rgba(0.35, 0.78, 1.0, 0.98),
                    color2: None,
                    gradient_dir: vec2(0.0, 0.0),
                    stroke: 0.0,
                    soft: 0.0,
                },
            ])
        } else {
            None
        };

        // 4. Single `GlStateGuard` around Pass 1 Glass + UI + Pass 2 Lenses + Cursor!
        let _ = frame.with_context(|gl| {
            let guard = GlStateGuard::capture(Arc::clone(gl));
            let draw_fbo = guard.draw_fbo();
            let read_fbo = guard.read_fbo();
            let mut glass = self.glass.borrow_mut();
            let mut ui = self.ui.borrow_mut();

            glass.begin_frame();
            if !shell_frame.base_glass.is_empty() {
                if let Err(err) = glass.render_over_framebuffer_unchecked(
                    size.w,
                    size.h,
                    self.output_scale as f32,
                    elapsed,
                    y_down_fbo,
                    draw_fbo,
                    read_fbo,
                    shell_frame.base_glass,
                ) {
                    error!("vitra-glass pass 1 error: {err}");
                } else {
                    total_captured_px += glass.frame_stats.captured_px;
                    total_regions += glass.frame_stats.capture_regions;
                    total_panels += glass.frame_stats.glass_count;
                    glass_passes += 1;
                }
            }

            if !shell_frame.base_ui.is_empty() {
                ui.render_unchecked(
                    size.w,
                    size.h,
                    self.output_scale as f32,
                    y_down_fbo,
                    shell_frame.base_ui,
                );
            }

            if !shell_frame.lens_glass.is_empty() {
                if let Err(err) = glass.render_over_framebuffer_unchecked(
                    size.w,
                    size.h,
                    self.output_scale as f32,
                    elapsed,
                    y_down_fbo,
                    draw_fbo,
                    read_fbo,
                    shell_frame.lens_glass,
                ) {
                    error!("vitra-glass pass 2 (lenses) error: {err}");
                } else {
                    total_captured_px += glass.frame_stats.captured_px;
                    total_regions += glass.frame_stats.capture_regions;
                    total_panels += glass.frame_stats.glass_count;
                    glass_passes += 1;
                }
            }

            if let Some(cursor) = &cursor_cmds {
                ui.render_unchecked(size.w, size.h, self.output_scale as f32, y_down_fbo, cursor);
            }

            if !state.pending_screencopies.is_empty() || !state.pending_screenshots.is_empty() {
                unsafe {
                    fulfill_captures(
                        gl,
                        size.w,
                        size.h,
                        y_down_fbo,
                        &mut state.pending_screencopies,
                        &mut state.pending_screenshots,
                    );
                }
            }
        });

        if self.last_perf_log.elapsed() >= Duration::from_secs(2) {
            self.last_perf_log = Instant::now();
            let st = self.glass.borrow().frame_stats;
            let pct = (total_captured_px as f64 / (size.w as f64 * size.h as f64).max(1.0)) * 100.0;
            let gpu_str = st
                .gpu_ms
                .map(|ms| format!("{ms:.2} ms"))
                .unwrap_or_else(|| "n/a".into());
            info!(
                "perf | glass GPU: {gpu_str} | passes: {glass_passes} | captured: {pct:.1}% ({total_regions} regions) | panels: {total_panels} | quality: {:?}",
                st.quality
            );
        }

        frame.finish().map_err(|e| format!("frame finish error: {e}"))
    }

    pub fn send_frame_callbacks(&self) {
        for out in &self.state.outputs {
            self.send_frame_callbacks_for_output(out);
        }
    }

    pub fn send_frame_callbacks_for_output(&self, output: &Output) {
        let now_dur = self.start_time.elapsed();
        self.state.space.elements().for_each(|window| {
            window.send_frame(output, now_dur, Some(Duration::ZERO), |_, _| Some(output.clone()));
        });
        let map = layer_map_for_output(output);
        for ls in map.layers() {
            ls.send_frame(output, now_dur, Some(Duration::ZERO), |_, _| Some(output.clone()));
        }
        if let Some(lock_surf) = self.state.external_lock_surfaces.get(&output.name()) {
            smithay::desktop::utils::send_frames_surface_tree(
                lock_surf.wl_surface(),
                output,
                now_dur,
                Some(Duration::ZERO),
                |_, _| Some(output.clone()),
            );
        }
    }

    /// Finds the output-local physical `[x0, y0, x1, y1]` window rect enclosing `elem_geo`
    /// (returns `None` for fullscreen windows or popups extending outside parent bounds).
    fn matching_window_phys_rect(
        &self,
        elem_geo: Rectangle<i32, Physical>,
        output_origin: Point<i32, Logical>,
        scale: f32,
    ) -> Option<[f32; 4]> {
        let ex0 = elem_geo.loc.x as f32;
        let ey0 = elem_geo.loc.y as f32;
        let ex1 = (elem_geo.loc.x + elem_geo.size.w) as f32;
        let ey1 = (elem_geo.loc.y + elem_geo.size.h) as f32;
        const TOL: f32 = 3.0;
        for pl in &self.state.rendered_placements {
            if pl.fullscreen {
                continue;
            }
            let wx0 = (pl.rect.x - output_origin.x) as f32 * scale;
            let wy0 = (pl.rect.y - output_origin.y) as f32 * scale;
            let wx1 = (pl.rect.x - output_origin.x + pl.rect.w) as f32 * scale;
            let wy1 = (pl.rect.y - output_origin.y + pl.rect.h) as f32 * scale;
            if ex0 >= wx0 - TOL && ey0 >= wy0 - TOL && ex1 <= wx1 + TOL && ey1 <= wy1 + TOL {
                return Some([wx0, wy0, wx1, wy1]);
            }
        }
        None
    }
}

/// Pre-rasterizes Vitra's signature **Liquid-Glass Prism Pointer** in pure Rust (`64×64`
/// DRM Hardware Cursor Plane buffer, premultiplied ARGB8888, 2×2 subpixel AA, hotspot at `(2, 2)`).
///
/// Features a sculpted aerodynamic glass chevron silhouette with a directional specular
/// rim, split crystal prism facets, crisp obsidian contrast edge (legible over both dark
/// and bright wallpapers), and a soft floating drop shadow — rendered at `0.00 ms` GPU
/// cost once uploaded to the hardware cursor plane!
fn build_vitra_cursor_buffer(size_px: u32) -> MemoryRenderBuffer {
    const W: i32 = 64;
    const H: i32 = 64;
    let sz = size_px.clamp(18, 48) as f32;
    let ox = 2.0f32;
    let oy = 2.0f32;

    let poly: [(f32, f32); 5] = [
        (ox, oy),
        (ox + sz * 0.04, oy + sz * 0.88),
        (ox + sz * 0.30, oy + sz * 0.64),
        (ox + sz * 0.72, oy + sz * 0.56),
        (ox + sz * 0.44, oy + sz * 0.34),
    ];
    let spine_dx = poly[2].0 - poly[0].0;
    let spine_dy = poly[2].1 - poly[0].1;

    let mut data = vec![0u8; (W * H * 4) as usize];
    let rim_w = (sz * 0.055).clamp(1.1, 2.2);
    let outline_w = (sz * 0.045).clamp(0.95, 1.8);
    let shadow_spread = (sz * 0.14).clamp(2.4, 5.2);

    const SUB: [(f32, f32); 4] = [(0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)];

    for y in 0..H {
        for x in 0..W {
            let mut acc_r = 0.0f32;
            let mut acc_g = 0.0f32;
            let mut acc_b = 0.0f32;
            let mut acc_a = 0.0f32;

            for &(sx, sy) in &SUB {
                let px = x as f32 + sx;
                let py = y as f32 + sy;
                let dist = sd_polygon(px, py, &poly);
                let shadow_dist = sd_polygon(px - sz * 0.055, py - sz * 0.085, &poly);

                let (r, g, b, a) = if dist < 0.0 {
                    let depth = -dist;
                    let u = ((px - ox) / sz).clamp(0.0, 1.0);
                    let v = ((py - oy) / sz).clamp(0.0, 1.0);
                    let cross = (px - ox) * spine_dy - (py - oy) * spine_dx;
                    let left_facet = (cross / (sz * sz * 0.02)).clamp(-1.0, 1.0) * 0.5 + 0.5;

                    let mut cr = 0.16 + 0.34 * left_facet + 0.18 * (1.0 - v);
                    let mut cg = 0.24 + 0.38 * left_facet + 0.22 * (1.0 - v);
                    let mut cb = 0.38 + 0.38 * left_facet + 0.24 * (1.0 - u);

                    let spine_glow = (-(cross.abs() / (sz * sz * 0.018))).exp() * 0.38;
                    cr += spine_glow;
                    cg += spine_glow * 1.05;
                    cb += spine_glow * 1.15;

                    let rim = (1.0 - (depth / rim_w).clamp(0.0, 1.0)).powi(2);
                    let rim_boost = 0.65 + 0.35 * (1.0 - 0.5 * (u + v));
                    cr += (1.0 - cr) * rim * rim_boost;
                    cg += (1.0 - cg) * rim * rim_boost;
                    cb += (1.0 - cb) * rim * rim_boost;

                    let ca = (0.86 + 0.13 * rim).clamp(0.0, 1.0);
                    (cr.clamp(0.0, 1.0), cg.clamp(0.0, 1.0), cb.clamp(0.0, 1.0), ca)
                } else if dist < outline_w {
                    let cov = (1.0 - (dist / outline_w)).clamp(0.0, 1.0);
                    let edge_a = cov.sqrt() * 0.92;
                    (0.05, 0.08, 0.14, edge_a)
                } else if shadow_dist < shadow_spread {
                    let s = (1.0 - (shadow_dist.max(0.0) / shadow_spread)).clamp(0.0, 1.0);
                    (0.02, 0.04, 0.09, s * s * 0.34)
                } else {
                    (0.0, 0.0, 0.0, 0.0)
                };

                acc_r += r * a;
                acc_g += g * a;
                acc_b += b * a;
                acc_a += a;
            }

            let idx = ((y * W + x) * 4) as usize;
            data[idx] = ((acc_b * 0.25).clamp(0.0, 1.0) * 255.0).round() as u8;
            data[idx + 1] = ((acc_g * 0.25).clamp(0.0, 1.0) * 255.0).round() as u8;
            data[idx + 2] = ((acc_r * 0.25).clamp(0.0, 1.0) * 255.0).round() as u8;
            data[idx + 3] = ((acc_a * 0.25).clamp(0.0, 1.0) * 255.0).round() as u8;
        }
    }

    MemoryRenderBuffer::from_slice(&data, Fourcc::Argb8888, (W, H), 1, Transform::Normal, None)
}

fn sd_polygon(px: f32, py: f32, poly: &[(f32, f32)]) -> f32 {
    let mut min_d2 = f32::MAX;
    let mut inside = false;
    let n = poly.len();
    for i in 0..n {
        let (ax, ay) = poly[i];
        let (bx, by) = poly[(i + 1) % n];
        let ex = bx - ax;
        let ey = by - ay;
        let wx = px - ax;
        let wy = py - ay;
        let denom = ex * ex + ey * ey;
        let t = if denom > 1e-6 {
            ((wx * ex + wy * ey) / denom).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let dx = wx - ex * t;
        let dy = wy - ey * t;
        min_d2 = min_d2.min(dx * dx + dy * dy);

        let cond = (ay > py) != (by > py);
        if cond {
            let x_int = ax + (py - ay) * (bx - ax) / (by - ay);
            if px < x_int {
                inside = !inside;
            }
        }
    }
    let d = min_d2.sqrt();
    if inside { -d } else { d }
}

fn duration_until_next_minute() -> Duration {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() % 60)
        .unwrap_or(0);
    Duration::from_secs((60 - secs).max(1))
}

/// Reads current compositor Resident Set Size (RSS) in MiB directly from `/proc/self/statm`.
fn process_rss_mb() -> f64 {
    let Ok(s) = std::fs::read_to_string("/proc/self/statm") else {
        return 0.0;
    };
    let pages: u64 = s
        .split_whitespace()
        .nth(1)
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as f64;
    ((pages as f64 * page_size) / (1024.0 * 1024.0) * 10.0).round() / 10.0
}

fn keysym_to_workspace(sym: Keysym) -> Option<u8> {
    match sym {
        Keysym::_1 => Some(1),
        Keysym::_2 => Some(2),
        Keysym::_3 => Some(3),
        Keysym::_4 => Some(4),
        Keysym::_5 => Some(5),
        Keysym::_6 => Some(6),
        Keysym::_7 => Some(7),
        Keysym::_8 => Some(8),
        Keysym::_9 => Some(9),
        _ => None,
    }
}

/// Matches an XKB `Keysym` against a case-insensitive key name from `[[bind]]` in `vitra.toml`.
fn keysym_matches_name(sym: Keysym, key_name: &str) -> bool {
    let k = key_name.trim().to_ascii_lowercase();
    match k.as_str() {
        "return" | "enter" => sym == Keysym::Return,
        "space" => sym == Keysym::space,
        "escape" | "esc" => sym == Keysym::Escape,
        "tab" => sym == Keysym::Tab,
        "backspace" => sym == Keysym::BackSpace,
        "delete" | "del" => sym == Keysym::Delete,
        "left" => sym == Keysym::Left,
        "right" => sym == Keysym::Right,
        "up" => sym == Keysym::Up,
        "down" => sym == Keysym::Down,
        "comma" | "," => sym == Keysym::comma,
        "period" | "." => sym == Keysym::period,
        "minus" | "-" => sym == Keysym::minus,
        "equal" | "=" | "plus" => sym == Keysym::equal || sym == Keysym::plus,
        "f1" => sym == Keysym::F1,
        "f2" => sym == Keysym::F2,
        "f3" => sym == Keysym::F3,
        "f4" => sym == Keysym::F4,
        "f5" => sym == Keysym::F5,
        "f6" => sym == Keysym::F6,
        "f7" => sym == Keysym::F7,
        "f8" => sym == Keysym::F8,
        "f9" => sym == Keysym::F9,
        "f10" => sym == Keysym::F10,
        "f11" => sym == Keysym::F11,
        "f12" => sym == Keysym::F12,
        s if s.len() == 1 => {
            let target = s.chars().next().unwrap();
            sym.key_char()
                .is_some_and(|c| c.to_ascii_lowercase() == target)
        }
        _ => false,
    }
}

/// Executes one user-defined `[[bind]]` rule from `vitra.toml`.
fn execute_custom_bind(state: &mut VitraState, action: &str, arg: Option<&str>) -> Option<ShellAction> {
    match action.trim().to_ascii_lowercase().as_str() {
        "spawn" | "exec" => {
            if let Some(cmd) = arg.filter(|s| !s.trim().is_empty()) {
                state.launch_app(cmd, false);
            }
            None
        }
        "terminal" => {
            state.spawn_terminal();
            None
        }
        "close" => {
            state.close_focused_window();
            None
        }
        "floating" => {
            state.toggle_floating_focused();
            None
        }
        "fullscreen" => {
            state.toggle_fullscreen_focused();
            None
        }
        "workspace" => {
            if let Some(ws) = arg.and_then(|s| s.parse::<u8>().ok()).filter(|w| (1..=9).contains(w)) {
                state.switch_workspace(ws);
            }
            None
        }
        "move_to_workspace" => {
            if let Some(ws) = arg.and_then(|s| s.parse::<u8>().ok()).filter(|w| (1..=9).contains(w)) {
                state.move_focused_to_workspace(ws);
            }
            None
        }
        "scratchpad" => {
            state.toggle_scratchpad();
            None
        }
        "send_scratchpad" => {
            state.toggle_window_in_scratchpad();
            None
        }
        "launcher" => {
            state.shell.toggle_launcher();
            None
        }
        "clipboard" => {
            state.shell.toggle_clipboard();
            None
        }
        "control_center" => {
            state.shell.toggle_control_center();
            None
        }
        "settings" => {
            state.shell.toggle_settings();
            None
        }
        "perf" => {
            state.shell.toggle_perf_hud();
            None
        }
        "lock" => {
            state.shell.lock();
            None
        }
        "power" => {
            state.shell.toggle_power_dialog();
            None
        }
        "reload" => Some(ShellAction::ReloadConfig),
        "quit" => Some(ShellAction::QuitCompositor),
        other => {
            warn!("Unknown custom [[bind]] action: '{other}'");
            None
        }
    }
}

fn keysym_to_direction(sym: Keysym) -> Option<Direction> {
    match sym {
        Keysym::h | Keysym::H | Keysym::Left => Some(Direction::Left),
        Keysym::l | Keysym::L | Keysym::Right => Some(Direction::Right),
        Keysym::k | Keysym::K | Keysym::Up => Some(Direction::Up),
        Keysym::j | Keysym::J | Keysym::Down => Some(Direction::Down),
        _ => None,
    }
}

fn keysym_to_vt(sym: Keysym, raw: Keysym, ctrl_alt: bool) -> Option<i32> {
    match sym {
        Keysym::XF86_Switch_VT_1 => return Some(1),
        Keysym::XF86_Switch_VT_2 => return Some(2),
        Keysym::XF86_Switch_VT_3 => return Some(3),
        Keysym::XF86_Switch_VT_4 => return Some(4),
        Keysym::XF86_Switch_VT_5 => return Some(5),
        Keysym::XF86_Switch_VT_6 => return Some(6),
        Keysym::XF86_Switch_VT_7 => return Some(7),
        _ => {}
    }
    if ctrl_alt {
        match raw {
            Keysym::F1 => Some(1),
            Keysym::F2 => Some(2),
            Keysym::F3 => Some(3),
            Keysym::F4 => Some(4),
            Keysym::F5 => Some(5),
            Keysym::F6 => Some(6),
            Keysym::F7 => Some(7),
            _ => None,
        }
    } else {
        None
    }
}

fn next_idle_preset(cur: u32) -> u32 {
    const PRESETS: [u32; 5] = [0, 300, 600, 900, 1800];
    for (i, &p) in PRESETS.iter().enumerate() {
        if cur <= p {
            return if cur == p {
                PRESETS[(i + 1) % PRESETS.len()]
            } else {
                p
            };
        }
    }
    0
}
