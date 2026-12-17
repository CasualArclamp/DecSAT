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
//! A slip inside a row leaves part of that row inverted: the first pass's
//! decoded bits, encoded again, show which part, and it is turned back for
//! a second pass.
//!
//! **Row timing.** A symbol lost or gained mid-frame (the timing loop, or
//! samples dropped on the way from the radio) moves every later row. The
//! same fit lets a row start up to [`MAX_SHIFT`] symbols from where the
//! frame says, a change of shift costing [`SHIFT_COST`], and each row is
//! cut out at its own start.
//!
//! **Start and end.** Every frame is coded on its own, from the encoder's
//! zero state, and its last 6 bits are 0, so it ends there too (22 frames
//! of 22 on the NCS and LES 112, 2026-12-04). The decoder is told both:
//! without that, the first bytes (the frame number) were the first lost
//! on a weak frame.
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
/// Symbols a row's start may be from where the frame's start puts it.
pub const MAX_SHIFT: i32 = 2;
/// The cost of a row's start moving by a symbol, in unique-word symbols:
/// a misplaced row's two symbols are random (1 wrong on average), so a
/// move needs about six rows to back it, and is not made for noise.
pub const SHIFT_COST: u32 = 6;

/// How closely the unique word must fit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Rows (of 64) whose two unique-word symbols may differ (noise; a
    /// jump between the two).
    pub max_unequal_rows: usize,
    /// Unique-word symbols (of 128) that may be wrong once each row's
    /// polarity is chosen.
    pub max_uw_errors: u32,
    /// Changes of polarity between rows.
    pub max_flips: u32,
    /// Moves of the rows' start (symbols lost or gained mid-frame).
    pub max_shifts: u32,
}

/// Searching, where any position may be tried: strict. Random data passes
/// the first test about once in 10¹⁰.
pub const SEARCH: Limits = Limits {
    max_unequal_rows: 8,
    max_uw_errors: 12,
    max_flips: 8,
    max_shifts: 2,
};

/// Following frames, where only the positions a frame after the last are
/// tried: loose, for carriers with many phase jumps (one LES TDM had 12 in
/// a frame). A frame taken this way must also decode with a channel error
/// rate under [`MAX_TRACK_BER`].
pub const TRACK: Limits = Limits {
    max_unequal_rows: 20,
    max_uw_errors: 28,
    max_flips: 20,
    max_shifts: 4,
};

/// A frame found while following must decode with fewer channel errors
/// than this; noise taken for a frame decodes at about 50 %.
pub const MAX_TRACK_BER: f64 = 0.15;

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
    /// Moves of the rows' start.
    pub shifts: u32,
    /// Per transmitted row: true where the row came in inverted.
    pub inverted: [bool; ROWS],
    /// Per transmitted row: its start, in symbols from where the frame's
    /// start puts it.
    pub shift: [i8; ROWS],
}

/// The unique word at the start of `sym` (at least [`FRAME_SYMBOLS`]
/// long) within the [`SEARCH`] limits, or `None`.
pub fn sync_at(sym: &[f32]) -> Option<Sync> {
    sync_within(sym, &SEARCH)
}

/// The unique word at the start of `sym` within `limits`, or `None`.
///
/// A quick test first: the two unique-word symbols of a row are equal,
/// whatever the phase, in all but `max_unequal_rows` rows. Then each
/// row's polarity is chosen as the module notes say, and the unique word
/// must fit.
pub fn sync_within(sym: &[f32], limits: &Limits) -> Option<Sync> {
    assert!(sym.len() >= FRAME_SYMBOLS);
    let mut unequal = 0;
    for r in 0..ROWS {
        let p = r * ROW_SYMBOLS;
        if bit(sym[p]) != bit(sym[p + 1]) {
            unequal += 1;
            if unequal > limits.max_unequal_rows {
                return None;
            }
        }
    }
    let s = fit(sym);
    (s.uw_errors <= limits.max_uw_errors
        && s.flips <= limits.max_flips
        && s.shifts <= limits.max_shifts)
        .then_some(s)
}

/// The unique word's fit at the start of `sym` with no limits: the rows
/// whose two symbols differ, and the polarity fit. For reports of a frame
/// missed.
pub fn measure(sym: &[f32]) -> (usize, Sync) {
    assert!(sym.len() >= FRAME_SYMBOLS);
    let unequal = (0..ROWS)
        .filter(|r| bit(sym[r * ROW_SYMBOLS]) != bit(sym[r * ROW_SYMBOLS + 1]))
        .count();
    (unequal, fit(sym))
}

/// Each row's polarity and start by dynamic programming over the rows.
/// The state is (shift, polarity); a row costs its unique-word symbols
/// that disagree there (both, where the shift runs off the symbols given),
/// a change of polarity [`FLIP_COST`], a move of a symbol [`SHIFT_COST`].
/// The first row is where the frame starts.
fn fit(sym: &[f32]) -> Sync {
    const W: usize = (2 * MAX_SHIFT + 1) as usize;
    const STATES: usize = 2 * W;
    let state = |d: i32, p: u8| (d + MAX_SHIFT) as usize * 2 + p as usize;
    let unpack = |s: usize| ((s / 2) as i32 - MAX_SHIFT, (s % 2) as u8);
    let row_cost = |r: usize, d: i32, p: u8| -> u32 {
        let at = r as i64 * ROW_SYMBOLS as i64 + d as i64;
        // Off the symbols given, or not received (0): the same cost
        // whatever the state, so it does not steer the fit.
        if at < 0
            || at + 1 >= sym.len() as i64
            || sym[at as usize] == 0.0 && sym[at as usize + 1] == 0.0
        {
            return 2;
        }
        let (a, b) = (bit(sym[at as usize]), bit(sym[at as usize + 1]));
        let uw = UNIQUE_WORD[r];
        ((a ^ p) != uw) as u32 + ((b ^ p) != uw) as u32
    };
    const NONE: u32 = u32::MAX / 4;
    let mut cost = [NONE; STATES];
    for p in 0..2 {
        cost[state(0, p)] = row_cost(0, 0, p);
    }
    let mut from = vec![[0u8; STATES]; ROWS];
    for (r, f) in from.iter_mut().enumerate().skip(1) {
        let mut next = [NONE; STATES];
        for (to, slot) in next.iter_mut().enumerate() {
            let (d, p) = unpack(to);
            let mut best = (NONE, 0usize);
            for (prev, &c) in cost.iter().enumerate() {
                let (dp, pp) = unpack(prev);
                if c >= NONE || (d - dp).abs() > 1 {
                    continue;
                }
                let step =
                    c + if pp != p { FLIP_COST } else { 0 } + if dp != d { SHIFT_COST } else { 0 };
                if step < best.0 {
                    best = (step, prev);
                }
            }
            if best.0 < NONE {
                *slot = best.0 + row_cost(r, d, p);
                f[to] = best.1 as u8;
            }
        }
        cost = next;
    }
    // Ties: the state with no shift first.
    let mut s = (0..STATES)
        .min_by_key(|&i| (cost[i], unpack(i).0.abs()))
        .expect("states");
    let mut sync = Sync {
        uw_errors: 0,
        flips: 0,
        shifts: 0,
        inverted: [false; ROWS],
        shift: [0; ROWS],
    };
    for r in (0..ROWS).rev() {
        let (d, p) = unpack(s);
        sync.inverted[r] = p == 1;
        sync.shift[r] = d as i8;
        sync.uw_errors += row_cost(r, d, p);
        if r > 0 {
            let prev = from[r][s] as usize;
            let (dp, pp) = unpack(prev);
            sync.flips += (pp != p) as u32;
            sync.shifts += (dp != d) as u32;
            s = prev;
        }
    }
    sync
}

/// A decoded frame.
#[derive(Debug, Clone)]
pub struct Frame {
    /// The 640 bytes, descrambled. Packets start at byte 0.
    pub bytes: [u8; FRAME_BYTES],
    /// How the unique word matched.
    pub sync: Sync,
    /// Rows found inverted in part (a 180° jump inside the row) and put
    /// right before the second pass.
    pub partial_rows: u32,
    /// Coded symbols (of 10240) whose sign disagrees with the decoded
    /// bits encoded again: the channel's errors, as the code saw them.
    pub coded_errors: u32,
    /// The same, per transmitted row (of 160 data symbols).
    pub row_errors: [u16; ROWS],
    /// Coded symbols (of 10240) received: fewer in a frame the stream
    /// starts or ends inside, its other symbols decoded as erasures.
    pub known_symbols: u32,
    /// Where the frame began, in symbols from the start of the stream.
    pub start: u64,
}

impl Frame {
    /// The frame number, frames since 00:00 UTC: bytes 2–3 of the
    /// Bulletin Board, when the frame starts with one (header 0x7D, 14
    /// bytes) and its checksum is good. Frames that start with another
    /// packet do not say, nor does a damaged Bulletin Board: in a fade on
    /// the air, 2026-12-05, two read 6506 and 8619 among frames 8344–8420.
    pub fn number(&self) -> Option<u16> {
        let bb = &self.bytes[..14];
        let n = u16::from_be_bytes([bb[2], bb[3]]);
        (bb[0] == 0x7D
            && u16::from_be_bytes([bb[12], bb[13]]) == crate::packet::checksum(bb)
            && u32::from(n) < FRAMES_PER_DAY)
            .then_some(n)
    }

    /// Seconds after 00:00 UTC at the start of frame `number`, by the
    /// satellite's clock.
    pub fn time_of_day(number: u16) -> f64 {
        f64::from(number) * FRAME_SYMBOLS as f64 / SYMBOL_RATE
    }

    /// The channel's symbol error rate, from [`Frame::coded_errors`], of
    /// the symbols received.
    pub fn channel_ber(&self) -> f64 {
        f64::from(self.coded_errors) / f64::from(self.known_symbols.max(1))
    }

    /// Whether the stream started or ended inside this frame (part of it
    /// decoded as erasures).
    pub fn partial(&self) -> bool {
        (self.known_symbols as usize) < CODED_SYMBOLS
    }
}

/// A run of a row's data symbols is taken to be inverted (a 180° jump
/// inside the row) when, encoded again, it disagrees with the decoded bits
/// in this many more symbols than it agrees.
pub const MIN_RUN_GAIN: i32 = 10;

/// The frame's rows, each cut out at its own start and its polarity put
/// right. Symbols past the end of `sym` are 0 (nothing known).
fn rows_put_right(sym: &[f32], sync: &Sync) -> Vec<f32> {
    let mut fixed = vec![0.0f32; FRAME_SYMBOLS];
    for (r, row) in fixed
        .as_chunks_mut::<ROW_SYMBOLS>()
        .0
        .iter_mut()
        .enumerate()
    {
        let sign = if sync.inverted[r] { -1.0 } else { 1.0 };
        let at = r as i64 * ROW_SYMBOLS as i64 + i64::from(sync.shift[r]);
        for (k, s) in row.iter_mut().enumerate() {
            let i = at + k as i64;
            if i >= 0 && (i as usize) < sym.len() {
                *s = sign * sym[i as usize];
            }
        }
    }
    fixed
}

/// Undo the row permutation and the interleaver: the 10240 coded symbols.
fn deinterleave(fixed: &[f32]) -> Vec<f32> {
    let mut coded = vec![0.0f32; CODED_SYMBOLS];
    for i in 0..ROWS {
        let tx = (23 * i) % ROWS;
        let row = &fixed[tx * ROW_SYMBOLS + 2..(tx + 1) * ROW_SYMBOLS];
        for (col, &s) in row.iter().enumerate() {
            coded[col * ROWS + i] = s;
        }
    }
    coded
}

/// Viterbi over a frame's coded symbols.
fn viterbi(coded: &[f32]) -> Vec<u8> {
    let mut v = Viterbi::new();
    v.start_in(0);
    let mut bits = Vec::with_capacity(FRAME_BITS);
    for pair in coded.as_chunks::<2>().0 {
        v.push(pair[1], pair[0], &mut bits);
    }
    v.flush_to(0, &mut bits);
    debug_assert_eq!(bits.len(), FRAME_BITS);
    bits
}

/// The decoded bits encoded again, from the encoder's zero state (see
/// the module notes): the coded bits. `Option` for callers that leave
/// some out.
fn reencode(bits: &[u8]) -> Vec<Option<u8>> {
    let mut reg = 0u8;
    let mut out = vec![None; CODED_SYMBOLS];
    for (t, &b) in bits.iter().enumerate() {
        reg = (reg >> 1) | (b << 6);
        out[2 * t] = Some(parity(reg & G_Y));
        out[2 * t + 1] = Some(parity(reg & G_X));
    }
    out
}

/// Per coded symbol: whether its sign disagrees with `expected`. A symbol
/// not received (0) disagrees with nothing.
fn disagreements(coded: &[f32], expected: &[Option<u8>]) -> Vec<bool> {
    coded
        .iter()
        .zip(expected)
        .map(|(&c, e)| c != 0.0 && e.is_some_and(|e| e != bit(c)))
        .collect()
}

/// A row is moved, or turned over, when its data then agrees with the
/// first pass's bits in this many more symbols (of 160).
pub const REALIGN_MARGIN: i32 = 24;

/// Each row's start and polarity from its data: the first pass's bits,
/// encoded again, against the row's 160 data symbols at the shifts either
/// side of the one the unique word gave, either way up. Returns the rows
/// changed; `sync`'s counts are made again.
fn realign(sym: &[f32], sync: &mut Sync, expected: &[Option<u8>]) -> u32 {
    let mut changed = 0;
    for i in 0..ROWS {
        let tx = (23 * i) % ROWS;
        // Agreements minus disagreements at shift d, upright.
        let score = |d: i32| -> i32 {
            let at = tx as i64 * ROW_SYMBOLS as i64 + 2 + i64::from(d);
            (0..ROW_DATA)
                .map(|col| {
                    let k = at + col as i64;
                    match expected[col * ROWS + i] {
                        Some(e) if k >= 0 && (k as usize) < sym.len() => {
                            if bit(sym[k as usize]) == e { 1 } else { -1 }
                        }
                        _ => 0,
                    }
                })
                .sum()
        };
        let d0 = i32::from(sync.shift[tx]);
        let now = score(d0) * if sync.inverted[tx] { -1 } else { 1 };
        let best = (d0 - 1..=d0 + 1)
            .filter(|d| d.abs() <= MAX_SHIFT)
            .map(|d| (d, score(d)))
            .max_by_key(|&(d, sc)| (sc.abs(), -(d - d0).abs()))
            .expect("a shift");
        if best.1.abs() >= now + REALIGN_MARGIN {
            sync.shift[tx] = best.0 as i8;
            sync.inverted[tx] = best.1 < 0;
            changed += 1;
        }
    }
    if changed > 0 {
        sync.flips = sync.inverted.windows(2).filter(|w| w[0] != w[1]).count() as u32;
        sync.shifts = sync.shift.windows(2).filter(|w| w[0] != w[1]).count() as u32;
    }
    changed
}

/// Find the runs inside rows that came in inverted and turn them back:
/// in each transmitted row, the run of data symbols with the most
/// disagreements over agreements (the largest-sum run of ±1). Returns the
/// rows changed.
fn fix_runs(fixed: &mut [f32], wrong: &[bool]) -> u32 {
    let mut changed = 0;
    for i in 0..ROWS {
        let tx = (23 * i) % ROWS;
        // Kadane over +1 (disagrees) / −1 (agrees), along the row.
        let (mut best, mut from, mut to) = (0i32, 0usize, 0usize);
        let (mut sum, mut start) = (0i32, 0usize);
        for col in 0..ROW_DATA {
            sum += if wrong[col * ROWS + i] { 1 } else { -1 };
            if sum <= 0 {
                sum = 0;
                start = col + 1;
            } else if sum > best {
                (best, from, to) = (sum, start, col + 1);
            }
        }
        if best >= MIN_RUN_GAIN {
            let base = tx * ROW_SYMBOLS + 2;
            for s in &mut fixed[base + from..base + to] {
                *s = -*s;
            }
            changed += 1;
        }
    }
    changed
}

/// One pass: the rows as `sync` places them (and `fixed` if given),
/// deinterleaved and decoded; the bits, what they encode to, and the
/// coded symbols that disagree.
struct Pass {
    fixed: Vec<f32>,
    bits: Vec<u8>,
    expected: Vec<Option<u8>>,
    wrong: Vec<bool>,
    errors: usize,
    /// Coded symbols received (not 0).
    known: usize,
}

fn pass(fixed: Vec<f32>) -> Pass {
    let coded = deinterleave(&fixed);
    let known = coded.iter().filter(|&&c| c != 0.0).count();
    let bits = viterbi(&coded);
    let expected = reencode(&bits);
    let wrong = disagreements(&coded, &expected);
    let errors = wrong.iter().filter(|&&w| w).count();
    Pass {
        fixed,
        bits,
        expected,
        wrong,
        errors,
        known,
    }
}

/// Decode the frame at the start of `sym`, its unique word already found.
///
/// Up to three passes. The first pass's decoded bits, encoded again, show
/// rows that are misplaced (a symbol lost or gained mid-frame) or upside
/// down, better than the unique word's two symbols a row can: those rows
/// are placed again and the frame decoded again. Then the same comparison
/// finds runs inside rows that came in inverted (a 180° jump inside the
/// row), and they are turned back for a last pass. A pass is kept only if
/// it disagrees with its own decoded bits less.
pub fn decode(sym: &[f32], sync: Sync, start: u64) -> Frame {
    let mut sync = sync;
    let mut best = pass(rows_put_right(sym, &sync));
    let mut tried = sync.clone();
    if realign(sym, &mut tried, &best.expected) > 0 {
        let p = pass(rows_put_right(sym, &tried));
        if p.errors < best.errors {
            (best, sync) = (p, tried);
        }
    }
    let mut fixed = best.fixed.clone();
    let partial_rows = fix_runs(&mut fixed, &best.wrong);
    let mut kept_runs = 0;
    if partial_rows > 0 {
        let p = pass(fixed);
        if p.errors < best.errors {
            best = p;
            kept_runs = partial_rows;
        }
    }
    let partial_rows = kept_runs;
    let bits = best.bits;
    let coded_errors = best.errors as u32;
    let known_symbols = best.known as u32;
    let mut row_errors = [0u16; ROWS];
    for (k, &w) in best.wrong.iter().enumerate() {
        if w {
            row_errors[(23 * (k % ROWS)) % ROWS] += 1;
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
        partial_rows,
        coded_errors,
        row_errors,
        known_symbols,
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

/// Rows [`find_rows`] needs: 24, 3.2 s. Fewer cannot tell: at the offsets
/// with most equal pairs in 13 rows of random data a third of the changes
/// come right by chance, and 10 of 13 passed.
pub const MIN_ROWS: usize = 24;
/// The most rows [`find_rows`] compares at once: long enough that chance
/// cannot pass, short enough that a symbol slipped in a long listen still
/// leaves a window clear of it.
const ROW_WINDOW: usize = 32;
/// Of a window's changes from row to row, the share that must be the
/// unique word's. Chance gives about a quarter of them at the offsets
/// tried: 18 of 23 by chance, over all the offsets, phases and windows, is
/// under 1e-3 at 24 rows (where an offset of random data is rarely 70 %
/// equal) and far less beyond; a 5 dB TDM's rows are right 98 % of the time, a 180° slip costs
/// one.
const ROW_MATCH: f64 = 0.75;
/// The least share of rows with their first two symbols equal at an offset
/// [`find_rows`] tries (random data has a half).
const ROW_EQUAL: f64 = 0.7;
/// The most share of a stretch's symbol pairs, at either alignment, that
/// may be equal. Inmarsat-C's symbols are scrambled and interleaved: half
/// their pairs are equal. A carrier at 600 Bd or slower timed at 1200 Bd
/// has every pair at one alignment equal, so every row starts with two
/// equal symbols at half the offsets, and over those offsets, the
/// unique word's 64 phases and the windows, chance passed [`ROW_MATCH`]
/// several times a look (Aero P channels at 1545 MHz named TDMs).
const SLOW_PAIRS: f64 = 0.7;

/// Whether `soft` looks slower than 1200 Bd: [`SLOW_PAIRS`] or more of its
/// pairs `(2k + a, 2k + a + 1)` equal, at alignment `a` 0 or 1.
fn paired(soft: &[f32]) -> bool {
    (0..2).any(|a| {
        let pairs = soft.len().saturating_sub(a) / 2;
        pairs > 0
            && (0..pairs)
                .filter(|&k| bit(soft[a + 2 * k]) == bit(soft[a + 2 * k + 1]))
                .count() as f64
                >= SLOW_PAIRS * pairs as f64
    })
}

/// The unique word found in a short stretch of symbols, as Identify looks
/// for it: too short for [`sync_at`]'s whole frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RowMatch {
    /// Where the rows start, in symbols from the start of the stretch, or
    /// of the piece of a long one where it was found (0..162).
    pub offset: usize,
    /// Changes from row to row that were the unique word's, of `of`.
    pub rows: usize,
    pub of: usize,
}

/// Look for the unique word row by row in `soft` (1200 Bd soft symbols,
/// either polarity, with 180° slips in it).
///
/// Every offset in the row where [`ROW_EQUAL`] of the rows have their
/// first two symbols equal is tried: not only the most equal, for columns
/// of fill are equal too (LES 112 had dozens, 427 rows of 427). At each, a
/// row's bit is compared with the row before's — the unique word's
/// changes, so neither polarity nor a slip between matters, and a column
/// of fill (no changes) does not pass — over windows
/// of up to [`ROW_WINDOW`] rows at every phase of the word. Some when a
/// window of [`MIN_ROWS`] or more has [`ROW_MATCH`] of its changes right.
///
/// A long stretch is searched a frame's length at a time, half a frame
/// apart: a symbol slipped in a fade moves the word to another offset, and
/// neither offset then has its rows equal over the whole of it (LES 112
/// over a minute of a recording that fades twice). The offset given is
/// then from that piece's start.
pub fn find_rows(soft: &[f32]) -> Option<RowMatch> {
    let piece = FRAME_SYMBOLS + 2;
    if soft.len() <= piece + FRAME_SYMBOLS / 2 {
        return find_rows_in(soft);
    }
    (0..soft.len() - piece)
        .step_by(FRAME_SYMBOLS / 2)
        .chain(std::iter::once(soft.len() - piece))
        .filter_map(|a| find_rows_in(&soft[a..a + piece]))
        .max_by(|a, b| (a.rows * b.of).cmp(&(b.rows * a.of)))
}

fn find_rows_in(soft: &[f32]) -> Option<RowMatch> {
    let n = soft.len().saturating_sub(2) / ROW_SYMBOLS;
    if n < MIN_ROWS || paired(soft) {
        return None;
    }
    let row_bits = |o: usize| -> Vec<Option<u8>> {
        (0..n)
            .map(|k| o + k * ROW_SYMBOLS)
            .take_while(|&p| p + 1 < soft.len())
            .map(|p| {
                let (a, b) = (bit(soft[p]), bit(soft[p + 1]));
                (a == b).then_some(a)
            })
            .collect()
    };
    let uw_change = |r: usize| UNIQUE_WORD[r % ROWS] ^ UNIQUE_WORD[(r + ROWS - 1) % ROWS];
    let mut best: Option<RowMatch> = None;
    for o in 0..ROW_SYMBOLS {
        let bits = row_bits(o);
        let w = bits.len().min(ROW_WINDOW);
        if w < MIN_ROWS || (bits.iter().flatten().count() as f64) < ROW_EQUAL * bits.len() as f64 {
            continue;
        }
        // Change k is from row k − 1 to row k (k ≥ 1).
        let change: Vec<Option<u8>> = (1..bits.len())
            .map(|k| Some(bits[k]? ^ bits[k - 1]?))
            .collect();
        for r0 in 0..ROWS {
            let hit: Vec<usize> = change
                .iter()
                .enumerate()
                .map(|(i, c)| usize::from(*c == Some(uw_change(r0 + i + 1))))
                .collect();
            let mut sum: usize = hit[..w - 1].iter().sum();
            let mut most = sum;
            for i in w - 1..hit.len() {
                sum = sum + hit[i] - hit[i + 1 - w];
                most = most.max(sum);
            }
            if most as f64 >= ROW_MATCH * (w - 1) as f64
                && best.is_none_or(|b| most * b.of > b.rows * (w - 1))
            {
                best = Some(RowMatch {
                    offset: o,
                    rows: most,
                    of: w - 1,
                });
            }
        }
    }
    best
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
    /// Whether a frame has been found yet. Until then, `head` keeps the
    /// symbols searched past (up to a frame's worth): the end of the frame
    /// the stream started inside.
    found_any: bool,
    head: Vec<f32>,
    /// The last frame's number, for an edge frame to follow on from.
    last_number: Option<u16>,
    misses: u32,
    /// Frames missed while following, in all.
    pub missed: u64,
    /// The last frame missed while following: where it should have
    /// started, its unique word's fit there (rows unequal, fit), and its
    /// channel error rate if it was decoded and refused.
    pub last_miss: Option<Miss>,
}

/// A frame not found where it was expected.
#[derive(Debug, Clone)]
pub struct Miss {
    pub start: u64,
    pub unequal_rows: usize,
    pub sync: Sync,
    pub channel_ber: Option<f64>,
}

/// The least of a frame (in symbols, about 60 %) that must have come for
/// the frame a stream starts or ends inside to be decoded, the rest as
/// erasures. SatDump decodes such frames: a 10-minute cut of a live
/// capture had one at each end, every packet's checksum good.
pub const MIN_EDGE_SYMBOLS: usize = FRAME_SYMBOLS * 3 / 5;

/// The frame number after `n`.
fn next_number(n: u16) -> u16 {
    ((u32::from(n) + 1) % FRAMES_PER_DAY) as u16
}

/// A frame decoded from part of its symbols is kept only if the received
/// symbols agree with it as a followed frame's must, and it says its
/// number (checked against its neighbour by the caller): with many
/// erasures, a wrong decoding can fit the rest.
fn edge_frame_good(f: &Frame) -> bool {
    f.known_symbols as usize >= CODED_SYMBOLS * 3 / 5
        && f.channel_ber() < MAX_TRACK_BER
        && f.number().is_some()
}

/// The frame before the first one found, from `before` (the symbols up to
/// `first_start`, the stream's start inside it), if it decodes as the
/// frame before `first` (that frame's number).
fn head_frame(before: &[f32], first_start: u64, first: Option<u16>) -> Option<Frame> {
    let first = first?;
    let n = before.len().min(FRAME_SYMBOLS);
    if n < MIN_EDGE_SYMBOLS {
        return None;
    }
    let mut sym = vec![0.0f32; FRAME_SYMBOLS - n];
    sym.extend_from_slice(&before[before.len() - n..]);
    let start = first_start.saturating_sub(FRAME_SYMBOLS as u64);
    let f = decode(&sym, fit(&sym), start);
    (edge_frame_good(&f) && next_number(f.number()?) == first).then_some(f)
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
            found_any: false,
            head: Vec::new(),
            last_number: None,
            misses: 0,
            missed: 0,
            last_miss: None,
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
                    .filter_map(|k| sync_within(&self.buf[k..], &TRACK).map(|s| (k, s)))
                    .min_by_key(|(k, s)| (s.uw_errors, k.abs_diff(TRACK_SLACK)));
                let found = best.map(|(k, s)| (k, decode(&self.buf[k..], s, self.base + k as u64)));
                match found {
                    Some((k, f)) if f.channel_ber() < MAX_TRACK_BER => {
                        self.misses = 0;
                        self.last_number = f.number();
                        out.push(f);
                        self.advance(k + FRAME_SYMBOLS - TRACK_SLACK);
                    }
                    refused => {
                        let (unequal_rows, sync) = measure(&self.buf[TRACK_SLACK..]);
                        self.last_miss = Some(Miss {
                            start: self.base + TRACK_SLACK as u64,
                            unequal_rows,
                            sync,
                            channel_ber: refused.map(|(_, f)| f.channel_ber()),
                        });
                        self.missed += 1;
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
                        let f = decode(&self.buf[k..], s, self.base + k as u64);
                        if !self.found_any {
                            self.found_any = true;
                            let mut before = std::mem::take(&mut self.head);
                            before.extend_from_slice(&self.buf[..k]);
                            if let Some(h) = head_frame(&before, self.base + k as u64, f.number()) {
                                out.push(h);
                            }
                        }
                        self.last_number = f.number();
                        out.push(f);
                        self.locked = true;
                        self.misses = 0;
                        self.advance(k + FRAME_SYMBOLS - TRACK_SLACK);
                    }
                    None => {
                        if !self.found_any {
                            self.head.extend_from_slice(&self.buf[..=last]);
                            let over = self.head.len().saturating_sub(FRAME_SYMBOLS);
                            self.head.drain(..over);
                        }
                        self.advance(last + 1);
                        return;
                    }
                }
            }
        }
    }

    /// The stream has ended: the frame it ended inside, if enough of it
    /// came (see [`MIN_EDGE_SYMBOLS`]) and it follows the last frame found.
    pub fn finish(&mut self, out: &mut Vec<Frame>) {
        let Some(last) = self.last_number else { return };
        if !self.locked || self.buf.len() < MIN_EDGE_SYMBOLS + TRACK_SLACK {
            return;
        }
        let k = (0..=(2 * TRACK_SLACK).min(self.buf.len()))
            .map(|k| (k, fit(&self.buf[k..])))
            .min_by_key(|(k, s)| (s.uw_errors, k.abs_diff(TRACK_SLACK)))
            .map(|(k, _)| k)
            .expect("a position");
        let f = decode(&self.buf[k..], fit(&self.buf[k..]), self.base + k as u64);
        if edge_frame_good(&f) && f.number() == Some(next_number(last)) {
            self.last_number = f.number();
            out.push(f);
        }
        let n = self.buf.len();
        self.advance(n);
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

    /// Start `p` with a Bulletin Board for frame `n`, its checksum good.
    fn with_bulletin_board(p: &mut [u8; FRAME_BYTES], n: u16) {
        p[..4].copy_from_slice(&[0x7D, 0x00, (n >> 8) as u8, n as u8]);
        let c = crate::packet::checksum(&p[..14]);
        p[12..14].copy_from_slice(&c.to_be_bytes());
    }

    fn payload(seed: u64) -> [u8; FRAME_BYTES] {
        let mut r = Rng(seed | 1);
        let mut b = [0u8; FRAME_BYTES];
        for x in &mut b {
            *x = r.next() as u8;
        }
        // As on air, the frame ends with the encoder back at zero: the
        // last byte's coded bits are 0.
        b[FRAME_BYTES - 1] = if SCRAMBLING[FRAME_BYTES / 4 - 1] == 1 {
            0xFF
        } else {
            0
        };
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
        assert_eq!(f.partial_rows, 1, "the half row found");
        assert_eq!(f.coded_errors, 0, "and put right");
    }

    #[test]
    fn phase_slips_inside_rows_with_noise() {
        // Two jumps inside rows at Es/N0 6 dB: both runs found, and no
        // other row touched.
        let p = payload(8);
        let mut r = Rng(5);
        let sigma = (0.5 / 10f32.powf(0.6)).sqrt();
        let mut sym: Vec<f32> = encode(&p).iter().map(|s| s + sigma * r.gauss()).collect();
        for s in &mut sym[12 * ROW_SYMBOLS + 40..] {
            *s = -*s;
        }
        for s in &mut sym[40 * ROW_SYMBOLS + 120..] {
            *s = -*s;
        }
        let s = sync_at(&sym).expect("unique word");
        let f = decode(&sym, s, 0);
        assert_eq!(f.bytes, p);
        assert_eq!(f.partial_rows, 2);
    }

    #[test]
    fn no_runs_found_in_plain_noise() {
        // Es/N0 3 dB, no jumps: noise alone must not look like a run.
        for seed in 0..10 {
            let p = payload(300 + seed);
            let mut r = Rng(1000 + seed);
            let sigma = (0.5 / 10f32.powf(0.3)).sqrt();
            let sym: Vec<f32> = encode(&p).iter().map(|s| s + sigma * r.gauss()).collect();
            let f = decode(&sym, sync_at(&sym).expect("unique word"), 0);
            assert_eq!(f.bytes, p);
            assert_eq!(f.partial_rows, 0, "seed {seed}");
        }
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

    /// A stream that starts and ends inside frames: SatDump's captures
    /// lose nothing at either end, nor do ours. 75 % of the first frame
    /// (its start missing) and 70 % of the last, with noise.
    #[test]
    fn edge_frames_decoded_from_part() {
        let mut r = Rng(5);
        // Frames 9998, 9999, 0 and 1, each led by a Bulletin Board's
        // header and frame number.
        let payloads: Vec<_> = (0..4u32)
            .map(|i| {
                let mut p = payload(600 + u64::from(i));
                with_bulletin_board(&mut p, ((9998 + i) % FRAMES_PER_DAY) as u16);
                p
            })
            .collect();
        let mut stream: Vec<f32> = Vec::new();
        for p in &payloads {
            stream.extend(encode(p).iter().map(|&x| x + 0.4 * r.gauss()));
        }
        let cut_front = FRAME_SYMBOLS / 4;
        let cut_back = FRAME_SYMBOLS * 3 / 10;
        let stream = &stream[cut_front..stream.len() - cut_back];
        let mut d = Deframer::new();
        let mut frames = Vec::new();
        for piece in stream.chunks(1000) {
            d.push(piece, &mut frames);
        }
        d.finish(&mut frames);
        let numbers: Vec<_> = frames.iter().map(|f| f.number()).collect();
        assert_eq!(numbers, [Some(9998), Some(9999), Some(0), Some(1)]);
        for (f, p) in frames.iter().zip(&payloads) {
            assert_eq!(&f.bytes, p);
        }
        assert!(frames[0].partial() && frames[3].partial());
        assert!(!frames[1].partial() && !frames[2].partial());
        // Frame 0 began before the stream: at 0, as near as it can say.
        assert_eq!(frames[1].start, (FRAME_SYMBOLS - cut_front) as u64);
    }

    /// Too little of an edge frame, or noise: nothing.
    #[test]
    fn edge_frames_refused_when_short_or_noise() {
        let mut r = Rng(9);
        let payloads: Vec<_> = (0..2u16)
            .map(|i| {
                let mut p = payload(700 + u64::from(i));
                with_bulletin_board(&mut p, 0x1000 + i);
                p
            })
            .collect();
        // Half the first frame: too little.
        let mut stream: Vec<f32> = encode(&payloads[0])[FRAME_SYMBOLS / 2..].to_vec();
        stream.extend(encode(&payloads[1]));
        // Then most of a frame of noise.
        stream.extend((0..FRAME_SYMBOLS * 9 / 10).map(|_| r.gauss()));
        let mut d = Deframer::new();
        let mut frames = Vec::new();
        d.push(&stream, &mut frames);
        d.finish(&mut frames);
        let found: Vec<_> = frames.iter().map(|f| f.bytes).collect();
        assert_eq!(found, [payloads[1]]);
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
    fn symbol_lost_inside_a_frame() {
        // A symbol lost in row 40 (as when the radio drops samples): rows
        // 41–63 come one symbol early. Met while following frames, so at
        // the TRACK limits (searching, a third of the rows misplaced fails
        // the quick test, as it should).
        let p = payload(9);
        let mut sym = encode(&p);
        sym.remove(40 * ROW_SYMBOLS + 77);
        sym.extend(encode(&payload(10)));
        let s = sync_within(&sym, &TRACK).expect("unique word");
        let f = decode(&sym, s, 0);
        assert_eq!(f.bytes, p);
        // Row 40 holds the lost symbol: it may go either way.
        assert_eq!(f.sync.shifts, 1);
        assert!(f.sync.shift[..40].iter().all(|&d| d == 0));
        assert!(f.sync.shift[41..].iter().all(|&d| d == -1));
        assert!(f.coded_errors <= 160, "at most row 40's tail wrong");
    }

    #[test]
    fn symbol_gained_inside_a_frame_with_noise() {
        let p = payload(11);
        let mut r = Rng(21);
        let sigma = (0.5 / 10f32.powf(0.6)).sqrt();
        let mut sym: Vec<f32> = encode(&p).iter().map(|s| s + sigma * r.gauss()).collect();
        sym.insert(20 * ROW_SYMBOLS + 30, 0.3);
        sym.extend(encode(&payload(12)));
        let s = sync_within(&sym, &TRACK).expect("unique word");
        let f = decode(&sym, s, 0);
        assert_eq!(f.bytes, p);
        assert_eq!(f.sync.shifts, 1);
        assert!(f.sync.shift[..20].iter().all(|&d| d == 0));
        assert!(f.sync.shift[21..].iter().all(|&d| d == 1));
    }

    #[test]
    fn deframer_refuses_noise_where_a_frame_was_due() {
        // Frames 0 and 1, then a frame's worth of noise, then frames 3–4:
        // the noise is missed (not decoded as a frame), and the frames
        // after it are found.
        let payloads: Vec<_> = (0..5).map(|i| payload(400 + i)).collect();
        let mut r = Rng(77);
        let mut stream = Vec::new();
        for (i, p) in payloads.iter().enumerate() {
            if i == 2 {
                stream.extend((0..FRAME_SYMBOLS).map(|_| r.gauss()));
            } else {
                stream.extend(encode(p));
            }
        }
        let mut d = Deframer::new();
        let mut frames = Vec::new();
        d.push(&stream, &mut frames);
        d.push(&[0.0; TRACK_SLACK], &mut frames);
        let found: Vec<_> = frames.iter().map(|f| f.bytes).collect();
        assert_eq!(found, [payloads[0], payloads[1], payloads[3], payloads[4]]);
        assert_eq!(d.missed, 1);
        assert_eq!(
            d.last_miss.as_ref().unwrap().start,
            2 * FRAME_SYMBOLS as u64
        );
    }

    #[test]
    fn rows_found_in_four_seconds() {
        // 4 s across two frames, at an offset in the row, noisy (Es/N0
        // 5 dB) and turned over: found, at that offset.
        let mut sym = encode(&payload(31));
        sym.extend(encode(&payload(32)));
        let mut r = Rng(5);
        let sigma = (0.5 / 10f32.powf(0.5)).sqrt();
        let from = 40 * ROW_SYMBOLS + 57;
        let cut: Vec<f32> = sym[from..from + 4800]
            .iter()
            .map(|s| -s + sigma * r.gauss())
            .collect();
        let m = find_rows(&cut).expect("rows");
        assert_eq!(m.offset, ROW_SYMBOLS - 57);
        assert!(m.rows >= 24, "{m:?}");
        // With 180° slips in it: still found.
        let mut slipped = cut.clone();
        for at in [900, 2000, 3500] {
            slipped[at..].iter_mut().for_each(|s| *s = -*s);
        }
        assert!(find_rows(&slipped).is_some());
        // 2 s is too short to tell.
        assert_eq!(find_rows(&cut[..2400]), None);
        // A minute with a symbol lost in the middle: found either side.
        let mut long: Vec<f32> = (0..7).flat_map(|k| encode(&payload(40 + k))).collect();
        long.remove(30_000);
        let long: Vec<f32> = long.iter().map(|s| s + sigma * r.gauss()).collect();
        assert!(
            find_rows(&long).is_some_and(|m| m.rows >= 28),
            "{:?}",
            find_rows(&long)
        );
    }

    #[test]
    fn no_rows_in_noise_or_other_bpsk() {
        let mut r = Rng(17);
        for _ in 0..20 {
            let noise: Vec<f32> = (0..4800).map(|_| r.gauss()).collect();
            assert_eq!(find_rows(&noise), None);
            let data: Vec<f32> = (0..4800)
                .map(|_| if r.next() & 1 == 0 { 1.0 } else { -1.0 })
                .collect();
            assert_eq!(find_rows(&data), None);
            // Data with columns of fill in it, turned over by a slip: not
            // taken for the unique word's.
            let mut fill = data.clone();
            for k in 0..29 {
                let v = if k < 15 { 1.0 } else { -1.0 };
                for c in [40, 41, 90, 91, 92] {
                    fill[k * ROW_SYMBOLS + c] = v;
                }
            }
            assert_eq!(find_rows(&fill), None);
        }
    }

    #[test]
    fn no_rows_in_a_slower_carrier() {
        // 600 Bd BPSK (an Aero P channel) timed at 1200 Bd: every symbol
        // twice, so every row starts with two equal symbols at half the
        // offsets. Six seconds, as Identify's second look; clean and at
        // Es/N0 5 dB; either pairing. Not the unique word (a 1545 MHz
        // recording had 2–5 such carriers named a TDM a scan).
        let mut r = Rng(23);
        let sigma = (0.5 / 10f32.powf(0.5)).sqrt();
        for k in 0..20 {
            let data: Vec<f32> = (0..3601)
                .map(|_| if r.next() & 1 == 0 { 1.0 } else { -1.0 })
                .flat_map(|s| [s, s])
                .skip(k % 2)
                .take(7200)
                .collect();
            assert_eq!(find_rows(&data), None, "clean, seed {k}");
            let noisy: Vec<f32> = data.iter().map(|s| s + sigma * r.gauss()).collect();
            assert_eq!(find_rows(&noisy), None, "noisy, seed {k}");
        }
    }

    #[test]
    fn frame_number_and_time() {
        let mut p = payload(6);
        with_bulletin_board(&mut p, 7841);
        p[0] = 0x7E;
        let sym = encode(&p);
        let f = decode(&sym, sync_at(&sym).unwrap(), 0);
        assert_eq!(f.number(), None, "no Bulletin Board header");
        with_bulletin_board(&mut p, 7841);
        let sym = encode(&p);
        let f = decode(&sym, sync_at(&sym).unwrap(), 0);
        assert_eq!(f.number(), Some(7841));
        // A damaged Bulletin Board (its checksum bad): no number.
        p[3] ^= 0x40;
        let sym = encode(&p);
        let f = decode(&sym, sync_at(&sym).unwrap(), 0);
        assert_eq!(f.number(), None, "checksum bad");
        // 7841 frames: 18:49:06.24 UTC.
        assert!((Frame::time_of_day(7841) - 67746.24).abs() < 1e-6);
    }
}
