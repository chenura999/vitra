//! # `vitra-shell`
//!
//! Built-in Liquid Glass desktop shell for Vitra (Hyprland-style tiling WM + native
//! `rust-glass` optical widgets — zero macOS Dock clutter):
//! - Minimal adaptive top bar with **dynamic Liquid Glass workspace slider** (`[1]` -> `[1, 2]` -> `[1, 2, 4]`),
//!   prominent **Time** + active window/media pill, and PipeWire volume slider
//! - `Mod + Space` Liquid Glass App Launcher (pure-Rust `.desktop` fuzzy search)
//! - `Mod + C` / Top-right click Liquid Glass Control Center (Wi-Fi, Bluetooth, Quality, Frost, Volume, Media)
//! - Liquid Glass D-Bus Notification Toasts, Volume/Frost OSD, Desktop Context Menu, and Session Power Sheet

pub mod control_center;
pub mod launcher;
pub mod lock_screen;
pub mod notifications;
pub mod perf_hud;
pub mod widgets;

use std::time::Duration;

use vitra_glass::{
    ButtonKind, Color, Corner, Glass, LiquidDialog, LiquidMenu, LiquidOsd, Material, MenuEntry,
    Rect, Spring, TextAlign, Tuning, UiCmd, Vec2, lerp, vec2,
};
use vitra_layout::{WindowPlacement, WorkspaceSummary};

pub use control_center::{
    CONTROL_CENTER_GLASS_ID, ControlAction, ControlCenter, MediaStatus, SystemStatus,
};
pub use launcher::{AppLauncher, LAUNCHER_GLASS_ID};
pub use lock_screen::{LOCK_CARD_GLASS_ID, LOCK_VEIL_GLASS_ID, LiquidLockScreen, LockAction};
pub use notifications::{IncomingNotification, NOTIF_BASE_GLASS_ID, NotificationCenter};
pub use perf_hud::{FRAMETIME_SAMPLES, LiquidPerfHud, PERF_HUD_GLASS_ID, PerfSnapshot};
pub use widgets::{LiquidSegmented, LiquidSlider};

pub const BAR_ID_LEFT: u64 = 10;
pub const BAR_ID_CENTER: u64 = 11;
pub const BAR_ID_RIGHT: u64 = 12;
pub const LENS_CARD_ID: u64 = 14;
pub const CONTEXT_MENU_GLASS_ID: u64 = 24;
pub const POWER_DIALOG_GLASS_ID: u64 = 25;
pub const OSD_GLASS_ID: u64 = 26;

const WS_LABELS: [&str; 9] = ["1", "2", "3", "4", "5", "6", "7", "8", "9"];

const DESKTOP_MENU_ITEMS: [MenuEntry; 7] = [
    MenuEntry { label: "New Terminal", shortcut: "Mod+Enter", destructive: false, divider_before: false },
    MenuEntry { label: "App Launcher", shortcut: "Mod+Space", destructive: false, divider_before: false },
    MenuEntry { label: "Control Center", shortcut: "Mod+C", destructive: false, divider_before: false },
    MenuEntry { label: "Performance HUD", shortcut: "Mod+P", destructive: false, divider_before: true },
    MenuEntry { label: "Optical Lens Card", shortcut: "Mod+G", destructive: false, divider_before: false },
    MenuEntry { label: "Lock Screen", shortcut: "Mod+Shift+L", destructive: false, divider_before: true },
    MenuEntry { label: "Power & Session…", shortcut: "Mod+Shift+E", destructive: true, divider_before: false },
];

const POWER_DIALOG_BUTTONS: [(&str, ButtonKind); 4] = [
    ("Lock Screen", ButtonKind::Glass),
    ("Quit Vitra", ButtonKind::Prominent),
    ("Suspend", ButtonKind::Tinted(Color::rgba(0.32, 0.56, 0.96, 0.65))),
    ("Reboot", ButtonKind::Destructive),
];

/// Actions emitted by the Liquid Glass shell for `vitra-compositor` to execute.
#[derive(Clone, Debug, PartialEq)]
pub enum ShellAction {
    SwitchWorkspace(u8),
    SpawnTerminal,
    LaunchApp { exec: String, terminal: bool },
    SetVolume(f32),
    SetFrost(f32),
    CycleQuality,
    ToggleWifi,
    ToggleBluetooth,
    MediaPrev,
    MediaPlayPause,
    MediaNext,
    VerifyLockPassword(String),
    QuitCompositor,
    SystemSuspend,
    SystemReboot,
    ReloadConfig,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardPreset {
    Regular,
    Clear,
    Thick,
}

impl CardPreset {
    pub fn material(self) -> Material {
        match self {
            CardPreset::Regular => Material::REGULAR,
            CardPreset::Clear => Material::CLEAR,
            CardPreset::Thick => Material::THICK,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            CardPreset::Regular => "REGULAR",
            CardPreset::Clear => "CLEAR",
            CardPreset::Thick => "THICK",
        }
    }
}

/// Dynamic desktop state fed from `vitra-compositor` into `vitra-shell` each frame.
pub struct ShellSnapshot<'a> {
    pub output_w: f32,
    pub output_h: f32,
    pub mod_label: &'a str,
    pub workspaces: [WorkspaceSummary; 9],
    pub active_workspace: u8,
    pub active_title: &'a str,
    pub focused_floating: bool,
    pub has_fullscreen: bool,
    pub placements: &'a [WindowPlacement],
    pub system: SystemStatus,
    pub media: &'a MediaStatus,
    pub perf: PerfSnapshot,
    pub left_darkness: f32,
    pub center_darkness: f32,
    pub right_darkness: f32,
    pub launcher_darkness: f32,
    pub cc_darkness: f32,
}

/// Two-pass render output from [`LiquidShell::build_frame`].
pub struct ShellFrame<'a> {
    /// Pass 1: Base Liquid Glass surfaces (Top Bar, Launcher, Control Center, Toasts, Lens Card).
    pub base_glass: &'a [Glass],
    /// Pass 1 UI: Focus ring, labels, tracks, tiles, launcher rows, notifications.
    pub base_ui: &'a [UiCmd],
    /// Pass 2 (empty at rest = 0 GPU cost!): Raised `Material::BLOB` / `Material::LENS` droplets
    /// rendered ON TOP OF labels & slider tracks so they visibly bend & refract underneath!
    pub lens_glass: &'a [Glass],
}

/// Interactive Liquid Glass desktop shell state.
pub struct LiquidShell {
    ws_slider: LiquidSegmented,
    visible_ws: Vec<u8>,
    ws_bar_w: Spring,
    vol_slider: LiquidSlider,
    launcher: AppLauncher,
    control_center: ControlCenter,
    notifications: NotificationCenter,
    context_menu: LiquidMenu,
    power_dialog: LiquidDialog<4>,
    osd: LiquidOsd,
    lock_screen: LiquidLockScreen,
    perf_hud: LiquidPerfHud,
    pre_mute_volume: f32,

    pub show_lens_card: bool,
    pub card_pos: Vec2,
    pub card_size: Vec2,
    pub card_preset: CardPreset,
    dragging_card: bool,
    drag_offset: Vec2,

    pointer: Vec2,
    pointer_down: bool,
    card_glow: Spring,
    card_glow_target: f32,

    base_glass_buf: Vec<Glass>,
    base_ui_buf: Vec<UiCmd>,
    lens_glass_buf: Vec<Glass>,
    clock_cache: String,
    date_clock_cache: String,
    last_clock_min: i64,
}

impl LiquidShell {
    pub fn new(output_w: f32, output_h: f32, initial_volume: f32, initial_frost: f32) -> Self {
        let card_size = vec2(320.0, 190.0);
        let card_pos = vec2((output_w - card_size.x) * 0.72, (output_h - card_size.y) * 0.42);
        let init_ws_w = Self::ws_bar_target_width(1);
        let left_r = Self::left_bar_rect_for_width(init_ws_w);
        let vol_r = Self::volume_track_rect(output_w);

        let mut s = Self {
            ws_slider: LiquidSegmented::new(1, 0, left_r),
            visible_ws: vec![1],
            ws_bar_w: Spring::new(init_ws_w),
            vol_slider: LiquidSlider::new(initial_volume, vol_r),
            launcher: AppLauncher::new(),
            control_center: ControlCenter::new(initial_volume, initial_frost, output_w),
            notifications: NotificationCenter::new(),
            context_menu: LiquidMenu::new(),
            power_dialog: LiquidDialog::new(),
            osd: LiquidOsd::new(),
            lock_screen: LiquidLockScreen::new("user".into()),
            perf_hud: LiquidPerfHud::new(),
            pre_mute_volume: initial_volume.max(0.35),
            show_lens_card: false,
            card_pos,
            card_size,
            card_preset: CardPreset::Clear,
            dragging_card: false,
            drag_offset: Vec2::ZERO,
            pointer: vec2(output_w * 0.5, output_h * 0.5),
            pointer_down: false,
            card_glow: Spring::new(0.0),
            card_glow_target: 0.0,
            base_glass_buf: Vec::with_capacity(14),
            base_ui_buf: Vec::with_capacity(160),
            lens_glass_buf: Vec::with_capacity(6),
            clock_cache: String::with_capacity(8),
            date_clock_cache: String::with_capacity(20),
            last_clock_min: -1,
        };
        s.refresh_clock();
        s
    }

    pub fn card_rect(&self) -> Rect {
        Rect::from_min_size(self.card_pos, self.card_size)
    }

    #[inline]
    pub fn is_launcher_open(&self) -> bool {
        self.launcher.is_open()
    }

    #[inline]
    pub fn is_control_center_open(&self) -> bool {
        self.control_center.is_open()
    }

    #[inline]
    pub fn has_dismissible_overlay(&self) -> bool {
        self.control_center.is_open() || self.context_menu.open || self.power_dialog.open
    }

    pub fn is_capturing_pointer(&self) -> bool {
        self.lock_screen.is_locked()
            || self.dragging_card
            || self.ws_slider.is_dragging()
            || self.vol_slider.is_dragging()
            || self.control_center.is_dragging()
            || self.launcher.is_open()
            || self.context_menu.open
            || self.power_dialog.open
    }

    pub fn set_username(&mut self, username: String) {
        self.lock_screen.set_username(username);
    }

    #[inline]
    pub fn is_locked(&self) -> bool {
        self.lock_screen.is_locked()
    }

    pub fn lock(&mut self) {
        self.close_overlays();
        self.lock_screen.lock();
    }

    pub fn on_lock_auth_success(&mut self) {
        self.lock_screen.on_auth_success();
    }

    pub fn on_lock_auth_failed(&mut self) {
        self.lock_screen.on_auth_failed();
    }

    pub fn lock_push_char(&mut self, ch: char) {
        self.lock_screen.push_char(ch);
    }

    pub fn lock_backspace(&mut self) {
        self.lock_screen.backspace();
    }

    pub fn lock_clear(&mut self) {
        self.lock_screen.clear_input();
    }

    pub fn lock_submit(&mut self) -> Option<ShellAction> {
        self.lock_screen
            .submit()
            .map(|LockAction::SubmitPassword(pw)| ShellAction::VerifyLockPassword(pw))
    }

    #[inline]
    pub fn is_perf_hud_open(&self) -> bool {
        self.perf_hud.open
    }

    pub fn toggle_perf_hud(&mut self) {
        self.perf_hud.toggle();
    }

    pub fn toggle_launcher(&mut self) {
        if !self.launcher.is_open() {
            self.control_center.close();
            self.context_menu.close();
            self.power_dialog.close();
        }
        self.launcher.toggle();
    }

    /// Returns `true` when any overlay (Lock Screen, Perf HUD, Launcher, Control Center, Menu, Dialog, OSD, Lens Card, or Toast) is visible.
    pub fn has_visible_overlay(&self) -> bool {
        self.lock_screen.is_visible()
            || self.perf_hud.is_visible()
            || self.launcher.is_visible()
            || self.control_center.is_visible()
            || self.context_menu.is_visible()
            || self.power_dialog.is_visible()
            || self.osd.is_visible()
            || self.show_lens_card
            || !self.notifications.is_empty()
    }

    pub fn close_overlays(&mut self) -> bool {
        let mut closed = false;
        if self.launcher.is_open() {
            self.launcher.close();
            closed = true;
        }
        if self.control_center.is_open() {
            self.control_center.close();
            closed = true;
        }
        if self.context_menu.open {
            self.context_menu.close();
            closed = true;
        }
        if self.power_dialog.open {
            self.power_dialog.close();
            closed = true;
        }
        closed
    }

    pub fn toggle_control_center(&mut self) {
        if !self.control_center.is_open() {
            self.launcher.close();
            self.context_menu.close();
            self.power_dialog.close();
        }
        self.control_center.toggle();
    }

    pub fn toggle_power_dialog(&mut self) {
        if !self.power_dialog.open {
            self.launcher.close();
            self.control_center.close();
            self.context_menu.close();
        }
        self.power_dialog.toggle();
    }

    /// Opens the native Liquid Glass right-click desktop context menu at the current pointer.
    pub fn open_desktop_context_menu(&mut self) {
        self.launcher.close();
        self.control_center.close();
        self.power_dialog.close();
        self.context_menu.show_at(self.pointer);
    }

    /// Steps volume by `delta` (e.g. `±0.05`) from keyboard media keys & pops the Tahoe Liquid OSD.
    pub fn step_volume(&mut self, delta: f32) -> f32 {
        let next = (self.vol_slider.value + delta).clamp(0.0, 1.0);
        if next > 0.01 {
            self.pre_mute_volume = next;
        }
        self.vol_slider.set_value_external(next);
        self.control_center.sync_volume(next);
        self.osd.show("Volume", next);
        next
    }

    /// Toggles mute from `XF86AudioMute` & pops the Tahoe Liquid OSD.
    pub fn toggle_mute(&mut self) -> f32 {
        let next = if self.vol_slider.value > 0.01 {
            self.pre_mute_volume = self.vol_slider.value;
            0.0
        } else {
            self.pre_mute_volume.clamp(0.2, 1.0)
        };
        self.vol_slider.set_value_external(next);
        self.control_center.sync_volume(next);
        self.osd.show(if next <= 0.01 { "Muted" } else { "Volume" }, next);
        next
    }

    pub fn toggle_lens_card(&mut self) {
        self.show_lens_card = !self.show_lens_card;
        if !self.show_lens_card {
            self.dragging_card = false;
        }
    }

    pub fn set_preset(&mut self, preset: CardPreset) {
        self.card_preset = preset;
    }

    /// Synchronizes the dynamic Hyprland-style workspace list (`[1]`, `[1, 2]`, `[1, 2, 4]`, …):
    /// always sorted ascending, showing the active workspace plus every occupied workspace.
    pub fn sync_workspaces(&mut self, workspaces: &[WorkspaceSummary; 9], active_ws: u8) {
        self.visible_ws.clear();
        let active = active_ws.clamp(1, 9);
        for ws in workspaces {
            if ws.id == active || ws.window_count > 0 {
                self.visible_ws.push(ws.id);
            }
        }
        if self.visible_ws.is_empty() {
            self.visible_ws.push(active);
        }
        let sel_idx = self
            .visible_ws
            .iter()
            .position(|&id| id == active)
            .unwrap_or(0);
        let target_w = Self::ws_bar_target_width(self.visible_ws.len());
        let bar_r = Self::left_bar_rect_for_width(target_w);
        self.ws_slider.sync_slots(self.visible_ws.len(), sel_idx, bar_r);
    }

    pub fn set_active_workspace(&mut self, ws: u8) {
        let ws = ws.clamp(1, 9);
        if let Some(idx) = self.visible_ws.iter().position(|&id| id == ws) {
            self.ws_slider.set_selected(idx);
        } else {
            self.visible_ws.push(ws);
            self.visible_ws.sort_unstable();
            self.visible_ws.dedup();
            let idx = self.visible_ws.iter().position(|&id| id == ws).unwrap_or(0);
            let target_w = Self::ws_bar_target_width(self.visible_ws.len());
            self.ws_slider.sync_slots(
                self.visible_ws.len(),
                idx,
                Self::left_bar_rect_for_width(target_w),
            );
        }
    }

    /// Returns the currently displayed dynamic workspace numbers (e.g. `&[1, 2, 4]`).
    #[inline]
    pub fn visible_workspaces(&self) -> &[u8] {
        &self.visible_ws
    }

    pub fn launcher_push_char(&mut self, ch: char) {
        self.launcher.push_char(ch);
    }

    pub fn launcher_backspace(&mut self) {
        self.launcher.backspace();
    }

    pub fn launcher_delete(&mut self) {
        self.launcher.delete();
    }

    pub fn launcher_clear(&mut self) {
        self.launcher.clear_input();
    }

    pub fn launcher_delete_word(&mut self) {
        self.launcher.delete_word();
    }

    pub fn launcher_move_caret(&mut self, delta: isize) {
        self.launcher.move_caret(delta);
    }

    pub fn launcher_move(&mut self, delta: isize) {
        self.launcher.move_selection(delta);
    }

    pub fn launcher_activate(&mut self) -> Option<ShellAction> {
        self.launcher
            .activate_selected()
            .map(|(exec, terminal)| ShellAction::LaunchApp { exec, terminal })
    }

    pub fn push_notification(&mut self, n: IncomingNotification) {
        self.notifications.push(n);
    }

    pub fn close_notification(&mut self, id: u32) -> bool {
        self.notifications.close_by_id(id)
    }

    pub fn push_demo_notification(&mut self) {
        self.notifications.push_demo();
    }

    pub fn next_notification_expiry(&self) -> Option<Duration> {
        match (self.notifications.next_expiry_duration(), self.osd.next_expiry()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    pub fn refresh_clock(&mut self) -> bool {
        const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
        let now_secs = unsafe { libc::time(std::ptr::null_mut()) };
        let minute = now_secs / 60;
        if minute == self.last_clock_min {
            return false;
        }
        self.last_clock_min = minute;
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        unsafe { libc::localtime_r(&now_secs, &mut tm) };
        let wd = WEEKDAYS[(tm.tm_wday as usize).min(6)];
        self.clock_cache.clear();
        self.date_clock_cache.clear();
        use std::fmt::Write;
        let _ = write!(self.clock_cache, "{:02}:{:02}", tm.tm_hour, tm.tm_min);
        let _ = write!(
            self.date_clock_cache,
            "{wd} {:02}  ·  {:02}:{:02}",
            tm.tm_mday, tm.tm_hour, tm.tm_min
        );
        true
    }

    /// Steps all exact analytic springs & droplet physics. Returns `true` while animating.
    pub fn tick(&mut self, output_w: f32, output_h: f32, has_media: bool, dt: f32) -> bool {
        let mut active = false;
        let target_ws_w = Self::ws_bar_target_width(self.visible_ws.len());
        active |= self.ws_bar_w.step(target_ws_w, Tuning::new(0.24, 0.86), dt);
        let left_r = self.left_bar_rect();
        active |= self.ws_slider.tick(left_r, dt);
        active |= self.vol_slider.tick(Self::volume_track_rect(output_w), dt);
        active |= self.launcher.tick(dt);
        active |= self.control_center.tick(output_w, dt);
        active |= self.context_menu.tick(&DESKTOP_MENU_ITEMS, output_w, output_h, dt);
        active |= self.power_dialog.tick(self.pointer, output_w, output_h, dt);
        active |= self.osd.tick(dt);
        active |= self.lock_screen.tick(output_w, output_h, dt);
        active |= self.perf_hud.tick(dt);
        let toast_start_y = self.control_center.panel_bottom_y(output_w, has_media) + 10.0;
        active |= self.notifications.tick(toast_start_y, dt);
        active |= self.card_glow.step(self.card_glow_target, Tuning::SMOOTH, dt);
        active
    }

    pub fn on_pointer_motion(
        &mut self,
        pos: Vec2,
        output_w: f32,
        output_h: f32,
    ) -> (bool, Option<ShellAction>) {
        self.pointer = pos;
        let mut dirty = false;

        // Lock screen captures ALL pointer input exclusively!
        if self.lock_screen.is_locked() {
            return (self.lock_screen.on_motion(pos, output_w, output_h), None);
        }

        // 0. Modal power dialog & desktop context menu get priority hover.
        if self.power_dialog.on_motion(pos, output_w, output_h) {
            return (true, None);
        }
        if self.context_menu.on_motion(pos, &DESKTOP_MENU_ITEMS, output_w, output_h) {
            return (true, None);
        }

        // 1. Dynamic Workspace Liquid Glass slider (`[1]`, `[1, 2]`, `[1, 2, 4]`, …).
        let left_r = self.left_bar_rect();
        let (ws_dirty, ws_changed) = self.ws_slider.on_motion(pos, left_r);
        if ws_dirty {
            let act = ws_changed
                .and_then(|idx| self.visible_ws.get(idx).copied())
                .map(ShellAction::SwitchWorkspace);
            return (true, act);
        }

        // 2. Top-bar PipeWire volume Liquid Glass slider.
        let (vol_dirty, vol_changed) = self.vol_slider.on_motion(pos, Self::volume_track_rect(output_w));
        if vol_dirty {
            if let Some(v) = vol_changed {
                self.control_center.sync_volume(v);
                self.osd.show("Volume", v);
            }
            return (true, vol_changed.map(ShellAction::SetVolume));
        }

        // 3. Control Center toggles, buttons & sliders (Volume / Glass Frost).
        let (cc_dirty, cc_act) = self.control_center.on_motion(pos, output_w);
        if cc_dirty {
            return (true, cc_act.and_then(|a| self.map_control_action(a)));
        }

        // 4. Spotlight Launcher row hover.
        if self.launcher.on_motion(pos, output_w, output_h) {
            dirty = true;
        }

        // 5. Floating Liquid Glass lens card.
        if self.show_lens_card && self.dragging_card {
            self.card_pos = vec2(
                (pos.x - self.drag_offset.x).clamp(12.0, (output_w - self.card_size.x - 12.0).max(12.0)),
                (pos.y - self.drag_offset.y).clamp(52.0, (output_h - self.card_size.y - 12.0).max(52.0)),
            );
            dirty = true;
        }

        if self.show_lens_card {
            let over_card = self.card_rect().contains(pos);
            let target_glow = if self.dragging_card || (over_card && self.pointer_down) {
                0.95
            } else if over_card {
                0.40
            } else {
                0.0
            };
            if (self.card_glow_target - target_glow).abs() > 0.001 || over_card {
                self.card_glow_target = target_glow;
                dirty = true;
            }
        }

        (dirty, None)
    }

    pub fn on_pointer_button(
        &mut self,
        pressed: bool,
        mod_held: bool,
        output_w: f32,
        output_h: f32,
        has_media: bool,
    ) -> (bool, bool, Option<ShellAction>) {
        self.pointer_down = pressed;
        let p = self.pointer;

        // Lock screen captures ALL clicks exclusively!
        if self.lock_screen.is_locked() {
            let act = self
                .lock_screen
                .on_button(pressed, p, output_w, output_h)
                .map(|LockAction::SubmitPassword(pw)| ShellAction::VerifyLockPassword(pw));
            return (true, true, act);
        }

        // 0. Click-to-dismiss notification toasts, Power Dialog, or Context Menu first.
        if self.power_dialog.open {
            let (consumed, clicked) = self.power_dialog.on_button(pressed, p, output_w, output_h);
            if consumed {
                let act = match clicked {
                    Some(0) => {
                        self.lock();
                        None
                    }
                    Some(1) => Some(ShellAction::QuitCompositor),
                    Some(2) => Some(ShellAction::SystemSuspend),
                    Some(3) => Some(ShellAction::SystemReboot),
                    _ => None,
                };
                return (true, true, act);
            }
        }

        if self.context_menu.open {
            let (consumed, clicked) =
                self.context_menu.on_button(pressed, p, &DESKTOP_MENU_ITEMS, output_w, output_h);
            if consumed {
                let act = match clicked {
                    Some(0) => Some(ShellAction::SpawnTerminal),
                    Some(1) => {
                        self.toggle_launcher();
                        None
                    }
                    Some(2) => {
                        self.toggle_control_center();
                        None
                    }
                    Some(3) => {
                        self.toggle_perf_hud();
                        None
                    }
                    Some(4) => {
                        self.toggle_lens_card();
                        None
                    }
                    Some(5) => {
                        self.lock();
                        None
                    }
                    Some(6) => {
                        self.toggle_power_dialog();
                        None
                    }
                    _ => None,
                };
                return (true, true, act);
            }
        }

        if pressed && !mod_held && self.notifications.on_click(p, output_w).is_some() {
            return (true, true, None);
        }

        // 1. Active overlays get first shot at clicks when open.
        if self.launcher.is_open() {
            if pressed {
                let (consumed, launched) = self.launcher.on_click(p, output_w, output_h);
                if consumed {
                    let act = launched.map(|(exec, terminal)| ShellAction::LaunchApp { exec, terminal });
                    return (true, true, act);
                }
            } else {
                return (true, false, None);
            }
        }

        if self.control_center.is_open() || self.control_center.is_dragging() {
            let (consumed, cc_act) = self.control_center.on_button(pressed, p, output_w, has_media);
            if consumed {
                let act = cc_act.and_then(|a| self.map_control_action(a));
                return (true, true, act);
            }
        }

        if !mod_held || !pressed {
            // 2. Top-left dynamic workspace Liquid Glass slider.
            let left_r = self.left_bar_rect();
            let (ws_consumed, ws_changed) = self.ws_slider.on_button(pressed, p, left_r);
            if ws_consumed {
                let act = ws_changed
                    .and_then(|idx| self.visible_ws.get(idx).copied())
                    .map(ShellAction::SwitchWorkspace);
                return (true, true, act);
            }

            // 3. Top-right volume Liquid Glass slider.
            let (vol_consumed, vol_changed) =
                self.vol_slider.on_button(pressed, p, Self::volume_track_rect(output_w));
            if vol_consumed {
                if let Some(v) = vol_changed {
                    self.control_center.sync_volume(v);
                }
                return (true, true, vol_changed.map(ShellAction::SetVolume));
            }
        }

        if pressed && !mod_held {
            // 4. Top-right `+` terminal button or Control Center toggle area.
            if Self::spawn_btn_rect(output_w).contains(p) {
                return (true, true, Some(ShellAction::SpawnTerminal));
            }
            if Self::right_bar_rect(output_w).contains(p) {
                self.toggle_control_center();
                return (true, true, None);
            }
            // 5. Center bar click opens Liquid Glass App Launcher.
            if Self::center_bar_rect(output_w).contains(p) {
                self.toggle_launcher();
                return (true, true, None);
            }
            // 6. Draggable optical lens card.
            if self.show_lens_card && self.card_rect().contains(p) {
                self.dragging_card = true;
                self.drag_offset = p - self.card_pos;
                self.card_glow_target = 0.95;
                return (true, true, None);
            }
        } else if !pressed && self.dragging_card {
            self.dragging_card = false;
            self.card_glow_target = if self.card_rect().contains(p) { 0.40 } else { 0.0 };
            return (true, true, None);
        }

        (false, false, None)
    }

    /// Handles mouse wheel scrolling. Returns `(consumed, Option<ShellAction>)`.
    pub fn on_pointer_scroll(&mut self, delta_y: f32, output_w: f32) -> (bool, Option<ShellAction>) {
        if self.launcher.on_scroll(delta_y) {
            return (true, None);
        }
        // Scroll wheel on dynamic workspace capsule cycles active workspaces smoothly!
        if self.left_bar_rect().expand(4.0).contains(self.pointer) && self.visible_ws.len() > 1 {
            let cur = self.ws_slider.selected();
            let next = if delta_y > 0.0 {
                (cur + 1).min(self.visible_ws.len() - 1)
            } else if delta_y < 0.0 {
                cur.saturating_sub(1)
            } else {
                cur
            };
            if next != cur {
                self.ws_slider.set_selected(next);
                return (true, Some(ShellAction::SwitchWorkspace(self.visible_ws[next])));
            }
            return (true, None);
        }
        if let Some(next) = self
            .vol_slider
            .on_scroll(delta_y, self.pointer, Self::right_bar_rect(output_w))
        {
            self.control_center.sync_volume(next);
            self.osd.show("Volume", next);
            return (true, Some(ShellAction::SetVolume(next)));
        }
        (false, None)
    }

    fn map_control_action(&mut self, act: ControlAction) -> Option<ShellAction> {
        match act {
            ControlAction::ToggleWifi => Some(ShellAction::ToggleWifi),
            ControlAction::ToggleBluetooth => Some(ShellAction::ToggleBluetooth),
            ControlAction::CycleQuality => Some(ShellAction::CycleQuality),
            ControlAction::ToggleLensCard => {
                self.toggle_lens_card();
                None
            }
            ControlAction::OpenPowerDialog => {
                self.toggle_power_dialog();
                None
            }
            ControlAction::SetVolume(v) => {
                self.vol_slider.set_value_external(v);
                self.osd.show("Volume", v);
                Some(ShellAction::SetVolume(v))
            }
            ControlAction::SetFrost(f) => {
                self.osd.show("Glass Frost", f);
                Some(ShellAction::SetFrost(f))
            }
            ControlAction::MediaPrev => Some(ShellAction::MediaPrev),
            ControlAction::MediaPlayPause => Some(ShellAction::MediaPlayPause),
            ControlAction::MediaNext => Some(ShellAction::MediaNext),
        }
    }

    const BAR_Y: f32 = 10.0;
    const BAR_H: f32 = 32.0;

    #[inline]
    fn ws_bar_target_width(count: usize) -> f32 {
        8.0 + count.clamp(1, 9) as f32 * 34.0
    }

    #[inline]
    fn left_bar_rect_for_width(width: f32) -> Rect {
        Rect::from_min_size(vec2(14.0, Self::BAR_Y), vec2(width.max(42.0), Self::BAR_H))
    }

    #[inline]
    fn left_bar_rect(&self) -> Rect {
        Self::left_bar_rect_for_width(self.ws_bar_w.value)
    }

    fn center_bar_rect(output_w: f32) -> Rect {
        let w = (output_w * 0.28).clamp(220.0, 380.0);
        Rect::from_min_size(vec2((output_w - w) * 0.5, Self::BAR_Y), vec2(w, Self::BAR_H))
    }

    fn right_bar_rect(output_w: f32) -> Rect {
        let w = 290.0;
        Rect::from_min_size(vec2(output_w - w - 14.0, Self::BAR_Y), vec2(w, Self::BAR_H))
    }

    fn volume_track_rect(output_w: f32) -> Rect {
        let rb = Self::right_bar_rect(output_w);
        Rect::from_min_size(vec2(rb.min.x + 14.0, rb.min.y + 6.0), vec2(96.0, Self::BAR_H - 12.0))
    }

    fn spawn_btn_rect(output_w: f32) -> Rect {
        let rb = Self::right_bar_rect(output_w);
        Rect::from_min_size(vec2(rb.max.x - 30.0, rb.min.y + 4.0), vec2(24.0, Self::BAR_H - 8.0))
    }

    #[inline]
    fn ink(darkness: f32, alpha: f32) -> Color {
        let v = lerp(0.08, 0.97, darkness);
        Color::rgba(v, v, v, alpha)
    }

    /// Populates the two-pass Liquid Glass & batched UI buffers.
    pub fn build_frame(&mut self, snap: &ShellSnapshot<'_>) -> ShellFrame<'_> {
        self.base_glass_buf.clear();
        self.base_ui_buf.clear();
        self.lens_glass_buf.clear();
        self.refresh_clock();
        self.sync_workspaces(&snap.workspaces, snap.active_workspace);

        let w = snap.output_w;
        let h = snap.output_h;

        // When locked, conceal ALL desktop UI & emit ONLY the Liquid Glass Lock Screen!
        if self.lock_screen.is_locked() {
            self.lock_screen.emit(
                w,
                h,
                &self.clock_cache,
                &self.date_clock_cache,
                snap.launcher_darkness,
                &mut self.base_glass_buf,
                &mut self.base_ui_buf,
            );
            return ShellFrame {
                base_glass: &self.base_glass_buf,
                base_ui: &self.base_ui_buf,
                lens_glass: &self.lens_glass_buf,
            };
        }

        if !snap.has_fullscreen {
            // 0. Glowing focus ring around focused window.
            for pl in snap.placements {
                if pl.focused {
                    let r = Rect::from_min_size(
                        vec2(pl.rect.x as f32 - 1.5, pl.rect.y as f32 - 1.5),
                        vec2(pl.rect.w as f32 + 3.0, pl.rect.h as f32 + 3.0),
                    );
                    self.base_ui_buf.push(UiCmd::Rect {
                        rect: r,
                        corner: Corner::Radius(10.0),
                        color: Color::rgba(0.55, 0.82, 1.0, 0.72),
                        color2: Some(Color::rgba(0.92, 0.65, 1.0, 0.55)),
                        gradient_dir: vec2(1.0, 1.0),
                        stroke: 1.8,
                        soft: 0.0,
                    });
                }
            }

            // 1. Left Top Bar Pill: Dynamic Hyprland-style Liquid Glass Workspace Slider
            //    (starts at `[1]`, expands dynamically to `[1, 2]`, `[1, 2, 4]`, etc.).
            let mut ws_labels = ["1"; 9];
            let mut ws_occupied = [false; 9];
            let count = self.visible_ws.len().min(9);
            for (slot, &ws_id) in self.visible_ws.iter().take(count).enumerate() {
                let idx = (ws_id.saturating_sub(1) as usize).min(8);
                ws_labels[slot] = WS_LABELS[idx];
                ws_occupied[slot] = snap.workspaces[idx].window_count > 0;
            }
            let left_r = self.left_bar_rect();
            self.ws_slider.emit(
                BAR_ID_LEFT,
                left_r,
                snap.left_darkness,
                &ws_labels[..count],
                &ws_occupied[..count],
                &mut self.base_glass_buf,
                &mut self.base_ui_buf,
                &mut self.lens_glass_buf,
            );

            // 2. Center Top Bar Pill: Prominent Time + Active Window / Live Playing Media.
            let center_r = Self::center_bar_rect(w);
            self.base_glass_buf
                .push(Glass::new(center_r, Corner::Capsule, Material::REGULAR).id(BAR_ID_CENTER));
            let center_text: std::borrow::Cow<'static, str> =
                if snap.media.playing && !snap.media.title.is_empty() {
                    format!("{}  ·  ♪ {}", self.clock_cache, truncate_chars(&snap.media.title, 18)).into()
                } else if !snap.active_title.is_empty() {
                    format!("{}  ·  {}", self.clock_cache, truncate_chars(snap.active_title, 22)).into()
                } else {
                    self.date_clock_cache.clone().into()
                };
            self.base_ui_buf.push(UiCmd::Text {
                text: center_text,
                pos: center_r.center(),
                size: 12.5,
                color: Self::ink(snap.center_darkness, 0.95),
                align: TextAlign::Center,
            });

            // 3. Right Top Bar Pill: PipeWire Volume LiquidSlider + Control Center status + `+` button.
            let right_r = Self::right_bar_rect(w);
            let vol_r = Self::volume_track_rect(w);
            self.base_glass_buf
                .push(Glass::new(right_r, Corner::Capsule, Material::REGULAR).id(BAR_ID_RIGHT));
            self.vol_slider.emit(
                vol_r,
                snap.right_darkness,
                &mut self.base_ui_buf,
                &mut self.lens_glass_buf,
            );

            let vol_pct = (self.vol_slider.value * 100.0).round() as u32;
            let gpu_str = snap
                .system
                .gpu_ms
                .map(|ms| format!("{ms:.1}ms"))
                .unwrap_or_else(|| "GL".into());
            let mode_str = if snap.focused_floating { "FLT" } else { "BSP" };
            self.base_ui_buf.push(UiCmd::Text {
                text: format!("{vol_pct:>3}% · {mode_str} · {gpu_str}").into(),
                pos: vec2(vol_r.max.x + 10.0, right_r.center().y),
                size: 11.5,
                color: Self::ink(snap.right_darkness, 0.90),
                align: TextAlign::Left,
            });

            let plus_r = Self::spawn_btn_rect(w);
            self.base_ui_buf.push(UiCmd::Rect {
                rect: plus_r,
                corner: Corner::Capsule,
                color: Color::rgba(1.0, 1.0, 1.0, lerp(0.45, 0.18, snap.right_darkness)),
                color2: None,
                gradient_dir: Vec2::ZERO,
                stroke: 0.0,
                soft: 0.0,
            });
            self.base_ui_buf.push(UiCmd::Text {
                text: "+".into(),
                pos: plus_r.center(),
                size: 14.5,
                color: Self::ink(snap.right_darkness, 0.95),
                align: TextAlign::Center,
            });
        }

        // 4. Optional draggable Liquid Glass Optical Lens Card (`Mod + G`).
        if self.show_lens_card {
            let cr = self.card_rect();
            let mut card = Glass::new(cr, Corner::Radius(28.0), self.card_preset.material())
                .id(LENS_CARD_ID)
                .brightness(if self.dragging_card { 0.04 } else { 0.0 });
            if self.card_glow.value > 0.005 {
                card = card.glow(self.pointer, self.card_glow.value);
            }
            self.base_glass_buf.push(card);

            self.base_ui_buf.push(UiCmd::Text {
                text: format!("Liquid Glass · {}", self.card_preset.name()).into(),
                pos: vec2(cr.center().x, cr.min.y + 26.0),
                size: 13.0,
                color: Color::rgba(1.0, 1.0, 1.0, 0.92),
                align: TextAlign::Center,
            });
            self.base_ui_buf.push(UiCmd::Text {
                text: format!("Drag over terminal · {}+Ctrl+1/2/3", snap.mod_label).into(),
                pos: vec2(cr.center().x, cr.max.y - 22.0),
                size: 11.5,
                color: Color::rgba(1.0, 1.0, 1.0, 0.68),
                align: TextAlign::Center,
            });
        }

        // 5. Liquid Glass Control Center Popover (`Mod + C`).
        if self.control_center.is_visible() {
            self.control_center
                .sync_toggles(snap.system.wifi_on, snap.system.bt_on, self.show_lens_card);
            let mut sys = snap.system;
            sys.lens_card_on = self.show_lens_card;
            self.control_center.emit(
                w,
                snap.cc_darkness,
                &sys,
                snap.media,
                &mut self.base_glass_buf,
                &mut self.base_ui_buf,
                &mut self.lens_glass_buf,
            );
        }

        // 6. Native Liquid Glass Notification Toasts (stacked cleanly on top-right).
        if !self.notifications.is_empty() {
            self.notifications.emit(
                w,
                snap.cc_darkness,
                &mut self.base_glass_buf,
                &mut self.base_ui_buf,
            );
        }

        // 7. Liquid Glass App Launcher (`Mod + Space`).
        if self.launcher.is_visible() {
            self.launcher.emit(
                w,
                h,
                snap.launcher_darkness,
                &mut self.base_glass_buf,
                &mut self.base_ui_buf,
            );
        }

        // 8. Right-click Liquid Glass Desktop Context Menu.
        if self.context_menu.is_visible() {
            self.context_menu.emit(
                CONTEXT_MENU_GLASS_ID,
                &DESKTOP_MENU_ITEMS,
                w,
                h,
                snap.cc_darkness,
                &mut self.base_glass_buf,
                &mut self.base_ui_buf,
            );
        }

        // 9. Floating Liquid Glass Volume / Frost OSD HUD.
        if self.osd.is_visible() {
            self.osd.emit(
                OSD_GLASS_ID,
                w,
                h,
                snap.center_darkness,
                &mut self.base_glass_buf,
                &mut self.base_ui_buf,
            );
        }

        // 10. Centered Liquid Glass Power & Session Modal Sheet (`Mod + Shift + E`).
        if self.power_dialog.is_visible() {
            self.power_dialog.emit(
                POWER_DIALOG_GLASS_ID,
                "Vitra Session",
                "Choose a power or session action for this desktop.",
                POWER_DIALOG_BUTTONS,
                w,
                h,
                snap.launcher_darkness,
                &mut self.base_glass_buf,
                &mut self.base_ui_buf,
            );
        }

        // 11. Toggleable Live Liquid Glass Performance & Frametime HUD (`Mod + P`).
        if self.perf_hud.is_visible() {
            self.perf_hud.emit(
                h,
                snap.left_darkness,
                &snap.perf,
                &mut self.base_glass_buf,
                &mut self.base_ui_buf,
            );
        }

        // 12. Closing transition fade-out for Liquid Glass Lock Screen (after unlock).
        if self.lock_screen.is_visible() {
            self.lock_screen.emit(
                w,
                h,
                &self.clock_cache,
                &self.date_clock_cache,
                snap.launcher_darkness,
                &mut self.base_glass_buf,
                &mut self.base_ui_buf,
            );
        }

        ShellFrame {
            base_glass: &self.base_glass_buf,
            base_ui: &self.base_ui_buf,
            lens_glass: &self.lens_glass_buf,
        }
    }

    /// Returns the slices from the most recent [`build_frame`](Self::build_frame) call
    /// without re-building or copying.
    #[inline]
    pub fn last_frame_slices(&self) -> (&[Glass], &[UiCmd], &[Glass]) {
        (&self.base_glass_buf, &self.base_ui_buf, &self.lens_glass_buf)
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut iter = s.chars();
    let head: String = iter.by_ref().take(max_chars).collect();
    if iter.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_ws_summaries() -> [WorkspaceSummary; 9] {
        std::array::from_fn(|i| WorkspaceSummary {
            id: (i + 1) as u8,
            window_count: 0,
            active: i == 0,
        })
    }

    #[test]
    fn dynamic_workspaces_expand_and_contract_sorted() {
        let mut shell = LiquidShell::new(1920.0, 1080.0, 0.5, 0.5);
        assert_eq!(shell.visible_workspaces(), &[1]);

        let mut ws = empty_ws_summaries();
        ws[0].window_count = 1;
        ws[1].window_count = 1;
        ws[3].window_count = 2;
        ws[0].active = false;
        ws[1].active = true;
        shell.sync_workspaces(&ws, 2);
        assert_eq!(shell.visible_workspaces(), &[1, 2, 4]);

        // Emptying ws 4 contracts the bar cleanly to `[1, 2]`.
        ws[3].window_count = 0;
        shell.sync_workspaces(&ws, 2);
        assert_eq!(shell.visible_workspaces(), &[1, 2]);
    }

    #[test]
    fn lock_screen_captures_input_and_shakes_on_failure() {
        let mut shell = LiquidShell::new(1920.0, 1080.0, 0.5, 0.5);
        shell.set_username("alonexe".into());
        assert!(!shell.is_locked());
        shell.lock();
        assert!(shell.is_locked());
        shell.lock_push_char('a');
        shell.lock_push_char('b');
        let act = shell.lock_submit();
        assert_eq!(act, Some(ShellAction::VerifyLockPassword("ab".into())));
        shell.on_lock_auth_failed();
        assert!(shell.is_locked());
        shell.on_lock_auth_success();
        assert!(!shell.is_locked());
    }
}
