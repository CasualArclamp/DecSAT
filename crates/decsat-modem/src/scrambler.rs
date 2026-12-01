// made by CasualArclamp
//! Bit scramblers for a modem's data after its FEC, each one configurable:
//!
//! - **Additive**: a linear-feedback shift register's sequence is XORed onto
//!   the data. Any taps, any preset, Fibonacci or Galois wiring, output from
//!   the feedback or from the last stage, the preset loaded in either bit
//!   order, restarted every frame, every n bits or never ([`Additive`]).
//! - **Multiplicative** (self-synchronising): out = in ⊕ in[n−t₁] ⊕ … for
//!   any taps ([`SelfSync`]).
//! - **ITU-T V.35**: the self-synchronising (3, 20) scrambler, with or
//!   without its adverse-state guard ([`Guard`]).
//!
//! [`Spec::parse`] reads one from a short text (the CLI's and the GUI's
//! `--descrambler`); a wiring left out of the text is tried every way
//! ([`Spec::stages`]).
//!
//! **Phase search** ([`search_phases`]). For a primitive polynomial of
//! degree d, every wiring of the register sends a cyclic shift of one
//! m-sequence (period 2^d − 1): Fibonacci or Galois, either output, the
//! preset in either bit order, a start some bits in. Numbering the stages
//! the other way round gives the m-sequence of the reciprocal polynomial,
//! so [`SEARCH`] holds each tap set and its mirror. A sequence restarted
//! every frame is thus known by its phase alone, whatever the register's
//! wiring. The search XORs each of the 2^d − 1 phases onto a few frames and
//! scores the result by structure that a random stream does not have:
//!
//! - HDLC flags (7Eh), upright or inverted;
//! - few runs of six ones (HDLC zero-bit stuffing allows them only in
//!   flags), or of six zeros on an inverted line;
//! - bits equal to the bit 8 places before (idle fill: flags, a constant,
//!   a repeated byte).
//!
//! Each score is turned into a z-score over all the phases, so the data's
//! own statistics set the bar. The few phases that stand out go to the
//! payload search ([`crate::payload`]), whose framers confirm one or none.

/// How the register's stages are connected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wiring {
    /// The taps' stages are XORed into the first stage (a "simple shift
    /// register generator").
    Fibonacci,
    /// The output bit is XORed into the stages after each tap (a "modular
    /// shift register generator"). The output is always the last stage.
    Galois,
}

/// The highest degree a register may have (the state is a `u64`).
pub const MAX_DEGREE: u32 = 63;

/// A linear-feedback shift register that makes a pseudo-random sequence.
///
/// The taps are stage numbers, 1 ..= degree; the highest tap is the degree.
/// Fibonacci: the feedback is the XOR of the tap stages; it goes into stage
/// 1 and every stage moves one on. Galois: the taps are the polynomial's
/// exponents (x^d + Σ x^t + 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lfsr {
    degree: u32,
    /// Fibonacci: bit t−1 for each tap stage t. Galois: bit t for each
    /// exponent t below the degree, and bit 0.
    mask: u64,
    wiring: Wiring,
    /// Fibonacci: the output is the last stage, not the feedback bit.
    out_last: bool,
    /// The state at each restart (stage 1 in bit 0).
    preset: u64,
    /// The preset was given LSB first (for [`Lfsr::init`]).
    init_reversed: bool,
    state: u64,
}

/// `v`'s lowest `n` bits in the opposite order.
fn reverse_bits(v: u64, n: u32) -> u64 {
    (0..n).fold(0, |a, i| a | (((v >> (n - 1 - i)) & 1) << i))
}

/// The ones in `v`, mod 2.
fn parity(v: u64) -> u8 {
    (v.count_ones() & 1) as u8
}

impl Lfsr {
    /// A register. `init`: the preset, written as a number whose most
    /// significant of `degree` bits goes into stage 1 (Fibonacci) or stage
    /// `degree` (Galois); `init_reversed` loads it the other way round.
    pub fn new(
        taps: &[u32],
        wiring: Wiring,
        out_last: bool,
        init: u64,
        init_reversed: bool,
    ) -> Result<Lfsr, String> {
        let degree = *taps.iter().max().ok_or("an LFSR needs taps")?;
        if taps.contains(&0) || degree > MAX_DEGREE {
            return Err(format!("taps must be 1 to {MAX_DEGREE}"));
        }
        let full = (1u64 << degree) - 1;
        if init & !full != 0 {
            return Err(format!("preset {init:#x} is longer than {degree} bits"));
        }
        let (mask, preset) = match wiring {
            Wiring::Fibonacci => (
                taps.iter().fold(0, |a, &t| a | 1 << (t - 1)),
                if init_reversed {
                    init
                } else {
                    reverse_bits(init, degree)
                },
            ),
            Wiring::Galois => (
                taps.iter()
                    .filter(|&&t| t < degree)
                    .fold(1, |a, &t| a | 1 << t),
                if init_reversed {
                    reverse_bits(init, degree)
                } else {
                    init
                },
            ),
        };
        Ok(Lfsr {
            degree,
            mask,
            wiring,
            out_last,
            preset,
            init_reversed,
            state: preset,
        })
    }

    pub fn degree(&self) -> u32 {
        self.degree
    }

    fn full(&self) -> u64 {
        (1u64 << self.degree) - 1
    }

    /// Back to the preset.
    pub fn reset(&mut self) {
        self.state = self.preset;
    }

    /// The next bit of the sequence.
    pub fn next_bit(&mut self) -> u8 {
        let d = self.degree;
        match self.wiring {
            Wiring::Fibonacci => {
                let fb = parity(self.state & self.mask);
                let out = if self.out_last {
                    ((self.state >> (d - 1)) & 1) as u8
                } else {
                    fb
                };
                self.state = ((self.state << 1) | fb as u64) & self.full();
                out
            }
            Wiring::Galois => {
                let out = ((self.state >> (d - 1)) & 1) as u8;
                self.state = (self.state << 1) & self.full();
                if out == 1 {
                    self.state ^= self.mask;
                }
                out
            }
        }
    }

    /// The next `n` bits.
    pub fn bits(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| self.next_bit()).collect()
    }

    /// The same register, its preset `k` bits further on.
    pub fn advanced(mut self, k: usize) -> Lfsr {
        self.reset();
        for _ in 0..k {
            self.next_bit();
        }
        self.preset = self.state;
        self.init_reversed = false;
        self
    }

    /// The preset as [`Lfsr::new`]'s `init` (not reversed) would write it.
    pub fn preset_written(&self) -> u64 {
        match self.wiring {
            Wiring::Fibonacci => reverse_bits(self.preset, self.degree),
            Wiring::Galois => self.preset,
        }
    }

    /// The preset as given: (`init`, `init_reversed`).
    pub fn init(&self) -> (u64, bool) {
        let w = self.preset_written();
        if self.init_reversed {
            (reverse_bits(w, self.degree), true)
        } else {
            (w, false)
        }
    }

    /// The sequence's period from the preset (up to `max` bits; `None`
    /// beyond that or if it never comes back).
    pub fn period(&self, max: usize) -> Option<usize> {
        let mut r = self.clone();
        r.reset();
        (1..=max).find(|_| {
            r.next_bit();
            r.state == r.preset
        })
    }
}

/// When an additive sequence starts again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reset {
    /// At the start of every modem frame.
    Frame,
    /// At the start of every modem frame and every `n` bits after it.
    Bits(usize),
    /// Never: the register runs on across frames.
    Never,
}

/// An additive descrambler: the register's sequence XORed onto the data
/// (the scrambler is the same operation).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Additive {
    pub lfsr: Lfsr,
    pub reset: Reset,
    /// Sequence bits dropped after each restart (a register that runs
    /// through a header first).
    pub skip: usize,
    /// The sequence inverted.
    pub invert: bool,
    /// Bits since the last restart.
    count: usize,
    started: bool,
}

impl Additive {
    pub fn new(lfsr: Lfsr, reset: Reset, skip: usize, invert: bool) -> Additive {
        Additive {
            lfsr,
            reset,
            skip,
            invert,
            count: 0,
            started: false,
        }
    }

    fn restart(&mut self) {
        self.lfsr.reset();
        for _ in 0..self.skip {
            self.lfsr.next_bit();
        }
        self.count = 0;
        self.started = true;
    }

    /// A modem frame starts here.
    pub fn start_frame(&mut self) {
        if self.reset != Reset::Never || !self.started {
            self.restart();
        }
    }

    /// XOR the sequence onto `bits` (which carry on from the last call).
    pub fn apply(&mut self, bits: &mut [u8]) {
        if !self.started {
            self.restart();
        }
        for b in bits.iter_mut() {
            if let Reset::Bits(n) = self.reset
                && self.count == n
            {
                self.restart();
            }
            *b ^= self.lfsr.next_bit() ^ self.invert as u8;
            self.count += 1;
        }
    }
}

/// ITU-T V.35's adverse-state guard, as Comtech's SDR-54A manual describes
/// its V.35 descrambler (section 6.2): a counter, cleared when the bits 1
/// and 9 places back on the line differ, counts the other bits; at 31 it
/// inverts the bit and starts again. It keeps a scrambler from holding a
/// short period on the line. **Not checked against the ITU-T text or a
/// live carrier**: the manual's wording leaves the exact timing open, so
/// the auto search does not try it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Guard {
    pub near: u32,
    pub far: u32,
    pub limit: u32,
}

impl Guard {
    pub const V35: Guard = Guard {
        near: 1,
        far: 9,
        limit: 31,
    };
}

/// A self-synchronising (multiplicative) descrambler: out = in ⊕ in[n−t₁]
/// ⊕ in[n−t₂] …, with an optional [`Guard`]. [`SelfSync::scramble`] is
/// the matching scrambler, for tests and test signals.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelfSync {
    pub taps: Vec<u32>,
    pub guard: Option<Guard>,
    /// The line bits, newest in bit 0.
    history: u64,
    count: u32,
}

impl SelfSync {
    pub fn new(taps: &[u32], guard: Option<Guard>) -> Result<SelfSync, String> {
        if taps.is_empty() || taps.iter().any(|&t| t == 0 || t > 64) {
            return Err("self-synchronising taps must be 1 to 64".into());
        }
        Ok(SelfSync {
            taps: taps.to_vec(),
            guard,
            history: 0,
            count: 0,
        })
    }

    /// ITU-T V.35's: taps 3 and 20.
    pub fn v35(guard: bool) -> SelfSync {
        SelfSync::new(&[3, 20], guard.then_some(Guard::V35)).expect("valid taps")
    }

    fn bit_back(&self, t: u32) -> u8 {
        ((self.history >> (t - 1)) & 1) as u8
    }

    /// The taps' XOR over the line history.
    fn sum(&self) -> u8 {
        self.taps.iter().fold(0, |a, &t| a ^ self.bit_back(t))
    }

    /// Whether the guard inverts the next bit (it looks at the line before
    /// that bit, so scrambler and descrambler agree).
    fn guard_fires(&mut self) -> bool {
        let Some(g) = self.guard else { return false };
        if self.bit_back(g.near) != self.bit_back(g.far) {
            self.count = 0;
            return false;
        }
        self.count += 1;
        if self.count >= g.limit {
            self.count = 0;
            return true;
        }
        false
    }

    pub fn descramble(&mut self, bits: &mut [u8]) {
        for b in bits.iter_mut() {
            let x = *b;
            let flip = self.guard_fires() as u8;
            *b = x ^ self.sum() ^ flip;
            self.history = (self.history << 1) | x as u64;
        }
    }

    pub fn scramble(&mut self, bits: &mut [u8]) {
        for b in bits.iter_mut() {
            let flip = self.guard_fires() as u8;
            let y = *b ^ self.sum() ^ flip;
            self.history = (self.history << 1) | y as u64;
            *b = y;
        }
    }
}

/// One concrete descrambler, with its state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stage {
    None,
    Additive(Additive),
    SelfSync(SelfSync),
}

impl Stage {
    /// A modem frame starts here (an additive sequence may restart).
    pub fn start_frame(&mut self) {
        if let Stage::Additive(a) = self {
            a.start_frame();
        }
    }

    /// Descramble `bits` in place.
    pub fn descramble(&mut self, bits: &mut [u8]) {
        match self {
            Stage::None => {}
            Stage::Additive(a) => a.apply(bits),
            Stage::SelfSync(s) => s.descramble(bits),
        }
    }

    /// Scramble `bits` in place (for tests and test signals).
    pub fn scramble(&mut self, bits: &mut [u8]) {
        match self {
            Stage::None => {}
            Stage::Additive(a) => a.apply(bits),
            Stage::SelfSync(s) => s.scramble(bits),
        }
    }

    pub fn describe(&self) -> String {
        match self {
            Stage::None => "not scrambled".into(),
            Stage::SelfSync(s) => format!(
                "self-synchronising descrambler, taps {}{}",
                join(&s.taps),
                if s.guard.is_some() {
                    ", V.35 adverse-state guard"
                } else {
                    ""
                }
            ),
            Stage::Additive(a) => {
                let r = &a.lfsr;
                let taps: Vec<u32> = match r.wiring {
                    Wiring::Fibonacci => (1..=r.degree)
                        .filter(|t| r.mask >> (t - 1) & 1 == 1)
                        .collect(),
                    Wiring::Galois => (1..r.degree)
                        .filter(|t| r.mask >> t & 1 == 1)
                        .chain([r.degree])
                        .collect(),
                };
                let (init, rev) = r.init();
                format!(
                    "additive ({})/{:x}h{} {}, {}{}{}",
                    join(&taps),
                    init,
                    if rev { " LSB first" } else { "" },
                    match (r.wiring, r.out_last) {
                        (Wiring::Galois, _) => "Galois",
                        (Wiring::Fibonacci, false) => "Fibonacci, output feedback",
                        (Wiring::Fibonacci, true) => "Fibonacci, output last stage",
                    },
                    match a.reset {
                        Reset::Frame => "restarted every frame".to_string(),
                        Reset::Bits(n) => format!("restarted every frame and every {n} bits"),
                        Reset::Never => "free-running".to_string(),
                    },
                    if a.skip > 0 {
                        format!(", {} bits skipped", a.skip)
                    } else {
                        String::new()
                    },
                    if a.invert { ", inverted" } else { "" },
                )
            }
        }
    }
}

fn join(v: &[u32]) -> String {
    v.iter()
        .map(|t| t.to_string())
        .collect::<Vec<_>>()
        .join(",")
}

/// A descrambler as the user gives it. Parts left open (`None`) are tried
/// every way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Spec {
    None,
    Additive {
        taps: Vec<u32>,
        init: u64,
        wiring: Option<Wiring>,
        out_last: Option<bool>,
        init_reversed: Option<bool>,
        reset: Reset,
        skip: usize,
        invert: Option<bool>,
    },
    SelfSync {
        taps: Vec<u32>,
        guard: bool,
    },
}

/// The text forms [`Spec::parse`] takes, for help texts.
pub const SPEC_HELP: &str = "auto (search), none, v35, v35-guard, mult:TAPS (self-synchronising, \
e.g. mult:3,20), add:TAPS:INIT[:OPTION…] (additive, e.g. add:12,9,3,2:0x475:reset=2223). \
Additive options: fib or galois, out=fb or out=last, init=msb or init=lsb, reset=frame, \
reset=never or reset=N, skip=N, inv or noinv (the default). Options left out are tried every way.";

fn parse_num(s: &str) -> Result<u64, String> {
    let s = s.trim();
    let r = if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u64::from_str_radix(h, 16)
    } else if let Some(h) = s.strip_suffix('h').or_else(|| s.strip_suffix('H')) {
        u64::from_str_radix(h, 16)
    } else {
        s.parse()
    };
    r.map_err(|_| format!("`{s}` is not a number"))
}

fn parse_taps(s: &str) -> Result<Vec<u32>, String> {
    let mut t: Vec<u32> = s
        .split([',', ' ', '+'])
        .filter(|x| !x.trim().is_empty())
        .map(|x| parse_num(x).map(|v| v as u32))
        .collect::<Result<_, _>>()?;
    // A polynomial's constant term ("1" or "0") is not a stage.
    t.retain(|&x| x != 0);
    t.sort_unstable();
    t.dedup();
    if t.is_empty() {
        return Err("no taps".into());
    }
    Ok(t)
}

impl Spec {
    /// Read a descrambler from text (see [`SPEC_HELP`]); `Ok(None)` for
    /// `auto` or nothing.
    pub fn parse(text: &str) -> Result<Option<Spec>, String> {
        let text = text.trim().to_ascii_lowercase();
        let mut parts = text.split(':').map(str::trim);
        // `split` always yields at least one part.
        let kind = parts.next().unwrap_or("");
        let spec = match kind {
            "" | "auto" => return Ok(None),
            "none" | "off" => Spec::None,
            "v35" | "v.35" => Spec::SelfSync {
                taps: vec![3, 20],
                guard: false,
            },
            "v35-guard" | "v.35-guard" => Spec::SelfSync {
                taps: vec![3, 20],
                guard: true,
            },
            "mult" | "selfsync" | "multiplicative" => {
                let taps = parse_taps(parts.next().ok_or("mult: needs taps")?)?;
                let guard = match parts.next() {
                    None => false,
                    Some("guard") => true,
                    Some(o) => return Err(format!("unknown option `{o}`")),
                };
                if taps.iter().any(|&t| t > 64) {
                    return Err("self-synchronising taps must be 1 to 64".into());
                }
                Spec::SelfSync { taps, guard }
            }
            "add" | "additive" => {
                let taps = parse_taps(parts.next().ok_or("add: needs taps")?)?;
                let init = parse_num(parts.next().ok_or("add: needs a preset")?)?;
                let (mut wiring, mut out_last, mut init_reversed, mut invert) =
                    (None, None, None, None);
                let (mut reset, mut skip) = (Reset::Frame, 0);
                for o in parts {
                    match o {
                        "fib" | "fibonacci" => wiring = Some(Wiring::Fibonacci),
                        "galois" => wiring = Some(Wiring::Galois),
                        "out=fb" | "out=feedback" => out_last = Some(false),
                        "out=last" => out_last = Some(true),
                        "init=msb" => init_reversed = Some(false),
                        "init=lsb" | "rev" => init_reversed = Some(true),
                        "inv" => invert = Some(true),
                        "noinv" => invert = Some(false),
                        "reset=frame" => reset = Reset::Frame,
                        "reset=never" => reset = Reset::Never,
                        _ => {
                            if let Some(n) = o.strip_prefix("reset=") {
                                let n = parse_num(n)? as usize;
                                if n == 0 {
                                    return Err("reset=0".into());
                                }
                                reset = Reset::Bits(n);
                            } else if let Some(n) = o.strip_prefix("skip=") {
                                skip = parse_num(n)? as usize;
                            } else {
                                return Err(format!("unknown option `{o}`"));
                            }
                        }
                    }
                }
                // Check the taps and preset once.
                Lfsr::new(&taps, Wiring::Fibonacci, false, init, false)?;
                Spec::Additive {
                    taps,
                    init,
                    wiring,
                    out_last,
                    init_reversed,
                    reset,
                    skip,
                    invert,
                }
            }
            other => return Err(format!("unknown descrambler `{other}`")),
        };
        Ok(Some(spec))
    }

    /// Every concrete descrambler the spec allows: one for each way of
    /// filling what it leaves open.
    pub fn stages(&self) -> Vec<Stage> {
        match self {
            Spec::None => vec![Stage::None],
            Spec::SelfSync { taps, guard } => vec![Stage::SelfSync(
                SelfSync::new(taps, guard.then_some(Guard::V35)).expect("checked in parse"),
            )],
            Spec::Additive {
                taps,
                init,
                wiring,
                out_last,
                init_reversed,
                reset,
                skip,
                invert,
            } => {
                // `Option::map_or`: the one given, or both. Inversion left
                // open is not inverted: an inverted sequence only inverts
                // the data, which the payload search reads either way up
                // (HDLC on an inverted line, EDMAC).
                let invs: Vec<bool> = vec![invert.unwrap_or(false)];
                let revs: Vec<bool> = init_reversed.map_or(vec![false, true], |v| vec![v]);
                // (wiring, output last): Galois has one output.
                let mut wirings = Vec::new();
                if *wiring != Some(Wiring::Galois) {
                    for last in out_last.map_or(vec![false, true], |v| vec![v]) {
                        wirings.push((Wiring::Fibonacci, last));
                    }
                }
                if *wiring != Some(Wiring::Fibonacci) && *out_last != Some(false) {
                    wirings.push((Wiring::Galois, true));
                }
                let mut v = Vec::new();
                for &inv in &invs {
                    for &(w, last) in &wirings {
                        for &rev in &revs {
                            let l = Lfsr::new(taps, w, last, *init, rev).expect("checked in parse");
                            v.push(Stage::Additive(Additive::new(l, *reset, *skip, inv)));
                        }
                    }
                }
                v
            }
        }
    }
}

/// The tap sets (Fibonacci stage numbers) whose phases [`search_phases`]
/// tries, each with its mirror: all primitive.
/// - (2,3,9,12): the RCV-20x / IESS-315 TPC modems' (preset 475h there).
/// - (4,7): IEEE 802.11's x⁷ + x⁴ + 1.
/// - (5,9): ITU-T O.153's 511-bit test pattern.
/// - (7,10), (9,11): the 1023- and 2047-bit patterns (ITU-T O.152).
pub const SEARCH: [&[u32]; 10] = [
    &[2, 3, 9, 12],
    &[3, 9, 10, 12],
    &[4, 7],
    &[3, 7],
    &[5, 9],
    &[4, 9],
    &[7, 10],
    &[3, 10],
    &[9, 11],
    &[2, 11],
];

/// The register [`search_phases`] measures phases from: all stages 1,
/// output the feedback bit.
pub fn search_base(taps: &[u32]) -> Lfsr {
    let d = *taps.iter().max().expect("taps");
    Lfsr::new(taps, Wiring::Fibonacci, false, (1 << d) - 1, false).expect("valid taps")
}

/// A phase that stood out.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PhaseHit {
    /// Index into [`SEARCH`].
    pub poly: usize,
    /// Bits after [`search_base`]'s preset.
    pub offset: usize,
    /// Found on differentially decoded data (decode first, then XOR).
    pub diff: bool,
    /// The structure shows inverted (inverted flags, no runs of zeros).
    pub invert: bool,
    /// How far it stands out (z-score).
    pub z: f64,
}

impl PhaseHit {
    /// The descrambler it names: restarted every frame.
    pub fn stage(&self) -> Additive {
        let l = search_base(SEARCH[self.poly]).advanced(self.offset);
        Additive::new(l, Reset::Frame, 0, self.invert)
    }
}

/// The z-score a phase needs to be handed on: over some 30 000 phase
/// readings and five measures, chance reaches about 5. A busy HDLC link
/// (flags only between frames) reaches 8 or more on 16 384 bits.
pub const Z_MIN: f64 = 7.0;
/// Bits looked at in all, shared among the frames.
const SEARCH_BITS: usize = 16_384;

/// Pack bits (0/1 bytes) into words, bit i at word i / 64, bit i % 64; one
/// zero word more, so a window may read past the end.
fn pack(bits: &[u8]) -> Vec<u64> {
    let mut w = vec![0u64; bits.len().div_ceil(64) + 1];
    for (i, &b) in bits.iter().enumerate() {
        w[i / 64] |= ((b & 1) as u64) << (i % 64);
    }
    w
}

/// The 64 bits from bit `p` on.
#[inline]
fn window(w: &[u64], p: usize) -> u64 {
    let (i, s) = (p / 64, p % 64);
    if s == 0 {
        w[i]
    } else {
        (w[i] >> s) | (w[i + 1] << (64 - s))
    }
}

/// The five measures for one phase, summed over the frames: flags,
/// inverted flags, runs of six ones, runs of six zeros (each counted where
/// it starts), bits equal to the one 8 on.
fn measure(frames: &[(Vec<u64>, usize)], m: &[u64], k: usize, d: &mut Vec<u64>) -> [u32; 5] {
    let mut c = [0u32; 5];
    for (f, len) in frames {
        let nw = len.div_ceil(64);
        d.clear();
        d.extend((0..nw).map(|j| f[j] ^ window(m, k + 64 * j)));
        d.push(0);
        d.push(0);
        // Positions p with p + 8 < len are counted.
        let valid = len.saturating_sub(8);
        for j in 0..nw {
            let base = 64 * j;
            if base >= valid {
                break;
            }
            let mask = if valid - base >= 64 {
                u64::MAX
            } else {
                (1u64 << (valid - base)) - 1
            };
            // `a[s]`: the bits s places on from each position.
            let a: [u64; 9] = std::array::from_fn(|s| window(d, base + s));
            // A run of six or more ones (zeros) starting: a zero (one),
            // then six ones (zeros). Counting starts, not every position
            // in a run, keeps the count's spread near Poisson.
            let ones6 = !a[0] & a[1] & a[2] & a[3] & a[4] & a[5] & a[6];
            let zeros6 = a[0] & !(a[1] | a[2] | a[3] | a[4] | a[5] | a[6]);
            let flag = !a[0] & a[1] & a[2] & a[3] & a[4] & a[5] & a[6] & !a[7];
            let iflag = a[0] & !(a[1] | a[2] | a[3] | a[4] | a[5] | a[6]) & a[7];
            c[0] += (flag & mask).count_ones();
            c[1] += (iflag & mask).count_ones();
            c[2] += (ones6 & mask).count_ones();
            c[3] += (zeros6 & mask).count_ones();
            c[4] += (!(a[0] ^ a[8]) & mask).count_ones();
        }
    }
    c
}

/// The median of `v` (reordered).
fn median(v: &mut [f64]) -> f64 {
    let mid = v.len() / 2;
    // `select_nth_unstable_by` puts the mid-th smallest at `mid` without a
    // full sort.
    *v.select_nth_unstable_by(mid, |a, b| a.total_cmp(b)).1
}

/// Try every phase of every register in [`SEARCH`], restarted at each
/// frame's start, on `frames` (each a modem frame's data bits, 0/1), both
/// as they are and differentially decoded. The phases that stand out by
/// [`Z_MIN`] or more, best first, at most `max_hits`.
pub fn search_phases(frames: &[&[u8]], max_hits: usize) -> Vec<PhaseHit> {
    // A few thousand bits are plenty; frames are cut to share them.
    let per = (SEARCH_BITS / frames.len().max(1)).max(512);
    let mut total = 0;
    let mut plain = Vec::new();
    let mut diffed = Vec::new();
    for f in frames {
        if total >= SEARCH_BITS {
            break;
        }
        let f = &f[..f.len().min(per)];
        if f.len() < 64 {
            continue;
        }
        total += f.len();
        plain.push((pack(f), f.len()));
        // Differential decoding within the frame (its first bit has no
        // predecessor here and is left as it is).
        let mut dd = f.to_vec();
        for i in (1..dd.len()).rev() {
            dd[i] ^= f[i - 1];
        }
        diffed.push((pack(&dd), dd.len()));
    }
    if plain.is_empty() {
        return Vec::new();
    }
    let longest = plain.iter().map(|p| p.1).max().unwrap_or(0);
    let mut hits = Vec::new();
    let mut d = Vec::new();
    for (poly, taps) in SEARCH.iter().enumerate() {
        let base = search_base(taps);
        let period = (1usize << base.degree()) - 1;
        let m = pack(&base.clone().bits(period + longest + 128));
        for (diff, set) in [(false, &plain), (true, &diffed)] {
            let counts: Vec<[u32; 5]> = (0..period).map(|k| measure(set, &m, k, &mut d)).collect();
            // Each measure's centre and spread over the phases: the median
            // and the median absolute deviation (× 1.4826, a Gaussian's σ),
            // which the one right phase cannot pull, unlike a mean and a
            // standard deviation (with 127 phases it would hold z to 11).
            let stats: [(f64, f64); 5] = std::array::from_fn(|i| {
                let mut v: Vec<f64> = counts.iter().map(|c| c[i] as f64).collect();
                let med = median(&mut v);
                let mut dev: Vec<f64> = v.iter().map(|x| (x - med).abs()).collect();
                (med, (1.4826 * median(&mut dev)).max(1.0))
            });
            let z = |c: &[u32; 5], i: usize| (c[i] as f64 - stats[i].0) / stats[i].1;
            for (k, c) in counts.iter().enumerate() {
                // (z, inverted): flags up, runs of six down, fill up.
                let best = [
                    (z(c, 0), false),
                    (z(c, 1), true),
                    (-z(c, 2), false),
                    (-z(c, 3), true),
                    (z(c, 4), false),
                ]
                .into_iter()
                .fold((f64::MIN, false), |a, b| if b.0 > a.0 { b } else { a });
                if best.0 >= Z_MIN {
                    hits.push(PhaseHit {
                        poly,
                        offset: k,
                        diff,
                        invert: best.1,
                        z: best.0,
                    });
                }
            }
        }
    }
    // `total_cmp` orders floats (NaN included) so they can be sorted.
    hits.sort_by(|a, b| b.z.total_cmp(&a.z));
    hits.truncate(max_hits);
    hits
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tpc2964::{PERIOD, additive_sequence};

    fn rng(mut s: u64) -> impl FnMut() -> u64 {
        move || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            s
        }
    }

    #[test]
    fn fibonacci_matches_the_tpc_sequence() {
        // tpc2964's four wirings of (2,3,9,12)/475h.
        for last in [false, true] {
            for reversed in [false, true] {
                let mut l =
                    Lfsr::new(&[2, 3, 9, 12], Wiring::Fibonacci, last, 0x475, reversed).unwrap();
                assert_eq!(l.bits(5000), additive_sequence(last, reversed, 5000));
            }
        }
    }

    #[test]
    fn search_registers_are_primitive() {
        for taps in SEARCH {
            let b = search_base(taps);
            let full = (1usize << b.degree()) - 1;
            assert_eq!(b.period(full + 1), Some(full), "{taps:?}");
            let g = Lfsr::new(taps, Wiring::Galois, true, 1, false).unwrap();
            assert_eq!(g.period(full + 1), Some(full), "Galois {taps:?}");
        }
        assert_eq!(search_base(&[2, 3, 9, 12]).period(5000), Some(PERIOD));
    }

    #[test]
    fn every_wiring_is_a_phase_of_the_search_sequences() {
        // (2,3,9,12)/475h every way: some phase of the tap set or its mirror.
        let base: Vec<Vec<u8>> = [0, 1]
            .iter()
            .map(|&i| {
                let mut b = search_base(SEARCH[i]);
                b.bits(2 * PERIOD)
            })
            .collect();
        let spec = Spec::parse("add:12,9,3,2:0x475:noinv").unwrap().unwrap();
        let stages = spec.stages();
        assert_eq!(stages.len(), 6);
        for s in stages {
            let Stage::Additive(mut a) = s else {
                unreachable!()
            };
            let seq = a.lfsr.bits(64);
            let found = base
                .iter()
                .any(|b| (0..PERIOD).any(|k| b[k..k + 64] == seq[..]));
            assert!(found, "{}", Stage::Additive(a).describe());
        }
    }

    #[test]
    fn additive_round_trip_and_reset() {
        let mut next = rng(5);
        let data: Vec<u8> = (0..3 * 2223).map(|_| (next() & 1) as u8).collect();
        for reset in [Reset::Frame, Reset::Bits(1000), Reset::Never] {
            let l = Lfsr::new(&[2, 3, 9, 12], Wiring::Galois, true, 0x475, false).unwrap();
            let mut tx = Additive::new(l.clone(), reset, 7, true);
            let mut rx = Additive::new(l, reset, 7, true);
            let mut sent = data.clone();
            for f in sent.chunks_mut(2223) {
                tx.start_frame();
                tx.apply(f);
            }
            assert_ne!(sent, data);
            for f in sent.chunks_mut(2223) {
                rx.start_frame();
                // In two pieces: the sequence carries on.
                let (a, b) = f.split_at_mut(500);
                rx.apply(a);
                rx.apply(b);
            }
            assert_eq!(sent, data, "{reset:?}");
        }
        // Restarted every frame: each frame takes the same sequence.
        let l = Lfsr::new(&[2, 3, 9, 12], Wiring::Fibonacci, false, 0x475, false).unwrap();
        let mut a = Additive::new(l, Reset::Frame, 0, false);
        let mut z = vec![0u8; 2 * 2223];
        for f in z.chunks_mut(2223) {
            a.start_frame();
            a.apply(f);
        }
        assert_eq!(z[..2223], z[2223..]);
        assert_eq!(z[..2223], additive_sequence(false, false, 2223)[..]);
        // Every 1000 bits: the sequence repeats inside the frame.
        let l = Lfsr::new(&[2, 3, 9, 12], Wiring::Fibonacci, false, 0x475, false).unwrap();
        let mut a = Additive::new(l, Reset::Bits(1000), 0, false);
        let mut z = vec![0u8; 2223];
        a.start_frame();
        a.apply(&mut z);
        assert_eq!(z[..1000], z[1000..2000]);
        assert_eq!(z[..223], z[2000..]);
    }

    #[test]
    fn self_sync_round_trip_and_known_vector() {
        let mut next = rng(9);
        let data: Vec<u8> = (0..5000).map(|_| (next() & 1) as u8).collect();
        for (taps, guard) in [
            (vec![3, 20], false),
            (vec![3, 20], true),
            (vec![2, 3, 9, 12], false),
            (vec![18, 23], false),
        ] {
            let g = guard.then_some(Guard::V35);
            let mut sent = data.clone();
            SelfSync::new(&taps, g).unwrap().scramble(&mut sent);
            assert_ne!(sent, data);
            let mut rx = SelfSync::new(&taps, g).unwrap();
            rx.descramble(&mut sent);
            assert_eq!(sent, data, "{taps:?} {guard}");
        }
        // V.35 on a single 1 then zeros: the impulse response of
        // 1/(1 + x³ + x²⁰): a 1 at 0, 3, 6, 9 … (x³ feedback) until x²⁰
        // comes in.
        let mut b = vec![0u8; 24];
        b[0] = 1;
        SelfSync::v35(false).scramble(&mut b);
        let ones: Vec<usize> = (0..24).filter(|&i| b[i] == 1).collect();
        assert_eq!(ones, vec![0, 3, 6, 9, 12, 15, 18, 20, 21]);
        // The guard: all zeros sent are all zeros on the line without
        // it; with it the line is broken up.
        let mut z = vec![0u8; 200];
        SelfSync::v35(true).scramble(&mut z);
        assert!(z.contains(&1));
        let mut back = z.clone();
        SelfSync::v35(true).descramble(&mut back);
        assert!(back.iter().all(|&b| b == 0));
    }

    #[test]
    fn known_vector_of_the_reported_sequence() {
        // (12,9,3,2)/475h as tpc2964 wires it (Fibonacci, output the
        // feedback, preset MSB into stage 1), worked by hand: 475h = 0100
        // 0111 0101, so stages 1..12 = 0,1,0,0,0,1,1,1,0,1,0,1; feedback =
        // s2 ⊕ s3 ⊕ s9 ⊕ s12 = 0, and after three shifts 0, 0, 1.
        let mut l = Lfsr::new(&[2, 3, 9, 12], Wiring::Fibonacci, false, 0x475, false).unwrap();
        let first = l.bits(4);
        assert_eq!(first, vec![0, 0, 0, 1]);
        assert_eq!(first, additive_sequence(false, false, 4));
    }

    #[test]
    fn parses_specs() {
        assert_eq!(Spec::parse("auto"), Ok(None));
        assert_eq!(Spec::parse(""), Ok(None));
        assert_eq!(Spec::parse("none"), Ok(Some(Spec::None)));
        assert_eq!(
            Spec::parse("V35"),
            Ok(Some(Spec::SelfSync {
                taps: vec![3, 20],
                guard: false
            }))
        );
        let s = Spec::parse("add:12,9,3,2:0x0475:reset=2223")
            .unwrap()
            .unwrap();
        assert_eq!(
            s,
            Spec::Additive {
                taps: vec![2, 3, 9, 12],
                init: 0x475,
                wiring: None,
                out_last: None,
                init_reversed: None,
                reset: Reset::Bits(2223),
                skip: 0,
                invert: None,
            }
        );
        // Fibonacci × 2 outputs + Galois, × 2 preset orders.
        assert_eq!(s.stages().len(), 6);
        let s = Spec::parse("add:1+x2+x3+x9+x12:475h:galois:init=msb:noinv");
        assert!(s.is_err(), "x-terms are not numbers");
        let s = Spec::parse("add:0,2,3,9,12:475h:galois:init=msb:noinv")
            .unwrap()
            .unwrap();
        assert_eq!(s.stages().len(), 1);
        assert_eq!(Spec::parse("mult:3,20").unwrap().unwrap().stages().len(), 1);
        assert!(Spec::parse("add:12,9,3,2").is_err());
        assert!(Spec::parse("add:12,9,3,2:0x2000").is_err());
        assert!(Spec::parse("add:12,9,3,2:0x475:bogus").is_err());
        assert!(Spec::parse("xyz").is_err());
    }

    /// HDLC idle flags with a few frames' worth of random bits between,
    /// as a link's data.
    fn hdlc_like(n: usize, seed: u64, busy: bool) -> Vec<u8> {
        let mut next = rng(seed);
        let mut v = Vec::new();
        while v.len() < n {
            v.extend([0, 1, 1, 1, 1, 1, 1, 0]);
            if busy {
                // Stuffed data: no six ones in a row.
                let mut ones = 0;
                for _ in 0..(200 + next() % 400) {
                    let b = (next() & 1) as u8;
                    v.push(b);
                    ones = if b == 1 { ones + 1 } else { 0 };
                    if ones == 5 {
                        v.push(0);
                        ones = 0;
                    }
                }
            }
        }
        v.truncate(n);
        v
    }

    fn scrambled_frames(stage: &Stage, data: &[u8], len: usize) -> Vec<Vec<u8>> {
        let mut s = stage.clone();
        data.chunks(len)
            .map(|c| {
                let mut c = c.to_vec();
                s.start_frame();
                s.scramble(&mut c);
                c
            })
            .collect()
    }

    #[test]
    fn phase_search_finds_the_reported_scrambler() {
        // The issue's carriers: (12,9,3,2)/475h, restarted every 2223
        // bits; whatever the wiring, its phase is found, idle or busy.
        const L: usize = 2223;
        let stages: Vec<Stage> = ["add:12,9,3,2:0x475:reset=2223", "add:12,9,3,2:0x475:inv"]
            .iter()
            .flat_map(|t| Spec::parse(t).unwrap().unwrap().stages())
            .collect();
        assert_eq!(stages.len(), 12);
        for (i, stage) in stages.into_iter().enumerate() {
            let busy = i % 2 == 1;
            let data = hdlc_like(8 * L, i as u64 + 1, busy);
            let frames = scrambled_frames(&stage, &data, L);
            let refs: Vec<&[u8]> = frames.iter().map(|f| &f[..]).collect();
            let hits = search_phases(&refs, 4);
            assert!(!hits.is_empty(), "{}", stage.describe());
            let h = hits[0];
            assert!(!h.diff, "{}", stage.describe());
            // The hit's sequence, inverted as found, descrambles every
            // frame back to the data.
            let mut a = h.stage();
            let mut back = Vec::new();
            for f in &frames {
                let mut f = f.clone();
                a.start_frame();
                a.apply(&mut f);
                back.extend(f);
            }
            // Inversion of idle fill cannot always be told: compare either
            // way up.
            let inv: Vec<u8> = back.iter().map(|b| b ^ 1).collect();
            assert!(
                back == data || (!busy && inv == data),
                "{}",
                stage.describe()
            );
        }
    }

    #[test]
    fn phase_search_finds_nothing_in_random_data() {
        let mut next = rng(77);
        let frames: Vec<Vec<u8>> = (0..8)
            .map(|_| (0..2223).map(|_| (next() & 1) as u8).collect())
            .collect();
        let refs: Vec<&[u8]> = frames.iter().map(|f| &f[..]).collect();
        let hits = search_phases(&refs, 4);
        assert!(hits.is_empty(), "{hits:?}");
    }
}
