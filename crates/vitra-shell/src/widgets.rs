//! Reusable Liquid Glass interactive widgets with authentic `rust-glass` physics.
//!
//! Every widget here outputs:
//! - Base UI fills/labels (drawn in Pass 1 over the bar glass)
//! - Foreground refractive `Glass` droplets (`Material::BLOB` / `Material::LENS`),
//!   drawn in Pass 2 ON TOP OF the labels/track so numbers and fill bars visibly
//!   bend, magnify, and disperse light through the moving glass droplet!

use vitra_glass::{
    Color, Corner, Glass, LiquidThumb, Material, Rect, Spring, TextAlign, ThumbFlex, ThumbFrame,
    Tuning, UiCmd, Vec2, lerp, rubber_band, slider_thumb_glass, smoothstep, vec2,
    workspace_blob_glass,
};

/// Draggable Liquid Glass segmented slider (e.g. Workspace selector `1 2 3 4 5`).
///
/// Supports clicking any segment, pressing & dragging smoothly across segments
/// with rubber-band edge pull, area-preserving acceleration squash-and-stretch,
/// bar press-swell, moving touch glow, and two-pass optical refraction over labels.
pub struct LiquidSegmented {
    count: usize,
    selected: usize,
    thumb: LiquidThumb,
    press: Spring,
    glow: Spring,
    glow_offset: Vec2,
    dragging: bool,
    grab_offset: f32,
    press_origin_x: f32,
    drag_target_x: Option<f32>,
    last_frame: ThumbFrame,
}

impl LiquidSegmented {
    pub fn new(count: usize, initial: usize, bar_rect: Rect) -> Self {
        let count = count.max(1);
        let initial = initial.min(count - 1);
        let cx = Self::cell_center_rel(bar_rect.width(), count, initial);
        let rest = Self::rest_size(bar_rect, count);
        Self {
            count,
            selected: initial,
            thumb: LiquidThumb::new(cx),
            press: Spring::new(0.0),
            glow: Spring::new(0.0),
            glow_offset: Vec2::ZERO,
            dragging: false,
            grab_offset: 0.0,
            press_origin_x: 0.0,
            drag_target_x: None,
            last_frame: ThumbFrame {
                size: rest,
                base: rest,
                lift: 0.0,
                bend: 0.0,
                moving: false,
            },
        }
    }

    #[inline]
    pub fn is_dragging(&self) -> bool {
        self.dragging
    }

    #[inline]
    pub fn selected(&self) -> usize {
        self.selected
    }

    /// Updates selected segment from external input (e.g. `Mod + 1..9`) with a liquid lens hop!
    pub fn set_selected(&mut self, index: usize) {
        let index = index.min(self.count - 1);
        if index != self.selected {
            self.selected = index;
            self.thumb.hop();
        }
    }

    /// Synchronizes dynamic segment count & selected slot (e.g. `[1]` -> `[1, 2]` -> `[1, 2, 4]`)
    /// while preserving smooth analytic Liquid Glass droplet physics!
    pub fn sync_slots(&mut self, count: usize, selected: usize, bar_rect: Rect) {
        let count = count.max(1);
        let selected = selected.min(count - 1);
        let count_changed = count != self.count;
        self.count = count;
        if !self.dragging {
            let prev = self.selected;
            self.selected = selected;
            if selected != prev || (count_changed && count > 1) {
                self.thumb.hop();
            }
            if count == 1 && count_changed {
                self.thumb.pos.set(Self::cell_center_rel(bar_rect.width(), 1, 0));
            }
        } else {
            self.selected = selected;
        }
    }

    fn cell_w(bar_w: f32, count: usize) -> f32 {
        (bar_w - 8.0).max(20.0) / count as f32
    }

    fn cell_center_rel(bar_w: f32, count: usize, idx: usize) -> f32 {
        let cw = Self::cell_w(bar_w, count);
        4.0 + cw * (idx as f32 + 0.5)
    }

    fn rest_size(bar_rect: Rect, count: usize) -> Vec2 {
        vec2(Self::cell_w(bar_rect.width(), count) + 2.0, (bar_rect.height() - 6.0).max(16.0))
    }

    fn lifted_size(bar_rect: Rect, count: usize) -> Vec2 {
        let rest = Self::rest_size(bar_rect, count);
        vec2(rest.x * 1.24 + 4.0, rest.y * 1.38 + 4.0)
    }

    fn nearest_index(&self, bar_rect: Rect, rel_x: f32) -> usize {
        let cw = Self::cell_w(bar_rect.width(), self.count);
        (((rel_x - 4.0) / cw - 0.5).round().max(0.0) as usize).min(self.count - 1)
    }

    /// Handles left mouse press/release. Returns `(consumed, Option<new_selected_index>)`.
    pub fn on_button(&mut self, pressed: bool, pointer: Vec2, bar_rect: Rect) -> (bool, Option<usize>) {
        if pressed {
            if !bar_rect.expand(4.0).contains(pointer) {
                return (false, None);
            }
            self.dragging = true;
            self.press_origin_x = pointer.x;
            let rel_x = pointer.x - bar_rect.min.x;
            let dist = rel_x - self.thumb.pos.value;
            let rest = Self::rest_size(bar_rect, self.count);
            self.grab_offset = if dist.abs() < rest.x * 0.75 { dist } else { 0.0 };
            self.glow_offset = pointer - bar_rect.center();

            let first = Self::cell_center_rel(bar_rect.width(), self.count, 0);
            let last = Self::cell_center_rel(bar_rect.width(), self.count, self.count - 1);
            let x = rel_x - self.grab_offset;
            let clamped = x.clamp(first, last);
            self.drag_target_x = Some(clamped + rubber_band(x - clamped, 10.0));

            let tapped = self.nearest_index(bar_rect, rel_x);
            if tapped != self.selected {
                self.selected = tapped;
                return (true, Some(tapped));
            }
            return (true, None);
        } else if self.dragging {
            self.dragging = false;
            self.drag_target_x = None;
            let moved = (pointer.x - self.press_origin_x).abs() > 4.0;
            let target_idx = if moved {
                self.nearest_index(bar_rect, self.thumb.pos.value)
            } else {
                self.nearest_index(bar_rect, pointer.x - bar_rect.min.x)
            };
            let changed = if target_idx != self.selected {
                self.selected = target_idx;
                Some(target_idx)
            } else {
                None
            };
            return (true, changed);
        }
        (false, None)
    }

    /// Handles pointer motion while dragging. Returns `(dirty, Option<live_selected_index>)`.
    pub fn on_motion(&mut self, pointer: Vec2, bar_rect: Rect) -> (bool, Option<usize>) {
        if !self.dragging {
            return (false, None);
        }
        let first = Self::cell_center_rel(bar_rect.width(), self.count, 0);
        let last = Self::cell_center_rel(bar_rect.width(), self.count, self.count - 1);
        let rel_x = pointer.x - bar_rect.min.x - self.grab_offset;
        let clamped = rel_x.clamp(first, last);
        self.drag_target_x = Some(clamped + rubber_band(rel_x - clamped, 10.0));

        let clamped_p = vec2(
            pointer.x.clamp(bar_rect.min.x, bar_rect.max.x),
            pointer.y.clamp(bar_rect.min.y, bar_rect.max.y),
        );
        self.glow_offset = self.glow_offset.lerp(clamped_p - bar_rect.center(), 0.30);

        let hovered = self.nearest_index(bar_rect, clamped);
        if hovered != self.selected {
            self.selected = hovered;
            return (true, Some(hovered));
        }
        (true, None)
    }

    /// Advances all coupled springs. Returns `true` if still animating.
    pub fn tick(&mut self, bar_rect: Rect, dt: f32) -> bool {
        let rest = Self::rest_size(bar_rect, self.count);
        let lifted = Self::lifted_size(bar_rect, self.count);
        let target = self
            .drag_target_x
            .unwrap_or_else(|| Self::cell_center_rel(bar_rect.width(), self.count, self.selected));

        let follow = if self.dragging {
            Tuning::new(0.11, 0.92)
        } else {
            Tuning::new(0.30, 0.86)
        };
        let flex = ThumbFlex::BLOB.liquid(0.62);
        let f = self.thumb.step(target, follow, self.dragging, rest, lifted, flex, dt);
        self.last_frame = f;

        let mut moving = f.moving;
        moving |= self.press.step(self.dragging as u32 as f32, Tuning::new(0.28, 0.74), dt);
        let glow_tuning = if self.dragging { Tuning::new(0.16, 1.0) } else { Tuning::new(0.48, 1.0) };
        moving |= self.glow.step(self.dragging as u32 as f32, glow_tuning, dt);
        moving
    }

    /// Emits:
    /// - Base swollen Liquid Glass capsule into `base_glass`
    /// - Resting platter + labels + occupied dots into `base_ui`
    /// - Lifted optical `Material::BLOB` droplet into `lens_glass` (Pass 2, ON TOP of labels!)
    #[allow(clippy::too_many_arguments)]
    pub fn emit(
        &self,
        bar_id: u64,
        bar_rect: Rect,
        darkness: f32,
        labels: &[&'static str],
        occupied: &[bool],
        base_glass: &mut Vec<Glass>,
        base_ui: &mut Vec<UiCmd>,
        lens_glass: &mut Vec<Glass>,
    ) {
        let press = self.press.value.max(0.0);
        let sx = 1.0 + 0.038 * press;
        let sy = 1.0 + 0.032 * press;
        let body = if press > 0.001 { bar_rect.scale_from_center(sx, sy) } else { bar_rect };
        let center = body.center();
        let glow_at = center + self.glow_offset;
        let glow_val = self.glow.value.clamp(0.0, 1.0);

        // Pass 1: Base bar Liquid Glass (swells and glows under cursor!).
        let mut bar_g = Glass::new(body, Corner::Capsule, Material::REGULAR)
            .id(bar_id)
            .brightness(0.03 * press);
        if glow_val > 0.005 {
            bar_g = bar_g.glow(glow_at, glow_val * lerp(0.45, 0.22, darkness));
        }
        base_glass.push(bar_g);

        let f = &self.last_frame;
        let lift = f.lift.clamp(0.0, 1.0);
        let to_x = |rel_x: f32| center.x + (rel_x - bar_rect.width() * 0.5) * sx;
        let drop_rect = Rect::from_center_size(vec2(to_x(self.thumb.pos.value), center.y), f.size);
        let drop_corner = Corner::Stretched { base: f.base, power: lerp(2.18, 2.32, lift) };

        // Resting selection platter fades out smoothly as the droplet lifts into pure refractive glass!
        let rest_alpha = (1.0 - lift * 1.45).max(0.0);
        if rest_alpha > 0.01 {
            let platter_col = Color::rgba(1.0, 1.0, 1.0, lerp(0.58, 0.24, darkness) * rest_alpha);
            base_ui.push(UiCmd::Rect {
                rect: drop_rect,
                corner: drop_corner,
                color: platter_col,
                color2: None,
                gradient_dir: Vec2::ZERO,
                stroke: 0.0,
                soft: 0.0,
            });
        }

        // Workspace digits & occupied dots (drawn BEFORE Pass 2 so the lifted glass droplet refracts them!).
        let ink = |a: f32| {
            let v = lerp(0.08, 0.97, darkness);
            Color::rgba(v, v, v, a)
        };
        for i in 0..self.count {
            let rel_x = Self::cell_center_rel(bar_rect.width(), self.count, i);
            let cx = to_x(rel_x);
            let dist = (cx - drop_rect.center().x).abs();
            let inside = 1.0 - smoothstep(f.size.x * 0.30, f.size.x * 0.56, dist);
            let is_sel = i == self.selected;
            let is_occ = occupied.get(i).copied().unwrap_or(false);

            let base_alpha = if is_sel {
                0.98
            } else if is_occ {
                0.78
            } else {
                0.44
            };
            // Labels inside the lifted glass droplet gently magnify & tint with synchronized accent!
            let label_size = 12.5 * (1.0 + 0.14 * lift * inside);
            let acc = vitra_glass::active_accent();
            let label_col = ink(base_alpha).lerp(acc.lerp(Color::WHITE, 0.35), inside * lift * 0.65);

            base_ui.push(UiCmd::Text {
                text: std::borrow::Cow::Borrowed(labels.get(i).copied().unwrap_or("?")),
                pos: vec2(cx, center.y),
                size: label_size,
                color: label_col,
                align: TextAlign::Center,
            });

            if is_occ && !is_sel {
                let dot = Rect::from_min_size(vec2(cx - 2.0, body.max.y - 5.5), vec2(4.0, 4.0));
                base_ui.push(UiCmd::Rect {
                    rect: dot,
                    corner: Corner::Capsule,
                    color: ink(0.70),
                    color2: None,
                    gradient_dir: Vec2::ZERO,
                    stroke: 0.0,
                    soft: 0.0,
                });
            }
        }

        // Pass 2: Real lifted `Material::BLOB` Liquid Glass droplet ON TOP OF the digits!
        if lift > 0.015 {
            let glow_opt = (glow_val > 0.005).then_some((glow_at, glow_val * lerp(0.45, 0.16, darkness)));
            lens_glass.push(workspace_blob_glass(drop_rect, f, darkness, glow_opt));
        }
    }
}

/// Draggable Liquid Glass continuous slider (e.g. PipeWire Volume in the top bar).
///
/// Features a solid resting pill knob that lifts into a crystal-clear `Material::LENS`
/// droplet with area-preserving acceleration stretch and rubber-band edge pull,
/// optically refracting the colored fill track right underneath the thumb!
pub struct LiquidSlider {
    pub value: f32, // 0.0..=1.0
    thumb: LiquidThumb,
    dragging: bool,
    grab_offset: f32,
    overscroll: f32,
    last_frame: ThumbFrame,
}

impl LiquidSlider {
    pub fn new(initial: f32, track_rect: Rect) -> Self {
        let initial = initial.clamp(0.0, 1.0);
        let rest = Self::rest_size();
        let pos = Self::value_to_rel_x(track_rect.width(), initial);
        Self {
            value: initial,
            thumb: LiquidThumb::new(pos),
            dragging: false,
            grab_offset: 0.0,
            overscroll: 0.0,
            last_frame: ThumbFrame {
                size: rest,
                base: rest,
                lift: 0.0,
                bend: 0.0,
                moving: false,
            },
        }
    }

    #[inline]
    pub fn is_dragging(&self) -> bool {
        self.dragging
    }

    fn rest_size() -> Vec2 {
        vec2(22.0, 15.0)
    }

    fn lifted_size() -> Vec2 {
        vec2(32.0, 22.0)
    }

    fn span(track_w: f32) -> (f32, f32) {
        let r = Self::rest_size().x * 0.5;
        (r, (track_w - r).max(r + 1.0))
    }

    fn value_to_rel_x(track_w: f32, v: f32) -> f32 {
        let (x0, x1) = Self::span(track_w);
        x0 + (x1 - x0) * v.clamp(0.0, 1.0)
    }

    pub fn set_value_external(&mut self, v: f32) {
        let v = v.clamp(0.0, 1.0);
        if (v - self.value).abs() > 0.002 {
            self.value = v;
            self.thumb.hop();
        }
    }

    /// Handles left button press/release. Returns `(consumed, Option<new_value>)`.
    pub fn on_button(&mut self, pressed: bool, pointer: Vec2, track_rect: Rect) -> (bool, Option<f32>) {
        if pressed {
            if !track_rect.expand(8.0).contains(pointer) {
                return (false, None);
            }
            self.dragging = true;
            let rel_x = pointer.x - track_rect.min.x;
            let dist = rel_x - self.thumb.pos.value;
            self.grab_offset = if dist.abs() < Self::lifted_size().x * 0.65 { dist } else { 0.0 };
            let changed = self.update_from_pointer(pointer.x, track_rect);
            return (true, changed);
        } else if self.dragging {
            self.dragging = false;
            self.overscroll = 0.0;
            return (true, None);
        }
        (false, None)
    }

    /// Handles pointer drag motion. Returns `(dirty, Option<new_value>)`.
    pub fn on_motion(&mut self, pointer: Vec2, track_rect: Rect) -> (bool, Option<f32>) {
        if !self.dragging {
            return (false, None);
        }
        let changed = self.update_from_pointer(pointer.x, track_rect);
        (true, changed)
    }

    /// Handles scroll wheel over the slider. Returns `Option<new_value>`.
    pub fn on_scroll(&mut self, delta_y: f32, pointer: Vec2, hit_rect: Rect) -> Option<f32> {
        if !hit_rect.contains(pointer) {
            return None;
        }
        let step = if delta_y < 0.0 { 0.05 } else { -0.05 };
        let next = (self.value + step).clamp(0.0, 1.0);
        if (next - self.value).abs() > 0.001 {
            self.value = next;
            self.thumb.hop();
            return Some(next);
        }
        None
    }

    fn update_from_pointer(&mut self, pointer_x: f32, track_rect: Rect) -> Option<f32> {
        let (x0, x1) = Self::span(track_rect.width());
        let x = pointer_x - track_rect.min.x - self.grab_offset;
        self.overscroll = rubber_band(x - x.clamp(x0, x1), 8.0);
        let next = ((x - x0) / (x1 - x0).max(1.0)).clamp(0.0, 1.0);
        if (next - self.value).abs() > 0.004 {
            self.value = next;
            Some(next)
        } else {
            None
        }
    }

    pub fn tick(&mut self, track_rect: Rect, dt: f32) -> bool {
        let rest = Self::rest_size();
        let lifted = Self::lifted_size();
        let target = Self::value_to_rel_x(track_rect.width(), self.value) + self.overscroll;
        let gap = (self.thumb.pos.value - target).abs() / lifted.x;
        let follow = if self.dragging {
            Tuning::new(0.08 + 0.14 * smoothstep(0.4, 1.6, gap), 0.92)
        } else {
            Tuning::new(0.30, 0.82)
        };
        let flex = ThumbFlex::THUMB.liquid(0.60);
        let f = self.thumb.step(target, follow, self.dragging, rest, lifted, flex, dt);
        self.last_frame = f;
        f.moving
    }

    /// Emits track + fill into `base_ui`, and the morphing solid-to-`Material::LENS`
    /// droplet into `lens_glass` (Pass 2, optically refracting the track beneath it!).
    pub fn emit(
        &self,
        track_rect: Rect,
        darkness: f32,
        base_ui: &mut Vec<UiCmd>,
        lens_glass: &mut Vec<Glass>,
    ) {
        let cy = track_rect.center().y;
        let track_h = 5.5;
        let track = Rect::from_center_size(track_rect.center(), vec2(track_rect.width(), track_h));
        let px = track_rect.min.x + self.thumb.pos.value;

        // Track background.
        base_ui.push(UiCmd::Rect {
            rect: track,
            corner: Corner::Capsule,
            color: Color::rgba(
                lerp(0.0, 1.0, darkness),
                lerp(0.0, 1.0, darkness),
                lerp(0.0, 1.0, darkness),
                lerp(0.18, 0.24, darkness),
            ),
            color2: None,
            gradient_dir: Vec2::ZERO,
            stroke: 0.0,
            soft: 0.0,
        });

        // Accent filled track (visible and refracted right through the clear lens while dragging!).
        let fill_max_x = px.clamp(track.min.x + track_h, track.max.x);
        let fill = Rect::from_min_max(track.min, vec2(fill_max_x, track.max.y));
        let acc = vitra_glass::active_accent();
        base_ui.push(UiCmd::Rect {
            rect: fill,
            corner: Corner::Capsule,
            color: acc.alpha(0.95),
            color2: Some(acc.lerp(Color::WHITE, 0.28).alpha(0.98)),
            gradient_dir: vec2(1.0, 0.0),
            stroke: 0.0,
            soft: 0.0,
        });

        let f = &self.last_frame;
        let thumb_rect = Rect::from_center_size(vec2(px, cy), f.size);
        let knob = Color::WHITE;

        // Always render the droplet through Pass 2 while lifted (or crisp solid pill at rest so
        // Pass 2 skips capturing completely when idle = zero extra GPU cost!).
        if f.lift > 0.015 {
            lens_glass.push(slider_thumb_glass(thumb_rect, f, knob, darkness, 0.68));
        } else {
            base_ui.push(UiCmd::Rect {
                rect: thumb_rect,
                corner: Corner::Capsule,
                color: knob.alpha(0.96),
                color2: None,
                gradient_dir: Vec2::ZERO,
                stroke: 0.0,
                soft: 0.0,
            });
        }
    }
}
