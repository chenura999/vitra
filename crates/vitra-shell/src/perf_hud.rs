//! Toggleable Liquid Glass Live Performance & Frametime HUD (`Mod + P` / `vitrac dispatch perf`).
//!
//! Renders FPS, frametime (avg & P99), Glass GPU ms, RSS RAM, Direct Scanout / VRR badges,
//! and a live 48-sample frametime sparkline inside Vitra's existing batched `UiRenderer`
//! (zero extra GPU passes, zero heap allocations per frame).

use vitra_glass::{
    Color, Corner, Glass, Material, Rect, Spring, TextAlign, Tuning, UiCmd, Vec2, lerp, vec2,
};

pub const PERF_HUD_GLASS_ID: u64 = 29;
pub const FRAMETIME_SAMPLES: usize = 48;

/// Live performance telemetry snapshot fed from `vitra-compositor` into `LiquidPerfHud`.
#[derive(Clone, Copy, Debug)]
pub struct PerfSnapshot {
    pub fps: f32,
    pub frame_ms_avg: f32,
    pub frame_ms_p99: f32,
    pub glass_gpu_ms: Option<f32>,
    pub rss_mb: f32,
    pub direct_scanout: bool,
    pub vrr_active: bool,
    pub outputs_count: usize,
    pub xwayland_active: bool,
    pub samples: [f32; FRAMETIME_SAMPLES],
    pub sample_len: usize,
}

impl Default for PerfSnapshot {
    fn default() -> Self {
        Self {
            fps: 0.0,
            frame_ms_avg: 0.0,
            frame_ms_p99: 0.0,
            glass_gpu_ms: None,
            rss_mb: 0.0,
            direct_scanout: false,
            vrr_active: false,
            outputs_count: 1,
            xwayland_active: false,
            samples: [0.0; FRAMETIME_SAMPLES],
            sample_len: 0,
        }
    }
}

pub struct LiquidPerfHud {
    pub open: bool,
    presence: Spring,
}

impl LiquidPerfHud {
    pub fn new() -> Self {
        Self {
            open: false,
            presence: Spring::new(0.0),
        }
    }

    pub fn toggle(&mut self) {
        self.open = !self.open;
    }

    #[inline]
    pub fn is_visible(&self) -> bool {
        self.open || self.presence.value > 0.01
    }

    pub fn tick(&mut self, dt: f32) -> bool {
        let target = if self.open { 1.0 } else { 0.0 };
        self.presence.step(target, Tuning::new(0.24, 0.88), dt)
    }

    pub fn emit(
        &self,
        output_h: f32,
        darkness: f32,
        perf: &PerfSnapshot,
        base_glass: &mut Vec<Glass>,
        base_ui: &mut Vec<UiCmd>,
    ) {
        let p = self.presence.value.clamp(0.0, 1.0);
        if p <= 0.01 {
            return;
        }

        let w = 286.0;
        let h = 114.0;
        let y_off = lerp(18.0, 0.0, p);
        let card = Rect::from_min_size(vec2(14.0, (output_h - h - 14.0 + y_off).max(52.0)), vec2(w, h));
        let hud_r = vitra_glass::active_corner_radius().clamp(8.0, 24.0);
        let graph_r_rad = vitra_glass::concentric_radius(hud_r, 10.0, 4.0);
        let acc = vitra_glass::active_accent();
        base_glass.push(
            Glass::new(card, Corner::Radius(hud_r), Material::REGULAR)
                .id(PERF_HUD_GLASS_ID)
                .presence(p),
        );

        let ink = |a: f32| {
            let v = lerp(0.08, 0.97, darkness);
            Color::rgba(v, v, v, a * p)
        };

        // Header: VITRA PERF + live FPS badge.
        let fps_col = if perf.fps >= 58.0 || perf.fps == 0.0 {
            Color::rgba(0.32, 0.88, 0.56, 0.98 * p)
        } else if perf.fps >= 40.0 {
            Color::rgba(1.0, 0.78, 0.28, 0.98 * p)
        } else {
            Color::rgba(1.0, 0.42, 0.42, 0.98 * p)
        };
        base_ui.push(UiCmd::Text {
            text: "VITRA PERF".into(),
            pos: vec2(card.min.x + 14.0, card.min.y + 18.0),
            size: 11.0,
            color: ink(0.68),
            align: TextAlign::Left,
        });
        let mode_badge = if perf.direct_scanout {
            if perf.vrr_active { "SCANOUT · VRR" } else { "DIRECT SCANOUT" }
        } else if perf.vrr_active {
            "DRM · VRR"
        } else {
            "DAMAGE · 1 PROC"
        };
        base_ui.push(UiCmd::Text {
            text: mode_badge.into(),
            pos: vec2(card.max.x - 14.0, card.min.y + 18.0),
            size: 10.0,
            color: acc.lerp(Color::WHITE, 0.25).alpha(0.94 * p),
            align: TextAlign::Right,
        });

        // Main metric row: FPS · Frame ms · Glass GPU ms · RAM.
        let gpu_str = perf
            .glass_gpu_ms
            .map(|ms| format!("{ms:.2}ms"))
            .unwrap_or_else(|| "0.00ms".into());
        base_ui.push(UiCmd::Text {
            text: format!("{:>3.0} FPS", perf.fps).into(),
            pos: vec2(card.min.x + 14.0, card.min.y + 39.0),
            size: 15.0,
            color: fps_col,
            align: TextAlign::Left,
        });
        base_ui.push(UiCmd::Text {
            text: format!(
                "{:.1}ms (p99 {:.1})  ·  Glass {gpu_str}",
                perf.frame_ms_avg, perf.frame_ms_p99
            )
            .into(),
            pos: vec2(card.min.x + 84.0, card.min.y + 39.0),
            size: 11.0,
            color: ink(0.90),
            align: TextAlign::Left,
        });

        // Secondary metric row: RAM + outputs + XWayland.
        let xwl = if perf.xwayland_active { "XWayland ON" } else { "Wayland" };
        base_ui.push(UiCmd::Text {
            text: format!(
                "RAM {:.1} MiB  ·  {} display{}  ·  {xwl}",
                perf.rss_mb,
                perf.outputs_count,
                if perf.outputs_count == 1 { "" } else { "s" }
            )
            .into(),
            pos: vec2(card.min.x + 14.0, card.min.y + 57.0),
            size: 10.5,
            color: ink(0.72),
            align: TextAlign::Left,
        });

        // Live 48-bar frametime sparkline graph.
        let graph_r = Rect::from_min_size(vec2(card.min.x + 14.0, card.min.y + 70.0), vec2(w - 28.0, 32.0));
        base_ui.push(UiCmd::Rect {
            rect: graph_r,
            corner: Corner::Radius(graph_r_rad),
            color: Color::rgba(0.0, 0.0, 0.0, lerp(0.10, 0.24, darkness) * p),
            color2: None,
            gradient_dir: Vec2::ZERO,
            stroke: 0.0,
            soft: 0.0,
        });

        let n = perf.sample_len.min(FRAMETIME_SAMPLES);
        if n > 0 {
            let pad = 4.0;
            let inner_w = graph_r.width() - pad * 2.0;
            let inner_h = graph_r.height() - pad * 2.0;
            let slot_w = inner_w / FRAMETIME_SAMPLES as f32;
            let bar_w = (slot_w - 1.2).max(2.0);
            let start_slot = FRAMETIME_SAMPLES - n;
            for i in 0..n {
                let ms = perf.samples[i];
                let norm = (ms / 33.3).clamp(0.08, 1.0);
                let bh = (norm * inner_h).max(2.0);
                let bx = graph_r.min.x + pad + (start_slot + i) as f32 * slot_w;
                let by = graph_r.max.y - pad - bh;
                let col = if ms <= 9.0 {
                    Color::rgba(0.32, 0.88, 0.56, 0.90 * p)
                } else if ms <= 17.5 {
                    Color::rgba(0.38, 0.78, 1.0, 0.90 * p)
                } else {
                    Color::rgba(1.0, 0.45, 0.40, 0.92 * p)
                };
                base_ui.push(UiCmd::Rect {
                    rect: Rect::from_min_size(vec2(bx, by), vec2(bar_w, bh)),
                    corner: Corner::Radius(1.5),
                    color: col,
                    color2: None,
                    gradient_dir: Vec2::ZERO,
                    stroke: 0.0,
                    soft: 0.0,
                });
            }
        }
    }
}
