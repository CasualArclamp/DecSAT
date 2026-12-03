// made by CasualArclamp
//! An SDR++ server (`sdrpp --server`) as the receiver: its settings as the
//! GUI keeps them, the window with the server's own menu, and Start.
//!
//! The server owns its radio: which one, its sample rate, its gains. It sends
//! them as a menu (`decsat_io::sdrpp::menu`) that is drawn here and set from
//! here. The connection (`SdrppControl`) is made by Connect or by Start and
//! stays while this source is selected, because most radios let their source
//! and rate change only while stopped. The server knows nothing of LNBs, so
//! the LNB LO lives here: the server tunes to the IF, and RF = IF + LO.

use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Instant;

use decsat_io::sdrpp::menu::{self, Value, Widget};
use decsat_io::{SdrppControl, SdrppSample, SdrppSettings, SdrppSource};
use eframe::egui;

use crate::App;

/// What the window edits, the prefs keep and the running source needs.
pub(crate) struct SdrppUi {
    /// `HOST` or `HOST:PORT`, as typed.
    pub addr: String,
    pub sample: SdrppSample,
    pub compression: bool,
    /// The server's tuning (the IF behind an LNB), Hz.
    pub center_hz: f64,
    /// LNB local oscillator, Hz; 0 for a direct feed.
    pub lo_hz: f64,
    pub open: bool,
    pub selected: bool,
    pub running: bool,
    pub control: Option<SdrppControl>,
    /// A connect in progress, and whether Start asked for it.
    pending: Option<(Receiver<Result<SdrppControl, String>>, bool)>,
    /// The server's menu as shown: the server's copy plus what the user has
    /// changed since.
    menu: Vec<Widget>,
    menu_generation: u64,
    /// One of the menu's text boxes has the keyboard.
    typing: bool,
    /// The server's rate when the radio was started, Hz.
    started_rate: f64,
    /// Bytes received at an instant, and the link rate since, bit/s.
    link_mark: Option<(Instant, u64)>,
    link_bps: f64,
}

impl Default for SdrppUi {
    fn default() -> Self {
        let s = SdrppSettings::default();
        SdrppUi {
            addr: s.addr,
            sample: s.sample,
            compression: s.compression,
            center_hz: 1_100e6,
            lo_hz: 0.0,
            open: false,
            selected: false,
            running: false,
            control: None,
            pending: None,
            menu: Vec::new(),
            menu_generation: 0,
            typing: false,
            started_rate: 0.0,
            link_mark: None,
            link_bps: 0.0,
        }
    }
}

impl SdrppUi {
    pub fn connecting(&self) -> bool {
        self.pending.is_some()
    }

    /// The server's sample rate, Hz; 0 while not connected.
    pub fn rate(&self) -> f64 {
        self.control.as_ref().map_or(0.0, |c| c.sample_rate())
    }

    /// Give up a connect in progress and say the radio is stopped. The
    /// connection, if there is one, stays.
    pub fn stopped(&mut self) {
        self.pending = None;
        self.running = false;
    }

    /// Close the connection.
    pub fn disconnect(&mut self) {
        self.stopped();
        self.control = None;
        self.menu.clear();
        self.link_mark = None;
        self.link_bps = 0.0;
    }

    fn settings(&self) -> SdrppSettings {
        SdrppSettings {
            addr: self.addr.clone(),
            sample: self.sample,
            compression: self.compression,
            center_hz: self.center_hz,
        }
    }
}

/// One thing on a line of the menu.
enum Item {
    /// `menu[index]`, greyed or not, as wide as the line or not.
    Widget {
        index: usize,
        disabled: bool,
        fill: bool,
    },
    /// The title of a popup's widgets.
    Title(String),
}

/// Put the menu's widgets on lines, as Dear ImGui would lay them out: a
/// widget starts a line unless the one before said "same line", was a left
/// label, or both are cells of one table row or of a row of columns.
fn lines(menu: &[Widget]) -> Vec<Vec<Item>> {
    let mut out: Vec<Vec<Item>> = Vec::new();
    let mut disabled = 0u32;
    let mut fill = false;
    let mut join = false;
    let mut columns = 1;
    for (index, w) in menu.iter().enumerate() {
        match w {
            Widget::FillWidth => fill = true,
            Widget::SameLine => join = true,
            Widget::BeginDisabled => disabled += 1,
            Widget::EndDisabled => disabled = disabled.saturating_sub(1),
            Widget::Columns { count } => {
                columns = *count;
                join = false;
            }
            Widget::NextColumn => join = columns > 1,
            Widget::TableNextRow | Widget::BeginTable { .. } | Widget::EndTable => join = false,
            Widget::TableSetColumn(n) => join = *n > 0,
            Widget::BeginPopup { id } => {
                out.push(vec![Item::Title(menu::shown(id).to_string())]);
                join = false;
            }
            Widget::EndPopup => {
                out.push(vec![Item::Title(String::new())]);
                join = false;
            }
            // Groups only matter to Dear ImGui's layout; a popup is shown
            // in place (above); the width in pixels is SDR++'s window's.
            Widget::BeginGroup
            | Widget::EndGroup
            | Widget::OpenPopup { .. }
            | Widget::NextItemWidth(_) => {}
            _ => {
                let item = Item::Widget {
                    index,
                    disabled: disabled > 0,
                    fill,
                };
                match out.last_mut() {
                    Some(line) if join => line.push(item),
                    _ => out.push(vec![item]),
                }
                fill = false;
                join = matches!(w, Widget::LeftLabel(_));
            }
        }
    }
    out
}

/// Draw one widget; what the user set it to, if they did.
fn widget(ui: &mut egui::Ui, w: &mut Widget, fill: bool, typing: &mut bool) -> Option<Value> {
    // A slider's own width leaves room for the number beside it.
    let width = fill.then(|| ui.available_width());
    match w {
        Widget::Combo { id, value, items } => {
            let mut picked = None;
            let text = items.get(*value as usize).cloned().unwrap_or_default();
            let mut combo =
                egui::ComboBox::from_id_salt(("sdrpp", id.as_str())).selected_text(text);
            if let Some(w) = width {
                combo = combo.width(w);
            }
            let label = menu::shown(id).to_string();
            combo.show_ui(ui, |ui| {
                for (i, item) in items.iter().enumerate() {
                    if ui.selectable_label(*value == i as i32, item).clicked() {
                        picked = Some(i as i32);
                    }
                }
            });
            if !label.is_empty() {
                ui.label(label);
            }
            picked.map(|i| {
                *value = i;
                Value::Int(i)
            })
        }
        Widget::Button { id } => {
            let mut b = egui::Button::new(menu::shown(id));
            if let Some(w) = width {
                b = b.min_size(egui::vec2(w, 0.0));
            }
            ui.add(b).clicked().then_some(Value::Pressed)
        }
        Widget::RadioButton { id, active } => {
            ui.radio(*active, menu::shown(id)).clicked().then(|| {
                *active = true;
                Value::Pressed
            })
        }
        Widget::LeftLabel(text) => {
            ui.label(text.as_str());
            None
        }
        Widget::SliderInt {
            id,
            value,
            min,
            max,
            format,
        } => {
            if let Some(w) = width {
                ui.spacing_mut().slider_width = (w - 70.0).max(60.0);
            }
            let f = *format;
            let r = ui.add(
                egui::Slider::new(value, *min..=*max)
                    .custom_formatter(move |v, _| f.show(v))
                    .text(menu::shown(id)),
            );
            r.changed().then_some(Value::Int(*value))
        }
        Widget::SliderFloat {
            id,
            value,
            min,
            max,
            step,
            format,
        } => {
            if let Some(w) = width {
                ui.spacing_mut().slider_width = (w - 70.0).max(60.0);
            }
            let f = *format;
            let mut s = egui::Slider::new(value, *min..=*max)
                .custom_formatter(move |v, _| f.show(v))
                .text(menu::shown(id));
            if *step > 0.0 {
                s = s.step_by(*step as f64);
            }
            ui.add(s).changed().then_some(Value::Float(*value))
        }
        Widget::InputInt { id, value, step } => {
            // The number goes to the server when the edit is done, not at
            // each digit typed.
            let r = ui.add(
                egui::DragValue::new(value)
                    .speed((*step).max(1) as f64)
                    .update_while_editing(false),
            );
            let label = menu::shown(id);
            if !label.is_empty() {
                ui.label(label);
            }
            r.changed().then_some(Value::Int(*value))
        }
        Widget::Checkbox { id, value } => ui
            .checkbox(value, menu::shown(id))
            .changed()
            .then_some(Value::Bool(*value)),
        Widget::InputText {
            id,
            value,
            capacity,
        } => {
            let mut edit = egui::TextEdit::singleline(value).char_limit(capacity.saturating_sub(1));
            if let Some(w) = width {
                edit = edit.desired_width(w);
            }
            let r = ui.add(edit);
            *typing |= r.has_focus();
            let label = menu::shown(id);
            if !label.is_empty() {
                ui.label(label);
            }
            r.lost_focus().then(|| Value::Text(value.clone()))
        }
        Widget::Text(text) => {
            ui.label(text.as_str());
            None
        }
        Widget::TextColored { rgba, text } => {
            let c = egui::Rgba::from_rgba_unmultiplied(rgba[0], rgba[1], rgba[2], rgba[3]);
            ui.colored_label(egui::Color32::from(c), text.as_str());
            None
        }
        _ => None,
    }
}

/// Draw the server's menu. Returns the widget the user changed and its new
/// value.
fn draw_menu(ui: &mut egui::Ui, menu: &mut [Widget], typing: &mut bool) -> Option<(String, Value)> {
    let mut action = None;
    for (n, line) in lines(menu).into_iter().enumerate() {
        ui.horizontal(|ui| {
            for item in line {
                match item {
                    Item::Title(t) if t.is_empty() => {
                        ui.separator();
                    }
                    Item::Title(t) => {
                        ui.label(egui::RichText::new(t).strong());
                    }
                    Item::Widget {
                        index,
                        disabled,
                        fill,
                    } => {
                        // Rust note: `push_id` keeps two widgets with the
                        // same text (two "Refresh" buttons) apart in egui.
                        ui.push_id((n, index), |ui| {
                            ui.add_enabled_ui(!disabled, |ui| {
                                let w = &mut menu[index];
                                if let Some(v) = widget(ui, w, fill, typing) {
                                    action = id_of(w).map(|id| (id.to_string(), v));
                                }
                            });
                        });
                    }
                }
            }
        });
    }
    action
}

/// The label an action on `w` is sent under.
fn id_of(w: &Widget) -> Option<&str> {
    match w {
        Widget::Combo { id, .. }
        | Widget::Button { id }
        | Widget::RadioButton { id, .. }
        | Widget::SliderInt { id, .. }
        | Widget::SliderFloat { id, .. }
        | Widget::InputInt { id, .. }
        | Widget::Checkbox { id, .. }
        | Widget::InputText { id, .. } => Some(id),
        _ => None,
    }
}

impl App {
    /// Connect in the background (a server that is not there takes seconds
    /// to say so); [`Self::tick_sdrpp`] collects the result. With
    /// `then_start` the radio starts as soon as the connection is there.
    pub(crate) fn sdrpp_connect(&mut self, then_start: bool) {
        self.sdrpp.disconnect();
        let (tx, rx) = std::sync::mpsc::channel();
        let addr = self.sdrpp.addr.clone();
        std::thread::spawn(move || {
            let _ = tx.send(SdrppControl::connect(&addr).map_err(|e| e.to_string()));
        });
        self.sdrpp.pending = Some((rx, then_start));
        self.note = format!("SDR++ server: connecting to {}…", self.sdrpp.addr);
    }

    /// Start the server's radio and the engine on it; connect first if need
    /// be.
    pub(crate) fn start_sdrpp(&mut self) {
        self.stop_source();
        self.path = None;
        self.sdrpp.selected = true;
        let control = match &self.sdrpp.control {
            Some(c) if c.is_open() => c.clone(),
            _ => {
                self.sdrpp_connect(true);
                return;
            }
        };
        // The engine dropped above stops the radio from its own thread.
        let deadline = Instant::now() + std::time::Duration::from_secs(1);
        while control.streaming() && Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        match SdrppSource::start(&control, &self.sdrpp.settings()) {
            Ok(src) => {
                self.sdrpp.running = true;
                self.sdrpp.started_rate = decsat_io::IqSource::sample_rate(&src);
                self.rf_center_mhz = self.mix(self.sdrpp.lo_hz, self.sdrpp.center_hz) / 1e6;
                self.note = decsat_io::IqSource::describe(&src);
                self.start_engine(Box::new(src));
            }
            Err(e) => self.note = e.to_string(),
        }
    }

    /// Every frame, the window open or not: the connect's result, the
    /// server's news (a new menu, a new rate, the connection's end).
    pub(crate) fn tick_sdrpp(&mut self, ctx: &egui::Context) {
        if let Some((rx, then_start)) = &self.sdrpp.pending {
            let then_start = *then_start;
            // Nothing else wakes the window when the answer comes.
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
            match rx.try_recv() {
                Ok(Ok(control)) => {
                    self.sdrpp.pending = None;
                    self.note = format!(
                        "SDR++ server: connected to {}, {}",
                        control.addr(),
                        crate::format::rate(control.sample_rate())
                    );
                    self.sdrpp.control = Some(control);
                    self.sdrpp.menu_generation = 0;
                    if then_start {
                        self.start_sdrpp();
                    }
                }
                Ok(Err(e)) => {
                    self.sdrpp.pending = None;
                    self.note = e;
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.sdrpp.pending = None,
            }
        }
        // Another source was picked: the server is free for other clients.
        if !self.sdrpp.selected && !self.sdrpp.running && !self.sdrpp.connecting() {
            self.sdrpp.control = None;
        }
        let Some(control) = self.sdrpp.control.clone() else {
            return;
        };
        if !control.is_open() {
            let was_running = self.sdrpp.running;
            self.sdrpp.disconnect();
            if was_running {
                self.stop_source();
            }
            self.note = format!("SDR++ server: {}", control.note());
            return;
        }
        // The server's menu replaces the one shown, but not under the
        // user's hand: an answer to an earlier step of a drag would pull
        // the slider back.
        let busy = self.sdrpp.typing || ctx.input(|i| i.pointer.any_down());
        if !busy && control.menu_generation() != self.sdrpp.menu_generation {
            (self.sdrpp.menu_generation, self.sdrpp.menu) = control.menu();
        }
        // A source keeps the rate it started with: when the server's radio
        // changes its rate, start again on the new one.
        let rate = control.sample_rate();
        if self.sdrpp.running && rate > 0.0 && rate != self.sdrpp.started_rate {
            self.start_sdrpp();
            self.note = format!(
                "SDR++ server: the rate is now {}; restarted",
                crate::format::rate(rate)
            );
        }
        let now = Instant::now();
        match self.sdrpp.link_mark {
            Some((t, b)) => {
                let dt = now.duration_since(t).as_secs_f64();
                if dt >= 1.0 {
                    let bytes = control.bytes();
                    self.sdrpp.link_bps = bytes.saturating_sub(b) as f64 * 8.0 / dt;
                    self.sdrpp.link_mark = Some((now, bytes));
                }
            }
            None => self.sdrpp.link_mark = Some((now, control.bytes())),
        }
    }

    /// Tune the server to the IF for the RF frequency `rf`.
    pub(crate) fn sdrpp_set_rf(&mut self, rf: f64) {
        let if_hz = self.unmix(self.sdrpp.lo_hz, rf).max(0.0).round();
        self.sdrpp.center_hz = if_hz;
        self.rf_center_mhz = rf / 1e6;
        self.sdrpp_tune();
    }

    /// Send the tuning to a connected server.
    fn sdrpp_tune(&mut self) {
        if let Some(c) = &self.sdrpp.control
            && let Err(e) = c.tune(self.sdrpp.center_hz)
        {
            self.note = e.to_string();
        }
    }

    pub(crate) fn sdrpp_panel(&mut self, ctx: &egui::Context) {
        let mut open = self.sdrpp.open;
        let connected = self.sdrpp.control.is_some();
        egui::Window::new("SDR++ server")
            .open(&mut open)
            .default_width(360.0)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Server").on_hover_text(
                        "The machine that runs `sdrpp --server`: HOST or HOST:PORT \
                         (port 5259 if none). It serves one client at a time.",
                    );
                    ui.add_enabled(
                        !connected && !self.sdrpp.connecting(),
                        egui::TextEdit::singleline(&mut self.sdrpp.addr)
                            .desired_width(180.0)
                            .hint_text("HOST or HOST:PORT"),
                    );
                    if connected {
                        if ui.button("Disconnect").clicked() {
                            if self.sdrpp.running {
                                self.stop_source();
                            }
                            self.sdrpp.disconnect();
                            self.note = "SDR++ server: disconnected".into();
                        }
                    } else if self.sdrpp.connecting() {
                        ui.spinner();
                    } else if ui
                        .button("Connect")
                        .on_hover_text(
                            "Connect and show the server's menu; the radio stays stopped",
                        )
                        .clicked()
                    {
                        self.stop_source();
                        self.path = None;
                        self.sdrpp.selected = true;
                        self.sdrpp_connect(false);
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Tuner MHz");
                    let mut f = self.sdrpp.center_hz / 1e6;
                    if ui
                        .add(
                            egui::DragValue::new(&mut f)
                                .speed(0.1)
                                .range(0.0..=30000.0)
                                .max_decimals(6),
                        )
                        .changed()
                    {
                        self.sdrpp.center_hz = (f * 1e6).round();
                        self.rf_center_mhz = self.mix(self.sdrpp.lo_hz, self.sdrpp.center_hz) / 1e6;
                        self.sdrpp_tune();
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("LNB LO MHz (0 = direct)");
                    let mut f = self.sdrpp.lo_hz / 1e6;
                    if ui
                        .add(egui::DragValue::new(&mut f).range(0.0..=30000.0))
                        .changed()
                    {
                        self.sdrpp.lo_hz = f * 1e6;
                        self.rf_center_mhz = self.mix(self.sdrpp.lo_hz, self.sdrpp.center_hz) / 1e6;
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Samples on the link").on_hover_text(
                        "The server scales each buffer to its peak first, so int8 keeps \
                         weak signals; int16 is SDR++'s own choice. Applies at Start.",
                    );
                    egui::ComboBox::from_id_salt("sdrpp_sample")
                        .selected_text(self.sdrpp.sample.label())
                        .show_ui(ui, |ui| {
                            for t in SdrppSample::ALL {
                                ui.selectable_value(&mut self.sdrpp.sample, t, t.label());
                            }
                        });
                    ui.checkbox(&mut self.sdrpp.compression, "Zstandard")
                        .on_hover_text(
                            "Compress the link. It costs CPU at both ends and gains little \
                             on noise. Applies at Start.",
                        );
                });
                crate::decimation::row(
                    ui,
                    &mut self.decimation,
                    self.sdrpp.running,
                    self.sdrpp.rate().max(1.0),
                );
                if let Some(c) = &self.sdrpp.control {
                    let per_sample = self.sdrpp.sample.bytes_per_sample() as f64 * 8.0;
                    let mut line = format!(
                        "{} · {}",
                        if self.sdrpp.running {
                            "Running"
                        } else {
                            "Connected, radio stopped"
                        },
                        crate::format::rate(c.sample_rate())
                    );
                    if self.sdrpp.running {
                        line += &format!(" · link {:.1} Mbit/s", self.sdrpp.link_bps / 1e6);
                        if self.sdrpp.compression {
                            line += &format!(
                                " ({:.1} uncompressed)",
                                c.sample_rate() * per_sample / 1e6
                            );
                        }
                    }
                    match c.overflows() {
                        0 => {}
                        n => line += &format!(" · {n} buffers dropped"),
                    }
                    ui.label(line);
                }
                ui.separator();
                if connected {
                    ui.label(egui::RichText::new("The server's radio").strong())
                        .on_hover_text(
                            "The menu SDR++ shows for its source, drawn here. Most radios \
                             let the source and the sample rate change only while stopped.",
                        );
                    self.sdrpp.typing = false;
                    let mut typing = false;
                    let action = egui::ScrollArea::vertical()
                        .max_height(420.0)
                        .show(ui, |ui| draw_menu(ui, &mut self.sdrpp.menu, &mut typing))
                        .inner;
                    self.sdrpp.typing = typing;
                    if let Some((id, value)) = action
                        && let Some(c) = &self.sdrpp.control
                        && let Err(e) = c.action(&id, &value)
                    {
                        self.note = e.to_string();
                    }
                } else {
                    ui.label(
                        "Connect to see the server's radio: its source, sample rate and gains.",
                    );
                }
                ui.separator();
                ui.label("Use the main Start / Stop button to control the server's radio.");
                if self.sdrpp.running
                    && ui
                        .button("Apply sample type / Zstandard (restart)")
                        .clicked()
                {
                    self.start_sdrpp();
                }
                if self.note.starts_with("SDR++ server") {
                    ui.label(&self.note);
                }
            });
        // A closed window draws no text box.
        if !open {
            self.sdrpp.typing = false;
        }
        self.sdrpp.open = open;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn indices(line: &[Item]) -> Vec<usize> {
        line.iter()
            .filter_map(|i| match i {
                Item::Widget { index, .. } => Some(*index),
                Item::Title(_) => None,
            })
            .collect()
    }

    #[test]
    fn widgets_fall_on_lines_as_in_sdrpp() {
        let combo = |id: &str| Widget::Combo {
            id: id.into(),
            value: 0,
            items: vec![],
        };
        let radio = |id: &str| Widget::RadioButton {
            id: id.into(),
            active: false,
        };
        let menu = vec![
            Widget::BeginDisabled,            // 0
            Widget::FillWidth,                // 1
            combo("##src"),                   // 2: a line, greyed, wide
            Widget::EndDisabled,              // 3
            Widget::LeftLabel("Gain".into()), // 4
            Widget::FillWidth,                // 5
            combo("##gain"),                  // 6: on the label's line
            Widget::Button {
                id: "Refresh".into(),
            }, // 7
            Widget::SameLine,                 // 8
            Widget::Checkbox {
                id: "Bias T".into(),
                value: false,
            }, // 9: beside the button
            Widget::Columns { count: 2 },     // 10
            radio("A"),                       // 11
            Widget::NextColumn,               // 12
            radio("B"),                       // 13: beside A
            Widget::Columns { count: 1 },     // 14
            Widget::Text("end".into()),       // 15
        ];
        let l = lines(&menu);
        let got: Vec<Vec<usize>> = l.iter().map(|line| indices(line)).collect();
        assert_eq!(
            got,
            vec![vec![2], vec![4, 6], vec![7, 9], vec![11, 13], vec![15]]
        );
        assert!(matches!(
            l[0][0],
            Item::Widget {
                disabled: true,
                fill: true,
                ..
            }
        ));
        assert!(matches!(
            l[1][1],
            Item::Widget {
                disabled: false,
                fill: true,
                ..
            }
        ));
        assert!(matches!(l[2][0], Item::Widget { fill: false, .. }));
    }
}
