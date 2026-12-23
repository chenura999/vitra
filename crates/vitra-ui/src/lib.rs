//! # `vitra-ui` — Compositor-Hosted Shared Native Liquid Glass UI Protocol & SDK
//!
//! Instead of every desktop app bundling its own GUI toolkit, GPU context, font
//! rasterizer, icon cache, and blur pipeline (~150–300 MiB RAM each), a `vitra-ui`
//! app only declares a lightweight **layout tree** over Vitra's Unix Domain Socket
//! (`$VITRA_UI_SOCK` / `$XDG_RUNTIME_DIR/vitra-ui-<WAYLAND_DISPLAY>.sock`).
//!
//! Vitra's already-resident `vitra-glass` + `UiRenderer` renders every component
//! using the **exact same GPU shaders, font atlas, RGBA8 icon atlas, spring
//! physics, and harmonized Dark/Light/Auto theme** — keeping client apps around
//! **1–3 MiB RSS** with **0 extra GPU contexts** and **0% idle CPU**.

pub mod client;

use serde::{Deserialize, Serialize};

pub use client::{VitraApp, find_ui_socket};

/// Liquid Glass material preset for a hosted window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GlassStyle {
    Regular,
    Clear,
    #[default]
    Thick,
}

/// Visual emphasis for a native `LiquidButton`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ButtonStyle {
    #[default]
    Glass,
    Prominent,
    Tinted,
    Destructive,
}

/// Horizontal text alignment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextAlignUi {
    #[default]
    Left,
    Center,
    Right,
}

/// Declarative window metadata sent when opening a hosted Liquid Glass surface.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WindowSpec {
    pub app_id: String,
    pub title: String,
    #[serde(default)]
    pub icon: String,
    #[serde(default = "default_width")]
    pub width: f32,
    #[serde(default = "default_height")]
    pub height: f32,
    #[serde(default)]
    pub material: GlassStyle,
}

fn default_width() -> f32 {
    340.0
}

fn default_height() -> f32 {
    420.0
}

fn default_gap() -> f32 {
    8.0
}

fn default_font_size() -> f32 {
    13.5
}

fn default_icon_size() -> f32 {
    24.0
}

fn default_flex() -> f32 {
    1.0
}

fn default_one() -> f32 {
    1.0
}

/// Declarative UI tree node rendered natively by Vitra's shared `vitra-glass` engine.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Node {
    /// Vertical stack container.
    Column {
        #[serde(default = "default_gap")]
        gap: f32,
        #[serde(default)]
        padding: f32,
        #[serde(default)]
        children: Vec<Node>,
    },
    /// Horizontal stack container (children share width proportionally by weight).
    Row {
        #[serde(default = "default_gap")]
        gap: f32,
        #[serde(default)]
        padding: f32,
        #[serde(default)]
        children: Vec<Node>,
    },
    /// Subtle frosted inner glass card container.
    Card {
        #[serde(default = "default_gap")]
        gap: f32,
        #[serde(default = "default_card_padding")]
        padding: f32,
        #[serde(default)]
        children: Vec<Node>,
    },
    /// Crisp label rendered from Vitra's shared GPU glyph atlas.
    Label {
        text: String,
        #[serde(default = "default_font_size")]
        size: f32,
        #[serde(default)]
        muted: bool,
        #[serde(default)]
        align: TextAlignUi,
    },
    /// Full-color XDG icon rendered from Vitra's shared `RGBA8` GPU icon atlas.
    Icon {
        name: String,
        #[serde(default = "default_icon_size")]
        size: f32,
    },
    /// Native `LiquidButton` with spring press & hover glow physics.
    Button {
        id: String,
        label: String,
        #[serde(default)]
        style: ButtonStyle,
        /// Optional horizontal flex weight inside a `Row` (default `1.0`).
        #[serde(default = "default_flex")]
        weight: f32,
        /// Optional fixed height in logical points (default `38.0`).
        #[serde(default)]
        height: Option<f32>,
    },
    /// Native `LiquidToggle` with Pass-2 lifting `Material::LENS` droplet.
    Toggle {
        id: String,
        label: String,
        checked: bool,
    },
    /// Native `LiquidSlider` with Pass-2 `Material::BLOB` refractive droplet.
    Slider {
        id: String,
        label: String,
        value: f32,
        #[serde(default)]
        min: f32,
        #[serde(default = "default_one")]
        max: f32,
        #[serde(default)]
        unit: String,
    },
    /// Glass progress indicator (`0.0..=1.0`).
    Progress {
        #[serde(default)]
        label: String,
        value: f32,
    },
    /// Native `LiquidTextEdit` single-line text input with keyboard focus & caret.
    TextInput {
        id: String,
        #[serde(default)]
        placeholder: String,
        #[serde(default)]
        value: String,
    },
    /// Subtle translucent hairline divider.
    Divider,
    /// Empty vertical/horizontal spacer in logical points.
    Spacer {
        #[serde(default = "default_gap")]
        size: f32,
    },
}

fn default_card_padding() -> f32 {
    12.0
}

/// Messages sent from a `vitra-ui` client app to the Vitra compositor.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum UiClientMsg {
    /// Opens (or replaces) this connection's hosted Liquid Glass window.
    Open {
        #[serde(flatten)]
        spec: WindowSpec,
        root: Node,
    },
    /// Replaces the declarative layout tree while preserving live widget spring state.
    Update { root: Node },
    /// Updates the window header title.
    SetTitle { title: String },
    /// Gracefully closes the hosted window.
    Close,
}

/// Interactive events streamed back from the Vitra compositor to the client app.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum UiServerEvent {
    /// Sent immediately after `Open` succeeds.
    Ready { surface_id: u64, darkness: f32 },
    /// User clicked a `Node::Button`.
    Click { id: String },
    /// User flipped a `Node::Toggle`.
    Toggle { id: String, checked: bool },
    /// User dragged or scrolled a `Node::Slider`.
    Slider { id: String, value: f32 },
    /// User edited text inside a `Node::TextInput`.
    TextChange { id: String, text: String },
    /// User pressed Enter inside a `Node::TextInput`.
    TextSubmit { id: String, text: String },
    /// User clicked the window close button or pressed Escape.
    CloseRequested,
}

// ── Ergonomic Declarative Layout Builders ─────────────────────────────────────

pub fn col(gap: f32, children: Vec<Node>) -> Node {
    Node::Column { gap, padding: 0.0, children }
}

pub fn row(gap: f32, children: Vec<Node>) -> Node {
    Node::Row { gap, padding: 0.0, children }
}

pub fn card(padding: f32, gap: f32, children: Vec<Node>) -> Node {
    Node::Card { gap, padding, children }
}

pub fn label(text: impl Into<String>) -> Node {
    Node::Label { text: text.into(), size: 13.5, muted: false, align: TextAlignUi::Left }
}

pub fn label_sized(text: impl Into<String>, size: f32, align: TextAlignUi) -> Node {
    Node::Label { text: text.into(), size, muted: false, align }
}

pub fn muted_label(text: impl Into<String>, size: f32, align: TextAlignUi) -> Node {
    Node::Label { text: text.into(), size, muted: true, align }
}

pub fn icon(name: impl Into<String>, size: f32) -> Node {
    Node::Icon { name: name.into(), size }
}

pub fn button(id: impl Into<String>, label: impl Into<String>, style: ButtonStyle) -> Node {
    Node::Button {
        id: id.into(),
        label: label.into(),
        style,
        weight: 1.0,
        height: None,
    }
}

pub fn button_weighted(
    id: impl Into<String>,
    label: impl Into<String>,
    style: ButtonStyle,
    weight: f32,
    height: Option<f32>,
) -> Node {
    Node::Button {
        id: id.into(),
        label: label.into(),
        style,
        weight,
        height,
    }
}

pub fn toggle(id: impl Into<String>, label: impl Into<String>, checked: bool) -> Node {
    Node::Toggle { id: id.into(), label: label.into(), checked }
}

pub fn slider(
    id: impl Into<String>,
    label: impl Into<String>,
    value: f32,
    min: f32,
    max: f32,
    unit: impl Into<String>,
) -> Node {
    Node::Slider {
        id: id.into(),
        label: label.into(),
        value,
        min,
        max,
        unit: unit.into(),
    }
}

pub fn progress(label: impl Into<String>, value: f32) -> Node {
    Node::Progress { label: label.into(), value }
}

pub fn text_input(
    id: impl Into<String>,
    placeholder: impl Into<String>,
    value: impl Into<String>,
) -> Node {
    Node::TextInput {
        id: id.into(),
        placeholder: placeholder.into(),
        value: value.into(),
    }
}

pub fn divider() -> Node {
    Node::Divider
}

pub fn spacer(size: f32) -> Node {
    Node::Spacer { size }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_roundtrips_all_widgets_and_events() {
        let msg = UiClientMsg::Open {
            spec: WindowSpec {
                app_id: "org.vitra.test".into(),
                title: "Test".into(),
                icon: "accessories-calculator".into(),
                width: 320.0,
                height: 440.0,
                material: GlassStyle::Thick,
            },
            root: col(
                10.0,
                vec![
                    card(12.0, 4.0, vec![label_sized("42", 28.0, TextAlignUi::Right)]),
                    row(
                        8.0,
                        vec![
                            button("clear", "C", ButtonStyle::Destructive),
                            button("eq", "=", ButtonStyle::Prominent),
                        ],
                    ),
                    toggle("sci", "Scientific", true),
                    slider("tip", "Tip", 15.0, 0.0, 30.0, "%"),
                    progress("Memory", 0.25),
                    text_input("note", "Enter note...", ""),
                    divider(),
                    spacer(4.0),
                ],
            ),
        };
        let json = serde_json::to_string(&msg).unwrap();
        let back: UiClientMsg = serde_json::from_str(&json).unwrap();
        assert_eq!(msg, back);

        let evt = UiServerEvent::Slider { id: "tip".into(), value: 18.5 };
        let ejson = serde_json::to_string(&evt).unwrap();
        let eback: UiServerEvent = serde_json::from_str(&ejson).unwrap();
        assert_eq!(evt, eback);
    }
}
