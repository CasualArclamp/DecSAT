// made by CasualArclamp
//! The side bar: the VFO list, and the selected VFO's settings and results.

use std::collections::BTreeMap;

use decsat_core::Modulation;
use decsat_engine::{
    CarrierState, ConstellationGuess, DecoderKind, FecStats, GseView, Identification, LockState,
    RateSource, SignalMode, TsView, Verdict, VfoId, VfoStatus,
};
use decsat_gse::{Source, Variant};
use eframe::egui::{self, Color32, CornerRadius, RichText, Sense, Ui, pos2, vec2};
use egui_plot::{Line, Plot, PlotPoints, Points, VLine};

use crate::band_view::{
    Action, UiVfo, badge, default_record_dir, paint_x, vfo_color, voice_active,
};
use crate::format;
use crate::player::{self, Player};

/// Constellations the generic PSK decoder can be told to use.
const PSK_CHOICES: [Modulation; 8] = [
    Modulation::Bpsk,
    Modulation::Qpsk,
    Modulation::Psk8,
    Modulation::Apsk16,
    Modulation::Apsk32,
    Modulation::Qam8,
    Modulation::Qam16,
    Modulation::Qam64,
];

/// Present RDS as station metadata instead of a long decoder debug message.
/// `st.message` is the existing demodulator summary; no decoder changes needed.
fn wfm_rds_panel(ui: &mut Ui, message: &str) {
    fn field<'a>(message: &'a str, key: &str, next: Option<&str>) -> Option<&'a str> {
        let start = message.find(key)? + key.len();
        let remainder = &message[start..];
        let value = match next.and_then(|marker| remainder.find(marker)) {
            Some(end) => &remainder[..end],
            None => remainder,
        };
        Some(value.trim())
    }
    let pi = field(message, "PI=", Some(" PTY="));
    let pty = field(message, "PTY=", Some(" PS="));
    let ps = field(message, "PS=", Some(" RT="));
    let raw_rt = field(message, "RT=", Some(" ("));
    let groups = message
        .rsplit_once('(')
        .and_then(|(_, tail)| tail.strip_suffix(" groups)"))
        .and_then(|count| count.trim().parse::<u64>().ok());
    let station = ps
        .filter(|name| !name.is_empty())
        .unwrap_or("Waiting for station name…");
    let radio_text = raw_rt
        .filter(|text| !text.is_empty())
        .unwrap_or("Waiting for RadioText…");

    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(RichText::new("FM Stereo · RDS").strong().size(15.0));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let Some(groups) = groups {
                    ui.label(RichText::new(format!("{groups} groups")).small().weak());
                }
            });
        });
        ui.separator();
        ui.label(RichText::new("STATION NAME · PS").small().weak());
        ui.label(RichText::new(station).size(21.0).strong());
        ui.add_space(5.0);
        ui.columns(2, |columns| {
            columns[0].label(RichText::new("PROGRAMME ID · PI").small().weak());
            columns[0].label(pi.unwrap_or("—"));
            columns[1].label(RichText::new("PROGRAMME TYPE · PTY").small().weak());
            columns[1].label(pty.unwrap_or("—"));
        });
        ui.add_space(6.0);
        ui.separator();
        ui.label(RichText::new("RADIOTEXT · RT").small().weak());
        ui.add(egui::Label::new(RichText::new(radio_text).size(14.0)).wrap());
    });
}

pub struct SideInput<'a> {
    pub vfos: &'a [UiVfo],
    pub statuses: &'a BTreeMap<VfoId, VfoStatus>,
    pub selected: Option<VfoId>,
    pub rf_center: f64,
    /// The full span, Hz.
    pub span: f64,
    /// A live radio is the source, which "Tune to it" can retune.
    pub can_retune: bool,
    /// Visible span centre, where "New VFO" drops one.
    pub view_center: f64,
    pub view_width: f64,
    pub next_name: String,
    pub have_source: bool,
    /// What carriers are known to be (the modem's type), by RF.
    pub caps: &'a crate::carrier_caps::CarrierCaps,
    /// "Auto play in DecSAT player" is ticked.
    pub autoplay: bool,
}

pub fn show(ui: &mut Ui, inp: &SideInput, new_decoder: &mut DecoderKind) -> Vec<Action> {
    let mut actions = Vec::new();
    time_plans(ui, inp);

    ui.horizontal(|ui| {
        ui.heading("VFOs");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let b = ui.add_enabled(inp.have_source, egui::Button::new("+ New VFO"));
            if b.on_hover_text("Drop a VFO in the middle of the view. You can also drag across the waterfall, double-click it, or click a detected carrier's bracket.").clicked() {
                let mut s = decsat_engine::VfoSettings::new(
                    inp.next_name.clone(),
                    inp.view_center,
                    inp.view_width / 25.0,
                    *new_decoder,
                );
                s.record_dir = default_record_dir();
                actions.push(Action::Create(s));
            }
        });
    });
    ui.horizontal_wrapped(|ui| {
        ui.label("New VFOs run");
        // SCPC or TDMA first, then a decoder of that kind.
        let mut mode = SignalMode::of(*new_decoder);
        if mode_switch(ui, "new_mode", &mut mode) && !new_decoder.fits(mode) {
            *new_decoder = mode.default_decoder();
        }
        decoder_menu(ui, "new_decoder", new_decoder, mode);
        if new_decoder.is_cdm() {
            cdm_model_menu(ui, "new_cdm_model", new_decoder);
        }
    });
    ui.add_space(4.0);

    if inp.vfos.is_empty() {
        ui.label(
            RichText::new("No VFOs yet. Drag across the waterfall to draw one, or click a green carrier bracket to claim it.")
                .weak(),
        );
    }

    // ---- the list
    for v in inp.vfos {
        let sel = Some(v.id) == inp.selected;
        let st = inp.statuses.get(&v.id);
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::click());
        let speaking = v.settings.enabled && voice_active(st);
        let bg = if speaking {
            Color32::from_rgba_unmultiplied(90, 235, 120, 40)
        } else if sel {
            ui.visuals().selection.bg_fill.gamma_multiply(0.5)
        } else if resp.hovered() {
            ui.visuals().widgets.hovered.weak_bg_fill
        } else {
            Color32::TRANSPARENT
        };
        ui.painter().rect_filled(rect, CornerRadius::same(3), bg);
        let sw = egui::Rect::from_min_size(rect.min + vec2(4.0, 6.0), vec2(12.0, 12.0));
        ui.painter()
            .rect_filled(sw, CornerRadius::same(2), vfo_color(v.id));
        let load = st.map(|s| s.load).unwrap_or(0.0);
        let text = format!(
            "{}{}  {}  {}",
            if speaking { "🔊 " } else { "" },
            v.settings.name,
            crate::band_view::short(&v.settings, st),
            badge(&v.settings, st)
        );
        let text_rect = ui.painter().text(
            rect.min + vec2(22.0, 12.0),
            egui::Align2::LEFT_CENTER,
            text,
            egui::FontId::proportional(13.0),
            ui.visuals().text_color(),
        );
        // The modem's type, as found (or known for the carrier), after it —
        // where there is room before the CPU reading.
        let mut model_rect = None;
        let model = crate::carrier_caps::vfo_model(
            &v.settings,
            st,
            inp.caps,
            inp.rf_center + v.settings.offset_hz,
        );
        if let Some(tag) = model.and_then(crate::carrier_caps::model_tag) {
            let g = ui.painter().layout_no_wrap(
                tag.to_string(),
                egui::FontId::proportional(10.5),
                Color32::BLACK,
            );
            let r = egui::Rect::from_min_size(
                pos2(text_rect.right() + 8.0, rect.center().y - 7.5),
                vec2(g.size().x + 10.0, 15.0),
            );
            if r.right() < rect.right() - 90.0 {
                ui.painter()
                    .rect_filled(r, CornerRadius::same(3), crate::carrier_caps::MODEM);
                ui.painter().galley(
                    r.left_top() + vec2(5.0, (15.0 - g.size().y) / 2.0),
                    g,
                    Color32::BLACK,
                );
                model_rect = Some(r);
            }
        }
        let load_col = if load > 0.9 {
            Color32::from_rgb(255, 90, 90)
        } else if load > 0.5 {
            Color32::from_rgb(255, 190, 80)
        } else {
            ui.visuals().weak_text_color()
        };
        // ✕ at the far right deletes the VFO.
        let x_rect =
            egui::Rect::from_center_size(rect.right_center() - vec2(12.0, 0.0), vec2(20.0, 20.0));
        let over_x = resp.hover_pos().is_some_and(|p| x_rect.contains(p));
        if over_x {
            ui.painter().rect_filled(
                x_rect,
                CornerRadius::same(3),
                Color32::from_rgb(170, 50, 50),
            );
        }
        paint_x(
            ui.painter(),
            x_rect.center(),
            4.0,
            if over_x {
                Color32::WHITE
            } else {
                ui.visuals().weak_text_color()
            },
        );
        ui.painter().text(
            x_rect.left_center() - vec2(6.0, 0.0),
            egui::Align2::RIGHT_CENTER,
            format!("CPU {:.0}%", load * 100.0),
            egui::FontId::monospace(11.0),
            load_col,
        );
        if resp.clicked() {
            if resp
                .interact_pointer_pos()
                .is_some_and(|p| x_rect.contains(p))
            {
                actions.push(Action::Remove(v.id));
            } else {
                actions.push(Action::Select(Some(v.id)));
            }
        }
        if over_x {
            resp.on_hover_text("Delete this VFO");
        } else if let Some(r) = model_rect
            && resp.hover_pos().is_some_and(|p| r.contains(p))
        {
            resp.on_hover_text(
                "The modem, as its decoder found it once its code locked (the CDM model \
                 from what its data carry), or as kept for this carrier",
            );
        }
    }

    // ---- the selected VFO
    let Some(v) = inp
        .selected
        .and_then(|id| inp.vfos.iter().find(|v| v.id == id))
    else {
        return actions;
    };
    let st = inp.statuses.get(&v.id).cloned().unwrap_or_default();
    ui.separator();
    // A multistream carrier's stream picked for the TS card.
    let mut ts_pick = None;
    // The RF scale only means something once the radio's tuning or a
    // file's centre is known; at 0 Hz it is baseband.
    let vfo_rf = (inp.rf_center.abs() > 1e6).then_some(inp.rf_center + v.settings.offset_hz);
    if matches!(
        v.settings.decoder,
        DecoderKind::Dvbs2Ip | DecoderKind::Dvbs2Ts | DecoderKind::DvbsTs | DecoderKind::Ns4
    ) {
        ts_pick = dvb_card(ui, v.settings.decoder, &st, vfo_rf);
    } else if v.settings.decoder == DecoderKind::Aero {
        aero_card(ui, &st, vfo_rf, v.id);
    } else if v.settings.decoder == DecoderKind::Gmr2 {
        gmr2_card(ui, &st, vfo_rf);
    } else if v.settings.decoder == DecoderKind::Stdc {
        stdc_card(ui, &st, vfo_rf);
    } else {
        // Every other mode: the same header, with what it has to show.
        mode_card(ui, v, &st, vfo_rf);
    }
    ui.add_space(6.0);

    let mut s = v.settings.clone();
    if let Some(isi) = ts_pick {
        s.ts_isi = Some(isi);
    }
    egui::Grid::new("vfo_settings")
        .num_columns(2)
        .spacing([8.0, 4.0])
        .show(ui, |ui| {
            ui.label("Name");
            ui.text_edit_singleline(&mut s.name);
            ui.end_row();

            ui.label("Signal");
            if mode_switch(ui, "vfo_mode", &mut s.signal) && !s.decoder.fits(s.signal) {
                s.decoder = s.signal.default_decoder();
            }
            ui.end_row();

            ui.label("Decoder");
            decoder_menu(ui, "vfo_decoder", &mut s.decoder, s.signal);
            ui.end_row();
            if s.decoder.is_cdm() {
                ui.label("CDM model");
                ui.horizontal(|ui| {
                    cdm_model_menu(ui, "vfo_cdm_model", &mut s.decoder);
                    if s.decoder == DecoderKind::CdmAuto {
                        let found = match (st.cdm_model, st.chain) {
                            (Some(m), _) => format!("found: {}", m.cdm_model()),
                            (None, _) if st.carrier.is_none() => "identifying…".into(),
                            (None, _) => "finding its type…".into(),
                        };
                        ui.label(RichText::new(found).small().weak()).on_hover_text(
                            "Picked from Identify's first look (TPC 2964's unique word; on \
                             QPSK that may be DVB-S, DVB-S for 6 s — found, the VFO moves to \
                             the DVB-S decoder; else a K = 7 code; the next tried if one does \
                             not lock in 10 s); the \
                             model from what its data carry: D&I++ or E1 timeslots a \
                             CDM-600L's voice, timeslots in HDLC packets a CDM-570L trunk, \
                             other TPC data a CDM-570L's, the K = 7 code a CDM-570L Viterbi \
                             (the radar carriers)",
                        );
                    }
                });
                ui.end_row();
            }

            ui.label("Centre");
            ui.horizontal(|ui| {
                let mut abs_mhz = (inp.rf_center + s.offset_hz) / 1e6;
                if ui
                    .add(
                        egui::DragValue::new(&mut abs_mhz)
                            .speed(0.001)
                            .max_decimals(6)
                            .suffix(" MHz"),
                    )
                    .changed()
                {
                    s.offset_hz = abs_mhz * 1e6 - inp.rf_center;
                }
                // Retuned away from: idle until the radio comes back.
                if st.out_of_span {
                    ui.label(
                        RichText::new("out of the span")
                            .color(Color32::from_rgb(255, 190, 80)),
                    );
                    if inp.can_retune
                        && ui
                            .small_button("Tune to it")
                            .on_hover_text(
                                "Retune the radio just far enough to bring this VFO back \
                                 into the span, a tenth of it in from the edge",
                            )
                            .clicked()
                    {
                        // Where it lands: on its side of the centre, its band
                        // a tenth of the span in from the edge (or the centre,
                        // for a VFO too wide for that).
                        let room = (inp.span / 2.0 - s.bandwidth_hz / 2.0 - 0.1 * inp.span)
                            .max(0.0);
                        let to = s.offset_hz.signum() * room;
                        actions.push(Action::Retune(s.offset_hz - to));
                    }
                }
            });
            ui.end_row();

            ui.label("Bandwidth");
            let mut bw_k = s.bandwidth_hz / 1e3;
            if ui
                .add(
                    egui::DragValue::new(&mut bw_k)
                        .speed(1.0)
                        .range(1.0..=100_000.0)
                        .max_decimals(1)
                        .suffix(" kHz"),
                )
                .changed()
            {
                s.bandwidth_hz = bw_k * 1e3;
            }
            ui.end_row();

            if s.decoder == DecoderKind::PskSymbols {
                ui.label("Constellation");
                let txt = s
                    .psk_modulation
                    .map_or("auto (from Identify)", |m| m.name());
                egui::ComboBox::from_id_salt("psk_modulation")
                    .selected_text(txt)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut s.psk_modulation, None, "auto (from Identify)");
                        for m in PSK_CHOICES {
                            ui.selectable_value(&mut s.psk_modulation, Some(m), m.name());
                        }
                    });
                ui.end_row();

                // How the .bin numbers the points.
                ui.label("Numbering");
                egui::ComboBox::from_id_salt("psk_labels")
                    .selected_text(s.symbol_labels.name())
                    .show_ui(ui, |ui| {
                        for l in decsat_engine::psk::SymbolLabels::ALL {
                            ui.selectable_value(&mut s.symbol_labels, l, l.name());
                        }
                    })
                    .response
                    .on_hover_text(
                        "The byte written for each symbol: the standard label (DVB-S2's or the modem manual's mapping), its position (round the circle for PSK, column and row for square QAM), or the Gray code of the position (per axis for QAM). APSK and 8QAM keep their labels.",
                    );
                ui.end_row();

                ui.label("Output");
                ui.checkbox(&mut s.psk_bits, "bits instead of symbols")
                    .on_hover_text(
                        "Write each symbol's bits, log2 M of them (BPSK 1, QPSK 2, 8PSK 3, \
                         16QAM 4...), from its label under the numbering above, MSB first and \
                         packed into bytes, rather than one byte a symbol. Taken when a \
                         recording starts; the file name ends -bits.",
                    );
                ui.end_row();

                // Symbols go to a file only while this is on; until then the
                // decoder just shows the locked constellation.
                ui.label("Symbols");
                ui.horizontal(|ui| {
                    let (label, tip) = if s.record {
                        ("⏹ Stop", "Close the .bin file")
                    } else {
                        (
                            "● Record",
                            "Write the hard-decided symbols to a .bin file, one byte each",
                        )
                    };
                    let b = egui::Button::new(label).selected(s.record);
                    if ui.add(b).on_hover_text(tip).clicked() {
                        s.record = !s.record;
                    }
                    if s.record && !st.recording_active {
                        ui.label(RichText::new("starts once locked").weak().small());
                    }
                });
                ui.end_row();

                ui.label("Text");
                ui.checkbox(&mut s.find_text, "look for text in the bits")
                    .on_hover_text(
                        "Search the decided bits for readable strings under every \
                         phase rotation, mirror image, bit order, byte alignment and \
                         differential decoding at once",
                    );
                ui.end_row();
            }

            if s.decoder == DecoderKind::Tdma {
                ui.label("Constellation");
                let txt = s.psk_modulation.map_or("auto (from the bursts)", |m| m.name());
                egui::ComboBox::from_id_salt("tdma_modulation")
                    .selected_text(txt)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut s.psk_modulation, None, "auto (from the bursts)");
                        for m in [Modulation::Bpsk, Modulation::Qpsk, Modulation::Psk8] {
                            ui.selectable_value(&mut s.psk_modulation, Some(m), m.name());
                        }
                    });
                ui.end_row();

                ui.label("Bursts");
                ui.horizontal(|ui| {
                    let (label, tip) = if s.record {
                        ("⏹ Stop", "Close the .bursts file")
                    } else {
                        (
                            "● Record",
                            "Write every burst's data symbols to a .bursts file (and a line \
                             per burst to a .csv): the symbols between the layout's known \
                             ones once it is read, all of them before",
                        )
                    };
                    let b = egui::Button::new(label).selected(s.record);
                    if ui.add(b).on_hover_text(tip).clicked() {
                        s.record = !s.record;
                    }
                });
                ui.end_row();
            }

            if s.decoder == DecoderKind::ReturnPool {
                ui.label("Bursts");
                ui.horizontal(|ui| {
                    let (label, tip) = if s.record {
                        ("⏹ Stop", "Close the terminals' files")
                    } else {
                        (
                            "● Record",
                            "Once an outbound's burst plan is timed on this pool: each \
                             terminal's demodulated bursts to a .rbursts file of its own — \
                             per burst its frame, slot, code, waveform, MER, offsets, the \
                             data symbols and their soft bits (the format is in \
                             decsat-engine's tdma::pool_bursts)",
                        )
                    };
                    let b = egui::Button::new(label).selected(s.record);
                    if ui.add(b).on_hover_text(tip).clicked() {
                        s.record = !s.record;
                    }
                });
                ui.end_row();
            }

            if s.decoder == DecoderKind::CarrierId {
                // The receiver's clock correction: one value for every VFO,
                // kept between sessions.
                ui.label("Clock correction");
                ui.horizontal(|ui| {
                    let mut ppm = crate::prefs::clock_ppm();
                    let r = ui
                        .add(
                            egui::DragValue::new(&mut ppm)
                                .range(-100.0..=100.0)
                                .speed(0.1)
                                .max_decimals(1)
                                .suffix(" ppm"),
                        )
                        .on_hover_text(
                            "How much faster transmitters' clocks run against the SDR's — \
                             mostly the SDR's own error (positive: the SDR runs slow). The \
                             CID decoder resamples to the corrected chip rate, so its long \
                             searches see no drift (low-SNR mode copes with about ±8 ppm \
                             uncorrected). Applies to every VFO and is remembered.",
                        );
                    if r.changed() {
                        crate::prefs::set_clock_ppm(ppm);
                    }
                    let measured = st
                        .cid
                        .as_ref()
                        .filter(|c| c.stats.acquired)
                        .and_then(|c| c.stats.clock_ppm);
                    if let Some(m) = measured
                        && ui
                            .button(format!("Use measured ({:+.1})", ppm + m))
                            .on_hover_text(
                                "Add what the CID's timing loop measures to the correction",
                            )
                            .clicked()
                    {
                        crate::prefs::set_clock_ppm(((ppm + m) * 10.0).round() / 10.0);
                    }
                });
                ui.end_row();

                ui.label("Sensitivity");
                let b = egui::Button::new(if s.cid_low_snr {
                    "Low-SNR mode: on"
                } else {
                    "Low-SNR mode: off"
                })
                .selected(s.cid_low_snr);
                if ui
                    .add(b)
                    .on_hover_text(
                        "For a CID far under its carrier (a code-search peak around 2 dB): \
                         searches start at 96 bits and go to 384 (7 s of signal at 224 \
                         kchip/s), lock at a looser threshold (down to 1.3 dB — a false \
                         lock in about one search in a hundred, which the tracker drops), \
                         and track with gentle loops and a Costas loop throughout. Frames \
                         decode down to about −0.5 dB a bit.",
                    )
                    .clicked()
                {
                    s.cid_low_snr = !s.cid_low_snr;
                }
                ui.end_row();
            }

            if s.decoder.plays_voice() {
                ui.label("Voice");
                ui.checkbox(&mut s.voice_auto, "play when G.728 speech is found")
                    .on_hover_text(
                        "Play the G.728 voice (the D&I/E1 timeslots' channels, or a Q-Flex \
                         call) as soon as speech is found — no ▶ needed, so several carriers \
                         can be heard, one voice at a time if that is on. Silence between talk \
                         spurts is muted.",
                    );
                ui.end_row();
            }

            if s.decoder == DecoderKind::Aero {
                ui.label("Voice");
                ui.checkbox(&mut s.voice_auto, "play calls").on_hover_text(
                    "Play the speech of a C channel (a telephone call). Off, the call is \
                     decoded in silence.",
                );
                ui.end_row();
            }

            if s.decoder == DecoderKind::Beacon {
                // Where the telemetry is looked for: blind, or set by hand
                // (offset from the carrier; also dragged on the waterfall).
                let seen = st.beacon.as_ref().and_then(|b| b.telemetry.as_ref());
                ui.label("Subcarrier");
                ui.horizontal(|ui| {
                    let tune = &mut s.beacon_tune;
                    let mut blind = tune.subcarrier_hz.is_none();
                    if ui
                        .checkbox(&mut blind, "found blind")
                        .on_hover_text(
                            "Untick to say where the telemetry is: its subcarrier's offset \
                             from the carrier (0 for data on the carrier's phase) and how far \
                             its data reach either side. A subcarrier set by hand is snapped \
                             to its own line within a few per cent. You can also drag the \
                             dashed subcarrier marks on the waterfall.",
                        )
                        .changed()
                    {
                        if blind {
                            tune.subcarrier_hz = None;
                            tune.half_width_hz = None;
                        } else {
                            let (f, w) = match seen {
                                Some(t) => match t.riding {
                                    decsat_engine::beacon::Riding::Subcarrier { freq_hz } => {
                                        (freq_hz, t.half_width_hz)
                                    }
                                    _ => (0.0, t.half_width_hz),
                                },
                                None => (s.bandwidth_hz / 4.0, s.bandwidth_hz / 10.0),
                            };
                            tune.subcarrier_hz = Some(f);
                            tune.half_width_hz = Some(w.max(100.0));
                        }
                    }
                    if let Some(f) = &mut tune.subcarrier_hz {
                        let mut k = *f / 1e3;
                        if ui
                            .add(
                                egui::DragValue::new(&mut k)
                                    .speed(0.1)
                                    .range(0.0..=s.bandwidth_hz / 2e3)
                                    .max_decimals(3)
                                    .suffix(" kHz"),
                            )
                            .on_hover_text("Offset from the carrier (0: data on its phase)")
                            .changed()
                        {
                            *f = k * 1e3;
                        }
                        ui.label("±");
                        let mut w = tune.half_width_hz.unwrap_or(5e3) / 1e3;
                        if ui
                            .add(
                                egui::DragValue::new(&mut w)
                                    .speed(0.1)
                                    .range(0.1..=s.bandwidth_hz / 2e3)
                                    .max_decimals(2)
                                    .suffix(" kHz"),
                            )
                            .on_hover_text(
                                "How far the data reach either side (a bi-phase signal's \
                                 main lobe reaches twice its bit rate)",
                            )
                            .changed()
                        {
                            tune.half_width_hz = Some(w * 1e3);
                        }
                    }
                });
                ui.end_row();

                ui.label("Bit rate");
                ui.horizontal(|ui| {
                    let tune = &mut s.beacon_tune;
                    let mut blind = tune.bit_rate.is_none();
                    if ui
                        .checkbox(&mut blind, "found blind")
                        .on_hover_text("Untick to give the telemetry's bit rate")
                        .changed()
                    {
                        tune.bit_rate = if blind {
                            None
                        } else {
                            Some(seen.map_or(1000.0, |t| t.bit_rate.round()))
                        };
                    }
                    if let Some(rb) = &mut tune.bit_rate {
                        ui.add(
                            egui::DragValue::new(rb)
                                .speed(1.0)
                                .range(10.0..=1e6)
                                .max_decimals(1)
                                .suffix(" bit/s"),
                        );
                    }
                });
                ui.end_row();

                ui.label("Frames");
                ui.horizontal(|ui| {
                    let (label, tip) = if s.record {
                        ("⏹ Stop", "Close the files")
                    } else {
                        (
                            "● Record",
                            "Write the telemetry frames as they come (raw, one after another, \
                             to a .bin; a line each with time, counter and hex to a .csv) and \
                             the carrier's log (offset, C/N0, level every half second) to a \
                             .level.csv",
                        )
                    };
                    let b = egui::Button::new(label).selected(s.record);
                    if ui.add(b).on_hover_text(tip).clicked() {
                        s.record = !s.record;
                    }
                });
                ui.end_row();

                ui.label("Pointing tone");
                ui.horizontal(|ui| {
                    let b = egui::Button::new(if s.pointing_tone {
                        "♪ on"
                    } else {
                        "♪ off"
                    })
                    .selected(s.pointing_tone);
                    if ui
                        .add(b)
                        .on_hover_text(
                            "Sound a tone whose pitch follows the beacon's C/N0 (a tenth of a \
                             second at a time): up two semitones a dB from 600 Hz at the level \
                             when it was switched on — peak the dish by ear. Silent while the \
                             carrier is not locked. At the app's volume.",
                        )
                        .clicked()
                    {
                        s.pointing_tone = !s.pointing_tone;
                    }
                    if s.pointing_tone
                        && ui
                            .small_button("re-centre")
                            .on_hover_text("Take the level now as the 600 Hz point")
                            .clicked()
                    {
                        crate::beacon_card::recentre_tone(v.id);
                    }
                });
                ui.end_row();
            }

            if s.decoder == DecoderKind::FastLink {
                ui.label("Auto-record");
                ui.checkbox(&mut s.record_on_activity, "when a TDM channel goes active")
                    .on_hover_text(
                        "Write the decoded data to a .bin in the output folder whenever a \
                         channel of the multiplex inside starts changing from one 20 ms \
                         frame to the next (speech), the 10 s before included, until it \
                         has been quiet for 10 s. Leave it running to catch a transmission.",
                    );
                ui.end_row();
            }

            if s.decoder == DecoderKind::Identify {
                ui.label("Text");
                ui.checkbox(&mut s.find_text, "look for text in the bits")
                    .on_hover_text(
                        "While the carrier is demodulated live, search the decided bits \
                         for readable strings under every phase rotation, mirror image, \
                         bit order, byte alignment and differential decoding",
                    );
                ui.end_row();
            }

            if matches!(
                s.decoder.chain(),
                DecoderKind::Tpc2964 | DecoderKind::CdmAuto
            ) {
                ui.label("Modulation");
                let txt = match s.psk_modulation {
                    Some(Modulation::Bpsk) => "BPSK",
                    Some(Modulation::Psk8) => "8PSK",
                    Some(Modulation::Qam8) => "8QAM",
                    Some(Modulation::Qam16) => "16QAM",
                    Some(_) => "QPSK",
                    None => "auto (from Identify)",
                };
                egui::ComboBox::from_id_salt("tpc_modulation")
                    .selected_text(txt)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut s.psk_modulation, None, "auto (from Identify)");
                        ui.selectable_value(&mut s.psk_modulation, Some(Modulation::Bpsk), "BPSK");
                        ui.selectable_value(&mut s.psk_modulation, Some(Modulation::Qpsk), "QPSK");
                        ui.selectable_value(&mut s.psk_modulation, Some(Modulation::Psk8), "8PSK");
                        ui.selectable_value(&mut s.psk_modulation, Some(Modulation::Qam8), "8QAM")
                            .on_hover_text("Comtech's 8QAM rate-0.8 frame");
                        ui.selectable_value(&mut s.psk_modulation, Some(Modulation::Qam16), "16QAM")
                            .on_hover_text(
                                "Comtech's 16QAM frame: framed and counted only                                  (its bit labels and code are not known)",
                            );
                    })
                    .response
                    .on_hover_text(
                        "Set it when Identify names the modulation wrongly                          (16QAM read as QPSK, for example)",
                    );
                ui.end_row();

                ui.label("Unique word");
                uw_field(ui, &mut s.tpc_uw);
                ui.end_row();
            }

            if matches!(
                s.decoder.chain(),
                DecoderKind::Tpc2964
                    | DecoderKind::CdmAuto
                    | DecoderKind::FastLink
                    | DecoderKind::Viterbi
            ) {
                ui.label("Descrambler");
                descrambler_field(ui, &mut s.descrambler);
                ui.end_row();
            }

            // (A beacon's bit rate is found from its telemetry.)
            if s.decoder.demodulates() && s.decoder != DecoderKind::Beacon {
                ui.label("Symbol rate");
                ui.horizontal(|ui| {
                    let mut auto = s.symbol_rate.is_none();
                    if ui.checkbox(&mut auto, "blind").changed() {
                        s.symbol_rate = if auto {
                            None
                        } else {
                            Some(st.symbol_rate.unwrap_or(s.bandwidth_hz / 1.35))
                        };
                    }
                    if let Some(rs) = &mut s.symbol_rate {
                        let mut k = *rs / 1e3;
                        if ui
                            .add(
                                egui::DragValue::new(&mut k)
                                    .speed(1.0)
                                    .max_decimals(3)
                                    .suffix(" kS/s"),
                            )
                            .changed()
                        {
                            *rs = k * 1e3;
                        }
                    }
                });
                ui.end_row();
                ui.label("Drift");
                ui.checkbox(&mut s.follow_carrier, "follow the carrier")
                    .on_hover_text(
                        "While the demodulator is locked, the VFO moves with the carrier as its frequency drifts (an LNB warming up, Doppler), so it cannot wander out of the VFO. The decoder keeps running through the moves.",
                    );
                ui.end_row();
            }
            if matches!(
                s.decoder,
                DecoderKind::Dvbs2Ip | DecoderKind::Dvbs2Ts | DecoderKind::Ns4
            ) {
                ui.label("Gold code");
                ui.horizontal(|ui| {
                    ui.add(egui::DragValue::new(&mut s.gold_code).range(0..=262_141));
                    // The demodulator tries Table 19e's sequences itself.
                    if let Some(g) = st.gold_code
                        && g != s.gold_code
                    {
                        ui.label(RichText::new(format!("using {g} (found)")).small())
                            .on_hover_text(
                                "This sequence fitted the pilots; the one set here did not.",
                            );
                    }
                });
                ui.end_row();
            }

            if s.decoder.outputs_ts() {
                let ts = st.fec.as_ref().and_then(|f| f.ts.as_ref());
                // A coded modem's raw data are recorded as well as the TS.
                let tpc = matches!(
                    s.decoder.chain(),
                    DecoderKind::Tpc2964
                        | DecoderKind::CdmAuto
                        | DecoderKind::FastLink
                        | DecoderKind::Viterbi
                );
                ui.label(if tpc { "Record" } else { "TS file" });
                ui.horizontal(|ui| {
                    let (label, tip) = match (s.record, tpc) {
                        (true, false) => ("⏹ Stop", "Close the .ts file"),
                        (false, false) => ("● Record", "Write the transport stream to a .ts file"),
                        (true, true) => ("⏹ Stop", "Close the files"),
                        (false, true) => (
                            "● Record",
                            "Write the decoded data to a .bin file, and an MPEG-TS it \
                             carries to a .ts (its IP: PCAP, below)",
                        ),
                    };
                    if ui
                        .add(egui::Button::new(label).selected(s.record))
                        .on_hover_text(tip)
                        .clicked()
                    {
                        s.record = !s.record;
                    }
                });
                ui.end_row();

                ui.label("UDP");
                ui.horizontal(|ui| {
                    ui.checkbox(&mut s.ts_udp_on, "");
                    address_field(ui, &mut s.ts_udp);
                })
                .response
                .on_hover_text(udp_hint(&s.ts_udp));
                ui.end_row();

                ui.label("TCP / HTTP");
                ui.horizontal(|ui| {
                    ui.checkbox(&mut s.ts_tcp_on, "");
                    address_field(ui, &mut s.ts_tcp);
                })
                .response
                .on_hover_text(
                    "A server players connect to: http://<address>/ in VLC or PotPlayer \
                     (VLC also tcp://<address>). 127.0.0.1 is this machine only; \
                     0.0.0.0 lets other machines on the network connect.",
                );
                ui.end_row();

                // Only once something scrambled has been seen, or a key
                // is in.
                let scrambled = ts.is_some_and(|t| {
                    t.biss_key
                        || t.report
                            .pids
                            .iter()
                            .any(|p| p.stats.scrambled > 0 || p.stats.descrambled > 0)
                });
                if scrambled || !s.biss_key.is_empty() {
                    ui.label("BISS key");
                    crate::ts_viewer::biss_field(ui, &mut s.biss_key, ts);
                    ui.end_row();
                }

                ui.label("Play");
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .button("▶ In app")
                        .on_hover_text(
                            "Play the first service with pictures in a window here                              (decoded by ffmpeg); the analyser's Services tab plays others",
                        )
                        .clicked()
                    {
                        actions.push(Action::Watch(v.id, None));
                    }
                    let mut auto = inp.autoplay;
                    if ui
                        .checkbox(&mut auto, "Auto play in DecSAT player")
                        .on_hover_text(
                            "When a VFO locks onto a TS carrier, play its first service with                              pictures here at once (when the player is not already open).                              For every VFO; remembered",
                        )
                        .changed()
                    {
                        actions.push(Action::AutoPlay(auto));
                    }
                    for p in [Player::Vlc, Player::PotPlayer] {
                        if ui
                            .button(format!("▶ {}", p.name()))
                            .on_hover_text(
                                "Start the TCP server if needed and open the stream in the player",
                            )
                            .clicked()
                        {
                            actions.push(Action::Play(v.id, p));
                        }
                    }
                    if let Some((addr, _)) = ts.and_then(|t| t.tcp.as_ref()) {
                        ui.label(RichText::new(player::http_url(*addr)).small().weak());
                    }
                });
                ui.end_row();
            }

            if s.decoder.chain() == DecoderKind::Dvbs2Ip {
                ui.label("GSE");
                let txt = s.gse_variant.map_or("auto (from the data)", |v| v.label());
                egui::ComboBox::from_id_salt("gse_variant")
                    .selected_text(txt)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut s.gse_variant, None, "auto (from the data)");
                        for v in Variant::ALL {
                            ui.selectable_value(&mut s.gse_variant, Some(v), v.label());
                        }
                    });
                ui.end_row();

            }

            // The IP out: to a PCAP file, and live to Wireshark. A TS
            // decoder shows them once IP turns up in it (MPE).
            let ip = st.fec.as_ref().and_then(|f| f.gse.as_ref());
            let shows_ip = s.decoder.carries_ip()
                && (!matches!(
                    s.decoder.chain(),
                    DecoderKind::Dvbs2Ts | DecoderKind::DvbsTs
                ) || ip.is_some_and(|g| g.packets > 0));
            if shows_ip {
                ui.label("PCAP");
                ui.horizontal(|ui| {
                    let (label, tip) = if s.pcap {
                        ("⏹ Stop", "Close the PCAP file")
                    } else {
                        (
                            "● Record",
                            "Write the IP packets to a PCAP file (raw IP, Wireshark reads it)",
                        )
                    };
                    let b = egui::Button::new(label).selected(s.pcap);
                    if ui.add(b).on_hover_text(tip).clicked() {
                        s.pcap = !s.pcap;
                    }
                    if s.pcap && !ip.is_some_and(|g| g.pcap_active) {
                        ui.label(
                            RichText::new("starts with the first IP packet")
                                .weak()
                                .small(),
                        );
                    }
                });
                ui.end_row();

                ui.label("Wireshark");
                ui.horizontal(|ui| {
                    let live = ip.and_then(|g| g.wireshark);
                    let feeding = s.wireshark.is_some() && live.is_some();
                    let (label, tip) = if feeding {
                        (
                            "⏹ Stop",
                            "Stop feeding Wireshark: its capture stops, the packets it has stay",
                        )
                    } else {
                        (
                            "▶ Live",
                            "Open Wireshark and feed it the IP packets as they are decoded",
                        )
                    };
                    let b = egui::Button::new(label).selected(feeding);
                    if ui.add(b).on_hover_text(tip).clicked() {
                        // Each ▶ is a new ask, so a Wireshark that was
                        // closed can be opened again.
                        s.wireshark = if feeding {
                            None
                        } else {
                            Some(s.wireshark.map_or(1, |n| n.wrapping_add(1)))
                        };
                    }
                    let note = if let Some(e) = ip.and_then(|g| g.wireshark_error.as_ref()) {
                        RichText::new(e).color(Color32::from_rgb(230, 110, 110))
                    } else if let Some((n, dropped)) = live {
                        let lost = if dropped > 0 {
                            format!(", {dropped} dropped")
                        } else {
                            String::new()
                        };
                        RichText::new(format!("{n} packets{lost}")).weak()
                    } else if s.wireshark.is_some() && ip.is_none() {
                        RichText::new("opens with the first IP packet").weak()
                    } else if s.wireshark.is_some() {
                        RichText::new("closed").weak()
                    } else {
                        RichText::new("")
                    };
                    ui.label(note.small());
                });
                ui.end_row();
            }

            // BGAN: the checksum-gated IPv4 carve, live to Wireshark. (Its
            // PCAP file is written by the VFO's ● recording.)
            if s.decoder == DecoderKind::Bgan {
                let bg = st.bgan.as_ref();
                ui.label("Wireshark");
                ui.horizontal(|ui| {
                    let live = bg.and_then(|b| b.wireshark);
                    let feeding = s.wireshark.is_some() && live.is_some();
                    let (label, tip) = if feeding {
                        (
                            "⏹ Stop",
                            "Stop feeding Wireshark: its capture stops, the packets it has stay",
                        )
                    } else {
                        (
                            "▶ Live",
                            "Open Wireshark and feed it the IPv4 packets carved from the BGAN payload as they are decoded (a carve, not a demux: see the card)",
                        )
                    };
                    let b = egui::Button::new(label).selected(feeding);
                    if ui.add(b).on_hover_text(tip).clicked() {
                        // Each ▶ is a new ask, so a closed Wireshark can be
                        // opened again.
                        s.wireshark = if feeding {
                            None
                        } else {
                            Some(s.wireshark.map_or(1, |n| n.wrapping_add(1)))
                        };
                    }
                    let note = if let Some(e) = bg.and_then(|b| b.wireshark_error.as_ref()) {
                        RichText::new(e).color(Color32::from_rgb(230, 110, 110))
                    } else if let Some((n, dropped)) = live {
                        let lost = if dropped > 0 {
                            format!(", {dropped} dropped")
                        } else {
                            String::new()
                        };
                        RichText::new(format!("{n} packets{lost}")).weak()
                    } else if s.wireshark.is_some() {
                        RichText::new("closed").weak()
                    } else {
                        RichText::new("")
                    };
                    ui.label(note.small());
                });
                ui.end_row();

                // A decoder slower than real time falls behind into a
                // buffer (up to 60 s); pausing stops new input going in, so
                // it catches up.
                ui.label("Demod");
                ui.horizontal(|ui| {
                    let (label, tip) = if s.paused {
                        ("▶ Resume", "Take the live input again")
                    } else {
                        (
                            "⏸ Pause",
                            "Stop taking new input, so the decoder works through what it has buffered (input meanwhile is not decoded)",
                        )
                    };
                    if ui.add(egui::Button::new(label).selected(s.paused)).on_hover_text(tip).clicked() {
                        s.paused = !s.paused;
                    }
                    if let Some(b) = bg {
                        let mut note = if b.backlog_s >= 0.05 {
                            format!("{:.1} s behind", b.backlog_s)
                        } else if s.paused {
                            "caught up".to_string()
                        } else {
                            "live".to_string()
                        };
                        if b.skipped_s >= 0.05 {
                            note += &format!(" · {:.0} s skipped", b.skipped_s);
                        }
                        if b.overflow_s >= 0.05 {
                            note += &format!(" · {:.0} s lost (buffer full)", b.overflow_s);
                        }
                        let text = RichText::new(note).small();
                        ui.label(if b.backlog_s >= 2.0 || b.overflow_s > 0.0 {
                            text.color(Color32::from_rgb(240, 200, 80))
                        } else {
                            text.weak()
                        });
                    }
                });
                ui.end_row();
            }

            ui.label("");
            ui.horizontal(|ui| {
                ui.checkbox(&mut s.enabled, "enabled");
                if ui.button("Delete").clicked() {
                    actions.push(Action::Remove(v.id));
                }
            });
            ui.end_row();
        });
    if s != v.settings {
        actions.push(Action::Update(v.id, s.clone()));
    }

    // ---- status line
    ui.add_space(4.0);
    if st.progress > 0.0 && st.progress < 1.0 {
        ui.add(egui::ProgressBar::new(st.progress).text("gathering signal"));
    }
    if v.settings.decoder != DecoderKind::Wfm {
        ui.label(RichText::new(&st.message).strong());
    }
    ui.label(
        RichText::new(format!(
            "{} after ÷{} · CPU {:.0}% · dropped {}",
            format::rate(st.out_rate),
            st.decimation,
            st.load * 100.0,
            st.dropped
        ))
        .weak()
        .small(),
    );

    // ---- results
    // Radio stations found in the IP come first: they are what one is
    // usually after on a carrier that has them.
    if let Some(g) = st.fec.as_ref().and_then(|f| f.gse.as_ref()) {
        audio_card(ui, g, v.id, v.settings.audio_external, &mut actions);
        now_playing_card(ui, g);
    }
    // A demodulating VFO leads with its own state and constellation; how it
    // acquired (Identify's view) folds away below.
    let demodulates = v.settings.decoder.demodulates();
    if !demodulates && let Some(id) = &st.identification {
        ui.add_space(6.0);
        identification_card(
            ui,
            id,
            inp.rf_center + v.settings.offset_hz,
            st.carrier.as_ref(),
        );
    }
    if v.settings.decoder == DecoderKind::Identify
        && let Some(t) = &st.text
    {
        text_card(ui, t);
    }

    // DVB-S/S2: the demodulator and FEC are in the card at the top; what
    // the frames carry follows here.
    if matches!(
        v.settings.decoder,
        DecoderKind::Dvbs2Ip | DecoderKind::Dvbs2Ts | DecoderKind::DvbsTs | DecoderKind::Ns4
    ) && let Some(f) = &st.fec
    {
        if let Some(g) = &f.gse {
            gse_card(ui, g, v.id, &mut actions);
        }
        if let Some(t) = &f.ts {
            ts_card(ui, t, v.id, &mut actions);
        }
        data_text(ui, f, v.settings.decoder);
    }

    if v.settings.decoder == DecoderKind::CarrierId
        && let Some(c) = &st.cid
    {
        cid_card(ui, c);
    }

    if v.settings.decoder == DecoderKind::Beacon
        && let Some(b) = &st.beacon
    {
        crate::beacon_card::show(ui, b, inp.rf_center, v.id);
    }

    if v.settings.decoder == DecoderKind::P3Beacon
        && let Some(p) = &st.p3
    {
        crate::p3_card::show(ui, p, v.id);
    }

    if v.settings.decoder == DecoderKind::BarkerTdm
        && let Some(b) = &st.barker
    {
        crate::barker_card::show(ui, b, v.id);
    }

    if v.settings.decoder == DecoderKind::HsBeacon
        && let Some(h) = &st.hs
    {
        crate::hs_card::show(ui, h, v.id);
    }

    if v.settings.decoder == DecoderKind::Bgan
        && let Some(b) = &st.bgan
    {
        crate::bgan_card::show(ui, b, v.id);
    }

    if v.settings.decoder == DecoderKind::BganNarrow
        && let Some(b) = &st.bgan_narrow
    {
        crate::narrow_card::show(ui, b, v.id);
    }
    
    if v.settings.decoder == DecoderKind::Is19Outbound
        && let Some(o) = &st.is19
    {
        is19_card(ui, o, v.id);
    }

    if v.settings.decoder == DecoderKind::Tdma
        && let Some(t) = &st.tdma
    {
        tdma_card(ui, t, inp.rf_center + v.settings.offset_hz, v.id);
    }

    if v.settings.decoder == DecoderKind::ReturnPool
        && let Some(p) = &st.pool
    {
        // Other VFOs' DVB-RCS signalling, to tie the pool's frame to an
        // outbound's clock.
        let outbounds: Vec<Outbound> = inp
            .vfos
            .iter()
            .filter(|o| o.id != v.id)
            .filter_map(|o| {
                let rcs = inp
                    .statuses
                    .get(&o.id)?
                    .fec
                    .as_ref()?
                    .ts
                    .as_ref()?
                    .rcs
                    .as_ref()?;
                Some((o.id, o.settings.name.clone(), rcs))
            })
            .collect();
        pool_section(
            ui,
            p,
            inp.rf_center + v.settings.offset_hz,
            &outbounds,
            v.id,
        );
    }

    // The chain running (the CDM type-found model's, once picked) and the
    // model (the one found).
    let chain = st.chain.unwrap_or(v.settings.decoder.chain());
    let model = st.cdm_model.unwrap_or(v.settings.decoder);
    if matches!(
        chain,
        DecoderKind::Tpc2964 | DecoderKind::FastLink | DecoderKind::Viterbi
    ) && st.carrier.is_some()
    {
        match chain {
            DecoderKind::FastLink => fastlink_card(ui, &st),
            DecoderKind::Viterbi => viterbi_card(ui, &st, model),
            _ => tpc_card(ui, &st, model),
        }
        if let Some(e) = st.fec.as_ref().and_then(|f| f.e1.as_ref()) {
            e1_card(ui, e, v, &mut actions);
        }
        if let Some(p) = st.fec.as_ref().and_then(|f| f.programme.as_ref()) {
            programme_card(ui, p, v, &mut actions);
        }
        if let Some(r) = st.fec.as_ref().and_then(|f| f.radar.as_ref()) {
            radar_card(ui, r, v.id, &mut actions);
        }
        if let Some(f) = &st.fec
            && let Some(voice) = f.tdm.as_ref().and_then(|t| t.voice)
        {
            let channels: Vec<String> = (0..16)
                .filter(|c| voice.channels >> c & 1 == 1)
                .map(|c| c.to_string())
                .collect();
            let call = CallShown {
                title: "Call voice (G.728)",
                talking: voice.talking,
                talk_secs: voice.talk_blocks as f64 * 0.04,
                place: format!("channels {}", channels.join(", ")),
                about: "G.728 LD-CELP at 16 kbit/s spread over four TDM channels, two bits a \
                        TDM word. Where each channel's bits go is learnt from the voice \
                        equipment's silence fill; one bit in 64 is in no channel and is guessed.",
            };
            call_voice_card(ui, &call, f.call_voice.as_ref(), v, &mut actions);
        } else if let Some(f) = &st.fec
            && let Some(t) = &f.fast_tdm
            && let Some(c) = t.heard.and_then(|i| t.calls.get(i))
        {
            let others = if t.calls.len() > 1 {
                format!(" · {} calls, the one speaking heard", t.calls.len())
            } else {
                String::new()
            };
            let call = CallShown {
                title: "Call voice (G.728)",
                talking: c.talking,
                talk_secs: c.talk_blocks as f64 * 0.04,
                place: format!(
                    "bits {}–{} of a 64 kbit/s timeslot{others}",
                    c.bit,
                    c.bit + 1
                ),
                about: "G.728 LD-CELP at 16 kbit/s on two bits of each octet of a 64 kbit/s \
                        timeslot, found by the voice equipment's silence fill.",
            };
            call_voice_card(ui, &call, f.call_voice.as_ref(), v, &mut actions);
        } else if let Some(f) = &st.fec
            && let Some(g) = &f.gse
            && let Some(r) = g.radio.as_ref().filter(|r| !r.streams.is_empty())
        {
            // Of the streams still sending: one that ended, or that errors
            // made, says what its last packet said for ever.
            let (live, _) = r.live_and_gone();
            let talking: Vec<String> = live
                .iter()
                .filter(|s| s.now.ptt.on() || s.now.squelch)
                .map(|s| {
                    let what = if s.now.ptt.on() {
                        s.now.ptt.name()
                    } else {
                        "squelch open".into()
                    };
                    format!("{what} on {}", s.label())
                })
                .collect();
            let call = CallShown {
                title: "Radio voice (ED-137)",
                talking: !talking.is_empty(),
                talk_secs: r.streams.iter().map(|s| s.talk_secs).sum(),
                // One talker is named; more are counted (the list below
                // names them), as a long line here widens the whole panel.
                place: match talking.as_slice() {
                    [] => format!(
                        "{} stream{}",
                        live.len(),
                        if live.len() == 1 { "" } else { "s" }
                    ),
                    [one] => one.clone(),
                    many => format!("{} of {} streams talking", many.len(), live.len()),
                },
                about: "The radio's sound (G.711, A- or µ-law) in ED-137 RTP, played while \
                        PTT or squelch is on — every stream mixed, each with its own mute \
                        and volume in the list below — and silence between.",
            };
            call_voice_card(ui, &call, g.radio_voice.as_ref(), v, &mut actions);
        }
        if let Some(f) = &st.fec {
            if let Some(g) = &f.gse {
                gse_card(ui, g, v.id, &mut actions);
            }
            if let Some(t) = &f.ts {
                ts_card(ui, t, v.id, &mut actions);
            }
            data_text(ui, f, v.settings.decoder);
        }
    }

    if v.settings.decoder == DecoderKind::PskSymbols && st.carrier.is_some() {
        ui.add_space(6.0);
        ui.label(RichText::new("Demodulator").strong());
        egui::Grid::new("psk").num_columns(2).show(ui, |ui| {
            if let Some((_, n)) = &st.recording {
                ui.label("Written");
                let txt = format!("{n} symbols ({:.1} MB)", *n as f64 / 1e6);
                if st.recording_active {
                    ui.colored_label(Color32::from_rgb(230, 90, 90), format!("● {txt}"));
                } else {
                    ui.label(format!("{txt}, stopped"));
                }
                ui.end_row();
            }
            // BPSK and QPSK: the look for a convolutional code, and what
            // its data carry once one is decoded.
            if st.fec.is_some() {
                code_row(
                    ui,
                    st.fec.as_ref(),
                    Color32::from_rgb(110, 220, 110),
                    Color32::from_rgb(240, 200, 80),
                );
                payload_rows(ui, st.fec.as_ref());
            }
        });
        psk_note(ui);
        if let Some(t) = &st.text {
            text_card(ui, t);
        }
        if let Some(f) = &st.fec {
            data_text(ui, f, DecoderKind::PskSymbols);
        }
    }

    // ---- plots
    ui.add_space(6.0);
    let side = ui.available_width().min(260.0);
    // (Decoders with no symbols to show, the CID's, leave it out: its card
    // has its own.)
    // Constellation plots describe discrete digital symbols, not analogue audio.
    // Keep the RF spectrum below, but show useful mode context instead.
    if matches!(
        v.settings.decoder,
        DecoderKind::Am
            | DecoderKind::Nfm
            | DecoderKind::Wfm
            | DecoderKind::Usb
            | DecoderKind::Lsb
            | DecoderKind::Dsb
            | DecoderKind::Cw
            | DecoderKind::AtvAm
            | DecoderKind::AtvFm
    ) {
        ui.label(RichText::new("Analogue receiver").strong());
        match v.settings.decoder {
            DecoderKind::Wfm => {
                wfm_rds_panel(ui, &st.message);
            }
            DecoderKind::Nfm => {
                ui.label("Narrowband FM · 48 kHz audio");
            }
            DecoderKind::Am => {
                ui.label("AM envelope receiver · 48 kHz audio");
            }
            DecoderKind::Usb => {
                ui.label("Upper sideband · 48 kHz audio");
            }
            DecoderKind::Lsb => {
                ui.label("Lower sideband · 48 kHz audio");
            }
            DecoderKind::Dsb => {
                ui.label("Double sideband · 48 kHz audio");
            }
            DecoderKind::Cw => {
                ui.label("CW · 800 Hz BFO · 48 kHz audio");
            }
            DecoderKind::AtvAm | DecoderKind::AtvFm => {
                ui.label(&st.message);
                let key = egui::Id::new(("atv_picture_controls", v.id));
                let (mut bright, mut contrast, mut xshift, mut yshift): (f32, f32, i32, i32) = ui
                    .ctx()
                    .data_mut(|d| d.get_persisted(key).unwrap_or((0.0, 1.0, 0, 0)));
                ui.horizontal(|ui| {
                    ui.label("Brightness");
                    ui.add(egui::Slider::new(&mut bright, -1.0..=1.0).show_value(false));
                });
                ui.horizontal(|ui| {
                    ui.label("Contrast");
                    ui.add(egui::Slider::new(&mut contrast, 0.2..=3.0).show_value(false));
                });
                ui.horizontal(|ui| {
                    ui.label("H-sync trim");
                    ui.add(egui::Slider::new(&mut xshift, -360..=360));
                });
                ui.horizontal(|ui| {
                    ui.label("V-sync trim");
                    ui.add(egui::Slider::new(&mut yshift, -288..=288));
                });
                ui.ctx()
                    .data_mut(|d| d.insert_persisted(key, (bright, contrast, xshift, yshift)));
                if st.atv_frame.len() == 720 * 576 {
                    let mut pixels = vec![0u8; 720 * 576 * 3];
                    for y in 0..576usize {
                        for x in 0..720usize {
                            let sx = (x as i32 + xshift).rem_euclid(720) as usize;
                            let sy_i = y as i32 + yshift;
                            // V trim is a visible display offset, not a substitute
                            // for correctly acquired field synchronisation.
                            if !(0..576).contains(&sy_i) {
                                continue;
                            }
                            let sy = sy_i as usize;
                            let grey = st.atv_frame[sy * 720 + sx] as f32 / 255.0;
                            let value = (((grey - 0.5) * contrast + 0.5 + bright).clamp(0.0, 1.0)
                                * 255.0) as u8;
                            let off = (y * 720 + x) * 3;
                            pixels[off] = value;
                            pixels[off + 1] = value;
                            pixels[off + 2] = value;
                        }
                    }
                    let image = egui::ColorImage::from_rgb([720, 576], &pixels);
                    let texture = ui.ctx().load_texture(
                        format!("analog-tv-preview-{:?}", v.id),
                        image,
                        Default::default(),
                    );
                    // Always keep a compact preview in the existing VFO panel.
                    ui.label("PAL video · 720 × 576 source");
                    let preview_width = ui.available_width().clamp(80.0, 260.0);
                    ui.image((
                        texture.id(),
                        vec2(preview_width, preview_width * 576.0 / 720.0),
                    ));

                    // Open a native-resolution floating window inside the same DecSAT GUI.
                    // Its open state is stored separately for each VFO.
                    let window_id = egui::Id::new(("pal_full_resolution_window", v.id));
                    let mut full_open = ui
                        .ctx()
                        .data_mut(|d| d.get_persisted::<bool>(window_id).unwrap_or(false));
                    if ui.button("Open full resolution (720 × 576)").clicked() {
                        full_open = true;
                    }
                    if full_open {
                        egui::Window::new("PAL video · 720 × 576")
                            .id(window_id)
                            .open(&mut full_open)
                            .resizable(true)
                            .default_size(vec2(736.0, 614.0))
                            .show(ui.ctx(), |ui| {
                                ui.image((texture.id(), vec2(720.0, 576.0)));
                            });
                    }
                    ui.ctx()
                        .data_mut(|d| d.insert_persisted(window_id, full_open));
                }
            }
            _ => {}
        }
    } else if !st.scatter.is_empty() {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Constellation").strong());
            crate::constellation::picker(ui);
        });
        // Its own id per VFO: a heatmap must not carry over to the next one.
        ui.push_id(("vfo_constellation", v.id), |ui| {
            if v.settings.decoder == DecoderKind::Bgan {
                constellation_qam16(ui, &st.scatter, side);
            } else {
                constellation(ui, &st.scatter, side);
            }
        });
    }
    if !st.spectrum_db.is_empty() {
        ui.label(RichText::new("VFO spectrum").strong());
        vfo_spectrum(ui, &st.spectrum_db, st.out_rate);
    }
    if let Some((path, _)) = &st.recording {
        ui.add_space(4.0);
        let what = match (v.settings.decoder, st.recording_active) {
            (DecoderKind::PskSymbols, true) => "Symbols to",
            (DecoderKind::PskSymbols, false) => "Last file:",
            _ => "Recording to",
        };
        ui.label(RichText::new(format!("{what} {}", path.display())).small());
    }

    // Acquisition details, after the plots.
    if demodulates && let Some(id) = &st.identification {
        ui.add_space(6.0);
        egui::CollapsingHeader::new("Acquisition (Identify)")
            .id_salt(("acq", v.id))
            .show(ui, |ui| {
                identification_card(ui, id, inp.rf_center + v.settings.offset_hz, None);
            });
    }

    actions
}

/// An E1 in a modem's data: its alignment and timeslots, each with its
/// level; any one can be played (G.711 A-law, through the app's player) and
/// one recorded to a `.wav`.
/// A call's G.728 voice in a Q-Flex's TDM multiplex: which channels, whether
/// it is speaking, and ▶ / ● for it.
/// A call as the call-voice card shows it, whichever multiplex (or radio
/// over IP) it came from.
struct CallShown {
    /// The card's title.
    title: &'static str,
    talking: bool,
    /// Seconds of speech so far.
    talk_secs: f64,
    /// Where it is carried, and how it was found (the hover text).
    place: String,
    about: &'static str,
}

fn call_voice_card(
    ui: &mut Ui,
    voice: &CallShown,
    out: Option<&decsat_engine::CallVoiceView>,
    v: &UiVfo,
    actions: &mut Vec<Action>,
) {
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new(voice.title).strong())
            .on_hover_text(voice.about);
        if out.is_some_and(|o| o.playing) {
            volume_control(ui);
        }
    });
    let mut s = v.settings.clone();
    // Playing by itself (speech found under the voice preset): ⏹ turns that
    // off for this VFO.
    let auto_on = out.is_some_and(|o| o.auto && o.playing);
    let one_at_a_time = decsat_engine::floor::hold().is_some();
    ui.horizontal(|ui| {
        if voice.talking {
            let what = match (auto_on && one_at_a_time, out.is_some_and(|o| o.on_air)) {
                (true, true) => "speech · on air",
                (true, false) => "speech · waiting",
                (false, _) => "speech",
            };
            ui.colored_label(scope::LOCK, what);
        } else {
            ui.label("silent");
        }
        ui.label(
            RichText::new(format!(
                "{} · {:.1} s of speech so far",
                voice.place, voice.talk_secs
            ))
            .small()
            .weak(),
        );
        let on = s.tdm_play || auto_on;
        if ui
            .small_button(if on { "⏹" } else { "▶" })
            .on_hover_text(if on { "Stop" } else { "Listen" })
            .clicked()
        {
            if auto_on {
                s.voice_auto = false;
            } else {
                s.tdm_play = !s.tdm_play;
            }
        }
        if ui
            .small_button(if s.tdm_record { "⏹" } else { "●" })
            .on_hover_text(if s.tdm_record {
                "Stop recording"
            } else {
                "Record the call voice to a .wav"
            })
            .clicked()
        {
            s.tdm_record = !s.tdm_record;
        }
    });
    if let Some(o) = out {
        if let Some(err) = &o.error {
            ui.colored_label(Color32::from_rgb(230, 110, 110), err);
        }
        if let Some((path, bytes)) = &o.record_file {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
            let txt = format!("{} ({})", name.unwrap_or_default(), format::bytes(*bytes));
            if o.recording {
                ui.colored_label(Color32::from_rgb(230, 90, 90), format!("● {txt}"));
            } else {
                ui.label(RichText::new(format!("{txt}, stopped")).small());
            }
        }
    }
    if s != v.settings {
        actions.push(Action::Update(v.id, s));
    }
}

/// Programme audio in an IBS carrier's data (apt-X): the IBS scrambling,
/// the codec as found, each channel's level, and ▶ / ● for it.
fn programme_card(
    ui: &mut Ui,
    p: &decsat_engine::ProgrammeView,
    v: &UiVfo,
    actions: &mut Vec<Action>,
) {
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new(format!("Programme audio ({})", p.codec)).strong())
            .on_hover_text(if p.mpeg.is_some() {
                "MPEG audio frames found in the modem's data (a programme feed sent \
                 straight over the link); ▶ plays them, ● keeps them as they are (.mp2)."
            } else if p.g726.locked {
                "Two G.726 32 kbit/s ADPCM channels, one in each half of every octet of a \
                 64 kbit/s IBS carrier, under the IESS-309 synchronous scrambler. Decoded \
                 exactly. A channel with nothing on it plays the other one."
            } else {
                "Standard apt-X sub-band ADPCM (a 16-bit codeword for every four samples) \
                 in an IBS carrier's data, under the IESS-309 synchronous scrambler. Its \
                 0–4 kHz band decodes exactly; the three bands above use step-size tables \
                 fitted to a live carrier (Standard apt-X's own are not published), so \
                 4–16 kHz is close but not exact."
            });
        if p.playing {
            volume_control(ui);
        }
    });
    if let Some(i) = &p.ibs {
        ui.label(
            RichText::new(format!(
                "IBS scrambler: multiframe found {}× · lost {}× · {} frames{}",
                i.found,
                i.losses,
                i.frames,
                i.ts16
                    .map_or(String::new(), |t| format!(" · TS16 {t:02X}h"))
            ))
            .small(),
        );
    }
    let a = &p.aptx;
    let mut s = v.settings.clone();
    ui.horizontal(|ui| {
        if let Some(m) = &p.mpeg {
            // MPEG audio frames: the player decodes them.
            if m.locked {
                ui.colored_label(scope::LOCK, format!("{} frames", m.frames))
                    .on_hover_text(format!(
                        "MPEG audio frames found in the data, each where the last one's \
                         length said · {} losses",
                        m.losses
                    ));
            } else {
                ui.label("looking for MPEG audio frames");
            }
        } else if p.g726.locked {
            let side = |on: bool| if on { "active" } else { "idle" };
            ui.colored_label(scope::LOCK, format!("two channels · {} Hz", p.rate))
                .on_hover_text(format!(
                    "First nibble {} (left) · second nibble {} (right) · {} samples",
                    side(p.g726.active[0]),
                    side(p.g726.active[1]),
                    p.g726.samples
                ));
        } else if a.locked {
            ui.colored_label(
                scope::LOCK,
                format!(
                    "{} · {} Hz",
                    if a.stereo { "stereo" } else { "mono" },
                    p.rate
                ),
            )
            .on_hover_text(format!(
                "Codewords from bit {} of the data · LL band sample-to-sample correlation \
                 {:.2}{} · {:.1} % clipped{}",
                a.offset,
                a.lag1,
                if a.stereo {
                    format!(" · left/right {:.2}", a.lr)
                } else {
                    String::new()
                },
                100.0 * a.clipped,
                match a.autosync {
                    Some(at) => format!(
                        " · AutoSync word {at} codewords into each 128, in the {} channel \
                         (played as the left)",
                        if a.swapped { "second" } else { "first" }
                    ),
                    None => " · no AutoSync seen".into(),
                }
            ));
        } else {
            ui.label(format!("looking for apt-X ({} searches)", a.searches));
        }
        if ui
            .small_button(if s.programme_play { "⏹" } else { "▶" })
            .on_hover_text(if s.programme_play { "Stop" } else { "Listen" })
            .clicked()
        {
            s.programme_play = !s.programme_play;
        }
        if ui
            .small_button(if s.programme_record { "⏹" } else { "●" })
            .on_hover_text(if s.programme_record {
                "Stop recording"
            } else {
                "Record the programme audio to a .wav"
            })
            .clicked()
        {
            s.programme_record = !s.programme_record;
        }
    });
    for (k, &db) in p.levels_db.iter().enumerate() {
        ui.horizontal(|ui| {
            let name = match (p.levels_db.len(), k) {
                (1, _) => "M",
                (_, 0) => "L",
                _ => "R",
            };
            ui.label(RichText::new(name).monospace());
            level_bar(ui, db);
            ui.label(RichText::new(format!("{db:5.0} dB")).small());
        });
    }
    if let Some(au) = &p.audio {
        let st = au.status();
        ui.label(
            RichText::new(format!(
                "playing · {:?} · buffer {} ms",
                st.state, st.buffer_ms
            ))
            .small()
            .weak(),
        );
    }
    if let Some(err) = &p.error {
        ui.colored_label(Color32::from_rgb(230, 110, 110), err);
    }
    if let Some((path, bytes)) = &p.record_file {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
        let txt = format!("{} ({})", name.unwrap_or_default(), format::bytes(*bytes));
        if p.recording {
            ui.colored_label(Color32::from_rgb(230, 90, 90), format!("● {txt}"));
        } else {
            ui.label(RichText::new(format!("{txt}, stopped")).small());
        }
    }
    if s != v.settings {
        actions.push(Action::Update(v.id, s));
    }
}

fn e1_card(ui: &mut Ui, e: &decsat_engine::E1View, v: &UiVfo, actions: &mut Vec<Action>) {
    ui.add_space(6.0);
    let g728 = e.voice.iter().any(|v| !v.is_empty());
    ui.horizontal(|ui| {
        let codec = if g728 { "G.728" } else { "G.711 A-law" };
        ui.label(RichText::new(format!("Voice: {} ({codec})", e.source)).strong());
        if e.playing.is_some() {
            volume_control(ui);
        }
    });
    let st = &e.stats;
    ui.label(
        RichText::new(match e.packets {
            Some((n, lost)) => format!("{n} timeslot packets · {lost} lost"),
            None => format!(
                "{} · {} frames · {} FAS errors{}",
                if st.locked {
                    "frame aligned"
                } else {
                    "looking for frame alignment"
                },
                st.frames,
                st.fas_errors,
                if st.cas { " · CAS in TS16" } else { "" }
            ),
        })
        .small(),
    );
    if let Some(err) = &e.error {
        ui.colored_label(Color32::from_rgb(230, 110, 110), err);
    }
    let mixing = e.playing == Some(decsat_engine::VOICE_MIX);
    let one_at_a_time = decsat_engine::floor::hold().is_some();
    if let Some(a) = &e.audio {
        let s = a.status();
        let what = match (mixing, e.on_air) {
            (true, Some(ch)) => {
                let name = e
                    .rows
                    .iter()
                    .find(|r| r.0 == ch)
                    .map(|r| r.1.trim().to_string());
                format!("{} on air", name.unwrap_or_else(|| format!("ch {ch}")))
            }
            (true, None) if one_at_a_time => "every G.728 channel, one voice at a time".into(),
            (true, None) => "every G.728 channel".into(),
            (false, _) => format!("TS {}", e.playing.unwrap_or_default()),
        };
        ui.label(
            RichText::new(format!(
                "playing {what} · {:?} · buffer {} ms",
                s.state, s.buffer_ms
            ))
            .small()
            .weak(),
        );
    }
    if let Some((path, bytes)) = &e.record_file {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
        let txt = format!("{} ({})", name.unwrap_or_default(), format::bytes(*bytes));
        if e.recording.is_some() {
            ui.colored_label(Color32::from_rgb(230, 90, 90), format!("● {txt}"));
        } else {
            ui.label(RichText::new(format!("{txt}, stopped")).small());
        }
    }
    if e.levels_db.len() < 32 {
        ui.label(RichText::new("measuring the timeslots…").weak());
        return;
    }
    let (mut play, mut rec) = (v.settings.e1_play, v.settings.e1_record);
    let mut auto = v.settings.voice_auto;
    egui::ScrollArea::vertical()
        .id_salt(("e1_slots", v.id))
        .max_height(320.0)
        .show(ui, |ui| {
            egui::Grid::new(("e1_grid", v.id))
                .num_columns(5)
                .striped(true)
                .show(ui, |ui| {
                    // D&I++ carries n timeslots, shown as channels 1..=n
                    // (which E1 timeslots they were is not sent); packets
                    // the channels they name.
                    for (ts, name) in &e.rows {
                        let ts = *ts;
                        let db = e.levels_db[ts as usize];
                        ui.label(RichText::new(name).monospace());
                        level_bar(ui, db);
                        use decsat_engine::E1Coding as Coding;
                        let coding = e.coding.get(ts as usize).copied().unwrap_or_default();
                        let voice = e.voice.get(ts as usize).map_or(&[][..], Vec::as_slice);
                        let bits = |lanes: &mut dyn Iterator<Item = &(u8, bool)>| {
                            lanes
                                .map(|(b, _)| format!("{b}–{}", b + 1))
                                .collect::<Vec<_>>()
                                .join(", ")
                        };
                        let talking = voice.iter().any(|v| v.1);
                        // Several channels in one timeslot: which speak.
                        let codec = match voice.len() {
                            0 | 1 => "G.728".to_string(),
                            n => format!("{n} × G.728"),
                        };
                        let speech = if voice.len() > 1 {
                            format!("speech in {}", bits(&mut voice.iter().filter(|v| v.1)))
                        } else {
                            "speech".into()
                        };
                        let what = if ts == 16 && st.cas {
                            "signalling".to_string()
                        } else if !voice.is_empty() {
                            // Several channels: the one heard (one at a
                            // time, as across carriers).
                            let lane = e
                                .lane_heard
                                .get(ts as usize)
                                .copied()
                                .flatten()
                                .map_or(String::new(), |b| format!(" {b}–{}", b + 1));
                            match (talking, mixing && one_at_a_time) {
                                (true, true) if e.on_air == Some(ts) => {
                                    format!("{codec} {speech} · on air{lane}")
                                }
                                (true, true) => format!("{codec} {speech} · waiting"),
                                (true, false) if !lane.is_empty() => {
                                    format!("{codec} {speech} · hearing{lane}")
                                }
                                (true, false) => format!("{codec} {speech}"),
                                (false, _) => format!("{codec}, silent"),
                            }
                        } else if db < -60.0 {
                            "idle".into()
                        } else if matches!(coding, Coding::SubRate(_)) {
                            "not G.711".into()
                        } else if coding == Coding::Steady {
                            "steady".into()
                        } else if db > -12.0 {
                            "data?".into()
                        } else {
                            "active".into()
                        };
                        let label = ui.label(RichText::new(format!("{db:5.0} dB {what}")).small());
                        if !voice.is_empty() {
                            label.on_hover_text(format!(
                                "G.728 LD-CELP voice (16 kbit/s) in bits {}, framed by a sync bit in each codeword (G.728 §3.11). ▶ and ● play and record it decoded{}.",
                                bits(&mut voice.iter()),
                                if voice.len() > 1 {
                                    ", one channel heard at a time (the voice floor; all mixed with \
                                     its hold off)"
                                } else {
                                    ""
                                }
                            ));
                        } else if let Coding::SubRate(mask) = coding {
                            label.on_hover_text(format!(
                                "Only bits {} change and the sign bit never does, so this is not G.711 audio: sub-rate channels (I.460) or compressed voice. Played as A-law it sounds like digital noise.",
                                Coding::bits_text(mask)
                            ));
                        } else if coding == Coding::Steady && db >= -60.0 {
                            label.on_hover_text(
                                "Every bit repeats each millisecond: an idle pattern, or a steady test tone.",
                            );
                        }
                        // Playing because G.728 speech was found (the CDM-600
                        // voice preset): ⏹ turns that off for this VFO.
                        let auto_on = play.is_none()
                            && (e.playing == Some(ts) || (mixing && !voice.is_empty()));
                        let on = play == Some(ts) || auto_on;
                        if ui
                            .small_button(if on { "⏹" } else { "▶" })
                            .on_hover_text(if on { "Stop" } else { "Listen" })
                            .clicked()
                        {
                            if auto_on {
                                auto = false;
                            } else {
                                play = if on { None } else { Some(ts) };
                            }
                        }
                        let recording = rec == Some(ts);
                        if ui
                            .small_button(if recording { "⏹" } else { "●" })
                            .on_hover_text(if recording {
                                "Stop recording"
                            } else {
                                "Record this timeslot to a .wav"
                            })
                            .clicked()
                        {
                            rec = if recording { None } else { Some(ts) };
                        }
                        ui.end_row();
                    }
                });
        });
    if play != v.settings.e1_play || rec != v.settings.e1_record || auto != v.settings.voice_auto {
        let mut s = v.settings.clone();
        s.e1_play = play;
        s.e1_record = rec;
        s.voice_auto = auto;
        actions.push(Action::Update(v.id, s));
    }
}

/// One thin level bar on a 70 dB scale.
fn level_bar(ui: &mut Ui, db: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(80.0, 8.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(2), Color32::from_gray(40));
    let frac = ((db + 70.0) / 70.0).clamp(0.0, 1.0);
    let bar = egui::Rect::from_min_size(rect.min, vec2(rect.width() * frac, rect.height()));
    let col = if db > -12.0 {
        Color32::from_rgb(230, 150, 90)
    } else if db > -60.0 {
        Color32::from_rgb(110, 220, 110)
    } else {
        Color32::from_gray(90)
    };
    p.rect_filled(bar, CornerRadius::same(2), col);
}

/// Text in a decoder's output: the transport stream's payloads for the TS
/// decoders (MPE's IP included), the IP payloads for the IP one; a TPC
/// carrier's whichever it carries, or every reading of its bits while the
/// format is unknown.
fn data_text(ui: &mut Ui, f: &FecStats, decoder: DecoderKind) {
    let ts = f.ts.as_ref().map(|t| &t.text);
    let ip = f.gse.as_ref().map(|g| &g.text);
    if decoder.chain() != DecoderKind::Dvbs2Ip
        && let Some(t) = ts
    {
        byte_text_card(ui, t, "Text in the transport stream", "ts");
    }
    if let Some(t) = ip {
        byte_text_card(ui, t, "Text in the IP packets", "ip");
    }
    if ts.is_none()
        && ip.is_none()
        && let Some(t) = &f.text
    {
        text_card(ui, t);
    }
}

/// Text found in decoded bytes: what recurs, and the latest long strings.
fn byte_text_card(ui: &mut Ui, t: &decsat_engine::ByteTextView, title: &str, salt: &str) {
    ui.add_space(6.0);
    ui.label(RichText::new(title).strong());
    if t.repeated.is_empty() && t.recent.is_empty() {
        ui.label(RichText::new(format!("none yet in {}", format::bytes(t.bytes))).weak());
        return;
    }
    if !t.repeated.is_empty() {
        ui.label(RichText::new("recurring").small());
        egui::ScrollArea::vertical()
            .id_salt(("text_repeated", salt))
            .max_height(160.0)
            .show(ui, |ui| {
                egui::Grid::new(("text_repeated_grid", salt))
                    .num_columns(2)
                    .show(ui, |ui| {
                        for (s, n) in &t.repeated {
                            ui.label(RichText::new(format!("×{n}")).small().weak());
                            // Cut to the panel: a long string in a grid
                            // cell widened the side panel over the waterfall.
                            ui.add(egui::Label::new(RichText::new(s).monospace()).truncate());
                            ui.end_row();
                        }
                    });
            });
    }
    if !t.recent.is_empty() {
        ui.label(RichText::new("latest long strings").small());
        egui::ScrollArea::vertical()
            .id_salt(("text_recent", salt))
            .max_height(140.0)
            .stick_to_bottom(true)
            .show(ui, |ui| {
                for s in &t.recent {
                    ui.label(RichText::new(s).monospace());
                }
            });
    }
}

/// Text found in a generic carrier's bits, live.
fn text_card(ui: &mut Ui, t: &decsat_engine::TextView) {
    ui.add_space(6.0);
    ui.label(RichText::new("Text (live)").strong());
    match &t.best {
        Some(how) => {
            ui.label(RichText::new(format!("read as: {how}")).small());
            egui::ScrollArea::vertical()
                .id_salt("text_strings")
                .max_height(180.0)
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    for s in &t.strings {
                        ui.label(RichText::new(s).monospace());
                    }
                });
        }
        None => {
            ui.label(
                RichText::new(format!(
                    "nothing stands out yet — {} read {} ways",
                    format::bytes(t.bytes),
                    t.readings
                ))
                .weak(),
            );
        }
    }
    if !t.candidates.is_empty() {
        egui::CollapsingHeader::new("Longest strings, any reading")
            .id_salt("text_candidates")
            .default_open(t.best.is_none())
            .show(ui, |ui| {
                for (how, s) in &t.candidates {
                    ui.label(RichText::new(s).monospace()).on_hover_text(how);
                }
            });
    }
}

/// A TPC VFO (TPC 2964, or Comtech TPC 7/8 once its UW is found): the
/// carrier, the frame sync and structure found, the turbo decoder, and
/// what the data carry.
fn tpc_card(ui: &mut Ui, st: &VfoStatus, kind: DecoderKind) {
    use decsat_engine::TpcCode as Code;
    let good = Color32::from_rgb(110, 220, 110);
    let wait = Color32::from_rgb(240, 200, 80);
    let f = st.fec.as_ref();
    let t = f.and_then(|f| f.tpc.as_ref());
    // Until a UW is found, both codes are looked for.
    let code = t.and_then(|t| t.code);
    let name = match code {
        Some(Code::Comtech78) => "Comtech TPC 7/8 (16K block)",
        Some(Code::Tpc2964) => "TPC 2964 (IESS-315)",
        Some(Code::Comtech8Qam) => "Comtech 8QAM rate 0.8",
        Some(Code::Comtech16Qam) => "Comtech 16QAM frame",
        None => "TPC 2964 (IESS-315) or Comtech TPC 7/8",
    };
    ui.add_space(6.0);
    ui.label(
        RichText::new(if kind == DecoderKind::Cdm570Trunk {
            format!("Comtech CDM-570L trunk · {name}")
        } else {
            name.to_string()
        })
        .strong(),
    );
    egui::Grid::new("tpc").num_columns(2).show(ui, |ui| {
        ui.label("Unique word");
        match t {
            Some(t) if t.uw_locked => ui.colored_label(
                good,
                format!(
                    "{} · {}{}",
                    match (code, t.uw.as_deref()) {
                        // The user's UW, or one found blind.
                        (_, Some(uw)) => uw.to_string(),
                        (Some(Code::Comtech78), _) => "F8DD4258h every 16 320 bits".into(),
                        (Some(Code::Comtech8Qam | Code::Comtech16Qam), _) => {
                            "52 symbols every 2092".into()
                        }
                        _ => "F50B8h every 2964 bits".into(),
                    },
                    t.orientation.as_deref().unwrap_or("?"),
                    if t.uw_misses > 0 {
                        format!(" · {} missed", t.uw_misses)
                    } else {
                        String::new()
                    }
                ),
            ),
            _ => ui.colored_label(wait, "searching…"),
        };
        ui.end_row();
        ui.label("Structure");
        match t {
            Some(t) if t.code == Some(Code::Comtech16Qam) => {
                ui.label(t.structure.as_deref().unwrap_or_default());
            }
            Some(t) if t.code == Some(Code::Comtech8Qam) => {
                ui.label(t.structure.as_deref().unwrap_or_default())
                    .on_hover_text(
                        "Measured from a live carrier: the data region obeys the V.35-scrambled \
                     idle pattern's recurrence, the last 408 symbols of each frame do not.",
                    );
            }
            Some(t) if t.structure.is_some() => {
                ui.label(t.structure.as_deref().unwrap_or_default())
                    .on_hover_text(format!(
                        "Found from the signal: {:.0}% of rows and columns were codewords \
                         as received. IESS-315 leaves the code's layout to the modem.",
                        t.fit * 100.0
                    ));
            }
            Some(t) if t.uw_locked => {
                ui.colored_label(
                    wait,
                    format!("identifying… (best fit {:.0}%)", t.fit * 100.0),
                );
            }
            _ => {
                ui.label("—");
            }
        }
        ui.end_row();
        if let Some(t) = t.filter(|t| t.code == Some(Code::Comtech16Qam)) {
            // Found and counted only.
            ui.label("Decoding");
            ui.colored_label(
                wait,
                format!(
                    "{} frames · bit labels and FEC not known · UW {:.1}% right",
                    t.frames,
                    t.fit * 100.0
                ),
            );
            ui.end_row();
        } else if let Some(t) = t.filter(|t| t.code == Some(Code::Comtech8Qam)) {
            // Framed only: the parity's code is not known, so the data go
            // on as received.
            ui.label("Decoding");
            ui.colored_label(
                wait,
                format!(
                    "{} frames · FEC not decoded (code unknown) · UW {:.1}% right",
                    t.frames,
                    t.fit * 100.0
                ),
            )
            .on_hover_text(
                "The parity bits' code could not be found from an idle carrier; the data \
                 bits are passed on with the channel's errors.",
            );
            ui.end_row();
        } else if let Some(t) = t.filter(|t| t.structure.is_some()) {
            ui.label("Decoding");
            ui.colored_label(
                if t.failed == 0 { good } else { wait },
                format!(
                    "{} frames · {} failed · channel BER {:.1e}",
                    t.decoded + t.failed,
                    t.failed,
                    t.channel_ber()
                ),
            );
            ui.end_row();
        }
        payload_rows(ui, f);
    });
}

/// A coded modem's payload (TPC 2964, FastLink): what the data carry, their
/// rate and the data file, as rows of the caller's grid.
fn payload_rows(ui: &mut Ui, f: Option<&FecStats>) {
    let wait = Color32::from_rgb(240, 200, 80);
    if let Some(p) = f.and_then(|f| f.payload.as_ref()) {
        ui.label("Payload");
        match &p.found {
            Some(how) => {
                ui.label(how);
            }
            None => {
                ui.colored_label(
                    wait,
                    format!("not recognised yet ({} frames looked at)", p.probed),
                )
                .on_hover_text(
                    "HDLC (IP), MPEG-TS, E1 and D&I++ are tried under each descrambler. \
                     Recording writes the data as they are meanwhile.",
                );
            }
        }
        ui.end_row();
        if let Some(e) = &p.paradise {
            ui.label("Framing");
            ui.label(format!(
                "{} · {} groups · {} FAW errors · ESC busy {:.1} %",
                if e.locked { "aligned" } else { "searching" },
                e.groups,
                e.faw_errors,
                100.0 * e.esc_busy as f64 / e.groups.max(1) as f64
            ))
            .on_hover_text(
                "Paradise closed network + ESC: an overhead octet after every 20 data \
                 octets; FAW 98h every 672 bits; the ESC bits ride in the overhead.",
            );
            ui.end_row();
        }
        if let Some(e) = &p.ibs {
            let hex = |v: &[u8; 4]| {
                v.iter()
                    .map(|b| format!("{b:02X}"))
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            ui.label("Framing");
            ui.label(format!(
                "IBS {} · {} frames · overhead {} · service bits {}",
                if e.locked { "aligned" } else { "searching" },
                e.frames,
                hex(&e.cycle),
                hex(&e.varying)
            ))
            .on_hover_text(
                "IESS-309 IBS/SMS: one overhead octet in every 16 (128-bit frames, \
                 120 data bits), the overhead in a four-frame cycle; the service bits \
                 are those seen to change (ESC, alarms).",
            );
            ui.end_row();
        }
        if let Some(b) = &p.bsc {
            ui.label("BSC");
            ui.label(format!(
                "{} blocks · {} bad BCC{}",
                b.blocks,
                b.bad,
                if b.inverted { " · line inverted" } else { "" }
            ))
            .on_hover_text(format!(
                "IBM bisync: SYN SYN, SOH heading, DLE STX text DLE ETX, a 16-bit BCC \
                 ({}). Differential decoding plus an inverted line = NRZI.",
                b.bcc.map_or("none yet", |c| c.describe())
            ));
            ui.end_row();
        }
        if let Some(e) = &p.edmac {
            ui.label("Framing");
            ui.label(format!(
                "{} {} · {} frames · {} misaligned · {} user bits",
                e.mode.name(),
                if e.locked { "aligned" } else { "searching" },
                e.frames,
                e.misses,
                e.user_bits
            ))
            .on_hover_text(format!(
                "Comtech {}: {} frame bits, {} user bits. Four 9-bit overhead groups \
                 follow the first four 192-bit slots; the final slot is contiguous.",
                e.mode.name(),
                e.mode.frame_bits(),
                e.mode.data_bits()
            ));
            ui.end_row();
            if e.mode.is_long() {
                ui.label("User descrambler");
                ui.label(
                    p.edmac_descrambler
                        .as_deref()
                        .unwrap_or("searching (modem framing is locked separately)"),
                );
                ui.end_row();
            }
        }
        if let Some(k) = &p.packets {
            ui.label("Packets");
            ui.label(format!(
                "{} Ethernet frames · {} rebuilt · {} compressed not rebuilt",
                k.frames,
                k.rebuilt,
                k.not_rebuilt + k.no_context
            ))
            .on_hover_text(format!(
                "Bridged Ethernet in 258-byte packet blocks (a 4-byte word with a \
                 pointer, 254 packet bytes). Whole frames set up header-compression \
                 contexts ({} so far); compressed UDP packets are rebuilt from them \
                 and their UDP checksum checked ({} failed). Not rebuilt: {} with \
                 flags not understood or a non-UDP context, {} before their context \
                 was seen. {} blocks, {} bad words, {} packets that made no sense.",
                k.contexts,
                k.checksum_failed,
                k.not_rebuilt,
                k.no_context,
                k.blocks,
                k.bad_words,
                k.bad
            ));
            ui.end_row();
        }
        if p.hdlc_good + p.hdlc_bad + p.hdlc_flags > 0 {
            ui.label("HDLC");
            ui.label(format!(
                "{} valid packets · {} rejected · {} flags ({} idle)",
                p.hdlc_good, p.hdlc_bad, p.hdlc_flags, p.hdlc_idle_flags
            ));
            ui.end_row();
        }
    }
    if let Some(r) = f.and_then(|f| f.modem_rates.as_ref()) {
        ui.label("FEC throughput");
        ui.label(format!(
            "{:.2} frames/s · {}",
            r.fec_frames_per_second,
            format::bitrate(r.information_bps)
        ));
        ui.end_row();
        if f.and_then(|f| f.payload.as_ref())
            .is_some_and(|p| p.edmac.is_some())
        {
            ui.label("User throughput");
            ui.label(format!(
                "{:.2} modem frames/s · {} (idle included)",
                r.edmac_frames_per_second,
                format::bitrate(r.user_bps)
            ));
            ui.end_row();
        }
    }
    if let Some((path, bits)) = f.and_then(|f| f.user_file.as_ref()) {
        ui.label("User bit file");
        ui.label(format!("{} · {bits} bits", path.file_name().unwrap_or_default().to_string_lossy()))
            .on_hover_text("One 0/1 byte per user bit, after EDMAC overhead removal and before inner descrambling. Written live on Record.");
        ui.end_row();
    }
    if let Some(f) = f
        && f.payload_bps > 0.0
        && f.modem_rates.is_none()
    {
        ui.label("Data rate");
        ui.label(format::bitrate(f.payload_bps));
        ui.end_row();
    }
    if let Some((path, bytes)) = f.and_then(|f| f.raw_file.as_ref()) {
        ui.label("Data file");
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
        let txt = format!("{} ({})", name.unwrap_or_default(), format::bytes(*bytes));
        if f.is_some_and(|f| f.raw_active) {
            ui.colored_label(Color32::from_rgb(230, 90, 90), format!("● {txt}"));
        } else {
            ui.label(format!("{txt}, stopped"));
        }
        ui.end_row();
    }
}

/// A DVB-CID VFO: the despreader, and what the identifier says.
/// The Intelsat 19 outbound: its frames and load, what its packets are,
/// and the call signalling as it comes (newest first).
fn is19_card(ui: &mut Ui, o: &decsat_engine::is19::OutboundView, id: VfoId) {
    use decsat_engine::is19::{self, PacketKind};
    let good = Color32::from_rgb(110, 220, 110);
    let wait = Color32::from_rgb(240, 200, 80);
    let s = &o.stats;
    let f = &s.framer;
    ui.add_space(6.0);
    ui.label(RichText::new("Intelsat 19 DAMA outbound (102.4 kBd QPSK)").strong())
        .on_hover_text(
            "Measured on a recording, vendor unknown: 40 112-symbol frames (0.392 s) opening \
             with a 176-symbol sync word, a pilot every 16 symbols, 52 sub-frames of 960 \
             information bits (a rate-⅔ code, not decoded), scrambled with \
             1 + x² + x⁸ + x¹³ + x¹⁶; packets between runs of fill. What the packets mean \
             comes from their timing against the calls' carriers.",
        );
    egui::Grid::new(("is19", id)).num_columns(2).show(ui, |ui| {
        ui.label("Frames");
        if f.frames == 0 {
            ui.colored_label(wait, "looking for the sync word…");
        } else {
            ui.colored_label(
                if f.locked { good } else { wait },
                format!(
                    "{} · {} sync words missed · {} sub-frames read across slips · {} dropped",
                    f.frames, f.uw_misses, f.slips_repaired, f.bad_subframes
                ),
            )
            .on_hover_text(
                "The pilots' signs are the same every frame: learnt once, they give each \
                 sub-frame its orientation, so a 90° carrier slip part-way through a frame \
                 is put right. A sub-frame whose pilots fit no orientation (interference, \
                 or the slip itself) is dropped.",
            );
        }
        ui.end_row();
        if f.frames > 0 {
            ui.label("Load");
            let capacity = is19::FRAME_INFO_BITS as f64 / is19::FRAME_SECONDS;
            ui.label(format!(
                "{:.0} % of {} (the rest idle fill)",
                100.0 * s.load(),
                format::bitrate(capacity)
            ));
            ui.end_row();
            ui.label("Traffic");
            ui.label(format!(
                "{} packets of 275 bytes · {}",
                s.count(PacketKind::Traffic),
                format::bitrate(s.traffic_bits as f64 / s.seconds.max(1e-9))
            ));
            ui.end_row();
            ui.label("Other packets");
            let others: Vec<String> = PacketKind::ALL
                .iter()
                .filter(|&&k| k != PacketKind::Traffic && s.count(k) > 0)
                .map(|&k| format!("{} {}", k.name(), s.count(k)))
                .collect();
            ui.label(if others.is_empty() {
                "none yet".to_string()
            } else {
                others.join(" · ")
            });
            ui.end_row();
        }
    });
    if f.frames == 0 {
        return;
    }
    ui.add_space(4.0);
    ui.label(RichText::new("Calls").strong()).on_hover_text(
        "Each call as its channel assignments name it: the calling terminal and the \
         call channel it transmits on, the called terminal and its channel (the two \
         ends' assignments go out on the outbounds that serve them, so one outbound \
         may show only one end). Call channels are numbered up from the lowest of \
         the call carriers, 6.16 kHz apart, a call taking an even one and the next: \
         on 2026-10-15 channel 0 was at 12 335.436 GHz.",
    );
    if o.calls.is_empty() {
        ui.label(RichText::new("none yet").weak());
    } else {
        let term = |t: Option<u32>| t.map_or("?".to_string(), |t| format!("{t:08x}"));
        let ch = |c: Option<u8>| c.map_or("?".to_string(), |c| format!("ch {c}"));
        egui::Grid::new(("is19_calls", id))
            .num_columns(4)
            .spacing([18.0, 2.0])
            .striped(true)
            .show(ui, |ui| {
                ui.label(RichText::new("time").small().weak());
                ui.label(RichText::new("call").small().weak());
                ui.label(RichText::new("calling terminal").small().weak());
                ui.label(RichText::new("called terminal").small().weak());
                ui.end_row();
                for c in o.calls.iter().rev().take(12) {
                    ui.label(RichText::new(format!("{:.2} s", c.t_s)).monospace());
                    ui.label(c.call_ref.to_string());
                    ui.label(
                        RichText::new(format!("{} · {}", term(c.calling), ch(c.calling_tx)))
                            .monospace(),
                    );
                    ui.label(
                        RichText::new(format!("{} · {}", term(c.called), ch(c.called_tx)))
                            .monospace(),
                    );
                    ui.end_row();
                }
            });
    }
    ui.add_space(4.0);
    ui.label(RichText::new("Call signalling").strong())
        .on_hover_text(
            "A request ack goes out ~0.37 s after a terminal's request burst on the call \
         channels; an assignment ~0.42 s before a call's two carriers key up (one on \
         each outbound). Times: seconds since the decoder started.",
        );
    if o.events.is_empty() {
        ui.label(RichText::new("none yet").weak());
    } else {
        egui::ScrollArea::vertical()
            .id_salt(("is19_events", id))
            .max_height(220.0)
            .show(ui, |ui| {
                egui::Grid::new(("is19_events_grid", id))
                    .num_columns(2)
                    .striped(true)
                    .show(ui, |ui| {
                        for e in o.events.iter().rev() {
                            ui.label(RichText::new(format!("{:.2} s", e.t_s)).monospace());
                            let colour = if e.kind == PacketKind::Assignment {
                                good
                            } else {
                                wait
                            };
                            ui.colored_label(colour, e.describe())
                                .on_hover_text(RichText::new(&e.hex).monospace());
                            ui.end_row();
                        }
                    });
            });
    }
    egui::CollapsingHeader::new("Recent control packets")
        .id_salt(("is19_recent", id))
        .show(ui, |ui| {
            egui::Grid::new(("is19_recent_grid", id))
                .num_columns(4)
                .striped(true)
                .show(ui, |ui| {
                    for p in o.recent.iter().rev() {
                        ui.label(RichText::new(format!("{:.2} s", p.t_s)).monospace());
                        ui.label(p.kind.name());
                        ui.label(format!(
                            "{} · {} B",
                            p.type_code.map_or("?".into(), |t| format!("{t:02X}h")),
                            p.bytes()
                        ));
                        let hex = p.hex();
                        let short: String = hex.chars().take(48).collect();
                        ui.label(RichText::new(short).monospace().small())
                            .on_hover_text(RichText::new(hex).monospace());
                        ui.end_row();
                    }
                });
        });
}

fn cid_card(ui: &mut Ui, c: &decsat_engine::CidView) {
    use decsat_engine::cid;
    let good = Color32::from_rgb(110, 220, 110);
    let wait = Color32::from_rgb(240, 200, 80);
    let s = &c.stats;
    ui.add_space(6.0);
    ui.label(RichText::new("Carrier ID (DVB-CID, ETSI TS 103 129)").strong());
    egui::Grid::new("cid").num_columns(2).show(ui, |ui| {
        ui.label("Host carrier");
        ui.label(format!(
            "{} → {:.0} kchip/s",
            format::rate(c.host_symbol_rate),
            c.chip_rate / 1e3
        ));
        ui.end_row();
        if !c.wide_enough {
            ui.label("");
            ui.colored_label(
                wait,
                format!(
                    "widen the VFO to {} for the CID's whole band",
                    format::freq(1.35 * c.chip_rate)
                ),
            );
            ui.end_row();
        }
        ui.label("Spreading code");
        if s.acquired {
            ui.colored_label(
                good,
                format!(
                    "found · {:+.1} Hz from the carrier's centre · {:.1} dB a bit",
                    s.offset_hz, s.snr_db
                ),
            );
        } else {
            ui.colored_label(
                wait,
                format!(
                    "searching… ({} tries{})",
                    s.searches,
                    if c.low_snr { ", low-SNR mode" } else { "" }
                ),
            )
            .on_hover_text(
                "4096 chips a bit, ±1.7 kHz around the carrier's centre. A CID sits \
                     27.5 dB under its carrier; a frame takes 976 bits (36 s at \
                     112 kchip/s, 18 s at 224).",
            );
        }
        ui.end_row();
        if s.acquired {
            ui.label("Frames");
            ui.label(format!(
                "{} decoded · {} failed · {} bits",
                s.frames, s.bad_frames, s.bits
            ));
            ui.end_row();
        }
        if let Some(ppm) = s.clock_ppm.filter(|_| s.acquired) {
            ui.label("Chip clock");
            ui.label(format!("{ppm:+.1} ppm against ours"))
                .on_hover_text(
                    "The CID's chip rate against the receiver's clock, from the timing \
                     loop: mostly the SDR's own clock error. Normal mode copes with about \
                     ±12 ppm, low-SNR mode about ±8.",
                );
            ui.end_row();
        }
        let r = &s.report;
        if let Some(g) = r.guid {
            ui.label("Identifier");
            ui.label(RichText::new(cid::guid_text(g)).monospace().strong());
            ui.end_row();
            if let Some(mac) = cid::guid_mac(g) {
                ui.label("MAC");
                ui.label(RichText::new(mac).monospace());
                ui.end_row();
                if let Some(v) = cid::guid_vendor(g) {
                    ui.label("Maker");
                    ui.label(v).on_hover_text(
                        "From the MAC address's OUI, in a short built-in list of \
                         satellite-modem and common network makers (not the full IEEE \
                         registry).",
                    );
                    ui.end_row();
                }
            }
        }
        if let (Some(lat), Some(lon)) = (r.latitude(), r.longitude()) {
            ui.label("Position");
            ui.label(format!(
                "{:.4}° {} {:.4}° {}",
                lat.abs(),
                if lat < 0.0 { "S" } else { "N" },
                lon.abs(),
                if lon < 0.0 { "W" } else { "E" }
            ));
            ui.end_row();
        }
        if let Some(t) = r.telephone() {
            ui.label("Telephone");
            ui.label(t);
            ui.end_row();
        }
        if let Some(t) = r.user_text() {
            ui.label("Text");
            ui.label(RichText::new(t).monospace());
            ui.end_row();
        }
        if s.scrambler == Some(cid::ScramblerOrder::Reversed) {
            ui.label("");
            ui.label(
                RichText::new("(scrambler register read right to left)")
                    .small()
                    .weak(),
            );
            ui.end_row();
        }
    });
    if !s.live.bits.is_empty() {
        egui::CollapsingHeader::new("Live")
            .id_salt("cid_live")
            .default_open(true)
            .show(ui, |ui| cid_live(ui, &s.live, c.chip_rate));
    }
    // `as_deref` turns the `Option<Arc<CidSearch>>` into an
    // `Option<&CidSearch>`, borrowing through the pointer.
    if let Some(m) = s.search.as_deref() {
        egui::CollapsingHeader::new("Code search")
            .id_salt("cid_search")
            .default_open(!s.acquired)
            .show(ui, |ui| cid_search(ui, m, s.acquired));
    }
}

/// The CID's tracking as it runs, as instrument panels: the despread bits
/// and their differential products as constellations, the early, prompt
/// and late correlators on the code's correlation peak, SNR and frequency
/// over the last 256 bits, the last frame's worth of soft bits, and where
/// the frame sync stands.
fn cid_live(ui: &mut Ui, lv: &decsat_engine::cid::CidLive, chip_rate: f64) {
    use decsat_engine::cid::{CHIPS, FRAME_BITS, LIVE_BITS, REPEAT};
    let gap = ui.spacing().item_spacing.x;
    let side = ((ui.available_width() - 2.0 * gap) / 3.0).clamp(90.0, 170.0);
    ui.horizontal(|ui| {
        scope_constellation(ui, "Despread bits", &lv.bits, side, scope::TRACE);
        scope_constellation(ui, "Bit × previous", &lv.diffs, side, scope::LOCK);
        scope_epl(ui, lv.epl, side);
    });
    let bit_s = CHIPS as f64 / chip_rate;
    let span = format!("last {:.1} s", LIVE_BITS as f64 * bit_s);
    if let (Some(&snr), Some(&f)) = (lv.snr_db.last(), lv.freq_hz.last()) {
        scope_strip(
            ui,
            &format!("Despread SNR · {span}"),
            &format!("{snr:.1} dB"),
            &lv.snr_db,
            LIVE_BITS,
            scope::LOCK,
            4.0,
        );
        scope_strip(
            ui,
            &format!("CID frequency · {span}"),
            &format!("{f:+.1} Hz"),
            &lv.freq_hz,
            LIVE_BITS,
            scope::TRACE,
            4.0,
        );
    }
    scope_bits(ui, &lv.soft, FRAME_BITS);
    let frame_s = (REPEAT * FRAME_BITS) as f64 * bit_s;
    scope_frame_sync(ui, lv, frame_s as f32, REPEAT);
}

/// The instrument panels' colours: one hue a quantity, kept muted.
mod scope {
    use eframe::egui::Color32;
    /// Data.
    pub const TRACE: Color32 = Color32::from_rgb(86, 182, 236);
    /// In lock; the prompt correlator.
    pub const LOCK: Color32 = Color32::from_rgb(98, 200, 140);
    /// Early and late correlators; waiting.
    pub const MARK: Color32 = Color32::from_rgb(232, 176, 72);
    pub const GRID: Color32 = Color32::from_gray(48);
    pub const AXIS: Color32 = Color32::from_gray(76);
    pub const REF: Color32 = Color32::from_gray(128);
}

/// An instrument panel `size` big: a dark face, a hairline frame, the title
/// at the top left and a reading at the top right. Returns the painter and
/// the area left for the plot.
fn scope_panel(
    ui: &mut Ui,
    size: egui::Vec2,
    title: &str,
    reading: &str,
) -> (egui::Painter, egui::Rect) {
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let painter = ui.painter_at(rect);
    let v = ui.visuals();
    painter.rect_filled(rect, 3.0, v.extreme_bg_color);
    painter.rect_stroke(
        rect,
        3.0,
        (1.0, v.widgets.noninteractive.bg_stroke.color),
        egui::StrokeKind::Inside,
    );
    let font = egui::FontId::proportional(10.5);
    painter.text(
        rect.left_top() + vec2(7.0, 5.0),
        egui::Align2::LEFT_TOP,
        title,
        font.clone(),
        v.weak_text_color(),
    );
    painter.text(
        rect.right_top() + vec2(-7.0, 5.0),
        egui::Align2::RIGHT_TOP,
        reading,
        font,
        v.strong_text_color(),
    );
    let area = egui::Rect::from_min_max(rect.min + vec2(7.0, 21.0), rect.max - vec2(7.0, 7.0));
    (painter, area)
}

/// A BPSK constellation: axes, the unit circle and the two ideal points
/// as a graticule, the points fading with age (the newest marked), and the
/// Es/N0 (the MER against the nearer ideal point) as the reading.
fn scope_constellation(ui: &mut Ui, title: &str, pts: &[decsat_core::Iq], side: f32, c: Color32) {
    const FULL: f32 = 1.8;
    let err: f32 = pts
        .iter()
        .map(|z| (z.re - z.re.signum()).powi(2) + z.im.powi(2))
        .sum();
    let reading = if pts.is_empty() {
        String::new()
    } else {
        format!(
            "Es/N0 {:.1} dB",
            10.0 * (pts.len() as f32 / err.max(1e-9)).log10()
        )
    };
    let (painter, area) = scope_panel(ui, vec2(side, side + 14.0), title, &reading);
    let r = area.width().min(area.height()) / 2.0;
    let o = area.center();
    let k = r / FULL;
    let at = |re: f32, im: f32| {
        egui::pos2(
            o.x + re.clamp(-FULL, FULL) * k,
            o.y - im.clamp(-FULL, FULL) * k,
        )
    };
    painter.line_segment([at(-FULL, 0.0), at(FULL, 0.0)], (1.0, scope::AXIS));
    painter.line_segment([at(0.0, -FULL), at(0.0, FULL)], (1.0, scope::AXIS));
    painter.circle_stroke(o, k, (1.0, scope::GRID));
    for x in [-1.0, 1.0] {
        let p = at(x, 0.0);
        let s = 4.0;
        painter.line_segment([p - vec2(s, s), p + vec2(s, s)], (1.0, scope::REF));
        painter.line_segment([p - vec2(s, -s), p + vec2(s, -s)], (1.0, scope::REF));
    }
    let n = pts.len();
    for (i, z) in pts.iter().enumerate() {
        let age = (i + 1) as f32 / n as f32;
        let newest = i + 1 == n;
        painter.circle_filled(
            at(z.re, z.im),
            if newest { 2.8 } else { 1.6 },
            if newest {
                Color32::WHITE
            } else {
                c.gamma_multiply(0.12 + 0.88 * age * age)
            },
        );
    }
}

/// The early, prompt and late correlators (a quarter chip apart) as stems on
/// the code's ideal correlation triangle; the reading is the timing
/// discriminator (E − L)/(E + L), zero when centred.
fn scope_epl(ui: &mut Ui, epl: [f32; 3], side: f32) {
    const SPAN: f32 = 1.25;
    let disc = (epl[0] - epl[2]) / (epl[0] + epl[2]).max(1e-6);
    let (painter, area) = scope_panel(
        ui,
        vec2(side, side + 14.0),
        "Code tracking",
        &format!("E−L {disc:+.2}"),
    );
    let weak = ui.visuals().weak_text_color();
    let font = egui::FontId::proportional(10.0);
    let plot = egui::Rect::from_min_max(area.min, area.max - vec2(0.0, 14.0));
    let x_of = |tau: f32| plot.center().x + tau / SPAN * plot.width() / 2.0;
    let y_of = |v: f32| plot.bottom() - v.clamp(0.0, 1.2) / 1.2 * plot.height();
    for v in [0.5, 1.0] {
        painter.line_segment(
            [
                egui::pos2(plot.left(), y_of(v)),
                egui::pos2(plot.right(), y_of(v)),
            ],
            (1.0, scope::GRID),
        );
    }
    painter.line_segment(
        [
            egui::pos2(plot.left(), y_of(0.0)),
            egui::pos2(plot.right(), y_of(0.0)),
        ],
        (1.0, scope::AXIS),
    );
    let tri: Vec<egui::Pos2> = [-SPAN, -1.0, 0.0, 1.0, SPAN]
        .iter()
        .map(|&t| egui::pos2(x_of(t), y_of((1.0 - t.abs()).max(0.0))))
        .collect();
    painter.add(egui::Shape::line(tri, (1.0, scope::REF)));
    for (tau, label) in [(-1.0, "−1"), (1.0, "+1 chip")] {
        painter.text(
            egui::pos2(x_of(tau), plot.bottom() + 2.0),
            egui::Align2::CENTER_TOP,
            label,
            font.clone(),
            weak,
        );
    }
    for (tau, v, c, label) in [
        (-0.25, epl[0], scope::MARK, "E"),
        (0.0, epl[1], scope::LOCK, "P"),
        (0.25, epl[2], scope::MARK, "L"),
    ] {
        let (x, top) = (x_of(tau), y_of(v));
        painter.line_segment([egui::pos2(x, y_of(0.0)), egui::pos2(x, top)], (2.0, c));
        painter.circle_filled(egui::pos2(x, top), 3.0, c);
        painter.text(
            egui::pos2(x, top - 4.0),
            egui::Align2::CENTER_BOTTOM,
            label,
            font.clone(),
            c,
        );
    }
}

/// A strip chart, one value a bit, the newest at the right edge: three
/// labelled grid lines over the range shown (at least `min_span` tall).
fn scope_strip(
    ui: &mut Ui,
    title: &str,
    reading: &str,
    v: &[f32],
    cap: usize,
    c: Color32,
    min_span: f32,
) {
    let w = ui.available_width();
    let (painter, area) = scope_panel(ui, vec2(w, 78.0), title, reading);
    if v.is_empty() {
        return;
    }
    let weak = ui.visuals().weak_text_color();
    let font = egui::FontId::proportional(10.0);
    let (lo, hi) = v
        .iter()
        .fold((f32::MAX, f32::MIN), |(a, b), &x| (a.min(x), b.max(x)));
    let mid = 0.5 * (lo + hi);
    let half = (0.5 * (hi - lo) * 1.2).max(0.5 * min_span);
    let (lo, hi) = (mid - half, mid + half);
    let plot = egui::Rect::from_min_max(area.min, area.max - vec2(40.0, 0.0));
    let y_of = |x: f32| plot.bottom() - (x - lo) / (hi - lo) * plot.height();
    let digits = if hi - lo < 3.0 { 1 } else { 0 };
    for k in 0..3 {
        let val = lo + (hi - lo) * (0.1 + 0.4 * k as f32);
        let y = y_of(val);
        painter.line_segment(
            [egui::pos2(plot.left(), y), egui::pos2(plot.right(), y)],
            (1.0, scope::GRID),
        );
        painter.text(
            egui::pos2(plot.right() + 5.0, y),
            egui::Align2::LEFT_CENTER,
            format!("{val:.digits$}"),
            font.clone(),
            weak,
        );
    }
    let n = v.len();
    let dx = plot.width() / (cap.max(2) - 1) as f32;
    let line: Vec<egui::Pos2> = v
        .iter()
        .enumerate()
        .map(|(i, &x)| egui::pos2(plot.right() - (n - 1 - i) as f32 * dx, y_of(x)))
        .collect();
    let last = *line.last().expect("not empty");
    painter.add(egui::Shape::line(line, (1.5, c)));
    painter.circle_filled(last, 2.5, c);
}

/// The last frame's worth of soft bits as a bar code about a centre line:
/// up a 1, down a 0, the bar's height the bit's confidence.
fn scope_bits(ui: &mut Ui, soft: &[f32], cap: usize) {
    let w = ui.available_width();
    let ones = soft.iter().filter(|&&s| s < 0.0).count();
    let (painter, area) = scope_panel(
        ui,
        vec2(w, 58.0),
        &format!("Soft bits · last {cap}"),
        &format!("{ones} ones"),
    );
    let mid = area.center().y;
    let half = area.height() / 2.0;
    painter.line_segment(
        [egui::pos2(area.left(), mid), egui::pos2(area.right(), mid)],
        (1.0, scope::AXIS),
    );
    let bw = area.width() / cap as f32;
    let x0 = area.right() - soft.len() as f32 * bw;
    for (i, &s) in soft.iter().enumerate() {
        // The differential product over the bit power: about ±1; a
        // negative one is a 1 (the bit turned the phase over).
        let h = (s.abs() / 1.5).min(1.0) * half;
        let x = x0 + i as f32 * bw;
        let (y0, y1) = if s < 0.0 {
            (mid - h, mid)
        } else {
            (mid, mid + h)
        };
        painter.rect_filled(
            egui::Rect::from_min_max(
                egui::pos2(x + 0.15 * bw, y0),
                egui::pos2(x + (0.85 * bw).max(0.15 * bw + 1.0), y1),
            ),
            0.0,
            scope::TRACE.gamma_multiply(0.35 + 0.65 * h / half),
        );
    }
}

/// Frame sync: the four copies of the current frame as boxes filling as
/// its bits come in, green once frames are aligned.
fn scope_frame_sync(ui: &mut Ui, lv: &decsat_engine::cid::CidLive, frame_s: f32, copies: usize) {
    let w = ui.available_width();
    let (frac, reading) = match (lv.aligned, lv.uw_copies, lv.frame_in_s) {
        (true, _, Some(t)) => (
            1.0 - t / frame_s,
            format!("aligned · next frame in {t:.0} s"),
        ),
        (false, k, Some(t)) if k >= 2 => (
            1.0 - t / frame_s,
            format!("unique word {k}× · frame whole in ~{t:.0} s"),
        ),
        (false, 1, _) => (0.0, "unique word seen".to_string()),
        _ => (0.0, "listening for the unique word".to_string()),
    };
    let (painter, area) = scope_panel(ui, vec2(w, 50.0), "Frame sync", &reading);
    let colour = if lv.aligned { scope::LOCK } else { scope::MARK };
    let font = egui::FontId::proportional(10.0);
    let gap = 4.0;
    let bw = (area.width() - gap * (copies - 1) as f32) / copies as f32;
    let filled = frac.clamp(0.0, 1.0) * copies as f32;
    for k in 0..copies {
        let r = egui::Rect::from_min_size(
            egui::pos2(area.left() + k as f32 * (bw + gap), area.top()),
            vec2(bw, area.height()),
        );
        let part = (filled - k as f32).clamp(0.0, 1.0);
        if part > 0.0 {
            painter.rect_filled(
                egui::Rect::from_min_size(r.min, vec2(r.width() * part, r.height())),
                2.0,
                colour.gamma_multiply(0.55),
            );
        }
        painter.rect_stroke(r, 2.0, (1.0, scope::AXIS), egui::StrokeKind::Inside);
        painter.text(
            r.center(),
            egui::Align2::CENTER_CENTER,
            format!("copy {}", k + 1),
            font.clone(),
            ui.visuals().text_color(),
        );
    }
}

/// The latest code search: correlation against the code at every code
/// phase (at the strongest frequency), then the map of code phase ×
/// frequency around the strongest cell.
fn cid_search(ui: &mut Ui, m: &decsat_engine::cid::CidSearch, acquired: bool) {
    let good = Color32::from_rgb(110, 220, 110);
    let wait = Color32::from_rgb(240, 200, 80);
    let above = m.peak_db >= m.threshold_db;
    ui.label(
        RichText::new(format!(
            "{} search over {} bits · peak {:.1} dB over the mean (locks at {:.1}) · \
             {:+.0} Hz · code phase {:.1}",
            if acquired { "locking" } else { "latest" },
            m.bits,
            m.peak_db,
            m.threshold_db,
            m.freq_hz,
            m.code_phase
        ))
        .small()
        .color(if above { good } else { wait }),
    );

    // Correlation over code phase.
    let step = m.profile_step as f64;
    let line: PlotPoints = m
        .profile
        .iter()
        .enumerate()
        .map(|(i, &d)| [(i as f64 + 0.5) * step, d as f64])
        .collect();
    let thr: PlotPoints = vec![
        [0.0, m.threshold_db as f64],
        [cid_chips(), m.threshold_db as f64],
    ]
    .into();
    Plot::new("cid_profile")
        .height(110.0)
        .x_axis_label("code phase (chips)")
        .y_axis_label("dB")
        .include_x(0.0)
        .include_x(cid_chips())
        .include_y(0.0)
        .include_y(m.peak_db.max(m.threshold_db) as f64 + 1.0)
        .allow_drag(false)
        .allow_zoom(false)
        .allow_scroll(false)
        .allow_boxed_zoom(false)
        .show(ui, |pl| {
            pl.line(
                Line::new("correlation", line)
                    .color(Color32::from_rgb(120, 200, 255))
                    .width(1.0),
            );
            pl.line(
                Line::new("lock threshold", thr)
                    .color(wait.gamma_multiply(0.6))
                    .style(egui_plot::LineStyle::dashed_loose()),
            );
            pl.points(
                Points::new("peak", vec![[m.code_phase, m.peak_db as f64]])
                    .radius(3.5)
                    .color(if above { good } else { wait }),
            );
        });

    // Code phase × frequency around the peak.
    let rows = m.surface.len();
    let cols = m.surface.first().map_or(0, Vec::len);
    if rows == 0 || cols == 0 {
        return;
    }
    let (left, bottom) = (54.0, 16.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 170.0), Sense::hover());
    let plot = egui::Rect::from_min_max(rect.min + vec2(left, 0.0), rect.max - vec2(0.0, bottom));
    let painter = ui.painter_at(rect);
    let pal = crate::waterfall::palette();
    let top = m.peak_db.max(m.threshold_db + 1.0);
    let (cw, ch) = (plot.width() / cols as f32, plot.height() / rows as f32);
    for (r, row) in m.surface.iter().enumerate() {
        for (c, &v) in row.iter().enumerate() {
            let t = (v / top).clamp(0.0, 1.0).powf(1.5);
            let x = plot.left() + c as f32 * cw;
            // Row 0 is the lowest frequency: at the bottom.
            let y = plot.bottom() - (r + 1) as f32 * ch;
            painter.rect_filled(
                egui::Rect::from_min_size(egui::pos2(x, y), vec2(cw + 0.5, ch + 0.5)),
                0.0,
                pal[(t * 255.0) as usize],
            );
        }
    }
    let ink = ui.visuals().weak_text_color();
    let font = egui::FontId::proportional(10.0);
    let y_of = |hz: f64| plot.bottom() - ((hz - m.freq0_hz) / m.freq_step_hz + 0.5) as f32 * ch;
    // Where a CID sits: +220 Hz from the host's centre (−220 Hz if the
    // modulator inverts its spectrum).
    for hz in [-220.0, 220.0] {
        let y = y_of(hz);
        if plot.y_range().contains(y) {
            painter.line_segment(
                [egui::pos2(plot.left(), y), egui::pos2(plot.left() + 4.0, y)],
                (1.5, ink),
            );
        }
    }
    let span = rows as f64 * m.freq_step_hz;
    let tick = [250.0, 500.0, 1000.0]
        .into_iter()
        .find(|t| span / t <= 8.0)
        .unwrap_or(2000.0);
    let mut hz = (m.freq0_hz / tick).ceil() * tick;
    while hz <= m.freq0_hz + (rows - 1) as f64 * m.freq_step_hz {
        painter.text(
            egui::pos2(plot.left() - 4.0, y_of(hz)),
            egui::Align2::RIGHT_CENTER,
            format!("{hz:+.0} Hz"),
            font.clone(),
            ink,
        );
        hz += tick;
    }
    // Ticks every 10 chips from the middle (the peak), clear of the edges.
    let mid = cols / 2;
    for c in (mid % 10..cols)
        .step_by(10)
        .filter(|&c| c >= 2 && c + 3 <= cols)
    {
        let phase = (m.phase0 + c as i64).rem_euclid(cid_chips() as i64);
        painter.text(
            egui::pos2(plot.left() + (c as f32 + 0.5) * cw, plot.bottom() + 2.0),
            egui::Align2::CENTER_TOP,
            phase.to_string(),
            font.clone(),
            ink,
        );
    }
    if let Some(p) = resp.hover_pos()
        && plot.contains(p)
    {
        let c = ((p.x - plot.left()) / cw) as usize;
        let r = ((plot.bottom() - p.y) / ch) as usize;
        if let Some(v) = m.surface.get(r).and_then(|row| row.get(c)) {
            resp.on_hover_text(format!(
                "{:+.0} Hz · code phase {} · {v:.1} dB over the mean",
                m.freq0_hz + r as f64 * m.freq_step_hz,
                (m.phase0 + c as i64).rem_euclid(cid_chips() as i64)
            ));
        }
    }
}

/// Chips a CID bit (the code's length), as a plot coordinate.
fn cid_chips() -> f64 {
    decsat_engine::cid::CHIPS as f64
}

/// A K = 7 convolutional-code VFO: the carrier, the rate found, and what the
/// data carry.
fn viterbi_card(ui: &mut Ui, st: &VfoStatus, kind: DecoderKind) {
    let good = Color32::from_rgb(110, 220, 110);
    let wait = Color32::from_rgb(240, 200, 80);
    ui.add_space(6.0);
    let f = st.fec.as_ref();
    // A code found blind other than the K = 7 is nobody's CDM-570L.
    let blind = f
        .and_then(|f| f.conv.as_ref())
        .and_then(|c| c.code)
        .filter(|c| !c.is_k7_standard());
    ui.label(
        RichText::new(match (blind, kind) {
            (Some(_), _) => "Convolutional code (found blind)",
            (None, DecoderKind::Cdm570) => "Comtech CDM-570L · Viterbi K=7",
            (None, _) => "Viterbi (K=7, or a code found blind)",
        })
        .strong(),
    );
    egui::Grid::new("viterbi").num_columns(2).show(ui, |ui| {
        code_row(ui, f, good, wait);
        payload_rows(ui, f);
    });
}

/// The convolutional-code search's row (the Viterbi chain's, the generic
/// PSK decoder's): the K = 7 code's rate, or a code found blind, or how the
/// search goes, or that there is none.
fn code_row(ui: &mut Ui, f: Option<&FecStats>, good: Color32, wait: Color32) {
    let k7 = f.and_then(|f| f.viterbi.as_ref());
    let blind = f.and_then(|f| f.conv.as_ref());
    let followed = |losses: u64, turns: u64| match (losses, turns) {
        (0, 0) => String::new(),
        (l, 0) => format!(" · {l} relocks"),
        (0, t) => format!(" · {t} turns followed"),
        (l, t) => format!(" · {l} relocks · {t} turns followed"),
    };
    // A unique word found in the coded stream (and taken out before the
    // code search).
    if let Some(u) = f.and_then(|f| f.uw.as_ref()) {
        ui.label("Framing");
        let mut text = u.describe();
        if u.misses > 0 || u.slips > 0 || u.losses > 0 {
            text += &format!(
                " · {} missed · {} slips · {} relocks",
                u.misses, u.slips, u.losses
            );
        }
        ui.colored_label(good, text).on_hover_text(format!(
            "A fixed run of symbols at a fixed spacing: found by folding the \
             symbols on their period, then dropped from every frame so the code \
             search sees the data symbols alone.\n\nUW (quadrant steps from its \
             first symbol): {}\n{} frames.{}",
            u.uw,
            u.frames,
            if u.superframe.is_some() {
                "\nSuperframe: one frame in each repeats exactly."
            } else {
                ""
            }
        ));
        ui.end_row();
        // The superframe's repeated frame, a known sequence: the raw
        // channel measured on it.
        if let Some(r) = &u.reference {
            ui.label("Reference");
            let colour = match r.ber() {
                Some(b) if b < 1e-2 => good,
                Some(_) => wait,
                None => Color32::from_gray(170),
            };
            ui.colored_label(colour, r.describe())
                .on_hover_text(format!(
                    "The frame that repeats exactly once a superframe (frame {} of {}), \
                 kept once two copies matched bit for bit. Each later copy is \
                 compared with it: the bits that differ are raw channel errors, \
                 before any FEC (Gray labels, so a neighbouring point is one bit).\
                 \n\n{} bits a copy · {} copies compared · {} too unlike to count \
                 (superframe phase lost) · last copy {} errors.{}",
                    r.phase,
                    u.superframe.unwrap_or(0),
                    r.bits_per_copy,
                    r.copies,
                    r.unlike,
                    r.last_errors,
                    if r.lfsr.is_some() {
                        "\n\nIts bits are a shift-register sequence (found with \
                     Berlekamp–Massey): the connection polynomial and the register \
                     before the frame's first bit, oldest bit first."
                    } else {
                        ""
                    }
                ));
            ui.end_row();
        }
    }
    ui.label("Code");
    let r = if let Some((v, r)) = k7.and_then(|v| v.rate.map(|r| (v, r))) {
        ui.colored_label(
            good,
            format!(
                "K = 7 rate {} · {} · channel BER {:.1e}{}",
                r.name(),
                v.orientation.as_deref().unwrap_or("?"),
                v.channel_ber,
                followed(v.losses, v.turns)
            ),
        )
    } else if let Some((b, code)) = blind.and_then(|b| b.code.map(|c| (b, c))) {
        ui.colored_label(
            good,
            format!(
                "{} · {} · channel BER {:.1e}{}",
                code.name(),
                b.orientation.as_deref().unwrap_or("?"),
                b.channel_ber,
                followed(b.losses, b.turns)
            ),
        )
    } else if blind.is_some_and(|b| b.gave_up) && (f.is_some_and(|f| f.k7_stopped) || k7.is_none())
    {
        ui.colored_label(
            Color32::from_gray(170),
            "none: not K = 7 at any rate, nor rate ½ up to K = 10 — a block code \
             (TPC, LDPC, turbo) or uncoded",
        )
    } else {
        ui.colored_label(
            wait,
            format!(
                "finding it… ({}rate ½: {} looks{})",
                k7.map_or(String::new(), |v| format!("K = 7: {} tries · ", v.searches)),
                blind.map_or(0, |b| b.searches),
                if blind.is_some_and(|b| b.gave_up) {
                    ", none"
                } else {
                    ""
                }
            ),
        )
    };
    r.on_hover_text(
        "The 171/133 code of DVB-S and IESS-308/309 at rate 1/2 to 7/8 (QPSK: rate, \
         puncturing phase and orientation found by decoding and re-encoding), and any \
         other rate-½ convolutional code up to K = 10 on BPSK or QPSK: found from the \
         parity check its stream satisfies, the generators read off it.",
    );
    ui.end_row();
}

/// A Q-Flex FastLink VFO: the carrier, the sync word, the LDPC decoder,
/// and what the data carry.
fn fastlink_card(ui: &mut Ui, st: &VfoStatus) {
    let good = Color32::from_rgb(110, 220, 110);
    let wait = Color32::from_rgb(240, 200, 80);
    ui.add_space(6.0);
    ui.label(RichText::new("Q-Flex FastLink (QPSK 0.710)").strong());
    let f = st.fec.as_ref();
    let t = f.and_then(|f| f.fastlink.as_ref());
    egui::Grid::new("fastlink").num_columns(2).show(ui, |ui| {
        ui.label("Sync word");
        match t {
            Some(t) if t.locked => ui.colored_label(
                good,
                format!(
                    "every 11 538 symbols · {}{}",
                    t.orientation.as_deref().unwrap_or("?"),
                    if t.uw_misses > 0 {
                        format!(" · {} missed", t.uw_misses)
                    } else {
                        String::new()
                    }
                ),
            ),
            _ => ui.colored_label(wait, "searching…"),
        };
        ui.end_row();
        if let Some(t) = t.filter(|t| t.codewords > 0) {
            ui.label("LDPC");
            ui.colored_label(
                if t.failed == 0 { good } else { wait },
                format!(
                    "{} codewords · {} failed · channel BER {:.1e}",
                    t.codewords,
                    t.failed,
                    t.channel_ber()
                ),
            )
            .on_hover_text(
                "(2880, 2048) quasi-cyclic LDPC, eight codewords a frame, then the \
                 frame's descrambler: all measured from a live Q-Flex carrier.",
            );
            ui.end_row();
        }
        payload_rows(ui, f);
    });
    if let Some(m) = f.and_then(|f| f.tdm.as_ref()) {
        tdm_card(ui, m, f.map(|f| f.raw_triggered));
    }
    if let Some(t) = f.and_then(|f| f.fast_tdm.as_ref()) {
        fast_tdm_card(ui, t);
    }
}

/// A faster Q-Flex's multiplex (k × 128.5 kbit/s): its frames, its HDLC
/// timeslot, its calls and how much of it is changing.
fn fast_tdm_card(ui: &mut Ui, t: &decsat_engine::FastTdmStats) {
    let good = Color32::from_rgb(110, 220, 110);
    let wait = Color32::from_rgb(240, 200, 80);
    ui.add_space(6.0);
    let superframes = if t.superframe > 1 {
        format!(", in {}s", t.superframe)
    } else {
        String::new()
    };
    ui.label(
        RichText::new(format!(
            "TDM multiplex ({} × 128.5 kbit/s: 257-bit frames, {:.2} ms{superframes})",
            t.k,
            1e3 * t.frame_seconds()
        ))
        .strong(),
    );
    egui::Grid::new("tdmfast").num_columns(2).show(ui, |ui| {
        ui.label("Alignment");
        ui.colored_label(
            if t.aligned && t.phased { good } else { wait },
            format!(
                "{} · {} frames · {} word-bit errors{}",
                match (t.aligned, t.phased) {
                    (false, _) => "searching",
                    (true, false) => "aligned, placing superframes",
                    (true, true) => "aligned",
                },
                t.frames,
                t.faw_errors,
                if t.losses > 0 {
                    format!(" · {} losses", t.losses)
                } else {
                    String::new()
                }
            ),
        );
        ui.end_row();
        if !t.hdlc_runs.is_empty() {
            ui.label("HDLC timeslot");
            ui.colored_label(
                good,
                format!("{:.0} kbit/s · {} frames", t.hdlc_bps() / 1e3, t.hdlc_good),
            )
            .on_hover_text(
                "Bridged Ethernet on an inverted line: the site's IP network. \
                 Its packets are in the IP view (and the PCAP when recording).",
            );
            ui.end_row();
        }
        for (i, m) in t.more_hdlc.iter().enumerate() {
            ui.label(format!("HDLC timeslot {}", i + 2));
            ui.colored_label(good, format!("64 kbit/s · {} frames", m.good))
                .on_hover_text(
                    "Another timeslot laid out like the first, moved along by whole octets; \
                     its packets join the first's in the IP view.",
                );
            ui.end_row();
        }
        for (i, c) in t.calls.iter().enumerate() {
            ui.label(format!("Call {}", i + 1));
            ui.colored_label(
                if c.talking { good } else { wait },
                format!(
                    "G.728 on bits {}–{} · {} · {:.1} s of speech",
                    c.bit,
                    c.bit + 1,
                    if c.talking { "speech" } else { "silent" },
                    c.talk_blocks as f64 * 0.04
                ),
            )
            .on_hover_text(format!(
                "A 64 kbit/s timeslot in octets at {} bits {:?}; \
                 the call is on two bits of each octet.",
                if t.superframe > 1 {
                    "superframe"
                } else {
                    "frame"
                },
                c.runs
            ));
            ui.end_row();
        }
        ui.label("Activity");
        ui.label(format!(
            "{:.2} % of bits changed since 20 ms before",
            100.0 * t.change
        ))
        .on_hover_text("Idle, these links repeat every 2–10 ms; traffic changes them.");
        ui.end_row();
    });
}

/// The 257-bit TDM multiplex inside the Paradise framing: its alignment,
/// then the sixteen 8 kbit/s channels (bit n of each 16-bit word) as bars —
/// the share of bits changed since 20 ms before: an idle codec channel sits
/// at zero, speech should stand up near half.
fn tdm_card(ui: &mut Ui, t: &decsat_engine::TdmStats, triggered: Option<u64>) {
    use decsat_engine::TdmChannelState as S;
    let good = Color32::from_rgb(110, 220, 110);
    let wait = Color32::from_rgb(240, 200, 80);
    ui.add_space(6.0);
    ui.label(RichText::new("TDM multiplex (257-bit frames, 2 ms)").strong());
    egui::Grid::new("tdm257").num_columns(2).show(ui, |ui| {
        ui.label("Alignment");
        ui.colored_label(
            if t.locked { good } else { wait },
            format!(
                "{} · {} frames · {} word-bit errors{}",
                if t.locked { "aligned" } else { "searching" },
                t.frames,
                t.faw_errors,
                if t.losses > 0 {
                    format!(" · {} losses", t.losses)
                } else {
                    String::new()
                }
            ),
        )
        .on_hover_text(
            "One alignment bit a frame: the Barker-7 word (reversed) on alternate frames, a 20 ms marker (01101…) between. Found blind on a live Q-Flex carrier; the multiplexer's make is not known.",
        );
        ui.end_row();
    });
    let active = t.channels.iter().filter(|c| c.state == S::Active).count();
    if let Some(n) = triggered.filter(|&n| n > 0) {
        ui.label(
            RichText::new(format!(
                "{n} recording(s) started on activity — see Data file"
            ))
            .small()
            .color(good),
        );
    }
    let w = ui.available_width();
    let (painter, area) = scope_panel(
        ui,
        vec2(w, 120.0),
        "Channels · change since 20 ms",
        &if active > 0 {
            format!("{active} active")
        } else {
            "all idle".to_string()
        },
    );
    let font = egui::FontId::proportional(10.0);
    let weak = ui.visuals().weak_text_color();
    let plot = egui::Rect::from_min_max(area.min, area.max - vec2(0.0, 14.0));
    let n = t.channels.len();
    let bw = plot.width() / n as f32;
    // Full scale: half the bits changed (random data).
    let y_of = |v: f32| plot.bottom() - (v / 0.5).clamp(0.0, 1.0) * plot.height();
    painter.line_segment(
        [
            egui::pos2(plot.left(), y_of(0.25)),
            egui::pos2(plot.right(), y_of(0.25)),
        ],
        (1.0, scope::GRID),
    );
    for (i, ch) in t.channels.iter().enumerate() {
        let colour = match ch.state {
            S::Active => scope::LOCK,
            S::Varying => scope::MARK,
            S::IdleCodec => scope::TRACE,
            _ => scope::AXIS,
        };
        let x = plot.left() + i as f32 * bw;
        let top = y_of(ch.change_20ms).min(plot.bottom() - 2.0);
        painter.rect_filled(
            egui::Rect::from_min_max(
                egui::pos2(x + 0.2 * bw, top),
                egui::pos2(x + 0.8 * bw, plot.bottom()),
            ),
            1.0,
            colour,
        );
        painter.text(
            egui::pos2(x + 0.5 * bw, plot.bottom() + 2.0),
            egui::Align2::CENTER_TOP,
            i.to_string(),
            font.clone(),
            weak,
        );
    }
    // A key, and each channel's state on hover over the panel.
    ui.horizontal_wrapped(|ui| {
        for (label, c) in [
            ("idle codec", scope::TRACE),
            ("varying", scope::MARK),
            ("active", scope::LOCK),
            ("pattern / fixed", scope::AXIS),
        ] {
            ui.label(RichText::new("■").color(c));
            ui.label(RichText::new(label).small().weak());
        }
    });
    if !t.calls.is_empty() {
        ui.label(RichText::new(format!("Calls ({})", t.calls.len())).strong())
            .on_hover_text(
                "Codec channels leaving their silence frames together: speech. \
                 Times are from when the multiplex was first aligned.",
            );
        egui::Grid::new("tdm_calls")
            .num_columns(3)
            .striped(true)
            .show(ui, |ui| {
                for c in t.calls.iter().rev().take(8) {
                    let at = c.start as f64 * 0.002;
                    ui.label(format!("{:02}:{:02}", (at / 60.0) as u64, at as u64 % 60));
                    let len = format!("{:.1} s", c.seconds());
                    if c.open {
                        ui.colored_label(scope::LOCK, format!("{len} · talking"));
                    } else {
                        ui.label(len);
                    }
                    ui.label(
                        RichText::new(format!("channels {}", c.channel_list()))
                            .small()
                            .weak(),
                    );
                    ui.end_row();
                }
            });
    }
    egui::CollapsingHeader::new("Channel details")
        .id_salt("tdm_details")
        .show(ui, |ui| {
            egui::Grid::new("tdm_channels")
                .num_columns(4)
                .striped(true)
                .show(ui, |ui| {
                    for h in ["bit", "state", "20 ms", "4 ms"] {
                        ui.label(RichText::new(h).small().weak());
                    }
                    ui.end_row();
                    for (i, ch) in t.channels.iter().enumerate() {
                        ui.label(i.to_string());
                        ui.label(ch.state.label());
                        ui.label(format!("{:.1} %", 100.0 * ch.change_20ms));
                        ui.label(format!("{:.1} %", 100.0 * ch.change_4ms));
                        ui.end_row();
                    }
                });
        });
}

/// What FEC made of a DVB-S2 VFO's frames, and the stream the BBHEADERs
/// describe.
/// What the stations say is playing, from `<nowplaying>` messages in the IP:
/// station, artist and title, and what kind of item it is.
fn now_playing_card(ui: &mut Ui, g: &GseView) {
    if g.now_playing.is_empty() {
        return;
    }
    let from = &g.now_playing[0];
    ui.add_space(4.0);
    egui::CollapsingHeader::new(format!("Now playing ({})", g.now_playing.len()))
        .id_salt("now_playing")
        .default_open(true)
        .show(ui, |ui| {
            egui::Grid::new("now_playing_grid")
                .num_columns(3)
                .striped(true)
                .show(ui, |ui| {
                    for n in &g.now_playing {
                        ui.label(RichText::new(&n.station).strong().monospace());
                        let what = match (&n.artist, &n.title) {
                            (Some(a), Some(t)) => format!("{a} – {t}"),
                            (None, Some(t)) => t.clone(),
                            (Some(a), None) => a.clone(),
                            (None, None) => "—".into(),
                        };
                        ui.label(what);
                        ui.label(
                            RichText::new(n.kind.as_deref().unwrap_or("").to_lowercase())
                                .small()
                                .weak(),
                        );
                        ui.end_row();
                    }
                });
            ui.label(
                RichText::new(format!(
                    "from {}:{} · stations are named by their own codes, not \
                     linked to the streams above",
                    from.group, from.port
                ))
                .small()
                .weak(),
            );
        });
}

/// Multicast audio found in the IP, by address: name (from SAP), codec and
/// rate, with play (in the app, or in VLC/PotPlayer) and record buttons.
/// `external` is whether the stream asked for plays in an external player.
fn audio_card(ui: &mut Ui, g: &GseView, id: VfoId, external: bool, actions: &mut Vec<Action>) {
    if g.audio.is_empty() {
        return;
    }
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new(format!("Multicast audio ({})", g.audio.len())).strong());
        ui.with_layout(
            egui::Layout::right_to_left(egui::Align::Center),
            volume_control,
        );
    });
    for a in &g.audio {
        let key = std::net::SocketAddr::new(a.group, a.port);
        let playing = g.audio_playing == Some(key);
        let recording = g.audio_recording == Some(key);
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                if recording {
                    ui.colored_label(Color32::from_rgb(230, 70, 70), "●")
                        .on_hover_text("Recording");
                }
                let name = RichText::new(a.name()).strong();
                ui.label(if playing {
                    name.color(Color32::from_rgb(110, 220, 110))
                } else {
                    name
                });
                ui.label(
                    RichText::new(format!(
                        "{}:{} · {} · {}{}",
                        a.group,
                        a.port,
                        a.codec.label(),
                        format::bitrate(a.rate_bps),
                        if a.rtp {
                            format!(" · RTP PT {}", a.pt.unwrap_or(0))
                        } else {
                            " · raw UDP".into()
                        }
                    ))
                    .small()
                    .weak(),
                );
            });
            let app = g.audio_app.as_ref().filter(|_| playing && !external);
            ui.horizontal(|ui| {
                if !playing {
                    if ui.button("▶ Play").on_hover_text("Play it here").clicked() {
                        actions.push(Action::PlayAudio(id, key, None));
                    }
                } else {
                    if let Some(h) = app {
                        let (label, tip) = if h.paused() {
                            ("▶ Resume", "Carry on, live")
                        } else {
                            ("⏸ Pause", "Pause (resuming plays live)")
                        };
                        if ui.button(label).on_hover_text(tip).clicked() {
                            h.set_paused(!h.paused());
                        }
                    }
                    if ui.button("⏹ Stop").clicked() {
                        actions.push(Action::StopAudio(id));
                    }
                }
                let rec = if recording {
                    ui.button(
                        RichText::new("⏹ Stop recording").color(Color32::from_rgb(230, 90, 90)),
                    )
                } else {
                    ui.button("⏺ Record").on_hover_text(
                        "Save the stream to a file in the output folder, as broadcast",
                    )
                };
                if rec.clicked() {
                    actions.push(Action::RecordAudio(id, (!recording).then_some(key)));
                }
                if let Some(h) = app {
                    level_meter(ui, h.levels());
                }
                ui.menu_button("…", |ui| {
                    for p in [Player::Vlc, Player::PotPlayer] {
                        if ui.button(format!("▶ Open in {}", p.name())).clicked() {
                            actions.push(Action::PlayAudio(id, key, Some(p)));
                            ui.close();
                        }
                    }
                })
                .response
                .on_hover_text("Open in an external player");
            });
            if playing {
                let state = if let Some(e) = &g.audio_error {
                    e.clone()
                } else if let Some(h) = app {
                    playback_state(&h.status())
                } else if external && g.audio_target.is_some() {
                    format!("relaying to the player · {} packets", g.audio_forwarded)
                } else {
                    "waiting for the stream…".into()
                };
                ui.label(RichText::new(state).small());
            }
            if recording {
                let text = match (&g.audio_record_error, &g.audio_record_file) {
                    (Some(e), _) => e.clone(),
                    (None, Some((path, n))) => format!(
                        "recording {} · {}",
                        path.file_name()
                            .map(|f| f.to_string_lossy())
                            .unwrap_or_default(),
                        format::bytes(*n)
                    ),
                    (None, None) => "recording starts with the next frame…".into(),
                };
                ui.label(
                    RichText::new(text)
                        .small()
                        .color(Color32::from_rgb(230, 120, 120)),
                );
            }
            if let Some(info) = a.sdp.as_ref().and_then(|s| s.info.clone()) {
                ui.label(RichText::new(info).small().weak());
            }
        });
    }
    if g.audio_recording.is_none()
        && let Some((path, n)) = &g.audio_record_file
    {
        ui.label(
            RichText::new(format!("Saved {} ({})", path.display(), format::bytes(*n)))
                .small()
                .weak(),
        );
    }
    if g.sap_packets > 0 {
        ui.label(
            RichText::new(format!("{} SAP/SDP announcements heard", g.sap_packets))
                .small()
                .weak(),
        );
    }
    if !g.stations.is_empty() {
        egui::CollapsingHeader::new(format!("Announced stations ({})", g.stations.len()))
            .id_salt("stations")
            .default_open(true)
            .show(ui, |ui| {
                egui::Grid::new("stations_grid")
                    .num_columns(3)
                    .striped(true)
                    .show(ui, |ui| {
                        for (group, port, sdp) in &g.stations {
                            ui.label(
                                RichText::new(sdp.name.as_deref().unwrap_or("(no name)")).strong(),
                            );
                            ui.label(RichText::new(format!("{group}:{port}")).monospace().small());
                            let mut what = sdp.codec().label().to_string();
                            if let Some(i) = sdp
                                .info
                                .as_deref()
                                .filter(|i| Some(*i) != sdp.name.as_deref())
                            {
                                what = format!("{what} · {i}");
                            }
                            ui.label(RichText::new(what).small().weak())
                                .on_hover_text(sdp.raw.trim());
                            ui.end_row();
                        }
                    });
            });
    }
}

/// The app-wide mute button and volume slider (laid out right to left).
pub(crate) fn volume_control(ui: &mut Ui) {
    let mut v = decsat_audio::volume();
    ui.spacing_mut().slider_width = 90.0;
    let r = ui
        .add(egui::Slider::new(&mut v, 0.0..=1.0).show_value(false))
        .on_hover_text(format!("Volume {:.0} %", v * 100.0));
    if r.changed() {
        decsat_audio::set_volume(v);
        if decsat_audio::muted() {
            decsat_audio::set_muted(false);
        }
    }
    if r.drag_stopped() || (r.changed() && !r.dragged()) {
        crate::prefs::save_audio();
    }
    let muted = decsat_audio::muted();
    let (icon, tip) = if muted {
        ("🔇", "Unmute")
    } else {
        ("🔊", "Mute")
    };
    if ui.button(icon).on_hover_text(tip).clicked() {
        decsat_audio::set_muted(!muted);
        crate::prefs::save_audio();
    }
}

/// Two thin bars, left over right: peak level on a 60 dB scale.
fn level_meter(ui: &mut Ui, levels: [f32; 2]) {
    let (rect, _) = ui.allocate_exact_size(vec2(70.0, 12.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(2), Color32::from_gray(40));
    for (i, &l) in levels.iter().enumerate() {
        let db = 20.0 * l.max(1e-6).log10();
        let frac = ((db + 60.0) / 60.0).clamp(0.0, 1.0);
        let top = rect.top() + 1.0 + i as f32 * 5.5;
        let bar = egui::Rect::from_min_size(
            egui::pos2(rect.left() + 1.0, top),
            vec2((rect.width() - 2.0) * frac, 4.5),
        );
        let col = if db > -3.0 {
            Color32::from_rgb(230, 80, 70)
        } else if db > -12.0 {
            Color32::from_rgb(230, 200, 80)
        } else {
            Color32::from_rgb(100, 210, 110)
        };
        p.rect_filled(bar, CornerRadius::same(1), col);
    }
}

/// "playing · MPEG-1 Layer II · 128 kbit/s · 48 kHz · stereo · buffer 0.4 s".
fn playback_state(s: &decsat_audio::Status) -> String {
    use decsat_audio::PlayState;
    if s.state == PlayState::Failed {
        return s.error.clone().unwrap_or_else(|| "failed".into());
    }
    let mut parts = vec![
        match s.state {
            PlayState::Starting => "starting…",
            PlayState::Buffering => "buffering…",
            PlayState::Playing => "playing",
            PlayState::Paused => "paused",
            PlayState::Failed => "failed",
        }
        .to_string(),
    ];
    match (&s.codec, &s.error) {
        (Some(c), _) => parts.push(c.clone()),
        (None, Some(e)) => parts.push(e.clone()),
        (None, None) => parts.push(s.carriage.clone()),
    }
    if s.state == PlayState::Playing || s.state == PlayState::Buffering {
        parts.push(format!("buffer {:.1} s", s.buffer_ms as f32 / 1000.0));
    }
    if s.underruns > 0 {
        parts.push(format!("{} dropouts", s.underruns));
    }
    if s.lost_packets > 0 {
        parts.push(format!("{} packets lost", s.lost_packets));
    }
    if s.decode_errors > 0 {
        parts.push(format!("{} bad frames", s.decode_errors));
    }
    parts.join(" · ")
}

/// The data's descrambler as text: empty searches; red while it does not
/// parse (and so searches too).
fn descrambler_field(ui: &mut Ui, text: &mut String) {
    let ok = decsat_engine::scrambler::Spec::parse(text).is_ok();
    let mut edit = egui::TextEdit::singleline(text)
        .desired_width(150.0)
        .hint_text("auto");
    if !ok {
        edit = edit.text_color(Color32::from_rgb(230, 110, 110));
    }
    ui.add(edit).on_hover_text(format!(
        "Empty or auto: the descrambler is searched for.
{}",
        decsat_engine::scrambler::SPEC_HELP
    ));
}

/// A TPC modem's unique word as text: empty takes the codes' own (and
/// searches blind for an unknown one); red while it does not parse.
fn uw_field(ui: &mut Ui, text: &mut String) {
    let parsed = decsat_engine::parse_tpc_uw(text);
    let empty = text.trim().is_empty();
    let mut edit = egui::TextEdit::singleline(text)
        .desired_width(150.0)
        .hint_text("auto");
    if !empty && parsed.is_err() {
        edit = edit.text_color(Color32::from_rgb(230, 110, 110));
    }
    let help = "Empty: the codes' own UWs (TPC 2964 F50B8, TPC 7/8 F8DD4258).                 When neither is found, a UW is looked for blind: a run of bits that                 is the same in every frame, tried under each phase rotation until                 the frames decode.
                Or type the modem's UW: hex (F50B8, 0xF50B8) or bits (0b1111…),                 8 to 32 bits, MSB first. It is looked for under every phase rotation.";
    let r = ui.add(edit);
    match parsed {
        Err(e) if !empty => r.on_hover_text(format!(
            "{e}

{help}"
        )),
        _ => r.on_hover_text(help),
    };
}

/// A "host:port" text box, red while it does not parse.
fn address_field(ui: &mut Ui, text: &mut String) {
    let ok = text.trim().parse::<std::net::SocketAddr>().is_ok();
    let mut edit = egui::TextEdit::singleline(text).desired_width(150.0);
    if !ok {
        edit = edit.text_color(Color32::from_rgb(230, 110, 110));
    }
    ui.add(edit);
}

/// How to open a UDP stream sent to `addr` in the players.
fn udp_hint(addr: &str) -> String {
    let port = addr.rsplit(':').next().unwrap_or("1234");
    format!(
        "Sends the TS to this address, 7 packets per datagram.\n\
         VLC: udp://@:{port}   PotPlayer: udp://127.0.0.1:{port}\n\
         A multicast address (239.x.x.x) reaches several players."
    )
}

/// The transport stream: what it carries, its health, and where it goes.
fn ts_card(ui: &mut Ui, t: &TsView, id: VfoId, actions: &mut Vec<Action>) {
    ui.add_space(6.0);
    match &t.from_udp {
        Some(u) => ui.label(RichText::new(format!("MPEG-TS in UDP {}", u.dst)).strong()),
        None => ui.label(RichText::new("MPEG-TS").strong()),
    };
    egui::Grid::new("ts").num_columns(2).show(ui, |ui| {
        ui.label("Packets");
        ui.label(format!("{} · {}", t.packets, format::bitrate(t.ts_bps)));
        ui.end_row();
        ui.label("Errors");
        let col = if t.crc_errors + t.cc_errors == 0 {
            Color32::from_rgb(110, 220, 110)
        } else {
            Color32::from_rgb(240, 200, 80)
        };
        ui.colored_label(
            col,
            format!(
                "{} CRC · {} continuity · {} resyncs",
                t.crc_errors, t.cc_errors, t.resyncs
            ),
        );
        ui.end_row();
        if t.nulls_reinserted > 0 {
            ui.label("Null packets");
            ui.label(format!("{} re-inserted (NPD)", t.nulls_reinserted));
            ui.end_row();
        }
        if t.issy {
            ui.label("ISSY");
            ui.colored_label(
                Color32::from_rgb(240, 200, 80),
                "in use — not read yet; packets are not extracted",
            );
            ui.end_row();
        }
        if let Some((path, n)) = &t.file {
            ui.label("File");
            if t.file_active {
                ui.colored_label(Color32::from_rgb(230, 90, 90), format!("● {n} packets"));
            } else {
                ui.label(format!("stopped, {n} packets"));
            }
            ui.end_row();
            ui.label("");
            ui.label(RichText::new(path.display().to_string()).small());
            ui.end_row();
        }
        if let Some((addr, n)) = &t.udp {
            ui.label("UDP");
            ui.label(format!("→ {addr} · {n} datagrams"));
            ui.end_row();
        }
        if let Some((addr, clients)) = &t.tcp {
            ui.label("TCP");
            let who = if clients.is_empty() {
                "no players connected".to_string()
            } else {
                let v: Vec<String> = clients.iter().map(|c| c.to_string()).collect();
                format!("{} connected: {}", clients.len(), v.join(", "))
            };
            ui.label(format!("{} · {who}", player::http_url(*addr)));
            ui.end_row();
        }
        if let Some(e) = &t.error {
            ui.label("Output");
            ui.colored_label(Color32::from_rgb(230, 110, 110), e);
            ui.end_row();
        }
    });
    let r = &t.report;
    let scrambled = |pid: u16| r.pids.iter().any(|p| p.pid == pid && p.stats.scrambled_now);
    let descrambled = |pid: u16| {
        r.pids
            .iter()
            .any(|p| p.pid == pid && p.stats.descrambled_now)
    };
    if !r.programmes.is_empty() {
        ui.add_space(4.0);
        ui.label(RichText::new("Services").small().strong());
        for p in &r.programmes {
            let name = p.name.as_deref().unwrap_or("(no name)");
            let lock = if p.streams.iter().any(|e| scrambled(e.pid)) {
                "  🔒"
            } else if p.streams.iter().any(|e| descrambled(e.pid)) {
                "  🔓"
            } else {
                ""
            };
            ui.label(RichText::new(format!("{} {name}{lock}", p.number)).strong());
            if let Some(e) = &p.now {
                ui.label(RichText::new(format!("    now: {}", e.name)).small());
            }
        }
    }
    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        // An IP VFO's TS has no output settings above: play it from here.
        if t.from_udp.is_some()
            && !r.programmes.is_empty()
            && ui
                .button("▶ In app")
                .on_hover_text(
                    "Play the first service with pictures in a window here (decoded by \
                     ffmpeg); the analyser's Services tab plays others",
                )
                .clicked()
        {
            actions.push(Action::Watch(id, None));
        }
        if ui
            .button(format!("🔍 TS analyser ({} PIDs)", r.pids.len()))
            .on_hover_text(
                "Every PID with its type, service and bitrate; services, network and tables",
            )
            .clicked()
        {
            actions.push(Action::OpenTsViewer(id));
        }
    });
    if let Some(rcs) = &t.rcs {
        rcs_card(ui, rcs, id);
    }
}

/// What the interactive network card is about.
const RCS_TIP: &str = "DVB-RCS signalling (EN 301 790; EN 301 545-2 for RCS2) in the \
     transport stream: what a VSAT hub's outbound tells its terminals about the return \
     link — the forward and return links in the RCS map, the network clock (NCR) every \
     terminal times its bursts by, the superframe, frame and timeslot plans, the burst \
     time plan, corrections and terminal information. A hub may declare tables in its \
     PMT and never send them, running its return link from tables of its own (user \
     defined, C0h–FEh) instead; their rates still show its timing.";

/// Polarization codes of the RCS link descriptors (EN 301 790 Table 63).
fn rcs_polarization(p: u8) -> &'static str {
    match p {
        0 => "H",
        1 => "V",
        2 => "L",
        _ => "R",
    }
}

/// A frequency in hertz, as GHz or MHz.
fn rcs_freq(hz: f64) -> String {
    if hz >= 1e9 {
        format!("{:.5} GHz", hz / 1e9)
    } else {
        format!("{:.3} MHz", hz / 1e6)
    }
}

/// A VSAT hub's DVB-RCS signalling: its links, clock, plans and tables.
fn rcs_card(ui: &mut Ui, r: &decsat_ts::rcs::RcsView, id: VfoId) {
    use decsat_ts::rcs::{descriptor_name, table_name};
    // One fact a row, wrapping at the panel's width: a grid of long values
    // would widen the side panel over the waterfall.
    fn row(ui: &mut Ui, name: &str, text: RichText) -> egui::Response {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.label(RichText::new(name).strong());
            ui.label(text);
        })
        .response
    }
    ui.add_space(6.0);
    ui.label(RichText::new("Interactive network (DVB-RCS)").strong())
        .on_hover_text(RCS_TIP);
    if r.network_name.is_some() || r.network_id.is_some() {
        let name = r.network_name.as_deref().unwrap_or("(no name)");
        row(
            ui,
            "Network",
            RichText::new(match r.network_id {
                Some(id) => format!("{name} · network {id}"),
                None => name.to_string(),
            }),
        );
    }
    for l in r
        .linkages
        .iter()
        .filter(|l| l.interactive_network_id.is_some())
    {
        let pops: Vec<String> = l
            .populations
            .iter()
            .map(|(b, m)| format!("{b:04X}h/{m:04X}h"))
            .collect();
        row(
            ui,
            "Serves",
            RichText::new(format!(
                "interactive network {} · populations {}",
                l.interactive_network_id.unwrap_or_default(),
                pops.join(", ")
            )),
        )
        .on_hover_text("Population ID base/mask: the terminals this signalling is for");
    }
    for f in &r.forward {
        let mut text = format!(
            "{} {} · {} · {} kS/s",
            rcs_freq(f.frequency_hz),
            rcs_polarization(f.polarization),
            f.standard_name(),
            f.symbol_rate / 1e3
        );
        if let Some(i) = f.isi {
            text.push_str(&format!(" · ISI {i}"));
        }
        if let Some(a) = f.roll_off {
            text.push_str(&format!(" · roll-off {a:.2}"));
        }
        if f.s2x_mode.is_some_and(|m| !matches!(m, 1 | 2)) {
            text.push_str(" · S2X fields reserved");
        }
        row(ui, "Forward link", RichText::new(text)).on_hover_text(format!(
            "Satellite {} at {}, beam {}, NCC {}, link {} ({}). The frequency is the \
             downlink the terminals tune.",
            f.satellite_id,
            crate::orbit::label(f.orbital_deg),
            f.beam_id,
            f.ncc_id,
            f.local_link_id,
            match f.usage {
                0 => "signalling and data",
                1 => "signalling only",
                2 => "data only",
                7 => "released",
                _ => "reserved",
            }
        ));
    }
    for l in &r.returns {
        row(
            ui,
            "Return link",
            RichText::new(format!(
                "satellite {}, beam {}, gateway {} · superframe {}{}",
                l.satellite_id,
                l.beam_id,
                l.gateway_id,
                l.superframe_id,
                if l.tx_offset_hz != 0.0 {
                    format!(" · Tx offset {:+.1} kHz", l.tx_offset_hz / 1e3)
                } else {
                    String::new()
                }
            )),
        );
    }
    if let Some(n) = &r.ncr {
        let mut text = format!("PID {:04X}h", n.pid);
        if let Some(i) = n.interval_s {
            text.push_str(&format!(" · every {:.1} ms", i * 1e3));
        }
        if let Some(p) = n.ppm {
            text.push_str(&format!(" · {p:+.1} ppm"));
        }
        row(ui, "Clock (NCR)", RichText::new(text)).on_hover_text(
            "The network clock reference: a 27 MHz count in a PCR, which every terminal \
             locks to and times its return bursts by. The ppm is its rate against the \
             carrier's own symbol clock: 0 when the hub makes both from one reference.",
        );
    }
    if let Some(s) = r.tim_status {
        let flags = r.tim_flags();
        let descs: Vec<String> = r
            .tim_descriptors
            .iter()
            .map(|&t| format!("{} ({t:02X}h)", descriptor_name(t)))
            .collect();
        let status = if flags.is_empty() {
            "network status normal".to_string()
        } else {
            flags.join(", ")
        };
        let mut text = RichText::new(format!("{status} · {}", descs.join(", ")));
        if s & 0x1F != 0 {
            text = text.color(Color32::from_rgb(240, 200, 80));
        }
        row(ui, "Terminal info", text).on_hover_text(
            "The broadcast TIM: the network status flags (Table 48) and the descriptors \
             it carries",
        );
    }
    if r.tim_unicast > 0 {
        row(
            ui,
            "Terminal info",
            RichText::new(format!(
                "{} TIMs to {} terminals",
                r.tim_unicast, r.tim_macs
            )),
        );
    }
    for sf in &r.superframes {
        row(
            ui,
            "Superframe",
            RichText::new(format!(
                "{} · {} (uplink) · {:.2} ms · {} frames · count {}",
                sf.id,
                rcs_freq(sf.centre_hz),
                sf.duration_s * 1e3,
                sf.frames.len(),
                sf.counter
            )),
        );
    }
    for f in &r.frame_types {
        row(
            ui,
            "Frame type",
            RichText::new(format!(
                "{} · {:.2} ms · {} timeslots in {} groups",
                f.id,
                f.duration_s * 1e3,
                f.timeslots,
                f.groups.len()
            )),
        );
    }
    for t in &r.timeslots {
        row(
            ui,
            "Timeslot type",
            RichText::new(format!(
                "{} · {:.1} kS/s · {} {} {} · {} · {:.3} ms",
                t.id,
                t.symbol_rate / 1e3,
                t.modulation_name(),
                if t.turbo { "turbo" } else { "K = 7" },
                t.rate_name(),
                t.payload_name(),
                t.duration_s * 1e3
            )),
        );
    }
    if r.tbtp_assignments > 0 {
        row(
            ui,
            "Burst time plan",
            RichText::new(format!(
                "{} assignments to {} terminals",
                r.tbtp_assignments, r.tbtp_logons
            )),
        );
    }
    if r.cmt_entries > 0 {
        row(
            ui,
            "Corrections",
            RichText::new(format!("{} to {} terminals", r.cmt_entries, r.cmt_logons)),
        );
    }
    if !r.declared_missing.is_empty() {
        let v: Vec<String> = r
            .declared_missing
            .iter()
            .map(|(pid, t)| format!("{} ({pid:04X}h)", table_name(*t)))
            .collect();
        row(
            ui,
            "Not sent",
            RichText::new(v.join(", ")).color(Color32::from_rgb(240, 200, 80)),
        )
        .on_hover_text(
            "Declared in the PMT, never seen: the return link is not run by the standard's \
             plans (a vendor's own tables do it instead)",
        );
    }
    egui::CollapsingHeader::new(
        RichText::new(format!("Signalling tables ({})", r.tables.len()))
            .small()
            .strong(),
    )
    .id_salt("rcs_tables")
    .show(ui, |ui| {
        egui::Grid::new("rcs_table_rows")
            .num_columns(5)
            .striped(true)
            .show(ui, |ui| {
                for h in ["table", "PID", "sections", "every", "size"] {
                    ui.label(RichText::new(h).small().weak());
                }
                ui.end_row();
                for (id, t) in &r.tables {
                    ui.label(RichText::new(format!("{id:02X}h {}", table_name(*id))).small());
                    ui.label(RichText::new(format!("{:04X}h", t.pid)).small());
                    ui.label(
                        RichText::new(if t.crc_bad > 0 {
                            format!("{} ({} bad)", t.sections, t.crc_bad)
                        } else {
                            t.sections.to_string()
                        })
                        .small(),
                    );
                    ui.label(
                        RichText::new(
                            t.interval_s()
                                .map_or("–".into(), |s| format!("{:.1} ms", s * 1e3)),
                        )
                        .small(),
                    );
                    ui.label(RichText::new(format!("{} B", t.last_len)).small());
                    ui.end_row();
                }
            });
    });
    if let Some(p) = &r.plan {
        plan_section(ui, p, id);
    }
    if let Some(r2) = &r.rcs2 {
        rcs2_section(ui, r2, id);
    }
}

const RCS2_TIP: &str = "DVB-RCS2's own return-link tables (EN 301 545-2 §6.4), in the      transport stream's sections or in GSE (protocol type 0082h). A frame type (FCT2) is a      grid of bandwidth-time units on one or more unit carriers, cut into timeslots; a      transmission type (BCT) is one burst: modulation, turbo code, payload, its known      symbols; the burst time plan (TBTP2) walks a frame's timeslots naming who sends in      each. With the superframes (SCT) the plan's bursts are put on the air: uplink      frequency and time from the superframe's start.";

/// DVB-RCS2's frame types, transmission types and burst time plans.
fn rcs2_section(ui: &mut Ui, r: &decsat_ts::rcs2::Rcs2View, id: VfoId) {
    use decsat_ts::rcs2::{content_name, context_name, format_class_name};
    ui.add_space(6.0);
    ui.label(RichText::new("DVB-RCS2 return link").strong())
        .on_hover_text(RCS2_TIP);
    let small = |ui: &mut Ui, t: String| {
        ui.label(RichText::new(t).small());
    };
    if let Some(n) = r.network_id {
        small(ui, format!("interactive network {n} (from the GSE tables)"));
    }
    if r.ncr_packets > 0 {
        small(
            ui,
            format!(
                "NCR in GSE: {} packets{}",
                r.ncr_packets,
                r.ncr_interval_s
                    .map_or(String::new(), |s| format!(", every {:.1} ms", s * 1e3))
            ),
        );
    }
    for sf in &r.superframes {
        small(
            ui,
            format!(
                "superframe {} · {} (uplink) · {:.2} ms · {} frames",
                sf.id,
                rcs_freq(sf.centre_hz),
                sf.duration_s * 1e3,
                sf.frames.len()
            ),
        );
    }
    for f in &r.frame_types {
        small(
            ui,
            format!(
                "frame type {} · {:.2} ms · {} · {} BTUs of {:.3} ms on {} carrier{} of {:.1} kHz,                  {:.1} kBd · {} sections",
                f.id,
                f.duration_s * 1e3,
                format_class_name(f.format_class),
                f.time_units,
                f.btu_s * 1e3,
                f.grids_hz.len(),
                if f.grids_hz.len() == 1 { "" } else { "s" },
                f.btu_bandwidth_hz / 1e3,
                f.btu_symbol_rate / 1e3,
                f.sections.len()
            ),
        );
    }
    for t in &r.tx_types {
        small(
            ui,
            format!(
                "tx type {} · {} · {}{}",
                t.id,
                content_name(t.content),
                t.describe(),
                t.block_btus
                    .map_or(String::new(), |b| format!(" · {b} BTUs"))
            ),
        );
    }
    if r.plans > 0 {
        let contexts: Vec<String> = r
            .contexts
            .iter()
            .map(|(c, n)| format!("{} {n}", context_name(*c)))
            .collect();
        ui.label(format!(
            "{} burst time plans · {} timeslots to {} terminals, {} random access{}",
            r.plans,
            r.assigned,
            r.terminals,
            r.random_access_slots,
            if r.unplaced > 0 {
                format!(" · {} not placed (tables missing)", r.unplaced)
            } else {
                String::new()
            }
        ))
        .on_hover_text(format!("By assignment context: {}", contexts.join(", ")));
    }
    if !r.bursts.is_empty() {
        egui::CollapsingHeader::new(
            RichText::new(format!("Latest plan's bursts ({})", r.bursts.len()))
                .small()
                .strong(),
        )
        .id_salt(("rcs2_bursts", id))
        .show(ui, |ui| {
            egui::ScrollArea::vertical()
                .id_salt(("rcs2_burst_rows", id))
                .max_height(240.0)
                .show(ui, |ui| {
                    egui::Grid::new(("rcs2_burst_grid", id))
                        .num_columns(5)
                        .striped(true)
                        .show(ui, |ui| {
                            for h in ["who", "tx type", "uplink", "start", "length"] {
                                ui.label(RichText::new(h).small().weak());
                            }
                            ui.end_row();
                            for b in &r.bursts {
                                ui.label(
                                    RichText::new(if b.random_access {
                                        format!("RA {:X}h", b.id)
                                    } else {
                                        format!("{:X}h", b.id)
                                    })
                                    .small(),
                                );
                                ui.label(RichText::new(b.tx_type.to_string()).small());
                                ui.label(RichText::new(rcs_freq(b.centre_hz)).small());
                                ui.label(
                                    RichText::new(format!("{:.3} ms", b.start_s * 1e3)).small(),
                                );
                                ui.label(
                                    RichText::new(format!("{:.3} ms", b.duration_s * 1e3)).small(),
                                );
                                ui.end_row();
                            }
                        });
                });
        });
    }
}

const PLAN_TIP: &str = "A Newtec hub's own burst plan (private table D1h, read from a \
     capture of Eutelsat 172B — no public spec): one section per 40.2 ms return frame, each \
     burst a terminal may send in it — the slot it starts in, its length (1, 2, 4 or 8 slots, \
     from its code's range), and its frequency in 50 Hz steps from the plan's own zero. Each \
     code's bandwidth (and, for a few, a centre 25 kHz off the frequency) is learned from \
     how the hub packs bursts edge to edge. The map: the latest frames, a row a slot, time \
     down; a box a burst in its terminal's colour.";

/// A Newtec burst plan (D1h) under the RCS card of VFO `vfo`.
fn plan_section(ui: &mut Ui, p: &decsat_ts::newtec::PlanView, vfo: VfoId) {
    ui.add_space(4.0);
    ui.label(RichText::new("Burst plan (D1h, Newtec)").strong())
        .on_hover_text(PLAN_TIP);
    let mut line = format!("{} frames", p.frames);
    if let Some(s) = p.period_s {
        line.push_str(&format!(
            " of {:.3} ms · {} slots of {:.3} ms",
            s * 1e3,
            p.slots,
            s * 1e3 / f64::from(p.slots.max(1))
        ));
    }
    line.push_str(&format!(
        " · {:.1} bursts a frame · {} terminals",
        p.bursts_per_frame,
        p.terminals.len()
    ));
    ui.label(line);
    if let Some(c) = &p.clock {
        ui.label(
            RichText::new(format!(
                "arrivals ±{:.1} ms about their line ({} of {} frames on it)",
                c.jitter_s * 1e3,
                c.frames,
                c.frames + c.outliers
            ))
            .small(),
        )
        .on_hover_text(
            "When each frame's section came in, against its counter: a line at the plan's \
             own frame (its times), through the median, the late and early ones (three \
             spreads off) left out. A return pool VFO places the plan's frames by this line, \
             not by the arrivals themselves",
        );
    }
    if let Some((lo, hi)) = p.span {
        ui.label(
            RichText::new(format!(
                "bursts over {:.0} kHz of the plan ({:.0}–{:.0} kHz from its zero), {:.0} % of it \
                 handed out",
                (hi - lo) / 1e3,
                lo / 1e3,
                hi / 1e3,
                p.load * 100.0
            ))
            .small(),
        );
        plan_strip(ui, p, 2, lo, hi, 0.0, 128.0, &|hz| {
            format!("{:.1} kHz from the plan's zero", hz / 1e3)
        });
    }
    egui::CollapsingHeader::new(
        RichText::new(format!("Terminals in the plan ({})", p.terminals.len()))
            .small()
            .strong(),
    )
    .id_salt("plan_terminals")
    .show(ui, |ui| {
        // Each terminal's level, when a return pool VFO has timed this plan
        // (see `pool_section`).
        let levels: Option<Vec<decsat_engine::tdma::pool::TerminalLevel>> =
            ui.data(|d| d.get_temp(plan_levels_id(vfo)));
        egui::Grid::new("plan_terminal_rows")
            .num_columns(6)
            .striped(true)
            .show(ui, |ui| {
                for h in ["terminal", "bursts/s", "share", "mostly", "level", "C/N"] {
                    ui.label(RichText::new(h).small().weak());
                }
                ui.end_row();
                for t in &p.terminals {
                    ui.label(
                        RichText::new(t.id.to_string())
                            .small()
                            .color(terminal_color(t.id)),
                    );
                    ui.label(RichText::new(format!("{:.1}", t.per_s)).small());
                    ui.label(RichText::new(format!("{:.1} %", t.share * 100.0)).small());
                    ui.label(
                        RichText::new(format!(
                            "{} × {}",
                            t.slots,
                            t.width_hz
                                .map_or("?".into(), |w| format!("{:.0} kHz", w / 1e3))
                        ))
                        .small(),
                    )
                    .on_hover_text(format!(
                        "Code {:04X}h, its commonest; bursts centred {:.0}–{:.0} kHz from the \
                         plan's zero, the latest {:.0} kHz",
                        t.code,
                        t.lo_hz / 1e3,
                        t.hi_hz / 1e3,
                        t.last_hz / 1e3
                    ));
                    ui.label(RichText::new(t.extra.map_or("–".into(), |x| x.to_string())).small())
                        .on_hover_text(
                            "The transmit level the plan gives its latest burst (11 bits): \
                             about 0.11 dB a step, the received power following it. It rises \
                             with the burst's symbol rate, about 9 a dB, so the terminal's \
                             Es/N0 is the same at any width; terminals differ by their link.",
                        );
                    let level = levels
                        .as_ref()
                        .and_then(|l| l.iter().find(|l| l.id == t.id));
                    level_cell(ui, level);
                    ui.end_row();
                }
            });
    });
    egui::CollapsingHeader::new(
        RichText::new(format!("Codes learned ({})", p.widths.len()))
            .small()
            .strong(),
    )
    .id_salt("plan_codes")
    .show(ui, |ui| {
        egui::Grid::new("plan_code_rows")
            .num_columns(5)
            .striped(true)
            .show(ui, |ui| {
                for h in ["code", "burst", "symbol rate", "bursts", "from"] {
                    ui.label(RichText::new(h).small().weak());
                }
                ui.end_row();
                for w in &p.widths {
                    ui.label(RichText::new(format!("{:04X}h", w.code)).small());
                    let mut b = format!("{} × {:.2} kHz", w.slots, w.width_hz / 1e3);
                    if w.centre_hz.abs() >= 5e3 {
                        b.push_str(&format!(", {:+.0} kHz off", w.centre_hz / 1e3));
                    }
                    ui.label(RichText::new(b).small());
                    // The symbol rate as measured on 172B, or estimated from
                    // the width (dimmed).
                    match w.rate {
                        Some(r) => ui
                            .label(
                                RichText::new(format!(
                                    "{:.2} kBd {}",
                                    r.symbol_rate_hz / 1e3,
                                    r.waveform.name()
                                ))
                                .small(),
                            )
                            .on_hover_text(format!(
                                "Measured on 172B's return: {} symbol periods over its {} \
                                 slot{} of 5 ms, the burst {} symbols of them (the rest its \
                                 ramps and guard).",
                                r.periods,
                                w.slots,
                                if w.slots == 1 { "" } else { "s" },
                                r.periods.saturating_sub(decsat_ts::newtec::BURST_SHORTFALL)
                            )),
                        None => ui
                            .label(
                                RichText::new(format!("≈{:.0} kBd", w.symbol_rate_hz / 1e3))
                                    .small()
                                    .weak(),
                            )
                            .on_hover_text(
                                "Not a code measured on 172B: estimated from its width, the \
                                 hub spacing bursts about 1.066 × the symbol rate + 5.7 kHz \
                                 apart.",
                            ),
                    };
                    ui.label(RichText::new(w.bursts.to_string()).small());
                    ui.label(
                        RichText::new(format!(
                            "{} pairs{}",
                            w.pairs,
                            if w.direct { "" } else { " (others)" }
                        ))
                        .small(),
                    );
                    ui.end_row();
                }
            });
    });
}

/// A terminal's colour in the plan maps: hues a golden angle apart.
fn terminal_color(id: u16) -> Color32 {
    let h = (f32::from(id) * 0.618_034).fract();
    egui::ecolor::Hsva::new(h, 0.55, 0.95, 1.0).into()
}

/// The latest `frames` of a burst plan, a row a slot (time down, the
/// newest frame at the bottom), across `lo_hz..hi_hz` of display frequency
/// — a burst's plan frequency plus `offset_hz` — each burst a box in its
/// terminal's colour, its terminal written in it where there is room;
/// `label` writes a display frequency for the hover.
#[allow(clippy::too_many_arguments)]
fn plan_strip(
    ui: &mut Ui,
    p: &decsat_ts::newtec::PlanView,
    frames: usize,
    lo_hz: f64,
    hi_hz: f64,
    offset_hz: f64,
    height: f32,
    label: &dyn Fn(f64) -> String,
) {
    let slots = usize::from(p.slots.max(1));
    let shown: Vec<&decsat_ts::newtec::PlanFrame> =
        p.recent.iter().rev().take(frames).rev().collect();
    if shown.is_empty() || hi_hz <= lo_hz {
        return;
    }
    let rows = shown.len() * slots;
    let (rect, resp) = ui.allocate_exact_size(
        vec2(ui.available_width() - RIGHT_PAD, height),
        Sense::hover(),
    );
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, CornerRadius::same(2), ui.visuals().extreme_bg_color);
    let row_h = rect.height() / rows as f32;
    let x_of = |hz: f64| rect.left() + rect.width() * (((hz - lo_hz) / (hi_hz - lo_hz)) as f32);
    let pointer = resp.hover_pos();
    let mut hover = None;
    for (fi, f) in shown.iter().enumerate() {
        let top = rect.top() + (fi * slots) as f32 * row_h;
        if fi > 0 {
            painter.hline(rect.x_range(), top, (1.0, Color32::from_gray(90)));
        }
        for b in &f.bursts {
            let Some((a, c)) = p.edges(b) else { continue };
            let r = egui::Rect::from_min_max(
                pos2(x_of(a + offset_hz), top + f32::from(b.slot) * row_h),
                pos2(
                    x_of(c + offset_hz),
                    top + f32::from(b.slot + b.slots()).min(slots as f32) * row_h,
                ),
            )
            .shrink(0.5);
            let col = terminal_color(b.terminal);
            painter.rect_filled(r, CornerRadius::ZERO, col.gamma_multiply(0.55));
            if r.width() > 18.0 && r.height() > 8.0 {
                painter.text(
                    r.center(),
                    egui::Align2::CENTER_CENTER,
                    b.terminal.to_string(),
                    egui::FontId::proportional(9.0),
                    Color32::WHITE,
                );
            }
            if pointer.is_some_and(|q| r.contains(q)) {
                hover = Some(format!(
                    "terminal {} · frame {} · slot {}{} · {:.1} kHz wide at {} (code {:04X}h)",
                    b.terminal,
                    f.counter,
                    b.slot,
                    if b.slots() > 1 {
                        format!("–{}", b.slot + b.slots() - 1)
                    } else {
                        String::new()
                    },
                    (c - a) / 1e3,
                    label((a + c) / 2.0 + offset_hz),
                    b.code
                ));
            }
        }
    }
    resp.on_hover_text(hover.unwrap_or_else(|| {
        format!(
            "The plan's latest {} frames, a row a slot, newest at the bottom; across, \
             {:.0} kHz",
            shown.len(),
            (hi_hz - lo_hz) / 1e3
        )
    }));
}

/// The decoder menu: every kind, the Comtech CDM presets folded into one
/// entry whose model [`cdm_model_menu`] chooses.
/// SCPC or TDMA (see [`SignalMode`]); whether it changed.
fn mode_switch(ui: &mut Ui, id: &str, mode: &mut SignalMode) -> bool {
    let before = *mode;
    ui.push_id(id, |ui| {
        ui.horizontal(|ui| {
            ui.selectable_value(mode, SignalMode::Scpc, SignalMode::Scpc.label())
                .on_hover_text(
                    "A continuous carrier: Identify, the modem and DVB decoders, the generic PSK \
                     (a burst landing on it is interference, coasted through)",
                );
            ui.selectable_value(mode, SignalMode::Tdma, SignalMode::Tdma.label())
                .on_hover_text(
                    "Terminals taking turns: the burst analyser — the carriers in the VFO, their \
                     bursts, layout, slots, terminals and code",
                );
            ui.selectable_value(mode, SignalMode::Analog, SignalMode::Analog.label())
                .on_hover_text(
                    "Analogue reception: AM, NFM, WFM/RDS, USB, LSB, DSB, CW and analogue TV",
                );
        });
    });
    *mode != before
}

fn decoder_menu(ui: &mut Ui, id: &str, decoder: &mut DecoderKind, mode: SignalMode) {
    let shown = if decoder.is_cdm() {
        DecoderKind::CDM_MENU
    } else {
        decoder.label()
    };
    egui::ComboBox::from_id_salt(id)
        .selected_text(shown)
        .show_ui(ui, |ui| {
            for k in DecoderKind::ALL.into_iter().filter(|k| k.fits(mode)) {
                if !k.is_cdm() {
                    ui.selectable_value(decoder, k, k.label());
                } else if k == DecoderKind::CDM[0] {
                    // The group's one entry, where its first member sits.
                    let r = ui
                        .selectable_label(decoder.is_cdm(), DecoderKind::CDM_MENU)
                        .on_hover_text(
                            "Its type found by itself (TPC 2964 or Viterbi, and the model from its \
                             data), or chosen next: CDM-570L TPC (IP), CDM-600L voice, CDM-570L \
                             Viterbi (radar), CDM-570L trunk (voice + ADS-B)",
                        );
                    if r.clicked() && !decoder.is_cdm() {
                        *decoder = DecoderKind::CDM[0];
                    }
                }
            }
        });
}

/// Which Comtech CDM: the model menu under [`decoder_menu`]'s CDM entry.
fn cdm_model_menu(ui: &mut Ui, id: &str, decoder: &mut DecoderKind) {
    egui::ComboBox::from_id_salt(id)
        .selected_text(decoder.cdm_model())
        .show_ui(ui, |ui| {
            for k in DecoderKind::CDM {
                ui.selectable_value(decoder, k, k.cdm_model());
            }
        });
}

/// A radar track feed (BSC blocks, the PH-ML carrier; or ASTERIX in HDLC
/// frames, the other CDM-570 radar carriers): the feed's state, the CSV
/// log, and the scope.
fn radar_card(
    ui: &mut Ui,
    r: &decsat_engine::RadarStageView,
    id: VfoId,
    actions: &mut Vec<Action>,
) {
    use decsat_engine::radar::tod_string;
    let v = &r.radar;
    ui.add_space(6.0);
    ui.label(RichText::new("Radar feed").strong());
    egui::Grid::new("radar").num_columns(2).show(ui, |ui| {
        if let Some(s) = v.source_label() {
            ui.label("Radar");
            ui.label(s).on_hover_text(
                "ASTERIX: the radar's System Area and Identification Codes, and where its \
                 north marker says it is (WGS-84)",
            );
            ui.end_row();
        }
        ui.label("Messages");
        ui.label(format!(
            "{} · {} track reports{}",
            v.messages,
            v.reports,
            v.tod
                .map_or(String::new(), |t| format!(" · {} UTC", tod_string(t)))
        ))
        .on_hover_text(if v.source.is_some() {
            "ASTERIX in HDLC frames: category 034 service messages (north marker, a \
             sector crossing every 11.25°) and category 048 target reports (position, \
             Mode A, Mode C, Mode S address, velocity)."
        } else {
            "BSC blocks: a message a sector (32 a scan), each with the tracks the beam \
             has just passed: 24-octet reports (x/y in 1/64 NM, Mode A, Mode C, ground \
             speed)."
        });
        ui.end_row();
        ui.label("Scan");
        ui.label(match v.scan_secs {
            Some(s) => format!("{s:.3} s ({:.1} rpm) · {} scans", 60.0 / s, v.scans),
            None => format!("{} scans", v.scans),
        });
        ui.end_row();
        ui.label("Tracks");
        let high = v
            .tracks
            .iter()
            .filter(|t| t.last.flight_level.is_some_and(|f| f >= 250))
            .count();
        ui.label(format!("{} · {high} at FL250 and above", v.tracks.len()));
        ui.end_row();
        if v.sector_jumps > 0 {
            ui.label("Lost");
            ui.label(format!("{} sector messages skipped", v.sector_jumps));
            ui.end_row();
        }
        if let Some((path, n)) = &r.log {
            ui.label("Log");
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
            let txt = format!("{} ({n} reports)", name.unwrap_or_default());
            if r.logging {
                ui.colored_label(Color32::from_rgb(230, 90, 90), format!("● {txt}"));
            } else {
                ui.label(format!("{txt}, stopped"));
            }
            ui.end_row();
        }
        if let Some(e) = &r.error {
            ui.label("Log");
            ui.colored_label(Color32::from_rgb(230, 90, 90), e);
            ui.end_row();
        }
    });
    ui.add_space(4.0);
    if ui
        .button(format!("📡 Radar scope ({} tracks)", v.tracks.len()))
        .on_hover_text("The tracks on a PPI, north up, the radar at the centre; Record logs every report to CSV")
        .clicked()
    {
        actions.push(Action::OpenRadarScope(id));
    }
}

/// A radar station's monitoring traffic found in the IP (`decsat_ip::rcms`):
/// the station's flow and counts, then each unit with its points. Not
/// target data: the units' own reports about themselves.
fn radar_station_card(ui: &mut Ui, st: &decsat_ip::rcms::StationView) {
    use decsat_ip::rcms::{SECTION_FLOAT, SECTION_TEXT, float_text};
    ui.add_space(6.0);
    ui.label(RichText::new("Radar station (monitoring)").strong())
        .on_hover_text(
            "A radar site's control and monitoring traffic (its RCMS) in UDP multicast: what each unit of the radar says about itself — states, counters, measured values, firmware versions. No targets travel this way. The units are named by the station's own unit table; what each point means is not known, only its number.",
        );
    egui::Grid::new(("rcms", st.flow.to_string()))
        .num_columns(2)
        .show(ui, |ui| {
            ui.label("Sent");
            ui.label(RichText::new(st.flow.to_string()).monospace().small());
            ui.end_row();
            if let Some((sac, sic)) = crate::radar_scope::station_radar(st) {
                ui.label("Radar");
                ui.label(format!("SAC {sac} SIC {sic}")).on_hover_text(
                    "Which radar this station is: known from outside the traffic (it does not \
                     say), or as chosen in the radar scope. The scope draws that radar's \
                     ASTERIX targets when a VFO decodes them.",
                );
                ui.end_row();
            }
            ui.label("Messages");
            ui.label(format!(
                "{} · {} repeats{}",
                st.messages,
                st.repeats,
                if st.unread > 0 {
                    format!(" · {} not read", st.unread)
                } else {
                    String::new()
                }
            ))
            .on_hover_text("Each message is sent two to four times over; repeats are not updates");
            ui.end_row();
            let named = st.units.iter().filter(|u| u.name.is_some()).count();
            let heard = st
                .units
                .iter()
                .filter(|u| u.name.is_some() && u.last.is_some())
                .count();
            let others = st.units.len() - named;
            ui.label("Units");
            ui.label(format!(
                "{named} in its table, {heard} of them heard{}",
                if others > 0 {
                    format!(" · {others} others")
                } else {
                    String::new()
                }
            ))
            .on_hover_text(
                "The station names its units in a table it sends every 10 s; the others \
                 (keep-alives, the table's sender) are listed by number",
            );
            ui.end_row();
        });
    for u in &st.units {
        let changing = u.points.iter().filter(|p| p.changes > 0).count();
        let when = match u.last {
            Some(t) => format!("{:.0} s ago", (st.now - t).max(0.0)),
            None => "not heard".into(),
        };
        let head = format!(
            "{} · {} points{} · {when}",
            u.label(),
            u.points.len(),
            if changing > 0 {
                format!(", {changing} changing")
            } else {
                String::new()
            }
        );
        egui::CollapsingHeader::new(RichText::new(head).small())
            .id_salt(("rcms_unit", st.flow.to_string(), u.unit))
            // Open at first where measurements move (the pedestal's floats).
            .default_open(
                u.points
                    .iter()
                    .any(|p| p.changes > 0 && p.section == SECTION_FLOAT),
            )
            .show(ui, |ui| {
                if let Some(c) = u.category {
                    let kinds: Vec<String> = u
                        .messages
                        .iter()
                        .map(|(k, n)| format!("{} {n}", decsat_ip::rcms::kind_name(*k)))
                        .collect();
                    ui.label(RichText::new(format!("category {c} · {}", kinds.join(", "))).small());
                }
                if u.points.is_empty() {
                    return;
                }
                // The changing points first: those are the measurements.
                let mut pts: Vec<&decsat_ip::rcms::PointView> = u.points.iter().collect();
                pts.sort_by_key(|p| (p.changes == 0, p.section, p.id));
                egui::Grid::new(("rcms_pts", st.flow.to_string(), u.unit))
                    .num_columns(4)
                    .striped(true)
                    .show(ui, |ui| {
                        for h in ["point", "value", "range", "updates"] {
                            ui.label(RichText::new(h).small().strong());
                        }
                        ui.end_row();
                        for p in pts {
                            let what = match p.section {
                                SECTION_FLOAT => "float",
                                SECTION_TEXT => "text",
                                _ => "integer",
                            };
                            ui.label(RichText::new(p.id.to_string()).monospace().small())
                                .on_hover_text(format!("{what}, section type {}", p.section));
                            ui.label(RichText::new(p.value.to_string()).monospace().small());
                            let range = match p.range {
                                Some((lo, hi)) if p.changes > 0 => {
                                    format!("{}–{}", float_text(lo), float_text(hi))
                                }
                                _ => "steady".into(),
                            };
                            ui.label(RichText::new(range).small());
                            ui.label(RichText::new(p.updates.to_string()).small());
                            ui.end_row();
                        }
                    });
            });
    }
}

/// Why a flow is called encrypted.
const ENCRYPTED_TIP: &str = "Every UDP checksum in this flow fails while the IP header's \
     checksum and the link's FCS hold: the payloads were changed after the sender made \
     them, by an encryptor on the way. Their contents cannot be read (the Q-Flex sites' \
     networks: SNMP and the 233.71.15.x:50000 multicast, random data in 16-byte blocks).";

/// The vendor CRC at the end of each data field.
const VENDOR_TRAILER_TIP: &str = "The last 4 bytes of each data field are a CRC-32 of the \
     BBHEADER and the field (04C11DB7h, from 0, no final XOR), taken off before GSE. Seen on \
     one network's four ACM outbounds (1.0, 1.2, 2.7 MS/s), whose GSE length counts its own \
     header; its fragmented PDUs' own total length and CRC are not the standard's, so they \
     are passed on when every frame they came in passed this CRC and no fragment is missing.";

/// What the non-IP PDUs' byte entropy says.
const PDU_ENTROPY_TIP: &str = "Byte entropy of the PDUs that are not IP. Random bytes read \
     8.00 bits/byte; headers, counters, text or fill read well under 7.9. Random PDUs are \
     ciphertext: a VSAT network's link encryption (seen on the 1.2 and 2.7 MS/s ACM \
     outbounds: every frame full, one type-0005h PDU each, no counter, checksum or repeat). \
     Nothing in them can be read.";

/// IP out of GSE: where it comes from, how much, who is talking, and the
/// PCAP.
/// UDP flows carrying transport packets (multicast television): each with
/// its header and rate; the one taken shows as the MPEG-TS below, and a
/// click takes another.
fn udp_ts_section(ui: &mut Ui, g: &GseView, id: VfoId, actions: &mut Vec<Action>) {
    ui.add_space(4.0);
    ui.label(RichText::new("MPEG-TS in UDP").small().strong())
        .on_hover_text(
            "UDP datagrams that end in whole 188-byte transport packets: bare, behind RTP, \
             or behind a sender's own header (a sequence number). The one taken is this \
             VFO's MPEG-TS below — services, the analyser, the in-app player — and is \
             written to a .ts beside the PCAP while that records.",
        );
    egui::Grid::new("udp_ts")
        .num_columns(2)
        .striped(true)
        .show(ui, |ui| {
            for u in &g.udp_ts {
                ui.label(
                    RichText::new(format!(
                        "{} ← {} · {} · {}",
                        u.dst,
                        u.src.ip(),
                        u.header.describe(),
                        format::bitrate(u.bps)
                    ))
                    .monospace()
                    .small(),
                );
                if g.udp_ts_taken == Some(u.dst) {
                    ui.label(RichText::new("shown below").small());
                } else if ui
                    .small_button("Take")
                    .on_hover_text("Make this flow's transport stream the VFO's MPEG-TS")
                    .clicked()
                {
                    actions.push(Action::TakeUdpTs(id, u.dst));
                }
                ui.end_row();
            }
        });
}

fn gse_card(ui: &mut Ui, g: &GseView, id: VfoId, actions: &mut Vec<Action>) {
    for st in &g.radar_stations {
        radar_station_card(ui, st);
    }
    if !g.radar_stations.is_empty() {
        ui.add_space(4.0);
        if ui
            .button("📡 Radar scope")
            .on_hover_text(
                "The station's units and measurements beside a PPI. The monitoring traffic carries no targets and no antenna bearing: the PPI draws those of a radar feed another VFO decodes (ASTERIX or BSC), chosen in the scope",
            )
            .clicked()
        {
            actions.push(Action::OpenRadarScope(id));
        }
    }
    ui.add_space(6.0);
    ui.label(RichText::new("IP").strong());
    egui::Grid::new("gse").num_columns(2).show(ui, |ui| {
        ui.label("Source");
        let txt = match (g.source, &g.mpe) {
            (Some(Source::Gse(v)), _) => format!("GSE, {}", v.label()),
            (Some(Source::Blind), _) => "blind IPv4 search (no GSE variant fits)".into(),
            (None, Some(m)) => {
                let pids: Vec<String> = m.pids.keys().map(|p| format!("{p:#06x}")).collect();
                format!("MPE on PID {} · {} datagrams", pids.join(", "), m.datagrams)
            }
            (None, None) if g.link.is_none() && g.other_encrypted => {
                "none: the GSE PDUs are encrypted".into()
            }
            (None, None) => g.link.clone().unwrap_or_else(|| "no IP found yet".into()),
        };
        ui.label(txt);
        ui.end_row();
        ui.label("IP packets");
        ui.label(format!(
            "{} ({:.1} MB) · IPv4 {} · IPv6 {}",
            g.packets,
            g.bytes as f64 / 1e6,
            g.ipv4,
            g.ipv6
        ));
        ui.end_row();
        if g.ip_bps > 0.0 {
            ui.label("IP rate");
            ui.label(format::bitrate(g.ip_bps));
            ui.end_row();
        }
        let (frags, rebuilt, lost) = g.fragments;
        if frags > 0 {
            ui.label("Fragments");
            ui.label(format!(
                "{frags} IPv4 fragments → {rebuilt} datagrams{}",
                if lost > 0 {
                    format!(" · {lost} incomplete")
                } else {
                    String::new()
                }
            ))
            .on_hover_text(
                "Datagrams larger than the link's MTU arrive in pieces (RFC 791); \
                 they are put back together before the audio and text are read",
            );
            ui.end_row();
        }
        if !g.protocols.is_empty() {
            ui.label("Protocols");
            // The most seen first, and only those: errors in an unlocked
            // carrier's data make packets of every protocol number, and a
            // grid's label does not wrap, so the whole list on one line
            // pushed the panel's other rows out of sight.
            const SHOWN: usize = 8;
            let mut by_count: Vec<(u8, u64)> = g.protocols.iter().map(|(&p, &n)| (p, n)).collect();
            // Rust note: `Reverse` turns the ascending sort into most first;
            // the protocol number breaks ties so the order stays put.
            by_count.sort_by_key(|&(p, n)| (std::cmp::Reverse(n), p));
            let names: Vec<String> = by_count
                .iter()
                .map(|&(p, n)| {
                    let name = match p {
                        6 => "TCP".to_string(),
                        17 => "UDP".to_string(),
                        1 => "ICMP".to_string(),
                        58 => "ICMPv6".to_string(),
                        other => format!("proto {other}"),
                    };
                    format!("{name} {n}")
                })
                .collect();
            let mut line = names[..names.len().min(SHOWN)].join(" · ");
            if names.len() > SHOWN {
                let rest: u64 = by_count[SHOWN..].iter().map(|&(_, n)| n).sum();
                line += &format!(" · {} more ({rest})", names.len() - SHOWN);
            }
            let r = ui.label(line);
            if names.len() > SHOWN {
                // The rest on hover, a few a line.
                let all: Vec<String> = names.chunks(6).map(|c| c.join(" · ")).collect();
                r.on_hover_text(all.join(
                    "
",
                ));
            }
            ui.end_row();
        }
        if g.encrypted_flows > 0 {
            ui.label("Encrypted");
            ui.label(format!(
                "{} flow{}: UDP checksums fail",
                g.encrypted_flows,
                if g.encrypted_flows == 1 { "" } else { "s" }
            ))
            .on_hover_text(ENCRYPTED_TIP);
            ui.end_row();
        }
        if g.trailers > 0 {
            ui.label("Framing");
            ui.label(format!(
                "vendor CRC-32 on every data field ({})",
                g.trailers
            ))
            .on_hover_text(VENDOR_TRAILER_TIP);
            ui.end_row();
        }
        if !g.other_protocols.is_empty() {
            ui.label("Not IP");
            // DVB-RCS2's own types (EN 301 545-2 Table 5-1) named.
            let v: Vec<String> = g
                .other_protocols
                .iter()
                .map(|(t, n)| match t {
                    0x0081 => format!("0x0081 NCR (RCS2) ×{n}"),
                    0x0082 => format!("0x0082 RCS2 signalling ×{n}"),
                    0x0085 => format!("0x0085 TRANSEC ×{n}"),
                    0x0086 => format!("0x0086 encrypted layer 2 ×{n}"),
                    _ => format!("0x{t:04X} ×{n}"),
                })
                .collect();
            ui.label(v.join(", "));
            ui.end_row();
            if let Some(h) = g.other_entropy {
                ui.label("Contents");
                let r = if g.other_encrypted {
                    ui.label(format!("random, {h:.2} bits/byte: encrypted"))
                } else {
                    ui.label(format!("{h:.2} bits/byte: structured"))
                };
                r.on_hover_text(PDU_ENTROPY_TIP);
                ui.end_row();
            }
        }
        if let Some((path, n)) = &g.pcap {
            ui.label("PCAP");
            if let Some(e) = &g.pcap_error {
                ui.colored_label(Color32::from_rgb(230, 110, 110), e);
            } else if g.pcap_active {
                ui.colored_label(Color32::from_rgb(230, 90, 90), format!("● {n} packets"));
            } else {
                ui.label(format!("stopped, {n} packets"));
            }
            ui.end_row();
            ui.label("");
            ui.label(RichText::new(path.display().to_string()).small());
            ui.end_row();
        }
        if let Some((n, dropped)) = g.wireshark {
            ui.label("Wireshark");
            let lost = if dropped > 0 {
                format!(", {dropped} dropped (it fell behind)")
            } else {
                String::new()
            };
            ui.colored_label(
                Color32::from_rgb(110, 190, 120),
                format!("▶ {n} packets live{lost}"),
            );
            ui.end_row();
        }
    });
    if !g.top.is_empty() {
        ui.add_space(4.0);
        ui.label(
            RichText::new(format!("Top flows (of {})", g.flows))
                .small()
                .strong(),
        );
        egui::Grid::new("flows")
            .num_columns(3)
            .striped(true)
            .show(ui, |ui| {
                for f in &g.top {
                    let r = ui.label(
                        RichText::new(format!(
                            "{} → {}{}",
                            f.src,
                            f.dst,
                            if f.encrypted() { " · encrypted" } else { "" }
                        ))
                        .monospace()
                        .small(),
                    );
                    if f.encrypted() {
                        r.on_hover_text(ENCRYPTED_TIP);
                    }
                    ui.label(RichText::new(format!("{}", f.packets)).small());
                    ui.label(RichText::new(format!("{:.1} kB", f.bytes as f64 / 1e3)).small());
                    ui.end_row();
                }
            });
    }
    if !g.udp_ts.is_empty() {
        udp_ts_section(ui, g, id, actions);
    }
    if let Some(r) = &g.radio {
        radio_section(ui, r);
    }
    if let Some(d) = &g.dns {
        dns_section(ui, d, id, actions);
    }
    if let Some(h) = &g.hub {
        hub_section(ui, h, id);
    }
    if let Some(r2) = &g.rcs2 {
        rcs2_section(ui, r2, id);
    }
    if g.labels >= 2 {
        terminals_section(ui, g);
    }
    if g.mpe.is_some() && g.source.is_none() {
        return; // no GSE to compare variants of
    }
    egui::CollapsingHeader::new("GSE variants")
        .id_salt("gse_variants")
        .show(ui, |ui| {
            egui::Grid::new("variants").num_columns(4).show(ui, |ui| {
                ui.label(RichText::new("variant").small());
                ui.label(RichText::new("IP").small());
                ui.label(RichText::new("reassembled").small());
                ui.label(RichText::new("CRC ok / bad").small());
                ui.end_row();
                for r in &g.variants {
                    ui.label(RichText::new(r.variant.label()).small());
                    ui.label(RichText::new(r.ip_packets.to_string()).small());
                    let reassembled = if r.stats.vouched > 0 {
                        format!("{} ({} by frame CRC)", r.stats.reassembled, r.stats.vouched)
                    } else {
                        r.stats.reassembled.to_string()
                    };
                    ui.label(RichText::new(reassembled).small());
                    ui.label(
                        RichText::new(format!("{} / {}", r.stats.crc_ok, r.stats.crc_bad)).small(),
                    );
                    ui.end_row();
                }
            });
        });
}

/// A GSE label as text: a MAC (6 bytes), 3 bytes, or broadcast.
fn label_text(l: &decsat_gse::Label) -> String {
    match l {
        decsat_gse::Label::None => "broadcast".into(),
        decsat_gse::Label::Three(b) => format!("{:02x}{:02x}{:02x}", b[0], b[1], b[2]),
        decsat_gse::Label::Six(b) => b
            .iter()
            .map(|x| format!("{x:02x}"))
            .collect::<Vec<_>>()
            .join(":"),
    }
}

/// What the terminals table says.
const TERMINALS_TIP: &str = "Each GSE label is a receiver address — on a VSAT hub's \
     outbound, a terminal's MAC. On an ACM outbound the hub picks each frame's MODCOD for \
     the terminals whose data it carries, from the reception they report, so the MODCODs a \
     terminal is sent are its downlink as the hub sees it: one sent 16APSK 3/4 has at least \
     that MODCOD's QEF Es/N0 at its dish. 'Needs' is the QEF of the MODCOD that carried \
     most of its bytes. Broadcast PDUs carry no label.";

/// The GSE labels (terminals) the most bytes went to, with the MODCODs the
/// hub sent each in.
fn terminals_section(ui: &mut Ui, g: &GseView) {
    ui.add_space(4.0);
    egui::CollapsingHeader::new(
        RichText::new(format!("Terminals ({} GSE labels)", g.labels))
            .small()
            .strong(),
    )
    .id_salt("terminals")
    .default_open(true)
    .show(ui, |ui| {
        ui.label(
            RichText::new("hover for what the MODCODs say")
                .small()
                .weak(),
        )
        .on_hover_text(TERMINALS_TIP);
        egui::Grid::new("terminal_rows")
            .num_columns(4)
            .striped(true)
            .show(ui, |ui| {
                for h in ["label", "data", "MODCODs", "needs"] {
                    ui.label(RichText::new(h).small().weak());
                }
                ui.end_row();
                for t in g.terminals.iter().take(24) {
                    let total = t.stats.bytes.max(1) as f64;
                    let mut mc: Vec<(&u8, &u64)> = t.stats.modcods.iter().collect();
                    mc.sort_by(|a, b| b.1.cmp(a.1));
                    let shares: Vec<String> = mc
                        .iter()
                        .take(2)
                        .map(|&(&m, &b)| {
                            format!(
                                "{} {:.0}%",
                                decsat_core::modcod_name(m),
                                100.0 * b as f64 / total
                            )
                        })
                        .collect();
                    let addrs: Vec<String> = t.stats.addrs.iter().map(|a| a.to_string()).collect();
                    let r = ui.label(RichText::new(label_text(&t.label)).monospace().small());
                    if !addrs.is_empty() {
                        r.on_hover_text(format!(
                            "IP to {}{}",
                            addrs.join(", "),
                            if t.isi > 0 {
                                format!(" · ISI {}", t.isi)
                            } else {
                                String::new()
                            }
                        ));
                    }
                    ui.label(
                        RichText::new(format!("{:.1} kB", t.stats.bytes as f64 / 1e3)).small(),
                    );
                    ui.label(RichText::new(shares.join(" · ")).small());
                    let needs = t
                        .main_modcod()
                        .and_then(decsat_core::qef_es_n0_db)
                        .map_or("–".to_string(), |q| format!("{q:.1} dB"));
                    ui.label(RichText::new(needs).small())
                        .on_hover_text(TERMINALS_TIP);
                    ui.end_row();
                }
            });
    });
}

/// DNS in the link's UDP: a summary and a button for the window
/// (`crate::dns_viewer`) that lists the names, answers and servers.
fn dns_section(ui: &mut Ui, d: &decsat_ip::dns::DnsView, id: VfoId, actions: &mut Vec<Action>) {
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        if ui
            .button(format!("🔍 DNS ({} names)", d.names_total))
            .on_hover_text(
                "Every name asked for in the link's DNS, its answers, the servers and clients",
            )
            .clicked()
        {
            actions.push(Action::OpenDnsViewer(id));
        }
        let text = if d.queries + d.responses == 0 {
            format!("{} port-53 datagrams, none readable", d.unparsed)
        } else {
            format!("{} queries · {} answers", d.queries, d.responses)
        };
        ui.label(RichText::new(text).small());
    });
}

/// One radio's own mute and volume (`decsat_engine::radio_mix`), under the
/// app's volume: the link's radios are heard together, a muted one left
/// out.
fn radio_level_control(ui: &mut Ui, stream: &str) {
    use decsat_engine::radio_mix;
    let mut l = radio_mix::level(stream);
    let before = l;
    let (icon, tip) = if l.muted {
        ("🔇", "Unmute this radio")
    } else {
        (
            "🔊",
            "Mute this radio: the link's radios are heard together, this one left out",
        )
    };
    if ui.small_button(icon).on_hover_text(tip).clicked() {
        l.muted = !l.muted;
    }
    // Rust note: `scope` keeps the narrower slider width to this slider.
    ui.scope(|ui| {
        ui.spacing_mut().slider_width = 60.0;
        let r = ui
            .add(egui::Slider::new(&mut l.volume, 0.0..=1.0).show_value(false))
            .on_hover_text(format!("This radio's volume {:.0} %", l.volume * 100.0));
        // Turning it up is asking to hear it.
        if r.changed() && l.volume > 0.0 {
            l.muted = false;
        }
    });
    if l != before {
        radio_mix::set_level(stream, l);
    }
}

/// ED-137 radio over IP: each stream's signalling now and so far, the SIP
/// dialogs, the latest changes.
fn radio_section(ui: &mut Ui, r: &decsat_ip::ed137::RadioView) {
    ui.add_space(6.0);
    ui.label(RichText::new("Radio over IP (ED-137)").strong())
        .on_hover_text(
            "EUROCAE ED-137: air traffic control radio carried as VoIP. Each RTP packet \
             carries the radio's signalling in its header extension — push-to-talk and its \
             type, squelch, the PTT's id, signal quality; R2S keep-alives (payload type 123) \
             carry it without sound. SIP sets the sessions up; its SDP says what the radio is.",
        );
    // Those still sending; the rest folded away.
    let (live, gone) = r.live_and_gone();
    radio_streams(ui, "radio_streams", &live);
    if !gone.is_empty() {
        egui::CollapsingHeader::new(format!("Ended or stray streams ({})", gone.len()))
            .id_salt("radio_gone")
            .show(ui, |ui| radio_streams(ui, "radio_streams_gone", &gone))
            .header_response
            .on_hover_text(
                "Streams with no packet for 10 s: sessions that ended, and ones that errors \
                 in an address or SSRC made out of a few packets of a real stream",
            );
    }
    radio_section_rest(ui, r);
}

/// A grid of ED-137 streams: each one's mute and volume, its PTT and
/// squelch now, its counts so far.
fn radio_streams(ui: &mut Ui, id: &str, streams: &[&decsat_ip::ed137::StreamView]) {
    let ptt_on = Color32::from_rgb(240, 90, 80);
    let squelch_open = Color32::from_rgb(90, 200, 120);
    egui::Grid::new(id)
        .num_columns(2)
        .striped(true)
        .show(ui, |ui| {
            for s in streams {
                let n = &s.now;
                let label = s.label();
                ui.label(RichText::new(&label).monospace().small());
                ui.horizontal(|ui| {
                    radio_level_control(ui, &label);
                    if n.ptt.on() {
                        ui.colored_label(ptt_on, format!("{} · id {}", n.ptt.name(), n.ptt_id));
                    } else {
                        ui.label("PTT off");
                    }
                    if n.squelch {
                        ui.colored_label(squelch_open, "squelch open");
                    } else {
                        ui.label("squelch closed");
                    }
                });
                ui.end_row();
                let features: Vec<String> = n.features.iter().map(|f| f.describe()).collect();
                ui.label("");
                ui.label(
                    RichText::new(format!(
                        "{} keep-alives · {} with sound · PTT {}× ({:.1} s) · squelch {}× ({:.1} s) · {} lost",
                        s.keepalives,
                        s.voice,
                        s.ptt_on,
                        s.ptt_secs,
                        s.squelch_on,
                        s.squelch_secs,
                        s.lost
                    ))
                    .small(),
                )
                .on_hover_text(if features.is_empty() {
                    "no additional features".to_string()
                } else {
                    features.join("\n")
                });
                ui.end_row();
            }
        });
}

/// The radio section under its streams: stray packets, the SIP dialogs,
/// the changes.
fn radio_section_rest(ui: &mut Ui, r: &decsat_ip::ed137::RadioView) {
    if r.stray > 0 {
        ui.label(
            RichText::new(format!(
                "{} stray packets (an SSRC or address hit by errors)",
                r.stray
            ))
            .small(),
        );
    }
    if !r.sessions.is_empty() {
        egui::CollapsingHeader::new(format!("SIP dialogs ({})", r.session_count))
            .id_salt("radio_sip")
            .show(ui, |ui| {
                for d in &r.sessions {
                    let mut line = format!(
                        "{:.0} s · {} → {} · {}",
                        d.first_time,
                        d.from,
                        d.to,
                        d.messages.join(", ")
                    );
                    if let Some(o) = d.outcome {
                        line += &format!(" · {}", o.name());
                    }
                    let mut tip: Vec<String> = vec![format!("Call-ID {}", d.call_id)];
                    tip.extend(d.extra.iter().map(|(k, v)| format!("{k}: {v}")));
                    if let Some(m) = &d.media {
                        tip.push(format!("SDP m={m}"));
                    }
                    tip.extend(
                        d.attributes
                            .iter()
                            .filter(|(k, _)| k != "rtpmap")
                            .map(|(k, v)| {
                                if v.is_empty() {
                                    format!("a={k}")
                                } else {
                                    format!("a={k}:{v}")
                                }
                            }),
                    );
                    if d.outcome.is_some() {
                        tip.push(
                            "refused: its ACK reuses the INVITE's transaction (an error \
                             answer, sent the other way); accepted: its ACK is a new one"
                                .into(),
                        );
                    }
                    ui.label(RichText::new(line).small())
                        .on_hover_text(tip.join("\n"));
                }
            });
    }
    if !r.events.is_empty() {
        egui::CollapsingHeader::new(format!("Changes ({})", r.events.len()))
            .id_salt("radio_events")
            .show(ui, |ui| {
                for e in r.events.iter().rev().take(30) {
                    ui.label(
                        RichText::new(format!("{:8.1} s  {}  ({})", e.time, e.what, e.stream))
                            .monospace()
                            .small(),
                    );
                }
            });
    }
}

fn psk_note(ui: &mut Ui) {
    ui.label(
        RichText::new(
            "One byte per symbol: its DVB-S2 bit label (BPSK: 0 = +1). Without a \
             preamble the phase is ambiguous by the constellation's symmetry, so the \
             labels may be a fixed rotation of the sent ones.",
        )
        .weak()
        .small(),
    );
}

/// `live`: Identify's live view of the carrier, when it is running.
fn identification_card(
    ui: &mut Ui,
    id: &Identification,
    abs_center: f64,
    live: Option<&CarrierState>,
) {
    let (headline, col) = match &id.verdict {
        Verdict::NoSignal => ("No signal".to_string(), Color32::GRAY),
        Verdict::Carrier => (
            "Narrow carrier".to_string(),
            Color32::from_rgb(200, 200, 120),
        ),
        Verdict::DvbS2(d) => {
            let kind = if d.is_s2x() { "DVB-S2X" } else { "DVB-S2" };
            let mode = if d.variable_coding() {
                "ACM / VCM"
            } else {
                "CCM"
            };
            (format!("{kind} — {mode}"), Color32::from_rgb(110, 220, 110))
        }
        Verdict::NotDvbS2 { hint } => (hint.clone(), Color32::from_rgb(240, 190, 90)),
    };
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new(headline).size(16.0).color(col).strong());
        egui::Grid::new("ident")
            .num_columns(2)
            .spacing([8.0, 2.0])
            .show(ui, |ui| {
                if let Some(rs) = id.symbol_rate {
                    ui.label("Symbol rate");
                    let how = match id.symbol_rate_source {
                        Some(RateSource::Timing) => "timing loop",
                        Some(RateSource::Cyclic) => "cyclic line",
                        Some(RateSource::Enbw) => "spectrum width, approx.",
                        None => "",
                    };
                    ui.label(format!("{}  ({how})", format::rate(rs)));
                    ui.end_row();
                }
                if let Some(r) = id.roll_off {
                    ui.label("Roll-off");
                    ui.label(format!("{:.2}", r.as_f64()));
                    ui.end_row();
                }
                // For DVB-S2 the PLHEADERs say exactly which modulations are
                // in use; the blind estimate only matters when they cannot.
                // (On an ACM carrier the blind classifier sees a mixture of
                // constellations and would report something meaningless.)
                if let Verdict::DvbS2(d) = &id.verdict {
                    let mut mods: Vec<&str> = d
                        .modcods
                        .keys()
                        .filter_map(|&m| decsat_core::modcod(m, decsat_core::FecFrame::Normal))
                        .map(|mc| mc.modulation.name())
                        .collect();
                    mods.dedup();
                    if !mods.is_empty() {
                        ui.label("Modulation");
                        ui.label(format!("{} (from the PLHEADERs)", mods.join(" / ")));
                        ui.end_row();
                    }
                } else if let Some(c) = id.constellation {
                    ui.label("Constellation");
                    let txt = match c {
                        ConstellationGuess::Unclear => "unclear".into(),
                        _ => format!("{} (estimate)", c.label()),
                    };
                    ui.label(txt);
                    ui.end_row();
                }
                if let Some(p) = &id.frame_structure {
                    ui.label("Frames");
                    ui.label(p.describe()).on_hover_text(format!(
                        "Symbols that repeat every frame (a header, unique word or pilots) \
                         found by autocorrelation: {:.0}× above the noise, over {} frames. \
                         Their layout fingerprints the framing even without a decoder.",
                        p.prominence, p.frames
                    ));
                    ui.end_row();
                }
                ui.label("Centre");
                ui.label(format!(
                    "{} ({:+.1} kHz in VFO)",
                    format::freq(abs_center + id.center_offset_hz),
                    id.center_offset_hz / 1e3
                ));
                ui.end_row();
                ui.label("Occupied");
                ui.label(format::freq(id.occupied_bw_hz));
                ui.end_row();
                ui.label("S/N (spectrum)");
                ui.label(format!("{:.1} dB", id.snr_db));
                ui.end_row();
                if let Some(c) = live {
                    // Live: the demodulator running between identifications.
                    ui.label("Carrier");
                    if c.locked {
                        ui.colored_label(
                            Color32::from_rgb(110, 220, 110),
                            format!("locked · {} (live)", c.snr_text()),
                        );
                    } else {
                        ui.colored_label(Color32::from_rgb(230, 150, 90), "not locked (live)");
                    }
                    ui.end_row();
                } else if let (Some(mer), Some(coh)) = (id.mer_db, id.coherence) {
                    ui.label("Carrier");
                    if id.carrier_locked {
                        ui.colored_label(
                            Color32::from_rgb(110, 220, 110),
                            format!("locked · Es/N0 {mer:.1} dB"),
                        );
                    } else {
                        ui.colored_label(
                            Color32::from_rgb(230, 150, 90),
                            format!("not locked (coherence {coh:.2})"),
                        );
                    }
                    ui.end_row();
                }
                if let Some(f) = id.carrier_offset_hz {
                    ui.label("Residual offset");
                    ui.label(format!("{f:+.0} Hz"));
                    ui.end_row();
                }
                if let Verdict::DvbS2(d) = &id.verdict {
                    ui.label("Frames");
                    ui.label(format!(
                        "{} confirmed of {} headers; {} with pilots, {} short, {} dummy",
                        d.headers_confirmed,
                        d.headers_seen,
                        d.with_pilots,
                        d.short_frames,
                        d.dummy_frames
                    ));
                    ui.end_row();
                }
            });
        if let Verdict::DvbS2(d) = &id.verdict {
            let counts: BTreeMap<u8, u64> =
                d.modcods.iter().map(|(&k, &v)| (k, v as u64)).collect();
            modcod_table(ui, &counts);
        }
    });
}

// The DVB card's colours: each standard's, and a stage's health in the
// app's usual green, amber and red.
const DVB_S2X: Color32 = Color32::from_rgb(100, 170, 255);
const DVB_S2: Color32 = Color32::from_rgb(110, 220, 110);
const DVB_S: Color32 = Color32::from_rgb(240, 230, 90);
const HEALTH_OK: Color32 = Color32::from_rgb(110, 220, 110);
const HEALTH_WARN: Color32 = Color32::from_rgb(240, 200, 80);
const HEALTH_BAD: Color32 = Color32::from_rgb(230, 110, 110);
/// Clear of the side panel's scroll bar, which egui floats over the content.
const RIGHT_PAD: f32 = 6.0;

/// A card's title bar, as the DVB card has it: the name in the mode's colour
/// on a tint of it, ruled underneath, with the space-segment frequency and
/// the symbol rate at the right. `width_hz` stands in for a symbol rate
/// there is none of (an analogue mode's bandwidth); `exact` is whether the
/// frequency is the carrier's as measured (else it is shown grey).
fn title_bar(
    ui: &mut Ui,
    title: &str,
    colour: Color32,
    symbol_rate: Option<f64>,
    width_hz: Option<f64>,
    space_hz: Option<f64>,
    exact: bool,
) {
    let grey = ui.visuals().weak_text_color();
    let strong = ui.visuals().strong_text_color();
    let (rate, unit) = match (symbol_rate, width_hz) {
        (Some(r), _) if r >= 1e6 => (format!("{:.3}", r / 1e6), "MS/s"),
        (Some(r), _) => (format!("{:.1}", r / 1e3), "kS/s"),
        (None, Some(w)) if w >= 1e6 => (format!("{:.3}", w / 1e6), "MHz wide"),
        (None, Some(w)) => (format!("{:.1}", w / 1e3), "kHz wide"),
        (None, None) => ("–".to_string(), ""),
    };
    let bar = egui::Frame::new()
        .fill(colour.gamma_multiply(0.15))
        .corner_radius(CornerRadius {
            nw: 4,
            ne: 4,
            sw: 0,
            se: 0,
        })
        .inner_margin(egui::Margin {
            left: 8,
            right: 8 + RIGHT_PAD as i8,
            top: 3,
            bottom: 3,
        })
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(title)
                        .monospace()
                        .size(14.0)
                        .strong()
                        .color(colour),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(RichText::new(unit).size(11.0).weak());
                    ui.label(RichText::new(rate).monospace().size(20.0).color(strong));
                    if let Some(f) = space_hz {
                        ui.add_space(10.0);
                        ui.label(RichText::new("MHz").size(11.0).weak());
                        ui.label(
                            RichText::new(format!("{:.3}", f / 1e6))
                                .monospace()
                                .size(16.0)
                                .color(if exact { strong } else { grey }),
                        )
                        .on_hover_text(
                            "Space-segment frequency: the carrier's downlink as received — \
                             the radio's tuning, the LNB's LO and trim and the VFO, plus the \
                             demodulator's offset once locked (grey: the VFO's centre only). \
                             As good as the LO trim: an untrimmed LNB is off by kHz.",
                        );
                    }
                });
            });
        })
        .response;
    ui.painter().hline(
        bar.rect.x_range(),
        bar.rect.bottom(),
        egui::Stroke::new(2.0, colour),
    );
    ui.add_space(4.0);
}

/// A mode's name for its card's title bar.
fn mode_title(decoder: DecoderKind) -> &'static str {
    match decoder {
        DecoderKind::Identify => "Identify",
        DecoderKind::Dvbs2Ip | DecoderKind::Dvbs2Ts => "DVB-S2",
        DecoderKind::Ns4 => "NovelSat NS4",
        DecoderKind::DvbsTs => "DVB-S",
        DecoderKind::CdmAuto => "Comtech CDM",
        DecoderKind::Tpc2964 => "TPC",
        DecoderKind::Cdm600Voice => "CDM-600L voice",
        DecoderKind::Cdm570 => "CDM-570L",
        DecoderKind::Cdm570Trunk => "CDM-570L trunk",
        DecoderKind::FastLink => "Q-Flex FastLink",
        DecoderKind::Viterbi => "Viterbi",
        DecoderKind::CarrierId => "DVB-CID",
        DecoderKind::Is19Outbound => "IS-19 DAMA",
        DecoderKind::Beacon => "Beacon",
        DecoderKind::P3Beacon => "AMSAT PSK beacon",
        DecoderKind::HsBeacon => "QO-100 multimedia",
        DecoderKind::BarkerTdm => "Barker-11 TDM",
        DecoderKind::Bgan => "Inmarsat BGAN",
        DecoderKind::BganNarrow => "Inmarsat BGAN (narrow)",
        DecoderKind::Aero => "Inmarsat Aero",
        DecoderKind::Gmr2 => "Inmarsat GMR-2+",
        DecoderKind::Stdc => "Inmarsat-C",
        DecoderKind::PskSymbols => "PSK",
        DecoderKind::Tdma => "TDMA",
        DecoderKind::ReturnPool => "Return pool",
        DecoderKind::Am => "AM",
        DecoderKind::Nfm => "NFM",
        DecoderKind::Wfm => "WFM",
        DecoderKind::Usb => "USB",
        DecoderKind::Lsb => "LSB",
        DecoderKind::Dsb => "DSB",
        DecoderKind::Cw => "CW",
        DecoderKind::AtvAm => "ATV · AM",
        DecoderKind::AtvFm => "ATV · FM",
        DecoderKind::IqRecord => "IQ recorder",
        DecoderKind::Spectrum => "Spectrum",
    }
}

/// The header of every mode but DVB-S/S2, in the DVB card's shape: the title
/// bar (mode, space-segment frequency, symbol rate or the VFO's width), then
/// for a demodulated carrier its modulation and code in large type with the
/// Es/N0 beside it and on a bar; for a mode with no carrier loop, the VFO's
/// level on the bar instead. Green once the carrier is locked, half lit
/// while it is not, grey while there is nothing yet.
fn mode_card(ui: &mut Ui, v: &UiVfo, st: &VfoStatus, vfo_rf: Option<f64>) {
    let grey = ui.visuals().weak_text_color();
    // The CDM type-found model's name, once it is known.
    let decoder = st.cdm_model.unwrap_or(v.settings.decoder);
    let demodulates = v.settings.decoder.demodulates();
    let carrier = st.carrier;
    // Rust note: `filter` keeps the Option only while its closure is true.
    let carrier_lock = carrier.filter(|c| c.locked);
    // The BGAN decoder has its own receiver and never fills `st.carrier`, so
    // its lock comes from its own status; without this the card said
    // "waiting for the carrier" in grey while it was locked and decoding.
    let bgan = st.bgan.as_ref().map(|b| &b.rx);
    let bgan_lock = bgan.filter(|r| r.locked);
    let colour = match carrier {
        _ if !v.settings.enabled || st.out_of_span => grey,
        Some(c) if c.locked => HEALTH_OK,
        Some(_) => HEALTH_OK.gamma_multiply(0.55),
        None if bgan_lock.is_some() => HEALTH_OK,
        // Waiting for its carrier; a mode with no carrier loop just runs.
        None if demodulates => grey,
        None => HEALTH_OK,
    };
    let offset_hz = carrier_lock
        .map(|c| c.offset_hz)
        .or(bgan_lock.map(|r| r.carrier_hz))
        .unwrap_or(0.0);
    let space_hz = vfo_rf.map(|f| f + offset_hz);
    title_bar(
        ui,
        mode_title(decoder),
        colour,
        st.symbol_rate,
        Some(v.settings.bandwidth_hz),
        space_hz,
        carrier_lock.is_some() || bgan_lock.is_some() || !demodulates,
    );

    // The bar's fixed scale, its fill and the line under it. Rust note:
    // declared here and assigned once in each branch below.
    let (lo, hi, fill, left, right): (f32, f32, Option<f32>, String, String);
    if let Some(c) = carrier {
        // ---- the modulation and its code, and the Es/N0
        use decsat_engine::TpcCode as Code;
        let f = st.fec.as_ref();
        let code: Option<String> = f.and_then(|f| {
            if let Some(r) = f.viterbi.as_ref().and_then(|v| v.rate) {
                Some(r.name().to_string())
            } else if f.conv.as_ref().is_some_and(|c| c.code.is_some()) {
                // The blind search finds rate-½ codes only.
                Some("1/2".to_string())
            } else if let Some(c) = f.tpc.as_ref().and_then(|t| t.code) {
                Some(
                    match c {
                        Code::Comtech78 => "TPC 7/8",
                        Code::Tpc2964 => "TPC 2964",
                        Code::Comtech8Qam => "0.8",
                        Code::Comtech16Qam => "",
                    }
                    .to_string(),
                )
            } else if f.fastlink.is_some() {
                Some("0.710".to_string())
            } else {
                None
            }
        });
        let name = format!("{} {}", c.modulation.name(), code.unwrap_or_default());
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(name.trim_end())
                    .monospace()
                    .size(26.0)
                    .color(colour),
            );
            if c.locked {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add_space(RIGHT_PAD);
                    ui.label(
                        RichText::new(format!("{:5.1} dB", c.esn0_db()))
                            .monospace()
                            .size(18.0)
                            .color(colour),
                    );
                });
            }
        })
        .response
        .on_hover_text(
            "The carrier as the demodulator has it, with its code once found, and the \
             symbols' Es/N0 (their modulation error ratio).",
        );
        (lo, hi) = (0.0, 20.0);
        fill = c.locked.then(|| c.esn0_db());
        left = if c.locked {
            c.snr_text()
        } else {
            "not locked".to_string()
        };
        right = format!("{:+.0} Hz", c.offset_hz);
    } else if let Some(r) = bgan.filter(|_| v.settings.enabled && !st.out_of_span) {
        // Es/N0 on the same 0-20 dB scale as a carrier's.
        (lo, hi) = (0.0, 20.0);
        fill = r.locked.then_some(r.esn0_db);
        left = if r.tables_missing {
            "ETSI Annex C tables missing".to_string()
        } else if r.locked {
            format!("locked · Es/N0 {:.1} dB · UW {}", r.esn0_db, r.uw_level)
        } else {
            "searching for the frame sync…".to_string()
        };
        right = if r.locked {
            format!("{:+.0} Hz", r.carrier_hz)
        } else {
            String::new()
        };
    } else {
        (lo, hi) = (-70.0, 0.0);
        fill = (colour != grey).then_some(st.level_db);
        left = if st.out_of_span {
            "outside the receiver's span".to_string()
        } else if demodulates {
            "waiting for the carrier…".to_string()
        } else {
            format!("Level {:.1} dB", st.level_db)
        };
        right = String::new();
    }
    let (rect, _) =
        ui.allocate_exact_size(vec2(ui.available_width() - RIGHT_PAD, 10.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(2), ui.visuals().extreme_bg_color);
    if let Some(x) = fill {
        let frac = ((x - lo) / (hi - lo)).clamp(0.0, 1.0);
        let bar = egui::Rect::from_min_max(
            rect.min,
            pos2(rect.left() + rect.width() * frac, rect.max.y),
        );
        p.rect_filled(bar, CornerRadius::same(2), HEALTH_OK);
    }
    ui.horizontal(|ui| {
        ui.label(RichText::new(left).size(12.0).weak());
        if !right.is_empty() {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_space(RIGHT_PAD);
                ui.label(RichText::new(right).size(12.0).weak());
            });
        }
    });
}

/// A DVB-S/S2/S2X VFO's card, at the top of its panel. A title bar in the
/// standard's colour — DVB-S2X blue, DVB-S2 green, DVB-S yellow — names
/// the standard, CCM or ACM, the space-segment frequency (`vfo_rf`, the
/// VFO's RF centre, plus the demodulator's offset once locked) and the
/// symbol rate. Under it the MODCOD being
/// received (DVB-S: the code rate), big, in that colour once locked, dimmed
/// while the lock is confirmed, grey while searching; the link margin beside
/// it and an Es/N0 bar ticked at the MODCOD's ideal QEF Es/N0. Then the
/// receive chain, stage by stage ([`dvb_chain`]).
fn dvb_card(ui: &mut Ui, decoder: DecoderKind, st: &VfoStatus, vfo_rf: Option<f64>) -> Option<u8> {
    let grey = ui.visuals().weak_text_color();
    // A lock being confirmed: the standard's colour, half lit.
    let dim = |c: Color32| c.gamma_multiply(0.55);
    let dvbs = decoder == DecoderKind::DvbsTs;
    let fec = st.fec.as_ref();

    // The data MODCODs this carrier has sent more than now and then (a
    // misread header names a stray one once in a while).
    let data_frames: u64 = st.modcods.iter().filter(|e| *e.0 != 0).map(|e| e.1).sum();
    let carried: Vec<decsat_core::Modcod> = st
        .modcods
        .iter()
        .filter(|&(&m, &n)| m != 0 && n >= 3 && n * 1000 >= data_frames)
        .filter_map(|(&m, _)| decsat_core::modcod(m, decsat_core::FecFrame::Normal))
        .collect();
    // The modulation column's width: the widest this carrier uses, so the
    // rate starts in the same place whatever an ACM carrier sends next.
    let width = carried
        .iter()
        .map(|m| m.modulation.name().len())
        .max()
        .unwrap_or(4);

    // The demodulator's Es/N0 (pilots and headers on S2, the MER on
    // DVB-S); the FEC's latest-frame figure if the carrier loop is not up.
    let es_n0 = st
        .carrier
        .map(|c| c.esn0_db())
        .or(fec.and_then(|f| f.es_n0_db));

    // The standard is the carrier's, not the frame's: an S2X carrier may
    // send S2 MODCODs too, and its colour should not flicker as it does.
    let s2x =
        !dvbs && (carried.iter().any(|m| m.is_s2x()) || st.last_modcod.is_some_and(|m| m >= 128));
    let (kind, standard) = if dvbs {
        ("DVB-S", DVB_S)
    } else if s2x {
        ("DVB-S2X", DVB_S2X)
    } else {
        ("DVB-S2", DVB_S2)
    };
    // CCM or ACM: as the BBHEADER says, else by the MODCODs seen.
    let mode = match fec.and_then(|f| f.last_header.as_ref()) {
        _ if dvbs => None,
        Some(h) => Some(if h.ccm { "CCM" } else { "ACM" }),
        None if carried.len() > 1 => Some("ACM"),
        None if carried.len() == 1 => Some("CCM"),
        None => None,
    };

    // What is shown: the name (None while there is none), its colour, what
    // it is in words, its QEF Es/N0, and whether the lock is settled.
    let (name, colour, about, qef, locked) = if dvbs {
        let rate = fec.and_then(|f| f.dvbs.as_ref()).and_then(|d| d.rate);
        let carrier = st.carrier.is_some_and(|c| c.locked);
        match rate {
            Some(r) => (
                Some(format!("QPSK {}", r.name())),
                if carrier { standard } else { dim(standard) },
                format!(
                    "DVB-S, code rate {} found. QEF: EN 300 421's figure, which \
                     has 0.8 dB of modem implementation margin in it.",
                    r.name()
                ),
                Some(decsat_engine::dvbs_qef_es_n0_db(r)),
                carrier,
            ),
            None if carrier => (
                None,
                dim(standard),
                "DVB-S: finding the code rate".into(),
                None,
                false,
            ),
            None => (None, grey, "DVB-S: searching".into(), None, false),
        }
    } else {
        let colour = match st.lock {
            Some(LockState::Locked) => standard,
            Some(LockState::Found) => dim(standard),
            _ => grey,
        };
        let locked = st.lock == Some(LockState::Locked);
        match st.last_modcod {
            Some(m) if st.lock.is_some_and(|l| l != LockState::Searching) => {
                let frame_kind = if m >= 128 { "DVB-S2X" } else { "DVB-S2" };
                // "  QPSK 1/2" under "16APSK 26/45": the modulation right-
                // aligned in its column. Rust note: `{:>width$}` pads to a
                // width taken from the variable `width`.
                let text = match decsat_core::modcod(m, decsat_core::FecFrame::Normal) {
                    Some(mc) => {
                        let rate = mc.label.map_or_else(|| mc.rate.to_string(), str::to_string);
                        format!("{:>width$} {rate}", mc.modulation.name())
                    }
                    None => decsat_core::modcod_name(m),
                };
                (
                    Some(text),
                    colour,
                    format!(
                        "{frame_kind} MODCOD {m}. QEF: the ideal figure of EN 302 307 \
                         ({}); this receiver needs about 1 dB more.",
                        if m >= 128 {
                            "-2 Tables 20a/20c"
                        } else {
                            "-1 Table 13, normal frames"
                        }
                    ),
                    decsat_core::qef_es_n0_db(m),
                    locked,
                )
            }
            _ if locked => (
                Some("dummy".into()),
                colour,
                "DVB-S2: only dummy frames so far".into(),
                None,
                true,
            ),
            _ => (None, colour, "DVB-S2: searching".into(), None, false),
        }
    };
    // A settled lock's only: while confirming, the MODCOD and Es/N0 come
    // from a header or two and may be misreads. Rust note: `zip` pairs two
    // Options (Some only if both are); `filter` and `and` keep that only
    // while there is a locked name to show it beside.
    let margin = name
        .as_ref()
        .filter(|_| locked)
        .and(es_n0.zip(qef))
        .map(|(e, q)| e - q);
    let margin_colour = margin_colour(margin);

    // ---- the title bar: standard · mode, and the symbol rate
    let title = match mode {
        Some(m) => format!("{kind} · {m}"),
        None => kind.to_string(),
    };
    // The carrier's downlink frequency: the VFO's centre on the RF scale
    // (tuning, LNB LO and trim), moved by the carrier loop's offset while it
    // is locked — the VFO alone is only as close as it was placed.
    let carrier_lock = st.carrier.filter(|c| c.locked);
    let space_hz = vfo_rf.map(|f| f + carrier_lock.map_or(0.0, |c| c.offset_hz));
    let strong = ui.visuals().strong_text_color();

    // ---- the NIT: the satellite (or network) as a title over the bar. The
    // carrier's own row is the one whose TS id the PAT gave. Rust note:
    // `filter` keeps the Option only while its closure is true, so no NIT
    // (or one with no network id yet) leaves `nit` as None and nothing shows.
    let report = st
        .fec
        .as_ref()
        .and_then(|f| f.ts.as_ref())
        .map(|t| &t.report);
    let nit = report
        .map(|r| &r.network)
        .filter(|n| n.network_id.is_some());
    let mine = report.and_then(|r| {
        r.network
            .transponders
            .iter()
            .find(|t| Some(t.ts_id) == r.ts_id)
    });
    if let (Some(n), Some(r)) = (nit, report) {
        let title = match mine.and_then(|t| t.orbital) {
            Some(deg) => crate::orbit::satellite_name(deg),
            None => match &n.name {
                Some(name) => name.clone(),
                None => format!("Network {}", n.network_id.unwrap_or(0)),
            },
        };
        ui.label(RichText::new(title).size(15.0).strong());
        let mut ids = vec![format!(
            "NID {}{}",
            n.network_id.unwrap_or(0),
            if n.name.is_none() { " (unnamed)" } else { "" }
        )];
        if let Some(t) = mine {
            ids.push(format!("ONID {}", t.onid));
        }
        if let Some(id) = r.ts_id {
            ids.push(format!("TS {id}"));
        }
        ui.label(RichText::new(ids.join(" · ")).monospace().size(11.0).weak());
        ui.add_space(2.0);
    }
    title_bar(
        ui,
        &title,
        colour,
        st.symbol_rate,
        None,
        space_hz,
        carrier_lock.is_some(),
    );

    // ---- the MODCOD and its margin
    let resp = ui
        .horizontal(|ui| {
            ui.label(
                RichText::new(name.as_deref().unwrap_or("–"))
                    .monospace()
                    .size(26.0)
                    .color(if name.is_some() { colour } else { grey }),
            );
            if let Some(m) = margin {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add_space(RIGHT_PAD);
                    ui.label(
                        RichText::new(format!("{m:+5.1} dB"))
                            .monospace()
                            .size(18.0)
                            .color(margin_colour),
                    );
                });
            }
        })
        .response;
    resp.on_hover_text(format!(
        "{about}\n\nMargin: the measured Es/N0 less the Es/N0 this MODCOD needs \
         to be quasi error free over AWGN. Below 0 dB the FEC fails; within \
         1 dB a fade drops frames."
    ));

    // ---- the Es/N0 bar: a fixed scale (so it does not jump as the reading
    // moves), from below zero for the S2X codes that work there, wider for
    // the 64–256APSKs.
    let lo = if qef.is_some_and(|q| q < 0.0) {
        -4.0
    } else {
        0.0
    };
    let hi = if qef.is_some_and(|q| q > 15.0) {
        24.0
    } else {
        20.0
    };
    let (rect, _) =
        ui.allocate_exact_size(vec2(ui.available_width() - RIGHT_PAD, 10.0), Sense::hover());
    let x_of = |db: f32| rect.left() + rect.width() * ((db - lo) / (hi - lo)).clamp(0.0, 1.0);
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(2), ui.visuals().extreme_bg_color);
    if let (Some(e), true) = (es_n0, locked && name.is_some()) {
        let fill = egui::Rect::from_min_max(rect.min, pos2(x_of(e), rect.max.y));
        p.rect_filled(fill, CornerRadius::same(2), margin_colour);
    }
    if let Some(q) = qef {
        let x = x_of(q);
        p.rect_filled(
            egui::Rect::from_min_max(
                pos2(x - 1.0, rect.top() - 3.0),
                pos2(x + 1.0, rect.bottom() + 3.0),
            ),
            CornerRadius::ZERO,
            strong,
        );
    }
    ui.horizontal(|ui| {
        let left = match (es_n0, &name) {
            (Some(e), Some(_)) => format!("Es/N0 {e:.1} dB"),
            (None, Some(_)) => "Es/N0 not measured yet".into(),
            _ if dvbs && st.carrier.is_some_and(|c| c.locked) => "finding the code rate…".into(),
            _ if !dvbs && st.lock.is_none() => {
                format!("acquiring {:.0} %", st.progress * 100.0)
            }
            _ if st.lock == Some(LockState::Found) => "confirming…".into(),
            _ => "searching…".into(),
        };
        ui.label(RichText::new(left).size(12.0).weak());
        if let Some(q) = qef {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_space(RIGHT_PAD);
                ui.label(RichText::new(format!("QEF {q:.1} dB")).size(12.0).weak());
            });
        }
    });

    // ---- the NIT's transponders, folded: the carrier's own entry on the
    // header line, the whole table open, its row in the standard's colour.
    if let Some(n) = nit {
        let head = match mine {
            Some(t) => format!(
                "NIT · {} transponder{}  ·  {}",
                n.transponders.len(),
                if n.transponders.len() == 1 { "" } else { "s" },
                nit_row_summary(t)
            ),
            None => format!("NIT · {} transponders", n.transponders.len()),
        };
        egui::CollapsingHeader::new(RichText::new(head).monospace().size(11.0))
            .id_salt("nit_card")
            .default_open(false)
            .show(ui, |ui| {
                egui::Grid::new("nit_card_grid")
                    .num_columns(5)
                    .spacing([10.0, 2.0])
                    .show(ui, |ui| {
                        for h in ["TS", "GHz", "Pol", "Msym/s", "System"] {
                            ui.label(RichText::new(h).size(10.0).weak());
                        }
                        ui.end_row();
                        for t in &n.transponders {
                            let is_mine = mine.is_some_and(|m| m.ts_id == t.ts_id);
                            let cell = |s: String| {
                                let r = RichText::new(s).monospace().size(11.0);
                                if is_mine { r.color(standard) } else { r }
                            };
                            ui.label(cell(t.ts_id.to_string()));
                            ui.label(cell(
                                t.frequency_ghz.map_or(String::new(), |f| format!("{f:.4}")),
                            ));
                            ui.label(cell(t.polarization.map_or(String::new(), String::from)));
                            ui.label(cell(
                                t.symbol_rate_msps
                                    .map_or(String::new(), |s| format!("{s:.4}")),
                            ));
                            ui.label(cell(t.system.unwrap_or("").to_string()));
                            ui.end_row();
                        }
                    });
            });
    }

    dvb_chain(ui, st, dvbs, es_n0, standard)
}

/// A NIT row in one line for the folded header: "12.567 GHz V · 1.250 M".
fn nit_row_summary(t: &decsat_ts::psi::Transponder) -> String {
    let mut parts = Vec::new();
    if let Some(f) = t.frequency_ghz {
        parts.push(format!(
            "{f:.3} GHz{}",
            t.polarization.map_or(String::new(), |p| format!(" {p}"))
        ));
    }
    if let Some(s) = t.symbol_rate_msps {
        parts.push(format!("{s:.3} M"));
    }
    parts.join(" · ")
}

/// Inmarsat GMR-2+'s colour (the title bar, the network's name).
const GMR2: Color32 = Color32::from_rgb(127, 211, 192);

/// An Inmarsat GMR-2+ VFO's card, compact in the Aero card's layout: the
/// title bar, the network and location area big with the Eb/N0 beside it
/// and its bar, then the beam's colour codes, the frame number, the blocks
/// decoded and the System Information seen.
fn gmr2_card(ui: &mut Ui, st: &VfoStatus, vfo_rf: Option<f64>) {
    let grey = ui.visuals().weak_text_color();
    let strong = ui.visuals().strong_text_color();
    let Some(g) = &st.gmr2 else {
        title_bar(ui, "INMARSAT GMR-2+", grey, None, None, vfo_rf, false);
        ui.label(RichText::new("starting…").weak());
        return;
    };
    let colour = match (g.searching, g.locked) {
        (false, true) => GMR2,
        (false, false) => GMR2.gamma_multiply(0.55),
        _ => grey,
    };
    title_bar(
        ui,
        "INMARSAT GMR-2+ · 50 kHz",
        colour,
        st.symbol_rate,
        None,
        vfo_rf.map(|f| f + if g.searching { 0.0 } else { g.carrier_hz }),
        !g.searching,
    );

    // ---- the network and the Eb/N0
    let name = g
        .si3
        .as_ref()
        .map(|s| format!("{}-{} · LAC {:04X}", s.mcc, s.mnc, s.lac));
    let db = (!g.searching && g.locked).then_some(g.eb_n0_db);
    let db_colour = margin_colour(db.map(|d| d - 6.0));
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(name.as_deref().unwrap_or("–"))
                .monospace()
                .size(22.0)
                .color(if name.is_some() { colour } else { grey }),
        );
        if let Some(d) = db {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_space(RIGHT_PAD);
                ui.label(RichText::new(format!("{d:+5.1} dB")).monospace().size(16.0).color(db_colour));
            });
        }
    })
    .response
    .on_hover_text(
        "The network (MCC-MNC) and location area from System Information 3, and the          Eb/N0 measured on the soft bits. GMR-2+ is Inmarsat's IsatPhone system:          this decodes its 50 kHz forward control carriers (sync and broadcast).",
    );
    let (rect, _) =
        ui.allocate_exact_size(vec2(ui.available_width() - RIGHT_PAD, 8.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(2), ui.visuals().extreme_bg_color);
    if let Some(d) = db {
        let x = rect.left() + rect.width() * (d / 20.0).clamp(0.0, 1.0);
        p.rect_filled(
            egui::Rect::from_min_max(rect.min, pos2(x, rect.max.y)),
            CornerRadius::same(2),
            db_colour,
        );
    }

    // ---- beam, frame, blocks
    let row = |ui: &mut Ui, key: &str, value: String| {
        ui.horizontal(|ui| {
            ui.label(RichText::new(key).monospace().size(12.0).color(grey));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_space(RIGHT_PAD);
                ui.label(RichText::new(value).monospace().size(12.0).color(strong));
            });
        });
    };
    ui.add_space(4.0);
    if g.too_narrow || g.searching {
        ui.label(RichText::new(&g.message).size(12.0).weak());
        return;
    }
    row(
        ui,
        "beam",
        g.sch
            .map(|s| format!("NCC {} · BCCC {}", s.ncc, s.bccc))
            .unwrap_or_else(|| "–".into()),
    );
    row(
        ui,
        "frame",
        match (g.frame_number, g.sch) {
            (Some(f), Some(s)) => format!("{f} · T1 {} T2 {}", s.t1, s.t2),
            _ => "–".into(),
        },
    );
    row(
        ui,
        "sync / BCCH",
        format!(
            "{}/{} ok · {}/{} ok",
            g.sch_good,
            g.sch_good + g.sch_bad,
            g.bcch_good,
            g.bcch_good + g.bcch_bad
        ),
    );
    if let Some((a, b)) = g.hms_last {
        row(ui, "HM sync", format!("A {a} · B {b}"));
    }
    let seen: Vec<String> = g
        .seen
        .iter()
        .map(|k| {
            if k == "0x06" {
                format!("beam map {}/22", g.beam_map_segments)
            } else {
                k.clone()
            }
        })
        .collect();
    ui.add_space(2.0);
    ui.separator();
    ui.label(
        RichText::new(if seen.is_empty() {
            "no System Information yet".into()
        } else {
            seen.join(" · ")
        })
        .monospace()
        .size(12.0)
        .color(if seen.is_empty() { grey } else { strong }),
    )
    .on_hover_text(
        g.lines
            .iter()
            .rev()
            .filter(|l| l.title != "SYNC")
            .take(12)
            .map(|l| format!("{} {}", l.title, l.text))
            .collect::<Vec<_>>()
            .join(
                "
",
            ),
    );

    // ---- spot-beam map (type 0x06): 22 segments, filled where seen
    if !g.beam_map.is_empty() || g.beam_map_segments > 0 {
        ui.add_space(4.0);
        ui.label(RichText::new("beam map").monospace().size(11.0).color(grey));
        let (rect, resp) =
            ui.allocate_exact_size(vec2(ui.available_width() - RIGHT_PAD, 14.0), Sense::hover());
        let p = ui.painter();
        let seen: std::collections::BTreeMap<u8, u8> =
            g.beam_map.iter().map(|b| (b.segment, b.beam)).collect();
        let n = 22u32;
        let gap = 2.0;
        let w = ((rect.width() - gap * (n as f32 - 1.0)) / n as f32).max(1.0);
        for i in 0..n {
            let seg = (i + 1) as u8;
            let x = rect.left() + i as f32 * (w + gap);
            let cell = egui::Rect::from_min_size(pos2(x, rect.top()), vec2(w, rect.height()));
            p.rect_filled(
                cell,
                CornerRadius::same(2),
                if seen.contains_key(&seg) {
                    GMR2
                } else {
                    ui.visuals().extreme_bg_color
                },
            );
        }
        resp.on_hover_text(if seen.is_empty() {
            format!("{}/22 segments seen", g.beam_map_segments)
        } else {
            seen.iter()
                .map(|(seg, beam)| format!("seg {seg:>2} · beam {beam:02x}"))
                .collect::<Vec<_>>()
                .join("\n")
        });
    }

    // ---- paging (experimental): mobile identities called
    if !g.paging.is_empty() {
        ui.add_space(2.0);
        ui.separator();
        ui.label(RichText::new("paging · experimental").monospace().size(11.0).color(grey))
            .on_hover_text(
                "Mobile identities recovered by scanning unidentified broadcast \
                 messages for Mobile Identity IEs. The GMR-2+ paging message \
                 type and its framing are not yet confirmed \u{2014} treat these \
                 as candidates.",
            );
        for e in g.paging.iter().rev().take(6) {
            ui.label(
                RichText::new(format!("{:6.1}s  {}", e.seconds, e.identities.join(", ")))
                    .monospace()
                    .size(12.0)
                    .color(strong),
            );
        }
    }

    // ---- export the raw blocks and undecoded runs live: copy or save
    if !g.blocks.is_empty() || !g.raw_runs.is_empty() {
        let dump = || {
            let mut out: Vec<String> = g
                .blocks
                .iter()
                .map(|b| {
                    let hex: String = b
                        .octets
                        .iter()
                        .map(|x| format!("{x:02x}"))
                        .collect::<Vec<_>>()
                        .join(" ");
                    format!("[{:7.2} s] {:6} {hex}", b.seconds, b.name)
                })
                .collect();
            for h in g.hms.iter() {
                out.push(format!("[{:7.2} s] hmsym A={:2} B={:2}", h.seconds, h.a, h.b));
            }
            for r in g.raw_runs.iter() {
                let hex: String = r.bits.iter().map(|x| format!("{x:02x}")).collect();
                out.push(format!("[{:7.2} s] {:5} {:4}b {hex}", r.seconds, r.kind, r.nbits));
            }
            out.join("\n")
        };
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if ui
                .small_button("Copy blocks")
                .on_hover_text(format!(
                    "{} blocks + {} undecoded runs (15-25) to the clipboard",
                    g.blocks.len(),
                    g.raw_runs.len()
                ))
                .clicked()
            {
                ui.ctx().copy_text(dump());
            }
            if ui.small_button("Save\u{2026}").clicked() {
                if let Some(path) = rfd::FileDialog::new()
                    .set_file_name("gmr2_blocks.txt")
                    .save_file()
                {
                    let _ = std::fs::write(path, dump());
                }
            }
        });
    }
}

/// Inmarsat-C's colour.
const STDC: Color32 = Color32::from_rgb(150, 190, 255);

/// Es/N0 (dB) below which an Inmarsat-C frame stops decoding whole: about
/// 7 % channel errors, which the recordings reached near 3 dB.
const STDC_LEAST_ES_N0: f32 = 3.0;

/// An Inmarsat-C VFO's card, in the GMR-2+ card's layout: the title bar;
/// the station (LES or NCS and its number) big, with the Es/N0 beside it
/// and its bar; its name and ocean region; the frame, frames and packets;
/// then the packet types seen and the newest packets in words.
fn stdc_card(ui: &mut Ui, st: &VfoStatus, vfo_rf: Option<f64>) {
    let grey = ui.visuals().weak_text_color();
    let strong = ui.visuals().strong_text_color();
    let Some(c) = &st.stdc else {
        title_bar(ui, "INMARSAT-C", grey, None, None, vfo_rf, false);
        ui.label(RichText::new("starting…").weak());
        return;
    };
    let colour = match (c.searching, c.locked) {
        (false, true) => STDC,
        (false, false) => STDC.gamma_multiply(0.55),
        _ => grey,
    };
    title_bar(
        ui,
        if c.ncs {
            "INMARSAT-C · NCS"
        } else if c.les.is_some() {
            "INMARSAT-C · LES TDM"
        } else {
            "INMARSAT-C"
        },
        colour,
        st.symbol_rate,
        None,
        vfo_rf.map(|f| f + if c.searching { 0.0 } else { c.carrier_hz }),
        !c.searching,
    );

    // ---- the station and the Es/N0
    let name = c
        .les
        .map(|n| format!("{} {n}", if c.ncs { "NCS" } else { "LES" }));
    let db = (!c.searching && c.locked).then_some(c.es_n0_db);
    let db_colour = margin_colour(db.map(|d| d - STDC_LEAST_ES_N0));
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(name.as_deref().unwrap_or("–"))
                .monospace()
                .size(22.0)
                .color(if name.is_some() { colour } else { grey }),
        );
        if let Some(d) = db {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_space(RIGHT_PAD);
                ui.label(
                    RichText::new(format!("{d:+5.1} dB"))
                        .monospace()
                        .size(16.0)
                        .color(db_colour),
                );
            });
        }
    })
    .response
    .on_hover_text(
        "The station, from the carrier's Bulletin Board, and the Es/N0 from the \
         demodulator. A frame stops decoding whole near 3 dB. Inmarsat-C's forward \
         carriers are the NCS common channel (signalling and EGC broadcasts) and each \
         land earth station's TDM (messages to ships).",
    );
    let (rect, _) =
        ui.allocate_exact_size(vec2(ui.available_width() - RIGHT_PAD, 8.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(2), ui.visuals().extreme_bg_color);
    if let Some(d) = db {
        let x = rect.left() + rect.width() * (d / 20.0).clamp(0.0, 1.0);
        p.rect_filled(
            egui::Rect::from_min_max(rect.min, pos2(x, rect.max.y)),
            CornerRadius::same(2),
            db_colour,
        );
    }

    let row = |ui: &mut Ui, key: &str, value: String| {
        ui.horizontal(|ui| {
            ui.label(RichText::new(key).monospace().size(12.0).color(grey));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_space(RIGHT_PAD);
                ui.label(RichText::new(value).monospace().size(12.0).color(strong));
            });
        });
    };
    ui.add_space(4.0);
    if c.too_narrow || c.searching {
        ui.label(RichText::new(&c.message).size(12.0).weak());
        return;
    }
    if let Some(s) = &c.station {
        // "LES TDM 112 Stratos Global (Burum), Netherlands" from the name on
        // (the type and number are big above).
        let rest = c
            .les
            .and_then(|n| s.split_once(&format!(" {n}")))
            .map_or("", |(_, r)| r.trim());
        let text = match (&c.region, rest.is_empty()) {
            (Some(r), false) => format!("{rest} · {r}"),
            (Some(r), true) => r.clone(),
            (None, _) => rest.to_string(),
        };
        if !text.is_empty() {
            ui.label(RichText::new(text).size(12.0).color(strong));
        }
    }
    row(
        ui,
        "frame",
        match (c.frame_number, &c.time_utc) {
            (Some(n), Some(t)) => format!("{n} · {} UTC", &t[..t.len().min(8)]),
            _ => "–".into(),
        },
    );
    row(
        ui,
        "frames",
        format!("{} ok · {} missed", c.frames, c.missed),
    );
    row(
        ui,
        "packets",
        if c.packets_unsent > 0 {
            format!(
                "{} ok · {} unchecked · {} bad",
                c.packets_good, c.packets_unsent, c.packets_bad
            )
        } else {
            format!("{} ok · {} bad", c.packets_good, c.packets_bad)
        },
    );
    row(
        ui,
        "channel",
        format!(
            "BER {:.2} % · {} phase jumps",
            100.0 * c.channel_ber,
            c.flips_total
        ),
    );
    if let Some(p) = &c.records {
        row(
            ui,
            "recording",
            p.file_name()
                .map_or(String::new(), |f| f.to_string_lossy().into_owned()),
        );
    }

    // ---- what the carrier carried
    ui.add_space(2.0);
    ui.separator();
    let kinds: Vec<String> = c.kinds.iter().map(|(k, n)| format!("{k} {n}")).collect();
    ui.label(
        RichText::new(if kinds.is_empty() {
            "no packets yet".into()
        } else {
            kinds.join(" · ")
        })
        .size(12.0)
        .color(if kinds.is_empty() { grey } else { strong }),
    );
    // ---- messages: the newest, newest first, the text on hover
    if c.messages > 0 || !c.open.is_empty() {
        ui.add_space(2.0);
        ui.separator();
        row(
            ui,
            "messages",
            format!(
                "{} · {} whole · {} EGC{}",
                c.messages,
                c.messages_whole,
                c.egc_messages,
                if c.open.is_empty() {
                    String::new()
                } else {
                    format!(" · {} open", c.open.len())
                }
            ),
        );
        for m in c.open.iter().chain(c.recent.iter().rev()).take(5) {
            let r = ui.label(RichText::new(&m.line).size(11.0).color(if m.whole {
                strong
            } else {
                grey
            }));
            if let Some(t) = &m.text {
                r.on_hover_text(RichText::new(t).monospace());
            }
        }
        ui.separator();
    }
    // The newest packets, newest first (the frames' own lines and the
    // messages' left out).
    for l in c
        .lines
        .iter()
        .rev()
        .filter(|l| {
            !l.text.starts_with("frame ")
                && !l.text.starts_with("carrier at")
                && !l.text.starts_with("Message ·")
                && !l.text.starts_with("EGC message")
        })
        .take(6)
    {
        ui.label(
            RichText::new(format!("{:7.1} s  {}", l.seconds, l.text))
                .monospace()
                .size(11.0)
                .color(if l.text.ends_with("BAD CHECKSUM") {
                    HEALTH_BAD
                } else {
                    grey
                }),
        );
    }
}

/// Inmarsat Aero's colour (the title bar, the channel's name).
const AERO: Color32 = Color32::from_rgb(255, 165, 80);

/// An Inmarsat Aero VFO's card: the DVB card's layout with Aero's figures in
/// its places. The title bar names the channel and gives the frequency and
/// the symbol rate; under it the channel and bit rate, big, with the link
/// margin beside it, and the Es/N0 bar ticked where the channel's code gives
/// up (the DVB card's QEF tick); then the receive chain stage by stage, and
/// what the channel carried, newest first.
fn aero_card(ui: &mut Ui, st: &VfoStatus, vfo_rf: Option<f64>, id: VfoId) {
    let grey = ui.visuals().weak_text_color();
    let strong = ui.visuals().strong_text_color();
    let Some(a) = &st.aero else {
        title_bar(ui, "INMARSAT AERO", grey, None, None, vfo_rf, false);
        ui.label(RichText::new("starting…").weak());
        return;
    };
    let found = !a.searching;
    let colour = match (found, a.locked) {
        (true, true) => AERO,
        (true, false) => AERO.gamma_multiply(0.55),
        _ => grey,
    };
    // Frames have decoded: the Es/N0 is the firm one, from the bit errors
    // the code corrected, and the margin means something.
    let settled = a.locked && (a.crc_good > 0 || a.voice_frames.iter().sum::<u64>() > 0);
    let margin = settled.then_some(a.margin_db);
    let margin_colour = margin_colour(margin);
    // Where the code gives up, on the Es/N0 scale.
    let limit = settled.then_some(a.es_n0_db - a.margin_db);

    let kind = match a.channel.split(' ').next() {
        Some("P") => "P channel",
        Some("R/T") => "R and T channels",
        Some("C") => "C channel",
        _ => "searching",
    };
    title_bar(
        ui,
        &format!("INMARSAT AERO · {kind}"),
        colour,
        st.symbol_rate,
        None,
        vfo_rf.map(|f| f + if a.locked { a.carrier_hz } else { 0.0 }),
        a.locked,
    );

    // ---- the channel and its margin
    let name = found.then(|| format!("{} bit/s", a.channel));
    let resp = ui
        .horizontal(|ui| {
            ui.label(
                RichText::new(name.as_deref().unwrap_or("–"))
                    .monospace()
                    .size(26.0)
                    .color(if name.is_some() { colour } else { grey }),
            );
            if let Some(m) = margin {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add_space(RIGHT_PAD);
                    ui.label(
                        RichText::new(format!("{m:+5.1} dB"))
                            .monospace()
                            .size(18.0)
                            .color(margin_colour),
                    );
                });
            }
        })
        .response;
    resp.on_hover_text(
        "Inmarsat Classic Aero: the P channel (ground to aircraft: signalling, ACARS), \
         the R and T channels (aircraft to ground, in bursts) or a C channel (a \
         telephone call), named from the signal.\n\nMargin: the measured Es/N0 less \
         the Es/N0 at which this channel's code (rate ½, K = 7) stops correcting. \
         Below 0 dB frames fail; within 1 dB a fade drops them.",
    );

    // ---- the Es/N0 bar, on the DVB card's fixed scale
    let lo = if limit.is_some_and(|q| q < 0.0) {
        -4.0
    } else {
        0.0
    };
    let hi = 20.0;
    let (rect, _) =
        ui.allocate_exact_size(vec2(ui.available_width() - RIGHT_PAD, 10.0), Sense::hover());
    let x_of = |db: f32| rect.left() + rect.width() * ((db - lo) / (hi - lo)).clamp(0.0, 1.0);
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(2), ui.visuals().extreme_bg_color);
    if a.locked && found {
        let fill = egui::Rect::from_min_max(rect.min, pos2(x_of(a.es_n0_db), rect.max.y));
        p.rect_filled(fill, CornerRadius::same(2), margin_colour);
    }
    if let Some(q) = limit {
        let x = x_of(q);
        p.rect_filled(
            egui::Rect::from_min_max(
                pos2(x - 1.0, rect.top() - 3.0),
                pos2(x + 1.0, rect.bottom() + 3.0),
            ),
            CornerRadius::ZERO,
            strong,
        );
    }
    ui.horizontal(|ui| {
        let left = match (found, a.locked) {
            (true, true) => format!("Es/N0 {:.1} dB · Eb/N0 {:.1} dB", a.es_n0_db, a.eb_n0_db),
            (true, false) => "no lock".into(),
            _ => "searching…".into(),
        };
        ui.label(RichText::new(left).size(12.0).weak());
        if let Some(q) = limit {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_space(RIGHT_PAD);
                ui.label(RichText::new(format!("limit {q:.1} dB")).size(12.0).weak());
            });
        }
    });

    // ---- the receive chain
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.add_space(10.0);
        ui.vertical(|ui| {
            if a.too_narrow {
                stage(ui, HEALTH_BAD, "VFO", a.message.clone());
            }
            if !found {
                stage(
                    ui,
                    grey,
                    "Demodulator",
                    "looking for an Aero carrier".into(),
                );
                return;
            }
            let modulation = if a.bit_rate.is_some_and(|r| r <= 1200) {
                "A-BPSK"
            } else {
                "A-QPSK"
            };
            if a.locked {
                stage(
                    ui,
                    HEALTH_OK,
                    "Demodulator",
                    format!(
                        "{modulation} locked · {:+.0} Hz · clock {:+.1} ppm",
                        a.carrier_hz, a.clock_ppm
                    ),
                );
            } else {
                stage(
                    ui,
                    HEALTH_WARN,
                    "Demodulator",
                    format!("{modulation} not locked · {} losses", a.lock_losses),
                );
            }
            let uw = if a.uw_bits > 0 {
                format!(
                    " · unique word {:.1} % wrong",
                    100.0 * a.uw_wrong as f64 / a.uw_bits as f64
                )
            } else {
                String::new()
            };
            stage(
                ui,
                if a.frames > 0 { HEALTH_OK } else { grey },
                "Frames",
                format!("{}{uw}", a.frames),
            );
            let load = match a.fec_load {
                _ if a.frames == 0 => grey,
                l if l < 0.5 => HEALTH_OK,
                l if l < 0.85 => HEALTH_WARN,
                _ => HEALTH_BAD,
            };
            stage(
                ui,
                load,
                "Viterbi",
                format!(
                    "BER {:.1e} before · {} bits corrected · {:.0} % of its reach",
                    a.pre_fec_ber,
                    a.corrected_bits,
                    100.0 * a.fec_load
                ),
            )
            .on_hover_text(
                "The raw bit error rate, counted from what the rate ½, K = 7 code \
                 corrected, and how much of the code's correcting power that uses: \
                 at 100 % frames start to fail.",
            );
            if a.voice {
                let [voiced, repeated, silent, tone] = a.voice_frames;
                stage(
                    ui,
                    if a.data {
                        HEALTH_WARN
                    } else if voiced > 0 {
                        HEALTH_OK
                    } else {
                        grey
                    },
                    "Voice",
                    if a.data {
                        "not speech: a fax or data call (not decoded)".into()
                    } else {
                        format!(
                            "{voiced} voiced · {repeated} repeated · {silent} silent · \
                             {tone} tone · level {:.0} %",
                            100.0 * a.audio_level
                        )
                    },
                );
                if let Some(e) = &a.audio_error {
                    stage(ui, HEALTH_BAD, "Audio", e.clone());
                }
            } else {
                let total = a.crc_good + a.crc_bad;
                stage(
                    ui,
                    match total {
                        0 => grey,
                        _ if a.crc_bad * 10 > total => HEALTH_BAD,
                        _ if a.crc_bad > 0 => HEALTH_WARN,
                        _ => HEALTH_OK,
                    },
                    "Signal units",
                    format!("{} good · {} failed the CRC", a.crc_good, a.crc_bad),
                );
                if a.bursts > 0 {
                    stage(ui, HEALTH_OK, "Bursts", format!("{} decoded", a.bursts));
                }
            }
            if let Some(aes) = a.aes {
                stage(
                    ui,
                    AERO,
                    "Aircraft",
                    match a.ges {
                        Some(g) => format!("{aes:06X} · ground station {g:02X}"),
                        None => format!("{aes:06X}"),
                    },
                );
            }
        });
    });

    // ---- what it carried
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new("Log").strong());
        ui.label(RichText::new(format!("{} lines · {} messages", a.line_count, a.messages)).weak());
    });
    egui::ScrollArea::vertical()
        .id_salt(("aero_log", id))
        .max_height(320.0)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            for l in a.lines.iter().rev().take(120) {
                let who = match (l.aes, l.ges) {
                    (Some(x), Some(g)) => format!("{x:06X}·{g:02X}  "),
                    (Some(x), None) => format!("{x:06X}  "),
                    _ => String::new(),
                };
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 5.0;
                    ui.label(
                        RichText::new(format!("{:7.1}s", l.seconds))
                            .monospace()
                            .size(11.0)
                            .weak(),
                    );
                    ui.label(RichText::new(who).monospace().size(11.0).weak());
                    let title = RichText::new(&l.title).size(12.0);
                    ui.label(if l.message {
                        title.color(AERO).strong()
                    } else {
                        title
                    });
                });
                if !l.text.trim().is_empty() {
                    ui.label(RichText::new(l.text.trim_end()).monospace().size(11.0));
                }
            }
        });
}

/// A link margin's colour: red below 0 dB, amber within 1 dB, else green.
fn margin_colour(margin: Option<f32>) -> Color32 {
    match margin {
        Some(m) if m < 0.0 => HEALTH_BAD,
        Some(m) if m < 1.0 => HEALTH_WARN,
        _ => HEALTH_OK,
    }
}

/// The receive chain under the DVB card's header, one line per stage with a
/// health dot, on a rule down the left: demodulator, PL frames, LDPC + BCH
/// (an ACM carrier's MODCODs inside it), the FEC thread and the baseband (a
/// multistream carrier's streams inside it) — for DVB-S the Viterbi and
/// Reed–Solomon in place of the S2 stages. Returns a stream of transport
/// packets clicked, to show in the TS card.
fn dvb_chain(
    ui: &mut Ui,
    st: &VfoStatus,
    dvbs: bool,
    es_n0: Option<f32>,
    standard: Color32,
) -> Option<u8> {
    let grey = ui.visuals().weak_text_color();
    let fec = st.fec.as_ref();
    let mut ts_pick = None;
    ui.add_space(6.0);
    let chain = ui.horizontal(|ui| {
        ui.add_space(10.0);
        ui.vertical(|ui| {
            match &st.carrier {
                Some(c) if c.locked => {
                    let gold = st
                        .gold_code
                        .filter(|&g| g != 0)
                        .map(|g| format!(" · Gold code {g}"))
                        .unwrap_or_default();
                    stage(
                        ui,
                        HEALTH_OK,
                        "Demodulator",
                        format!(
                            "{} locked · {:+.0} Hz{gold}",
                            c.modulation.name(),
                            c.offset_hz
                        ),
                    );
                }
                Some(c) => {
                    stage(
                        ui,
                        HEALTH_WARN,
                        "Demodulator",
                        format!("{} not locked", c.modulation.name()),
                    );
                }
                None if !dvbs && st.lock.is_none() => {
                    stage(
                        ui,
                        grey,
                        "Demodulator",
                        format!("acquiring {:.0} %", st.progress * 100.0),
                    );
                }
                None => {
                    stage(ui, grey, "Demodulator", "starting".into());
                }
            }

            if dvbs {
                let carrier = st.carrier.is_some_and(|c| c.locked);
                match fec.and_then(|f| f.dvbs.as_ref()) {
                    Some(d) => {
                        match d.rate {
                            Some(r) => stage(
                                ui,
                                HEALTH_OK,
                                "Viterbi",
                                format!("rate {} · channel BER {:.1e}", r.name(), d.channel_ber),
                            ),
                            None => stage(
                                ui,
                                if carrier { HEALTH_WARN } else { grey },
                                "Viterbi",
                                "finding the code rate…".into(),
                            ),
                        };
                        let colour = if d.packets == 0 {
                            grey
                        } else if d.rs_failed == 0 {
                            HEALTH_OK
                        } else {
                            HEALTH_WARN
                        };
                        stage(
                            ui,
                            colour,
                            "Reed–Solomon",
                            format!(
                                "{} packets · {} bytes corrected · {} lost",
                                d.packets, d.rs_corrected, d.rs_failed
                            ),
                        );
                    }
                    None => {
                        stage(ui, grey, "Viterbi", "waiting for the carrier".into());
                    }
                }
            } else {
                let (colour, state) = match st.lock {
                    Some(LockState::Locked) => (HEALTH_OK, ""),
                    Some(LockState::Found) => (HEALTH_WARN, "confirming · "),
                    Some(_) => (HEALTH_BAD, "searching · "),
                    None => (grey, "acquiring · "),
                };
                stage(
                    ui,
                    colour,
                    "PL frames",
                    format!("{state}{} · {} lock losses", st.frames, st.lock_losses),
                );
                if let Some(sf) = st.superframes.filter(|s| s.found()) {
                    let colour = if sf.carries_plframes() {
                        HEALTH_OK
                    } else if sf.locked {
                        HEALTH_WARN
                    } else {
                        HEALTH_BAD
                    };
                    stage(ui, colour, "Super-frames", sf.summary()).on_hover_text(format!(
                        "S2X super-frames (EN 302 307-2 Annex E): 612 540 symbols, each \
                         opened by a start-of-super-frame sequence and a format indicator, \
                         with SF-pilots every 16 slots when on. They are taken out before \
                         PL framing, and the frames' own pilot bit then announces the \
                         SF-pilots. Latest SOSF match {:.2}, format indicator {:.2}.",
                        sf.sosf_match, sf.sffi_match
                    ));
                }
                if let Some(f) = fec {
                    if f.frames == 0 {
                        stage(ui, grey, "LDPC + BCH", "no data frames yet".into());
                    } else {
                        let pct = 100.0 * f.ok as f64 / f.frames as f64;
                        let colour = if f.ok == f.frames {
                            HEALTH_OK
                        } else if f.ok > 0 {
                            HEALTH_WARN
                        } else {
                            HEALTH_BAD
                        };
                        let crc = if f.crc_failed > 0 {
                            format!(" · {} header CRC", f.crc_failed)
                        } else {
                            String::new()
                        };
                        stage(
                            ui,
                            colour,
                            "LDPC + BCH",
                            format!(
                                "{pct:.1} % good · {} failed{crc} · {:.1} it · BCH {} bits",
                                f.bch_failed,
                                f.iterations as f64 / f.frames as f64,
                                f.bch_corrected
                            ),
                        )
                        .on_hover_text(format!(
                            "{} of {} BBFRAMEs good; LDPC iterations a frame on average; \
                             bits BCH corrected in all",
                            f.ok, f.frames
                        ));
                        modcod_rows(ui, f, st.last_modcod, es_n0, standard);
                    }
                }
            }

            // The FEC thread: amber when it is near its limit or has had to
            // drop frames, red while it cannot keep up.
            if let Some(f) = fec.filter(|f| f.load > 0.0 || f.dropped > 0) {
                let colour = if f.load > 1.0 {
                    HEALTH_BAD
                } else if f.load > 0.8 || f.dropped > 0 {
                    HEALTH_WARN
                } else {
                    HEALTH_OK
                };
                let dropped = if f.dropped > 0 {
                    format!(" · {} frames dropped", f.dropped)
                } else {
                    String::new()
                };
                stage(
                    ui,
                    colour,
                    "FEC thread",
                    format!("{:.0} % load{dropped}", f.load * 100.0),
                );
            }

            if !dvbs && let Some(f) = fec {
                match &f.last_header {
                    Some(h) => {
                        let multi = !h.single_stream || f.streams.len() > 1;
                        let mut text = if multi {
                            format!("multistream, {} input streams", f.streams.len())
                        } else {
                            let mut t = f.streams.first().map_or_else(
                                || h.format.label().to_string(),
                                |v| v.content.label(),
                            );
                            t.push_str(" · single stream");
                            if h.high_efficiency {
                                t.push_str(" · HEM");
                            }
                            if h.gse_lite() {
                                t.push_str(" · GSE-Lite");
                            }
                            t
                        };
                        if let Some(r) = f.roll_off {
                            text.push_str(&format!(" · roll-off {:.2}", r.as_f64()));
                        }
                        if f.payload_bps > 0.0 {
                            text.push_str(&format!(" · {}", format::bitrate(f.payload_bps)));
                        }
                        stage(
                            ui,
                            if f.ok > 0 { HEALTH_OK } else { grey },
                            "Baseband",
                            text,
                        )
                        .on_hover_text(
                            "What the BBHEADERs say. The roll-off is read the S2X way: \
                             RO codes sent alternately with 11 are the low range (0.15, \
                             0.10, 0.05), not S2's 0.35, 0.25, 0.20 (EN 302 307-2 §5.1.6).",
                        );
                        if multi {
                            ts_pick = stream_rows(ui, f);
                        }
                    }
                    None => {
                        stage(ui, grey, "Baseband", "no BBHEADER yet".into());
                    }
                }
            }
        });
    });
    let r = chain.response.rect;
    ui.painter().vline(
        r.left() + 2.0,
        r.y_range(),
        egui::Stroke::new(2.0, ui.visuals().widgets.noninteractive.bg_stroke.color),
    );
    ts_pick
}

/// A multistream carrier's input streams, inside the chain's Baseband
/// stage: each one's ISI, what it carries, its MODCOD (or how many an ACM
/// stream uses) and its rate. A stream of transport packets can be clicked
/// to show its TS in the card below; returns the one clicked.
fn stream_rows(ui: &mut Ui, f: &FecStats) -> Option<u8> {
    use decsat_engine::StreamContent;
    const SIZE: f32 = 11.0;
    let mono = |s: String| RichText::new(s).monospace().size(SIZE);
    let mut picked = None;
    ui.horizontal(|ui| {
        ui.add_space(14.0);
        ui.vertical(|ui| {
            for v in &f.streams {
                let what = match v.content {
                    StreamContent::Gse if v.npd => "GSE-Lite".to_string(),
                    StreamContent::Gse => "GSE".into(),
                    StreamContent::GseHem => "GSE-HEM".into(),
                    StreamContent::Ts => "TS".into(),
                    StreamContent::TsPackets { sync } => format!("TS packets {sync:02X}h"),
                    StreamContent::Packets { bytes, .. } => format!("{bytes}-byte packets"),
                };
                let mc = match (v.modcods.len(), v.main_modcod()) {
                    (1, Some(m)) => decsat_core::modcod_name(m),
                    (n, _) if n > 1 => format!("ACM, {n} MODCODs"),
                    _ => "–".into(),
                };
                let extra = if v.content.is_ts() {
                    format!(" · {} PIDs", v.ts_pids)
                } else {
                    String::new()
                };
                let text = format!(
                    "ISI {:<3} {:<15} {:<15} {:>11}{extra}",
                    v.isi,
                    what,
                    mc,
                    format::bitrate(v.bps)
                );
                if v.content.is_ts() {
                    let r = ui
                        .selectable_label(v.ts_primary, mono(text))
                        .on_hover_text(format!(
                            "{}: {} packets, {} with a failed CRC-8. Click to show this \
                             stream's TS in the card below; a VFO decoding IP writes it to \
                             a .ts while it records its PCAP.",
                            v.content.label(),
                            v.ts_packets,
                            v.ts_crc_errors
                        ));
                    if r.clicked() {
                        picked = Some(v.isi);
                    }
                } else {
                    let modcods: Vec<String> = v
                        .modcods
                        .iter()
                        .rev()
                        .map(|(&m, &n)| format!("{} ×{n}", decsat_core::modcod_name(m)))
                        .collect();
                    ui.label(mono(text)).on_hover_text(format!(
                        "{}: {} good frames — {}",
                        v.content.label(),
                        v.frames,
                        modcods.join(", ")
                    ));
                }
            }
        });
    });
    picked
}

/// One stage of the receive chain: its health dot, its name, what it says.
fn stage(ui: &mut Ui, health: Color32, name: &str, text: String) -> egui::Response {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 5.0;
        ui.label(RichText::new("●").color(health));
        ui.label(RichText::new(name).strong());
        ui.label(text);
    })
    .response
}

/// An ACM carrier's MODCODs, inside the chain's LDPC stage: each one's
/// share of the frames, how many of them decoded, and its margin at the
/// Es/N0 now; the one being received highlighted in the standard's colour.
/// In MODCOD order, so the rows stay where they are.
fn modcod_rows(
    ui: &mut Ui,
    f: &FecStats,
    current: Option<u8>,
    es_n0: Option<f32>,
    standard: Color32,
) {
    const BAR: f32 = 70.0;
    const SIZE: f32 = 11.0;
    // S2X MODCODs by their PLS code with the pilot bit clear.
    let key = |m: u8| if m >= 128 { m & 0xFE } else { m };
    let total: u64 = f.per_modcod.values().map(|&(_, n)| n).sum();
    // As for the header: leave out the stray MODCODs of misread headers.
    let rows: Vec<(u8, u64, u64)> = f
        .per_modcod
        .iter()
        .filter(|&(_, &(_, n))| n >= 3 && n * 1000 >= total)
        .map(|(&m, &(good, n))| (m, good, n))
        .collect();
    if rows.len() < 2 {
        return;
    }
    let names: Vec<String> = rows
        .iter()
        .map(|&(m, _, _)| decsat_core::modcod_name(m))
        .collect();
    let w = names
        .iter()
        .map(|n| n.chars().count())
        .max()
        .unwrap_or(6)
        .max(6);
    let mono = |s: String| RichText::new(s).monospace().size(SIZE);

    // One row: name, a share bar (or its heading), frames good, margin; a
    // highlight painted behind it afterwards — `Shape::Noop` holds its place
    // in the paint order so it lands under the text.
    let row = |ui: &mut Ui,
               name: RichText,
               share: Option<f32>,
               good: RichText,
               margin: RichText,
               lit: Option<Color32>| {
        let behind = ui.painter().add(egui::Shape::Noop);
        let r = ui
            .horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(name);
                let (rect, _) = ui.allocate_exact_size(vec2(BAR, SIZE), Sense::hover());
                match share {
                    Some(s) => {
                        let bar = egui::Rect::from_min_size(
                            pos2(rect.left(), rect.center().y - 3.5),
                            vec2(BAR * s.clamp(0.0, 1.0), 7.0),
                        );
                        let c = lit.unwrap_or(Color32::from_gray(85));
                        ui.painter().rect_filled(bar, CornerRadius::same(2), c);
                    }
                    None => {
                        ui.painter().text(
                            rect.left_center(),
                            egui::Align2::LEFT_CENTER,
                            "share",
                            egui::FontId::monospace(SIZE),
                            ui.visuals().weak_text_color(),
                        );
                    }
                }
                ui.label(good);
                ui.label(margin);
            })
            .response;
        if let Some(c) = lit {
            ui.painter().set(
                behind,
                egui::Shape::rect_filled(
                    r.rect.expand(1.0),
                    CornerRadius::same(2),
                    c.gamma_multiply(0.18),
                ),
            );
        }
    };

    ui.horizontal(|ui| {
        ui.add_space(14.0);
        ui.vertical(|ui| {
            row(
                ui,
                mono(format!("{:<w$}", "MODCOD")).weak(),
                None,
                mono(format!("{:>5}", "good")).weak(),
                mono(format!("{:>6}", "margin")).weak(),
                None,
            );
            for ((m, good, n), name) in rows.iter().zip(names) {
                let pct = 100.0 * *good as f64 / (*n).max(1) as f64;
                let good_colour = if pct >= 99.0 {
                    HEALTH_OK
                } else if pct >= 50.0 {
                    HEALTH_WARN
                } else {
                    HEALTH_BAD
                };
                let margin = es_n0.zip(decsat_core::qef_es_n0_db(*m)).map(|(e, q)| e - q);
                let margin_text = match margin {
                    Some(v) => mono(format!("{v:>+6.1}")).color(margin_colour(margin)),
                    None => mono(format!("{:>6}", "–")).weak(),
                };
                let now = current.is_some_and(|c| key(c) == key(*m));
                let mut name = mono(format!("{name:<w$}"));
                if now {
                    name = name.strong();
                }
                row(
                    ui,
                    name,
                    Some(*n as f32 / total.max(1) as f32),
                    mono(format!("{:>5}", format!("{pct:.0} %"))).color(good_colour),
                    margin_text,
                    now.then_some(standard),
                );
            }
        });
    });
}

fn modcod_table(ui: &mut Ui, counts: &BTreeMap<u8, u64>) {
    if counts.is_empty() {
        return;
    }
    let total: u64 = counts.values().sum();
    egui::Grid::new(ui.next_auto_id())
        .num_columns(3)
        .striped(true)
        .show(ui, |ui| {
            ui.label(RichText::new("MODCOD").small().strong());
            ui.label(RichText::new("frames").small().strong());
            ui.label(RichText::new("share").small().strong());
            ui.end_row();
            for (&m, &n) in counts {
                let name = if m == 0 {
                    "dummy".to_string()
                } else {
                    format!("{m:2} {}", decsat_core::modcod_name(m))
                };
                ui.label(RichText::new(name).monospace());
                ui.label(n.to_string());
                ui.add(egui::ProgressBar::new(n as f32 / total.max(1) as f32).desired_width(80.0));
                ui.end_row();
            }
        });
}

/// A 16-QAM cloud: tiny dots (a few thousand of them), the 16 ideal points
/// marked faintly, since the constellation is known (BGAN's F80T4.5X-8B).
fn constellation_qam16(ui: &mut Ui, pts: &[decsat_core::Iq], side: f32) {
    // levels +-0.5 and +-1.5 over sqrt(2.5) (TS 102 744-2-1 Table 5.3)
    let lv = [-1.5f64, -0.5, 0.5, 1.5].map(|x| x / 2.5f64.sqrt());
    let ideal: Vec<[f64; 2]> = lv
        .iter()
        .flat_map(|&i| lv.iter().map(move |&q| [i, q]))
        .collect();
    if crate::constellation::show(ui, pts, side, 1.4, &ideal) {
        return;
    }
    let rms = (pts.iter().map(|s| s.norm_sqr()).sum::<f32>() / pts.len().max(1) as f32)
        .sqrt()
        .max(1e-9);
    let p: PlotPoints = pts
        .iter()
        .map(|s| [(s.re / rms) as f64, (s.im / rms) as f64])
        .collect();
    let ideal: PlotPoints = ideal.into_iter().collect();
    let plot = Plot::new("constellation_qam16")
        .width(side)
        .height(side)
        .data_aspect(1.0)
        .include_x(-1.4)
        .include_x(1.4)
        .include_y(-1.4)
        .include_y(1.4)
        .show_axes(false)
        .show_grid(false)
        .allow_drag(false)
        .allow_zoom(false)
        .allow_scroll(false)
        .allow_boxed_zoom(false)
        .show(ui, |pl| {
            pl.points(
                Points::new("ideal", ideal)
                    .radius(5.0)
                    .shape(egui_plot::MarkerShape::Plus)
                    .color(Color32::from_rgba_unmultiplied(255, 255, 255, 110)),
            );
            pl.points(
                Points::new("symbols", p)
                    .radius(0.5)
                    .color(Color32::from_rgba_unmultiplied(120, 200, 255, 170)),
            );
        });
    crate::constellation::context_menu(&plot.response);
}

fn constellation(ui: &mut Ui, pts: &[decsat_core::Iq], side: f32) {
    if crate::constellation::show(ui, pts, side, 1.8, &[]) {
        return;
    }
    let rms = (pts.iter().map(|s| s.norm_sqr()).sum::<f32>() / pts.len().max(1) as f32)
        .sqrt()
        .max(1e-9);
    let p: PlotPoints = pts
        .iter()
        .map(|s| [(s.re / rms) as f64, (s.im / rms) as f64])
        .collect();
    let plot = Plot::new("constellation")
        .width(side)
        .height(side)
        .data_aspect(1.0)
        .include_x(-1.8)
        .include_x(1.8)
        .include_y(-1.8)
        .include_y(1.8)
        .show_axes(false)
        .show_grid(false)
        .allow_drag(false)
        .allow_zoom(false)
        .allow_scroll(false)
        .allow_boxed_zoom(false)
        .show(ui, |pl| {
            pl.points(
                Points::new("symbols", p)
                    .radius(1.2)
                    .color(Color32::from_rgb(120, 200, 255)),
            );
        });
    crate::constellation::context_menu(&plot.response);
}

/// A burst's waveform against time: its envelope and its I and Q (on the
/// envelope's scale, the burst's own carrier taken out), with its first and
/// last symbol marked — the margin either side is the noise round it.
fn burst_wave(ui: &mut Ui, w: &decsat_engine::tdma::inroute_bursts::BurstWave) {
    let t = |k: usize| k as f64 * w.step_us;
    let line = |name: &str, f: &dyn Fn(&decsat_core::Iq) -> f32, c: Color32| {
        let p: PlotPoints = w
            .samples
            .iter()
            .enumerate()
            .map(|(k, s)| [t(k), f(s) as f64])
            .collect();
        Line::new(name, p).color(c).width(1.0)
    };
    let edge = Color32::from_gray(140);
    Plot::new("burst_wave")
        .height(130.0)
        .x_axis_label("µs")
        .show_axes([true, false])
        .allow_drag(false)
        .allow_zoom(false)
        .allow_scroll(false)
        .allow_boxed_zoom(false)
        .show(ui, |pl| {
            pl.line(line("I", &|s| s.re, Color32::from_rgb(120, 200, 255)));
            pl.line(line("Q", &|s| s.im, Color32::from_rgb(255, 170, 110)));
            pl.line(line("envelope", &|s| s.norm(), Color32::from_gray(230)).width(1.6));
            pl.vline(VLine::new("start", t(w.burst.0)).color(edge));
            pl.vline(VLine::new("end", t(w.burst.1)).color(edge));
        });
}

fn vfo_spectrum(ui: &mut Ui, db: &[f32], rate: f64) {
    let n = db.len().max(1);
    let p: PlotPoints = db
        .iter()
        .enumerate()
        .map(|(k, &d)| [((k as f64 / n as f64) - 0.5) * rate / 1e3, d as f64])
        .collect();
    Plot::new("vfo_spectrum")
        .height(120.0)
        .x_axis_label("kHz")
        .allow_drag(false)
        .allow_zoom(false)
        .allow_scroll(false)
        .show(ui, |pl| pl.line(Line::new("power", p)));
}

/// Seconds of bursts the TDMA burst map shows: two of the 125 ms frames
/// seen live, so a frame's closing silence shows twice.
const BURST_MAP_S: f64 = 0.26;

/// A TDMA VFO: the burst map, then each carrier's bursts, layout, slots,
/// frame and terminals.
fn tdma_card(ui: &mut Ui, t: &decsat_engine::TdmaView, rf_center: f64, id: VfoId) {
    ui.add_space(6.0);
    ui.label(RichText::new("TDMA").strong()).on_hover_text(
        "Each carrier in the VFO gets its own down-converter and matched filter; bursts are \
             found by their envelope and demodulated one by one (timing and carrier from each \
             burst alone). Once enough are in, what every burst has in common — preamble, \
             pilots, fixed fields — is read blind, and each burst is lined up on it. Terminals \
             idling send the same fill burst after burst: those are counted as idle.",
    );
    if t.channels.is_empty() {
        ui.label(RichText::new(&t.message).weak());
        return;
    }
    burst_map(ui, t);
    for (i, c) in t.channels.iter().enumerate() {
        ui.add_space(4.0);
        let title = format!(
            "#{i}  {}  ·  {} {}  ·  {:.0} bursts/s",
            if rf_center.abs() > 1e6 {
                format::freq(rf_center + c.center_hz)
            } else {
                format!("{:+.1} kHz", c.center_hz / 1e3)
            },
            c.modulation.map_or("?", |m| m.name()),
            format::rate(c.symbol_rate),
            c.per_s
        );
        egui::CollapsingHeader::new(RichText::new(title).color(channel_color(i)))
            .id_salt(("tdma", id, i))
            .default_open(true)
            .show(ui, |ui| tdma_channel(ui, c, i, id));
    }
}

/// What the return pool section is about.
const POOL_TIP: &str = "The VFO as a return pool: a block of spectrum a VSAT network's \
     terminals share. Its carriers are as a 200 ms average shows them, split at guards 3 dB \
     or more deep — a hub resizing and moving carriers (Mx-DMA) shows as the layout changes \
     counted; a block of bursting carriers averages into one. The grid is the repeat of the pool's \
     short power dips (the bursts' guard times): the slot, and the frame the envelope's fold \
     explains best. A frame that an outbound's own timing matches — its NCR, or one of its \
     signalling tables — ties the pool to that outbound.";

/// Another VFO's DVB-RCS signalling, for a pool: its id, name and view.
type Outbound<'a> = (VfoId, String, &'a decsat_ts::rcs::RcsView);

/// The VFO as a return pool: its layout, its grid, and whether an
/// outbound's timing matches it.
fn pool_section(
    ui: &mut Ui,
    p: &decsat_engine::tdma::pool::PoolView,
    rf_center: f64,
    outbounds: &[Outbound],
    id: VfoId,
) {
    ui.add_space(6.0);
    ui.label(RichText::new("Return pool").strong())
        .on_hover_text(POOL_TIP);
    let freq = |hz: f64| {
        if rf_center.abs() > 1e6 {
            format::freq(rf_center + hz)
        } else {
            format!("{:+.1} kHz", hz / 1e3)
        }
    };
    let mut line = format!("{} carriers now", p.carriers.len());
    if let Some((a, b)) = p.span {
        line.push_str(&format!(
            " in {} – {} ({:.0} kHz)",
            freq(a),
            freq(b),
            (b - a) / 1e3
        ));
    }
    if p.seconds > 10.0 {
        line.push_str(&format!(
            " · {} layout changes ({:.1} a minute)",
            p.changes, p.changes_per_min
        ));
    }
    ui.label(line);
    let widths: Vec<String> = p
        .carriers
        .iter()
        .map(|c| format!("{:.0} kHz", c.width_hz() / 1e3))
        .collect();
    if !widths.is_empty() {
        ui.label(RichText::new(format!("widths now: {}", widths.join(", "))).small())
            .on_hover_text(
                "Occupied widths. A continuous carrier's symbol rate is about its width \
                 over 1 + roll-off (1.05 to 1.20 on a modern return)",
            );
    }
    match (p.slot_s, p.frame_s) {
        (Some(_), Some(f)) if p.grid.is_some() => {
            let g = p.grid.unwrap_or(decsat_engine::tdma::pool::SlotGrid {
                frame_s: f,
                pitch_s: f,
                slots: 1,
                start_s: 0.0,
            });
            let left = g.frame_s - g.slots as f64 * g.pitch_s;
            ui.label(format!(
                "grid: {} slots of {:.3} ms{} · {:.3} ms frame",
                g.slots,
                g.pitch_s * 1e3,
                if left > 2e-6 {
                    format!(" + {:.3} ms", left * 1e3)
                } else {
                    String::new()
                },
                f * 1e3
            ))
            .on_hover_text(
                "The slots from where the bursts start (the envelope's rises fold into a \
                 peak a slot), the frame from the guard times' repeat; what the slots leave \
                 of the frame comes after the last",
            );
        }
        (Some(s), Some(f)) => {
            ui.label(format!(
                "grid: {:.3} ms slots · {:.3} ms frame ({:.0} slots)",
                s * 1e3,
                f * 1e3,
                f / s
            ));
        }
        (Some(s), None) => {
            ui.label(format!("grid: repeats every {:.3} ms", s * 1e3));
        }
        _ if p.seconds < 10.0 => {
            ui.label(RichText::new("grid: listening…").weak());
        }
        _ => {
            ui.label(RichText::new("grid: no repeat found").weak());
        }
    }
    // An outbound whose timing matches the frame (or the slot): its NCR
    // interval or a table's.
    for period in [p.frame_s, p.slot_s].into_iter().flatten() {
        for (_, name, rcs) in outbounds {
            let close = |x: f64| (x / period - 1.0).abs() < 0.003;
            let mut why = Vec::new();
            if let Some(i) = rcs.ncr.as_ref().and_then(|n| n.interval_s)
                && close(i)
            {
                why.push(format!("its NCR every {:.2} ms", i * 1e3));
            }
            for (id, t) in &rcs.tables {
                if let Some(i) = t.interval_s()
                    && close(i)
                {
                    why.push(format!(
                        "table {id:02X}h ({}) every {:.2} ms",
                        decsat_ts::rcs::table_name(*id),
                        i * 1e3
                    ));
                }
            }
            if !why.is_empty() {
                ui.colored_label(
                    Color32::from_rgb(110, 220, 110),
                    format!(
                        "{:.3} ms = {name}'s {}: this pool runs on that outbound's clock",
                        period * 1e3,
                        why.join(", ")
                    ),
                );
            }
        }
    }
    // A GSE-signalling hub's inroutes, put on this VFO by its own demodulator.
    if let Some(ib) = p.inroutes.as_deref() {
        inroute_section(ui, ib, &freq, id);
    }
    // An outbound's burst plan, lined up with the pool's mean spectrum (a
    // second's worth of new plan or signal between tries), then in time.
    let mut drawn = false;
    for (vfo, name, rcs) in outbounds {
        let Some(plan) = &rcs.plan else { continue };
        let (m, timed) = pair_plan(ui, p, plan, rf_center, *vfo);
        // The VFO's own burst demodulator, when it follows this plan.
        let bursts = p.bursts.as_deref().filter(|b| b.from == Some(*vfo));
        match m {
            Some(m) if m.corr >= 0.5 => {
                ui.colored_label(
                    Color32::from_rgb(110, 220, 110),
                    match bursts {
                        Some(b) => format!(
                            "{name}'s burst plan lines up here: its zero at {} (the bursts \
                             moved it {:+.2} kHz from the pool's look)",
                            freq(m.offset_hz),
                            b.zero_trim_hz / 1e3
                        ),
                        None => format!(
                            "{name}'s burst plan lines up here (fit {:.2}): its zero at {}",
                            m.corr,
                            freq(m.offset_hz)
                        ),
                    },
                )
                .on_hover_text(
                    "The plan's occupancy (how often each of its frequencies is in a burst) \
                     slid across this pool's mean spectrum: the offset where they match best; \
                     once timed, each code's band at its symbol rate matched slot by slot; \
                     once bursts are demodulated, moved by their carriers' median offset",
                );
                let timed = timed.unwrap_or_default();
                if let (Some(t), Some(clock)) = (timed.timing.filter(sure), &plan.clock) {
                    lead_line(ui, &t, clock);
                    let on = Some((plan, clock, &t, m.offset_hz));
                    pool_waterfall(ui, p, on, bursts, &freq);
                    pool_burst_lanes(ui, p, on, bursts, &freq, id);
                    match bursts {
                        Some(b) => burst_section(ui, b, plan, &timed.levels, id),
                        None => heard_table(ui, plan, &timed.levels),
                    }
                    drawn = true;
                } else {
                    match timed.timing {
                        Some(t) => ui.label(
                            RichText::new(format!(
                                "timing it: no lead stands out yet (best fit {:.2} at {:.1} ms, \
                                 {:.2} at others)",
                                t.corr,
                                t.lead_s * 1e3,
                                t.next_corr
                            ))
                            .weak(),
                        ),
                        None => ui.label(
                            RichText::new(
                                "timing it: waiting for the pool's slots and the plan's arrivals",
                            )
                            .weak(),
                        ),
                    };
                    let half = p.half_band_hz.max(1.0);
                    plan_strip(ui, plan, 1, -half, half, m.offset_hz, 72.0, &freq);
                }
            }
            Some(m) if p.seconds > 10.0 => {
                ui.label(
                    RichText::new(format!(
                        "{name}'s burst plan does not line up with this pool (best fit {:.2})",
                        m.corr
                    ))
                    .weak(),
                );
            }
            _ => {}
        }
    }
    if !drawn {
        pool_waterfall(ui, p, None, None, &freq);
        pool_burst_lanes(ui, p, None, None, &freq, id);
    }
}

/// A pool's view of outbound VFO `vfo`'s burst plan: where the plan's
/// frequencies sit (against the pool's mean spectrum, tried again for each
/// second's worth of new plan or signal) and, once they line up, when its
/// frames land.
fn pair_plan(
    ui: &mut Ui,
    p: &decsat_engine::tdma::pool::PoolView,
    plan: &decsat_ts::newtec::PlanView,
    rf_center: f64,
    vfo: VfoId,
) -> (
    Option<decsat_engine::tdma::pool::PlanMatch>,
    Option<TimedPlan>,
) {
    let id = egui::Id::new(("plan_match", vfo, rf_center.to_bits()));
    let stamp = (plan.frames / 25, p.seconds as u64);
    let cached: Option<((u64, u64), Option<decsat_engine::tdma::pool::PlanMatch>)> =
        ui.data(|d| d.get_temp(id));
    let m = match cached {
        Some((s, m)) if s == stamp => m,
        _ => {
            let m = decsat_engine::tdma::pool::match_plan(p, plan);
            ui.data_mut(|d| d.insert_temp(id, (stamp, m)));
            m
        }
    };
    // The pool VFO's own burst demodulator follows this plan: its timing
    // and zero, trimmed by the bursts themselves, win. Its frames are put
    // on this plan view's arrival line (the two lines differ by their fits).
    if let (Some(b), Some(clock)) = (
        p.bursts.as_deref().filter(|b| b.from == Some(vfo)),
        &plan.clock,
    ) && let (Some(t), Some(fc)) = (b.timing, b.frames)
    {
        let given = decsat_engine::tdma::pool::PlanTiming {
            lead_s: fc.start(clock.counter) - clock.at_s,
            frame_s: fc.frame_s,
            slot_s: fc.slot_s,
            ..t
        };
        let m = decsat_engine::tdma::pool::PlanMatch {
            offset_hz: b.offset_hz,
            corr: m.map_or(1.0, |m| m.corr),
        };
        let timed = plan_timing(ui, p, plan, b.offset_hz, vfo, rf_center, Some(given));
        return (Some(m), Some(timed));
    }
    let timed = m
        .filter(|m| m.corr >= 0.5)
        .map(|m| plan_timing(ui, p, plan, m.offset_hz, vfo, rf_center, None));
    (m, timed)
}

/// Every return pool VFO paired with every other VFO's burst plan, which
/// ever VFO's card is shown: an outbound's plan card gets its terminals'
/// levels from it (cached; the work is redone every second or two).
fn time_plans(ui: &mut Ui, inp: &SideInput) {
    for v in inp
        .vfos
        .iter()
        .filter(|v| v.settings.decoder == DecoderKind::ReturnPool)
    {
        let Some(p) = inp.statuses.get(&v.id).and_then(|s| s.pool.as_ref()) else {
            continue;
        };
        for o in inp.vfos.iter().filter(|o| o.id != v.id) {
            let plan = inp
                .statuses
                .get(&o.id)
                .and_then(|s| s.fec.as_ref()?.ts.as_ref()?.rcs.as_ref()?.plan.as_ref());
            if let Some(plan) = plan {
                pair_plan(ui, p, plan, inp.rf_center + v.settings.offset_hz, o.id);
            }
        }
    }
}

/// The burst demodulator's tip.
const BURSTS_TIP: &str = "Each burst the plan names cut out of this VFO's signal once its \
     slots are in (from a second and a half kept) and demodulated by what the plan says of it \
     — terminal, slot, frequency, and its code's symbol rate and waveform — on worker \
     threads: the preamble found, timing, carrier and phase from the known symbols, an \
     equaliser, soft bits. A burst is counted demodulated when its preamble fits and its MER \
     is 6 dB or more. Δf: the terminal's carrier against its plan frequency (the plan's zero \
     as the bursts put it); Δt: its first symbol against the slot's start as the pool's \
     envelope and the bursts put it. Late: its plan came after the ring had let its slots \
     go; let go: the workers behind. Click a terminal for its constellation.";

/// The pool's bursts as demodulated by the plan: how many, and each
/// terminal's MER, carrier, timing and constellation.
fn burst_section(
    ui: &mut Ui,
    b: &decsat_engine::tdma::pool_bursts::BurstsView,
    plan: &decsat_ts::newtec::PlanView,
    levels: &[decsat_engine::tdma::pool::TerminalLevel],
    id: VfoId,
) {
    ui.add_space(4.0);
    ui.label(RichText::new("Bursts demodulated").strong())
        .on_hover_text(BURSTS_TIP);
    let share = |n: u64| 100.0 * n as f64 / b.cut.max(1) as f64;
    ui.label(format!(
        "{:.0} a second · {} of {} cut ({:.1} %), {} failed",
        b.per_s,
        b.demodulated,
        b.cut,
        share(b.demodulated),
        b.failed
    ));
    let mut extra = format!(
        "{} planned · {} late · {} let go · {} workers at {:.0} % ({:.1} s a second)",
        b.planned,
        b.late,
        b.dropped,
        b.workers,
        100.0 * b.load / b.workers.max(1) as f64,
        b.load
    );
    if b.unknown > 0 {
        extra.push_str(&format!(" · {} of unread codes", b.unknown));
    }
    if b.skipped > 0 || b.rates_found > 0 {
        extra.push_str(&format!(
            " · {} not tried ({} codes' rates found by search, {} codes let be)",
            b.skipped, b.rates_found, b.codes_given_up
        ));
    }
    ui.label(RichText::new(extra).small());
    ui.label(
        RichText::new(format!(
            "start moved {:+.1} µs by the bursts",
            b.start_trim_s * 1e6
        ))
        .small()
        .weak(),
    );
    if let Some((dir, n)) = &b.recording {
        ui.label(
            RichText::new(format!(
                "● recording each terminal's bursts to {} ({n} so far)",
                dir.display()
            ))
            .small()
            .color(Color32::from_rgb(230, 110, 110)),
        );
    }
    // The terminal shown: the one clicked, else the busiest.
    let pick_id = egui::Id::new(("pool_terminal_pick", id));
    let mut pick: Option<u16> = ui.data(|d| d.get_temp(pick_id));
    if pick.is_none_or(|t| !b.terminals.iter().any(|x| x.id == t)) {
        pick = b
            .terminals
            .iter()
            .max_by_key(|t| t.demodulated)
            .map(|t| t.id);
    }
    egui::Grid::new(("pool_burst_rows", id))
        .num_columns(7)
        .striped(true)
        .show(ui, |ui| {
            for h in ["terminal", "ok", "MER", "C/N", "Δf", "Δt", "code"] {
                ui.label(RichText::new(h).small().weak());
            }
            ui.end_row();
            // In the plan's order, busiest first; then any it no longer has.
            let mut order: Vec<u16> = plan.terminals.iter().map(|t| t.id).collect();
            for t in &b.terminals {
                if !order.contains(&t.id) {
                    order.push(t.id);
                }
            }
            for tid in order {
                let Some(t) = b.terminals.iter().find(|t| t.id == tid) else {
                    continue;
                };
                let r = ui.selectable_label(
                    pick == Some(t.id),
                    RichText::new(t.id.to_string())
                        .small()
                        .color(terminal_color(t.id)),
                );
                if r.clicked() {
                    pick = Some(t.id);
                }
                let ok = 100.0 * t.demodulated as f64 / t.cut.max(1) as f64;
                let mut okt = RichText::new(format!("{ok:.0} %")).small();
                if ok < 90.0 {
                    okt = okt.color(Color32::from_rgb(230, 170, 90));
                }
                ui.label(okt).on_hover_text(format!(
                    "{} of its {} bursts cut demodulated, {} not",
                    t.demodulated, t.cut, t.failed
                ));
                ui.label(
                    RichText::new(if t.demodulated > 0 {
                        format!("{:.1} dB", t.mer_db)
                    } else {
                        "–".into()
                    })
                    .small(),
                );
                let level = levels.iter().find(|l| l.id == t.id);
                ui.label(
                    RichText::new(
                        level
                            .and_then(|l| l.cn_db)
                            .map_or("–".into(), |c| format!("{c:.1} dB")),
                    )
                    .small(),
                )
                .on_hover_text(
                    "C/N in its bursts' band and slots from the pool's spectrum, the median of \
                     its bursts heard",
                );
                let mut df = RichText::new(format!("{:+.2} kHz", t.freq_hz / 1e3)).small();
                if t.freq_hz.abs() > 3e3 {
                    df = df.color(Color32::from_rgb(230, 170, 90));
                }
                ui.label(df);
                ui.label(RichText::new(format!("{:+.1} µs", t.timing_us)).small());
                ui.label(
                    RichText::new(format!(
                        "{:04X}h {}",
                        t.code,
                        t.waveform.map_or("?", |w| w.name())
                    ))
                    .small(),
                )
                .on_hover_text(format!(
                    "Its latest good burst: code {:04X}h, {:.2} kBd, preamble fit {:.2}",
                    t.code,
                    t.symbol_rate / 1e3,
                    t.fit
                ));
                ui.end_row();
            }
        });
    ui.data_mut(|d| d.insert_temp(pick_id, pick));
    if let Some(t) = pick.and_then(|p| b.terminals.iter().find(|t| t.id == p))
        && !t.symbols.is_empty()
    {
        ui.add_space(4.0);
        ui.label(
            RichText::new(format!(
                "Terminal {}: {} at {:.2} kBd, MER {:.1} dB — its latest {} data symbols",
                t.id,
                t.waveform.map_or("?", |w| w.name()),
                t.symbol_rate / 1e3,
                t.mer_db,
                t.symbols.len()
            ))
            .small(),
        );
        ui.push_id(("pool_constellation", id), |ui| {
            constellation(ui, &t.symbols, 200.0);
        });
    }
}

/// What the hub's inroute signalling section shows.
const HUB_TIP: &str = "A VSAT hub's own signalling in this outbound's GSE (non-IP PDUs, \
     types 0001h and 0004h, not registered uses of those values): a 46.08 MHz hub clock; the \
     inroute table (each return carrier's uplink frequency and burst configuration: symbol \
     rate, slot length in 27 MHz ticks, modulation), every ~5 s; and a burst time plan for \
     every inroute every 125 ms frame — each slot a 12-bit terminal id and a 4-bit kind. A \
     plan applies about five frames after it arrives. A Return pool VFO over the inroutes \
     takes the plans up and demodulates every burst by them.";

/// A hub's inroute signalling, from the outbound's GSE.
fn hub_section(ui: &mut Ui, h: &decsat_gse::inroute::HubView, id: VfoId) {
    ui.add_space(6.0);
    ui.label(RichText::new("Hub signalling (inroutes)").strong())
        .on_hover_text(HUB_TIP);
    let mut line = format!(
        "{} plans ({:.1} a second) · {} clock PDUs",
        h.plans, h.plans_per_s, h.clocks
    );
    if let Some(ppm) = h.clock_ppm {
        line.push_str(&format!(" · hub clock {ppm:+.1} ppm"));
    }
    ui.label(line).on_hover_text(
        "The hub clock against the receiver's, from the 0001h PDUs' counts over their \
         BBFRAMEs' arrival times",
    );
    egui::Grid::new(("hub_inroutes", id))
        .num_columns(6)
        .striped(true)
        .show(ui, |ui| {
            for c in ["inroute", "uplink", "burst", "slots", "plans", "terminals"] {
                ui.label(RichText::new(c).small().weak());
            }
            ui.end_row();
            for i in &h.inroutes {
                ui.label(RichText::new(format!("{:02X}h", i.id)).small());
                ui.label(
                    RichText::new(
                        i.table
                            .map_or("–".into(), |t| format!("{:.4} MHz", t.uplink_hz / 1e6)),
                    )
                    .small(),
                );
                match i.config {
                    Some(c) => {
                        ui.label(
                            RichText::new(format!(
                                "{} {:.3} kBd",
                                c.modulation.name(),
                                c.air_rate() / 1e3
                            ))
                            .small(),
                        )
                        .on_hover_text(format!(
                            "Configured {:.1} kBd; {} whole symbols fill the slot's {} ticks \
                             of 27 MHz ({:.4} ms), {} of them the burst",
                            c.symbol_rate / 1e3,
                            c.slot_symbols(),
                            c.slot_ticks,
                            c.slot_s() * 1e3,
                            c.burst_symbols()
                        ));
                        ui.label(
                            RichText::new(format!("{} × {}", i.slots, c.slot_symbols())).small(),
                        );
                    }
                    None => {
                        ui.label(RichText::new("–").small());
                        ui.label(RichText::new(i.slots.to_string()).small());
                    }
                }
                ui.label(
                    RichText::new(if i.missed > 0 {
                        format!("{} ({} missed)", i.plans, i.missed)
                    } else {
                        i.plans.to_string()
                    })
                    .small(),
                );
                ui.label(RichText::new(i.terminals.to_string()).small());
                ui.end_row();
            }
        });
    let busiest: Vec<String> = h
        .terminals
        .iter()
        .take(8)
        .map(|t| format!("{:03X}h {:.1}", t.id, t.per_frame))
        .collect();
    ui.label(
        RichText::new(format!(
            "{} terminals with slots · busiest (slots a frame): {}",
            h.terminals.len(),
            busiest.join(", ")
        ))
        .small(),
    );
}

/// What the inroute burst section shows.
const INROUTES_TIP: &str = "The hub's inroutes on this VFO: the inroute table's uplink \
     frequencies slid along the pool's mean spectrum as a comb of carriers; the frames from \
     the inroutes' guard silences (~3 ms at each 125 ms frame's end); the lead — how many \
     frames after its arrival a plan applies — the one under which whose slot it is best \
     explains each slot's power. Then every slot of every plan is cut out as it comes and \
     demodulated (8PSK, a 34-symbol preamble, four known symbols every 30): MER, the \
     terminal's carrier against the inroute's centre (Δf), its first symbol against the \
     planned start (Δt), and its tag — three preamble symbols of its own. C/N: its slots' \
     power over the guard silence's. Click a terminal for its constellation.";

/// A GSE-signalling hub's bursts on this pool VFO.
fn inroute_section(
    ui: &mut Ui,
    b: &decsat_engine::tdma::inroute_bursts::InrouteBurstsView,
    freq: &impl Fn(f64) -> String,
    id: VfoId,
) {
    ui.add_space(6.0);
    ui.label(RichText::new("Inroutes (hub's burst plans)").strong())
        .on_hover_text(INROUTES_TIP);
    match (b.fit, b.tried) {
        (Some(f), _) => {
            ui.colored_label(
                Color32::from_rgb(110, 220, 110),
                format!(
                    "{} inroutes on this VFO · plans apply {} frames ({:.1} ms) after they arrive \
                     · owners explain {:.0} % of slot power",
                    b.carriers.len(),
                    f.lead,
                    f.lead_s * 1e3,
                    100.0 * f.r2
                ),
            )
            .on_hover_text(format!(
                "The next best lead explains {:.0} %, over {} slots; the comb fits the \
                 spectrum to {:.2}",
                100.0 * f.next_r2,
                f.slots,
                b.map_corr
            ));
        }
        (None, Some(t)) => {
            ui.label(
                RichText::new(format!(
                    "lining up: no lead stands out yet (best {} frames, {:.0} %; next {:.0} %)",
                    t.lead,
                    100.0 * t.r2,
                    100.0 * t.next_r2
                ))
                .weak(),
            );
        }
        (None, None) => {
            ui.label(
                RichText::new(format!(
                    "lining up: the hub's plans are heard; {} frame starts found",
                    b.silences
                ))
                .weak(),
            );
        }
    }
    if let Some(f) = b.frame_s {
        ui.label(
            RichText::new(format!(
                "frame {:.4} ms on the receiver's clock ({:+.1} ppm) from {} guard silences",
                f * 1e3,
                (f / decsat_gse::inroute::FRAME_S - 1.0) * 1e6,
                b.silences
            ))
            .small(),
        );
    }
    if !b.carriers.is_empty() {
        egui::Grid::new(("inroute_carriers", id))
            .num_columns(5)
            .striped(true)
            .show(ui, |ui| {
                for c in ["inroute", "centre", "burst", "slots", "C/N"] {
                    ui.label(RichText::new(c).small().weak());
                }
                ui.end_row();
                for c in &b.carriers {
                    ui.label(RichText::new(format!("{:02X}h", c.inroute)).small());
                    ui.label(RichText::new(freq(c.centre_hz)).small());
                    ui.label(
                        RichText::new(format!(
                            "{} {:.3} kBd",
                            c.modulation.name(),
                            c.symbol_rate / 1e3
                        ))
                        .small(),
                    );
                    ui.label(
                        RichText::new(format!(
                            "{} × {} ({} a burst)",
                            c.slots, c.slot_symbols, c.burst_symbols
                        ))
                        .small(),
                    );
                    ui.label(
                        RichText::new(c.level_db.map_or("–".into(), |l| format!("{l:.1} dB")))
                            .small(),
                    );
                    ui.end_row();
                }
            });
    }
    if b.planned == 0 {
        return;
    }
    let share = 100.0 * b.demodulated as f64 / b.cut.max(1) as f64;
    ui.label(format!(
        "{:.0} bursts a second · {} of {} cut demodulated ({share:.1} %), {} failed",
        b.per_s, b.demodulated, b.cut, b.failed
    ));
    let mut extra = format!(
        "{} planned · {} late · {} let go · {} workers at {:.0} % ({:.1} s a second)",
        b.planned,
        b.late,
        b.dropped,
        b.workers,
        100.0 * b.load / b.workers.max(1) as f64,
        b.load
    );
    if b.unknown > 0 {
        extra.push_str(&format!(
            " · {} on inroutes of an unread waveform",
            b.unknown
        ));
    }
    ui.label(RichText::new(extra).small());
    ui.label(
        RichText::new(format!(
            "start moved {:+.1} µs and the zero {:+.2} kHz by the bursts",
            b.start_trim_s * 1e6,
            b.zero_trim_hz / 1e3
        ))
        .small()
        .weak(),
    );
    if let Some((path, n)) = &b.recording {
        ui.label(
            RichText::new(format!(
                "● recording the bursts to {} ({n} so far)",
                path.display()
            ))
            .small()
            .color(Color32::from_rgb(230, 110, 110)),
        );
    }
    let pick_id = egui::Id::new(("inroute_terminal_pick", id));
    let mut pick: Option<u16> = ui.data(|d| d.get_temp(pick_id));
    if pick.is_none_or(|t| !b.terminals.iter().any(|x| x.id == t && x.demodulated > 0)) {
        pick = b
            .terminals
            .iter()
            .max_by_key(|t| t.demodulated)
            .map(|t| t.id);
    }
    let mut order: Vec<&decsat_engine::tdma::inroute_bursts::InrouteTerminal> =
        b.terminals.iter().filter(|t| t.cut > 0).collect();
    order.sort_by(|a, b| {
        b.slots_per_frame
            .total_cmp(&a.slots_per_frame)
            .then(a.id.cmp(&b.id))
    });
    egui::ScrollArea::vertical()
        .id_salt(("inroute_terminals", id))
        .max_height(320.0)
        .show(ui, |ui| {
            egui::Grid::new(("inroute_rows", id))
                .num_columns(8)
                .striped(true)
                .show(ui, |ui| {
                    for h in ["terminal", "slots", "ok", "MER", "C/N", "Δf", "Δt", "tag"] {
                        ui.label(RichText::new(h).small().weak());
                    }
                    ui.end_row();
                    for t in order {
                        let r = ui.selectable_label(
                            pick == Some(t.id),
                            RichText::new(format!("{:03X}h", t.id))
                                .small()
                                .color(terminal_color(t.id)),
                        );
                        if r.clicked() {
                            pick = Some(t.id);
                        }
                        r.on_hover_text(format!(
                            "On inroutes {}",
                            t.inroutes
                                .iter()
                                .map(|i| format!("{i:02X}h"))
                                .collect::<Vec<_>>()
                                .join(", ")
                        ));
                        ui.label(RichText::new(format!("{:.1}", t.slots_per_frame)).small())
                            .on_hover_text("Slots a frame in the recent plans");
                        let ok = 100.0 * t.demodulated as f64 / t.cut.max(1) as f64;
                        let mut okt = RichText::new(format!("{ok:.0} %")).small();
                        if ok < 90.0 {
                            okt = okt.color(Color32::from_rgb(230, 170, 90));
                        }
                        ui.label(okt).on_hover_text(format!(
                            "{} of its {} bursts cut demodulated, {} not",
                            t.demodulated, t.cut, t.failed
                        ));
                        ui.label(
                            RichText::new(if t.demodulated > 0 {
                                format!("{:.1} dB", t.mer_db)
                            } else {
                                "–".into()
                            })
                            .small(),
                        );
                        ui.label(
                            RichText::new(t.level_db.map_or("–".into(), |l| format!("{l:.1} dB")))
                                .small(),
                        );
                        let mut df = RichText::new(format!("{:+.2} kHz", t.freq_hz / 1e3)).small();
                        if t.freq_hz.abs() > 2e3 {
                            df = df.color(Color32::from_rgb(230, 170, 90));
                        }
                        ui.label(df);
                        ui.label(RichText::new(format!("{:+.2} µs", t.timing_us)).small());
                        ui.label(
                            RichText::new(
                                t.tag
                                    .map_or("–".into(), |g| format!("{}{}{}", g[0], g[1], g[2])),
                            )
                            .small()
                            .monospace(),
                        )
                        .on_hover_text(format!(
                            "The preamble's symbols 12–14 (8PSK phase indices on the known \
                             symbols' reference), the commonest: on {:.0} % of its bursts. \
                             Most terminals keep one",
                            100.0 * t.tag_share
                        ));
                        ui.end_row();
                    }
                });
        });
    ui.data_mut(|d| d.insert_temp(pick_id, pick));
    if let Some(t) = pick.and_then(|p| b.terminals.iter().find(|t| t.id == p))
        && !t.symbols.is_empty()
    {
        ui.add_space(4.0);
        ui.label(
            RichText::new(format!(
                "Terminal {:03X}h: MER {:.1} dB — its latest {} data symbols",
                t.id,
                t.mer_db,
                t.symbols.len()
            ))
            .small(),
        );
        ui.push_id(("inroute_constellation", id), |ui| {
            constellation(ui, &t.symbols, 200.0);
        });
        if !t.wave.samples.is_empty() {
            ui.add_space(4.0);
            ui.label(
                RichText::new(format!(
                    "Its latest burst's waveform: inroute {:02X}h, slot {} — envelope, I and Q",
                    t.wave.inroute, t.wave.slot
                ))
                .small(),
            );
            ui.push_id(("inroute_wave", id), |ui| burst_wave(ui, &t.wave));
        }
    }
}

/// Where a plan's terminal levels are kept for the outbound VFO's own
/// plan card.
fn plan_levels_id(vfo: VfoId) -> egui::Id {
    egui::Id::new(("plan_levels", vfo))
}

/// A plan timed on a pool, and its terminals' levels: worked out every two
/// seconds of signal or 50 plan frames, kept between paints.
#[derive(Clone, Default)]
struct TimedPlan {
    stamp: (u64, u64),
    timing: Option<decsat_engine::tdma::pool::PlanTiming>,
    levels: Vec<decsat_engine::tdma::pool::TerminalLevel>,
}

/// A timing to show: the lead stands out from every other one.
fn sure(t: &decsat_engine::tdma::pool::PlanTiming) -> bool {
    t.corr >= 0.3 && t.corr >= t.next_corr + 0.08
}

/// `plan` (from VFO `vfo`, its frequencies `offset_hz` off) timed on the
/// pool `p`, the last answer followed — or as `given` (the VFO's own) —
/// and its terminals' levels, also left for the outbound's own plan card.
fn plan_timing(
    ui: &mut Ui,
    p: &decsat_engine::tdma::pool::PoolView,
    plan: &decsat_ts::newtec::PlanView,
    offset_hz: f64,
    vfo: VfoId,
    rf_center: f64,
    given: Option<decsat_engine::tdma::pool::PlanTiming>,
) -> TimedPlan {
    use decsat_engine::tdma::pool::{align_plan, terminal_levels};
    let id = egui::Id::new(("plan_timing", vfo, rf_center.to_bits()));
    let stamp = (plan.frames / 50, (p.now_s / 2.0) as u64);
    let cached: Option<TimedPlan> = ui.data(|d| d.get_temp(id));
    if let Some(c) = &cached
        && c.stamp == stamp
    {
        return c.clone();
    }
    let prior = cached.and_then(|c| c.timing);
    let timing = given.or_else(|| align_plan(p, plan, offset_hz, prior.as_ref()));
    let levels = timing
        .filter(sure)
        .map(|t| terminal_levels(p, plan, &t, offset_hz))
        .unwrap_or_default();
    let t = TimedPlan {
        stamp,
        timing,
        levels,
    };
    ui.data_mut(|d| {
        d.insert_temp(id, t.clone());
        d.insert_temp(plan_levels_id(vfo), t.levels.clone());
    });
    t
}

/// How far ahead the plan comes, in words.
fn lead_line(
    ui: &mut Ui,
    t: &decsat_engine::tdma::pool::PlanTiming,
    clock: &decsat_ts::newtec::PlanClock,
) {
    let frames = t.lead_frames();
    ui.colored_label(
        Color32::from_rgb(110, 220, 110),
        format!(
            "Timed: the plan is sent {} frames ahead — each frame's arrives {:.1} ms ({:.2} \
             frames) before its first slot is heard here (fit {:.2}; any other lead {:.2} or \
             less)",
            frames.ceil(),
            t.lead_s * 1e3,
            frames,
            t.corr,
            t.next_corr
        ),
    )
    .on_hover_text(format!(
        "Each plan frame placed by its arrival line (arrivals ±{:.1} ms about it), every \
         lead that puts its slots on this pool's slot grid (from the guard times) tried from \
         {} to {} frames, each scored by how well where the plan puts a burst matches this \
         pool's level, slot by slot and bin by bin, over {} frames. Both VFOs time the \
         signal by the receiver's own sample clock. The plan for a frame arrives during the \
         frame {} before it: the terminals' time to hear it, and the bursts' trip up to the \
         satellite and back down here",
        clock.jitter_s * 1e3,
        -2,
        24,
        t.frames,
        frames.ceil()
    ));
}

/// A terminal's level as a table cell: its heard bursts' median C/N, with
/// how many of its planned bursts were heard on the hover.
fn level_cell(ui: &mut Ui, level: Option<&decsat_engine::tdma::pool::TerminalLevel>) {
    match level {
        Some(l) => {
            let text = match l.cn_db {
                Some(cn) => format!("{cn:.1} dB"),
                None => "not heard".into(),
            };
            let quiet = l.heard * 10 < l.bursts * 9;
            let mut r = RichText::new(text).small();
            if quiet {
                r = r.color(Color32::from_rgb(230, 170, 90));
            }
            ui.label(r).on_hover_text(format!(
                "C/N in its bursts' band (the middle 80 %) and slots, the median of those \
                 heard: {} of its {} planned bursts the pool has measured came in at 0 dB or \
                 more{}",
                l.heard,
                l.bursts,
                l.last_cn_db
                    .map_or(String::new(), |c| format!("; the latest {c:.1} dB"))
            ));
        }
        None => {
            ui.label(RichText::new("–").small().weak());
        }
    }
}

/// The plan's terminals as the pool hears them: level, how many of their
/// bursts came, how often they send.
fn heard_table(
    ui: &mut Ui,
    plan: &decsat_ts::newtec::PlanView,
    levels: &[decsat_engine::tdma::pool::TerminalLevel],
) {
    egui::CollapsingHeader::new(
        RichText::new(format!("Terminals heard ({})", levels.len()))
            .small()
            .strong(),
    )
    .id_salt("pool_terminals")
    .default_open(true)
    .show(ui, |ui| {
        egui::Grid::new("pool_terminal_rows")
            .num_columns(5)
            .striped(true)
            .show(ui, |ui| {
                for h in ["terminal", "C/N", "heard", "bursts/s", "mostly"] {
                    ui.label(RichText::new(h).small().weak());
                }
                ui.end_row();
                for t in &plan.terminals {
                    let Some(l) = levels.iter().find(|l| l.id == t.id) else {
                        continue;
                    };
                    ui.label(
                        RichText::new(t.id.to_string())
                            .small()
                            .color(terminal_color(t.id)),
                    );
                    level_cell(ui, Some(l));
                    ui.label(
                        RichText::new(format!(
                            "{:.0} %",
                            100.0 * f64::from(l.heard) / f64::from(l.bursts.max(1))
                        ))
                        .small(),
                    );
                    ui.label(RichText::new(format!("{:.1}", t.per_s)).small());
                    ui.label(
                        RichText::new(format!(
                            "{} × {}",
                            t.slots,
                            t.width_hz
                                .map_or("?".into(), |w| format!("{:.0} kHz", w / 1e3))
                        ))
                        .small(),
                    );
                    ui.end_row();
                }
            });
    });
}

/// Frames of the pool shown in its waterfall.
const WATERFALL_FRAMES: f64 = 3.0;

/// The first of the fine rows the pool's waterfall shows (and its burst
/// lanes, on the same time axis): the latest [`WATERFALL_FRAMES`] frames,
/// timed from a frame's start.
#[allow(clippy::type_complexity)]
fn waterfall_first(
    p: &decsat_engine::tdma::pool::PoolView,
    timed: Option<(
        &decsat_ts::newtec::PlanView,
        &decsat_ts::newtec::PlanClock,
        &decsat_engine::tdma::pool::PlanTiming,
        f64,
    )>,
) -> usize {
    let rows = &*p.fine;
    let Some(&last) = rows.t_s.last() else {
        return 0;
    };
    let window = WATERFALL_FRAMES * p.frame_s.unwrap_or(0.04);
    let mut from = last + rows.dur_s - window;
    if let Some((plan, clock, t, _)) = timed
        && let Some(f) = plan.recent.last()
    {
        let s0 = t.frame_start(clock, f.counter);
        from = s0 + ((from - s0) / t.frame_s).ceil() * t.frame_s - rows.dur_s / 2.0;
    }
    rows.t_s.partition_point(|&t| t < from)
}

/// The fine waterfall's texture, kept until the pool's rows change.
#[derive(Clone)]
struct FineTexture {
    key: (usize, usize),
    tex: egui::TextureHandle,
}

/// The pool's own waterfall: its latest FFTs (about a millisecond each,
/// fine enough to show the slots and their guard times), the newest at the
/// bottom, across the VFO's band. With a timed plan, each planned burst is
/// a box in its terminal's colour over the rows its slots land on, its
/// terminal written in, and each frame's start is marked with its counter.
/// With the bursts demodulated (`bursts`), a box is its code's band at its
/// symbol rate on the terminal's own carrier.
#[allow(clippy::type_complexity)]
fn pool_waterfall(
    ui: &mut Ui,
    p: &decsat_engine::tdma::pool::PoolView,
    timed: Option<(
        &decsat_ts::newtec::PlanView,
        &decsat_ts::newtec::PlanClock,
        &decsat_engine::tdma::pool::PlanTiming,
        f64,
    )>,
    bursts: Option<&decsat_engine::tdma::pool_bursts::BurstsView>,
    freq: &dyn Fn(f64) -> String,
) {
    let rows = &*p.fine;
    if rows.is_empty() || rows.bins == 0 {
        return;
    }
    let t_end = rows.t_s[rows.len() - 1] + rows.dur_s;
    let first = waterfall_first(p, timed);
    let n = rows.len() - first;
    if n < 2 {
        return;
    }
    // The texture: a pixel a bin and a row, oldest row at the top.
    let key = egui::Id::new("pool_fine_texture");
    let want = (std::sync::Arc::as_ptr(&p.fine) as usize, first);
    let cached: Option<FineTexture> = ui.data(|d| d.get_temp(key));
    let tex = match cached {
        Some(c) if c.key == want => c.tex,
        _ => {
            let palette = crate::waterfall::palette();
            let pixels = rows.levels[first * rows.bins..]
                .iter()
                .map(|v| palette[((v / 25.0).clamp(0.0, 1.0) * 255.0) as usize])
                .collect();
            let img = egui::ColorImage::new([rows.bins, n], pixels);
            let tex = ui
                .ctx()
                .load_texture("pool_fine", img, egui::TextureOptions::LINEAR);
            ui.data_mut(|d| {
                d.insert_temp(
                    key,
                    FineTexture {
                        key: want,
                        tex: tex.clone(),
                    },
                )
            });
            tex
        }
    };
    let (rect, resp) = ui.allocate_exact_size(
        vec2(ui.available_width() - RIGHT_PAD, 200.0),
        Sense::hover(),
    );
    let painter = ui.painter_at(rect);
    painter.image(
        tex.id(),
        rect,
        egui::Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
        Color32::WHITE,
    );
    let (lo_hz, hi_hz) = (
        rows.start_hz - rows.bin_hz / 2.0,
        rows.start_hz + (rows.bins as f64 - 0.5) * rows.bin_hz,
    );
    let t_top = rows.t_s[first];
    let x_of = |hz: f64| rect.left() + rect.width() * (((hz - lo_hz) / (hi_hz - lo_hz)) as f32);
    let y_of = |t: f64| rect.top() + rect.height() * (((t - t_top) / (t_end - t_top)) as f32);
    let pointer = resp.hover_pos();
    let mut hover = None;
    if let Some((plan, clock, t, offset)) = timed {
        // The newest frames are still to come: their plans arrive ahead.
        for f in plan.recent.iter().rev().take(24) {
            let start = t.frame_start(clock, f.counter);
            if start > t_end || start + t.frame_s < t_top {
                continue;
            }
            if start >= t_top - rows.dur_s {
                let y = y_of(start.max(t_top));
                painter.hline(rect.x_range(), y, (1.0, Color32::from_white_alpha(90)));
                painter.text(
                    pos2(rect.left() + 2.0, y + 1.0),
                    egui::Align2::LEFT_TOP,
                    format!("frame {}", f.counter),
                    egui::FontId::proportional(9.0),
                    Color32::from_white_alpha(170),
                );
            }
            for b in &f.bursts {
                let Some(((a, c), heard)) = burst_edges(plan, b, bursts) else {
                    continue;
                };
                let t0 = start + f64::from(b.slot) * t.slot_s;
                let t1 = t0 + f64::from(b.slots()) * t.slot_s;
                if t1 < t_top || t0 > t_end {
                    continue;
                }
                let r = egui::Rect::from_min_max(
                    pos2(x_of(a + offset), y_of(t0.max(t_top))),
                    pos2(x_of(c + offset), y_of(t1.min(t_end))),
                )
                .shrink(1.0);
                let col = terminal_color(b.terminal);
                painter.rect_stroke(r, CornerRadius::ZERO, (1.5, col), egui::StrokeKind::Inside);
                if r.width() > 18.0 && r.height() > 9.0 {
                    painter.text(
                        r.center(),
                        egui::Align2::CENTER_CENTER,
                        b.terminal.to_string(),
                        egui::FontId::proportional(9.0),
                        col,
                    );
                }
                if pointer.is_some_and(|q| r.contains(q)) {
                    let mut cn = fine_cn(rows, t0, t1, a + offset, c + offset)
                        .map_or(String::new(), |cn| format!(" · C/N {cn:.1} dB"));
                    if let Some(h) = heard {
                        cn.push_str(&format!(
                            " · its bursts lately: MER {:.1} dB, {:+.2} kHz off its plan \
                             frequency",
                            h.mer_db,
                            h.freq_hz / 1e3
                        ));
                    }
                    hover = Some(format!(
                        "terminal {} · frame {} · slot {}{} · {:.1} kHz wide at {} (code \
                         {:04X}h){cn}",
                        b.terminal,
                        f.counter,
                        b.slot,
                        if b.slots() > 1 {
                            format!("–{}", b.slot + b.slots() - 1)
                        } else {
                            String::new()
                        },
                        (c - a) / 1e3,
                        freq((a + c) / 2.0 + offset),
                        b.code
                    ));
                }
            }
        }
    }
    resp.on_hover_text(hover.unwrap_or_else(|| {
        format!(
            "The pool's latest {:.0} ms, an FFT ({:.2} ms) a row, newest at the bottom; across, \
             the VFO's band ({:.0} kHz), 0–25 dB over the floor. {}",
            (t_end - t_top) * 1e3,
            rows.dur_s * 1e3,
            (hi_hz - lo_hz) / 1e3,
            if timed.is_some() {
                "Boxes: the burst plan's bursts where it puts them, in each terminal's colour"
            } else {
                "An outbound's burst plan, once timed on the pool, is drawn over it"
            }
        )
    }));
}

/// A burst's C/N in the fine rows, dB: the FFTs wholly inside `t0..t1`
/// (a tenth of a slot off each end) over the middle 80 % of `lo..hi`.
fn fine_cn(
    rows: &decsat_engine::tdma::pool::SpectrumRows,
    t0: f64,
    t1: f64,
    lo: f64,
    hi: f64,
) -> Option<f32> {
    let edge = (hi - lo) * 0.1;
    let bins = rows.bins_in(lo + edge, hi - edge);
    let (mut sum, mut n) = (0f64, 0usize);
    for (i, &t) in rows.t_s.iter().enumerate() {
        if t >= t0 + 0.0005 && t + rows.dur_s <= t1 - 0.0005 {
            for &v in &rows.row(i)[bins.clone()] {
                sum += 10f64.powf(f64::from(v) / 10.0);
                n += 1;
            }
        }
    }
    (n > 0).then(|| (10.0 * (sum / n as f64 - 1.0).max(1e-3).log10()) as f32)
}

/// A planned burst's edges, Hz from the plan's zero, and its terminal as
/// demodulated: once heard, that terminal's carrier and the code's band at
/// its symbol rate; else the plan's learned extents.
#[allow(clippy::type_complexity)]
fn burst_edges<'a>(
    plan: &decsat_ts::newtec::PlanView,
    b: &decsat_ts::newtec::PlanBurst,
    bursts: Option<&'a decsat_engine::tdma::pool_bursts::BurstsView>,
) -> Option<(
    (f64, f64),
    Option<&'a decsat_engine::tdma::pool_bursts::TerminalBursts>,
)> {
    let heard = bursts.and_then(|v| {
        v.terminals
            .iter()
            .find(|x| x.id == b.terminal && x.demodulated > 0)
    });
    // Rust note: `?` on an `Option` returns `None` from the function when
    // there is nothing — here, a code with neither a rate nor a width.
    let edges = match (heard, decsat_ts::newtec::code_rate(b.code)) {
        (Some(h), Some(r)) => {
            let half = r.symbol_rate_hz * 1.05 / 2.0;
            let c = b.freq_hz() + h.freq_hz;
            (c - half, c + half)
        }
        _ => plan.edges(b)?,
    };
    Some((edges, heard))
}

/// A burst in the burst lanes: its start and end (the receiver's source
/// clock, s), its column, its colour, filled (heard) or an outline
/// (planned, nothing there), and what its hover says.
#[derive(Clone)]
struct LaneBar {
    t0: f64,
    t1: f64,
    col: usize,
    color: Color32,
    heard: bool,
    tip: String,
}

/// A column of the burst lanes: its edges, Hz from the VFO's centre, and
/// its hover.
#[derive(Clone)]
struct LaneColumn {
    lo_hz: f64,
    hi_hz: f64,
    label: String,
}

/// The burst lanes, kept until the pool's fine rows (or the plan, or its
/// timing) change: the columns, the bursts, and the frames' starts.
#[derive(Clone)]
struct BurstLanes {
    key: (usize, usize, u64),
    cols: Vec<LaneColumn>,
    bars: Vec<LaneBar>,
    frames: Vec<f64>,
}

/// Columns a band of the plan's bursts is split into at most: bursts at
/// once in it take a column each.
const BAND_COLUMNS: usize = 4;

/// `c` darkened to `k` (0..1) of itself.
fn dim(c: Color32, k: f32) -> Color32 {
    Color32::from_rgb(
        (c.r() as f32 * k) as u8,
        (c.g() as f32 * k) as u8,
        (c.b() as f32 * k) as u8,
    )
}

/// The burst lanes from a timed plan: its bursts from `t_top` to the fine
/// rows' end, a column a band its bursts use (overlapping bursts' frequencies
/// joined), split side by side for bursts at once in it; each burst in its
/// terminal's colour, as bright as its C/N in the fine rows, an outline
/// where nothing came.
#[allow(clippy::too_many_arguments)]
fn plan_lanes(
    rows: &decsat_engine::tdma::pool::SpectrumRows,
    t_top: f64,
    plan: &decsat_ts::newtec::PlanView,
    clock: &decsat_ts::newtec::PlanClock,
    t: &decsat_engine::tdma::pool::PlanTiming,
    offset: f64,
    bursts: Option<&decsat_engine::tdma::pool_bursts::BurstsView>,
    freq: &dyn Fn(f64) -> String,
    key: (usize, usize, u64),
) -> BurstLanes {
    let t_end = rows.t_s[rows.len() - 1] + rows.dur_s;
    // (start, end, low edge, high edge, burst, frame, the terminal heard),
    // edges Hz from the VFO's centre.
    let mut found = Vec::new();
    let mut frames = Vec::new();
    for f in plan.recent.iter().rev().take(24) {
        let start = t.frame_start(clock, f.counter);
        if start > t_end || start + t.frame_s < t_top {
            continue;
        }
        if start >= t_top {
            frames.push(start);
        }
        for b in &f.bursts {
            let Some(((a, c), heard)) = burst_edges(plan, b, bursts) else {
                continue;
            };
            let t0 = start + f64::from(b.slot) * t.slot_s;
            let t1 = t0 + f64::from(b.slots()) * t.slot_s;
            if t1 > t_top && t0 < t_end {
                found.push((t0, t1, a + offset, c + offset, b, f.counter, heard));
            }
        }
    }
    // The bands: the bursts' frequencies, overlapping ones (by more than a
    // kHz: neighbours packed edge to edge stay apart) joined.
    found.sort_by(|x, y| x.2.total_cmp(&y.2));
    let mut bands: Vec<(f64, f64)> = Vec::new();
    for &(_, _, lo, hi, ..) in &found {
        match bands.last_mut() {
            Some(b) if lo < b.1 - 1e3 => b.1 = b.1.max(hi),
            _ => bands.push((lo, hi)),
        }
    }
    // Each band's bursts in time order, a column each: the first free.
    found.sort_by(|x, y| x.0.total_cmp(&y.0).then(x.2.total_cmp(&y.2)));
    let mut ends: Vec<Vec<f64>> = vec![Vec::new(); bands.len()];
    let mut placed = Vec::with_capacity(found.len());
    for (k, &(t0, t1, lo, hi, ..)) in found.iter().enumerate() {
        let centre = (lo + hi) / 2.0;
        let band = bands
            .iter()
            .position(|b| centre <= b.1)
            .unwrap_or(bands.len() - 1);
        let e = &mut ends[band];
        let sub = match e.iter().position(|&end| end <= t0 + 1e-5) {
            Some(s) => s,
            None if e.len() < BAND_COLUMNS => {
                e.push(f64::MIN);
                e.len() - 1
            }
            // Full: over the one that ends first.
            None => (0..e.len())
                .min_by(|&a, &b| e[a].total_cmp(&e[b]))
                .unwrap_or(0),
        };
        e[sub] = e[sub].max(t1);
        placed.push((k, band, sub));
    }
    let base: Vec<usize> = ends
        .iter()
        .scan(0, |acc, e| {
            let at = *acc;
            *acc += e.len();
            Some(at)
        })
        .collect();
    let mut cols = Vec::new();
    for (b, e) in bands.iter().zip(&ends) {
        let w = (b.1 - b.0) / e.len() as f64;
        for s in 0..e.len() {
            cols.push(LaneColumn {
                lo_hz: b.0 + s as f64 * w,
                hi_hz: b.0 + (s + 1) as f64 * w,
                label: format!(
                    "{} – {} ({:.0} kHz){}",
                    freq(b.0),
                    freq(b.1),
                    (b.1 - b.0) / 1e3,
                    if e.len() > 1 {
                        format!(
                            " · column {} of {}: bursts at once take a column each",
                            s + 1,
                            e.len()
                        )
                    } else {
                        String::new()
                    }
                ),
            });
        }
    }
    let bars = placed
        .into_iter()
        .map(|(k, band, sub)| {
            let (t0, t1, lo, hi, b, counter, heard) = found[k];
            let cn = fine_cn(rows, t0, t1, lo, hi);
            // No FFT wholly inside it yet (just begun, or cut off at the
            // top): shown as heard, half bright.
            let lit = cn.is_none_or(|v| v >= 3.0);
            let k = cn.map_or(0.6, |v| 0.45 + 0.55 * ((v - 3.0) / 17.0).clamp(0.0, 1.0));
            let mut tip = format!(
                "terminal {} · frame {counter} · slot {}{} · {:.1} kHz at {}",
                b.terminal,
                b.slot,
                if b.slots() > 1 {
                    format!("–{}", b.slot + b.slots() - 1)
                } else {
                    String::new()
                },
                (hi - lo) / 1e3,
                freq((lo + hi) / 2.0)
            );
            if let Some(v) = cn {
                tip.push_str(&format!(" · C/N {v:.1} dB"));
            }
            if !lit {
                tip.push_str(" · nothing there: given in the plan, not sent");
            } else if let Some(h) = heard {
                tip.push_str(&format!(" · its bursts lately: MER {:.1} dB", h.mer_db));
            }
            LaneBar {
                t0,
                t1,
                col: base[band] + sub,
                color: dim(terminal_color(b.terminal), k),
                heard: lit,
                tip,
            }
        })
        .collect();
    BurstLanes {
        key,
        cols,
        bars,
        frames,
    }
}

/// The burst lanes from the pool's own ([`SpectrumRows::lanes`]), in a
/// colour a lane, as bright as each burst is strong against the lane's
/// others; the frames' starts from `t_top` on, from the pool's grid.
///
/// [`SpectrumRows::lanes`]: decsat_engine::tdma::pool::SpectrumRows::lanes
fn pool_lanes(
    p: &decsat_engine::tdma::pool::PoolView,
    t_top: f64,
    freq: &dyn Fn(f64) -> String,
    key: (usize, usize, u64),
) -> BurstLanes {
    let rows = &*p.fine;
    let t_end = rows.t_s[rows.len() - 1] + rows.dur_s;
    let mut cols = Vec::new();
    let mut bars = Vec::new();
    for (i, l) in p.lanes.iter().enumerate() {
        let label = format!(
            "{} – {} ({:.0} kHz)",
            freq(l.lo_hz),
            freq(l.hi_hz),
            (l.hi_hz - l.lo_hz) / 1e3
        );
        let (lo, hi) = l.bursts.iter().fold((f32::MAX, f32::MIN), |(a, b), x| {
            (a.min(x.level_db), b.max(x.level_db))
        });
        for b in &l.bursts {
            let k = 0.45 + 0.55 * ((b.level_db - lo) / (hi - lo).max(1.0)).clamp(0.0, 1.0);
            bars.push(LaneBar {
                t0: b.t0_s,
                t1: b.t1_s,
                col: i,
                color: dim(channel_color(i), k),
                heard: true,
                tip: format!(
                    "{label} · {:.2} ms · {:.1} dB over the floor",
                    (b.t1_s - b.t0_s) * 1e3,
                    b.level_db
                ),
            });
        }
        cols.push(LaneColumn {
            lo_hz: l.lo_hz,
            hi_hz: l.hi_hz,
            label,
        });
    }
    let mut frames = Vec::new();
    if let Some(g) = p.grid {
        let mut s = g.start_s + ((t_top - g.start_s) / g.frame_s).ceil() * g.frame_s;
        while s <= t_end {
            frames.push(s);
            s += g.frame_s;
        }
    }
    BurstLanes {
        key,
        cols,
        bars,
        frames,
    }
}

/// The pool's last quarter second as burst lanes, like the TDMA decoder's
/// burst map stood on end: a column a band the timed plan's bursts use
/// (`timed`) — else a lane of the pool's own — under its frequencies in
/// the pool's waterfall, and a box a burst down it, newest at the bottom.
#[allow(clippy::type_complexity)]
fn pool_burst_lanes(
    ui: &mut Ui,
    p: &decsat_engine::tdma::pool::PoolView,
    timed: Option<(
        &decsat_ts::newtec::PlanView,
        &decsat_ts::newtec::PlanClock,
        &decsat_engine::tdma::pool::PlanTiming,
        f64,
    )>,
    bursts: Option<&decsat_engine::tdma::pool_bursts::BurstsView>,
    freq: &dyn Fn(f64) -> String,
    id: VfoId,
) {
    // As tall as the pool's waterfall, over the same frames.
    const H: f32 = 200.0;
    let rows = &*p.fine;
    let first = waterfall_first(p, timed);
    if rows.len() < first + 2 {
        return;
    }
    let t_top = rows.t_s[first];
    // Rust note: `Arc::as_ptr` is the shared value's address — a new one
    // each time the engine takes new rows, so it keys the cache.
    let fine = std::sync::Arc::as_ptr(&p.fine) as usize;
    let key = match timed {
        Some((plan, _, t, offset)) => (
            fine,
            std::sync::Arc::as_ptr(&plan.recent) as usize,
            t.lead_s.to_bits() ^ offset.to_bits(),
        ),
        None => (fine, std::sync::Arc::as_ptr(&p.lanes) as usize, 0),
    };
    let cache = egui::Id::new(("pool_burst_lanes", id));
    let lanes = match ui.data(|d| d.get_temp::<BurstLanes>(cache)) {
        Some(l) if l.key == key => l,
        _ => {
            let l = match timed {
                Some((plan, clock, t, offset)) => {
                    plan_lanes(rows, t_top, plan, clock, t, offset, bursts, freq, key)
                }
                None => pool_lanes(p, t_top, freq, key),
            };
            ui.data_mut(|d| d.insert_temp(cache, l.clone()));
            l
        }
    };
    if lanes.cols.is_empty() {
        ui.label(RichText::new("burst lanes: no bursts in the last quarter second").weak());
        return;
    }
    let (rect, resp) =
        ui.allocate_exact_size(vec2(ui.available_width() - RIGHT_PAD, H), Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, CornerRadius::same(2), Color32::from_gray(18));
    // Across, the fine rows' band, as the pool's waterfall above has it;
    // down, their time.
    let (lo_hz, hi_hz) = (
        rows.start_hz - rows.bin_hz / 2.0,
        rows.start_hz + (rows.bins as f64 - 0.5) * rows.bin_hz,
    );
    let x_of = |hz: f64| rect.left() + rect.width() * (((hz - lo_hz) / (hi_hz - lo_hz)) as f32);
    let t_end = rows.t_s[rows.len() - 1] + rows.dur_s;
    let span = (t_end - t_top).max(1e-3);
    let y_of = |t: f64| rect.top() + rect.height() * (((t - t_top) / span) as f32);
    // A column's edges on screen, a pixel in from each side.
    let edges = |c: &LaneColumn| {
        let (a, b) = (x_of(c.lo_hz) + 1.0, x_of(c.hi_hz) - 1.0);
        (a, b.max(a + 1.0))
    };
    for c in &lanes.cols {
        let (a, b) = edges(c);
        painter.rect_filled(
            egui::Rect::from_min_max(pos2(a, rect.top()), pos2(b, rect.bottom())),
            CornerRadius::ZERO,
            Color32::from_white_alpha(6),
        );
    }
    for &f in &lanes.frames {
        painter.hline(
            rect.x_range(),
            y_of(f),
            (1.0, Color32::from_white_alpha(45)),
        );
    }
    let pointer = resp.hover_pos();
    let mut tip = None;
    for b in &lanes.bars {
        if b.t1 < t_top || b.t0 > t_end {
            continue;
        }
        let Some(c) = lanes.cols.get(b.col) else {
            continue;
        };
        let (x0, x1) = edges(c);
        // A pixel off the end: bursts back to back stay apart.
        let y0 = y_of(b.t0.max(t_top));
        let y1 = (y_of(b.t1.min(t_end)) - 1.0).max(y0 + 1.0);
        let r = egui::Rect::from_min_max(pos2(x0, y0), pos2(x1, y1));
        if b.heard {
            painter.rect_filled(r, CornerRadius::ZERO, b.color);
        } else {
            painter.rect_stroke(
                r,
                CornerRadius::ZERO,
                (1.0, b.color),
                egui::StrokeKind::Inside,
            );
        }
        if pointer.is_some_and(|q| r.contains(q)) {
            tip = Some(b.tip.clone());
        }
    }
    // A 10 ms scale bar, upright, at the bottom right, on a dark patch:
    // a column may run under it.
    let x = rect.right() - 5.0;
    let y1 = rect.bottom() - 4.0;
    let y0 = y1 - (0.01 / span) as f32 * rect.height();
    let font = egui::FontId::proportional(10.0);
    let label = painter.layout_no_wrap("10 ms".into(), font, Color32::from_gray(160));
    let at = pos2(x - 4.0 - label.size().x, (y0 + y1 - label.size().y) / 2.0);
    painter.rect_filled(
        egui::Rect::from_min_max(pos2(at.x - 3.0, y0 - 2.0), pos2(x + 3.0, y1 + 2.0)),
        CornerRadius::same(2),
        Color32::from_black_alpha(200),
    );
    painter.line_segment([pos2(x, y0), pos2(x, y1)], (1.0, Color32::from_gray(160)));
    painter.galley(at, label, Color32::from_gray(160));
    let about = format!(
        "The pool's last {:.0} ms, newest at the bottom; across, the VFO's band as in the \
         waterfall above. {}",
        span * 1e3,
        if timed.is_some() {
            "A column a band the burst plan's bursts use (bursts at once in a band take a \
             column each), a box a burst in its terminal's colour, brighter for a higher C/N; \
             an outline where the plan gives a burst but nothing came (C/N under 3 dB). \
             Lines: the plan's frame starts."
        } else {
            "A column a lane — bins that burst on and off together in the pool's latest FFTs \
             — a box a burst, brighter for stronger. Bursts back to back are cut where the \
             FFT straddling their guard dips; a guard too short for that runs them into one \
             box. Lines: the grid's frame starts. Once an outbound's burst plan is timed on \
             the pool, the columns follow its bursts."
        }
    );
    let col = pointer.and_then(|q| {
        lanes.cols.iter().find(|c| {
            let (a, b) = edges(c);
            (a..=b).contains(&q.x)
        })
    });
    resp.on_hover_text(match (tip, col) {
        (Some(t), _) => t,
        (None, Some(c)) => format!("{}\n\n{about}", c.label),
        (None, None) => about,
    });
}

/// A 10 ms scale bar at the bottom right of a strip `window_s` wide.
fn scale_bar(painter: &egui::Painter, rect: egui::Rect, window_s: f64) {
    let y = rect.bottom() - 6.0;
    let x1 = rect.right() - 6.0;
    let x0 = x1 - (0.01 / window_s) as f32 * rect.width();
    painter.line_segment([pos2(x0, y), pos2(x1, y)], (1.0, Color32::from_gray(160)));
    painter.text(
        pos2(x0 - 4.0, y),
        egui::Align2::RIGHT_CENTER,
        "10 ms",
        egui::FontId::proportional(10.0),
        Color32::from_gray(160),
    );
}

/// A carrier's colour in the burst map and its header.
fn channel_color(i: usize) -> Color32 {
    const C: [Color32; 6] = [
        Color32::from_rgb(110, 200, 255),
        Color32::from_rgb(255, 180, 90),
        Color32::from_rgb(140, 230, 130),
        Color32::from_rgb(230, 130, 220),
        Color32::from_rgb(240, 230, 110),
        Color32::from_rgb(150, 160, 255),
    ];
    C[i % C.len()]
}

/// Bursts over the last quarter second, a row a carrier, newest at the
/// right; brighter for stronger bursts, idle fill dimmed.
fn burst_map(ui: &mut Ui, t: &decsat_engine::TdmaView) {
    let rows = t.channels.len().max(1);
    let w = ui.available_width().min(320.0);
    let row_h = 16.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(w, row_h * rows as f32 + 14.0), Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, CornerRadius::same(2), Color32::from_gray(18));
    let x_of = |s: f64| rect.left() + ((s - (t.now_s - BURST_MAP_S)) / BURST_MAP_S) as f32 * w;
    // Each carrier's levels, for the brightness.
    let mut lo = vec![f32::MAX; rows];
    let mut hi = vec![f32::MIN; rows];
    for m in &t.marks {
        if m.channel < rows {
            lo[m.channel] = lo[m.channel].min(m.power_db);
            hi[m.channel] = hi[m.channel].max(m.power_db);
        }
    }
    for m in t
        .marks
        .iter()
        .filter(|m| m.t_s + m.dur_s > t.now_s - BURST_MAP_S)
    {
        let r = m.channel.min(rows - 1);
        let top = rect.top() + r as f32 * row_h + 2.0;
        let x0 = x_of(m.t_s).max(rect.left());
        let x1 = x_of(m.t_s + m.dur_s).max(x0 + 1.0);
        let span = (hi[r] - lo[r]).max(1.0);
        let level = 0.45 + 0.55 * ((m.power_db - lo[r]) / span).clamp(0.0, 1.0);
        let k = if m.idle { level * 0.35 } else { level };
        painter.rect_filled(
            egui::Rect::from_min_max(pos2(x0, top), pos2(x1, top + row_h - 4.0)),
            CornerRadius::ZERO,
            dim(channel_color(r), k),
        );
    }
    scale_bar(&painter, rect, BURST_MAP_S);
    resp.on_hover_text(
        "The last quarter second of bursts, a row a carrier (newest at the right). Brighter is \
         stronger; idle fill is dimmed. A frame's closing silence shows as a gap down a row.",
    );
}

/// A layout in a line the panel's width holds: the whole of it (live, a
/// slow return's, with 17 fixed fields) ran the panel off the side; it is
/// on hover.
fn layout_summary(l: &decsat_engine::tdma::layout::Layout) -> String {
    let d = l.describe();
    if d.chars().count() <= 70 {
        return d;
    }
    let mut parts = vec![format!("{} symbols", l.len)];
    if let Some(p) = &l.preamble {
        parts.push(format!("preamble {}–{}", p.start, p.end - 1));
    }
    if let Some(p) = &l.pilots {
        parts.push(format!("{} pilots every {}", p.block, p.period));
    }
    if !l.fields.is_empty() {
        parts.push(format!("{} fixed fields", l.fields.len()));
    }
    if let Some(p) = &l.postamble {
        parts.push(format!("postamble {}–{}", p.start, p.end - 1));
    }
    parts.push(format!("{} data symbols", l.data.len()));
    let mut s = parts.join(", ");
    if l.fill.is_some() {
        s += &format!("; {:.0} % idle", 100.0 * l.idle_share);
    }
    s
}

/// A TDMA channel's header fields: where each sits in the burst, its
/// latest values (newest first), how many it has taken and how often it
/// changes from one burst to the next.
fn tdma_header(ui: &mut Ui, c: &decsat_engine::TdmaChannelView, i: usize, id: VfoId) {
    egui::CollapsingHeader::new(format!("Header fields ({})", c.header.len()))
        .id_salt(("tdma_header", id, i))
        .default_open(true)
        .show(ui, |ui| {
            egui::Grid::new(("tdma_header_grid", id, i))
                .num_columns(5)
                .striped(true)
                .show(ui, |ui| {
                    for h in ["symbols", "latest", "before", "values", "changes"] {
                        ui.label(RichText::new(h).small().weak());
                    }
                    ui.end_row();
                    for f in &c.header {
                        ui.label(if f.from == f.to {
                            format!("{}", f.from)
                        } else {
                            format!("{}–{}", f.from, f.to)
                        });
                        let latest = f.history.first().map_or("–", |v| v.as_str());
                        // A field that has just changed shows bright.
                        let fresh = f.history.get(1).is_some_and(|b| b != latest);
                        let mut text = RichText::new(latest).monospace();
                        if fresh {
                            text = text.color(Color32::from_rgb(110, 220, 110));
                        }
                        ui.label(text);
                        ui.label(
                            RichText::new(
                                f.history
                                    .iter()
                                    .skip(1)
                                    .take(3)
                                    .cloned()
                                    .collect::<Vec<_>>()
                                    .join(" "),
                            )
                            .monospace()
                            .weak(),
                        );
                        let values = if f.distinct >= decsat_engine::tdma::HEADER_VALUES_KEPT {
                            format!("{}+", f.distinct)
                        } else {
                            f.distinct.to_string()
                        };
                        ui.label(format!("{values} · {:.0} % one", 100.0 * f.commonest_share))
                            .on_hover_text(
                                "Values seen, and the share of bursts that sent the commonest.",
                            );
                        ui.label(if f.bursts < 2 {
                            "–".to_string()
                        } else if f.change_share < 0.005 {
                            "never".to_string()
                        } else {
                            format!("{:.0} % of bursts", 100.0 * f.change_share)
                        });
                        ui.end_row();
                    }
                });
            ui.label(
                RichText::new(
                    "The short fields ahead of the payload that vary from burst to burst: \
                     those inside the preamble, and the short runs of data before the payload \
                     (which starts after the last fixed run of three symbols or more). Values \
                     are the symbols as numbered points (QPSK 0–3, counter-clockwise from the \
                     first quadrant, in the layout's own orientation): what the system means \
                     by them, and how its bits map, is not known. A field changing in every \
                     burst is a count or a time; one that never changes on a carrier but \
                     differs between carriers names the terminal. The recording's .csv has \
                     every burst's values.",
                )
                .small()
                .weak(),
            );
        });
}

fn tdma_channel(ui: &mut Ui, c: &decsat_engine::TdmaChannelView, i: usize, id: VfoId) {
    let ms = |sym: f64| sym / c.symbol_rate * 1e3;
    egui::Grid::new(("tdma_grid", id, i))
        .num_columns(2)
        .show(ui, |ui| {
            ui.label("Bursts");
            ui.label(format!(
                "{} · on {:.0} % of the time · {}",
                c.bursts,
                100.0 * c.duty,
                c.len_symbols.map_or("length ?".into(), |l| format!(
                    "{l} symbols ({:.3} ms)",
                    ms(l as f64)
                ))
            ));
            ui.end_row();
            ui.label("Signal");
            ui.label(format!(
                "MER {:.1} dB · {:.1} dB over the floor · α {:.2}",
                c.mer_db, c.snr_db, c.alpha
            ));
            ui.end_row();
            if c.idle_share > 0.005 {
                ui.label("Idle fill");
                ui.label(format!("{:.0} % of bursts", 100.0 * c.idle_share));
                ui.end_row();
            }
            ui.label("Layout");
            match &c.layout {
                Some(l) => ui.label(layout_summary(l)).on_hover_text(format!(
                    "{}\n\nRead from {} bursts of this length, lined up on each other: \
                     positions every burst sends the same are fixed (preamble, pilots, unique \
                     words, constant fields); the rest carry data. {} data symbols a burst = {} \
                     coded bits.",
                    l.describe(),
                    l.bursts,
                    l.data.len(),
                    l.data.len() * l.modulation.bits_per_symbol() as usize
                )),
                None => ui.label(RichText::new("gathering bursts…").weak()),
            };
            ui.end_row();
            ui.label("Code");
            let v = &c.code;
            match v.code {
                Some(code) => ui.colored_label(
                    Color32::from_rgb(110, 220, 110),
                    format!("{} · holds in {:.0} %", code.name(), 100.0 * v.fit),
                ),
                None if v.given_up => ui
                    .label(RichText::new("none: no rate-½ convolutional code up to K = 10").weak()),
                None if c.layout.is_none() => {
                    ui.label(RichText::new("waits for the layout").weak())
                }
                None => ui.label(
                    RichText::new(format!("looking… ({} bits, {} looks)", v.bits, v.looks)).weak(),
                ),
            }
            .on_hover_text(
                "A rate-½ convolutional code in the bursts' data symbols (phase fixed by the \
                 layout's known symbols): found from the parity check its coded bits satisfy, \
                 each burst on its own.",
            );
            ui.end_row();
            if let Some(g) = &c.grid {
                ui.label("Slots");
                ui.label(format!(
                    "{:.2} symbols ({:.4} ms) · guard {:.1} · {:.0} % used · ranged ±{:.2} symbols",
                    g.period,
                    ms(g.period),
                    g.guard,
                    100.0 * g.occupancy,
                    g.spread
                ));
                ui.end_row();
                if let Some(f) = &g.frame {
                    ui.label("Frame");
                    ui.label(format!(
                        "{:.3} ms · {:.2} slots + a {:.3} ms silence",
                        ms(f.period),
                        f.slots(g.period),
                        ms(f.silence)
                    ));
                    ui.end_row();
                }
            }
        });
    if !c.header.is_empty() {
        tdma_header(ui, c, i, id);
    }
    if !c.terminals.is_empty() {
        egui::CollapsingHeader::new(format!("Terminals ({})", c.terminals.len()))
            .id_salt(("tdma_terms", id, i))
            .show(ui, |ui| {
                egui::Grid::new(("tdma_terms_grid", id, i))
                    .num_columns(6)
                    .striped(true)
                    .show(ui, |ui| {
                        for h in ["field", "bursts", "idle", "power", "carrier", "in slot"] {
                            ui.label(RichText::new(h).small().weak());
                        }
                        ui.end_row();
                        for t in c.terminals.iter().take(24) {
                            ui.label(RichText::new(t.id.as_deref().unwrap_or("–")).monospace());
                            ui.label(t.bursts.to_string());
                            ui.label(format!(
                                "{:.0} %",
                                100.0 * t.idle as f64 / t.bursts.max(1) as f64
                            ));
                            ui.label(format!("{:+.1} dB", t.power_db));
                            ui.label(format!("{:+.0} Hz", t.freq_hz - c.center_hz));
                            ui.label(format!("{:+.2}", t.offset));
                            ui.end_row();
                        }
                    });
                ui.label(
                    RichText::new(
                        "When the bursts' preamble holds a short field that varies (live: \
                         a handful of values, each at its own power), terminals are told \
                         apart by it — the field's symbols as numbered points. Without one, \
                         by power, carrier offset and where in its slot each sends; \
                         terminals locked to the hub share a carrier offset, and two at the \
                         same power and timing look like one.",
                    )
                    .small()
                    .weak(),
                );
            });
    }
}
