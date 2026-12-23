//! Interactive Liquid-Merging Bottom Dock (`smin` fusion + spring hover physics).
//!
//! Displays quick-launch pinned slots (Apps, Terminal, Controls, Lens) alongside
//! live running-window indicators. Hovering causes a liquid glass droplet to
//! emerge and smoothly fuse (`smin`) with the dock capsule under the hovered icon.

use vitra_glass::{
    Color, Corner, Glass, GlassShape, Material, Rect, Spring, TextAlign, Tuning, UiCmd, Vec2, lerp,
    vec2,
};

pub const DOCK_GLASS_ID: u64 = 13;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DockAction {
    ToggleLauncher,
    SpawnTerminal,
    ToggleControlCenter,
    ToggleLensCard,
}

struct DockItem {
    badge: &'static str,
    label: &'static str,
    color: Color,
    action: DockAction,
}

const PINNED: [DockItem; 4] = [
    DockItem {
        badge: "A",
        label: "Apps",
        color: Color::rgba(0.26, 0.62, 1.0, 1.0),
        action: DockAction::ToggleLauncher,
    },
    DockItem {
        badge: ">_",
        label: "Term",
        color: Color::rgba(0.18, 0.76, 0.56, 1.0),
        action: DockAction::SpawnTerminal,
    },
    DockItem {
        badge: "CC",
        label: "Ctrl",
        color: Color::rgba(0.58, 0.42, 0.96, 1.0),
        action: DockAction::ToggleControlCenter,
    },
    DockItem {
        badge: "LG",
        label: "Lens",
        color: Color::rgba(0.95, 0.52, 0.28, 1.0),
        action: DockAction::ToggleLensCard,
    },
];

pub struct LiquidDock {
    hovered_idx: Option<usize>,
    drop_x: Spring,
    drop_x_target: f32,
    drop_y: Spring,
    drop_y_target: f32,
    drop_scale: Spring,
    drop_scale_target: f32,
}

impl LiquidDock {
    pub fn new(output_w: f32) -> Self {
        Self {
            hovered_idx: None,
            drop_x: Spring::new(output_w * 0.5),
            drop_x_target: output_w * 0.5,
            drop_y: Spring::new(0.0),
            drop_y_target: 0.0,
            drop_scale: Spring::new(0.0),
            drop_scale_target: 0.0,
        }
    }

    pub fn dock_rect(output_w: f32, output_h: f32) -> Rect {
        let item_pitch = 56.0;
        let w = PINNED.len() as f32 * item_pitch + 24.0;
        let h = 52.0;
        Rect::from_min_size(vec2((output_w - w) * 0.5, output_h - h - 12.0), vec2(w, h))
    }

    fn item_center(dock: Rect, idx: usize) -> Vec2 {
        let pitch = 56.0;
        let start_x = dock.min.x + 12.0 + pitch * 0.5;
        vec2(start_x + idx as f32 * pitch, dock.center().y)
    }

    pub fn on_motion(&mut self, pos: Vec2, output_w: f32, output_h: f32) -> bool {
        let dock = Self::dock_rect(output_w, output_h);
        if dock.expand(24.0).contains(pos) {
            let mut best = None;
            for i in 0..PINNED.len() {
                let c = Self::item_center(dock, i);
                if (pos.x - c.x).abs() < 28.0 {
                    best = Some((i, c.x));
                    break;
                }
            }
            let (idx, target_x) = match best {
                Some((i, cx)) => (Some(i), cx),
                None => (None, pos.x.clamp(dock.min.x + 28.0, dock.max.x - 28.0)),
            };
            self.hovered_idx = idx;
            self.drop_x_target = target_x;
            self.drop_y_target = -14.0;
            self.drop_scale_target = 1.0;
            return true;
        } else if self.drop_scale_target > 0.001 || self.hovered_idx.is_some() {
            self.hovered_idx = None;
            self.drop_y_target = 0.0;
            self.drop_scale_target = 0.0;
            return true;
        }
        false
    }

    pub fn on_click(&self, pos: Vec2, output_w: f32, output_h: f32) -> Option<DockAction> {
        let dock = Self::dock_rect(output_w, output_h);
        if !dock.expand(6.0).contains(pos) {
            return None;
        }
        for (i, item) in PINNED.iter().enumerate() {
            let c = Self::item_center(dock, i);
            if Rect::from_center_size(c, vec2(46.0, 46.0)).contains(pos) {
                return Some(item.action);
            }
        }
        None
    }

    pub fn tick(&mut self, dt: f32) -> bool {
        let mut active = false;
        active |= self.drop_x.step_within(self.drop_x_target, Tuning::new(0.24, 0.82), dt, 0.05);
        active |= self.drop_y.step_within(self.drop_y_target, Tuning::PRESS, dt, 0.02);
        active |= self.drop_scale.step(self.drop_scale_target, Tuning::PRESS, dt);
        active
    }

    #[allow(clippy::too_many_arguments)]
    pub fn emit(
        &self,
        output_w: f32,
        output_h: f32,
        darkness: f32,
        active_windows: usize,
        launcher_open: bool,
        cc_open: bool,
        lens_open: bool,
        base_glass: &mut Vec<Glass>,
        base_ui: &mut Vec<UiCmd>,
    ) {
        let dock = Self::dock_rect(output_w, output_h);

        // Liquid-merging (`smin`) dock capsule + emerging hover droplet.
        let mut shapes = vec![GlassShape::new(dock, Corner::Capsule)];
        if self.drop_scale.value > 0.03 {
            let s = self.drop_scale.value;
            let drop_r = Rect::from_center_size(
                vec2(self.drop_x.value, dock.min.y + 10.0 + self.drop_y.value),
                vec2(46.0 * s, 38.0 * s),
            );
            shapes.push(
                GlassShape::new(drop_r, Corner::Capsule)
                    .tint(Some(Color::rgba(0.45, 0.80, 1.0, 0.16 * s))),
            );
        }
        base_glass.push(
            Glass::group(shapes, Material::REGULAR)
                .id(DOCK_GLASS_ID)
                .fuse(20.0),
        );

        let ink = |a: f32| {
            let v = lerp(0.08, 0.97, darkness);
            Color::rgba(v, v, v, a)
        };

        for (i, item) in PINNED.iter().enumerate() {
            let hovered = self.hovered_idx == Some(i);
            let lift_y = if hovered { -4.0 * self.drop_scale.value } else { 0.0 };
            let sz = if hovered { 38.0 } else { 34.0 };
            let c = Self::item_center(dock, i) + vec2(0.0, lift_y);
            let icon_r = Rect::from_center_size(c, vec2(sz, sz));

            let is_active = match item.action {
                DockAction::ToggleLauncher => launcher_open,
                DockAction::SpawnTerminal => active_windows > 0,
                DockAction::ToggleControlCenter => cc_open,
                DockAction::ToggleLensCard => lens_open,
            };

            base_ui.push(UiCmd::Rect {
                rect: icon_r,
                corner: Corner::Radius(11.0),
                color: item.color.alpha(if hovered { 0.92 } else { 0.72 }),
                color2: Some(item.color.lerp(Color::WHITE, 0.25).alpha(if hovered { 0.95 } else { 0.78 })),
                gradient_dir: vec2(0.0, 1.0),
                stroke: 0.0,
                soft: 0.0,
            });
            base_ui.push(UiCmd::Text {
                text: item.badge.into(),
                pos: icon_r.center(),
                size: 12.5,
                color: Color::rgba(1.0, 1.0, 1.0, 0.96),
                align: TextAlign::Center,
            });

            // Small glowing indicator dot below active apps/overlays.
            if is_active {
                let dot = Rect::from_center_size(vec2(c.x, dock.max.y - 4.5), vec2(4.0, 4.0));
                base_ui.push(UiCmd::Rect {
                    rect: dot,
                    corner: Corner::Capsule,
                    color: ink(0.90),
                    color2: None,
                    gradient_dir: Vec2::ZERO,
                    stroke: 0.0,
                    soft: 0.0,
                });
            }

            // Floating tooltip label above hovered icon.
            if hovered && self.drop_scale.value > 0.3 {
                base_ui.push(UiCmd::Text {
                    text: item.label.into(),
                    pos: vec2(c.x, dock.min.y - 12.0),
                    size: 11.0,
                    color: Color::rgba(1.0, 1.0, 1.0, 0.92 * self.drop_scale.value),
                    align: TextAlign::Center,
                });
            }
        }
    }
}
