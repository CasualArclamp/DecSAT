// made by CasualArclamp
//! Comtech EDMAC and EDMAC-2 framing (the modem pair's in-band management
//! channel, its "Embedded Distant-end M&C"). Legacy EDMAC, as a live
//! 238.96 kS/s TPC 2964 8PSK carrier sends it: the data rate grown by 21/20,
//! in 1008-bit frames.
//!
//! No specification was to hand; the layout was read off the carrier, and
//! the CTCOM RCV-20x manual's example data mask for an EDMAC-2 frame (p. 88,
//! `13-204,214-405,415-606,616-807,817-2928`) shows the same one on a longer
//! frame: a 12-bit header, then four 192-bit data blocks with 9-bit overhead
//! groups between them, and a final data slot of 192 or 2112 bits —
//!
//! ```text
//! [12 header][192 data][9 fixed][192 data][9 M&C][192 data][9 M&C][192 data][9 M&C][192 data]
//! ```
//!
//! — 48 overhead bits to 960 data bits, so 537.7 kbit/s carries 512 kbit/s
//! (EDMAC-2's 2928-bit frame makes ~1.6 %). The header (`000101110011`)
//! and the first group (`111111100`) never change; the other three groups,
//! 27 bits a frame, carry the M&C channel (on the carrier measured, one
//! 216-bit message over and over: nothing to say). The frames are found by
//! those 21 fixed bits, either way up; the data and the M&C bits are handed
//! on as the frame has them.
//!
//! EDMAC-2 uses 2928 bits, with 2880 user bits and a contiguous 2112-bit
//! final slot. Comtech's "Modem Frame Types and Applications", Figure 1,
//! shows the layout. The measured long-frame header is E8Ch; its
//! overhead is variable. Supported payload readings can rank competing
//! periodic headers (idle data can contain one too). The measured inner
//! additive sequence is [`additive_sequence`]; [`crate::payload`] applies
//! it after overhead removal and keeps flags separate from valid packets.
//!
//! The Comtech CDM-QX manual (ch. 10, p. 10-1) and CDM-550T manual
//! (ch. 11, p. 11-1) give the frame lengths. Each frame has a 12-bit sync
//! word and 36 more overhead bits, 48 in all:
//!
//! - EDMAC: 1008 bits (21/20, 5 %).
//! - EDMAC above 2048 kbit/s, and Rate 21/44 BPSK Turbo: 2928 bits (~1.6 %).
//! - EDMAC-2: 2928 bits for all modulations and data rates.
//! - Rate 5/16 BPSK Turbo: 3072 bits ([`Mode::Long3072`]).
//!
//! The 2928-bit EDMAC and EDMAC-2 frames have the same length, so this
//! receiver shows both as EDMAC-2. The 3072-bit layout is an assumption:
//! the same four short slots, then one long final slot. The same manual
//! pages say that framed modes replace V.35 with a scrambler that starts
//! at a known state at the start of each frame. That agrees with
//! [`additive_sequence`].

/// Frame bits, and data bits a frame.
pub const FRAME: usize = 1008;
pub const DATA: usize = BLOCKS * BLOCK;
pub const FRAME2: usize = 2928;
pub const DATA2: usize = FRAME2 - OVERHEAD;
/// The 5/16 BPSK Turbo frame (CDM-QX manual p. 10-1).
pub const FRAME3072: usize = 3072;
/// Overhead bits a frame, in every length: the 12-bit sync word and 36
/// further bits (CDM-QX manual p. 10-1).
pub const OVERHEAD: usize = 48;

/// The long formats share the first four data/overhead slots with EDMAC.
/// The final slot is longer; it is not fifteen evenly interleaved slots.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Mode {
    /// 1008-bit frames, with a fixed first overhead group.
    #[default]
    Edmac,
    /// 2928-bit frames: EDMAC-2, or EDMAC above 2048 kbit/s.
    Edmac2,
    /// 3072-bit frames: EDMAC on Rate 5/16 BPSK Turbo.
    Long3072,
}

impl Mode {
    /// The modes with variable overhead and a long final slot, in the
    /// order the search tries them.
    pub const LONG: [Mode; 2] = [Mode::Edmac2, Mode::Long3072];

    pub const fn frame_bits(self) -> usize {
        match self {
            Self::Edmac => FRAME,
            Self::Edmac2 => FRAME2,
            Self::Long3072 => FRAME3072,
        }
    }

    pub const fn data_bits(self) -> usize {
        self.frame_bits() - OVERHEAD
    }

    /// True for the long frames (2928 or 3072 bits): no fixed overhead
    /// group, and an inner frame-synchronous scrambler to find.
    pub const fn is_long(self) -> bool {
        !matches!(self, Self::Edmac)
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Edmac => "EDMAC",
            Self::Edmac2 => "EDMAC-2",
            Self::Long3072 => "EDMAC (3072-bit)",
        }
    }

    /// Zero-based, half-open data ranges in the on-air frame.
    pub fn data_ranges(self) -> [std::ops::Range<usize>; 5] {
        [
            12..204,
            213..405,
            414..606,
            615..807,
            816..self.frame_bits(),
        ]
    }
}
/// M&C bits a frame: the three overhead groups after the fixed one.
pub const MC: usize = 3 * GROUP;
const BLOCKS: usize = 5;
const BLOCK: usize = 192;
const GROUP: usize = 9;
/// The fixed bits: the header, and the first overhead group.
const HEADER: [u8; 12] = [0, 0, 0, 1, 0, 1, 1, 1, 0, 0, 1, 1];
const FIXED_GROUP: [u8; GROUP] = [1, 1, 1, 1, 1, 1, 1, 0, 0];

/// Where data block `k` starts in a frame; overhead group `k` follows it.
const fn block_at(k: usize) -> usize {
    HEADER.len() + k * (BLOCK + GROUP)
}
const fn group_at(k: usize) -> usize {
    block_at(k) + BLOCK
}

/// Frames in a row the fixed bits must be found in to lock; fixed bits that
/// may be wrong when searching and when locked; frames in a row without
/// them before searching again.
const FIND: usize = 3;
const FIND_ERRORS: u32 = 1;
const KEEP_ERRORS: u32 = 4;
const LOSE: u32 = 3;

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct EdmacStats {
    #[serde(default)]
    pub mode: Mode,
    pub locked: bool,
    /// The frames come upside down (every bit inverted; handed on put
    /// right).
    pub inverted: bool,
    pub frames: u64,
    /// Frames whose fixed bits were wrong; times lock was lost.
    pub misses: u64,
    pub losses: u64,
    /// User bits extracted, including idle. This does not count packets.
    #[serde(default)]
    pub user_bits: u64,
    /// Frames whose synchronization bits matched exactly. Used to compare
    /// competing outer descramblers without counting coasting as evidence.
    #[serde(default)]
    pub exact_frames: u64,
}

type FrameValidator = fn(Mode, &[u8], bool) -> u64;

pub struct EdmacRx {
    held: Vec<u8>,
    /// Locked: where the next frame starts in `held`.
    lock: Option<usize>,
    missed: u32,
    /// Optional protocol evidence to distinguish periodic words inside
    /// idle data from the actual header. Zero means no payload evidence.
    validator: Option<FrameValidator>,
    evidence: u64,
    pub stats: EdmacStats,
}

impl Default for EdmacRx {
    fn default() -> Self {
        Self::new()
    }
}

impl EdmacRx {
    pub fn new() -> Self {
        EdmacRx {
            held: Vec::new(),
            lock: None,
            missed: 0,
            validator: None,
            evidence: 0,
            stats: EdmacStats::default(),
        }
    }

    pub(crate) fn with_validator(mut self, validator: FrameValidator) -> Self {
        self.validator = Some(validator);
        self
    }

    pub(crate) fn payload_evidence(&self) -> u64 {
        self.evidence
    }

    /// Fixed bits wrong in the frame at `at`, read upright or inverted
    /// (stopping once past `limit`).
    fn errors(&self, at: usize, mode: Mode, inverted: bool, limit: u32) -> u32 {
        let flip = u8::from(inverted);
        let mut e = 0;
        let fixed = HEADER.iter().enumerate().chain(
            FIXED_GROUP
                .iter()
                .enumerate()
                // Long-frame overhead is variable management/AUPC data.
                // The fixed first group was observed only on the legacy carrier.
                .filter(|_| !mode.is_long())
                .map(|(i, b)| (group_at(0) + i, b)),
        );
        for (i, &want) in fixed {
            // The long frames' sync word is the complement (E8Ch).
            let want = want ^ u8::from(mode.is_long());
            e += u32::from(self.held[at + i] ^ flip != want);
            if e > limit {
                break;
            }
        }
        e
    }

    /// Bits (0/1) in; each frame's user bits to `data`. Legacy EDMAC puts
    /// its 27 variable M&C bits in `mc`; the long frames put all 36 overhead bits
    /// there. Sync words are excluded from both outputs.
    pub fn push(&mut self, bits: &[u8], data: &mut Vec<u8>, mc: &mut Vec<u8>) {
        self.held.extend_from_slice(bits);
        loop {
            if self.lock.is_none() && !self.search() {
                break;
            }
            let Some(at) = self.lock else { break };
            let mode = self.stats.mode;
            let frame_bits = mode.frame_bits();
            if at + frame_bits > self.held.len() {
                break;
            }
            let keep_errors = if mode.is_long() { 2 } else { KEEP_ERRORS };
            let errors = self.errors(at, mode, self.stats.inverted, keep_errors);
            if errors > keep_errors {
                self.stats.misses += 1;
                self.missed += 1;
                if self.missed >= LOSE {
                    self.lock = None;
                    self.stats.locked = false;
                    self.stats.losses += 1;
                    self.evidence = 0;
                    // Search again from the frame after the last good one.
                    let back = (LOSE as usize - 1) * frame_bits;
                    self.held.drain(..at.saturating_sub(back));
                    continue;
                }
            } else {
                self.missed = 0;
            }
            let flip = u8::from(self.stats.inverted);
            for range in mode.data_ranges() {
                data.extend(
                    self.held[at + range.start..at + range.end]
                        .iter()
                        .map(|&x| x ^ flip),
                );
            }
            let first_group = if mode.is_long() { 0 } else { 1 };
            for k in first_group..=3 {
                let g = at + group_at(k);
                mc.extend(self.held[g..g + GROUP].iter().map(|&x| x ^ flip));
            }
            self.stats.frames += 1;
            self.stats.exact_frames += u64::from(errors == 0);
            self.stats.user_bits += mode.data_bits() as u64;
            self.lock = Some(at + frame_bits);
        }
        let keep_from = match self.lock {
            Some(at) => at,
            None => self.held.len().saturating_sub(4 * FRAME3072),
        };
        if keep_from > 0 {
            self.held.drain(..keep_from);
            if let Some(at) = &mut self.lock {
                *at -= keep_from;
            }
        }
    }

    /// Look for the fixed bits `FIND` frames running, either way up.
    fn search(&mut self) -> bool {
        if self.held.len() < FIND * FRAME {
            return false;
        }
        let mut best = None;
        for at in 0..=self.held.len() - FIND * FRAME {
            for mode in [Mode::Edmac, Mode::LONG[0], Mode::LONG[1]] {
                // Four exact 12-bit headers for the long formats. Unlike
                // legacy EDMAC, none of their management bits are assumed fixed.
                let (find, errors) = if mode.is_long() {
                    (4, 0)
                } else {
                    (FIND, FIND_ERRORS)
                };
                if at + find * mode.frame_bits() > self.held.len() {
                    continue;
                }
                for inverted in [false, true] {
                    if !(0..find).all(|m| {
                        self.errors(at + m * mode.frame_bits(), mode, inverted, errors) <= errors
                    }) {
                        continue;
                    }
                    let score = self.validator.map_or(0, |validate| {
                        validate(
                            mode,
                            &self.held[at..at + find * mode.frame_bits()],
                            inverted,
                        )
                    });
                    if best.is_none_or(|(_, _, _, n)| score > n) {
                        best = Some((at, mode, inverted, score));
                    }
                    if self.validator.is_none() {
                        break;
                    }
                }
                if self.validator.is_none() && best.is_some() {
                    break;
                }
            }
            if self.validator.is_none() && best.is_some() {
                break;
            }
        }
        if let Some((at, mode, inverted, score)) = best {
            self.lock = Some(at);
            self.missed = 0;
            self.stats.locked = true;
            self.stats.inverted = inverted;
            self.stats.mode = mode;
            self.evidence = score;
            return true;
        }
        false
    }
}

/// EDMAC transmitter, for tests: 960 data bits and 27 M&C bits in, a
/// 1008-bit frame out.
pub fn frame(data: &[u8], mc: &[u8], out: &mut Vec<u8>) {
    assert_eq!((data.len(), mc.len()), (DATA, MC));
    out.extend_from_slice(&HEADER);
    for k in 0..BLOCKS {
        out.extend_from_slice(&data[k * BLOCK..(k + 1) * BLOCK]);
        match k {
            0 => out.extend_from_slice(&FIXED_GROUP),
            1..=3 => out.extend_from_slice(&mc[(k - 1) * GROUP..k * GROUP]),
            _ => {}
        }
    }
}

/// Synthetic EDMAC-2 frame. All four overhead groups are caller supplied;
/// neither their value nor the proprietary payload scrambler is assumed.
pub fn frame2(data: &[u8], overhead: &[u8; 36], out: &mut Vec<u8>) {
    frame_long(Mode::Edmac2, data, overhead, out);
}

/// Synthetic long frame (2928 or 3072 bits), for tests: `mode.data_bits()`
/// data bits and 36 overhead bits in.
pub fn frame_long(mode: Mode, data: &[u8], overhead: &[u8; 36], out: &mut Vec<u8>) {
    assert!(mode.is_long());
    assert_eq!(data.len(), mode.data_bits());
    out.extend(HEADER.iter().map(|b| b ^ 1));
    for k in 0..4 {
        out.extend_from_slice(&data[k * BLOCK..(k + 1) * BLOCK]);
        out.extend_from_slice(&overhead[k * GROUP..(k + 1) * GROUP]);
    }
    out.extend_from_slice(&data[4 * BLOCK..]);
}

/// EDMAC-2's frame-synchronous additive sequence, measured from the
/// 347041 Bd TPC capture: s[n] = s[n-9] XOR s[n-11], first eleven bits
/// 01001001001 (249h). The clock includes the UW and all overhead bits.
/// This is a measured wiring/preset, not a vendor-published specification.
/// The sequence runs to the longest frame (3072 bits); a 2928-bit frame
/// uses its first 2928 bits. For 3072-bit frames this is an assumption.
pub fn additive_sequence() -> Vec<u8> {
    let mut bits: Vec<u8> = (0..11).map(|i| ((0x249 >> (10 - i)) & 1) as u8).collect();
    for i in 11..FRAME3072 {
        bits.push(bits[i - 9] ^ bits[i - 11]);
    }
    bits
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tpc2964::tests::rng;

    fn stream(frames: usize, seed: u64) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        let mut next = rng(seed);
        let (mut bits, mut data, mut mc) = (Vec::new(), Vec::new(), Vec::new());
        for _ in 0..frames {
            let d: Vec<u8> = (0..DATA).map(|_| (next() & 1) as u8).collect();
            let m: Vec<u8> = (0..MC).map(|_| (next() & 1) as u8).collect();
            frame(&d, &m, &mut bits);
            data.extend(d);
            mc.extend(m);
        }
        (bits, data, mc)
    }

    #[test]
    fn layout_matches_the_carrier() {
        // The fixed group and the M&C groups where the live frames had them.
        assert_eq!(
            (group_at(0), group_at(1), group_at(2), group_at(3)),
            (204, 405, 606, 807)
        );
        assert_eq!(block_at(4) + BLOCK, FRAME);
        assert_eq!(DATA * 21, FRAME * 20);
    }

    #[test]
    fn finds_frames_at_any_phase_either_way_up() {
        for (skip, inverted) in [(0, false), (377, true), (1007, false)] {
            let (mut bits, data, mc) = stream(12, 3);
            if inverted {
                bits.iter_mut().for_each(|b| *b ^= 1);
            }
            let mut rx = EdmacRx::new();
            let (mut d, mut m) = (Vec::new(), Vec::new());
            for c in bits[skip..].chunks(700) {
                rx.push(c, &mut d, &mut m);
            }
            assert!(
                rx.stats.locked && rx.stats.inverted == inverted,
                "{:?}",
                rx.stats
            );
            // The first whole frame from `skip`.
            let first = skip.div_ceil(FRAME);
            assert_eq!(rx.stats.frames as usize, 12 - first);
            assert_eq!(d, data[first * DATA..]);
            assert_eq!(m, mc[first * MC..]);
        }
    }

    #[test]
    fn rides_out_errors_and_finds_frames_again_after_a_gap() {
        let (mut bits, ..) = stream(30, 9);
        // A bit error in every frame's fixed bits, three in two of them…
        for f in 0..30 {
            bits[f * FRAME + 2] ^= 1;
        }
        for f in [5, 20] {
            for i in [4, 7, group_at(0) + 1] {
                bits[f * FRAME + i] ^= 1;
            }
        }
        // …and 2223 bits missing (a modem frame that did not decode).
        bits.drain(10 * FRAME + 100..10 * FRAME + 100 + 2223);
        let mut rx = EdmacRx::new();
        let (mut d, mut m) = (Vec::new(), Vec::new());
        rx.push(&bits, &mut d, &mut m);
        assert!(rx.stats.locked, "{:?}", rx.stats);
        assert_eq!(rx.stats.losses, 1, "{:?}", rx.stats);
        // 10 frames before the gap; after it, all but those the search
        // needed, the frame the gap fell in, and the two it lost on.
        assert!(rx.stats.frames >= 24, "{:?}", rx.stats);
    }

    #[test]
    fn random_bits_are_not_edmac() {
        let mut next = rng(77);
        let bits: Vec<u8> = (0..100_000).map(|_| (next() & 1) as u8).collect();
        let mut rx = EdmacRx::new();
        rx.push(&bits, &mut Vec::new(), &mut Vec::new());
        assert_eq!(rx.stats.frames, 0);
    }

    // Independent fixture from Comtech's diagram, including varying
    // management bits. The long last slot must stay contiguous.
    fn long_stream(frames: usize) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        long_stream_of(FRAME2, frames)
    }

    fn long_stream_of(len: usize, frames: usize) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        let mut next = rng(102);
        let (mut wire, mut user, mut overhead) = (Vec::new(), Vec::new(), Vec::new());
        for _ in 0..frames {
            let start = wire.len();
            wire.extend((0..len).map(|_| (next() & 1) as u8));
            for i in 0..12 {
                wire[start + i] = ((0xE8C >> (11 - i)) & 1) as u8;
            }
            for (a, b) in [(12, 204), (213, 405), (414, 606), (615, 807), (816, len)] {
                user.extend_from_slice(&wire[start + a..start + b]);
            }
            for a in [204, 405, 606, 807] {
                overhead.extend_from_slice(&wire[start + a..start + a + 9]);
            }
        }
        (wire, user, overhead)
    }

    #[test]
    fn edmac2_manual_layout_at_arbitrary_phase_and_chunk_boundaries() {
        for skip in [0usize, 1, 150, 2927] {
            for inverted in [false, true] {
                let (mut wire, user, overhead) = long_stream(12);
                if inverted {
                    wire.iter_mut().for_each(|b| *b ^= 1);
                }
                let mut rx = EdmacRx::new();
                let (mut data, mut mc) = (Vec::new(), Vec::new());
                for bits in wire[skip..].chunks(137) {
                    rx.push(bits, &mut data, &mut mc);
                }
                let first = skip.div_ceil(2928);
                assert_eq!(rx.stats.mode, Mode::Edmac2);
                assert!(rx.stats.locked);
                assert_eq!(rx.stats.inverted, inverted);
                assert_eq!(rx.stats.frames, (12 - first) as u64);
                assert_eq!(rx.stats.user_bits, ((12 - first) * 2880) as u64);
                assert_eq!(data, user[first * 2880..]);
                assert_eq!(mc, overhead[first * 36..]);
            }
        }
    }

    #[test]
    fn edmac2_reacquires_after_a_bit_slip() {
        let (mut wire, ..) = long_stream(28);
        wire.drain(9 * FRAME2 + 70..9 * FRAME2 + 71);
        let mut rx = EdmacRx::new();
        for bits in wire.chunks(2223) {
            rx.push(bits, &mut Vec::new(), &mut Vec::new());
        }
        assert!(rx.stats.locked);
        assert_eq!(rx.stats.mode, Mode::Edmac2);
        assert!(rx.stats.losses > 0);
        assert!(rx.stats.frames > 20);
    }

    #[test]
    fn malformed_and_truncated_input_is_bounded_and_does_not_lock() {
        let mut next = rng(971);
        let mut rx = EdmacRx::new();
        for len in [0, 1, 12, 1007, 1008, 2927, 2928, 50_000] {
            let noise: Vec<u8> = (0..len).map(|_| (next() & 1) as u8).collect();
            rx.push(&noise, &mut Vec::new(), &mut Vec::new());
            assert!(!rx.stats.locked);
            assert!(rx.held.len() <= 4 * FRAME3072);
        }
        let (wire, ..) = long_stream(3);
        let mut rx = EdmacRx::new();
        let mut data = Vec::new();
        rx.push(&wire, &mut data, &mut Vec::new());
        assert!(!rx.stats.locked);
        assert!(data.is_empty());
    }
    /// Rate 5/16 BPSK Turbo's 3072-bit frame (CDM-QX manual p. 10-1): the
    /// same sync word and short slots, then a 2256-bit final slot.
    #[test]
    fn frame_3072_locks_at_any_phase_either_way_up() {
        for skip in [0usize, 77, 3071] {
            for inverted in [false, true] {
                let (mut wire, user, overhead) = long_stream_of(FRAME3072, 12);
                if inverted {
                    wire.iter_mut().for_each(|b| *b ^= 1);
                }
                let mut rx = EdmacRx::new();
                let (mut data, mut mc) = (Vec::new(), Vec::new());
                for bits in wire[skip..].chunks(509) {
                    rx.push(bits, &mut data, &mut mc);
                }
                let first = skip.div_ceil(FRAME3072);
                let user_bits = Mode::Long3072.data_bits();
                assert_eq!(user_bits, 3024);
                assert_eq!(rx.stats.mode, Mode::Long3072);
                assert_eq!(rx.stats.inverted, inverted);
                assert_eq!(rx.stats.frames, (12 - first) as u64);
                assert_eq!(data, user[first * user_bits..]);
                assert_eq!(mc, overhead[first * 36..]);
            }
        }
    }

    /// The synthetic long-frame transmitter puts the data where the
    /// receiver reads it, in both long lengths.
    #[test]
    fn frame_long_round_trips() {
        for mode in Mode::LONG {
            let mut next = rng(5);
            let data: Vec<u8> = (0..6 * mode.data_bits())
                .map(|_| (next() & 1) as u8)
                .collect();
            let overhead: Vec<u8> = (0..6 * 36).map(|_| (next() & 1) as u8).collect();
            let mut wire = Vec::new();
            for (d, o) in data
                .chunks(mode.data_bits())
                .zip(overhead.as_chunks::<36>().0)
            {
                frame_long(mode, d, o, &mut wire);
            }
            assert_eq!(wire.len(), 6 * mode.frame_bits());
            let mut rx = EdmacRx::new();
            let (mut got, mut mc) = (Vec::new(), Vec::new());
            rx.push(&wire, &mut got, &mut mc);
            assert_eq!(rx.stats.mode, mode);
            assert!(!rx.stats.inverted);
            assert_eq!((got, mc), (data, overhead));
        }
    }
}
