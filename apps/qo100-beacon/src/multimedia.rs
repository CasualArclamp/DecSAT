// made by CasualArclamp
//! The multimedia beacon's page (10489.995 MHz, 2400 baud 8APSK, read by
//! [`decsat_modem::hsmodemrx`]): what it streams on the left (the two
//! transponders' waterfalls, the constellation), what it says on the right
//! (DX spots, CW-skimmer lines, bulletin files).

use std::collections::VecDeque;

use decsat_core::Iq;
use decsat_modem::hsmodem::{
    BAUD, FRAME_SYMBOLS, HsFile, NB_SPECTRUM_HZ, NB_SPECTRUM_LEVELS, NB_SPECTRUM_STEP_HZ,
    RING_RADIUS, ROLLOFF, WB_SPECTRUM_HZ, WB_SPECTRUM_LEVELS, WB_SPECTRUM_STEP_HZ, WbCarrier,
    wb_carriers,
};
use decsat_modem::hsmodemrx::HsView;
use eframe::egui::{
    self, Align, Align2, Color32, ColorImage, CornerRadius, FontId, Layout, Rect, RichText, Sense,
    Stroke, TextureHandle, TextureOptions, Ui, pos2, vec2,
};

use crate::bulletin::{self, plain};
use crate::heatmap;
use crate::source::{COLUMNS, SPAN_HZ};
use crate::ui::{ACCENT, BG, GOOD, MUTED, TEXT, WARN, caption, card, stat, waterfall_image};

/// Screen pixels to a line of a waterfall: lines come about every 0.7 s,
/// so two pixels each keeps a minute or so on show.
const LINE_PX: usize = 2;

/// One streamed waterfall: its picture, and what it was made from.
#[derive(Default)]
struct Fall {
    texture: Option<TextureHandle>,
    /// The line count and the size in screen pixels the picture was made at.
    made_at: Option<u64>,
    size: [usize; 2],
    /// Lines the picture has still to slide down: a new line comes in at
    /// the top over the next moments, not in one step.
    slide: f32,
}

impl Fall {
    /// Draw the latest lines, newest at the top, `height` tall, with the
    /// frequencies `marks` (MHz) under it.
    #[allow(clippy::too_many_arguments)]
    fn show(
        &mut self,
        ui: &mut Ui,
        name: &'static str,
        lines: &[Vec<u8>],
        count: u64,
        levels: usize,
        (first_hz, step_hz): (f64, f64),
        marks: &[f64],
        height: f32,
        lut: &[Color32],
    ) -> Rect {
        let width = ui.available_width();
        let (rect, _) = ui.allocate_exact_size(vec2(width, height + 18.0), Sense::hover());
        // As the audio waterfall: the picture is made one pixel of it to a
        // screen pixel and laid on the pixel grid, unfiltered. Scaled to
        // fit, its rows fall between pixels and shimmer as they move.
        let ppp = ui.ctx().pixels_per_point();
        let snap = |v: f32| (v * ppp).round() / ppp;
        let size = [
            ((width * ppp).round() as usize).max(1),
            ((height * ppp).round() as usize).max(LINE_PX),
        ];
        let corner = pos2(snap(rect.min.x), snap(rect.min.y));
        let area = Rect::from_min_size(corner, vec2(size[0] as f32 / ppp, size[1] as f32 / ppp));
        // One line more than fits: it is the one sliding in.
        let made = [size[0], size[1] + LINE_PX];
        if self.made_at != Some(count) || self.size != made || self.texture.is_none() {
            // Each new line is a line to slide; a long gap (or the first
            // picture) is not slid through.
            let new = self.made_at.map_or(0, |was| count.saturating_sub(was));
            self.slide = if new > 4 {
                0.0
            } else {
                self.slide + new as f32
            };
            self.made_at = Some(count);
            self.size = made;
            let image = picture(lines, levels, made, lut);
            match &mut self.texture {
                Some(t) => t.set(image, TextureOptions::NEAREST),
                None => {
                    self.texture =
                        Some(ui.ctx().load_texture(name, image, TextureOptions::NEAREST));
                }
            }
        }
        // Slide at the lines' own pace, faster when more than one is
        // waiting, so the picture moves all the time.
        let dt = ui.input(|i| i.stable_dt).min(0.1);
        let pace = 1.5 + (self.slide - 1.0).max(0.0) * 4.0;
        self.slide = (self.slide - pace * dt).max(0.0);
        let painter = ui.painter_at(rect);
        painter.rect_filled(area, CornerRadius::ZERO, Color32::BLACK);
        if let Some(t) = &self.texture {
            // Whole screen pixels of slide: the lines still to come are
            // above the frame, which cuts them off.
            let up = (self.slide * LINE_PX as f32).round().min(LINE_PX as f32) / ppp;
            let at = Rect::from_min_size(
                pos2(area.min.x, area.min.y - up),
                vec2(made[0] as f32 / ppp, made[1] as f32 / ppp),
            );
            let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
            painter
                .with_clip_rect(area)
                .image(t.id(), at, uv, Color32::WHITE);
        }
        let span_hz = step_hz * levels as f64;
        for &mhz in marks {
            let x = snap(area.min.x + ((mhz * 1e6 - first_hz) / span_hz) as f32 * area.width());
            painter.vline(x, area.max.y..=area.max.y + 3.0, Stroke::new(1.0, MUTED));
            painter.text(
                pos2(
                    x.clamp(area.min.x + 28.0, area.max.x - 28.0),
                    area.max.y + 10.0,
                ),
                Align2::CENTER_CENTER,
                format!("{mhz:.3}"),
                FontId::proportional(11.0),
                MUTED,
            );
        }
        area
    }
}

/// The spectrum strip's height: the labels' room, then the trace's.
const TRACE_H: f32 = 74.0;
const TRACE_LABELS: f32 = 24.0;

/// A spectrum over a streamed waterfall: the mean of its latest lines as a
/// trace, in a strip as wide as the waterfall under it. Returns the strip.
fn spectrum_trace(ui: &mut Ui, lines: &[Vec<u8>], levels: usize) -> Rect {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(vec2(width, TRACE_H), Sense::hover());
    // On the pixel grid, as the waterfall is, so the two line up.
    let ppp = ui.ctx().pixels_per_point();
    let snap = |v: f32| (v * ppp).round() / ppp;
    let area = Rect::from_min_size(
        pos2(snap(rect.min.x), snap(rect.min.y)),
        vec2((width * ppp).round() / ppp, snap(TRACE_H)),
    );
    let painter = ui.painter_at(area);
    painter.rect_filled(area, CornerRadius::ZERO, Color32::BLACK);
    let recent: Vec<&Vec<u8>> = lines
        .iter()
        .rev()
        .take(8)
        .filter(|l| l.len() == levels)
        .collect();
    if recent.is_empty() {
        return area;
    }
    let room = area.height() - TRACE_LABELS - 4.0;
    let line: Vec<egui::Pos2> = (0..levels)
        .map(|i| {
            let mean = recent.iter().map(|l| f32::from(l[i])).sum::<f32>() / recent.len() as f32;
            pos2(
                area.min.x + (i as f32 + 0.5) / levels as f32 * area.width(),
                area.max.y - 2.0 - mean / 63.0 * room,
            )
        })
        .collect();
    painter.add(egui::Shape::line(
        line,
        Stroke::new(1.2, Color32::from_rgb(250, 200, 110)),
    ));
    area
}

/// A symbol rate for a label: `333 kS/s`, `1.5 MS/s`.
fn rate_text(rate: f64) -> String {
    if rate >= 1e6 {
        format!("{} MS/s", (rate / 1e5).round() / 10.0)
    } else {
        format!("{:.0} kS/s", rate / 1e3)
    }
}

/// Over the wide-band waterfall: a bar as wide as each carrier's symbol
/// rate and the rate under it. A rate the bandplan uses is given as that;
/// one measured between them, or on a carrier too narrow to measure well,
/// is marked as about.
fn carrier_labels(ui: &Ui, area: Rect, carriers: &[WbCarrier]) {
    let span_hz = WB_SPECTRUM_STEP_HZ * WB_SPECTRUM_LEVELS as f64;
    let x_of = |hz: f64| area.min.x + ((hz - WB_SPECTRUM_HZ) / span_hz) as f32 * area.width();
    let painter = ui.painter().with_clip_rect(area);
    let ink = Color32::from_rgb(235, 240, 250);
    let backing = Color32::from_rgba_unmultiplied(0, 0, 0, 170);
    for c in carriers {
        let rate = c.standard.unwrap_or(c.symbol_rate);
        let narrow = c.symbol_rate < 4.0 * WB_SPECTRUM_STEP_HZ;
        let text = match (c.beacon, c.standard) {
            (true, _) => format!("beacon {}", rate_text(rate)),
            (false, Some(_)) if !narrow => rate_text(rate),
            _ => format!("~{}", rate_text(rate)),
        };
        let (left, right) = (
            x_of(c.centre_hz - rate / 2.0),
            x_of(c.centre_hz + rate / 2.0),
        );
        let y = area.min.y + 5.0;
        painter.hline(left.max(area.min.x)..=right, y, Stroke::new(2.0, ink));
        for x in [left, right] {
            painter.vline(x, y - 3.0..=y + 3.0, Stroke::new(1.0, ink));
        }
        let galley = painter.layout_no_wrap(text, FontId::proportional(11.5), ink);
        // The beacon's centre is the picture's edge: its label goes inside.
        let mid = x_of(c.centre_hz).clamp(
            area.min.x + galley.size().x / 2.0 + 4.0,
            area.max.x - galley.size().x / 2.0 - 4.0,
        );
        let at = pos2(mid - galley.size().x / 2.0, y + 6.0);
        painter.rect_filled(
            Rect::from_min_size(at, galley.size()).expand2(vec2(3.0, 1.0)),
            CornerRadius::ZERO,
            backing,
        );
        painter.galley(at, galley, ink);
    }
}

/// Lines of levels (0 to 63, oldest first) as a picture of `width` by
/// `height` screen pixels, newest at the top, [`LINE_PX`] pixels a line.
fn picture(
    lines: &[Vec<u8>],
    levels: usize,
    [width, height]: [usize; 2],
    lut: &[Color32],
) -> ColorImage {
    let floor = lut[0];
    let mut rgba: Vec<u8> = [floor.r(), floor.g(), floor.b(), 255]
        .iter()
        .copied()
        .cycle()
        .take(width * height * 4)
        .collect();
    let top = (lut.len() - 1) as f32;
    // Where each pixel column falls in a line: index and weight of the next.
    let places: Vec<(usize, f32)> = (0..width)
        .map(|x| {
            let at = (x as f32 + 0.5) / width as f32 * levels as f32 - 0.5;
            let at = at.clamp(0.0, (levels - 1) as f32);
            ((at as usize).min(levels - 2), at.fract())
        })
        .collect();
    for (n, line) in lines
        .iter()
        .rev()
        .take(height.div_ceil(LINE_PX))
        .enumerate()
    {
        if line.len() < levels {
            continue;
        }
        // The line's colours once, then copied to each of its pixel rows.
        let row: Vec<u8> = places
            .iter()
            .flat_map(|&(i, f)| {
                let level = f32::from(line[i]) + (f32::from(line[i + 1]) - f32::from(line[i])) * f;
                // The square root lifts the weak signals off the floor:
                // the scale's top is the beacon, far above everything else.
                let c = lut[((level / 63.0).sqrt() * top) as usize];
                [c.r(), c.g(), c.b(), 255]
            })
            .collect();
        for y in (n * LINE_PX..(n + 1) * LINE_PX).take_while(|&y| y < height) {
            rgba[y * width * 4..(y + 1) * width * 4].copy_from_slice(&row);
        }
    }
    ColorImage::from_rgba_unmultiplied([width, height], &rgba)
}

/// The page's own state.
#[derive(Default)]
pub struct Page {
    nb: Fall,
    wb: Fall,
    heat: heatmap::Grid,
    /// The wide-band waterfall's carriers, and the line count they were
    /// measured at.
    carriers: (u64, Vec<WbCarrier>),
    /// The small audio waterfall's picture.
    audio: Option<TextureHandle>,
    /// Constellation points waiting their turn, and the fraction of one
    /// carried to the next frame: the decoder hands symbols over in lumps,
    /// the display lets them out evenly.
    points: VecDeque<Iq>,
    point_debt: f32,
    /// The file whose text is shown (its identity); `None` shows the latest.
    picked: Option<u16>,
    /// The file on show, read into pieces: whose it is and how many of its
    /// frames were in.
    read: Option<(u16, usize, bulletin::Bulletin, bulletin::Pictures)>,
}

/// The audio as the window already has it for the PSK page's waterfall:
/// rows of dB per column over [`SPAN_HZ`], newest first, and the colour
/// range.
#[derive(Clone, Copy)]
pub struct Audio<'a> {
    pub rows: &'a VecDeque<Vec<f32>>,
    pub levels: (f32, f32),
}

/// The signal's half width (Hz): half the symbol rate and the roll-off.
const HALF_WIDTH_HZ: f64 = BAUD / 2.0 * (1.0 + ROLLOFF);
/// Under this the receiver's audio has usually rolled off (Hz).
const AUDIO_LOW_HZ: f64 = 200.0;

/// Whether the signal sits inside the audio, in a few words.
fn tuning_note(v: Option<&HsView>) -> &'static str {
    match v.and_then(|v| v.carrier_hz).map(f64::abs) {
        None => "centre the block near 2.2 kHz",
        Some(fc) if fc + HALF_WIDTH_HZ > SPAN_HZ => "top edge cut off: tune the dial up",
        Some(fc) if fc - HALF_WIDTH_HZ < AUDIO_LOW_HZ => "bottom edge cut off: tune the dial down",
        Some(_) => "inside the audio band",
    }
}

impl Page {
    /// The audio's spectrum over a small waterfall, with the carrier found
    /// and the signal's edges either side of it: for lining the receiver
    /// up so the whole signal is inside its audio.
    fn tuning(
        &mut self,
        ui: &mut Ui,
        audio: Audio<'_>,
        v: Option<&HsView>,
        width: f32,
        lut: &[Color32],
    ) {
        const TRACE_H: f32 = 56.0;
        let height = (ui.available_height() - 18.0).max(TRACE_H + 20.0);
        let (rect, _) = ui.allocate_exact_size(vec2(width, height + 16.0), Sense::hover());
        // On the pixel grid, one row to a screen pixel, as the big one.
        let ppp = ui.ctx().pixels_per_point();
        let snap = |x: f32| (x * ppp).round() / ppp;
        let corner = pos2(snap(rect.min.x), snap(rect.min.y));
        let size = [
            ((width * ppp).round() as usize).max(1),
            (((height - TRACE_H) * ppp).round() as usize).max(1),
        ];
        let trace = Rect::from_min_size(corner, vec2(size[0] as f32 / ppp, snap(TRACE_H)));
        let fall = Rect::from_min_size(
            pos2(corner.x, trace.max.y),
            vec2(size[0] as f32 / ppp, size[1] as f32 / ppp),
        );
        let painter = ui.painter_at(rect);
        painter.rect_filled(trace.union(fall), CornerRadius::ZERO, Color32::BLACK);
        let x_of = |hz: f64| trace.min.x + (hz / SPAN_HZ) as f32 * trace.width();
        if !audio.rows.is_empty() {
            let image = waterfall_image(audio.rows, size, audio.levels, lut);
            match &mut self.audio {
                Some(t) => t.set(image, TextureOptions::NEAREST),
                None => {
                    self.audio = Some(ui.ctx().load_texture(
                        "hs-audio",
                        image,
                        TextureOptions::NEAREST,
                    ));
                }
            }
            if let Some(t) = &self.audio {
                let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                painter.image(t.id(), fall, uv, Color32::WHITE);
            }
            // The trace: the latest rows averaged (a fifth of a second).
            let recent = audio.rows.iter().take(12).filter(|r| r.len() == COLUMNS);
            let mut mean = vec![0.0f32; COLUMNS];
            let mut n = 0.0f32;
            for row in recent {
                mean.iter_mut().zip(row).for_each(|(m, &db)| *m += db);
                n += 1.0;
            }
            if n > 0.0 {
                let (lo, hi) = audio.levels;
                let line: Vec<egui::Pos2> = mean
                    .iter()
                    .enumerate()
                    .map(|(c, &sum)| {
                        let up = ((sum / n - lo) / (hi - lo).max(1e-3)).clamp(0.0, 1.0);
                        pos2(
                            trace.min.x + (c as f32 + 0.5) / COLUMNS as f32 * trace.width(),
                            trace.max.y - 2.0 - up * (trace.height() - 6.0),
                        )
                    })
                    .collect();
                painter.add(egui::Shape::line(
                    line,
                    Stroke::new(1.2, Color32::from_rgb(250, 200, 110)),
                ));
            }
        }
        // The carrier, and where the signal's edges fall either side.
        if let Some(fc) = v.and_then(|v| v.carrier_hz).map(f64::abs) {
            let both = trace.union(fall);
            for edge in [fc - HALF_WIDTH_HZ, fc + HALF_WIDTH_HZ] {
                let inside = (AUDIO_LOW_HZ..=SPAN_HZ).contains(&edge);
                let colour = if inside {
                    Color32::from_rgba_unmultiplied(255, 255, 255, 110)
                } else {
                    WARN
                };
                let x = snap(x_of(edge.clamp(0.0, SPAN_HZ)));
                painter.vline(x, both.y_range(), Stroke::new(1.0, colour));
            }
            let x = snap(x_of(fc));
            painter.vline(x, both.y_range(), Stroke::new(1.5, ACCENT));
            painter.text(
                pos2((x + 5.0).min(both.max.x - 70.0), trace.min.y + 8.0),
                Align2::LEFT_CENTER,
                format!("{fc:.1} Hz"),
                FontId::proportional(11.5),
                ACCENT,
            );
        }
        for khz in 0..=4 {
            let x = x_of(f64::from(khz) * 1000.0);
            painter.text(
                pos2(
                    x.clamp(fall.min.x + 12.0, fall.max.x - 14.0),
                    fall.max.y + 8.0,
                ),
                Align2::CENTER_CENTER,
                format!("{khz} kHz"),
                FontId::proportional(10.5),
                MUTED,
            );
        }
    }
}

/// A bit error rate as `2.1e-3`; none seen in the bits counted reads `0`.
fn ber_text(ber: f32) -> String {
    if ber <= 0.0 {
        return "0".to_string();
    }
    let exp = ber.log10().floor();
    format!("{:.1}e{}", ber / 10f32.powf(exp), exp as i32)
}

/// The eight points as sent: the centre, and seven round the ring.
fn marks() -> Vec<Iq> {
    let mut m = vec![Iq::new(0.0, 0.0)];
    m.extend((0..7).map(|k| {
        let (sin, cos) = (k as f32 * std::f32::consts::TAU / 7.0).sin_cos();
        Iq::new(cos, sin) * RING_RADIUS
    }));
    m
}

/// The receiver's state, for the first box.
fn state(v: Option<&HsView>, ended: bool) -> (&'static str, Color32) {
    match v {
        None => ("STOPPED", MUTED),
        Some(_) if ended => ("FINISHED", MUTED),
        Some(v) if v.locked && v.good > 0 => ("RECEIVING", GOOD),
        Some(v) if v.locked => ("TRACKING", ACCENT),
        Some(_) => ("SEARCHING", WARN),
    }
}

impl Page {
    /// Take the points the decoder has read since the last frame.
    pub fn take_points(&mut self, new: impl Iterator<Item = Iq>) {
        self.points.extend(new);
    }

    /// The points due this frame: 2400 a second, faster when more than a
    /// second's worth is waiting.
    fn release_points(&mut self, dt: f32) -> Vec<Iq> {
        let rate = 2400.0f32.max(self.points.len() as f32);
        self.point_debt += rate * dt.min(0.25);
        let n = (self.point_debt as usize).min(self.points.len());
        self.point_debt = (self.point_debt - n as f32).min(1.0);
        self.points.drain(..n).collect()
    }

    pub fn show(
        &mut self,
        ui: &mut Ui,
        v: Option<&HsView>,
        ended: bool,
        audio: Audio<'_>,
        lut: &[Color32],
    ) {
        self.stats(ui, v, ended);
        ui.add_space(10.0);
        let rest = ui.available_size();
        // The waterfalls' column: about half of an ordinary window. In a
        // large one the text column stops growing and the waterfalls take
        // the rest.
        const TEXT_COLUMN: f32 = 560.0;
        let left_w = (rest.x * 0.52)
            .clamp(420.0, 640.0)
            .max(rest.x - 8.0 - TEXT_COLUMN);
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let down = Layout::top_down(Align::Min);
            ui.allocate_ui_with_layout(vec2(left_w, rest.y), down, |ui| {
                self.left(ui, v, audio, left_w, lut);
            });
            ui.allocate_ui_with_layout(vec2(ui.available_width(), rest.y), down, |ui| {
                self.right(ui, v);
            });
        });
    }

    fn stats(&self, ui: &mut Ui, v: Option<&HsView>, ended: bool) {
        let (status, colour) = state(v, ended);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            let w = ((ui.available_width() - 40.0) / 5.0).max(120.0);
            let detail = match v {
                Some(v) if v.locked && v.good > 0 => {
                    format!("frame {} %", v.frame_symbols * 100 / FRAME_SYMBOLS)
                }
                Some(v) => v.message.clone(),
                None => "press Listen".to_string(),
            };
            stat(ui, w, "STATE", status.to_string(), colour, detail);
            stat(
                ui,
                w,
                "CARRIER",
                v.and_then(|v| v.carrier_hz)
                    .map_or("—".to_string(), |f| format!("{:.1} Hz", f.abs())),
                TEXT,
                // The audio's clock against the beacon's 2400 baud: a WebSDR's
                // player speeds up and slows down to manage its buffer.
                v.filter(|v| v.locked).map_or(String::new(), |v| {
                    format!("audio clock {:+.2} %", v.clock_ppm / 1e4)
                }),
            );
            stat(
                ui,
                w,
                "Es/N0",
                v.filter(|v| v.locked)
                    .map_or("—".to_string(), |v| format!("{:.1} dB", v.snr_db)),
                TEXT,
                // Three bits a symbol.
                v.filter(|v| v.locked).map_or(String::new(), |v| {
                    format!("Eb/N0 {:.1} dB", v.snr_db - 10.0 * 3f32.log10())
                }),
            );
            let (good, missed) = v.map_or((0, 0), |v| (v.good, v.missed));
            stat(
                ui,
                w,
                "FRAMES",
                format!("{good}"),
                if good > 0 && missed == 0 { GOOD } else { TEXT },
                format!("{missed} missed"),
            );
            stat(
                ui,
                w,
                "BER",
                v.and_then(|v| v.ber).map_or("—".to_string(), ber_text),
                TEXT,
                v.filter(|v| v.good > 0).map_or(String::new(), |v| {
                    format!("before FEC · {} / 16 bytes fixed", v.corrected)
                }),
            );
        });
    }

    fn left(
        &mut self,
        ui: &mut Ui,
        v: Option<&HsView>,
        audio: Audio<'_>,
        width: f32,
        lut: &[Color32],
    ) {
        let inner = width - 22.0;
        let none = Vec::new();
        // What is left under the two waterfalls is the constellation's.
        let fall_h = ((ui.available_height() - 330.0) / 2.0).max(70.0);
        card().show(ui, |ui| {
            ui.set_width(inner);
            ui.horizontal(|ui| {
                caption(ui, "NARROW-BAND TRANSPONDER · MHz");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    caption(ui, &format!("{} lines", v.map_or(0, |v| v.nb_lines)));
                });
            });
            ui.add_space(4.0);
            self.nb.show(
                ui,
                "hs-nb",
                v.map_or(&none, |v| &v.nb),
                v.map_or(0, |v| v.nb_lines),
                NB_SPECTRUM_LEVELS,
                (NB_SPECTRUM_HZ, NB_SPECTRUM_STEP_HZ),
                &[10489.5, 10489.75, 10490.0],
                fall_h,
                lut,
            );
        });
        ui.add_space(8.0);
        card().show(ui, |ui| {
            ui.set_width(inner);
            ui.horizontal(|ui| {
                caption(ui, "WIDE-BAND TRANSPONDER · MHz");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    caption(ui, &format!("{} lines", v.map_or(0, |v| v.wb_lines)));
                });
            });
            ui.add_space(4.0);
            let none_yet = Vec::new();
            let trace = spectrum_trace(ui, v.map_or(&none_yet, |v| &v.wb), WB_SPECTRUM_LEVELS);
            self.wb.show(
                ui,
                "hs-wb",
                v.map_or(&none, |v| &v.wb),
                v.map_or(0, |v| v.wb_lines),
                WB_SPECTRUM_LEVELS,
                (WB_SPECTRUM_HZ, WB_SPECTRUM_STEP_HZ),
                &[10492.0, 10494.0, 10496.0, 10498.0],
                (fall_h - TRACE_H - 4.0).max(40.0),
                lut,
            );
            // Each carrier's symbol rate, measured from the lines when a
            // new one comes.
            let count = v.map_or(0, |v| v.wb_lines);
            if self.carriers.0 != count {
                self.carriers = (count, wb_carriers(v.map_or(&none, |v| &v.wb)));
            }
            carrier_labels(ui, trace, &self.carriers.1);
        });
        ui.add_space(8.0);
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            card().show(ui, |ui| {
                ui.vertical(|ui| {
                    ui.set_width(150.0);
                    ui.set_height(172.0);
                    caption(ui, "CONSTELLATION");
                    ui.add_space(6.0);
                    let points = self.release_points(ui.input(|i| i.stable_dt));
                    self.heat.show_marked(ui, &points, 150.0, &marks());
                });
            });
            card().show(ui, |ui| {
                ui.vertical(|ui| {
                    let w = (inner - 180.0).max(220.0);
                    ui.set_width(w);
                    ui.set_height(172.0);
                    ui.horizontal(|ui| {
                        caption(ui, "AUDIO · TUNING");
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            caption(ui, tuning_note(v));
                        });
                    });
                    ui.add_space(4.0);
                    self.tuning(ui, audio, v, w, lut);
                });
            });
        });
    }

    fn right(&mut self, ui: &mut Ui, v: Option<&HsView>) {
        let width = ui.available_width() - 22.0;
        card().show(ui, |ui| {
            ui.set_width(width);
            ui.set_height(150.0);
            caption(ui, "DX SPOTS");
            ui.add_space(4.0);
            let spots = v.map_or(&[][..], |v| &v.spots[..]);
            if spots.is_empty() {
                ui.label(RichText::new("Nothing yet").size(12.0).color(MUTED));
            }
            egui::ScrollArea::vertical()
                .id_salt("hs-spots")
                .auto_shrink(false)
                .show(ui, |ui| {
                    egui::Grid::new("hs-spot-grid")
                        .num_columns(5)
                        .spacing([14.0, 3.0])
                        .show(ui, |ui| {
                            for spot in spots.iter().rev() {
                                spot_row(ui, spot);
                                ui.end_row();
                            }
                        });
                });
        });
        ui.add_space(8.0);
        card().show(ui, |ui| {
            ui.set_width(width);
            ui.set_height(96.0);
            caption(ui, "CW SKIMMER");
            ui.add_space(4.0);
            let lines = v.map_or(&[][..], |v| &v.skimmer[..]);
            if lines.is_empty() {
                ui.label(RichText::new("Nothing yet").size(12.0).color(MUTED));
            }
            egui::ScrollArea::vertical()
                .id_salt("hs-skimmer")
                .auto_shrink(false)
                .show(ui, |ui| {
                    egui::Grid::new("hs-skimmer-grid")
                        .num_columns(7)
                        .spacing([14.0, 3.0])
                        .show(ui, |ui| {
                            for line in lines.iter().rev() {
                                skimmer_row(ui, line);
                                ui.end_row();
                            }
                        });
                });
        });
        ui.add_space(8.0);
        card().show(ui, |ui| {
            ui.set_width(width);
            ui.set_height(ui.available_height() - 12.0);
            self.files(ui, v, width);
        });
    }

    fn files(&mut self, ui: &mut Ui, v: Option<&HsView>, width: f32) {
        caption(ui, "FILES");
        ui.add_space(4.0);
        let done = v.map_or(&[][..], |v| &v.files[..]);
        let waiting = v.map_or(&[][..], |v| &v.waiting[..]);
        if let Some(f) = v.and_then(|v| v.arriving.as_ref()) {
            ui.horizontal(|ui| {
                ui.label(RichText::new(&f.name).size(12.5).color(TEXT));
                ui.label(
                    RichText::new(format!("{} of {} frames", f.have, f.frames))
                        .size(11.0)
                        .monospace()
                        .color(ACCENT),
                );
            });
            let (rect, _) = ui.allocate_exact_size(vec2(width, 8.0), Sense::hover());
            let p = ui.painter();
            p.rect_filled(rect, CornerRadius::ZERO, BG);
            let mut fill = rect;
            fill.set_width(rect.width() * f.have as f32 / f.frames.max(1) as f32);
            p.rect_filled(fill, CornerRadius::ZERO, ACCENT);
            ui.add_space(6.0);
        } else if done.is_empty() && waiting.is_empty() {
            ui.label(
                RichText::new("None yet. A bulletin takes about 20 s; the beacon repeats them.")
                    .size(12.0)
                    .color(MUTED),
            );
        }
        // The file arriving can be read as far as it has come.
        let live = v
            .and_then(|v| v.arriving.as_ref())
            .filter(|f| f.so_far.is_some());
        // So can the ones that wait for their missing frames.
        let parts = || waiting.iter().filter(|f| f.so_far.is_some());
        if done.is_empty() && live.is_none() && parts().next().is_none() {
            return;
        }
        let shown = self
            .picked
            .and_then(|id| done.iter().chain(live).chain(parts()).find(|f| f.id == id))
            .or(live)
            .or(done.last())
            .or(parts().next());
        let shown_id = shown.map(|f| f.id);
        ui.horizontal_wrapped(|ui| {
            for f in live.into_iter().chain(done.iter().rev()).chain(parts()) {
                let is_live = live.is_some_and(|l| l.id == f.id);
                let name = if f.complete() {
                    f.name.clone()
                } else if is_live {
                    format!("{} (arriving)", f.name)
                } else {
                    format!("{} ({} of {})", f.name, f.have, f.frames)
                };
                let label = ui.selectable_label(shown_id == Some(f.id), name);
                if label.clicked() {
                    self.picked = Some(f.id);
                }
                if !f.complete() && !is_live {
                    label.on_hover_text(
                        "Frames of this file were missed. They are filled in when the \
                         beacon sends the file again.",
                    );
                }
            }
            // The file itself, as it was sent (unzipped), to keep.
            if let Some(f) = shown.filter(|f| f.complete()) {
                let (name, bytes) = match (&f.inside, &f.data) {
                    (Some((name, bytes)), _) => (name.as_str(), Some(bytes)),
                    (None, data) => (f.name.as_str(), data.as_ref()),
                };
                if let Some(bytes) = bytes
                    && ui.small_button("Save…").clicked()
                    && let Some(path) = rfd::FileDialog::new().set_file_name(name).save_file()
                    && let Err(e) = std::fs::write(&path, bytes)
                {
                    eprintln!("cannot save {}: {e}", path.display());
                }
            }
        });
        ui.add_space(4.0);
        let Some(f) = shown else { return };
        // Read into headings, paragraphs and lists when it changes, not
        // every frame.
        if self
            .read
            .as_ref()
            .is_none_or(|(id, have, ..)| (*id, *have) != (f.id, f.have))
        {
            self.read = Some((
                f.id,
                f.have,
                bulletin::parse(&file_text(f)),
                bulletin::Pictures::default(),
            ));
        }
        let Some((_, _, read, pictures)) = &mut self.read else {
            return;
        };
        egui::ScrollArea::vertical()
            .id_salt(("hs-file", f.id))
            .auto_shrink(false)
            .show(ui, |ui| {
                if web_page(f) {
                    ui.label(
                        RichText::new(
                            "A web page: its scripts and styles are left out here. Save… keeps all of it.",
                        )
                        .size(11.0)
                        .color(MUTED),
                    );
                    ui.add_space(4.0);
                }
                bulletin::show(ui, read, pictures);
                if !f.complete() {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new("… as far as the frames received in a row from the first go")
                            .size(11.0)
                            .color(MUTED),
                    );
                }
            });
    }
}

/// A spot's fields: spotter, kHz, station, comment, time (the locator is
/// left off).
fn spot_row(ui: &mut Ui, spot: &str) {
    let mut fields = spot.split('~');
    let mut next = || fields.next().unwrap_or("").to_string();
    let (spotter, khz, station, comment, time) = (next(), next(), next(), next(), next());
    let cell = |ui: &mut Ui, text: String, colour: Color32| {
        ui.label(RichText::new(text).size(12.0).monospace().color(colour));
    };
    cell(ui, time, MUTED);
    cell(ui, khz, ACCENT);
    cell(ui, station, TEXT);
    cell(ui, format!("de {spotter}"), MUTED);
    ui.add(egui::Label::new(RichText::new(plain(&comment)).size(12.0).color(MUTED)).truncate());
}

/// A CW-skimmer line's fields, as the beacon's own page reads them
/// (`qo100info.html`, message type 2): skimmer, kHz, station, dB, words a
/// minute, what was sent, time.
fn skimmer_row(ui: &mut Ui, line: &str) {
    let mut fields = line.split('~');
    let mut next = || fields.next().unwrap_or("").to_string();
    let (skimmer, khz, station, db, wpm, sent, time) =
        (next(), next(), next(), next(), next(), next(), next());
    let cell = |ui: &mut Ui, text: String, colour: Color32| {
        ui.label(RichText::new(text).size(12.0).monospace().color(colour));
    };
    cell(ui, time, MUTED);
    cell(ui, khz, ACCENT);
    cell(ui, station, TEXT);
    cell(ui, format!("{db} dB"), MUTED);
    cell(ui, format!("{wpm} WPM"), MUTED);
    cell(ui, sent, TEXT);
    cell(ui, format!("de {}", skimmer.trim_end_matches(':')), MUTED);
}

/// The file is a web page, by its name.
fn web_page(f: &HsFile) -> bool {
    let name = f.inside.as_ref().map_or(f.name.as_str(), |(name, _)| name);
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".html") || lower.ends_with(".htm")
}

/// A file's text when it is one, else a line saying what it is.
fn file_text(f: &HsFile) -> String {
    let inner = f.inside.as_ref().map_or(f.name.as_str(), |(name, _)| name);
    let lower = inner.to_ascii_lowercase();
    let texty = [".blt", ".txt", ".htm", ".html"]
        .iter()
        .any(|e| lower.ends_with(e));
    match f.text() {
        Some(t) if texty => t,
        _ => format!("{inner}: {} bytes, not text", f.len),
    }
}
