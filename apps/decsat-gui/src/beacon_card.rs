// made by CasualArclamp
//! The beacon decoder's card: the carrier (frequency, drift, C/N0) with
//! its charts, the telemetry's physical layer and frames, the major frame
//! as a map of which words change (click one to plot it), the latest frame
//! in hex, and CCSDS transfer frames when that is what the frames are.

use decsat_engine::VfoId;
use decsat_engine::beacon::aocs::Star;
use decsat_engine::beacon::words::WordType;
use decsat_engine::beacon::{BeaconLog, BeaconView, Riding};
use eframe::egui::{
    self, Color32, ColorImage, Rect, RichText, Sense, TextureHandle, TextureOptions, Ui, pos2, vec2,
};
use egui_plot::{Line, Plot, PlotPoints};

const GOOD: Color32 = Color32::from_rgb(110, 220, 110);
const WAIT: Color32 = Color32::from_rgb(240, 200, 80);
const BAD: Color32 = Color32::from_rgb(230, 110, 110);
/// Points drawn per chart at most (the log holds up to 4 h of them).
const CHART_POINTS: usize = 1500;

/// The word picked in the frame map: its row (minor frame), byte, and
/// how it is read (with the bytes after it, for the longer types).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Pick {
    row: usize,
    byte: usize,
    read: WordType,
    /// Every minor frame's sample of this byte, a line each.
    all: bool,
    /// Read as two's complement (a word that crosses zero stays one line).
    signed: bool,
}

/// The frame map's texture, kept between frames until the log changes.
#[derive(Clone)]
struct MapTexture {
    revision: u64,
    tex: TextureHandle,
    rows: usize,
    cols: usize,
}

pub fn show(ui: &mut Ui, b: &BeaconView, rf_center: f64, id: VfoId) {
    ui.add_space(6.0);
    ui.label(RichText::new("Satellite beacon").strong())
        .on_hover_text(
            "The carrier is found as the strongest narrow line and tracked by a phase-locked \
         loop: its frequency, drift and C/N0 (the noise from the spectrum's floor). Any \
         telemetry phase-modulated on it is found blind: a data subcarrier (PCM/PSK/PM) from \
         the line its squared phase shows at twice the subcarrier, or data straight on the \
         phase (PCM/PM); bit rate from the transitions, bi-phase told from NRZ by its chips; \
         then frames on a known sync word (IRIG 106's, CCSDS's marker) or one found blind, \
         and the minor-frame counter. A carrier with no residual line is demodulated as \
         BPSK/QPSK.",
        );
    // Rust note: `egui::Grid` lays label/value pairs out in columns; each
    // `end_row` closes a pair.
    egui::Grid::new(("beacon", id))
        .num_columns(2)
        .show(ui, |ui| {
            carrier_rows(ui, b, rf_center);
            telemetry_rows(ui, b);
        });
    if b.carrier.is_some() {
        charts(ui, b, rf_center, id);
    }
    if let Some(c) = &b.ccsds {
        ccsds_rows(ui, c, rf_center, id);
    }
    if let Some(a) = &b.aocs {
        aocs_rows(ui, a, id);
    }
    if b.framing.is_some() {
        frame_map(ui, b, id);
        latest_frame(ui, b, id);
    }
}

fn carrier_rows(ui: &mut Ui, b: &BeaconView, rf_center: f64) {
    let Some(c) = &b.carrier else {
        ui.label("Carrier");
        ui.colored_label(WAIT, "looking for it…");
        ui.end_row();
        return;
    };
    ui.label("Carrier");
    ui.colored_label(
        if c.locked { GOOD } else { WAIT },
        format!(
            "{:.6} MHz · {}{}",
            (rf_center + c.band_offset_hz) / 1e6,
            if c.locked { "locked" } else { "not locked" },
            if c.residual {
                format!(" · loop {:.0} Hz", c.loop_hz)
            } else {
                " · suppressed carrier".into()
            }
        ),
    )
    .on_hover_text(
        "The carrier's frequency as received: the radio's tuning, the LNB's oscillator and \
         the VFO, plus what the loop measures. An LNB's oscillator is off by kHz and drifts \
         with temperature; the satellite's own beacon is stable to a few Hz.",
    );
    ui.end_row();
    ui.label("Level");
    ui.label(format!(
        "C/N0 {:.1} dB-Hz · carrier {:.1} dB",
        c.cn0_dbhz, c.level_db
    ))
    .on_hover_text(
        "C/N0: the carrier's power over the noise in 1 Hz, the noise read from the \
         spectrum's floor in the VFO. The level is the carrier's power on the receiver's \
         scale — what changes with pointing, rain and gain.",
    );
    ui.end_row();
    ui.label("Drift");
    ui.label(match c.drift_hz_min {
        Some(d) => format!(
            "{d:+.1} Hz/min (last minute) · {:.0} Hz spread since the start",
            c.excursion_hz
        ),
        None => "measuring…".into(),
    });
    ui.end_row();
    if let Some(m) = c.index_rad {
        ui.label("Modulation");
        ui.label(format!(
            "phase, index ≈ {m:.2} rad ({:.0}° peak)",
            m.to_degrees()
        ))
        .on_hover_text(
            "From how much of the signal's power the carrier keeps: J₀(m)² for a sine \
             subcarrier, cos²(m) for data straight on the phase.",
        );
        ui.end_row();
    }
}

fn telemetry_rows(ui: &mut Ui, b: &BeaconView) {
    match &b.telemetry {
        None => {
            if b.carrier.is_some() {
                ui.label("Telemetry");
                if b.unmodulated {
                    ui.label("none: an unmodulated (CW) carrier").on_hover_text(
                        "No subcarrier and no data on the carrier's phase in five looks. If \
                         the beacon has telemetry, its sidebands may lie outside the VFO: \
                         widen it (the IS-19 beacon's reach ±60 kHz).",
                    );
                } else {
                    ui.colored_label(WAIT, "looking…");
                }
                ui.end_row();
            }
        }
        Some(t) => {
            ui.label("Telemetry");
            let riding = match t.riding {
                Riding::Subcarrier { freq_hz } => {
                    format!("PCM/PSK/PM, subcarrier {:.3} kHz", freq_hz / 1e3)
                }
                Riding::Direct => "PCM/PM (data on the carrier's phase)".into(),
                Riding::Suppressed { modulation } => {
                    format!("suppressed carrier, {}", modulation.name())
                }
            };
            ui.label(riding);
            ui.end_row();
            if !t.other_subcarriers_hz.is_empty() {
                ui.label("Also");
                let others: Vec<String> = t
                    .other_subcarriers_hz
                    .iter()
                    .map(|f| format!("{:.3} kHz", f / 1e3))
                    .collect();
                ui.label(format!("another subcarrier at {}", others.join(", ")))
                    .on_hover_text(
                        "This beacon carries more than one data subcarrier. This reads the                          strongest; untick Subcarrier › found blind and set the other's                          offset (on a VFO of its own, to read both).",
                    );
                ui.end_row();
            }
            ui.label("Bits");
            ui.label(format!(
                "{:.2} bit/s {}{}",
                t.bit_rate,
                t.coding.name(),
                t.eb_n0_db
                    .map_or(String::new(), |e| format!(" · Eb/N0 ≈ {e:.1} dB"))
            ))
            .on_hover_text(
                "Eb/N0 from the soft bits' spread (it reads low at high SNR, where timing \
                 jitter and filtering, not noise, set the spread).",
            );
            ui.end_row();
            if let Some(c) = &t.conv {
                ui.label("Code");
                ui.label(format!("convolutional {c} (CCSDS), Viterbi-decoded"));
                ui.end_row();
            }
        }
    }
    match &b.framing {
        None if b.telemetry.is_some() => {
            ui.label("Frames");
            ui.colored_label(WAIT, "looking for a sync word…");
            ui.end_row();
        }
        None => {}
        Some(f) => {
            ui.label("Frames");
            let colour = if f.stats.losses == 0 && f.stats.flywheel == 0 {
                GOOD
            } else {
                WAIT
            };
            ui.colored_label(
                colour,
                format!(
                    "{}{} · {} bits, {:.3} s",
                    if f.blind {
                        format!("sync {} (found blind)", f.word_hex)
                    } else {
                        f.word_name.clone()
                    },
                    if f.coded { ", after Viterbi" } else { "" },
                    f.frame_bits,
                    f.frame_seconds
                ),
            )
            .on_hover_text(format!(
                "Read {}. {} frames; {} kept without their word (the flywheel), {} bit \
                 slips ridden out, {} locks lost; sync-word bit error rate {:.1e}.",
                f.reading.name(),
                f.stats.frames,
                f.stats.flywheel,
                f.stats.slips,
                f.stats.losses,
                f.stats.sync_ber(f.word_len)
            ));
            ui.end_row();
            ui.label("");
            ui.label(format!(
                "{} frames · {} without their word · {} slips · {} lost",
                f.stats.frames, f.stats.flywheel, f.stats.slips, f.stats.losses
            ));
            ui.end_row();
            if let Some((c, ok, bad)) = &b.checksum {
                ui.label("Check byte");
                ui.colored_label(
                    if *bad * 20 <= *ok { GOOD } else { WAIT },
                    format!(
                        "{} · {:.1} % of {} frames pass",
                        c.describe(f.frame_bits / 8),
                        100.0 * *ok as f64 / (*ok + *bad).max(1) as f64,
                        ok + bad
                    ),
                )
                .on_hover_text(
                    "Found in the frames: a check byte at the end. Frames failing it (a bit \
                     error) are left out of the map and the plots.",
                );
                ui.end_row();
            }
            if let Some(c) = &b.clock {
                ui.label("Clock");
                let s = c.seconds();
                ui.label(format!(
                    "bytes {}–{}: {:.0} s ({:.2} years) at {} count{} a second",
                    c.byte,
                    c.byte + c.len - 1,
                    s,
                    s / (365.25 * 86400.0),
                    c.per_second,
                    if c.per_second == 1.0 { "" } else { "s" }
                ))
                .on_hover_text(
                    "A word in every frame counting up steadily: the spacecraft's clock. On \
                     Intelsat 19 it counts seconds from 2012-05-31 17:30:48 UTC (13 hours \
                     before launch), measured against this computer's clock.",
                );
                ui.end_row();
                // A clock that keeps the time of day (live only: it is
                // matched against this computer's clock).
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0.0, |d| d.as_secs_f64());
                if let Some(t) = c.time_of_day(now) {
                    ui.label("");
                    ui.colored_label(GOOD, format!("{} UTC", t.text()))
                        .on_hover_text(format!(
                            "The clock keeps the time of day: it counts from {}, and reads \
                             {:+.1} s against this computer's clock (which includes the time \
                             the signal takes to get here and through the decoder).",
                            t.epoch, t.ahead_s
                        ));
                    ui.end_row();
                }
            }
            if let Some(n) = &b.nav {
                for (label, text) in n.lines() {
                    ui.label(label);
                    ui.colored_label(GOOD, text).on_hover_text(
                        "Attitude and orbit words in the telemetry, in the layout JCSAT-17 sends: \
                         quaternions for the Earth's turn, the orbit frame and the body, the \
                         Sun's direction in the body frame, the velocity, the solar array's angle and two timers. \
                         Position: the point below the satellite, and its orbit's plane. \
                         Attitude: the body's turn from flying x along the velocity, y to \
                         the Earth. The speed's unit is inferred. On the second \
                         subcarrier (the attitude computer's pages): the Sun and Moon too, \
                         and the four memory bytes it dwells on.",
                    );
                    ui.end_row();
                }
            }
            if let Some(c) = &b.counter {
                ui.label("Counter");
                let major = match c.modulus {
                    Some(m) => format!(
                        "{m} minor frames a major frame ({:.2} s)",
                        f64::from(m) * f.frame_seconds
                    ),
                    None => "counting; wrap not seen yet".into(),
                };
                ui.label(format!(
                    "byte {}{} · {major}",
                    c.byte,
                    if c.mask == 0xFF {
                        String::new()
                    } else {
                        format!(" (bits {:02X}h)", c.mask)
                    }
                ))
                .on_hover_text(
                    "The minor-frame counter (IRIG's subframe ID): the word stepping by one \
                     each frame. Words sent once a major frame (subcommutated) sit in its \
                     row of the map below.",
                );
                ui.end_row();
            }
        }
    }
}

/// C/N0 and frequency against time.
fn charts(ui: &mut Ui, b: &BeaconView, rf_center: f64, id: VfoId) {
    // Rust note: the log is shared with the decoder behind a mutex; the
    // closure copies out what the charts need so the lock is held briefly.
    let (cn0, freq, f0) = {
        let log = b.log.lock().unwrap_or_else(|e| e.into_inner());
        let n = log.points.len();
        let step = n.div_ceil(CHART_POINTS).max(1);
        let f0 = log
            .points
            .iter()
            .find(|p| p.locked)
            .map(|p| p.offset_hz + b.carried_hz);
        let cn0: Vec<[f64; 2]> = log
            .points
            .iter()
            .step_by(step)
            .map(|p| [p.t_s / 60.0, f64::from(p.cn0_dbhz)])
            .collect();
        let freq: Vec<[f64; 2]> = match f0 {
            Some(f0) => log
                .points
                .iter()
                .step_by(step)
                .filter(|p| p.locked)
                .map(|p| [p.t_s / 60.0, p.offset_hz + b.carried_hz - f0])
                .collect(),
            None => Vec::new(),
        };
        (cn0, freq, f0)
    };
    if cn0.len() < 2 {
        return;
    }
    ui.add_space(4.0);
    ui.label(RichText::new("C/N0 (dB-Hz)").small());
    Plot::new(("beacon_cn0", id))
        .height(90.0)
        .x_axis_label("minutes")
        .allow_drag(false)
        .allow_zoom(false)
        .allow_scroll(false)
        .show(ui, |pl| {
            pl.line(Line::new("C/N0", PlotPoints::from(cn0)).color(GOOD));
        });
    if let Some(f0) = f0
        && freq.len() >= 2
    {
        ui.label(
            RichText::new(format!(
                "Frequency (Hz from {:.6} MHz)",
                (rf_center + f0) / 1e6
            ))
            .small(),
        );
        Plot::new(("beacon_freq", id))
            .height(90.0)
            .x_axis_label("minutes")
            .allow_drag(false)
            .allow_zoom(false)
            .allow_scroll(false)
            .show(ui, |pl| {
                pl.line(
                    Line::new("frequency", PlotPoints::from(freq))
                        .color(Color32::from_rgb(140, 185, 255)),
                );
            });
    }
}

/// The star tracker's picture: pixels a side, and the direction cosine at
/// its edge (10.7°, which holds every star seen; the script draws the same,
/// and the satellite does not send the size of the view).
const STAR_PIXELS: usize = 64;
const STAR_EDGE: f32 = 0.185;

/// The stars as a camera on the tracker would have them: x to the right and
/// y down, for one that looks along z. A star is a spot of a pixel or two,
/// all of one brightness, for none is sent. The faint grain is for looks
/// and stays the same from picture to picture.
fn star_picture(stars: &[Star]) -> ColorImage {
    let n = STAR_PIXELS;
    let mut seed = 7u32;
    let mut grey: Vec<f32> = (0..n * n)
        .map(|_| {
            // A linear congruential generator; its top bits are the good ones.
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            8.0 + (seed >> 24) as f32 / 14.0
        })
        .collect();
    let place = |v: f32| (v / STAR_EDGE + 1.0) * 0.5 * n as f32;
    for s in stars {
        let (x, y) = (place(s.x), place(s.y));
        for (k, g) in grey.iter_mut().enumerate() {
            let (dx, dy) = ((k % n) as f32 + 0.5 - x, (k / n) as f32 + 0.5 - y);
            *g = g.max(255.0 * (-(dx * dx + dy * dy) / 1.3).exp());
        }
    }
    let rgba: Vec<u8> = grey
        .iter()
        .flat_map(|&g| [g as u8, g as u8, g as u8, 255])
        .collect();
    ColorImage::from_rgba_unmultiplied([n, n], &rgba)
}

/// The small picture of what a star tracker sees, made again when the stars
/// move.
fn star_view(ui: &mut Ui, stars: &[Star], id: (&str, VfoId, usize)) {
    let key = egui::Id::new(id);
    let cached: Option<(Vec<Star>, TextureHandle)> = ui.data(|d| d.get_temp(key));
    let tex = match cached {
        Some((was, tex)) if was == stars => tex,
        _ => {
            let tex = ui.ctx().load_texture(
                format!("{id:?}"),
                star_picture(stars),
                TextureOptions::NEAREST,
            );
            ui.data_mut(|d| d.insert_temp(key, (stars.to_vec(), tex.clone())));
            tex
        }
    };
    // A picture pixel is a whole number of the screen's, on its grid, so
    // the spots stay square and even.
    let ppp = ui.ctx().pixels_per_point();
    let side = STAR_PIXELS as f32 * ppp.round().max(1.0) / ppp;
    let (rect, resp) = ui.allocate_exact_size(vec2(side, side), Sense::hover());
    let snap = |v: f32| (v * ppp).round() / ppp;
    let rect = Rect::from_min_size(pos2(snap(rect.left()), snap(rect.top())), rect.size());
    ui.painter().image(
        tex.id(),
        rect,
        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
        Color32::WHITE,
    );
    ui.painter().rect_stroke(
        rect,
        0.0,
        egui::Stroke::new(1.0 / ppp, Color32::from_gray(80)),
        egui::StrokeKind::Outside,
    );
    let numbers: Vec<String> = stars.iter().map(|s| s.number.to_string()).collect();
    resp.on_hover_text(format!(
        "The stars this tracker follows, drawn at the places the satellite sends (pages 13 \
         and 27); it sends no camera picture and no brightness. The square is about 21° \
         wide.\nStar numbers: {}",
        numbers.join(", ")
    ));
}

/// Eutelsat 172B's attitude and orbit words.
fn aocs_rows(ui: &mut Ui, a: &decsat_engine::beacon::aocs::Aocs, id: VfoId) {
    ui.add_space(4.0);
    ui.label(RichText::new("Attitude and orbit").strong())
        .on_hover_text(
            "Words in the transfer frames, in the layout Eutelsat 172B sends, worked out by \
             RobVK8FOES (ccsds_decoding_tools); no public description exists. Attitude: the \
             body's turn from x along the velocity, y south and z to the Earth. Attitude \
             error: what the satellite reports itself. Sun azimuth: worked out from the Sun's \
             direction and the attitude, beside the one sent. Burn: the thrusters' state, and \
             the orbit's change against what the planned Δv gives.",
        );
    egui::Grid::new(("beacon_aocs", id))
        .num_columns(2)
        .show(ui, |ui| {
            for (label, text) in a.lines() {
                let head = match label {
                    "Star tracker A" => Some(0),
                    "Star tracker B" => Some(1),
                    _ => None,
                };
                let stars = head
                    .and_then(|k| Some((k, a.trackers[k].as_ref()?)))
                    .and_then(|(k, t)| Some((k, t.stars.as_ref()?)));
                if let Some((k, stars)) = stars {
                    star_view(ui, stars, ("star_view", id, k));
                    ui.vertical(|ui| {
                        ui.label(label);
                        ui.colored_label(GOOD, text);
                    });
                    ui.end_row();
                    continue;
                }
                ui.label(label);
                let burning = label == "Burn" && a.burning;
                ui.colored_label(if burning { WAIT } else { GOOD }, text);
                ui.end_row();
            }
        });
}

fn ccsds_rows(ui: &mut Ui, c: &decsat_engine::beacon::CcsdsView, rf_center: f64, id: VfoId) {
    let s = &c.stats;
    ui.add_space(4.0);
    ui.label(RichText::new("CCSDS transfer frames").strong());
    egui::Grid::new(("beacon_ccsds", id))
        .num_columns(2)
        .show(ui, |ui| {
            ui.label("Coding");
            match &c.format {
                Some(f) => ui.label(f),
                None if c.unknown => ui.colored_label(BAD, "no Reed–Solomon layout or CRC fits"),
                None => ui.colored_label(WAIT, "working out the codeblock layout…"),
            };
            ui.end_row();
            ui.label("Codeblocks");
            ui.colored_label(
                if s.failed == 0 { GOOD } else { WAIT },
                format!(
                    "{} · {} decoded · {} failed · {} symbols corrected",
                    s.blocks, s.decoded, s.failed, s.corrected
                ),
            );
            ui.end_row();
            if s.crc_ok + s.crc_bad > 0 {
                ui.label("Frame CRC");
                ui.label(format!("{} good · {} bad", s.crc_ok, s.crc_bad));
                ui.end_row();
            }
            if let Some(h) = &s.last {
                ui.label("Last frame");
                ui.label(format!(
                    "{} · spacecraft {} ({:03X}h) · VC {} · count {}",
                    h.kind(),
                    h.scid,
                    h.scid,
                    h.vcid,
                    h.vc_count
                ));
                ui.end_row();
                // Who the registry says has that identifier, in this band.
                ui.label("Spacecraft");
                let hint = "The spacecraft identifier looked up in the CCSDS registry (SANA,                             sanaregistry.org). A hint, not proof: identifiers are given out again                             in other bands and after a mission ends, and many commercial                             satellites never register theirs.";
                match decsat_engine::scid::describe(h.version, h.scid, Some(rf_center / 1e6)) {
                    Some(names) => ui.label(names).on_hover_text(hint),
                    None => ui
                        .weak(format!("{} is not in the CCSDS registry", h.scid))
                        .on_hover_text(hint),
                };
                ui.end_row();
            }
            // The command receiver's report, carried in every frame.
            if let Some(w) = s.ocf {
                ui.label("Command link");
                match s.clcw() {
                    Some(k) => ui
                        .colored_label(
                            if k.lockout || k.retransmit { WAIT } else { GOOD },
                            format!(
                                "{} · command VC {} · next frame {}",
                                k.text(),
                                k.vcid,
                                k.report
                            ),
                        )
                        .on_hover_text(format!(
                            "The spacecraft's command receiver reporting back to the ground                              (the command link control word, {w:08X}h): whether it sees an                              uplink and is locked to its bits, and the number of the next                              command frame it expects. No bit lock is the usual state: nobody                              is sending it commands just now. The number going up, or bit lock                              coming and going, is the control station at work. Changed {}                              time(s) since the decoder started.",
                            s.ocf_changes
                        )),
                    None => ui.label(format!("{w:08X}h (not a link control word)")),
                };
                ui.end_row();
            }
            for ((scid, vcid), vc) in &s.channels {
                ui.label(format!("SC {scid} VC {vcid}"));
                ui.label(format!("{} frames ({} idle)", vc.frames, vc.idle));
                ui.end_row();
            }
            if s.lost > 0 {
                ui.label("Missing");
                ui.colored_label(WAIT, format!("{} frames by the master count", s.lost));
                ui.end_row();
            }
        });
}

/// A byte's colour in the map: dim grey for words that have never changed,
/// a ramp (blue → green → yellow) by value for those that do.
fn cell_colour(value: u8, changes: u16) -> [u8; 4] {
    if changes == 0 {
        let g = 28 + value / 4;
        return [g, g, g + 6, 255];
    }
    let t = f32::from(value) / 255.0;
    let (r, g, b) = if t < 0.5 {
        let u = t / 0.5;
        (30.0, 90.0 + 140.0 * u, 200.0 - 80.0 * u)
    } else {
        let u = (t - 0.5) / 0.5;
        (30.0 + 220.0 * u, 230.0, 120.0 - 100.0 * u)
    };
    [r as u8, g as u8, b as u8, 255]
}

/// The major frame: a row per minor frame (by the counter), a column per
/// byte; click a cell to plot that word.
fn frame_map(ui: &mut Ui, b: &BeaconView, id: VfoId) {
    let log = b.log.lock().unwrap_or_else(|e| e.into_inner());
    let rows = log.map.len();
    let cols = log.map.iter().map(|r| r.len()).max().unwrap_or(0);
    if rows == 0 || cols == 0 {
        return;
    }
    ui.add_space(6.0);
    ui.label(RichText::new("Major frame").strong())
        .on_hover_text(
            "Each row a minor frame (by its counter), each column a byte. Grey: never changed \
         since the decoder started; coloured by value: changing. Click a cell to plot it.",
        );
    // The texture, rebuilt when the log has moved on.
    let key = egui::Id::new(("beacon_map", id));
    let cached: Option<MapTexture> = ui.data(|d| d.get_temp(key));
    let tex = match cached {
        Some(t) if t.revision == log.revision && t.rows == rows && t.cols == cols => t.tex,
        _ => {
            let mut rgba = Vec::with_capacity(rows * cols * 4);
            for r in 0..rows {
                for c in 0..cols {
                    let v = log.map[r].get(c).copied();
                    let ch = log.changed[r].get(c).copied().unwrap_or(0);
                    rgba.extend(match v {
                        Some(v) => cell_colour(v, ch),
                        None => [10, 10, 12, 255],
                    });
                }
            }
            let img = ColorImage::from_rgba_unmultiplied([cols, rows], &rgba);
            let tex =
                ui.ctx()
                    .load_texture(format!("beacon_map_{id:?}"), img, TextureOptions::NEAREST);
            ui.data_mut(|d| {
                d.insert_temp(
                    key,
                    MapTexture {
                        revision: log.revision,
                        tex: tex.clone(),
                        rows,
                        cols,
                    },
                )
            });
            tex
        }
    };
    let width = ui.available_width();
    let cell_h = (180.0 / rows as f32).clamp(2.0, 10.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(width, cell_h * rows as f32), Sense::click());
    ui.painter().image(
        tex.id(),
        rect,
        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
        Color32::WHITE,
    );
    let pick_key = egui::Id::new(("beacon_pick", id));
    // Rust note: egui's memory is keyed by type as well as id — the pick is
    // stored as an `Option<Pick>` (so Close can store `None`), and must be
    // read back as one: read as a plain `Pick` it is never found, and the
    // plot lasted only the frame of the click.
    let mut pick: Option<Pick> = ui.data(|d| d.get_temp::<Option<Pick>>(pick_key)).flatten();
    let cell = |p: egui::Pos2| {
        let c = ((p.x - rect.left()) / rect.width() * cols as f32) as usize;
        let r = ((p.y - rect.top()) / rect.height() * rows as f32) as usize;
        (r.min(rows - 1), c.min(cols - 1))
    };
    if let Some(p) = resp.hover_pos() {
        let (r, c) = cell(p);
        let v = log.map[r].get(c).copied();
        let ch = log.changed[r].get(c).copied().unwrap_or(0);
        let st = log
            .stats
            .get(r)
            .and_then(|s| s.get(c))
            .copied()
            .unwrap_or_default();
        // The bytes from here on in each of the longer types.
        let readings: Vec<String> = WordType::ALL
            .iter()
            .filter(|w| w.bytes() > 1)
            .filter_map(|w| {
                let v = w.read(&log.map[r], c, false)?;
                Some(format!("{}: {}", w.name(), number(*w, v)))
            })
            .collect();
        let text = match v {
            Some(v) => format!(
                "minor frame {r}, byte {c}: {v:02X}h = {v} = {v:08b}b\n{} · changed {ch}× · \
                 range {:02X}–{:02X}h · largest step {} · bits changing {:08b}\nfrom here on · {}",
                st.kind(ch).name(),
                st.lo,
                st.hi,
                st.max_step,
                st.bits,
                readings.join(" · ")
            ),
            None => format!("minor frame {r}, byte {c}: not seen yet"),
        };
        resp.clone().on_hover_text_at_pointer(text);
        if resp.clicked() {
            pick = Some(Pick {
                row: r,
                byte: c,
                read: pick.map_or(WordType::Bits8, |p| p.read),
                all: pick.is_some_and(|p| p.all),
                signed: pick.is_some_and(|p| p.signed),
            });
            ui.data_mut(|d| d.insert_temp(pick_key, pick));
        }
    }
    // The pick, outlined.
    if let Some(p) = pick.filter(|p| p.row < rows && p.byte < cols) {
        let w = rect.width() / cols as f32;
        let x = rect.left() + p.byte as f32 * w;
        let y = rect.top() + p.row as f32 * cell_h;
        let span = p.read.bytes().min(cols - p.byte) as f32;
        ui.painter().rect_stroke(
            Rect::from_min_size(pos2(x - 1.0, y - 1.0), vec2(w * span + 2.0, cell_h + 2.0)),
            0.0,
            egui::Stroke::new(1.5, Color32::WHITE),
            egui::StrokeKind::Outside,
        );
    }
    let picked = pick.filter(|p| p.row < rows && p.byte < cols);
    drop(log);
    if let Some(p) = picked {
        word_plot(ui, b, p, rows, id);
    }
    pinned_plots(ui, b, rows, id);
}

impl Pick {
    /// "Byte 200–201 (16 bits), every minor frame".
    fn title(&self) -> String {
        let bytes = match self.read.bytes() {
            1 => format!("Byte {}", self.byte),
            n => format!(
                "Bytes {}–{} ({})",
                self.byte,
                self.byte + n - 1,
                self.read.name()
            ),
        };
        let signed = if self.signed && self.read.is_whole() {
            ", signed"
        } else {
            ""
        };
        if self.all {
            format!("{bytes}{signed}, every minor frame")
        } else {
            format!("{bytes}{signed}, minor frame {}", self.row)
        }
    }

    /// As kept in the prefs: "200,1,*,1" (byte, its type's place in
    /// [`WordType::ALL`], every minor frame, signed) or "43,0,7,0" (minor
    /// frame 7). Types 0 and 1 are 8 and 16 bits, as before there were
    /// others.
    fn key(&self) -> String {
        format!(
            "{},{},{},{}",
            self.byte,
            WordType::ALL
                .iter()
                .position(|w| *w == self.read)
                .unwrap_or(0),
            if self.all {
                "*".to_string()
            } else {
                self.row.to_string()
            },
            u8::from(self.signed)
        )
    }

    fn parse(s: &str) -> Option<Pick> {
        let mut it = s.split(',');
        let byte = it.next()?.trim().parse().ok()?;
        let read = it.next()?.trim().parse::<usize>().ok()?;
        let row = it.next()?.trim();
        Some(Pick {
            byte,
            read: *WordType::ALL.get(read)?,
            all: row == "*",
            row: row.parse().unwrap_or(0),
            signed: it.next().is_some_and(|x| x.trim() == "1"),
        })
    }

    /// The word in a frame's bytes.
    fn value(&self, bytes: &[u8]) -> Option<f64> {
        self.read.read(bytes, self.byte, self.signed)
    }
}

/// A reading as text: whole numbers in full, floats to seven figures.
fn number(read: WordType, v: f64) -> String {
    if read.is_whole() || v == 0.0 {
        format!("{v:.0}")
    } else if (1e-3..1e7).contains(&v.abs()) {
        let whole = v.abs().log10().floor() as i32 + 1;
        format!("{v:.*}", (7 - whole).clamp(0, 9) as usize)
    } else {
        format!("{v:.6e}")
    }
}

/// Pinned plots: kept in the prefs, read once.
static PINS: std::sync::Mutex<Option<Vec<Pick>>> = std::sync::Mutex::new(None);

fn pins() -> Vec<Pick> {
    let mut p = PINS.lock().unwrap_or_else(|e| e.into_inner());
    p.get_or_insert_with(|| {
        crate::prefs::beacon_pins()
            .split(';')
            .filter_map(Pick::parse)
            .collect()
    })
    .clone()
}

fn set_pins(list: Vec<Pick>) {
    let text: Vec<String> = list.iter().map(Pick::key).collect();
    crate::prefs::set_beacon_pins(&text.join(";"));
    *PINS.lock().unwrap_or_else(|e| e.into_inner()) = Some(list);
}

/// A word's samples against time (minutes): one series for a minor frame,
/// one a minor frame (by its counter) for every minor frame.
fn series(b: &BeaconView, p: Pick, rows: usize) -> Vec<(usize, Vec<[f64; 2]>)> {
    let log: std::sync::MutexGuard<'_, BeaconLog> = b.log.lock().unwrap_or_else(|e| e.into_inner());
    let lines = if p.all || rows == 1 { rows.max(1) } else { 1 };
    let mut out: Vec<(usize, Vec<[f64; 2]>)> = (0..lines)
        .map(|r| (if lines == 1 { p.row } else { r }, Vec::new()))
        .collect();
    for f in log.frames.iter().filter(|f| f.good) {
        let Some(v) = p.value(&f.bytes) else {
            continue;
        };
        // Numbered by the counter as it stands now (frames logged before
        // its wrap was seen may carry an older reading).
        let index = b
            .counter
            .map_or(f.index, |c| c.index(&f.bytes))
            .map(|i| i as usize);
        let slot = if rows == 1 {
            Some(0)
        } else if p.all {
            index.filter(|&i| i < lines)
        } else {
            (index == Some(p.row)).then_some(0)
        };
        if let Some(s) = slot {
            out[s].1.push([f.t_s / 60.0, v]);
        }
    }
    out.retain(|(_, pts)| !pts.is_empty());
    out
}

/// A line's colour: one hue a minor frame, round the wheel.
fn row_colour(row: usize, rows: usize) -> Color32 {
    let h = row as f32 / rows.max(1) as f32;
    egui::ecolor::Hsva::new(h, 0.65, 0.95, 1.0).into()
}

/// Draw a word's series.
fn draw(ui: &mut Ui, lines: Vec<(usize, Vec<[f64; 2]>)>, rows: usize, plot_id: egui::Id) {
    if lines.iter().map(|(_, p)| p.len()).sum::<usize>() < 2 {
        ui.label(RichText::new("waiting for more frames…").weak());
        return;
    }
    let single = lines.len() == 1;
    Plot::new(plot_id)
        .height(if single { 110.0 } else { 160.0 })
        .x_axis_label("minutes")
        .allow_drag(false)
        .allow_zoom(false)
        .allow_scroll(false)
        .show(ui, |pl| {
            for (r, pts) in lines {
                let colour = if single {
                    Color32::from_rgb(240, 200, 80)
                } else {
                    row_colour(r, rows)
                };
                pl.line(Line::new(format!("minor frame {r}"), PlotPoints::from(pts)).color(colour));
            }
        });
}

/// The word picked in the map: its plot, with switches for 16 bits and
/// every minor frame, and a pin to keep it.
fn word_plot(ui: &mut Ui, b: &BeaconView, mut p: Pick, rows: usize, id: VfoId) {
    let pick_key = egui::Id::new(("beacon_pick", id));
    let lines = series(b, p, rows);
    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(p.title()).strong());
        let was = p.read;
        egui::ComboBox::from_id_salt(("beacon_word_type", id))
            .selected_text(p.read.name())
            .show_ui(ui, |ui| {
                for w in WordType::ALL {
                    ui.selectable_value(&mut p.read, w, w.name());
                }
            })
            .response
            .on_hover_text(
                "How the byte and those after it are read, most significant first. 1750A: the \
                 floating point of MIL-STD-1750A, which many flight computers use.",
            );
        let mut changed = p.read != was;
        if rows > 1 {
            changed |= ui
                .checkbox(&mut p.all, "every minor frame")
                .on_hover_text(
                    "Plot this byte in every minor frame, a line each (coloured by the \
                     counter): a byte that carries a different word in each minor frame \
                     shows all of them",
                )
                .changed();
        }
        if p.read.is_whole() {
            changed |= ui
                .checkbox(&mut p.signed, "signed")
                .on_hover_text(
                    "Read as two's complement: a word that crosses zero (FFh → 00h) stays one \
                     line instead of jumping across the plot",
                )
                .changed();
        }
        if changed {
            ui.data_mut(|d| d.insert_temp(pick_key, Some(p)));
        }
        if !p.all
            && let Some(last) = lines.first().and_then(|(_, pts)| pts.last())
        {
            // The bytes themselves, from the map (the row's latest frame).
            let raw: Vec<u8> = {
                let log = b.log.lock().unwrap_or_else(|e| e.into_inner());
                log.map
                    .get(p.row)
                    .and_then(|r| r.get(p.byte..p.byte + p.read.bytes()))
                    .map_or(Vec::new(), <[u8]>::to_vec)
            };
            let hex: String = raw.iter().map(|b| format!("{b:02X}")).collect();
            let mut text = format!("{hex}h = {}", number(p.read, last[1]));
            if let [one] = raw[..] {
                text += &format!(" = {one:08b}b");
            }
            ui.label(RichText::new(text).monospace());
        }
        let mut list = pins();
        if !list.contains(&p)
            && ui
                .small_button("Pin")
                .on_hover_text("Keep this plot under the map (remembered for next time)")
                .clicked()
        {
            list.push(p);
            set_pins(list);
        }
        if ui
            .small_button("Close")
            .on_hover_text("Close the plot")
            .clicked()
        {
            ui.data_mut(|d| d.insert_temp::<Option<Pick>>(pick_key, None));
        }
    });
    draw(ui, lines, rows, egui::Id::new(("beacon_word", id)));
}

/// The pinned plots, each with its Unpin.
fn pinned_plots(ui: &mut Ui, b: &BeaconView, rows: usize, id: VfoId) {
    let list = pins();
    if list.is_empty() {
        return;
    }
    ui.add_space(6.0);
    ui.label(RichText::new("Pinned").strong())
        .on_hover_text("Plots kept from the map (Pin on a picked word); remembered between runs");
    let mut unpin = None;
    for (k, p) in list.iter().enumerate() {
        ui.horizontal(|ui| {
            ui.label(p.title());
            if ui
                .small_button("Unpin")
                .on_hover_text("Remove this plot")
                .clicked()
            {
                unpin = Some(k);
            }
        });
        draw(
            ui,
            series(b, *p, rows),
            rows,
            egui::Id::new(("beacon_pin", id, k)),
        );
    }
    if let Some(k) = unpin {
        let mut list = list;
        list.remove(k);
        set_pins(list);
    }
}

/// The latest good frame, 16 bytes a row: the sync word (or the transfer
/// frame's header), the counter and the bytes that changed since the last
/// frame of its place in the major frame picked out.
fn latest_frame(ui: &mut Ui, b: &BeaconView, id: VfoId) {
    let (bytes, index, before) = {
        let log = b.log.lock().unwrap_or_else(|e| e.into_inner());
        let mut good = log.frames.iter().rev().filter(|f| f.good);
        let Some(f) = good.next() else {
            return;
        };
        // Rust note: `find` goes on from where `next` left the iterator.
        let before = good.find(|p| p.index == f.index && p.bytes.len() == f.bytes.len());
        (f.bytes.clone(), f.index, before.map(|p| p.bytes.clone()))
    };
    // A transfer frame is logged without its marker: its primary header
    // (6 bytes, CCSDS 132.0-B §4.1.2) is picked out instead.
    let sync = if b.ccsds.is_some() {
        6
    } else {
        b.framing
            .as_ref()
            .map_or(0, |f| usize::from(f.word_len) / 8)
    };
    let counter = b.counter.map(|c| c.byte);
    egui::CollapsingHeader::new(match index {
        Some(i) => format!("Latest frame (minor frame {i}) · {} bytes", bytes.len()),
        None => format!("Latest frame · {} bytes", bytes.len()),
    })
    .id_salt(("beacon_latest", id))
    .show(ui, |ui| {
        egui::ScrollArea::vertical()
            .id_salt(("beacon_latest_scroll", id))
            .max_height(260.0)
            .show(ui, |ui| {
                for (row, chunk) in bytes.chunks(16).enumerate() {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        ui.label(
                            RichText::new(format!("{:4}", row * 16))
                                .monospace()
                                .small()
                                .weak(),
                        );
                        for (k, v) in chunk.iter().enumerate() {
                            let i = row * 16 + k;
                            let text = RichText::new(format!("{v:02X}")).monospace().small();
                            let text = if i < sync {
                                text.color(Color32::from_rgb(140, 185, 255))
                            } else if Some(i) == counter {
                                text.color(WAIT)
                            } else if before.as_ref().is_some_and(|b| b[i] != *v) {
                                text.color(GOOD)
                            } else {
                                text
                            };
                            ui.label(text);
                        }
                    });
                }
            });
    });
}

/// Re-centre requests from the card's button (the VFOs whose tone should
/// take their level now as its 600 Hz point), taken by [`ToneDriver`].
static RECENTRE: std::sync::Mutex<Vec<VfoId>> = std::sync::Mutex::new(Vec::new());

pub fn recentre_tone(id: VfoId) {
    RECENTRE.lock().unwrap_or_else(|e| e.into_inner()).push(id);
}

/// The pointing tone: the first enabled beacon VFO with it switched on
/// sounds; its pitch rises two semitones a dB (an octave per 6 dB) from
/// 600 Hz at its reference level, the C/N0 when it was switched on.
#[derive(Default)]
pub struct ToneDriver {
    tone: Option<decsat_audio::tone::Tone>,
    /// The VFO sounding and its reference C/N0, dB-Hz.
    reference: Option<(VfoId, f32)>,
    /// Opening the sound device failed: not retried until the tone is
    /// switched off and on.
    failed: bool,
}

impl ToneDriver {
    /// A frame's worth: follow the VFOs' switches and levels.
    pub fn tick(
        &mut self,
        vfos: &[crate::band_view::UiVfo],
        statuses: &std::collections::BTreeMap<VfoId, decsat_engine::VfoStatus>,
    ) {
        let on = vfos.iter().find(|v| {
            v.settings.enabled
                && v.settings.pointing_tone
                && v.settings.decoder == decsat_engine::DecoderKind::Beacon
        });
        let Some(v) = on else {
            self.tone = None;
            self.reference = None;
            self.failed = false;
            return;
        };
        let carrier = statuses
            .get(&v.id)
            .and_then(|s| s.beacon.as_ref())
            .and_then(|b| b.carrier);
        let recentre = {
            let mut r = RECENTRE.lock().unwrap_or_else(|e| e.into_inner());
            let hit = r.contains(&v.id);
            r.clear();
            hit
        };
        // A device change (or none open yet): open the output.
        let stale = self
            .tone
            .as_ref()
            .is_some_and(|t| t.opened_at != decsat_audio::output_changes());
        if (self.tone.is_none() || stale) && !self.failed {
            self.tone = None;
            match decsat_audio::tone::Tone::start() {
                Ok(t) => self.tone = Some(t),
                Err(_) => self.failed = true,
            }
        }
        let Some(tone) = &self.tone else {
            return;
        };
        let Some(c) = carrier.filter(|c| c.locked) else {
            tone.set(None);
            return;
        };
        let level = c.cn0_fast_dbhz;
        if recentre || self.reference.is_none_or(|(id, _)| id != v.id) {
            self.reference = Some((v.id, level));
        }
        let reference = self.reference.map_or(level, |(_, r)| r);
        let pitch = 600.0 * 2f32.powf((level - reference) / 6.0);
        tone.set(Some(pitch.clamp(150.0, 4000.0)));
    }
}

#[cfg(test)]
mod word_tests {
    use super::*;

    #[test]
    fn a_star_is_drawn_where_it_is_seen() {
        let star = |x, y| Star { number: 1, x, y };
        // Right of the middle and above it; one outside the view.
        let img = star_picture(&[star(0.0925, -0.0925), star(0.5, 0.5)]);
        let at = |x: usize, y: usize| img.pixels[y * STAR_PIXELS + x].r();
        assert!(at(48, 16) > 150 && at(47, 15) > 150, "{}", at(48, 16));
        let lit = img.pixels.iter().filter(|p| p.r() > 60).count();
        assert!((4..=12).contains(&lit), "{lit} pixels lit");
    }

    #[test]
    fn pins_from_before_the_float_types_still_read() {
        let p = Pick::parse("200,1,*,1").expect("16 bits");
        assert_eq!((p.byte, p.read), (200, WordType::Bits16));
        assert!(p.all && p.signed);
        assert_eq!(p.key(), "200,1,*,1");
        let p = Pick::parse("146,3,2,0").expect("1750A");
        assert_eq!((p.read, p.row), (WordType::Float1750, 2));
        assert_eq!(Pick::parse(&p.key()), Some(p));
        assert_eq!(Pick::parse("146,99,2,0"), None);
    }

    #[test]
    fn readings_as_text() {
        assert_eq!(number(WordType::Bits32, 4_294_967_295.0), "4294967295");
        assert_eq!(number(WordType::Float1750, 3.001_966), "3.001966");
        assert_eq!(number(WordType::Float1750, -7.292e-5), "-7.292000e-5");
        assert_eq!(number(WordType::Float64, 0.0), "0");
    }
}
