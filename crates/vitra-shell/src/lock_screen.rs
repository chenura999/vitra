//! Built-in Liquid Glass Lock Screen (`Mod + Shift + L` / `vitrac lock`).
//!
//! Renders a frosted full-screen Liquid Glass veil concealing all desktop windows,
//! a crisp clock + date header, user badge, masked `LiquidTextEdit` password field,
//! tactile `LiquidButton`, and damped spring shake on wrong password!

use vitra_glass::{
    ButtonKind, Color, Corner, Glass, LiquidButton, LiquidTextEdit, Material, Rect, Spring,
    TextAlign, Tuning, UiCmd, Vec2, lerp, vec2,
};

pub const LOCK_VEIL_GLASS_ID: u64 = 27;
pub const LOCK_CARD_GLASS_ID: u64 = 28;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LockAction {
    SubmitPassword(String),
}

pub struct LiquidLockScreen {
    pub locked: bool,
    pub verifying: bool,
    pub error_msg: Option<&'static str>,
    username: String,
    input: LiquidTextEdit,
    unlock_btn: LiquidButton,
    presence: Spring,
    shake: Spring,
    pointer: Vec2,
    masked_cache: String,
}

impl LiquidLockScreen {
    pub fn new(username: String) -> Self {
        Self {
            locked: false,
            verifying: false,
            error_msg: None,
            username,
            input: LiquidTextEdit::new(),
            unlock_btn: LiquidButton::new(),
            presence: Spring::new(0.0),
            shake: Spring::new(0.0),
            pointer: Vec2::ZERO,
            masked_cache: String::with_capacity(64),
        }
    }

    pub fn set_username(&mut self, username: String) {
        self.username = username;
    }

    #[inline]
    pub fn is_locked(&self) -> bool {
        self.locked
    }

    #[inline]
    pub fn is_visible(&self) -> bool {
        self.locked || self.presence.value > 0.01
    }

    pub fn lock(&mut self) {
        self.locked = true;
        self.verifying = false;
        self.error_msg = None;
        self.input.clear();
        self.shake.set(0.0);
    }

    pub fn on_auth_success(&mut self) {
        self.locked = false;
        self.verifying = false;
        self.error_msg = None;
        self.input.clear();
    }

    pub fn on_auth_failed(&mut self) {
        self.verifying = false;
        self.error_msg = Some("Incorrect password — try again");
        self.input.clear();
        self.shake.value = 18.0;
        self.shake.velocity = -260.0;
    }

    pub fn push_char(&mut self, ch: char) {
        if !self.locked || self.verifying {
            return;
        }
        self.error_msg = None;
        self.input.insert_char(ch);
    }

    pub fn backspace(&mut self) {
        if !self.locked || self.verifying {
            return;
        }
        self.error_msg = None;
        self.input.backspace();
    }

    pub fn clear_input(&mut self) {
        if !self.locked || self.verifying {
            return;
        }
        self.error_msg = None;
        self.input.clear();
    }

    pub fn submit(&mut self) -> Option<LockAction> {
        if !self.locked || self.verifying {
            return None;
        }
        let pw = self.input.as_str().to_owned();
        if pw.is_empty() {
            self.shake.value = 10.0;
            self.shake.velocity = -140.0;
            return None;
        }
        self.verifying = true;
        self.error_msg = None;
        Some(LockAction::SubmitPassword(pw))
    }

    fn card_rect(output_w: f32, output_h: f32, shake_x: f32) -> Rect {
        let w = 360.0_f32.min(output_w - 40.0);
        let h = 236.0;
        Rect::from_center_size(vec2(output_w * 0.5 + shake_x, output_h * 0.54), vec2(w, h))
    }

    fn input_rect(card: Rect) -> Rect {
        Rect::from_min_size(vec2(card.min.x + 26.0, card.min.y + 108.0), vec2(card.width() - 52.0, 40.0))
    }

    fn button_rect(card: Rect) -> Rect {
        Rect::from_min_size(vec2(card.min.x + 26.0, card.min.y + 162.0), vec2(card.width() - 52.0, 38.0))
    }

    pub fn on_motion(&mut self, pos: Vec2, output_w: f32, output_h: f32) -> bool {
        if !self.locked {
            return false;
        }
        self.pointer = pos;
        let card = Self::card_rect(output_w, output_h, self.shake.value);
        let btn_r = Self::button_rect(card);
        self.unlock_btn.on_motion(pos, btn_r);
        true
    }

    pub fn on_button(&mut self, pressed: bool, pos: Vec2, output_w: f32, output_h: f32) -> Option<LockAction> {
        if !self.locked {
            return None;
        }
        self.pointer = pos;
        let card = Self::card_rect(output_w, output_h, self.shake.value);
        let btn_r = Self::button_rect(card);
        let (_consumed, clicked) = self.unlock_btn.on_button(pressed, pos, btn_r);
        if clicked {
            return self.submit();
        }
        None
    }

    pub fn tick(&mut self, output_w: f32, output_h: f32, dt: f32) -> bool {
        let mut moving = false;
        let target = if self.locked { 1.0 } else { 0.0 };
        moving |= self.presence.step(target, Tuning::new(0.26, 0.90), dt);
        moving |= self.shake.step(0.0, Tuning::new(0.32, 0.42), dt);
        if self.is_visible() {
            let card = Self::card_rect(output_w, output_h, self.shake.value);
            let btn_r = Self::button_rect(card);
            moving |= self.unlock_btn.tick(btn_r, self.pointer, dt);
        }
        moving
    }

    #[allow(clippy::too_many_arguments)]
    pub fn emit(
        &mut self,
        output_w: f32,
        output_h: f32,
        clock: &str,
        date_clock: &str,
        darkness: f32,
        base_glass: &mut Vec<Glass>,
        base_ui: &mut Vec<UiCmd>,
    ) {
        let p = self.presence.value.clamp(0.0, 1.0);
        if p <= 0.01 {
            return;
        }

        // 1. Fullscreen frosted Liquid Glass privacy veil.
        let full = Rect::from_min_size(Vec2::ZERO, vec2(output_w, output_h));
        base_glass.push(
            Glass::new(full, Corner::Radius(0.0), Material::THICK)
                .id(LOCK_VEIL_GLASS_ID)
                .presence(p),
        );
        base_ui.push(UiCmd::Rect {
            rect: full,
            corner: Corner::Radius(0.0),
            color: Color::rgba(0.03, 0.05, 0.10, 0.36 * p),
            color2: None,
            gradient_dir: Vec2::ZERO,
            stroke: 0.0,
            soft: 0.0,
        });

        // 2. Large crisp Liquid Glass Clock + Date above the lock card.
        let clock_y = (output_h * 0.24).max(88.0);
        base_ui.push(UiCmd::Text {
            text: clock.to_owned().into(),
            pos: vec2(output_w * 0.5, clock_y),
            size: 64.0,
            color: Color::rgba(0.98, 0.99, 1.0, 0.96 * p),
            align: TextAlign::Center,
        });
        let date_only = date_clock.split("·").next().unwrap_or(date_clock).trim();
        base_ui.push(UiCmd::Text {
            text: format!("{date_only}  ·  Vitra Session Locked").into(),
            pos: vec2(output_w * 0.5, clock_y + 44.0),
            size: 14.5,
            color: Color::rgba(0.88, 0.93, 1.0, 0.78 * p),
            align: TextAlign::Center,
        });

        // 3. Centered Liquid Glass Auth Card.
        let card = Self::card_rect(output_w, output_h, self.shake.value);
        let scaled_card = card.scale_from_center(lerp(0.94, 1.0, p), lerp(0.94, 1.0, p));
        let card_r = vitra_glass::active_corner_radius().clamp(10.0, 28.0);
        let inner_r = vitra_glass::concentric_radius(card_r, 12.0, 6.0);
        let acc = vitra_glass::active_accent();
        base_glass.push(
            Glass::new(scaled_card, Corner::Radius(card_r), Material::REGULAR)
                .id(LOCK_CARD_GLASS_ID)
                .presence(p),
        );

        let ink = |a: f32| {
            let v = lerp(0.10, 0.97, darkness);
            Color::rgba(v, v, v, a * p)
        };

        // User avatar pill + username.
        let badge_r = Rect::from_center_size(vec2(scaled_card.center().x, scaled_card.min.y + 44.0), vec2(46.0, 46.0));
        base_ui.push(UiCmd::Rect {
            rect: badge_r,
            corner: Corner::Capsule,
            color: acc.alpha(0.88 * p),
            color2: Some(acc.lerp(Color::WHITE, 0.28).alpha(0.85 * p)),
            gradient_dir: vec2(1.0, 1.0),
            stroke: 0.0,
            soft: 0.0,
        });
        let initial: String = self
            .username
            .chars()
            .next()
            .map(|c| c.to_ascii_uppercase().to_string())
            .unwrap_or_else(|| "V".into());
        base_ui.push(UiCmd::Text {
            text: initial.into(),
            pos: badge_r.center(),
            size: 19.0,
            color: Color::rgba(1.0, 1.0, 1.0, 0.98 * p),
            align: TextAlign::Center,
        });
        base_ui.push(UiCmd::Text {
            text: self.username.clone().into(),
            pos: vec2(scaled_card.center().x, scaled_card.min.y + 84.0),
            size: 15.0,
            color: ink(0.96),
            align: TextAlign::Center,
        });

        // Masked password field.
        let input_r = Self::input_rect(scaled_card);
        base_ui.push(UiCmd::Rect {
            rect: input_r,
            corner: Corner::Radius(inner_r),
            color: Color::rgba(0.0, 0.0, 0.0, lerp(0.12, 0.28, darkness) * p),
            color2: None,
            gradient_dir: Vec2::ZERO,
            stroke: 0.0,
            soft: 0.0,
        });
        let ring_col = if self.error_msg.is_some() {
            Color::rgba(1.0, 0.36, 0.36, 0.88 * p)
        } else {
            acc.lerp(Color::WHITE, 0.22).alpha(0.75 * p)
        };
        base_ui.push(UiCmd::Rect {
            rect: input_r,
            corner: Corner::Radius(inner_r),
            color: ring_col,
            color2: None,
            gradient_dir: Vec2::ZERO,
            stroke: 1.4,
            soft: 0.0,
        });

        self.masked_cache.clear();
        let char_count = self.input.as_str().chars().count();
        if char_count == 0 {
            let ph = if self.verifying { "Verifying…" } else { "Enter password…" };
            base_ui.push(UiCmd::Text {
                text: ph.into(),
                pos: input_r.center(),
                size: 13.5,
                color: ink(0.48),
                align: TextAlign::Center,
            });
        } else {
            for _ in 0..char_count.min(32) {
                self.masked_cache.push('•');
            }
            base_ui.push(UiCmd::Text {
                text: self.masked_cache.clone().into(),
                pos: input_r.center(),
                size: 17.0,
                color: ink(0.96),
                align: TextAlign::Center,
            });
        }

        // Tactile Liquid Glass Unlock Button.
        let btn_r = Self::button_rect(scaled_card);
        let btn_label = if self.verifying { "Checking…" } else { "Unlock" };
        self.unlock_btn.emit(
            btn_r,
            Corner::Radius(inner_r),
            btn_label,
            13.5,
            ButtonKind::Prominent,
            darkness,
            p,
            base_ui,
        );

        // Status / error hint at bottom of card.
        if let Some(err) = self.error_msg {
            base_ui.push(UiCmd::Text {
                text: err.into(),
                pos: vec2(scaled_card.center().x, scaled_card.max.y - 16.0),
                size: 11.5,
                color: Color::rgba(1.0, 0.45, 0.45, 0.96 * p),
                align: TextAlign::Center,
            });
        } else {
            base_ui.push(UiCmd::Text {
                text: "Press Enter to unlock".into(),
                pos: vec2(scaled_card.center().x, scaled_card.max.y - 16.0),
                size: 11.0,
                color: ink(0.55),
                align: TextAlign::Center,
            });
        }
    }
}
