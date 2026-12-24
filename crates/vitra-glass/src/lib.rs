//! # `vitra-glass`
//!
//! Native OpenGL ES 3.2 Liquid Glass optical renderer, exact spring/droplet
//! physics, and single-draw-call GPU UI renderer for Rust Wayland compositors.

pub mod components;
pub mod icons;
pub mod material;
pub mod math;
pub mod physics;
pub mod renderer;
pub mod shaders;
pub mod ui_renderer;

pub use components::{
    ButtonKind, LiquidButton, LiquidDialog, LiquidMenu, LiquidOsd, LiquidScrollArea,
    LiquidTextEdit, LiquidToggle, MenuEntry, PressEffect, PressFrame,
};
pub use material::{
    AnimationStyle, Corner, Glass, GlassShape, GlassTheme, Material, Quality, active_accent,
    active_animation_style, active_corner_radius, concentric_radius, set_active_theme_tokens,
};
pub use math::{Color, Rect, Vec2, lerp, smoothstep, vec2};
pub use physics::{
    LiquidThumb, POINTS_PRECISION, Spring, Spring2d, SpringRect, ThumbFlex, ThumbFrame, Tuning,
    rubber_band, slider_thumb_glass, workspace_blob_glass,
};
pub use renderer::{FrameStats, GlStateGuard, GlassRenderer};
pub use ui_renderer::{TextAlign, UiCmd, UiRenderer};
