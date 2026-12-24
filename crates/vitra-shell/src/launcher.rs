//! Spotlight-style Liquid Glass App Launcher (`Mod + Space`).
//!
//! Scans XDG `.desktop` entries lazily in pure Rust (zero external daemon or
//! IPC), scores matches with prefix/substring fuzzy ranking, and animates in
//! by optical thickening (`presence: 0 -> 1`) with a spring-gliding selection pill.

use std::collections::HashSet;
use std::path::PathBuf;

use vitra_glass::{
    Color, Corner, Glass, LiquidScrollArea, LiquidTextEdit, Material, Rect, Spring, TextAlign,
    Tuning, UiCmd, Vec2, lerp, vec2,
};

pub const LAUNCHER_GLASS_ID: u64 = 20;
const MAX_VISIBLE_ROWS: usize = 7;
const ROW_H: f32 = 42.0;

/// One parsed desktop application entry.
#[derive(Clone, Debug)]
pub struct AppEntry {
    pub name: String,
    pub name_lower: String,
    pub subtitle: String,
    pub exec: String,
    pub icon: String,
    pub terminal: bool,
}

/// Spotlight Liquid Glass app launcher state (powered by [`LiquidTextEdit`] & [`LiquidScrollArea`]).
pub struct AppLauncher {
    open: bool,
    loaded: bool,
    apps: Vec<AppEntry>,
    input: LiquidTextEdit,
    scroll: LiquidScrollArea,
    /// Indices into `apps` matching `input`, sorted best-first.
    matches: Vec<usize>,
    selected: usize,
    hovered_row: Option<usize>,

    /// Optical thickening presence (`0.0` hidden .. `1.0` open).
    presence: Spring,
    /// Spring-gliding row highlight Y center relative to visible list top.
    highlight_y: Spring,
}

impl Default for AppLauncher {
    fn default() -> Self {
        Self::new()
    }
}

impl AppLauncher {
    pub fn new() -> Self {
        Self {
            open: false,
            loaded: false,
            apps: Vec::new(),
            input: LiquidTextEdit::new(),
            scroll: LiquidScrollArea::new(),
            matches: Vec::with_capacity(64),
            selected: 0,
            hovered_row: None,
            presence: Spring::new(0.0),
            highlight_y: Spring::new(ROW_H * 0.5),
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

    pub fn toggle(&mut self) {
        if self.open {
            self.close();
        } else {
            self.open();
        }
    }

    pub fn open(&mut self) {
        if !self.loaded {
            self.apps = scan_desktop_entries();
            self.loaded = true;
        }
        self.open = true;
        self.input.clear();
        self.scroll.reset();
        self.selected = 0;
        self.hovered_row = None;
        self.refilter();
        self.highlight_y.set(ROW_H * 0.5);
    }

    pub fn close(&mut self) {
        self.open = false;
        self.hovered_row = None;
    }

    pub fn push_char(&mut self, ch: char) {
        if self.open && self.input.insert_char(ch) {
            self.refilter();
        }
    }

    pub fn backspace(&mut self) {
        if self.open && self.input.backspace() {
            self.refilter();
        }
    }

    pub fn delete(&mut self) {
        if self.open && self.input.delete() {
            self.refilter();
        }
    }

    pub fn clear_input(&mut self) {
        if self.open && !self.input.is_empty() {
            self.input.clear();
            self.refilter();
        }
    }

    pub fn delete_word(&mut self) {
        if self.open && self.input.delete_word_back() {
            self.refilter();
        }
    }

    pub fn move_caret(&mut self, delta: isize) {
        if !self.open {
            return;
        }
        match delta {
            d if d < -1 => self.input.move_home(),
            -1 => self.input.move_left(),
            1 => self.input.move_right(),
            _ => self.input.move_end(),
        }
    }

    pub fn on_scroll(&mut self, delta_y: f32) -> bool {
        if !self.open {
            return false;
        }
        let view_h = MAX_VISIBLE_ROWS as f32 * ROW_H;
        self.scroll.set_bounds(self.matches.len() as f32 * ROW_H, view_h);
        self.scroll.scroll_by(delta_y * 2.2);
        true
    }

    pub fn move_selection(&mut self, delta: isize) {
        let total = self.matches.len();
        if total == 0 {
            self.selected = 0;
            return;
        }
        let next = (self.selected as isize + delta).rem_euclid(total as isize) as usize;
        self.selected = next;
        let view_h = MAX_VISIBLE_ROWS as f32 * ROW_H;
        self.scroll.set_bounds(total as f32 * ROW_H, view_h);
        self.scroll
            .ensure_visible(next as f32 * ROW_H, (next + 1) as f32 * ROW_H, view_h);
    }

    /// Returns `(exec_command, needs_terminal)` for the currently selected app and closes launcher.
    pub fn activate_selected(&mut self) -> Option<(String, bool)> {
        let &app_idx = self.matches.get(self.selected)?;
        let app = &self.apps[app_idx];
        let result = (app.exec.clone(), app.terminal);
        self.close();
        Some(result)
    }

    pub fn tick(&mut self, dt: f32) -> bool {
        let mut moving = false;
        let target_p = if self.open { 1.0 } else { 0.0 };
        let p_tuning = if self.open { Tuning::new(0.26, 0.80) } else { Tuning::SNAP };
        moving |= self.presence.step(target_p, p_tuning, dt);
        moving |= self.scroll.tick(dt);

        let target_y = self.selected as f32 * ROW_H + ROW_H * 0.5 - self.scroll.offset.value;
        moving |= self.highlight_y.step_within(target_y, Tuning::new(0.22, 0.86), dt, 0.05);
        moving
    }

    fn panel_rect(&self, output_w: f32, output_h: f32) -> Rect {
        let w = (output_w * 0.44).clamp(420.0, 580.0);
        let rows = self.matches.len().clamp(1, MAX_VISIBLE_ROWS);
        let h = 68.0 + rows as f32 * ROW_H + 14.0;
        let x = (output_w - w) * 0.5;
        let y = (output_h * 0.16).max(66.0);
        Rect::from_min_size(vec2(x, y), vec2(w, h))
    }

    /// Handles pointer motion while open. Returns `true` if hover changed.
    pub fn on_motion(&mut self, pos: Vec2, output_w: f32, output_h: f32) -> bool {
        if !self.open {
            return false;
        }
        let panel = self.panel_rect(output_w, output_h);
        let list_top = panel.min.y + 64.0;
        let view_h = self.matches.len().min(MAX_VISIBLE_ROWS) as f32 * ROW_H;
        let mut next_hover = None;
        if pos.x >= panel.min.x + 10.0
            && pos.x <= panel.max.x - 10.0
            && pos.y >= list_top
            && pos.y < list_top + view_h
        {
            let row = ((pos.y - list_top + self.scroll.offset.value) / ROW_H).floor() as isize;
            if row >= 0 && (row as usize) < self.matches.len() {
                next_hover = Some(row as usize);
            }
        }
        if next_hover != self.hovered_row {
            self.hovered_row = next_hover;
            if let Some(r) = next_hover {
                self.selected = r;
            }
            return true;
        }
        false
    }

    /// Handles left click while open.
    /// Returns `(consumed, Option<(exec, terminal)>)`.
    pub fn on_click(&mut self, pos: Vec2, output_w: f32, output_h: f32) -> (bool, Option<(String, bool)>) {
        if !self.open {
            return (false, None);
        }
        let panel = self.panel_rect(output_w, output_h);
        if !panel.contains(pos) {
            self.close();
            return (true, None);
        }
        let list_top = panel.min.y + 64.0;
        let view_h = self.matches.len().min(MAX_VISIBLE_ROWS) as f32 * ROW_H;
        if pos.y >= list_top && pos.y < list_top + view_h {
            let row = ((pos.y - list_top + self.scroll.offset.value) / ROW_H).floor() as isize;
            if row >= 0 && (row as usize) < self.matches.len() {
                self.selected = row as usize;
                return (true, self.activate_selected());
            }
        }
        (true, None)
    }

    /// Emits the Spotlight Liquid Glass panel + search box + results.
    pub fn emit(
        &self,
        output_w: f32,
        output_h: f32,
        darkness: f32,
        base_glass: &mut Vec<Glass>,
        base_ui: &mut Vec<UiCmd>,
    ) {
        let p = self.presence.value.clamp(0.0, 1.0);
        if p <= 0.01 {
            return;
        }

        let base_rect = self.panel_rect(output_w, output_h);
        let scale = vitra_glass::active_animation_style().overlay_scale(p);
        let rect = base_rect.scale_from_center(scale, scale);

        let panel_r = vitra_glass::active_corner_radius().clamp(8.0, 28.0);
        let search_r_rad = vitra_glass::concentric_radius(panel_r, 10.0, 6.0);
        let row_r_rad = vitra_glass::concentric_radius(panel_r, 12.0, 6.0);
        let acc = vitra_glass::active_accent();

        // Thick Liquid Glass overlay (thickens optically via `presence(p)`!).
        base_glass.push(
            Glass::new(rect, Corner::Radius(panel_r), Material::THICK)
                .id(LAUNCHER_GLASS_ID)
                .presence(p),
        );

        let ink = |a: f32| {
            let v = lerp(0.08, 0.97, darkness);
            Color::rgba(v, v, v, a * p)
        };

        // Search input capsule.
        let search_r = Rect::from_min_size(
            vec2(rect.min.x + 14.0, rect.min.y + 14.0),
            vec2(rect.width() - 28.0, 40.0),
        );
        base_ui.push(UiCmd::Rect {
            rect: search_r,
            corner: Corner::Radius(search_r_rad),
            color: Color::rgba(1.0, 1.0, 1.0, lerp(0.42, 0.12, darkness) * p),
            color2: None,
            gradient_dir: Vec2::ZERO,
            stroke: 0.0,
            soft: 0.0,
        });

        let prompt: std::borrow::Cow<'static, str> = if self.input.is_empty() {
            std::borrow::Cow::Borrowed("Search apps…")
        } else {
            std::borrow::Cow::Owned(self.input.display_with_caret())
        };
        let prompt_alpha = if self.input.is_empty() { 0.50 } else { 0.96 };
        base_ui.push(UiCmd::Text {
            text: prompt,
            pos: vec2(search_r.min.x + 16.0, search_r.center().y),
            size: 15.0,
            color: ink(prompt_alpha),
            align: TextAlign::Left,
        });

        let count_label = format!("{} apps", self.matches.len());
        base_ui.push(UiCmd::Text {
            text: count_label.into(),
            pos: vec2(search_r.max.x - 14.0, search_r.center().y),
            size: 11.5,
            color: ink(0.48),
            align: TextAlign::Right,
        });

        // Subtle divider below search box.
        let div_y = rect.min.y + 61.0;
        base_ui.push(UiCmd::Line {
            a: vec2(rect.min.x + 18.0, div_y),
            b: vec2(rect.max.x - 18.0, div_y),
            stroke: 0.75,
            color: ink(0.14),
        });

        let list_top = rect.min.y + 64.0;
        let vis_count = self.matches.len().min(MAX_VISIBLE_ROWS);
        let view_h = vis_count as f32 * ROW_H;

        if vis_count == 0 {
            base_ui.push(UiCmd::Text {
                text: "No matching applications".into(),
                pos: vec2(rect.center().x, list_top + ROW_H * 0.5),
                size: 13.0,
                color: ink(0.52),
                align: TextAlign::Center,
            });
            return;
        }

        // Spring-gliding active row highlight pill (clamped cleanly inside visible scroll window).
        let hl_cy = (list_top + self.highlight_y.value).clamp(list_top + ROW_H * 0.5, list_top + view_h - ROW_H * 0.5);
        let hl_rect = Rect::from_center_size(
            vec2(rect.center().x, hl_cy),
            vec2(rect.width() - 24.0, ROW_H - 6.0),
        );
        base_ui.push(UiCmd::Rect {
            rect: hl_rect,
            corner: Corner::Radius(row_r_rad),
            color: acc.alpha(lerp(0.28, 0.36, darkness) * p),
            color2: Some(acc.lerp(Color::WHITE, 0.25).alpha(lerp(0.18, 0.22, darkness) * p)),
            gradient_dir: vec2(1.0, 0.0),
            stroke: 0.0,
            soft: 0.0,
        });

        // Scrolled visible window of apps via `LiquidScrollArea`.
        let scroll_off = self.scroll.offset.value;
        let first_idx = ((scroll_off / ROW_H).floor().max(0.0) as usize).min(self.matches.len());
        let last_idx = (first_idx + MAX_VISIBLE_ROWS + 1).min(self.matches.len());

        for row_idx in first_idx..last_idx {
            let app_idx = self.matches[row_idx];
            let app = &self.apps[app_idx];
            let cy = list_top + row_idx as f32 * ROW_H + ROW_H * 0.5 - scroll_off;
            if cy < list_top + 6.0 || cy > list_top + view_h - 6.0 {
                continue;
            }
            let is_sel = row_idx == self.selected;

            // Real XDG application icon (with seamless tinted monogram fallback while decoding).
            let badge_r = Rect::from_center_size(vec2(rect.min.x + 34.0, cy), vec2(28.0, 28.0));
            let hue_tint = badge_color_for(&app.name);
            let initial = app
                .name
                .chars()
                .next()
                .unwrap_or('A')
                .to_ascii_uppercase();
            base_ui.push(UiCmd::Icon {
                name: app.icon.clone().into(),
                rect: badge_r,
                corner: Corner::Radius(7.0),
                alpha: (if is_sel { 1.0 } else { 0.92 }) * p,
                fallback_color: hue_tint.alpha((if is_sel { 0.85 } else { 0.52 }) * p),
                fallback_initial: initial,
            });

            // App Name.
            base_ui.push(UiCmd::Text {
                text: app.name.clone().into(),
                pos: vec2(rect.min.x + 56.0, cy),
                size: 13.5,
                color: ink(if is_sel { 0.98 } else { 0.86 }),
                align: TextAlign::Left,
            });

            // Subtitle / hint on right.
            if !app.subtitle.is_empty() {
                base_ui.push(UiCmd::Text {
                    text: app.subtitle.clone().into(),
                    pos: vec2(rect.max.x - 22.0, cy),
                    size: 11.0,
                    color: ink(if is_sel { 0.72 } else { 0.44 }),
                    align: TextAlign::Right,
                });
            }
        }

        // Fading macOS capsule scrollbar when list scrolls.
        let view_rect = Rect::from_min_size(vec2(rect.min.x + 6.0, list_top), vec2(rect.width() - 12.0, view_h));
        self.scroll
            .emit_scrollbar(view_rect, self.matches.len() as f32 * ROW_H, darkness, p, base_ui);
    }

    fn refilter(&mut self) {
        self.matches.clear();
        self.scroll.reset();
        let q = self.input.as_str().trim().to_ascii_lowercase();
        if q.is_empty() {
            self.matches.extend(0..self.apps.len());
            self.selected = 0;
            return;
        }

        let mut scored: Vec<(i32, usize)> = self
            .apps
            .iter()
            .enumerate()
            .filter_map(|(idx, app)| score_match(&app.name_lower, &app.subtitle, &q).map(|s| (s, idx)))
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| self.apps[a.1].name.cmp(&self.apps[b.1].name)));
        self.matches.extend(scored.into_iter().map(|(_, i)| i));
        self.selected = 0;
    }
}

fn score_match(name_lower: &str, subtitle: &str, q: &str) -> Option<i32> {
    if name_lower == q {
        return Some(1000);
    }
    if name_lower.starts_with(q) {
        return Some(800 - name_lower.len() as i32);
    }
    if let Some(pos) = name_lower.find(q) {
        return Some(500 - pos as i32 * 4);
    }
    let sub_lower = subtitle.to_ascii_lowercase();
    if sub_lower.contains(q) {
        return Some(300);
    }
    // Ordered fuzzy subsequence match.
    let mut chars = q.chars().peekable();
    let mut score = 100;
    for (i, c) in name_lower.chars().enumerate() {
        if chars.peek() == Some(&c) {
            chars.next();
            score += 20 - (i as i32).min(15);
            if chars.peek().is_none() {
                return Some(score);
            }
        }
    }
    None
}

fn badge_color_for(name: &str) -> Color {
    let h = name.bytes().fold(0u32, |acc, b| acc.wrapping_mul(31).wrapping_add(b as u32));
    const PALETTE: [Color; 6] = [
        Color::rgba(0.22, 0.58, 0.96, 1.0),
        Color::rgba(0.55, 0.36, 0.95, 1.0),
        Color::rgba(0.16, 0.72, 0.62, 1.0),
        Color::rgba(0.92, 0.45, 0.25, 1.0),
        Color::rgba(0.86, 0.30, 0.58, 1.0),
        Color::rgba(0.32, 0.68, 0.42, 1.0),
    ];
    PALETTE[(h as usize) % PALETTE.len()]
}

/// Scans standard XDG application directories for launchable `.desktop` entries.
pub fn scan_desktop_entries() -> Vec<AppEntry> {
    let home = std::env::var("HOME").unwrap_or_default();
    let dirs = [
        PathBuf::from(format!("{home}/.local/share/applications")),
        PathBuf::from(format!("{home}/.local/share/flatpak/exports/share/applications")),
        PathBuf::from("/var/lib/flatpak/exports/share/applications"),
        PathBuf::from("/usr/local/share/applications"),
        PathBuf::from("/usr/share/applications"),
    ];

    let mut seen = HashSet::new();
    let mut apps = Vec::with_capacity(128);

    // Built-in native `vitra-ui` Liquid Glass utilities (zero extra GPU contexts, ~2.5 MiB RSS!).
    let vitra_calc_exec = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("vitra-calc")))
        .filter(|p| p.is_file())
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "vitra-calc".to_string());
    if seen.insert("vitra calculator".to_string()) {
        apps.push(AppEntry {
            name: "Vitra Calculator".into(),
            name_lower: "vitra calculator".into(),
            subtitle: "Native Liquid Glass UI".into(),
            exec: vitra_calc_exec,
            icon: "accessories-calculator".into(),
            terminal: false,
        });
    }

    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("desktop") {
                continue;
            }
            let Ok(content) = std::fs::read_to_string(&path) else { continue };
            if let Some(app) = parse_desktop_file(&content) {
                if seen.insert(app.name_lower.clone()) {
                    apps.push(app);
                }
            }
        }
    }

    apps.sort_by(|a, b| a.name_lower.cmp(&b.name_lower));
    apps
}

fn parse_desktop_file(content: &str) -> Option<AppEntry> {
    let mut in_main = false;
    let mut name: Option<String> = None;
    let mut generic: Option<String> = None;
    let mut exec: Option<String> = None;
    let mut icon: Option<String> = None;
    let mut terminal = false;
    let mut is_app = false;

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            in_main = line == "[Desktop Entry]";
            continue;
        }
        if !in_main {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        match k {
            "Type" => is_app = v == "Application",
            "NoDisplay" | "Hidden" if v.eq_ignore_ascii_case("true") => return None,
            "Terminal" => terminal = v.eq_ignore_ascii_case("true"),
            "Name" if name.is_none() => name = Some(v.to_string()),
            "GenericName" if generic.is_none() => generic = Some(v.to_string()),
            "Exec" if exec.is_none() => exec = Some(clean_exec(v)),
            "Icon" if icon.is_none() => icon = Some(v.trim().to_string()),
            _ => {}
        }
    }

    if !is_app {
        return None;
    }
    let name = name?;
    let exec = exec.filter(|e| !e.is_empty())?;
    let subtitle = generic.unwrap_or_else(|| {
        exec.split_whitespace().next().unwrap_or("").to_string()
    });
    let name_lower = name.to_ascii_lowercase();
    let icon = icon.unwrap_or_default();
    Some(AppEntry { name, name_lower, subtitle, exec, icon, terminal })
}

/// Strips freedesktop `%u/%U/%f/%F/%i/%c/%k` placeholders from `Exec=`.
fn clean_exec(raw: &str) -> String {
    let mut out = Vec::new();
    for tok in raw.split_whitespace() {
        if tok.starts_with('%') && tok.len() == 2 {
            continue;
        }
        out.push(tok);
    }
    out.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_desktop_and_strips_field_codes() {
        let sample = "\
[Desktop Entry]
Type=Application
Name=Firefox
GenericName=Web Browser
Icon=firefox
Exec=/usr/lib/firefox/firefox %u
Terminal=false
";
        let app = parse_desktop_file(sample).unwrap();
        assert_eq!(app.name, "Firefox");
        assert_eq!(app.icon, "firefox");
        assert_eq!(app.exec, "/usr/lib/firefox/firefox");
        assert!(!app.terminal);
    }

    #[test]
    fn skips_nodisplay_entries() {
        let sample = "\
[Desktop Entry]
Type=Application
Name=Hidden Helper
Exec=helper
NoDisplay=true
";
        assert!(parse_desktop_file(sample).is_none());
    }

    #[test]
    fn fuzzy_scoring_ranks_prefix_above_subsequence() {
        let s1 = score_match("firefox", "Web Browser", "fir").unwrap();
        let s2 = score_match("file roller", "Archive Manager", "fir").unwrap();
        assert!(s1 > s2);
    }
}
