//! Exact analytic spring physics and area-preserving Liquid Glass droplet mechanics.
//!
//! Adapted from `MasterKPG/rust-glass` (`animation.rs`, `widgets/thumb.rs`, `widgets/press.rs`,
//! MIT / Apache-2.0, Copyright 2026 Mohammad Amara) for frame-rate independent,
//! zero-idle-CPU liquid UI physics in Vitra.

use crate::material::{Corner, Glass, Material};
use crate::math::{Color, Rect, Vec2, lerp, vec2};

/// Precision in logical points below which motion is sub-pixel invisible and stops.
pub const POINTS_PRECISION: f32 = 0.01;

/// SwiftUI-style damped harmonic oscillator tuning.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tuning {
    /// Period of the undamped spring in seconds (smaller = snappier).
    pub response: f32,
    /// Damping ratio (`1.0` = critically damped, `< 1.0` = bouncy/underdamped).
    pub damping: f32,
}

impl Tuning {
    #[inline]
    pub const fn new(response: f32, damping: f32) -> Self {
        Self { response, damping }
    }
    /// Fast critically-damped snap (opacity, color, hover).
    pub const SNAP: Tuning = Tuning::new(0.22, 1.0);
    /// Smooth default for positions and sizes.
    pub const SMOOTH: Tuning = Tuning::new(0.38, 0.86);
    /// Lifts, presses, and elastic stretches.
    pub const PRESS: Tuning = Tuning::new(0.36, 0.62);
    /// Playful wobble for liquid drops and overlays.
    pub const BOUNCY: Tuning = Tuning::new(0.48, 0.68);
}

/// Exact closed-form 1D damped harmonic oscillator.
///
/// Frame-rate independent (identical at 60Hz, 120Hz, 144Hz, 240Hz) and uses the
/// exact oscillation envelope to halt the moment remaining motion is invisible,
/// allowing the compositor to drop to 0% idle CPU.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Spring {
    pub value: f32,
    pub velocity: f32,
    started: bool,
}

impl Spring {
    pub const PRECISION: f32 = 0.002;

    #[inline]
    pub const fn new(value: f32) -> Self {
        Self { value, velocity: 0.0, started: true }
    }

    #[inline]
    pub fn set(&mut self, value: f32) {
        *self = Self::new(value);
    }

    /// Advances toward `target` by `dt` seconds. Returns `true` while still moving.
    #[inline]
    pub fn step(&mut self, target: f32, tuning: Tuning, dt: f32) -> bool {
        self.step_within(target, tuning, dt, Self::PRECISION)
    }

    /// Advances toward `target` and stops once the future envelope stays within `precision`.
    pub fn step_within(&mut self, target: f32, tuning: Tuning, dt: f32, precision: f32) -> bool {
        if !self.started {
            *self = Self::new(target);
            return false;
        }
        let dt = dt.clamp(0.0, 0.1);
        let w = std::f32::consts::TAU / tuning.response.max(0.01);
        let z = tuning.damping.clamp(0.05, 1.0);
        let x0 = self.value - target;
        let v0 = self.velocity;
        let (x, v, reach) = if z > 0.999 {
            let c = v0 + w * x0;
            let e = (-w * dt).exp();
            let (x, v) = ((x0 + c * dt) * e, (v0 - w * c * dt) * e);
            (x, v, x.abs() + (v + w * x).abs() / (std::f32::consts::E * w))
        } else {
            let wd = w * (1.0 - z * z).sqrt();
            let e = (-z * w * dt).exp();
            let (s, c) = (wd * dt).sin_cos();
            let b = (v0 + z * w * x0) / wd;
            let (x, v) = (e * (x0 * c + b * s), e * (v0 * c - (z * w * b + wd * x0) * s));
            (x, v, x.hypot((v + z * w * x) / wd))
        };
        self.value = target + x;
        self.velocity = v;
        if reach < precision {
            self.value = target;
            self.velocity = 0.0;
            return false;
        }
        true
    }
}

/// Coupled 2D spring.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Spring2d {
    pub x: Spring,
    pub y: Spring,
}

impl Spring2d {
    pub const fn new(v: Vec2) -> Self {
        Self { x: Spring::new(v.x), y: Spring::new(v.y) }
    }

    #[inline]
    pub fn value(&self) -> Vec2 {
        vec2(self.x.value, self.y.value)
    }

    #[inline]
    pub fn step_within(&mut self, target: Vec2, tuning: Tuning, dt: f32, precision: f32) -> bool {
        self.x.step_within(target.x, tuning, dt, precision)
            | self.y.step_within(target.y, tuning, dt, precision)
    }
}

/// Rectangle whose center and size animate on independent springs.
#[derive(Clone, Copy, Debug, Default)]
pub struct SpringRect {
    pub center: Spring2d,
    pub size: Spring2d,
}

impl SpringRect {
    pub fn new(r: Rect) -> Self {
        Self { center: Spring2d::new(r.center()), size: Spring2d::new(r.size()) }
    }

    pub fn step(&mut self, target: Rect, center: Tuning, size: Tuning, dt: f32) -> bool {
        self.center.step_within(target.center(), center, dt, POINTS_PRECISION)
            | self.size.step_within(target.size(), size, dt, POINTS_PRECISION)
    }

    pub fn rect(&self) -> Rect {
        Rect::from_center_size(self.center.value(), self.size.value().max(Vec2::splat(1.0)))
    }
}

/// Elastic rubber-band overscroll (approaches `limit` asymptotically, never exceeds it).
#[inline]
pub fn rubber_band(distance: f32, limit: f32) -> f32 {
    if limit <= 0.0 || distance == 0.0 {
        return 0.0;
    }
    let a = distance.abs() * 0.55;
    distance.signum() * (1.0 - 1.0 / (a / limit + 1.0)) * limit
}

/// How a liquid droplet deforms under acceleration.
#[derive(Clone, Copy, Debug)]
pub struct ThumbFlex {
    /// Spring chasing velocity (its own derivative is the smoothed acceleration).
    pub chase: Tuning,
    /// Maximum relative height/width deformation.
    pub amount: f32,
    /// Acceleration scale (in 1000 pt/s^2) reaching ~75% of max stretch.
    pub at: f32,
    /// Width exponent (`1.0` strictly conserves area `w * h`).
    pub width: f32,
    /// Tuning for sinking back into the resting knob once home.
    pub settle: Tuning,
}

impl ThumbFlex {
    /// Slider / segmented droplet preset fitted to Apple iOS 26 reference footage.
    pub const THUMB: ThumbFlex = ThumbFlex {
        chase: Tuning::new(0.628, 0.5),
        amount: 0.159,
        at: 2.4,
        width: 1.0,
        settle: Tuning::new(0.36, 0.76),
    };

    /// Floating bar blob preset: stretches wide on travel and settles crisply.
    pub const BLOB: ThumbFlex = ThumbFlex {
        chase: Tuning::new(0.42, 0.90),
        amount: 0.175,
        at: 2.2,
        width: 1.0,
        settle: Tuning::new(0.22, 0.92),
    };

    /// Scales deformation & jelly wobble by `liquidity` (`0.0` rigid .. `0.5` default .. `1.0` very liquid).
    pub fn liquid(self, liquidity: f32) -> ThumbFlex {
        let l = liquidity.clamp(0.0, 1.0);
        let (amount, response, damping) = if l <= 0.5 {
            let t = l / 0.5;
            (self.amount * t, lerp(0.25, self.chase.response, t), lerp(1.0, self.chase.damping, t))
        } else {
            let t = (l - 0.5) / 0.5;
            (
                self.amount * (1.0 + 0.6 * t),
                self.chase.response * (1.0 + 1.4 * t),
                self.chase.damping * (1.0 - 0.35 * t),
            )
        };
        ThumbFlex { chase: Tuning::new(response, damping), amount, ..self }
    }
}

/// Output of one physics tick of [`LiquidThumb`].
#[derive(Clone, Copy, Debug)]
pub struct ThumbFrame {
    /// Area-conserving stretched/squished size for this frame.
    pub size: Vec2,
    /// Unstretched size between `rest` and `lifted` (used for `Corner::Stretched`).
    pub base: Vec2,
    /// Current lift (`0.0` = resting, `1.0` = raised clear lens).
    pub lift: f32,
    /// Specular highlight tilt in radians driven by travel velocity.
    pub bend: f32,
    /// True if any spring is still moving (compositor should render next frame).
    pub moving: bool,
}

/// Reusable 3-spring Liquid Glass droplet physics engine for sliders,
/// segmented workspace switchers, switches, and floating bars.
#[derive(Clone, Copy, Debug, Default)]
pub struct LiquidThumb {
    pub pos: Spring,
    pub lift: Spring,
    chase: Spring,
}

impl LiquidThumb {
    pub fn new(initial_pos: f32) -> Self {
        Self {
            pos: Spring::new(initial_pos),
            lift: Spring::new(0.0),
            chase: Spring::new(0.0),
        }
    }

    /// Triggers a brief hop into optical lens mode when switching via tap or keyboard.
    pub fn hop(&mut self) {
        if self.lift.value < 0.34 {
            self.lift.value = 0.34;
        }
    }

    /// Steps position, lift, and acceleration-driven area-preserving deformation.
    #[allow(clippy::too_many_arguments)]
    pub fn step(
        &mut self,
        target: f32,
        follow: Tuning,
        raised: bool,
        rest: Vec2,
        lifted: Vec2,
        flex: ThumbFlex,
        dt: f32,
    ) -> ThumbFrame {
        let mut moving = self.pos.step_within(target, follow, dt, POINTS_PRECISION);
        // Stay lifted until nearly settled at target.
        let far = (self.pos.value - target).abs() > rest.x * 0.16;
        let up = raised || (far && self.lift.value > 0.25);
        let lift_tuning = if up { Tuning::new(0.26, 0.72) } else { flex.settle };
        moving |= self.lift.step(up as u32 as f32, lift_tuning, dt);

        let lift = self.lift.value.max(0.0);
        let base = rest.lerp(lifted, lift);

        // Chase spring tracks velocity; its own velocity is smoothed acceleration.
        let stretch_scale = base.x.max(base.y) * flex.amount / (flex.at * 1000.0) * (0.2 + 0.8 * lift.min(1.0));
        let rate = std::f32::consts::TAU / flex.chase.response.max(0.01);
        let precision = POINTS_PRECISION / (stretch_scale * rate).max(1e-6);
        moving |= self.chase.step_within(self.pos.velocity, flex.chase, dt, precision);

        let u = self.chase.velocity / 1000.0;
        let s = flex.amount * (u / flex.at).tanh();
        let w = 1.0 + s * (0.2 + 0.8 * lift.min(1.0));
        let size = vec2(base.x * w.powf(flex.width), base.y / w);

        ThumbFrame {
            size,
            base,
            lift,
            bend: (self.pos.velocity / 1600.0).clamp(-0.35, 0.35),
            moving,
        }
    }
}

/// Builds the refractive [`Glass`] of a slider knob that turns from a solid knob
/// at rest into a crystal-clear optical [`Material::LENS`] droplet while held.
pub fn slider_thumb_glass(rect: Rect, f: &ThumbFrame, knob: Color, darkness: f32, scale: f32) -> Glass {
    let lens = Material::LENS.scaled(scale);
    let mut rest = lens;
    rest.refraction = 0.0;
    rest.outer_refraction = 0.0;
    rest.dispersion = 0.0;
    rest.blur = 7.0;
    rest.inner_glow = 0.0;
    rest.inner_shadow = 0.0;
    rest.dark_edge = 0.0;
    rest.rim = 1.0;
    rest.rim_base = 0.30;
    rest.rim_width = 0.6 * scale.max(1.0).sqrt();
    rest.light_spill = 0.0;
    rest.shadow = 0.16;
    rest.shadow_radius = 9.0 * scale;
    rest.shadow_y = 2.5 * scale;
    rest.shadow_tint = 0.0;
    rest.tint = Some(knob);
    rest.tint_follow = 0.0;

    let t = f.lift.clamp(0.0, 1.0);
    let mut m = rest.lerp(&lens, t);
    // Knob clears early during lift so the track inside refracts immediately.
    m.tint = Some(knob.fade((1.0 - t * 1.4).max(0.0).powf(1.2)));
    m.tint_follow = 0.0;
    m.blur = lerp(7.0, lens.blur, (t * 1.1).min(1.0));

    let corner = Corner::Stretched { base: f.base, power: lerp(2.08, 2.25, t) };
    let mut g = Glass::new(rect, corner, m);
    g.light_bend = f.bend;
    g.darkness = darkness;
    g
}

/// Builds the clear refractive [`Material::BLOB`] droplet used by draggable
/// segmented workspace switchers & floating bars (refracts labels underneath!).
pub fn workspace_blob_glass(
    rect: Rect,
    f: &ThumbFrame,
    darkness: f32,
    glow: Option<(Vec2, f32)>,
) -> Glass {
    let t = f.lift.clamp(0.0, 1.0);
    let corner = Corner::Stretched { base: f.base, power: lerp(2.18, 2.32, t) };
    let mut m = Material::BLOB.scaled(0.82);
    // Tuned for crisp legibility over compact 32pt top-bar workspace digits.
    m.refraction = 18.0;
    m.depth = 9.0;
    m.pinch = 4.5;
    m.pinch_width = 18.0;
    m.dispersion = 0.72;
    m.corner_dispersion = 0.28;
    m.rim = 0.85;
    m.rim_width = 0.75;
    m.shadow = 0.16;
    m.shadow_radius = 12.0;
    m.shadow_y = 5.0;
    let mut g = Glass::new(rect, corner, m).presence(t).darkness(darkness);
    g.light_bend = f.bend;
    if let Some((pos, strength)) = glow {
        g = g.glow(pos, strength);
    }
    g
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn analytic_spring_is_framerate_independent_and_stops() {
        let run = |dt: f32, n: usize| {
            let mut s = Spring::new(0.0);
            for _ in 0..n {
                s.step(1.0, Tuning::PRESS, dt);
            }
            s.value
        };
        assert!((run(1.0 / 60.0, 12) - run(1.0 / 240.0, 48)).abs() < 1e-3);

        let mut s = Spring::new(0.0);
        let mut frames = 0;
        while s.step(1.0, Tuning::SMOOTH, 1.0 / 60.0) {
            frames += 1;
        }
        assert!(frames < 120);
        assert_eq!(s.value, 1.0);
    }

    #[test]
    fn liquid_thumb_conserves_area_during_motion() {
        let mut thumb = LiquidThumb::new(100.0);
        let rest = vec2(32.0, 24.0);
        let lifted = vec2(44.0, 34.0);
        let target_area = lifted.x * lifted.y;

        for i in 0..120 {
            let t = i as f32 / 60.0;
            let x = 100.0 + 90.0 * (t * 6.0).sin();
            let f = thumb.step(x, Tuning::new(0.11, 0.92), true, rest, lifted, ThumbFlex::BLOB, 1.0 / 60.0);
            if i > 45 {
                assert!((f.size.x * f.size.y / target_area - 1.0).abs() < 0.02, "{:?}", f.size);
            }
        }
    }

    #[test]
    fn rubber_band_bounded() {
        for d in [-1e4, -50.0, 0.0, 12.0, 1e4] {
            assert!(rubber_band(d, 10.0).abs() <= 10.0);
        }
    }
}
