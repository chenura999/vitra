//! Single-draw-call GPU shape & glyph atlas renderer for Liquid Glass shell UI.
//!
//! Renders squircle fills, crisp strokes (e.g. focused window highlights),
//! vector arcs/lines, and `fontdue`-rasterized text glyphs in ONE instanced
//! GLES 3.2 draw call with zero per-frame allocations in steady state.

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use bytemuck::{Pod, Zeroable};
use fontdue::{Font, FontSettings};
use glow::HasContext;
use tracing::{info, warn};

use crate::icons::{ICON_PX, IconLoader};
use crate::material::Corner;
use crate::math::{Color, Rect, Vec2};
use crate::shaders::{SHAPE_FS, SHAPE_VS};

const ATLAS_SIZE: i32 = 1024;
const ICON_ATLAS_SIZE: i32 = 1024;
const ICON_PAD: i32 = 1;
const ICON_CELL: i32 = ICON_PX as i32 + ICON_PAD * 2;
const ICON_GRID: usize = (ICON_ATLAS_SIZE / ICON_CELL) as usize;
const ICON_CAPACITY: usize = ICON_GRID * ICON_GRID;

const KIND_RRECT: u32 = 0;
const KIND_GLYPH: u32 = 1;
const KIND_ARC: u32 = 2;
const KIND_LINE: u32 = 3;
const KIND_IMAGE: u32 = 4;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct ShapeGlobalsUbo {
    size: [f32; 2],
    ppp: f32,
    y_sign: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct ShapeGpu {
    rect: [f32; 4],
    uv: [f32; 4],
    color: [f32; 4],
    color2: [f32; 4],
    radius: [f32; 2],
    stroke: f32,
    soft: f32,
    clip: [f32; 4],
    kind: u32,
    power: f32,
    _pad0: f32,
    _pad1: f32,
}

#[derive(Clone, Copy, Debug)]
struct CachedGlyph {
    uv: [f32; 4],
    width: f32,
    height: f32,
    xmin: f32,
    ymin: f32,
    advance: f32,
}

/// Text horizontal alignment relative to anchor position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextAlign {
    Left,
    Center,
    Right,
}

/// High-level 2D shell draw command (batched into a single GPU draw call).
#[derive(Clone, Debug)]
pub enum UiCmd {
    /// Filled or stroked squircle rectangle.
    Rect {
        rect: Rect,
        corner: Corner,
        color: Color,
        color2: Option<Color>,
        gradient_dir: Vec2,
        stroke: f32,
        soft: f32,
    },
    /// Anti-aliased text string rendered from the cached GPU glyph atlas.
    /// Uses `Cow<'static, str>` so static UI labels allocate zero heap memory per frame.
    Text {
        text: Cow<'static, str>,
        pos: Vec2,
        size: f32,
        color: Color,
        align: TextAlign,
    },
    /// Circular arc (e.g. volume / progress indicator).
    Arc {
        rect: Rect,
        start_rad: f32,
        sweep_rad: f32,
        stroke: f32,
        color: Color,
        color2: Color,
    },
    /// Anti-aliased line segment.
    Line {
        a: Vec2,
        b: Vec2,
        stroke: f32,
        color: Color,
    },
    /// Full-color XDG application icon rendered from the shared GPU RGBA8 icon atlas.
    /// Decodes asynchronously on a background worker and renders the tinted monogram
    /// fallback seamlessly while loading or when no icon file exists.
    Icon {
        name: Cow<'static, str>,
        rect: Rect,
        corner: Corner,
        alpha: f32,
        fallback_color: Color,
        fallback_initial: char,
    },
}

#[derive(Clone, Copy, Debug)]
enum IconSlot {
    Pending,
    Ready([f32; 4]),
    Missing,
}

/// Batched GPU shape, text & color icon renderer for Vitra's built-in shell UI.
pub struct UiRenderer {
    gl: Arc<glow::Context>,
    prog: glow::Program,
    vao: glow::VertexArray,
    globals_ubo: glow::Buffer,
    shapes_ssbo: glow::Buffer,
    shapes_cap: usize,
    atlas_tex: glow::Texture,
    icon_atlas_tex: glow::Texture,
    icon_loader: IconLoader,
    icon_cache: HashMap<String, IconSlot>,
    icon_slot_owners: Vec<Option<String>>,
    next_icon_slot: usize,
    font: Option<Font>,
    glyph_cache: HashMap<(char, u16), CachedGlyph>,
    atlas_x: i32,
    atlas_y: i32,
    atlas_row_h: i32,
    scratch: Vec<ShapeGpu>,
}

impl UiRenderer {
    pub fn new(gl: Arc<glow::Context>) -> Result<Self, String> {
        let font = load_system_ui_font();
        unsafe {
            let prog = link_vf(&gl, SHAPE_VS, SHAPE_FS)?;
            let vao = gl.create_vertex_array().map_err(|e| format!("ui vao: {e}"))?;
            let globals_ubo = gl.create_buffer().map_err(|e| format!("ui ubo: {e}"))?;
            let shapes_ssbo = gl.create_buffer().map_err(|e| format!("ui ssbo: {e}"))?;

            gl.bind_buffer(glow::UNIFORM_BUFFER, Some(globals_ubo));
            gl.buffer_data_size(
                glow::UNIFORM_BUFFER,
                std::mem::size_of::<ShapeGlobalsUbo>() as i32,
                glow::DYNAMIC_DRAW,
            );

            let initial_cap = 256;
            gl.bind_buffer(glow::SHADER_STORAGE_BUFFER, Some(shapes_ssbo));
            gl.buffer_data_size(
                glow::SHADER_STORAGE_BUFFER,
                (initial_cap * std::mem::size_of::<ShapeGpu>()) as i32,
                glow::DYNAMIC_DRAW,
            );
            gl.bind_buffer(glow::SHADER_STORAGE_BUFFER, None);
            gl.bind_buffer(glow::UNIFORM_BUFFER, None);

            let atlas_tex = gl.create_texture().map_err(|e| format!("glyph atlas: {e}"))?;
            gl.bind_texture(glow::TEXTURE_2D, Some(atlas_tex));
            gl.tex_storage_2d(glow::TEXTURE_2D, 1, glow::R8, ATLAS_SIZE, ATLAS_SIZE);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
            let zero_row = vec![0u8; (ATLAS_SIZE * ATLAS_SIZE) as usize];
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            gl.tex_sub_image_2d(
                glow::TEXTURE_2D,
                0,
                0,
                0,
                ATLAS_SIZE,
                ATLAS_SIZE,
                glow::RED,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(&zero_row)),
            );
            gl.bind_texture(glow::TEXTURE_2D, None);

            let icon_atlas_tex = gl.create_texture().map_err(|e| format!("icon atlas: {e}"))?;
            gl.bind_texture(glow::TEXTURE_2D, Some(icon_atlas_tex));
            gl.tex_storage_2d(glow::TEXTURE_2D, 1, glow::RGBA8, ICON_ATLAS_SIZE, ICON_ATLAS_SIZE);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
            let zero_icons = vec![0u8; (ICON_ATLAS_SIZE * ICON_ATLAS_SIZE * 4) as usize];
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
            gl.tex_sub_image_2d(
                glow::TEXTURE_2D,
                0,
                0,
                0,
                ICON_ATLAS_SIZE,
                ICON_ATLAS_SIZE,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(&zero_icons)),
            );
            gl.bind_texture(glow::TEXTURE_2D, None);

            Ok(Self {
                gl,
                prog,
                vao,
                globals_ubo,
                shapes_ssbo,
                shapes_cap: initial_cap,
                atlas_tex,
                icon_atlas_tex,
                icon_loader: IconLoader::new(),
                icon_cache: HashMap::with_capacity(128),
                icon_slot_owners: vec![None; ICON_CAPACITY],
                next_icon_slot: 0,
                font,
                glyph_cache: HashMap::with_capacity(256),
                atlas_x: 1,
                atlas_y: 1,
                atlas_row_h: 0,
                scratch: Vec::with_capacity(256),
            })
        }
    }

    /// Registers a wakeup callback (e.g. `calloop::ping`) invoked by the background
    /// icon worker whenever a newly decoded icon is ready to upload & draw.
    pub fn set_icon_wake_callback(&self, cb: Arc<dyn Fn() + Send + Sync>) {
        self.icon_loader.set_wake_callback(cb);
    }

    /// Uploads any freshly decoded background icons into the GPU RGBA8 atlas.
    /// Returns `true` if at least one icon changed state.
    pub fn drain_ready_icons(&mut self) -> bool {
        let mut uploaded_any = false;
        while let Some(decoded) = self.icon_loader.try_recv() {
            match decoded.rgba {
                Some(rgba) if rgba.len() == (ICON_PX * ICON_PX * 4) as usize => {
                    let uv = self.upload_icon_rgba(&decoded.name, &rgba);
                    self.icon_cache.insert(decoded.name, IconSlot::Ready(uv));
                    uploaded_any = true;
                }
                _ => {
                    self.icon_cache.insert(decoded.name, IconSlot::Missing);
                }
            }
        }
        uploaded_any
    }

    fn upload_icon_rgba(&mut self, name: &str, rgba: &[u8]) -> [f32; 4] {
        let slot = self.next_icon_slot % ICON_CAPACITY;
        self.next_icon_slot = self.next_icon_slot.wrapping_add(1);

        if let Some(old_name) = self.icon_slot_owners[slot].replace(name.to_owned()) {
            if old_name != name {
                self.icon_cache.remove(&old_name);
            }
        }

        let col = (slot % ICON_GRID) as i32;
        let row = (slot / ICON_GRID) as i32;
        let x = col * ICON_CELL + ICON_PAD;
        let y = row * ICON_CELL + ICON_PAD;
        let px = ICON_PX as i32;

        unsafe {
            let prev_tex = self.gl.get_parameter_i32(glow::TEXTURE_BINDING_2D);
            let prev_align = self.gl.get_parameter_i32(glow::UNPACK_ALIGNMENT);
            self.gl.bind_texture(glow::TEXTURE_2D, Some(self.icon_atlas_tex));
            self.gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
            self.gl.tex_sub_image_2d(
                glow::TEXTURE_2D,
                0,
                x,
                y,
                px,
                px,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(rgba)),
            );
            self.gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, prev_align);
            self.gl.bind_texture(
                glow::TEXTURE_2D,
                std::num::NonZeroU32::new(prev_tex as u32).map(glow::NativeTexture),
            );
        }

        let inv = 1.0 / ICON_ATLAS_SIZE as f32;
        [
            x as f32 * inv,
            y as f32 * inv,
            (x + px) as f32 * inv,
            (y + px) as f32 * inv,
        ]
    }

    /// Measures text width in logical points at `size`.
    pub fn measure_text(&mut self, text: &str, size: f32, ppp: f32) -> f32 {
        let Some(_) = &self.font else {
            return text.chars().count() as f32 * size * 0.56;
        };
        let px_size = (size * ppp).clamp(6.0, 96.0);
        let mut width = 0.0;
        for ch in text.chars() {
            if let Some(g) = self.ensure_glyph(ch, px_size) {
                width += g.advance / ppp;
            }
        }
        width
    }

    /// Renders all `cmds` in a single instanced GLES 3.2 draw call, saving and
    /// restoring all modified GL state.
    pub fn render(&mut self, screen_w: i32, screen_h: i32, ppp: f32, y_down_fbo: bool, cmds: &[UiCmd]) {
        if screen_w <= 0 || screen_h <= 0 || cmds.is_empty() {
            return;
        }
        let _guard = crate::renderer::GlStateGuard::capture(Arc::clone(&self.gl));
        self.render_unchecked(screen_w, screen_h, ppp, y_down_fbo, cmds);
    }

    /// Fast draw called inside an active [`crate::GlStateGuard`] (zero `glGet*` stalls!).
    pub fn render_unchecked(
        &mut self,
        screen_w: i32,
        screen_h: i32,
        ppp: f32,
        y_down_fbo: bool,
        cmds: &[UiCmd],
    ) {
        self.render_damaged_unchecked(screen_w, screen_h, ppp, y_down_fbo, cmds, None);
    }

    /// Damage-scissored fast path for `DrmCompositor` partial-damage frames.
    pub fn render_damaged_unchecked(
        &mut self,
        screen_w: i32,
        screen_h: i32,
        ppp: f32,
        y_down_fbo: bool,
        cmds: &[UiCmd],
        damage: Option<&[[i32; 4]]>,
    ) {
        if screen_w <= 0 || screen_h <= 0 || cmds.is_empty() {
            return;
        }

        // Upload any freshly decoded background icons before packing draw instances.
        self.drain_ready_icons();

        self.scratch.clear();
        let clip = [0.0, 0.0, screen_w as f32, screen_h as f32];

        for cmd in cmds {
            match cmd {
                UiCmd::Rect { rect, corner, color, color2, gradient_dir, stroke, soft } => {
                    let size = rect.size().max(Vec2::splat(0.5));
                    let (rad, power) = corner.resolve(size);
                    let c2 = color2.unwrap_or(*color);
                    self.scratch.push(ShapeGpu {
                        rect: [rect.min.x * ppp, rect.min.y * ppp, rect.max.x * ppp, rect.max.y * ppp],
                        uv: [gradient_dir.x, gradient_dir.y, 0.0, 0.0],
                        color: color.to_array(),
                        color2: c2.to_array(),
                        radius: [rad.x * ppp, rad.y * ppp],
                        stroke: *stroke * ppp,
                        soft: *soft * ppp,
                        clip,
                        kind: KIND_RRECT,
                        power,
                        _pad0: 0.0,
                        _pad1: 0.0,
                    });
                }
                UiCmd::Arc { rect, start_rad, sweep_rad, stroke, color, color2 } => {
                    self.scratch.push(ShapeGpu {
                        rect: [rect.min.x * ppp, rect.min.y * ppp, rect.max.x * ppp, rect.max.y * ppp],
                        uv: [0.0; 4],
                        color: color.to_array(),
                        color2: color2.to_array(),
                        radius: [*start_rad, *sweep_rad],
                        stroke: *stroke * ppp,
                        soft: 0.0,
                        clip,
                        kind: KIND_ARC,
                        power: 2.0,
                        _pad0: 0.0,
                        _pad1: 0.0,
                    });
                }
                UiCmd::Line { a, b, stroke, color } => {
                    self.scratch.push(ShapeGpu {
                        rect: [a.x * ppp, a.y * ppp, b.x * ppp, b.y * ppp],
                        uv: [0.0; 4],
                        color: color.to_array(),
                        color2: color.to_array(),
                        radius: [0.0; 2],
                        stroke: *stroke * ppp,
                        soft: 0.0,
                        clip,
                        kind: KIND_LINE,
                        power: 2.0,
                        _pad0: 0.0,
                        _pad1: 0.0,
                    });
                }
                UiCmd::Text { text, pos, size, color, align } => {
                    if self.font.is_none() || text.is_empty() {
                        continue;
                    }
                    let px_size = (*size * ppp).clamp(6.0, 96.0);
                    let total_w = {
                        let mut w = 0.0;
                        for ch in text.chars() {
                            if let Some(g) = self.ensure_glyph(ch, px_size) {
                                w += g.advance;
                            }
                        }
                        w
                    };
                    let mut pen_x = match align {
                        TextAlign::Left => pos.x * ppp,
                        TextAlign::Center => pos.x * ppp - total_w * 0.5,
                        TextAlign::Right => pos.x * ppp - total_w,
                    };
                    let baseline_y = (pos.y * ppp + px_size * 0.34).round();
                    let col = color.to_array();

                    for ch in text.chars() {
                        if let Some(g) = self.ensure_glyph(ch, px_size) {
                            if g.width > 0.0 && g.height > 0.0 {
                                let gx = (pen_x + g.xmin).round();
                                let gy = (baseline_y - g.height - g.ymin).round();
                                self.scratch.push(ShapeGpu {
                                    rect: [gx, gy, gx + g.width, gy + g.height],
                                    uv: g.uv,
                                    color: col,
                                    color2: col,
                                    radius: [0.0; 2],
                                    stroke: 0.0,
                                    soft: 0.0,
                                    clip,
                                    kind: KIND_GLYPH,
                                    power: 2.0,
                                    _pad0: 0.0,
                                    _pad1: 0.0,
                                });
                            }
                            pen_x += g.advance;
                        }
                    }
                }
                UiCmd::Icon { name, rect, corner, alpha, fallback_color, fallback_initial } => {
                    let size = rect.size().max(Vec2::splat(0.5));
                    let (rad, power) = corner.resolve(size);
                    let icon_uv = if !name.is_empty() {
                        match self.icon_cache.get(name.as_ref()).copied() {
                            Some(IconSlot::Ready(uv)) => Some(uv),
                            Some(IconSlot::Pending | IconSlot::Missing) => None,
                            None => {
                                let owned = name.as_ref().to_owned();
                                self.icon_cache.insert(owned.clone(), IconSlot::Pending);
                                self.icon_loader.request(owned);
                                None
                            }
                        }
                    } else {
                        None
                    };

                    if let Some(uv) = icon_uv {
                        self.scratch.push(ShapeGpu {
                            rect: [
                                rect.min.x * ppp,
                                rect.min.y * ppp,
                                rect.max.x * ppp,
                                rect.max.y * ppp,
                            ],
                            uv,
                            color: [1.0, 1.0, 1.0, *alpha],
                            color2: [1.0, 1.0, 1.0, *alpha],
                            radius: [rad.x * ppp, rad.y * ppp],
                            stroke: 0.0,
                            soft: 0.0,
                            clip,
                            kind: KIND_IMAGE,
                            power,
                            _pad0: 0.0,
                            _pad1: 0.0,
                        });
                    } else {
                        // Graceful tinted monogram badge while loading or if no icon exists.
                        let fb = fallback_color.to_array();
                        self.scratch.push(ShapeGpu {
                            rect: [
                                rect.min.x * ppp,
                                rect.min.y * ppp,
                                rect.max.x * ppp,
                                rect.max.y * ppp,
                            ],
                            uv: [0.0; 4],
                            color: fb,
                            color2: fb,
                            radius: [rad.x * ppp, rad.y * ppp],
                            stroke: 0.0,
                            soft: 0.0,
                            clip,
                            kind: KIND_RRECT,
                            power,
                            _pad0: 0.0,
                            _pad1: 0.0,
                        });
                        if self.font.is_some() {
                            let px_size = (size.y * 0.48 * ppp).clamp(6.0, 96.0);
                            if let Some(g) = self.ensure_glyph(*fallback_initial, px_size) {
                                if g.width > 0.0 && g.height > 0.0 {
                                    let center = rect.center();
                                    let gx = (center.x * ppp - g.advance * 0.5 + g.xmin).round();
                                    let baseline_y = (center.y * ppp + px_size * 0.34).round();
                                    let gy = (baseline_y - g.height - g.ymin).round();
                                    let white = [1.0, 1.0, 1.0, 0.96 * *alpha];
                                    self.scratch.push(ShapeGpu {
                                        rect: [gx, gy, gx + g.width, gy + g.height],
                                        uv: g.uv,
                                        color: white,
                                        color2: white,
                                        radius: [0.0; 2],
                                        stroke: 0.0,
                                        soft: 0.0,
                                        clip,
                                        kind: KIND_GLYPH,
                                        power: 2.0,
                                        _pad0: 0.0,
                                        _pad1: 0.0,
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }

        if self.scratch.is_empty() {
            return;
        }

        unsafe {
            let gl = &self.gl;
            let globals = ShapeGlobalsUbo {
                size: [screen_w as f32, screen_h as f32],
                ppp,
                y_sign: if y_down_fbo { 1.0 } else { -1.0 },
            };
            gl.bind_buffer(glow::UNIFORM_BUFFER, Some(self.globals_ubo));
            gl.buffer_sub_data_u8_slice(glow::UNIFORM_BUFFER, 0, bytemuck::bytes_of(&globals));

            if self.scratch.len() > self.shapes_cap {
                self.shapes_cap = self.scratch.len().next_power_of_two();
                gl.bind_buffer(glow::SHADER_STORAGE_BUFFER, Some(self.shapes_ssbo));
                gl.buffer_data_size(
                    glow::SHADER_STORAGE_BUFFER,
                    (self.shapes_cap * std::mem::size_of::<ShapeGpu>()) as i32,
                    glow::DYNAMIC_DRAW,
                );
            } else {
                gl.bind_buffer(glow::SHADER_STORAGE_BUFFER, Some(self.shapes_ssbo));
            }
            gl.buffer_sub_data_u8_slice(
                glow::SHADER_STORAGE_BUFFER,
                0,
                bytemuck::cast_slice(&self.scratch),
            );

            gl.viewport(0, 0, screen_w, screen_h);
            gl.enable(glow::BLEND);
            gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);

            gl.use_program(Some(self.prog));
            gl.bind_vertex_array(Some(self.vao));
            gl.bind_buffer_base(glow::UNIFORM_BUFFER, 0, Some(self.globals_ubo));
            gl.bind_buffer_base(glow::SHADER_STORAGE_BUFFER, 1, Some(self.shapes_ssbo));
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.atlas_tex));
            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.icon_atlas_tex));

            match damage {
                Some(rects) => {
                    gl.enable(glow::SCISSOR_TEST);
                    for &[x, y, w, h] in rects {
                        if w <= 0 || h <= 0 {
                            continue;
                        }
                        let sy = if y_down_fbo { y } else { screen_h - y - h };
                        gl.scissor(x, sy, w, h);
                        gl.draw_arrays_instanced(glow::TRIANGLE_STRIP, 0, 4, self.scratch.len() as i32);
                    }
                    gl.disable(glow::SCISSOR_TEST);
                }
                None => {
                    gl.disable(glow::SCISSOR_TEST);
                    gl.draw_arrays_instanced(glow::TRIANGLE_STRIP, 0, 4, self.scratch.len() as i32);
                }
            }

            // Cleanly unbind unit 1 and restore unit 0 so Smithay GL state stays spotless.
            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.active_texture(glow::TEXTURE0);
        }
    }

    fn ensure_glyph(&mut self, ch: char, px_size: f32) -> Option<CachedGlyph> {
        let size_key = (px_size * 4.0).round() as u16;
        if let Some(&cached) = self.glyph_cache.get(&(ch, size_key)) {
            return Some(cached);
        }
        let font = self.font.as_ref()?;
        let (metrics, bitmap) = font.rasterize(ch, size_key as f32 * 0.25);

        let w = metrics.width as i32;
        let h = metrics.height as i32;
        let uv = if w > 0 && h > 0 {
            if self.atlas_x + w + 2 >= ATLAS_SIZE {
                self.atlas_x = 1;
                self.atlas_y += self.atlas_row_h + 2;
                self.atlas_row_h = 0;
            }
            if self.atlas_y + h + 2 >= ATLAS_SIZE {
                // Atlas full: reset cursor cleanly (rare for UI text).
                self.glyph_cache.clear();
                self.atlas_x = 1;
                self.atlas_y = 1;
                self.atlas_row_h = 0;
            }
            let x = self.atlas_x;
            let y = self.atlas_y;
            self.atlas_x += w + 2;
            self.atlas_row_h = self.atlas_row_h.max(h);

            unsafe {
                let prev_tex = self.gl.get_parameter_i32(glow::TEXTURE_BINDING_2D);
                let prev_align = self.gl.get_parameter_i32(glow::UNPACK_ALIGNMENT);
                self.gl.bind_texture(glow::TEXTURE_2D, Some(self.atlas_tex));
                self.gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
                self.gl.tex_sub_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    x,
                    y,
                    w,
                    h,
                    glow::RED,
                    glow::UNSIGNED_BYTE,
                    glow::PixelUnpackData::Slice(Some(&bitmap)),
                );
                self.gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, prev_align);
                self.gl.bind_texture(
                    glow::TEXTURE_2D,
                    std::num::NonZeroU32::new(prev_tex as u32).map(glow::NativeTexture),
                );
            }

            let inv = 1.0 / ATLAS_SIZE as f32;
            [x as f32 * inv, y as f32 * inv, (x + w) as f32 * inv, (y + h) as f32 * inv]
        } else {
            [0.0; 4]
        };

        let cached = CachedGlyph {
            uv,
            width: w as f32,
            height: h as f32,
            xmin: metrics.xmin as f32,
            ymin: metrics.ymin as f32,
            advance: metrics.advance_width,
        };
        self.glyph_cache.insert((ch, size_key), cached);
        Some(cached)
    }
}

impl Drop for UiRenderer {
    fn drop(&mut self) {
        unsafe {
            self.gl.delete_program(self.prog);
            self.gl.delete_vertex_array(self.vao);
            self.gl.delete_buffer(self.globals_ubo);
            self.gl.delete_buffer(self.shapes_ssbo);
            self.gl.delete_texture(self.atlas_tex);
            self.gl.delete_texture(self.icon_atlas_tex);
        }
    }
}

fn load_system_ui_font() -> Option<Font> {
    let home = std::env::var("HOME").unwrap_or_default();
    let candidates = [
        format!("{home}/.local/share/fonts/Inter/extras/ttf/InterDisplay-Medium.ttf"),
        format!("{home}/.local/share/fonts/Inter/extras/ttf/Inter-Medium.ttf"),
        format!("{home}/.local/share/fonts/Inter/extras/ttf/Inter-Regular.ttf"),
        format!("{home}/.local/share/fonts/Noto_Sans/static/NotoSans-Medium.ttf"),
        format!("{home}/.local/share/fonts/Noto_Sans/static/NotoSans-Regular.ttf"),
        "/usr/share/fonts/TTF/Inter-Medium.ttf".to_string(),
        "/usr/share/fonts/noto/NotoSans-Medium.ttf".to_string(),
        "/usr/share/fonts/noto/NotoSans-Regular.ttf".to_string(),
        "/usr/share/fonts/TTF/DejaVuSans.ttf".to_string(),
        format!("{home}/.local/share/fonts/JetBrains/JetBrainsMonoNerdFont-Regular.ttf"),
    ];
    for p in candidates {
        let path = PathBuf::from(&p);
        if let Ok(bytes) = std::fs::read(&path) {
            if let Ok(font) = Font::from_bytes(bytes, FontSettings::default()) {
                info!("Loaded Vitra UI font: {}", path.display());
                return Some(font);
            }
        }
    }
    warn!("No system TTF font found for Vitra UI; top bar text will be hidden");
    None
}

unsafe fn compile_shader(gl: &glow::Context, stage: u32, src: &str) -> Result<glow::Shader, String> {
    let sh = unsafe { gl.create_shader(stage).map_err(|e| format!("create ui shader: {e}"))? };
    unsafe {
        gl.shader_source(sh, src);
        gl.compile_shader(sh);
        if !gl.get_shader_compile_status(sh) {
            let log = gl.get_shader_info_log(sh);
            gl.delete_shader(sh);
            return Err(format!("compile ui shader failed:\n{log}"));
        }
    }
    Ok(sh)
}

unsafe fn link_vf(gl: &glow::Context, vs_src: &str, fs_src: &str) -> Result<glow::Program, String> {
    let vs = unsafe { compile_shader(gl, glow::VERTEX_SHADER, vs_src)? };
    let fs = match unsafe { compile_shader(gl, glow::FRAGMENT_SHADER, fs_src) } {
        Ok(s) => s,
        Err(e) => {
            unsafe { gl.delete_shader(vs) };
            return Err(e);
        }
    };
    let prog = unsafe { gl.create_program().map_err(|e| format!("create ui program: {e}"))? };
    unsafe {
        gl.attach_shader(prog, vs);
        gl.attach_shader(prog, fs);
        gl.link_program(prog);
        gl.delete_shader(vs);
        gl.delete_shader(fs);
        if !gl.get_program_link_status(prog) {
            let log = gl.get_program_info_log(prog);
            gl.delete_program(prog);
            return Err(format!("link ui program failed:\n{log}"));
        }
    }
    Ok(prog)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shape_gpu_std430_size() {
        assert_eq!(std::mem::size_of::<ShapeGlobalsUbo>(), 16);
        assert_eq!(std::mem::size_of::<ShapeGpu>(), 112);
    }
}
