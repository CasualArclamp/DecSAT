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
#[derive(Clone, Default)]
pub struct NarrowView {
    pub locked: bool,
    pub frames: u64,
    pub blocks_ok: u64,
    pub crc_pdus: u64,
    pub broadcast: u64,
    pub message: String,
    pub constellation: Vec<C32>,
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
