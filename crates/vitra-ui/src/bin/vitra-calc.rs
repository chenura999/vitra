//! `vitra-calc` — Native Liquid Glass Calculator built on `vitra-ui`.
//!
//! Runs as an independent OS process using ~2 MiB RAM and 0 GPU contexts:
//! it sends only a declarative layout tree to the Vitra compositor, which
//! renders every Liquid Glass card, button, toggle, and refractive slider
//! using its already-resident `vitra-glass` GPU pipeline.

use vitra_ui::{
    ButtonStyle, GlassStyle, Node, TextAlignUi, UiServerEvent, VitraApp, WindowSpec,
    button_weighted, card, col, divider, label_sized, muted_label, row, slider, toggle,
};

struct CalcState {
    display: String,
    history: String,
    acc: Option<f64>,
    pending_op: Option<char>,
    reset_on_digit: bool,
    tip_mode: bool,
    tip_pct: f32,
}

impl CalcState {
    fn new() -> Self {
        Self {
            display: "0".into(),
            history: String::new(),
            acc: None,
            pending_op: None,
            reset_on_digit: false,
            tip_mode: false,
            tip_pct: 15.0,
        }
    }

    fn current_val(&self) -> f64 {
        self.display.parse::<f64>().unwrap_or(0.0)
    }

    fn push_digit(&mut self, d: char) {
        if self.reset_on_digit || self.display == "0" || self.display == "Error" {
            self.display.clear();
            self.reset_on_digit = false;
        }
        if self.display.len() < 14 {
            self.display.push(d);
        }
    }

    fn push_dot(&mut self) {
        if self.reset_on_digit || self.display == "Error" {
            self.display = "0.".into();
            self.reset_on_digit = false;
            return;
        }
        if !self.display.contains('.') {
            self.display.push('.');
        }
    }

    fn clear(&mut self) {
        self.display = "0".into();
        self.history.clear();
        self.acc = None;
        self.pending_op = None;
        self.reset_on_digit = false;
    }

    fn toggle_sign(&mut self) {
        let v = -self.current_val();
        self.display = format_num(v);
    }

    fn percent(&mut self) {
        let v = self.current_val() * 0.01;
        self.display = format_num(v);
    }

    fn apply_op(&mut self, next_op: char) {
        let cur = self.current_val();
        if let (Some(a), Some(op)) = (self.acc, self.pending_op) {
            if !self.reset_on_digit {
                if let Some(res) = eval(a, cur, op) {
                    self.acc = Some(res);
                    self.display = format_num(res);
                } else {
                    self.clear();
                    self.display = "Error".into();
                    return;
                }
            }
        } else {
            self.acc = Some(cur);
        }
        self.pending_op = Some(next_op);
        self.history = format!("{} {}", format_num(self.acc.unwrap_or(cur)), next_op);
        self.reset_on_digit = true;
    }

    fn equals(&mut self) {
        let cur = self.current_val();
        if let (Some(a), Some(op)) = (self.acc, self.pending_op) {
            self.history = format!("{} {} {} =", format_num(a), op, format_num(cur));
            match eval(a, cur, op) {
                Some(res) => self.display = format_num(res),
                None => self.display = "Error".into(),
            }
            self.acc = None;
            self.pending_op = None;
            self.reset_on_digit = true;
        }
    }

    fn build_ui(&self) -> Node {
        let mut display_children = vec![
            muted_label(
                if self.history.is_empty() { "Native vitra-ui · 0 GPU ctx" } else { &self.history },
                11.0,
                TextAlignUi::Right,
            ),
            label_sized(&self.display, 28.0, TextAlignUi::Right),
        ];

        if self.tip_mode {
            let base = self.current_val();
            let pct = self.tip_pct.round() as f64;
            let tip = base * (pct / 100.0);
            let total = base + tip;
            display_children.push(muted_label(
                format!("Tip ({pct:.0}%): {}  ·  Total: {}", format_num(tip), format_num(total)),
                11.5,
                TextAlignUi::Right,
            ));
        }

        let bh = Some(40.0);
        let mut items = vec![
            card(12.0, 4.0, display_children),
            row(
                8.0,
                vec![
                    button_weighted("c", "C", ButtonStyle::Destructive, 1.0, bh),
                    button_weighted("sign", "±", ButtonStyle::Glass, 1.0, bh),
                    button_weighted("pct", "%", ButtonStyle::Glass, 1.0, bh),
                    button_weighted("div", "÷", ButtonStyle::Tinted, 1.0, bh),
                ],
            ),
            row(
                8.0,
                vec![
                    button_weighted("7", "7", ButtonStyle::Glass, 1.0, bh),
                    button_weighted("8", "8", ButtonStyle::Glass, 1.0, bh),
                    button_weighted("9", "9", ButtonStyle::Glass, 1.0, bh),
                    button_weighted("mul", "×", ButtonStyle::Tinted, 1.0, bh),
                ],
            ),
            row(
                8.0,
                vec![
                    button_weighted("4", "4", ButtonStyle::Glass, 1.0, bh),
                    button_weighted("5", "5", ButtonStyle::Glass, 1.0, bh),
                    button_weighted("6", "6", ButtonStyle::Glass, 1.0, bh),
                    button_weighted("sub", "−", ButtonStyle::Tinted, 1.0, bh),
                ],
            ),
            row(
                8.0,
                vec![
                    button_weighted("1", "1", ButtonStyle::Glass, 1.0, bh),
                    button_weighted("2", "2", ButtonStyle::Glass, 1.0, bh),
                    button_weighted("3", "3", ButtonStyle::Glass, 1.0, bh),
                    button_weighted("add", "+", ButtonStyle::Tinted, 1.0, bh),
                ],
            ),
            row(
                8.0,
                vec![
                    button_weighted("0", "0", ButtonStyle::Glass, 2.08, bh),
                    button_weighted("dot", ".", ButtonStyle::Glass, 1.0, bh),
                    button_weighted("eq", "=", ButtonStyle::Prominent, 1.0, bh),
                ],
            ),
            divider(),
            toggle("tip_mode", "Tip Calculator", self.tip_mode),
        ];

        if self.tip_mode {
            items.push(slider("tip_pct", "Tip Rate", self.tip_pct, 0.0, 30.0, "%"));
        }

        col(8.0, items)
    }

    fn handle_click(&mut self, id: &str) {
        match id {
            "0" => self.push_digit('0'),
            "1" => self.push_digit('1'),
            "2" => self.push_digit('2'),
            "3" => self.push_digit('3'),
            "4" => self.push_digit('4'),
            "5" => self.push_digit('5'),
            "6" => self.push_digit('6'),
            "7" => self.push_digit('7'),
            "8" => self.push_digit('8'),
            "9" => self.push_digit('9'),
            "dot" => self.push_dot(),
            "c" => self.clear(),
            "sign" => self.toggle_sign(),
            "pct" => self.percent(),
            "add" => self.apply_op('+'),
            "sub" => self.apply_op('−'),
            "mul" => self.apply_op('×'),
            "div" => self.apply_op('÷'),
            "eq" => self.equals(),
            _ => {}
        }
    }
}

fn eval(a: f64, b: f64, op: char) -> Option<f64> {
    let r = match op {
        '+' => a + b,
        '−' | '-' => a - b,
        '×' | '*' => a * b,
        '÷' | '/' => {
            if b.abs() < 1e-12 {
                return None;
            }
            a / b
        }
        _ => b,
    };
    if r.is_finite() { Some(r) } else { None }
}

fn format_num(v: f64) -> String {
    if v.abs() < 1e-12 {
        return "0".into();
    }
    let s = format!("{v:.6}");
    let trimmed = s.trim_end_matches('0').trim_end_matches('.');
    trimmed.to_string()
}

fn main() {
    let mut calc = CalcState::new();
    let spec = WindowSpec {
        app_id: "org.vitra.calc".into(),
        title: "Calculator".into(),
        icon: "accessories-calculator".into(),
        width: 316.0,
        height: 444.0,
        material: GlassStyle::Thick,
    };

    let mut app = match VitraApp::open(spec, calc.build_ui()) {
        Ok(a) => a,
        Err(err) => {
            eprintln!("vitra-calc: {err}");
            std::process::exit(1);
        }
    };

    while let Ok(Some(evt)) = app.next_event() {
        match evt {
            UiServerEvent::Click { id } => {
                calc.handle_click(&id);
                let _ = app.update(calc.build_ui());
            }
            UiServerEvent::Toggle { id, checked } if id == "tip_mode" => {
                calc.tip_mode = checked;
                let _ = app.update(calc.build_ui());
            }
            UiServerEvent::Slider { id, value } if id == "tip_pct" => {
                calc.tip_pct = value.round();
                let _ = app.update(calc.build_ui());
            }
            UiServerEvent::CloseRequested => break,
            _ => {}
        }
    }
}
