// made by CasualArclamp
//! The streaming BGAN receiver: IQ in, decoded FEC-block payloads out, in real
//! time.
//!
//! ```text
//! FrontEnd (resample, RRC, Gardner)  ->  symbols
//!   Searching: buffer ~0.9 s, 4th-power line -> carrier offset, derotate,
//!              folded differential UW search -> frame offset + level
//!   Locked:    per frame, UW search in a +-320 symbol window (the offset is
//!              piecewise constant on real captures, not a linear drift),
//!              pilot-slope carrier tracking, then per block: pilot
//!              amplitude + linear phase fit, level choice, turbo decode,
//!              acceptance test
//! ```
//!
//! Ported from DecBGAN (`recv.py`, `carrier.py`, `tools/decode_wav.py`); the
//! batch estimators there became loops or fixed-size acquisitions here.
//! Level choice follows `decode_wav.py`: block 0 is the UW's level; blocks
//! 1..7 take the level from the ForwardBearerCodeRateParam AVP at byte 3 of
//! block 0's payload when it is there, else a learned trial order.

use crate::fec::{self, BlockScratch};
use crate::frame::{self, C32, DATA_PER_GROUP, GROUP, GROUPS_PER_BLOCK};
use crate::frontend::FrontEnd;
use crate::spec::{self, F80T45X8B, LEVELS};
use crate::tables;
use rayon::prelude::*;
use rustfft::FftPlanner;
use std::f64::consts::PI;
use std::sync::Arc;
use std::time::Instant;

const MOS: usize = F80T45X8B.mos;
const UWLEN: usize = F80T45X8B.uw_syms;
const RS: f64 = F80T45X8B.rs;
/// Tracking window either side of the predicted UW position, symbols
/// (DecBGAN `track_offsets`: offsets step by tens to ~150 symbols).
const WIN: i64 = 320;
/// Acquisition block lengths (symbols): FFT sizes for the 4th-power line.
const ACQ_N: usize = 1 << 17;
/// Folded-UW peak-to-sidelobe ratio needed to call a lock.
const ACQ_PSR: f64 = 7.0;
/// Frames without a decoded block (and a weak UW) before searching again.
const LOSS_FRAMES: u32 = 25;

/// One accepted FEC block.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BlockOut {
    /// Block index in the frame, 0..8.
    pub block: u8,
    #[serde(with = "decsat_core::static_str")]
    pub level: decsat_core::static_str::Str,
    /// Parity agreement of the re-encode check (0.70 is the acceptance line).
    pub agreement: f32,
    /// Descrambled information bytes (D/8).
    pub payload: Vec<u8>,
}

/// One 80 ms frame.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FrameOut {
    /// Frames since lock.
    pub index: u64,
    #[serde(with = "decsat_core::static_str")]
    /// UW level (the level of block 0).
    pub uw_level: decsat_core::static_str::Str,
    /// UW correlation against the noise floor measured half a frame away.
    pub uw_ratio: f32,
    pub esn0_db: f32,
    /// Accepted blocks, in block order.
    pub blocks: Vec<BlockOut>,
}

/// A block that failed, with the best any level could do (see
/// [`BganRx::set_diag`]).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DiagBlock {
    pub frame: u64,
    pub block: u8,
    #[serde(with = "decsat_core::static_str")]
    pub uw_level: decsat_core::static_str::Str,
    pub esn0_db: f32,
    #[serde(with = "decsat_core::static_str")]
    pub best_level: decsat_core::static_str::Str,
    pub best_agreement: f32,
    pub lr_ok: bool,
    /// Agreement at the best level after 1, 2, 3, 4, 6 iterations.
    pub ag_iters: [f32; 5],
    /// Highest agreement any other level reached after 3 iterations.
    pub wrong_at_3: f32,
}

/// Receiver state for the UI.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct RxStatus {
    pub locked: bool,
    pub frames: u64,
    pub blocks_ok: u64,
    pub blocks_total: u64,
    pub payload_bytes: u64,
    pub esn0_db: f32,
    #[serde(with = "decsat_core::static_str")]
    pub uw_level: decsat_core::static_str::Str,
    pub uw_ratio: f32,
    pub carrier_hz: f64,
    pub clock_ppm: f64,
    /// Per-block-index decode counts.
    pub by_block: [u64; 8],
    /// Decode CPU time over frame time (1.0 = just keeping up).
    pub load: f32,
    /// Frame decoding alone, same scale.
    pub decode_load: f32,
    /// Frames dropped because the decoder fell behind.
    pub dropped_frames: u64,
    /// Set when the ETSI Annex C tables are missing.
    pub tables_missing: bool,
    /// Per level accepted-block counts, in [`spec::LEVELS`] order.
    pub by_level: [u64; 10],
}

/// Learned level order per block index (DecBGAN `decode_wav` predictor):
/// the hint, the last level seen there, then by frequency, then the rest.
#[derive(Default)]
struct Predictor {
    seen: [[u32; 10]; 8],
    last: [Option<usize>; 8],
}

impl Predictor {
    /// Candidate levels for block `b`: the hint, the last level seen there,
    /// then the others by how often they have been seen. Only on an
    /// `explore` frame (or while little has been learned) are levels never
    /// seen at this block index tried too: a block that fails at its
    /// expected level is usually just noisy, and ten blind turbo trials on
    /// every noisy block is most of the receiver's CPU on a real capture.
    fn order(&self, b: usize, hint: Option<usize>, explore: bool) -> Vec<usize> {
        let mut out: Vec<usize> = Vec::with_capacity(10);
        if let Some(h) = hint {
            out.push(h);
        }
        if let Some(l) = self.last[b]
            && !out.contains(&l)
        {
            out.push(l);
        }
        let mut by_freq: Vec<usize> = (0..10).collect();
        by_freq.sort_by_key(|&i| std::cmp::Reverse(self.seen[b][i]));
        for i in by_freq {
            if self.seen[b][i] > 0 && !out.contains(&i) {
                out.push(i);
            }
        }
        let learned: u32 = self.seen[b].iter().sum();
        if explore || learned < 12 {
            for i in 0..10 {
                if !out.contains(&i) {
                    out.push(i);
                }
            }
        }
        out
    }
    fn note(&mut self, b: usize, lv: usize) {
        self.seen[b][lv] += 1;
        self.last[b] = Some(lv);
    }
}

fn level_index(name: &str) -> Option<usize> {
    LEVELS.iter().position(|&l| l == name)
}

/// Per-block levels from a ForwardBearerCodeRateParam AVP at byte 3 of block
/// 0's payload (TS 102 744-3-1 clause 5.7.16, Figure 5.109): `10010 | n-1`
/// then n octets `mii(1) | block(3) | rate(4, signed)`. The first BCtSDU sits
/// after a 3-octet FwdBCtPDUHeader. Predicts 99.35% of levels on real
/// captures (DecBGAN `levels_from_block0`). Entries naming levels this
/// bearer lacks are left `None` so the block is searched instead.
pub fn levels_from_block0(payload: &[u8], uw_level: usize) -> Option<[Option<usize>; 8]> {
    let tag = *payload.get(3)?;
    if !(0x90..=0x97).contains(&tag) {
        return None;
    }
    let n = (tag & 7) as usize + 1;
    if payload.len() < 4 + n {
        return None;
    }
    let mut levels = [Some(uw_level); 8];
    let mut entries: Vec<(usize, Option<usize>)> = Vec::new();
    for k in 0..n {
        let v = payload[4 + k];
        let blk = ((v >> 4) & 7) as usize;
        let mut cr = (v & 0x0F) as i32;
        if cr >= 8 {
            cr -= 16;
        }
        // Table 5.20 spans L8..H6; unknown or unsupported -> None
        let lv = match cr {
            -8..=-4 => None,
            c => spec::code_rate_level(c).and_then(level_index),
        };
        entries.push((blk, lv));
    }
    entries.sort_by_key(|e| e.0);
    // "for the rest of the frame or until another change is signalled"
    for (blk, lv) in entries {
        for l in levels.iter_mut().skip(blk) {
            *l = lv;
        }
    }
    Some(levels)
}

/// One decode pool for every receiver in the process: two threads fewer than
/// the machine has (the rest is for the UI and the front ends), at least two.
pub fn shared_pool() -> Arc<rayon::ThreadPool> {
    static P: std::sync::OnceLock<Arc<rayon::ThreadPool>> = std::sync::OnceLock::new();
    P.get_or_init(|| {
        let n = std::thread::available_parallelism().map_or(4, |n| n.get());
        Arc::new(
            rayon::ThreadPoolBuilder::new()
                .num_threads(n.saturating_sub(2).max(2))
                .thread_name(|i| format!("bgan-fec-{i}"))
                .build()
                .expect("thread pool"),
        )
    })
    .clone()
}

/// Differential UW templates: +-1 per transition, 39 long.
struct Templates {
    w: Vec<[f32; UWLEN - 1]>,
}

impl Templates {
    fn new() -> Self {
        let w = LEVELS
            .iter()
            .map(|l| {
                let b = frame::uw_bits(l);
                let mut t = [0.0f32; UWLEN - 1];
                for k in 0..UWLEN - 1 {
                    t[k] = if b[k + 1] ^ b[k] == 1 { -1.0 } else { 1.0 };
                }
                t
            })
            .collect();
        Templates { w }
    }

    /// |sum_k d[pos+k] * w[k]| for products `d[n] = s[n+1] conj(s[n])`
    /// starting at the UW's first transition (`pos` = UW start in `s`).
    #[inline]
    fn corr_d(&self, level: usize, d: &[C32], pos: usize) -> f32 {
        let w = &self.w[level];
        let mut re = 0.0f32;
        let mut im = 0.0f32;
        for k in 0..UWLEN - 1 {
            re += d[pos + k].re * w[k];
            im += d[pos + k].im * w[k];
        }
        (re * re + im * im).sqrt()
    }

    /// Direct form on symbols (used for the noise-floor probe).
    fn corr(&self, level: usize, s: &[C32], pos: usize) -> f32 {
        let d: Vec<C32> = (0..UWLEN - 1)
            .map(|k| s[pos + k + 1] * s[pos + k].conj())
            .collect();
        self.corr_d(level, &d, 0)
    }

    /// Best (metric, position, level) over UW starts in `lo..hi` of `s`.
    fn best(&self, s: &[C32], lo: usize, hi: usize) -> Option<(f32, usize, usize)> {
        let hi = hi.min(s.len().saturating_sub(UWLEN));
        if lo >= hi {
            return None;
        }
        let d = diffs(&s[lo..hi + UWLEN]);
        let mut best: Option<(f32, usize, usize)> = None;
        for pos in 0..hi - lo {
            for l in 0..self.w.len() {
                let m = self.corr_d(l, &d, pos);
                if best.is_none_or(|b| m > b.0) {
                    best = Some((m, lo + pos, l));
                }
            }
        }
        best
    }
}

/// `d[n] = s[n+1] * conj(s[n])`: insensitive to the carrier phase and to
/// small residual offsets, which is why the UW search works before carrier
/// recovery is exact.
fn diffs(s: &[C32]) -> Vec<C32> {
    s.windows(2).map(|w| w[1] * w[0].conj()).collect()
}

/// The UW correlation folded over the whole frames of a symbol stream.
struct Fold {
    /// Position of the peak in the frame (the UW's start), symbols.
    pos: usize,
    /// The folded sum at the peak.
    peak: f64,
    /// Mean of the folded sum away from the peak.
    mean: f64,
    /// Whole frames folded.
    frames: usize,
    /// Frames whose own correlation at the peak stands well above one
    /// frame's noise.
    frames_hit: usize,
}

impl Fold {
    /// Peak to sidelobe ratio, or 0 when the peak does not come from most
    /// frames: a start-up transient or a burst of interference in a single
    /// frame can dominate a folded sum on its own (pure noise once scored a
    /// PSR of 42 that way), while a real carrier puts its UW in every frame,
    /// far above one frame's noise mean.
    fn psr(&self) -> f64 {
        if self.frames_hit * 10 >= self.frames * 6 {
            self.peak / self.mean
        } else {
            0.0
        }
    }
}

/// Fold `|corr|²` of the UW over the whole frames of `s` (one sample per
/// symbol; a constant carrier offset does not matter). Level-agnostic: per
/// frame and position the best of the ten UWs is taken (the level may change
/// from frame to frame), then summed over frames. `None` when `s` does not
/// hold a whole frame.
fn fold_uw(tpl: &Templates, s: &[C32]) -> Option<Fold> {
    let nfr = s.len() / MOS;
    if nfr == 0 {
        return None;
    }
    let d = diffs(s);
    let per_frame: Vec<Vec<f32>> = (0..nfr)
        .into_par_iter()
        .map(|fr| {
            (0..MOS)
                .map(|p| {
                    let pos = fr * MOS + p;
                    if pos + UWLEN >= d.len() {
                        return 0.0;
                    }
                    (0..LEVELS.len())
                        .map(|l| {
                            let c = tpl.corr_d(l, &d, pos);
                            c * c
                        })
                        .fold(0.0f32, f32::max)
                })
                .collect()
        })
        .collect();
    let mut folded = vec![0.0f64; MOS];
    for pf in &per_frame {
        for (f, v) in folded.iter_mut().zip(pf) {
            *f += *v as f64;
        }
    }
    let (j, &pk) = folded
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.partial_cmp(b.1).unwrap())
        .unwrap();
    let (mut sum, mut cnt) = (0.0, 0usize);
    for (p, v) in folded.iter().enumerate() {
        let dd = (p + MOS - j) % MOS;
        if dd > 3 && dd < MOS - 3 {
            sum += v;
            cnt += 1;
        }
    }
    let mean = (sum / cnt as f64).max(1e-30);
    let per_frame_mean = mean / nfr as f64;
    let frames_hit = per_frame
        .iter()
        .filter(|pf| pf[j] as f64 > 4.0 * per_frame_mean)
        .count();
    Some(Fold {
        pos: j,
        peak: pk,
        mean,
        frames: nfr,
        frames_hit,
    })
}

/// Fewest whole frames [`detect_symbols`] judges on (80 ms each).
pub const MIN_DETECT_FRAMES: usize = 4;

/// A BGAN forward carrier found by its unique word.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sighting {
    /// Peak-to-sidelobe ratio of the folded UW correlation.
    pub psr: f64,
    /// Where the UW starts, symbols from the start of the input, modulo a
    /// frame.
    pub frame_offset: usize,
    /// The coding level whose UW matched in most frames.
    pub uw_level: &'static str,
    /// Whole frames folded.
    pub frames: usize,
    /// Frames whose own UW correlation stood out.
    pub frames_hit: usize,
}

/// Look for the F80T4.5X-8B frame structure — the forward bearer's unique
/// word every 12 096 symbols — in `symbols`, given at one sample per symbol
/// at about 151.2 kBd. Any constant carrier offset or phase is fine (the
/// search is differential). The same test as the receiver's acquisition
/// ([`BganRx`]), so a carrier this finds is one the receiver locks to. Needs
/// [`MIN_DETECT_FRAMES`] whole frames; does not need the Annex C tables.
pub fn detect_symbols(symbols: &[C32]) -> Option<Sighting> {
    static TPL: std::sync::OnceLock<Templates> = std::sync::OnceLock::new();
    if symbols.len() / MOS < MIN_DETECT_FRAMES {
        return None;
    }
    let tpl = TPL.get_or_init(Templates::new);
    let fold = fold_uw(tpl, symbols)?;
    let psr = fold.psr();
    if psr < ACQ_PSR {
        return None;
    }
    // The level: the UW that matches best at the peak, by vote over frames.
    let mut votes = [0usize; LEVELS.len()];
    for fr in 0..fold.frames {
        let p = fr * MOS + fold.pos;
        if p + UWLEN >= symbols.len() {
            continue;
        }
        let best = (0..LEVELS.len())
            .map(|l| (l, tpl.corr(l, symbols, p)))
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(l, _)| l)
            .unwrap_or(0);
        votes[best] += 1;
    }
    // On a tie, the level that comes first in search order.
    let level = (0..LEVELS.len())
        .max_by(|&a, &b| votes[a].cmp(&votes[b]).then(b.cmp(&a)))
        .unwrap_or(0);
    Some(Sighting {
        psr,
        frame_offset: fold.pos,
        uw_level: LEVELS[level],
        frames: fold.frames,
        frames_hit: fold.frames_hit,
    })
}

enum State {
    Searching,
    Locked {
        /// Absolute symbol index of the next frame's UW start.
        next: u64,
        frame_no: u64,
        bad: u32,
    },
}

/// The receiver. Feed baseband with [`BganRx::push`]; collect results with
/// [`BganRx::take_frames`].
pub struct BganRx {
    fe: FrontEnd,
    tpl: Templates,
    state: State,
    /// Recovered symbols; `buf[0]` is absolute symbol `base`.
    buf: Vec<C32>,
    base: u64,
    sym_scratch: Vec<C32>,
    /// Residual carrier (Hz) applied in the symbol domain on top of the
    /// front end's NCO, adapted from the pilots each frame.
    resid_hz: f64,
    predictor: Predictor,
    status: RxStatus,
    frames: Vec<FrameOut>,
    constellation: Vec<C32>,
    pool: Option<Arc<rayon::ThreadPool>>,
    scratch0: BlockScratch,
    /// Decode time spent / frame time elapsed (smoothed).
    load: f32,
    /// Frames' worth of wall-clock debt: positive when decoding lags.
    debt_s: f64,
    /// A file decoded as fast as it can go: never shed work to keep up.
    lossless: bool,
    tables_ok: Option<bool>,
    /// Drop the first symbols of the stream (filter/AGC transient).
    warm: bool,
    diag: bool,
    pub diag_log: Vec<DiagBlock>,
}

impl BganRx {
    /// `fs_in`: sample rate of the baseband handed to `push` (the VFO's DDC
    /// output); it should be at least ~215 kHz (the signal is 189 kHz wide).
    pub fn new(fs_in: f64) -> Self {
        BganRx {
            fe: FrontEnd::new(fs_in),
            tpl: Templates::new(),
            state: State::Searching,
            buf: Vec::new(),
            base: 0,
            sym_scratch: Vec::new(),
            resid_hz: 0.0,
            predictor: Predictor::default(),
            status: RxStatus::default(),
            frames: Vec::new(),
            constellation: Vec::new(),
            pool: Some(shared_pool()),
            scratch0: BlockScratch::new(),
            load: 0.0,
            debt_s: 0.0,
            lossless: false,
            tables_ok: None,
            warm: true,
            diag: false,
            diag_log: Vec::new(),
        }
    }

    /// Run block decodes on this pool (the app's shared FEC pool) instead of
    /// rayon's global one.
    pub fn set_pool(&mut self, pool: Option<Arc<rayon::ThreadPool>>) {
        self.pool = pool;
    }

    /// Decode every frame in full however long it takes (a file read as
    /// fast as possible, where falling behind real time costs nothing).
    /// Otherwise frames are dropped, and fewer levels tried, when decoding
    /// lags real time.
    pub fn set_lossless(&mut self, on: bool) {
        self.lossless = on;
    }

    /// Record, for every block that fails, the best any level could do. Slow;
    /// for analysis only.
    pub fn set_diag(&mut self, on: bool) {
        self.diag = on;
    }

    pub fn status(&self) -> &RxStatus {
        &self.status
    }

    pub fn status_mut(&mut self) -> &mut RxStatus {
        &mut self.status
    }

    /// Offset of the carrier from the VFO centre, Hz (what the front end and
    /// the symbol-domain loop have removed).
    pub fn carrier_offset_hz(&self) -> f64 {
        self.fe.carrier_hz() + self.resid_hz
    }

    /// The VFO was retuned by `hz` (the DDC moved): the offset we have
    /// removed shrinks by as much.
    pub fn retune_hz(&mut self, hz: f64) {
        self.fe.set_carrier_hz(self.fe.carrier_hz() - hz);
    }

    /// A cloud of recent phase-corrected data symbols for a constellation plot.
    pub fn constellation(&self) -> &[C32] {
        &self.constellation
    }

    pub fn take_frames(&mut self) -> Vec<FrameOut> {
        std::mem::take(&mut self.frames)
    }

    /// Drop lock and search again (the carrier moved, or the user asked).
    pub fn reset(&mut self) {
        self.state = State::Searching;
        self.buf.clear();
        self.status.locked = false;
    }

    pub fn push(&mut self, iq: &[C32]) {
        self.sym_scratch.clear();
        self.fe.push(iq, &mut self.sym_scratch);
        self.buf.extend_from_slice(&self.sym_scratch);
        self.status.clock_ppm = self.fe.clock_ppm;
        if self.tables_ok.is_none() {
            self.tables_ok = Some(tables::tables("L3").is_ok());
            self.status.tables_missing = !self.tables_ok.unwrap_or(false);
        }
        loop {
            let progressed = match self.state {
                State::Searching => self.try_acquire(),
                State::Locked { .. } => self.try_frame(),
            };
            if !progressed {
                break;
            }
        }
        self.status.carrier_hz = self.carrier_offset_hz();
    }

    // --- acquisition -----------------------------------------------------

    /// Coarse carrier offset from the 4th-power line (DecBGAN
    /// `blind_carrier_recovery` stage 1). Returns cycles per symbol.
    fn fourth_power_cfo(s: &[C32]) -> f64 {
        let n = s.len(); // a power of two (ACQ_N)
        let mut z: Vec<rustfft::num_complex::Complex<f32>> = s[..n]
            .iter()
            .map(|v| {
                let p = *v * *v;
                let q = p * p;
                rustfft::num_complex::Complex::new(q.re, q.im)
            })
            .collect();
        // remove DC of the 4th power? No: the line itself is what we want; the
        // mean of s^4 is the wanted component at the carrier offset only.
        FftPlanner::<f32>::new().plan_fft_forward(n).process(&mut z);
        let mag: Vec<f32> = z.iter().map(|c| c.norm_sqr()).collect();
        let (mut k, mut best) = (0usize, 0.0f32);
        for (i, &m) in mag.iter().enumerate() {
            if m > best {
                best = m;
                k = i;
            }
        }
        // parabolic interpolation on the log magnitude
        let (a, b, c) = (
            (mag[(k + n - 1) % n].max(1e-30) as f64).ln(),
            (mag[k].max(1e-30) as f64).ln(),
            (mag[(k + 1) % n].max(1e-30) as f64).ln(),
        );
        let den = a - 2.0 * b + c;
        let d = if den.abs() > 1e-12 {
            (0.5 * (a - c) / den).clamp(-0.5, 0.5)
        } else {
            0.0
        };
        let mut kk = k as f64 + d;
        if kk > n as f64 / 2.0 {
            kk -= n as f64;
        }
        kk / n as f64 / 4.0
    }

    fn try_acquire(&mut self) -> bool {
        if self.buf.len() < ACQ_N {
            return false;
        }
        if self.warm {
            // front-end start-up transient (filters, AGC): not signal
            self.buf.drain(..256);
            self.base += 256;
            self.warm = false;
            return true;
        }
        let n = ACQ_N;
        let f = Self::fourth_power_cfo(&self.buf[..n]);
        // derotate the buffer by f (cycles/symbol)
        let mut s: Vec<C32> = self.buf[..n].to_vec();
        for (i, v) in s.iter_mut().enumerate() {
            let (sn, cs) = (-2.0 * PI * f * i as f64).sin_cos();
            *v *= C32::new(cs as f32, sn as f32);
        }
        // Fold |corr|^2 over whole frames (valid while the offset is fixed,
        // true for a few seconds).
        let fold = fold_uw(&self.tpl, &s);
        let psr = fold.as_ref().map_or(0.0, Fold::psr);
        let pos = fold.map_or(0, |f| f.pos);
        if psr < ACQ_PSR {
            // nothing here: slide half a buffer and look again
            let drop = n / 2;
            self.buf.drain(..drop);
            self.base += drop as u64;
            return true;
        }
        // Locked on frame offset `pos`, carrier f. Hand f to the front end
        // (so later symbols arrive derotated), derotate what we hold, and
        // start tracking at the first complete frame.
        let total_hz = self.fe.carrier_hz() + f * RS;
        self.fe.set_carrier_hz(total_hz);
        let nbuf = self.buf.len();
        for (i, v) in self.buf.iter_mut().enumerate() {
            let (sn, cs) = (-2.0 * PI * f * i as f64).sin_cos();
            *v *= C32::new(cs as f32, sn as f32);
        }
        let _ = nbuf;
        self.resid_hz = 0.0;
        self.state = State::Locked {
            next: self.base + pos as u64,
            frame_no: 0,
            bad: 0,
        };
        self.status.locked = true;
        true
    }

    // --- tracking and decoding -------------------------------------------

    fn try_frame(&mut self) -> bool {
        let State::Locked {
            next,
            frame_no,
            bad,
        } = self.state
        else {
            return false;
        };
        // symbols needed: window before, the frame, window after
        let rel = next as i64 - self.base as i64;
        let need = rel + WIN + MOS as i64 + UWLEN as i64 + 8;
        if rel < 0 {
            // behind the buffer start (we were starved): skip a frame
            self.state = State::Locked {
                next: next + MOS as u64,
                frame_no,
                bad,
            };
            return true;
        }
        if (self.buf.len() as i64) < need {
            return false;
        }
        let t0 = Instant::now();
        let lo = (rel - WIN).max(0) as usize;
        let hi = (rel + WIN) as usize;
        let Some((metric, pos, level)) = self.tpl.best(&self.buf, lo, hi + 1) else {
            return false;
        };
        // noise floor half a frame away (DecBGAN `floor_corr`)
        let floor = {
            let mut sum = 0.0f32;
            let mut cnt = 0;
            let start = pos + MOS / 2;
            for k in (0..MOS / 8).step_by(31) {
                if start + k + UWLEN < self.buf.len() {
                    sum += self.tpl.corr(level, &self.buf, start + k);
                    cnt += 1;
                }
            }
            if cnt > 0 { sum / cnt as f32 } else { f32::NAN }
        };
        let ratio = if floor.is_finite() && floor > 0.0 {
            metric / floor
        } else {
            0.0
        };

        let abs_pos = self.base + pos as u64;
        let mut fr: Vec<C32> = self.buf[pos..pos + MOS].to_vec();
        // residual carrier
        let w = -2.0 * PI * self.resid_hz / RS;
        if self.resid_hz != 0.0 {
            for (i, v) in fr.iter_mut().enumerate() {
                let (sn, cs) = (w * i as f64).sin_cos();
                *v *= C32::new(cs as f32, sn as f32);
            }
        }
        self.track_carrier(&fr);

        let out = self.decode_frame(&fr, level, ratio, frame_no);
        let ok = out.blocks.len();
        let dt = t0.elapsed().as_secs_f64();
        // real-time governor bookkeeping: debt grows by decode time, shrinks
        // by the 80 ms of signal each frame represents
        self.debt_s = (self.debt_s + dt - 0.080).max(0.0);
        self.load += 0.1 * ((dt / 0.080) as f32 - self.load);
        self.status.decode_load = self.load;

        // Lost = nothing decodes. (A UW-strength test alone is not enough: the best
        // of ~13000 noise positions clears any small ratio, so a slipped tracker
        // would otherwise sit on a sidelobe for ever.)
        let good = ok > 0;
        let bad = if good { 0 } else { bad + 1 };
        self.frames.push(out);
        // advance
        let next = abs_pos + MOS as u64;
        // trim the buffer: keep window margin before the next frame
        let keep_from = (next as i64 - self.base as i64 - WIN - 8).max(0) as usize;
        if keep_from > 0 {
            self.buf.drain(..keep_from.min(self.buf.len()));
            self.base += keep_from as u64;
        }
        if bad >= LOSS_FRAMES {
            self.state = State::Searching;
            self.status.locked = false;
            self.buf.clear();
        } else {
            self.state = State::Locked {
                next,
                frame_no: frame_no + 1,
                bad,
            };
        }
        true
    }

    /// Pilot-slope frequency error (successive pilots 137 symbols apart; the
    /// unwrap limit is 1/(2*906 us) = 552 Hz, DecBGAN carrier.py).
    fn track_carrier(&mut self, fr: &[C32]) {
        let re = frame::pilot_symbol();
        let mut acc = C32::new(0.0, 0.0);
        let mut prev: Option<C32> = None;
        for g in 0..F80T45X8B.pilot_syms {
            let z = fr[UWLEN + g * GROUP + DATA_PER_GROUP] * re.conj();
            if let Some(p) = prev {
                acc += z * p.conj();
            }
            prev = Some(z);
        }
        if acc.norm() > 0.0 {
            let err_hz = (acc.im as f64).atan2(acc.re as f64) / (2.0 * PI * GROUP as f64) * RS;
            if err_hz.abs() < 500.0 {
                self.resid_hz += 0.3 * err_hz;
                // fold a large residual into the front end's NCO
                if self.resid_hz.abs() > 150.0 {
                    self.fe.set_carrier_hz(self.fe.carrier_hz() + self.resid_hz);
                    self.resid_hz = 0.0;
                }
            }
        }
    }

    /// Per-block amplitude and linear-phase correction from the block's 11
    /// pilots (DecBGAN `prepare`). Returns the block's 1496 symbols at unit
    /// mean power and canonical rotation.
    fn prepare(fr: &[C32], b: usize) -> Vec<C32> {
        let g0 = b * GROUPS_PER_BLOCK;
        let pil_ref = frame::pilot_symbol();
        let mut pl = [C32::new(0.0, 0.0); GROUPS_PER_BLOCK];
        let mut mag = 0.0f32;
        for (gi, p) in pl.iter_mut().enumerate() {
            *p = fr[UWLEN + (g0 + gi) * GROUP + DATA_PER_GROUP];
            mag += p.norm();
        }
        mag /= GROUPS_PER_BLOCK as f32;
        // pilots (1111) sit at the outer-corner magnitude 1.5*sqrt(2)/sqrt(2.5)
        let sc = 1.341_640_8 / (mag + 1e-9);
        // unwrapped phase of pilot * conj(reference) against position
        let mut ph = [0.0f64; GROUPS_PER_BLOCK];
        let mut prev = 0.0f64;
        for gi in 0..GROUPS_PER_BLOCK {
            let z = pl[gi] * pil_ref.conj();
            let mut a = (z.im as f64).atan2(z.re as f64);
            if gi > 0 {
                while a - prev > PI {
                    a -= 2.0 * PI;
                }
                while a - prev < -PI {
                    a += 2.0 * PI;
                }
            }
            ph[gi] = a;
            prev = a;
        }
        // least-squares line through (gi*137 + 136, ph)
        let n = GROUPS_PER_BLOCK as f64;
        let xs: Vec<f64> = (0..GROUPS_PER_BLOCK)
            .map(|g| (g * GROUP + DATA_PER_GROUP) as f64)
            .collect();
        let (sx, sy) = (xs.iter().sum::<f64>(), ph.iter().sum::<f64>());
        let sxx: f64 = xs.iter().map(|x| x * x).sum();
        let sxy: f64 = xs.iter().zip(&ph).map(|(x, y)| x * y).sum();
        let c1 = (n * sxy - sx * sy) / (n * sxx - sx * sx);
        let c0 = (sy - c1 * sx) / n;

        let mut out = Vec::with_capacity(F80T45X8B.teo);
        for gi in 0..GROUPS_PER_BLOCK {
            let base = UWLEN + (g0 + gi) * GROUP;
            for k in 0..DATA_PER_GROUP {
                let x = (gi * GROUP + k) as f64;
                let (s, c) = (-(c0 + c1 * x)).sin_cos();
                out.push(fr[base + k] * sc * C32::new(c as f32, s as f32));
            }
        }
        refine(&mut out);
        out
    }

    fn decode_frame(&mut self, fr: &[C32], uw_level: usize, uw_ratio: f32, index: u64) -> FrameOut {
        let blocks_sym: Vec<Vec<C32>> = (0..F80T45X8B.nblocks)
            .map(|b| Self::prepare(fr, b))
            .collect();

        // Es/N0 from the data symbols' kurtosis (M4/M2^2 inversion, DecBGAN
        // `esn0_from_m4`, calibrated +-0.25 dB over 8..20 dB).
        let (mut m2, mut m4, mut cnt) = (0.0f64, 0.0f64, 0usize);
        for blk in &blocks_sym {
            for v in blk {
                let p = v.norm_sqr() as f64;
                m2 += p;
                m4 += p * p;
                cnt += 1;
            }
        }
        let esn0 = esn0_from_m4((m4 / cnt as f64) / (m2 / cnt as f64).powi(2));
        // Rolling cloud of the last ~4000 data symbols (every 5th of all
        // eight blocks), so the 16 clusters fill in at a glance.
        for blk in &blocks_sym {
            self.constellation.extend(blk.iter().step_by(5).copied());
        }
        let n = self.constellation.len();
        if n > 4096 {
            self.constellation.drain(..n - 4096);
        }

        let mut out = FrameOut {
            index,
            uw_level: LEVELS[uw_level],
            uw_ratio,
            esn0_db: esn0 as f32,
            blocks: Vec::new(),
        };
        self.status.frames += 1;
        self.status.esn0_db = esn0 as f32;
        self.status.uw_level = LEVELS[uw_level];
        self.status.uw_ratio = uw_ratio;
        self.status.blocks_total += 8;

        if self.tables_ok != Some(true) {
            return out;
        }
        // Behind real time by more than ~1 s: shed work rather than queue it.
        let behind = !self.lossless && self.debt_s > 1.0;
        if behind {
            self.status.dropped_frames += 1;
            self.status.blocks_total -= 8;
            return out;
        }
        let tight = !self.lossless && self.debt_s > 0.3;
        let deep = self.lossless;

        // Block 0: the UW's level.
        let mut hints: Option<[Option<usize>; 8]> = None;
        let mut block0_level = uw_level;
        let first = try_levels(&mut self.scratch0, &blocks_sym[0], &[uw_level], tight, deep);
        let first = match first {
            Some(b) => Some(b),
            // UW mis-picked? try the rest, in learned order
            None if !tight => {
                let order: Vec<usize> = self
                    .predictor
                    .order(0, None, true)
                    .into_iter()
                    .filter(|&l| l != uw_level)
                    .collect();
                // none of these is the expected level: 8 iterations each
                try_levels(&mut self.scratch0, &blocks_sym[0], &order, tight, false)
            }
            None => None,
        };
        if let Some(b) = first {
            self.predictor.note(0, b.0);
            block0_level = b.0;
            hints = levels_from_block0(&fec::payload_bytes(&b.1.bits), b.0);
            self.record(&mut out, 0, b);
        }

        // Blocks 1..7 in parallel.
        let orders: Vec<Vec<usize>> = (1..8)
            .map(|b| {
                // Clause 5.7.16: with no AVP every block uses the UW's level.
                let hint = Some(hints.and_then(|h| h[b]).unwrap_or(block0_level));
                // one frame in 16 per block index tries every level
                let explore = (index as usize + b).is_multiple_of(16);
                let mut o = self.predictor.order(b, hint, explore);
                // A level the AVP names is right 99.35 % of the time: when
                // that one fails, the block was mostly too weak for it.
                // Trying the other levels was most of the CPU on real
                // captures, where many blocks go at levels well above what a
                // small dish receives, and rescued none of the blocks that
                // failed at their named level (on a whole capture at ~5.7 dB,
                // 6520 blocks per carrier, it took 1.7 times the CPU). So a
                // live decode tries the named level only. A lossless (file)
                // decode, where CPU time costs nothing but waiting, still
                // tries every level: on a strong carrier the blocks that
                // fail are mostly the 0.65 % where the AVP is wrong, and few
                // enough that the search costs little.
                if !self.lossless && hints.and_then(|h| h[b]).is_some() {
                    o.truncate(1);
                }
                if tight {
                    o.truncate(2);
                }
                o
            })
            .collect();
        let work = || {
            blocks_sym[1..]
                .par_iter()
                .zip(orders.par_iter())
                .map_init(BlockScratch::new, |sc, (sym, order)| {
                    try_levels(sc, sym, order, tight, deep)
                })
                .collect::<Vec<_>>()
        };
        let results = match &self.pool {
            Some(p) => p.install(work),
            None => work(),
        };
        for (i, r) in results.into_iter().enumerate() {
            if let Some(b) = r {
                self.predictor.note(i + 1, b.0);
                self.record(&mut out, i + 1, b);
            } else if self.diag {
                self.diagnose(index, i + 1, &blocks_sym[i + 1], uw_level, esn0 as f32);
            }
        }
        out.blocks.sort_by_key(|b| b.block);
        out
    }

    /// Diagnostics: for a block that failed, the best parity agreement over
    /// every level at full iterations.
    fn diagnose(&mut self, frame: u64, block: usize, sym: &[C32], uw: usize, esn0: f32) {
        let mut best = (0usize, 0.0f32, false);
        for (lv, name) in LEVELS.iter().enumerate() {
            let Ok(t) = tables::tables(name) else {
                continue;
            };
            let d = fec::decode_block(&mut self.scratch0, sym, &t, 8);
            if d.agreement > best.1 {
                best = (lv, d.agreement, d.lr_ok);
            }
        }
        let mut ag_iters = [0.0f32; 5];
        let mut wrong_at_3 = 0.0f32;
        if let Ok(t) = tables::tables(LEVELS[best.0]) {
            for (k, it) in [1usize, 2, 3, 4, 6].into_iter().enumerate() {
                ag_iters[k] = fec::decode_block(&mut self.scratch0, sym, &t, it).agreement;
            }
        }
        for (lv, name) in LEVELS.iter().enumerate() {
            if lv == best.0 {
                continue;
            }
            if let Ok(t) = tables::tables(name) {
                wrong_at_3 =
                    wrong_at_3.max(fec::decode_block(&mut self.scratch0, sym, &t, 3).agreement);
            }
        }
        self.diag_log.push(DiagBlock {
            ag_iters,
            wrong_at_3,
            frame,
            block: block as u8,
            uw_level: LEVELS[uw],
            esn0_db: esn0,
            best_level: LEVELS[best.0],
            best_agreement: best.1,
            lr_ok: best.2,
        });
    }

    fn record(&mut self, out: &mut FrameOut, block: usize, b: (usize, fec::BlockDecode)) {
        let payload = fec::payload_bytes(&b.1.bits);
        self.status.blocks_ok += 1;
        self.status.by_block[block] += 1;
        self.status.by_level[b.0] += 1;
        self.status.payload_bytes += payload.len() as u64;
        out.blocks.push(BlockOut {
            block: block as u8,
            level: LEVELS[b.0],
            agreement: b.1.agreement,
            payload,
        });
    }
}

/// Turbo iterations at the level a block is expected at. Blocks near the
/// threshold keep converging well past 8: on a real capture at Es/N0 ~5 dB,
/// 182 of 3384 R blocks decoded at 16 iterations and 215 at 30. Only a
/// lossless (file) decode runs them, at the expected level only: with no
/// early stop (see `TurboDecoder::decode`) every such decode runs all 30,
/// which about doubles the decode time, too much for a live carrier. A live
/// decode runs 8 at every level.
const EXPECTED_ITERS: usize = 30;

/// Second pass of a block's carrier phase and level, from its own data
/// symbols (`out` is [`BganRx::prepare`]'s, already pilot-corrected).
///
/// The 11 pilots are single symbols: at the Es/N0 of a small dish (~5 dB)
/// their phase is good to ~0.3 rad each and their mean magnitude reads high,
/// which costs 16-QAM a lot. The fourth power of 16-QAM has a mean of
/// -0.68 (real), so a group's 136 data symbols give its phase to within the
/// quarter turn the pilots already fixed: a block-wide estimate first, each
/// group's taken nearest to it (not chained, so one noisy group cannot slip
/// the rest by 90 degrees), and a least-squares line through those. The
/// level comes from the second and fourth moments
/// ([`fec::qam16_signal_power`]). On a real capture at ~5 dB this (with
/// the decoder changes of the same commit) lifted L1 blocks from 426 to 578
/// of 585 and lost no L3 ones.
fn refine(out: &mut [C32]) {
    fn rotate(out: &mut [C32], phase: impl Fn(usize) -> f64) {
        for (i, v) in out.iter_mut().enumerate() {
            let (s, c) = (-phase(i)).sin_cos();
            *v *= C32::new(c as f32, s as f32);
        }
    }
    /// Phase of -sum(s^4) / 4: the data's carrier phase, modulo pi/2, in
    /// (-pi/4, pi/4] (so nearest to what the pilots already removed).
    fn quad_phase(s: &[C32]) -> f64 {
        let z: C32 = s.iter().map(|v| (v * v) * (v * v)).sum();
        f64::from((-z).im).atan2(f64::from((-z).re)) / 4.0
    }
    let block = quad_phase(out);
    rotate(out, |_| block);
    let g = DATA_PER_GROUP;
    let n = out.len() / g;
    if n < 2 {
        // no line through fewer than two groups: the block-wide phase only
        let k = (1.0 / fec::qam16_signal_power(out).sqrt()) as f32;
        for v in out.iter_mut() {
            *v *= k;
        }
        return;
    }
    let ph: Vec<f64> = (0..n)
        .map(|k| quad_phase(&out[k * g..(k + 1) * g]))
        .collect();
    let xs: Vec<f64> = (0..n).map(|k| (k * g + g / 2) as f64).collect();
    let nn = n as f64;
    let (sx, sy) = (xs.iter().sum::<f64>(), ph.iter().sum::<f64>());
    let sxx: f64 = xs.iter().map(|x| x * x).sum();
    let sxy: f64 = xs.iter().zip(&ph).map(|(x, y)| x * y).sum();
    let c1 = (nn * sxy - sx * sy) / (nn * sxx - sx * sx);
    let c0 = (sy - c1 * sx) / nn;
    rotate(out, |i| c0 + c1 * i as f64);
    let k = (1.0 / fec::qam16_signal_power(out).sqrt()) as f32;
    for v in out.iter_mut() {
        *v *= k;
    }
}

/// Trial-decode `sym` at each level in `order` until one is accepted.
/// Stopping at the first accepted level is safe: over 22400 labelled tries no
/// block passed at two levels (DecBGAN).
///
/// Every decode that is accepted is a full one: 8 iterations, or
/// [`EXPECTED_ITERS`] at the expected level when `deep` (a lossless decode). A short run
/// that passes the checks is not trusted on its own: a decode cut off before
/// it settles can pass both tests with a corrupt payload (see
/// `TurboDecoder::decode`). Only when behind real time (`tight`) are levels
/// screened with 3 iterations, and a pass is then confirmed at 8. Screening
/// with 6 iterations when not behind was dropped too: some correct blocks
/// only converge at the 7th or 8th, and it lost 20 of 44000 blocks on nine
/// recordings.
fn try_levels(
    sc: &mut BlockScratch,
    sym: &[C32],
    order: &[usize],
    tight: bool,
    deep: bool,
) -> Option<(usize, fec::BlockDecode)> {
    for (rank, &lv) in order.iter().enumerate() {
        let Ok(t) = tables::tables(LEVELS[lv]) else {
            continue;
        };
        if rank > 0 && tight && !fec::decode_block(sc, sym, &t, 3).accepted() {
            continue;
        }
        let n = if rank == 0 && deep { EXPECTED_ITERS } else { 8 };
        let d = fec::decode_block(sc, sym, &t, n);
        if d.accepted() {
            return Some((lv, d));
        }
    }
    None
}

/// Invert (1.32 rho^2 + 4 rho + 2)/(rho+1)^2 = r (DecBGAN `esn0_from_m4`).
pub fn esn0_from_m4(r: f64) -> f64 {
    const CAP: f64 = 30.0;
    const FLOOR: f64 = -10.0;
    if !r.is_finite() || r <= 1.3205 {
        return CAP;
    }
    if r >= 1.9995 {
        return FLOOR;
    }
    let (a, b, c) = (1.32 - r, 4.0 - 2.0 * r, 2.0 - r);
    let disc = b * b - 4.0 * a * c;
    if disc < 0.0 || a.abs() < 1e-12 {
        return FLOOR;
    }
    let rho = (-b - disc.sqrt()) / (2.0 * a);
    if !rho.is_finite() || rho <= 0.0 {
        return FLOOR;
    }
    (10.0 * rho.log10()).clamp(FLOOR, CAP)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn avp_levels() {
        // payload: 3-octet header, then tag 10010|n-1 with n=2, then entries
        // block 3 -> H1 (rate 1), block 5 -> L2 (rate -2 = 0b1110)
        let p = [0xc9, 0, 0, 0x91, (3 << 4) | 1, (5 << 4) | 0x0E];
        let l = levels_from_block0(&p, level_index("L3").unwrap()).unwrap();
        let name = |i: Option<usize>| i.map(|i| LEVELS[i]);
        assert_eq!(name(l[0]), Some("L3"));
        assert_eq!(name(l[2]), Some("L3"));
        assert_eq!(name(l[3]), Some("H1"));
        assert_eq!(name(l[4]), Some("H1"));
        assert_eq!(name(l[5]), Some("L2"));
        assert_eq!(name(l[7]), Some("L2"));
        // a BulletinBoard header byte is not a code-rate tag
        assert!(levels_from_block0(&[0xc9, 0, 0, 0x10], 0).is_none());
    }

    use crate::tx::Rng;

    /// Symbols of `nframes` frames built without the Annex C tables (UW,
    /// pilots, random 16-QAM data), the level cycling through `levels`, the
    /// first `skip` symbols dropped, turned by `cfo` cycles a symbol and with
    /// complex noise at `esn0_db`.
    fn frames(nframes: usize, levels: &[&str], skip: usize, cfo: f64, esn0_db: f64) -> Vec<C32> {
        let b = spec::F80T45X8B;
        let mut rng = Rng(0x0B6A_D7EC);
        let mut s = Vec::with_capacity(nframes * MOS);
        for f in 0..nframes {
            let data: Vec<C32> = (0..b.encoded_syms())
                .map(|_| frame::qam16()[(rng.next_u32() % 16) as usize])
                .collect();
            s.extend(frame::assemble_frame(&data, levels[f % levels.len()], &b));
        }
        let s = s.split_off(skip);
        impair(s, cfo, esn0_db, &mut rng)
    }

    fn impair(s: Vec<C32>, cfo: f64, esn0_db: f64, rng: &mut Rng) -> Vec<C32> {
        let sd = (10f64.powf(-esn0_db / 10.0) / 2.0).sqrt();
        s.into_iter()
            .enumerate()
            .map(|(i, v)| {
                let (sn, cs) = (2.0 * PI * cfo * i as f64 + 0.7).sin_cos();
                v * C32::new(cs as f32, sn as f32)
                    + C32::new((sd * rng.gauss()) as f32, (sd * rng.gauss()) as f32)
            })
            .collect()
    }

    /// `n` symbols of random points from `points`, plus noise.
    fn random(points: &[C32], n: usize, seed: u64, esn0_db: f64) -> Vec<C32> {
        let mut rng = Rng(seed);
        let s = (0..n)
            .map(|_| points[(rng.next_u32() as usize) % points.len()])
            .collect();
        impair(s, 0.0, esn0_db, &mut rng)
    }

    #[test]
    fn refine_takes_out_phase_and_level() {
        // a block at 5 dB, still 0.3 rad off and turning 0.4 mrad a symbol
        // (more than the pilots' fit leaves), its level 20 % low
        let n = F80T45X8B.teo;
        let mut rng = Rng(11);
        let clean: Vec<C32> = (0..n)
            .map(|_| frame::qam16()[(rng.next_u32() % 16) as usize])
            .collect();
        let noisy = impair(clean.clone(), 0.0, 5.0, &mut rng);
        let mut out: Vec<C32> = noisy
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let (s, c) = (0.3 + 4e-4 * i as f64 - 0.7).sin_cos();
                v * C32::new(c as f32, s as f32) * 0.8
            })
            .collect();
        refine(&mut out);
        // what is left of the rotation, and the level, against the truth
        let rot: C32 = out.iter().zip(&clean).map(|(o, c)| o * c.conj()).sum();
        let resid = f64::from(rot.im).atan2(f64::from(rot.re));
        let gain = out
            .iter()
            .zip(&clean)
            .map(|(o, c)| (o * c.conj()).re)
            .sum::<f32>()
            / clean.iter().map(|c| c.norm_sqr()).sum::<f32>();
        assert!(resid.abs() < 0.05, "phase left {resid}");
        assert!((gain - 1.0).abs() < 0.05, "level {gain}");
    }

    #[test]
    fn detects_a_carrier_off_frame_and_off_frequency() {
        // 7 frames: what Identify's 0.6 s look holds. Started 3000 symbols
        // into a frame, 1.5 kHz off (0.01 cycles a symbol), Es/N0 6 dB.
        let s = frames(8, &["L1"], 3000, 0.01, 6.0);
        let hit = detect_symbols(&s).expect("BGAN carrier not detected");
        assert_eq!(hit.frame_offset, MOS - 3000, "{hit:?}");
        assert_eq!(hit.uw_level, "L1", "{hit:?}");
        assert_eq!(hit.frames, 7, "{hit:?}");
        assert!(hit.psr >= ACQ_PSR, "{hit:?}");
    }

    #[test]
    fn names_every_level() {
        for lv in LEVELS {
            let s = frames(MIN_DETECT_FRAMES, &[lv], 0, 0.0, 12.0);
            let hit = detect_symbols(&s).unwrap_or_else(|| panic!("{lv} not detected"));
            assert_eq!(hit.uw_level, lv);
            assert_eq!(hit.frame_offset, 0);
        }
    }

    #[test]
    fn level_changing_frame_to_frame_is_still_found() {
        let s = frames(7, &["L3", "H2", "R"], 500, -0.003, 8.0);
        let hit = detect_symbols(&s).expect("not detected");
        assert_eq!(hit.frame_offset, MOS - 500);
        assert!(["L3", "H2", "R"].contains(&hit.uw_level), "{hit:?}");
    }

    #[test]
    fn nothing_without_the_unique_word() {
        let n = 7 * MOS;
        let qpsk = [
            C32::new(1.0, 1.0) / 2f32.sqrt(),
            C32::new(-1.0, 1.0) / 2f32.sqrt(),
            C32::new(-1.0, -1.0) / 2f32.sqrt(),
            C32::new(1.0, -1.0) / 2f32.sqrt(),
        ];
        for seed in 1..=4u64 {
            let noise = random(&[C32::new(0.0, 0.0)], n, seed, 0.0);
            assert_eq!(detect_symbols(&noise), None, "noise, seed {seed}");
            let q16 = random(frame::qam16(), n, seed, 10.0);
            assert_eq!(detect_symbols(&q16), None, "16-QAM, seed {seed}");
            let q4 = random(&qpsk, n, seed, 10.0);
            assert_eq!(detect_symbols(&q4), None, "QPSK, seed {seed}");
        }
    }

    #[test]
    fn too_few_frames_say_nothing() {
        let s = frames(MIN_DETECT_FRAMES, &["L3"], 1, 0.0, 20.0);
        assert_eq!(s.len() / MOS, MIN_DETECT_FRAMES - 1);
        assert_eq!(detect_symbols(&s), None);
    }

    #[test]
    fn receiver_still_acquires() {
        // The receiver's acquisition shares the fold: it must still lock on
        // the same table-free frames, pulse-shaped at 2 samples a symbol.
        let s = frames(12, &["L3"], 4000, 0.0, 10.0);
        let mut rng = Rng(7);
        let imp = crate::tx::Impair {
            cfo_hz: 900.0,
            ..Default::default()
        };
        let iq = crate::tx::to_iq(&s, 2, &imp, &mut rng);
        let mut rx = BganRx::new(2.0 * RS);
        for ch in iq.chunks(8192) {
            rx.push(ch);
        }
        assert!(rx.status().locked);
    }

    #[test]
    fn esn0_inversion() {
        // r for rho = 12 dB: (1.32 rho^2 + 4 rho + 2)/(rho+1)^2
        let rho = 10f64.powf(1.2);
        let r = (1.32 * rho * rho + 4.0 * rho + 2.0) / ((rho + 1.0) * (rho + 1.0));
        assert!((esn0_from_m4(r) - 12.0).abs() < 0.01);
    }
}
