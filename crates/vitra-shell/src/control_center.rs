//! Tahoe-style Liquid Glass Control Center Popover (`Mod + C` or click top-right status pill).
//!
//! Powered natively by `vitra-glass` components:
//! - Real draggable & clickable [`LiquidToggle`] switches (Wi-Fi, Bluetooth, Optical Lens)
//!   whose thumbs lift into crystal-clear Pass-2 `Material::LENS` refraction!
//! - Tactile [`LiquidButton`] controls (Quality, Power Menu, Media Prev/Play/Next) with `PressEffect`
//! - Reusable [`LiquidSlider`] controls for live PipeWire Volume & live Glass Frost
//! - Live MPRIS Now Playing media card

use vitra_glass::{
    ButtonKind, Color, Corner, Glass, GlassTheme, LiquidButton, LiquidToggle, Material, Quality,
    Rect, Spring, TextAlign, Tuning, UiCmd, Vec2, lerp, vec2,
};

use crate::widgets::LiquidSlider;

pub const CONTROL_CENTER_GLASS_ID: u64 = 21;

/// Actions emitted from Control Center interactions.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ControlAction {
    ToggleWifi,
    ToggleBluetooth,
    CycleQuality,
    CycleTheme,
    ToggleLensCard,
    OpenSettings,
    OpenPowerDialog,
    SetVolume(f32),
    SetFrost(f32),
    MediaPrev,
    MediaPlayPause,
    MediaNext,
}

/// Live MPRIS media player state (from `org.mpris.MediaPlayer2.*`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MediaStatus {
    pub active: bool,
    pub player: String,
    pub title: String,
    pub artist: String,
    pub playing: bool,
}

/// Live system state displayed inside Control Center (`Copy` — zero heap clones per frame!).
#[derive(Clone, Copy, Debug)]
pub struct SystemStatus {
    pub wifi_on: bool,
    pub bt_on: bool,
    pub quality: Quality,
    pub theme: GlassTheme,
    pub lens_card_on: bool,
    pub gpu_ms: Option<f32>,
}

impl Default for SystemStatus {
    fn default() -> Self {
        Self {
            wifi_on: false,
            bt_on: false,
            quality: Quality::Auto,
            theme: GlassTheme::Dark,
            lens_card_on: false,
            gpu_ms: None,
        }
    }
}

pub struct ControlCenter {
    open: bool,
    presence: Spring,
    wifi_toggle: LiquidToggle,
    bt_toggle: LiquidToggle,
    lens_toggle: LiquidToggle,
    theme_btn: LiquidButton,
    quality_btn: LiquidButton,
    settings_btn: LiquidButton,
    power_btn: LiquidButton,
    media_btns: [LiquidButton; 3],
    vol_slider: LiquidSlider,
    frost_slider: LiquidSlider,
    pointer: Vec2,
}

impl ControlCenter {
    pub fn new(initial_vol: f32, initial_frost: f32, output_w: f32) -> Self {
        let vol_r = Self::vol_track_rect(output_w);
        let frost_r = Self::frost_track_rect(output_w);
        Self {
            open: false,
            presence: Spring::new(0.0),
            wifi_toggle: LiquidToggle::new(true, 0.82).with_tint(LiquidToggle::APPLE_BLUE),
            bt_toggle: LiquidToggle::new(true, 0.82).with_tint(LiquidToggle::APPLE_BLUE),
            lens_toggle: LiquidToggle::new(false, 0.82).with_tint(LiquidToggle::APPLE_GREEN),
            theme_btn: LiquidButton::new(),
            quality_btn: LiquidButton::new(),
            settings_btn: LiquidButton::new(),
            power_btn: LiquidButton::new(),
            media_btns: [LiquidButton::new(); 3],
            vol_slider: LiquidSlider::new(initial_vol, vol_r),
            frost_slider: LiquidSlider::new(initial_frost, frost_r),
            pointer: Vec2::ZERO,
        }
    }

    #[inline]
    pub fn is_open(&self) -> bool {
        self.open
    }

    #[inline]
    pub fn is_visible(&self) -> bool {
        self.open || self.presence.value > 0.01
    }

    #[inline]
    pub fn is_dragging(&self) -> bool {
        self.vol_slider.is_dragging()
            || self.frost_slider.is_dragging()
            || self.wifi_toggle.is_dragging()
            || self.bt_toggle.is_dragging()
            || self.lens_toggle.is_dragging()
    }

    pub fn toggle(&mut self) {
        self.open = !self.open;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.theme_btn.cancel();
        self.quality_btn.cancel();
        self.settings_btn.cancel();
        self.power_btn.cancel();
        for b in &mut self.media_btns {
            b.cancel();
        }
    }

    pub fn sync_volume(&mut self, vol: f32) {
        if !self.vol_slider.is_dragging() {
            self.vol_slider.set_value_external(vol);
        }
    }

    pub fn sync_toggles(&mut self, wifi_on: bool, bt_on: bool, lens_on: bool) {
        self.wifi_toggle.sync_external(wifi_on);
        self.bt_toggle.sync_external(bt_on);
        self.lens_toggle.sync_external(lens_on);
    }

    pub fn panel_bottom_y(&self, output_w: f32, has_media: bool) -> f32 {
        if self.is_visible() {
            Self::panel_rect(output_w, has_media).max.y
        } else {
            42.0
        }
    }

    fn panel_rect(output_w: f32, has_media: bool) -> Rect {
        let w = 328.0;
        let h = if has_media { 406.0 } else { 320.0 };
        Rect::from_min_size(vec2(output_w - w - 14.0, 50.0), vec2(w, h))
    }

    fn toggle_row_rect(output_w: f32, idx: usize) -> Rect {
        let p = Self::panel_rect(output_w, false);
        Rect::from_min_size(vec2(p.min.x + 14.0, p.min.y + 14.0 + idx as f32 * 40.0), vec2(p.width() - 28.0, 34.0))
    }

    fn toggle_track_rect(&self, output_w: f32, idx: usize) -> Rect {
        let row = Self::toggle_row_rect(output_w, idx);
        let sz = self.wifi_toggle.track_size();
        Rect::from_min_size(vec2(row.max.x - sz.x - 8.0, row.center().y - sz.y * 0.5), sz)
    }

    fn action_btn_rect(output_w: f32, col: usize) -> Rect {
        let p = Self::panel_rect(output_w, false);
        let pad = 14.0;
        let gap = 6.0;
        let bw = (p.width() - pad * 2.0 - gap * 3.0) / 4.0;
        Rect::from_min_size(vec2(p.min.x + pad + col as f32 * (bw + gap), p.min.y + 138.0), vec2(bw, 32.0))
    }

    fn vol_track_rect(output_w: f32) -> Rect {
        let p = Self::panel_rect(output_w, false);
        Rect::from_min_size(vec2(p.min.x + 18.0, p.min.y + 198.0), vec2(p.width() - 36.0, 24.0))
    }

    fn frost_track_rect(output_w: f32) -> Rect {
        let p = Self::panel_rect(output_w, false);
        Rect::from_min_size(vec2(p.min.x + 18.0, p.min.y + 256.0), vec2(p.width() - 36.0, 24.0))
    }

    fn media_card_rect(output_w: f32) -> Rect {
        let p = Self::panel_rect(output_w, true);
        Rect::from_min_size(vec2(p.min.x + 14.0, p.min.y + 296.0), vec2(p.width() - 28.0, 74.0))
    }

    fn media_btn_rect(output_w: f32, idx: usize) -> Rect {
        let m = Self::media_card_rect(output_w);
        let bw = 34.0;
        let bh = 26.0;
        let gap = 6.0;
        let total = bw * 3.0 + gap * 2.0;
        let start_x = m.max.x - total - 10.0;
        let y = m.center().y - bh * 0.5;
        Rect::from_min_size(vec2(start_x + idx as f32 * (bw + gap), y), vec2(bw, bh))
    }

    pub fn tick(&mut self, output_w: f32, dt: f32) -> bool {
        let mut moving = false;
        let target = if self.open { 1.0 } else { 0.0 };
        let tuning = if self.open { Tuning::new(0.28, 0.78) } else { Tuning::SNAP };
        moving |= self.presence.step(target, tuning, dt);
        moving |= self.wifi_toggle.tick(dt);
        moving |= self.bt_toggle.tick(dt);
        moving |= self.lens_toggle.tick(dt);
        moving |= self.vol_slider.tick(Self::vol_track_rect(output_w), dt);
        moving |= self.frost_slider.tick(Self::frost_track_rect(output_w), dt);
        if self.is_visible() {
            moving |= self.theme_btn.tick(Self::action_btn_rect(output_w, 0), self.pointer, dt);
            moving |= self.quality_btn.tick(Self::action_btn_rect(output_w, 1), self.pointer, dt);
            moving |= self.settings_btn.tick(Self::action_btn_rect(output_w, 2), self.pointer, dt);
            moving |= self.power_btn.tick(Self::action_btn_rect(output_w, 3), self.pointer, dt);
            for (i, b) in self.media_btns.iter_mut().enumerate() {
                moving |= b.tick(Self::media_btn_rect(output_w, i), self.pointer, dt);
            }
        }
        moving
    }

    pub fn on_motion(&mut self, pos: Vec2, output_w: f32) -> (bool, Option<ControlAction>) {
        self.pointer = pos;
        if !self.open && !self.is_dragging() {
            return (false, None);
        }
        if self.wifi_toggle.on_motion(pos, self.toggle_track_rect(output_w, 0))
            || self.bt_toggle.on_motion(pos, self.toggle_track_rect(output_w, 1))
            || self.lens_toggle.on_motion(pos, self.toggle_track_rect(output_w, 2))
        {
            return (true, None);
        }
        let (vd, vc) = self.vol_slider.on_motion(pos, Self::vol_track_rect(output_w));
        if vd {
            return (true, vc.map(ControlAction::SetVolume));
        }
        let (fd, fc) = self.frost_slider.on_motion(pos, Self::frost_track_rect(output_w));
        if fd {
            return (true, fc.map(ControlAction::SetFrost));
        }
        let mut dirty = false;
        dirty |= self.theme_btn.on_motion(pos, Self::action_btn_rect(output_w, 0));
        dirty |= self.quality_btn.on_motion(pos, Self::action_btn_rect(output_w, 1));
        dirty |= self.settings_btn.on_motion(pos, Self::action_btn_rect(output_w, 2));
        dirty |= self.power_btn.on_motion(pos, Self::action_btn_rect(output_w, 3));
        for (i, b) in self.media_btns.iter_mut().enumerate() {
            dirty |= b.on_motion(pos, Self::media_btn_rect(output_w, i));
        }
        (dirty, None)
    }

    pub fn on_button(
        &mut self,
        pressed: bool,
        pos: Vec2,
        output_w: f32,
        has_media: bool,
    ) -> (bool, Option<ControlAction>) {
        self.pointer = pos;
        if !self.open && !self.is_dragging() {
            return (false, None);
        }

        // 1. Draggable & clickable LiquidToggle switches.
        let r0 = self.toggle_track_rect(output_w, 0);
        let (c0, ch0) = self.wifi_toggle.on_button(pressed, pos, r0);
        if c0 {
            return (true, ch0.map(|_| ControlAction::ToggleWifi));
        }
        let r1 = self.toggle_track_rect(output_w, 1);
        let (c1, ch1) = self.bt_toggle.on_button(pressed, pos, r1);
        if c1 {
            return (true, ch1.map(|_| ControlAction::ToggleBluetooth));
        }
        let r2 = self.toggle_track_rect(output_w, 2);
        let (c2, ch2) = self.lens_toggle.on_button(pressed, pos, r2);
        if c2 {
            return (true, ch2.map(|_| ControlAction::ToggleLensCard));
        }

        // 2. Draggable LiquidSliders.
        let (vc, vval) = self.vol_slider.on_button(pressed, pos, Self::vol_track_rect(output_w));
        if vc {
            return (true, vval.map(ControlAction::SetVolume));
        }
        let (fc, fval) = self.frost_slider.on_button(pressed, pos, Self::frost_track_rect(output_w));
        if fc {
            return (true, fval.map(ControlAction::SetFrost));
        }

        // 3. Tactile LiquidButtons (Theme, Quality, Settings, Power, Media).
        let (tc, tclick) = self.theme_btn.on_button(pressed, pos, Self::action_btn_rect(output_w, 0));
        if tc {
            return (true, tclick.then_some(ControlAction::CycleTheme));
        }
        let (qc, qclick) = self.quality_btn.on_button(pressed, pos, Self::action_btn_rect(output_w, 1));
        if qc {
            return (true, qclick.then_some(ControlAction::CycleQuality));
        }
        let (sc, sclick) = self.settings_btn.on_button(pressed, pos, Self::action_btn_rect(output_w, 2));
        if sc {
            if sclick {
                self.close();
            }
            return (true, sclick.then_some(ControlAction::OpenSettings));
        }
        let (pc, pclick) = self.power_btn.on_button(pressed, pos, Self::action_btn_rect(output_w, 3));
        if pc {
            if pclick {
                self.close();
            }
            return (true, pclick.then_some(ControlAction::OpenPowerDialog));
        }
        if has_media {
            let actions = [
                ControlAction::MediaPrev,
                ControlAction::MediaPlayPause,
                ControlAction::MediaNext,
            ];
            for (i, (b, act)) in self.media_btns.iter_mut().zip(actions).enumerate() {
                let (mc, mclick) = b.on_button(pressed, pos, Self::media_btn_rect(output_w, i));
                if mc {
                    return (true, mclick.then_some(act));
                }
            }
        }

        if pressed {
            let panel = Self::panel_rect(output_w, has_media);
            if !panel.contains(pos) {
                self.close();
                return (true, None);
            }
            return (true, None);
        }

        (false, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn emit(
        &self,
        output_w: f32,
        darkness: f32,
        status: &SystemStatus,
        media: &MediaStatus,
        base_glass: &mut Vec<Glass>,
        base_ui: &mut Vec<UiCmd>,
        lens_glass: &mut Vec<Glass>,
    ) {
        let p = self.presence.value.clamp(0.0, 1.0);
        if p <= 0.01 {
            return;
        }

        let has_media = media.active;
        let base_r = Self::panel_rect(output_w, has_media);
        let scale = vitra_glass::active_animation_style().overlay_scale(p);
        let rect = base_r.scale_from_center(scale, scale);

        let panel_r = vitra_glass::active_corner_radius().clamp(8.0, 28.0);
        let row_r = vitra_glass::concentric_radius(panel_r, 10.0, 6.0);
        let card_r = vitra_glass::concentric_radius(panel_r, 8.0, 6.0);

        base_glass.push(
            Glass::new(rect, Corner::Radius(panel_r), Material::THICK)
                .id(CONTROL_CENTER_GLASS_ID)
                .presence(p),
        );

        let ink = |a: f32| {
            let v = lerp(0.08, 0.96, darkness);
            Color::rgba(v, v, v, a * p)
        };

        // Native LiquidToggle Settings Rows (Wi-Fi, Bluetooth, Optical Lens).
        let rows: [(&'static str, &'static str, &LiquidToggle); 3] = [
            ("Wi-Fi", if status.wifi_on { "Connected" } else { "Off" }, &self.wifi_toggle),
            ("Bluetooth", if status.bt_on { "Active" } else { "Off" }, &self.bt_toggle),
            ("Optical Lens", if status.lens_card_on { "Visible" } else { "Hidden" }, &self.lens_toggle),
        ];
        for (idx, (title, sub, toggle)) in rows.into_iter().enumerate() {
            let row = Self::toggle_row_rect(output_w, idx);
            base_ui.push(UiCmd::Rect {
                rect: row,
                corner: Corner::Radius(row_r),
                color: Color::rgba(1.0, 1.0, 1.0, lerp(0.30, 0.09, darkness) * p),
                color2: None,
                gradient_dir: Vec2::ZERO,
                stroke: 0.0,
                soft: 0.0,
            });
            base_ui.push(UiCmd::Text {
                text: title.into(),
                pos: vec2(row.min.x + 12.0, row.center().y),
                size: 12.5,
                color: ink(0.96),
                align: TextAlign::Left,
            });
            base_ui.push(UiCmd::Text {
                text: sub.into(),
                pos: vec2(row.max.x - 68.0, row.center().y),
                size: 11.0,
                color: ink(0.54),
                align: TextAlign::Right,
            });
            let track = self.toggle_track_rect(output_w, idx);
            toggle.emit(track, darkness, p, base_ui, lens_glass);
        }

        // Tactile LiquidButtons: Theme + Quality + Settings + Power.
        self.theme_btn.emit(
            Self::action_btn_rect(output_w, 0),
            Corner::Capsule,
            status.theme.name(),
            11.0,
            ButtonKind::Glass,
            darkness,
            p,
            base_ui,
        );
        self.quality_btn.emit(
            Self::action_btn_rect(output_w, 1),
            Corner::Capsule,
            quality_name(status.quality),
            11.0,
            ButtonKind::Glass,
            darkness,
            p,
            base_ui,
        );
        self.settings_btn.emit(
            Self::action_btn_rect(output_w, 2),
            Corner::Capsule,
            "Settings",
            10.8,
            ButtonKind::Prominent,
            darkness,
            p,
            base_ui,
        );
        self.power_btn.emit(
            Self::action_btn_rect(output_w, 3),
            Corner::Capsule,
            "Power",
            11.0,
            ButtonKind::Tinted(Color::rgba(0.92, 0.32, 0.30, 0.56)),
            darkness,
            p,
            base_ui,
        );

        // Volume LiquidSlider.
        let vol_r = Self::vol_track_rect(output_w);
        base_ui.push(UiCmd::Text {
            text: format!("Volume  ·  {}%", (self.vol_slider.value * 100.0).round() as u32).into(),
            pos: vec2(vol_r.min.x, vol_r.min.y - 10.0),
            size: 11.5,
            color: ink(0.78),
            align: TextAlign::Left,
        });
        self.vol_slider.emit(vol_r, darkness, base_ui, lens_glass);

        // Glass Frost LiquidSlider.
        let frost_r = Self::frost_track_rect(output_w);
        base_ui.push(UiCmd::Text {
            text: format!("Glass Frost  ·  {}%", (self.frost_slider.value * 100.0).round() as u32).into(),
            pos: vec2(frost_r.min.x, frost_r.min.y - 10.0),
            size: 11.5,
            color: ink(0.78),
            align: TextAlign::Left,
        });
        self.frost_slider.emit(frost_r, darkness, base_ui, lens_glass);

        // Live MPRIS Now Playing Media Card with LiquidButton controls.
        if has_media {
            let mr = Self::media_card_rect(output_w);
            base_ui.push(UiCmd::Rect {
                rect: mr,
                corner: Corner::Radius(card_r),
                color: Color::rgba(1.0, 1.0, 1.0, lerp(0.36, 0.11, darkness) * p),
                color2: None,
                gradient_dir: Vec2::ZERO,
                stroke: 0.0,
                soft: 0.0,
            });

            let track = if media.title.is_empty() {
                media.player.clone()
            } else {
                truncate_label(&media.title, 18)
            };
            let sub: std::borrow::Cow<'static, str> = if media.artist.is_empty() {
                std::borrow::Cow::Borrowed(if media.playing { "Playing" } else { "Paused" })
            } else {
                truncate_label(&media.artist, 20).into()
            };

            base_ui.push(UiCmd::Text {
                text: track.into(),
                pos: vec2(mr.min.x + 14.0, mr.min.y + 24.0),
                size: 12.5,
                color: ink(0.96),
                align: TextAlign::Left,
            });
            base_ui.push(UiCmd::Text {
                text: sub,
                pos: vec2(mr.min.x + 14.0, mr.min.y + 44.0),
                size: 11.0,
                color: ink(0.62),
                align: TextAlign::Left,
            });

            let play_glyph = if media.playing { "||" } else { ">" };
            for (idx, label) in ["<<", play_glyph, ">>"].into_iter().enumerate() {
                let kind = if idx == 1 && media.playing {
                    ButtonKind::Prominent
                } else {
                    ButtonKind::Glass
                };
                self.media_btns[idx].emit(
                    Self::media_btn_rect(output_w, idx),
                    Corner::Capsule,
                    label,
                    11.0,
                    kind,
                    darkness,
                    p,
                    base_ui,
                );
            }
        }

        // Footer telemetry.
        let gpu = status
            .gpu_ms
            .map(|ms| format!("{ms:.2} ms"))
            .unwrap_or_else(|| "measuring…".into());
        base_ui.push(UiCmd::Text {
            text: format!("Vitra GLES 3.2  ·  GPU {gpu}").into(),
            pos: vec2(rect.center().x, rect.max.y - 16.0),
            size: 11.0,
            color: ink(0.52),
            align: TextAlign::Center,
        });
    }
}

fn quality_name(q: Quality) -> &'static str {
    match q {
        Quality::Auto => "Auto",
        Quality::Full => "Full",
        Quality::Reduced => "Reduced",
        Quality::Low => "Low",
    }
}

fn truncate_label(s: &str, max_chars: usize) -> String {
    let mut iter = s.chars();
    let head: String = iter.by_ref().take(max_chars).collect();
    if iter.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}
