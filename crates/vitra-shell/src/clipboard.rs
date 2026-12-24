//! Built-in native Liquid Glass Clipboard History overlay (`Mod + Shift + V`).
//!
//! Replaces external `cliphist` / `wl-paste --watch` daemons completely inside Vitra's
//! single binary (zero extra processes, unified corner curve & dynamic accent!).

use vitra_glass::{
    Color, Corner, Glass, LiquidScrollArea, Material, Rect, Spring, TextAlign, Tuning, UiCmd,
    Vec2, active_accent, active_corner_radius, concentric_radius, lerp, vec2,
};

const CLIPBOARD_GLASS_ID: u64 = 160;
const PANEL_W: f32 = 460.0;
const HEADER_H: f32 = 46.0;
const ROW_H: f32 = 44.0;
const MAX_VISIBLE_ROWS: usize = 7;
const MAX_HISTORY: usize = 24;

pub struct ClipboardOverlay {
    open: bool,
    entries: Vec<String>,
    selected: usize,
    presence: Spring,
    highlight_y: Spring,
    scroll: LiquidScrollArea,
}

impl ClipboardOverlay {
    pub fn new() -> Self {
        Self {
            open: false,
            entries: Vec::with_capacity(MAX_HISTORY),
            selected: 0,
            presence: Spring::new(0.0),
            highlight_y: Spring::new(ROW_H * 0.5),
            scroll: LiquidScrollArea::new(),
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
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn push_entry(&mut self, text: String) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        if let Some(pos) = self.entries.iter().position(|e| e == &text) {
            if pos == 0 {
                return;
            }
            self.entries.remove(pos);
        }
        self.entries.insert(0, text);
        if self.entries.len() > MAX_HISTORY {
            self.entries.truncate(MAX_HISTORY);
        }
        self.selected = 0;
    }

    pub fn toggle(&mut self) {
        self.open = !self.open;
        if self.open {
            self.selected = 0;
            self.scroll.reset();
            self.highlight_y = Spring::new(ROW_H * 0.5);
        }
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    pub fn move_selection(&mut self, delta: isize) {
        if self.entries.is_empty() {
            self.selected = 0;
            return;
        }
        let len = self.entries.len() as isize;
        self.selected = (self.selected as isize + delta).rem_euclid(len) as usize;
        let vis_h = (self.entries.len().min(MAX_VISIBLE_ROWS) as f32) * ROW_H;
        self.scroll
            .ensure_visible(self.selected as f32 * ROW_H, ROW_H, vis_h);
    }

    pub fn activate_selected(&mut self) -> Option<String> {
        let item = self.entries.get(self.selected).cloned()?;
        self.open = false;
        Some(item)
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.selected = 0;
    }

    pub fn panel_rect(&self, ow: f32, oh: f32) -> Rect {
        let rows = self.entries.len().clamp(1, MAX_VISIBLE_ROWS) as f32;
        let h = HEADER_H + rows * ROW_H + 16.0;
        let x = ((ow - PANEL_W) * 0.5).round();
        let y = ((oh - h) * 0.34).max(66.0).round();
        Rect::from_min_size(vec2(x, y), vec2(PANEL_W, h))
    }

    pub fn tick(&mut self, dt: f32) -> bool {
        let style = vitra_glass::active_animation_style();
        let mut moving = style.step_presence(&mut self.presence, self.open, dt);
        let vis_rows = self.entries.len().clamp(1, MAX_VISIBLE_ROWS) as f32;
        self.scroll.set_bounds(self.entries.len() as f32 * ROW_H, vis_rows * ROW_H);
        moving |= self.scroll.tick(dt);

        let target_y = self.selected as f32 * ROW_H + ROW_H * 0.5 - self.scroll.offset.value;
        moving |= self.highlight_y.step(target_y, Tuning::new(0.16, 0.88), dt);
        moving
    }

    pub fn on_pointer_motion(&mut self, pos: Vec2, ow: f32, oh: f32) -> bool {
        if !self.open {
            return false;
        }
        let r = self.panel_rect(ow, oh);
        let list_top = r.min.y + HEADER_H + 4.0;
        let vis_h = self.entries.len().min(MAX_VISIBLE_ROWS) as f32 * ROW_H;
        if pos.x >= r.min.x && pos.x <= r.max.x && pos.y >= list_top && pos.y <= list_top + vis_h {
            let idx = ((pos.y - list_top + self.scroll.offset.value) / ROW_H).floor() as usize;
            if idx < self.entries.len() && idx != self.selected {
                self.selected = idx;
                return true;
            }
        }
        false
    }

    pub fn on_scroll(&mut self, dy: f32) -> bool {
        if !self.open {
            return false;
        }
        let vis_rows = self.entries.len().clamp(1, MAX_VISIBLE_ROWS) as f32;
        self.scroll.set_bounds(self.entries.len() as f32 * ROW_H, vis_rows * ROW_H);
        self.scroll.scroll_by(dy * 2.4);
        true
    }

    pub fn on_pointer_button(&mut self, pos: Vec2, pressed: bool, ow: f32, oh: f32) -> (bool, Option<String>) {
        if !self.open {
            return (false, None);
        }
        if !pressed {
            return (true, None);
        }
        let r = self.panel_rect(ow, oh);
        if !r.contains(pos) {
            self.open = false;
            return (true, None);
        }
        let list_top = r.min.y + HEADER_H + 4.0;
        let vis_h = self.entries.len().min(MAX_VISIBLE_ROWS) as f32 * ROW_H;
        if pos.y >= list_top && pos.y <= list_top + vis_h && !self.entries.is_empty() {
            let idx = ((pos.y - list_top + self.scroll.offset.value) / ROW_H).floor() as usize;
            if idx < self.entries.len() {
                self.selected = idx;
                return (true, self.activate_selected());
            }
        }
        (true, None)
    }

    pub fn emit(
        &self,
        ow: f32,
        oh: f32,
        darkness: f32,
        base_glass: &mut Vec<Glass>,
        base_ui: &mut Vec<UiCmd>,
    ) {
        let p = self.presence.value.clamp(0.0, 1.0);
        if p <= 0.01 {
            return;
        }
        let base_r = self.panel_rect(ow, oh);
        let scale = vitra_glass::active_animation_style().overlay_scale(p);
        let rect = base_r.scale_from_center(scale, scale);

        let panel_r = active_corner_radius().clamp(8.0, 28.0);
        let row_r = concentric_radius(panel_r, 12.0, 6.0);
        let acc = active_accent();

        base_glass.push(
            Glass::new(rect, Corner::Radius(panel_r), Material::THICK)
                .id(CLIPBOARD_GLASS_ID)
                .presence(p),
        );

        let ink = |a: f32| {
            let v = lerp(0.08, 0.97, darkness);
            Color::rgba(v, v, v, a * p)
        };

        base_ui.push(UiCmd::Text {
            text: "Clipboard History".into(),
            pos: vec2(rect.min.x + 18.0, rect.min.y + HEADER_H * 0.52),
            size: 14.5,
            color: ink(0.96),
            align: TextAlign::Left,
        });
        base_ui.push(UiCmd::Text {
            text: format!("{} items · Enter to copy", self.entries.len()).into(),
            pos: vec2(rect.max.x - 18.0, rect.min.y + HEADER_H * 0.52),
            size: 11.0,
            color: ink(0.52),
            align: TextAlign::Right,
        });
        base_ui.push(UiCmd::Line {
            a: vec2(rect.min.x + 16.0, rect.min.y + HEADER_H),
            b: vec2(rect.max.x - 16.0, rect.min.y + HEADER_H),
            stroke: 0.75,
            color: ink(0.14),
        });

        let list_top = rect.min.y + HEADER_H + 4.0;
        if self.entries.is_empty() {
            base_ui.push(UiCmd::Text {
                text: "Clipboard is empty — copy any text to save it here".into(),
                pos: vec2(rect.center().x, list_top + ROW_H * 0.5),
                size: 12.0,
                color: ink(0.52),
                align: TextAlign::Center,
            });
            return;
        }

        let vis_count = self.entries.len().min(MAX_VISIBLE_ROWS);
        let view_h = vis_count as f32 * ROW_H;
        let hl_cy = (list_top + self.highlight_y.value)
            .clamp(list_top + ROW_H * 0.5, list_top + view_h - ROW_H * 0.5);
        let hl_rect = Rect::from_center_size(
            vec2(rect.center().x, hl_cy),
            vec2(rect.width() - 24.0, ROW_H - 6.0),
        );
        base_ui.push(UiCmd::Rect {
            rect: hl_rect,
            corner: Corner::Radius(row_r),
            color: acc.alpha(lerp(0.26, 0.34, darkness) * p),
            color2: Some(acc.lerp(Color::WHITE, 0.25).alpha(lerp(0.16, 0.20, darkness) * p)),
            gradient_dir: vec2(1.0, 0.0),
            stroke: 0.0,
            soft: 0.0,
        });

        let scroll_off = self.scroll.offset.value;
        let first_idx = ((scroll_off / ROW_H).floor().max(0.0) as usize).min(self.entries.len());
        let last_idx = (first_idx + MAX_VISIBLE_ROWS + 1).min(self.entries.len());

        for idx in first_idx..last_idx {
            let cy = list_top + idx as f32 * ROW_H + ROW_H * 0.5 - scroll_off;
            if cy < list_top + 6.0 || cy > list_top + view_h - 6.0 {
                continue;
            }
            let is_sel = idx == self.selected;
            let preview = single_line_preview(&self.entries[idx], 46);
            base_ui.push(UiCmd::Text {
                text: format!("{}.", idx + 1).into(),
                pos: vec2(rect.min.x + 24.0, cy),
                size: 11.5,
                color: if is_sel { acc.lerp(Color::WHITE, 0.35).alpha(0.96 * p) } else { ink(0.45) },
                align: TextAlign::Left,
            });
            base_ui.push(UiCmd::Text {
                text: preview.into(),
                pos: vec2(rect.min.x + 48.0, cy),
                size: 12.8,
                color: ink(if is_sel { 0.98 } else { 0.84 }),
                align: TextAlign::Left,
            });
        }

        let view_rect = Rect::from_min_size(vec2(rect.min.x + 6.0, list_top), vec2(rect.width() - 12.0, view_h));
        self.scroll
            .emit_scrollbar(view_rect, self.entries.len() as f32 * ROW_H, darkness, p, base_ui);
    }
}

fn single_line_preview(s: &str, max_chars: usize) -> String {
    let collapsed: String = s
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let mut out = String::new();
    for (i, ch) in collapsed.chars().enumerate() {
        if i >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deduplicates_and_activates_most_recent() {
        let mut cb = ClipboardOverlay::new();
        cb.push_entry("first".into());
        cb.push_entry("second".into());
        cb.push_entry("first".into());
        assert_eq!(cb.len(), 2);
        cb.toggle();
        assert_eq!(cb.activate_selected().as_deref(), Some("first"));
        assert!(!cb.is_open());
    }
}
