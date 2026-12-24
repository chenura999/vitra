//! Lightweight geometry and color primitives for `vitra-glass`.

/// Linear interpolation between `a` and `b`.
#[inline]
pub fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// Smooth Hermite interpolation between `edge0` and `edge1`.
#[inline]
pub fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// 2D vector in logical points or physical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec2 {
    pub x: f32,
    pub y: f32,
}

#[inline]
pub const fn vec2(x: f32, y: f32) -> Vec2 {
    Vec2 { x, y }
}

impl Vec2 {
    pub const ZERO: Self = Self { x: 0.0, y: 0.0 };

    #[inline]
    pub const fn splat(v: f32) -> Self {
        Self { x: v, y: v }
    }

    #[inline]
    pub fn min(self, o: Self) -> Self {
        Self { x: self.x.min(o.x), y: self.y.min(o.y) }
    }

    #[inline]
    pub fn max(self, o: Self) -> Self {
        Self { x: self.x.max(o.x), y: self.y.max(o.y) }
    }

    #[inline]
    pub fn lerp(self, o: Self, t: f32) -> Self {
        Self { x: lerp(self.x, o.x, t), y: lerp(self.y, o.y, t) }
    }

    #[inline]
    pub fn length(self) -> f32 {
        (self.x * self.x + self.y * self.y).sqrt()
    }

    #[inline]
    pub fn normalized(self) -> Self {
        let len = self.length();
        if len > 1e-6 { Self { x: self.x / len, y: self.y / len } } else { Self { x: 0.0, y: -1.0 } }
    }
}

impl std::ops::Add for Vec2 {
    type Output = Self;
    #[inline]
    fn add(self, o: Self) -> Self {
        Self { x: self.x + o.x, y: self.y + o.y }
    }
}

impl std::ops::Sub for Vec2 {
    type Output = Self;
    #[inline]
    fn sub(self, o: Self) -> Self {
        Self { x: self.x - o.x, y: self.y - o.y }
    }
}

impl std::ops::Mul<f32> for Vec2 {
    type Output = Self;
    #[inline]
    fn mul(self, s: f32) -> Self {
        Self { x: self.x * s, y: self.y * s }
    }
}

impl std::ops::Neg for Vec2 {
    type Output = Self;
    #[inline]
    fn neg(self) -> Self {
        Self { x: -self.x, y: -self.y }
    }
}

/// Axis-aligned rectangle in logical points (origin top-left, Y down).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub min: Vec2,
    pub max: Vec2,
}

impl Rect {
    pub const NOTHING: Self = Self {
        min: Vec2 { x: f32::INFINITY, y: f32::INFINITY },
        max: Vec2 { x: f32::NEG_INFINITY, y: f32::NEG_INFINITY },
    };

    #[inline]
    pub const fn from_min_size(min: Vec2, size: Vec2) -> Self {
        Self { min, max: Vec2 { x: min.x + size.x, y: min.y + size.y } }
    }

    #[inline]
    pub const fn from_min_max(min: Vec2, max: Vec2) -> Self {
        Self { min, max }
    }

    #[inline]
    pub fn from_center_size(center: Vec2, size: Vec2) -> Self {
        let half = size * 0.5;
        Self { min: center - half, max: center + half }
    }

    #[inline]
    pub fn scale_from_center(self, sx: f32, sy: f32) -> Self {
        let sz = self.size();
        Self::from_center_size(self.center(), vec2(sz.x * sx, sz.y * sy))
    }

    #[inline]
    pub fn snap(self, ppp: f32) -> Self {
        let s = |v: f32| (v * ppp).round() / ppp;
        Self {
            min: vec2(s(self.min.x), s(self.min.y)),
            max: vec2(s(self.max.x), s(self.max.y)),
        }
    }

    #[inline]
    pub fn width(self) -> f32 {
        (self.max.x - self.min.x).max(0.0)
    }

    #[inline]
    pub fn height(self) -> f32 {
        (self.max.y - self.min.y).max(0.0)
    }

    #[inline]
    pub fn size(self) -> Vec2 {
        Vec2 { x: self.width(), y: self.height() }
    }

    #[inline]
    pub fn center(self) -> Vec2 {
        Vec2 { x: (self.min.x + self.max.x) * 0.5, y: (self.min.y + self.max.y) * 0.5 }
    }

    #[inline]
    pub fn expand(self, amount: f32) -> Self {
        Self {
            min: Vec2 { x: self.min.x - amount, y: self.min.y - amount },
            max: Vec2 { x: self.max.x + amount, y: self.max.y + amount },
        }
    }

    #[inline]
    pub fn union(self, o: Self) -> Self {
        Self { min: self.min.min(o.min), max: self.max.max(o.max) }
    }

    #[inline]
    pub fn contains(self, p: Vec2) -> bool {
        p.x >= self.min.x && p.x <= self.max.x && p.y >= self.min.y && p.y <= self.max.y
    }
}

/// Linear/sRGB RGBA color in `0.0..=1.0`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Color {
    pub const TRANSPARENT: Self = Self { r: 0.0, g: 0.0, b: 0.0, a: 0.0 };
    pub const WHITE: Self = Self { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };
    pub const BLACK: Self = Self { r: 0.0, g: 0.0, b: 0.0, a: 1.0 };

    #[inline]
    pub const fn rgba(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self { r, g, b, a }
    }

    #[inline]
    pub const fn rgb(r: f32, g: f32, b: f32) -> Self {
        Self { r, g, b, a: 1.0 }
    }

    #[inline]
    pub const fn gray(v: f32) -> Self {
        Self { r: v, g: v, b: v, a: 1.0 }
    }

    #[inline]
    pub const fn alpha(self, a: f32) -> Self {
        Self { a, ..self }
    }

    #[inline]
    pub fn fade(self, factor: f32) -> Self {
        Self { a: self.a * factor, ..self }
    }

    #[inline]
    pub fn lerp(self, o: Self, t: f32) -> Self {
        Self {
            r: lerp(self.r, o.r, t),
            g: lerp(self.g, o.g, t),
            b: lerp(self.b, o.b, t),
            a: lerp(self.a, o.a, t),
        }
    }

    #[inline]
    pub const fn to_array(self) -> [f32; 4] {
        [self.r, self.g, self.b, self.a]
    }
}
