//! Native Liquid Glass System Settings panel (`Mod + ,` / Control Center / `vitrac settings`).
//!
//! Built 100% from reusable `vitra-glass` optical widgets (`LiquidToggle`, `LiquidButton`,
//! `LiquidSlider`, `LiquidScrollArea`, `UiCmd::Icon`) with a clean left sidebar and
//! live-applied, persistent settings across:
//! 1. **Appearance** (Harmonized Theme Dark/Light/Auto, Quality, Frost, macOS Window Corners, Cursor Size, App Blur)
//! 2. **Wallpaper** (Match Theme to Wallpaper toggle + scrollable Liquid Glass thumbnail gallery viewer)
//! 3. **Layout** (Inner Gap, Outer Margin, BSP Split Ratio, Window Animations)
//! 4. **Top Bar** (Customize visible Top Bar modules: Workspaces, Window Title, Clock, Volume, Metrics)
//! 5. **Network & Sound** (Wi-Fi, Bluetooth, PipeWire Output Volume)
//! 6. **System** (Native XWayland, Live Perf HUD, Optical Lens Card, Save to `vitra.toml`, telemetry)

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use vitra_glass::{
    AnimationStyle, ButtonKind, Color, Corner, Glass, GlassTheme, LiquidButton, LiquidScrollArea,
    LiquidToggle, Material, Quality, Rect, Spring, TextAlign, UiCmd, Vec2, lerp, vec2,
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
#[derive(Clone, Debug)]
pub struct SettingsState {
    pub theme: GlassTheme,
    pub quality: Quality,
    pub frost: f32,
    pub window_corner_radius: f32,
    pub cursor_size: u32,
    pub app_blur: bool,
    pub app_blur_radius: f32,
    pub auto_theme_from_wallpaper: bool,
    pub animation_style: AnimationStyle,
    pub active_wallpaper: Option<String>,
    pub wallpaper_dir: Option<String>,
    pub gap_inner: i32,
    pub gap_outer: i32,
    pub default_ratio: f32,
    pub animate_windows: bool,
    pub mouse_sensitivity: f32,
    pub mouse_flat_accel: bool,
    pub tap_to_click: bool,
    pub natural_scroll: bool,
    pub repeat_rate: i32,
    pub night_light: bool,
    pub night_light_temp: u32,
    pub idle_lock_secs: u32,
    pub idle_dpms_secs: u32,
    pub xwayland: bool,
    pub bar: BarPrefs,
}

impl Default for SettingsState {
    fn default() -> Self {
        Self {
            theme: GlassTheme::Dark,
            quality: Quality::Auto,
            frost: 0.5,
            window_corner_radius: 12.0,
            cursor_size: 24,
            app_blur: true,
            app_blur_radius: 10.0,
            auto_theme_from_wallpaper: false,
            animation_style: AnimationStyle::Bloom,
            active_wallpaper: None,
            wallpaper_dir: None,
            gap_inner: 10,
            gap_outer: 14,
            default_ratio: 0.5,
            animate_windows: true,
            mouse_sensitivity: 0.0,
            mouse_flat_accel: false,
            tap_to_click: true,
            natural_scroll: true,
            repeat_rate: 35,
            night_light: false,
            night_light_temp: 4200,
            idle_lock_secs: 0,
            idle_dpms_secs: 0,
            xwayland: true,
            bar: BarPrefs::default(),
        }
    }
}

/// Live setting mutations emitted back to `vitra-compositor`.
#[derive(Clone, Debug, PartialEq)]
pub enum SettingsAction {
    SetTheme(GlassTheme),
    CycleQuality,
    SetFrost(f32),
    SetWindowCornerRadius(f32),
    SetCursorSize(u32),
    SetAppBlur(bool),
    SetAppBlurRadius(f32),
    SetAutoThemeFromWallpaper(bool),
    SetAnimationStyle(AnimationStyle),
    SetWallpaper(Option<String>),
    SetGapInner(i32),
    SetGapOuter(i32),
    SetDefaultRatio(f32),
    SetAnimateWindows(bool),
    SetMouseSensitivity(f32),
    SetMouseFlatAccel(bool),
    SetTapToClick(bool),
    SetNaturalScroll(bool),
    SetRepeatRate(i32),
    SetNightLight(bool),
    SetNightLightTemp(u32),
    CycleIdleLock,
    CycleIdleDpms,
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
    Wallpaper = 1,
    Layout = 2,
    Input = 3,
    DisplayPower = 4,
    TopBar = 5,
    NetworkAudio = 6,
    System = 7,
}

const TABS: [(SettingsTab, &str); 8] = [
    (SettingsTab::Appearance, "Appearance"),
    (SettingsTab::Wallpaper, "Wallpaper"),
    (SettingsTab::Layout, "Layout"),
    (SettingsTab::Input, "Input"),
    (SettingsTab::DisplayPower, "Display & Power"),
    (SettingsTab::TopBar, "Top Bar"),
    (SettingsTab::NetworkAudio, "Network & Sound"),
    (SettingsTab::System, "System"),
];

#[derive(Clone, Debug)]
struct WallpaperEntry {
    label: String,
    /// `None` = built-in procedural Tahoe shader; `Some(abs_path)` = image file.
    path: Option<String>,
    /// Pre-formatted `"cover:<path>"` key for zero-allocation `UiCmd::Icon` emission.
    thumb_key: Option<String>,
}

pub struct LiquidSettings {
    pub open: bool,
    tab: SettingsTab,
    presence: Spring,
    pointer: Vec2,
    hovered_tab: Option<usize>,

    // Wallpaper gallery state (lazily scanned on first open / Refresh click).
    wallpapers: Vec<WallpaperEntry>,
    wallpapers_loaded: bool,
    wallpaper_folder_label: String,
    hovered_wp: Option<usize>,
    wp_scroll: LiquidScrollArea,

    // Reusable native vitra-glass controls.
    close_btn: LiquidButton,
    theme_btns: [LiquidButton; 3],
    anim_style_btns: [LiquidButton; 4],
    quality_btn: LiquidButton,
    wp_refresh_btn: LiquidButton,
    idle_lock_btn: LiquidButton,
    idle_dpms_btn: LiquidButton,
    save_btn: LiquidButton,

    frost_slider: LiquidSlider,
    corner_slider: LiquidSlider,
    cursor_slider: LiquidSlider,
    gap_inner_slider: LiquidSlider,
    gap_outer_slider: LiquidSlider,
    ratio_slider: LiquidSlider,
    mouse_sens_slider: LiquidSlider,
    repeat_rate_slider: LiquidSlider,
    night_temp_slider: LiquidSlider,
    vol_slider: LiquidSlider,

    app_blur_toggle: LiquidToggle,
    auto_wp_theme_toggle: LiquidToggle,
    anim_toggle: LiquidToggle,
    flat_accel_toggle: LiquidToggle,
    tap_click_toggle: LiquidToggle,
    nat_scroll_toggle: LiquidToggle,
    night_light_toggle: LiquidToggle,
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
            wallpapers: Vec::new(),
            wallpapers_loaded: false,
            wallpaper_folder_label: "~/Pictures/Wallpapers".into(),
            hovered_wp: None,
            wp_scroll: LiquidScrollArea::new(),
            close_btn: LiquidButton::new(),
            theme_btns: [LiquidButton::new(); 3],
            anim_style_btns: [LiquidButton::new(); 4],
            quality_btn: LiquidButton::new(),
            wp_refresh_btn: LiquidButton::new(),
            idle_lock_btn: LiquidButton::new(),
            idle_dpms_btn: LiquidButton::new(),
            save_btn: LiquidButton::new(),
            frost_slider: LiquidSlider::new(state.frost, dummy),
            corner_slider: LiquidSlider::new((state.window_corner_radius / 24.0).clamp(0.0, 1.0), dummy),
            cursor_slider: LiquidSlider::new(((state.cursor_size as f32 - 18.0) / 30.0).clamp(0.0, 1.0), dummy),
            gap_inner_slider: LiquidSlider::new((state.gap_inner as f32 / 32.0).clamp(0.0, 1.0), dummy),
            gap_outer_slider: LiquidSlider::new((state.gap_outer as f32 / 40.0).clamp(0.0, 1.0), dummy),
            ratio_slider: LiquidSlider::new(((state.default_ratio - 0.3) / 0.4).clamp(0.0, 1.0), dummy),
            mouse_sens_slider: LiquidSlider::new(((state.mouse_sensitivity + 1.0) * 0.5).clamp(0.0, 1.0), dummy),
            repeat_rate_slider: LiquidSlider::new(((state.repeat_rate as f32 - 15.0) / 45.0).clamp(0.0, 1.0), dummy),
            night_temp_slider: LiquidSlider::new(((state.night_light_temp as f32 - 2700.0) / 3800.0).clamp(0.0, 1.0), dummy),
            vol_slider: LiquidSlider::new(initial_vol, dummy),
            app_blur_toggle: LiquidToggle::new(state.app_blur, 0.82).with_tint(LiquidToggle::APPLE_BLUE),
            auto_wp_theme_toggle: LiquidToggle::new(state.auto_theme_from_wallpaper, 0.82)
                .with_tint(LiquidToggle::APPLE_GREEN),
            anim_toggle: LiquidToggle::new(state.animate_windows, 0.82).with_tint(LiquidToggle::APPLE_GREEN),
            flat_accel_toggle: LiquidToggle::new(state.mouse_flat_accel, 0.82).with_tint(LiquidToggle::APPLE_BLUE),
            tap_click_toggle: LiquidToggle::new(state.tap_to_click, 0.82).with_tint(LiquidToggle::APPLE_GREEN),
            nat_scroll_toggle: LiquidToggle::new(state.natural_scroll, 0.82).with_tint(LiquidToggle::APPLE_BLUE),
            night_light_toggle: LiquidToggle::new(state.night_light, 0.82).with_tint(Color::rgba(0.95, 0.58, 0.18, 1.0)),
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
            || self.corner_slider.is_dragging()
            || self.cursor_slider.is_dragging()
            || self.gap_inner_slider.is_dragging()
            || self.gap_outer_slider.is_dragging()
            || self.ratio_slider.is_dragging()
            || self.mouse_sens_slider.is_dragging()
            || self.repeat_rate_slider.is_dragging()
            || self.night_temp_slider.is_dragging()
            || self.vol_slider.is_dragging()
            || self.app_blur_toggle.is_dragging()
            || self.auto_wp_theme_toggle.is_dragging()
            || self.anim_toggle.is_dragging()
            || self.flat_accel_toggle.is_dragging()
            || self.tap_click_toggle.is_dragging()
            || self.nat_scroll_toggle.is_dragging()
            || self.night_light_toggle.is_dragging()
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

    pub fn open_tab(&mut self, tab: SettingsTab) {
        self.tab = tab;
        self.open = true;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.close_btn.cancel();
        self.quality_btn.cancel();
        self.wp_refresh_btn.cancel();
        self.save_btn.cancel();
        for b in &mut self.theme_btns {
            b.cancel();
        }
        for b in &mut self.anim_style_btns {
            b.cancel();
        }
    }

    fn ensure_wallpapers_loaded(&mut self, custom_dir: Option<&str>) {
        if self.wallpapers_loaded {
            return;
        }
        self.reload_wallpapers(custom_dir);
    }

    pub fn reload_wallpapers(&mut self, custom_dir: Option<&str>) {
        let (list, folder_label) = scan_wallpaper_gallery(custom_dir);
        self.wallpapers = list;
        self.wallpaper_folder_label = folder_label;
        self.wallpapers_loaded = true;
        self.wp_scroll.reset();
    }

    pub fn sync_external(&mut self, st: &SettingsState, sys: &SystemStatus, vol: f32, perf_on: bool) {
        if self.tab == SettingsTab::Wallpaper {
            self.ensure_wallpapers_loaded(st.wallpaper_dir.as_deref());
        }
        if !self.frost_slider.is_dragging() {
            self.frost_slider.set_value_external(st.frost);
        }
        if !self.corner_slider.is_dragging() {
            self.corner_slider
                .set_value_external((st.window_corner_radius / 24.0).clamp(0.0, 1.0));
        }
        if !self.cursor_slider.is_dragging() {
            self.cursor_slider
                .set_value_external(((st.cursor_size as f32 - 18.0) / 30.0).clamp(0.0, 1.0));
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
        if !self.mouse_sens_slider.is_dragging() {
            self.mouse_sens_slider
                .set_value_external(((st.mouse_sensitivity + 1.0) * 0.5).clamp(0.0, 1.0));
        }
        if !self.repeat_rate_slider.is_dragging() {
            self.repeat_rate_slider
                .set_value_external(((st.repeat_rate as f32 - 15.0) / 45.0).clamp(0.0, 1.0));
        }
        if !self.night_temp_slider.is_dragging() {
            self.night_temp_slider
                .set_value_external(((st.night_light_temp as f32 - 2700.0) / 3800.0).clamp(0.0, 1.0));
        }
        if !self.vol_slider.is_dragging() {
            self.vol_slider.set_value_external(vol);
        }
        self.app_blur_toggle.sync_external(st.app_blur);
        self.auto_wp_theme_toggle
            .sync_external(st.auto_theme_from_wallpaper);
        self.anim_toggle.sync_external(st.animate_windows);
        self.flat_accel_toggle.sync_external(st.mouse_flat_accel);
        self.tap_click_toggle.sync_external(st.tap_to_click);
        self.nat_scroll_toggle.sync_external(st.natural_scroll);
        self.night_light_toggle.sync_external(st.night_light);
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
        let w = 688.0_f32.min(ow - 32.0);
        let h = 508.0_f32.min(oh - 84.0);
        Rect::from_center_size(vec2(ow * 0.5, (oh * 0.5).max(h * 0.5 + 52.0)), vec2(w, h))
    }

    fn sidebar_rect(p: Rect) -> Rect {
        Rect::from_min_size(vec2(p.min.x + 12.0, p.min.y + 12.0), vec2(168.0, p.height() - 24.0))
    }

    fn tab_rect(p: Rect, idx: usize) -> Rect {
        let sb = Self::sidebar_rect(p);
        Rect::from_min_size(
            vec2(sb.min.x + 8.0, sb.min.y + 46.0 + idx as f32 * 38.0),
            vec2(sb.width() - 16.0, 32.0),
        )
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
            vec2(content.min.x, content.min.y + 44.0 + idx as f32 * 50.0),
            vec2(content.width(), 42.0),
        )
    }

    fn toggle_in_row(row: Rect, toggle: &LiquidToggle) -> Rect {
        let sz = toggle.track_size();
        Rect::from_min_size(vec2(row.max.x - sz.x - 10.0, row.center().y - sz.y * 0.5), sz)
    }

    fn slider_in_row(row: Rect) -> Rect {
        Rect::from_min_size(
            vec2(row.min.x + 150.0, row.center().y - 11.0),
            vec2((row.width() - 210.0).max(90.0), 22.0),
        )
    }

    fn theme_btn_rect(row: Rect, idx: usize) -> Rect {
        let start = row.max.x - 216.0;
        Rect::from_min_size(vec2(start + idx as f32 * 70.0, row.center().y - 13.0), vec2(64.0, 26.0))
    }

    fn anim_style_btn_rect(row: Rect, idx: usize) -> Rect {
        let bw = 64.0;
        let gap = 6.0;
        let total = 4.0 * bw + 3.0 * gap;
        let start = row.max.x - total - 10.0;
        Rect::from_min_size(
            vec2(start + idx as f32 * (bw + gap), row.center().y - 13.0),
            vec2(bw, 26.0),
        )
    }

    fn quality_btn_rect(row: Rect) -> Rect {
        Rect::from_min_size(vec2(row.max.x - 112.0, row.center().y - 13.0), vec2(102.0, 26.0))
    }

    fn wp_refresh_btn_rect(content: Rect) -> Rect {
        Rect::from_min_size(vec2(content.max.x - 86.0, content.min.y + 96.0), vec2(86.0, 24.0))
    }

    fn wp_gallery_rect(content: Rect) -> Rect {
        let top = content.min.y + 128.0;
        let bottom = content.max.y - 44.0;
        Rect::from_min_max(vec2(content.min.x, top), vec2(content.max.x, (bottom).max(top + 100.0)))
    }

    fn wp_card_metrics(gallery: Rect) -> (usize, f32, f32, f32) {
        const COLS: usize = 3;
        const GAP: f32 = 10.0;
        let card_w = ((gallery.width() - 10.0 - GAP * (COLS as f32 - 1.0)) / COLS as f32).max(90.0);
        let thumb_h = (card_w * 0.625).round(); // crisp 16:10 aspect
        let card_h = thumb_h + 20.0;
        (COLS, card_w, card_h, GAP)
    }

    fn wp_card_rect(&self, gallery: Rect, idx: usize) -> Rect {
        let (cols, cw, ch, gap) = Self::wp_card_metrics(gallery);
        let col = idx % cols;
        let row = idx / cols;
        let x = gallery.min.x + col as f32 * (cw + gap);
        let y = gallery.min.y + row as f32 * (ch + gap) - self.wp_scroll.offset.value;
        Rect::from_min_size(vec2(x, y), vec2(cw, ch))
    }

    fn wp_content_height(&self, gallery: Rect) -> f32 {
        let (cols, _, ch, gap) = Self::wp_card_metrics(gallery);
        let rows = self.wallpapers.len().div_ceil(cols);
        if rows == 0 {
            0.0
        } else {
            rows as f32 * ch + (rows.saturating_sub(1)) as f32 * gap
        }
    }

    fn save_btn_rect(content: Rect) -> Rect {
        Rect::from_min_size(vec2(content.max.x - 156.0, content.max.y - 34.0), vec2(156.0, 32.0))
    }

    pub fn on_scroll(&mut self, delta_y: f32, pos: Vec2, ow: f32, oh: f32) -> bool {
        if !self.open || self.tab != SettingsTab::Wallpaper {
            return false;
        }
        let p = Self::panel_rect(ow, oh);
        let c = Self::content_rect(p);
        let g = Self::wp_gallery_rect(c);
        if !g.contains(pos) {
            return false;
        }
        self.wp_scroll.set_bounds(self.wp_content_height(g), g.height());
        self.wp_scroll.scroll_by(delta_y * 28.0);
        true
    }

    pub fn tick(&mut self, ow: f32, oh: f32, dt: f32) -> bool {
        let mut m = vitra_glass::active_animation_style().step_presence(&mut self.presence, self.open, dt);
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
                m |= self.corner_slider.tick(Self::slider_in_row(Self::row_rect(c, 3)), dt);
                m |= self.cursor_slider.tick(Self::slider_in_row(Self::row_rect(c, 4)), dt);
                m |= self.app_blur_toggle.tick(dt);
                let r6 = Self::row_rect(c, 6);
                for (i, b) in self.anim_style_btns.iter_mut().enumerate() {
                    m |= b.tick(Self::anim_style_btn_rect(r6, i), self.pointer, dt);
                }
            }
            SettingsTab::Wallpaper => {
                m |= self.auto_wp_theme_toggle.tick(dt);
                m |= self.wp_refresh_btn.tick(Self::wp_refresh_btn_rect(c), self.pointer, dt);
                let g = Self::wp_gallery_rect(c);
                self.wp_scroll.set_bounds(self.wp_content_height(g), g.height());
                m |= self.wp_scroll.tick(dt);
            }
            SettingsTab::Layout => {
                m |= self.gap_inner_slider.tick(Self::slider_in_row(Self::row_rect(c, 0)), dt);
                m |= self.gap_outer_slider.tick(Self::slider_in_row(Self::row_rect(c, 1)), dt);
                m |= self.ratio_slider.tick(Self::slider_in_row(Self::row_rect(c, 2)), dt);
                m |= self.anim_toggle.tick(dt);
            }
            SettingsTab::Input => {
                m |= self.mouse_sens_slider.tick(Self::slider_in_row(Self::row_rect(c, 0)), dt);
                m |= self.flat_accel_toggle.tick(dt);
                m |= self.tap_click_toggle.tick(dt);
                m |= self.nat_scroll_toggle.tick(dt);
                m |= self.repeat_rate_slider.tick(Self::slider_in_row(Self::row_rect(c, 4)), dt);
            }
            SettingsTab::DisplayPower => {
                m |= self.night_light_toggle.tick(dt);
                m |= self.night_temp_slider.tick(Self::slider_in_row(Self::row_rect(c, 1)), dt);
                m |= self.idle_lock_btn.tick(Self::quality_btn_rect(Self::row_rect(c, 2)), self.pointer, dt);
                m |= self.idle_dpms_btn.tick(Self::quality_btn_rect(Self::row_rect(c, 3)), self.pointer, dt);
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
                let (d, v) = self.corner_slider.on_motion(pos, Self::slider_in_row(Self::row_rect(c, 3)));
                if d {
                    return (true, v.map(|x| SettingsAction::SetWindowCornerRadius((x * 24.0).round())));
                }
                let (d, v) = self.cursor_slider.on_motion(pos, Self::slider_in_row(Self::row_rect(c, 4)));
                if d {
                    return (true, v.map(|x| SettingsAction::SetCursorSize((18.0 + x * 30.0).round() as u32)));
                }
                if self.app_blur_toggle.on_motion(pos, Self::toggle_in_row(Self::row_rect(c, 5), &self.app_blur_toggle)) {
                    return (true, None);
                }
                let r6 = Self::row_rect(c, 6);
                for (i, b) in self.anim_style_btns.iter_mut().enumerate() {
                    dirty |= b.on_motion(pos, Self::anim_style_btn_rect(r6, i));
                }
            }
            SettingsTab::Wallpaper => {
                dirty |= self.wp_refresh_btn.on_motion(pos, Self::wp_refresh_btn_rect(c));
                if self.auto_wp_theme_toggle.on_motion(
                    pos,
                    Self::toggle_in_row(Self::row_rect(c, 0), &self.auto_wp_theme_toggle),
                ) {
                    return (true, None);
                }
                let g = Self::wp_gallery_rect(c);
                let prev_wp = self.hovered_wp;
                self.hovered_wp = if g.contains(pos) {
                    (0..self.wallpapers.len()).find(|&i| self.wp_card_rect(g, i).contains(pos))
                } else {
                    None
                };
                if self.hovered_wp != prev_wp {
                    dirty = true;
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
            SettingsTab::Input => {
                let (d, v) = self.mouse_sens_slider.on_motion(pos, Self::slider_in_row(Self::row_rect(c, 0)));
                if d {
                    return (true, v.map(|x| SettingsAction::SetMouseSensitivity((x * 2.0 - 1.0).clamp(-1.0, 1.0))));
                }
                if self.flat_accel_toggle.on_motion(pos, Self::toggle_in_row(Self::row_rect(c, 1), &self.flat_accel_toggle))
                    || self.tap_click_toggle.on_motion(pos, Self::toggle_in_row(Self::row_rect(c, 2), &self.tap_click_toggle))
                    || self.nat_scroll_toggle.on_motion(pos, Self::toggle_in_row(Self::row_rect(c, 3), &self.nat_scroll_toggle))
                {
                    return (true, None);
                }
                let (d, v) = self.repeat_rate_slider.on_motion(pos, Self::slider_in_row(Self::row_rect(c, 4)));
                if d {
                    return (true, v.map(|x| SettingsAction::SetRepeatRate((15.0 + x * 45.0).round() as i32)));
                }
            }
            SettingsTab::DisplayPower => {
                if self.night_light_toggle.on_motion(pos, Self::toggle_in_row(Self::row_rect(c, 0), &self.night_light_toggle)) {
                    return (true, None);
                }
                let (d, v) = self.night_temp_slider.on_motion(pos, Self::slider_in_row(Self::row_rect(c, 1)));
                if d {
                    return (true, v.map(|x| SettingsAction::SetNightLightTemp(((2700.0 + x * 3800.0) / 100.0).round() as u32 * 100)));
                }
                dirty |= self.idle_lock_btn.on_motion(pos, Self::quality_btn_rect(Self::row_rect(c, 2)));
                dirty |= self.idle_dpms_btn.on_motion(pos, Self::quality_btn_rect(Self::row_rect(c, 3)));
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
                    if *tab == SettingsTab::Wallpaper {
                        self.ensure_wallpapers_loaded(None);
                    }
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
                let (cr_c, cr_v) = self.corner_slider.on_button(pressed, pos, Self::slider_in_row(Self::row_rect(c, 3)));
                if cr_c {
                    return (true, cr_v.map(|x| SettingsAction::SetWindowCornerRadius((x * 24.0).round())));
                }
                let (cu_c, cu_v) = self.cursor_slider.on_button(pressed, pos, Self::slider_in_row(Self::row_rect(c, 4)));
                if cu_c {
                    return (true, cu_v.map(|x| SettingsAction::SetCursorSize((18.0 + x * 30.0).round() as u32)));
                }
                let r5 = Self::toggle_in_row(Self::row_rect(c, 5), &self.app_blur_toggle);
                let (bc, bv) = self.app_blur_toggle.on_button(pressed, pos, r5);
                if bc {
                    return (true, bv.map(SettingsAction::SetAppBlur));
                }
                let r6 = Self::row_rect(c, 6);
                for (i, (b, style)) in self
                    .anim_style_btns
                    .iter_mut()
                    .zip(AnimationStyle::ALL)
                    .enumerate()
                {
                    let (cons, click) = b.on_button(pressed, pos, Self::anim_style_btn_rect(r6, i));
                    if cons {
                        return (true, click.then_some(SettingsAction::SetAnimationStyle(style)));
                    }
                }
            }
            SettingsTab::Wallpaper => {
                let r0 = Self::toggle_in_row(Self::row_rect(c, 0), &self.auto_wp_theme_toggle);
                let (tc, tv) = self.auto_wp_theme_toggle.on_button(pressed, pos, r0);
                if tc {
                    return (true, tv.map(SettingsAction::SetAutoThemeFromWallpaper));
                }
                let (rc, rclick) = self.wp_refresh_btn.on_button(pressed, pos, Self::wp_refresh_btn_rect(c));
                if rc {
                    if rclick {
                        self.reload_wallpapers(None);
                    }
                    return (true, None);
                }
                if pressed {
                    let g = Self::wp_gallery_rect(c);
                    if g.contains(pos) {
                        for idx in 0..self.wallpapers.len() {
                            if self.wp_card_rect(g, idx).contains(pos) {
                                let chosen = self.wallpapers[idx].path.clone();
                                return (true, Some(SettingsAction::SetWallpaper(chosen)));
                            }
                        }
                    }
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
            SettingsTab::Input => {
                let (c0, v0) = self.mouse_sens_slider.on_button(pressed, pos, Self::slider_in_row(Self::row_rect(c, 0)));
                if c0 {
                    return (true, v0.map(|x| SettingsAction::SetMouseSensitivity((x * 2.0 - 1.0).clamp(-1.0, 1.0))));
                }
                let r1 = Self::toggle_in_row(Self::row_rect(c, 1), &self.flat_accel_toggle);
                let (c1, v1) = self.flat_accel_toggle.on_button(pressed, pos, r1);
                if c1 {
                    return (true, v1.map(SettingsAction::SetMouseFlatAccel));
                }
                let r2 = Self::toggle_in_row(Self::row_rect(c, 2), &self.tap_click_toggle);
                let (c2, v2) = self.tap_click_toggle.on_button(pressed, pos, r2);
                if c2 {
                    return (true, v2.map(SettingsAction::SetTapToClick));
                }
                let r3 = Self::toggle_in_row(Self::row_rect(c, 3), &self.nat_scroll_toggle);
                let (c3, v3) = self.nat_scroll_toggle.on_button(pressed, pos, r3);
                if c3 {
                    return (true, v3.map(SettingsAction::SetNaturalScroll));
                }
                let (c4, v4) = self.repeat_rate_slider.on_button(pressed, pos, Self::slider_in_row(Self::row_rect(c, 4)));
                if c4 {
                    return (true, v4.map(|x| SettingsAction::SetRepeatRate((15.0 + x * 45.0).round() as i32)));
                }
            }
            SettingsTab::DisplayPower => {
                let r0 = Self::toggle_in_row(Self::row_rect(c, 0), &self.night_light_toggle);
                let (c0, v0) = self.night_light_toggle.on_button(pressed, pos, r0);
                if c0 {
                    return (true, v0.map(SettingsAction::SetNightLight));
                }
                let (c1, v1) = self.night_temp_slider.on_button(pressed, pos, Self::slider_in_row(Self::row_rect(c, 1)));
                if c1 {
                    return (true, v1.map(|x| SettingsAction::SetNightLightTemp(((2700.0 + x * 3800.0) / 100.0).round() as u32 * 100)));
                }
                let (c2, clk2) = self.idle_lock_btn.on_button(pressed, pos, Self::quality_btn_rect(Self::row_rect(c, 2)));
                if c2 {
                    return (true, clk2.then_some(SettingsAction::CycleIdleLock));
                }
                let (c3, clk3) = self.idle_dpms_btn.on_button(pressed, pos, Self::quality_btn_rect(Self::row_rect(c, 3)));
                if c3 {
                    return (true, clk3.then_some(SettingsAction::CycleIdleDpms));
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
        let scale = vitra_glass::active_animation_style().overlay_scale(p);
        let rect = base_r.scale_from_center(scale, scale);

        let panel_r = vitra_glass::active_corner_radius().clamp(8.0, 28.0);
        let sb_r = vitra_glass::concentric_radius(panel_r, 8.0, 6.0);
        let tab_r = vitra_glass::concentric_radius(sb_r, 6.0, 6.0);
        let row_r = vitra_glass::concentric_radius(panel_r, 12.0, 6.0);
        let acc = vitra_glass::active_accent();

        base_glass.push(
            Glass::new(rect, Corner::Radius(panel_r), Material::THICK)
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
            corner: Corner::Radius(sb_r),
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
                    acc.alpha(lerp(0.86, 0.78, darkness) * p)
                } else {
                    Color::rgba(1.0, 1.0, 1.0, lerp(0.36, 0.12, darkness) * p)
                };
                base_ui.push(UiCmd::Rect {
                    rect: tr,
                    corner: Corner::Radius(tab_r),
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
            "×",
            13.0,
            ButtonKind::Glass,
            darkness,
            p,
            base_ui,
        );

        let draw_row_bg = |row: Rect, label: &'static str, base_ui: &mut Vec<UiCmd>| {
            base_ui.push(UiCmd::Rect {
                rect: row,
                corner: Corner::Radius(row_r),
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
                draw_row_bg(r3, "Window Corners", base_ui);
                self.corner_slider.emit(Self::slider_in_row(r3), darkness, base_ui, lens_glass);
                base_ui.push(UiCmd::Text {
                    text: format!("{}px", st.window_corner_radius.round() as i32).into(),
                    pos: vec2(r3.max.x - 12.0, r3.center().y),
                    size: 11.5,
                    color: ink(0.75),
                    align: TextAlign::Right,
                });

                let r4 = Self::row_rect(c, 4);
                draw_row_bg(r4, "Cursor Size", base_ui);
                self.cursor_slider.emit(Self::slider_in_row(r4), darkness, base_ui, lens_glass);
                base_ui.push(UiCmd::Text {
                    text: format!("{}px", st.cursor_size).into(),
                    pos: vec2(r4.max.x - 12.0, r4.center().y),
                    size: 11.5,
                    color: ink(0.75),
                    align: TextAlign::Right,
                });

                let r5 = Self::row_rect(c, 5);
                draw_row_bg(r5, "App Window Blur", base_ui);
                self.app_blur_toggle.emit(
                    Self::toggle_in_row(r5, &self.app_blur_toggle),
                    darkness,
                    p,
                    base_ui,
                    lens_glass,
                );

                let r6 = Self::row_rect(c, 6);
                draw_row_bg(r6, "Animation Style", base_ui);
                for (i, style) in AnimationStyle::ALL.into_iter().enumerate() {
                    let kind = if st.animation_style == style {
                        ButtonKind::Prominent
                    } else {
                        ButtonKind::Glass
                    };
                    self.anim_style_btns[i].emit(
                        Self::anim_style_btn_rect(r6, i),
                        Corner::Capsule,
                        style.name(),
                        10.8,
                        kind,
                        darkness,
                        p,
                        base_ui,
                    );
                }
            }
            SettingsTab::Wallpaper => {
                let r0 = Self::row_rect(c, 0);
                draw_row_bg(r0, "Match Theme to Wallpaper", base_ui);
                self.auto_wp_theme_toggle.emit(
                    Self::toggle_in_row(r0, &self.auto_wp_theme_toggle),
                    darkness,
                    p,
                    base_ui,
                    lens_glass,
                );

                // Folder header + Refresh button.
                let count = self.wallpapers.len().saturating_sub(1);
                base_ui.push(UiCmd::Text {
                    text: format!("{}  ·  {count} images", self.wallpaper_folder_label).into(),
                    pos: vec2(c.min.x + 2.0, c.min.y + 108.0),
                    size: 11.5,
                    color: ink(0.68),
                    align: TextAlign::Left,
                });
                self.wp_refresh_btn.emit(
                    Self::wp_refresh_btn_rect(c),
                    Corner::Capsule,
                    "Refresh",
                    11.0,
                    ButtonKind::Glass,
                    darkness,
                    p,
                    base_ui,
                );

                // Scrollable 3-column thumbnail gallery.
                let g = Self::wp_gallery_rect(c);
                for (idx, wp) in self.wallpapers.iter().enumerate() {
                    let card = self.wp_card_rect(g, idx);
                    // Only emit cards fully inside the visible gallery viewport.
                    if card.min.y < g.min.y - 4.0 || card.max.y > g.max.y + 4.0 {
                        continue;
                    }
                    let is_active = match (&st.active_wallpaper, &wp.path) {
                        (None, None) => true,
                        (Some(a), Some(b)) => a == b,
                        _ => false,
                    };
                    let is_hov = self.hovered_wp == Some(idx);
                    let thumb_h = card.height() - 20.0;
                    let thumb_r = Rect::from_min_size(card.min, vec2(card.width(), thumb_h));

                    // Card backing.
                    base_ui.push(UiCmd::Rect {
                        rect: card.expand(2.0),
                        corner: Corner::Radius(row_r),
                        color: if is_active {
                            acc.alpha(lerp(0.30, 0.26, darkness) * p)
                        } else if is_hov {
                            Color::rgba(1.0, 1.0, 1.0, lerp(0.32, 0.12, darkness) * p)
                        } else {
                            Color::rgba(1.0, 1.0, 1.0, lerp(0.18, 0.05, darkness) * p)
                        },
                        color2: None,
                        gradient_dir: Vec2::ZERO,
                        stroke: 0.0,
                        soft: 0.0,
                    });

                    // Thumbnail image (procedural Tahoe gradient for idx 0, live cover thumbnail for image files).
                    if let Some(ref key) = wp.thumb_key {
                        let initial = wp.label.chars().next().unwrap_or('W').to_ascii_uppercase();
                        base_ui.push(UiCmd::Icon {
                            name: key.clone().into(),
                            rect: thumb_r,
                            corner: Corner::Radius(9.0),
                            alpha: p,
                            fallback_color: Color::rgba(0.16, 0.30, 0.48, 0.85 * p),
                            fallback_initial: initial,
                        });
                    } else {
                        // Built-in procedural Tahoe miniature preview!
                        base_ui.push(UiCmd::Rect {
                            rect: thumb_r,
                            corner: Corner::Radius(9.0),
                            color: Color::rgba(0.10, 0.26, 0.48, 0.96 * p),
                            color2: Some(Color::rgba(0.84, 0.44, 0.34, 0.94 * p)),
                            gradient_dir: vec2(0.8, 0.6),
                            stroke: 0.0,
                            soft: 0.0,
                        });
                    }

                    // Active selection accent glass ring.
                    if is_active {
                        base_ui.push(UiCmd::Rect {
                            rect: thumb_r.expand(1.5),
                            corner: Corner::Radius(vitra_glass::concentric_radius(row_r, 2.0, 5.0)),
                            color: acc.alpha(0.95 * p),
                            color2: None,
                            gradient_dir: Vec2::ZERO,
                            stroke: 2.2,
                            soft: 0.0,
                        });
                    }

                    // Truncated filename caption.
                    base_ui.push(UiCmd::Text {
                        text: truncate_label(&wp.label, 17).into(),
                        pos: vec2(card.center().x, thumb_r.max.y + 10.0),
                        size: 10.5,
                        color: ink(if is_active { 0.98 } else { 0.78 }),
                        align: TextAlign::Center,
                    });
                }

                self.wp_scroll
                    .emit_scrollbar(g, self.wp_content_height(g), darkness, p, base_ui);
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
            SettingsTab::Input => {
                let r0 = Self::row_rect(c, 0);
                draw_row_bg(r0, "Mouse Sensitivity", base_ui);
                self.mouse_sens_slider.emit(Self::slider_in_row(r0), darkness, base_ui, lens_glass);
                base_ui.push(UiCmd::Text {
                    text: format!("{:+.2}", st.mouse_sensitivity).into(),
                    pos: vec2(r0.max.x - 12.0, r0.center().y),
                    size: 11.5,
                    color: ink(0.75),
                    align: TextAlign::Right,
                });

                let r1 = Self::row_rect(c, 1);
                draw_row_bg(r1, "Raw Mouse (Flat Accel)", base_ui);
                self.flat_accel_toggle.emit(Self::toggle_in_row(r1, &self.flat_accel_toggle), darkness, p, base_ui, lens_glass);

                let r2 = Self::row_rect(c, 2);
                draw_row_bg(r2, "Touchpad Tap-to-Click", base_ui);
                self.tap_click_toggle.emit(Self::toggle_in_row(r2, &self.tap_click_toggle), darkness, p, base_ui, lens_glass);

                let r3 = Self::row_rect(c, 3);
                draw_row_bg(r3, "Natural Scroll", base_ui);
                self.nat_scroll_toggle.emit(Self::toggle_in_row(r3, &self.nat_scroll_toggle), darkness, p, base_ui, lens_glass);

                let r4 = Self::row_rect(c, 4);
                draw_row_bg(r4, "Key Repeat Rate", base_ui);
                self.repeat_rate_slider.emit(Self::slider_in_row(r4), darkness, base_ui, lens_glass);
                base_ui.push(UiCmd::Text {
                    text: format!("{}/s", st.repeat_rate).into(),
                    pos: vec2(r4.max.x - 12.0, r4.center().y),
                    size: 11.5,
                    color: ink(0.75),
                    align: TextAlign::Right,
                });
            }
            SettingsTab::DisplayPower => {
                let r0 = Self::row_rect(c, 0);
                draw_row_bg(r0, "Night Light (HW Gamma)", base_ui);
                self.night_light_toggle.emit(
                    Self::toggle_in_row(r0, &self.night_light_toggle),
                    darkness,
                    p,
                    base_ui,
                    lens_glass,
                );

                let r1 = Self::row_rect(c, 1);
                draw_row_bg(r1, "Color Temperature", base_ui);
                self.night_temp_slider.emit(Self::slider_in_row(r1), darkness, base_ui, lens_glass);
                base_ui.push(UiCmd::Text {
                    text: format!("{}K", st.night_light_temp).into(),
                    pos: vec2(r1.max.x - 12.0, r1.center().y),
                    size: 11.5,
                    color: ink(0.75),
                    align: TextAlign::Right,
                });

                let r2 = Self::row_rect(c, 2);
                draw_row_bg(r2, "Auto-Lock Idle Timer", base_ui);
                self.idle_lock_btn.emit(
                    Self::quality_btn_rect(r2),
                    Corner::Capsule,
                    format_idle_secs(st.idle_lock_secs),
                    11.5,
                    ButtonKind::Glass,
                    darkness,
                    p,
                    base_ui,
                );

                let r3 = Self::row_rect(c, 3);
                draw_row_bg(r3, "Screen Sleep (DPMS)", base_ui);
                self.idle_dpms_btn.emit(
                    Self::quality_btn_rect(r3),
                    Corner::Capsule,
                    format_idle_secs(st.idle_dpms_secs),
                    11.5,
                    ButtonKind::Glass,
                    darkness,
                    p,
                    base_ui,
                );

                let info_r = Rect::from_min_size(vec2(c.min.x, Self::row_rect(c, 4).min.y), vec2(c.width(), 56.0));
                base_ui.push(UiCmd::Rect {
                    rect: info_r,
                    corner: Corner::Radius(12.0),
                    color: row_fill,
                    color2: None,
                    gradient_dir: Vec2::ZERO,
                    stroke: 0.0,
                    soft: 0.0,
                });
                let vrr_s = if perf.vrr_active { "Active" } else { "Auto" };
                base_ui.push(UiCmd::Text {
                    text: format!(
                        "Active Outputs: {}  ·  VRR: {vrr_s}  ·  Hotplug: Live",
                        perf.outputs_count
                    )
                    .into(),
                    pos: vec2(info_r.min.x + 12.0, info_r.min.y + 19.0),
                    size: 11.5,
                    color: ink(0.86),
                    align: TextAlign::Left,
                });
                base_ui.push(UiCmd::Text {
                    text: "Per-monitor mode/Hz/scale configurable via [[output]] in vitra.toml".into(),
                    pos: vec2(info_r.min.x + 12.0, info_r.min.y + 39.0),
                    size: 10.8,
                    color: ink(0.55),
                    align: TextAlign::Left,
                });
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

/// Scans standard & user wallpaper folders (following symlinks, 2 levels deep) for
/// PNG/JPEG/WebP wallpapers, prepending the built-in procedural Tahoe shader entry.
fn scan_wallpaper_gallery(custom_dir: Option<&str>) -> (Vec<WallpaperEntry>, String) {
    let home = std::env::var("HOME").unwrap_or_default();
    let mut dirs: Vec<(PathBuf, String)> = Vec::new();
    if let Some(d) = custom_dir.filter(|s| !s.trim().is_empty()) {
        let expanded = if let Some(rest) = d.strip_prefix("~/") {
            PathBuf::from(format!("{home}/{rest}"))
        } else {
            PathBuf::from(d)
        };
        dirs.push((expanded, d.to_string()));
    }
    dirs.push((PathBuf::from(format!("{home}/Pictures/Wallpapers")), "~/Pictures/Wallpapers".into()));
    dirs.push((PathBuf::from(format!("{home}/Pictures/wallpapers")), "~/Pictures/wallpapers".into()));
    dirs.push((PathBuf::from(format!("{home}/.local/share/wallpapers")), "~/.local/share/wallpapers".into()));
    dirs.push((PathBuf::from("/usr/share/backgrounds"), "/usr/share/backgrounds".into()));
    dirs.push((PathBuf::from("/usr/share/wallpapers"), "/usr/share/wallpapers".into()));

    let mut out = vec![WallpaperEntry {
        label: "Tahoe (Built-in)".into(),
        path: None,
        thumb_key: None,
    }];
    let mut seen = HashSet::new();
    let mut active_label = String::from("~/Pictures/Wallpapers");
    let mut found_primary = false;

    for (dir, label) in dirs {
        if !dir.is_dir() {
            continue;
        }
        let before = out.len();
        collect_images_in_dir(&dir, 0, &mut seen, &mut out);
        if !found_primary && out.len() > before {
            active_label = label;
            found_primary = true;
            // If the user has a dedicated wallpaper folder with images, prioritize showing
            // their own collection cleanly without cluttering with system stock dirs.
            if out.len() >= 12 {
                break;
            }
        }
        if out.len() >= 60 {
            break;
        }
    }

    // Sort user images alphabetically after the built-in Tahoe entry.
    if out.len() > 2 {
        out[1..].sort_by(|a, b| a.label.to_ascii_lowercase().cmp(&b.label.to_ascii_lowercase()));
    }
    (out, active_label)
}

fn collect_images_in_dir(
    dir: &Path,
    depth: usize,
    seen: &mut HashSet<PathBuf>,
    out: &mut Vec<WallpaperEntry>,
) {
    if depth > 2 || out.len() >= 60 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();

    for p in paths {
        if out.len() >= 60 {
            break;
        }
        if p.is_dir() {
            collect_images_in_dir(&p, depth + 1, seen, out);
            continue;
        }
        let ext = p
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_default();
        if !matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "webp") {
            continue;
        }
        let canonical = p.canonicalize().unwrap_or_else(|_| p.clone());
        if !seen.insert(canonical) {
            continue;
        }
        let label = p
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Wallpaper")
            .to_string();
        let path_str = p.to_string_lossy().into_owned();
        let thumb_key = format!("cover:{path_str}");
        out.push(WallpaperEntry {
            label,
            path: Some(path_str),
            thumb_key: Some(thumb_key),
        });
    }
}

fn format_idle_secs(secs: u32) -> String {
    if secs == 0 {
        "Off".into()
    } else if secs < 60 {
        format!("{secs}s")
    } else {
        format!("{} min", secs / 60)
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
