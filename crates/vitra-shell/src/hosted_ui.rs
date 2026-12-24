//! Compositor-hosted renderer & input router for `vitra-ui` native apps.
//!
//! Renders external client apps' declarative [`vitra_ui::Node`] trees directly
//! inside Vitra's single-draw-call `vitra-glass` + `UiRenderer` pipeline —
//! reusing the exact same GPU shaders, font atlas, RGBA8 icon atlas, spring
//! physics, and harmonized Dark/Light/Auto theme with zero extra GPU contexts.

use std::collections::HashMap;

use vitra_glass::{
    ButtonKind, Color, Corner, Glass, LiquidButton, LiquidTextEdit, LiquidToggle, Material, Rect,
    Spring, TextAlign, Tuning, UiCmd, Vec2, lerp, vec2,
};
use vitra_ui::{ButtonStyle, GlassStyle, Node, TextAlignUi, UiServerEvent, WindowSpec};

use crate::widgets::LiquidSlider;

pub const HOSTED_UI_BASE_GLASS_ID: u64 = 300;
const HEADER_H: f32 = 40.0;
const BODY_PAD: f32 = 14.0;

/// Flattened, laid-out interactive/visual node for hit-testing & single-pass emission.
enum LayoutItem {
    Card {
        rect: Rect,
    },
    Label {
        rect: Rect,
        text: String,
        size: f32,
        muted: bool,
        align: TextAlign,
    },
    Icon {
        rect: Rect,
        name: String,
        fallback_initial: char,
    },
    Button {
        id: String,
        rect: Rect,
        label: String,
        style: ButtonStyle,
    },
    Toggle {
        id: String,
        row_rect: Rect,
        track_rect: Rect,
        label: String,
        checked: bool,
    },
    Slider {
        id: String,
        row_rect: Rect,
        track_rect: Rect,
        label: String,
        value: f32,
        min: f32,
        max: f32,
        unit: String,
    },
    Progress {
        rect: Rect,
        label: String,
        value: f32,
    },
    TextInput {
        id: String,
        rect: Rect,
        placeholder: String,
    },
    Divider {
        rect: Rect,
    },
}

/// One compositor-hosted native `vitra-ui` Liquid Glass window.
struct HostedSurface {
    id: u64,
    spec: WindowSpec,
    root: Node,
    pos: Vec2,
    width: f32,
    height_spring: Spring,
    presence: Spring,
    closing: bool,
    dragging: bool,
    drag_offset: Vec2,
    close_btn: LiquidButton,

    /// Persistent live widget animation states keyed by widget ID so client
    /// `Update { root }` diffs never snap ongoing springs or lifted droplets.
    buttons: HashMap<String, LiquidButton>,
    toggles: HashMap<String, LiquidToggle>,
    sliders: HashMap<String, LiquidSlider>,
    inputs: HashMap<String, LiquidTextEdit>,
    focused_input: Option<String>,
}

impl HostedSurface {
    fn new(id: u64, spec: WindowSpec, root: Node, output_w: f32, output_h: f32) -> Self {
        let width = spec.width.clamp(220.0, (output_w - 40.0).max(260.0));
        let content_h = measure_node(&root, width - BODY_PAD * 2.0);
        let target_h = (HEADER_H + BODY_PAD * 2.0 + content_h)
            .max(spec.height.clamp(140.0, (output_h - 80.0).max(180.0)))
            .min((output_h - 72.0).max(200.0));

        let cascade = ((id.saturating_sub(1) % 5) as f32) * 28.0;
        let x = ((output_w - width) * 0.5 + cascade).clamp(16.0, (output_w - width - 16.0).max(16.0));
        let y = ((output_h - target_h) * 0.5 + cascade * 0.6)
            .clamp(54.0, (output_h - target_h - 16.0).max(54.0));

        let mut s = Self {
            id,
            spec,
            root,
            pos: vec2(x, y),
            width,
            height_spring: Spring::new(target_h),
            presence: Spring::new(0.0),
            closing: false,
            dragging: false,
            drag_offset: Vec2::ZERO,
            close_btn: LiquidButton::new(),
            buttons: HashMap::new(),
            toggles: HashMap::new(),
            sliders: HashMap::new(),
            inputs: HashMap::new(),
            focused_input: None,
        };
        s.sync_widgets_from_tree();
        s
    }

    fn desired_height(&self, output_h: f32) -> f32 {
        let content_h = measure_node(&self.root, self.width - BODY_PAD * 2.0);
        (HEADER_H + BODY_PAD * 2.0 + content_h)
            .max(self.spec.height.clamp(120.0, 900.0))
            .min((output_h - 72.0).max(200.0))
    }

    fn rect(&self) -> Rect {
        Rect::from_min_size(self.pos, vec2(self.width, self.height_spring.value.max(100.0)))
    }

    fn header_rect(&self) -> Rect {
        Rect::from_min_size(self.pos, vec2(self.width, HEADER_H))
    }

    fn close_btn_rect(&self) -> Rect {
        let r = self.rect();
        Rect::from_center_size(vec2(r.max.x - 22.0, r.min.y + HEADER_H * 0.5), vec2(24.0, 24.0))
    }

    fn content_rect(&self) -> Rect {
        let r = self.rect();
        Rect::from_min_max(
            vec2(r.min.x + BODY_PAD, r.min.y + HEADER_H + BODY_PAD * 0.5),
            vec2(r.max.x - BODY_PAD, r.max.y - BODY_PAD),
        )
    }

    fn material(&self) -> Material {
        match self.spec.material {
            GlassStyle::Regular => Material::REGULAR,
            GlassStyle::Clear => Material::CLEAR,
            GlassStyle::Thick => Material::THICK,
        }
    }

    fn is_dragging_any(&self) -> bool {
        self.dragging
            || self.toggles.values().any(|t| t.is_dragging())
            || self.sliders.values().any(|s| s.is_dragging())
    }

    /// Walks `self.root` to ensure persistent widget states exist and sync external values.
    fn sync_widgets_from_tree(&mut self) {
        let mut items = Vec::with_capacity(32);
        let body = self.content_rect();
        layout_node(&self.root, body.min.x, body.min.y, body.width(), &mut items);

        for item in items {
            match item {
                LayoutItem::Button { id, .. } => {
                    self.buttons.entry(id).or_default();
                }
                LayoutItem::Toggle { id, checked, .. } => {
                    let t = self.toggles.entry(id).or_insert_with(|| LiquidToggle::new(checked, 0.72));
                    if !t.is_dragging() {
                        t.sync_external(checked);
                    }
                }
                LayoutItem::Slider { id, track_rect, value, min, max, .. } => {
                    let norm = norm_val(value, min, max);
                    let sl = self
                        .sliders
                        .entry(id)
                        .or_insert_with(|| LiquidSlider::new(norm, track_rect));
                    if !sl.is_dragging() {
                        sl.set_value_external(norm);
                    }
                }
                LayoutItem::TextInput { id, .. } => {
                    self.inputs.entry(id).or_default();
                }
                _ => {}
            }
        }
        // Sync initial value of newly created TextInputs.
        sync_text_inputs_recursive(&self.root, &mut self.inputs, self.focused_input.as_deref());
    }

    fn layout_items(&self) -> Vec<LayoutItem> {
        let mut items = Vec::with_capacity(32);
        let body = self.content_rect();
        layout_node(&self.root, body.min.x, body.min.y, body.width(), &mut items);
        items
    }

    fn tick(&mut self, output_h: f32, pointer: Vec2, dt: f32) -> bool {
        let mut active = false;
        let target_p = if self.closing { 0.0 } else { 1.0 };
        let tuning = if self.closing { Tuning::SNAP } else { Tuning::new(0.28, 0.80) };
        active |= self.presence.step(target_p, tuning, dt);

        let target_h = self.desired_height(output_h);
        active |= self.height_spring.step_within(target_h, Tuning::SMOOTH, dt, 0.25);

        let close_r = self.close_btn_rect();
        active |= self.close_btn.tick(close_r, pointer, dt);

        let items = self.layout_items();
        for item in &items {
            match item {
                LayoutItem::Button { id, rect, .. } => {
                    if let Some(btn) = self.buttons.get_mut(id) {
                        active |= btn.tick(*rect, pointer, dt);
                    }
                }
                LayoutItem::Toggle { id, .. } => {
                    if let Some(tog) = self.toggles.get_mut(id) {
                        active |= tog.tick(dt);
                    }
                }
                LayoutItem::Slider { id, track_rect, .. } => {
                    if let Some(sl) = self.sliders.get_mut(id) {
                        active |= sl.tick(*track_rect, dt);
                    }
                }
                _ => {}
            }
        }
        active
    }

    fn on_motion(
        &mut self,
        pos: Vec2,
        output_w: f32,
        output_h: f32,
    ) -> (bool, Option<UiServerEvent>) {
        if self.closing {
            return (false, None);
        }
        if self.dragging {
            let h = self.height_spring.value;
            self.pos = vec2(
                (pos.x - self.drag_offset.x).clamp(10.0, (output_w - self.width - 10.0).max(10.0)),
                (pos.y - self.drag_offset.y).clamp(50.0, (output_h - h - 10.0).max(50.0)),
            );
            return (true, None);
        }

        let mut dirty = false;
        if self.close_btn.on_motion(pos, self.close_btn_rect()) {
            dirty = true;
        }

        let items = self.layout_items();
        for item in &items {
            match item {
                LayoutItem::Button { id, rect, .. } => {
                    if let Some(btn) = self.buttons.get_mut(id) {
                        if btn.on_motion(pos, *rect) {
                            dirty = true;
                        }
                    }
                }
                LayoutItem::Toggle { id, track_rect, .. } => {
                    if let Some(tog) = self.toggles.get_mut(id) {
                        if tog.on_motion(pos, *track_rect) {
                            dirty = true;
                        }
                    }
                }
                LayoutItem::Slider { id, track_rect, min, max, .. } => {
                    if let Some(sl) = self.sliders.get_mut(id) {
                        let (sd, changed) = sl.on_motion(pos, *track_rect);
                        if sd {
                            dirty = true;
                        }
                        if let Some(norm) = changed {
                            let val = denorm_val(norm, *min, *max);
                            return (true, Some(UiServerEvent::Slider { id: id.clone(), value: val }));
                        }
                    }
                }
                _ => {}
            }
        }
        (dirty, None)
    }

    fn on_button(&mut self, pressed: bool, pos: Vec2) -> (bool, bool, Option<UiServerEvent>) {
        if self.closing {
            return (false, false, None);
        }
        if !pressed && self.dragging {
            self.dragging = false;
            return (true, true, None);
        }

        // Check close button first.
        let (close_consumed, close_clicked) = self.close_btn.on_button(pressed, pos, self.close_btn_rect());
        if close_consumed {
            let evt = close_clicked.then_some(UiServerEvent::CloseRequested);
            return (true, true, evt);
        }

        // Active drags always receive release events even outside bounds.
        let items = self.layout_items();
        for item in &items {
            match item {
                LayoutItem::Slider { id, track_rect, min, max, .. } => {
                    if let Some(sl) = self.sliders.get_mut(id) {
                        if sl.is_dragging() || (pressed && track_rect.expand(6.0).contains(pos)) {
                            let (consumed, changed) = sl.on_button(pressed, pos, *track_rect);
                            if consumed {
                                let evt = changed.map(|n| UiServerEvent::Slider {
                                    id: id.clone(),
                                    value: denorm_val(n, *min, *max),
                                });
                                return (true, true, evt);
                            }
                        }
                    }
                }
                LayoutItem::Toggle { id, row_rect, track_rect, .. } => {
                    if let Some(tog) = self.toggles.get_mut(id) {
                        if tog.is_dragging() || (pressed && row_rect.contains(pos)) {
                            let hit = if tog.is_dragging() || track_rect.expand(4.0).contains(pos) {
                                *track_rect
                            } else {
                                *row_rect
                            };
                            let (consumed, toggled) = tog.on_button(pressed, pos, hit);
                            if consumed {
                                let evt = toggled.map(|checked| UiServerEvent::Toggle {
                                    id: id.clone(),
                                    checked,
                                });
                                return (true, true, evt);
                            }
                        }
                    }
                }
                LayoutItem::Button { id, rect, .. } => {
                    if let Some(btn) = self.buttons.get_mut(id) {
                        let (consumed, clicked) = btn.on_button(pressed, pos, *rect);
                        if consumed {
                            let evt = clicked.then(|| UiServerEvent::Click { id: id.clone() });
                            return (true, true, evt);
                        }
                    }
                }
                LayoutItem::TextInput { id, rect, .. } => {
                    if pressed && rect.contains(pos) {
                        self.focused_input = Some(id.clone());
                        return (true, true, None);
                    }
                }
                _ => {}
            }
        }

        // Header drag to move the floating Liquid Glass window.
        if pressed && self.header_rect().contains(pos) {
            self.focused_input = None;
            self.dragging = true;
            self.drag_offset = pos - self.pos;
            return (true, true, None);
        }

        // Click anywhere else inside the hosted window consumes it and clears text focus.
        if self.rect().contains(pos) {
            if pressed {
                self.focused_input = None;
            }
            return (true, pressed, None);
        }

        (false, false, None)
    }

    fn on_scroll(&mut self, delta_y: f32, pos: Vec2) -> (bool, Option<UiServerEvent>) {
        if self.closing || !self.rect().contains(pos) {
            return (false, None);
        }
        let items = self.layout_items();
        for item in &items {
            if let LayoutItem::Slider { id, row_rect, min, max, .. } = item {
                if let Some(sl) = self.sliders.get_mut(id) {
                    if let Some(norm) = sl.on_scroll(delta_y, pos, *row_rect) {
                        return (
                            true,
                            Some(UiServerEvent::Slider {
                                id: id.clone(),
                                value: denorm_val(norm, *min, *max),
                            }),
                        );
                    }
                }
            }
        }
        (false, None)
    }

    fn emit(
        &self,
        darkness: f32,
        base_glass: &mut Vec<Glass>,
        base_ui: &mut Vec<UiCmd>,
        lens_glass: &mut Vec<Glass>,
    ) {
        let p = self.presence.value.clamp(0.0, 1.0);
        if p <= 0.01 {
            return;
        }
        let raw = self.rect();
        let scale = lerp(0.94, 1.0, p);
        let r = raw.scale_from_center(scale, scale);

        let surf_r = vitra_glass::active_corner_radius().clamp(8.0, 28.0);
        let card_r = vitra_glass::concentric_radius(surf_r, 8.0, 6.0);
        let ctrl_r = vitra_glass::concentric_radius(surf_r, 12.0, 6.0);
        let acc = vitra_glass::active_accent();

        base_glass.push(
            Glass::new(r, Corner::Radius(surf_r), self.material())
                .id(HOSTED_UI_BASE_GLASS_ID + self.id)
                .presence(p),
        );

        let ink = |a: f32| {
            let v = lerp(0.08, 0.97, darkness);
            Color::rgba(v, v, v, a * p)
        };

        // Header bar: optional real XDG app icon + title + native close button.
        let header_cy = r.min.y + HEADER_H * 0.5;
        let title_x = if !self.spec.icon.is_empty() {
            let icon_r = Rect::from_center_size(vec2(r.min.x + 24.0, header_cy), vec2(20.0, 20.0));
            let init = self.spec.title.chars().next().unwrap_or('V').to_ascii_uppercase();
            base_ui.push(UiCmd::Icon {
                name: self.spec.icon.clone().into(),
                rect: icon_r,
                corner: Corner::Radius(5.0),
                alpha: p,
                fallback_color: Color::rgba(0.26, 0.56, 0.96, 0.85 * p),
                fallback_initial: init,
            });
            r.min.x + 40.0
        } else {
            r.min.x + 16.0
        };

        base_ui.push(UiCmd::Text {
            text: self.spec.title.clone().into(),
            pos: vec2(title_x, header_cy),
            size: 13.5,
            color: ink(0.95),
            align: TextAlign::Left,
        });

        self.close_btn.emit(
            self.close_btn_rect(),
            Corner::Capsule,
            "×",
            14.0,
            ButtonKind::Glass,
            darkness,
            p,
            base_ui,
        );

        // Subtle header divider line.
        base_ui.push(UiCmd::Line {
            a: vec2(r.min.x + 14.0, r.min.y + HEADER_H),
            b: vec2(r.max.x - 14.0, r.min.y + HEADER_H),
            stroke: 0.75,
            color: Color::rgba(
                lerp(0.0, 1.0, darkness),
                lerp(0.0, 1.0, darkness),
                lerp(0.0, 1.0, darkness),
                lerp(0.10, 0.14, darkness) * p,
            ),
        });

        // Emit laid-out declarative component tree using Vitra's shared native widgets.
        let items = self.layout_items();
        for item in &items {
            match item {
                LayoutItem::Card { rect } => {
                    let v = lerp(1.0, 1.0, darkness);
                    base_ui.push(UiCmd::Rect {
                        rect: *rect,
                        corner: Corner::Radius(card_r),
                        color: Color::rgba(v, v, v, lerp(0.32, 0.08, darkness) * p),
                        color2: None,
                        gradient_dir: Vec2::ZERO,
                        stroke: 0.0,
                        soft: 0.0,
                    });
                    base_ui.push(UiCmd::Rect {
                        rect: *rect,
                        corner: Corner::Radius(card_r),
                        color: Color::rgba(v, v, v, lerp(0.45, 0.12, darkness) * p),
                        color2: None,
                        gradient_dir: Vec2::ZERO,
                        stroke: 0.8,
                        soft: 0.0,
                    });
                }
                LayoutItem::Label { rect, text, size, muted, align } => {
                    let x = match align {
                        TextAlign::Left => rect.min.x,
                        TextAlign::Center => rect.center().x,
                        TextAlign::Right => rect.max.x,
                    };
                    base_ui.push(UiCmd::Text {
                        text: text.clone().into(),
                        pos: vec2(x, rect.center().y),
                        size: *size,
                        color: ink(if *muted { 0.56 } else { 0.95 }),
                        align: *align,
                    });
                }
                LayoutItem::Icon { rect, name, fallback_initial } => {
                    base_ui.push(UiCmd::Icon {
                        name: name.clone().into(),
                        rect: *rect,
                        corner: Corner::Radius(6.0),
                        alpha: p,
                        fallback_color: Color::rgba(0.28, 0.56, 0.95, 0.80 * p),
                        fallback_initial: *fallback_initial,
                    });
                }
                LayoutItem::Button { id, rect, label, style } => {
                    let kind = match style {
                        ButtonStyle::Glass => ButtonKind::Glass,
                        ButtonStyle::Prominent => ButtonKind::Prominent,
                        ButtonStyle::Tinted => ButtonKind::Tinted(acc.alpha(0.62)),
                        ButtonStyle::Destructive => ButtonKind::Destructive,
                    };
                    if let Some(btn) = self.buttons.get(id) {
                        btn.emit(
                            *rect,
                            Corner::Radius(ctrl_r),
                            label.clone(),
                            15.0,
                            kind,
                            darkness,
                            p,
                            base_ui,
                        );
                    }
                }
                LayoutItem::Toggle { id, row_rect, track_rect, label, .. } => {
                    base_ui.push(UiCmd::Text {
                        text: label.clone().into(),
                        pos: vec2(row_rect.min.x + 2.0, row_rect.center().y),
                        size: 13.0,
                        color: ink(0.92),
                        align: TextAlign::Left,
                    });
                    if let Some(tog) = self.toggles.get(id) {
                        tog.emit(*track_rect, darkness, p, base_ui, lens_glass);
                    }
                }
                LayoutItem::Slider { id, row_rect, track_rect, label, value, unit, .. } => {
                    base_ui.push(UiCmd::Text {
                        text: label.clone().into(),
                        pos: vec2(row_rect.min.x + 2.0, row_rect.min.y + 8.0),
                        size: 12.2,
                        color: ink(0.86),
                        align: TextAlign::Left,
                    });
                    let readout = if unit.is_empty() {
                        format!("{:.0}", value)
                    } else {
                        format!("{:.0}{unit}", value)
                    };
                    base_ui.push(UiCmd::Text {
                        text: readout.into(),
                        pos: vec2(row_rect.max.x - 2.0, row_rect.min.y + 8.0),
                        size: 12.0,
                        color: ink(0.62),
                        align: TextAlign::Right,
                    });
                    if let Some(sl) = self.sliders.get(id) {
                        sl.emit(*track_rect, darkness, base_ui, lens_glass);
                    }
                }
                LayoutItem::Progress { rect, label, value } => {
                    let frac = value.clamp(0.0, 1.0);
                    let mut bar_y = rect.center().y;
                    if !label.is_empty() {
                        base_ui.push(UiCmd::Text {
                            text: label.clone().into(),
                            pos: vec2(rect.min.x + 2.0, rect.min.y + 8.0),
                            size: 12.0,
                            color: ink(0.82),
                            align: TextAlign::Left,
                        });
                        base_ui.push(UiCmd::Text {
                            text: format!("{:.0}%", frac * 100.0).into(),
                            pos: vec2(rect.max.x - 2.0, rect.min.y + 8.0),
                            size: 11.5,
                            color: ink(0.58),
                            align: TextAlign::Right,
                        });
                        bar_y = rect.max.y - 5.0;
                    }
                    let track = Rect::from_center_size(
                        vec2(rect.center().x, bar_y),
                        vec2(rect.width(), 6.0),
                    );
                    base_ui.push(UiCmd::Rect {
                        rect: track,
                        corner: Corner::Capsule,
                        color: Color::rgba(
                            lerp(0.0, 1.0, darkness),
                            lerp(0.0, 1.0, darkness),
                            lerp(0.0, 1.0, darkness),
                            lerp(0.14, 0.16, darkness) * p,
                        ),
                        color2: None,
                        gradient_dir: Vec2::ZERO,
                        stroke: 0.0,
                        soft: 0.0,
                    });
                    if frac > 0.01 {
                        let fill = Rect::from_min_size(
                            track.min,
                            vec2((track.width() * frac).max(6.0), track.height()),
                        );
                        base_ui.push(UiCmd::Rect {
                            rect: fill,
                            corner: Corner::Capsule,
                            color: acc.alpha(0.92 * p),
                            color2: Some(acc.lerp(Color::WHITE, 0.25).alpha(0.95 * p)),
                            gradient_dir: vec2(1.0, 0.0),
                            stroke: 0.0,
                            soft: 0.0,
                        });
                    }
                }
                LayoutItem::TextInput { id, rect, placeholder } => {
                    let focused = self.focused_input.as_deref() == Some(id.as_str());
                    let v = lerp(1.0, 1.0, darkness);
                    base_ui.push(UiCmd::Rect {
                        rect: *rect,
                        corner: Corner::Radius(ctrl_r),
                        color: Color::rgba(v, v, v, lerp(0.36, 0.10, darkness) * p),
                        color2: None,
                        gradient_dir: Vec2::ZERO,
                        stroke: 0.0,
                        soft: 0.0,
                    });
                    if focused {
                        base_ui.push(UiCmd::Rect {
                            rect: *rect,
                            corner: Corner::Radius(ctrl_r),
                            color: acc.alpha(0.88 * p),
                            color2: None,
                            gradient_dir: Vec2::ZERO,
                            stroke: 1.4,
                            soft: 0.0,
                        });
                    }
                    let edit = self.inputs.get(id);
                    let is_empty = edit.map(|e| e.is_empty()).unwrap_or(true);
                    let display = if focused {
                        edit.map(|e| e.display_with_caret()).unwrap_or_else(|| "|".into())
                    } else if is_empty {
                        placeholder.clone()
                    } else {
                        edit.map(|e| e.as_str().to_string()).unwrap_or_default()
                    };
                    base_ui.push(UiCmd::Text {
                        text: display.into(),
                        pos: vec2(rect.min.x + 10.0, rect.center().y),
                        size: 13.0,
                        color: ink(if is_empty && !focused { 0.45 } else { 0.94 }),
                        align: TextAlign::Left,
                    });
                }
                LayoutItem::Divider { rect } => {
                    let y = rect.center().y;
                    base_ui.push(UiCmd::Line {
                        a: vec2(rect.min.x, y),
                        b: vec2(rect.max.x, y),
                        stroke: 0.75,
                        color: Color::rgba(
                            lerp(0.0, 1.0, darkness),
                            lerp(0.0, 1.0, darkness),
                            lerp(0.0, 1.0, darkness),
                            lerp(0.10, 0.14, darkness) * p,
                        ),
                    });
                }
            }
        }
    }
}

/// Manages all currently open compositor-hosted `vitra-ui` native app surfaces.
pub struct HostedUiManager {
    surfaces: Vec<HostedSurface>,
    next_id: u64,
}

impl Default for HostedUiManager {
    fn default() -> Self {
        Self::new()
    }
}

impl HostedUiManager {
    pub fn new() -> Self {
        Self { surfaces: Vec::new(), next_id: 1 }
    }

    pub fn is_empty(&self) -> bool {
        self.surfaces.is_empty()
    }

    pub fn surface_count(&self) -> usize {
        self.surfaces.iter().filter(|s| !s.closing).count()
    }

    pub fn is_dragging(&self) -> bool {
        self.surfaces.iter().any(|s| s.is_dragging_any())
    }

    pub fn has_focused_text_input(&self) -> bool {
        self.surfaces.iter().any(|s| !s.closing && s.focused_input.is_some())
    }

    pub fn open_surface(&mut self, spec: WindowSpec, root: Node, output_w: f32, output_h: f32) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.surfaces.push(HostedSurface::new(id, spec, root, output_w, output_h));
        id
    }

    pub fn update_surface(&mut self, id: u64, root: Node) -> bool {
        if let Some(s) = self.surfaces.iter_mut().find(|s| s.id == id && !s.closing) {
            s.root = root;
            s.sync_widgets_from_tree();
            return true;
        }
        false
    }

    pub fn set_title(&mut self, id: u64, title: String) -> bool {
        if let Some(s) = self.surfaces.iter_mut().find(|s| s.id == id && !s.closing) {
            s.spec.title = title;
            return true;
        }
        false
    }

    pub fn close_surface(&mut self, id: u64) -> bool {
        if let Some(s) = self.surfaces.iter_mut().find(|s| s.id == id) {
            s.closing = true;
            s.dragging = false;
            s.focused_input = None;
            return true;
        }
        false
    }

    pub fn tick(&mut self, output_h: f32, pointer: Vec2, dt: f32) -> bool {
        let mut active = false;
        for s in &mut self.surfaces {
            active |= s.tick(output_h, pointer, dt);
        }
        self.surfaces.retain(|s| !(s.closing && s.presence.value < 0.01));
        active
    }

    pub fn on_motion(
        &mut self,
        pos: Vec2,
        output_w: f32,
        output_h: f32,
    ) -> (bool, Option<(u64, UiServerEvent)>) {
        // Active drag gets exclusive priority.
        for s in self.surfaces.iter_mut().rev() {
            if s.is_dragging_any() {
                let id = s.id;
                let (d, evt) = s.on_motion(pos, output_w, output_h);
                return (d, evt.map(|e| (id, e)));
            }
        }
        let mut dirty = false;
        for s in self.surfaces.iter_mut().rev() {
            let id = s.id;
            let (d, evt) = s.on_motion(pos, output_w, output_h);
            dirty |= d;
            if let Some(e) = evt {
                return (true, Some((id, e)));
            }
            if !s.closing && s.rect().contains(pos) {
                break;
            }
        }
        (dirty, None)
    }

    pub fn on_button(
        &mut self,
        pressed: bool,
        pos: Vec2,
    ) -> (bool, bool, Option<(u64, UiServerEvent)>) {
        // Active drag receives release first.
        for i in (0..self.surfaces.len()).rev() {
            if self.surfaces[i].is_dragging_any() {
                let id = self.surfaces[i].id;
                let (d, c, evt) = self.surfaces[i].on_button(pressed, pos);
                return (d, c, evt.map(|e| (id, e)));
            }
        }

        // Topmost hit surface gets click and raises to front.
        for i in (0..self.surfaces.len()).rev() {
            let id = self.surfaces[i].id;
            let (d, consumed, evt) = self.surfaces[i].on_button(pressed, pos);
            if consumed || evt.is_some() {
                if pressed && i + 1 < self.surfaces.len() {
                    let s = self.surfaces.remove(i);
                    self.surfaces.push(s);
                }
                return (d, consumed, evt.map(|e| (id, e)));
            }
        }
        (false, false, None)
    }

    pub fn on_scroll(&mut self, delta_y: f32, pos: Vec2) -> (bool, Option<(u64, UiServerEvent)>) {
        for s in self.surfaces.iter_mut().rev() {
            let id = s.id;
            let (consumed, evt) = s.on_scroll(delta_y, pos);
            if consumed {
                return (true, evt.map(|e| (id, e)));
            }
        }
        (false, None)
    }

    pub fn on_key_char(&mut self, ch: char) -> Option<(u64, UiServerEvent)> {
        for s in self.surfaces.iter_mut().rev() {
            if let Some(ref fid) = s.focused_input {
                if let Some(ed) = s.inputs.get_mut(fid) {
                    if ed.insert_char(ch) {
                        return Some((
                            s.id,
                            UiServerEvent::TextChange {
                                id: fid.clone(),
                                text: ed.as_str().to_string(),
                            },
                        ));
                    }
                }
            }
        }
        None
    }

    pub fn on_key_backspace(&mut self) -> Option<(u64, UiServerEvent)> {
        for s in self.surfaces.iter_mut().rev() {
            if let Some(ref fid) = s.focused_input {
                if let Some(ed) = s.inputs.get_mut(fid) {
                    if ed.backspace() {
                        return Some((
                            s.id,
                            UiServerEvent::TextChange {
                                id: fid.clone(),
                                text: ed.as_str().to_string(),
                            },
                        ));
                    }
                }
            }
        }
        None
    }

    pub fn on_key_enter(&mut self) -> Option<(u64, UiServerEvent)> {
        for s in self.surfaces.iter_mut().rev() {
            if let Some(ref fid) = s.focused_input {
                if let Some(ed) = s.inputs.get(fid) {
                    return Some((
                        s.id,
                        UiServerEvent::TextSubmit {
                            id: fid.clone(),
                            text: ed.as_str().to_string(),
                        },
                    ));
                }
            }
        }
        None
    }

    pub fn emit(
        &self,
        darkness: f32,
        base_glass: &mut Vec<Glass>,
        base_ui: &mut Vec<UiCmd>,
        lens_glass: &mut Vec<Glass>,
    ) {
        for s in &self.surfaces {
            s.emit(darkness, base_glass, base_ui, lens_glass);
        }
    }
}

// ── Lightweight Recursive Layout Engine (< 0.005 ms per frame) ────────────────

fn measure_node(node: &Node, avail_w: f32) -> f32 {
    match node {
        Node::Column { gap, padding, children } => {
            let inner_w = (avail_w - padding * 2.0).max(16.0);
            let mut h = padding * 2.0;
            for (i, c) in children.iter().enumerate() {
                if i > 0 {
                    h += *gap;
                }
                h += measure_node(c, inner_w);
            }
            h
        }
        Node::Card { gap, padding, children } => {
            let inner_w = (avail_w - padding * 2.0).max(16.0);
            let mut h = padding * 2.0;
            for (i, c) in children.iter().enumerate() {
                if i > 0 {
                    h += *gap;
                }
                h += measure_node(c, inner_w);
            }
            h
        }
        Node::Row { gap, padding, children } => {
            let inner_w = (avail_w - padding * 2.0).max(16.0);
            let total_w: f32 = children.iter().map(node_weight).sum::<f32>().max(0.01);
            let gaps = (*gap) * children.len().saturating_sub(1) as f32;
            let usable = (inner_w - gaps).max(16.0);
            let mut max_h = 0.0f32;
            for c in children {
                let cw = usable * (node_weight(c) / total_w);
                max_h = max_h.max(measure_node(c, cw));
            }
            max_h + padding * 2.0
        }
        Node::Label { size, .. } => (size * 1.38).max(16.0),
        Node::Icon { size, .. } => *size,
        Node::Button { height, .. } => height.unwrap_or(38.0),
        Node::Toggle { .. } => 30.0,
        Node::Slider { .. } => 42.0,
        Node::Progress { label, .. } => if label.is_empty() { 14.0 } else { 30.0 },
        Node::TextInput { .. } => 34.0,
        Node::Divider => 9.0,
        Node::Spacer { size } => *size,
    }
}

fn node_weight(node: &Node) -> f32 {
    match node {
        Node::Button { weight, .. } => weight.max(0.1),
        Node::Icon { .. } => 0.4,
        _ => 1.0,
    }
}

fn layout_node(node: &Node, x: f32, y: f32, w: f32, out: &mut Vec<LayoutItem>) -> f32 {
    match node {
        Node::Column { gap, padding, children } => {
            let mut cy = y + *padding;
            let iw = (w - padding * 2.0).max(16.0);
            for (i, c) in children.iter().enumerate() {
                if i > 0 {
                    cy += *gap;
                }
                cy += layout_node(c, x + *padding, cy, iw, out);
            }
            (cy + *padding) - y
        }
        Node::Card { gap, padding, children } => {
            let h = measure_node(node, w);
            out.push(LayoutItem::Card { rect: Rect::from_min_size(vec2(x, y), vec2(w, h)) });
            let mut cy = y + *padding;
            let iw = (w - padding * 2.0).max(16.0);
            for (i, c) in children.iter().enumerate() {
                if i > 0 {
                    cy += *gap;
                }
                cy += layout_node(c, x + *padding, cy, iw, out);
            }
            h
        }
        Node::Row { gap, padding, children } => {
            let iw = (w - padding * 2.0).max(16.0);
            let total_w: f32 = children.iter().map(node_weight).sum::<f32>().max(0.01);
            let gaps = (*gap) * children.len().saturating_sub(1) as f32;
            let usable = (iw - gaps).max(16.0);
            let mut cx = x + *padding;
            let mut max_h = 0.0f32;
            for (i, c) in children.iter().enumerate() {
                if i > 0 {
                    cx += *gap;
                }
                let cw = usable * (node_weight(c) / total_w);
                let ch = layout_node(c, cx, y + *padding, cw, out);
                max_h = max_h.max(ch);
                cx += cw;
            }
            max_h + padding * 2.0
        }
        Node::Label { text, size, muted, align } => {
            let h = (size * 1.38).max(16.0);
            let ta = match align {
                TextAlignUi::Left => TextAlign::Left,
                TextAlignUi::Center => TextAlign::Center,
                TextAlignUi::Right => TextAlign::Right,
            };
            out.push(LayoutItem::Label {
                rect: Rect::from_min_size(vec2(x, y), vec2(w, h)),
                text: text.clone(),
                size: *size,
                muted: *muted,
                align: ta,
            });
            h
        }
        Node::Icon { name, size } => {
            let r = Rect::from_center_size(vec2(x + w * 0.5, y + *size * 0.5), vec2(*size, *size));
            let init = name.chars().next().unwrap_or('A').to_ascii_uppercase();
            out.push(LayoutItem::Icon { rect: r, name: name.clone(), fallback_initial: init });
            *size
        }
        Node::Button { id, label, style, height, .. } => {
            let h = height.unwrap_or(38.0);
            out.push(LayoutItem::Button {
                id: id.clone(),
                rect: Rect::from_min_size(vec2(x, y), vec2(w, h)),
                label: label.clone(),
                style: *style,
            });
            h
        }
        Node::Toggle { id, label, checked } => {
            let h = 30.0;
            let row_rect = Rect::from_min_size(vec2(x, y), vec2(w, h));
            let track_sz = vec2(44.0, 24.0);
            let track_rect = Rect::from_center_size(
                vec2(row_rect.max.x - track_sz.x * 0.5, row_rect.center().y),
                track_sz,
            );
            out.push(LayoutItem::Toggle {
                id: id.clone(),
                row_rect,
                track_rect,
                label: label.clone(),
                checked: *checked,
            });
            h
        }
        Node::Slider { id, label, value, min, max, unit } => {
            let h = 42.0;
            let row_rect = Rect::from_min_size(vec2(x, y), vec2(w, h));
            let track_rect = Rect::from_min_size(vec2(x + 2.0, y + 20.0), vec2((w - 4.0).max(24.0), 20.0));
            out.push(LayoutItem::Slider {
                id: id.clone(),
                row_rect,
                track_rect,
                label: label.clone(),
                value: *value,
                min: *min,
                max: *max,
                unit: unit.clone(),
            });
            h
        }
        Node::Progress { label, value } => {
            let h = if label.is_empty() { 14.0 } else { 30.0 };
            out.push(LayoutItem::Progress {
                rect: Rect::from_min_size(vec2(x, y), vec2(w, h)),
                label: label.clone(),
                value: *value,
            });
            h
        }
        Node::TextInput { id, placeholder, .. } => {
            let h = 34.0;
            out.push(LayoutItem::TextInput {
                id: id.clone(),
                rect: Rect::from_min_size(vec2(x, y), vec2(w, h)),
                placeholder: placeholder.clone(),
            });
            h
        }
        Node::Divider => {
            let h = 9.0;
            out.push(LayoutItem::Divider { rect: Rect::from_min_size(vec2(x, y), vec2(w, h)) });
            h
        }
        Node::Spacer { size } => *size,
    }
}

fn sync_text_inputs_recursive(
    node: &Node,
    inputs: &mut HashMap<String, LiquidTextEdit>,
    focused: Option<&str>,
) {
    match node {
        Node::TextInput { id, value, .. } => {
            if focused != Some(id.as_str()) {
                let ed = inputs.entry(id.clone()).or_default();
                if ed.as_str() != value {
                    ed.clear();
                    for ch in value.chars() {
                        ed.insert_char(ch);
                    }
                }
            }
        }
        Node::Column { children, .. } | Node::Row { children, .. } | Node::Card { children, .. } => {
            for c in children {
                sync_text_inputs_recursive(c, inputs, focused);
            }
        }
        _ => {}
    }
}

#[inline]
fn norm_val(v: f32, min: f32, max: f32) -> f32 {
    let span = (max - min).abs().max(1e-5);
    ((v - min) / span).clamp(0.0, 1.0)
}

#[inline]
fn denorm_val(norm: f32, min: f32, max: f32) -> f32 {
    min + norm.clamp(0.0, 1.0) * (max - min)
}
