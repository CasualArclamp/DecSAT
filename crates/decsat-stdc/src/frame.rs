//! The frame layer: unique word, row polarity, deinterleaving, Viterbi and
//! descrambling.
//!
//! A frame is 10368 BPSK symbols (8.64 s at 1200 Bd), sent as 64 rows of
//! 162. The first two symbols of each row are both bit `r` of a 64-bit
//! unique word; the other 160 are coded data. The rows go out permuted:
//! transmitted row `(23·i) mod 64` carries row `i`. The 64 × 160 data
//! symbols are read column by column into 10240 coded symbols: rate ½,
//! K = 7, which decode to 5120 bits. Those are packed MSB first into 640
//! bytes, and each byte is then bit-reversed and, in the 4-byte groups
//! where the scrambling table has a 1, inverted.
//!
//! **Soft symbols** here are as `decsat_modem::conv` takes them: positive
//! for a 0 bit, negative for a 1, the size the confidence, 0 for nothing.
//! BPSK's phase is ambiguous, so either sign may come in: the unique word
//! settles it, row by row.
//!
//! **Row polarity.** A demodulator's carrier loop may slip by 180°
//! mid-frame. On LES 112's recording of 2026-11-11 that happened one to
//! three times in most frames, and a test of the whole unique word at one
//! polarity (SatDump's) lost those frames. Here each row's polarity is
//! chosen from its two unique-word symbols, a change of polarity between
//! rows costing [`FLIP_COST`], so a single bad row is not taken for a slip.
//! A slip inside a row leaves part of that row inverted; the Viterbi
//! decoder corrects that, since the deinterleaver spreads it thinly.
//!
//! **The code.** SatDump gives the generators as 109 and 79 (decimal) with
//! the newest bit at bit 0 of the register, first output first. With the
//! newest bit at bit 6, as `decsat_modem::conv` has it, those are 133₈ and
//! 171₈: the DVB-S code with its two outputs sent Y first, then X.

use decsat_modem::conv::Viterbi;

/// Symbols a second.
pub const SYMBOL_RATE: f64 = 1200.0;
/// Rows in a frame.
pub const ROWS: usize = 64;
/// Symbols in a row: two of unique word, 160 of data.
pub const ROW_SYMBOLS: usize = 162;
/// Data symbols in a row.
const ROW_DATA: usize = ROW_SYMBOLS - 2;
/// Symbols in a frame (8.64 s).
pub const FRAME_SYMBOLS: usize = ROWS * ROW_SYMBOLS;
/// Coded symbols in a frame.
pub const CODED_SYMBOLS: usize = ROWS * ROW_DATA;
/// Decoded bits in a frame.
pub const FRAME_BITS: usize = CODED_SYMBOLS / 2;
/// Decoded bytes in a frame.
pub const FRAME_BYTES: usize = FRAME_BITS / 8;
/// Frames in a day: the frame number counts them from 00:00 UTC.
pub const FRAMES_PER_DAY: u32 = 10000;

/// The unique word, bit `r` in row `r` (transmitted order).
pub const UNIQUE_WORD: [u8; ROWS] = [
    0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 0, 1, 0, 1, 0, 1, 1, 0, 0, 1, 1, 0, 1, 1, 1, 0, 1, 1, 0, 1, 0,
    0, 1, 0, 0, 1, 1, 1, 0, 0, 0, 1, 0, 1, 1, 1, 1, 0, 0, 1, 0, 1, 0, 0, 0, 1, 1, 0, 0, 0, 0, 1, 0,
];

/// Per 4-byte group of the decoded frame: 1 = the group is inverted.
///
/// SatDump gives this as a table. It is the first 160 bits of an 8-bit
/// shift register, x⁸ + x⁶ + x⁵ + x⁴ + 1 (s[i] = s[i−4] ⊕ s[i−5] ⊕ s[i−6] ⊕
/// s[i−8]) started from 0000 0001: found by Berlekamp–Massey 2026-12-04,
/// checked by a test.
pub const SCRAMBLING: [u8; FRAME_BYTES / 4] = [
    0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 1, 1, 0, 0, 0, 1, 0, 0, 1, 0, 1, 1, 1, 0, 0, 0, 0, 0, 0, 1,
    1, 0, 0, 1, 0, 0, 1, 0, 0, 1, 1, 0, 1, 1, 1, 0, 0, 1, 0, 0, 0, 0, 0, 1, 0, 1, 0, 1, 1, 0, 1, 1,
    0, 1, 0, 1, 1, 0, 0, 1, 0, 1, 1, 0, 0, 0, 0, 1, 1, 1, 1, 1, 0, 1, 1, 0, 1, 1, 1, 1, 0, 1, 0, 1,
    1, 1, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 1, 1, 0, 1, 1, 0, 0, 0, 1, 1, 1, 1, 0, 0, 1, 1, 1, 0, 0, 1,
    1, 0, 0, 0, 1, 0, 1, 1, 0, 1, 0, 0, 1, 0, 0, 0, 1, 0, 1, 0, 0, 1, 0, 1, 0, 1, 0, 0, 1, 1, 1, 0,
];

/// Generators with the newest bit at bit 6 (see the module notes): the
/// first symbol of each pair is G_Y's, the second G_X's.
const G_Y: u8 = 0o133;
const G_X: u8 = 0o171;

/// The cost of a change of polarity between rows, in unique-word symbols:
/// more than one row's two symbols (so one bad row stays as it is), less
/// than two rows' four (so a slip that lasts two rows is followed).
pub const FLIP_COST: u32 = 3;
/// At most this many of the 64 rows may have their two unique-word
/// symbols differ (noise; a slip inside one of the two).
pub const MAX_UNEQUAL_ROWS: usize = 8;
/// At most this many unique-word symbols of 128 may be wrong once each
/// row's polarity is chosen.
pub const MAX_UW_ERRORS: u32 = 12;
/// At most this many changes of polarity in a frame.
pub const MAX_FLIPS: u32 = 8;

#[inline]
fn bit(soft: f32) -> u8 {
    (soft < 0.0) as u8
}

#[inline]
fn parity(x: u8) -> u8 {
    (x.count_ones() & 1) as u8
}

/// How the unique word matched at one position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sync {
    /// Unique-word symbols (of 128) wrong after each row's polarity.
    pub uw_errors: u32,
    /// Changes of polarity between rows.
    pub flips: u32,
    /// Per transmitted row: true where the row came in inverted.
    pub inverted: [bool; ROWS],
}

/// The unique word at the start of `sym` (at least [`FRAME_SYMBOLS`]
/// long), or `None` if it is not there.
///
/// A quick test first: the two unique-word symbols of a row are equal,
/// whatever the phase, in all but [`MAX_UNEQUAL_ROWS`] rows. For random
/// data that is about one chance in 10¹⁰. Then each row's polarity is
/// chosen as the module notes say, and the unique word must fit.
pub fn sync_at(sym: &[f32]) -> Option<Sync> {
    assert!(sym.len() >= FRAME_SYMBOLS);
    let mut unequal = 0;
    for r in 0..ROWS {
        let p = r * ROW_SYMBOLS;
        if bit(sym[p]) != bit(sym[p + 1]) {
            unequal += 1;
            if unequal > MAX_UNEQUAL_ROWS {
                return None;
            }
        }
    }
    let s = polarity(|r| (bit(sym[r * ROW_SYMBOLS]), bit(sym[r * ROW_SYMBOLS + 1])));
    (s.uw_errors <= MAX_UW_ERRORS && s.flips <= MAX_FLIPS).then_some(s)
}

/// Each row's polarity by dynamic programming over the rows: the cost of a
/// row is its unique-word symbols that disagree, a change costs
/// [`FLIP_COST`].
fn polarity(row: impl Fn(usize) -> (u8, u8)) -> Sync {
    // cost[p]: the cheapest path ending with the current row at polarity p.
    let mut cost = [0u32; 2];
    let mut from = [[0u8; 2]; ROWS];
    for (r, f) in from.iter_mut().enumerate() {
        let (a, b) = row(r);
        let uw = UNIQUE_WORD[r];
        let here = |p: u8| ((a ^ p) != uw) as u32 + ((b ^ p) != uw) as u32;
        let mut next = [0u32; 2];
        for p in 0..2u8 {
            let stay = cost[p as usize];
            let change = cost[(p ^ 1) as usize] + if r == 0 { 0 } else { FLIP_COST };
            let (best, prev) = if stay <= change {
                (stay, p)
            } else {
                (change, p ^ 1)
            };
            next[p as usize] = best + here(p);
            f[p as usize] = prev;
        }
        cost = next;
    }
    let mut p = if cost[0] <= cost[1] { 0u8 } else { 1u8 };
    let mut inverted = [false; ROWS];
    let mut uw_errors = 0;
    let mut flips = 0;
    for r in (0..ROWS).rev() {
        inverted[r] = p == 1;
        let (a, b) = row(r);
        uw_errors += ((a ^ p) != UNIQUE_WORD[r]) as u32 + ((b ^ p) != UNIQUE_WORD[r]) as u32;
        let prev = from[r][p as usize];
        if r > 0 && prev != p {
            flips += 1;
        }
        p = prev;
    }
    Sync {
        uw_errors,
        flips,
        inverted,
    }
}

/// A decoded frame.
#[derive(Debug, Clone)]
pub struct Frame {
    /// The 640 bytes, descrambled. Packets start at byte 0.
    pub bytes: [u8; FRAME_BYTES],
    /// How the unique word matched.
    pub sync: Sync,
    /// Coded symbols (of 10240) whose sign disagrees with the decoded
    /// bits encoded again: the channel's errors, as the code saw them.
    pub coded_errors: u32,
    /// Where the frame began, in symbols from the start of the stream.
    pub start: u64,
}

impl Frame {
    /// The frame number, bytes 2–3: frames since 00:00 UTC.
    pub fn number(&self) -> u16 {
        u16::from_be_bytes([self.bytes[2], self.bytes[3]])
    }

    /// Seconds after 00:00 UTC at the start of the frame, by the
    /// satellite's clock.
    pub fn time_of_day(&self) -> f64 {
        f64::from(self.number()) * FRAME_SYMBOLS as f64 / SYMBOL_RATE
    }

    /// The channel's symbol error rate, from [`Frame::coded_errors`].
    pub fn channel_ber(&self) -> f64 {
        f64::from(self.coded_errors) / CODED_SYMBOLS as f64
    }
}

/// Undo the row permutation and the interleaver: the 10240 coded symbols,
/// each row's polarity put right.
fn deinterleave(sym: &[f32], sync: &Sync) -> Vec<f32> {
    let mut coded = vec![0.0f32; CODED_SYMBOLS];
    for i in 0..ROWS {
        let tx = (23 * i) % ROWS;
        let sign = if sync.inverted[tx] { -1.0 } else { 1.0 };
        let row = &sym[tx * ROW_SYMBOLS + 2..(tx + 1) * ROW_SYMBOLS];
        for (col, &s) in row.iter().enumerate() {
            coded[col * ROWS + i] = sign * s;
        }
    }
    coded
}

/// Decode the frame at the start of `sym`, its unique word already found.
pub fn decode(sym: &[f32], sync: Sync, start: u64) -> Frame {
    let coded = deinterleave(sym, &sync);
    let mut v = Viterbi::new();
    let mut bits = Vec::with_capacity(FRAME_BITS);
    for pair in coded.as_chunks::<2>().0 {
        v.push(pair[1], pair[0], &mut bits);
    }
    v.flush(&mut bits);
    debug_assert_eq!(bits.len(), FRAME_BITS);

    // The channel's errors: encode again and compare signs. The encoder's
    // state before the frame is not known, so the first 6 bits' outputs
    // are left out.
    let mut reg = 0u8;
    let mut coded_errors = 0;
    for (t, &b) in bits.iter().enumerate() {
        reg = (reg >> 1) | (b << 6);
        if t >= 6 {
            coded_errors += (parity(reg & G_Y) != bit(coded[2 * t])) as u32
                + (parity(reg & G_X) != bit(coded[2 * t + 1])) as u32;
        }
    }

    let mut bytes = [0u8; FRAME_BYTES];
    for (byte, chunk) in bytes.iter_mut().zip(bits.as_chunks::<8>().0) {
        let packed = chunk.iter().fold(0u8, |a, &b| (a << 1) | b);
        *byte = packed.reverse_bits();
    }
    for (group, &s) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(&SCRAMBLING) {
        if s == 1 {
            for b in group {
                *b = !*b;
            }
        }
    }
    Frame {
        bytes,
        sync,
        coded_errors,
        start,
    }
}

/// Encode 640 bytes into a frame's 10368 symbols (+1 for a 0 bit, −1 for
/// a 1): the decoder's steps backwards. For tests and test signals.
pub fn encode(bytes: &[u8; FRAME_BYTES]) -> Vec<f32> {
    let mut b = *bytes;
    for (group, &s) in b.as_chunks_mut::<4>().0.iter_mut().zip(&SCRAMBLING) {
        for x in group {
            *x = if s == 1 { !*x } else { *x }.reverse_bits();
        }
    }
    let mut coded = Vec::with_capacity(CODED_SYMBOLS);
    let mut reg = 0u8;
    for &byte in &b {
        for k in (0..8).rev() {
            reg = (reg >> 1) | (((byte >> k) & 1) << 6);
            coded.push(parity(reg & G_Y));
            coded.push(parity(reg & G_X));
        }
    }
    let mut sym = vec![0.0f32; FRAME_SYMBOLS];
    let level = |b: u8| if b == 0 { 1.0 } else { -1.0 };
    for i in 0..ROWS {
        let tx = (23 * i) % ROWS;
        let row = &mut sym[tx * ROW_SYMBOLS..(tx + 1) * ROW_SYMBOLS];
        row[0] = level(UNIQUE_WORD[tx]);
        row[1] = level(UNIQUE_WORD[tx]);
        for col in 0..ROW_DATA {
            row[col + 2] = level(coded[col * ROWS + i]);
        }
    }
    sym
}

/// Frames taken out of a stream of soft symbols.
///
/// Searching, every position is tried. Once a frame is found the next is
/// looked for [`FRAME_SYMBOLS`] later, give or take [`TRACK_SLACK`]
/// symbols; after [`MAX_MISSES`] frames in a row not found there, it
/// searches again.
pub struct Deframer {
    buf: Vec<f32>,
    /// Stream position of `buf[0]`.
    base: u64,
    locked: bool,
    misses: u32,
}

/// Symbols either side of the expected start tried while locked.
pub const TRACK_SLACK: usize = 4;
/// Frames missed in a row before searching again.
pub const MAX_MISSES: u32 = 3;

impl Default for Deframer {
    fn default() -> Self {
        Self::new()
    }
}

impl Deframer {
    pub fn new() -> Self {
        Deframer {
            buf: Vec::new(),
            base: 0,
            locked: false,
            misses: 0,
        }
    }

    /// Whether it is following frames (as opposed to searching).
    pub fn locked(&self) -> bool {
        self.locked
    }

    /// Take `sym` in; the frames completed go to `out`.
    pub fn push(&mut self, sym: &[f32], out: &mut Vec<Frame>) {
        self.buf.extend_from_slice(sym);
        loop {
            if self.locked {
                // The expected start is TRACK_SLACK into the buffer.
                if self.buf.len() < FRAME_SYMBOLS + 2 * TRACK_SLACK {
                    return;
                }
                let best = (0..=2 * TRACK_SLACK)
                    .filter_map(|k| sync_at(&self.buf[k..]).map(|s| (k, s)))
                    .min_by_key(|(k, s)| (s.uw_errors, k.abs_diff(TRACK_SLACK)));
                match best {
                    Some((k, s)) => {
                        self.misses = 0;
                        out.push(decode(&self.buf[k..], s, self.base + k as u64));
                        self.advance(k + FRAME_SYMBOLS - TRACK_SLACK);
                    }
                    None => {
                        self.misses += 1;
                        if self.misses >= MAX_MISSES {
                            self.locked = false;
                            self.misses = 0;
                        }
                        self.advance(FRAME_SYMBOLS);
                    }
                }
            } else {
                if self.buf.len() < FRAME_SYMBOLS {
                    return;
                }
                let last = self.buf.len() - FRAME_SYMBOLS;
                match (0..=last).find_map(|k| sync_at(&self.buf[k..]).map(|s| (k, s))) {
                    Some((k, s)) => {
                        // A better fit may be a symbol or two on.
                        let (k, s) = (k..=(k + 2).min(last))
                            .filter_map(|j| sync_at(&self.buf[j..]).map(|s| (j, s)))
                            .min_by_key(|(_, s)| s.uw_errors)
                            .unwrap_or((k, s));
                        out.push(decode(&self.buf[k..], s, self.base + k as u64));
                        self.locked = true;
                        self.misses = 0;
                        self.advance(k + FRAME_SYMBOLS - TRACK_SLACK);
                    }
                    None => {
                        self.advance(last + 1);
                        return;
                    }
                }
            }
        }
    }

    /// Forget the first `n` symbols of the buffer.
    fn advance(&mut self, n: usize) {
        let n = n.min(self.buf.len());
        self.buf.drain(..n);
        self.base += n as u64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
        fn gauss(&mut self) -> f32 {
            // Sum of uniforms: near enough to Gaussian for these tests.
            let s: f64 = (0..12)
                .map(|_| (self.next() >> 11) as f64 / (1u64 << 53) as f64)
                .sum();
            (s - 6.0) as f32
        }
    }

    fn payload(seed: u64) -> [u8; FRAME_BYTES] {
        let mut r = Rng(seed | 1);
        let mut b = [0u8; FRAME_BYTES];
        for x in &mut b {
            *x = r.next() as u8;
        }
        b
    }

    #[test]
    fn round_trip_clean() {
        let p = payload(1);
        let sym = encode(&p);
        let s = sync_at(&sym).expect("unique word");
        assert_eq!((s.uw_errors, s.flips), (0, 0));
        let f = decode(&sym, s, 0);
        assert_eq!(f.bytes, p);
        assert!(f.coded_errors == 0);
    }

    #[test]
    fn whole_frame_inverted() {
        let p = payload(2);
        let sym: Vec<f32> = encode(&p).iter().map(|s| -s).collect();
        let s = sync_at(&sym).expect("unique word");
        assert!(s.inverted.iter().all(|&i| i));
        assert_eq!(s.flips, 0);
        assert_eq!(decode(&sym, s, 0).bytes, p);
    }

    #[test]
    fn phase_slips_between_rows() {
        // Slips at rows 20, 37 and 55, as seen on LES 112.
        let p = payload(3);
        let mut sym = encode(&p);
        for &r in &[20, 37, 55] {
            for s in &mut sym[r * ROW_SYMBOLS..] {
                *s = -*s;
            }
        }
        let s = sync_at(&sym).expect("unique word");
        assert_eq!(s.flips, 3);
        assert_eq!(s.uw_errors, 0);
        assert_eq!(decode(&sym, s, 0).bytes, p);
    }

    #[test]
    fn phase_slip_inside_a_row() {
        let p = payload(4);
        let mut sym = encode(&p);
        for s in &mut sym[30 * ROW_SYMBOLS + 81..] {
            *s = -*s;
        }
        let s = sync_at(&sym).expect("unique word");
        let f = decode(&sym, s, 0);
        assert_eq!(f.bytes, p);
        assert!(
            f.coded_errors > 50,
            "the half row is counted: {}",
            f.coded_errors
        );
    }

    #[test]
    fn noisy_frame_decodes() {
        // Es/N0 4 dB: the code's job, with a few unique-word symbols wrong.
        let p = payload(5);
        let mut r = Rng(99);
        let sigma = (0.5 / 10f32.powf(0.4)).sqrt();
        let sym: Vec<f32> = encode(&p).iter().map(|s| s + sigma * r.gauss()).collect();
        let s = sync_at(&sym).expect("unique word");
        let f = decode(&sym, s, 0);
        assert_eq!(f.bytes, p);
        let ber = f.channel_ber();
        assert!(ber > 0.002 && ber < 0.03, "channel BER {ber}");
    }

    #[test]
    fn no_sync_in_noise_or_a_bare_carrier() {
        let mut r = Rng(7);
        let noise: Vec<f32> = (0..FRAME_SYMBOLS * 3).map(|_| r.gauss()).collect();
        assert!((0..2 * FRAME_SYMBOLS).all(|k| sync_at(&noise[k..]).is_none()));
        let carrier = vec![1.0f32; FRAME_SYMBOLS];
        assert!(sync_at(&carrier).is_none());
        let alternating: Vec<f32> = (0..FRAME_SYMBOLS * 2)
            .map(|i| if i % 2 == 0 { 1.0 } else { -1.0 })
            .collect();
        assert!((0..FRAME_SYMBOLS).all(|k| sync_at(&alternating[k..]).is_none()));
    }

    #[test]
    fn deframer_follows_a_stream() {
        // Junk, then five frames back to back, fed in odd-sized pieces.
        let mut r = Rng(11);
        let mut stream: Vec<f32> = (0..3001).map(|_| r.gauss()).collect();
        let lead = stream.len() as u64;
        let payloads: Vec<_> = (0..5).map(|i| payload(100 + i)).collect();
        for p in &payloads {
            stream.extend(encode(p));
        }
        let mut d = Deframer::new();
        let mut frames = Vec::new();
        for piece in stream.chunks(777) {
            d.push(piece, &mut frames);
        }
        // The last frame needs TRACK_SLACK symbols after it.
        d.push(&[0.0; TRACK_SLACK], &mut frames);
        assert_eq!(frames.len(), 5);
        for (i, (f, p)) in frames.iter().zip(&payloads).enumerate() {
            assert_eq!(&f.bytes, p);
            assert_eq!(f.start, lead + (i * FRAME_SYMBOLS) as u64);
        }
        assert!(d.locked());
    }

    #[test]
    fn deframer_follows_a_symbol_slip() {
        // The demodulator loses the last symbol of frame 1, so every frame
        // after it comes one symbol early.
        let payloads: Vec<_> = (0..4).map(|i| payload(200 + i)).collect();
        let mut stream = Vec::new();
        for (i, p) in payloads.iter().enumerate() {
            let mut f = encode(p);
            if i == 1 {
                f.pop();
            }
            stream.extend(f);
        }
        let mut d = Deframer::new();
        let mut frames = Vec::new();
        d.push(&stream, &mut frames);
        d.push(&[0.0; TRACK_SLACK], &mut frames);
        let found: Vec<_> = frames.iter().map(|f| f.bytes).collect();
        assert_eq!(found, payloads, "every frame, the slip followed");
        assert_eq!(frames[2].start, 2 * FRAME_SYMBOLS as u64 - 1);
    }

    #[test]
    fn scrambling_is_an_lfsr() {
        let mut s = vec![0u8, 0, 0, 0, 0, 0, 0, 1];
        while s.len() < SCRAMBLING.len() {
            let i = s.len();
            s.push(s[i - 4] ^ s[i - 5] ^ s[i - 6] ^ s[i - 8]);
        }
        assert_eq!(s, SCRAMBLING);
    }

    #[test]
    fn frame_number_and_time() {
        let mut p = payload(6);
        p[2] = 0x1E;
        p[3] = 0xA1;
        let sym = encode(&p);
        let f = decode(&sym, sync_at(&sym).unwrap(), 0);
        assert_eq!(f.number(), 7841);
        // 7841 frames: 18:49:06.24 UTC.
        assert!((f.time_of_day() - 67746.24).abs() < 1e-6);
    }
}
