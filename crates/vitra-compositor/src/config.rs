//! Hot-reloadable `vitra.toml` configuration, window rules, and zero-CPU `inotify` watcher.
//!
//! Default path: `$XDG_CONFIG_HOME/vitra/vitra.toml` (or `~/.config/vitra/vitra.toml`).
//! On first run, Vitra automatically writes a well-documented starter config if missing.

use std::ffi::CString;
use std::os::fd::{FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tracing::{info, warn};
use vitra_glass::{GlassTheme, Quality};
use vitra_layout::LayoutConfig;
use vitra_shell::BarPrefs;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct VitraConfig {
    pub general: GeneralConfig,
    pub layout: LayoutSection,
    pub glass: GlassSection,
    pub bar: BarSection,
    pub input: InputSection,
    pub display: DisplaySection,
    #[serde(default)]
    pub output: Vec<OutputRule>,
    #[serde(default)]
    pub bind: Vec<KeybindRule>,
    #[serde(default)]
    pub window_rule: Vec<WindowRule>,
}

impl Default for VitraConfig {
    fn default() -> Self {
        Self {
            general: GeneralConfig::default(),
            layout: LayoutSection::default(),
            glass: GlassSection::default(),
            bar: BarSection::default(),
            input: InputSection::default(),
            display: DisplaySection::default(),
            output: Vec::new(),
            bind: Vec::new(),
            window_rule: vec![
                WindowRule {
                    app_id: Some("foot".into()),
                    title: None,
                    floating: None,
                    fullscreen: None,
                    workspace: None,
                    glass_blur: Some(true),
                },
                WindowRule {
                    app_id: Some("kitty".into()),
                    title: None,
                    floating: None,
                    fullscreen: None,
                    workspace: None,
                    glass_blur: Some(true),
                },
            ],
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct GeneralConfig {
    pub terminal: String,
    pub wallpaper: Option<String>,
    pub wallpaper_dir: Option<String>,
    pub cursor_size: u32,
    pub xwayland: bool,
    pub exec_once: Vec<String>,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            terminal: "foot".into(),
            wallpaper: None,
            wallpaper_dir: None,
            cursor_size: 24,
            xwayland: true,
            exec_once: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct LayoutSection {
    pub gap_inner: i32,
    pub gap_outer: i32,
    pub inset_top: i32,
    pub inset_bottom: i32,
    pub default_ratio: f32,
    pub animate_windows: bool,
}

impl Default for LayoutSection {
    fn default() -> Self {
        let d = LayoutConfig::default();
        Self {
            gap_inner: d.gap_inner,
            gap_outer: d.gap_outer,
            inset_top: d.inset_top,
            inset_bottom: d.inset_bottom,
            default_ratio: d.default_ratio,
            animate_windows: true,
        }
    }
}

impl LayoutSection {
    pub fn to_layout_config(self) -> LayoutConfig {
        LayoutConfig {
            gap_inner: self.gap_inner.clamp(0, 48),
            gap_outer: self.gap_outer.clamp(0, 64),
            inset_top: self.inset_top.clamp(0, 128),
            inset_bottom: self.inset_bottom.clamp(0, 160),
            default_ratio: self.default_ratio.clamp(0.2, 0.8),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct GlassSection {
    pub quality: String,
    /// `"dark"` | `"light"` | `"auto"` | `"system"` (syncs with system color-scheme!).
    pub theme: String,
    pub frost: f32,
    pub app_blur: bool,
    pub app_blur_radius: f32,
    /// macOS-style continuous squircle window corner radius in logical points (`0..=24`).
    pub window_corner_radius: f32,
    /// Automatically harmonize Dark/Light theme & chromatic accent to match the active wallpaper.
    pub auto_theme_from_wallpaper: bool,
    /// Motion feel across Dynamic Island & overlays: `"bloom"` | `"vitra"` | `"subtle"` | `"off"`.
    pub animation_style: String,
}

impl Default for GlassSection {
    fn default() -> Self {
        Self {
            quality: "auto".into(),
            theme: "system".into(),
            frost: 0.5,
            app_blur: true,
            app_blur_radius: 10.0,
            window_corner_radius: 12.0,
            auto_theme_from_wallpaper: false,
            animation_style: "bloom".into(),
        }
    }
}

impl GlassSection {
    pub fn parsed_animation_style(&self) -> vitra_glass::AnimationStyle {
        vitra_glass::AnimationStyle::from_str(&self.animation_style)
    }

    pub fn parsed_quality(&self) -> Quality {
        match self.quality.trim().to_ascii_lowercase().as_str() {
            "full" => Quality::Full,
            "reduced" => Quality::Reduced,
            "low" => Quality::Low,
            _ => Quality::Auto,
        }
    }

    pub fn parsed_theme(&self, system_prefer_dark: bool) -> GlassTheme {
        match self.theme.trim().to_ascii_lowercase().as_str() {
            "dark" => GlassTheme::Dark,
            "light" => GlassTheme::Light,
            "auto" => GlassTheme::Auto,
            _ => {
                if system_prefer_dark {
                    GlassTheme::Dark
                } else {
                    GlassTheme::Light
                }
            }
        }
    }
}

/// Customizable Top Bar visibility preferences (`[bar]` in `vitra.toml`).
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct BarSection {
    pub show_workspaces: bool,
    pub show_window_title: bool,
    pub show_clock: bool,
    pub show_volume: bool,
    pub show_metrics: bool,
}

impl Default for BarSection {
    fn default() -> Self {
        let b = BarPrefs::default();
        Self {
            show_workspaces: b.show_workspaces,
            show_window_title: b.show_window_title,
            show_clock: b.show_clock,
            show_volume: b.show_volume,
            show_metrics: b.show_metrics,
        }
    }
}

impl BarSection {
    pub fn to_bar_prefs(self) -> BarPrefs {
        BarPrefs {
            show_workspaces: self.show_workspaces,
            show_window_title: self.show_window_title,
            show_clock: self.show_clock,
            show_volume: self.show_volume,
            show_metrics: self.show_metrics,
        }
    }

    pub fn from_bar_prefs(b: BarPrefs) -> Self {
        Self {
            show_workspaces: b.show_workspaces,
            show_window_title: b.show_window_title,
            show_clock: b.show_clock,
            show_volume: b.show_volume,
            show_metrics: b.show_metrics,
        }
    }
}

/// Mouse, touchpad, and keyboard input configuration (`[input]` in `vitra.toml`).
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct InputSection {
    /// Libinput pointer acceleration speed (`-1.0` slow .. `0.0` default .. `1.0` fast).
    pub mouse_sensitivity: f64,
    /// When `true`, uses raw `Flat` acceleration profile (ideal for competitive FPS gaming).
    pub mouse_flat_accel: bool,
    /// Touchpad tap-to-click.
    pub tap_to_click: bool,
    /// Touchpad natural (reverse) scrolling.
    pub natural_scroll: bool,
    /// Keyboard repeat rate (keys per second, `15..=60`).
    pub repeat_rate: i32,
    /// Keyboard repeat delay (milliseconds, `150..=600`).
    pub repeat_delay: i32,
    /// XKB keyboard layout (empty string uses system default, e.g. `"us"`, `"de"`, `"us,ru"`).
    pub xkb_layout: String,
}

impl Default for InputSection {
    fn default() -> Self {
        Self {
            mouse_sensitivity: 0.0,
            mouse_flat_accel: false,
            tap_to_click: true,
            natural_scroll: true,
            repeat_rate: 35,
            repeat_delay: 300,
            xkb_layout: String::new(),
        }
    }
}

/// User-defined custom keybinding (`[[bind]]` in `vitra.toml`).
///
/// Example:
/// ```toml
/// [[bind]]
/// mods = ["super"]
/// key = "b"
/// action = "spawn"
/// arg = "firefox"
/// ```
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct KeybindRule {
    #[serde(default)]
    pub mods: Vec<String>,
    pub key: String,
    pub action: String,
    #[serde(default)]
    pub arg: Option<String>,
}

impl KeybindRule {
    /// Returns `true` when the pressed modifiers match this rule's `mods` list exactly.
    pub fn matches_modifiers(
        &self,
        mod_active: bool,
        ctrl: bool,
        shift: bool,
        alt: bool,
        logo: bool,
        mod_is_super: bool,
    ) -> bool {
        let mut req_mod = false;
        let mut req_ctrl = false;
        let mut req_shift = false;
        let mut req_alt = false;

        for m in &self.mods {
            match m.trim().to_ascii_lowercase().as_str() {
                "mod" => req_mod = true,
                "super" | "logo" | "meta" | "win" => {
                    req_mod = true;
                }
                "ctrl" | "control" => req_ctrl = true,
                "shift" => req_shift = true,
                "alt" => {
                    if !mod_is_super {
                        req_mod = true;
                    } else {
                        req_alt = true;
                    }
                }
                _ => {}
            }
        }
        let _ = logo;

        let ok_mod = mod_active == req_mod;
        let ok_ctrl = ctrl == req_ctrl;
        let ok_shift = shift == req_shift;
        let ok_alt = if mod_is_super { alt == req_alt } else { true };
        ok_mod && ok_ctrl && ok_shift && ok_alt
    }
}

/// Display Night Light (hardware CRTC gamma LUT) and idle power settings (`[display]`).
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct DisplaySection {
    /// Hardware Night Light enabled (0.00 ms GPU cost via DRM CRTC gamma LUT).
    pub night_light: bool,
    /// Warm color temperature in Kelvin (`2700..=6500`, default `4200`).
    pub night_light_temp: u32,
    /// Automatically engage Liquid Glass Lock Screen after N seconds idle (`0` = off).
    pub idle_lock_secs: u32,
    /// Automatically turn off displays via DRM DPMS after N seconds idle (`0` = off).
    pub idle_dpms_secs: u32,
}

impl Default for DisplaySection {
    fn default() -> Self {
        Self {
            night_light: false,
            night_light_temp: 4200,
            idle_lock_secs: 0,
            idle_dpms_secs: 0,
        }
    }
}

/// Per-monitor configuration (`[[output]]` in `vitra.toml`).
///
/// Example:
/// ```toml
/// [[output]]
/// name = "DP-1"
/// mode = "2560x1440@144"
/// scale = 1.25
/// vrr = "on_demand"
/// ```
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct OutputRule {
    pub name: String,
    /// Optional `"WxH@Hz"` or `"WxH"` mode selector (e.g. `"1920x1080@144"`).
    #[serde(default)]
    pub mode: Option<String>,
    /// Optional fractional scale (`0.5..=3.0`, default `1.0`).
    #[serde(default)]
    pub scale: Option<f64>,
    /// Optional explicit logical position X.
    #[serde(default)]
    pub x: Option<i32>,
    /// Optional explicit logical position Y.
    #[serde(default)]
    pub y: Option<i32>,
    /// VRR policy: `"on_demand"` / `"auto"` (fullscreen games), `"on"` (always), `"off"`.
    #[serde(default)]
    pub vrr: Option<String>,
}

impl OutputRule {
    /// Parses `mode = "WxH@Hz"` or `"WxH"` into `(width, height, optional_hz)`.
    pub fn parsed_mode(&self) -> Option<(u16, u16, Option<u32>)> {
        let raw = self.mode.as_deref()?.trim();
        let (res, hz_str) = match raw.split_once('@') {
            Some((r, h)) => (r, Some(h.trim_end_matches("Hz").trim_end_matches("hz"))),
            None => (raw, None),
        };
        let (w_str, h_str) = res.split_once('x').or_else(|| res.split_once('X'))?;
        let w = w_str.trim().parse::<u16>().ok()?;
        let h = h_str.trim().parse::<u16>().ok()?;
        let hz = hz_str.and_then(|s| s.trim().parse::<f32>().ok().map(|v| v.round() as u32));
        Some((w, h, hz))
    }
}

/// Declarative per-window rule (`[[window_rule]]` in `vitra.toml`).
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct WindowRule {
    pub app_id: Option<String>,
    pub title: Option<String>,
    pub floating: Option<bool>,
    pub fullscreen: Option<bool>,
    pub workspace: Option<u8>,
    pub glass_blur: Option<bool>,
}

impl WindowRule {
    /// Case-insensitive substring match against `app_id` and/or `title`.
    pub fn matches(&self, app_id: &str, title: &str) -> bool {
        if self.app_id.is_none() && self.title.is_none() {
            return false;
        }
        let app_ok = match &self.app_id {
            Some(pat) => app_id.to_ascii_lowercase().contains(&pat.to_ascii_lowercase()),
            None => true,
        };
        let title_ok = match &self.title {
            Some(pat) => title.to_ascii_lowercase().contains(&pat.to_ascii_lowercase()),
            None => true,
        };
        app_ok && title_ok
    }
}

/// Resolved actions accumulated from all matching `[[window_rule]]` entries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MatchedRules {
    pub floating: Option<bool>,
    pub fullscreen: Option<bool>,
    pub workspace: Option<u8>,
    pub glass_blur: Option<bool>,
}

impl VitraConfig {
    pub fn match_rules(&self, app_id: &str, title: &str) -> MatchedRules {
        let mut out = MatchedRules::default();
        for r in &self.window_rule {
            if r.matches(app_id, title) {
                if r.floating.is_some() {
                    out.floating = r.floating;
                }
                if r.fullscreen.is_some() {
                    out.fullscreen = r.fullscreen;
                }
                if r.workspace.is_some() {
                    out.workspace = r.workspace;
                }
                if r.glass_blur.is_some() {
                    out.glass_blur = r.glass_blur;
                }
            }
        }
        out
    }

    pub fn resolved_wallpaper(&self) -> Option<PathBuf> {
        self.general.wallpaper.as_deref().map(expand_tilde)
    }

    /// Finds a matching `[[output]]` configuration for `output_name` (case-insensitive).
    pub fn find_output_rule(&self, output_name: &str) -> Option<&OutputRule> {
        self.output
            .iter()
            .find(|o| o.name.trim().eq_ignore_ascii_case(output_name))
    }

    /// Saves the current live configuration cleanly to `path` (`~/.config/vitra/vitra.toml`).
    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let body = toml::to_string_pretty(self).map_err(|e| format!("serialize config: {e}"))?;
        let header = "# Vitra — Native Rust Liquid Glass Wayland Compositor Configuration\n\
                      # Saved from Vitra Settings (hot-reloads automatically via inotify)\n\n";
        std::fs::write(path, format!("{header}{body}"))
            .map_err(|e| format!("write {}: {e}", path.display()))
    }
}

pub fn default_config_path() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg).join("vitra").join("vitra.toml");
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    PathBuf::from(home).join(".config").join("vitra").join("vitra.toml")
}

pub fn load_or_create_config(path: &Path) -> VitraConfig {
    if !path.exists() {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Err(err) = std::fs::write(path, DEFAULT_VITRA_TOML) {
            warn!("Could not write starter config {}: {err}", path.display());
        } else {
            info!("Created starter config: {}", path.display());
        }
    }
    load_config(path)
}

pub fn load_config(path: &Path) -> VitraConfig {
    match std::fs::read_to_string(path) {
        Ok(src) => match toml::from_str::<VitraConfig>(&src) {
            Ok(cfg) => {
                info!("Loaded config: {}", path.display());
                cfg
            }
            Err(err) => {
                warn!("Invalid TOML in {}: {err}; keeping defaults", path.display());
                VitraConfig::default()
            }
        },
        Err(_) => VitraConfig::default(),
    }
}

fn expand_tilde(s: &str) -> PathBuf {
    if let Some(rest) = s.strip_prefix("~/") {
        let home = std::env::var("HOME").unwrap_or_default();
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(s)
}

/// Zero-CPU Linux `inotify` watcher on `~/.config/vitra/` for instant live hot-reload
/// (handles atomic editor save-and-rename like vim/nano/VS Code seamlessly!).
pub fn create_config_inotify_fd(config_path: &Path) -> Option<OwnedFd> {
    let dir = config_path.parent()?;
    let _ = std::fs::create_dir_all(dir);
    let c_dir = CString::new(dir.to_string_lossy().as_bytes()).ok()?;

    let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
    if fd < 0 {
        return None;
    }
    let mask = libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO | libc::IN_CREATE;
    let wd = unsafe { libc::inotify_add_watch(fd, c_dir.as_ptr(), mask) };
    if wd < 0 {
        unsafe { libc::close(fd) };
        return None;
    }
    Some(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Drains pending `inotify` events from `fd`. Returns `true` if any event was read.
pub fn drain_inotify_fd(fd: std::os::fd::BorrowedFd<'_>) -> bool {
    use std::os::fd::AsRawFd;
    let mut buf = [0u8; 4096];
    let mut saw = false;
    loop {
        let n = unsafe { libc::read(fd.as_raw_fd(), buf.as_mut_ptr() as *mut _, buf.len()) };
        if n <= 0 {
            break;
        }
        saw = true;
    }
    saw
}

const DEFAULT_VITRA_TOML: &str = r#"# Vitra — Native Rust Liquid Glass Wayland Compositor Configuration
# Editing and saving this file hot-reloads Vitra automatically (0% idle CPU via inotify)!

[general]
terminal = "foot"
# wallpaper = "~/Pictures/wallpaper.png"
xwayland = true
exec_once = []

[layout]
gap_inner = 10
gap_outer = 14
inset_top = 52
inset_bottom = 14
default_ratio = 0.5
animate_windows = true

[glass]
# "auto" | "full" | "reduced" | "low"
quality = "auto"
# "system" | "dark" | "light" | "auto" (harmonizes all glass panels + GTK/Electron/portal apps!)
theme = "system"
# 0.0 (crystal clear) .. 0.5 (balanced) .. 1.0 (heavy frost)
frost = 0.5
app_blur = true
app_blur_radius = 10.0

[bar]
show_workspaces = true
show_window_title = true
show_clock = true
show_volume = true
show_metrics = true

# Example per-window rules (case-insensitive substring match on app_id / title):
[[window_rule]]
app_id = "foot"
glass_blur = true

[[window_rule]]
app_id = "kitty"
glass_blur = true

[[window_rule]]
app_id = "pavucontrol"
floating = true
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_default_starter_toml_and_matches_rules() {
        let cfg: VitraConfig = toml::from_str(DEFAULT_VITRA_TOML).expect("valid starter toml");
        assert_eq!(cfg.general.terminal, "foot");
        assert_eq!(cfg.layout.gap_inner, 10);
        assert!(cfg.layout.animate_windows);
        assert_eq!(cfg.glass.parsed_quality(), Quality::Auto);

        let m = cfg.match_rules("foot", "fish ~");
        assert_eq!(m.glass_blur, Some(true));
        assert_eq!(m.floating, None);

        let p = cfg.match_rules("org.pulseaudio.pavucontrol", "Volume Control");
        assert_eq!(p.floating, Some(true));
    }

    #[test]
    fn parses_input_section_and_custom_keybinds() {
        let sample = r#"
[input]
mouse_sensitivity = -0.25
mouse_flat_accel = true
tap_to_click = false
natural_scroll = true
repeat_rate = 45
xkb_layout = "us"

[[bind]]
mods = ["super", "shift"]
key = "b"
action = "spawn"
arg = "firefox"
"#;
        let cfg: VitraConfig = toml::from_str(sample).expect("valid input & bind config");
        assert!((cfg.input.mouse_sensitivity - (-0.25)).abs() < 1e-6);
        assert!(cfg.input.mouse_flat_accel);
        assert!(!cfg.input.tap_to_click);
        assert_eq!(cfg.input.repeat_rate, 45);
        assert_eq!(cfg.bind.len(), 1);
        assert!(cfg.bind[0].matches_modifiers(true, false, true, false, true, true));
        assert!(!cfg.bind[0].matches_modifiers(true, false, false, false, true, true));
    }

    #[test]
    fn parses_display_and_output_rules() {
        let sample = r#"
[display]
night_light = true
night_light_temp = 3800
idle_lock_secs = 300
idle_dpms_secs = 600

[[output]]
name = "DP-1"
mode = "2560x1440@144"
scale = 1.25
vrr = "on"
"#;
        let cfg: VitraConfig = toml::from_str(sample).expect("valid display & output config");
        assert!(cfg.display.night_light);
        assert_eq!(cfg.display.night_light_temp, 3800);
        assert_eq!(cfg.display.idle_lock_secs, 300);
        assert_eq!(cfg.display.idle_dpms_secs, 600);
        let out = cfg.find_output_rule("dp-1").unwrap();
        assert_eq!(out.parsed_mode(), Some((2560, 1440, Some(144))));
        assert_eq!(out.scale, Some(1.25));
    }
}
