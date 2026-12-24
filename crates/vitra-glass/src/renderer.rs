//! High-performance OpenGL ES 3.2 Liquid Glass renderer.
//!
//! Designed to execute inside any Wayland compositor's GLES context (Smithay
//! `GlowRenderer` / `GlesRenderer`) with:
//! - Regional backdrop capture & scissored 6-level tent mip pyramid (no full-screen blur!)
//! - Zero per-frame heap allocations in the hot path
//! - Non-blocking async GPU luminance stats for adaptive glass darkness
//! - Complete GL state save/restore so the host compositor is never disturbed

use std::collections::HashMap;
use std::sync::Arc;

use bytemuck::{Pod, Zeroable};
use glow::HasContext;
use tracing::{debug, warn};

use crate::material::{Glass, GlassTheme, Material, Quality};
use crate::math::{Color, Vec2, lerp};
use crate::shaders::{BLUR_FS, BLUR_VS, GLASS_FS, GLASS_VS, STATS_CS};

const MIPS: i32 = 6;
const PAD: i32 = 32;
const MAX_PROBES: usize = 256;
const DEFAULT_GLASS_TINT: f32 = 0.5;
const AUTO_OVER: u32 = 3;
const AUTO_UNDER: u32 = 120;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GlobalsUbo {
    size: [f32; 2],
    tex_size: [f32; 2],
    light: [f32; 2],
    time: f32,
    ppp: f32,
    quality: f32,
    y_sign: f32,
    _pad: [f32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct StatInfoUbo {
    tex_size: [f32; 2],
    size: [f32; 2],
    count: u32,
    _pad: [u32; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GShapeGpu {
    center: [f32; 2],
    half_ext: [f32; 2],
    radius: [f32; 2],
    power: f32,
    _pad0: f32,
    tint: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GlassGpu {
    bounds: [f32; 4],
    clip: [f32; 4],
    tint_params: [f32; 4],
    shape_start: u32,
    shape_count: u32,
    mask: u32,
    fuse: f32,

    inner_amount: f32,
    inner_height: f32,
    outer_amount: f32,
    outer_height: f32,

    dispersion: f32,
    blur: f32,
    magnify: f32,
    opacity: f32,

    face_lo: f32,
    face_hi: f32,
    saturation: f32,
    light_bend: f32,

    rim: f32,
    rim_width: f32,
    dark_edge: f32,
    light_spill: f32,

    inner_glow: f32,
    inner_shadow: f32,
    brightness: f32,
    rim_base: f32,

    pinch: f32,
    pinch_width: f32,
    origin: [f32; 2],

    shadow: f32,
    shadow_radius: f32,
    shadow_y: f32,
    shadow_tint: f32,

    glow_pos: [f32; 2],
    glow: f32,
    glow_radius: f32,

    interior: [f32; 4],
}

#[derive(Clone, Copy, Debug)]
struct PxRect {
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
}

impl PxRect {
    fn intersects(&self, o: &Self, margin: i32) -> bool {
        self.x0 - margin < o.x1 && self.x1 + margin > o.x0 && self.y0 - margin < o.y1 && self.y1 + margin > o.y0
    }

    fn union(&self, o: &Self) -> Self {
        Self {
            x0: self.x0.min(o.x0),
            y0: self.y0.min(o.y0),
            x1: self.x1.max(o.x1),
            y1: self.y1.max(o.y1),
        }
    }

    fn align_and_clamp(self, max_w: i32, max_h: i32) -> Self {
        let x0 = (self.x0 / PAD * PAD).clamp(0, max_w);
        let y0 = (self.y0 / PAD * PAD).clamp(0, max_h);
        let x1 = (((self.x1 + PAD - 1) / PAD) * PAD).clamp(x0, max_w);
        let y1 = (((self.y1 + PAD - 1) / PAD) * PAD).clamp(y0, max_h);
        Self { x0, y0, x1, y1 }
    }

    fn area(&self) -> u64 {
        ((self.x1 - self.x0).max(0) as u64) * ((self.y1 - self.y0).max(0) as u64)
    }
}

/// Telemetry from the last glass pass.
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameStats {
    pub glass_count: u32,
    pub captured_px: u64,
    pub capture_regions: u32,
    pub gpu_ms: Option<f32>,
    pub quality: Quality,
}

#[derive(Default)]
struct AutoQuality {
    step: u32,
    over: u32,
    under: u32,
}

impl AutoQuality {
    fn feed(&mut self, ms: f32) -> bool {
        let budget = Quality::AUTO_BUDGET_MS;
        if ms > budget {
            self.under = 0;
            self.over += 1;
            if self.over >= AUTO_OVER && self.step < 2 {
                self.step += 1;
                self.over = 0;
                return true;
            }
        } else if ms * 1.8 < budget {
            self.over = 0;
            self.under += 1;
            if self.under >= AUTO_UNDER && self.step > 0 {
                self.step -= 1;
                self.under = 0;
                return true;
            }
        } else {
            self.over = 0;
            self.under = 0;
        }
        false
    }
}

struct BackdropTargets {
    screen_w: i32,
    screen_h: i32,
    tex_w: i32,
    tex_h: i32,
    texture: glow::Texture,
    mip_fbos: [glow::Framebuffer; MIPS as usize],
}

impl BackdropTargets {
    unsafe fn new(gl: &glow::Context, screen_w: i32, screen_h: i32) -> Result<Self, String> {
        let tex_w = ((screen_w + PAD - 1) / PAD * PAD).max(PAD);
        let tex_h = ((screen_h + PAD - 1) / PAD * PAD).max(PAD);

        let texture = unsafe { gl.create_texture().map_err(|e| format!("create backdrop texture: {e}"))? };
        unsafe {
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            gl.tex_storage_2d(glow::TEXTURE_2D, MIPS, glow::RGBA8, tex_w, tex_h);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR_MIPMAP_LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
        }

        let mut mip_fbos = Vec::with_capacity(MIPS as usize);
        for level in 0..MIPS {
            let fbo = unsafe { gl.create_framebuffer().map_err(|e| format!("create mip fbo {level}: {e}"))? };
            unsafe {
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
                gl.framebuffer_texture_2d(
                    glow::FRAMEBUFFER,
                    glow::COLOR_ATTACHMENT0,
                    glow::TEXTURE_2D,
                    Some(texture),
                    level,
                );
                let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
                if status != glow::FRAMEBUFFER_COMPLETE {
                    return Err(format!("backdrop mip {level} FBO incomplete: 0x{status:x}"));
                }
            }
            mip_fbos.push(fbo);
        }

        Ok(Self {
            screen_w,
            screen_h,
            tex_w,
            tex_h,
            texture,
            mip_fbos: mip_fbos.try_into().expect("exact mip count"),
        })
    }

    unsafe fn destroy(self, gl: &glow::Context) {
        unsafe {
            for fbo in self.mip_fbos {
                gl.delete_framebuffer(fbo);
            }
            gl.delete_texture(self.texture);
        }
    }
}

/// RAII guard that captures the host compositor's GLES state ONCE and restores
/// it cleanly on drop.
///
/// Using a single `GlStateGuard` around `WallpaperRenderer`, `GlassRenderer`
/// (Pass 1 + Pass 2), and `UiRenderer` eliminates ~35 redundant synchronous
/// `glGetIntegerv` / `glIsEnabled` pipeline stalls per frame.
pub struct GlStateGuard {
    gl: Arc<glow::Context>,
    draw_fbo: i32,
    read_fbo: i32,
    prog: i32,
    vao: i32,
    active_tex: i32,
    viewport: [i32; 4],
    scissor_box: [i32; 4],
    scissor: bool,
    blend: bool,
    blend_src_rgb: i32,
    blend_dst_rgb: i32,
    blend_src_a: i32,
    blend_dst_a: i32,
}

impl GlStateGuard {
    /// Captures the current GLES state on `gl`.
    pub fn capture(gl: Arc<glow::Context>) -> Self {
        unsafe {
            let draw_fbo = gl.get_parameter_i32(glow::DRAW_FRAMEBUFFER_BINDING);
            let read_fbo = gl.get_parameter_i32(glow::READ_FRAMEBUFFER_BINDING);
            let prog = gl.get_parameter_i32(glow::CURRENT_PROGRAM);
            let vao = gl.get_parameter_i32(glow::VERTEX_ARRAY_BINDING);
            let active_tex = gl.get_parameter_i32(glow::ACTIVE_TEXTURE);
            let mut viewport = [0i32; 4];
            gl.get_parameter_i32_slice(glow::VIEWPORT, &mut viewport);
            let mut scissor_box = [0i32; 4];
            gl.get_parameter_i32_slice(glow::SCISSOR_BOX, &mut scissor_box);
            let scissor = gl.is_enabled(glow::SCISSOR_TEST);
            let blend = gl.is_enabled(glow::BLEND);
            let blend_src_rgb = gl.get_parameter_i32(glow::BLEND_SRC_RGB);
            let blend_dst_rgb = gl.get_parameter_i32(glow::BLEND_DST_RGB);
            let blend_src_a = gl.get_parameter_i32(glow::BLEND_SRC_ALPHA);
            let blend_dst_a = gl.get_parameter_i32(glow::BLEND_DST_ALPHA);

            Self {
                gl,
                draw_fbo,
                read_fbo,
                prog,
                vao,
                active_tex,
                viewport,
                scissor_box,
                scissor,
                blend,
                blend_src_rgb,
                blend_dst_rgb,
                blend_src_a,
                blend_dst_a,
            }
        }
    }

    #[inline]
    pub fn draw_fbo(&self) -> Option<glow::Framebuffer> {
        fbo_from_i32(self.draw_fbo)
    }

    #[inline]
    pub fn read_fbo(&self) -> Option<glow::Framebuffer> {
        fbo_from_i32(self.read_fbo)
    }
}

impl Drop for GlStateGuard {
    fn drop(&mut self) {
        unsafe {
            let gl = &self.gl;
            gl.bind_buffer(glow::UNIFORM_BUFFER, None);
            gl.bind_buffer(glow::SHADER_STORAGE_BUFFER, None);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.active_texture(self.active_tex as u32);
            gl.bind_vertex_array(vao_from_i32(self.vao));
            gl.use_program(prog_from_i32(self.prog));
            gl.viewport(self.viewport[0], self.viewport[1], self.viewport[2], self.viewport[3]);
            gl.scissor(
                self.scissor_box[0],
                self.scissor_box[1],
                self.scissor_box[2],
                self.scissor_box[3],
            );
            if self.scissor {
                gl.enable(glow::SCISSOR_TEST);
            } else {
                gl.disable(glow::SCISSOR_TEST);
            }
            if self.blend {
                gl.enable(glow::BLEND);
            } else {
                gl.disable(glow::BLEND);
            }
            gl.blend_func_separate(
                self.blend_src_rgb as u32,
                self.blend_dst_rgb as u32,
                self.blend_src_a as u32,
                self.blend_dst_a as u32,
            );
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, fbo_from_i32(self.draw_fbo));
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, fbo_from_i32(self.read_fbo));
        }
    }
}

/// Persistent 4-slot GPU timer query ring that accurately sums multi-pass
/// frames (Pass 1 + Pass 2) without ever stalling the CPU/GPU pipeline.
struct GpuTimer {
    queries: [glow::Query; 4],
    slot_frame: [Option<u64>; 4],
    running: Option<(usize, u64)>,
    current_frame: u64,
    accum_frame: Option<u64>,
    accum_ms: f32,
}

impl GpuTimer {
    unsafe fn new(gl: &glow::Context) -> Option<Self> {
        let q0 = unsafe { gl.create_query().ok()? };
        let q1 = unsafe { gl.create_query().ok()? };
        let q2 = unsafe { gl.create_query().ok()? };
        let q3 = unsafe { gl.create_query().ok()? };
        Some(Self {
            queries: [q0, q1, q2, q3],
            slot_frame: [None; 4],
            running: None,
            current_frame: 1,
            accum_frame: None,
            accum_ms: 0.0,
        })
    }

    fn begin_frame(&mut self) {
        self.current_frame = self.current_frame.wrapping_add(1).max(1);
    }

    unsafe fn poll_completed(&mut self, gl: &glow::Context) -> Option<f32> {
        let mut completed_total = None;

        // Collect all finished queries belonging to frames strictly older than `current_frame`.
        loop {
            let oldest_frame = self
                .slot_frame
                .iter()
                .flatten()
                .copied()
                .filter(|&f| f != self.current_frame)
                .min();

            let Some(frame_id) = oldest_frame else { break };

            // Wait until every query slot tagged with `frame_id` has results available.
            let mut all_ready = true;
            for i in 0..4 {
                if self.slot_frame[i] == Some(frame_id) {
                    let avail =
                        unsafe { gl.get_query_parameter_u32(self.queries[i], glow::QUERY_RESULT_AVAILABLE) };
                    if avail == 0 {
                        all_ready = false;
                        break;
                    }
                }
            }
            if !all_ready {
                break;
            }

            let mut sum_ns = 0u64;
            for i in 0..4 {
                if self.slot_frame[i] == Some(frame_id) {
                    let ns = unsafe { gl.get_query_parameter_u32(self.queries[i], glow::QUERY_RESULT) };
                    sum_ns += ns as u64;
                    self.slot_frame[i] = None;
                }
            }
            let ms = sum_ns as f32 / 1_000_000.0;
            self.accum_frame = Some(frame_id);
            self.accum_ms = ms;
            completed_total = Some(ms);
        }

        completed_total
    }

    unsafe fn begin(&mut self, gl: &glow::Context) {
        if self.running.is_some() {
            return;
        }
        if let Some(slot) = self.slot_frame.iter().position(|f| f.is_none()) {
            unsafe { gl.begin_query(glow::TIME_ELAPSED, self.queries[slot]) };
            self.running = Some((slot, self.current_frame));
        }
    }

    unsafe fn end(&mut self, gl: &glow::Context) {
        if let Some((slot, frame_id)) = self.running.take() {
            unsafe { gl.end_query(glow::TIME_ELAPSED) };
            self.slot_frame[slot] = Some(frame_id);
        }
    }
}

/// Adaptive luminance state cached per glass `id`.
#[derive(Clone, Copy, Debug)]
struct AdaptiveState {
    darkness: f32,
    shadow_boost: f32,
}

/// OpenGL ES 3.2 Liquid Glass optical renderer.
pub struct GlassRenderer {
    gl: Arc<glow::Context>,
    blur_prog: glow::Program,
    blur_max_uv_loc: Option<glow::UniformLocation>,
    glass_prog: glow::Program,
    stats_prog: Option<glow::Program>,
    empty_vao: glow::VertexArray,
    globals_ubo: glow::Buffer,
    stat_info_ubo: glow::Buffer,
    glasses_ssbo: glow::Buffer,
    gshapes_ssbo: glow::Buffer,
    probes_ssbo: glow::Buffer,
    stats_ssbo: glow::Buffer,
    glasses_cap: usize,
    gshapes_cap: usize,
    targets: Option<BackdropTargets>,
    /// Dedicated pre-blurred mip pyramid cached ONCE per static wallpaper generation
    /// so translucent `AppGlass` terminals cost < 0.10 ms GPU per keystroke (0 blur passes!).
    static_targets: Option<BackdropTargets>,
    static_backdrop_key: Option<(u64, i32, i32)>,
    timer: Option<GpuTimer>,

    // Async luminance readback state (zero CPU/GPU stall).
    stats_fence: Option<glow::Fence>,
    pending_probe_ids: Vec<u64>,
    adaptive_map: HashMap<u64, AdaptiveState>,

    // Pre-allocated scratch buffers (zero per-frame heap allocations).
    glass_scratch: Vec<GlassGpu>,
    gshape_scratch: Vec<GShapeGpu>,
    probe_rects: Vec<[f32; 4]>,
    probe_ids: Vec<u64>,
    captures: Vec<PxRect>,

    pub light_dir: Vec2,
    pub quality: Quality,
    /// Harmonized theme mode (`Dark` / `Light` / `Auto`) applied uniformly to every glass panel.
    pub theme: GlassTheme,
    /// Harmonized global darkness used in `GlassTheme::Auto` (smoothly averaged across desktop probes).
    global_darkness: f32,
    stats_frame_counter: u32,
    /// Global frost/tint response (`0.0` crystal clear .. `0.5` balanced preset .. `1.0` heavy frost).
    pub glass_frost: f32,
    auto: AutoQuality,
    smoothed_gpu_ms: Option<f32>,
    pub frame_stats: FrameStats,
}

impl GlassRenderer {
    /// Initializes shaders, persistent buffers, and optional GPU timer queries
    /// on the currently current OpenGL ES 3.2 context.
    pub fn new(gl: Arc<glow::Context>) -> Result<Self, String> {
        unsafe {
            let version = gl.get_parameter_string(glow::VERSION);
            debug!("Initializing vitra-glass on GL: {version}");

            let blur_prog = link_vf(&gl, BLUR_VS, BLUR_FS, "blur")?;
            let blur_max_uv_loc = gl.get_uniform_location(blur_prog, "u_max_uv");
            let glass_prog = link_vf(&gl, GLASS_VS, GLASS_FS, "glass")?;
            let stats_prog = match link_cs(&gl, STATS_CS, "stats") {
                Ok(p) => Some(p),
                Err(e) => {
                    warn!("Adaptive luminance compute shader unavailable ({e}); continuing without GPU stats");
                    None
                }
            };

            let empty_vao = gl.create_vertex_array().map_err(|e| format!("create vao: {e}"))?;
            let globals_ubo = gl.create_buffer().map_err(|e| format!("create globals ubo: {e}"))?;
            let stat_info_ubo = gl.create_buffer().map_err(|e| format!("create stat_info ubo: {e}"))?;
            let glasses_ssbo = gl.create_buffer().map_err(|e| format!("create glasses ssbo: {e}"))?;
            let gshapes_ssbo = gl.create_buffer().map_err(|e| format!("create gshapes ssbo: {e}"))?;
            let probes_ssbo = gl.create_buffer().map_err(|e| format!("create probes ssbo: {e}"))?;
            let stats_ssbo = gl.create_buffer().map_err(|e| format!("create stats ssbo: {e}"))?;

            gl.bind_buffer(glow::UNIFORM_BUFFER, Some(globals_ubo));
            gl.buffer_data_size(glow::UNIFORM_BUFFER, std::mem::size_of::<GlobalsUbo>() as i32, glow::DYNAMIC_DRAW);

            gl.bind_buffer(glow::UNIFORM_BUFFER, Some(stat_info_ubo));
            gl.buffer_data_size(
                glow::UNIFORM_BUFFER,
                std::mem::size_of::<StatInfoUbo>() as i32,
                glow::DYNAMIC_DRAW,
            );

            gl.bind_buffer(glow::SHADER_STORAGE_BUFFER, Some(probes_ssbo));
            gl.buffer_data_size(
                glow::SHADER_STORAGE_BUFFER,
                (MAX_PROBES * std::mem::size_of::<[f32; 4]>()) as i32,
                glow::DYNAMIC_DRAW,
            );

            gl.bind_buffer(glow::SHADER_STORAGE_BUFFER, Some(stats_ssbo));
            gl.buffer_data_size(
                glow::SHADER_STORAGE_BUFFER,
                (MAX_PROBES * std::mem::size_of::<[f32; 2]>()) as i32,
                glow::DYNAMIC_READ,
            );

            let initial_cap = 32;
            gl.bind_buffer(glow::SHADER_STORAGE_BUFFER, Some(glasses_ssbo));
            gl.buffer_data_size(
                glow::SHADER_STORAGE_BUFFER,
                (initial_cap * std::mem::size_of::<GlassGpu>()) as i32,
                glow::DYNAMIC_DRAW,
            );
            gl.bind_buffer(glow::SHADER_STORAGE_BUFFER, Some(gshapes_ssbo));
            gl.buffer_data_size(
                glow::SHADER_STORAGE_BUFFER,
                (initial_cap * 2 * std::mem::size_of::<GShapeGpu>()) as i32,
                glow::DYNAMIC_DRAW,
            );
            gl.bind_buffer(glow::SHADER_STORAGE_BUFFER, None);
            gl.bind_buffer(glow::UNIFORM_BUFFER, None);

            // Only enable timer queries if GL_EXT_disjoint_timer_query or desktop GL timer is present.
            let exts = gl.supported_extensions();
            let has_timer = exts.contains("GL_EXT_disjoint_timer_query") || exts.contains("GL_ARB_timer_query");
            let timer = if has_timer { GpuTimer::new(&gl) } else { None };

            Ok(Self {
                gl,
                blur_prog,
                blur_max_uv_loc,
                glass_prog,
                stats_prog,
                empty_vao,
                globals_ubo,
                stat_info_ubo,
                glasses_ssbo,
                gshapes_ssbo,
                probes_ssbo,
                stats_ssbo,
                glasses_cap: initial_cap,
                gshapes_cap: initial_cap * 2,
                targets: None,
                static_targets: None,
                static_backdrop_key: None,
                timer,
                stats_fence: None,
                pending_probe_ids: Vec::with_capacity(32),
                adaptive_map: HashMap::with_capacity(32),
                glass_scratch: Vec::with_capacity(32),
                gshape_scratch: Vec::with_capacity(64),
                probe_rects: Vec::with_capacity(32),
                probe_ids: Vec::with_capacity(32),
                captures: Vec::with_capacity(16),
                light_dir: Vec2 { x: -0.45, y: -0.89 }.normalized(),
                quality: Quality::Auto,
                theme: GlassTheme::Dark,
                global_darkness: 0.92,
                stats_frame_counter: 0,
                glass_frost: DEFAULT_GLASS_TINT,
                auto: AutoQuality::default(),
                smoothed_gpu_ms: None,
                frame_stats: FrameStats::default(),
            })
        }
    }

    /// Returns the harmonized desktop darkness (`0.0` = Light Glass / dark ink,
    /// `1.0` = Dark Glass / light ink) shared uniformly across all Liquid Glass widgets.
    #[inline]
    pub fn effective_darkness(&self) -> f32 {
        match self.theme {
            GlassTheme::Dark => 1.0,
            GlassTheme::Light => 0.0,
            GlassTheme::Auto => self.global_darkness,
        }
    }

    /// Returns the harmonized darkness for `id` (synchronized across all surfaces).
    #[inline]
    pub fn adaptive_darkness(&self, _id: u64) -> Option<f32> {
        Some(self.effective_darkness())
    }

    /// Marks the start of a new compositor frame for multi-pass GPU timing
    /// (so Pass 1 + Pass 2 are summed accurately into one per-frame GPU reading).
    pub fn begin_frame(&mut self) {
        if let Some(timer) = &mut self.timer {
            timer.begin_frame();
        }
    }

    /// Renders `elements` over the currently bound GL framebuffer, capturing and
    /// restoring all host GL state automatically.
    ///
    /// For multi-pass rendering (Wallpaper + Glass Pass 1 + UI + Glass Pass 2),
    /// prefer capturing ONE [`GlStateGuard`] and calling
    /// [`render_over_framebuffer_unchecked`](Self::render_over_framebuffer_unchecked)
    /// to eliminate redundant synchronous `glGet*` queries.
    pub fn render_over_current_framebuffer(
        &mut self,
        screen_w: i32,
        screen_h: i32,
        ppp: f32,
        time: f32,
        y_down_fbo: bool,
        elements: &[Glass],
    ) -> Result<(), String> {
        let guard = GlStateGuard::capture(Arc::clone(&self.gl));
        let draw_fbo = guard.draw_fbo();
        let read_fbo = guard.read_fbo();
        self.render_over_framebuffer_unchecked(
            screen_w, screen_h, ppp, time, y_down_fbo, draw_fbo, read_fbo, elements,
        )
    }

    /// Fast path invoked inside an active [`GlStateGuard`] (zero `glGet*` stalls!).
    #[allow(clippy::too_many_arguments)]
    pub fn render_over_framebuffer_unchecked(
        &mut self,
        screen_w: i32,
        screen_h: i32,
        ppp: f32,
        time: f32,
        y_down_fbo: bool,
        target_draw_fbo: Option<glow::Framebuffer>,
        target_read_fbo: Option<glow::Framebuffer>,
        elements: &[Glass],
    ) -> Result<(), String> {
        self.render_over_framebuffer_damaged_unchecked(
            screen_w,
            screen_h,
            ppp,
            time,
            y_down_fbo,
            target_draw_fbo,
            target_read_fbo,
            elements,
            None,
        )
    }

    /// Damage-scissored fast path for `DrmCompositor` partial-damage frames:
    /// captures and blurs full padded glass backdrops cleanly (from `capture_fbo`,
    /// defaulting to `target_draw_fbo`), then scissors the final composite strictly
    /// to `damage` (`[x, y, w, h]` screen Y-down) so undamaged framebuffer regions
    /// are NEVER double-blended or overwritten!
    #[allow(clippy::too_many_arguments)]
    pub fn render_over_framebuffer_damaged_unchecked(
        &mut self,
        screen_w: i32,
        screen_h: i32,
        ppp: f32,
        time: f32,
        y_down_fbo: bool,
        target_draw_fbo: Option<glow::Framebuffer>,
        target_read_fbo: Option<glow::Framebuffer>,
        elements: &[Glass],
        damage: Option<&[[i32; 4]]>,
    ) -> Result<(), String> {
        self.render_from_source_damaged_unchecked(
            screen_w,
            screen_h,
            ppp,
            time,
            y_down_fbo,
            y_down_fbo,
            target_draw_fbo,
            target_draw_fbo,
            target_read_fbo,
            elements,
            damage,
        )
    }

    /// Full control variant allowing backdrop capture from a separate clean FBO
    /// (`capture_fbo`, e.g. cached wallpaper FBO for translucent blurred apps)
    /// while compositing scissored to `damage` into `target_draw_fbo`.
    #[allow(clippy::too_many_arguments)]
    pub fn render_from_source_damaged_unchecked(
        &mut self,
        screen_w: i32,
        screen_h: i32,
        ppp: f32,
        time: f32,
        capture_y_down: bool,
        draw_y_down: bool,
        capture_fbo: Option<glow::Framebuffer>,
        target_draw_fbo: Option<glow::Framebuffer>,
        target_read_fbo: Option<glow::Framebuffer>,
        elements: &[Glass],
        damage: Option<&[[i32; 4]]>,
    ) -> Result<(), String> {
        if screen_w <= 0 || screen_h <= 0 || elements.is_empty() {
            self.frame_stats.glass_count = 0;
            self.frame_stats.captured_px = 0;
            self.frame_stats.capture_regions = 0;
            return Ok(());
        }

        // Poll async GPU stats & completed frame timer without stalling.
        unsafe {
            self.poll_async_stats();
            if let Some(timer) = &mut self.timer {
                if let Some(ms) = timer.poll_completed(&self.gl) {
                    let smoothed = match self.smoothed_gpu_ms {
                        Some(prev) => prev * 0.85 + ms * 0.15,
                        None => ms,
                    };
                    self.smoothed_gpu_ms = Some(smoothed);
                    if self.quality == Quality::Auto {
                        self.auto.feed(ms);
                    }
                }
            }
        }

        let effective_step = match self.quality {
            Quality::Auto => self.auto.step,
            q => q.step(),
        };

        // Pack GPU instances and compute regional capture rectangles (damage-culled, zero heap allocs).
        let needed_mips = self.pack_frame(screen_w, screen_h, ppp, elements, damage);
        if self.glass_scratch.is_empty() {
            self.frame_stats.glass_count = 0;
            self.frame_stats.captured_px = 0;
            self.frame_stats.capture_regions = 0;
            return Ok(());
        }

        unsafe {
            let gl = Arc::clone(&self.gl);

            // Ensure backdrop mip targets match output dimensions.
            let need_realloc = match &self.targets {
                Some(t) => t.screen_w != screen_w || t.screen_h != screen_h,
                None => true,
            };
            if need_realloc {
                if let Some(old) = self.targets.take() {
                    old.destroy(&gl);
                }
                self.targets = Some(BackdropTargets::new(&gl, screen_w, screen_h)?);
            }

            let targets = self.targets.as_ref().expect("targets initialized");
            let tex_w = targets.tex_w;
            let tex_h = targets.tex_h;
            let backdrop_tex = targets.texture;
            let mip_fbos = targets.mip_fbos;

            if let Some(timer) = &mut self.timer {
                timer.begin(&gl);
            }

            // 1. Regional backdrop capture: blit only merged glass capture rects from `capture_fbo` -> mip 0.
            gl.disable(glow::SCISSOR_TEST);
            gl.disable(glow::BLEND);
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, capture_fbo);
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(mip_fbos[0]));

            let mut captured_px = 0u64;
            for cap in &self.captures {
                let (src_y0, src_y1) = if capture_y_down {
                    (cap.y0, cap.y1)
                } else {
                    (screen_h - cap.y0, screen_h - cap.y1)
                };
                gl.blit_framebuffer(
                    cap.x0,
                    src_y0,
                    cap.x1,
                    src_y1,
                    cap.x0,
                    cap.y0,
                    cap.x1,
                    cap.y1,
                    glow::COLOR_BUFFER_BIT,
                    glow::NEAREST,
                );
                captured_px += cap.area();
            }

            // 2. Scissored 5-tap tent downsample chain across only the mips needed by this pass!
            //    In Dark / Light mode, skips luminance compute shaders & forced 6-mip blur completely!
            //    In Auto mode, throttles luminance probes to once every 12 glass frames (~5 Hz).
            self.stats_frame_counter = self.stats_frame_counter.wrapping_add(1);
            let run_stats = self.theme == GlassTheme::Auto
                && self.stats_prog.is_some()
                && self.stats_fence.is_none()
                && !self.probe_rects.is_empty()
                && (self.stats_frame_counter % 12 == 1);
            let mip_count = if run_stats { MIPS } else { needed_mips };

            gl.bind_vertex_array(Some(self.empty_vao));
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(backdrop_tex));

            if mip_count > 1 {
                gl.use_program(Some(self.blur_prog));
                if let Some(loc) = &self.blur_max_uv_loc {
                    let max_u = (screen_w as f32 - 0.5) / tex_w as f32;
                    let max_v = (screen_h as f32 - 0.5) / tex_h as f32;
                    gl.uniform_2_f32(Some(loc), max_u, max_v);
                }
                gl.enable(glow::SCISSOR_TEST);

                for level in 1..mip_count {
                    let lw = (tex_w >> level).max(1);
                    let lh = (tex_h >> level).max(1);
                    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_BASE_LEVEL, level - 1);
                    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAX_LEVEL, level - 1);
                    gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(mip_fbos[level as usize]));
                    gl.viewport(0, 0, lw, lh);

                    for cap in &self.captures {
                        let sx0 = ((cap.x0 >> level) - 1).clamp(0, lw);
                        let sy0 = ((cap.y0 >> level) - 1).clamp(0, lh);
                        let sx1 = (((cap.x1 + (1 << level) - 1) >> level) + 1).clamp(sx0, lw);
                        let sy1 = (((cap.y1 + (1 << level) - 1) >> level) + 1).clamp(sy0, lh);
                        if sx1 > sx0 && sy1 > sy0 {
                            gl.scissor(sx0, sy0, sx1 - sx0, sy1 - sy0);
                            gl.draw_arrays(glow::TRIANGLES, 0, 3);
                        }
                    }
                }
                gl.disable(glow::SCISSOR_TEST);
            }

            // Clamp sampled mip range to the valid levels computed for this pass.
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_BASE_LEVEL, 0);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAX_LEVEL, mip_count - 1);

            // 3. Optional async GPU luminance stats dispatch (only if no readback is currently in flight).
            if let Some(stats_prog) = self.stats_prog {
                if run_stats {
                    let count = self.probe_rects.len().min(MAX_PROBES);
                    gl.bind_buffer(glow::SHADER_STORAGE_BUFFER, Some(self.probes_ssbo));
                    gl.buffer_sub_data_u8_slice(
                        glow::SHADER_STORAGE_BUFFER,
                        0,
                        bytemuck::cast_slice(&self.probe_rects[..count]),
                    );

                    let info = StatInfoUbo {
                        tex_size: [tex_w as f32, tex_h as f32],
                        size: [screen_w as f32, screen_h as f32],
                        count: count as u32,
                        _pad: [0; 3],
                    };
                    gl.bind_buffer(glow::UNIFORM_BUFFER, Some(self.stat_info_ubo));
                    gl.buffer_sub_data_u8_slice(glow::UNIFORM_BUFFER, 0, bytemuck::bytes_of(&info));

                    gl.use_program(Some(stats_prog));
                    gl.bind_buffer_base(glow::SHADER_STORAGE_BUFFER, 0, Some(self.probes_ssbo));
                    gl.bind_buffer_base(glow::SHADER_STORAGE_BUFFER, 1, Some(self.stats_ssbo));
                    gl.bind_buffer_base(glow::UNIFORM_BUFFER, 2, Some(self.stat_info_ubo));
                    gl.active_texture(glow::TEXTURE0);
                    gl.bind_texture(glow::TEXTURE_2D, Some(backdrop_tex));
                    gl.dispatch_compute(count as u32, 1, 1);
                    gl.memory_barrier(glow::BUFFER_UPDATE_BARRIER_BIT | glow::SHADER_STORAGE_BARRIER_BIT);

                    self.stats_fence = gl.fence_sync(glow::SYNC_GPU_COMMANDS_COMPLETE, 0).ok();
                    self.pending_probe_ids.clear();
                    self.pending_probe_ids.extend_from_slice(&self.probe_ids[..count]);
                }
            }

            // 4. Upload globals + glass/shape SSBOs and draw all glass panels onto the live framebuffer.
            let globals = GlobalsUbo {
                size: [screen_w as f32, screen_h as f32],
                tex_size: [tex_w as f32, tex_h as f32],
                light: [self.light_dir.x, self.light_dir.y],
                time,
                ppp,
                quality: effective_step as f32,
                y_sign: if draw_y_down { 1.0 } else { -1.0 },
                _pad: [0.0; 2],
            };
            gl.bind_buffer(glow::UNIFORM_BUFFER, Some(self.globals_ubo));
            gl.buffer_sub_data_u8_slice(glow::UNIFORM_BUFFER, 0, bytemuck::bytes_of(&globals));

            if self.glass_scratch.len() > self.glasses_cap {
                self.glasses_cap = self.glass_scratch.len().next_power_of_two();
                gl.bind_buffer(glow::SHADER_STORAGE_BUFFER, Some(self.glasses_ssbo));
                gl.buffer_data_size(
                    glow::SHADER_STORAGE_BUFFER,
                    (self.glasses_cap * std::mem::size_of::<GlassGpu>()) as i32,
                    glow::DYNAMIC_DRAW,
                );
            } else {
                gl.bind_buffer(glow::SHADER_STORAGE_BUFFER, Some(self.glasses_ssbo));
            }
            gl.buffer_sub_data_u8_slice(
                glow::SHADER_STORAGE_BUFFER,
                0,
                bytemuck::cast_slice(&self.glass_scratch),
            );

            if self.gshape_scratch.len() > self.gshapes_cap {
                self.gshapes_cap = self.gshape_scratch.len().next_power_of_two();
                gl.bind_buffer(glow::SHADER_STORAGE_BUFFER, Some(self.gshapes_ssbo));
                gl.buffer_data_size(
                    glow::SHADER_STORAGE_BUFFER,
                    (self.gshapes_cap * std::mem::size_of::<GShapeGpu>()) as i32,
                    glow::DYNAMIC_DRAW,
                );
            } else {
                gl.bind_buffer(glow::SHADER_STORAGE_BUFFER, Some(self.gshapes_ssbo));
            }
            gl.buffer_sub_data_u8_slice(
                glow::SHADER_STORAGE_BUFFER,
                0,
                bytemuck::cast_slice(&self.gshape_scratch),
            );

            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, target_draw_fbo);
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, target_read_fbo);
            gl.viewport(0, 0, screen_w, screen_h);
            gl.enable(glow::BLEND);
            gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);

            gl.use_program(Some(self.glass_prog));
            gl.bind_vertex_array(Some(self.empty_vao));
            gl.bind_buffer_base(glow::UNIFORM_BUFFER, 0, Some(self.globals_ubo));
            gl.bind_buffer_base(glow::SHADER_STORAGE_BUFFER, 1, Some(self.glasses_ssbo));
            gl.bind_buffer_base(glow::SHADER_STORAGE_BUFFER, 2, Some(self.gshapes_ssbo));
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(backdrop_tex));

            match damage {
                Some(rects) => {
                    gl.enable(glow::SCISSOR_TEST);
                    for &[x, y, w, h] in rects {
                        if w <= 0 || h <= 0 {
                            continue;
                        }
                        let sy = if draw_y_down { y } else { screen_h - y - h };
                        gl.scissor(x, sy, w, h);
                        gl.draw_arrays_instanced(glow::TRIANGLE_STRIP, 0, 4, self.glass_scratch.len() as i32);
                    }
                    gl.disable(glow::SCISSOR_TEST);
                }
                None => {
                    gl.disable(glow::SCISSOR_TEST);
                    gl.draw_arrays_instanced(glow::TRIANGLE_STRIP, 0, 4, self.glass_scratch.len() as i32);
                }
            }

            if let Some(timer) = &mut self.timer {
                timer.end(&gl);
            }

            self.frame_stats = FrameStats {
                glass_count: self.glass_scratch.len() as u32,
                captured_px,
                capture_regions: self.captures.len() as u32,
                gpu_ms: self.smoothed_gpu_ms,
                quality: Quality::from_step(effective_step),
            };
        }

        Ok(())
    }

    /// Ultra-fast cached-backdrop path for translucent `AppGlass` windows over a static wallpaper.
    ///
    /// Builds the 6-level tent blur mip pyramid **ONCE** per `(backdrop_gen, screen_w, screen_h)`.
    /// Every subsequent frame (e.g. 144 Hz typing inside a Liquid Glass terminal) skips BOTH
    /// `glBlitFramebuffer` AND all 6 blur passes — running ONLY the single scissored glass SDF draw!
    #[allow(clippy::too_many_arguments)]
    pub fn render_over_static_backdrop_damaged_unchecked(
        &mut self,
        screen_w: i32,
        screen_h: i32,
        ppp: f32,
        time: f32,
        backdrop_gen: u64,
        capture_y_down: bool,
        draw_y_down: bool,
        capture_fbo: Option<glow::Framebuffer>,
        target_draw_fbo: Option<glow::Framebuffer>,
        target_read_fbo: Option<glow::Framebuffer>,
        elements: &[Glass],
        damage: Option<&[[i32; 4]]>,
    ) -> Result<(), String> {
        if screen_w <= 0 || screen_h <= 0 || elements.is_empty() {
            return Ok(());
        }

        let effective_step = match self.quality {
            Quality::Auto => self.auto.step,
            q => q.step(),
        };

        let _needed_mips = self.pack_frame(screen_w, screen_h, ppp, elements, damage);
        if self.glass_scratch.is_empty() {
            return Ok(());
        }

        unsafe {
            let gl = Arc::clone(&self.gl);

            let need_realloc = match &self.static_targets {
                Some(t) => t.screen_w != screen_w || t.screen_h != screen_h,
                None => true,
            };
            if need_realloc {
                if let Some(old) = self.static_targets.take() {
                    old.destroy(&gl);
                }
                self.static_targets = Some(BackdropTargets::new(&gl, screen_w, screen_h)?);
                self.static_backdrop_key = None;
            }

            let targets = self.static_targets.as_ref().expect("static targets initialized");
            let tex_w = targets.tex_w;
            let tex_h = targets.tex_h;
            let backdrop_tex = targets.texture;
            let mip_fbos = targets.mip_fbos;

            // Rebuild the full-screen blurred wallpaper mip pyramid ONLY when wallpaper/size changes!
            let key = (backdrop_gen, screen_w, screen_h);
            if self.static_backdrop_key != Some(key) {
                gl.disable(glow::SCISSOR_TEST);
                gl.disable(glow::BLEND);
                gl.bind_framebuffer(glow::READ_FRAMEBUFFER, capture_fbo);
                gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(mip_fbos[0]));
                let (src_y0, src_y1) = if capture_y_down { (0, screen_h) } else { (screen_h, 0) };
                gl.blit_framebuffer(
                    0,
                    src_y0,
                    screen_w,
                    src_y1,
                    0,
                    0,
                    screen_w,
                    screen_h,
                    glow::COLOR_BUFFER_BIT,
                    glow::NEAREST,
                );

                gl.bind_vertex_array(Some(self.empty_vao));
                gl.active_texture(glow::TEXTURE0);
                gl.bind_texture(glow::TEXTURE_2D, Some(backdrop_tex));
                gl.use_program(Some(self.blur_prog));
                if let Some(loc) = &self.blur_max_uv_loc {
                    let max_u = (screen_w as f32 - 0.5) / tex_w as f32;
                    let max_v = (screen_h as f32 - 0.5) / tex_h as f32;
                    gl.uniform_2_f32(Some(loc), max_u, max_v);
                }
                for level in 1..MIPS {
                    let lw = (tex_w >> level).max(1);
                    let lh = (tex_h >> level).max(1);
                    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_BASE_LEVEL, level - 1);
                    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAX_LEVEL, level - 1);
                    gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(mip_fbos[level as usize]));
                    gl.viewport(0, 0, lw, lh);
                    gl.draw_arrays(glow::TRIANGLES, 0, 3);
                }
                gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_BASE_LEVEL, 0);
                gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAX_LEVEL, MIPS - 1);
                self.static_backdrop_key = Some(key);
            }

            let globals = GlobalsUbo {
                size: [screen_w as f32, screen_h as f32],
                tex_size: [tex_w as f32, tex_h as f32],
                light: [self.light_dir.x, self.light_dir.y],
                time,
                ppp,
                quality: effective_step as f32,
                y_sign: if draw_y_down { 1.0 } else { -1.0 },
                _pad: [0.0; 2],
            };
            gl.bind_buffer(glow::UNIFORM_BUFFER, Some(self.globals_ubo));
            gl.buffer_sub_data_u8_slice(glow::UNIFORM_BUFFER, 0, bytemuck::bytes_of(&globals));

            if self.glass_scratch.len() > self.glasses_cap {
                self.glasses_cap = self.glass_scratch.len().next_power_of_two();
                gl.bind_buffer(glow::SHADER_STORAGE_BUFFER, Some(self.glasses_ssbo));
                gl.buffer_data_size(
                    glow::SHADER_STORAGE_BUFFER,
                    (self.glasses_cap * std::mem::size_of::<GlassGpu>()) as i32,
                    glow::DYNAMIC_DRAW,
                );
            } else {
                gl.bind_buffer(glow::SHADER_STORAGE_BUFFER, Some(self.glasses_ssbo));
            }
            gl.buffer_sub_data_u8_slice(
                glow::SHADER_STORAGE_BUFFER,
                0,
                bytemuck::cast_slice(&self.glass_scratch),
            );

            if self.gshape_scratch.len() > self.gshapes_cap {
                self.gshapes_cap = self.gshape_scratch.len().next_power_of_two();
                gl.bind_buffer(glow::SHADER_STORAGE_BUFFER, Some(self.gshapes_ssbo));
                gl.buffer_data_size(
                    glow::SHADER_STORAGE_BUFFER,
                    (self.gshapes_cap * std::mem::size_of::<GShapeGpu>()) as i32,
                    glow::DYNAMIC_DRAW,
                );
            } else {
                gl.bind_buffer(glow::SHADER_STORAGE_BUFFER, Some(self.gshapes_ssbo));
            }
            gl.buffer_sub_data_u8_slice(
                glow::SHADER_STORAGE_BUFFER,
                0,
                bytemuck::cast_slice(&self.gshape_scratch),
            );

            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, target_draw_fbo);
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, target_read_fbo);
            gl.viewport(0, 0, screen_w, screen_h);
            gl.enable(glow::BLEND);
            gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);

            gl.use_program(Some(self.glass_prog));
            gl.bind_vertex_array(Some(self.empty_vao));
            gl.bind_buffer_base(glow::UNIFORM_BUFFER, 0, Some(self.globals_ubo));
            gl.bind_buffer_base(glow::SHADER_STORAGE_BUFFER, 1, Some(self.glasses_ssbo));
            gl.bind_buffer_base(glow::SHADER_STORAGE_BUFFER, 2, Some(self.gshapes_ssbo));
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(backdrop_tex));
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_BASE_LEVEL, 0);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAX_LEVEL, MIPS - 1);

            match damage {
                Some(rects) => {
                    gl.enable(glow::SCISSOR_TEST);
                    for &[x, y, w, h] in rects {
                        if w <= 0 || h <= 0 {
                            continue;
                        }
                        let sy = if draw_y_down { y } else { screen_h - y - h };
                        gl.scissor(x, sy, w, h);
                        gl.draw_arrays_instanced(glow::TRIANGLE_STRIP, 0, 4, self.glass_scratch.len() as i32);
                    }
                    gl.disable(glow::SCISSOR_TEST);
                }
                None => {
                    gl.disable(glow::SCISSOR_TEST);
                    gl.draw_arrays_instanced(glow::TRIANGLE_STRIP, 0, 4, self.glass_scratch.len() as i32);
                }
            }
        }

        Ok(())
    }

    unsafe fn poll_async_stats(&mut self) {
        let Some(fence) = self.stats_fence else { return };
        let status = unsafe { self.gl.client_wait_sync(fence, 0, 0) };
        if status == glow::TIMEOUT_EXPIRED {
            return;
        }
        unsafe { self.gl.delete_sync(fence) };
        self.stats_fence = None;

        if status == glow::WAIT_FAILED || self.pending_probe_ids.is_empty() {
            self.pending_probe_ids.clear();
            return;
        }

        let count = self.pending_probe_ids.len();
        let byte_len = (count * std::mem::size_of::<[f32; 2]>()) as i32;
        unsafe {
            self.gl.bind_buffer(glow::SHADER_STORAGE_BUFFER, Some(self.stats_ssbo));
            let ptr = self.gl.map_buffer_range(
                glow::SHADER_STORAGE_BUFFER,
                0,
                byte_len,
                glow::MAP_READ_BIT,
            );
            if !ptr.is_null() {
                let slice = std::slice::from_raw_parts(ptr as *const [f32; 2], count);
                let mut luma_sum = 0.0f32;
                let mut luma_n = 0u32;
                for (&id, &[mean_luma, dev]) in self.pending_probe_ids.iter().zip(slice.iter()) {
                    luma_sum += mean_luma;
                    luma_n += 1;
                    let target_darkness = (1.0 - smoothstep_cpu(0.32, 0.68, mean_luma)).clamp(0.0, 1.0);
                    let target_shadow = (dev * 2.2).clamp(0.0, 0.8);
                    let entry = self.adaptive_map.entry(id).or_insert(AdaptiveState {
                        darkness: target_darkness,
                        shadow_boost: target_shadow,
                    });
                    entry.darkness = lerp(entry.darkness, target_darkness, 0.14);
                    entry.shadow_boost = lerp(entry.shadow_boost, target_shadow, 0.14);
                }
                if luma_n > 0 {
                    // Harmonize ONE global darkness across all desktop glass panels in Auto mode
                    // so every bar, menu, toast, and card always matches!
                    let avg_luma = luma_sum / luma_n as f32;
                    let target_global = (1.0 - smoothstep_cpu(0.34, 0.66, avg_luma)).clamp(0.0, 1.0);
                    self.global_darkness = lerp(self.global_darkness, target_global, 0.18);
                }
                self.gl.unmap_buffer(glow::SHADER_STORAGE_BUFFER);
            }
            self.gl.bind_buffer(glow::SHADER_STORAGE_BUFFER, None);
        }
        self.pending_probe_ids.clear();
    }

    fn pack_frame(
        &mut self,
        screen_w: i32,
        screen_h: i32,
        ppp: f32,
        elements: &[Glass],
        damage: Option<&[[i32; 4]]>,
    ) -> i32 {
        self.glass_scratch.clear();
        self.gshape_scratch.clear();
        self.probe_rects.clear();
        self.probe_ids.clear();
        self.captures.clear();

        let screen_clip = [0.0, 0.0, screen_w as f32, screen_h as f32];
        let mut max_lod: i32 = 0;
        let unified_darkness = self.effective_darkness();

        for g in elements {
            if g.presence <= 0.001 || g.shapes.is_empty() {
                continue;
            }
            let m: &Material = &g.material;
            let bounds = g.bounds();
            let grow = m.shadow_radius * 2.0 + m.shadow_y.abs() + 3.0;
            let expanded = bounds.expand(grow + g.fuse * 0.3);

            // Damage-aware panel culling: skip capturing, blurring, and drawing panels
            // completely outside the damaged screen rectangles!
            if let Some(dmg_rects) = damage {
                let gx0 = (expanded.min.x * ppp).floor() as i32;
                let gy0 = (expanded.min.y * ppp).floor() as i32;
                let gx1 = (expanded.max.x * ppp).ceil() as i32;
                let gy1 = (expanded.max.y * ppp).ceil() as i32;
                let touches = dmg_rects.iter().any(|&[dx, dy, dw, dh]| {
                    dw > 0 && dh > 0 && gx0 < dx + dw && gx1 > dx && gy0 < dy + dh && gy1 > dy
                });
                if !touches {
                    continue;
                }
            }

            let start = self.gshape_scratch.len() as u32;
            let mut min_half = f32::MAX;

            for sh in &g.shapes {
                let size = sh.rect.size().max(Vec2::splat(0.5));
                let (rad, n) = sh.corner.resolve(size);
                let c = sh.rect.center();
                min_half = min_half.min(size.x.min(size.y) * 0.5);
                let tint = sh.tint.or(m.tint).unwrap_or(Color::TRANSPARENT);
                let tint = if tint.a <= 0.0 { m.tint.unwrap_or(Color::WHITE).alpha(0.0) } else { tint };
                self.gshape_scratch.push(GShapeGpu {
                    center: [c.x * ppp, c.y * ppp],
                    half_ext: [size.x * 0.5 * ppp, size.y * 0.5 * ppp],
                    radius: [rad.x * ppp, rad.y * ppp],
                    power: n,
                    _pad0: 0.0,
                    tint: tint.to_array(),
                });
            }

            // Harmonize darkness uniformly across EVERY Liquid Glass panel using rust-glass's
            // native `Material::{dark_range, light_range}` optical response!
            let darkness = unified_darkness;
            let shadow_boost = match (g.id, self.theme == GlassTheme::Auto) {
                (Some(id), true) => self
                    .adaptive_map
                    .get(&id)
                    .map(|st| g.shadow_boost.max(st.shadow_boost))
                    .unwrap_or(g.shadow_boost),
                _ => g.shadow_boost,
            };

            let max_depth = min_half * 0.98;
            let k = (max_depth / m.depth.max(0.1)).min(1.0);
            let depth = m.depth * k;
            let refraction = m.refraction * k.max(0.35) * g.presence;

            let setting = self.glass_frost.clamp(0.0, 1.0);
            let frost = ((setting - DEFAULT_GLASS_TINT) / (1.0 - DEFAULT_GLASS_TINT)).max(0.0) * m.glass_tint_response;
            let clear = ((DEFAULT_GLASS_TINT - setting) / DEFAULT_GLASS_TINT).max(0.0) * m.glass_tint_response;

            let mut lo = lerp(m.light_range.0, m.dark_range.0, darkness);
            let mut hi = lerp(m.light_range.1, m.dark_range.1, darkness);
            let solid = frost * 0.72;
            let target = lerp(0.97, 0.13, darkness);
            if m.tint.is_none() {
                lo *= 1.0 - 0.05 * clear;
                hi = lerp(hi, 1.0, 0.25 * clear);
            }
            if m.tint.is_none() || m.tint_follow > 0.5 {
                lo = lerp(lo, target, solid);
                hi = lerp(hi, lerp(1.0, 0.18, darkness), solid);
            }
            let eff_blur = m.blur * (1.0 + frost * 1.5) * (1.0 - 0.62 * clear);

            let shadow = (m.shadow * (1.0 + shadow_boost)).min(0.6);
            let c = bounds.center();
            let (glow_at, glow) = g.glow.unwrap_or((c, 0.0));
            let glow_radius = (bounds.width().max(bounds.height()) * 0.5).clamp(22.0, 70.0);

            let inst = GlassGpu {
                bounds: [
                    expanded.min.x * ppp,
                    expanded.min.y * ppp,
                    expanded.max.x * ppp,
                    expanded.max.y * ppp,
                ],
                clip: screen_clip,
                tint_params: [m.sideways, m.corner_dispersion, darkness, m.tint_follow],
                shape_start: start,
                shape_count: g.shapes.len() as u32,
                mask: 0,
                fuse: g.fuse * ppp,
                inner_amount: refraction * ppp,
                inner_height: depth * ppp,
                outer_amount: m.outer_refraction * k * g.presence * ppp,
                outer_height: m.outer_depth * k * ppp,
                dispersion: m.dispersion,
                blur: eff_blur * ppp * g.presence.sqrt(),
                magnify: lerp(1.0, m.magnify, g.presence),
                opacity: g.presence,
                face_lo: lo,
                face_hi: hi,
                saturation: m.saturation,
                light_bend: g.light_bend,
                rim: (m.rim * lerp(1.0, 0.72, darkness)).min(1.0),
                rim_width: m.rim_width * ppp.max(1.0),
                dark_edge: m.dark_edge.min(0.9),
                light_spill: m.light_spill * g.presence,
                inner_glow: m.inner_glow * lerp(1.0, 0.6, darkness),
                inner_shadow: m.inner_shadow,
                brightness: g.brightness,
                rim_base: m.rim_base,
                pinch: m.pinch * k * g.presence * ppp,
                pinch_width: m.pinch_width * k * ppp,
                origin: [c.x * ppp, c.y * ppp],
                shadow: shadow * g.presence,
                shadow_radius: m.shadow_radius * ppp,
                shadow_y: m.shadow_y * ppp,
                shadow_tint: m.shadow_tint,
                glow_pos: [glow_at.x * ppp, glow_at.y * ppp],
                glow: glow * g.presence,
                glow_radius: glow_radius * ppp,
                interior: [0.0; 4],
            };

            // Compute minimal backdrop capture rectangle needed for refraction + blur reach.
            let bend = (inst.outer_amount + inst.inner_amount + 1.6 * inst.pinch) * (1.0 + inst.dispersion.abs());
            let reach = (inst.inner_height * 0.8 + bend + inst.blur * 3.0 + 36.0 * ppp).ceil() as i32;
            let raw_cap = PxRect {
                x0: (bounds.min.x * ppp).floor() as i32 - reach,
                y0: (bounds.min.y * ppp).floor() as i32 - reach,
                x1: (bounds.max.x * ppp).ceil() as i32 + reach,
                y1: (bounds.max.y * ppp).ceil() as i32 + reach,
            }
            .align_and_clamp(screen_w, screen_h);

            if raw_cap.area() > 0 {
                merge_capture(&mut self.captures, raw_cap);
            }

            if let (Some(id), true) = (g.id, g.adaptive) {
                self.probe_ids.push(id);
                self.probe_rects.push([
                    bounds.min.x * ppp,
                    bounds.min.y * ppp,
                    bounds.max.x * ppp,
                    bounds.max.y * ppp,
                ]);
            }

            // Track exact highest mip level this glass panel can sample.
            if inst.blur >= 0.35 {
                let blur_lod = ((1.0 + inst.blur * 0.75).log2().ceil() as i32).clamp(1, MIPS - 1);
                max_lod = max_lod.max(blur_lod);
            }
            if inst.shadow > 0.001 && inst.shadow_tint > 0.0 {
                let spread_px = (min_half * ppp * 1.6).max(10.0 * ppp);
                let sh_lod = ((1.0 + spread_px * 0.75).log2().round() as i32).clamp(0, MIPS - 1);
                max_lod = max_lod.max(sh_lod);
            }
            if inst.light_spill > 0.001 {
                max_lod = max_lod.max(3);
            }

            self.glass_scratch.push(inst);
        }

        (max_lod + 1).clamp(1, MIPS)
    }
}

impl Drop for GlassRenderer {
    fn drop(&mut self) {
        unsafe {
            if let Some(t) = self.targets.take() {
                t.destroy(&self.gl);
            }
            if let Some(t) = self.static_targets.take() {
                t.destroy(&self.gl);
            }
            if let Some(f) = self.stats_fence.take() {
                self.gl.delete_sync(f);
            }
            if let Some(timer) = self.timer.take() {
                for q in timer.queries {
                    self.gl.delete_query(q);
                }
            }
            self.gl.delete_program(self.blur_prog);
            self.gl.delete_program(self.glass_prog);
            if let Some(p) = self.stats_prog {
                self.gl.delete_program(p);
            }
            self.gl.delete_vertex_array(self.empty_vao);
            self.gl.delete_buffer(self.globals_ubo);
            self.gl.delete_buffer(self.stat_info_ubo);
            self.gl.delete_buffer(self.glasses_ssbo);
            self.gl.delete_buffer(self.gshapes_ssbo);
            self.gl.delete_buffer(self.probes_ssbo);
            self.gl.delete_buffer(self.stats_ssbo);
        }
    }
}

fn merge_capture(list: &mut Vec<PxRect>, mut cap: PxRect) {
    while let Some(i) = list.iter().position(|other| other.intersects(&cap, PAD)) {
        let other = list.swap_remove(i);
        cap = cap.union(&other);
    }
    list.push(cap);
}

#[inline]
fn smoothstep_cpu(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

unsafe fn compile_shader(gl: &glow::Context, stage: u32, src: &str, name: &str) -> Result<glow::Shader, String> {
    let shader = unsafe { gl.create_shader(stage).map_err(|e| format!("create shader {name}: {e}"))? };
    unsafe {
        gl.shader_source(shader, src);
        gl.compile_shader(shader);
        if !gl.get_shader_compile_status(shader) {
            let log = gl.get_shader_info_log(shader);
            gl.delete_shader(shader);
            return Err(format!("compile shader {name} failed:\n{log}"));
        }
    }
    Ok(shader)
}

unsafe fn link_vf(gl: &glow::Context, vs_src: &str, fs_src: &str, name: &str) -> Result<glow::Program, String> {
    let vs = unsafe { compile_shader(gl, glow::VERTEX_SHADER, vs_src, &format!("{name}_vs"))? };
    let fs = match unsafe { compile_shader(gl, glow::FRAGMENT_SHADER, fs_src, &format!("{name}_fs")) } {
        Ok(s) => s,
        Err(e) => {
            unsafe { gl.delete_shader(vs) };
            return Err(e);
        }
    };
    let prog = unsafe { gl.create_program().map_err(|e| format!("create program {name}: {e}"))? };
    unsafe {
        gl.attach_shader(prog, vs);
        gl.attach_shader(prog, fs);
        gl.link_program(prog);
        gl.delete_shader(vs);
        gl.delete_shader(fs);
        if !gl.get_program_link_status(prog) {
            let log = gl.get_program_info_log(prog);
            gl.delete_program(prog);
            return Err(format!("link program {name} failed:\n{log}"));
        }
    }
    Ok(prog)
}

unsafe fn link_cs(gl: &glow::Context, cs_src: &str, name: &str) -> Result<glow::Program, String> {
    let cs = unsafe { compile_shader(gl, glow::COMPUTE_SHADER, cs_src, &format!("{name}_cs"))? };
    let prog = unsafe { gl.create_program().map_err(|e| format!("create program {name}: {e}"))? };
    unsafe {
        gl.attach_shader(prog, cs);
        gl.link_program(prog);
        gl.delete_shader(cs);
        if !gl.get_program_link_status(prog) {
            let log = gl.get_program_info_log(prog);
            gl.delete_program(prog);
            return Err(format!("link compute program {name} failed:\n{log}"));
        }
    }
    Ok(prog)
}

#[inline]
fn fbo_from_i32(id: i32) -> Option<glow::Framebuffer> {
    std::num::NonZeroU32::new(id as u32).map(glow::NativeFramebuffer)
}

#[inline]
fn vao_from_i32(id: i32) -> Option<glow::VertexArray> {
    std::num::NonZeroU32::new(id as u32).map(glow::NativeVertexArray)
}

#[inline]
fn prog_from_i32(id: i32) -> Option<glow::Program> {
    std::num::NonZeroU32::new(id as u32).map(glow::NativeProgram)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpu_struct_std430_sizes() {
        assert_eq!(std::mem::size_of::<GlobalsUbo>(), 48);
        assert_eq!(std::mem::size_of::<StatInfoUbo>(), 32);
        assert_eq!(std::mem::size_of::<GShapeGpu>(), 48);
        assert_eq!(std::mem::size_of::<GlassGpu>(), 208);
    }

    #[test]
    fn capture_region_merging() {
        let mut caps = Vec::new();
        merge_capture(&mut caps, PxRect { x0: 0, y0: 0, x1: 128, y1: 64 });
        merge_capture(&mut caps, PxRect { x0: 900, y0: 600, x1: 1100, y1: 680 });
        assert_eq!(caps.len(), 2);
        merge_capture(&mut caps, PxRect { x0: 120, y0: 0, x1: 256, y1: 64 });
        assert_eq!(caps.len(), 2);
    }
}
