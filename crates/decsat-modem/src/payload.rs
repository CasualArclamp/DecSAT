// made by CasualArclamp
//! What a modem's data bits carry: a synchronous serial stream with no
//! framing of its own, typically HDLC frames (IP over a VSAT link) or an
//! MPEG transport stream, often scrambled for energy dispersal. Neither the
//! format nor the scrambler is signalled, so both are found by trying each
//! candidate on a stretch of data and keeping the one under which frames
//! check out: HDLC frames whose FCS is right, TS packets whose sync bytes
//! recur every 188 bytes, E1 frames whose alignment signal recurs every 512
//! bits (an E1 carried transparently, see [`crate::e1`]), or Comtech
//! Drop & Insert++ frames (see [`crate::dandi`]), or BSC blocks whose BCC
//! checks (see [`crate::bsc`]), or Comtech EDMAC frames (see
//! [`crate::edmac`]; the bridged Ethernet inside, [`crate::ethblock`],
//! found once they are). A format that frames the
//! whole stream (TS, E1, D&I++) must account for at least half of it: three
//! TS sync bytes in a row turn up by chance in a long enough listen.
//!
//! The scramblers tried are the RCV-20x's polynomial 1 + x² + x³ + x⁹ + x¹²
//! (as a self-synchronising descrambler, either way round, and additive per
//! frame, Fibonacci or Galois), and the self-synchronising ones of ITU-T
//! V.35 (taps 3, 20, without its 32-bit run counter) and V.29/V.27 (taps
//! 18, 23) — each with and without differential decoding first (IESS-308/309
//! modems differentially encode ahead of the convolutional encoder to
//! resolve its phase ambiguity; differential decoding and a
//! self-synchronising descrambler commute, so the order does not matter).
//! Beside these fixed ones, [`crate::scrambler::search_phases`] tries every
//! phase of a few additive registers restarted each frame (any preset, any
//! wiring) and hands on the phases that stand out; and a descrambler the
//! user sets ([`PayloadRx::with_descrambler`]) replaces the whole search.
//!
//! **Rail skew** (opt-in, [`PayloadRx::with_rail_skews`]): one Q-Flex
//! FastLink site (ASA192 MSO-BN, 2026-10-11) sends its data with the odd
//! bits of each pair — the Q rail of a QPSK data symbol — two pairs later
//! than the even bits they belong with, across codeword and frame
//! boundaries alike; another Q-Flex (qflex_3) sends them together. Nothing
//! in the FEC shows it: the code bits are right, the data stream is merely
//! sheared. So the search also tries the unscrambled data with either rail
//! held back by up to [`RAIL_SKEWS`] pairs, and a framing must confirm it.

use std::collections::VecDeque;

use crate::bsc::BscRx;
use crate::dandi::{DiPlusRx, DiPlusStats};
use crate::e1::{E1Rx, TIMESLOTS};
use crate::edmac::{EdmacRx, EdmacStats};
use crate::ethblock::{EthBlockRx, EthBlockStats};
use crate::ibs::IbsRx;
use crate::paradise::EscRx;
use crate::scrambler::{Additive, Lfsr, PhaseHit, Reset, Spec, Stage, Wiring, search_phases};
use crate::slotpkt::SlotRx;
use crate::tpc2964::{PERIOD, PRESET, additive_sequence_from};

mod edmac_data;

/// How the data might be scrambled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Descrambler {
    None,
    /// Self-synchronising: out = in ⊕ in[n−t₁] ⊕ in[n−t₂] … for the taps.
    SelfSync(&'static [usize]),
    /// The additive (2,3,9,12)/475h sequence, restarted every frame (see
    /// [`additive_sequence`](crate::tpc2964::additive_sequence) for `last`
    /// and `reversed`); `early`: the frame's first data bit takes the
    /// sequence's last bit, the one before its first (Comtech TPC 7/8's
    /// data; tpc_2964's start on the first).
    Additive {
        last: bool,
        reversed: bool,
        early: bool,
    },
    /// The same polynomial as a Galois register (x¹² + x⁹ + x³ + x² + 1),
    /// preset 475h (`reversed`: LSB first), restarted every frame.
    Galois {
        reversed: bool,
    },
    /// A phase of a register in [`crate::scrambler::SEARCH`] that the phase
    /// search found, restarted every frame.
    Phase {
        poly: u8,
        offset: u16,
        invert: bool,
    },
    /// The user's descrambler: index into [`PayloadRx`]'s stages.
    User(u8),
}

const SELF_SYNC: [&[usize]; 4] = [&[2, 3, 9, 12], &[3, 9, 10, 12], &[3, 20], &[18, 23]];

impl Descrambler {
    pub fn all() -> Vec<Descrambler> {
        let mut v = vec![Descrambler::None];
        v.extend(SELF_SYNC.iter().map(|&t| Descrambler::SelfSync(t)));
        for early in [false, true] {
            for last in [false, true] {
                for reversed in [false, true] {
                    v.push(Descrambler::Additive {
                        last,
                        reversed,
                        early,
                    });
                }
            }
        }
        v.extend([false, true].map(|reversed| Descrambler::Galois { reversed }));
        v
    }

    /// The descrambler from [`crate::scrambler`] that this one is, if any
    /// (`user`: the user's stages).
    fn stage(&self, user: &[Stage]) -> Option<Stage> {
        match *self {
            Descrambler::Galois { reversed } => {
                let l = Lfsr::new(
                    &crate::tpc2964::TAPS,
                    Wiring::Galois,
                    true,
                    PRESET as u64,
                    reversed,
                )
                .expect("valid taps");
                Some(Stage::Additive(Additive::new(l, Reset::Frame, 0, false)))
            }
            Descrambler::Phase {
                poly,
                offset,
                invert,
            } => Some(Stage::Additive(
                PhaseHit {
                    poly: poly as usize,
                    offset: offset as usize,
                    diff: false,
                    invert,
                    z: 0.0,
                }
                .stage(),
            )),
            Descrambler::User(i) => user.get(i as usize).cloned(),
            _ => None,
        }
    }

    pub fn describe(&self) -> String {
        match self {
            Descrambler::None => "not scrambled".into(),
            Descrambler::SelfSync(t) => format!(
                "self-synchronising descrambler, taps {}",
                t.iter()
                    .map(|t| t.to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Descrambler::Additive {
                last,
                reversed,
                early,
            } => format!(
                "additive (2,3,9,12)/475h per frame, output {}, preset {}{}",
                if *last { "stage 12" } else { "feedback" },
                if *reversed { "reversed" } else { "as written" },
                if *early { ", one bit early" } else { "" }
            ),
            Descrambler::Phase { .. } => format!(
                "{} (phase found by search)",
                self.stage(&[]).expect("a stage").describe()
            ),
            Descrambler::User(i) => format!("the descrambler set, reading {i}"),
            Descrambler::Galois { .. } => self.stage(&[]).expect("a stage").describe(),
        }
    }

    /// As [`Descrambler::describe`], naming the user's stages.
    fn describe_with(&self, user: &[Stage]) -> String {
        match self {
            Descrambler::User(_) => match self.stage(user) {
                Some(s) => format!("{} (set by the user)", s.describe()),
                None => self.describe(),
            },
            _ => self.describe(),
        }
    }
}

/// Phase-search hits handed to the probe, at most.
const PHASE_HITS: usize = 4;
/// Probes between phase searches once [`PROBE_MAX`] frames are held (the
/// search costs a few framers' worth); before, every probe searches.
const PHASE_EVERY: usize = 16;
/// Decoded frames the phase search looks at, at most.
const PHASE_FRAMES: usize = 8;

/// Rail skews tried, in bit pairs: the odd bits sent this many pairs after
/// the even ones (before, if negative). Seen live: +2.
const RAIL_SKEWS: [i8; 6] = [2, -2, 1, -1, 3, -3];

/// A [`Descrambler`] with its state, after an optional differential
/// decoder, after undoing an optional rail skew.
#[derive(Clone)]
struct Running {
    kind: Descrambler,
    /// Differential decoding first: out = in ⊕ the previous in.
    diff: bool,
    last: u8,
    /// Self-synchronising: the last received bits, newest in bit 0.
    history: u32,
    /// Additive: the per-frame sequence.
    seq: Vec<u8>,
    /// A descrambler from [`crate::scrambler`] (Galois, a phase found, the
    /// user's).
    stage: Option<Stage>,
    /// Rail skew to undo (see [`RAIL_SKEWS`]); 0 for none.
    skew: i8,
    /// The early rail's bits, held back `|skew|` pairs (oldest first).
    held_rail: VecDeque<u8>,
    /// The next bit is the odd one of its pair (frames may be odd in length).
    odd: bool,
}

impl Running {
    fn new(kind: Descrambler, diff: bool, skew: i8, frame_len: usize, user: &[Stage]) -> Self {
        let seq = match kind {
            Descrambler::Additive {
                last,
                reversed,
                early,
            } => additive_sequence_from(
                last,
                reversed,
                if early { PERIOD - 1 } else { 0 },
                frame_len,
            ),
            _ => Vec::new(),
        };
        Running {
            kind,
            diff,
            last: 0,
            history: 0,
            seq,
            stage: kind.stage(user),
            skew,
            // `VecDeque::from(vec)` makes a ring buffer from a Vec: here
            // |skew| zeros stand in until the early rail's first bits are
            // due.
            held_rail: VecDeque::from(vec![0; skew.unsigned_abs() as usize]),
            odd: false,
        }
    }

    /// Descramble one frame's bits in place.
    fn frame(&mut self, bits: &mut [u8]) {
        if self.skew != 0 {
            // Odd bits late (skew > 0): hold each even bit back to meet its
            // partner; odd bits early: hold the odd ones.
            let hold_odd = self.skew < 0;
            for b in bits.iter_mut() {
                if self.odd == hold_odd {
                    self.held_rail.push_back(*b);
                    *b = self.held_rail.pop_front().unwrap_or(0);
                }
                self.odd = !self.odd;
            }
        }
        if self.diff {
            for b in bits.iter_mut() {
                let x = *b;
                *b ^= self.last;
                self.last = x;
            }
        }
        match self.kind {
            Descrambler::None => {}
            Descrambler::SelfSync(taps) => {
                for b in bits.iter_mut() {
                    let x = *b;
                    let mut y = x;
                    for &t in taps {
                        y ^= ((self.history >> (t - 1)) & 1) as u8;
                    }
                    self.history = (self.history << 1) | x as u32;
                    *b = y;
                }
            }
            Descrambler::Additive { .. } => {
                for (b, s) in bits.iter_mut().zip(&self.seq) {
                    *b ^= s;
                }
            }
            Descrambler::Galois { .. } | Descrambler::Phase { .. } | Descrambler::User(_) => {
                if let Some(st) = self.stage.as_mut() {
                    st.start_frame();
                    st.descramble(bits);
                }
            }
        }
    }
}

/// HDLC deframing (ISO/IEC 13239): flags 7Eh, zero-bit stuffing, bytes
/// sent LSB first, a 16- or 32-bit FCS.
#[derive(Clone, Default)]
pub struct Hdlc {
    ones: u32,
    bits: Vec<u8>,
    /// Between flags (not aborted, not overlong).
    open: bool,
    pub good: u64,
    pub bad: u64,
    /// Flags seen, and flags immediately following another flag. Neither
    /// counter implies that a packet's FCS passed.
    pub flags: u64,
    pub idle_flags: u64,
}

/// Which FCS a frame carried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fcs {
    Crc16,
    Crc32,
    /// None: whole Ethernet frames from the packet blocks inside EDMAC
    /// framing ([`crate::ethblock`]), delimited by length and pointer.
    None,
}

/// The longest frame taken, in bits.
const HDLC_MAX: usize = 9000 * 8;

fn crc16_x25(data: &[u8]) -> u16 {
    let mut c = 0xFFFFu16;
    for &b in data {
        c ^= b as u16;
        for _ in 0..8 {
            c = if c & 1 != 0 {
                (c >> 1) ^ 0x8408
            } else {
                c >> 1
            };
        }
    }
    c
}

fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 {
                (c >> 1) ^ 0xEDB8_8320
            } else {
                c >> 1
            };
        }
    }
    c
}

impl Hdlc {
    /// Push bits; each frame whose FCS checks goes to `out` without its FCS.
    pub fn push(&mut self, bits: &[u8], out: &mut Vec<(Vec<u8>, Fcs)>) {
        for &b in bits {
            if b == 1 {
                self.ones = self.ones.saturating_add(1);
                if self.ones > 6 {
                    // Abort (or idle ones): drop the frame until a flag.
                    self.open = false;
                    self.bits.clear();
                    continue;
                }
                self.bits.push(1);
            } else {
                match self.ones {
                    6 => {
                        // A flag, 01111110: its first seven bits went in.
                        let n = self.bits.len().saturating_sub(7);
                        self.bits.truncate(n);
                        self.flags += 1;
                        if self.open && self.bits.is_empty() {
                            self.idle_flags += 1;
                        }
                        if self.open {
                            self.close(out);
                        }
                        self.bits.clear();
                        self.open = true;
                    }
                    5 => {} // a stuffed zero
                    _ => self.bits.push(0),
                }
                self.ones = 0;
            }
            if self.bits.len() > HDLC_MAX {
                self.open = false;
                self.bits.clear();
            }
        }
    }

    fn close(&mut self, out: &mut Vec<(Vec<u8>, Fcs)>) {
        if self.bits.is_empty() {
            return; // back-to-back flags
        }
        if !self.bits.len().is_multiple_of(8) || self.bits.len() < 6 * 8 {
            self.bad += 1;
            return;
        }
        let bytes: Vec<u8> = self
            .bits
            .as_chunks::<8>()
            .0
            .iter()
            .map(|c| c.iter().rev().fold(0u8, |a, &b| (a << 1) | b))
            .collect();
        if crc16_x25(&bytes) == 0xF0B8 {
            self.good += 1;
            out.push((bytes[..bytes.len() - 2].to_vec(), Fcs::Crc16));
        } else if crc32(&bytes) == 0xDEBB_20E3 {
            self.good += 1;
            out.push((bytes[..bytes.len() - 4].to_vec(), Fcs::Crc32));
        } else {
            self.bad += 1;
        }
    }
}

/// The self-synchronising scrambler that [`Descrambler::SelfSync`] undoes:
/// out = in ⊕ out[n−t₁] ⊕ out[n−t₂] …. For test signals.
pub struct SelfSyncScrambler {
    taps: &'static [usize],
    history: u32,
}

impl SelfSyncScrambler {
    pub fn new(taps: &'static [usize]) -> Self {
        SelfSyncScrambler { taps, history: 0 }
    }

    pub fn scramble(&mut self, bits: &mut [u8]) {
        for b in bits.iter_mut() {
            let mut y = *b;
            for &t in self.taps {
                y ^= ((self.history >> (t - 1)) & 1) as u8;
            }
            self.history = (self.history << 1) | y as u32;
            *b = y;
        }
    }
}

/// HDLC framing of `data` (LSB first, zero-bit stuffed, FCS-16, a flag
/// before and after): for tests and test signals.
pub fn hdlc_frame(data: &[u8], out: &mut Vec<u8>) {
    let flag = |out: &mut Vec<u8>| out.extend([0, 1, 1, 1, 1, 1, 1, 0]);
    flag(out);
    let fcs = !crc16_x25(data);
    let mut ones = 0;
    for &byte in data.iter().chain(&fcs.to_le_bytes()) {
        for i in 0..8 {
            let b = (byte >> i) & 1;
            out.push(b);
            if b == 1 {
                ones += 1;
                if ones == 5 {
                    out.push(0);
                    ones = 0;
                }
            } else {
                ones = 0;
            }
        }
    }
    flag(out);
}

/// MPEG-TS packet alignment on a bit stream, at any bit offset: found
/// where 47h starts three bytes 188 apart, then followed packet by packet
/// until the sync byte has been missing three times running.
#[derive(Clone, Default)]
pub struct TsAlign {
    bits: Vec<u8>,
    locked: bool,
    misses: u32,
    pub packets: u64,
    /// Packets whose sync byte was there (the rest were passed through a
    /// miss or two).
    pub synced: u64,
}

/// Synced packets the payload search wants before it calls the data a
/// transport stream: three lock the aligner, and three chance sync bytes
/// 188 bytes apart turn up in ~4 % of a search's 4-frame looks over all
/// its descramblings — a live D&I++ voice carrier was once read as TS so.
const TS_FOUND: u64 = 6;

const TS_BITS: usize = 188 * 8;

fn byte_at(bits: &[u8], at: usize) -> u8 {
    bits[at..at + 8].iter().fold(0u8, |a, &b| (a << 1) | b)
}

impl TsAlign {
    pub fn push(&mut self, bits: &[u8], out: &mut Vec<[u8; 188]>) {
        self.bits.extend_from_slice(bits);
        let mut at = 0;
        loop {
            if self.locked {
                if at + TS_BITS > self.bits.len() {
                    break;
                }
                if byte_at(&self.bits, at) == 0x47 {
                    self.misses = 0;
                    self.synced += 1;
                } else {
                    self.misses += 1;
                    if self.misses >= 3 {
                        self.locked = false;
                        at += 1;
                        continue;
                    }
                }
                let mut p = [0u8; 188];
                for (i, v) in p.iter_mut().enumerate() {
                    *v = byte_at(&self.bits, at + 8 * i);
                }
                p[0] = 0x47;
                out.push(p);
                self.packets += 1;
                at += TS_BITS;
            } else {
                if at + 2 * TS_BITS + 8 > self.bits.len() {
                    break;
                }
                if (0..3).all(|k| byte_at(&self.bits, at + k * TS_BITS) == 0x47) {
                    self.locked = true;
                    self.misses = 0;
                } else {
                    at += 1;
                }
            }
        }
        self.bits.drain(..at);
    }
}

/// What the label says of an HDLC line chosen while it carried nothing but
/// flags (removed once frames come).
const IDLE_FLAGS: &str = ": idle flags only so far";
/// EDMAC's label, and what it says until the data inside are known.
const EDMAC: &str = "Comtech EDMAC framing (21/20)";
const PACKETS_WAIT: &str = ", data inside not known yet";
const PACKETS: &str = " → bridged Ethernet in 258-byte packet blocks";

/// What the data were found to carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Hdlc,
    Ts,
    E1,
    /// Comtech Drop & Insert++.
    DiPlus,
    /// Paradise closed network plus ESC.
    ParadiseEsc,
    /// Intelsat IBS/SMS framing (IESS-309): 128-bit frames, one overhead
    /// octet and 120 data bits (see [`crate::ibs`]).
    Ibs,
    /// 64 kbit/s timeslots in HDLC packets, on an inverted line (the
    /// multi-radio Comtech sites; see [`crate::slotpkt`]).
    Slots,
    /// IBM bisync blocks (see [`crate::bsc`]): the PH-ML radar feed.
    Bsc,
    /// Comtech EDMAC framing, 21/20 (see [`crate::edmac`]); inside it,
    /// bridged Ethernet in packet blocks ([`crate::ethblock`]) or HDLC.
    Edmac,
    /// No framing known, but the descrambled data are mostly an idle fill
    /// (constant, 1010… or a repeated byte): the scrambler is found even
    /// though what the data carry is not.
    Idle,
    /// MPEG audio frames (a programme feed sent straight over the modem).
    MpegAudio,
}

/// The data of one frame, made useful.
#[derive(Default)]
pub struct PayloadOut {
    /// HDLC frames that checked, without their FCS.
    pub frames: Vec<(Vec<u8>, Fcs)>,
    pub ts: Vec<[u8; 188]>,
    /// E1 frames: 32 timeslot bytes each.
    pub e1: Vec<[u8; TIMESLOTS]>,
    /// IBS at n × 64 kbit/s (E1-shaped frames, scrambled): the data octets
    /// descrambled, 30 a frame ([`crate::ibssync`]).
    pub ibs_data: Vec<u8>,
    /// D&I++ timeslot bytes, in order.
    pub dandi: Vec<u8>,
    /// Timeslots from HDLC packets: (timeslot, its octets), in order.
    pub slots: Vec<(u8, Vec<u8>)>,
    /// BSC blocks whose BCC checked.
    pub bsc: Vec<crate::bsc::Block>,
    /// Paradise closed network plus ESC: the data bits and the ESC bits
    /// (0/1) with the overhead taken out.
    pub inner: Vec<u8>,
    /// Live EDMAC user bits, one byte (0/1) per bit, after polarity
    /// correction and overhead removal, before any inner descrambler.
    pub user_bits: Vec<u8>,
    pub esc: Vec<u8>,
    /// The descrambled data, MSB first, while the format is unknown or for
    /// recording.
    pub raw: Vec<u8>,
    /// MPEG audio frames, whole (header first).
    pub mpa: Vec<Vec<u8>>,
}

impl PayloadOut {
    pub fn clear(&mut self) {
        self.frames.clear();
        self.ts.clear();
        self.e1.clear();
        self.ibs_data.clear();
        self.dandi.clear();
        self.slots.clear();
        self.bsc.clear();
        self.inner.clear();
        self.user_bits.clear();
        self.esc.clear();
        self.raw.clear();
        self.mpa.clear();
    }
}

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PayloadStats {
    /// Found, and how: e.g. "HDLC (FCS-16), not scrambled".
    pub found: Option<String>,
    pub hdlc_good: u64,
    /// Rejected segments between flags, including malformed or short frames.
    pub hdlc_bad: u64,
    #[serde(default)]
    pub hdlc_flags: u64,
    #[serde(default)]
    pub hdlc_idle_flags: u64,
    /// Inner descrambler supported by HDLC FCS/idle evidence. Modem
    /// framing alone cannot establish this.
    #[serde(default)]
    pub edmac_descrambler: Option<String>,
    pub ts_packets: u64,
    /// E1 framing, when that is what the data are.
    pub e1: Option<crate::e1::E1Stats>,
    /// E1-shaped frames: whether they are IBS-scrambled, and the multiframe.
    pub ibs_sync: Option<crate::ibssync::SyncStats>,
    /// E1-shaped frames on a link too slow for an E1: IBS, and its 64 kbit/s
    /// channels (see [`ibs_channels`]).
    pub ibs_channels: Option<u8>,
    /// MPEG audio frames, when that is what the data are.
    pub mpa: Option<crate::mpa::MpaStats>,
    /// D&I++ framing, likewise.
    pub dandi: Option<DiPlusStats>,
    /// Paradise closed network plus ESC framing, likewise.
    pub paradise: Option<crate::paradise::EscStats>,
    /// Times the format was searched for again after its framing was
    /// lost for good (a slip that changed how the rails line up).
    pub reprobes: u64,
    /// IBS framing, likewise.
    pub ibs: Option<crate::ibs::IbsStats>,
    /// Timeslots in HDLC packets, likewise.
    pub slots: Option<crate::slotpkt::SlotStats>,
    /// BSC blocks, likewise.
    pub bsc: Option<crate::bsc::BscStats>,
    /// EDMAC framing, likewise; the packet blocks inside it, once found.
    pub edmac: Option<EdmacStats>,
    pub packets: Option<EthBlockStats>,
    /// Frames of data looked at before deciding (or so far).
    pub probed: u64,
}

/// Frames of data gathered before probing, and the most kept.
const PROBE_MIN: usize = 4;
const PROBE_MAX: usize = 32;
/// Long modem frames to observe before choosing among outer readings,
/// regardless of the FEC block size (TPC 2964 or the larger TPC 7/8).
const EDMAC_LONG_PROBE_FRAMES: u64 = 12;
/// Modem frames the chosen Paradise framing may stay lost before the format
/// is searched for again (it realigns itself within a few groups when the
/// rails still line up as they did).
const REPROBE_AFTER: usize = 2;
/// Checked units (HDLC frames, TS packets) needed to decide.
const PROBE_UNITS: u64 = 3;
/// Share of descrambled bits repeating the bit 1, 2 or 8 places before
/// (idle fill) that names the scrambler when no framing does: random data
/// sit at 0.5.
const IDLE_SHARE: f64 = 0.75;
/// The share above which the line is nothing but its fill (the
/// descrambler's first bits and the odd error aside): an idle link, not one
/// with bursts between its fill (ASA253 MAL-BN, 15 s of nothing).
const IDLE_ONLY: f64 = 0.99;

/// MPEG audio frames found (each where the last one's length put it, none
/// lost) that name the format: a fill pattern broken by the odd random byte
/// can make a few chance headers line up, never without misses.
const MPA_FOUND: u64 = 6;

/// What the E1 format is called until its frames turn out to be IBS's.
const E1_FOUND: &str = "E1 (G.704 framing)";

/// An E1's line rate. IBS (IESS-309) at n × 64 kbit/s sends the same
/// G.704-shaped frames — timeslots 0 and 16 its 1/15 overhead — at the data
/// rate × 16/15 / 256 a second, so a link that carries them slower than an
/// E1 is an IBS link, not an E1 (an idle 3 × 64k one at 204.8 kbit/s, TPC
/// 7/8 at 12332.3 MHz on Intelsat 19, was taken for an E1 and so for a
/// CDM-600L's voice).
const E1_BPS: f64 = 2_048_000.0;

/// The 64 kbit/s channels in an IBS link whose data rate (overhead
/// included) is `bps`, when that is too slow for an E1: n × 64k × 16/15,
/// so 29 channels at most — 30 is an E1's own rate, which says nothing.
pub fn ibs_channels(bps: f64) -> Option<u8> {
    (bps > 0.0 && bps < 0.98 * E1_BPS)
        .then(|| (bps * 15.0 / 16.0 / 64e3).round().clamp(1.0, 29.0) as u8)
}

/// What E1-shaped frames are: an E1, or IBS at n × 64 kbit/s — as the data
/// rate says (`channels`), or the IBS synchronous scrambler on them.
fn e1_label(channels: Option<u8>, scrambled: bool) -> String {
    let n = channels.map_or_else(|| "n".to_string(), |n| n.to_string());
    match (channels, scrambled) {
        (None, false) => E1_FOUND.into(),
        (_, true) => {
            format!("IBS {n} × 64 kbit/s (G.704-shaped framing, IESS-309 synchronous scrambler)")
        }
        (Some(_), false) => format!("IBS {n} × 64 kbit/s (G.704-shaped framing, IESS-309)"),
    }
}

/// Whether `n` beats `best` by a clear margin (1/16).
fn n_beats(n: u64, best: u64) -> bool {
    n > best + best / 16
}

/// Finds the descrambler and format of a modem's data, then follows them.
pub struct PayloadRx {
    frame_len: usize,
    held: Vec<Vec<u8>>,
    /// Beside each held frame: its FEC failed, so its bits are left out of
    /// the fill share (one garbled frame on an idle link is no burst).
    held_failed: Vec<bool>,
    chosen: Option<(Running, Format)>,
    hdlc: Hdlc,
    ts: TsAlign,
    e1: E1Rx,
    /// The E1 framer's frames, before they are judged IBS or E1, and the
    /// alignments it had lost when last looked at.
    e1_frames: Vec<[u8; TIMESLOTS]>,
    e1_losses: u64,
    ibs_sync: crate::ibssync::SyncDescrambler,
    mpa: crate::mpa::MpaRx,
    dandi: DiPlusRx,
    paradise: EscRx,
    ibs: IbsRx,
    slots: SlotRx,
    bsc: BscRx,
    edmac: EdmacRx,
    edmac_data: edmac_data::UserRx,
    packets: EthBlockRx,
    /// HDLC on an inverted line, inside EDMAC framing.
    hdlc_inverted: Hdlc,
    /// Also try the unscrambled data with its rails skewed.
    rail_skews: bool,
    /// The link's data rate, when the caller knows it (E1 or IBS).
    data_bps: Option<f64>,
    /// How E1-shaped frames were found (the label's descrambling part), for
    /// naming them again as more is known.
    e1_how: String,
    /// Modem frames in a row the chosen framing has been lost (Paradise).
    lost_frames: usize,
    /// Bits not yet packed into `raw` bytes.
    raw_bits: Vec<u8>,
    /// The user's descrambler, every way it leaves open; empty to search.
    user: Vec<Stage>,
    /// The user's descrambler when it leaves nothing open: the data go
    /// out descrambled by it while the format is not known yet.
    user_raw: Option<Stage>,
    /// The phase search's latest hits, and probes until it runs again.
    phase_hits: Vec<PhaseHit>,
    phase_age: usize,
    pub stats: PayloadStats,
}

impl PayloadRx {
    /// Data bits per modem frame, as made.
    pub fn frame_len(&self) -> usize {
        self.frame_len
    }

    /// `frame_len`: data bits per modem frame (additive scramblers restart
    /// each frame).
    pub fn new(frame_len: usize) -> Self {
        PayloadRx {
            frame_len,
            rail_skews: false,
            data_bps: None,
            e1_how: String::new(),
            lost_frames: 0,
            held: Vec::new(),
            held_failed: Vec::new(),
            chosen: None,
            hdlc: Hdlc::default(),
            ts: TsAlign::default(),
            e1: E1Rx::new(),
            e1_frames: Vec::new(),
            e1_losses: 0,
            ibs_sync: crate::ibssync::SyncDescrambler::new(),
            mpa: crate::mpa::MpaRx::new(),
            dandi: DiPlusRx::new(),
            paradise: EscRx::new(),
            ibs: IbsRx::new(),
            slots: SlotRx::new(),
            bsc: BscRx::new(),
            edmac: EdmacRx::new().with_validator(edmac_data::framing_score),
            edmac_data: edmac_data::UserRx::default(),
            packets: EthBlockRx::new(),
            hdlc_inverted: Hdlc::default(),
            raw_bits: Vec::new(),
            user: Vec::new(),
            user_raw: None,
            phase_hits: Vec::new(),
            phase_age: 0,
            stats: PayloadStats::default(),
        }
    }

    /// Use this descrambler (see [`crate::scrambler::Spec`]) instead of
    /// searching for one; what it leaves open (a register's wiring, say)
    /// is still searched. `None` searches as usual. Builder style.
    pub fn with_descrambler(mut self, spec: Option<&Spec>) -> Self {
        self.user = spec.map_or_else(Vec::new, Spec::stages);
        self.user_raw = (self.user.len() == 1).then(|| self.user[0].clone());
        self
    }

    /// Also look for the data with its odd and even bits skewed (see the
    /// module notes): for FastLink, whose data pairs are QPSK symbols.
    /// Builder style: `PayloadRx::new(n).with_rail_skews()`.
    pub fn with_rail_skews(mut self) -> Self {
        self.rail_skews = true;
        self
    }

    /// The link's data rate (bit/s), which tells IBS's G.704-shaped frames
    /// from an E1's.
    pub fn set_data_rate(&mut self, bps: f64) {
        self.data_bps = Some(bps);
    }

    pub fn push(&mut self, frame: &[u8], out: &mut PayloadOut) {
        self.push_frame(frame, true, out);
    }

    /// As [`PayloadRx::push`], for a frame the FEC did (`decoded`) or did
    /// not correct.
    pub fn push_frame(&mut self, frame: &[u8], decoded: bool, out: &mut PayloadOut) {
        if self.chosen.is_some() {
            self.follow(frame.to_vec(), out, true);
            // Framing lost for whole modem frames: the rails may line up
            // differently since a slip (a weak 276 kBd Q-Flex went from
            // straight to one pair skewed and back): search again.
            if self.lost_frames >= REPROBE_AFTER {
                self.chosen = None;
                self.held.clear();
                self.held_failed.clear();
                self.lost_frames = 0;
                self.stats.reprobes += 1;
            }
            return;
        }
        self.held.push(frame.to_vec());
        self.held_failed.push(!decoded);
        self.stats.probed += 1;
        if self.held.len() > PROBE_MAX {
            self.held.remove(0);
            self.held_failed.remove(0);
        }
        // Unknown so far: pass the data on as it is, or as the user's
        // descrambler makes it.
        match self.user_raw.as_mut() {
            Some(st) => {
                let mut f = frame.to_vec();
                st.start_frame();
                st.descramble(&mut f);
                self.pack(&f, out);
            }
            None => self.pack(frame, out),
        }
        if self.held.len() < PROBE_MIN || !self.held.len().is_multiple_of(PROBE_MIN) {
            return;
        }
        // Score: bits a format accounts for (HDLC: a nominal frame's worth
        // per good frame, so a few good frames win over nothing).
        // (score, descrambler, differential, rail skew, format, FCS,
        // Paradise data octets an overhead octet)
        let mut best: Option<(u64, Descrambler, bool, i8, Format, Fcs, usize)> = None;
        // The timeslot-packet format chosen without its packets — on plain
        // HDLC frames on the inverted line, or its flags alone (a line with
        // nothing on it yet, whatever it will carry) — and the frames that
        // checked on it.
        let mut slots_plain: Option<u64> = None;
        let held_bits: u64 = self.held.iter().map(|f| f.len() as u64).sum();
        // The bits the fill share is counted over: decoded frames' only.
        let fill_bits: u64 = self
            .held
            .iter()
            .zip(&self.held_failed)
            .filter(|&(_, &bad)| !bad)
            .map(|(f, _)| f.len() as u64)
            .sum();
        // The most idle-looking descrambling, should nothing frame.
        let mut idle: Option<(f64, Descrambler, bool)> = None;
        // The idle choice below: nothing but fill, rather than fill between
        // bursts.
        let mut idle_only = false;
        // Plain first: with differential decoding it must do strictly
        // better to win; skewed rails (unscrambled only) last of all.
        let skews: &[i8] = if self.rail_skews { &RAIL_SKEWS } else { &[] };
        // Every phase of the searched additive registers, now and then: the
        // phases that stand out are read after the fixed descramblers (so a
        // fixed one that frames as well keeps its place).
        if self.user.is_empty() {
            if self.phase_age == 0 {
                let frames: Vec<&[u8]> = self
                    .held
                    .iter()
                    .zip(&self.held_failed)
                    .filter(|&(_, &bad)| !bad)
                    .map(|(f, _)| &f[..])
                    .rev()
                    .take(PHASE_FRAMES)
                    .collect();
                self.phase_hits = search_phases(&frames, PHASE_HITS);
                self.phase_age = if self.held.len() < PROBE_MAX {
                    1
                } else {
                    PHASE_EVERY
                };
            }
            self.phase_age -= 1;
        }
        let kinds: Vec<Descrambler> = if self.user.is_empty() {
            Descrambler::all()
        } else {
            (0..self.user.len())
                .map(|i| Descrambler::User(i as u8))
                .collect()
        };
        let found: Vec<(Descrambler, bool, i8)> = self
            .phase_hits
            .iter()
            .map(|h| {
                let kind = Descrambler::Phase {
                    poly: h.poly as u8,
                    offset: h.offset as u16,
                    invert: h.invert,
                };
                (kind, h.diff, 0)
            })
            .collect();
        let readings: Vec<(Descrambler, bool, i8)> = [false, true]
            .into_iter()
            .flat_map(|diff| kinds.iter().map(move |&k| (k, diff, 0)))
            .chain(found)
            .chain(skews.iter().map(|&s| (Descrambler::None, false, s)))
            .collect();
        for (kind, diff, skew) in readings {
            let mut d = Running::new(kind, diff, skew, self.frame_len, &self.user);
            let (mut hdlc, mut ts, mut e1, mut di, mut ib) = (
                Hdlc::default(),
                TsAlign::default(),
                E1Rx::new(),
                DiPlusRx::new(),
                IbsRx::new(),
            );
            // Paradise at every rate seen (k × 20 data octets an overhead
            // octet).
            let mut pes: Vec<EscRx> = crate::paradise::OCTETS
                .iter()
                .map(|&n| EscRx::with_octets(n))
                .collect();
            let mut sl = SlotRx::new();
            let mut slo = Vec::new();
            let mut bs = BscRx::new();
            let mut bso = Vec::new();
            let mut ed = EdmacRx::new().with_validator(edmac_data::framing_score);
            let mut mp = crate::mpa::MpaRx::new();
            let mut mpo = Vec::new();
            // HDLC on the inverted line: differential decoding reads an
            // NRZI line inverted.
            let mut hi = Hdlc::default();
            let mut hio = Vec::new();
            let (mut frames, mut pkts, mut e1f, mut dib, mut ped, mut pee) = (
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
            );
            // Bits equal to the one 1, 2 and 8 places before.
            let mut same = [0u64; 3];
            let mut prev: Vec<u8> = Vec::new();
            // `zip` walks the frames and their flags side by side.
            for (f, &bad) in self.held.iter().zip(&self.held_failed) {
                let mut bits = f.clone();
                d.frame(&mut bits);
                hdlc.push(&bits, &mut frames);
                ts.push(&bits, &mut pkts);
                e1.push(&bits, &mut e1f);
                di.push(&bits, &mut dib);
                for pe in &mut pes {
                    pe.push(&bits, &mut ped, &mut pee);
                    ped.clear();
                    pee.clear();
                }
                ib.push(&bits, &mut ped, &mut pee);
                sl.push(&bits, &mut slo);
                slo.clear();
                bs.push(&bits, &mut bso);
                bso.clear();
                ed.push(&bits, &mut ped, &mut pee);
                mp.push(&bits, &mut mpo);
                mpo.clear();
                let inverted: Vec<u8> = bits.iter().map(|b| b ^ 1).collect();
                hi.push(&inverted, &mut hio);
                hio.clear();
                ped.clear();
                pee.clear();
                prev.extend_from_slice(&bits);
                let n = prev.len();
                for (k, lag) in [1usize, 2, 8].into_iter().enumerate().filter(|_| !bad) {
                    let from = (n - bits.len()).max(lag);
                    same[k] += (from..n).filter(|&i| prev[i] == prev[i - lag]).count() as u64;
                }
                let keep = prev.len().saturating_sub(8);
                prev.drain(..keep);
            }
            let share = same.iter().copied().max().unwrap_or(0) as f64 / fill_bits.max(1) as f64;
            // A skew is only ever taken on a framing's word.
            if skew == 0 && idle.is_none_or(|(s, ..)| share > s) {
                idle = Some((share, kind, diff));
            }
            let fcs = frames.first().map_or(Fcs::Crc16, |f| f.1);
            let framed = |covered: u64| (2 * covered >= held_bits).then_some(covered);
            // The Paradise rate that framed most.
            let (pe_covered, pe_octets) = pes
                .iter()
                .map(|pe| {
                    let good = pe.stats.groups.saturating_sub(pe.stats.faw_errors);
                    let octets = pe.stats.octets;
                    (good * crate::paradise::group_bits(octets) as u64, octets)
                })
                .max()
                .unwrap_or((0, 20));
            let candidates = [
                (
                    (hdlc.good >= PROBE_UNITS).then_some(hdlc.good * 1500),
                    Format::Hdlc,
                ),
                (
                    framed(ts.synced * 1504).filter(|_| ts.synced >= TS_FOUND),
                    Format::Ts,
                ),
                (framed(e1.stats.frames * 256), Format::E1),
                (
                    framed(di.stats.frames * crate::dandi::FRAME as u64),
                    Format::DiPlus,
                ),
                // Groups whose fixed bits checked: a skewed reading still
                // shows half the FAW's bits and coasts through the misses.
                (framed(pe_covered), Format::ParadiseEsc),
                // Its data bits only: an E1's alignment octets (every 512
                // bits) also make a four-frame cycle, and E1 must win that.
                (
                    framed(ib.stats.frames * crate::ibs::DATA as u64),
                    Format::Ibs,
                ),
                // Its packets and the flags between them: a site with
                // nothing to say sends flags alone.
                (
                    framed(sl.covered())
                        .filter(|_| sl.good() >= crate::slotpkt::FOUND || sl.flags() >= 512),
                    Format::Slots,
                ),
                // Plain HDLC on the inverted line: what the timeslot-packet
                // format follows too (its packets, and any other frames).
                (
                    (hi.good >= PROBE_UNITS).then_some(hi.good * 1500),
                    Format::Slots,
                ),
                // Blocks whose BCC checked, scored as HDLC frames are: the
                // line idles between them.
                (
                    (bs.stats.blocks >= crate::bsc::FOUND).then_some(bs.stats.blocks * 1500),
                    Format::Bsc,
                ),
                // Frames whose fixed bits checked.
                (
                    framed(ed.stats.exact_frames * ed.stats.mode.frame_bits() as u64)
                        .map(|n| {
                            n + if ed.payload_evidence() > 0 {
                                held_bits
                            } else {
                                0
                            }
                        })
                        // A self-synchronising reading can momentarily
                        // resemble the headers of an additive-scrambled
                        // idle link. Let several FEC/EDMAC boundaries pass.
                        .filter(|_| {
                            !ed.stats.mode.is_long()
                                || held_bits
                                    >= EDMAC_LONG_PROBE_FRAMES * ed.stats.mode.frame_bits() as u64
                        }),
                    Format::Edmac,
                ),
                // MPEG audio frames, each found where the last one's length
                // said.
                (
                    framed(mp.stats.bits)
                        .filter(|_| mp.stats.frames >= MPA_FOUND && mp.stats.losses == 0),
                    Format::MpegAudio,
                ),
            ];
            for (score, fmt) in candidates {
                // EDMAC taken from an earlier reading needs beating clearly:
                // a recording already descrambled, descrambled again by
                // V.35, shows every frame a second time 20 bits on (its far
                // tap reaches past the header into idle data) — about as
                // many frames as the real ones.
                let beats = |b: &(u64, Descrambler, bool, i8, Format, Fcs, usize)| {
                    if fmt == Format::Edmac && b.4 == Format::Edmac {
                        n_beats(score.unwrap_or(0), b.0)
                    } else {
                        score.unwrap_or(0) > b.0
                    }
                };
                if let Some(n) = score
                    && best.is_none_or(|b| beats(&b))
                {
                    best = Some((n, kind, diff, skew, fmt, fcs, pe_octets));
                    // (Packets carrying timeslots: any frame whose FCS
                    // checks counts as one of its packets.)
                    slots_plain = (fmt == Format::Slots
                        && sl.stats.slot_packets < crate::slotpkt::FOUND)
                        .then_some(hi.good + sl.stats.packets);
                }
            }
        }
        // Only once the framing formats have had a fair look (an idle
        // timeslot's fill would otherwise win before its frames align).
        if best.is_none()
            && self.held.len() >= 2 * PROBE_MIN
            && held_bits >= 30_000
            && let Some((share, kind, diff)) = idle
            && share >= IDLE_SHARE
        {
            best = Some((0, kind, diff, 0, Format::Idle, Fcs::Crc16, 0));
            idle_only = share >= IDLE_ONLY;
        }
        if let Some((_, kind, diff, skew, fmt, fcs, octets)) = best {
            if fmt == Format::ParadiseEsc {
                self.paradise = EscRx::with_octets(octets);
            }
            // Rust note: `Cow` holds either a borrowed `&'static str` or an
            // owned `String`, so the arms can mix the two.
            let what: std::borrow::Cow<'static, str> = match (fmt, fcs) {
                (Format::Ts, _) => "MPEG-TS".into(),
                (Format::E1, _) => E1_FOUND.into(),
                (Format::DiPlus, _) => "E1 timeslots, Comtech D&I++ framing".into(),
                (Format::ParadiseEsc, _) if octets == 20 => {
                    "Paradise closed network + ESC framing".into()
                }
                (Format::ParadiseEsc, _) => format!(
                    "Paradise closed network + ESC framing, {octets} data octets an overhead \
                     octet ({} × 128.5 kbit/s)",
                    octets / 20
                )
                .into(),
                (Format::Ibs, _) => "IBS/SMS framing (IESS-309, 16/15)".into(),
                // (ASA251 ML-BN, a 9.6k radar link: 21 s of nothing but
                // flags.)
                // (Differential decoding first, as the stats go on to say:
                // an NRZI line.)
                (Format::Slots, _) if slots_plain == Some(0) => {
                    format!("HDLC on an inverted line{IDLE_FLAGS}").into()
                }
                (Format::Slots, _) if slots_plain.is_some() => "HDLC on an inverted line".into(),
                (Format::Slots, _) => "64 kbit/s timeslots in HDLC packets (inverted line)".into(),
                (Format::Bsc, _) => "IBM bisync (BSC) blocks".into(),
                (Format::Edmac, _) => format!("{EDMAC}{PACKETS_WAIT}").into(),
                (Format::Idle, _) if idle_only => {
                    "idle: nothing but its fill so far (no traffic to tell the format by)".into()
                }
                (Format::Idle, _) => "idle fill between bursts (format not known)".into(),
                (Format::MpegAudio, _) => "MPEG audio frames".into(),
                (Format::Hdlc, Fcs::Crc16) => "HDLC (FCS-16)".into(),
                (Format::Hdlc, Fcs::Crc32) => "HDLC (FCS-32)".into(),
                (Format::Hdlc, Fcs::None) => unreachable!("HDLC frames carry an FCS"),
            };
            let how = format!(
                ", {}{}{}",
                if diff { "differential decoding, " } else { "" },
                kind.describe_with(&self.user),
                match skew {
                    0 => String::new(),
                    s => format!(
                        ", rails skewed (odd bits {} pair{} {})",
                        s.unsigned_abs(),
                        if s.unsigned_abs() == 1 { "" } else { "s" },
                        if s > 0 { "late" } else { "early" }
                    ),
                }
            );
            self.stats.found = Some(format!("{what}{how}"));
            self.e1_how = how;
            self.chosen = Some((
                Running::new(kind, diff, skew, self.frame_len, &self.user),
                fmt,
            ));
            // Replay what was held so no frame or packet is lost; only the
            // newest frame's data go to `raw` again (the rest went out
            // already), descrambled this time.
            self.raw_bits.clear();
            out.raw.clear();
            let held = std::mem::take(&mut self.held);
            self.held_failed.clear();
            let last = held.len() - 1;
            for (i, f) in held.into_iter().enumerate() {
                self.follow(f, out, i == last);
            }
        }
    }

    fn follow(&mut self, mut bits: Vec<u8>, out: &mut PayloadOut, raw: bool) {
        let (d, fmt) = self.chosen.as_mut().expect("chosen");
        d.frame(&mut bits);
        match fmt {
            Format::Hdlc => {
                self.hdlc.push(&bits, &mut out.frames);
                self.stats.hdlc_good = self.hdlc.good;
                self.stats.hdlc_bad = self.hdlc.bad;
                self.stats.hdlc_flags = self.hdlc.flags;
                self.stats.hdlc_idle_flags = self.hdlc.idle_flags;
            }
            Format::Ts => {
                self.ts.push(&bits, &mut out.ts);
                self.stats.ts_packets = self.ts.packets;
            }
            Format::E1 => {
                self.e1.push(&bits, &mut self.e1_frames);
                // E1-shaped frames may be IBS (IESS-309) scrambled: an E1's
                // frames go on as they are, an IBS carrier's data
                // descrambled. A lost alignment restarts the multiframe.
                if self.e1.stats.losses != self.e1_losses {
                    self.e1_losses = self.e1.stats.losses;
                    self.ibs_sync.reset();
                }
                self.ibs_sync
                    .push(&self.e1_frames, &mut out.e1, &mut out.ibs_data);
                self.e1_frames.clear();
                self.stats.e1 = Some(self.e1.stats.clone());
                self.stats.ibs_channels = self.data_bps.and_then(ibs_channels);
                let scrambled = self.ibs_sync.stats.found > 0;
                if scrambled {
                    self.stats.ibs_sync = Some(self.ibs_sync.stats.clone());
                }
                let label = e1_label(self.stats.ibs_channels, scrambled);
                // (With the IBS scrambler found, the scramblers searched for
                // first are not there: it is.)
                let how = if scrambled {
                    self.e1_how
                        .replacen(", not scrambled", ", no other scrambler", 1)
                } else {
                    self.e1_how.clone()
                };
                self.stats.found = Some(format!("{label}{how}"));
            }
            Format::DiPlus => {
                self.dandi.push(&bits, &mut out.dandi);
                self.stats.dandi = Some(self.dandi.stats.clone());
            }
            Format::ParadiseEsc => {
                self.paradise.push(&bits, &mut out.inner, &mut out.esc);
                self.stats.paradise = Some(self.paradise.stats.clone());
                self.lost_frames = if self.paradise.stats.locked {
                    0
                } else {
                    self.lost_frames + 1
                };
            }
            Format::Ibs => {
                self.ibs.push(&bits, &mut out.inner, &mut out.esc);
                self.stats.ibs = Some(self.ibs.stats.clone());
            }
            Format::Slots => {
                self.slots.push(&bits, &mut out.slots);
                // IP in the packets (the ML–PH trunk's type 40h): on as
                // frames, for the IP stage to find (their FCS checked).
                out.frames
                    .extend(self.slots.ip.drain(..).map(|ip| (ip, Fcs::Crc16)));
                self.stats.slots = Some(self.slots.stats.clone());
                // Any other HDLC on the same line (IP, a radar feed): whole
                // frames whose FCS checks. The timeslot packets are not
                // whole octets long, so they never count here (nor do they
                // count as bad: `bad` is not read).
                let inverted: Vec<u8> = bits.iter().map(|b| b ^ 1).collect();
                self.hdlc.push(&inverted, &mut out.frames);
                self.stats.hdlc_good = self.hdlc.good;
                // Chosen while the line idled, it said "idle flags only so
                // far": once frames come, it no longer does (the 12335.13
                // MHz trunk began idle, then carried 15 000 frames).
                if self.hdlc.good > 0
                    && let Some(f) = &mut self.stats.found
                    && f.contains(IDLE_FLAGS)
                {
                    *f = f.replacen(IDLE_FLAGS, "", 1);
                }
            }
            Format::Bsc => {
                self.bsc.push(&bits, &mut out.bsc);
                self.stats.bsc = Some(self.bsc.stats.clone());
            }
            Format::Edmac => {
                let mut data = Vec::new();
                let mut mc = Vec::new();
                self.edmac.push(&bits, &mut data, &mut mc);
                self.stats.edmac = Some(self.edmac.stats.clone());
                out.user_bits.extend_from_slice(&data);
                let mode = self.edmac.stats.mode;
                // The long frames may have a second, frame-synchronous scrambler.
                // Try known readings; do not invent a proprietary sequence.
                let mut decoded = Vec::new();
                if mode.is_long() {
                    for frame in data.chunks_exact(mode.data_bits()) {
                        self.edmac_data.push(frame, mode, &mut decoded);
                    }
                    self.stats.edmac_descrambler = self.edmac_data.found.clone();
                    data = decoded;
                }
                // Inside: bridged Ethernet in packet blocks, or HDLC either
                // way up.
                let mut eth = Vec::new();
                self.packets.push(&data, &mut eth);
                out.frames.extend(eth.into_iter().map(|f| (f, Fcs::None)));
                self.hdlc.push(&data, &mut out.frames);
                let inverted: Vec<u8> = data.iter().map(|b| b ^ 1).collect();
                self.hdlc_inverted.push(&inverted, &mut out.frames);
                self.stats.hdlc_good = self.hdlc.good + self.hdlc_inverted.good;
                // Count diagnostics on the reading best supported by
                // packets or repeated flags, not both polarities added.
                let h = if (self.hdlc.good, self.hdlc.idle_flags)
                    >= (self.hdlc_inverted.good, self.hdlc_inverted.idle_flags)
                {
                    &self.hdlc
                } else {
                    &self.hdlc_inverted
                };
                self.stats.hdlc_bad = h.bad;
                self.stats.hdlc_flags = h.flags;
                self.stats.hdlc_idle_flags = h.idle_flags;
                if self.packets.stats.blocks > 0 {
                    self.stats.packets = Some(self.packets.stats.clone());
                }
                // Say what is inside once something is.
                let inside = if self.packets.stats.frames > 0 {
                    PACKETS
                } else if self.stats.hdlc_good > 0 {
                    " → HDLC"
                } else if self.stats.hdlc_idle_flags >= 64 {
                    " → HDLC-style idle flags (no valid packets yet)"
                } else {
                    PACKETS_WAIT
                };
                self.stats.found = Some(format!(
                    "Comtech {} framing ({} bits){inside}{}",
                    mode.name(),
                    mode.frame_bits(),
                    self.e1_how
                ));
                // The M&C channel, and the data for the text finder.
                out.esc.extend_from_slice(&mc);
                out.inner.extend_from_slice(&data);
            }
            // Descrambled, for the text finder and the data file.
            Format::Idle => out.inner.extend_from_slice(&bits),
            Format::MpegAudio => {
                self.mpa.push(&bits, &mut out.mpa);
                self.stats.mpa = Some(self.mpa.stats.clone());
                // Name the stream once its first header is read.
                if let (Some(f), Some(h)) = (&mut self.stats.found, self.mpa.stats.header)
                    && f.starts_with("MPEG audio frames,")
                {
                    *f = f.replacen("MPEG audio frames", &h.describe(), 1);
                }
            }
        }
        if raw {
            self.pack(&bits, out);
        }
    }

    fn pack(&mut self, bits: &[u8], out: &mut PayloadOut) {
        self.raw_bits.extend_from_slice(bits);
        let whole = self.raw_bits.len() / 8 * 8;
        // `as_chunks::<8>()` views the slice as whole [u8; 8] arrays (and
        // a remainder, here empty).
        out.raw.extend(
            self.raw_bits[..whole]
                .as_chunks::<8>()
                .0
                .iter()
                .map(|c| byte_at(c, 0)),
        );
        self.raw_bits.drain(..whole);
    }

    pub fn format(&self) -> Option<Format> {
        self.chosen.as_ref().map(|c| c.1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tpc2964::tests::rng;

    #[test]
    fn hdlc_idle_flags_are_not_packets() {
        let flags: Vec<u8> = (0..100).flat_map(|_| [0, 1, 1, 1, 1, 1, 1, 0]).collect();
        let mut hdlc = Hdlc::default();
        let mut packets = Vec::new();
        for bits in flags.chunks(13) {
            hdlc.push(bits, &mut packets);
        }
        assert_eq!(hdlc.flags, 100);
        assert_eq!(hdlc.idle_flags, 99);
        assert_eq!((hdlc.good, hdlc.bad), (0, 0));
        assert!(packets.is_empty());
    }

    #[test]
    fn edmac2_measured_scrambler_resolves_a_periodic_word_in_idle_data() {
        use crate::edmac::{DATA2, Mode, frame2};
        let flag = [0, 1, 1, 1, 1, 1, 1, 0];
        let mut data: Vec<u8> = (0..20 * DATA2).map(|i| flag[(i + 5) % 8]).collect();
        let packets: Vec<Vec<u8>> = (0..6u8)
            .map(|n| vec![0xff, 3, 0, 0x21, n, 0x7e, 0xff])
            .collect();
        for p in &packets {
            hdlc_frame(p, &mut data);
        }
        while data.len() < 32 * DATA2 {
            data.extend(flag);
        }
        data.truncate(32 * DATA2);
        let sequence = crate::edmac::additive_sequence();
        let mask: Vec<u8> = Mode::Edmac2
            .data_ranges()
            .into_iter()
            .flat_map(|r| sequence[r].iter().copied())
            .collect();
        let mut wire = Vec::new();
        for frame in data.as_chunks::<DATA2>().0 {
            let sent: Vec<u8> = frame.iter().zip(&mask).map(|(a, b)| a ^ b).collect();
            frame2(&sent, &[0; 36], &mut wire);
        }
        // This is the ambiguity in the recording: idle plus the fixed
        // sequence also makes the complementary header 192 bits earlier.
        let false_word = wire[2736..2748]
            .iter()
            .fold(0u16, |a, b| (a << 1) | u16::from(*b));
        assert_eq!(false_word, 0x173);
        assert!(
            edmac_data::framing_score(Mode::Edmac2, &wire[..4 * crate::edmac::FRAME2], false)
                > 10_000
        );
        for frame_len in [crate::tpc2964::DATA, crate::tpc78::DATA] {
            for inverted in [false, true] {
                let mut raw = wire[2110..].to_vec();
                if inverted {
                    raw.iter_mut().for_each(|b| *b ^= 1);
                }
                let kind = Descrambler::Additive {
                    last: false,
                    reversed: true,
                    early: false,
                };
                let sent = scramble(kind, frame_len, &raw);
                let mut rx = PayloadRx::new(frame_len);
                let mut out = PayloadOut::default();
                let (mut got, mut inner) = (Vec::new(), Vec::new());
                for frame in sent.chunks(frame_len) {
                    out.clear();
                    rx.push(frame, &mut out);
                    got.extend(out.frames.iter().map(|p| p.0.clone()));
                    inner.extend_from_slice(&out.inner);
                }
                assert_eq!(got, packets, "{:?}", rx.stats);
                assert_eq!(inner, data[DATA2..]);
                let ed = rx.stats.edmac.as_ref().unwrap();
                assert_eq!((ed.frames, ed.misses, ed.losses), (31, 0, 0));
                assert_eq!(ed.inverted, inverted);
                assert!(
                    rx.stats
                        .edmac_descrambler
                        .as_deref()
                        .unwrap()
                        .contains("(9,11)/249h")
                );
            }
        }
    }

    /// A 3072-bit frame (Rate 5/16 BPSK Turbo) with the measured inner
    /// sequence, under an outer additive scrambler: the probe waits for
    /// twelve of the longer frames and then finds the HDLC inside.
    #[test]
    fn edmac_3072_frames_carry_hdlc_through_both_scrambling_layers() {
        use crate::edmac::{Mode, frame_long};
        const L: usize = crate::tpc2964::DATA;
        let mode = Mode::Long3072;
        let n = mode.data_bits();
        let flag = [0, 1, 1, 1, 1, 1, 1, 0];
        let mut data: Vec<u8> = (0..10 * n).map(|i| flag[i % 8]).collect();
        let packets: Vec<Vec<u8>> = (0..6u8)
            .map(|k| vec![0xff, 3, 0, 0x21, k, 0x7e, 0xff])
            .collect();
        for p in &packets {
            hdlc_frame(p, &mut data);
        }
        while data.len() < 26 * n {
            data.extend(flag);
        }
        data.truncate(26 * n);
        let seq = crate::edmac::additive_sequence();
        let mask: Vec<u8> = mode
            .data_ranges()
            .into_iter()
            .flat_map(|r| seq[r].iter().copied())
            .collect();
        let mut wire = Vec::new();
        for f in data.chunks(n) {
            let sent: Vec<u8> = f.iter().zip(&mask).map(|(a, b)| a ^ b).collect();
            frame_long(mode, &sent, &[0; 36], &mut wire);
        }
        let outer = Descrambler::Additive {
            last: true,
            reversed: false,
            early: false,
        };
        let sent = scramble(outer, L, &wire);
        let mut rx = PayloadRx::new(L);
        let mut out = PayloadOut::default();
        let mut got = Vec::new();
        for bits in sent.chunks(L) {
            out.clear();
            rx.push(bits, &mut out);
            got.extend(out.frames.iter().map(|p| p.0.clone()));
        }
        assert_eq!(rx.format(), Some(Format::Edmac), "{:?}", rx.stats);
        let ed = rx.stats.edmac.as_ref().unwrap();
        assert_eq!(ed.mode, mode);
        assert_eq!(ed.user_bits, ed.frames * n as u64);
        assert!(
            rx.stats
                .edmac_descrambler
                .as_deref()
                .is_some_and(|d| d.contains("(9,11)/249h")),
            "{:?}",
            rx.stats
        );
        assert_eq!(got, packets);
        assert!(
            rx.stats
                .found
                .as_deref()
                .is_some_and(|f| f.contains("3072 bits") && f.contains(" → HDLC"))
        );
    }

    #[test]
    fn edmac2_idle_then_hdlc_traffic_through_both_scrambling_layers() {
        use crate::edmac::{DATA2, frame2};
        const L: usize = crate::tpc2964::DATA;
        for clock_overhead in [false, true] {
            let mut data: Vec<u8> = (0..14 * DATA2 / 8)
                .flat_map(|_| [0, 1, 1, 1, 1, 1, 1, 0])
                .collect();
            let packets: Vec<Vec<u8>> = (0..5u8)
                .map(|k| vec![0xff, 3, 0, 0x21, k, 0x7e, 0xff])
                .collect();
            for p in &packets {
                hdlc_frame(p, &mut data);
            }
            while data.len() < 24 * DATA2 {
                data.extend([0, 1, 1, 1, 1, 1, 1, 0]);
            }
            let sequence = crate::tpc2964::additive_sequence(
                false,
                true,
                if clock_overhead {
                    crate::edmac::FRAME2
                } else {
                    DATA2
                },
            );
            let mask: Vec<u8> = if clock_overhead {
                crate::edmac::Mode::Edmac2
                    .data_ranges()
                    .into_iter()
                    .flat_map(|r| sequence[r].iter().copied())
                    .collect()
            } else {
                sequence
            };
            let mut wire = Vec::new();
            for f in data.as_chunks::<DATA2>().0 {
                let scrambled: Vec<u8> = f.iter().zip(&mask).map(|(b, s)| b ^ s).collect();
                frame2(&scrambled, &[0; 36], &mut wire);
            }
            let outer = Descrambler::Additive {
                last: true,
                reversed: false,
                early: false,
            };
            let sent = scramble(outer, L, &wire);
            let mut rx = PayloadRx::new(L);
            let mut out = PayloadOut::default();
            let (mut got, mut user) = (Vec::new(), Vec::new());
            let mut saw_idle = false;
            for bits in sent.chunks(L) {
                out.clear();
                rx.push(bits, &mut out);
                if rx.stats.hdlc_idle_flags > 64 && rx.stats.hdlc_good == 0 {
                    saw_idle = true;
                }
                got.extend(out.frames.iter().map(|p| p.0.clone()));
                user.extend_from_slice(&out.user_bits);
            }
            assert!(saw_idle, "{:?}", rx.stats);
            assert_eq!(rx.format(), Some(Format::Edmac));
            assert_eq!(
                rx.stats.edmac.as_ref().unwrap().mode,
                crate::edmac::Mode::Edmac2
            );
            assert!(rx.stats.edmac_descrambler.is_some(), "{:?}", rx.stats);
            assert_eq!(got, packets);
            assert_eq!(rx.stats.hdlc_good, 5);
            assert_eq!(rx.stats.hdlc_bad, 0);
            assert!(rx.stats.found.as_ref().unwrap().contains(" → HDLC"));
            assert!(
                !rx.stats
                    .found
                    .as_ref()
                    .unwrap()
                    .contains("no valid packets")
            );
            assert_eq!(
                user.len(),
                rx.stats.edmac.as_ref().unwrap().user_bits as usize
            );
        }
    }

    /// A scrambler matching each descrambler, for tests.
    fn scramble(kind: Descrambler, frame_len: usize, bits: &[u8]) -> Vec<u8> {
        match kind {
            Descrambler::None => bits.to_vec(),
            Descrambler::SelfSync(taps) => {
                let mut b = bits.to_vec();
                SelfSyncScrambler::new(taps).scramble(&mut b);
                b
            }
            Descrambler::Additive {
                last,
                reversed,
                early,
            } => {
                let skip = if early { PERIOD - 1 } else { 0 };
                let seq = additive_sequence_from(last, reversed, skip, frame_len);
                bits.chunks(frame_len)
                    .flat_map(|c| c.iter().zip(&seq).map(|(b, s)| b ^ s).collect::<Vec<_>>())
                    .collect()
            }
            Descrambler::Galois { .. } | Descrambler::Phase { .. } | Descrambler::User(_) => {
                let mut st = kind.stage(&[]).expect("not a user stage");
                stage_scramble(&mut st, frame_len, bits)
            }
        }
    }

    /// A scrambler module stage over frames of `frame_len`.
    fn stage_scramble(st: &mut Stage, frame_len: usize, bits: &[u8]) -> Vec<u8> {
        bits.chunks(frame_len)
            .flat_map(|c| {
                let mut c = c.to_vec();
                st.start_frame();
                st.scramble(&mut c);
                c
            })
            .collect()
    }

    fn hdlc_stream(n: usize, seed: u64) -> (Vec<Vec<u8>>, Vec<u8>) {
        let mut next = rng(seed);
        let mut frames = Vec::new();
        let mut bits = Vec::new();
        for _ in 0..n {
            let len = 40 + (next() % 300) as usize;
            let f: Vec<u8> = (0..len).map(|_| next() as u8).collect();
            hdlc_frame(&f, &mut bits);
            // Idle flags between frames.
            for _ in 0..(next() % 3) {
                bits.extend([0, 1, 1, 1, 1, 1, 1, 0]);
            }
            frames.push(f);
        }
        (frames, bits)
    }

    #[test]
    fn hdlc_round_trip_with_stuffing() {
        let (frames, bits) = hdlc_stream(50, 3);
        let mut h = Hdlc::default();
        let mut out = Vec::new();
        for c in bits.chunks(777) {
            h.push(c, &mut out);
        }
        let got: Vec<Vec<u8>> = out.into_iter().map(|f| f.0).collect();
        assert_eq!(got, frames);
        assert_eq!(h.bad, 0);
    }

    #[test]
    fn finds_scrambling_and_format() {
        const L: usize = 2223;
        for kind in Descrambler::all() {
            // HDLC.
            let (frames, bits) = hdlc_stream(120, 9);
            let sent = scramble(kind, L, &bits);
            let mut rx = PayloadRx::new(L);
            let mut out = PayloadOut::default();
            let mut got = Vec::new();
            for f in sent.as_chunks::<L>().0 {
                rx.push(f, &mut out);
                got.extend(out.frames.drain(..).map(|f| f.0));
            }
            assert_eq!(rx.format(), Some(Format::Hdlc), "{kind:?}: {:?}", rx.stats);
            assert!(rx.stats.found.as_ref().unwrap().contains(&kind.describe()));
            // Every frame within the whole frames sent, bar the one cut.
            let first = frames.iter().position(|f| *f == got[0]).unwrap();
            assert!(first <= 1, "{kind:?}");
            assert!(got.len() + 3 >= frames.len(), "{kind:?}: {}", got.len());
            assert_eq!(got[..], frames[first..first + got.len()]);

            // MPEG-TS, starting at an odd bit.
            let mut next = rng(4);
            let mut bits = vec![1, 0, 1];
            for k in 0..40u8 {
                let mut p = [0u8; 188];
                p[0] = 0x47;
                p[1] = k;
                for v in &mut p[2..] {
                    *v = next() as u8;
                }
                bits.extend(
                    p.iter()
                        .flat_map(|&b| (0..8).rev().map(move |i| (b >> i) & 1)),
                );
            }
            let sent = scramble(kind, L, &bits);
            let mut rx = PayloadRx::new(L);
            let mut pkts = Vec::new();
            for f in sent.as_chunks::<L>().0 {
                rx.push(f, &mut out);
                pkts.append(&mut out.ts);
            }
            assert_eq!(rx.format(), Some(Format::Ts), "{kind:?}");
            // The first packet or two can be lost to the descrambler's start.
            assert!(pkts.len() >= 30, "{kind:?}: {}", pkts.len());
            for w in pkts.windows(2) {
                assert_eq!(w[1][1], w[0][1] + 1);
            }
        }
    }

    #[test]
    fn three_chance_sync_bytes_are_not_a_transport_stream() {
        // Random data with 0x47 at three places 188 bytes apart, as chance
        // put them in a live D&I++ carrier's first frames: the aligner locks
        // and coasts through the next misses, but that is no TS.
        const L: usize = 2223;
        let mut next = rng(21);
        let mut bits: Vec<u8> = (0..4 * L).map(|_| (next() & 1) as u8).collect();
        for k in 0..3 {
            let at = 101 + k * 1504;
            for (i, b) in (0..8).rev().map(|i| (0x47u8 >> i) & 1).enumerate() {
                bits[at + i] = b;
            }
        }
        let mut rx = PayloadRx::new(L);
        let mut out = PayloadOut::default();
        for f in bits.as_chunks::<L>().0 {
            rx.push(f, &mut out);
        }
        assert_ne!(rx.format(), Some(Format::Ts), "{:?}", rx.stats);
    }

    #[test]
    fn finds_a_scrambled_e1() {
        use crate::e1::{E1Tx, alaw_encode};
        const L: usize = 2223;
        let mut tx = E1Tx::new();
        let mut bits = vec![0, 1, 1];
        let mut next = rng(12);
        for n in 0..400 {
            let mut ts = [0u8; TIMESLOTS];
            for v in ts.iter_mut().skip(1) {
                *v = 0xD5; // idle channels
            }
            ts[7] = alaw_encode(0.3 * (n as f32 * 0.4).sin());
            ts[20] = next() as u8;
            tx.frame(&ts, &mut bits);
        }
        let kind = Descrambler::SelfSync(&[3, 20]);
        let sent = scramble(kind, L, &bits);
        let mut rx = PayloadRx::new(L);
        let mut out = PayloadOut::default();
        let mut frames = Vec::new();
        for f in sent.as_chunks::<L>().0 {
            rx.push(f, &mut out);
            frames.append(&mut out.e1);
        }
        assert_eq!(rx.format(), Some(Format::E1), "{:?}", rx.stats);
        assert!(rx.stats.found.as_ref().unwrap().contains("taps 3, 20"));
        assert!(frames.len() > 300, "{}", frames.len());
        assert!(frames.iter().all(|f| f[1] == 0xD5));
    }

    #[test]
    fn g704_frames_slower_than_an_e1_are_ibs() {
        use crate::e1::E1Tx;
        // An idle IBS 3 × 64k link (12332.3 MHz on Intelsat 19): each
        // channel's fill in turn through the 30 data octets, TS16 FFh.
        const L: usize = 14280;
        let mut tx = E1Tx::new();
        let mut bits = Vec::new();
        for _ in 0..400 {
            let mut ts = [0xFFu8; TIMESLOTS];
            let data = (1..16).chain(17..TIMESLOTS);
            for (k, t) in data.enumerate() {
                ts[t] = [0xAB, 0xFF, 0xAA][k % 3];
            }
            tx.frame(&ts, &mut bits);
        }
        let run = |rate: Option<f64>| {
            let mut rx = PayloadRx::new(L);
            if let Some(bps) = rate {
                rx.set_data_rate(bps);
            }
            let mut out = PayloadOut::default();
            for f in bits.as_chunks::<L>().0 {
                rx.push(f, &mut out);
            }
            assert_eq!(rx.format(), Some(Format::E1), "{:?}", rx.stats);
            rx.stats
        };
        // Its rate not known: an E1, as before.
        let st = run(None);
        assert!(st.found.unwrap().starts_with("E1 (G.704 framing), "));
        assert_eq!(st.ibs_channels, None);
        // At 204.8 kbit/s (TPC 7/8 at 117 kBd): IBS, 3 × 64k.
        let st = run(Some(204_786.8));
        let found = st.found.unwrap();
        assert!(found.starts_with("IBS 3 × 64 kbit/s (G.704"), "{found}");
        assert_eq!(st.ibs_channels, Some(3));
        // At an E1's own rate: an E1.
        assert_eq!(ibs_channels(2_048_000.0), None);
        assert_eq!(ibs_channels(256e3 * 16.0 / 15.0), Some(4));
        assert_eq!(ibs_channels(29.0 * 64e3 * 16.0 / 15.0), Some(29));
    }

    #[test]
    fn finds_a_scrambled_dandi_plus() {
        const L: usize = 2223;
        let mut bits = vec![1, 0];
        for k in 0..60u32 {
            let mut d = [0xD5u8; crate::dandi::DATA_BYTES];
            for (i, v) in d.iter_mut().enumerate() {
                *v ^= ((i as u32 + k) % 5) as u8;
            }
            crate::dandi::frame(&d, &mut bits);
        }
        let kind = Descrambler::SelfSync(&[3, 20]);
        let sent = scramble(kind, L, &bits);
        let mut rx = PayloadRx::new(L);
        let mut out = PayloadOut::default();
        let mut bytes = Vec::new();
        for f in sent.as_chunks::<L>().0 {
            rx.push(f, &mut out);
            bytes.append(&mut out.dandi);
        }
        assert_eq!(rx.format(), Some(Format::DiPlus), "{:?}", rx.stats);
        assert!(rx.stats.found.as_ref().unwrap().contains("taps 3, 20"));
        assert!(
            bytes.len() > 40 * crate::dandi::DATA_BYTES,
            "{}",
            bytes.len()
        );
    }

    #[test]
    fn finds_timeslot_packets_and_their_idle_line() {
        use crate::slotpkt::packet_bits;
        const L: usize = 2223;
        // Two timeslots, two packets each in turn, flags between bursts.
        let idle: Vec<u8> = [1, 0, 0, 0, 0, 0, 0, 1].repeat(6);
        let mut bits = Vec::new();
        let mut sent = [Vec::new(), Vec::new(), Vec::new()];
        for k in 0..400usize {
            let ts = 1 + (k / 2 % 2) as u8;
            let octets: Vec<u8> = (0..44).map(|i| (k * 44 + i) as u8).collect();
            bits.extend(packet_bits(k as u8, ts, &octets));
            sent[ts as usize].extend_from_slice(&octets);
            if k % 4 == 3 {
                bits.extend_from_slice(&idle);
            }
        }
        let mut rx = PayloadRx::new(L);
        let mut out = PayloadOut::default();
        let mut got = [Vec::new(), Vec::new(), Vec::new()];
        for f in bits.as_chunks::<L>().0 {
            rx.push(f, &mut out);
            for (ts, o) in out.slots.drain(..) {
                got[ts as usize].extend(o);
            }
        }
        assert_eq!(rx.format(), Some(Format::Slots), "{:?}", rx.stats);
        // Held while probing, then replayed: every packet's octets from
        // the first, in order (bar those in the last, unfinished chunk).
        for ts in 1..=2 {
            assert!(sent[ts].starts_with(&got[ts]), "{ts}");
            assert!(
                got[ts].len() + 4 * 44 >= sent[ts].len(),
                "{ts}: {}",
                got[ts].len()
            );
        }
        assert!(
            rx.stats
                .found
                .as_ref()
                .unwrap()
                .starts_with("64 kbit/s timeslots")
        );
        // A site with nothing to say: flags alone.
        let quiet = idle.repeat(2000);
        let mut rx = PayloadRx::new(L);
        for f in quiet.as_chunks::<L>().0 {
            rx.push(f, &mut out);
        }
        assert_eq!(rx.format(), Some(Format::Slots), "{:?}", rx.stats);
        assert!(rx.stats.found.as_ref().unwrap().contains("idle flags only"));
        // Then traffic: the label stops saying so.
        let (_, d) = hdlc_stream(40, 7);
        let inverted: Vec<u8> = d.iter().map(|b| b ^ 1).collect();
        for f in inverted.as_chunks::<L>().0 {
            rx.push(f, &mut out);
        }
        assert!(rx.stats.hdlc_good > 0);
        let found = rx.stats.found.as_ref().unwrap();
        assert!(found.starts_with("HDLC on an inverted line,"), "{found}");
    }

    #[test]
    fn hdlc_frames_on_an_nrzi_line_under_v35() {
        // A 9.6k CDM-570L link (ASA251 ML-BN): HDLC, NRZI-coded (a 0
        // changes the level), V.35-scrambled; read as differential
        // decoding, i.e. the HDLC inverted.
        const L: usize = crate::dvbs::VITERBI_BLOCK;
        let (frames, d) = hdlc_stream(150, 31);
        let mut level = 0u8;
        let line: Vec<u8> = d
            .iter()
            .map(|&b| {
                level ^= 1 - b;
                level
            })
            .collect();
        let tx = scramble(Descrambler::SelfSync(&[3, 20]), L, &line);
        let mut rx = PayloadRx::new(L);
        let mut out = PayloadOut::default();
        let mut got = Vec::new();
        for f in tx.as_chunks::<L>().0 {
            rx.push(f, &mut out);
            got.extend(out.frames.drain(..).map(|f| f.0));
        }
        assert_eq!(rx.format(), Some(Format::Slots), "{:?}", rx.stats);
        let found = rx.stats.found.as_ref().unwrap();
        assert!(found.starts_with("HDLC on an inverted line"), "{found}");
        assert!(found.contains("taps 3, 20") && found.contains("differential"));
        let first = frames.iter().position(|f| *f == got[0]).unwrap();
        assert!(first <= 1);
        assert_eq!(got[..], frames[first..first + got.len()]);
        assert!(got.len() + 8 >= frames.len(), "{}", got.len());
    }

    #[test]
    fn idle_fill_names_the_scrambler() {
        // 0x55 fill with a varying byte every 16 and a burst of random
        // data, V.35-scrambled: no framing known, but the scrambler is.
        const L: usize = 4096;
        let mut next = rng(5);
        let mut bits = Vec::new();
        for k in 0..4400u32 {
            let byte = if k % 16 == 0 || (900..1300).contains(&k) {
                next() as u8
            } else {
                0x55
            };
            bits.extend((0..8).map(|i| (byte >> (7 - i)) & 1));
        }
        let kind = Descrambler::SelfSync(&[3, 20]);
        let sent = scramble(kind, L, &bits);
        let mut rx = PayloadRx::new(L);
        let mut out = PayloadOut::default();
        let mut inner = Vec::new();
        for f in sent.as_chunks::<L>().0 {
            rx.push(f, &mut out);
            inner.append(&mut out.inner);
        }
        assert_eq!(rx.format(), Some(Format::Idle), "{:?}", rx.stats);
        let found = rx.stats.found.as_ref().unwrap();
        assert!(
            found.contains("taps 3, 20") && found.contains("between bursts"),
            "{found}"
        );
        assert!(!inner.is_empty());
    }

    #[test]
    fn a_line_of_nothing_but_fill_is_idle() {
        // All ones (a marking idle), V.35-scrambled: the scrambler is found,
        // and the line called idle rather than fill between bursts.
        const L: usize = 4096;
        let bits = vec![1u8; 40 * L];
        let kind = Descrambler::SelfSync(&[3, 20]);
        let sent = scramble(kind, L, &bits);
        let mut rx = PayloadRx::new(L);
        let mut out = PayloadOut::default();
        for f in sent.as_chunks::<L>().0 {
            rx.push(f, &mut out);
        }
        assert_eq!(rx.format(), Some(Format::Idle), "{:?}", rx.stats);
        let found = rx.stats.found.as_ref().unwrap();
        assert!(
            found.starts_with("idle: nothing but its fill") && found.contains("taps 3, 20"),
            "{found}"
        );
    }

    #[test]
    fn a_frame_the_fec_failed_on_does_not_make_an_idle_line_bursty() {
        // As on a live Comtech TPC 7/8 carrier: flags throughout, but one
        // frame the decoder could not correct came out garbled. Marked as
        // failed, it leaves the line idle; taken as decoded, it reads as a
        // burst between the fill.
        const L: usize = 4096;
        let bits = vec![1u8; 40 * L];
        let kind = Descrambler::SelfSync(&[3, 20]);
        let sent = scramble(kind, L, &bits);
        let mut next = crate::tpc2964::tests::rng(4);
        for failed in [true, false] {
            let mut rx = PayloadRx::new(L);
            let mut out = PayloadOut::default();
            for (i, f) in sent.as_chunks::<L>().0.iter().enumerate() {
                if i == 2 {
                    let junk: Vec<u8> = (0..L).map(|_| (next() & 1) as u8).collect();
                    rx.push_frame(&junk, !failed, &mut out);
                } else {
                    rx.push(f, &mut out);
                }
            }
            let found = rx.stats.found.as_ref().unwrap();
            assert_eq!(
                found.starts_with("idle: nothing but its fill"),
                failed,
                "failed {failed}: {found}"
            );
        }
    }

    #[test]
    fn ibs_frames_under_differential_coding_and_v35() {
        // As on a live 10.24 kBd IESS-309 carrier: IBS frames (overhead
        // cycle 00 20 00 E4, idle data all ones with a stretch of traffic),
        // V.35-scrambled, then differentially encoded.
        const L: usize = 4096;
        let mut next = rng(9);
        let data: Vec<u8> = (0..120 * 400)
            .map(|i| {
                if (120 * 150..120 * 220).contains(&i) {
                    (next() & 1) as u8
                } else {
                    1
                }
            })
            .collect();
        let mut framed = Vec::new();
        crate::ibs::frame(&data, [0x00, 0x20, 0x00, 0xE4], &mut framed);
        let mut sent = scramble(Descrambler::SelfSync(&[3, 20]), L, &framed);
        let mut last = 0;
        for b in sent.iter_mut() {
            last ^= *b;
            *b = last;
        }
        let mut rx = PayloadRx::new(L);
        let mut out = PayloadOut::default();
        let mut inner = Vec::new();
        for f in sent.as_chunks::<L>().0 {
            rx.push(f, &mut out);
            inner.append(&mut out.inner);
        }
        assert_eq!(rx.format(), Some(Format::Ibs), "{:?}", rx.stats);
        let found = rx.stats.found.clone().unwrap();
        assert!(
            found.contains("differential") && found.contains("taps 3, 20"),
            "{found}"
        );
        // The traffic stretch comes through intact.
        let t = &data[120 * 150..120 * 220];
        assert!(inner.windows(t.len()).any(|w| w == t));
    }

    #[test]
    fn edmac_with_bridged_ethernet_under_v35() {
        // As on a live 8PSK TPC 2964 carrier: Ethernet frames in packet
        // blocks, inverted inside EDMAC frames, V.35-scrambled.
        use crate::ethblock::tests::{full, udp_frame};
        const L: usize = crate::tpc2964::DATA;
        let frames: Vec<Vec<u8>> = (0..6u16)
            .map(|k| udp_frame(k, &[k as u8; 40], false))
            .collect();
        let packets: Vec<(Vec<u8>, bool)> = frames
            .iter()
            .enumerate()
            .map(|(k, f)| (full(0x100 + k as u16, 0, f), true))
            .collect();
        let idle = || crate::ethblock::blocks(&[], 0);
        let mut bits: Vec<u8> = (0..6).flat_map(|_| idle()).collect();
        bits.extend(crate::ethblock::blocks(&packets, 20));
        bits.extend((0..6).flat_map(|_| idle()));
        let data: Vec<u8> = bits.iter().map(|b| b ^ 1).collect();
        let mut framed = Vec::new();
        for d in data.as_chunks::<{ crate::edmac::DATA }>().0 {
            crate::edmac::frame(d, &[1; crate::edmac::MC], &mut framed);
        }
        let sent = scramble(Descrambler::SelfSync(&[3, 20]), L, &framed);
        let mut rx = PayloadRx::new(L);
        let mut out = PayloadOut::default();
        let mut got = Vec::new();
        for f in sent.chunks(L) {
            rx.push(f, &mut out);
            got.append(&mut out.frames);
        }
        assert_eq!(rx.format(), Some(Format::Edmac), "{:?}", rx.stats);
        let found = rx.stats.found.clone().unwrap();
        assert!(
            found.contains("bridged Ethernet") && found.contains("taps 3, 20"),
            "{found}"
        );
        assert!(got.iter().all(|f| f.1 == Fcs::None));
        let eth: Vec<Vec<u8>> = got.into_iter().map(|f| f.0).collect();
        assert_eq!(eth, frames);
    }

    #[test]
    fn paradise_framing_on_skewed_rails() {
        // As on the live ASA192 MSO-BN Q-Flex: closed network + ESC framing,
        // unscrambled, the odd bits sent two pairs late; and the other way.
        use crate::paradise::{GROUP_DATA, GROUP_ESC, frame};
        const L: usize = 16_384;
        let mut next = rng(21);
        let groups = 300;
        let data: Vec<u8> = (0..groups * GROUP_DATA)
            .map(|_| u8::from(next().is_multiple_of(3)))
            .collect();
        let mut bits = Vec::new();
        frame(20, &data, &vec![0; groups * GROUP_ESC], &mut 0, &mut bits);
        for (skew, says) in [
            (2i8, "odd bits 2 pairs late"),
            (-1, "odd bits 1 pair early"),
        ] {
            // The late rail sent `skew` pairs behind its partner.
            let k = 2 * skew.unsigned_abs() as usize;
            let late_odd = skew > 0;
            let sent: Vec<u8> = (0..bits.len())
                .map(|j| match (j % 2 == 1) == late_odd {
                    true if j >= k => bits[j - k],
                    true => 0,
                    false => bits[j],
                })
                .collect();
            let mut plain = PayloadRx::new(L);
            let mut rx = PayloadRx::new(L).with_rail_skews();
            let (mut out, mut plain_out) = (PayloadOut::default(), PayloadOut::default());
            let (mut inner, mut plain_inner) = (Vec::new(), Vec::new());
            for f in sent.as_chunks::<L>().0 {
                plain.push(f, &mut plain_out);
                rx.push(f, &mut out);
                inner.append(&mut out.inner);
                plain_inner.append(&mut plain_out.inner);
            }
            assert_eq!(
                rx.format(),
                Some(Format::ParadiseEsc),
                "{skew}: {:?}",
                rx.stats
            );
            let found = rx.stats.found.clone().unwrap();
            assert!(found.contains(says), "{found}");
            assert_eq!(rx.stats.paradise.as_ref().unwrap().faw_errors, 0);
            let t = &data[GROUP_DATA * 100..GROUP_DATA * 110];
            assert!(inner.windows(t.len()).any(|w| w == t), "{skew}");
            // Without the skew search the half-aligned FAW may still frame,
            // but the data come out sheared.
            assert!(!plain_inner.windows(t.len()).any(|w| w == t), "{skew}");
        }
    }

    #[test]
    fn paradise_framing_at_every_rate_and_after_a_rail_shift() {
        // The faster Q-Flex links: 40, 60 and 80 data octets to an overhead
        // octet. Half way, the odd rail falls a pair behind (as on the live
        // 276 kBd link after a slip): the search runs again and follows.
        use crate::paradise::{GROUP_ESC, frame};
        const L: usize = 16_384;
        for octets in [40, 60, 80] {
            let mut next = rng(octets as u64);
            let groups = 200;
            let data: Vec<u8> = (0..groups * 32 * octets)
                .map(|_| u8::from(next().is_multiple_of(3)))
                .collect();
            let mut bits = Vec::new();
            frame(
                octets,
                &data,
                &vec![0; groups * GROUP_ESC],
                &mut 0,
                &mut bits,
            );
            let half = bits.len() / L / 2 * L;
            let sent: Vec<u8> = (0..bits.len())
                .map(|j| match j >= half && j % 2 == 1 {
                    true => bits[j - 2],
                    false => bits[j],
                })
                .collect();
            let mut rx = PayloadRx::new(L).with_rail_skews();
            let mut out = PayloadOut::default();
            let mut inner = Vec::new();
            for f in sent.as_chunks::<L>().0 {
                rx.push(f, &mut out);
                inner.append(&mut out.inner);
            }
            assert_eq!(rx.format(), Some(Format::ParadiseEsc), "{octets}");
            let p = rx.stats.paradise.as_ref().unwrap();
            assert_eq!(p.octets, octets);
            assert!(p.locked, "{octets}: {:?}", rx.stats);
            assert!(rx.stats.reprobes >= 1, "{octets}: {:?}", rx.stats);
            assert!(
                rx.stats.found.as_deref().unwrap().contains("1 pair late"),
                "{octets}: {:?}",
                rx.stats.found
            );
            // Data from the second half came out whole.
            let at = data.len() * 3 / 4;
            let t = &data[at..at + 2000];
            assert!(inner.windows(t.len()).any(|w| w == t), "{octets}");
        }
    }

    #[test]
    fn random_data_is_not_mistaken() {
        let mut next = rng(77);
        let mut rx = PayloadRx::new(2223);
        let mut out = PayloadOut::default();
        for _ in 0..40 {
            let f: Vec<u8> = (0..2223).map(|_| (next() & 1) as u8).collect();
            rx.push(&f, &mut out);
        }
        assert_eq!(rx.format(), None);
        assert_eq!(out.raw.len(), 40 * 2223 / 8);
    }

    #[test]
    fn bsc_blocks_on_an_nrzi_line_under_v35() {
        // The PH-ML radar feed: BSC blocks every ~110 ms on a marking line,
        // NRZI-coded (a 0 changes the level), then V.35-scrambled — found
        // as differential decoding (which reads the line inverted) and
        // V.35.
        const L: usize = crate::dvbs::VITERBI_BLOCK;
        let mut next = rng(17);
        let mut d = Vec::new();
        let mut sent = Vec::new();
        for n in 0..60u8 {
            d.extend(std::iter::repeat_n(1, 700 + (next() % 400) as usize));
            let reports = (next() % 3) as usize * 24;
            let text: Vec<u8> = [0xFD, n % 32, 0x59, 0x2C, 0, n]
                .into_iter()
                .chain((0..reports).map(|_| next() as u8))
                .collect();
            crate::bsc::block_bits(&[0x0C, 0x40], &text, &mut d);
            sent.push(text);
        }
        let mut level = 0u8;
        let line: Vec<u8> = d
            .iter()
            .map(|&b| {
                level ^= 1 - b;
                level
            })
            .collect();
        let tx = scramble(Descrambler::SelfSync(&[3, 20]), L, &line);
        let mut rx = PayloadRx::new(L);
        let mut out = PayloadOut::default();
        let mut got = Vec::new();
        for f in tx.as_chunks::<L>().0 {
            rx.push(f, &mut out);
            got.extend(out.bsc.drain(..).map(|b| b.text));
        }
        assert_eq!(rx.format(), Some(Format::Bsc), "{:?}", rx.stats);
        let found = rx.stats.found.as_ref().unwrap();
        assert!(found.contains("taps 3, 20") && found.contains("differential"));
        assert!(rx.stats.bsc.as_ref().unwrap().inverted);
        assert_eq!(got[..], sent[..got.len()]);
        // All but the blocks in the last, partial modem frame.
        assert!(got.len() + 5 >= sent.len(), "{}", got.len());
    }

    /// Runs `sent` through a payload stage in frames of `L`; the HDLC
    /// frames that came out.
    fn hdlc_through(rx: &mut PayloadRx, sent: &[u8], l: usize) -> Vec<Vec<u8>> {
        let mut out = PayloadOut::default();
        let mut got = Vec::new();
        for f in sent.chunks_exact(l) {
            rx.push(f, &mut out);
            got.extend(out.frames.drain(..).map(|f| f.0));
        }
        got
    }

    /// Checks `got` is a run of `frames` with at most a few lost.
    fn check_run(got: &[Vec<u8>], frames: &[Vec<u8>], what: &str) {
        assert!(!got.is_empty(), "{what}");
        let first = frames.iter().position(|f| *f == got[0]).unwrap();
        assert!(
            first <= 2,
            "{what}: first {first}, {} of {}",
            got.len(),
            frames.len()
        );
        assert!(got.len() + 4 >= frames.len(), "{what}: {}", got.len());
        assert_eq!(got[..], frames[first..first + got.len()], "{what}");
    }

    #[test]
    fn phase_search_finds_an_additive_scrambler_no_fixed_reading_has() {
        // Issue #103's (12,9,3,2)/475h, run from the UW's start (20 bits
        // skipped) and inverted: no fixed reading has it, the phase
        // search does. And IEEE 802.11's x⁷ + x⁴ + 1 from preset 5Dh.
        const L: usize = 2223;
        let specs = [
            "add:12,9,3,2:0x475:fib:out=fb:init=msb:skip=20:inv",
            "add:7,4:0x5d:fib:out=last:init=lsb:noinv",
        ];
        for text in specs {
            let spec = Spec::parse(text).unwrap().unwrap();
            let mut st = spec.stages().remove(0);
            let (frames, bits) = hdlc_stream(150, 12);
            let sent = stage_scramble(&mut st, L, &bits);
            let mut rx = PayloadRx::new(L);
            let got = hdlc_through(&mut rx, &sent, L);
            assert_eq!(rx.format(), Some(Format::Hdlc), "{text}: {:?}", rx.stats);
            let found = rx.stats.found.clone().unwrap();
            assert!(found.contains("phase found by search"), "{text}: {found}");
            check_run(
                &got,
                &frames,
                &format!("{text}: {found}, probed {}", rx.stats.probed),
            );
        }
    }

    #[test]
    fn the_reported_variant_set_by_the_user() {
        // "Additive (12,9,3,2), initialize 0x0475, period 2223", wiring not
        // known: the user sets that much, the rest is found. Here a Galois
        // register with its preset LSB first.
        const L: usize = 2223;
        let spec = Spec::parse("add:12,9,3,2:0x0475:reset=2223")
            .unwrap()
            .unwrap();
        let sender = Spec::parse("add:12,9,3,2:0x0475:reset=2223:galois:init=lsb:noinv")
            .unwrap()
            .unwrap();
        let mut st = sender.stages().remove(0);
        let (frames, bits) = hdlc_stream(150, 13);
        let sent = stage_scramble(&mut st, L, &bits);
        let mut rx = PayloadRx::new(L).with_descrambler(Some(&spec));
        let got = hdlc_through(&mut rx, &sent, L);
        assert_eq!(rx.format(), Some(Format::Hdlc), "{:?}", rx.stats);
        let found = rx.stats.found.clone().unwrap();
        assert!(found.contains("set by the user"), "{found}");
        assert!(found.contains("Galois"), "{found}");
        assert!(found.contains("LSB first"), "{found}");
        assert!(!found.contains("inverted"), "{found}");
        check_run(&got, &frames, "user");
    }

    #[test]
    fn a_fully_set_descrambler_descrambles_unknown_data() {
        // No framing to find: the data still come out descrambled.
        const L: usize = 2223;
        let text = "add:12,9,3,2:0x475:fib:out=fb:init=msb:noinv";
        let spec = Spec::parse(text).unwrap().unwrap();
        let mut st = spec.stages().remove(0);
        let mut next = rng(31);
        let data: Vec<u8> = (0..6 * L).map(|_| (next() & 1) as u8).collect();
        let sent = stage_scramble(&mut st, L, &data);
        let mut rx = PayloadRx::new(L).with_descrambler(Some(&spec));
        let mut out = PayloadOut::default();
        let mut raw = Vec::new();
        for f in sent.as_chunks::<L>().0 {
            rx.push(f, &mut out);
            raw.append(&mut out.raw);
        }
        assert_eq!(rx.format(), None);
        let want: Vec<u8> = data
            .chunks(8)
            .take(raw.len())
            .map(|c| byte_at(c, 0))
            .collect();
        assert_eq!(raw, want);
    }
}
