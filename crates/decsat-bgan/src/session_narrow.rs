// made for the narrow Inmarsat forward bearer (F80T1Q-1B / -4B) by Sinager;
// lock handling and the incremental PDU scan by CasualArclamp
//! Streaming receiver for the narrow F80T1Q bearer, shaped like
//! [`crate::session::BganSession`]/`BganView` so the engine can drive it the
//! same way: feed IQ with [`NarrowSession::push`], read [`NarrowSession::view`]
//! for the GUI.
//!
//! About once a second it finds the frames in the symbols that came in
//! ([`crate::f80t1q`]), decodes their blocks ([`crate::f80t1q_fec`]) and scans
//! the new payload for CRC-valid BCtPDUs. Nothing is kept but what the next
//! round needs, so it can run for days. Needs the ETSI Annex C tables (as the
//! wide bearer does); without them it still shows the sync.

use crate::bctpdu_per::{self as per, SduType};
use crate::f80t1q::{self, F80T1Q, Frame};
use crate::f80t1q_fec::{self, BlockOut, Fec, Variant};
use crate::frame::C32;
use crate::frontend::FrontEnd;
use crate::layers::bctpdu::{MAX_PDU, PduScanner};
use crate::layers::stream::Rolling;
use crate::tables::LevelTables;
use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::sync::Arc;

const MOS: usize = F80T1Q.mos;
/// Process once this many new symbols have arrived (a dozen frames).
const PROCESS_EVERY: usize = MOS * 12;
/// Symbols kept before the next undecoded frame.
const SYNC_MARGIN: usize = MOS * 2;
/// Rounds without the UW, or without a decoded block, before starting over.
const LOSS_ROUNDS: u32 = 3;
/// First blocks that must decode, of a round's dozen, to settle the block
/// division and the spectrum's sense.
const SETTLE_BLOCKS: usize = 3;
/// Carrier offset worth moving the front end for, Hz.
const RETUNE_HZ: f64 = 150.0;
/// Distinct broadcast PDUs kept, and payload bytes kept while none is found.
pub const KEPT_PDUS: usize = 1024;
const RAW_CAP: usize = 16_384;

/// Snapshot for the GUI (cheap to clone), mirroring `BganView`'s role.
#[derive(Clone, Default, Debug, serde::Serialize, serde::Deserialize)]
pub struct NarrowView {
    /// FEC blocks are being decoded now.
    pub locked: bool,
    /// The unique word is there now, whether or not blocks decode.
    pub sync_locked: bool,
    /// Coding level detected from the unique word (e.g. "L2"), if synced.
    pub level: Option<String>,
    /// Block variant chosen by FEC trial: "4B" (4x640) or "1B" (one 2560).
    pub variant: Option<String>,
    /// The receiver runs but found no Annex C tables.
    pub tables_missing: bool,
    /// Es/N0 from the known symbols, and the carrier offset.
    pub esn0_db: f32,
    pub carrier_hz: f64,
    /// Best parity agreement in the last second or so: 0.5 is chance, 1.0 a
    /// clean decode (the line is [`crate::f80t1q_fec::accept_lines`]).
    pub best_agreement: f32,
    /// The first decoded payload bytes, kept (capped) until a CRC-valid PDU
    /// is found in them, for a look offline.
    pub raw_payload: Vec<u8>,
    pub frames: u64,
    pub blocks_ok: u64,
    pub crc_pdus: u64,
    pub broadcast: u64,
    pub message: String,
    pub constellation: Vec<C32>,
    /// Distinct CRC-valid broadcast BCtPDUs seen so far (0xC9, incl. CRC),
    /// the newest [`KEPT_PDUS`] of them. Shared, so a snapshot costs nothing.
    pub broadcast_pdus: Arc<VecDeque<Vec<u8>>>,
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

/// How this carrier is to be read, once a few blocks have shown it.
#[derive(Clone, Copy)]
struct Setup {
    variant: Variant,
    inverted: bool,
}

pub struct NarrowSession {
    fe: FrontEnd,
    /// Symbols not done with; `buf[0]` is symbol `base` of the stream.
    buf: Vec<C32>,
    base: usize,
    /// Frames that start before this symbol have been decoded.
    next: usize,
    /// New symbols since the last round.
    pending: usize,
    /// Tables of each [`Variant::ALL`], empty where missing.
    tables: [Vec<LevelTables>; 2],
    fec: Fec,
    setup: Option<Setup>,
    /// Rounds in a row without the UW, and without a decoded block.
    no_sync: u32,
    no_block: u32,
    scan: PduScanner,
    /// The payload's tail: what the scanner may still find a PDU in.
    tail: Rolling,
    seen: HashSet<Vec<u8>>,
    sdus: BTreeMap<&'static str, u64>,
    avps: BTreeMap<String, u64>,
    beams: BTreeMap<u8, Vec<(f32, f32)>>,
    channels: BTreeSet<u16>,
    view: NarrowView,
}

impl NarrowSession {
    pub fn new(fs_in: f64) -> Self {
        let tables = Variant::ALL.map(f80t1q_fec::load_all);
        let mut s = NarrowSession {
            fe: FrontEnd::new_rs(fs_in, F80T1Q.rs),
            buf: Vec::new(),
            base: 0,
            next: 0,
            pending: 0,
            fec: Fec::default(),
            setup: None,
            no_sync: 0,
            no_block: 0,
            scan: PduScanner::new(),
            tail: Rolling::new(),
            seen: HashSet::new(),
            sdus: BTreeMap::new(),
            avps: BTreeMap::new(),
            beams: BTreeMap::new(),
            channels: BTreeSet::new(),
            view: NarrowView {
                tables_missing: tables.iter().all(Vec::is_empty),
                ..Default::default()
            },
            tables,
        };
        s.view.message = s.message();
        s
    }

    pub fn push(&mut self, iq: &[C32]) {
        // in steps, so a long block of samples does not skip a round
        for ch in iq.chunks(16_384) {
            let before = self.buf.len();
            self.fe.push(ch, &mut self.buf);
            self.pending += self.buf.len() - before;
            if self.pending >= PROCESS_EVERY {
                self.pending = 0;
                self.round();
                self.view.message = self.message();
            }
        }
    }

    /// Work through the symbols that have come in.
    fn round(&mut self) {
        let sync = f80t1q::find_sync(&self.buf);
        let mut frames = Vec::new();
        if let Some(y) = sync {
            self.no_sync = 0;
            self.view.sync_locked = true;
            self.view.carrier_hz = self.fe.carrier_hz() + y.cfo_hz;
            let mut p = y.offset;
            while let Some(f) = f80t1q::take_frame(&self.buf, p, y.cfo_hz) {
                // the sync may have moved a symbol or so since last time
                if self.base + p + MOS / 8 >= self.next {
                    self.next = self.base + p + MOS;
                    frames.push(f);
                }
                p += MOS;
            }
        } else {
            self.no_sync += 1;
            self.next = self.base + self.buf.len();
            if self.no_sync >= LOSS_ROUNDS {
                self.view.sync_locked = false;
                self.view.level = None;
                self.unlock();
            }
        }
        if !frames.is_empty() {
            self.decode(&frames);
        }
        match sync {
            // Put the carrier in the middle of the matched filter. The symbols
            // in hand were taken at the old setting: they go.
            Some(y) if y.cfo_hz.abs() > RETUNE_HZ => {
                self.fe.set_carrier_hz(self.fe.carrier_hz() + y.cfo_hz);
                self.base += self.buf.len();
                self.buf.clear();
                self.next = self.base;
            }
            _ => {
                let from = self.next.saturating_sub(SYNC_MARGIN).max(self.base);
                self.buf.drain(..(from - self.base).min(self.buf.len()));
                self.base = from;
            }
        }
    }

    fn unlock(&mut self) {
        self.setup = None;
        self.no_block = 0;
        self.view.locked = false;
        self.view.variant = None;
    }

    fn tables_of(&self, v: Variant) -> &[LevelTables] {
        &self.tables[usize::from(v != Variant::ALL[0])]
    }

    /// Which block division, and is the spectrum the right way up? A frame's
    /// first block has the UW's level, so each of the four answers costs one
    /// decode a frame, and only the right one gives blocks that pass.
    fn settle(&mut self, frames: &[Frame]) -> Option<Setup> {
        let mut best = (SETTLE_BLOCKS - 1, None);
        let mut fec = std::mem::take(&mut self.fec);
        for variant in Variant::ALL {
            for inverted in [false, true] {
                let mut ok = 0;
                for f in frames {
                    let Some(t) = self.tables_of(variant).iter().find(|t| t.level == f.level)
                    else {
                        continue;
                    };
                    let d = f.data_symbols(inverted);
                    if let Some(o) = fec.block(&d[..t.fecsy], t) {
                        ok += usize::from(o.decoded);
                        self.view.best_agreement = self.view.best_agreement.max(o.agreement);
                    }
                }
                if ok > best.0 {
                    best = (ok, Some(Setup { variant, inverted }));
                }
            }
        }
        self.fec = fec;
        best.1
    }

    fn decode(&mut self, frames: &[Frame]) {
        self.view.frames += frames.len() as u64;
        self.view.esn0_db = frames.iter().map(|f| f.esn0_db).sum::<f32>() / frames.len() as f32;
        let count = |l: &str| frames.iter().filter(|f| f.level == l).count();
        self.view.level = f80t1q::Q_LEVELS
            .iter()
            .max_by_key(|l| count(l))
            .map(|l| l.to_string());
        self.view.best_agreement = 0.0;
        if self.setup.is_none() {
            self.setup = self.settle(frames);
        }
        let inverted = self.setup.is_some_and(|s| s.inverted);
        if let Some(f) = frames.last() {
            self.view.constellation = f.data_symbols(inverted);
        }
        let Some(setup) = self.setup else { return };

        let which = usize::from(setup.variant != Variant::ALL[0]);
        let mut ok = 0u64;
        for f in frames {
            for b in self.fec.frame(f, &self.tables[which], inverted) {
                self.view.best_agreement = self.view.best_agreement.max(b.agreement);
                if b.decoded {
                    ok += 1;
                    self.take_block(&b);
                }
            }
        }
        self.view.blocks_ok += ok;
        self.view.locked = true;
        self.view.variant = Some(setup.variant.name().into());
        self.no_block = if ok > 0 { 0 } else { self.no_block + 1 };
        if self.no_block >= LOSS_ROUNDS {
            self.unlock();
        }
        self.view.sdu_counts = self.sdus.iter().map(|(k, v)| (k.to_string(), *v)).collect();
        self.view.avp_types = self.avps.iter().map(|(k, v)| (k.clone(), *v)).collect();
        self.view.beam_map = self.beams.iter().map(|(k, v)| (*k, v.clone())).collect();
        self.view.ret_channels = self.channels.iter().copied().collect();
    }

    /// One block's payload: look for the PDUs it completes.
    fn take_block(&mut self, b: &BlockOut) {
        if self.view.crc_pdus == 0 {
            let room = RAW_CAP.saturating_sub(self.view.raw_payload.len());
            let n = room.min(b.payload.len());
            self.view.raw_payload.extend_from_slice(&b.payload[..n]);
        }
        self.tail.push(&b.payload);
        for (at, len) in self.scan.push(&b.payload) {
            let i = at - self.tail.base();
            let pdu = self.tail.data()[i..i + len].to_vec();
            self.take_pdu(pdu);
        }
        // the scanner leaves a place undecided for at most MAX_PDU bytes
        self.tail
            .trim_before(self.tail.end().saturating_sub(MAX_PDU));
    }

    /// One CRC-valid PDU, counted once.
    fn take_pdu(&mut self, pdu: Vec<u8>) {
        let v = &mut self.view;
        v.crc_pdus += 1;
        v.raw_payload = Vec::new();
        if pdu[0] != 0xC9 {
            return;
        }
        v.broadcast += 1;
        for s in per::decode_pdu(&pdu).unwrap_or_default() {
            *self.sdus.entry(s.kind.name()).or_default() += 1;
            match s.kind {
                SduType::BulletinBoard if s.long => {
                    if let Some(bb) = per::decode_bulletin(&s.payload) {
                        v.rnc_id = Some(bb.rnc_id);
                        v.net_ver = Some(bb.net_ver);
                        v.spot_beam_id = bb.spot_beam_id;
                        v.frame_no = Some(bb.frame_no);
                    }
                }
                SduType::SpotBeamMap if s.long => {
                    for b in per::decode_spot_beam_map(&s.payload).unwrap_or_default() {
                        self.beams.insert(b.id, b.vertices);
                    }
                }
                SduType::ReturnSchedule => {
                    if let Some(rc) = per::decode_return_schedule(&s.payload) {
                        self.channels.insert(rc.channel_index);
                    }
                }
                SduType::StatusAckList => {
                    let n = per::decode_status_ack_list(&s.payload).map_or(0, |a| a.len());
                    v.status_acks += n as u64;
                }
                SduType::AvpList => {
                    for a in per::decode_avp_list(&s.payload).unwrap_or_default() {
                        let name = match a.name() {
                            Some(n) => n.to_string(),
                            None => format!("avp-{}-len{}", a.atype, a.len()),
                        };
                        *self.avps.entry(name).or_default() += 1;
                    }
                }
                SduType::SystemInfoIndex => {
                    if let Some(si) = per::decode_system_info_index(&s.payload) {
                        v.sysinfo_parts = si.parts_present;
                        v.sysinfo_elements = si
                            .elements
                            .iter()
                            .map(|e| {
                                let ver = match e.instances {
                                    Some(i) => format!("v{} i{i}", e.version),
                                    None => format!("v{}", e.version),
                                };
                                (e.name.to_string(), ver)
                            })
                            .collect();
                    }
                }
                _ => {}
            }
        }
        if self.seen.insert(pdu.clone()) {
            let kept = Arc::make_mut(&mut v.broadcast_pdus);
            kept.push_back(pdu);
            if kept.len() > KEPT_PDUS
                && let Some(old) = kept.pop_front()
            {
                self.seen.remove(&old);
            }
        }
    }

    fn message(&self) -> String {
        let v = &self.view;
        let level = v.level.as_deref().unwrap_or("?");
        if v.tables_missing {
            let sync = if v.sync_locked {
                format!("sync at {level}, but ")
            } else {
                String::new()
            };
            return format!(
                "{sync}ETSI Annex C tables not found: put them beside DecSAT or set DECSAT_BGAN_ANNEX"
            );
        }
        if !v.sync_locked {
            return "searching for an F80T1Q carrier…".into();
        }
        if !v.locked {
            return format!(
                "sync at {level}, no block decoded: Es/N0 {:.1} dB, best FEC agreement {:.2} (0.50 is chance)",
                v.esn0_db, v.best_agreement
            );
        }
        format!(
            "F80T1Q-{} at {level}: {} frames, {} blocks, {} CRC-valid BCtPDUs ({} broadcast)",
            v.variant.as_deref().unwrap_or("?"),
            v.frames,
            v.blocks_ok,
            v.crc_pdus,
            v.broadcast
        )
    }

    pub fn locked(&self) -> bool {
        self.view.locked
    }

    pub fn view(&self) -> NarrowView {
        self.view.clone()
    }

    /// Symbols and payload bytes held, for the tests.
    #[doc(hidden)]
    pub fn held(&self) -> (usize, usize) {
        (self.buf.len(), self.tail.data().len())
    }
}
