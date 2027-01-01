// made for the narrow Inmarsat forward bearer (F80T1Q-1B / -4B) by Sinager
//! The side-panel card for the Inmarsat BGAN narrow forward-link decoder
//! (F80T1Q4B, QPSK). Shows what `NarrowView` carries and lets the user save
//! the decoded broadcast PDUs. The QPSK constellation is drawn by the panel's
//! generic constellation widget, fed from `st.scatter` in the engine (see the
//! BganNarrow publish arm in vfo.rs), exactly as the wide bearer does.

use decsat_engine::bgan::session_narrow::NarrowView;
use eframe::egui::{self, Color32, RichText, Ui};

pub fn show(ui: &mut Ui, v: &NarrowView, id: u32) {
    let good = Color32::from_rgb(110, 220, 110);
    let wait = Color32::from_rgb(240, 200, 80);
    let bad = Color32::from_rgb(240, 110, 110);

    ui.add_space(6.0);
    ui.label(RichText::new("Inmarsat BGAN narrow forward (F80T1Q · QPSK)").strong())
        .on_hover_text(
            "33.6 kBd QPSK signalling bearer (ETSI TS 102 744, Family SL). Turbo FEC per \
             block, then CRC-valid Bearer Control PDUs (the broadcast ones carry the \
             BulletinBoard).",
        );

    // When the ETSI Annex C tables are missing the session says so here and
    // never gets to decode.
    if v.tables_missing {
        ui.colored_label(bad, &v.message);
        return;
    }

    // Synced but not decoding: surface the status message (e.g. missing level
    // tables, wrong block variant) so it is not a silent "0 blocks".
    if v.sync_locked && v.crc_pdus == 0 && !v.message.is_empty() {
        ui.colored_label(wait, &v.message);
        // When blocks decode but no PDU reassembles, let the raw decoded
        // payload be saved for offline inspection (idle vs corrupted content).
        if v.blocks_ok > 0
            && !v.raw_payload.is_empty()
            && ui
                .button(format!("Save raw payload ({} B)…", v.raw_payload.len()))
                .clicked()
            && let Some(path) = rfd::FileDialog::new()
                .add_filter("binary", &["bin"])
                .set_file_name("bgan_narrow_rawpayload.bin")
                .save_file()
        {
            let _ = std::fs::write(&path, &v.raw_payload);
        }
        ui.add_space(4.0);
    }

    egui::Grid::new(("bgan_narrow", id))
        .num_columns(2)
        .show(ui, |ui| {
            ui.label("Frame sync");
            if v.sync_locked {
                let lvl = v.level.as_deref().unwrap_or("?");
                let var = v
                    .variant
                    .as_deref()
                    .map(|x| format!(" · {x}"))
                    .unwrap_or_default();
                ui.colored_label(good, format!("locked · UW {lvl}{var}"));
            } else {
                ui.colored_label(wait, "searching…");
            }
            ui.end_row();

            if v.sync_locked {
                ui.label("Es/N0");
                ui.label(format!("{:.1} dB · {:+.0} Hz", v.esn0_db, v.carrier_hz));
                ui.end_row();
            }

            if v.frames > 0 {
                ui.label("Frames");
                ui.label(format!("{}", v.frames));
                ui.end_row();

                ui.label("Blocks decoded");
                ui.colored_label(
                    if v.blocks_ok > 0 { good } else { wait },
                    format!("{}", v.blocks_ok),
                );
                ui.end_row();

                ui.label("BCtPDUs (CRC-valid)");
                ui.colored_label(
                    if v.crc_pdus > 0 { good } else { wait },
                    format!("{} · {} broadcast", v.crc_pdus, v.broadcast),
                );
                ui.end_row();

                // Decoded BulletinBoard identity (constant for a satellite/beam).
                if let Some(rnc) = v.rnc_id {
                    ui.label("Network");
                    let net = v
                        .net_ver
                        .map(|n| format!(" · net v{n}"))
                        .unwrap_or_default();
                    let beam = v
                        .spot_beam_id
                        .map(|b| format!(" · spot-beam {b}"))
                        .unwrap_or_default();
                    ui.colored_label(good, format!("RNC {rnc}{net}{beam}"));
                    ui.end_row();
                }
                if let Some(f) = v.frame_no {
                    ui.label("Frame no");
                    ui.label(format!("{f} (mod 4096)"));
                    ui.end_row();
                }
            }
        });

    // Decoded spot-beam coverage map: count, the current beam, and a
    // GeoJSON export (coordinates are [lon, lat], as GeoJSON wants).
    if !v.beam_map.is_empty() {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
                ui.label(RichText::new(format!("Spot-beam map: {} beams", v.beam_map.len())).weak());
                if ui.button("Save GeoJSON…").clicked()
                    && let Some(path) = rfd::FileDialog::new()
                        .add_filter("GeoJSON", &["geojson", "json"])
                        .set_file_name("bgan_narrow_beams.geojson")
                        .save_file()
                {
                    let cur = v.spot_beam_id;
                    let feats: Vec<String> = v
                        .beam_map
                        .iter()
                        .map(|(id, poly)| {
                            let mut ring: Vec<String> =
                                poly.iter().map(|(lat, lon)| format!("[{lon},{lat}]")).collect();
                            if let Some(first) = ring.first().cloned() {
                                ring.push(first); // close the ring
                            }
                            format!(
                                "{{\"type\":\"Feature\",\"properties\":{{\"spot_beam_id\":{id},\"current\":{}}},\
                                 \"geometry\":{{\"type\":\"Polygon\",\"coordinates\":[[{}]]}}}}",
                                Some(*id) == cur,
                                ring.join(",")
                            )
                        })
                        .collect();
                    let geojson = format!(
                        "{{\"type\":\"FeatureCollection\",\"features\":[{}]}}",
                        feats.join(",")
                    );
                    let _ = std::fs::write(&path, geojson);
                }
                // Labelled map as a self-contained SVG, openable in any browser:
                // each beam's polygon with its spot-id, the current beam in red.
                if ui.button("Save map (SVG)…").clicked()
                    && let Some(path) = rfd::FileDialog::new()
                        .add_filter("SVG", &["svg"])
                        .set_file_name("bgan_narrow_beams.svg")
                        .save_file()
                {
                    let _ = std::fs::write(&path, beam_map_svg(&v.beam_map, v.spot_beam_id));
                }
            });
    }

    // Return-link schedule / status summary, decoded from the SDUs.
    if !v.ret_channels.is_empty() || v.status_acks > 0 || !v.sysinfo_parts.is_empty() {
        ui.add_space(4.0);
        if !v.ret_channels.is_empty() {
            // channel-index -> L-band Tx frequency (TS 102 744-3-1 §5.4.4.1.2),
            // at offset 0; the offset bit adds at most 1.25 kHz.
            let chans: Vec<String> = v
                .ret_channels
                .iter()
                .map(|c| format!("{c} ({:.3} MHz)", 1611.5 + *c as f64 * 0.0025))
                .collect();
            ui.label(RichText::new(format!("Return channels: {}", chans.join(", "))).weak());
        }
        if v.status_acks > 0 {
            ui.label(RichText::new(format!("Status acks: {}", v.status_acks)).weak());
        }
        if !v.sysinfo_parts.is_empty() {
            let parts: Vec<String> = v.sysinfo_parts.iter().map(|p| p.to_string()).collect();
            ui.label(RichText::new(format!("Sys-info index parts: {}", parts.join(", "))).weak());
        }
    }

    // Bearer Control AVPs seen, by name (resolved from the ETSI tables).
    if !v.avp_types.is_empty() {
        ui.add_space(4.0);
        ui.label(RichText::new("Bearer Control AVPs").strong());
        egui::Grid::new(("narrow_avps", id))
            .num_columns(2)
            .striped(true)
            .show(ui, |ui| {
                for (name, count) in &v.avp_types {
                    ui.label(name);
                    ui.label(RichText::new(count.to_string()).weak());
                    ui.end_row();
                }
            });
    }

    // The System Information catalogue advertised by the RNC.
    if !v.sysinfo_elements.is_empty() {
        ui.add_space(4.0);
        ui.collapsing(
            format!("System Info index ({} elements)", v.sysinfo_elements.len()),
            |ui| {
                egui::Grid::new(("narrow_sii", id))
                    .num_columns(2)
                    .striped(true)
                    .show(ui, |ui| {
                        for (name, ver) in &v.sysinfo_elements {
                            ui.label(name);
                            ui.label(RichText::new(ver).weak());
                            ui.end_row();
                        }
                    });
            },
        );
    }

    // What signalling messages are arriving.
    if !v.sdu_counts.is_empty() {
        ui.add_space(4.0);
        ui.label(RichText::new("Signalling SDUs").weak());
        egui::Grid::new(("bgan_narrow_sdu", id))
            .num_columns(2)
            .show(ui, |ui| {
                for (name, n) in &v.sdu_counts {
                    ui.label(name);
                    ui.label(format!("{n}"));
                    ui.end_row();
                }
            });
    }

    // Save the distinct CRC-valid broadcast PDUs, to calibrate / analyse the
    // BulletinBoard offline. File format: each PDU as a little-endian u16
    // length followed by that many bytes (CRC included).
    if !v.broadcast_pdus.is_empty() {
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if ui
                .button(format!("Save {} BCtPDUs…", v.broadcast_pdus.len()))
                .on_hover_text(
                    "Distinct CRC-valid broadcast PDUs captured so far. Binary: each PDU is \
                     a u16-LE length then its bytes (CRC included).",
                )
                .clicked()
                && let Some(path) = rfd::FileDialog::new()
                    .add_filter("BCtPDU dump", &["bin"])
                    .set_file_name("bgan_narrow_pdus.bin")
                    .save_file()
            {
                let mut blob = Vec::new();
                for pdu in v.broadcast_pdus.iter() {
                    blob.extend_from_slice(&(pdu.len() as u16).to_le_bytes());
                    blob.extend_from_slice(pdu);
                }
                let _ = std::fs::write(&path, &blob);
            }
            ui.label(RichText::new("for offline analysis").weak());
        });
    }
}

/// Render the decoded spot-beam map as a self-contained SVG: each beam's
/// coverage polygon labelled with its spot-beam id, the receiver's current
/// beam filled red. Longitude maps to x, latitude to y (north up). Opens in
/// any browser; mirrors the Python verification image.
fn beam_map_svg(beams: &[(u8, Vec<(f32, f32)>)], current: Option<u8>) -> String {
    // Geographic bounds over every vertex (lat, lon).
    let (mut lat0, mut lat1, mut lon0, mut lon1) = (f32::MAX, f32::MIN, f32::MAX, f32::MIN);
    for (_, poly) in beams {
        for &(lat, lon) in poly {
            lat0 = lat0.min(lat);
            lat1 = lat1.max(lat);
            lon0 = lon0.min(lon);
            lon1 = lon1.max(lon);
        }
    }
    if !(lon1 > lon0 && lat1 > lat0) {
        return String::from("<svg xmlns=\"http://www.w3.org/2000/svg\"/>");
    }
    const W: f32 = 960.0;
    const H: f32 = 720.0;
    const PAD: f32 = 40.0;
    let sx = (W - 2.0 * PAD) / (lon1 - lon0);
    let sy = (H - 2.0 * PAD) / (lat1 - lat0);
    let px = |lon: f32| PAD + (lon - lon0) * sx;
    let py = |lat: f32| PAD + (lat1 - lat) * sy; // flip: north at top

    let mut s = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {W} {H}\" \
         font-family=\"sans-serif\">\n<rect width=\"{W}\" height=\"{H}\" fill=\"#ffffff\"/>\n"
    );
    for (idx, (id, poly)) in beams.iter().enumerate() {
        if poly.len() < 3 {
            continue;
        }
        let is_cur = Some(*id) == current;
        let pts: Vec<String> = poly
            .iter()
            .map(|&(lat, lon)| format!("{:.1},{:.1}", px(lon), py(lat)))
            .collect();
        let (fill, stroke, fop) = if is_cur {
            ("#e01010".to_string(), "#a00000".to_string(), 0.45)
        } else {
            // Spread non-current beams over distinct hues for separation.
            let hue = (idx as u32 * 47) % 360;
            (
                format!("hsl({hue},60%,55%)"),
                format!("hsl({hue},55%,35%)"),
                0.22,
            )
        };
        s.push_str(&format!(
            "<polygon points=\"{}\" fill=\"{fill}\" fill-opacity=\"{fop}\" \
             stroke=\"{stroke}\" stroke-width=\"{}\"/>\n",
            pts.join(" "),
            if is_cur { 2.5 } else { 1.0 }
        ));
        // Label at the polygon's vertex centroid.
        let n = poly.len() as f32;
        let (clat, clon) = poly
            .iter()
            .fold((0.0f32, 0.0f32), |(a, b), &(lat, lon)| (a + lat, b + lon));
        let (cx, cy) = (px(clon / n), py(clat / n));
        s.push_str(&format!(
            "<text x=\"{cx:.1}\" y=\"{cy:.1}\" font-size=\"{}\" font-weight=\"{}\" \
             text-anchor=\"middle\" dominant-baseline=\"central\" \
             fill=\"#111\" stroke=\"#fff\" stroke-width=\"0.6\" paint-order=\"stroke\">{id}</text>\n",
            if is_cur { 16 } else { 12 },
            if is_cur { "bold" } else { "normal" }
        ));
    }
    s.push_str("</svg>\n");
    s
}
