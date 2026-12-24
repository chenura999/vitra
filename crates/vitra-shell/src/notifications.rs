//! Native Liquid Glass Notification Toast Stack (`org.freedesktop.Notifications`).
//!
//! Renders spring-animated `Material::THICK` floating notification cards in the
//! top-right corner with optical thickening entrance, smooth stack reflow,
//! click-to-dismiss, and event-driven expiry (0% idle CPU when empty).

use std::time::{Duration, Instant};

use vitra_glass::{
    Color, Corner, Glass, Material, Rect, Spring, TextAlign, Tuning, UiCmd, Vec2, lerp, vec2,
};

pub const NOTIF_BASE_GLASS_ID: u64 = 100;
const TOAST_W: f32 = 340.0;
const TOAST_H: f32 = 72.0;
const TOAST_GAP: f32 = 10.0;
const MAX_VISIBLE: usize = 4;

/// Incoming notification payload (from D-Bus `Notify` or local demo trigger).
#[derive(Clone, Debug)]
pub struct IncomingNotification {
    pub id: u32,
    pub app_name: String,
    pub app_icon: String,
    pub summary: String,
    pub body: String,
    pub timeout_ms: i32,
}

struct Toast {
    id: u32,
    app_name: String,
    app_icon: String,
    summary: String,
    body: String,
    created: Instant,
    duration: Duration,
    presence: Spring,
    y: Spring,
    dismissing: bool,
}

pub struct NotificationCenter {
    toasts: Vec<Toast>,
    demo_counter: u32,
}

impl Default for NotificationCenter {
    fn default() -> Self {
        Self::new()
    }
}

impl NotificationCenter {
    pub fn new() -> Self {
        Self {
            toasts: Vec::with_capacity(MAX_VISIBLE + 2),
            demo_counter: 1,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.toasts.is_empty()
    }

    /// Pushes or replaces a notification by `id`.
    pub fn push(&mut self, n: IncomingNotification) {
        let dur = if n.timeout_ms <= 0 {
            Duration::from_secs(5)
        } else {
            Duration::from_millis((n.timeout_ms as u64).clamp(1500, 15_000))
        };

        if let Some(existing) = self.toasts.iter_mut().find(|t| t.id == n.id && !t.dismissing) {
            existing.app_name = n.app_name;
            existing.app_icon = n.app_icon;
            existing.summary = n.summary;
            existing.body = n.body;
            existing.created = Instant::now();
            existing.duration = dur;
            return;
        }

        // Slide new toast in slightly from above top slot.
        let start_y = 32.0;
        self.toasts.insert(
            0,
            Toast {
                id: n.id,
                app_name: n.app_name,
                app_icon: n.app_icon,
                summary: n.summary,
                body: n.body,
                created: Instant::now(),
                duration: dur,
                presence: Spring::new(0.0),
                y: Spring::new(start_y),
                dismissing: false,
            },
        );

        // Trim overflow gracefully.
        for (i, t) in self.toasts.iter_mut().enumerate() {
            if i >= MAX_VISIBLE {
                t.dismissing = true;
            }
        }
    }

    /// Dismisses a notification by `id` (e.g. from D-Bus `CloseNotification`).
    pub fn close_by_id(&mut self, id: u32) -> bool {
        if let Some(t) = self.toasts.iter_mut().find(|t| t.id == id) {
            t.dismissing = true;
            return true;
        }
        false
    }

    /// Pushes a rich built-in test notification (`Mod + N`) so Liquid Glass
    /// stacking & refraction can be tested anytime even nested inside Hyprland.
    pub fn push_demo(&mut self) {
        let samples = [
            ("Vitra Shell", "Liquid Glass Ready", "D-Bus notifications active · click to dismiss"),
            ("PipeWire Audio", "Output Switched", "NVIDIA HDMI / Analog Stereo synchronized"),
            ("Calendar", "Design Review in 10m", "Vitra Phase 3 optical shader check-in"),
            ("System", "GPU Frame Budget OK", "0.4 ms glass pass · 0% idle CPU verified"),
        ];
        let (app, sum, body) = samples[(self.demo_counter as usize) % samples.len()];
        let id = 900_000 + self.demo_counter;
        self.demo_counter += 1;
        self.push(IncomingNotification {
            id,
            app_name: app.into(),
            app_icon: String::new(),
            summary: sum.into(),
            body: body.into(),
            timeout_ms: 5500,
        });
    }

    /// Returns how long until the next active toast expires (for zero-polling `calloop` sleep).
    pub fn next_expiry_duration(&self) -> Option<Duration> {
        let now = Instant::now();
        self.toasts
            .iter()
            .filter(|t| !t.dismissing)
            .map(|t| t.duration.saturating_sub(now.saturating_duration_since(t.created)))
            .min()
    }

    /// Advances toast springs and expires elapsed toasts. Returns `true` while animating.
    pub fn tick(&mut self, start_y: f32, dt: f32) -> bool {
        let now = Instant::now();
        let mut animating = false;
        let mut active_slot = 0usize;

        for t in &mut self.toasts {
            if !t.dismissing && now.saturating_duration_since(t.created) >= t.duration {
                t.dismissing = true;
            }
            let target_p = if t.dismissing { 0.0 } else { 1.0 };
            let p_tuning = if t.dismissing { Tuning::SNAP } else { Tuning::new(0.28, 0.78) };
            animating |= t.presence.step(target_p, p_tuning, dt);

            let target_y = start_y + active_slot as f32 * (TOAST_H + TOAST_GAP);
            if !t.dismissing {
                active_slot += 1;
            }
            animating |= t.y.step_within(target_y, Tuning::SMOOTH, dt, 0.05);
        }

        self.toasts.retain(|t| !(t.dismissing && t.presence.value < 0.01));
        animating
    }

    /// Click to dismiss any visible toast. Returns `Some(dismissed_id)`.
    pub fn on_click(&mut self, pos: Vec2, output_w: f32) -> Option<u32> {
        let x = output_w - TOAST_W - 14.0;
        for t in &mut self.toasts {
            if t.dismissing {
                continue;
            }
            let r = Rect::from_min_size(vec2(x, t.y.value), vec2(TOAST_W, TOAST_H));
            if r.contains(pos) {
                t.dismissing = true;
                return Some(t.id);
            }
        }
        None
    }

    pub fn emit(
        &self,
        output_w: f32,
        darkness: f32,
        base_glass: &mut Vec<Glass>,
        base_ui: &mut Vec<UiCmd>,
    ) {
        if self.toasts.is_empty() {
            return;
        }
        let now = Instant::now();
        let x = output_w - TOAST_W - 14.0;

        for (slot, t) in self.toasts.iter().enumerate() {
            let p = t.presence.value.clamp(0.0, 1.0);
            if p <= 0.01 {
                continue;
            }
            let raw_r = Rect::from_min_size(vec2(x, t.y.value), vec2(TOAST_W, TOAST_H));
            let scale = lerp(0.92, 1.0, p);
            let r = raw_r.scale_from_center(scale, scale);

            let toast_r = vitra_glass::active_corner_radius().clamp(8.0, 24.0);
            base_glass.push(
                Glass::new(r, Corner::Radius(toast_r), Material::THICK)
                    .id(NOTIF_BASE_GLASS_ID + slot as u64)
                    .presence(p),
            );

            let ink = |a: f32| {
                let v = lerp(0.08, 0.97, darkness);
                Color::rgba(v, v, v, a * p)
            };

            // Real app icon on left (graceful tinted initial fallback if no icon exists).
            let badge_r = Rect::from_center_size(vec2(r.min.x + 28.0, r.center().y), vec2(32.0, 32.0));
            let accent = toast_accent(&t.app_name);
            let initial = t
                .app_name
                .chars()
                .next()
                .unwrap_or('N')
                .to_ascii_uppercase();
            let icon_key = if !t.app_icon.is_empty() {
                t.app_icon.clone()
            } else {
                t.app_name.to_ascii_lowercase()
            };
            base_ui.push(UiCmd::Icon {
                name: icon_key.into(),
                rect: badge_r,
                corner: Corner::Radius(9.0),
                alpha: p,
                fallback_color: accent.alpha(0.86 * p),
                fallback_initial: initial,
            });

            // Summary + app name + body preview.
            let tx = r.min.x + 54.0;
            base_ui.push(UiCmd::Text {
                text: truncate(&t.summary, 28).into(),
                pos: vec2(tx, r.min.y + 23.0),
                size: 12.8,
                color: ink(0.96),
                align: TextAlign::Left,
            });
            base_ui.push(UiCmd::Text {
                text: truncate(&t.app_name, 14).into(),
                pos: vec2(r.max.x - 14.0, r.min.y + 22.0),
                size: 10.5,
                color: ink(0.48),
                align: TextAlign::Right,
            });
            if !t.body.is_empty() {
                base_ui.push(UiCmd::Text {
                    text: truncate(&t.body, 38).into(),
                    pos: vec2(tx, r.min.y + 44.0),
                    size: 11.5,
                    color: ink(0.70),
                    align: TextAlign::Left,
                });
            }

            // Subtle remaining-time bar along bottom of toast.
            let elapsed = now.saturating_duration_since(t.created).as_secs_f32();
            let rem = (1.0 - elapsed / t.duration.as_secs_f32().max(0.1)).clamp(0.0, 1.0);
            let bar_w = (r.width() - 36.0) * rem;
            if bar_w > 2.0 {
                base_ui.push(UiCmd::Rect {
                    rect: Rect::from_min_size(vec2(r.min.x + 18.0, r.max.y - 6.0), vec2(bar_w, 2.2)),
                    corner: Corner::Capsule,
                    color: accent.alpha(0.65 * p),
                    color2: None,
                    gradient_dir: Vec2::ZERO,
                    stroke: 0.0,
                    soft: 0.0,
                });
            }
        }
    }
}

fn toast_accent(app: &str) -> Color {
    let h = app.bytes().fold(0u32, |acc, b| acc.wrapping_mul(31).wrapping_add(b as u32));
    const PALETTE: [Color; 5] = [
        Color::rgba(0.24, 0.62, 1.0, 1.0),
        Color::rgba(0.56, 0.40, 0.96, 1.0),
        Color::rgba(0.18, 0.76, 0.58, 1.0),
        Color::rgba(0.95, 0.52, 0.28, 1.0),
        Color::rgba(0.88, 0.34, 0.60, 1.0),
    ];
    PALETTE[(h as usize) % PALETTE.len()]
}

fn truncate(s: &str, max_chars: usize) -> String {
    let clean: String = s.chars().map(|c| if c == '\n' { ' ' } else { c }).collect();
    let mut it = clean.chars();
    let head: String = it.by_ref().take(max_chars).collect();
    if it.next().is_some() { format!("{head}…") } else { head }
}
