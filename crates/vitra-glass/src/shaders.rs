//! OpenGL ES 3.20 GLSL shaders for Vitra's Liquid Glass optical pipeline.
//!
//! Ported from `MasterKPG/rust-glass` WGSL (`common.wgsl`, `blur.wgsl`,
//! `glass.wgsl`, `stats.wgsl`) under MIT / Apache-2.0.

/// Fullscreen triangle vertex shader for the tent-filter mip downsample chain.
pub const BLUR_VS: &str = r#"#version 320 es
precision highp float;

out vec2 v_uv;

void main() {
    float x = float((gl_VertexID << 1) & 2);
    float y = float(gl_VertexID & 2);
    // Maps NDC (-1..1) -> texel UV (0..1) with no Y flip (backdrop texture is already Y-down).
    v_uv = vec2(x, y);
    gl_Position = vec4(x * 2.0 - 1.0, y * 2.0 - 1.0, 0.0, 1.0);
}
"#;

/// 5-tap tent filter downsample fragment shader (mip L-1 -> mip L).
pub const BLUR_FS: &str = r#"#version 320 es
precision highp float;

layout(binding = 0) uniform sampler2D u_src;
uniform vec2 u_max_uv;

in vec2 v_uv;
out vec4 frag_color;

void main() {
    // GL_TEXTURE_BASE_LEVEL and GL_TEXTURE_MAX_LEVEL are pinned to (L - 1),
    // so LOD 0 always reads strictly from mip (L - 1) with no feedback loop.
    vec2 px = 1.0 / vec2(textureSize(u_src, 0));
    vec2 uv0 = min(v_uv, u_max_uv);
    vec4 c = textureLod(u_src, uv0, 0.0) * 4.0;
    c += textureLod(u_src, min(v_uv + px * vec2(-1.0, -1.0), u_max_uv), 0.0);
    c += textureLod(u_src, min(v_uv + px * vec2( 1.0, -1.0), u_max_uv), 0.0);
    c += textureLod(u_src, min(v_uv + px * vec2(-1.0,  1.0), u_max_uv), 0.0);
    c += textureLod(u_src, min(v_uv + px * vec2( 1.0,  1.0), u_max_uv), 0.0);
    frag_color = c * 0.125;
}
"#;

/// Instanced Liquid Glass vertex shader (physical screen pixels, Y-down -> GL NDC Y-up).
pub const GLASS_VS: &str = r#"#version 320 es
precision highp float;
precision highp int;

layout(std140, binding = 0) uniform Globals {
    vec2 size;      // live screen framebuffer size (px)
    vec2 tex_size;  // padded backdrop mip texture size (px)
    vec2 light;     // unit vector toward virtual light
    float time;
    float ppp;      // physical pixels per logical point
    float quality;  // 0.0 = Full, 1.0 = Reduced, 2.0 = Low
    float y_sign;   // -1.0 for Y-up FBO (winit), +1.0 for Y-down FBO (DRM/GBM)
    float _pad1;
    float _pad2;
} G;

struct Glass {
    vec4 bounds;
    vec4 clip;
    vec4 tint_params;   // x: sideways, y: corner_dispersion, z: darkness, w: tint_follow
    uint shape_start;
    uint shape_count;
    uint mask;
    float fuse;

    float inner_amount;
    float inner_height;
    float outer_amount;
    float outer_height;

    float dispersion;
    float blur;
    float magnify;
    float opacity;

    float face_lo;
    float face_hi;
    float saturation;
    float light_bend;

    float rim;
    float rim_width;
    float dark_edge;
    float light_spill;

    float inner_glow;
    float inner_shadow;
    float brightness;
    float rim_base;

    float pinch;
    float pinch_width;
    vec2 origin;

    float shadow;
    float shadow_radius;
    float shadow_y;
    float shadow_tint;

    vec2 glow_pos;
    float glow;
    float glow_radius;

    vec4 interior;
};

layout(std430, binding = 1) readonly buffer Glasses {
    Glass glasses[];
};

out vec2 v_p;
flat out uint v_i;

vec2 quad_corner(uint vi) {
    return vec2(float(vi & 1u), float((vi >> 1u) & 1u));
}

vec4 to_ndc(vec2 p) {
    vec2 q = (p / G.size) * 2.0 - 1.0;
    return vec4(q.x, q.y * G.y_sign, 0.0, 1.0);
}

void main() {
    uint ii = uint(gl_InstanceID);
    uint vi = uint(gl_VertexID);
    Glass g = glasses[ii];
    vec2 lo = max(g.bounds.xy, g.clip.xy);
    vec2 hi = min(g.bounds.zw, g.clip.zw);
    vec2 p = mix(lo, hi, quad_corner(min(vi, 3u)));
    v_p = p;
    v_i = ii;
    gl_Position = to_ndc(p);
}
"#;

/// Liquid Glass optical fragment shader:
/// Squircle SDF + smooth-minimum liquid merging, quarter-circle bevel lens,
/// supersampled RGB chromatic dispersion, bicubic 6-mip backdrop sampling,
/// specular directional rim, inner glow/shadow, colored drop shadow, and press glow.
pub const GLASS_FS: &str = r#"#version 320 es
precision highp float;
precision highp int;

layout(std140, binding = 0) uniform Globals {
    vec2 size;
    vec2 tex_size;
    vec2 light;
    float time;
    float ppp;
    float quality;
    float y_sign;
    float _pad1;
    float _pad2;
} G;

struct Glass {
    vec4 bounds;
    vec4 clip;
    vec4 tint_params;
    uint shape_start;
    uint shape_count;
    uint mask;
    float fuse;

    float inner_amount;
    float inner_height;
    float outer_amount;
    float outer_height;

    float dispersion;
    float blur;
    float magnify;
    float opacity;

    float face_lo;
    float face_hi;
    float saturation;
    float light_bend;

    float rim;
    float rim_width;
    float dark_edge;
    float light_spill;

    float inner_glow;
    float inner_shadow;
    float brightness;
    float rim_base;

    float pinch;
    float pinch_width;
    vec2 origin;

    float shadow;
    float shadow_radius;
    float shadow_y;
    float shadow_tint;

    vec2 glow_pos;
    float glow;
    float glow_radius;

    vec4 interior;
};

struct GShape {
    vec2 center;
    vec2 half_ext;
    vec2 radius;
    float power;
    float _pad0;
    vec4 tint;
};

layout(std430, binding = 1) readonly buffer Glasses {
    Glass glasses[];
};

layout(std430, binding = 2) readonly buffer GShapes {
    GShape gshapes[];
};

layout(binding = 0) uniform sampler2D u_backdrop;

in vec2 v_p;
flat in uint v_i;
out vec4 frag_color;

vec3 sd_squircle(vec2 p, vec2 half_ext, vec2 r_in, float n) {
    vec2 r = max(min(r_in, half_ext), vec2(0.001));
    vec2 s = vec2(p.x >= 0.0 ? 1.0 : -1.0, p.y >= 0.0 ? 1.0 : -1.0);
    vec2 q = abs(p) - (half_ext - r);
    if (q.x > 0.0 && q.y > 0.0) {
        vec2 u = max(q / r, vec2(1e-6));
        float l = pow(pow(u.x, n) + pow(u.y, n), 1.0 / n);
        float k = pow(max(l, 1e-6), 1.0 - n);
        vec2 g = vec2(pow(u.x, n - 1.0), pow(u.y, n - 1.0)) * k / r;
        float gl = max(length(g), 1e-5);
        return vec3((l - 1.0) / gl, s * g / gl);
    }
    vec2 e = q - r;
    if (e.x > e.y) {
        return vec3(e.x, s.x, 0.0);
    }
    return vec3(e.y, 0.0, s.y);
}

float edge_aa(float d) {
    return smoothstep(0.72, -0.72, d);
}

float clip_coverage(vec4 clip, vec2 p) {
    if (p.x < clip.x || p.y < clip.y || p.x > clip.z || p.y > clip.w) {
        return 0.0;
    }
    return 1.0;
}

float luma(vec3 c) {
    return dot(c, vec3(0.299, 0.587, 0.114));
}

struct Field {
    float d;
    vec2 n;
    vec4 tint;
    float half_min;
};

Field eval_field(uint start, uint count, float k, vec2 p) {
    GShape s0 = gshapes[start];
    vec3 f0 = sd_squircle(p - s0.center, s0.half_ext, s0.radius, s0.power);
    Field f;
    f.d = f0.x;
    f.n = f0.yz;
    f.tint = s0.tint;
    f.half_min = min(s0.half_ext.x, s0.half_ext.y);
    float kk = max(k, 0.001);
    for (uint i = 1u; i < count; i++) {
        GShape s = gshapes[start + i];
        vec3 b = sd_squircle(p - s.center, s.half_ext, s.radius, s.power);
        float t = clamp(0.5 + 0.5 * (b.x - f.d) / kk, 0.0, 1.0);
        f.n = mix(b.yz, f.n, t);
        f.tint = mix(s.tint, f.tint, t);
        f.half_min = mix(min(s.half_ext.x, s.half_ext.y), f.half_min, t);
        f.d = mix(b.x, f.d, t) - kk * t * (1.0 - t);
    }
    f.n = f.n / max(length(f.n), 1e-4);
    return f;
}

float eval_field_d(uint start, uint count, float k, vec2 p) {
    GShape s0 = gshapes[start];
    float d = sd_squircle(p - s0.center, s0.half_ext, s0.radius, s0.power).x;
    float kk = max(k, 0.001);
    for (uint i = 1u; i < count; i++) {
        GShape s = gshapes[start + i];
        float b = sd_squircle(p - s.center, s.half_ext, s.radius, s.power).x;
        float t = clamp(0.5 + 0.5 * (b - d) / kk, 0.0, 1.0);
        d = mix(b, d, t) - kk * t * (1.0 - t);
    }
    return d;
}

float bevel(float t) {
    float u = 1.0 - clamp(t, 0.0, 1.0);
    return 1.0 - sqrt(max(1.0 - u * u, 0.0));
}

float lens(Glass g, float depth, float side, float w) {
    float wide = clamp(1.0 + 1.5 * w, 0.4, 3.0);
    float d = g.outer_amount * bevel(depth / max(g.outer_height, 0.5))
        - g.inner_amount * mix(1.0, side, g.tint_params.x) * bevel(depth / max(g.inner_height * wide, 0.5));
    if (g.pinch > 0.0) {
        float h = sin(3.14159265 * clamp(depth / max(g.pinch_width, 1.0), 0.0, 1.0));
        d += g.pinch * (1.0 + 0.3 * w) * mix(1.0, 1.0 - side, g.tint_params.x) * h * h;
    }
    return d;
}

float gauss(float x) {
    return exp(-x * x);
}

vec3 bicubic(vec2 uv, float lod) {
    vec2 dim = vec2(textureSize(u_backdrop, int(lod)));
    vec2 x = uv * dim - 0.5;
    vec2 f = fract(x);
    vec2 i = floor(x);
    vec2 omf = 1.0 - f;
    vec2 w0 = (omf * omf * omf) / 6.0;
    vec2 w1 = (4.0 - 6.0 * f * f + 3.0 * f * f * f) / 6.0;
    vec2 w3 = (f * f * f) / 6.0;
    vec2 w2 = 1.0 - w0 - w1 - w3;
    vec2 g0 = w0 + w1;
    vec2 g1 = w2 + w3;
    vec2 h0 = (i - 0.5 + w1 / g0) / dim;
    vec2 h1 = (i + 1.5 + w3 / g1) / dim;
    vec3 a = textureLod(u_backdrop, vec2(h0.x, h0.y), lod).rgb;
    vec3 b = textureLod(u_backdrop, vec2(h1.x, h0.y), lod).rgb;
    vec3 c = textureLod(u_backdrop, vec2(h0.x, h1.y), lod).rgb;
    vec3 d = textureLod(u_backdrop, vec2(h1.x, h1.y), lod).rgb;
    return mix(mix(d, c, g0.x), mix(b, a, g0.x), g0.y);
}

vec3 sample_bg(vec2 p, float r) {
    vec2 q = clamp(p, vec2(0.5), G.size - 0.5);
    vec2 uv = q / G.tex_size;
    if (r < 0.35) {
        return textureLod(u_backdrop, uv, 0.0).rgb;
    }
    float lod = clamp(log2(1.0 + r * 0.75), 0.0, 5.0);
    if (G.quality > 1.5) {
        return textureLod(u_backdrop, uv, lod).rgb;
    }
    float l0 = floor(lod);
    vec3 a = bicubic(uv, l0);
    if (lod - l0 < 0.02) {
        return a;
    }
    vec3 first = (l0 < 0.5) ? textureLod(u_backdrop, uv, 0.0).rgb : a;
    return mix(first, bicubic(uv, min(l0 + 1.0, 5.0)), lod - l0);
}

vec3 sample_wide(vec2 p, float r) {
    vec2 q = clamp(p, vec2(0.5), G.size - 0.5);
    float lod = clamp(round(log2(1.0 + r * 0.75)), 0.0, 5.0);
    if (G.quality > 1.5) {
        return textureLod(u_backdrop, q / G.tex_size, lod).rgb;
    }
    return bicubic(q / G.tex_size, lod);
}

vec3 vibrance(vec3 c, float s) {
    return max(mix(vec3(luma(c)), c, s), vec3(0.0));
}

vec4 shade(Glass g, vec2 p) {
    Field f = eval_field(g.shape_start, g.shape_count, g.fuse, p);
    float d = f.d;
    vec2 n = f.n;
    float cov = edge_aa(d);

    // Tinted drop shadow under the glass.
    vec4 under = vec4(0.0);
    if (cov < 1.0 && g.shadow > 0.001 && G.quality < 0.5) {
        float ds = eval_field_d(g.shape_start, g.shape_count, g.fuse, p - vec2(0.0, g.shadow_y));
        float soft = 1.0 / (1.0 + exp(ds / max(g.shadow_radius * 0.38, 0.5)));
        float contact = exp(-max(d, 0.0) / (1.2 * G.ppp)) * min(g.dark_edge, 0.3) * 0.30;
        float a = clamp(g.shadow * soft + contact * g.opacity, 0.0, 1.0);
        vec3 rgb = vec3(0.0);
        if (g.shadow_tint > 0.0 && a > 0.004) {
            vec2 q = p - n * (max(d, 0.0) + f.half_min * 0.95);
            float spread_px = max(f.half_min * 1.6, 10.0 * G.ppp);
            vec3 bg = vibrance(sample_wide(mix(q, g.origin, 0.55), spread_px), 2.4);
            rgb = min(bg * bg * 1.05, vec3(1.0)) * g.shadow_tint;
        }
        under = vec4(rgb * a, a);
    }

    vec4 res = under;
    if (cov > 0.0) {
        float depth = max(-d, 0.0);
        float op = g.opacity;

        float cb = cos(g.light_bend);
        float sb = sin(g.light_bend);
        vec2 light = vec2(G.light.x * cb - G.light.y * sb, G.light.x * sb + G.light.y * cb);
        float facing = dot(n, light);
        float near = max(facing, 0.0);
        float far = max(-facing, 0.0);

        float even = mix(1.0, -0.55, smoothstep(0.0, 0.5, far));
        float dispersion = g.dispersion * even * (1.0 - g.tint_params.y);
        float corner = g.dispersion * 2.0 * n.x * n.y * g.tint_params.y;
        vec2 base = g.origin + (p - g.origin) / max(g.magnify, 0.05);
        float side = n.x * n.x * n.x * n.x;
        float shift = lens(g, depth, side, 0.0);
        float foot = abs(1.0 - lens(g, depth + 0.5, side, 0.0) + lens(g, max(depth - 0.5, 0.0), side, 0.0));
        float blur = g.blur * mix(0.45, 1.0, smoothstep(0.0, max(g.inner_height, 1.0), depth));

        vec3 c;
        float spread = abs(shift * dispersion) + abs(corner) * 4.0 * step(depth, max(g.pinch_width, g.inner_height));
        if (blur < 3.0 && (spread > 0.35 || foot > 1.3) && G.quality < 1.5) {
            vec3 sum = vec3(0.0);
            vec3 wsum = vec3(0.0);
            float rr = max(blur < 1.2 ? 0.0 : blur, min(foot * 0.09, 2.0));
            int steps = (abs(corner) > 0.1) ? 16 : 8;
            for (int i = 0; i < steps; i++) {
                float t = (float(i) + 0.5) / float(steps);
                float sub = (float((i * 5 + 2) % steps) + 0.5) / float(steps) - 0.5;
                vec3 w = max(vec3(1.0) - abs(vec3(t) - vec3(0.0, 0.5, 1.0)) * 1.9, vec3(0.0));
                float hue = 1.0 - 2.0 * t;
                float k = lens(g, max(depth + sub, 0.0), side, corner * hue) * (1.0 + dispersion * hue) - sub;
                sum += sample_bg(base + n * k, rr) * w;
                wsum += w;
            }
            c = sum / max(wsum, vec3(1e-4));
        } else {
            blur = max(blur, min((foot - 1.0) * 0.4, 6.0));
            if (spread > 0.35 && G.quality < 1.5) {
                c.r = sample_bg(base + n * shift * (1.0 + dispersion), blur).r;
                c.g = sample_bg(base + n * shift, blur).g;
                c.b = sample_bg(base + n * shift * (1.0 - dispersion), blur).b;
            } else {
                c = sample_bg(base + n * shift, blur);
            }
        }

        // Surroundings light spill onto curved rim.
        if (g.light_spill > 0.0 && G.quality < 1.5) {
            float e = g.light_spill * (1.0 - 0.5 * g.tint_params.z) * exp(-depth / max(g.inner_height * 0.8, 1.0));
            if (e > 0.008) {
                vec2 q = p + n * (g.inner_height * 0.8 + 6.0 * G.ppp);
                c = mix(c, vibrance(sample_wide(q, 14.0 * G.ppp), 1.5), e);
            }
        }

        // Face vibrance, luminance remapping, and optional glass tint.
        c = vibrance(c, mix(1.0, g.saturation, op));
        float lum = luma(c);
        float lo = mix(0.0, g.face_lo, op);
        float hi = mix(1.0, g.face_hi, op);
        c = vec3(lo) + c * (hi - lo);

        float ta = f.tint.a * op;
        if (ta > 0.0) {
            vec3 toned = f.tint.rgb * (0.86 + 0.26 * lum) + vec3(0.05 * lum);
            c = mix(c, mix(f.tint.rgb, toned, g.tint_params.w), ta);
        }

        // Directional body shading.
        float body = max(min(f.half_min * 0.95, 34.0 * G.ppp), 1.0);
        float e = 1.0 - smoothstep(0.0, body, depth);
        c = c * (1.0 - g.inner_shadow * e * e * near * op);
        c = mix(c, vec3(1.0), g.inner_glow * e * e * far * op);

        // Dark refractive edge line + body-turn band.
        float sd = -d;
        float edge = gauss(max(sd - 0.18 * G.ppp, 0.0) / max(0.40 * G.ppp, 0.7));
        if (edge > 0.01 && g.dark_edge > 0.0) {
            vec2 q = mix(p - n * f.half_min, g.origin, 0.8);
            vec3 body_c = vibrance(sample_wide(q, max(f.half_min * 0.85, 6.0 * G.ppp)), 10.0);
            float k = g.dark_edge * edge * op * (1.0 - 0.92 * smoothstep(0.1, 0.8, far));
            c = mix(c, body_c * 0.5, k);
        }

        float band_w = max(min(g.inner_height * 0.55, f.half_min * 0.5), 2.0 * G.ppp);
        float band = 1.0 - smoothstep(0.0, band_w, depth);
        vec3 toward = mix(vec3(0.0), vec3(1.0), g.tint_params.z);
        c = mix(c, toward, band * band * mix(0.05, 0.0, g.tint_params.z) * op);

        // Specular directional rim.
        float rw = max(g.rim_width, 0.9);
        float line = gauss((sd - rw * 0.55) / (rw * 0.68));
        float soft = exp(-max(sd, 0.0) / (rw * 3.2));
        float profile = 0.55 * line + 0.45 * soft * (1.0 - 0.5 * g.tint_params.z);
        float halo = exp(-depth / max(2.0 * G.ppp, 0.8)) * min(g.inner_glow * 2.4, 0.6) * smoothstep(0.0, 0.5, far);
        float dir = (1.0 - 0.9 * g.dark_edge) * pow(near, 1.6) + pow(far, 1.2);
        float key = g.rim_base + (1.0 - g.rim_base) * min(dir, 1.0);
        vec3 rim_rgb = mix(vec3(1.0), min(vibrance(c, 1.4) * 1.5 + 0.15, vec3(1.0)), 0.25);
        float rim_a = clamp(g.rim * (key * profile + dir * halo), 0.0, 1.0) * op;
        c = mix(c, rim_rgb, rim_a);

        c = mix(c, vec3(1.0), g.brightness * op);

        // Press / hover light spread.
        if (g.glow > 0.001) {
            vec2 q = (p - g.glow_pos) / max(g.glow_radius, 1.0);
            float w = g.glow * exp(-dot(q, q) * 1.6);
            c = mix(c, vec3(1.0), clamp(w * mix(0.42, 0.30, g.tint_params.z) + w * profile * 0.6, 0.0, 1.0) * op);
        }

        float fade = smoothstep(0.0, 0.25, op);
        float a = cov * fade;
        res = vec4(clamp(c, vec3(0.0), vec3(1.0)) * a, a) + under * (1.0 - a);
    }

    return res;
}

void main() {
    Glass g = glasses[v_i];
    vec2 p = v_p;
    frag_color = shade(g, p) * clip_coverage(g.clip, p);
}
"#;

/// Async GPU compute shader measuring mean luminance and contrast under each glass element.
pub const STATS_CS: &str = r#"#version 320 es
precision highp float;
precision highp int;

layout(local_size_x = 1, local_size_y = 1, local_size_z = 1) in;

layout(std430, binding = 0) readonly buffer Probes {
    vec4 probes[];
};

layout(std430, binding = 1) writeonly buffer Stats {
    vec2 stats[]; // x = mean luma, y = std dev
};

layout(std140, binding = 2) uniform StatInfo {
    vec2 tex_size;
    vec2 size;
    uint count;
    uint _pad0;
    uint _pad1;
    uint _pad2;
} info;

layout(binding = 0) uniform sampler2D u_backdrop;

const int N = 8;

void main() {
    uint i = gl_WorkGroupID.x;
    if (i >= info.count) {
        return;
    }
    vec4 r = probes[i];
    vec2 sz = max(r.zw - r.xy, vec2(1.0));
    float lod = clamp(log2(max(sz.x, sz.y) / float(N)), 0.0, 4.0);
    float m = 0.0;
    float m2 = 0.0;
    for (int y = 0; y < N; y++) {
        for (int x = 0; x < N; x++) {
            vec2 t = (vec2(float(x), float(y)) + 0.5) / float(N);
            vec2 p = clamp(mix(r.xy, r.zw, t), vec2(0.5), info.size - 0.5);
            vec3 c = textureLod(u_backdrop, p / info.tex_size, lod).rgb;
            float l = dot(c, vec3(0.299, 0.587, 0.114));
            m += l;
            m2 += l * l;
        }
    }
    float k = float(N * N);
    m /= k;
    float dev = sqrt(max(m2 / k - m * m, 0.0));
    stats[i] = vec2(m, dev);
}
"#;

/// Instanced 2D UI shape & glyph vertex shader (squircle fills/strokes, font atlas glyphs, arcs, lines).
pub const SHAPE_VS: &str = r#"#version 320 es
precision highp float;
precision highp int;

layout(std140, binding = 0) uniform ShapeGlobals {
    vec2 size;
    float ppp;
    float y_sign;
} G;

struct Shape {
    vec4 rect;
    vec4 uv;
    vec4 color;
    vec4 color2;
    vec2 radius;
    float stroke;
    float soft;
    vec4 clip;
    uint kind;
    float power;
    float _pad0;
    float _pad1;
};

layout(std430, binding = 1) readonly buffer Shapes {
    Shape shapes[];
};

const uint RRECT = 0u;
const uint GLYPH = 1u;
const uint ARC = 2u;
const uint LINE = 3u;
const uint IMAGE = 4u;

out vec2 v_p;
out vec2 v_uv;
flat out uint v_i;

vec2 quad_corner(uint vi) {
    return vec2(float(vi & 1u), float((vi >> 1u) & 1u));
}

void main() {
    uint ii = uint(gl_InstanceID);
    uint vi = uint(gl_VertexID);
    Shape s = shapes[ii];
    vec2 c = quad_corner(min(vi, 3u));
    vec2 lo = s.rect.xy;
    vec2 hi = s.rect.zw;
    if (s.kind == LINE) {
        float r = s.stroke + 1.0;
        lo = min(s.rect.xy, s.rect.zw) - r;
        hi = max(s.rect.xy, s.rect.zw) + r;
    } else if (s.kind == RRECT || s.kind == ARC) {
        float e = s.soft * 2.5 + 1.0;
        lo -= e;
        hi += e;
    }
    vec2 p = mix(lo, hi, c);
    v_p = p;
    v_uv = mix(s.uv.xy, s.uv.zw, c);
    v_i = ii;
    vec2 ndc = (p / G.size) * 2.0 - 1.0;
    gl_Position = vec4(ndc.x, ndc.y * G.y_sign, 0.0, 1.0);
}
"#;

/// Instanced 2D UI shape & glyph fragment shader (ported from `rust-glass/shape.wgsl`).
pub const SHAPE_FS: &str = r#"#version 320 es
precision highp float;
precision highp int;

struct Shape {
    vec4 rect;
    vec4 uv;
    vec4 color;
    vec4 color2;
    vec2 radius;
    float stroke;
    float soft;
    vec4 clip;
    uint kind;
    float power;
    float _pad0;
    float _pad1;
};

layout(std430, binding = 1) readonly buffer Shapes {
    Shape shapes[];
};

layout(binding = 0) uniform sampler2D u_glyphs;
layout(binding = 1) uniform sampler2D u_icons;

const uint RRECT = 0u;
const uint GLYPH = 1u;
const uint ARC = 2u;
const uint LINE = 3u;
const uint IMAGE = 4u;

in vec2 v_p;
in vec2 v_uv;
flat in uint v_i;
out vec4 frag_color;

float sd_squircle(vec2 p, vec2 half_ext, vec2 r_in, float n) {
    vec2 r = max(min(r_in, half_ext), vec2(0.001));
    vec2 q = abs(p) - (half_ext - r);
    if (q.x > 0.0 && q.y > 0.0) {
        vec2 u = max(q / r, vec2(1e-6));
        float l = pow(pow(u.x, n) + pow(u.y, n), 1.0 / n);
        float k = pow(max(l, 1e-6), 1.0 - n);
        vec2 g = vec2(pow(u.x, n - 1.0), pow(u.y, n - 1.0)) * k / r;
        float gl = max(length(g), 1e-5);
        return (l - 1.0) / gl;
    }
    vec2 e = q - r;
    return max(e.x, e.y);
}

float edge_aa(float d) {
    return smoothstep(0.72, -0.72, d);
}

void main() {
    Shape s = shapes[v_i];
    vec2 p = v_p;
    if (p.x < s.clip.x || p.y < s.clip.y || p.x > s.clip.z || p.y > s.clip.w) {
        discard;
    }

    float cov = 1.0;
    vec4 color = s.color;
    vec2 center = (s.rect.xy + s.rect.zw) * 0.5;
    vec2 half_ext = (s.rect.zw - s.rect.xy) * 0.5;

    if (s.kind == IMAGE) {
        vec4 tex = textureLod(u_icons, v_uv, 0.0);
        float mask = (s.radius.x > 0.5)
            ? edge_aa(sd_squircle(p - center, half_ext, s.radius, s.power))
            : 1.0;
        float a = s.color.a * mask;
        frag_color = vec4(tex.rgb * s.color.rgb * a, tex.a * a);
        return;
    }

    if (s.kind == GLYPH) {
        cov = textureLod(u_glyphs, v_uv, 0.0).r;
    } else if (s.kind == LINE) {
        vec2 a = s.rect.xy;
        vec2 ab = s.rect.zw - a;
        float h = clamp(dot(p - a, ab) / max(dot(ab, ab), 1e-5), 0.0, 1.0);
        float d = length(p - a - ab * h) - s.stroke;
        cov = edge_aa(d);
    } else if (s.kind == ARC) {
        vec2 q = p - center;
        float rr = min(half_ext.x, half_ext.y) - s.stroke;
        float ang = atan(q.y, q.x) - s.radius.x;
        ang = ang - floor(ang / 6.2831853) * 6.2831853;
        float d;
        if (ang <= s.radius.y) {
            d = abs(length(q) - rr) - s.stroke;
        } else {
            vec2 e0 = vec2(cos(s.radius.x), sin(s.radius.x)) * rr;
            float end_a = s.radius.x + s.radius.y;
            vec2 e1 = vec2(cos(end_a), sin(end_a)) * rr;
            d = min(length(q - e0), length(q - e1)) - s.stroke;
        }
        cov = edge_aa(d);
        float at = clamp(ang / max(s.radius.y, 1e-3), 0.0, 1.0);
        if (ang > s.radius.y && 6.2831853 - ang < ang - s.radius.y) {
            at = 0.0;
        }
        color = mix(s.color, s.color2, at);
    } else {
        float d = sd_squircle(p - center, half_ext, s.radius, s.power);
        if (s.stroke > 0.0) {
            cov = edge_aa(abs(d + s.stroke * 0.5) - s.stroke * 0.5);
        } else if (s.soft > 0.0) {
            cov = 1.0 / (1.0 + exp(d / (s.soft * 0.42)));
        } else {
            cov = edge_aa(d);
        }
        float t = clamp(dot((p - s.rect.xy) / max(half_ext * 2.0, vec2(1.0)), s.uv.xy), 0.0, 1.0);
        color = mix(s.color, s.color2, t);
    }

    float a = color.a * cov;
    frag_color = vec4(color.rgb * a, a);
}
"#;
