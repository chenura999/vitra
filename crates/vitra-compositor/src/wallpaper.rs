//! Desktop wallpaper renderer supporting both:
//! - Custom image wallpapers (`--wallpaper /path/to/image.png|jpg|webp`, aspect-cover)
//! - Zero-asset procedural Tahoe-inspired optical shader fallback

use std::path::Path;
use std::sync::Arc;

use glow::HasContext;
use tracing::{info, warn};

const WALLPAPER_VS: &str = r#"#version 320 es
precision highp float;

out vec2 v_uv;

void main() {
    float x = float((gl_VertexID << 1) & 2);
    float y = float(gl_VertexID & 2);
    v_uv = vec2(x, y);
    gl_Position = vec4(x * 2.0 - 1.0, y * 2.0 - 1.0, 0.0, 1.0);
}
"#;

const PROCEDURAL_FS: &str = r#"#version 320 es
precision highp float;

uniform vec2 u_size;
uniform float u_y_down;

in vec2 v_uv;
out vec4 frag_color;

void main() {
    // Convert to screen top-down coordinates regardless of FBO orientation.
    vec2 uv = vec2(v_uv.x, mix(1.0 - v_uv.y, v_uv.y, u_y_down));
    vec2 px = uv * u_size;
    float aspect = u_size.x / max(u_size.y, 1.0);
    vec2 p = vec2((uv.x - 0.5) * aspect, uv.y - 0.5);

    vec3 sky_top = vec3(0.05, 0.11, 0.24);
    vec3 sky_mid = vec3(0.11, 0.28, 0.48);
    vec3 sky_bot = vec3(0.16, 0.44, 0.54);
    vec3 col = mix(sky_top, sky_mid, smoothstep(0.0, 0.55, uv.y));
    col = mix(col, sky_bot, smoothstep(0.45, 1.0, uv.y));

    float orb1 = exp(-dot(p - vec2(-0.42, -0.14), p - vec2(-0.42, -0.14)) * 4.5);
    float orb2 = exp(-dot(p - vec2( 0.36, -0.05), p - vec2( 0.36, -0.05)) * 5.2);
    float orb3 = exp(-dot(p - vec2( 0.04,  0.28), p - vec2( 0.04,  0.28)) * 4.0);
    col += vec3(0.96, 0.42, 0.24) * orb1 * 0.65;
    col += vec3(0.22, 0.78, 0.92) * orb2 * 0.55;
    col += vec3(0.95, 0.78, 0.35) * orb3 * 0.48;

    float w1 = 0.56 + 0.08 * sin(uv.x * 5.2 + 0.6) + 0.03 * cos(uv.x * 11.0);
    float w2 = 0.70 + 0.06 * sin(uv.x * 4.1 + 2.4) + 0.025 * sin(uv.x * 9.5);
    float m1 = smoothstep(w1 - 0.015, w1 + 0.015, uv.y);
    float m2 = smoothstep(w2 - 0.012, w2 + 0.012, uv.y);
    col = mix(col, vec3(0.09, 0.20, 0.36) + vec3(0.14, 0.30, 0.45) * (1.0 - uv.y), m1 * 0.72);
    col = mix(col, vec3(0.04, 0.09, 0.17), m2 * 0.80);

    vec2 cell = abs(fract(px / 48.0 - 0.5) - 0.5) * 48.0;
    float line = 1.0 - smoothstep(0.5, 1.35, min(cell.x, cell.y));
    col += vec3(1.0) * line * 0.05;

    float vig = 1.0 - dot(p * 0.65, p * 0.65);
    col *= clamp(vig, 0.55, 1.05);

    float dither = fract(52.9829189 * fract(dot(px, vec2(0.06711056, 0.00583715)))) - 0.5;
    frag_color = vec4(clamp(col + dither / 255.0, 0.0, 1.0), 1.0);
}
"#;

const IMAGE_FS: &str = r#"#version 320 es
precision highp float;

layout(binding = 0) uniform sampler2D u_tex;
uniform vec2 u_size;
uniform vec2 u_img_size;
uniform float u_y_down;

in vec2 v_uv;
out vec4 frag_color;

void main() {
    vec2 uv = vec2(v_uv.x, mix(1.0 - v_uv.y, v_uv.y, u_y_down));
    float screen_aspect = u_size.x / max(u_size.y, 1.0);
    float img_aspect = u_img_size.x / max(u_img_size.y, 1.0);
    vec2 scale = vec2(1.0);
    if (screen_aspect > img_aspect) {
        scale.y = img_aspect / screen_aspect;
    } else {
        scale.x = screen_aspect / img_aspect;
    }
    vec2 tex_uv = (uv - 0.5) * scale + 0.5;
    frag_color = vec4(texture(u_tex, clamp(tex_uv, 0.0, 1.0)).rgb, 1.0);
}
"#;

pub struct WallpaperRenderer {
    gl: Arc<glow::Context>,
    image_prog: glow::Program,
    procedural_prog: Option<glow::Program>,
    vao: glow::VertexArray,
    size_loc: Option<glow::UniformLocation>,
    y_down_loc: Option<glow::UniformLocation>,
    img_size_loc: Option<glow::UniformLocation>,
    proc_size_loc: Option<glow::UniformLocation>,
    proc_y_down_loc: Option<glow::UniformLocation>,
    /// Either a loaded custom image or a once-baked procedural texture `(tex, w, h, is_baked)`.
    texture: Option<(glow::Texture, i32, i32, bool)>,
    /// True when showing a custom image wallpaper; false when using the procedural Tahoe shader.
    is_custom_image: bool,
    /// CPU-decoded custom wallpaper queued for upload inside the next active GL context draw.
    pending_upload: Option<(Vec<u8>, i32, i32)>,
    /// Signals that `backdrop_tex` must be regenerated on the next active GL draw.
    dirty_backdrop: bool,
    /// Signals switching back to procedural Tahoe on the next active GL draw.
    reset_to_procedural: bool,
    /// Cached screen-sized Y-down FBO holding clean wallpaper (used as smear-free backdrop
    /// for `AppGlassElement` behind translucent blurred terminals during partial-damage frames).
    backdrop_tex: Option<(glow::Texture, glow::Framebuffer, i32, i32)>,
    /// Monotonic generation bumped whenever wallpaper image/shader changes (drives static blur cache).
    backdrop_gen: u64,
    /// Extracted wallpaper luminance + chromatic Dark/Light accent colors (pure Rust, < 0.5 ms).
    palette: WallpaperPalette,
}

/// Extracted chromatic harmony from the active wallpaper (zero external `matugen`/`pywal` daemon!).
#[derive(Clone, Copy, Debug)]
pub struct WallpaperPalette {
    pub mean_luma: f32,
    pub dark_accent: vitra_glass::Color,
    pub light_accent: vitra_glass::Color,
}

impl WallpaperPalette {
    pub const PROCEDURAL_TAHOE: Self = Self {
        mean_luma: 0.24,
        dark_accent: vitra_glass::Color::rgb(0.20, 0.68, 0.98),
        light_accent: vitra_glass::Color::rgb(0.06, 0.48, 0.86),
    };

    pub const DEFAULT_ACCENT_DARK: vitra_glass::Color = vitra_glass::Color::rgb(0.18, 0.56, 1.0);
    pub const DEFAULT_ACCENT_LIGHT: vitra_glass::Color = vitra_glass::Color::rgb(0.08, 0.44, 0.90);
}

/// Caps decoded wallpaper dimensions to 2560px longest edge so 5K/8K PNGs don't waste 60–120 MB VRAM/RAM.
const MAX_WALLPAPER_DIM: u32 = 2560;

fn decode_and_cap_wallpaper(p: &Path) -> Result<(Vec<u8>, u32, u32, WallpaperPalette), String> {
    let mut img = image::open(p)
        .map_err(|e| format!("failed to open wallpaper '{}': {e}", p.display()))?;
    if img.width() > MAX_WALLPAPER_DIM || img.height() > MAX_WALLPAPER_DIM {
        img = img.resize(
            MAX_WALLPAPER_DIM,
            MAX_WALLPAPER_DIM,
            image::imageops::FilterType::Triangle,
        );
    }
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    let raw = rgba.into_raw();
    let palette = extract_wallpaper_palette(&raw);
    Ok((raw, w, h, palette))
}

impl WallpaperRenderer {
    pub fn new(gl: Arc<glow::Context>, image_path: Option<&Path>) -> Result<Self, String> {
        let loaded_img = image_path.and_then(|p| match decode_and_cap_wallpaper(p) {
            Ok((raw, w, h, palette)) => {
                info!(
                    "Loaded custom wallpaper: {} ({w}x{h}, luma={:.2}, accent=#{:02x}{:02x}{:02x})",
                    p.display(),
                    palette.mean_luma,
                    (palette.dark_accent.r * 255.0) as u8,
                    (palette.dark_accent.g * 255.0) as u8,
                    (palette.dark_accent.b * 255.0) as u8,
                );
                Some((raw, w, h, palette))
            }
            Err(err) => {
                warn!("Failed to load wallpaper '{}': {err}; using baked procedural fallback", p.display());
                None
            }
        });

        unsafe {
            let image_prog = link_vf(&gl, WALLPAPER_VS, IMAGE_FS)?;
            let size_loc = gl.get_uniform_location(image_prog, "u_size");
            let y_down_loc = gl.get_uniform_location(image_prog, "u_y_down");
            let img_size_loc = gl.get_uniform_location(image_prog, "u_img_size");

            let (procedural_prog, proc_size_loc, proc_y_down_loc, texture, palette) =
                if let Some((pixels, w, h, palette)) = loaded_img {
                    let tex = gl.create_texture().map_err(|e| format!("wallpaper tex: {e}"))?;
                    gl.bind_texture(glow::TEXTURE_2D, Some(tex));
                    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
                    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
                    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
                    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
                    gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
                    gl.tex_image_2d(
                        glow::TEXTURE_2D,
                        0,
                        glow::RGBA8 as i32,
                        w as i32,
                        h as i32,
                        0,
                        glow::RGBA,
                        glow::UNSIGNED_BYTE,
                        glow::PixelUnpackData::Slice(Some(&pixels)),
                    );
                    gl.bind_texture(glow::TEXTURE_2D, None);
                    (None, None, None, Some((tex, w as i32, h as i32, false)), palette)
                } else {
                    let proc_prog = link_vf(&gl, WALLPAPER_VS, PROCEDURAL_FS)?;
                    let ps = gl.get_uniform_location(proc_prog, "u_size");
                    let py = gl.get_uniform_location(proc_prog, "u_y_down");
                    (Some(proc_prog), ps, py, None, WallpaperPalette::PROCEDURAL_TAHOE)
                };

            let vao = gl.create_vertex_array().map_err(|e| format!("wallpaper vao: {e}"))?;
            let is_custom_image = texture.is_some();
            Ok(Self {
                gl,
                image_prog,
                procedural_prog,
                vao,
                size_loc,
                y_down_loc,
                img_size_loc,
                proc_size_loc,
                proc_y_down_loc,
                texture,
                is_custom_image,
                pending_upload: None,
                dirty_backdrop: false,
                reset_to_procedural: false,
                backdrop_tex: None,
                backdrop_gen: 1,
                palette,
            })
        }
    }

    /// Average perceived luminance (`0.0` dark .. `1.0` bright) of the active wallpaper.
    #[allow(dead_code)]
    #[inline]
    pub fn mean_luminance(&self) -> f32 {
        self.palette.mean_luma
    }

    /// Returns `true` when the active wallpaper is dark enough to prefer Dark theme.
    #[inline]
    pub fn prefers_dark_theme(&self) -> bool {
        self.palette.mean_luma < 0.52
    }

    /// Returns the extracted chromatic accent color calibrated for Dark or Light Liquid Glass.
    #[inline]
    pub fn accent_color(&self, prefer_dark: bool) -> vitra_glass::Color {
        if prefer_dark {
            self.palette.dark_accent
        } else {
            self.palette.light_accent
        }
    }

    /// Monotonic generation ID incremented whenever the wallpaper changes (drives cached blur pyramid).
    #[inline]
    pub fn backdrop_generation(&self) -> u64 {
        self.backdrop_gen
    }

    /// Hot-swaps the desktop wallpaper live (custom image or `None` for procedural Tahoe).
    ///
    /// Decodes/downscales image bytes & extracts luminance + accent palette immediately on the CPU
    /// while deferring GL texture creation/deletion to the next active GL frame (`apply_pending_gl`),
    /// so calling this from input or IPC callbacks is 100% safe even when EGL isn't bound.
    pub fn reload(&mut self, image_path: Option<&Path>) -> Result<(), String> {
        if let Some(p) = image_path {
            let (pixels, w, h, palette) = decode_and_cap_wallpaper(p)?;
            self.palette = palette;
            self.pending_upload = Some((pixels, w as i32, h as i32));
            self.is_custom_image = true;
            self.reset_to_procedural = false;
            self.dirty_backdrop = true;
            self.backdrop_gen = self.backdrop_gen.wrapping_add(1);
            info!(
                "Hot-swapped wallpaper: {} ({w}x{h}, luma={:.2}, accent=#{:02x}{:02x}{:02x})",
                p.display(),
                self.palette.mean_luma,
                (self.palette.dark_accent.r * 255.0) as u8,
                (self.palette.dark_accent.g * 255.0) as u8,
                (self.palette.dark_accent.b * 255.0) as u8,
            );
        } else {
            self.pending_upload = None;
            self.is_custom_image = false;
            self.reset_to_procedural = true;
            self.dirty_backdrop = true;
            self.backdrop_gen = self.backdrop_gen.wrapping_add(1);
            self.palette = WallpaperPalette::PROCEDURAL_TAHOE;
            info!("Switched wallpaper to procedural Tahoe shader");
        }
        Ok(())
    }

    /// Applies any queued CPU-decoded wallpaper upload or procedural reset inside an
    /// active OpenGL ES context.
    unsafe fn apply_pending_gl(&mut self) {
        unsafe {
            if self.dirty_backdrop {
                self.dirty_backdrop = false;
                if let Some((old_t, old_f, _, _)) = self.backdrop_tex.take() {
                    self.gl.delete_framebuffer(old_f);
                    self.gl.delete_texture(old_t);
                }
            }
            if let Some((pixels, w, h)) = self.pending_upload.take() {
                if let Some((old_tex, _, _, _)) = self.texture.take() {
                    self.gl.delete_texture(old_tex);
                }
                match self.gl.create_texture() {
                    Ok(tex) => {
                        self.gl.bind_texture(glow::TEXTURE_2D, Some(tex));
                        self.gl.tex_parameter_i32(
                            glow::TEXTURE_2D,
                            glow::TEXTURE_MIN_FILTER,
                            glow::LINEAR as i32,
                        );
                        self.gl.tex_parameter_i32(
                            glow::TEXTURE_2D,
                            glow::TEXTURE_MAG_FILTER,
                            glow::LINEAR as i32,
                        );
                        self.gl.tex_parameter_i32(
                            glow::TEXTURE_2D,
                            glow::TEXTURE_WRAP_S,
                            glow::CLAMP_TO_EDGE as i32,
                        );
                        self.gl.tex_parameter_i32(
                            glow::TEXTURE_2D,
                            glow::TEXTURE_WRAP_T,
                            glow::CLAMP_TO_EDGE as i32,
                        );
                        self.gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
                        self.gl.tex_image_2d(
                            glow::TEXTURE_2D,
                            0,
                            glow::RGBA8 as i32,
                            w,
                            h,
                            0,
                            glow::RGBA,
                            glow::UNSIGNED_BYTE,
                            glow::PixelUnpackData::Slice(Some(&pixels)),
                        );
                        self.gl.bind_texture(glow::TEXTURE_2D, None);
                        self.texture = Some((tex, w, h, false));
                    }
                    Err(err) => {
                        warn!("Failed to create wallpaper GL texture: {err}");
                        self.is_custom_image = false;
                        self.reset_to_procedural = true;
                    }
                }
            } else if self.reset_to_procedural {
                self.reset_to_procedural = false;
                if let Some((old_tex, _, _, _)) = self.texture.take() {
                    self.gl.delete_texture(old_tex);
                }
                if self.procedural_prog.is_none() {
                    if let Ok(proc_prog) = link_vf(&self.gl, WALLPAPER_VS, PROCEDURAL_FS) {
                        self.proc_size_loc = self.gl.get_uniform_location(proc_prog, "u_size");
                        self.proc_y_down_loc = self.gl.get_uniform_location(proc_prog, "u_y_down");
                        self.procedural_prog = Some(proc_prog);
                    }
                }
            }
        }
    }

    /// Bakes the static procedural Tahoe shader ONCE into a GPU texture for
    /// `(width, height)`, avoiding 2M+ expensive trig/exp fragment ops per frame.
    unsafe fn ensure_baked_procedural(
        &mut self,
        width: i32,
        height: i32,
        restore_draw_fbo: Option<glow::Framebuffer>,
    ) {
        if self.is_custom_image {
            return;
        }
        let Some(proc_prog) = self.procedural_prog else { return };
        if let Some((_, tw, th, true)) = self.texture {
            if tw == width && th == height {
                return;
            }
        }
        unsafe {
            if let Some((old_tex, _, _, true)) = self.texture.take() {
                self.gl.delete_texture(old_tex);
            }
            let Ok(tex) = self.gl.create_texture() else { return };
            let Ok(fbo) = self.gl.create_framebuffer() else {
                self.gl.delete_texture(tex);
                return;
            };
            self.gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            self.gl.tex_storage_2d(glow::TEXTURE_2D, 1, glow::RGBA8, width, height);
            self.gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
            self.gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
            self.gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
            self.gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);

            self.gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(fbo));
            self.gl.framebuffer_texture_2d(
                glow::DRAW_FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(tex),
                0,
            );
            if self.gl.check_framebuffer_status(glow::DRAW_FRAMEBUFFER) == glow::FRAMEBUFFER_COMPLETE {
                self.gl.disable(glow::BLEND);
                self.gl.disable(glow::SCISSOR_TEST);
                self.gl.viewport(0, 0, width, height);
                self.gl.use_program(Some(proc_prog));
                if let Some(loc) = &self.proc_size_loc {
                    self.gl.uniform_2_f32(Some(loc), width as f32, height as f32);
                }
                // Bake top-down (`u_y_down = 1.0`) matching standard image texture layout.
                if let Some(loc) = &self.proc_y_down_loc {
                    self.gl.uniform_1_f32(Some(loc), 1.0);
                }
                self.gl.bind_vertex_array(Some(self.vao));
                self.gl.draw_arrays(glow::TRIANGLES, 0, 3);
                self.texture = Some((tex, width, height, true));
                info!("Baked procedural Tahoe wallpaper into {width}x{height} GPU texture");
            } else {
                self.gl.delete_texture(tex);
            }
            self.gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, restore_draw_fbo);
            self.gl.delete_framebuffer(fbo);
        }
    }

    /// Fast draw called inside an active `vitra_glass::GlStateGuard` (zero `glGet*` stalls!).
    ///
    /// When `damage` is `Some(rects)` (screen Y-down `[x, y, w, h]`), strictly scissors
    /// drawing to those damage rectangles so `DrmCompositor` partial-damage frames NEVER
    /// overwrite undamaged window pixels!
    pub fn draw_unchecked(
        &mut self,
        width: i32,
        height: i32,
        y_down_fbo: bool,
        draw_fbo: Option<glow::Framebuffer>,
        damage: Option<&[[i32; 4]]>,
    ) {
        if width <= 0 || height <= 0 {
            return;
        }
        unsafe {
            self.apply_pending_gl();
            self.ensure_baked_procedural(width, height, draw_fbo);
            let Some((tex, iw, ih, _)) = self.texture else { return };

            self.gl.disable(glow::BLEND);
            self.gl.viewport(0, 0, width, height);
            self.gl.use_program(Some(self.image_prog));
            if let Some(loc) = &self.size_loc {
                self.gl.uniform_2_f32(Some(loc), width as f32, height as f32);
            }
            if let Some(loc) = &self.y_down_loc {
                self.gl.uniform_1_f32(Some(loc), if y_down_fbo { 1.0 } else { 0.0 });
            }
            if let Some(loc) = &self.img_size_loc {
                self.gl.uniform_2_f32(Some(loc), iw as f32, ih as f32);
            }
            self.gl.active_texture(glow::TEXTURE0);
            self.gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            self.gl.bind_vertex_array(Some(self.vao));

            match damage {
                Some(rects) => {
                    self.gl.enable(glow::SCISSOR_TEST);
                    for &[x, y, w, h] in rects {
                        if w <= 0 || h <= 0 {
                            continue;
                        }
                        let sy = if y_down_fbo { y } else { height - y - h };
                        self.gl.scissor(x, sy, w, h);
                        self.gl.draw_arrays(glow::TRIANGLES, 0, 3);
                    }
                    self.gl.disable(glow::SCISSOR_TEST);
                }
                None => {
                    self.gl.disable(glow::SCISSOR_TEST);
                    self.gl.draw_arrays(glow::TRIANGLES, 0, 3);
                }
            }
        }
    }

    /// Returns a screen-sized, Y-down FBO containing the clean rendered wallpaper
    /// (baked once per output size). Allows `AppGlassElement` to blur translucent
    /// windows cleanly during partial-damage frames without ever sampling stale window text!
    pub fn clean_backdrop_fbo(
        &mut self,
        width: i32,
        height: i32,
        restore_draw_fbo: Option<glow::Framebuffer>,
    ) -> Option<glow::Framebuffer> {
        if width <= 0 || height <= 0 {
            return None;
        }
        if !self.dirty_backdrop {
            if let Some((_, fbo, bw, bh)) = self.backdrop_tex {
                if bw == width && bh == height {
                    return Some(fbo);
                }
            }
        }
        unsafe {
            self.apply_pending_gl();
            self.ensure_baked_procedural(width, height, restore_draw_fbo);
            if let Some((old_t, old_f, _, _)) = self.backdrop_tex.take() {
                self.gl.delete_framebuffer(old_f);
                self.gl.delete_texture(old_t);
            }
            let Ok(tex) = self.gl.create_texture() else { return None };
            let Ok(fbo) = self.gl.create_framebuffer() else {
                self.gl.delete_texture(tex);
                return None;
            };
            self.gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            self.gl.tex_storage_2d(glow::TEXTURE_2D, 1, glow::RGBA8, width, height);
            self.gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
            self.gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
            self.gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(fbo));
            self.gl.framebuffer_texture_2d(
                glow::DRAW_FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(tex),
                0,
            );
            if self.gl.check_framebuffer_status(glow::DRAW_FRAMEBUFFER) == glow::FRAMEBUFFER_COMPLETE {
                // Render wallpaper top-down (`y_down_fbo = true`) into `fbo`.
                self.draw_unchecked(width, height, true, Some(fbo), None);
                self.gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, restore_draw_fbo);
                self.backdrop_tex = Some((tex, fbo, width, height));
                return Some(fbo);
            }
            self.gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, restore_draw_fbo);
            self.gl.delete_framebuffer(fbo);
            self.gl.delete_texture(tex);
            None
        }
    }

    #[allow(dead_code)]
    pub fn draw(&mut self, width: i32, height: i32, y_down_fbo: bool) {
        let guard = vitra_glass::GlStateGuard::capture(Arc::clone(&self.gl));
        let draw_fbo = guard.draw_fbo();
        self.draw_unchecked(width, height, y_down_fbo, draw_fbo, None);
    }
}

impl Drop for WallpaperRenderer {
    fn drop(&mut self) {
        unsafe {
            if let Some((tex, fbo, _, _)) = self.backdrop_tex.take() {
                self.gl.delete_framebuffer(fbo);
                self.gl.delete_texture(tex);
            }
            if let Some((tex, _, _, _)) = self.texture.take() {
                self.gl.delete_texture(tex);
            }
            self.gl.delete_program(self.image_prog);
            if let Some(p) = self.procedural_prog.take() {
                self.gl.delete_program(p);
            }
            self.gl.delete_vertex_array(self.vao);
        }
    }
}

/// Fast subsampled Rec.601 luminance + 24-bin chroma-weighted HSV accent extractor (`< 0.5 ms`).
fn extract_wallpaper_palette(rgba: &[u8]) -> WallpaperPalette {
    let px_count = rgba.len() / 4;
    if px_count == 0 {
        return WallpaperPalette::PROCEDURAL_TAHOE;
    }
    let step = (px_count / 4096).max(1);
    let mut luma_sum = 0.0f64;
    let mut samples = 0u64;

    const BINS: usize = 24;
    let mut bin_weight = [0.0f64; BINS];
    let mut bin_sin = [0.0f64; BINS];
    let mut bin_cos = [0.0f64; BINS];
    let mut bin_sat = [0.0f64; BINS];

    let mut i = 0usize;
    while i < px_count {
        let base = i * 4;
        let r = rgba[base] as f64 / 255.0;
        let g = rgba[base + 1] as f64 / 255.0;
        let b = rgba[base + 2] as f64 / 255.0;
        luma_sum += 0.299 * r + 0.587 * g + 0.114 * b;
        samples += 1;

        let max_c = r.max(g).max(b);
        let min_c = r.min(g).min(b);
        let delta = max_c - min_c;
        let val = max_c;
        let sat = if max_c > 1e-4 { delta / max_c } else { 0.0 };

        // Weight colorful mid-to-bright pixels heavily so vivid signature hues shine through.
        if sat >= 0.16 && val >= 0.14 && val <= 0.97 {
            let mut hue = if delta <= 1e-5 {
                0.0
            } else if (max_c - r).abs() <= 1e-6 {
                ((g - b) / delta).rem_euclid(6.0) / 6.0
            } else if (max_c - g).abs() <= 1e-6 {
                ((b - r) / delta + 2.0) / 6.0
            } else {
                ((r - g) / delta + 4.0) / 6.0
            };
            hue = hue.rem_euclid(1.0);
            let bin = ((hue * BINS as f64) as usize).min(BINS - 1);
            let w = sat * sat * (0.35 + 0.65 * val);
            let angle = hue * std::f64::consts::TAU;
            bin_weight[bin] += w;
            bin_sin[bin] += angle.sin() * w;
            bin_cos[bin] += angle.cos() * w;
            bin_sat[bin] += sat * w;
        }
        i += step;
    }

    let mean_luma = if samples == 0 {
        0.25
    } else {
        (luma_sum / samples as f64) as f32
    };

    // Smooth adjacent hue bins slightly so split peaks on a bin boundary still win cleanly.
    let mut best_bin = 0usize;
    let mut best_score = 0.0f64;
    for b in 0..BINS {
        let prev = (b + BINS - 1) % BINS;
        let next = (b + 1) % BINS;
        let score = bin_weight[b] + 0.35 * (bin_weight[prev] + bin_weight[next]);
        if score > best_score {
            best_score = score;
            best_bin = b;
        }
    }

    if best_score < 0.05 || bin_weight[best_bin] < 1e-4 {
        return WallpaperPalette {
            mean_luma,
            dark_accent: WallpaperPalette::DEFAULT_ACCENT_DARK,
            light_accent: WallpaperPalette::DEFAULT_ACCENT_LIGHT,
        };
    }

    let prev = (best_bin + BINS - 1) % BINS;
    let next = (best_bin + 1) % BINS;
    let w_sum = bin_weight[best_bin] + 0.35 * (bin_weight[prev] + bin_weight[next]);
    let s_sum = bin_sin[best_bin] + 0.35 * (bin_sin[prev] + bin_sin[next]);
    let c_sum = bin_cos[best_bin] + 0.35 * (bin_cos[prev] + bin_cos[next]);
    let sat_avg = ((bin_sat[best_bin] + 0.35 * (bin_sat[prev] + bin_sat[next])) / w_sum) as f32;
    let hue = (s_sum.atan2(c_sum) / std::f64::consts::TAU).rem_euclid(1.0) as f32;

    let dark_accent = hsv_to_color(hue, sat_avg.clamp(0.62, 0.88), 0.96);
    let light_accent = hsv_to_color(hue, sat_avg.clamp(0.72, 0.94), 0.64);
    WallpaperPalette {
        mean_luma,
        dark_accent,
        light_accent,
    }
}

fn hsv_to_color(h: f32, s: f32, v: f32) -> vitra_glass::Color {
    let h6 = (h.rem_euclid(1.0)) * 6.0;
    let sector = h6.floor() as i32;
    let f = h6 - sector as f32;
    let p = v * (1.0 - s);
    let q = v * (1.0 - s * f);
    let t = v * (1.0 - s * (1.0 - f));
    let (r, g, b) = match sector.rem_euclid(6) {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    };
    vitra_glass::Color::rgb(r, g, b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_vivid_sunset_orange_and_grayscale_fallback() {
        let mut orange = Vec::with_capacity(64 * 64 * 4);
        for _ in 0..(64 * 64) {
            orange.extend_from_slice(&[240, 110, 35, 255]);
        }
        let pal = extract_wallpaper_palette(&orange);
        assert!(pal.dark_accent.r > 0.85 && pal.dark_accent.g > 0.35 && pal.dark_accent.b < 0.45);
        assert!(pal.light_accent.r > 0.55 && pal.light_accent.b < 0.30);

        let mut gray = Vec::with_capacity(64 * 64 * 4);
        for _ in 0..(64 * 64) {
            gray.extend_from_slice(&[90, 90, 90, 255]);
        }
        let gpal = extract_wallpaper_palette(&gray);
        assert!((gpal.dark_accent.b - WallpaperPalette::DEFAULT_ACCENT_DARK.b).abs() < 0.01);
    }
}

unsafe fn compile(gl: &glow::Context, stage: u32, src: &str) -> Result<glow::Shader, String> {
    let sh = unsafe { gl.create_shader(stage).map_err(|e| format!("create shader: {e}"))? };
    unsafe {
        gl.shader_source(sh, src);
        gl.compile_shader(sh);
        if !gl.get_shader_compile_status(sh) {
            let log = gl.get_shader_info_log(sh);
            gl.delete_shader(sh);
            return Err(format!("compile wallpaper shader failed:\n{log}"));
        }
    }
    Ok(sh)
}

unsafe fn link_vf(gl: &glow::Context, vs_src: &str, fs_src: &str) -> Result<glow::Program, String> {
    let vs = unsafe { compile(gl, glow::VERTEX_SHADER, vs_src)? };
    let fs = match unsafe { compile(gl, glow::FRAGMENT_SHADER, fs_src) } {
        Ok(s) => s,
        Err(e) => {
            unsafe { gl.delete_shader(vs) };
            return Err(e);
        }
    };
    let prog = unsafe { gl.create_program().map_err(|e| format!("wallpaper prog: {e}"))? };
    unsafe {
        gl.attach_shader(prog, vs);
        gl.attach_shader(prog, fs);
        gl.link_program(prog);
        gl.delete_shader(vs);
        gl.delete_shader(fs);
        if !gl.get_program_link_status(prog) {
            let log = gl.get_program_info_log(prog);
            gl.delete_program(prog);
            return Err(format!("wallpaper link failed:\n{log}"));
        }
    }
    Ok(prog)
}
