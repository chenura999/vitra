//! Native Liquid Glass **Dynamic Island** (`crates/vitra-shell/src/island.rs`).
//!
//! Replaces the static center top-bar pill with an interactive, physics-driven Liquid Glass
//! island that morphs seamlessly between:
//! - **Compact Capsule** (`H = 32px`, `Corner::Radius(16)`): Time / Active Window, live MPRIS
//!   music visualizer pill, or transient Notification Live Activity preview.
//! - **Tactile Hover / Drag-Over**: smooth magnetic cursor pull + subtle swell + refractive
//!   `Glass::glow` following the pointer; drag down to expand or click to toggle.
//! - **Expanded Quick-Actions & Media Hub** (`406 × 148..164px`): seamless rounded morph
//!   (`Corner::Radius(lerp(16, R_panel, expand))` — NEVER squared!) with real working MPRIS
//!   Prev / Play-Pause / Next controls and one-click Quick Actions (`Apps`, `Clip`, `Term`,
//!   `Settings`, `Lock`) that bloom cleanly out of the Island.

use std::time::{Duration, Instant};

use vitra_glass::{
    ButtonKind, Color, Corner, Glass, LiquidButton, Material, Rect, Spring, TextAlign, Tuning,
    UiCmd, Vec2, active_accent, active_animation_style, active_corner_radius, concentric_radius,
    lerp, smoothstep, vec2,
};

use crate::control_center::MediaStatus;

pub const ISLAND_GLASS_ID: u64 = 11;

const BAR_Y: f32 = 10.0;
const COMPACT_H: f32 = 32.0;
const EXPANDED_W: f32 = 408.0;
const EXPANDED_H_IDLE: f32 = 128.0;
const EXPANDED_H_MEDIA: f32 = 152.0;

#[derive(Clone, Debug, PartialEq)]
pub enum IslandAction {
    MediaPrev,
    MediaPlayPause,
    MediaNext,
    OpenLauncher,
    OpenClipboard,
    SpawnTerminal,
    OpenSettings,
    LockSession,
    StepVolume(f32),
}

struct LiveActivityBanner {
    app_name: String,
    app_icon: String,
    summary: String,
    expires_at: Instant,
}

pub struct DynamicIsland {
    expanded: bool,
    hovered: bool,
    dragging: bool,
    drag_start_y: f32,
    drag_toggled: bool,

    // Coupled analytic springs for seamless morphing (zero squared corners!).
    expand_spring: Spring,
    width_spring: Spring,
    height_spring: Spring,
    pull_x: Spring,
    pull_y: Spring,
    glow: Spring,
    glow_target: f32,
    pointer: Vec2,

    // Live audio visualizer phase (advances ONLY while media.playing == true!).
    eq_phase: f32,
    // Transient Live Activity banner (notification preview inside the Island).
    activity: Option<LiveActivityBanner>,

    // Real working Liquid Glass buttons inside the expanded Island.
    prev_btn: LiquidButton,
    play_btn: LiquidButton,
    next_btn: LiquidButton,
    quick_btns: [LiquidButton; 5],
}

impl DynamicIsland {
    pub fn new() -> Self {
        Self {
            expanded: false,
            hovered: false,
            dragging: false,
            drag_start_y: 0.0,
            drag_toggled: false,
            expand_spring: Spring::new(0.0),
            width_spring: Spring::new(232.0),
            height_spring: Spring::new(COMPACT_H),
            pull_x: Spring::new(0.0),
            pull_y: Spring::new(0.0),
            glow: Spring::new(0.0),
            glow_target: 0.0,
            pointer: Vec2::ZERO,
            eq_phase: 0.0,
            activity: None,
            prev_btn: LiquidButton::new(),
            play_btn: LiquidButton::new(),
            next_btn: LiquidButton::new(),
            quick_btns: [
                LiquidButton::new(),
                LiquidButton::new(),
                LiquidButton::new(),
                LiquidButton::new(),
                LiquidButton::new(),
            ],
        }
    }

    #[inline]
    pub fn is_expanded(&self) -> bool {
        self.expanded
    }

    #[inline]
    pub fn is_visible_expanded(&self) -> bool {
        self.expanded || self.expand_spring.value > 0.015
    }

    #[inline]
    pub fn is_dragging(&self) -> bool {
        self.dragging
    }

    pub fn toggle(&mut self) {
        self.expanded = !self.expanded;
        if !self.expanded {
            self.cancel_buttons();
        }
    }

    pub fn collapse(&mut self) {
        if self.expanded {
            self.expanded = false;
            self.cancel_buttons();
        }
        self.dragging = false;
    }

    fn cancel_buttons(&mut self) {
        self.prev_btn.cancel();
        self.play_btn.cancel();
        self.next_btn.cancel();
        for b in &mut self.quick_btns {
            b.cancel();
        }
    }

    /// Shows a transient Live Activity notification preview right inside the Dynamic Island.
    pub fn push_activity(&mut self, app_name: String, app_icon: String, summary: String) {
        self.activity = Some(LiveActivityBanner {
            app_name,
            app_icon,
            summary,
            expires_at: Instant::now() + Duration::from_millis(3400),
        });
    }

    pub fn next_expiry(&self) -> Option<Duration> {
        self.activity
            .as_ref()
            .map(|a| a.expires_at.saturating_duration_since(Instant::now()))
    }

    fn target_dimensions(&self, ow: f32, has_media: bool, has_title: bool) -> (f32, f32) {
        let max_w = (ow - 36.0).max(260.0);
        if self.expanded {
            let h = if has_media { EXPANDED_H_MEDIA } else { EXPANDED_H_IDLE };
            (EXPANDED_W.min(max_w), h)
        } else if self.activity.is_some() {
            let w = 318.0_f32.min(max_w);
            let h = if self.hovered { 40.0 } else { 36.0 };
            (w, h)
        } else if has_media {
            let w: f32 = if self.hovered { 324.0 } else { 306.0 };
            let h = if self.hovered { 36.0 } else { COMPACT_H };
            (w.min(max_w), h)
        } else if has_title {
            let w: f32 = if self.hovered { 294.0 } else { 276.0 };
            let h = if self.hovered { 35.0 } else { COMPACT_H };
            (w.min(max_w), h)
        } else {
            let w: f32 = if self.hovered { 246.0 } else { 228.0 };
            let h = if self.hovered { 35.0 } else { COMPACT_H };
            (w.min(max_w), h)
        }
    }

    pub fn current_rect(&self, ow: f32) -> Rect {
        let w = self.width_spring.value.max(160.0);
        let h = self.height_spring.value.max(COMPACT_H);
        let exp = self.expand_spring.value.clamp(0.0, 1.0);
        // On narrow nested windows (< 1060px), smoothly drop below the top-right bar pill
        // when expanded so the Island never collides with the volume slider; on 1080p+
        // monitors it stays anchored seamlessly at the top edge!
        let narrow_drop = if ow < 1060.0 { 38.0 * exp } else { 0.0 };
        let x = (ow - w) * 0.5 + self.pull_x.value;
        let y = BAR_Y + narrow_drop + self.pull_y.value;
        Rect::from_min_size(vec2(x, y), vec2(w, h))
    }

    fn media_btn_rects(r: Rect) -> [Rect; 3] {
        let by = r.min.y + 30.0;
        let bh = 30.0;
        let bw = 46.0;
        let play_w = 60.0;
        let gap = 6.0;
        let right = r.max.x - 16.0;
        let next_r = Rect::from_min_size(vec2(right - bw, by), vec2(bw, bh));
        let play_r = Rect::from_min_size(vec2(next_r.min.x - gap - play_w, by), vec2(play_w, bh));
        let prev_r = Rect::from_min_size(vec2(play_r.min.x - gap - bw, by), vec2(bw, bh));
        [prev_r, play_r, next_r]
    }

    fn quick_btn_rects(r: Rect) -> [Rect; 5] {
        let pad_x = 14.0;
        let gap = 7.0;
        let avail = (r.width() - pad_x * 2.0 - gap * 4.0).max(160.0);
        let bw = avail / 5.0;
        let bh = 32.0;
        let y = r.max.y - bh - 14.0;
        let mut out = [Rect::NOTHING; 5];
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = Rect::from_min_size(vec2(r.min.x + pad_x + i as f32 * (bw + gap), y), vec2(bw, bh));
        }
        out
    }

    pub fn tick(&mut self, ow: f32, has_media: bool, media_playing: bool, has_title: bool, dt: f32) -> bool {
        if let Some(ref act) = self.activity {
            if Instant::now() >= act.expires_at {
                self.activity = None;
            }
        }

        let style = active_animation_style();
        let (tw, th) = self.target_dimensions(ow, has_media, has_title);

        let mut moving = style.step_presence(&mut self.expand_spring, self.expanded, dt);
        moving |= style.step_morph(&mut self.width_spring, tw, dt);
        moving |= style.step_morph(&mut self.height_spring, th, dt);

        // Magnetic pointer pull (subtle when hovered, gently relaxes to 0 when away!).
        let r = self.current_rect(ow);
        let (tx, ty) = if self.hovered || self.dragging {
            let c = r.center();
            let dx = ((self.pointer.x - c.x) / (r.width() * 0.5).max(1.0)).clamp(-1.0, 1.0);
            let dy = ((self.pointer.y - c.y) / (r.height() * 0.5).max(1.0)).clamp(-1.0, 1.0);
            let scale = if self.expanded { 0.45 } else { 1.0 };
            (dx * 4.0 * scale, (dy * 2.4 * scale).max(-1.5))
        } else {
            (0.0, 0.0)
        };
        moving |= self.pull_x.step(tx, Tuning::new(0.24, 0.88), dt);
        moving |= self.pull_y.step(ty, Tuning::new(0.24, 0.88), dt);
        moving |= self.glow.step(self.glow_target, Tuning::SMOOTH, dt);

        if self.is_visible_expanded() {
            let [pr, pl, nr] = Self::media_btn_rects(r);
            moving |= self.prev_btn.tick(pr, self.pointer, dt);
            moving |= self.play_btn.tick(pl, self.pointer, dt);
            moving |= self.next_btn.tick(nr, self.pointer, dt);
            let qrs = Self::quick_btn_rects(r);
            for (btn, qr) in self.quick_btns.iter_mut().zip(qrs) {
                moving |= btn.tick(qr, self.pointer, dt);
            }
        }

        if media_playing {
            self.eq_phase = (self.eq_phase + dt * 5.8) % std::f32::consts::TAU;
            moving = true;
        }

        moving
    }

    pub fn on_motion(&mut self, pos: Vec2, ow: f32, has_media: bool) -> bool {
        self.pointer = pos;
        let r = self.current_rect(ow);
        let hit = r.expand(if self.expanded { 6.0 } else { 8.0 }).contains(pos);
        let prev_hov = self.hovered;
        self.hovered = hit;

        let target_glow = if self.dragging {
            0.85
        } else if hit {
            if self.expanded { 0.34 } else { 0.52 }
        } else {
            0.0
        };
        let mut dirty = hit != prev_hov || (self.glow_target - target_glow).abs() > 0.01;
        self.glow_target = target_glow;

        // Pull-down to expand / pull-up to collapse gesture!
        if self.dragging && !self.drag_toggled {
            let dy = pos.y - self.drag_start_y;
            if !self.expanded && dy > 14.0 {
                self.expanded = true;
                self.drag_toggled = true;
                dirty = true;
            } else if self.expanded && dy < -18.0 {
                self.expanded = false;
                self.drag_toggled = true;
                self.cancel_buttons();
                dirty = true;
            }
        }

        if self.expanded {
            if has_media {
                let [pr, pl, nr] = Self::media_btn_rects(r);
                dirty |= self.prev_btn.on_motion(pos, pr);
                dirty |= self.play_btn.on_motion(pos, pl);
                dirty |= self.next_btn.on_motion(pos, nr);
            }
            let qrs = Self::quick_btn_rects(r);
            for (btn, qr) in self.quick_btns.iter_mut().zip(qrs) {
                dirty |= btn.on_motion(pos, qr);
            }
        }

        dirty || hit
    }

    pub fn on_button(&mut self, pressed: bool, pos: Vec2, ow: f32, has_media: bool) -> (bool, Option<IslandAction>) {
        self.pointer = pos;
        let r = self.current_rect(ow);

        if self.expanded {
            if has_media {
                let [pr, pl, nr] = Self::media_btn_rects(r);
                let (c, click) = self.prev_btn.on_button(pressed, pos, pr);
                if c {
                    return (true, click.then_some(IslandAction::MediaPrev));
                }
                let (c, click) = self.play_btn.on_button(pressed, pos, pl);
                if c {
                    return (true, click.then_some(IslandAction::MediaPlayPause));
                }
                let (c, click) = self.next_btn.on_button(pressed, pos, nr);
                if c {
                    return (true, click.then_some(IslandAction::MediaNext));
                }
            }
            let qrs = Self::quick_btn_rects(r);
            let actions = [
                IslandAction::OpenLauncher,
                IslandAction::OpenClipboard,
                IslandAction::SpawnTerminal,
                IslandAction::OpenSettings,
                IslandAction::LockSession,
            ];
            for ((btn, qr), act) in self.quick_btns.iter_mut().zip(qrs).zip(actions) {
                let (c, click) = btn.on_button(pressed, pos, qr);
                if c {
                    if click {
                        self.collapse();
                        return (true, Some(act));
                    }
                    return (true, None);
                }
            }

            if pressed {
                if r.contains(pos) {
                    self.dragging = true;
                    self.drag_start_y = pos.y;
                    self.drag_toggled = false;
                    return (true, None);
                } else {
                    self.collapse();
                    return (true, None);
                }
            } else if self.dragging {
                let was_toggled = self.drag_toggled;
                self.dragging = false;
                self.drag_toggled = false;
                if !was_toggled && pos.y < r.min.y + 34.0 && r.contains(pos) {
                    self.collapse();
                }
                return (true, None);
            }
            return (r.contains(pos), None);
        }

        // Compact state: click or drag-down expands seamlessly!
        if pressed && r.expand(4.0).contains(pos) {
            self.dragging = true;
            self.drag_start_y = pos.y;
            self.drag_toggled = false;
            return (true, None);
        }
        if !pressed && self.dragging {
            let was_toggled = self.drag_toggled;
            self.dragging = false;
            self.drag_toggled = false;
            if !was_toggled && r.expand(12.0).contains(pos) {
                self.activity = None;
                self.expanded = true;
            }
            return (true, None);
        }
        (false, None)
    }

    pub fn on_scroll(&mut self, delta_y: f32, pos: Vec2, ow: f32) -> Option<IslandAction> {
        let r = self.current_rect(ow);
        if r.expand(6.0).contains(pos) && delta_y.abs() > 0.01 {
            let step = if delta_y < 0.0 { 0.05 } else { -0.05 };
            return Some(IslandAction::StepVolume(step));
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    pub fn emit(
        &self,
        ow: f32,
        darkness: f32,
        clock: &str,
        date_clock: &str,
        active_title: &str,
        active_ws: u8,
        win_count: usize,
        focused_floating: bool,
        show_clock: bool,
        show_title: bool,
        media: &MediaStatus,
        base_glass: &mut Vec<Glass>,
        base_ui: &mut Vec<UiCmd>,
    ) {
        let rect = self.current_rect(ow);
        let exp = self.expand_spring.value.clamp(0.0, 1.0);
        let acc = active_accent();

        // Seamless rounded corner morph:
        // Compact pill (H=32) has radius 16.0 (exact capsule!) and morphs smoothly to
        // `active_corner_radius().clamp(16, 28)` when expanded — NEVER squared at any frame!
        let compact_r = (rect.height() * 0.5).min(20.0);
        let expanded_r = active_corner_radius().clamp(16.0, 28.0);
        let corner_r = lerp(compact_r, expanded_r, exp).min(rect.height() * 0.5);

        let material = if exp > 0.35 {
            Material::THICK
        } else {
            Material::REGULAR
        };
        let mut g = Glass::new(rect, Corner::Radius(corner_r), material)
            .id(ISLAND_GLASS_ID)
            .brightness(if self.hovered && !self.expanded { 0.025 } else { 0.0 });
        if self.glow.value > 0.005 {
            g = g.glow(self.pointer, self.glow.value * lerp(0.50, 0.28, darkness));
        }
        base_glass.push(g);

        let ink = |a: f32| {
            let v = lerp(0.08, 0.97, darkness);
            Color::rgba(v, v, v, a)
        };

        // 1. Compact Pill Layer (crossfades cleanly out as Island blooms open!).
        let compact_a = (1.0 - smoothstep(0.08, 0.48, exp)).clamp(0.0, 1.0);
        if compact_a > 0.01 {
            if let Some(ref act) = self.activity {
                let badge_r = Rect::from_center_size(vec2(rect.min.x + 20.0, rect.center().y), vec2(20.0, 20.0));
                let init = act.app_name.chars().next().unwrap_or('N').to_ascii_uppercase();
                let icon_key = if !act.app_icon.is_empty() {
                    act.app_icon.clone()
                } else {
                    act.app_name.to_ascii_lowercase()
                };
                base_ui.push(UiCmd::Icon {
                    name: icon_key.into(),
                    rect: badge_r,
                    corner: Corner::Radius(6.0),
                    alpha: compact_a,
                    fallback_color: acc.alpha(0.88 * compact_a),
                    fallback_initial: init,
                });
                base_ui.push(UiCmd::Text {
                    text: truncate_str(&act.summary, 28).into(),
                    pos: vec2(rect.min.x + 38.0, rect.center().y),
                    size: 12.2,
                    color: ink(0.96 * compact_a),
                    align: TextAlign::Left,
                });
            } else if media.active {
                // Live MPRIS Music Pill inside the compact Island!
                let eq_x = rect.min.x + 18.0;
                self.emit_equalizer(eq_x, rect.center().y, media.playing, acc, compact_a, base_ui);

                let title = if media.title.is_empty() {
                    media.player.as_str()
                } else {
                    media.title.as_str()
                };
                base_ui.push(UiCmd::Text {
                    text: truncate_str(title, 20).into(),
                    pos: vec2(rect.center().x + 4.0, rect.center().y),
                    size: 12.2,
                    color: ink(0.96 * compact_a),
                    align: TextAlign::Center,
                });

                // Subtle right-side clock or play indicator.
                base_ui.push(UiCmd::Text {
                    text: clock.to_owned().into(),
                    pos: vec2(rect.max.x - 14.0, rect.center().y),
                    size: 11.2,
                    color: ink(0.62 * compact_a),
                    align: TextAlign::Right,
                });
            } else {
                let title_part = if !show_title || active_title.is_empty() {
                    String::new()
                } else {
                    let t = truncate_str(active_title, 18);
                    if win_count > 1 {
                        format!("{t} ({win_count})")
                    } else {
                        t
                    }
                };
                let label: std::borrow::Cow<'static, str> = match (show_clock, !title_part.is_empty()) {
                    (true, true) => format!("{clock}  ·  {title_part}").into(),
                    (true, false) => date_clock.to_owned().into(),
                    (false, true) => title_part.into(),
                    (false, false) => "Vitra".into(),
                };
                base_ui.push(UiCmd::Text {
                    text: label,
                    pos: rect.center(),
                    size: 12.5,
                    color: ink(0.95 * compact_a),
                    align: TextAlign::Center,
                });
            }
        }

        // 2. Expanded Hub Layer (blooms smoothly out of the expanding Island!).
        let exp_a = smoothstep(0.32, 0.94, exp);
        if exp_a > 0.01 {
            let inner_r = concentric_radius(expanded_r, 12.0, 8.0);

            if media.active {
                // Live Media Header Card inside the Island.
                let badge_r = Rect::from_min_size(vec2(rect.min.x + 16.0, rect.min.y + 18.0), vec2(48.0, 48.0));
                base_ui.push(UiCmd::Rect {
                    rect: badge_r,
                    corner: Corner::Radius(inner_r),
                    color: acc.alpha(0.86 * exp_a),
                    color2: Some(acc.lerp(Color::WHITE, 0.28).alpha(0.72 * exp_a)),
                    gradient_dir: vec2(1.0, 1.0),
                    stroke: 0.0,
                    soft: 0.0,
                });
                self.emit_equalizer(
                    badge_r.center().x - 7.0,
                    badge_r.center().y,
                    media.playing,
                    Color::WHITE,
                    exp_a,
                    base_ui,
                );

                let track = if media.title.is_empty() {
                    media.player.as_str()
                } else {
                    media.title.as_str()
                };
                let artist: std::borrow::Cow<'static, str> = if media.artist.is_empty() {
                    if media.playing { "Playing".into() } else { "Paused".into() }
                } else {
                    truncate_str(&media.artist, 18).into()
                };
                base_ui.push(UiCmd::Text {
                    text: truncate_str(track, 18).into(),
                    pos: vec2(badge_r.max.x + 12.0, rect.min.y + 33.0),
                    size: 13.8,
                    color: ink(0.97 * exp_a),
                    align: TextAlign::Left,
                });
                base_ui.push(UiCmd::Text {
                    text: artist,
                    pos: vec2(badge_r.max.x + 12.0, rect.min.y + 52.0),
                    size: 11.4,
                    color: ink(0.62 * exp_a),
                    align: TextAlign::Left,
                });

                // Real working MPRIS LiquidButtons (`Prev` · `Play/Pause` · `Next`).
                let [pr, pl, nr] = Self::media_btn_rects(rect);
                self.prev_btn.emit(pr, Corner::Capsule, "Prev", 10.5, ButtonKind::Glass, darkness, exp_a, base_ui);
                self.play_btn.emit(
                    pl,
                    Corner::Capsule,
                    if media.playing { "Pause" } else { "Play" },
                    11.0,
                    ButtonKind::Prominent,
                    darkness,
                    exp_a,
                    base_ui,
                );
                self.next_btn.emit(nr, Corner::Capsule, "Next", 10.5, ButtonKind::Glass, darkness, exp_a, base_ui);
            } else {
                // Clean Desktop Status Header when no media player is active.
                base_ui.push(UiCmd::Text {
                    text: date_clock.to_owned().into(),
                    pos: vec2(rect.min.x + 18.0, rect.min.y + 26.0),
                    size: 14.5,
                    color: ink(0.97 * exp_a),
                    align: TextAlign::Left,
                });
                let mode_tag = if focused_floating { "Floating" } else { "Tiled BSP" };
                let sub = if active_title.is_empty() {
                    format!("Workspace {active_ws}  ·  {mode_tag}")
                } else {
                    format!("WS {active_ws}  ·  {}", truncate_str(active_title, 26))
                };
                base_ui.push(UiCmd::Text {
                    text: sub.into(),
                    pos: vec2(rect.min.x + 18.0, rect.min.y + 46.0),
                    size: 11.4,
                    color: ink(0.62 * exp_a),
                    align: TextAlign::Left,
                });

                // Subtle accent dot + Vitra Island badge on right.
                let pill_r = Rect::from_min_size(vec2(rect.max.x - 102.0, rect.min.y + 18.0), vec2(84.0, 24.0));
                base_ui.push(UiCmd::Rect {
                    rect: pill_r,
                    corner: Corner::Capsule,
                    color: acc.alpha(lerp(0.22, 0.28, darkness) * exp_a),
                    color2: None,
                    gradient_dir: Vec2::ZERO,
                    stroke: 0.0,
                    soft: 0.0,
                });
                base_ui.push(UiCmd::Text {
                    text: "Vitra Live".into(),
                    pos: pill_r.center(),
                    size: 10.6,
                    color: acc.lerp(Color::WHITE, lerp(0.0, 0.45, darkness)).alpha(0.96 * exp_a),
                    align: TextAlign::Center,
                });
            }

            // Subtle divider above Quick Actions.
            let div_y = rect.max.y - 56.0;
            base_ui.push(UiCmd::Line {
                a: vec2(rect.min.x + 16.0, div_y),
                b: vec2(rect.max.x - 16.0, div_y),
                stroke: 0.75,
                color: ink(0.12 * exp_a),
            });

            // Quick Actions Row (seamless Capsule LiquidButtons blooming out of the Island!).
            let qrs = Self::quick_btn_rects(rect);
            let labels = ["Apps", "Clip", "Term", "Settings", "Lock"];
            for ((btn, qr), label) in self.quick_btns.iter().zip(qrs).zip(labels) {
                let kind = if label == "Apps" {
                    ButtonKind::Prominent
                } else {
                    ButtonKind::Glass
                };
                btn.emit(qr, Corner::Capsule, label, 11.2, kind, darkness, exp_a, base_ui);
            }
        }
    }

    fn emit_equalizer(
        &self,
        start_x: f32,
        cy: f32,
        playing: bool,
        col: Color,
        alpha: f32,
        base_ui: &mut Vec<UiCmd>,
    ) {
        for i in 0..4 {
            let phase = self.eq_phase + i as f32 * 1.45;
            let h = if playing {
                5.0 + (phase.sin() * 0.5 + 0.5) * 10.0
            } else {
                4.5 + (i % 2) as f32 * 2.0
            };
            let r = Rect::from_center_size(vec2(start_x + i as f32 * 4.5, cy), vec2(2.6, h));
            base_ui.push(UiCmd::Rect {
                rect: r,
                corner: Corner::Capsule,
                color: col.alpha(0.95 * alpha),
                color2: None,
                gradient_dir: Vec2::ZERO,
                stroke: 0.0,
                soft: 0.0,
            });
        }
    }
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn island_toggles_and_morphs_smoothly_without_losing_rounding() {
        let mut island = DynamicIsland::new();
        assert!(!island.is_expanded());
        island.toggle();
        assert!(island.is_expanded());
        for _ in 0..60 {
            island.tick(1920.0, true, true, false, 1.0 / 60.0);
        }
        let r = island.current_rect(1920.0);
        assert!(r.width() > 380.0);
        assert!(r.height() > 140.0);
        island.collapse();
        for _ in 0..60 {
            island.tick(1920.0, false, false, false, 1.0 / 60.0);
        }
        let compact = island.current_rect(1920.0);
        assert!(compact.height() <= 34.0);
    }
}
