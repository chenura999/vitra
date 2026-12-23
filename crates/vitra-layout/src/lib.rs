//! # `vitra-layout`
//!
//! Pure-Rust, zero-dependency Hyprland-style BSP (dwindle) tiling engine and
//! workspace manager for Vitra. Completely decoupled from Wayland/GPU crates
//! so layout math is instant to test and deterministic.

use std::collections::HashMap;

/// Opaque window identifier owned by the compositor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WindowId(pub u64);

/// Integer pixel rectangle (top-left origin, Y down).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LayoutRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl LayoutRect {
    #[inline]
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }

    #[inline]
    pub fn center(self) -> (f32, f32) {
        (self.x as f32 + self.w as f32 * 0.5, self.y as f32 + self.h as f32 * 0.5)
    }
}

/// Cardinal navigation / swap direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

/// Binary split orientation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SplitAxis {
    /// Left / Right children.
    Horizontal,
    /// Top / Bottom children.
    Vertical,
}

/// Tiling spacing and shell-reserved margins (logical points).
#[derive(Clone, Copy, Debug)]
pub struct LayoutConfig {
    pub gap_inner: i32,
    pub gap_outer: i32,
    pub inset_top: i32,
    pub inset_bottom: i32,
    pub default_ratio: f32,
}

impl Default for LayoutConfig {
    fn default() -> Self {
        Self {
            gap_inner: 10,
            gap_outer: 14,
            inset_top: 52,
            inset_bottom: 14,
            default_ratio: 0.5,
        }
    }
}

/// Summary of one workspace for rendering in the Liquid Glass top bar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WorkspaceSummary {
    pub id: u8,
    pub window_count: usize,
    pub active: bool,
}

/// Computed placement for one visible window on the active workspace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowPlacement {
    pub id: WindowId,
    pub rect: LayoutRect,
    pub floating: bool,
    pub focused: bool,
    pub fullscreen: bool,
}

#[derive(Clone, Debug)]
enum BspNode {
    Leaf(WindowId),
    Split {
        axis: SplitAxis,
        ratio: f32,
        first: Box<BspNode>,
        second: Box<BspNode>,
    },
}

impl BspNode {
    fn contains(&self, id: WindowId) -> bool {
        match self {
            BspNode::Leaf(w) => *w == id,
            BspNode::Split { first, second, .. } => first.contains(id) || second.contains(id),
        }
    }

    fn first_leaf(&self) -> WindowId {
        match self {
            BspNode::Leaf(w) => *w,
            BspNode::Split { first, .. } => first.first_leaf(),
        }
    }

    fn collect_leaves(&self, out: &mut Vec<WindowId>) {
        match self {
            BspNode::Leaf(w) => out.push(*w),
            BspNode::Split { first, second, .. } => {
                first.collect_leaves(out);
                second.collect_leaves(out);
            }
        }
    }

    /// Splits `target` leaf into `(target, new_id)` choosing axis automatically
    /// from `target`'s current aspect ratio (Hyprland dwindle behavior).
    fn insert_at(
        &mut self,
        target: WindowId,
        new_id: WindowId,
        axis: SplitAxis,
        ratio: f32,
    ) -> bool {
        match self {
            BspNode::Leaf(w) if *w == target => {
                let existing = *w;
                *self = BspNode::Split {
                    axis,
                    ratio: ratio.clamp(0.15, 0.85),
                    first: Box::new(BspNode::Leaf(existing)),
                    second: Box::new(BspNode::Leaf(new_id)),
                };
                true
            }
            BspNode::Leaf(_) => false,
            BspNode::Split { first, second, .. } => {
                first.insert_at(target, new_id, axis, ratio)
                    || second.insert_at(target, new_id, axis, ratio)
            }
        }
    }

    /// Removes `target`. Returns `(removed, replacement_node_if_self_became_empty)`.
    fn remove(self, target: WindowId) -> (bool, Option<BspNode>) {
        match self {
            BspNode::Leaf(w) => {
                if w == target {
                    (true, None)
                } else {
                    (false, Some(BspNode::Leaf(w)))
                }
            }
            BspNode::Split { axis, ratio, first, second } => {
                if first.contains(target) {
                    let (removed, next_first) = first.remove(target);
                    match next_first {
                        Some(f) => (removed, Some(BspNode::Split { axis, ratio, first: Box::new(f), second })),
                        None => (removed, Some(*second)),
                    }
                } else if second.contains(target) {
                    let (removed, next_second) = second.remove(target);
                    match next_second {
                        Some(s) => (removed, Some(BspNode::Split { axis, ratio, first, second: Box::new(s) })),
                        None => (removed, Some(*first)),
                    }
                } else {
                    (false, Some(BspNode::Split { axis, ratio, first, second }))
                }
            }
        }
    }

    fn compute_rects(&self, area: LayoutRect, gap_inner: i32, out: &mut HashMap<WindowId, LayoutRect>) {
        match self {
            BspNode::Leaf(w) => {
                out.insert(*w, area);
            }
            BspNode::Split { axis, ratio, first, second } => {
                let half_gap_a = gap_inner / 2;
                let half_gap_b = gap_inner - half_gap_a;
                match axis {
                    SplitAxis::Horizontal => {
                        let split_w = ((area.w as f32) * ratio).round() as i32;
                        let w1 = (split_w - half_gap_a).max(64);
                        let x2 = area.x + w1 + gap_inner;
                        let w2 = (area.x + area.w - x2).max(64);
                        let _ = half_gap_b;
                        first.compute_rects(LayoutRect::new(area.x, area.y, w1, area.h), gap_inner, out);
                        second.compute_rects(LayoutRect::new(x2, area.y, w2, area.h), gap_inner, out);
                    }
                    SplitAxis::Vertical => {
                        let split_h = ((area.h as f32) * ratio).round() as i32;
                        let h1 = (split_h - half_gap_a).max(64);
                        let y2 = area.y + h1 + gap_inner;
                        let h2 = (area.y + area.h - y2).max(64);
                        let _ = half_gap_b;
                        first.compute_rects(LayoutRect::new(area.x, area.y, area.w, h1), gap_inner, out);
                        second.compute_rects(LayoutRect::new(area.x, y2, area.w, h2), gap_inner, out);
                    }
                }
            }
        }
    }

    fn swap_leaves(&mut self, a: WindowId, b: WindowId) {
        match self {
            BspNode::Leaf(w) => {
                if *w == a {
                    *w = b;
                } else if *w == b {
                    *w = a;
                }
            }
            BspNode::Split { first, second, .. } => {
                first.swap_leaves(a, b);
                second.swap_leaves(a, b);
            }
        }
    }

    /// Adjusts the ratio of the deepest split containing `target`.
    fn adjust_ratio(&mut self, target: WindowId, delta: f32) -> bool {
        match self {
            BspNode::Leaf(_) => false,
            BspNode::Split { ratio, first, second, .. } => {
                if first.adjust_ratio(target, delta) || second.adjust_ratio(target, delta) {
                    return true;
                }
                if first.contains(target) {
                    *ratio = (*ratio + delta).clamp(0.18, 0.82);
                    return true;
                }
                if second.contains(target) {
                    *ratio = (*ratio - delta).clamp(0.18, 0.82);
                    return true;
                }
                false
            }
        }
    }
}

#[derive(Default)]
struct Workspace {
    root: Option<BspNode>,
    floating: Vec<(WindowId, LayoutRect)>,
    focused: Option<WindowId>,
    fullscreen: Option<WindowId>,
    cached_tiled: HashMap<WindowId, LayoutRect>,
}

impl Workspace {
    fn window_count(&self) -> usize {
        let mut leaves = Vec::new();
        if let Some(root) = &self.root {
            root.collect_leaves(&mut leaves);
        }
        leaves.len() + self.floating.len()
    }

    fn contains(&self, id: WindowId) -> bool {
        self.root.as_ref().is_some_and(|r| r.contains(id))
            || self.floating.iter().any(|(w, _)| *w == id)
    }

    fn is_floating(&self, id: WindowId) -> bool {
        self.floating.iter().any(|(w, _)| *w == id)
    }

    fn recompute(&mut self, work_area: LayoutRect, gap_inner: i32) {
        self.cached_tiled.clear();
        if let Some(root) = &self.root {
            root.compute_rects(work_area, gap_inner, &mut self.cached_tiled);
        }
    }

    fn any_window(&self) -> Option<WindowId> {
        self.floating
            .last()
            .map(|(w, _)| *w)
            .or_else(|| self.root.as_ref().map(|r| r.first_leaf()))
    }
}

/// Manages 9 workspaces + a floating Scratchpad drawer with BSP tiling and focus state.
pub struct WorkspaceManager {
    pub config: LayoutConfig,
    output_size: (i32, i32),
    active: usize, // 0..9 (workspace 1..=9)
    workspaces: [Workspace; 9],
    scratchpad: Vec<(WindowId, LayoutRect)>,
    scratchpad_visible: bool,
}

impl WorkspaceManager {
    pub fn new(output_w: i32, output_h: i32, config: LayoutConfig) -> Self {
        Self {
            config,
            output_size: (output_w.max(320), output_h.max(240)),
            active: 0,
            workspaces: std::array::from_fn(|_| Workspace::default()),
            scratchpad: Vec::new(),
            scratchpad_visible: false,
        }
    }

    /// Updates tiling spacing/insets live (for `vitra.toml` hot-reload!) and recomputes all workspaces.
    pub fn set_config(&mut self, config: LayoutConfig) {
        self.config = config;
        let area = self.work_area();
        let gap = self.config.gap_inner;
        for ws in &mut self.workspaces {
            ws.recompute(area, gap);
        }
    }

    pub fn set_output_size(&mut self, w: i32, h: i32) {
        self.output_size = (w.max(320), h.max(240));
        let area = self.work_area();
        let gap = self.config.gap_inner;
        for ws in &mut self.workspaces {
            ws.recompute(area, gap);
        }
    }

    /// Usable tiling area inside outer gaps and top/bottom Liquid Glass shell insets.
    pub fn work_area(&self) -> LayoutRect {
        let (w, h) = self.output_size;
        let x = self.config.gap_outer;
        let y = self.config.inset_top;
        let avail_w = (w - self.config.gap_outer * 2).max(200);
        let avail_h = (h - self.config.inset_top - self.config.inset_bottom).max(160);
        LayoutRect::new(x, y, avail_w, avail_h)
    }

    /// Active workspace number (`1..=9`).
    #[inline]
    pub fn active_workspace(&self) -> u8 {
        (self.active + 1) as u8
    }

    #[inline]
    pub fn focused_window(&self) -> Option<WindowId> {
        self.workspaces[self.active].focused
    }

    pub fn set_focus(&mut self, id: Option<WindowId>) {
        let ws = &mut self.workspaces[self.active];
        if let Some(w) = id {
            if ws.contains(w) {
                ws.focused = Some(w);
            }
        } else {
            ws.focused = None;
        }
    }

    /// Inserts a newly mapped window into the active workspace's BSP tree.
    pub fn insert_window(&mut self, id: WindowId) {
        let area = self.work_area();
        let gap = self.config.gap_inner;
        let ratio = self.config.default_ratio;
        let ws = &mut self.workspaces[self.active];

        if ws.contains(id) {
            return;
        }

        if let Some(root) = &mut ws.root {
            let target = ws
                .focused
                .filter(|f| root.contains(*f))
                .unwrap_or_else(|| root.first_leaf());
            let target_rect = ws.cached_tiled.get(&target).copied().unwrap_or(area);
            let axis = if target_rect.w >= target_rect.h {
                SplitAxis::Horizontal
            } else {
                SplitAxis::Vertical
            };
            root.insert_at(target, id, axis, ratio);
        } else {
            ws.root = Some(BspNode::Leaf(id));
        }

        ws.focused = Some(id);
        ws.recompute(area, gap);
    }

    /// Removes a closed window from whichever workspace (or scratchpad) owns it.
    pub fn remove_window(&mut self, id: WindowId) -> bool {
        if let Some(pos) = self.scratchpad.iter().position(|(w, _)| *w == id) {
            self.scratchpad.remove(pos);
            if self.scratchpad.is_empty() {
                self.scratchpad_visible = false;
            }
            if self.workspaces[self.active].focused == Some(id) {
                self.workspaces[self.active].focused = self.workspaces[self.active].any_window();
            }
            return true;
        }
        let area = self.work_area();
        let gap = self.config.gap_inner;

        for ws in &mut self.workspaces {
            if ws.fullscreen == Some(id) {
                ws.fullscreen = None;
            }
            if let Some(pos) = ws.floating.iter().position(|(w, _)| *w == id) {
                ws.floating.remove(pos);
                if ws.focused == Some(id) {
                    ws.focused = ws.any_window();
                }
                return true;
            }
            if let Some(root) = ws.root.take() {
                let (removed, next_root) = root.remove(id);
                ws.root = next_root;
                if removed {
                    ws.recompute(area, gap);
                    if ws.focused == Some(id) {
                        ws.focused = ws.any_window();
                    }
                    return true;
                }
            }
        }
        false
    }

    /// Switches active workspace (`1..=9`). Returns `true` if the active workspace changed.
    pub fn switch_workspace(&mut self, num: u8) -> bool {
        if !(1..=9).contains(&num) {
            return false;
        }
        let idx = (num - 1) as usize;
        if idx == self.active {
            return false;
        }
        self.active = idx;
        true
    }

    /// Moves `id` to workspace `target_num` (`1..=9`).
    pub fn move_window_to_workspace(&mut self, id: WindowId, target_num: u8) -> bool {
        if !(1..=9).contains(&target_num) {
            return false;
        }
        let target_idx = (target_num - 1) as usize;
        let Some(src_idx) = self.workspaces.iter().position(|w| w.contains(id)) else {
            return false;
        };
        if src_idx == target_idx {
            return false;
        }

        let was_floating = self.workspaces[src_idx]
            .floating
            .iter()
            .find(|(w, _)| *w == id)
            .map(|(_, r)| *r);

        self.remove_window(id);

        let area = self.work_area();
        let gap = self.config.gap_inner;
        let ratio = self.config.default_ratio;
        let dst = &mut self.workspaces[target_idx];
        if let Some(rect) = was_floating {
            dst.floating.push((id, rect));
        } else if let Some(root) = &mut dst.root {
            let anchor = dst
                .focused
                .filter(|f| root.contains(*f))
                .unwrap_or_else(|| root.first_leaf());
            let rect = dst.cached_tiled.get(&anchor).copied().unwrap_or(area);
            let axis = if rect.w >= rect.h { SplitAxis::Horizontal } else { SplitAxis::Vertical };
            root.insert_at(anchor, id, axis, ratio);
            dst.recompute(area, gap);
        } else {
            dst.root = Some(BspNode::Leaf(id));
            dst.recompute(area, gap);
        }
        dst.focused = Some(id);
        true
    }

    /// Toggles floating mode for `id` on the active workspace.
    pub fn toggle_floating(&mut self, id: WindowId) -> bool {
        let area = self.work_area();
        let gap = self.config.gap_inner;
        let ratio = self.config.default_ratio;
        let ws = &mut self.workspaces[self.active];

        if let Some(pos) = ws.floating.iter().position(|(w, _)| *w == id) {
            ws.floating.remove(pos);
            if let Some(root) = &mut ws.root {
                let anchor = root.first_leaf();
                let rect = ws.cached_tiled.get(&anchor).copied().unwrap_or(area);
                let axis = if rect.w >= rect.h { SplitAxis::Horizontal } else { SplitAxis::Vertical };
                root.insert_at(anchor, id, axis, ratio);
            } else {
                ws.root = Some(BspNode::Leaf(id));
            }
            ws.focused = Some(id);
            ws.recompute(area, gap);
            return true;
        }

        if let Some(root) = ws.root.take() {
            let current = ws.cached_tiled.get(&id).copied().unwrap_or(area);
            let (removed, next_root) = root.remove(id);
            ws.root = next_root;
            if removed {
                // Float at a clean centered size (~70% of work area, capped nicely).
                let fw = (current.w).clamp(480, (area.w * 3) / 4);
                let fh = (current.h).clamp(320, (area.h * 3) / 4);
                let fx = area.x + (area.w - fw) / 2;
                let fy = area.y + (area.h - fh) / 2;
                ws.floating.push((id, LayoutRect::new(fx, fy, fw, fh)));
                ws.focused = Some(id);
                ws.recompute(area, gap);
                return true;
            }
        }
        false
    }

    pub fn is_floating(&self, id: WindowId) -> bool {
        self.workspaces[self.active].is_floating(id)
            || self.scratchpad.iter().any(|(w, _)| *w == id)
    }

    /// Sends `id` to the floating scratchpad (or pulls it back to the active workspace if already in scratchpad).
    pub fn toggle_window_in_scratchpad(&mut self, id: WindowId) -> bool {
        if let Some(pos) = self.scratchpad.iter().position(|(w, _)| *w == id) {
            self.scratchpad.remove(pos);
            if self.scratchpad.is_empty() {
                self.scratchpad_visible = false;
            }
            self.insert_window(id);
            return true;
        }
        if !self.remove_window(id) {
            return false;
        }
        let area = self.work_area();
        let sw = ((area.w as f32) * 0.68).round() as i32;
        let sh = ((area.h as f32) * 0.68).round() as i32;
        let sx = area.x + (area.w - sw) / 2;
        let sy = area.y + (area.h - sh) / 2;
        self.scratchpad.push((id, LayoutRect::new(sx, sy, sw.max(420), sh.max(280))));
        self.scratchpad_visible = false;
        true
    }

    /// Toggles visibility of the floating scratchpad overlay on the active workspace.
    pub fn toggle_scratchpad(&mut self) -> bool {
        if self.scratchpad.is_empty() {
            self.scratchpad_visible = false;
            return false;
        }
        self.scratchpad_visible = !self.scratchpad_visible;
        if self.scratchpad_visible {
            if let Some(&(id, _)) = self.scratchpad.last() {
                self.workspaces[self.active].focused = Some(id);
            }
        } else {
            self.workspaces[self.active].focused = self.workspaces[self.active].any_window();
        }
        true
    }

    #[inline]
    pub fn scratchpad_count(&self) -> usize {
        self.scratchpad.len()
    }

    /// Returns which workspace (`1..=9`) owns `id`, or `None` if in scratchpad/unknown.
    pub fn workspace_of(&self, id: WindowId) -> Option<u8> {
        self.workspaces
            .iter()
            .position(|ws| ws.contains(id))
            .map(|i| (i + 1) as u8)
    }

    /// Returns the active workspace's fullscreen window, if any.
    #[inline]
    pub fn active_fullscreen(&self) -> Option<WindowId> {
        self.workspaces[self.active].fullscreen
    }

    /// Returns `true` if `id` is currently fullscreen on whichever workspace owns it.
    pub fn is_fullscreen(&self, id: WindowId) -> bool {
        self.workspaces.iter().any(|ws| ws.fullscreen == Some(id))
    }

    /// Sets or clears fullscreen mode for `id` on whichever workspace owns it.
    pub fn set_fullscreen(&mut self, id: WindowId, fullscreen: bool) -> bool {
        let Some(ws) = self.workspaces.iter_mut().find(|ws| ws.contains(id)) else {
            return false;
        };
        let next = if fullscreen { Some(id) } else if ws.fullscreen == Some(id) { None } else { ws.fullscreen };
        if ws.fullscreen != next {
            ws.fullscreen = next;
            if fullscreen {
                ws.focused = Some(id);
            }
            return true;
        }
        false
    }

    /// Toggles fullscreen mode for `id`.
    pub fn toggle_fullscreen(&mut self, id: WindowId) -> bool {
        let cur = self.is_fullscreen(id);
        self.set_fullscreen(id, !cur)
    }

    pub fn move_floating(&mut self, id: WindowId, x: i32, y: i32) {
        if let Some((_, rect)) = self.workspaces[self.active]
            .floating
            .iter_mut()
            .find(|(w, _)| *w == id)
        {
            rect.x = x;
            rect.y = y;
            return;
        }
        if let Some((_, rect)) = self.scratchpad.iter_mut().find(|(w, _)| *w == id) {
            rect.x = x;
            rect.y = y;
        }
    }

    /// Updates both position and size of a floating window (e.g. X11 dialogs or configure requests).
    pub fn set_floating_rect(&mut self, id: WindowId, new_rect: LayoutRect) {
        for ws in &mut self.workspaces {
            if let Some((_, rect)) = ws.floating.iter_mut().find(|(w, _)| *w == id) {
                *rect = new_rect;
                return;
            }
        }
        if let Some((_, rect)) = self.scratchpad.iter_mut().find(|(w, _)| *w == id) {
            *rect = new_rect;
        }
    }

    /// Moves keyboard focus to the nearest window in `dir`.
    pub fn focus_direction(&mut self, dir: Direction) -> Option<WindowId> {
        let ws = &mut self.workspaces[self.active];
        let focused = ws.focused?;
        let origin = ws
            .cached_tiled
            .get(&focused)
            .copied()
            .or_else(|| ws.floating.iter().find(|(w, _)| *w == focused).map(|(_, r)| *r))?;
        let (ox, oy) = origin.center();

        let mut best: Option<(f32, WindowId)> = None;
        for (&cand, &rect) in &ws.cached_tiled {
            if cand == focused {
                continue;
            }
            let (cx, cy) = rect.center();
            let dx = cx - ox;
            let dy = cy - oy;
            let valid = match dir {
                Direction::Left => dx < -4.0,
                Direction::Right => dx > 4.0,
                Direction::Up => dy < -4.0,
                Direction::Down => dy > 4.0,
            };
            if !valid {
                continue;
            }
            // Prefer aligned neighbors along the primary axis.
            let score = match dir {
                Direction::Left | Direction::Right => dx.abs() + dy.abs() * 2.5,
                Direction::Up | Direction::Down => dy.abs() + dx.abs() * 2.5,
            };
            if best.is_none_or(|(b, _)| score < b) {
                best = Some((score, cand));
            }
        }

        if let Some((_, next)) = best {
            ws.focused = Some(next);
            Some(next)
        } else {
            None
        }
    }

    /// Swaps the focused tiled window with its neighbor in `dir`.
    pub fn swap_direction(&mut self, dir: Direction) -> bool {
        let Some(focused) = self.focused_window() else { return false };
        let Some(neighbor) = self.focus_direction(dir) else { return false };
        let area = self.work_area();
        let gap = self.config.gap_inner;
        let ws = &mut self.workspaces[self.active];
        if let Some(root) = &mut ws.root {
            root.swap_leaves(focused, neighbor);
            ws.focused = Some(focused);
            ws.recompute(area, gap);
            return true;
        }
        false
    }

    /// Adjusts the BSP split ratio of the focused tiled window (`delta` e.g. ±0.05).
    pub fn resize_focused(&mut self, delta: f32) -> bool {
        let area = self.work_area();
        let gap = self.config.gap_inner;
        let ws = &mut self.workspaces[self.active];
        let Some(focused) = ws.focused else { return false };
        if let Some(root) = &mut ws.root {
            if root.adjust_ratio(focused, delta) {
                ws.recompute(area, gap);
                return true;
            }
        }
        false
    }

    /// Returns all visible windows and their target rectangles on the active workspace
    /// (tiled first, then floating on top; or only the fullscreen window covering the full output).
    pub fn active_placements(&self) -> Vec<WindowPlacement> {
        let ws = &self.workspaces[self.active];
        if let Some(fs_id) = ws.fullscreen {
            let (ow, oh) = self.output_size;
            return vec![WindowPlacement {
                id: fs_id,
                rect: LayoutRect::new(0, 0, ow, oh),
                floating: ws.is_floating(fs_id),
                focused: true,
                fullscreen: true,
            }];
        }
        let mut out = Vec::with_capacity(ws.cached_tiled.len() + ws.floating.len());
        let mut leaves = Vec::new();
        if let Some(root) = &ws.root {
            root.collect_leaves(&mut leaves);
        }
        for id in leaves {
            if let Some(&rect) = ws.cached_tiled.get(&id) {
                out.push(WindowPlacement {
                    id,
                    rect,
                    floating: false,
                    focused: ws.focused == Some(id),
                    fullscreen: false,
                });
            }
        }
        for &(id, rect) in &ws.floating {
            out.push(WindowPlacement {
                id,
                rect,
                floating: true,
                focused: ws.focused == Some(id),
                fullscreen: false,
            });
        }
        if self.scratchpad_visible {
            for &(id, rect) in &self.scratchpad {
                out.push(WindowPlacement {
                    id,
                    rect,
                    floating: true,
                    focused: ws.focused == Some(id),
                    fullscreen: false,
                });
            }
        }
        out
    }

    /// Returns summaries of all 9 workspaces for the Liquid Glass top bar.
    pub fn workspace_summaries(&self) -> [WorkspaceSummary; 9] {
        std::array::from_fn(|i| WorkspaceSummary {
            id: (i + 1) as u8,
            window_count: self.workspaces[i].window_count(),
            active: i == self.active,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bsp_dwindle_splits_horizontally_then_vertically() {
        let mut wm = WorkspaceManager::new(1280, 720, LayoutConfig::default());
        wm.insert_window(WindowId(1));
        wm.insert_window(WindowId(2));
        wm.insert_window(WindowId(3));

        let placements = wm.active_placements();
        assert_eq!(placements.len(), 3);
        let r1 = placements.iter().find(|p| p.id == WindowId(1)).unwrap().rect;
        let r2 = placements.iter().find(|p| p.id == WindowId(2)).unwrap().rect;
        let r3 = placements.iter().find(|p| p.id == WindowId(3)).unwrap().rect;

        // 1 is on the left, 2 and 3 split the right half (either vertically or horizontally depending on aspect).
        assert!(r1.x < r2.x);
        assert!(r1.x < r3.x);
        assert!(r1.w > 500 && r1.h > 500);
    }

    #[test]
    fn remove_collapses_tree_and_restores_full_area() {
        let mut wm = WorkspaceManager::new(1280, 720, LayoutConfig::default());
        wm.insert_window(WindowId(1));
        wm.insert_window(WindowId(2));
        assert!(wm.remove_window(WindowId(2)));

        let placements = wm.active_placements();
        assert_eq!(placements.len(), 1);
        assert_eq!(placements[0].id, WindowId(1));
        assert_eq!(placements[0].rect, wm.work_area());
        assert_eq!(wm.focused_window(), Some(WindowId(1)));
    }

    #[test]
    fn workspaces_and_floating_toggle() {
        let mut wm = WorkspaceManager::new(1280, 720, LayoutConfig::default());
        wm.insert_window(WindowId(10));
        wm.insert_window(WindowId(20));
        assert!(wm.move_window_to_workspace(WindowId(20), 2));
        assert_eq!(wm.active_placements().len(), 1);

        assert!(wm.switch_workspace(2));
        assert_eq!(wm.active_placements().len(), 1);
        assert_eq!(wm.active_placements()[0].id, WindowId(20));

        assert!(wm.toggle_floating(WindowId(20)));
        assert!(wm.is_floating(WindowId(20)));
        assert!(wm.toggle_floating(WindowId(20)));
        assert!(!wm.is_floating(WindowId(20)));
    }

    #[test]
    fn directional_focus_and_swap() {
        let mut wm = WorkspaceManager::new(1280, 720, LayoutConfig::default());
        wm.insert_window(WindowId(1));
        wm.insert_window(WindowId(2));
        // Focused is 2 (right). Focus left -> 1.
        assert_eq!(wm.focus_direction(Direction::Left), Some(WindowId(1)));
        assert_eq!(wm.focused_window(), Some(WindowId(1)));

        let left_x_before = wm.active_placements().iter().find(|p| p.id == WindowId(1)).unwrap().rect.x;
        assert!(wm.swap_direction(Direction::Right));
        let left_x_after = wm.active_placements().iter().find(|p| p.id == WindowId(1)).unwrap().rect.x;
        assert!(left_x_after > left_x_before);
    }

    #[test]
    fn fullscreen_toggle_and_restore() {
        let mut wm = WorkspaceManager::new(1920, 1080, LayoutConfig::default());
        wm.insert_window(WindowId(1));
        wm.insert_window(WindowId(2));
        assert!(wm.toggle_fullscreen(WindowId(1)));
        assert_eq!(wm.active_fullscreen(), Some(WindowId(1)));

        let fs = wm.active_placements();
        assert_eq!(fs.len(), 1);
        assert_eq!(fs[0].rect, LayoutRect::new(0, 0, 1920, 1080));
        assert!(fs[0].fullscreen);

        assert!(wm.toggle_fullscreen(WindowId(1)));
        assert_eq!(wm.active_fullscreen(), None);
        assert_eq!(wm.active_placements().len(), 2);
    }

    #[test]
    fn scratchpad_send_toggle_and_restore() {
        let mut wm = WorkspaceManager::new(1920, 1080, LayoutConfig::default());
        wm.insert_window(WindowId(1));
        wm.insert_window(WindowId(2));
        assert!(wm.toggle_window_in_scratchpad(WindowId(2)));
        assert_eq!(wm.scratchpad_count(), 1);
        assert_eq!(wm.active_placements().len(), 1);

        // Toggle scratchpad visible on another workspace!
        assert!(wm.switch_workspace(3));
        assert!(wm.toggle_scratchpad());
        let pls = wm.active_placements();
        assert_eq!(pls.len(), 1);
        assert_eq!(pls[0].id, WindowId(2));
        assert!(pls[0].floating);

        // Hide scratchpad.
        assert!(wm.toggle_scratchpad());
        assert!(wm.active_placements().is_empty());
    }
}
