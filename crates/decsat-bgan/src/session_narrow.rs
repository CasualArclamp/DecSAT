// made for the narrow Inmarsat forward bearer (F80T1Q4B)
//! Streaming receiver for the narrow F80T1Q bearer, shaped like
//! [`crate::session::BganSession`]/`BganView` so the engine can drive it the
//! same way: feed IQ with [`NarrowSession::push`], read [`NarrowSession::view`]
//! for the GUI.
//!
//! It runs the front end continuously (Gardner timing), buffers the QPSK
//! symbols, and as whole frames arrive it syncs, FEC-decodes each block at its
//! own level and carves CRC-valid BCtPDUs — all via the verified batch code in
//! [`crate::f80t1q`], [`crate::f80t1q_fec`] and [`crate::f80t1q_reasm`]. Needs
//! the ETSI Annex C tables (as the wide bearer does).

use crate::f80t1q::{self, Frame, F80T1Q4B};
use crate::f80t1q_fec::{self, Loaded};
use crate::f80t1q_reasm;
use crate::frame::C32;
use crate::frontend::FrontEnd;

const MOS: usize = 2688;
/// Process once this many new symbols have arrived (~a dozen frames).
const PROCESS_EVERY: usize = MOS * 12;
/// Keep this many symbols before the next undecoded frame, for sync continuity.
const SYNC_MARGIN: usize = MOS * 2;

/// Snapshot for the GUI (cheap to clone), mirroring `BganView`'s role.
#[derive(Clone, Default, Debug, serde::Serialize, serde::Deserialize)]
pub struct NarrowView {
    pub locked: bool,
    /// Frame sync has locked (UW found), independent of FEC success.
    pub sync_locked: bool,
    /// Coding level detected from the unique word (e.g. "L2"), if synced.
    pub level: Option<String>,
    /// Block variant chosen by FEC trial: "4B" (4x640) or "1B" (one 2560).
    pub variant: Option<String>,
    /// Best turbo parity-agreement seen at the detected level (0.5 = no lock,
    /// ~1.0 = clean decode; blocks are accepted above ~0.70). Diagnostic.
    pub best_agreement: f32,
    /// CRC-valid PDUs found by the best orientation during selection, on the
    /// trial sample. 0 means no orientation produced a valid PDU. Diagnostic.
    pub sel_crc: u64,
    /// First chunk of the raw decoded payload stream (before CRC framing), for
    /// offline inspection when no CRC-valid PDU is found. Capped.
    pub raw_payload: Vec<u8>,
    pub frames: u64,
    pub blocks_ok: u64,
    pub crc_pdus: u64,
    pub broadcast: u64,
    pub message: String,
    pub constellation: Vec<C32>,
    /// Distinct CRC-valid broadcast BCtPDUs seen so far (0xC9, incl. CRC),
    /// deduplicated and capped. For calibrating the BulletinBoard field offset.
    pub broadcast_pdus: Vec<Vec<u8>>,
    /// Decoded BulletinBoard identity (constant for a satellite/beam) and the
    /// latest frame number, from the PER decoder.
    pub rnc_id: Option<u8>,
    pub net_ver: Option<u8>,
    pub spot_beam_id: Option<u8>,
    pub frame_no: Option<u16>,
    /// Count of each BCtSDU signalling type seen (name, count).
    pub sdu_counts: Vec<(String, u64)>,
    /// Decoded spot-beam coverage map: (spot-beam-id, polygon of (lat, lon)).
    pub beam_map: Vec<(u8, Vec<(f32, f32)>)>,
    /// Distinct return-link channel indices seen in ReturnSchedule SDUs.
    pub ret_channels: Vec<u16>,
    /// Total return-link acknowledgements seen in StatusAckList SDUs.
    pub status_acks: u64,
    /// SystemInfoIndex parts advertised (1-based), from the latest such SDU.
    pub sysinfo_parts: Vec<u8>,
    /// System Information catalogue from the latest SystemInfoIndex SDU:
    /// (element name, "vN" or "vN iM").
    pub sysinfo_elements: Vec<(String, String)>,
    /// Named Bearer Control AVPs seen across AvpList SDUs: (name, count).
    pub avp_types: Vec<(String, u64)>,
}

pub struct NarrowSession {
    fe: FrontEnd,
    buf: Vec<C32>,
    base: usize,      // absolute symbol index of buf[0]
    next: usize,      // absolute index from which frames are undecoded
    pending: usize,   // new symbols since last process()
    loaded: Vec<Loaded>,     // active block variant (chosen on first lock)
    loaded_1b: Vec<Loaded>,  // the other variant, kept until the choice is made
    variant_chosen: bool,
    orient: Option<(u8, bool)>,
    stream: Vec<u8>,  // decoded block payloads, for PDU reassembly
    frames: u64,
    blocks_ok: u64,
    beams: std::collections::BTreeMap<u8, Vec<(f32, f32)>>, // spot-id -> polygon
    ret_channels: std::collections::BTreeSet<u16>,
    status_acks: u64,
    avp_counts: std::collections::BTreeMap<String, u64>,
    nz_bytes: u64,  // non-zero payload bytes in decoded blocks (idle vs data)
    tot_bytes: u64,
    view: NarrowView,
}

impl NarrowSession {
    pub fn new(fs_in: f64) -> Self {
        let loaded = f80t1q_fec::load_candidates(&f80t1q_fec::Q_LEVELS); // 4B
        let loaded_1b = f80t1q_fec::load_candidates_variant(&f80t1q_fec::Q_LEVELS, "1B");
        let mut view = NarrowView::default();
        if loaded.is_empty() && loaded_1b.is_empty() {
            view.message = "need the ETSI Annex C tables (set DECSAT_BGAN_ANNEX)".into();
        }
        NarrowSession {
            fe: FrontEnd::new_rs(fs_in, F80T1Q4B.rs),
            buf: Vec::new(),
            base: 0,
            next: 0,
            pending: 0,
            loaded,
            loaded_1b,
            variant_chosen: false,
            orient: None,
            stream: Vec::new(),
            beams: std::collections::BTreeMap::new(),
            ret_channels: std::collections::BTreeSet::new(),
            status_acks: 0,
            avp_counts: std::collections::BTreeMap::new(),
            nz_bytes: 0,
            tot_bytes: 0,
            frames: 0,
            blocks_ok: 0,
            view,
        }
    }

    pub fn push(&mut self, iq: &[C32]) {
        let before = self.buf.len();
        self.fe.push(iq, &mut self.buf);
        self.pending += self.buf.len() - before;
        if self.pending >= PROCESS_EVERY {
            self.pending = 0;
            self.process();
        }
    }

    fn process(&mut self) {
        let frames = f80t1q::frame_symbols(&self.buf);
        if frames.is_empty() {
            return;
        }
        // Frame sync has locked: surface it and the detected coding level now,
        // before FEC. FEC (blocks_ok) still needs the Annex C tables for this
        // level, so the two states are reported separately.
        let dominant = {
            let mut c: std::collections::BTreeMap<&str, usize> = Default::default();
            for f in &frames {
                *c.entry(f.level).or_default() += 1;
            }
            c.into_iter().max_by_key(|(_, n)| *n).map(|(l, _)| l).unwrap_or("?")
        };
        self.view.sync_locked = true;
        self.view.level = Some(dominant.to_string());
        // Are any tables loaded for the detected level (either variant)? If the
        // UW says L2 but no L2 tables are present, block 0 can never decode.
        let have_level = self
            .loaded
            .iter()
            .chain(self.loaded_1b.iter())
            .any(|(t, _, _)| t.level == dominant);
        // Without any Annex C tables we can report the lock and level but not
        // run the FEC. Say so and stop here.
        if self.loaded.is_empty() && self.loaded_1b.is_empty() {
            self.view.message = format!(
                "F80T1Q · sync locked at {dominant} · load the Annex C tables \
                 (DECSAT_BGAN_ANNEX) to decode"
            );
            return;
        }
        // Bring the detected level to the front of each variant set, so
        // orientation resolves on the right level's tables.
        for set in [&mut self.loaded, &mut self.loaded_1b] {
            if let Some(idx) = set.iter().position(|(t, _, _)| t.level == dominant) {
                set.swap(0, idx);
            }
        }
        // On the first solid lock, choose the block variant (4B/1B) AND the
        // constellation orientation together, by the criterion that actually
        // matters: how many CRC-valid BCtPDUs a sample yields. Agreement alone
        // can't tell a correct decode from a rotated/inverted but
        // self-consistent one, which is why an agreement-picked orientation was
        // unstable. Tie-break by decoded-block count.
        if !self.variant_chosen && frames.len() >= 4 {
            let sample = &frames[..frames.len().min(12)];
            // (crc_pdus, decoded_blocks, variant_idx, rot, conj)
            let mut best = (0usize, 0usize, 0u8, 0u8, false);
            for (which, set) in [&self.loaded, &self.loaded_1b].into_iter().enumerate() {
                if set.is_empty() {
                    continue;
                }
                for rot in 0..4u8 {
                    for conj in [false, true] {
                        let blocks = f80t1q_fec::decode_frames_loaded(sample, set, rot, conj);
                        let mut stream = Vec::new();
                        let mut dec = 0usize;
                        for b in &blocks {
                            if b.decoded {
                                stream.extend_from_slice(&b.payload);
                                dec += 1;
                            }
                        }
                        let crc = f80t1q_reasm::reassemble_stream(&stream).pdus.len();
                        if (crc, dec) > (best.0, best.1) {
                            best = (crc, dec, which as u8, rot, conj);
                        }
                    }
                }
            }
            self.view.sel_crc = best.0 as u64;
            // Commit only once a sample actually decoded something; otherwise
            // keep searching on later, larger buffers.
            if best.1 > 0 {
                if best.2 == 1 {
                    std::mem::swap(&mut self.loaded, &mut self.loaded_1b);
                }
                self.orient = Some((best.3, best.4));
                self.variant_chosen = true;
            }
        }
        let (rot, conj) = match self.orient {
            Some(o) => o,
            None => return,
        };
        // decode only frames we have not decoded yet
        let fresh: Vec<Frame> = frames
            .into_iter()
            .filter(|f| self.base + f.start >= self.next && f.start + MOS <= self.buf.len())
            .collect();
        if fresh.is_empty() {
            return;
        }
        let last_start = self.base + fresh.last().unwrap().start;
        // a sample constellation from the newest frame's data symbols
        if let Some(f) = fresh.last() {
            let d = f.data_symbols();
            self.view.constellation = d.iter().step_by(4).take(512).copied().collect();
        }
        let blocks = f80t1q_fec::decode_frames_loaded(&fresh, &self.loaded, rot, conj);
        self.frames += fresh.len() as u64;
        for b in &blocks {
            if b.level == dominant && b.agreement > self.view.best_agreement {
                self.view.best_agreement = b.agreement;
            }
            if b.decoded {
                self.blocks_ok += 1;
                self.stream.extend_from_slice(&b.payload);
                self.nz_bytes += b.payload.iter().filter(|&&x| x != 0).count() as u64;
                self.tot_bytes += b.payload.len() as u64;
            }
        }
        self.next = last_start + MOS;

        // reassemble the accumulated payload into CRC-valid PDUs
        let r = f80t1q_reasm::reassemble_stream(&self.stream);
        // Keep a capped copy of the raw decoded stream for offline inspection
        // when nothing reassembles (near-idle streams compress to little).
        const RAW_CAP: usize = 65536;
        let n = self.stream.len().min(RAW_CAP);
        if self.view.raw_payload.len() < n {
            self.view.raw_payload = self.stream[..n].to_vec();
        }
        self.view.locked = self.blocks_ok > 0;
        self.view.frames = self.frames;
        self.view.blocks_ok = self.blocks_ok;
        self.view.crc_pdus = r.pdus.len() as u64;
        self.view.broadcast = r.broadcast as u64;
        let lvl = self.view.level.as_deref().unwrap_or("?");
        let variant = match self.loaded.first().map(|(t, _, _)| t.fecsy) {
            Some(2560) => "1B",
            Some(640) => "4B",
            _ => "?",
        };
        self.view.variant = Some(variant.to_string());
        self.view.message = if self.blocks_ok == 0 && !have_level {
            format!(
                "F80T1Q · sync locked at {lvl}, but no Annex C tables for level {lvl} \
                 were found — add F80T1Q{lvl}_4B (or _1B) to DECSAT_BGAN_ANNEX"
            )
        } else if self.blocks_ok == 0 {
            format!(
                "F80T1Q · sync locked at {lvl} · {} frames · 0 blocks decoded · \
                 best FEC agreement {:.2} (accept > 0.70)",
                self.frames, self.view.best_agreement
            )
        } else if self.view.crc_pdus == 0 {
            // Blocks decode but reassembly finds no CRC-valid PDU. The non-zero
            // payload fraction tells idle/empty (~0 %) from a decode that is
            // wrong or not reassembling (substantial %).
            let nz = if self.tot_bytes > 0 {
                100.0 * self.nz_bytes as f32 / self.tot_bytes as f32
            } else {
                0.0
            };
            format!(
                "F80T1Q-{variant} · {lvl} · {} blocks decoded · 0 CRC-valid PDUs · \
                 payload {nz:.0}% non-zero · block-0 FEC agreement {:.2} · trial CRC={} \
                 (agreement ~1.0 + no CRC = clean decode of non-broadcast/ciphered data; \
                 ~0.72 = marginal/garbage)",
                self.blocks_ok, self.view.best_agreement, self.view.sel_crc
            )
        } else {
            format!(
                "F80T1Q-{variant} · {lvl} · {} frames · {} blocks decoded · {} CRC-valid BCtPDUs ({} broadcast)",
                self.frames, self.blocks_ok, self.view.crc_pdus, self.view.broadcast
            )
        };
        // keep the distinct broadcast (0xC9) PDUs for offline analysis, and
        // decode them (SDU types + BulletinBoard identity) for the live view.
        // `r.pdus` is the full set over the stream, so recompute counts fresh.
        const MAX_SAVED_PDUS: usize = 4096;
        let mut counts: std::collections::BTreeMap<&'static str, u64> = Default::default();
        for p in &r.pdus {
            if p.header != 0xC9 {
                continue;
            }
            if !self.view.broadcast_pdus.iter().any(|q| q == &p.bytes)
                && self.view.broadcast_pdus.len() < MAX_SAVED_PDUS
            {
                self.view.broadcast_pdus.push(p.bytes.clone());
            }
            if let Some(sdus) = crate::bctpdu_per::decode_pdu(&p.bytes) {
                for s in &sdus {
                    *counts.entry(s.kind.name()).or_default() += 1;
                    if s.kind == crate::bctpdu_per::SduType::BulletinBoard && s.long {
                        if let Some(bb) = crate::bctpdu_per::decode_bulletin(&s.payload) {
                            self.view.rnc_id = Some(bb.rnc_id);
                            self.view.net_ver = Some(bb.net_ver);
                            self.view.spot_beam_id = bb.spot_beam_id;
                            self.view.frame_no = Some(bb.frame_no);
                        }
                    }
                    if s.kind == crate::bctpdu_per::SduType::SpotBeamMap && s.long {
                        if let Some(bms) = crate::bctpdu_per::decode_spot_beam_map(&s.payload) {
                            for b in bms {
                                self.beams.insert(b.id, b.vertices);
                            }
                        }
                    }
                    if s.kind == crate::bctpdu_per::SduType::ReturnSchedule {
                        if let Some(rc) = crate::bctpdu_per::decode_return_schedule(&s.payload) {
                            self.ret_channels.insert(rc.channel_index);
                        }
                    }
                    if s.kind == crate::bctpdu_per::SduType::StatusAckList {
                        if let Some(acks) = crate::bctpdu_per::decode_status_ack_list(&s.payload) {
                            self.status_acks += acks.len() as u64;
                        }
                    }
                    if s.kind == crate::bctpdu_per::SduType::AvpList {
                        if let Some(avps) = crate::bctpdu_per::decode_avp_list(&s.payload) {
                            for a in avps {
                                let name = a.name().map(|n| n.to_string())
                                    .unwrap_or_else(|| format!("avp-{}-len{}", a.atype, a.len()));
                                *self.avp_counts.entry(name).or_insert(0) += 1;
                            }
                        }
                    }
                    if s.kind == crate::bctpdu_per::SduType::SystemInfoIndex {
                        if let Some(si) = crate::bctpdu_per::decode_system_info_index(&s.payload) {
                            self.view.sysinfo_parts = si.parts_present;
                            self.view.sysinfo_elements = si.elements.iter().map(|e| {
                                let v = match e.instances {
                                    Some(i) => format!("v{} i{}", e.version, i),
                                    None => format!("v{}", e.version),
                                };
                                (e.name.to_string(), v)
                            }).collect();
                        }
                    }
                }
            }
        }
        self.view.sdu_counts = counts.into_iter().map(|(k, v)| (k.to_string(), v)).collect();
        self.view.beam_map = self.beams.iter().map(|(k, v)| (*k, v.clone())).collect();
        self.view.ret_channels = self.ret_channels.iter().copied().collect();
        self.view.status_acks = self.status_acks;
        self.view.avp_types = self.avp_counts.iter().map(|(k, v)| (k.clone(), *v)).collect();

        // trim decoded symbols, keeping a margin before `next`
        let keep_from = (self.next.saturating_sub(SYNC_MARGIN)).saturating_sub(self.base);
        if keep_from > 0 && keep_from <= self.buf.len() {
            self.buf.drain(..keep_from);
            self.base += keep_from;
        }
    }

    pub fn locked(&self) -> bool {
        self.view.locked
    }

    pub fn view(&self) -> NarrowView {
        self.view.clone()
    }
}
