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
    loaded: Vec<Loaded>,
    orient: Option<(u8, bool)>,
    stream: Vec<u8>,  // decoded block payloads, for PDU reassembly
    frames: u64,
    blocks_ok: u64,
    beams: std::collections::BTreeMap<u8, Vec<(f32, f32)>>, // spot-id -> polygon
    ret_channels: std::collections::BTreeSet<u16>,
    status_acks: u64,
    avp_counts: std::collections::BTreeMap<String, u64>,
    view: NarrowView,
}

impl NarrowSession {
    pub fn new(fs_in: f64) -> Self {
        let loaded = f80t1q_fec::load_candidates(&f80t1q_fec::Q_LEVELS);
        let mut view = NarrowView::default();
        if loaded.is_empty() {
            view.message = "need the ETSI Annex C tables (set DECSAT_BGAN_ANNEX)".into();
        }
        NarrowSession {
            fe: FrontEnd::new_rs(fs_in, F80T1Q4B.rs),
            buf: Vec::new(),
            base: 0,
            next: 0,
            pending: 0,
            loaded,
            orient: None,
            stream: Vec::new(),
            beams: std::collections::BTreeMap::new(),
            ret_channels: std::collections::BTreeSet::new(),
            status_acks: 0,
            avp_counts: std::collections::BTreeMap::new(),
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
        if self.loaded.is_empty() {
            return;
        }
        let frames = f80t1q::frame_symbols(&self.buf);
        if frames.is_empty() {
            return;
        }
        if self.orient.is_none() && frames.len() >= 4 {
            self.orient = Some(f80t1q_fec::resolve_orientation_for(&frames, &self.loaded));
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
            if b.decoded {
                self.blocks_ok += 1;
                self.stream.extend_from_slice(&b.payload);
            }
        }
        self.next = last_start + MOS;

        // reassemble the accumulated payload into CRC-valid PDUs
        let r = f80t1q_reasm::reassemble_stream(&self.stream);
        self.view.locked = self.blocks_ok > 0;
        self.view.frames = self.frames;
        self.view.blocks_ok = self.blocks_ok;
        self.view.crc_pdus = r.pdus.len() as u64;
        self.view.broadcast = r.broadcast as u64;
        self.view.message = format!(
            "F80T1Q4B · {} frames · {} blocks decoded · {} CRC-valid BCtPDUs ({} broadcast)",
            self.frames, self.blocks_ok, self.view.crc_pdus, self.view.broadcast
        );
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
