//! Native iOS 26 / macOS 26 (Tahoe) Liquid Glass UI component kit for `vitra-glass`.
//!
//! Ported directly from `MasterKPG/rust-glass` (MIT OR Apache-2.0) physics & optical
//! recipes so Vitra's desktop shell and native Linux apps share authentic Liquid Glass
//! controls:
//! - [`PressEffect`] — tactile swell, rubber-band pull toward cursor, highlight bend & touch glow
//! - [`LiquidToggle`] — clickable & draggable pill switch with lifted Pass-2 `Material::LENS` thumb
//! - [`LiquidButton`] — Regular, Prominent, Tinted, Destructive & Subtle glass buttons
//! - [`LiquidTextEdit`] — caret-driven native text input (`Left`/`Right`/`Home`/`End`/`Ctrl+U`/`Ctrl+W`)
//! - [`LiquidScrollArea`] — smooth spring-damped vertical scroll with rubber-band & fading scrollbar
//! - [`LiquidMenu`] — optical-thickening context & popover menu with shortcuts and destructive items
//! - [`LiquidDialog`] — macOS modal alert / power sheet (`scale: 1.16 -> 1.0`, dimmed scrim, `1.4x` blur)
//! - [`LiquidOsd`] — floating Tahoe HUD pill for live Volume / Frost / Brightness feedback

use std::borrow::Cow;
use std::time::{Duration, Instant};

use crate::material::{Corner, Glass, Material};
use crate::math::{Color, Rect, Vec2, lerp, smoothstep, vec2};
use crate::physics::{
    LiquidThumb, Spring, Spring2d, ThumbFlex, ThumbFrame, Tuning, rubber_band, slider_thumb_glass,
};
use crate::ui_renderer::{TextAlign, UiCmd};

/// Tactile press response shared by buttons and interactive glass tiles:
/// swells on press, rubber-bands toward pointer drag, tilts specular highlights,
/// and tracks a soft touch glow under the cursor.
#[derive(Clone, Copy, Debug)]
pub struct PressEffect {
    press: Spring,
    pull: Spring2d,
    hover: Spring,
    glow: Spring,
    glow_at: Vec2,
    press_origin: Vec2,
    held: bool,
    hovered: bool,
}

impl Default for PressEffect {
    fn default() -> Self {
        Self::new()
    }
}

/// Output geometry and optical parameters of a [`PressEffect`] for the current frame.
#[derive(Clone, Copy, Debug)]
pub struct PressFrame {
    pub rect: Rect,
    pub scale: f32,
    pub amount: f32,
    pub hover: f32,
    pub bend: f32,
    pub glow: Option<(Vec2, f32)>,
    pub moving: bool,
}

impl PressEffect {
    pub fn new() -> Self {
        Self {
            press: Spring::new(0.0),
            pull: Spring2d::new(Vec2::ZERO),
            hover: Spring::new(0.0),
            glow: Spring::new(0.0),
            glow_at: Vec2::ZERO,
            press_origin: Vec2::ZERO,
            held: false,
            hovered: false,
        }
    }

    #[inline]
    pub fn is_held(&self) -> bool {
        self.held
    }

    #[inline]
    pub fn is_hovered(&self) -> bool {
        self.hovered
    }

    pub fn on_motion(&mut self, pointer: Vec2, rect: Rect) -> bool {
        let now_hov = rect.contains(pointer);
        let changed = now_hov != self.hovered || self.held;
        self.hovered = now_hov;
        if self.held {
            let half = rect.size() * 0.5;
            let to = vec2(
                (pointer.x - rect.center().x).clamp(-half.x, half.x),
                (pointer.y - rect.center().y).clamp(-half.y, half.y),
            );
            self.glow_at = self.glow_at.lerp(to, 0.25);
        }
        changed
    }

    /// Handles left mouse button press/release. Returns `(consumed, clicked)`.
    pub fn on_button(&mut self, pressed: bool, pointer: Vec2, rect: Rect) -> (bool, bool) {
        self.hovered = rect.contains(pointer);
        if pressed {
            if self.hovered {
                self.held = true;
                self.press_origin = pointer;
                self.glow_at = pointer - rect.center();
                return (true, false);
            }
            return (false, false);
        } else if self.held {
            self.held = false;
            let clicked = self.hovered;
            return (true, clicked);
        }
        (false, false)
    }

    pub fn cancel(&mut self) {
        self.held = false;
        self.hovered = false;
    }

    /// Advances press, pull, hover, and touch-glow springs (`rust-glass` exact tunings).
    pub fn step(&mut self, rest: Rect, pointer: Vec2, strength: f32, dt: f32) -> PressFrame {
        let mut pull_target = Vec2::ZERO;
        if self.held {
            let d = pointer - self.press_origin;
            let lim = (rest.height() * 0.42).clamp(8.0, 18.0);
            pull_target = vec2(rubber_band(d.x, lim), rubber_band(d.y, lim));
        }

        let inside = self.held && self.hovered;
        let press_target = if self.held { if inside { 1.0 } else { 0.55 } } else { 0.0 };
        let press_tune = if self.held { Tuning::new(0.24, 0.78) } else { Tuning::new(0.40, 0.80) };
        let mut shaped = self.press.step(press_target, press_tune, dt);

        let pull_tune = Tuning::new(if self.held { 0.16 } else { 0.42 }, 0.62);
        shaped |= self.pull.x.step(pull_target.x, pull_tune, dt);
        shaped |= self.pull.y.step(pull_target.y, pull_tune, dt);

        let glow_tune = if self.held { Tuning::new(0.16, 1.0) } else { Tuning::new(0.55, 1.0) };
        let glowing = self.glow.step(self.held as u32 as f32, glow_tune, dt);
        let hovering = self.hover.step(self.hovered as u32 as f32, Tuning::SNAP, dt);

        let size = rest.size();
        let grow = (size.y * 0.16).min(7.0) * self.press.value * strength;
        let p = self.pull.value() * strength;
        let stretch = vec2(p.x.abs() * 0.55 - p.y.abs() * 0.22, p.y.abs() * 0.55 - p.x.abs() * 0.22);
        let rect = Rect::from_center_size(
            rest.center() + p * 0.5,
            (size + Vec2::splat(grow) + stretch).max(Vec2::splat(4.0)),
        );
        let final_rect = if shaped || self.held { rect } else { rest };
        let glow = (self.glow.value > 0.003 && strength > 0.0).then(|| {
            let k = final_rect.size().x / size.x.max(1.0);
            (final_rect.center() + self.glow_at * k, self.glow.value)
        });

        PressFrame {
            rect: final_rect,
            scale: 1.0 + grow.max(0.0) / size.y.max(1.0) * 0.45,
            amount: self.press.value,
            hover: self.hover.value,
            bend: p.x * 0.018,
            glow,
            moving: shaped || glowing || hovering,
        }
    }
}

/// Visual surface style for [`LiquidButton`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ButtonKind {
    /// Subtle frosted pill over a glass panel.
    Glass,
    /// Apple accent blue prominent primary action.
    Prominent,
    /// Custom accent tint fill.
    Tinted(Color),
    /// Destructive Apple red action (Reboot / Shut Down / Delete).
    Destructive,
    /// Minimal hover-only pill.
    Subtle,
}

/// Tactile Liquid Glass button powered by [`PressEffect`].
#[derive(Clone, Copy, Debug)]
pub struct LiquidButton {
    press: PressEffect,
    last_frame: PressFrame,
}

impl Default for LiquidButton {
    fn default() -> Self {
        Self::new()
    }
}

impl LiquidButton {
    pub fn new() -> Self {
        Self {
            press: PressEffect::new(),
            last_frame: PressFrame {
                rect: Rect::from_min_size(Vec2::ZERO, Vec2::ZERO),
                scale: 1.0,
                amount: 0.0,
                hover: 0.0,
                bend: 0.0,
                glow: None,
                moving: false,
            },
        }
    }

    pub fn on_motion(&mut self, pointer: Vec2, rect: Rect) -> bool {
        self.press.on_motion(pointer, rect)
    }

    /// Returns `(consumed, clicked)`.
    pub fn on_button(&mut self, pressed: bool, pointer: Vec2, rect: Rect) -> (bool, bool) {
        self.press.on_button(pressed, pointer, rect)
    }

    pub fn cancel(&mut self) {
        self.press.cancel();
    }

    pub fn tick(&mut self, rect: Rect, pointer: Vec2, dt: f32) -> bool {
        self.last_frame = self.press.step(rect, pointer, 1.0, dt);
        self.last_frame.moving
    }

    /// Emits the button surface + label into `base_ui` (and optional refractive lens when pressed).
    #[allow(clippy::too_many_arguments)]
    pub fn emit(
        &self,
        rect: Rect,
        corner: Corner,
        label: impl Into<Cow<'static, str>>,
        font_size: f32,
        kind: ButtonKind,
        darkness: f32,
        alpha: f32,
        base_ui: &mut Vec<UiCmd>,
    ) {
        if alpha <= 0.01 {
            return;
        }
        let draw_rect = if self.last_frame.rect.width() > 1.0 {
            self.last_frame.rect
        } else {
            rect
        };
        let hov = self.last_frame.hover;
        let prs = self.last_frame.amount.clamp(0.0, 1.0);

        let (bg, fg) = match kind {
            ButtonKind::Glass => {
                let a = (lerp(0.42, 0.15, darkness) + 0.12 * hov + 0.10 * prs) * alpha;
                let v = lerp(0.08, 0.96, darkness);
                (Color::rgba(1.0, 1.0, 1.0, a), Color::rgba(v, v, v, 0.95 * alpha))
            }
            ButtonKind::Prominent => {
                let acc = crate::material::active_accent();
                let c = acc.alpha((0.82 + 0.12 * hov + 0.06 * prs).min(1.0) * alpha);
                (c, Color::rgba(1.0, 1.0, 1.0, 0.98 * alpha))
            }
            ButtonKind::Tinted(t) => {
                let c = t.alpha((t.a + 0.12 * hov + 0.08 * prs).clamp(0.0, 1.0) * alpha);
                (c, Color::rgba(1.0, 1.0, 1.0, 0.98 * alpha))
            }
            ButtonKind::Destructive => {
                let c = Color::rgba(0.95, 0.26, 0.24, (0.72 + 0.18 * hov + 0.08 * prs).min(1.0) * alpha);
                (c, Color::rgba(1.0, 1.0, 1.0, 0.98 * alpha))
            }
            ButtonKind::Subtle => {
                let a = (0.14 * hov + 0.14 * prs) * alpha;
                let v = lerp(0.10, 0.95, darkness);
                (Color::rgba(1.0, 1.0, 1.0, a), Color::rgba(v, v, v, 0.92 * alpha))
            }
        };

        if bg.a > 0.005 {
            base_ui.push(UiCmd::Rect {
                rect: draw_rect,
                corner,
                color: bg,
                color2: None,
                gradient_dir: Vec2::ZERO,
                stroke: 0.0,
                soft: 0.0,
            });
        }
        // Subtle specular top rim when hovered or pressed.
        if hov > 0.05 || prs > 0.05 {
            base_ui.push(UiCmd::Rect {
                rect: draw_rect,
                corner,
                color: Color::rgba(1.0, 1.0, 1.0, (0.18 * hov + 0.24 * prs) * alpha),
                color2: None,
                gradient_dir: Vec2::ZERO,
                stroke: 1.0,
                soft: 0.0,
            });
        }

        base_ui.push(UiCmd::Text {
            text: label.into(),
            pos: draw_rect.center(),
            size: font_size * self.last_frame.scale,
            color: fg,
            align: TextAlign::Center,
        });
    }
}

/// Authentic iOS 26 / macOS Tahoe Liquid Glass pill toggle switch (`rust-glass/widgets/toggle.rs`).
///
/// Supports both **clicking** and **dragging** across the pill track; lifts its thumb into
/// a pure crystal-clear refractive `Material::LENS` Pass-2 droplet with area-preserving stretch!
#[derive(Clone, Copy, Debug)]
pub struct LiquidToggle {
    pub on: bool,
    pub tint: Color,
    pub scale: f32,
    thumb: LiquidThumb,
    dragging: bool,
    press_origin_x: f32,
    grab_offset: f32,
    drag_target_x: Option<f32>,
    moved_during_drag: bool,
    last_frame: ThumbFrame,
}

impl LiquidToggle {
    /// Default Apple green tint (`#34C759`).
    pub const APPLE_GREEN: Color = Color::rgba(0.20, 0.78, 0.35, 1.0);
    /// Apple system blue tint (`#0A84FF`).
    pub const APPLE_BLUE: Color = Color::rgba(0.10, 0.54, 1.0, 1.0);

    pub fn new(initial_on: bool, scale: f32) -> Self {
        let k = scale.max(0.5);
        let (x0, x1) = Self::span(k);
        let rest = Self::rest_size(k);
        Self {
            on: initial_on,
            tint: Self::APPLE_GREEN,
            scale: k,
            thumb: LiquidThumb::new(if initial_on { x1 } else { x0 }),
            dragging: false,
            press_origin_x: 0.0,
            grab_offset: 0.0,
            drag_target_x: None,
            moved_during_drag: false,
            last_frame: ThumbFrame {
                size: rest,
                base: rest,
                lift: 0.0,
                bend: 0.0,
                moving: false,
            },
        }
    }

    pub fn with_tint(mut self, tint: Color) -> Self {
        self.tint = tint;
        self
    }

    #[inline]
    pub fn track_size(&self) -> Vec2 {
        vec2(54.0, 26.0) * self.scale
    }

    fn rest_size(k: f32) -> Vec2 {
        vec2(31.0, 22.0) * k
    }

    fn lifted_size(k: f32) -> Vec2 {
        vec2(44.0, 31.0) * k
    }

    fn span(k: f32) -> (f32, f32) {
        let track_w = 54.0 * k;
        let pad = 2.0 * k;
        let rest_w = Self::rest_size(k).x;
        (pad + rest_w * 0.5, track_w - pad - rest_w * 0.5)
    }

    #[inline]
    pub fn is_dragging(&self) -> bool {
        self.dragging
    }

    /// Syncs external state (e.g., D-Bus/nmcli/bluetoothctl status) smoothly.
    pub fn sync_external(&mut self, on: bool) {
        if !self.dragging && self.on != on {
            self.on = on;
            self.thumb.hop();
        }
    }

    /// Handles left button press/release. Returns `(consumed, Option<new_on_state>)`.
    pub fn on_button(&mut self, pressed: bool, pointer: Vec2, track_rect: Rect) -> (bool, Option<bool>) {
        if pressed {
            if !track_rect.expand(5.0).contains(pointer) {
                return (false, None);
            }
            self.dragging = true;
            self.press_origin_x = pointer.x;
            self.moved_during_drag = false;
            let rel_x = pointer.x - track_rect.min.x;
            let dist = rel_x - self.thumb.pos.value;
            let rest = Self::rest_size(self.scale);
            self.grab_offset = if dist.abs() < rest.x * 0.75 { dist } else { 0.0 };
            self.drag_target_x = None;
            return (true, None);
        } else if self.dragging {
            self.dragging = false;
            self.drag_target_x = None;
            let (x0, x1) = Self::span(self.scale);
            let mid = (x0 + x1) * 0.5;
            let before = self.on;
            let moved = self.moved_during_drag || (pointer.x - self.press_origin_x).abs() > 4.0;
            self.on = if moved { self.thumb.pos.value > mid } else { !before };
            if self.on != before && self.thumb.lift.value < 0.3 {
                self.thumb.lift.value = 0.31;
            }
            return (true, (self.on != before).then_some(self.on));
        }
        (false, None)
    }

    /// Handles pointer motion during drag. Returns `dirty`.
    pub fn on_motion(&mut self, pointer: Vec2, track_rect: Rect) -> bool {
        if !self.dragging {
            return false;
        }
        if (pointer.x - self.press_origin_x).abs() > 3.0 {
            self.moved_during_drag = true;
        }
        if self.moved_during_drag {
            let (x0, x1) = Self::span(self.scale);
            let raw = pointer.x - track_rect.min.x - self.grab_offset;
            let clamped = raw.clamp(x0, x1);
            self.drag_target_x = Some(clamped + rubber_band(raw - clamped, 5.0 * self.scale));
        }
        true
    }

    /// Advances all 3 coupled `LiquidThumb` springs. Returns `true` if still animating.
    pub fn tick(&mut self, dt: f32) -> bool {
        let (x0, x1) = Self::span(self.scale);
        let rest = Self::rest_size(self.scale);
        let lifted = Self::lifted_size(self.scale);
        let home = if self.on { x1 } else { x0 };
        let target = self.drag_target_x.filter(|_| self.moved_during_drag).unwrap_or(home);
        let follow = if self.dragging && self.moved_during_drag {
            Tuning::new(0.14, 0.90)
        } else {
            Tuning::new(0.32, 0.80)
        };
        let f = self.thumb.step(target, follow, self.dragging, rest, lifted, ThumbFlex::THUMB, dt);
        self.last_frame = f;
        f.moving
    }

    /// Emits the pill track + resting thumb into `base_ui`, and the lifted refractive
    /// `Material::LENS` droplet into `lens_glass` (Pass 2, ON TOP of the track!).
    pub fn emit(
        &self,
        track_rect: Rect,
        darkness: f32,
        alpha: f32,
        base_ui: &mut Vec<UiCmd>,
        lens_glass: &mut Vec<Glass>,
    ) {
        if alpha <= 0.01 {
            return;
        }
        let (x0, x1) = Self::span(self.scale);
        let t = ((self.thumb.pos.value - x0) / (x1 - x0).max(1.0)).clamp(0.0, 1.0);

        // Off-state track background.
        base_ui.push(UiCmd::Rect {
            rect: track_rect,
            corner: Corner::Capsule,
            color: Color::rgba(1.0, 1.0, 1.0, lerp(0.28, 0.16, darkness) * alpha),
            color2: None,
            gradient_dir: Vec2::ZERO,
            stroke: 0.0,
            soft: 0.0,
        });
        // On-state smooth color crossfade (uses live synchronized desktop accent for standard toggles!).
        if t > 0.01 {
            let track_col = if self.tint == Self::APPLE_BLUE {
                crate::material::active_accent()
            } else {
                self.tint
            };
            base_ui.push(UiCmd::Rect {
                rect: track_rect,
                corner: Corner::Capsule,
                color: track_col.alpha(t * 0.92 * alpha),
                color2: None,
                gradient_dir: Vec2::ZERO,
                stroke: 0.0,
                soft: 0.0,
            });
        }

        let f = &self.last_frame;
        let cx = track_rect.min.x + self.thumb.pos.value;
        let cy = track_rect.center().y;
        let thumb_r = Rect::from_center_size(vec2(cx, cy), f.size);
        let corner = Corner::Stretched { base: f.base, power: lerp(2.0, 2.25, f.lift) };

        // Solid crisp white pill fades out as it lifts into pure refractive glass!
        let solid_a = (1.0 - smoothstep(0.18, 0.72, f.lift)) * alpha;
        if solid_a > 0.01 {
            let shadow_r = Rect::from_min_max(thumb_r.min + vec2(0.0, 1.0), thumb_r.max + vec2(0.0, 1.0));
            base_ui.push(UiCmd::Rect {
                rect: shadow_r,
                corner,
                color: Color::rgba(0.0, 0.0, 0.0, 0.22 * solid_a),
                color2: None,
                gradient_dir: Vec2::ZERO,
                stroke: 0.0,
                soft: 2.2,
            });
            base_ui.push(UiCmd::Rect {
                rect: thumb_r,
                corner,
                color: Color::rgba(1.0, 1.0, 1.0, 0.97 * solid_a),
                color2: None,
                gradient_dir: Vec2::ZERO,
                stroke: 0.0,
                soft: 0.0,
            });
        }

        // Pass 2: Crystal-clear `Material::LENS` droplet refracting the green/blue track underneath!
        if f.lift > 0.015 && alpha > 0.4 {
            lens_glass.push(slider_thumb_glass(thumb_r, f, Color::WHITE, darkness, self.scale));
        }
    }
}

/// Native caret-driven text input field for Spotlight & Settings.
#[derive(Clone, Debug, Default)]
pub struct LiquidTextEdit {
    pub text: String,
    pub cursor: usize, // char index (0..=chars().count())
    caret_phase: f32,
}

impl LiquidTextEdit {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
        self.caret_phase = 0.0;
    }

    #[inline]
    pub fn as_str(&self) -> &str {
        &self.text
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    fn byte_index(&self, char_idx: usize) -> usize {
        self.text
            .char_indices()
            .nth(char_idx)
            .map(|(i, _)| i)
            .unwrap_or(self.text.len())
    }

    pub fn insert_char(&mut self, ch: char) -> bool {
        if ch.is_control() || self.text.chars().count() >= 96 {
            return false;
        }
        let bi = self.byte_index(self.cursor);
        self.text.insert(bi, ch);
        self.cursor += 1;
        self.caret_phase = 0.0;
        true
    }

    pub fn backspace(&mut self) -> bool {
        if self.cursor == 0 {
            return false;
        }
        let end = self.byte_index(self.cursor);
        self.cursor -= 1;
        let start = self.byte_index(self.cursor);
        self.text.drain(start..end);
        self.caret_phase = 0.0;
        true
    }

    pub fn delete(&mut self) -> bool {
        let len = self.text.chars().count();
        if self.cursor >= len {
            return false;
        }
        let start = self.byte_index(self.cursor);
        let end = self.byte_index(self.cursor + 1);
        self.text.drain(start..end);
        self.caret_phase = 0.0;
        true
    }

    pub fn delete_word_back(&mut self) -> bool {
        if self.cursor == 0 {
            return false;
        }
        let chars: Vec<char> = self.text.chars().collect();
        let mut c = self.cursor;
        while c > 0 && chars[c - 1].is_whitespace() {
            c -= 1;
        }
        while c > 0 && !chars[c - 1].is_whitespace() {
            c -= 1;
        }
        let start = self.byte_index(c);
        let end = self.byte_index(self.cursor);
        self.text.drain(start..end);
        self.cursor = c;
        self.caret_phase = 0.0;
        true
    }

    pub fn move_left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
        self.caret_phase = 0.0;
    }

    pub fn move_right(&mut self) {
        let len = self.text.chars().count();
        self.cursor = (self.cursor + 1).min(len);
        self.caret_phase = 0.0;
    }

    pub fn move_home(&mut self) {
        self.cursor = 0;
        self.caret_phase = 0.0;
    }

    pub fn move_end(&mut self) {
        self.cursor = self.text.chars().count();
        self.caret_phase = 0.0;
    }

    /// Formats text with a visible insertion caret (`▏`) at `self.cursor`.
    pub fn display_with_caret(&self) -> String {
        let bi = self.byte_index(self.cursor);
        let mut s = String::with_capacity(self.text.len() + 4);
        s.push_str(&self.text[..bi]);
        s.push('▏');
        s.push_str(&self.text[bi..]);
        s
    }
}

/// Smooth spring-damped vertical scroll container with rubber-band edge bounce
/// and auto-fading capsule scrollbar.
#[derive(Clone, Copy, Debug)]
pub struct LiquidScrollArea {
    pub offset: Spring,
    pub target: f32,
    pub max_scroll: f32,
    bar_alpha: Spring,
    last_scroll_at: Option<Instant>,
}

impl Default for LiquidScrollArea {
    fn default() -> Self {
        Self::new()
    }
}

impl LiquidScrollArea {
    pub fn new() -> Self {
        Self {
            offset: Spring::new(0.0),
            target: 0.0,
            max_scroll: 0.0,
            bar_alpha: Spring::new(0.0),
            last_scroll_at: None,
        }
    }

    pub fn reset(&mut self) {
        self.offset = Spring::new(0.0);
        self.target = 0.0;
        self.bar_alpha = Spring::new(0.0);
        self.last_scroll_at = None;
    }

    pub fn set_bounds(&mut self, content_h: f32, view_h: f32) {
        self.max_scroll = (content_h - view_h).max(0.0);
        self.target = self.target.clamp(0.0, self.max_scroll);
    }

    pub fn scroll_by(&mut self, delta_px: f32) {
        if self.max_scroll <= 0.5 {
            self.target = 0.0;
            return;
        }
        self.target = (self.target + delta_px).clamp(0.0, self.max_scroll);
        self.last_scroll_at = Some(Instant::now());
    }

    pub fn ensure_visible(&mut self, item_y0: f32, item_y1: f32, view_h: f32) {
        if item_y0 < self.target {
            self.target = item_y0.clamp(0.0, self.max_scroll);
            self.last_scroll_at = Some(Instant::now());
        } else if item_y1 > self.target + view_h {
            self.target = (item_y1 - view_h).clamp(0.0, self.max_scroll);
            self.last_scroll_at = Some(Instant::now());
        }
    }

    pub fn tick(&mut self, dt: f32) -> bool {
        let mut moving = self.offset.step(self.target, Tuning::new(0.22, 0.92), dt);
        let recently_scrolled = self
            .last_scroll_at
            .is_some_and(|t| t.elapsed() < Duration::from_millis(900));
        let bar_target = if self.max_scroll > 1.0 && (recently_scrolled || moving) {
            1.0
        } else {
            0.0
        };
        moving |= self.bar_alpha.step(bar_target, Tuning::new(0.28, 1.0), dt);
        moving
    }

    /// Emits a sleek macOS-style fading capsule scrollbar on the right edge of `view_rect`.
    pub fn emit_scrollbar(
        &self,
        view_rect: Rect,
        content_h: f32,
        darkness: f32,
        alpha: f32,
        base_ui: &mut Vec<UiCmd>,
    ) {
        let ba = self.bar_alpha.value.clamp(0.0, 1.0) * alpha;
        if self.max_scroll <= 1.0 || ba <= 0.02 || content_h <= 1.0 {
            return;
        }
        let view_h = view_rect.height();
        let thumb_h = (view_h * (view_h / content_h)).clamp(24.0, view_h - 8.0);
        let frac = (self.offset.value / self.max_scroll).clamp(0.0, 1.0);
        let ty = view_rect.min.y + 4.0 + frac * (view_h - thumb_h - 8.0);
        let r = Rect::from_min_size(vec2(view_rect.max.x - 7.0, ty), vec2(4.0, thumb_h));
        let v = lerp(0.10, 0.95, darkness);
        base_ui.push(UiCmd::Rect {
            rect: r,
            corner: Corner::Capsule,
            color: Color::rgba(v, v, v, 0.38 * ba),
            color2: None,
            gradient_dir: Vec2::ZERO,
            stroke: 0.0,
            soft: 0.0,
        });
    }
}

/// One row inside a [`LiquidMenu`].
#[derive(Clone, Copy, Debug)]
pub struct MenuEntry {
    pub label: &'static str,
    pub shortcut: &'static str,
    pub destructive: bool,
    pub divider_before: bool,
}

/// Native macOS Tahoe Liquid Glass context / popover menu (`rust-glass/widgets/menu.rs`).
pub struct LiquidMenu {
    pub open: bool,
    pub anchor: Vec2,
    pub hovered: Option<usize>,
    presence: Spring,
    highlight_y: Spring,
}

impl Default for LiquidMenu {
    fn default() -> Self {
        Self::new()
    }
}

impl LiquidMenu {
    pub const WIDTH: f32 = 228.0;
    pub const ROW_H: f32 = 34.0;
    pub const PAD: f32 = 8.0;

    pub fn new() -> Self {
        Self {
            open: false,
            anchor: Vec2::ZERO,
            hovered: None,
            presence: Spring::new(0.0),
            highlight_y: Spring::new(Self::ROW_H * 0.5),
        }
    }

    pub fn show_at(&mut self, pos: Vec2) {
        self.anchor = pos;
        self.open = true;
        self.hovered = None;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.hovered = None;
    }

    #[inline]
    pub fn is_visible(&self) -> bool {
        self.open || self.presence.value > 0.01
    }

    pub fn panel_rect(&self, items: &[MenuEntry], output_w: f32, output_h: f32) -> Rect {
        let div_h: f32 = items.iter().filter(|i| i.divider_before).count() as f32 * 9.0;
        let h = Self::PAD * 2.0 + items.len() as f32 * Self::ROW_H + div_h;
        let x = self.anchor.x.clamp(12.0, (output_w - Self::WIDTH - 12.0).max(12.0));
        let y = self.anchor.y.clamp(52.0, (output_h - h - 16.0).max(52.0));
        Rect::from_min_size(vec2(x, y), vec2(Self::WIDTH, h))
    }

    fn row_rects(&self, items: &[MenuEntry], panel: Rect) -> Vec<Rect> {
        let mut out = Vec::with_capacity(items.len());
        let mut y = panel.min.y + Self::PAD;
        for item in items {
            if item.divider_before {
                y += 9.0;
            }
            out.push(Rect::from_min_size(
                vec2(panel.min.x + Self::PAD, y),
                vec2(panel.width() - Self::PAD * 2.0, Self::ROW_H),
            ));
            y += Self::ROW_H;
        }
        out
    }

    pub fn on_motion(&mut self, pointer: Vec2, items: &[MenuEntry], output_w: f32, output_h: f32) -> bool {
        if !self.open {
            return false;
        }
        let panel = self.panel_rect(items, output_w, output_h);
        let prev = self.hovered;
        self.hovered = self
            .row_rects(items, panel)
            .iter()
            .position(|r| r.contains(pointer));
        self.hovered != prev
    }

    /// Handles left click while open. Returns `(consumed, Option<clicked_index>)`.
    pub fn on_button(
        &mut self,
        pressed: bool,
        pointer: Vec2,
        items: &[MenuEntry],
        output_w: f32,
        output_h: f32,
    ) -> (bool, Option<usize>) {
        if !self.open {
            return (false, None);
        }
        let panel = self.panel_rect(items, output_w, output_h);
        if pressed {
            if !panel.contains(pointer) {
                self.close();
                return (true, None);
            }
            let clicked = self
                .row_rects(items, panel)
                .iter()
                .position(|r| r.contains(pointer));
            if clicked.is_some() {
                self.close();
            }
            return (true, clicked);
        }
        (false, None)
    }

    pub fn tick(&mut self, items: &[MenuEntry], output_w: f32, output_h: f32, dt: f32) -> bool {
        let tune = if self.open { Tuning::new(0.28, 0.80) } else { Tuning::new(0.20, 1.0) };
        let mut moving = self.presence.step(self.open as u32 as f32, tune, dt);
        if let Some(idx) = self.hovered {
            let panel = self.panel_rect(items, output_w, output_h);
            if let Some(r) = self.row_rects(items, panel).get(idx) {
                moving |= self.highlight_y.step(r.center().y - panel.min.y, Tuning::SNAP, dt);
            }
        }
        moving
    }

    #[allow(clippy::too_many_arguments)]
    pub fn emit(
        &self,
        glass_id: u64,
        items: &[MenuEntry],
        output_w: f32,
        output_h: f32,
        darkness: f32,
        base_glass: &mut Vec<Glass>,
        base_ui: &mut Vec<UiCmd>,
    ) {
        let p = self.presence.value.clamp(0.0, 1.0);
        if p <= 0.01 {
            return;
        }
        let panel = self.panel_rect(items, output_w, output_h);
        let scale = lerp(0.92, 1.0, p);
        let draw_r = panel.scale_from_center(scale, scale);

        base_glass.push(
            Glass::new(draw_r, Corner::Radius(20.0), Material::THICK)
                .id(glass_id)
                .presence(p),
        );

        let content_a = smoothstep(0.25, 1.0, p);
        if content_a <= 0.01 {
            return;
        }
        let ink = |a: f32| {
            let v = lerp(0.08, 0.96, darkness);
            Color::rgba(v, v, v, a * content_a)
        };

        // Spring-gliding hover pill.
        if self.hovered.is_some() {
            let hl = Rect::from_center_size(
                vec2(panel.center().x, panel.min.y + self.highlight_y.value),
                vec2(panel.width() - Self::PAD * 2.0, Self::ROW_H - 2.0),
            );
            base_ui.push(UiCmd::Rect {
                rect: hl,
                corner: Corner::Radius(12.0),
                color: Color::rgba(0.28, 0.64, 1.0, lerp(0.24, 0.34, darkness) * content_a),
                color2: None,
                gradient_dir: Vec2::ZERO,
                stroke: 0.0,
                soft: 0.0,
            });
        }

        let rows = self.row_rects(items, panel);
        for (item, r) in items.iter().zip(rows.iter()) {
            if item.divider_before {
                let dy = r.min.y - 4.5;
                base_ui.push(UiCmd::Line {
                    a: vec2(panel.min.x + 14.0, dy),
                    b: vec2(panel.max.x - 14.0, dy),
                    stroke: 0.75,
                    color: ink(0.14),
                });
            }
            let fg = if item.destructive {
                Color::rgba(1.0, 0.32, 0.28, 0.96 * content_a)
            } else {
                ink(0.95)
            };
            base_ui.push(UiCmd::Text {
                text: Cow::Borrowed(item.label),
                pos: vec2(r.min.x + 12.0, r.center().y),
                size: 12.8,
                color: fg,
                align: TextAlign::Left,
            });
            if !item.shortcut.is_empty() {
                base_ui.push(UiCmd::Text {
                    text: Cow::Borrowed(item.shortcut),
                    pos: vec2(r.max.x - 10.0, r.center().y),
                    size: 10.8,
                    color: ink(0.46),
                    align: TextAlign::Right,
                });
            }
        }
    }
}

/// Centered macOS Tahoe modal dialog / session sheet (`rust-glass/widgets/dialog.rs`).
pub struct LiquidDialog<const N: usize> {
    pub open: bool,
    presence: Spring,
    buttons: [LiquidButton; N],
}

impl<const N: usize> Default for LiquidDialog<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> LiquidDialog<N> {
    pub const WIDTH: f32 = 420.0;
    pub const HEIGHT: f32 = 166.0;

    pub fn new() -> Self {
        Self {
            open: false,
            presence: Spring::new(0.0),
            buttons: [LiquidButton::new(); N],
        }
    }

    pub fn toggle(&mut self) {
        self.open = !self.open;
        if !self.open {
            for b in &mut self.buttons {
                b.cancel();
            }
        }
    }

    pub fn close(&mut self) {
        self.open = false;
        for b in &mut self.buttons {
            b.cancel();
        }
    }

    #[inline]
    pub fn is_visible(&self) -> bool {
        self.open || self.presence.value > 0.004
    }

    fn panel_rect(output_w: f32, output_h: f32) -> Rect {
        Rect::from_center_size(vec2(output_w * 0.5, output_h * 0.48), vec2(Self::WIDTH, Self::HEIGHT))
    }

    fn button_rects(output_w: f32, output_h: f32) -> [Rect; N] {
        let panel = Self::panel_rect(output_w, output_h);
        let gap = 10.0;
        let pad = 20.0;
        let avail = panel.width() - pad * 2.0;
        let bw = (avail - gap * (N.saturating_sub(1) as f32)) / (N.max(1) as f32);
        let y = panel.max.y - 54.0;
        std::array::from_fn(|i| {
            Rect::from_min_size(vec2(panel.min.x + pad + i as f32 * (bw + gap), y), vec2(bw, 34.0))
        })
    }

    pub fn on_motion(&mut self, pointer: Vec2, output_w: f32, output_h: f32) -> bool {
        if !self.open {
            return false;
        }
        let rects = Self::button_rects(output_w, output_h);
        let mut dirty = false;
        for (btn, r) in self.buttons.iter_mut().zip(rects.iter()) {
            dirty |= btn.on_motion(pointer, *r);
        }
        dirty
    }

    /// Handles left click. Returns `(consumed, Option<clicked_button_index>)`.
    pub fn on_button(&mut self, pressed: bool, pointer: Vec2, output_w: f32, output_h: f32) -> (bool, Option<usize>) {
        if !self.open {
            return (false, None);
        }
        let panel = Self::panel_rect(output_w, output_h);
        let rects = Self::button_rects(output_w, output_h);
        for (i, (btn, r)) in self.buttons.iter_mut().zip(rects.iter()).enumerate() {
            let (consumed, clicked) = btn.on_button(pressed, pointer, *r);
            if clicked {
                self.close();
                return (true, Some(i));
            }
            if consumed {
                return (true, None);
            }
        }
        if pressed && !panel.contains(pointer) {
            self.close();
        }
        (true, None)
    }

    pub fn tick(&mut self, pointer: Vec2, output_w: f32, output_h: f32, dt: f32) -> bool {
        let tune = if self.open { Tuning::new(0.42, 0.72) } else { Tuning::new(0.28, 1.0) };
        let mut moving = self.presence.step(self.open as u32 as f32, tune, dt);
        if self.is_visible() {
            let rects = Self::button_rects(output_w, output_h);
            for (btn, r) in self.buttons.iter_mut().zip(rects.iter()) {
                moving |= btn.tick(*r, pointer, dt);
            }
        }
        moving
    }

    #[allow(clippy::too_many_arguments)]
    pub fn emit(
        &self,
        glass_id: u64,
        title: &'static str,
        message: &'static str,
        labels: [(&'static str, ButtonKind); N],
        output_w: f32,
        output_h: f32,
        darkness: f32,
        base_glass: &mut Vec<Glass>,
        base_ui: &mut Vec<UiCmd>,
    ) {
        let k = self.presence.value.clamp(0.0, 1.0);
        if k <= 0.004 {
            return;
        }
        let base_r = Self::panel_rect(output_w, output_h);
        // Iconic macOS alert pop-in (`lerp(1.16, 1.0, t)` from `rust-glass/dialog.rs`).
        let scale = lerp(1.16, 1.0, self.presence.value);
        let r = base_r.scale_from_center(scale, scale);

        let mut mat = Material::THICK;
        mat.blur *= 1.4;
        base_glass.push(Glass::new(r, Corner::Radius(30.0), mat).id(glass_id).presence(k));

        // Subtle scrim behind the dialog via UI overlay (drawn over windows, under labels).
        let content_a = smoothstep(0.35, 1.0, k);
        if content_a <= 0.01 {
            return;
        }
        let ink = |a: f32| {
            let v = lerp(0.08, 0.96, darkness);
            Color::rgba(v, v, v, a * content_a)
        };

        base_ui.push(UiCmd::Text {
            text: Cow::Borrowed(title),
            pos: vec2(base_r.center().x, base_r.min.y + 34.0),
            size: 16.0,
            color: ink(0.98),
            align: TextAlign::Center,
        });
        base_ui.push(UiCmd::Text {
            text: Cow::Borrowed(message),
            pos: vec2(base_r.center().x, base_r.min.y + 66.0),
            size: 12.2,
            color: ink(0.66),
            align: TextAlign::Center,
        });

        let rects = Self::button_rects(output_w, output_h);
        for ((btn, br), (label, kind)) in self.buttons.iter().zip(rects.iter()).zip(labels.iter()) {
            btn.emit(
                *br,
                Corner::Capsule,
                *label,
                12.2,
                *kind,
                darkness,
                content_a,
                base_ui,
            );
        }
    }
}

/// Floating macOS Tahoe Liquid Glass HUD / OSD pill (Volume / Glass Frost / Brightness).
pub struct LiquidOsd {
    label: Cow<'static, str>,
    value: f32,
    smooth_value: Spring,
    presence: Spring,
    shown_until: Option<Instant>,
}

impl Default for LiquidOsd {
    fn default() -> Self {
        Self::new()
    }
}

impl LiquidOsd {
    pub fn new() -> Self {
        Self {
            label: Cow::Borrowed("Volume"),
            value: 0.0,
            smooth_value: Spring::new(0.0),
            presence: Spring::new(0.0),
            shown_until: None,
        }
    }

    pub fn show(&mut self, label: impl Into<Cow<'static, str>>, value: f32) {
        self.label = label.into();
        self.value = value.clamp(0.0, 1.0);
        self.shown_until = Some(Instant::now() + Duration::from_millis(1600));
    }

    pub fn next_expiry(&self) -> Option<Duration> {
        self.shown_until
            .map(|until| until.saturating_duration_since(Instant::now()))
    }

    #[inline]
    pub fn is_visible(&self) -> bool {
        self.shown_until.is_some() || self.presence.value > 0.01
    }

    pub fn tick(&mut self, dt: f32) -> bool {
        let active = self.shown_until.is_some_and(|until| Instant::now() < until);
        if !active {
            self.shown_until = None;
        }
        let tune = if active { Tuning::new(0.28, 0.78) } else { Tuning::new(0.24, 1.0) };
        let mut moving = self.presence.step(active as u32 as f32, tune, dt);
        moving |= self.smooth_value.step(self.value, Tuning::new(0.18, 0.90), dt);
        moving
    }

    pub fn emit(
        &self,
        glass_id: u64,
        output_w: f32,
        output_h: f32,
        darkness: f32,
        base_glass: &mut Vec<Glass>,
        base_ui: &mut Vec<UiCmd>,
    ) {
        let p = self.presence.value.clamp(0.0, 1.0);
        if p <= 0.01 {
            return;
        }
        let w = 250.0;
        let h = 58.0;
        let slide = (1.0 - p) * 18.0;
        let r = Rect::from_center_size(vec2(output_w * 0.5, output_h - 118.0 + slide), vec2(w, h));
        base_glass.push(
            Glass::new(r, Corner::Capsule, Material::THICK)
                .id(glass_id)
                .presence(p),
        );

        let ca = smoothstep(0.2, 1.0, p);
        let ink = |a: f32| {
            let v = lerp(0.08, 0.96, darkness);
            Color::rgba(v, v, v, a * ca)
        };

        let pct = (self.value * 100.0).round() as u32;
        base_ui.push(UiCmd::Text {
            text: self.label.clone(),
            pos: vec2(r.min.x + 22.0, r.min.y + 20.0),
            size: 12.2,
            color: ink(0.92),
            align: TextAlign::Left,
        });
        base_ui.push(UiCmd::Text {
            text: format!("{pct}%").into(),
            pos: vec2(r.max.x - 22.0, r.min.y + 20.0),
            size: 12.0,
            color: ink(0.68),
            align: TextAlign::Right,
        });

        let track = Rect::from_min_size(vec2(r.min.x + 22.0, r.max.y - 18.0), vec2(w - 44.0, 6.0));
        base_ui.push(UiCmd::Rect {
            rect: track,
            corner: Corner::Capsule,
            color: Color::rgba(1.0, 1.0, 1.0, lerp(0.28, 0.16, darkness) * ca),
            color2: None,
            gradient_dir: Vec2::ZERO,
            stroke: 0.0,
            soft: 0.0,
        });
        let fill_w = (track.width() * self.smooth_value.value.clamp(0.0, 1.0)).max(0.0);
        if fill_w > 1.0 {
            base_ui.push(UiCmd::Rect {
                rect: Rect::from_min_size(track.min, vec2(fill_w, track.height())),
                corner: Corner::Capsule,
                color: Color::rgba(0.25, 0.72, 1.0, 0.96 * ca),
                color2: Some(Color::rgba(0.58, 0.85, 1.0, 0.96 * ca)),
                gradient_dir: vec2(1.0, 0.0),
                stroke: 0.0,
                soft: 0.0,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn liquid_toggle_clicks_and_lifts_into_pass2_lens() {
        let mut tog = LiquidToggle::new(false, 1.0);
        let r = Rect::from_min_size(vec2(10.0, 10.0), tog.track_size());
        let (consumed, changed) = tog.on_button(true, r.center(), r);
        assert!(consumed);
        assert!(changed.is_none());

        let (consumed, changed) = tog.on_button(false, r.center(), r);
        assert!(consumed);
        assert_eq!(changed, Some(true));
        assert!(tog.on);

        // Immediately after toggle click, thumb hops into Pass 2 refractive lens!
        assert!(tog.tick(1.0 / 60.0));
        let mut ui = Vec::new();
        let mut lens = Vec::new();
        tog.emit(r, 0.8, 1.0, &mut ui, &mut lens);
        assert_eq!(lens.len(), 1);
    }

    #[test]
    fn liquid_text_edit_caret_and_word_delete() {
        let mut ed = LiquidTextEdit::new();
        for ch in "hello world".chars() {
            assert!(ed.insert_char(ch));
        }
        assert_eq!(ed.as_str(), "hello world");
        assert!(ed.delete_word_back());
        assert_eq!(ed.as_str(), "hello ");
        ed.move_home();
        assert!(ed.insert_char('>'));
        assert_eq!(ed.as_str(), ">hello ");
    }

    #[test]
    fn liquid_scroll_clamps_and_settles() {
        let mut sc = LiquidScrollArea::new();
        sc.set_bounds(1000.0, 200.0);
        sc.scroll_by(300.0);
        for _ in 0..180 {
            sc.tick(1.0 / 60.0);
        }
        assert!((sc.offset.value - 300.0).abs() < 1.0);
    }
}
