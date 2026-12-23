//! Native Liquid Glass System Settings panel (`Mod + ,` / Control Center / `vitrac settings`).
//!
//! Built 100% from reusable `vitra-glass` optical widgets (`LiquidToggle`, `LiquidButton`,
//! `LiquidSlider`) with a clean left sidebar and live-applied, persistent settings across:
//! 1. **Appearance** (Harmonized Theme Dark/Light/Auto, Quality, Frost, App Window Blur & Radius)
//! 2. **Layout** (Inner Gap, Outer Margin, BSP Split Ratio, Window Animations)
//! 3. **Top Bar** (Customize visible Top Bar modules: Workspaces, Window Title, Clock, Volume, Metrics)
//! 4. **Network & Sound** (Wi-Fi, Bluetooth, PipeWire Output Volume)
//! 5. **System** (Native XWayland, Live Perf HUD, Optical Lens Card, Save to `vitra.toml`, telemetry)

use vitra_glass::{
    ButtonKind, Color, Corner, Glass, GlassTheme, LiquidButton, LiquidToggle, Material, Quality,
    Rect, Spring, TextAlign, Tuning, UiCmd, Vec2, lerp, vec2,
};

use crate::control_center::SystemStatus;
use crate::perf_hud::PerfSnapshot;
use crate::widgets::LiquidSlider;

pub const SETTINGS_GLASS_ID: u64 = 30;

/// User-customizable Top Bar visibility preferences (persisted under `[bar]` in `vitra.toml`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BarPrefs {
    pub show_workspaces: bool,
    pub show_window_title: bool,
    pub show_clock: bool,
    pub show_volume: bool,
    pub show_metrics: bool,
}

impl Default for BarPrefs {
    fn default() -> Self {
        Self {
            show_workspaces: true,
            show_window_title: true,
            show_clock: true,
            show_volume: true,
            show_metrics: true,
        }
    }
}

/// Live snapshot of mutable compositor settings rendered inside [`LiquidSettings`].
#[derive(Clone, Copy, Debug)]
pub struct SettingsState {
    pub theme: GlassTheme,
    pub quality: Quality,
    pub frost: f32,
    pub app_blur: bool,
    pub app_blur_radius: f32,
    pub gap_inner: i32,
    pub gap_outer: i32,
    pub default_ratio: f32,
    pub animate_windows: bool,
    pub xwayland: bool,
    pub bar: BarPrefs,
}

impl Default for SettingsState {
    fn default() -> Self {
        Self {
            theme: GlassTheme::Dark,
            quality: Quality::Auto,
            frost: 0.5,
            app_blur: true,
            app_blur_radius: 10.0,
            gap_inner: 10,
            gap_outer: 14,
            default_ratio: 0.5,
            animate_windows: true,
            xwayland: true,
            bar: BarPrefs::default(),
        }
    }
}

/// Live setting mutations emitted back to `vitra-compositor`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SettingsAction {
    SetTheme(GlassTheme),
    CycleQuality,
    SetFrost(f32),
    SetAppBlur(bool),
    SetAppBlurRadius(f32),
    SetGapInner(i32),
    SetGapOuter(i32),
    SetDefaultRatio(f32),
    SetAnimateWindows(bool),
    SetBarPrefs(BarPrefs),
    ToggleWifi,
    ToggleBluetooth,
    SetVolume(f32),
    SetXWayland(bool),
    TogglePerfHud,
    ToggleLensCard,
    SaveConfig,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsTab {
    Appearance = 0,
    Layout = 1,
    TopBar = 2,
    NetworkAudio = 3,
    System = 4,
}

const TABS: [(SettingsTab, &str); 5] = [
    (SettingsTab::Appearance, "Appearance"),
    (SettingsTab::Layout, "Layout"),
    (SettingsTab::TopBar, "Top Bar"),
    (SettingsTab::NetworkAudio, "Network & Sound"),
    (SettingsTab::System, "System"),
];

pub struct LiquidSettings {
    pub open: bool,
    tab: SettingsTab,
    presence: Spring,
    pointer: Vec2,
    hovered_tab: Option<usize>,

    // Reusable native vitra-glass controls.
    close_btn: LiquidButton,
    theme_btns: [LiquidButton; 3],
    quality_btn: LiquidButton,
    save_btn: LiquidButton,

    frost_slider: LiquidSlider,
    blur_radius_slider: LiquidSlider,
    gap_inner_slider: LiquidSlider,
    gap_outer_slider: LiquidSlider,
    ratio_slider: LiquidSlider,
    vol_slider: LiquidSlider,

    app_blur_toggle: LiquidToggle,
    anim_toggle: LiquidToggle,
    bar_ws_toggle: LiquidToggle,
    bar_title_toggle: LiquidToggle,
    bar_clock_toggle: LiquidToggle,
    bar_vol_toggle: LiquidToggle,
    bar_metrics_toggle: LiquidToggle,
    wifi_toggle: LiquidToggle,
    bt_toggle: LiquidToggle,
    xwl_toggle: LiquidToggle,
    perf_toggle: LiquidToggle,
    lens_toggle: LiquidToggle,
}

impl LiquidSettings {
    pub fn new(initial_vol: f32, state: SettingsState) -> Self {
        let dummy = Rect::from_min_size(Vec2::ZERO, vec2(260.0, 24.0));
        Self {
            open: false,
            tab: SettingsTab::Appearance,
            presence: Spring::new(0.0),
            pointer: Vec2::ZERO,
            hovered_tab: None,
            close_btn: LiquidButton::new(),
            theme_btns: [LiquidButton::new(); 3],
            quality_btn: LiquidButton::new(),
            save_btn: LiquidButton::new(),
            frost_slider: LiquidSlider::new(state.frost, dummy),
            blur_radius_slider: LiquidSlider::new((state.app_blur_radius / 24.0).clamp(0.0, 1.0), dummy),
            gap_inner_slider: LiquidSlider::new((state.gap_inner as f32 / 32.0).clamp(0.0, 1.0), dummy),
            gap_outer_slider: LiquidSlider::new((state.gap_outer as f32 / 40.0).clamp(0.0, 1.0), dummy),
            ratio_slider: LiquidSlider::new(((state.default_ratio - 0.3) / 0.4).clamp(0.0, 1.0), dummy),
            vol_slider: LiquidSlider::new(initial_vol, dummy),
            app_blur_toggle: LiquidToggle::new(state.app_blur, 0.82).with_tint(LiquidToggle::APPLE_BLUE),
            anim_toggle: LiquidToggle::new(state.animate_windows, 0.82).with_tint(LiquidToggle::APPLE_GREEN),
            bar_ws_toggle: LiquidToggle::new(state.bar.show_workspaces, 0.82).with_tint(LiquidToggle::APPLE_BLUE),
            bar_title_toggle: LiquidToggle::new(state.bar.show_window_title, 0.82).with_tint(LiquidToggle::APPLE_BLUE),
            bar_clock_toggle: LiquidToggle::new(state.bar.show_clock, 0.82).with_tint(LiquidToggle::APPLE_BLUE),
            bar_vol_toggle: LiquidToggle::new(state.bar.show_volume, 0.82).with_tint(LiquidToggle::APPLE_BLUE),
            bar_metrics_toggle: LiquidToggle::new(state.bar.show_metrics, 0.82).with_tint(LiquidToggle::APPLE_BLUE),
            wifi_toggle: LiquidToggle::new(true, 0.82).with_tint(LiquidToggle::APPLE_BLUE),
            bt_toggle: LiquidToggle::new(true, 0.82).with_tint(LiquidToggle::APPLE_BLUE),
            xwl_toggle: LiquidToggle::new(state.xwayland, 0.82).with_tint(LiquidToggle::APPLE_GREEN),
            perf_toggle: LiquidToggle::new(false, 0.82).with_tint(LiquidToggle::APPLE_BLUE),
            lens_toggle: LiquidToggle::new(false, 0.82).with_tint(LiquidToggle::APPLE_GREEN),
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
        self.frost_slider.is_dragging()
            || self.blur_radius_slider.is_dragging()
            || self.gap_inner_slider.is_dragging()
            || self.gap_outer_slider.is_dragging()
            || self.ratio_slider.is_dragging()
            || self.vol_slider.is_dragging()
            || self.app_blur_toggle.is_dragging()
            || self.anim_toggle.is_dragging()
            || self.bar_ws_toggle.is_dragging()
            || self.bar_title_toggle.is_dragging()
            || self.bar_clock_toggle.is_dragging()
            || self.bar_vol_toggle.is_dragging()
            || self.bar_metrics_toggle.is_dragging()
            || self.wifi_toggle.is_dragging()
            || self.bt_toggle.is_dragging()
            || self.xwl_toggle.is_dragging()
            || self.perf_toggle.is_dragging()
            || self.lens_toggle.is_dragging()
    }

    pub fn toggle(&mut self) {
        self.open = !self.open;
    }

    pub fn open_panel(&mut self) {
        self.open = true;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.close_btn.cancel();
        self.quality_btn.cancel();
        self.save_btn.cancel();
        for b in &mut self.theme_btns {
            b.cancel();
        }
    }

    pub fn sync_external(&mut self, st: &SettingsState, sys: &SystemStatus, vol: f32, perf_on: bool) {
        if !self.frost_slider.is_dragging() {
            self.frost_slider.set_value_external(st.frost);
        }
        if !self.blur_radius_slider.is_dragging() {
            self.blur_radius_slider.set_value_external((st.app_blur_radius / 24.0).clamp(0.0, 1.0));
        }
        if !self.gap_inner_slider.is_dragging() {
            self.gap_inner_slider.set_value_external((st.gap_inner as f32 / 32.0).clamp(0.0, 1.0));
        }
        if !self.gap_outer_slider.is_dragging() {
            self.gap_outer_slider.set_value_external((st.gap_outer as f32 / 40.0).clamp(0.0, 1.0));
        }
        if !self.ratio_slider.is_dragging() {
            self.ratio_slider.set_value_external(((st.default_ratio - 0.3) / 0.4).clamp(0.0, 1.0));
        }
        if !self.vol_slider.is_dragging() {
            self.vol_slider.set_value_external(vol);
        }
        self.app_blur_toggle.sync_external(st.app_blur);
        self.anim_toggle.sync_external(st.animate_windows);
        self.bar_ws_toggle.sync_external(st.bar.show_workspaces);
        self.bar_title_toggle.sync_external(st.bar.show_window_title);
        self.bar_clock_toggle.sync_external(st.bar.show_clock);
        self.bar_vol_toggle.sync_external(st.bar.show_volume);
        self.bar_metrics_toggle.sync_external(st.bar.show_metrics);
        self.wifi_toggle.sync_external(sys.wifi_on);
        self.bt_toggle.sync_external(sys.bt_on);
        self.xwl_toggle.sync_external(st.xwayland);
        self.perf_toggle.sync_external(perf_on);
        self.lens_toggle.sync_external(sys.lens_card_on);
    }

    fn panel_rect(ow: f32, oh: f32) -> Rect {
        let w = 660.0_f32.min(ow - 36.0);
        let h = 456.0_f32.min(oh - 96.0);
        Rect::from_center_size(vec2(ow * 0.5, (oh * 0.5).max(h * 0.5 + 52.0)), vec2(w, h))
    }

    fn sidebar_rect(p: Rect) -> Rect {
        Rect::from_min_size(vec2(p.min.x + 12.0, p.min.y + 12.0), vec2(168.0, p.height() - 24.0))
    }

    fn tab_rect(p: Rect, idx: usize) -> Rect {
        let sb = Self::sidebar_rect(p);
        Rect::from_min_size(vec2(sb.min.x + 8.0, sb.min.y + 46.0 + idx as f32 * 38.0), vec2(sb.width() - 16.0, 32.0))
    }

    fn content_rect(p: Rect) -> Rect {
        let sb = Self::sidebar_rect(p);
        let x = sb.max.x + 16.0;
        Rect::from_min_size(vec2(x, p.min.y + 16.0), vec2(p.max.x - x - 16.0, p.height() - 32.0))
    }

    fn close_btn_rect(p: Rect) -> Rect {
        Rect::from_min_size(vec2(p.max.x - 40.0, p.min.y + 14.0), vec2(26.0, 26.0))
    }

    fn row_rect(content: Rect, idx: usize) -> Rect {
        Rect::from_min_size(
            vec2(content.min.x, content.min.y + 46.0 + idx as f32 * 52.0),
            vec2(content.width(), 44.0),
        )
    }

    fn toggle_in_row(row: Rect, toggle: &LiquidToggle) -> Rect {
        let sz = toggle.track_size();
        Rect::from_min_size(vec2(row.max.x - sz.x - 10.0, row.center().y - sz.y * 0.5), sz)
    }

    fn slider_in_row(row: Rect) -> Rect {
        Rect::from_min_size(vec2(row.min.x + 150.0, row.center().y - 11.0), vec2((row.width() - 210.0).max(90.0), 22.0))
    }

    fn theme_btn_rect(row: Rect, idx: usize) -> Rect {
        let start = row.max.x - 216.0;
        Rect::from_min_size(vec2(start + idx as f32 * 70.0, row.center().y - 13.0), vec2(64.0, 26.0))
    }

    fn quality_btn_rect(row: Rect) -> Rect {
        Rect::from_min_size(vec2(row.max.x - 112.0, row.center().y - 13.0), vec2(102.0, 26.0))
    }

    fn save_btn_rect(content: Rect) -> Rect {
        Rect::from_min_size(vec2(content.max.x - 156.0, content.max.y - 34.0), vec2(156.0, 32.0))
    }

    pub fn tick(&mut self, ow: f32, oh: f32, dt: f32) -> bool {
        let mut m = false;
        let target = if self.open { 1.0 } else { 0.0 };
        let tune = if self.open { Tuning::new(0.26, 0.84) } else { Tuning::SNAP };
        m |= self.presence.step(target, tune, dt);
        if !self.is_visible() {
            return m;
        }
        let p = Self::panel_rect(ow, oh);
        let c = Self::content_rect(p);

        m |= self.close_btn.tick(Self::close_btn_rect(p), self.pointer, dt);
        m |= self.save_btn.tick(Self::save_btn_rect(c), self.pointer, dt);
        match self.tab {
            SettingsTab::Appearance => {
                let r0 = Self::row_rect(c, 0);
                for (i, b) in self.theme_btns.iter_mut().enumerate() {
                    m |= b.tick(Self::theme_btn_rect(r0, i), self.pointer, dt);
                }
                m |= self.quality_btn.tick(Self::quality_btn_rect(Self::row_rect(c, 1)), self.pointer, dt);
                m |= self.frost_slider.tick(Self::slider_in_row(Self::row_rect(c, 2)), dt);
                m |= self.app_blur_toggle.tick(dt);
                m |= self.blur_radius_slider.tick(Self::slider_in_row(Self::row_rect(c, 4)), dt);
            }
            SettingsTab::Layout => {
                m |= self.gap_inner_slider.tick(Self::slider_in_row(Self::row_rect(c, 0)), dt);
                m |= self.gap_outer_slider.tick(Self::slider_in_row(Self::row_rect(c, 1)), dt);
                m |= self.ratio_slider.tick(Self::slider_in_row(Self::row_rect(c, 2)), dt);
                m |= self.anim_toggle.tick(dt);
            }
            SettingsTab::TopBar => {
                m |= self.bar_ws_toggle.tick(dt);
                m |= self.bar_title_toggle.tick(dt);
                m |= self.bar_clock_toggle.tick(dt);
                m |= self.bar_vol_toggle.tick(dt);
                m |= self.bar_metrics_toggle.tick(dt);
            }
            SettingsTab::NetworkAudio => {
                m |= self.wifi_toggle.tick(dt);
                m |= self.bt_toggle.tick(dt);
                m |= self.vol_slider.tick(Self::slider_in_row(Self::row_rect(c, 2)), dt);
            }
            SettingsTab::System => {
                m |= self.xwl_toggle.tick(dt);
                m |= self.perf_toggle.tick(dt);
                m |= self.lens_toggle.tick(dt);
            }
        }
        m
    }

    pub fn on_motion(&mut self, pos: Vec2, ow: f32, oh: f32) -> (bool, Option<SettingsAction>) {
        self.pointer = pos;
        if !self.open && !self.is_dragging() {
            return (false, None);
        }
        let p = Self::panel_rect(ow, oh);
        let c = Self::content_rect(p);

        let mut dirty = false;
        let prev_hov = self.hovered_tab;
        self.hovered_tab = (0..TABS.len()).find(|&i| Self::tab_rect(p, i).contains(pos));
        if self.hovered_tab != prev_hov {
            dirty = true;
        }
        dirty |= self.close_btn.on_motion(pos, Self::close_btn_rect(p));
        dirty |= self.save_btn.on_motion(pos, Self::save_btn_rect(c));

        match self.tab {
            SettingsTab::Appearance => {
                let r0 = Self::row_rect(c, 0);
                for (i, b) in self.theme_btns.iter_mut().enumerate() {
                    dirty |= b.on_motion(pos, Self::theme_btn_rect(r0, i));
                }
                dirty |= self.quality_btn.on_motion(pos, Self::quality_btn_rect(Self::row_rect(c, 1)));
                let (d, v) = self.frost_slider.on_motion(pos, Self::slider_in_row(Self::row_rect(c, 2)));
                if d {
                    return (true, v.map(SettingsAction::SetFrost));
                }
                if self.app_blur_toggle.on_motion(pos, Self::toggle_in_row(Self::row_rect(c, 3), &self.app_blur_toggle)) {
                    return (true, None);
                }
                let (d, v) = self.blur_radius_slider.on_motion(pos, Self::slider_in_row(Self::row_rect(c, 4)));
                if d {
                    return (true, v.map(|x| SettingsAction::SetAppBlurRadius((x * 24.0).round())));
                }
            }
            SettingsTab::Layout => {
                let (d, v) = self.gap_inner_slider.on_motion(pos, Self::slider_in_row(Self::row_rect(c, 0)));
                if d {
                    return (true, v.map(|x| SettingsAction::SetGapInner((x * 32.0).round() as i32)));
                }
                let (d, v) = self.gap_outer_slider.on_motion(pos, Self::slider_in_row(Self::row_rect(c, 1)));
                if d {
                    return (true, v.map(|x| SettingsAction::SetGapOuter((x * 40.0).round() as i32)));
                }
                let (d, v) = self.ratio_slider.on_motion(pos, Self::slider_in_row(Self::row_rect(c, 2)));
                if d {
                    return (true, v.map(|x| SettingsAction::SetDefaultRatio(0.3 + x * 0.4)));
                }
                if self.anim_toggle.on_motion(pos, Self::toggle_in_row(Self::row_rect(c, 3), &self.anim_toggle)) {
                    return (true, None);
                }
            }
            SettingsTab::TopBar => {
                let toggles: [(&mut LiquidToggle, usize); 5] = [
                    (&mut self.bar_ws_toggle, 0),
                    (&mut self.bar_title_toggle, 1),
                    (&mut self.bar_clock_toggle, 2),
                    (&mut self.bar_vol_toggle, 3),
                    (&mut self.bar_metrics_toggle, 4),
                ];
                for (t, idx) in toggles {
                    let tr = Self::toggle_in_row(Self::row_rect(c, idx), t);
                    if t.on_motion(pos, tr) {
                        return (true, None);
                    }
                }
            }
            SettingsTab::NetworkAudio => {
                if self.wifi_toggle.on_motion(pos, Self::toggle_in_row(Self::row_rect(c, 0), &self.wifi_toggle))
                    || self.bt_toggle.on_motion(pos, Self::toggle_in_row(Self::row_rect(c, 1), &self.bt_toggle))
                {
                    return (true, None);
                }
                let (d, v) = self.vol_slider.on_motion(pos, Self::slider_in_row(Self::row_rect(c, 2)));
                if d {
                    return (true, v.map(SettingsAction::SetVolume));
                }
            }
            SettingsTab::System => {
                if self.xwl_toggle.on_motion(pos, Self::toggle_in_row(Self::row_rect(c, 0), &self.xwl_toggle))
                    || self.perf_toggle.on_motion(pos, Self::toggle_in_row(Self::row_rect(c, 1), &self.perf_toggle))
                    || self.lens_toggle.on_motion(pos, Self::toggle_in_row(Self::row_rect(c, 2), &self.lens_toggle))
                {
                    return (true, None);
                }
            }
        }
        (dirty, None)
    }

    pub fn on_button(
        &mut self,
        pressed: bool,
        pos: Vec2,
        ow: f32,
        oh: f32,
        cur_bar: BarPrefs,
    ) -> (bool, Option<SettingsAction>) {
        self.pointer = pos;
        if !self.open && !self.is_dragging() {
            return (false, None);
        }
        let p = Self::panel_rect(ow, oh);
        let c = Self::content_rect(p);

        // Close button & Save button.
        let (cc, cclick) = self.close_btn.on_button(pressed, pos, Self::close_btn_rect(p));
        if cc {
            if cclick {
                self.close();
            }
            return (true, None);
        }
        let (sc, sclick) = self.save_btn.on_button(pressed, pos, Self::save_btn_rect(c));
        if sc {
            return (true, sclick.then_some(SettingsAction::SaveConfig));
        }

        // Sidebar tabs.
        if pressed {
            for (idx, (tab, _)) in TABS.iter().enumerate() {
                if Self::tab_rect(p, idx).contains(pos) {
                    self.tab = *tab;
                    return (true, None);
                }
            }
        }

        match self.tab {
            SettingsTab::Appearance => {
                let r0 = Self::row_rect(c, 0);
                let themes = [GlassTheme::Dark, GlassTheme::Light, GlassTheme::Auto];
                for (i, (b, th)) in self.theme_btns.iter_mut().zip(themes).enumerate() {
                    let (cons, click) = b.on_button(pressed, pos, Self::theme_btn_rect(r0, i));
                    if cons {
                        return (true, click.then_some(SettingsAction::SetTheme(th)));
                    }
                }
                let (qc, qclick) = self.quality_btn.on_button(pressed, pos, Self::quality_btn_rect(Self::row_rect(c, 1)));
                if qc {
                    return (true, qclick.then_some(SettingsAction::CycleQuality));
                }
                let (fc, fv) = self.frost_slider.on_button(pressed, pos, Self::slider_in_row(Self::row_rect(c, 2)));
                if fc {
                    return (true, fv.map(SettingsAction::SetFrost));
                }
                let r3 = Self::toggle_in_row(Self::row_rect(c, 3), &self.app_blur_toggle);
                let (bc, bv) = self.app_blur_toggle.on_button(pressed, pos, r3);
                if bc {
                    return (true, bv.map(SettingsAction::SetAppBlur));
                }
                let (rc, rv) = self.blur_radius_slider.on_button(pressed, pos, Self::slider_in_row(Self::row_rect(c, 4)));
                if rc {
                    return (true, rv.map(|x| SettingsAction::SetAppBlurRadius((x * 24.0).round())));
                }
            }
            SettingsTab::Layout => {
                let (c0, v0) = self.gap_inner_slider.on_button(pressed, pos, Self::slider_in_row(Self::row_rect(c, 0)));
                if c0 {
                    return (true, v0.map(|x| SettingsAction::SetGapInner((x * 32.0).round() as i32)));
                }
                let (c1, v1) = self.gap_outer_slider.on_button(pressed, pos, Self::slider_in_row(Self::row_rect(c, 1)));
                if c1 {
                    return (true, v1.map(|x| SettingsAction::SetGapOuter((x * 40.0).round() as i32)));
                }
                let (c2, v2) = self.ratio_slider.on_button(pressed, pos, Self::slider_in_row(Self::row_rect(c, 2)));
                if c2 {
                    return (true, v2.map(|x| SettingsAction::SetDefaultRatio(0.3 + x * 0.4)));
                }
                let r3 = Self::toggle_in_row(Self::row_rect(c, 3), &self.anim_toggle);
                let (c3, v3) = self.anim_toggle.on_button(pressed, pos, r3);
                if c3 {
                    return (true, v3.map(SettingsAction::SetAnimateWindows));
                }
            }
            SettingsTab::TopBar => {
                let mut next = cur_bar;
                let r0 = Self::toggle_in_row(Self::row_rect(c, 0), &self.bar_ws_toggle);
                let (c0, v0) = self.bar_ws_toggle.on_button(pressed, pos, r0);
                if c0 {
                    if let Some(v) = v0 {
                        next.show_workspaces = v;
                        return (true, Some(SettingsAction::SetBarPrefs(next)));
                    }
                    return (true, None);
                }
                let r1 = Self::toggle_in_row(Self::row_rect(c, 1), &self.bar_title_toggle);
                let (c1, v1) = self.bar_title_toggle.on_button(pressed, pos, r1);
                if c1 {
                    if let Some(v) = v1 {
                        next.show_window_title = v;
                        return (true, Some(SettingsAction::SetBarPrefs(next)));
                    }
                    return (true, None);
                }
                let r2 = Self::toggle_in_row(Self::row_rect(c, 2), &self.bar_clock_toggle);
                let (c2, v2) = self.bar_clock_toggle.on_button(pressed, pos, r2);
                if c2 {
                    if let Some(v) = v2 {
                        next.show_clock = v;
                        return (true, Some(SettingsAction::SetBarPrefs(next)));
                    }
                    return (true, None);
                }
                let r3 = Self::toggle_in_row(Self::row_rect(c, 3), &self.bar_vol_toggle);
                let (c3, v3) = self.bar_vol_toggle.on_button(pressed, pos, r3);
                if c3 {
                    if let Some(v) = v3 {
                        next.show_volume = v;
                        return (true, Some(SettingsAction::SetBarPrefs(next)));
                    }
                    return (true, None);
                }
                let r4 = Self::toggle_in_row(Self::row_rect(c, 4), &self.bar_metrics_toggle);
                let (c4, v4) = self.bar_metrics_toggle.on_button(pressed, pos, r4);
                if c4 {
                    if let Some(v) = v4 {
                        next.show_metrics = v;
                        return (true, Some(SettingsAction::SetBarPrefs(next)));
                    }
                    return (true, None);
                }
            }
            SettingsTab::NetworkAudio => {
                let r0 = Self::toggle_in_row(Self::row_rect(c, 0), &self.wifi_toggle);
                let (c0, v0) = self.wifi_toggle.on_button(pressed, pos, r0);
                if c0 {
                    return (true, v0.map(|_| SettingsAction::ToggleWifi));
                }
                let r1 = Self::toggle_in_row(Self::row_rect(c, 1), &self.bt_toggle);
                let (c1, v1) = self.bt_toggle.on_button(pressed, pos, r1);
                if c1 {
                    return (true, v1.map(|_| SettingsAction::ToggleBluetooth));
                }
                let (c2, v2) = self.vol_slider.on_button(pressed, pos, Self::slider_in_row(Self::row_rect(c, 2)));
                if c2 {
                    return (true, v2.map(SettingsAction::SetVolume));
                }
            }
            SettingsTab::System => {
                let r0 = Self::toggle_in_row(Self::row_rect(c, 0), &self.xwl_toggle);
                let (c0, v0) = self.xwl_toggle.on_button(pressed, pos, r0);
                if c0 {
                    return (true, v0.map(SettingsAction::SetXWayland));
                }
                let r1 = Self::toggle_in_row(Self::row_rect(c, 1), &self.perf_toggle);
                let (c1, v1) = self.perf_toggle.on_button(pressed, pos, r1);
                if c1 {
                    return (true, v1.map(|_| SettingsAction::TogglePerfHud));
                }
                let r2 = Self::toggle_in_row(Self::row_rect(c, 2), &self.lens_toggle);
                let (c2, v2) = self.lens_toggle.on_button(pressed, pos, r2);
                if c2 {
                    return (true, v2.map(|_| SettingsAction::ToggleLensCard));
                }
            }
        }

        if pressed {
            if !p.contains(pos) {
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
        ow: f32,
        oh: f32,
        darkness: f32,
        st: &SettingsState,
        sys: &SystemStatus,
        perf: &PerfSnapshot,
        base_glass: &mut Vec<Glass>,
        base_ui: &mut Vec<UiCmd>,
        lens_glass: &mut Vec<Glass>,
    ) {
        let p = self.presence.value.clamp(0.0, 1.0);
        if p <= 0.01 {
            return;
        }

        let base_r = Self::panel_rect(ow, oh);
        let scale = lerp(0.94, 1.0, p);
        let rect = base_r.scale_from_center(scale, scale);

        base_glass.push(
            Glass::new(rect, Corner::Radius(24.0), Material::THICK)
                .id(SETTINGS_GLASS_ID)
                .presence(p),
        );

        let ink = |a: f32| {
            let v = lerp(0.08, 0.96, darkness);
            Color::rgba(v, v, v, a * p)
        };
        let row_fill = Color::rgba(1.0, 1.0, 1.0, lerp(0.32, 0.08, darkness) * p);

        // Left navigation sidebar surface.
        let sb = Self::sidebar_rect(base_r);
        base_ui.push(UiCmd::Rect {
            rect: sb,
            corner: Corner::Radius(16.0),
            color: Color::rgba(1.0, 1.0, 1.0, lerp(0.24, 0.06, darkness) * p),
            color2: None,
            gradient_dir: Vec2::ZERO,
            stroke: 0.0,
            soft: 0.0,
        });
        base_ui.push(UiCmd::Text {
            text: "Vitra Settings".into(),
            pos: vec2(sb.min.x + 14.0, sb.min.y + 24.0),
            size: 14.0,
            color: ink(0.96),
            align: TextAlign::Left,
        });

        for (idx, (tab, label)) in TABS.iter().enumerate() {
            let tr = Self::tab_rect(base_r, idx);
            let is_sel = *tab == self.tab;
            let is_hov = self.hovered_tab == Some(idx);
            if is_sel || is_hov {
                let col = if is_sel {
                    Color::rgba(0.14, 0.54, 1.0, lerp(0.82, 0.72, darkness) * p)
                } else {
                    Color::rgba(1.0, 1.0, 1.0, lerp(0.36, 0.12, darkness) * p)
                };
                base_ui.push(UiCmd::Rect {
                    rect: tr,
                    corner: Corner::Radius(10.0),
                    color: col,
                    color2: None,
                    gradient_dir: Vec2::ZERO,
                    stroke: 0.0,
                    soft: 0.0,
                });
            }
            base_ui.push(UiCmd::Text {
                text: (*label).into(),
                pos: vec2(tr.min.x + 12.0, tr.center().y),
                size: 12.5,
                color: if is_sel { Color::rgba(1.0, 1.0, 1.0, 0.98 * p) } else { ink(0.88) },
                align: TextAlign::Left,
            });
        }

        // Sidebar footer version tag.
        base_ui.push(UiCmd::Text {
            text: "Vitra v0.3.0".into(),
            pos: vec2(sb.center().x, sb.max.y - 16.0),
            size: 10.5,
            color: ink(0.45),
            align: TextAlign::Center,
        });

        // Content header + Close button.
        let c = Self::content_rect(base_r);
        let tab_title = TABS[self.tab as usize].1;
        base_ui.push(UiCmd::Text {
            text: tab_title.into(),
            pos: vec2(c.min.x + 2.0, c.min.y + 18.0),
            size: 17.0,
            color: ink(0.98),
            align: TextAlign::Left,
        });
        self.close_btn.emit(
            Self::close_btn_rect(base_r),
            Corner::Capsule,
            "x",
            12.0,
            ButtonKind::Glass,
            darkness,
            p,
            base_ui,
        );

        let draw_row_bg = |row: Rect, label: &'static str, base_ui: &mut Vec<UiCmd>| {
            base_ui.push(UiCmd::Rect {
                rect: row,
                corner: Corner::Radius(12.0),
                color: row_fill,
                color2: None,
                gradient_dir: Vec2::ZERO,
                stroke: 0.0,
                soft: 0.0,
            });
            base_ui.push(UiCmd::Text {
                text: label.into(),
                pos: vec2(row.min.x + 12.0, row.center().y),
                size: 12.5,
                color: ink(0.94),
                align: TextAlign::Left,
            });
        };

        match self.tab {
            SettingsTab::Appearance => {
                let r0 = Self::row_rect(c, 0);
                draw_row_bg(r0, "Theme Mode", base_ui);
                let themes = [
                    (GlassTheme::Dark, "Dark"),
                    (GlassTheme::Light, "Light"),
                    (GlassTheme::Auto, "Auto"),
                ];
                for (i, (th, name)) in themes.into_iter().enumerate() {
                    let kind = if st.theme == th { ButtonKind::Prominent } else { ButtonKind::Glass };
                    self.theme_btns[i].emit(
                        Self::theme_btn_rect(r0, i),
                        Corner::Capsule,
                        name,
                        11.2,
                        kind,
                        darkness,
                        p,
                        base_ui,
                    );
                }

                let r1 = Self::row_rect(c, 1);
                draw_row_bg(r1, "Glass Quality", base_ui);
                self.quality_btn.emit(
                    Self::quality_btn_rect(r1),
                    Corner::Capsule,
                    format!("{:?}", st.quality),
                    11.5,
                    ButtonKind::Glass,
                    darkness,
                    p,
                    base_ui,
                );

                let r2 = Self::row_rect(c, 2);
                draw_row_bg(r2, "Glass Frost", base_ui);
                self.frost_slider.emit(Self::slider_in_row(r2), darkness, base_ui, lens_glass);
                base_ui.push(UiCmd::Text {
                    text: format!("{}%", (st.frost * 100.0).round() as u32).into(),
                    pos: vec2(r2.max.x - 12.0, r2.center().y),
                    size: 11.5,
                    color: ink(0.75),
                    align: TextAlign::Right,
                });

                let r3 = Self::row_rect(c, 3);
                draw_row_bg(r3, "App Window Blur", base_ui);
                self.app_blur_toggle.emit(Self::toggle_in_row(r3, &self.app_blur_toggle), darkness, p, base_ui, lens_glass);

                let r4 = Self::row_rect(c, 4);
                draw_row_bg(r4, "App Blur Radius", base_ui);
                self.blur_radius_slider.emit(Self::slider_in_row(r4), darkness, base_ui, lens_glass);
                base_ui.push(UiCmd::Text {
                    text: format!("{}px", st.app_blur_radius.round() as i32).into(),
                    pos: vec2(r4.max.x - 12.0, r4.center().y),
                    size: 11.5,
                    color: ink(0.75),
                    align: TextAlign::Right,
                });
            }
            SettingsTab::Layout => {
                let r0 = Self::row_rect(c, 0);
                draw_row_bg(r0, "Inner Window Gap", base_ui);
                self.gap_inner_slider.emit(Self::slider_in_row(r0), darkness, base_ui, lens_glass);
                base_ui.push(UiCmd::Text {
                    text: format!("{}px", st.gap_inner).into(),
                    pos: vec2(r0.max.x - 12.0, r0.center().y),
                    size: 11.5,
                    color: ink(0.75),
                    align: TextAlign::Right,
                });

                let r1 = Self::row_rect(c, 1);
                draw_row_bg(r1, "Outer Margin", base_ui);
                self.gap_outer_slider.emit(Self::slider_in_row(r1), darkness, base_ui, lens_glass);
                base_ui.push(UiCmd::Text {
                    text: format!("{}px", st.gap_outer).into(),
                    pos: vec2(r1.max.x - 12.0, r1.center().y),
                    size: 11.5,
                    color: ink(0.75),
                    align: TextAlign::Right,
                });

                let r2 = Self::row_rect(c, 2);
                draw_row_bg(r2, "Default Split Ratio", base_ui);
                self.ratio_slider.emit(Self::slider_in_row(r2), darkness, base_ui, lens_glass);
                base_ui.push(UiCmd::Text {
                    text: format!("{}%", (st.default_ratio * 100.0).round() as u32).into(),
                    pos: vec2(r2.max.x - 12.0, r2.center().y),
                    size: 11.5,
                    color: ink(0.75),
                    align: TextAlign::Right,
                });

                let r3 = Self::row_rect(c, 3);
                draw_row_bg(r3, "Window Springs", base_ui);
                self.anim_toggle.emit(Self::toggle_in_row(r3, &self.anim_toggle), darkness, p, base_ui, lens_glass);
            }
            SettingsTab::TopBar => {
                let items: [(&'static str, &LiquidToggle); 5] = [
                    ("Dynamic Workspaces", &self.bar_ws_toggle),
                    ("Active Window Title", &self.bar_title_toggle),
                    ("Clock & Date", &self.bar_clock_toggle),
                    ("PipeWire Volume Slider", &self.bar_vol_toggle),
                    ("Layout Mode & GPU ms", &self.bar_metrics_toggle),
                ];
                for (i, (label, toggle)) in items.into_iter().enumerate() {
                    let row = Self::row_rect(c, i);
                    draw_row_bg(row, label, base_ui);
                    toggle.emit(Self::toggle_in_row(row, toggle), darkness, p, base_ui, lens_glass);
                }
            }
            SettingsTab::NetworkAudio => {
                let r0 = Self::row_rect(c, 0);
                draw_row_bg(r0, "Wi-Fi Radio", base_ui);
                self.wifi_toggle.emit(Self::toggle_in_row(r0, &self.wifi_toggle), darkness, p, base_ui, lens_glass);

                let r1 = Self::row_rect(c, 1);
                draw_row_bg(r1, "Bluetooth Power", base_ui);
                self.bt_toggle.emit(Self::toggle_in_row(r1, &self.bt_toggle), darkness, p, base_ui, lens_glass);

                let r2 = Self::row_rect(c, 2);
                draw_row_bg(r2, "Output Volume", base_ui);
                self.vol_slider.emit(Self::slider_in_row(r2), darkness, base_ui, lens_glass);
                base_ui.push(UiCmd::Text {
                    text: format!("{}%", (self.vol_slider.value * 100.0).round() as u32).into(),
                    pos: vec2(r2.max.x - 12.0, r2.center().y),
                    size: 11.5,
                    color: ink(0.75),
                    align: TextAlign::Right,
                });
            }
            SettingsTab::System => {
                let r0 = Self::row_rect(c, 0);
                draw_row_bg(r0, "Native XWayland (on start)", base_ui);
                self.xwl_toggle.emit(Self::toggle_in_row(r0, &self.xwl_toggle), darkness, p, base_ui, lens_glass);

                let r1 = Self::row_rect(c, 1);
                draw_row_bg(r1, "Live Performance HUD", base_ui);
                self.perf_toggle.emit(Self::toggle_in_row(r1, &self.perf_toggle), darkness, p, base_ui, lens_glass);

                let r2 = Self::row_rect(c, 2);
                draw_row_bg(r2, "Optical Lens Card", base_ui);
                self.lens_toggle.emit(Self::toggle_in_row(r2, &self.lens_toggle), darkness, p, base_ui, lens_glass);

                let info_r = Rect::from_min_size(vec2(c.min.x, Self::row_rect(c, 3).min.y), vec2(c.width(), 88.0));
                base_ui.push(UiCmd::Rect {
                    rect: info_r,
                    corner: Corner::Radius(12.0),
                    color: row_fill,
                    color2: None,
                    gradient_dir: Vec2::ZERO,
                    stroke: 0.0,
                    soft: 0.0,
                });
                let gpu = sys
                    .gpu_ms
                    .map(|ms| format!("{ms:.2} ms"))
                    .unwrap_or_else(|| "0.00 ms".into());
                let xwl_s = if perf.xwayland_active { "Active" } else { "Off" };
                base_ui.push(UiCmd::Text {
                    text: format!(
                        "Displays: {}  ·  XWayland: {xwl_s}  ·  RAM: {:.1} MiB  ·  GPU: {gpu}",
                        perf.outputs_count, perf.rss_mb
                    )
                    .into(),
                    pos: vec2(info_r.min.x + 12.0, info_r.min.y + 26.0),
                    size: 11.5,
                    color: ink(0.86),
                    align: TextAlign::Left,
                });
                base_ui.push(UiCmd::Text {
                    text: "Online Accounts & Password Vaults (Bitwarden / Proton) planned for v0.4".into(),
                    pos: vec2(info_r.min.x + 12.0, info_r.min.y + 56.0),
                    size: 11.0,
                    color: ink(0.55),
                    align: TextAlign::Left,
                });
            }
        }

        // Bottom bar: status hint + Save to vitra.toml button.
        base_ui.push(UiCmd::Text {
            text: "Changes apply live  ·  ~/.config/vitra/vitra.toml".into(),
            pos: vec2(c.min.x + 2.0, c.max.y - 18.0),
            size: 11.0,
            color: ink(0.55),
            align: TextAlign::Left,
        });
        self.save_btn.emit(
            Self::save_btn_rect(c),
            Corner::Capsule,
            "Save Preferences",
            11.8,
            ButtonKind::Prominent,
            darkness,
            p,
            base_ui,
        );
    }
}
